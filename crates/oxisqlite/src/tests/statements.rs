//! What the statements of one connection do to each other, and what a call leaves behind.

use crate::tests::support::{connection, ints, on_disk, one, play, run, run_in_tokio};
use crate::{Builder, Connection, Error, Result, Value};
use std::time::Duration;

async fn filled(conn: &Connection, rows: i64) -> Result<()> {
    conn.execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v)", ())
        .await?;
    conn.execute("CREATE TABLE other(id INTEGER PRIMARY KEY, v)", ())
        .await?;
    let sql = "INSERT INTO t(v) SELECT value * 2 FROM generate_series(1, ?1)";
    conn.execute(sql, [rows]).await?;
    Ok(())
}

/// Upstream #9296: the engine alone loses about half of the rows here, or panics.
#[test]
fn an_open_result_keeps_its_rows_while_the_connection_writes() -> Result<()> {
    run(async {
        for order in ["ASC", "DESC"] {
            let conn = connection().await?;
            filled(&conn, 2000).await?;
            let mut rows = conn
                .query(&format!("SELECT id FROM t ORDER BY id {order}"), ())
                .await?;
            let mut seen = Vec::new();
            while let Some(row) = rows.next().await? {
                let Value::Integer(id) = row.get_value(0)? else {
                    panic!("no number");
                };
                seen.push(id);
                conn.execute("INSERT INTO other(v) VALUES (?1)", [id])
                    .await?;
            }
            let mut wanted: Vec<i64> = (1..=2000).collect();
            if order == "DESC" {
                wanted.reverse();
            }
            assert_eq!(seen, wanted);
            assert_eq!(
                one(&conn, "SELECT count(*) FROM other").await?,
                Value::Integer(2000)
            );
        }
        Ok(())
    })
}

/// What the statement of an open result deletes or changes does not reach the rows that it still has to give.
#[test]
fn an_open_result_shows_the_table_as_it_was_when_the_change_came() -> Result<()> {
    run(async {
        let conn = connection().await?;
        filled(&conn, 500).await?;
        let mut rows = conn.query("SELECT id FROM t ORDER BY id", ()).await?;
        rows.next().await?;
        conn.execute("DELETE FROM t WHERE id > 100", ()).await?;
        let mut count = 1;
        while rows.next().await?.is_some() {
            count += 1;
        }
        assert_eq!(count, 500);
        assert_eq!(
            one(&conn, "SELECT count(*) FROM t").await?,
            Value::Integer(100)
        );
        Ok(())
    })
}

/// Upstream #11276: a table-valued pragma that is still open makes the next change of the schema panic.
#[test]
fn the_schema_changes_while_a_pragma_is_open() -> Result<()> {
    run(async {
        let conn = connection().await?;
        conn.execute("CREATE TABLE t(a, b, c)", ()).await?;
        conn.execute("BEGIN", ()).await?;
        let mut rows = conn
            .query("SELECT name FROM pragma_table_info('t')", ())
            .await?;
        assert!(rows.next().await?.is_some());
        conn.execute("CREATE TABLE u(b)", ()).await?;
        conn.execute("COMMIT", ()).await?;
        assert!(rows.next().await?.is_some());
        assert!(rows.next().await?.is_some());
        assert!(rows.next().await?.is_none());
        assert_eq!(ints(&conn, "SELECT count(*) FROM u").await?, [0]);
        Ok(())
    })
}

/// A result without end stays open beside a change, and is an error only where it stands in the way.
#[test]
fn a_result_without_tables_stays_open_beside_a_change() -> Result<()> {
    run(async {
        let conn = connection().await?;
        filled(&conn, 1).await?;
        let endless =
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT i FROM n";
        let mut numbers = conn.query(endless, ()).await?;
        for wanted in 1..=100 {
            let row = numbers.next().await?.expect("no end");
            assert_eq!(row.get_value(0)?, Value::Integer(wanted));
            conn.execute("INSERT INTO other(v) VALUES (?1)", [wanted])
                .await?;
        }
        assert_eq!(
            one(&conn, "SELECT sum(v) FROM other").await?,
            Value::Integer(5050)
        );
        Ok(())
    })
}

/// Programs send these to every database that they open, also to one that has nothing in it yet.
#[test]
fn a_database_without_a_table_takes_what_looks_after_it() -> Result<()> {
    run(async {
        for in_a_file in [true, false] {
            let (_dir, path) = on_disk();
            let path = if in_a_file { &path } else { ":memory:" };
            let script = [
                ("VACUUM", ""),
                ("VACUUM main", ""),
                ("REINDEX", ""),
                ("PRAGMA integrity_check", "'ok'"),
                ("PRAGMA wal_checkpoint(TRUNCATE)", "0|0|0"),
                ("PRAGMA page_count", "0"),
                ("ANALYZE", ""),
                ("CREATE TABLE t (a UNIQUE)", ""),
                ("INSERT INTO t VALUES (1)", ""),
                ("VACUUM", ""),
                ("SELECT a FROM t", "1"),
            ];
            for sql in script {
                // Each one meets a database that nobody has looked at.
                let conn = Builder::new_local(path).build().await?.connect()?;
                if in_a_file || !sql.0.contains(" t") {
                    play(&conn, &[sql]).await?;
                }
            }
        }
        Ok(())
    })
}

