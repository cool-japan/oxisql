//! Partial indexes. Which statement may read through one says `dialect/partial.rs`. All answers are those of SQLite 3.54.

use crate::tests::support::{connection, on_disk, one, play, run, shown};
use crate::{Builder, Connection, Result, Value};

/// A row without a partner is not in the index if its column is NULL, and still has to be found.
#[test]
fn not_exists_in_every_place() -> Result<()> {
    let script = [
        ("CREATE TABLE t (id INTEGER PRIMARY KEY, d)", ""),
        ("CREATE TABLE u (d, e)", ""),
        ("CREATE TABLE log (x)", ""),
        ("INSERT INTO t VALUES (1, 5), (2, NULL), (3, 7), (4, NULL), (5, 5)", ""),
        ("INSERT INTO u VALUES (5, 1), (NULL, 2), (9, NULL)", ""),
        ("CREATE INDEX t_d ON t (d) WHERE d IS NOT NULL", ""),
        ("CREATE UNIQUE INDEX u_d ON u (d) WHERE d IS NOT NULL", ""),
        ("CREATE INDEX u_e ON u (e, d) WHERE e IS NULL", ""),
        ("SELECT count(*) FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d)", "3"),
        ("SELECT d FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d)", "7 NULL NULL"),
        ("SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d <> p.d)", "NULL NULL"),
        ("SELECT p.d FROM t p WHERE NOT (EXISTS (SELECT 1 FROM u r WHERE r.d = p.d))", "7 NULL NULL"),
        ("SELECT p.d FROM t p WHERE NOT NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d)", "5 5"),
        ("SELECT p.d FROM t p WHERE NOT NOT NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d)", "7 NULL NULL"),
        ("SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d) AND p.id > 1", "7 NULL NULL"),
        ("SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d) OR p.d = 5", "5 5 7 NULL NULL"),
        ("SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE p.d = 5)", "7 NULL NULL"),
        ("SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM t r WHERE r.d > p.d)", "7 NULL NULL"),
        ("SELECT p.d, count(*) FROM t p GROUP BY p.d HAVING NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d)", "7|1 NULL|2"),
        ("SELECT p.d, r.e FROM t p JOIN u r ON NOT EXISTS (SELECT 1 FROM u s WHERE s.d = p.d) AND r.e = 1", "7|1 NULL|1 NULL|1"),
        ("SELECT p.d, r.e FROM t p LEFT JOIN u r ON NOT EXISTS (SELECT 1 FROM u s WHERE s.d = p.d) AND r.e = 1", "5|NULL 5|NULL 7|1 NULL|1 NULL|1"),
        ("SELECT p.d, CASE WHEN NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d) THEN 'none' ELSE 'some' END FROM t p", "5|'some' 5|'some' 7|'none' NULL|'none' NULL|'none'"),
        ("SELECT p.d, NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d) FROM t p", "5|0 5|0 7|1 NULL|1 NULL|1"),
        ("SELECT (SELECT count(*) FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d))", "3"),
        ("SELECT d FROM (SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d))", "7 NULL NULL"),
        ("WITH c AS (SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d)) SELECT * FROM c", "7 NULL NULL"),
        ("SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d) UNION ALL SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM t r WHERE r.id = p.d)", "7 7 NULL NULL NULL NULL"),
        ("SELECT p.d FROM t p WHERE 1 = 1 ORDER BY NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d), p.id", "5 5 7 NULL NULL"),
        ("CREATE VIEW v AS SELECT p.d AS d FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d)", ""),
        ("SELECT d FROM v", "7 NULL NULL"),
        ("SELECT count(*) FROM t WHERE d IS NULL AND NOT EXISTS (SELECT 1 FROM v WHERE v.d = t.d)", "2"),
        ("INSERT INTO log SELECT p.id FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d)", ""),
        ("SELECT x FROM log", "2 3 4"),
        ("DELETE FROM log", ""),
        ("CREATE TRIGGER g AFTER INSERT ON u BEGIN INSERT INTO log SELECT p.id FROM t p WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d = p.d); END", ""),
        ("INSERT INTO u VALUES (7, 7)", ""),
        ("SELECT x FROM log", "2 4"),
        ("UPDATE t SET d = 'new' WHERE id > 3 AND NOT EXISTS (SELECT 1 FROM u r WHERE r.d = t.d)", ""),
        ("SELECT id, d FROM t", "1|5 2|NULL 3|7 4|'new' 5|5"),
        ("DELETE FROM t WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.d = t.d)", ""),
        ("SELECT id, d FROM t", "1|5 3|7 5|5"),
    ];
    run(async { play(&connection().await?, &script).await })
}

