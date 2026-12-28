//! What the engine would answer or write wrong is an error that says so, and what to do instead. All answers are those of SQLite 3.54.

use crate::tests::support::{connection, on_disk, run};
use crate::{Connection, Result, Value};

/// The rows, or the error.
async fn answer(conn: &Connection, sql: &str) -> String {
    let all = async {
        let mut rows = conn.query(sql, ()).await?;
        let mut all = Vec::new();
        while let Some(row) = rows.next().await? {
            let values = row.into_values().into_iter().map(|value| match value {
                Value::Null => "NULL".to_owned(),
                Value::Integer(number) => number.to_string(),
                Value::Text(text) => text,
                other => format!("{other:?}"),
            });
            all.push(values.collect::<Vec<_>>().join("|"));
        }
        all.sort();
        Ok::<_, crate::Error>(all.join(" "))
    };
    all.await.unwrap_or_else(|error| error.to_string())
}

async fn play(conn: &Connection, script: &[(&str, &str)]) {
    for (sql, wanted) in script {
        assert_eq!(answer(conn, sql).await, *wanted, "{sql}");
    }
}

const TABLES: [(&str, &str); 5] = [
    ("CREATE TABLE a (id INTEGER PRIMARY KEY, x)", ""),
    ("CREATE TABLE b (id INTEGER PRIMARY KEY, y)", ""),
    ("CREATE TABLE c (z)", ""),
    ("INSERT INTO a VALUES (1, 5), (2, NULL), (3, 7)", ""),
    ("INSERT INTO b VALUES (1, 5), (2, 6), (3, NULL)", ""),
];

/// The rows that a `RIGHT JOIN` or a `FULL JOIN` adds at its end reach no subquery in the engine.
#[test]
fn a_subquery_that_reads_a_table_of_a_right_or_full_join_is_refused() -> Result<()> {
    let refused = [
        "SELECT a.id, b.id FROM a RIGHT JOIN b ON a.x = b.y WHERE EXISTS (SELECT 1 FROM c WHERE z = b.y)",
        "SELECT a.id, b.id FROM a FULL JOIN b ON a.x = b.y WHERE NOT EXISTS (SELECT 1 FROM c WHERE z = a.x)",
        "SELECT a.id, b.id FROM a FULL JOIN b ON a.x = b.y WHERE 5 IN (SELECT z FROM c WHERE z = x)",
        "SELECT a.id, (SELECT count(*) FROM c WHERE z = b.y) FROM a FULL JOIN b ON a.x = b.y",
        "SELECT a.id, b.id FROM a FULL JOIN b ON a.x = b.y ORDER BY (SELECT count(*) FROM c WHERE z = b.y)",
        "SELECT a.id, b.id FROM a FULL JOIN b ON 0 LEFT JOIN c ON EXISTS (SELECT 1 FROM c AS d WHERE d.z = a.x)",
        "SELECT count(*) FROM (SELECT a.id FROM a RIGHT JOIN b ON a.x = b.y WHERE EXISTS (SELECT 1 FROM c WHERE z = b.y))",
        "WITH d AS (SELECT 1 FROM c WHERE z = b.y) SELECT b.id FROM a RIGHT JOIN b ON a.x = b.y WHERE EXISTS (SELECT * FROM d)",
        "INSERT INTO c SELECT b.id FROM a RIGHT JOIN b ON a.x = b.y WHERE EXISTS (SELECT 1 FROM c WHERE z = b.y)",
        "SELECT * FROM v",
        "SELECT * FROM w",
        "EXPLAIN SELECT * FROM w",
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &TABLES).await;
        let views = [
            ("CREATE VIEW v AS SELECT b.id FROM a RIGHT JOIN b ON a.x = b.y WHERE EXISTS (SELECT 1 FROM c WHERE z = b.y)", ""),
            ("CREATE VIEW w AS SELECT * FROM v WHERE id > 1", ""),
        ];
        play(&conn, &views).await;
        for sql in refused {
            let text = answer(&conn, sql).await;
            assert!(
                text.contains(
                    "reads a table of the RIGHT JOIN or FULL JOIN beside it. What to do: write"
                ),
                "{sql}: {text}"
            );
        }
        Ok(())
    })
}