/// The engine never sees the text of these.
#[test]
fn a_pragma_that_the_engine_does_not_see() -> Result<()> {
    run(async {
        let conn = connection().await?;
        let right = [
            "PRAGMA nobody_knows_it",
            "PRAGMA main.nobody_knows_it = -1",
            "PRAGMA \"nobody knows it\"(on)",
            "PRAGMA temp.[nobody knows it] = 'x';",
            "PRAGMA auto_vacuum = 0",
            "PRAGMA encoding = 'UTF-8'",
            "PRAGMA recursive_triggers = off",
        ];
        for only_reads in ["off", "on"] {
            conn.execute(&format!("PRAGMA query_only = {only_reads}"), ())
                .await?;
            for sql in right {
                play(&conn, &[(sql, "")]).await?;
                assert_eq!(conn.execute(sql, ()).await?, 0, "{sql}");
            }
        }
        for wrong in [
            "PRAGMA",
            "PRAGMA main. = 1",
            "PRAGMA nobody_knows_it(1, 2)",
            "PRAGMA nobody_knows_it = ?1",
            "PRAGMA journal_mode wal",
            "PRAGMA journal_mode = = wal",
            "PRAGMA auto_vacuum = 1 + 1",
            "PRAGMA encoding(",
            "PRAGMA nowhere.nobody_knows_it",
            "PRAGMA nowhere.journal_mode",
            "PRAGMA nowhere.locking_mode",
            "PRAGMA nowhere.user_version = '7'",
            "PRAGMA data_version",
        ] {
            assert!(conn.query(wrong, ()).await.is_err(), "{wrong}");
            assert!(conn.execute(wrong, ()).await.is_err(), "{wrong}");
        }
        let answers = [
            ("PRAGMA query_only = off", ""),
            ("PRAGMA mmap_size = 268435456", "0"),
            ("PRAGMA mmap_size", "0"),
            ("PRAGMA journal_size_limit", "-1"),
            ("PRAGMA main.recursive_triggers", "0"),
            ("PRAGMA user_version = '7'", ""),
            ("PRAGMA user_version", "7"),
            ("PRAGMA main.application_id('0x47504B47')", ""),
            ("PRAGMA application_id", "1196444487"),
            ("PRAGMA cache_size = \"-4000\"", ""),
            ("PRAGMA cache_size", "-4000"),
            ("PRAGMA temp.journal_mode", "'memory'"),
        ];
        play(&conn, &answers).await
    })
}

#[test]
fn a_dropped_result_ends_its_statement() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let conn = Builder::new_local(&path).build().await?.connect()?;
        filled(&conn, 100).await?;
        let mut rows = conn.query("SELECT id FROM t", ()).await?;
        rows.next().await?;
        drop(rows);
        conn.execute("DROP TABLE t", ()).await?;
        conn.execute("VACUUM", ()).await?;
        // The change was complete before its first row came.
        let mut rows = conn
            .query("INSERT INTO other(v) VALUES (1), (2), (3) RETURNING id", ())
            .await?;
        rows.next().await?;
        drop(rows);
        assert_eq!(
            one(&conn, "SELECT count(*) FROM other").await?,
            Value::Integer(3)
        );
        // Without a row it has not even begun.
        drop(
            conn.query("INSERT INTO other(v) VALUES (4) RETURNING id", ())
                .await?,
        );
        assert_eq!(
            one(&conn, "SELECT count(*) FROM other").await?,
            Value::Integer(3)
        );
        Ok(())
    })
}

/// The second run of a statement begins anew, and the rest of the first one is still there for its reader.
#[test]
fn a_statement_can_run_again_while_its_result_is_open() -> Result<()> {
    run(async {
        let conn = connection().await?;
        filled(&conn, 5).await?;
        let mut stmt = conn
            .prepare("SELECT id FROM t WHERE id >= ?1 ORDER BY id")
            .await?;
        let mut first = stmt.query([1i64]).await?;
        first.next().await?;
        let mut second = stmt.query([4i64]).await?;
        let mut got = Vec::new();
        while let Some(row) = second.next().await? {
            got.push(row.get_value(0)?);
        }
        assert_eq!(got, [Value::Integer(4), Value::Integer(5)]);
        got.clear();
        while let Some(row) = first.next().await? {
            got.push(row.get_value(0)?);
        }
        assert_eq!(got, [2, 3, 4, 5].map(Value::Integer));
        Ok(())
    })
}

#[test]
fn copies_of_a_result_share_its_rows() -> Result<()> {
    run(async {
        let conn = connection().await?;
        filled(&conn, 4).await?;
        let mut one = conn.query("SELECT id FROM t ORDER BY id", ()).await?;
        let mut two = one.clone();
        let mut got = Vec::new();
        while let Some(row) = one.next().await? {
            got.push(row.get_value(0)?);
            if let Some(row) = two.next().await? {
                got.push(row.get_value(0)?);
            }
        }
        assert_eq!(got, [1, 2, 3, 4].map(Value::Integer));
        Ok(())
    })
}