#[test]
fn other_ways_to_ask_for_rows_without_a_partner() -> Result<()> {
    let script = [
        ("CREATE TABLE t (id INTEGER PRIMARY KEY, d)", ""),
        ("CREATE TABLE u (d, e)", ""),
        ("CREATE TABLE log (x)", ""),
        (
            "INSERT INTO t VALUES (1, 5), (2, NULL), (3, 7), (4, NULL), (5, 5)",
            "",
        ),
        ("INSERT INTO u VALUES (5, 1), (NULL, 2), (9, NULL)", ""),
        ("CREATE INDEX t_d ON t (d) WHERE d IS NOT NULL", ""),
        ("CREATE UNIQUE INDEX u_d ON u (d) WHERE d IS NOT NULL", ""),
        ("CREATE INDEX u_e ON u (e, d) WHERE e IS NULL", ""),
        (
            "SELECT p.id FROM t p LEFT JOIN u r ON r.d = p.d WHERE r.d IS NULL",
            "2 3 4",
        ),
        (
            "SELECT p.id FROM t p LEFT JOIN u r ON r.d = p.d AND r.e IS NULL WHERE r.e IS NULL",
            "1 2 3 4 5",
        ),
        (
            "SELECT p.id FROM t p WHERE p.d NOT IN (SELECT r.d FROM u r WHERE r.d IS NOT NULL)",
            "3",
        ),
        (
            "SELECT p.id FROM t p WHERE p.d NOT IN (SELECT r.d FROM u r)",
            "",
        ),
        (
            "SELECT p.id FROM t p WHERE p.d NOT IN (SELECT r.d FROM u r WHERE 0)",
            "1 2 3 4 5",
        ),
        (
            "SELECT p.id FROM t p WHERE p.d IN (SELECT r.d FROM u r)",
            "1 5",
        ),
        (
            "SELECT p.id FROM t p WHERE (SELECT count(*) FROM u r WHERE r.d = p.d) = 0",
            "2 3 4",
        ),
        (
            "SELECT p.id FROM t p WHERE (SELECT max(r.e) FROM u r WHERE r.d = p.d) IS NULL",
            "2 3 4",
        ),
        ("SELECT d FROM t EXCEPT SELECT d FROM u", "7"),
        ("SELECT d FROM t INTERSECT SELECT d FROM u", "5 NULL"),
        (
            "SELECT p.id FROM t p WHERE p.d IS NOT (SELECT r.d FROM u r WHERE r.d = p.d)",
            "3",
        ),
    ];
    run(async { play(&connection().await?, &script).await })
}