/// All others are run, and so are both ways round it that the error names.
#[test]
fn other_right_and_full_joins_are_run() -> Result<()> {
    let script = [
        ("INSERT INTO c VALUES (5)", ""),
        ("SELECT a.id, b.id FROM a RIGHT JOIN b ON a.x = b.y", "1|1 NULL|2 NULL|3"),
        ("SELECT a.id, b.id FROM a FULL JOIN b ON a.x = b.y", "1|1 2|NULL 3|NULL NULL|2 NULL|3"),
        ("SELECT a.id, b.id FROM a FULL JOIN b ON a.x > b.y", "1|NULL 2|NULL 3|1 3|2 NULL|3"),
        ("SELECT a.id, b.id FROM a FULL JOIN b USING (id)", "1|1 2|2 3|3"),
        ("SELECT a.id, b.id FROM a RIGHT JOIN b ON a.x = b.y WHERE EXISTS (SELECT 1 FROM c)", "1|1 NULL|2 NULL|3"),
        ("SELECT a.id, b.id FROM a FULL JOIN b ON a.x = b.y WHERE b.y IN (SELECT z FROM c)", "1|1"),
        ("WITH d (q) AS (SELECT z FROM c) SELECT a.id, b.id FROM a RIGHT JOIN b ON a.x = b.y WHERE EXISTS (SELECT 1 FROM d WHERE q = 5)", "1|1 NULL|2 NULL|3"),
        ("SELECT a.id, b.id FROM a FULL JOIN b ON a.x = b.y WHERE a.x = (SELECT max(z) FROM c)", "1|1"),
        ("CREATE VIEW j AS SELECT a.id AS i, b.id AS k FROM a FULL JOIN b ON a.x = b.y WHERE b.id >= (SELECT 2)", ""),
        ("SELECT * FROM j", "NULL|2 NULL|3"),
        ("SELECT a.id FROM a WHERE EXISTS (SELECT 1 FROM b FULL JOIN c ON b.y = c.z WHERE b.y = a.x)", "1"),
        // The two ways round.
        ("SELECT a.id, b.id FROM b LEFT JOIN a ON a.x = b.y WHERE NOT EXISTS (SELECT 1 FROM c WHERE z = b.y)", "NULL|2 NULL|3"),
        (
            "SELECT i, j FROM (SELECT a.id AS i, a.x AS x, b.id AS j FROM a FULL JOIN b ON a.x = b.y) AS k \
             WHERE NOT EXISTS (SELECT 1 FROM c WHERE z = k.x)",
            "2|NULL 3|NULL NULL|2 NULL|3",
        ),
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &TABLES).await;
        play(&conn, &script).await;
        Ok(())
    })
}

/// SQLite takes these if it is built with `SQLITE_ENABLE_UPDATE_DELETE_LIMIT`, and earlier versions took them. The answers are those
/// of such a SQLite.
#[test]
fn an_update_and_a_delete_can_have_a_limit() -> Result<()> {
    let script = [
        ("CREATE TABLE job (id INTEGER PRIMARY KEY, state TEXT, due INTEGER)", ""),
        ("INSERT INTO job VALUES (1, 'ready', 30), (2, 'ready', 10), (3, 'done', 5), (4, 'ready', 20)", ""),
        (
            "UPDATE job SET state = 'running', due = due + 1 WHERE state = 'ready' AND due <= 25 RETURNING id, state ORDER BY due LIMIT 1",
            "2|running",
        ),
        ("UPDATE job AS q SET due = 0 WHERE q.state = 'ready' ORDER BY q.due DESC LIMIT 1 OFFSET 1", ""),
        ("SELECT changes()", "1"),
        ("SELECT id, state, due FROM job", "1|ready|30 2|running|11 3|done|5 4|ready|0"),
        ("WITH old (i) AS (SELECT 3) DELETE FROM main.job WHERE id IN old LIMIT 5", ""),
        ("DELETE FROM job ORDER BY id DESC LIMIT 1", ""),
        ("SELECT id FROM job", "1 2"),
        ("CREATE TABLE r (a, _rowid_)", ""),
        ("CREATE TABLE s (a, rowid)", ""),
        ("INSERT INTO s VALUES (1, 5), (2, 5)", ""),
        ("DELETE FROM s LIMIT 1", ""),
        ("SELECT a FROM s", "2"),
    ];
    let errors = [
        (
            "UPDATE job SET due = 1 ORDER BY id",
            "near \"ORDER\": syntax error",
        ),
        ("DELETE FROM job LIMIT NULL", "datatype mismatch"),
        (
            "DELETE FROM r LIMIT 1",
            "on a table that has a column \"_rowid_\"",
        ),
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &script).await;
        for (sql, wanted) in errors {
            let text = answer(&conn, sql).await;
            assert!(text.contains(wanted), "{sql}: {text}");
        }
        // The number of a parameter is that of its place in the text.
        let sql =
            "UPDATE job SET due = ?, state = ? WHERE due > ? RETURNING id ORDER BY id DESC LIMIT ?";
        let mut statement = conn.prepare(sql).await?;
        for (limit, wanted) in [(1, vec![2]), (5, vec![2, 1])] {
            let mut rows = statement.query((40, "late", 10, limit)).await?;
            let mut found = Vec::new();
            while let Some(row) = rows.next().await? {
                found.extend(row.get_value(0)?.as_integer().copied());
            }
            found.sort_unstable_by(|a, b| b.cmp(a));
            assert_eq!(found, wanted);
        }
        Ok(())
    })
}