#[test]
fn an_error_of_a_result_that_was_read_ahead_comes_in_its_turn() -> Result<()> {
    run(async {
        let conn = connection().await?;
        filled(&conn, 3).await?;
        let sql = "SELECT CASE WHEN id = 3 THEN abs(-9223372036854775807 - 1) ELSE id END FROM t ORDER BY id";
        let mut rows = conn.query(sql, ()).await?;
        assert_eq!(
            rows.next().await?.expect("a row").get_value(0)?,
            Value::Integer(1)
        );
        conn.execute("INSERT INTO other(v) VALUES (1)", ()).await?;
        assert_eq!(
            rows.next().await?.expect("a row").get_value(0)?,
            Value::Integer(2)
        );
        let error = rows.next().await.expect_err("an overflow");
        assert!(error.to_string().contains("integer overflow"), "{error}");
        assert!(rows.next().await?.is_none());
        Ok(())
    })
}

#[test]
fn one_text_is_one_statement() -> Result<()> {
    run(async {
        let conn = connection().await?;
        for sql in [
            "SELECT 1; SELECT 2",
            "CREATE TABLE a(x); CREATE TABLE b(x);",
            "BEGIN;BEGIN",
        ] {
            let error = conn.execute(sql, ()).await.expect_err(sql);
            assert!(
                error.to_string().contains("more than one statement"),
                "{error}"
            );
        }
        assert_eq!(
            ints(&conn, "SELECT count(*) FROM sqlite_schema").await?,
            [0]
        );
        assert!(!conn.in_transaction());
        assert_eq!(conn.execute("SELECT 1; -- one ; two\n ;", ()).await?, 2);
        for nothing in ["", " \n", ";", "-- nothing", "/* nothing */ ;"] {
            assert_eq!(conn.execute(nothing, ()).await?, 0, "{nothing:?}");
            assert!(conn.query(nothing, ()).await?.next().await?.is_none());
            assert!(conn.prepare(nothing).await?.columns().is_empty());
        }
        Ok(())
    })
}

/// The engine acts on such a statement while it compiles it, and only then.
#[test]
fn a_prepared_pragma_acts_each_time() -> Result<()> {
    run(async {
        let conn = connection().await?;
        let mut on = conn.prepare("PRAGMA foreign_keys = ON").await?;
        let mut off = conn.prepare("PRAGMA foreign_keys = OFF").await?;
        for _ in 0..3 {
            on.execute(()).await?;
            assert_eq!(one(&conn, "PRAGMA foreign_keys").await?, Value::Integer(1));
            off.execute(()).await?;
            assert_eq!(one(&conn, "PRAGMA foreign_keys").await?, Value::Integer(0));
        }
        Ok(())
    })
}

#[test]
fn the_number_of_changed_rows_is_that_of_the_last_change() -> Result<()> {
    run(async {
        let conn = connection().await?;
        filled(&conn, 10).await?;
        assert_eq!(conn.changes()?, 10);
        assert_eq!(
            one(&conn, "SELECT count(*) FROM t").await?,
            Value::Integer(10)
        );
        assert_eq!(conn.changes()?, 10);
        conn.execute("UPDATE t SET v = 0 WHERE id > 4", ()).await?;
        assert_eq!(conn.changes()?, 6);
        conn.execute("DELETE FROM t WHERE id > 100", ()).await?;
        assert_eq!(conn.changes()?, 0);
        conn.execute("DELETE FROM t WHERE id = 1", ()).await?;
        assert_eq!(conn.changes()?, 1);
        for sql in [
            "CREATE TABLE x(a)",
            "CREATE INDEX xi ON x(a)",
            "DROP TABLE x",
        ] {
            conn.execute(sql, ()).await?;
            assert_eq!(conn.changes()?, 0, "{sql}");
        }
        conn.execute("DELETE FROM t WHERE id = 2", ()).await?;
        for sql in ["BEGIN", "COMMIT", "BEGIN", "ROLLBACK"] {
            conn.execute(sql, ()).await?;
            assert_eq!(conn.changes()?, 0, "{sql}");
        }
        let mut stmt = conn.prepare("DELETE FROM t WHERE id < ?1").await?;
        assert_eq!(stmt.run([5i64]).await?, 2);
        assert_eq!(stmt.run([5i64]).await?, 0);
        assert_eq!(conn.prepare("SELECT 1").await?.run(()).await?, 0);
        Ok(())
    })
}