#[test]
fn the_condition_of_an_outer_join_proves_nothing_about_its_left_side() -> Result<()> {
    let script = [
        ("CREATE TABLE t (f, g)", ""),
        ("INSERT INTO t VALUES (1, 1), (NULL, 2), (3, NULL)", ""),
        ("CREATE INDEX t_f ON t (f) WHERE f IS NULL", ""),
        ("CREATE INDEX t_g ON t (g, f) WHERE g IS NOT NULL", ""),
        ("SELECT p.f, q.f, r.f FROM t p JOIN t q LEFT JOIN t r ON q.f IS NULL", "1|1|NULL 1|3|NULL 1|NULL|1 1|NULL|3 1|NULL|NULL 3|1|NULL 3|3|NULL 3|NULL|1 3|NULL|3 3|NULL|NULL NULL|1|NULL NULL|3|NULL NULL|NULL|1 NULL|NULL|3 NULL|NULL|NULL"),
        ("SELECT p.f, q.f FROM t p LEFT JOIN t q ON p.f IS NULL", "1|NULL 3|NULL NULL|1 NULL|3 NULL|NULL"),
        ("SELECT p.f, q.f FROM t p LEFT JOIN t q ON p.f IS NULL AND q.f IS NULL", "1|NULL 3|NULL NULL|NULL"),
        ("SELECT p.f, q.f FROM t p LEFT JOIN t q ON q.f IS NULL", "1|NULL 3|NULL NULL|NULL"),
        ("SELECT p.f, q.f FROM t p LEFT JOIN t q ON q.f = p.f WHERE q.f IS NULL", "NULL|NULL"),
        ("SELECT p.g, q.g FROM t p LEFT JOIN t q ON p.g = q.g", "1|1 2|2 NULL|NULL"),
        ("SELECT p.g, q.g FROM t p LEFT JOIN t q ON p.g = q.g WHERE q.g IS NOT NULL", "1|1 2|2"),
        ("SELECT p.g, q.g, r.g FROM t p LEFT JOIN t q ON p.g = 1 JOIN t r ON r.g = q.g", "1|1|1 1|2|2"),
        ("SELECT p.g, q.g, r.g FROM t p JOIN t q ON p.g = q.g LEFT JOIN t r ON q.g = 1 AND r.g = 2", "1|1|2 2|2|NULL"),
        ("SELECT p.g, q.g FROM t p RIGHT JOIN t q ON p.g = q.g", "1|1 2|2 NULL|NULL"),
        ("SELECT p.g, q.g FROM t p FULL JOIN t q ON p.g = q.g AND p.f IS NULL", "1|NULL 2|2 NULL|1 NULL|NULL NULL|NULL"),
        ("SELECT p.g, q.g FROM t p FULL JOIN t q ON p.g = q.g WHERE p.g IS NOT NULL", "1|1 2|2"),
    ];
    run(async { play(&connection().await?, &script).await })
}

/// `NOT (NOT (P))` is the mark by which the engine knows an index. Whoever writes it gets no index for it.
#[test]
fn a_term_of_the_user_proves_nothing() -> Result<()> {
    let script = [
        ("CREATE TABLE t (id INTEGER PRIMARY KEY, d)", ""),
        ("CREATE TABLE u (d, e)", ""),
        ("CREATE TABLE log (x)", ""),
        ("INSERT INTO t VALUES (1, 5), (2, NULL), (3, 7), (4, NULL), (5, 5)", ""),
        ("INSERT INTO u VALUES (5, 1), (NULL, 2), (9, NULL)", ""),
        ("CREATE INDEX t_d ON t (d) WHERE d IS NOT NULL", ""),
        ("CREATE UNIQUE INDEX u_d ON u (d) WHERE d IS NOT NULL", ""),
        ("CREATE INDEX u_e ON u (e, d) WHERE e IS NULL", ""),
        ("SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM t r WHERE NOT (NOT (p.d IS NOT NULL)) AND r.d = p.d)", "NULL NULL"),
        ("SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM t r WHERE NOT NOT (p.d NOTNULL) AND r.d = p.d)", "NULL NULL"),
        ("SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM t r WHERE NOT NOT NOT NOT p.d IS NOT NULL AND r.d = p.d)", "NULL NULL"),
        ("SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM t r WHERE NOT NOT NOT p.d IS NULL AND r.d = p.d)", "NULL NULL"),
        ("SELECT p.d FROM t p WHERE NOT EXISTS (SELECT 1 FROM t r WHERE NOT (+(NOT (p.d IS NOT NULL))) AND r.d = p.d)", "NULL NULL"),
        ("SELECT p.id, q.id FROM t p LEFT JOIN t q ON NOT (NOT (p.d IS NOT NULL)) AND q.id = 1", "1|1 2|NULL 3|1 4|NULL 5|1"),
        ("SELECT p.id, q.id, r.id FROM t p JOIN t q LEFT JOIN t r ON NOT (NOT (q.d IS NOT NULL)) AND r.id = 1", "1|1|1 1|2|NULL 1|3|1 1|4|NULL 1|5|1 2|1|1 2|2|NULL 2|3|1 2|4|NULL 2|5|1 3|1|1 3|2|NULL 3|3|1 3|4|NULL 3|5|1 4|1|1 4|2|NULL 4|3|1 4|4|NULL 4|5|1 5|1|1 5|2|NULL 5|3|1 5|4|NULL 5|5|1"),
        ("SELECT p.id FROM t p WHERE NOT (NOT (NOT (p.d IS NOT NULL)))", "2 4"),
        ("SELECT p.id FROM t p WHERE NOT (NOT (p.d IS NOT NULL)) OR p.id = 2", "1 2 3 5"),
        ("SELECT NOT NOT d, NOT (NOT (d IS NOT NULL)), NOT NOT NOT d, NOT (+(NOT d)) FROM t", "1|1|0|1 1|1|0|1 1|1|0|1 NULL|0|NULL|NULL NULL|0|NULL|NULL"),
        ("SELECT p.id FROM t p WHERE CASE WHEN NOT (NOT (p.d IS NOT NULL)) THEN 0 ELSE 1 END", "2 4"),
        ("SELECT NOT NOT d, count(*) FROM t GROUP BY NOT NOT d ORDER BY NOT NOT d", "1|3 NULL|2"),
        ("CREATE VIEW v AS SELECT p.d AS d FROM t p WHERE NOT EXISTS (SELECT 1 FROM t r WHERE NOT (NOT (p.d IS NOT NULL)) AND r.d = p.d)", ""),
        ("SELECT d FROM v", "NULL NULL"),
        ("DELETE FROM t WHERE NOT EXISTS (SELECT 1 FROM u r WHERE NOT (NOT (t.d IS NOT NULL)) AND r.d = t.d)", ""),
        ("SELECT id FROM t", "1 5"),
    ];
    run(async { play(&connection().await?, &script).await })
}

