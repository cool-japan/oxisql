//! Views that the engine reads before it knows what they read (see `dialect/views.rs`). All answers are those of SQLite 3.54.

use crate::tests::support::{answer, connection, on_disk, play, run};
use crate::{Builder, Result};

const START: [&str; 2] = ["CREATE TABLE a (x, y)", "INSERT INTO a VALUES (1, 2)"];

/// The statements that make the view, and beside each question its answer. `!`: it is an error.
type Case = (&'static [&'static str], [(&'static str, &'static str); 3]);

const CASES: [Case; 9] = [
    // The view that it reads comes behind it.
    (
        &["CREATE VIEW w AS SELECT x, y + 1 AS z FROM a", "CREATE VIEW v AS SELECT * FROM a JOIN w USING (x)", "DROP VIEW w", "CREATE VIEW w AS SELECT x, y + 2 AS z FROM a"],
        [("SELECT * FROM v", "1|2|4"), ("SELECT name FROM pragma_table_info('v')", "'x' 'y' 'z'"), ("SELECT count(*) FROM a", "1")],
    ),
    // The table was made anew, with one column more.
    (
        &["CREATE TABLE b (x, z)", "CREATE VIEW v AS SELECT * FROM a JOIN b USING (x)", "DROP TABLE b", "CREATE TABLE b (x, z, w)", "INSERT INTO b VALUES (1, 3, 4)"],
        [("SELECT * FROM v", "1|2|3|4"), ("SELECT name FROM pragma_table_info('v')", "'w' 'x' 'y' 'z'"), ("SELECT count(*) FROM a", "1")],
    ),
    // The table is gone.
    (
        &["CREATE TABLE b (x, z)", "CREATE VIEW v AS SELECT * FROM a JOIN b USING (x)", "DROP TABLE b"],
        [("SELECT * FROM v", "!"), ("SELECT name FROM pragma_table_info('v')", ""), ("SELECT count(*) FROM a", "1")],
    ),
    // The column is gone.
    (
        &["CREATE TABLE b (x, z)", "CREATE VIEW v AS SELECT * FROM a JOIN b USING (x)", "DROP TABLE b", "CREATE TABLE b (z)"],
        [("SELECT * FROM v", "!"), ("SELECT name FROM pragma_table_info('v')", ""), ("SELECT count(*) FROM a", "1")],
    ),
    // Without a join it depends on the order as well.
    (
        &["CREATE VIEW w AS SELECT x FROM a", "CREATE VIEW v AS SELECT * FROM w", "DROP VIEW w", "CREATE VIEW w AS SELECT x, y + 2 AS z FROM a"],
        [("SELECT * FROM v", "1|4"), ("SELECT name FROM pragma_table_info('v')", "'x' 'z'"), ("SELECT count(*) FROM a", "1")],
    ),
    // The columns of a natural join are those of the view behind it.
    (
        &["CREATE VIEW w AS SELECT x, y + 1 AS z FROM a", "CREATE VIEW v AS SELECT * FROM a NATURAL JOIN w", "DROP VIEW w", "CREATE VIEW w AS SELECT x, y + 2 AS z FROM a"],
        [("SELECT * FROM v", "1|2|4"), ("SELECT name FROM pragma_table_info('v')", "'x' 'y' 'z'"), ("SELECT count(*) FROM a", "1")],
    ),
    // Three views, and the last one comes first.
    (
        &["CREATE VIEW u AS SELECT x FROM a", "CREATE VIEW w AS SELECT * FROM u JOIN a USING (x)", "CREATE VIEW v AS SELECT * FROM w JOIN u USING (x) JOIN a USING (x, y)", "DROP VIEW u", "CREATE VIEW u AS SELECT x, 7 AS q FROM a"],
        [("SELECT * FROM v", "1|7|2|7"), ("SELECT name FROM pragma_table_info('v')", "'q' 'q:1' 'x' 'y'"), ("SELECT count(*) FROM a", "1")],
    ),
    // In a circle.
    (
        &["CREATE VIEW w AS SELECT x FROM a", "CREATE VIEW v AS SELECT * FROM w JOIN a USING (x)", "DROP VIEW w", "CREATE VIEW w AS SELECT * FROM v"],
        [("SELECT * FROM v", "!"), ("SELECT name FROM pragma_table_info('v')", ""), ("SELECT count(*) FROM a", "1")],
    ),
    // Its own names for the columns.
    (
        &["CREATE TABLE b (x, z)", "CREATE VIEW v (p, q, r) AS WITH c AS (SELECT * FROM a JOIN b USING (x)) SELECT * FROM c", "DROP TABLE b", "CREATE TABLE b (x, z)", "INSERT INTO b VALUES (1, 3)"],
        [("SELECT * FROM v", "1|2|3"), ("SELECT name FROM pragma_table_info('v')", "'p' 'q' 'r'"), ("SELECT count(*) FROM a", "1")],
    ),
];