/// The text in brackets behind `RAISE` is checked, that behind a function is not.
#[test]
fn a_view_can_call_a_function_with_a_text() -> Result<()> {
    let script = [
        (
            "CREATE VIEW f AS SELECT upper('a') AS u, replace('b', 'b', 'c') AS r",
            "",
        ),
        ("SELECT u, r FROM f", "A|c"),
    ];
    run(async {
        play(&connection().await?, &script).await;
        Ok(())
    })
}

/// A `TEMP` table hides one of the file with the same name, in the columns of a view too.
#[test]
fn a_temporary_view_reads_the_temporary_table() -> Result<()> {
    let script = [
        ("CREATE TABLE t (a, x)", ""),
        ("CREATE TEMP TABLE t (a, y)", ""),
        ("CREATE TEMP TABLE u (a, z)", ""),
        ("INSERT INTO temp.t VALUES (1, 2)", ""),
        ("INSERT INTO u VALUES (1, 3)", ""),
        ("CREATE TEMP VIEW v AS SELECT * FROM t JOIN u USING (a)", ""),
        ("SELECT a, y, z FROM v", "1|2|3"),
    ];
    run(async {
        play(&connection().await?, &script).await;
        Ok(())
    })
}

/// The condition proves what the index says, however they are written.
#[test]
fn a_partial_index_is_found_in_a_join_and_in_brackets() -> Result<()> {
    let script = [
        ("CREATE TABLE p (id INTEGER PRIMARY KEY, n, gone)", ""),
        ("CREATE INDEX kept ON p (n) WHERE ((gone) = (0))", ""),
        ("CREATE TABLE q (n)", ""),
        (
            "INSERT INTO p VALUES (1, 'a', 0), (2, 'a', 1), (3, 'b', 0)",
            "",
        ),
        ("INSERT INTO q VALUES ('a')", ""),
    ];
    let queries = [
        ("SELECT p.id FROM p WHERE n = 'a' AND gone = 0", "1"),
        (
            "SELECT p.id FROM q INNER JOIN p ON p.n = q.n AND p.gone = 0",
            "1",
        ),
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &script).await;
        play(&conn, &queries).await;
        for (sql, _) in queries {
            let plan = answer(&conn, &format!("EXPLAIN QUERY PLAN {sql}")).await;
            assert!(plan.contains("INDEX kept"), "{sql}: {plan}");
        }
        Ok(())
    })
}

/// A trigger with such a join can be there, in a file of SQLite as well, and ends the statement that lets it run.
#[test]
fn a_trigger_with_such_a_join_ends_the_statement() -> Result<()> {
    let script = [
        (
            "CREATE TRIGGER t AFTER INSERT ON c WHEN new.z > 5 BEGIN INSERT INTO c \
             SELECT b.id FROM a RIGHT JOIN b ON a.x = b.y WHERE EXISTS (SELECT 1 FROM c AS d WHERE d.z = b.y); END",
            "",
        ),
        ("INSERT INTO c VALUES (1)", ""),
        ("SELECT z FROM c", "1"),
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &TABLES).await;
        play(&conn, &script).await;
        let text = answer(&conn, "INSERT INTO c VALUES (2), (6)").await;
        assert!(
            text.contains("reads a table of the RIGHT JOIN or FULL JOIN beside it"),
            "{text}"
        );
        play(
            &conn,
            &[
                ("SELECT z FROM c", "1"),
                ("DROP TRIGGER t", ""),
                ("INSERT INTO c VALUES (6)", ""),
                ("SELECT z FROM c", "1 6"),
            ],
        )
        .await;
        Ok(())
    })
}