/// Here the engine ended the process.
#[test]
fn an_index_that_holds_too_little_is_left_alone() -> Result<()> {
    let script = [
        ("CREATE TABLE t (a, b, c)", ""),
        ("INSERT INTO t VALUES (1, 1, 1), (2, NULL, 1), (NULL, 3, 3)", ""),
        ("CREATE TABLE u (a, c, d, f)", ""),
        ("INSERT INTO u VALUES (1, 1, 1, 1), (3, 3, NULL, 1)", ""),
        ("CREATE INDEX u_f ON u (f) WHERE d IS NOT NULL", ""),
        ("CREATE INDEX t_a ON t (a) WHERE b IS NOT NULL", ""),
        ("CREATE UNIQUE INDEX t_b ON t (b) WHERE a IS NOT NULL", ""),
        ("SELECT p.b, q.d FROM t p JOIN u q ON q.d = p.b WHERE q.f IS 1", "1|1"),
        ("SELECT p.a, p.b FROM t p WHERE 1 AND NOT EXISTS (SELECT * FROM u q WHERE q.a = p.b) AND p.a IS 2", "2|NULL"),
        ("SELECT p.a FROM t p JOIN u q ON q.c = p.b AND p.a IN (SELECT 1 FROM t r)", "1"),
        ("SELECT p.b, r.f FROM t p JOIN u q ON p.a = q.c JOIN u r ON p.b = 1 WHERE r.f = 1", "1|1 1|1"),
    ];
    run(async { play(&connection().await?, &script).await })
}

const USERS: [(&str, &str); 6] = [
    ("CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT, name TEXT, state TEXT, gone INTEGER)", ""),
    ("CREATE UNIQUE INDEX ux_email ON users (email) WHERE email IS NOT NULL", ""),
    ("CREATE INDEX ix_open ON users (name) WHERE state = 'open' AND gone IS NULL", ""),
    ("CREATE INDEX ix_gone ON users (id) WHERE gone IS NULL", ""),
    (
        "INSERT INTO users SELECT value, CASE value % 5 WHEN 0 THEN NULL ELSE 'm' || value END, 'n' || (value % 9), \
         CASE value % 3 WHEN 0 THEN 'open' ELSE 'shut' END, CASE value % 4 WHEN 0 THEN NULL ELSE 1 END FROM generate_series(1, 200)",
        "",
    ),
    ("SELECT count(*), count(email), count(gone) FROM users", "200|160|150"),
];