#[test]
fn parameters_that_are_not_given() -> Result<()> {
    run(async {
        let conn = connection().await?;
        filled(&conn, 0).await?;
        let mut stmt = conn.prepare("INSERT INTO other(v) VALUES (?1)").await?;
        stmt.execute([7i64]).await?;
        stmt.execute(()).await?;
        stmt.run(()).await?;
        // More than the statement has are ignored.
        stmt.execute([8i64, 9]).await?;
        let mut rows = conn.query("SELECT v FROM other ORDER BY id", ()).await?;
        let mut got = Vec::new();
        while let Some(row) = rows.next().await? {
            got.push(row.get_value(0)?);
        }
        let seven = Value::Integer(7);
        assert_eq!(got, [seven.clone(), seven, Value::Null, Value::Integer(8)]);
        // They survive a change of the schema by somebody else.
        stmt.execute([5i64]).await?;
        conn.execute("CREATE TABLE more(a)", ()).await?;
        stmt.execute(()).await?;
        assert_eq!(
            ints(&conn, "SELECT v FROM other ORDER BY id DESC LIMIT 2").await?,
            [5, 5]
        );
        Ok(())
    })
}

#[test]
fn a_row_has_only_its_columns() -> Result<()> {
    run(async {
        let conn = connection().await?;
        let row = conn
            .query("SELECT 1, 'zwei'", ())
            .await?
            .next()
            .await?
            .expect("a row");
        assert_eq!(row.column_count(), 2);
        assert_eq!(row.get_value(1)?, Value::Text("zwei".into()));
        assert!(matches!(
            row.get_value(2),
            Err(Error::SqlExecutionFailure(_))
        ));
        assert!(row.get_value(usize::MAX).is_err());
        Ok(())
    })
}

#[test]
fn columns_follow_the_schema() -> Result<()> {
    run(async {
        let conn = connection().await?;
        conn.execute("CREATE TABLE c(a INTEGER, b TEXT)", ())
            .await?;
        let mut stmt = conn.prepare("SELECT * FROM c").await?;
        let names = |stmt: &crate::Statement| -> Vec<String> {
            stmt.columns().iter().map(|c| c.name().to_owned()).collect()
        };
        assert_eq!(names(&stmt), ["a", "b"]);
        assert_eq!(stmt.columns()[1].decl_type(), Some("TEXT"));
        conn.execute("ALTER TABLE c ADD COLUMN extra", ()).await?;
        conn.execute("INSERT INTO c VALUES (1, 'x', 2)", ()).await?;
        let row = stmt.query(()).await?.next().await?.expect("a row");
        assert_eq!(row.column_count(), 3);
        assert_eq!(names(&stmt), ["a", "b", "extra"]);
        Ok(())
    })
}

#[test]
fn a_transaction_is_taken_back_at_once() -> Result<()> {
    let (_dir, path) = on_disk();
    let conn = run(async {
        let conn = Builder::new_local(&path).build().await?.connect()?;
        filled(&conn, 3).await?;
        conn.execute("BEGIN", ()).await?;
        assert!(conn.in_transaction());
        conn.execute("DELETE FROM t", ()).await?;
        let mut rows = conn.query("SELECT id FROM other", ()).await?;
        rows.next().await?;
        Ok::<_, Error>(conn)
    })?;
    // Outside of every task, as a destructor would do it.
    conn.roll_back_now()?;
    conn.roll_back_now()?;
    assert!(!conn.in_transaction());
    assert_eq!(run(ints(&conn, "SELECT count(*) FROM t"))?, [3]);
    Ok(())
}

/// A call that is given up while it waits for the lock of another connection has not done anything, and holds nothing.
#[test]
fn a_call_that_is_given_up_leaves_nothing_behind() -> Result<()> {
    let (_dir, path) = on_disk();
    run_in_tokio(async {
        let database = Builder::new_local(&path).build().await?;
        let (writer, waiter) = (database.connect()?, database.connect()?);
        filled(&writer, 0).await?;
        waiter.set_busy_timeout(Duration::from_secs(60))?;
        for step in 1..=3 {
            writer.execute("BEGIN IMMEDIATE", ()).await?;
            writer
                .execute("INSERT INTO other(v) VALUES (0)", ())
                .await?;
            for sql in [
                "INSERT INTO other(v) VALUES (1)",
                "BEGIN IMMEDIATE",
                "DELETE FROM other",
            ] {
                let call = waiter.execute(sql, ());
                let limited = tokio::time::timeout(Duration::from_millis(20), call).await;
                assert!(limited.is_err(), "{sql} did not wait");
                assert!(!waiter.in_transaction());
            }
            writer.execute("COMMIT", ()).await?;
            // The connection works, sees the change, and can write.
            assert_eq!(
                ints(&waiter, "SELECT count(*), sum(v) FROM other").await?,
                [step * 2 - 1]
            );
            waiter
                .execute("INSERT INTO other(v) VALUES (2)", ())
                .await?;
        }
        Ok(())
    })
}