/// `x IN (.. EXCEPT ..)` compares as `=` does. The engine alone compares with the values as they are stored: 1 is not '1' there.
#[test]
fn in_with_except_compares_as_equals_does() -> Result<()> {
    let script = [
        ("CREATE TABLE t (n INTEGER, s TEXT)", ""),
        ("INSERT INTO t VALUES (1, '1'), (2, '2'), (NULL, 'x')", ""),
        ("SELECT n FROM t WHERE n IN (SELECT s FROM t EXCEPT SELECT 'x')", "1 2"),
        ("SELECT s FROM t WHERE s IN (SELECT n FROM t EXCEPT SELECT 2)", "1"),
        ("SELECT s FROM t WHERE s NOT IN (SELECT n FROM t WHERE n EXCEPT SELECT 2)", "2 x"),
        ("SELECT p.n FROM t p WHERE p.n IN (SELECT q.s FROM t q WHERE q.n = p.n EXCEPT SELECT '2')", "1"),
        ("CREATE VIEW v AS SELECT n FROM t WHERE n IN (SELECT s FROM t EXCEPT SELECT '2')", ""),
        ("SELECT n FROM v", "1"),
        ("SELECT sql FROM sqlite_schema WHERE name = 'v'", "CREATE VIEW v AS SELECT n FROM t WHERE n IN (SELECT s FROM t EXCEPT SELECT '2')"),
    ];
    run(async {
        play(&connection().await?, &script).await;
        Ok(())
    })
}

/// `ALTER TABLE .. RENAME` writes all views and triggers anew, out of the engine's memory. It must not take one from there that is
/// not the one in the file.
#[test]
fn a_view_that_the_engine_runs_in_another_form_forbids_to_rename() -> Result<()> {
    let definitions = [
        ("view", "v", "CREATE VIEW v AS SELECT x FROM a WHERE x IN (SELECT y FROM b EXCEPT SELECT 2)"),
        (
            "view",
            "v",
            "CREATE VIEW v AS SELECT x FROM a, b WHERE NOT EXISTS (SELECT 1 FROM c WHERE c.z = a.x) AND EXISTS (SELECT 1 FROM c WHERE c.z > b.y)",
        ),
        ("view", "v", "CREATE VIEW v AS SELECT x FROM a JOIN b ON a.x = b.y WHERE b.id = (SELECT z FROM c WHERE c.z < a.id)"),
        ("trigger", "t", "CREATE TRIGGER t AFTER INSERT ON a WHEN NOT NOT new.x BEGIN INSERT INTO c VALUES (new.x); END"),
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &TABLES).await;
        for (kind, name, text) in definitions {
            play(&conn, &[(text, "")]).await;
            for sql in [
                "ALTER TABLE a RENAME TO e",
                "ALTER TABLE a RENAME COLUMN x TO e",
                "ALTER TABLE b RENAME y TO e",
            ] {
                let refused = answer(&conn, sql).await;
                assert!(
                    refused.contains(&format!(
                        "cannot rename while the {kind} \"{name}\" is there"
                    )),
                    "{sql}: {refused}"
                );
            }
            assert_eq!(
                answer(
                    &conn,
                    &format!("SELECT sql FROM sqlite_schema WHERE name = '{name}'")
                )
                .await,
                text
            );
            let others = [
                ("ALTER TABLE a ADD COLUMN e", ""),
                ("ALTER TABLE a DROP COLUMN e", ""),
            ];
            play(&conn, &others).await;
            assert_eq!(
                answer(
                    &conn,
                    &format!("SELECT sql FROM sqlite_schema WHERE name = '{name}'")
                )
                .await,
                text
            );
            play(&conn, &[(&format!("DROP {kind} {name}"), "")]).await;
        }
        play(
            &conn,
            &[
                ("ALTER TABLE a RENAME TO e", ""),
                ("SELECT count(*) FROM e", "3"),
            ],
        )
        .await;
        Ok(())
    })
}