/// Which of the indexes the plan of a statement names.
async fn indexes(conn: &Connection, sql: &str) -> Result<Vec<&'static str>> {
    let plan = shown(conn.query(&format!("EXPLAIN QUERY PLAN {sql}"), ()).await?).await?;
    Ok(["ux_email", "ix_open", "ix_gone"]
        .into_iter()
        .filter(|name| plan.contains(name))
        .collect())
}

/// The other half of the promise: these statements do prove what the index says, and get it.
#[test]
fn a_partial_index_is_used_where_the_statement_proves_its_condition() -> Result<()> {
    let proven = [
        ("SELECT id FROM users WHERE email = 'm7'", "ux_email"),
        ("SELECT id FROM users u WHERE u.email = 'm7' AND u.name > 'a'", "ux_email"),
        ("SELECT id FROM users WHERE email IN ('m7', 'm8')", "ux_email"),
        ("SELECT id FROM users WHERE email BETWEEN 'm7' AND 'm71'", "ux_email"),
        ("SELECT email FROM users WHERE email NOTNULL ORDER BY email", "ux_email"),
        ("SELECT id FROM users WHERE 'open' = state AND name = 'n3' AND gone IS NULL", "ix_gone"),
        ("SELECT id FROM users WHERE state = 'open' AND name = 'n3' AND gone ISNULL", "ix_open"),
        ("SELECT id FROM users WHERE gone IS NULL ORDER BY id", "ix_gone"),
        ("SELECT count(*) FROM users WHERE gone IS NULL", "ix_gone"),
        ("SELECT b.id FROM users a JOIN users b ON b.email = a.name", "ux_email"),
        ("SELECT b.id FROM users a LEFT JOIN users b ON b.email = a.name", "ux_email"),
        ("SELECT a.id FROM users a WHERE EXISTS (SELECT 1 FROM users b WHERE b.email = a.name)", "ux_email"),
        ("SELECT a.id FROM users a WHERE NOT EXISTS (SELECT 1 FROM users b WHERE b.email = a.name)", "ux_email"),
        ("SELECT a.id FROM users a WHERE NOT EXISTS (SELECT 1 FROM users WHERE email = a.name)", "ux_email"),
        ("SELECT * FROM (SELECT id FROM users WHERE email = 'm7')", "ux_email"),
        ("WITH c AS (SELECT id FROM users WHERE email = 'm7') SELECT * FROM c", "ux_email"),
        ("UPDATE users SET name = 'x' WHERE email = 'm7'", "ux_email"),
        ("DELETE FROM users WHERE email = 'm7'", "ux_email"),
        ("INSERT INTO users (name) SELECT name FROM users WHERE email = 'm7'", "ux_email"),
        // Nothing is proven here.
        ("SELECT id FROM users WHERE email IS 'm7'", ""),
        ("SELECT id FROM users WHERE email NOT IN ('m7', 'm8')", ""),
        ("SELECT id FROM users WHERE email = 'm7' OR name = 'n3'", ""),
        ("SELECT id FROM users NOT INDEXED WHERE email = 'm7'", ""),
        ("SELECT id FROM users WHERE name = 'n3' AND state = 'open'", ""),
        ("SELECT id FROM users WHERE name = 'n3' AND state = 'OPEN' AND gone IS NULL", "ix_gone"),
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &USERS).await?;
        for (sql, wanted) in proven {
            let found = indexes(&conn, sql).await?;
            assert_eq!(found.join(" "), wanted, "{sql}");
        }
        play(
            &conn,
            &[(
                "SELECT id FROM users INDEXED BY ux_email WHERE email = 'm7'",
                "7",
            )],
        )
        .await
    })
}