/// Without a time to wait the error comes at once, and names what is the matter in the words of SQLite and of the engine.
#[test]
fn a_database_that_somebody_writes_is_locked() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let database = Builder::new_local(&path).build().await?;
        let (writer, other) = (database.connect()?, database.connect()?);
        filled(&writer, 3).await?;
        writer.execute("BEGIN IMMEDIATE", ()).await?;
        let error = other
            .execute("DELETE FROM t", ())
            .await
            .expect_err("it is locked");
        let text = error.to_string();
        assert!(
            text.contains("database is locked") && text.contains("Database is busy"),
            "{text}"
        );
        // Reading goes on.
        assert_eq!(ints(&other, "SELECT count(*) FROM t").await?, [3]);
        other.execute("PRAGMA busy_timeout = 50", ()).await?;
        let begin = std::time::Instant::now();
        assert!(other.execute("DELETE FROM t", ()).await.is_err());
        assert!(begin.elapsed() >= Duration::from_millis(50));
        writer.execute("ROLLBACK", ()).await?;
        other.execute("DELETE FROM t", ()).await?;
        assert_eq!(other.changes()?, 3);
        Ok(())
    })
}

/// A snapshot that is out of date cannot be written on; that is the lock error, too, and no waiting helps.
#[test]
fn a_transaction_that_has_read_before_another_wrote_cannot_write() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let database = Builder::new_local(&path).build().await?;
        let (one, two) = (database.connect()?, database.connect()?);
        filled(&one, 3).await?;
        two.set_busy_timeout(Duration::from_secs(60))?;
        two.execute("BEGIN", ()).await?;
        assert_eq!(ints(&two, "SELECT count(*) FROM t").await?, [3]);
        one.execute("DELETE FROM t WHERE id = 1", ()).await?;
        assert_eq!(ints(&two, "SELECT count(*) FROM t").await?, [3]);
        let error = two
            .execute("DELETE FROM t WHERE id = 2", ())
            .await
            .expect_err("out of date");
        assert!(error.to_string().contains("database is locked"), "{error}");
        two.execute("ROLLBACK", ()).await?;
        two.execute("DELETE FROM t WHERE id = 2", ()).await?;
        assert_eq!(ints(&one, "SELECT id FROM t").await?, [3]);
        Ok(())
    })
}

/// Many tasks, one connection: every statement runs whole, in some order.
#[test]
fn tasks_share_a_connection() -> Result<()> {
    run_in_tokio(async {
        let conn = connection().await?;
        filled(&conn, 200).await?;
        let tasks: Vec<_> = (0..16)
            .map(|task| {
                let conn = conn.clone();
                tokio::spawn(async move {
                    for i in 0..50i64 {
                        conn.execute("INSERT INTO other(v) VALUES (?1)", [task * 1000 + i])
                            .await?;
                        let mut rows = conn.query("SELECT id FROM t ORDER BY id", ()).await?;
                        let mut count = 0;
                        while rows.next().await?.is_some() {
                            count += 1;
                        }
                        assert_eq!(count, 200);
                    }
                    Ok::<_, Error>(())
                })
            })
            .collect();
        for task in tasks {
            task.await.expect("no panic")?;
        }
        let sql = "SELECT count(*), count(DISTINCT v) FROM other";
        assert_eq!(ints(&conn, sql).await?, [800]);
        Ok(())
    })
}

/// #12546: two connections that write the first table of a new database at the same time made the engine panic.
#[test]
fn many_connections_begin_a_new_database_together() -> Result<()> {
    run_in_tokio(async {
        for round in 0..40 {
            let (_dir, path) = on_disk();
            let path = if round % 4 == 0 {
                ":memory:".to_owned()
            } else {
                path
            };
            let database = Builder::new_local(&path).build().await?;
            let tasks: Vec<_> = (0..8)
                .map(|_| {
                    let database = database.clone();
                    tokio::spawn(async move {
                        let conn = database.connect()?;
                        conn.set_busy_timeout(Duration::from_secs(20))?;
                        conn.execute("CREATE TABLE IF NOT EXISTS t(v)", ()).await?;
                        conn.execute("INSERT INTO t VALUES (1)", ()).await?;
                        Ok::<_, Error>(())
                    })
                })
                .collect();
            for task in tasks {
                task.await.expect("no panic")?;
            }
            assert_eq!(
                ints(&database.connect()?, "SELECT count(*) FROM t").await?,
                [8]
            );
        }
        Ok(())
    })
}