/// The engine looks for the view among the tables, and finds nothing: with `IF EXISTS` it would do nothing, too.
#[test]
fn a_view_is_not_taken_for_a_table() -> Result<()> {
    let refused = [
        (
            "INSERT INTO v VALUES (1)",
            "cannot modify v because it is a view",
        ),
        (
            "INSERT INTO main.V (x) VALUES (1)",
            "cannot modify V because it is a view",
        ),
        ("UPDATE v SET x = 1", "cannot modify v because it is a view"),
        ("DELETE FROM v", "cannot modify v because it is a view"),
        ("DROP TABLE v", "use DROP VIEW to delete view v"),
        (
            "DROP TABLE IF EXISTS main.\"V\"",
            "use DROP VIEW to delete view V",
        ),
        ("DROP VIEW a", "use DROP TABLE to delete table a"),
        ("DROP VIEW IF EXISTS a", "use DROP TABLE to delete table a"),
        ("DROP TABLE nothing_", "no such table: nothing_"),
        ("DROP VIEW nothing_", "no such view: nothing_"),
    ];
    let script = [
        ("DROP TABLE IF EXISTS nothing_", ""),
        ("DROP VIEW IF EXISTS nothing_", ""),
        // A temporary one comes before those of the file.
        ("CREATE TEMP VIEW c AS SELECT 1", ""),
        ("DROP VIEW c", ""),
        ("DROP TABLE c", ""),
        ("DROP VIEW v", ""),
        ("SELECT name FROM sqlite_schema", "a b"),
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &TABLES).await;
        play(&conn, &[("CREATE VIEW v AS SELECT x FROM a", "")]).await;
        for (sql, wanted) in refused {
            let text = answer(&conn, sql).await;
            assert!(text.contains(wanted), "{sql}: {text}");
        }
        play(&conn, &script).await;
        Ok(())
    })
}

/// The engine has taken the column out of its memory when it finds the view that names it. Within a transaction it alone keeps this
/// wrong schema, and no statement of the connection works any more.
#[test]
fn a_refused_alter_table_leaves_the_transaction_as_it_was() -> Result<()> {
    let before = [
        &[][..],
        &["CREATE TABLE e (q)"],
        &["INSERT INTO a (x) VALUES (9)", "SAVEPOINT s"],
        &["CREATE INDEX i ON a (x)"],
    ];
    run(async {
        for name in ["main", "temp", "m"] {
            for before in before {
                let conn = connection().await?;
                let text = |sql: &str| sql.replace("{}", name);
                play(&conn, &[("ATTACH ':memory:' AS m", "")]).await;
                play(&conn, &TABLES).await;
                play(
                    &conn,
                    &[
                        (&text("CREATE TABLE {}.n (k, l, o)"), ""),
                        ("INSERT INTO n VALUES (1, 2, 3)", ""),
                    ],
                )
                .await;
                play(
                    &conn,
                    &[
                        (&text("CREATE VIEW {}.w AS SELECT k, l FROM n"), ""),
                        ("BEGIN", ""),
                    ],
                )
                .await;
                for sql in before {
                    play(&conn, &[(sql, "")]).await;
                }
                for _ in 0..2 {
                    let refused = answer(&conn, &text("ALTER TABLE {}.n DROP COLUMN k")).await;
                    assert!(
                        refused.contains("cannot drop column \"k\": referenced in VIEW w"),
                        "{name}: {refused}"
                    );
                }
                let script = [
                    ("SELECT * FROM n", "1|2|3"),
                    ("SELECT * FROM w", "1|2"),
                    ("INSERT INTO n VALUES (4, 5, 6)", ""),
                    ("INSERT INTO b (y) VALUES (8)", ""),
                    ("CREATE TABLE f (q)", ""),
                    ("ALTER TABLE n DROP COLUMN o", ""),
                    ("COMMIT", ""),
                    ("SELECT * FROM n", "1|2 4|5"),
                    ("SELECT count(*) FROM b", "4"),
                    ("SELECT count(*) FROM f", "0"),
                    ("PRAGMA integrity_check", "ok"),
                ];
                play(&conn, &script).await;
            }
        }
        Ok(())
    })
}