/// Only rows for which the condition of a unique index is true exclude each other. OxiSQL up to 0.4.1 refused the others, too.
#[test]
fn rows_outside_of_a_unique_partial_index_are_no_duplicates() -> Result<()> {
    let script = [
        ("CREATE TABLE t (id INTEGER PRIMARY KEY, a, live)", ""),
        ("CREATE UNIQUE INDEX one ON t (a) WHERE live = 1", ""),
        ("INSERT INTO t (a, live) VALUES (1, 0), (1, 0), (1, NULL), (1, 1)", ""),
        ("INSERT OR IGNORE INTO t (a, live) VALUES (1, 1), (1, 0), (2, 1)", ""),
        ("SELECT a, live, count(*) FROM t GROUP BY a, live", "1|0|3 1|1|1 1|NULL|1 2|1|1"),
        ("INSERT INTO t (a, live) VALUES (1, 1) ON CONFLICT (a) WHERE live = 1 DO UPDATE SET a = 3, live = 7", ""),
        ("INSERT INTO t (a, live) VALUES (2, 1) ON CONFLICT DO NOTHING", ""),
        ("INSERT OR REPLACE INTO t (id, a, live) VALUES (50, 2, 1)", ""),
        ("SELECT id, a, live FROM t WHERE live > 0", "4|3|7 50|2|1"),
        ("UPDATE t SET live = 1 WHERE id = 1", ""),
        ("SELECT id FROM t INDEXED BY one WHERE live = 1", "1 50"),
        ("PRAGMA integrity_check", "'ok'"),
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &script).await?;
        for sql in [
            "UPDATE t SET live = 1 WHERE id = 2",
            "INSERT INTO t (a, live) VALUES (2, 1)",
            "INSERT INTO t (a, live) VALUES (2, 1) ON CONFLICT (a) DO NOTHING",
            "INSERT INTO t (a, live) VALUES (2, 1) ON CONFLICT (a) WHERE live = 2 DO NOTHING",
        ] {
            assert!(conn.execute(sql, ()).await.is_err(), "{sql}");
        }
        play(
            &conn,
            &[("SELECT id FROM t INDEXED BY one WHERE live = 1", "1 50")],
        )
        .await
    })
}

const TEXTS: &str = "SELECT sql FROM sqlite_schema WHERE type <> 'table' ORDER BY name";

/// The texts in the file as they were written, whatever is done to the table. The engine has another form of them in its memory.
#[test]
fn the_file_keeps_the_text_of_the_user() -> Result<()> {
    let (_dir, path) = on_disk();
    let texts = |table: &str, column: &str| {
        [
            format!("CREATE INDEX part ON {table} (a) WHERE {column} IS NOT NULL AND a > 5"),
            format!("CREATE TRIGGER tr AFTER INSERT ON {table} WHEN new.a = 5 BEGIN DELETE FROM u WHERE x = 5; END"),
            format!("CREATE VIEW v AS SELECT a FROM {table} p WHERE NOT EXISTS (SELECT 1 FROM u WHERE x = p.a) AND a = 5"),
        ]
    };
    run(async {
        let database = Builder::new_local(&path).build().await?;
        let conn = database.connect()?;
        conn.execute("CREATE TABLE t (a, b, c)", ()).await?;
        conn.execute("CREATE TABLE u (x)", ()).await?;
        conn.execute("CREATE INDEX ux ON u (x) WHERE x IS NOT NULL", ())
            .await?;
        for text in texts("t", "b") {
            conn.execute(&text, ()).await?;
        }
        conn.execute(
            "INSERT INTO t VALUES (6, 1, 1), (7, NULL, 1), (8, 1, NULL)",
            (),
        )
        .await?;
        let mut names = ("t", "b");
        for step in [
            "",
            "ALTER TABLE t ADD COLUMN d",
            "ALTER TABLE t DROP COLUMN c",
            "ALTER TABLE t RENAME COLUMN b TO bb",
            "VACUUM",
            "REINDEX",
            "ALTER TABLE t RENAME TO tt",
            "VACUUM",
            "ALTER TABLE tt RENAME d TO dd",
        ] {
            if !step.is_empty() {
                conn.execute(step, ()).await?;
            }
            if step.ends_with("bb") {
                names.1 = "bb";
            } else if step.ends_with("TO tt") {
                names.0 = "tt";
            }
            for (part, undo) in [(false, ""), (true, "ROLLBACK")] {
                if part {
                    conn.execute("BEGIN", ()).await?;
                    conn.execute(&format!("ALTER TABLE {} RENAME a TO other", names.0), ())
                        .await?;
                    conn.execute(undo, ()).await?;
                }
                let mut rows = conn.query(TEXTS, ()).await?;
                let mut found = Vec::new();
                while let Some(row) = rows.next().await? {
                    let Value::Text(text) = row.get_value(0)? else {
                        panic!("no text");
                    };
                    // `ALTER TABLE .. RENAME` puts every command of a trigger on a line of its own.
                    found.push(text.replace('\n', " "));
                }
                let mut wanted = Vec::from(texts(names.0, names.1));
                wanted.insert(2, "CREATE INDEX ux ON u (x) WHERE x IS NOT NULL".to_owned());
                assert_eq!(found, wanted, "after {step:?} {undo}");
            }
            let sql = format!(
                "SELECT count(*) FROM {} INDEXED BY part WHERE {} IS NOT NULL AND a > 5",
                names.0, names.1
            );
            assert_eq!(one(&conn, &sql).await?, Value::Integer(2), "after {step:?}");
        }
        drop((conn, database));
        let conn = Builder::new_local(&path).build().await?.connect()?;
        let sql = "SELECT count(*) FROM tt INDEXED BY part WHERE bb IS NOT NULL AND a > 5";
        assert_eq!(one(&conn, sql).await?, Value::Integer(2));
        assert_eq!(
            one(&conn, "PRAGMA integrity_check").await?,
            Value::Text("ok".into())
        );
        Ok(())
    })
}