/// `CREATE TABLE IF NOT EXISTS` for a table that is there does nothing, and waits for nobody. Whether it is there is a
/// question of the moment when the statement runs.
#[test]
fn what_is_there_already_is_not_created() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let database = Builder::new_local(&path).build().await?;
        let (conn, writer) = (database.connect()?, database.connect()?);
        conn.execute("ATTACH ':memory:' AS a", ()).await?;
        let all = [
            ("CREATE TABLE IF NOT EXISTS x(v)", "DROP TABLE x"),
            ("CREATE TEMP TABLE IF NOT EXISTS y(v)", "DROP TABLE temp.y"),
            ("CREATE TABLE IF NOT EXISTS a.z(v)", "DROP TABLE a.z"),
            ("CREATE VIEW IF NOT EXISTS w AS SELECT 1", "DROP VIEW w"),
            (
                "CREATE TRIGGER IF NOT EXISTS r AFTER INSERT ON t BEGIN SELECT 1; END",
                "DROP TRIGGER r",
            ),
            ("CREATE INDEX IF NOT EXISTS i ON t(v)", "DROP INDEX i"),
        ];
        conn.execute("CREATE TABLE t(v)", ()).await?;
        for (create, drop) in all {
            let mut create = conn.prepare(create).await?;
            for _ in 0..2 {
                create.execute(()).await?;
                writer.execute("BEGIN IMMEDIATE", ()).await?;
                let begin = std::time::Instant::now();
                create.execute(()).await?;
                assert!(begin.elapsed() < Duration::from_secs(1));
                writer.execute("COMMIT", ()).await?;
                // An error if there were nothing to drop.
                conn.execute(drop, ()).await?;
            }
        }
        // The same, when somebody else has dropped it.
        let mut create = conn.prepare("CREATE TABLE IF NOT EXISTS x(v)").await?;
        for _ in 0..3 {
            create.execute(()).await?;
            create.execute(()).await?;
            writer.execute("DROP TABLE x", ()).await?;
        }
        // And explained it stays an explanation.
        let explained = "EXPLAIN CREATE TABLE IF NOT EXISTS t(v)";
        assert!(conn.query(explained, ()).await?.next().await?.is_some());
        Ok(())
    })
}

/// The engine makes a table of its own beside each one with AUTOINCREMENT. Nobody else needs to know.
#[test]
fn the_engine_leaves_no_table_of_its_own() -> Result<()> {
    let (dir, path) = on_disk();
    run(async {
        let conn = Builder::new_local(&path).build().await?.connect()?;
        let table = "(id INTEGER PRIMARY KEY AUTOINCREMENT, a)";
        conn.execute("ATTACH ':memory:' AS other", ()).await?;
        conn.execute("BEGIN", ()).await?;
        conn.execute(&format!("CREATE TABLE gone{table}"), ())
            .await?;
        conn.execute("ROLLBACK", ()).await?;
        for (name, schema) in [
            ("t", "sqlite_schema"),
            ("temp.t2", "sqlite_temp_schema"),
            ("other.t3", "other.sqlite_schema"),
        ] {
            conn.execute(&format!("CREATE TABLE {name}{table}"), ())
                .await?;
            let sql =
                format!("SELECT group_concat(name) FROM (SELECT name FROM {schema} ORDER BY name)");
            let expected = format!(
                "sqlite_sequence,{}",
                name.rsplit('.').next().expect("a name")
            );
            assert_eq!(one(&conn, &sql).await?, Value::Text(expected), "{name}");
            let mut last = 0;
            for sql in [
                format!("INSERT INTO {name}(a) VALUES (1), (2), (3) RETURNING id"),
                format!("DELETE FROM {name}"),
                format!("INSERT INTO {name}(a) VALUES (4) RETURNING id"),
            ] {
                let mut rows = conn.query(&sql, ()).await?;
                while let Some(row) = rows.next().await? {
                    last += 1;
                    assert_eq!(row.get_value(0)?, Value::Integer(last), "{name}");
                }
            }
            assert_eq!(last, 4);
        }
        conn.execute("VACUUM", ()).await?;
        conn.execute("ALTER TABLE t RENAME TO t4", ()).await?;
        drop(conn);
        let database = Builder::new_local(&path).build().await?;
        let conn = database.connect()?;
        let names = "SELECT group_concat(name) FROM (SELECT name FROM sqlite_schema ORDER BY name)";
        assert_eq!(
            one(&conn, names).await?,
            Value::Text("sqlite_sequence,t4".into())
        );
        let insert = "INSERT INTO t4(a) VALUES (5) RETURNING id";
        assert_eq!(one(&conn, insert).await?, Value::Integer(5));
        // Both changes are in one transaction, if there is one.
        conn.execute("BEGIN", ()).await?;
        conn.execute(&format!("CREATE TABLE t5{table}"), ()).await?;
        conn.execute("COMMIT", ()).await?;
        assert_eq!(
            one(&conn, names).await?,
            Value::Text("sqlite_sequence,t4,t5".into())
        );
        conn.execute("INSERT INTO t5(a) VALUES (1), (2)", ())
            .await?;
        // The copy has none, either, and goes on counting where the original is.
        let copy = dir.path().join("copy.db");
        let copy = copy.to_str().expect("a path in UTF-8");
        // An open result is no hindrance.
        let mut open = conn.query("SELECT id FROM t4", ()).await?;
        assert!(open.next().await?.is_some());
        conn.execute(&format!("VACUUM INTO '{copy}'"), ()).await?;
        assert!(open.next().await?.is_some());
        for at in [&conn, &Builder::new_local(copy).build().await?.connect()?] {
            assert_eq!(
                one(at, names).await?,
                Value::Text("sqlite_sequence,t4,t5".into())
            );
            assert_eq!(
                one(at, "INSERT INTO t5(a) VALUES (3) RETURNING id").await?,
                Value::Integer(3)
            );
            assert_eq!(one(at, insert).await?, Value::Integer(6));
        }
        // Another connection of the same database knows of it, too.
        let other = database.connect()?;
        conn.execute("VACUUM", ()).await?;
        assert_eq!(
            one(&other, names).await?,
            Value::Text("sqlite_sequence,t4,t5".into())
        );
        assert_eq!(one(&other, insert).await?, Value::Integer(7));
        conn.execute("DROP TABLE t4", ()).await?;
        assert_eq!(
            one(&conn, "SELECT count(*) FROM sqlite_sequence").await?,
            Value::Integer(1)
        );
        assert_eq!(
            one(&conn, "PRAGMA integrity_check").await?,
            Value::Text("ok".into())
        );
        Ok(())
    })
}