/// The engine overlooks these places when it renames a column, and does not notice that it is needed when it drops one. The trigger
/// could not run any more, and no row could be written into its table.
#[test]
fn a_column_that_a_trigger_names_in_a_subquery_stays() -> Result<()> {
    let triggers = [
        "CREATE TRIGGER t AFTER INSERT ON b BEGIN UPDATE a SET id = id WHERE NOT EXISTS (SELECT 1 FROM b WHERE y = a.x); END",
        "CREATE TRIGGER t AFTER INSERT ON b BEGIN DELETE FROM a WHERE id IN (SELECT id FROM b WHERE y > x); END",
        "CREATE TRIGGER t AFTER INSERT ON b BEGIN INSERT INTO a (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET id = 1 WHERE a.\"X\" > 5; END",
        "CREATE TRIGGER t AFTER INSERT ON a WHEN EXISTS (SELECT 1 FROM b WHERE y = new.x) BEGIN DELETE FROM b; END",
        "CREATE TRIGGER t AFTER INSERT ON b BEGIN INSERT INTO c SELECT d.x FROM (SELECT x FROM a) AS d; END",
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &TABLES).await;
        for text in triggers {
            play(&conn, &[(text, "")]).await;
            for sql in [
                "ALTER TABLE a RENAME COLUMN x TO e",
                "ALTER TABLE a RENAME x TO e",
                "ALTER TABLE main.a DROP COLUMN x",
            ] {
                let refused = answer(&conn, sql).await;
                assert!(
                    refused.contains(
                        "cannot rename or drop the column \"x\" while the trigger \"t\" is there"
                    ),
                    "{sql}: {refused}"
                );
            }
            play(
                &conn,
                &[("INSERT INTO b (y) VALUES (5)", ""), ("DROP TRIGGER t", "")],
            )
            .await;
        }
        // Outside of a subquery the engine does find it.
        let script = [
            ("CREATE TRIGGER t AFTER INSERT ON b BEGIN UPDATE a SET x = new.y WHERE a.x IS NULL AND x IS NULL; END", ""),
            ("DELETE FROM a", ""),
            ("INSERT INTO a VALUES (1, NULL)", ""),
            ("ALTER TABLE a RENAME COLUMN x TO e", ""),
            ("INSERT INTO b (y) VALUES (9)", ""),
            ("SELECT e FROM a", "9"),
        ];
        play(&conn, &script).await;
        Ok(())
    })
}

/// Every statement that meets such a text is an error. The others work, also after it.
#[test]
fn a_text_that_is_not_utf_8_is_an_error_that_says_so() -> Result<()> {
    let (_directory, path) = on_disk();
    let open = || async { crate::Builder::new_local(&path).build().await?.connect() };
    let setup = [
        (
            "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, city TEXT)",
            "",
        ),
        ("CREATE INDEX i ON t (name)", ""),
        (
            "INSERT INTO t VALUES (1, 'Anna', 'Ulm'), (2, 'J?rg', 'Bonn'), (3, 'Zoe', 'Kiel')",
            "",
        ),
    ];
    run(async {
        play(&open().await?, &setup).await;
        Ok::<_, crate::Error>(())
    })?;
    // What a program leaves that gives its texts to SQLite in Latin-1.
    let mut bytes = std::fs::read(&path).expect("read");
    let places: Vec<_> = (3..bytes.len())
        .filter(|&end| &bytes[end - 3..=end] == b"J?rg")
        .collect();
    assert_eq!(places.len(), 2, "in the table and in the index");
    places.iter().for_each(|end| bytes[end - 2] = 0xe4);
    std::fs::write(&path, bytes).expect("write");
    run(async {
        let conn = open().await?;
        let error = "SQL execution failure: `a text in the database is not UTF-8, and this version reads no others: \
             write it anew with the program that it comes from, or with SQLite`";
        let script = [
            ("SELECT id, city FROM t WHERE id > 1", "2|Bonn 3|Kiel"),
            ("SELECT name FROM t", error),
            ("SELECT name FROM t WHERE id <> 2", "Anna Zoe"),
            ("SELECT id FROM t WHERE name = 'Karl'", error),
            ("BEGIN", ""),
            ("UPDATE t SET city = 'Trier' WHERE id = 1", ""),
            ("INSERT INTO t VALUES (4, 'Karl', 'Hof')", error),
            // As after a damaged page or on a full disk: all of the transaction is taken back.
            (
                "COMMIT",
                "SQL execution failure: `cannot commit - no transaction is active`",
            ),
            ("SELECT id, city FROM t", "1|Ulm 2|Bonn 3|Kiel"),
            // Without the index nobody has to read the old text for this.
            ("DROP INDEX i", ""),
            ("UPDATE t SET name = 'Jörg' WHERE id = 2", ""),
            ("CREATE INDEX i ON t (name)", ""),
            ("INSERT INTO t VALUES (4, 'Karl', 'Hof')", ""),
            (
                "SELECT id, name FROM t WHERE name > 'B'",
                "2|Jörg 3|Zoe 4|Karl",
            ),
            ("PRAGMA integrity_check", "ok"),
        ];
        play(&conn, &script).await;
        Ok(())
    })
}