/// A column gets the name of its query, which is its own text, although the engine runs another form of it.
#[test]
fn results_have_the_names_that_the_user_wrote() -> Result<()> {
    run(async {
        let conn = connection().await?;
        conn.execute("CREATE TABLE t (d)", ()).await?;
        conn.execute("CREATE INDEX t_d ON t (d) WHERE d IS NOT NULL", ())
            .await?;
        conn.execute("INSERT INTO t VALUES (1)", ()).await?;
        let sql = "SELECT NOT NOT d, d IN (SELECT 1 EXCEPT SELECT 2), NOT (NOT (d)) AS x, (SELECT d FROM t WHERE d = 1) FROM t WHERE d = 1";
        let mut statement = conn.prepare(sql).await?;
        let names: Vec<String> = statement
            .columns()
            .iter()
            .map(|column| column.name().to_owned())
            .collect();
        let wanted = [
            "NOT NOT d",
            "d IN (SELECT 1 EXCEPT SELECT 2)",
            "x",
            "(SELECT d FROM t WHERE d = 1)",
        ];
        assert_eq!(names, wanted);
        assert_eq!(shown(statement.query(()).await?).await?, "1|1|1|1");
        Ok(())
    })
}

/// A prepared statement knows the indexes of the time when it was compiled. Then the column is gone, and its name means one of
/// another table: a condition about that one would open the wrong index.
#[test]
fn a_name_that_means_another_table_after_a_change() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let database = Builder::new_local(&path).build().await?;
        let (conn, other) = (database.connect()?, database.connect()?);
        let setup = [
            ("CREATE TABLE t (id INTEGER PRIMARY KEY, d)", ""),
            ("CREATE TABLE u (id INTEGER PRIMARY KEY, d)", ""),
            ("CREATE INDEX t_d ON t (d) WHERE d IS NOT NULL", ""),
            ("CREATE INDEX u_d ON u (d) WHERE d IS NOT NULL", ""),
            ("INSERT INTO t VALUES (1, 5), (2, NULL), (3, 7)", ""),
            ("INSERT INTO u VALUES (1, 5), (2, NULL)", ""),
        ];
        play(&conn, &setup).await?;
        let sql = "SELECT id, d FROM t WHERE NOT EXISTS (SELECT 1 FROM u WHERE d = 5)";
        let mut statement = conn.prepare(sql).await?;
        assert_eq!(shown(statement.query(()).await?).await?, "");
        play(
            &other,
            &[("DROP INDEX u_d", ""), ("ALTER TABLE u DROP COLUMN d", "")],
        )
        .await?;
        assert_eq!(shown(statement.query(()).await?).await?, "2|NULL 3|7");
        assert_eq!(shown(conn.query(sql, ()).await?).await?, "2|NULL 3|7");
        play(&other, &[("ALTER TABLE u ADD COLUMN d DEFAULT 5", "")]).await?;
        assert_eq!(shown(statement.query(()).await?).await?, "");
        play(
            &other,
            &[
                ("DROP TABLE u", ""),
                ("CREATE TABLE u (d)", ""),
                ("CREATE INDEX u_d ON u (d) WHERE d IS NOT NULL", ""),
            ],
        )
        .await?;
        assert_eq!(shown(statement.query(()).await?).await?, "1|5 2|NULL 3|7");
        Ok(())
    })
}