/// The engine alone does not open a file with such a view, not even its own: to make a table anew that a view reads is enough. The
/// columns of a view that cannot work any more are an error for SQLite, and none for us.
#[test]
fn a_view_can_stand_before_what_it_reads() -> Result<()> {
    run(async {
        for (steps, questions) in CASES {
            let (_directory, path) = on_disk();
            for visit in [
                "the process that has made it",
                "opened again",
                "after VACUUM",
            ] {
                let conn = Builder::new_local(&path).build().await?.connect()?;
                if visit == "the process that has made it" {
                    for sql in START.iter().chain(steps) {
                        conn.execute(sql, ()).await?;
                    }
                }
                for (sql, wanted) in &questions {
                    let found = answer(&conn, sql).await;
                    let found = found.unwrap_or_else(|error| format!("!{error}"));
                    match *wanted {
                        "!" => {
                            assert!(found.starts_with('!'), "{visit}: {steps:?}: {sql}: {found}")
                        }
                        wanted => assert_eq!(found, wanted, "{visit}: {steps:?}: {sql}"),
                    }
                }
                conn.execute("VACUUM", ()).await?;
            }
        }
        Ok(())
    })
}

/// The engine alone refuses these views when they are made: it looks for their columns in one database, and at once.
#[test]
fn a_view_can_read_what_is_made_later_or_in_another_database() -> Result<()> {
    let script = [
        ("CREATE TABLE a (x, y)", ""),
        ("CREATE TABLE b (x, z)", ""),
        ("INSERT INTO a VALUES (1, 2)", ""),
        ("INSERT INTO b VALUES (1, 3)", ""),
        ("CREATE TEMP VIEW t AS SELECT * FROM a JOIN b USING (x)", ""),
        ("SELECT * FROM t", "1|2|3"),
        ("SELECT name FROM pragma_table_info('t')", "'x' 'y' 'z'"),
        (
            "CREATE TEMP VIEW n AS SELECT * FROM main.a NATURAL JOIN main.b",
            "",
        ),
        ("SELECT * FROM n", "1|2|3"),
        ("SELECT name FROM pragma_table_info('n')", "'x' 'y' 'z'"),
        (
            "CREATE VIEW early AS SELECT * FROM later JOIN a USING (x)",
            "",
        ),
        ("CREATE TABLE later (x, q)", ""),
        ("INSERT INTO later VALUES (1, 9)", ""),
        ("SELECT * FROM early", "1|9|2"),
        ("SELECT name FROM pragma_table_info('early')", "'q' 'x' 'y'"),
        ("ATTACH ':memory:' AS m", ""),
        ("CREATE VIEW m.k AS SELECT * FROM p JOIN q USING (x)", ""),
        ("CREATE TABLE m.p (x, r)", ""),
        ("CREATE TABLE m.q (x, s)", ""),
        ("INSERT INTO m.p VALUES (1, 'r')", ""),
        ("INSERT INTO m.q VALUES (1, 's')", ""),
        ("SELECT * FROM k", "1|'r'|'s'"),
        ("DROP TABLE m.q", ""),
        ("CREATE TABLE m.q (x, s, t)", ""),
        ("INSERT INTO m.q VALUES (1, 's', 't')", ""),
        ("SELECT * FROM k", "1|'r'|'s'|'t'"),
        ("SELECT * FROM t JOIN k USING (x)", "1|2|3|'r'|'s'|'t'"),
    ];
    run(async { play(&connection().await?, &script).await })
}