/// The engine cannot change the schema of such a database, and would leave a transaction open.
#[test]
fn an_attached_database_whose_name_needs_quotes_keeps_its_schema() -> Result<()> {
    let (dir, path) = on_disk();
    run(async {
        let conn = Builder::new_local(&path).build().await?.connect()?;
        filled(&conn, 2).await?;
        for (i, name) in ["other one", "order", "1st", "a\"b", "main.sqlite_schema --"]
            .iter()
            .enumerate()
        {
            let file = dir.path().join(format!("{i}.db"));
            let file = file.to_str().expect("a path in UTF-8");
            let other = Builder::new_local(file).build().await?.connect()?;
            other.execute("CREATE TABLE u(a)", ()).await?;
            let quoted = format!("\"{}\"", name.replace('"', "\"\""));
            conn.execute(&format!("ATTACH '{file}' AS {quoted}"), ())
                .await?;
            for sql in [
                format!("CREATE TABLE {quoted}.v(a)"),
                format!("CREATE INDEX {quoted}.i ON u(a)"),
                format!("CREATE VIEW {quoted}.w AS SELECT 1"),
            ] {
                let error = conn.execute(&sql, ()).await.expect_err(&sql).to_string();
                assert!(
                    error.contains(&format!("the schema of \"{name}\"")),
                    "{sql}: {error}"
                );
                assert!(!conn.in_transaction(), "{sql}");
            }
            conn.execute("INSERT INTO t(v) VALUES (1)", ()).await?;
            conn.execute(&format!("INSERT INTO {quoted}.u VALUES (?1)"), [i as i64])
                .await?;
            assert_eq!(ints(&other, "SELECT a FROM u").await?, [i as i64]);
            assert_eq!(
                ints(&other, "SELECT count(*) FROM sqlite_schema").await?,
                [1]
            );
        }
        let second = Builder::new_local(&path).build().await?.connect()?;
        assert_eq!(ints(&second, "SELECT count(*) FROM t").await?, [7]);
        Ok(())
    })
}

#[test]
fn what_is_explained_is_not_done() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let database = Builder::new_local(&path).build().await?;
        let (conn, writer) = (database.connect()?, database.connect()?);
        filled(&conn, 3).await?;
        writer.execute("BEGIN IMMEDIATE", ()).await?;
        for sql in ["EXPLAIN DELETE FROM t", "EXPLAIN QUERY PLAN DELETE FROM t"] {
            let mut rows = conn.query(sql, ()).await?;
            while rows.next().await?.is_some() {}
        }
        writer.execute("COMMIT", ()).await?;
        assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [3]);
        assert_eq!(conn.changes()?, 3);
        Ok(())
    })
}

/// Forms of names that SQLite knows and the engine does not.
#[test]
fn names_of_parameters() -> Result<()> {
    run(async {
        let conn = connection().await?;
        let row = conn
            .query("SELECT #id, :1, '#id :1'", [("#id", 5i64), (":1", 6)])
            .await?;
        let row = { row }.next().await?.expect("a row");
        assert_eq!(row.get_value(0)?, Value::Integer(5));
        assert_eq!(row.get_value(1)?, Value::Integer(6));
        assert_eq!(row.get_value(2)?, Value::Text("#id :1".into()));
        assert!(conn.query("SELECT #id", [("id", 5i64)]).await.is_err());
        Ok(())
    })
}

/// Everything that a program hands to its runtime has to be `Send`.
#[test]
fn futures_can_move_between_threads() {
    fn moves<T: Send>(value: T) -> T {
        value
    }
    let conn = run(connection()).expect("a connection");
    let mut stmt = run(conn.prepare("SELECT 1")).expect("a statement");
    drop(moves(Builder::new_local(":memory:").build()));
    drop(moves(conn.execute("SELECT 1", ())));
    drop(moves(conn.query("SELECT 1", ())));
    drop(moves(stmt.execute(())));
    let mut rows = run(stmt.query(())).expect("rows");
    drop(moves(rows.next()));
}