/// An index that another connection makes, changes or drops, while this one has a statement for its table.
#[test]
fn an_index_that_another_connection_makes() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let database = Builder::new_local(&path).build().await?;
        let (conn, other) = (database.connect()?, database.connect()?);
        play(&conn, &USERS).await?;
        play(&other, &[("DROP INDEX ux_email", "")]).await?;
        let sql = "SELECT id FROM users a WHERE NOT EXISTS (SELECT 1 FROM users b WHERE b.email = a.email) AND id < 11";
        let mut statement = conn.prepare(sql).await?;
        let lookup = "SELECT id FROM users WHERE email = 'm7'";
        for (change, wanted) in [
            ("SELECT 1", ""),
            (
                "CREATE UNIQUE INDEX ux_email ON users (email) WHERE email IS NOT NULL",
                "ux_email",
            ),
            ("DROP INDEX ux_email", ""),
            (
                "CREATE INDEX ux_email ON users (email) WHERE email IS NULL",
                "",
            ),
            ("DROP INDEX ux_email", ""),
            ("CREATE INDEX ux_email ON users (email)", "ux_email"),
        ] {
            shown(other.query(change, ()).await?).await?;
            assert_eq!(shown(statement.query(()).await?).await?, "10 5", "{change}");
            assert_eq!(shown(conn.query(lookup, ()).await?).await?, "7", "{change}");
            assert_eq!(indexes(&conn, lookup).await?.join(" "), wanted, "{change}");
        }
        Ok(())
    })
}

/// The same in a database that is attached, and for a temporary table. All of them have a table with this name.
#[test]
fn partial_indexes_of_attached_and_temporary_tables() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let conn = connection().await?;
        conn.execute(&format!("ATTACH '{path}' AS x"), ()).await?;
        for (number, database) in ["main", "x", "temp"].into_iter().enumerate() {
            let create = format!("CREATE TABLE {database}.t (id INTEGER PRIMARY KEY, d)");
            conn.execute(&create, ()).await?;
            let index =
                format!("CREATE UNIQUE INDEX {database}.i{number} ON t (d) WHERE d IS NOT NULL");
            conn.execute(&index, ()).await?;
            let insert = format!(
                "INSERT INTO {database}.t VALUES (1, 5), (2, NULL), (3, NULL), (4, {number})"
            );
            conn.execute(&insert, ()).await?;
        }
        for (number, database) in ["main", "x", "temp"].into_iter().enumerate() {
            let sql = format!("SELECT p.id FROM {database}.t p WHERE NOT EXISTS (SELECT 1 FROM {database}.t q WHERE q.d = p.d)");
            assert_eq!(shown(conn.query(&sql, ()).await?).await?, "2 3", "{sql}");
            let sql = format!("SELECT id FROM {database}.t WHERE d = {number}");
            assert_eq!(shown(conn.query(&sql, ()).await?).await?, "4", "{sql}");
            let plan = shown(conn.query(&format!("EXPLAIN QUERY PLAN {sql}"), ()).await?).await?;
            assert!(plan.contains(&format!("i{number}")), "{plan}");
            let sql = format!("SELECT p.id, q.id FROM main.t p LEFT JOIN {database}.t q ON q.d = p.d WHERE p.id < 3");
            assert_eq!(
                shown(conn.query(&sql, ()).await?).await?,
                "1|1 2|NULL",
                "{sql}"
            );
        }
        // Both are called `t` here, and only one of them can be meant.
        let sql =
            "SELECT t.id FROM x.t WHERE EXISTS (SELECT 1 FROM main.t WHERE t.d = 5 AND id = 1)";
        assert_eq!(shown(conn.query(sql, ()).await?).await?, "1 2 3 4");
        Ok(())
    })
}