/// Within a transaction, in a savepoint, and once more under the same name.
#[test]
fn a_view_with_a_join_is_made_and_taken_back() -> Result<()> {
    let script = [
        ("CREATE TABLE a (x, y)", ""),
        ("CREATE TABLE b (x, z)", ""),
        ("INSERT INTO a VALUES (1, 2)", ""),
        ("INSERT INTO b VALUES (1, 3)", ""),
        ("BEGIN", ""),
        ("CREATE VIEW \"The view\" AS SELECT * FROM a JOIN b USING (x)", ""),
        ("SELECT * FROM \"the VIEW\"", "1|2|3"),
        ("ROLLBACK", ""),
        ("SELECT name FROM sqlite_schema", "'a' 'b'"),
        ("CREATE VIEW \"The view\" AS SELECT z, x FROM a JOIN b USING (x)", ""),
        ("SELECT * FROM \"The view\"", "3|1"),
        ("BEGIN", ""),
        ("DROP VIEW \"The view\"", ""),
        ("SAVEPOINT s", ""),
        ("CREATE VIEW \"The view\" AS SELECT y FROM a JOIN b USING (x)", ""),
        ("SELECT * FROM \"The view\"", "2"),
        ("ROLLBACK TO s", ""),
        ("CREATE VIEW IF NOT EXISTS \"The view\" AS SELECT 'it''s using it' AS t, * FROM a NATURAL JOIN b", ""),
        ("CREATE VIEW IF NOT EXISTS \"The view\" AS SELECT * FROM a JOIN b USING (nothing_)", ""),
        ("COMMIT", ""),
        ("SELECT * FROM \"The view\"", "'it's using it'|1|2|3"),
        ("SELECT name FROM pragma_table_info('The view')", "'t' 'x' 'y' 'z'"),
        ("ALTER TABLE b ADD COLUMN w", ""),
        ("SELECT * FROM \"The view\"", "'it's using it'|1|2|3|NULL"),
        ("SELECT name FROM pragma_table_info('The view')", "'t' 'w' 'x' 'y' 'z'"),
    ];
    run(async { play(&connection().await?, &script).await })
}

/// The engine reads the row of a new view once, and passes over it the second time. That holds for one run of the statement only.
#[test]
fn the_same_statement_makes_a_view_again_and_others_see_it() -> Result<()> {
    run(async {
        let (_directory, path) = on_disk();
        let database = Builder::new_local(&path).build().await?;
        let (conn, other) = (database.connect()?, database.connect()?);
        for sql in [
            "CREATE TABLE a (x, y)",
            "CREATE TABLE b (x, z)",
            "INSERT INTO a VALUES (1, 2)",
            "INSERT INTO b VALUES (1, 3)",
        ] {
            conn.execute(sql, ()).await?;
        }
        let mut make = conn
            .prepare("CREATE VIEW v AS SELECT * FROM a JOIN b USING (x)")
            .await?;
        for _ in 0..3 {
            make.execute(()).await?;
            assert!(make.execute(()).await.is_err(), "it is there");
            for conn in [&conn, &other] {
                play(
                    conn,
                    &[
                        ("SELECT * FROM v", "1|2|3"),
                        ("SELECT name FROM pragma_table_info('v')", "'x' 'y' 'z'"),
                    ],
                )
                .await?;
            }
            // The table is another one for the other connection as well.
            conn.execute("DROP TABLE b", ()).await?;
            assert!(answer(&other, "SELECT * FROM v").await.is_err());
            for sql in ["CREATE TABLE b (w, x)", "INSERT INTO b VALUES (4, 1)"] {
                conn.execute(sql, ()).await?;
            }
            play(
                &other,
                &[
                    ("SELECT * FROM v", "1|2|4"),
                    ("SELECT name FROM pragma_table_info('v')", "'w' 'x' 'y'"),
                ],
            )
            .await?;
            for sql in [
                "DROP VIEW v",
                "DROP TABLE b",
                "CREATE TABLE b (x, z)",
                "INSERT INTO b VALUES (1, 3)",
            ] {
                conn.execute(sql, ()).await?;
            }
        }
        Ok(())
    })
}