/// A temporary table is no change of the file, though the engine says so.
#[test]
fn temporary_tables_belong_to_the_connection() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        filled(&Builder::new_local(&path).build().await?.connect()?, 3).await?;
        let conn = Builder::new_local(&path).build().await?.connect()?;
        for sql in [
            "CREATE TEMP TABLE mine(a UNIQUE)",
            "INSERT INTO mine SELECT id FROM t",
            "CREATE TEMP TABLE copy AS SELECT * FROM t",
            "CREATE INDEX temp.i ON copy(v)",
            "CREATE TEMP VIEW w AS SELECT v FROM t",
            "CREATE TEMP TRIGGER r AFTER INSERT ON mine BEGIN DELETE FROM copy; END",
            "ALTER TABLE mine ADD COLUMN b",
            "INSERT INTO mine VALUES (4, 5)",
            "DROP TRIGGER r",
            "DROP VIEW w",
            "DROP TABLE copy",
        ] {
            let stmt = conn.prepare(sql).await?;
            assert!(!stmt.inner.facts().changes.contains(&0), "{sql}");
            conn.execute(sql, ()).await?;
            assert!(
                !std::path::Path::new(&format!("{path}-wal")).exists(),
                "{sql}"
            );
        }
        assert_eq!(ints(&conn, "SELECT count(*) FROM mine").await?, [4]);
        // These do change it.
        for sql in [
            "CREATE TEMP TRIGGER r AFTER INSERT ON mine BEGIN DELETE FROM t; END",
            "INSERT INTO mine VALUES (5, 6)",
        ] {
            conn.execute(sql, ()).await?;
        }
        assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [0]);
        Ok(())
    })
}

/// Written down from SQLite 3.54: whatever goes wrong in a statement, the transaction around it goes on.
#[test]
fn an_error_ends_the_statement_and_not_the_transaction() -> Result<()> {
    const SMALLEST: &str = "-9223372036854775807 - 1";
    let failing = [
        format!("SELECT abs({SMALLEST})"),
        "SELECT json('{x')".into(),
        "SELECT json_extract('{x', '$.a')".into(),
        "SELECT sum(v) FROM (SELECT 9223372036854775807 v UNION ALL SELECT 1)".into(),
        "SELECT value FROM json_each('{x')".into(),
        "SELECT 1 LIKE 2 ESCAPE 'ab'".into(),
        "SELECT nix FROM t".into(),
        "SELECT * FROM nix".into(),
        format!("INSERT INTO t SELECT abs({SMALLEST})"),
        "INSERT INTO t VALUES (json('{x'))".into(),
        "INSERT INTO t SELECT value FROM json_each('[1,2,x]')".into(),
        "INSERT INTO t VALUES ((SELECT sum(v) FROM (SELECT 9223372036854775807 v UNION ALL SELECT 1)))".into(),
        format!("UPDATE t SET v = abs({SMALLEST})"),
        "DELETE FROM t WHERE abs(-9223372036854775807 - v) > 0".into(),
        "INSERT INTO t VALUES (1)".into(),
        "INSERT INTO small VALUES (5)".into(),
        "INSERT INTO strict VALUES ('x')".into(),
        "INSERT INTO numbered VALUES ('x')".into(),
        "CREATE TABLE t(a)".into(),
        "BEGIN".into(),
        "ROLLBACK TO nix".into(),
        "RELEASE nix".into(),
    ];
    run(async {
        let conn = connection().await?;
        conn.execute("CREATE TABLE t(v PRIMARY KEY)", ()).await?;
        conn.execute("CREATE TABLE small(v CHECK (v < 3))", ())
            .await?;
        conn.execute("CREATE TABLE strict(v INTEGER) STRICT", ())
            .await?;
        conn.execute("CREATE TABLE numbered(id INTEGER PRIMARY KEY)", ())
            .await?;
        let sql = "SELECT v FROM t ORDER BY v";
        for failing in &failing {
            for first in [false, true] {
                conn.execute("DELETE FROM t", ()).await?;
                conn.execute("INSERT INTO t VALUES (1)", ()).await?;
                conn.execute("BEGIN", ()).await?;
                if !first {
                    conn.execute("INSERT INTO t VALUES (2)", ()).await?;
                }
                assert!(conn.execute(failing, ()).await.is_err(), "{failing}");
                assert!(conn.in_transaction(), "{failing}");
                conn.execute("INSERT INTO t VALUES (3)", ()).await?;
                conn.execute("COMMIT", ()).await?;
                let left: &[i64] = if first { &[1, 3] } else { &[1, 2, 3] };
                assert_eq!(ints(&conn, sql).await?, left, "{failing}");
            }
        }
        // A statement that was compiled before the schema has changed, with a value from its first run.
        let mut insert = conn
            .prepare("INSERT INTO t VALUES (json(?1) || ?2)")
            .await?;
        insert.execute(("[4]", "a")).await?;
        conn.execute("BEGIN", ()).await?;
        conn.execute("CREATE TABLE later(v)", ()).await?;
        assert!(insert.execute(["{x"]).await.is_err());
        insert.execute(["[5]"]).await?;
        conn.execute("COMMIT", ()).await?;
        let sql = "SELECT count(*) FROM later UNION ALL SELECT count(*) FROM t WHERE v IN ('[4]a', '[5]a')";
        assert_eq!(ints(&conn, sql).await?, [0, 2]);
        Ok(())
    })
}
