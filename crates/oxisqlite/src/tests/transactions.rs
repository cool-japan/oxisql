//! What a transaction costs beside its statements, and that nothing is kept that it has changed.

use crate::link::fault::take_work;
use crate::tests::support::{answer, connection, each, on_disk, play, run};
use crate::{Builder, Result};

/// A program with a hundred tables that writes each row in a transaction of its own, with statements that it keeps or makes
/// anew. Counted, not timed: once, each of these transactions looked at all indexes four times.
#[test]
fn a_transaction_does_not_compile_or_look_again() -> Result<()> {
    run(async {
        let conn = connection().await?;
        each(
            &conn,
            "CREATE TABLE t (id INTEGER PRIMARY KEY, a, b);
            CREATE INDEX t_a ON t (a);
            CREATE INDEX t_b ON t (b) WHERE a > 1",
        )
        .await?;
        for i in 0..100 {
            each(
                &conn,
                &format!(
                    "CREATE TABLE more{i} (id INTEGER PRIMARY KEY, a, b);
                    CREATE INDEX more{i}_a ON more{i} (a, b);
                    CREATE INDEX more{i}_b ON more{i} (b) WHERE a > {i}"
                ),
            )
            .await?;
        }
        let mut kept = conn.prepare("INSERT INTO t (a, b) VALUES (?1, 1)").await?;
        kept.execute([0]).await?;
        take_work();
        for i in 1..=20 {
            each(&conn, "BEGIN IMMEDIATE; SAVEPOINT one").await?;
            kept.execute([i]).await?;
            conn.execute("UPDATE t SET b = 2 WHERE a = ?1", [i]).await?;
            each(&conn, "RELEASE one; COMMIT").await?;
        }
        // Five statements are made anew each time, and `BEGIN IMMEDIATE` is compiled once more before it runs. The kept one is
        // not, and all of them are for one and the same schema.
        assert_eq!(take_work(), (120, 0));
        assert_eq!(
            answer(&conn, "SELECT count(*), sum(b) FROM t").await?,
            "21|41"
        );
        Ok(())
    })
}

/// The indexes of temporary and attached tables are looked at again when a transaction has made or taken back some.
#[test]
fn a_transaction_that_changes_a_schema_is_noticed() -> Result<()> {
    run(async {
        let (_directory, path) = on_disk();
        let conn = connection().await?;
        conn.execute(&format!("ATTACH '{path}' AS other"), ())
            .await?;
        for table in ["temp.t", "other.t", "main.t"] {
            let schema = table.split('.').next().unwrap_or_default();
            each(
                &conn,
                &format!(
                    "CREATE TABLE {table} (id INTEGER PRIMARY KEY, a, b);
                    INSERT INTO {table} VALUES (1, 1, 1), (2, 2, 2), (3, NULL, 3), (4, 4, 4)"
                ),
            )
            .await?;
            let mut kept = conn
                .prepare(&format!("SELECT count(*) FROM {table} WHERE b > 0"))
                .await?;
            // Every index is another one with the same name, and the version of the schema counts the same again.
            for (only, end) in [
                ("a > 1", "ROLLBACK"),
                ("a IS NULL", "ROLLBACK TO one; COMMIT"),
                ("b > 2", "RELEASE one; COMMIT"),
                ("a < 3", "RELEASE one; COMMIT"),
            ] {
                let index = format!("CREATE INDEX {schema}.i ON t (b) WHERE {only}");
                each(&conn, &format!("BEGIN; SAVEPOINT one; {index}")).await?;
                let all = format!("SELECT id FROM {table} WHERE b > 0");
                let some = format!("SELECT id FROM {table} WHERE b > 0 AND a > 1");
                let null = format!("SELECT id FROM {table} WHERE b > 0 AND a IS NULL");
                let less = format!("SELECT id FROM {table} WHERE b > 0 AND a < 3");
                let script = [
                    (&all[..], "1 2 3 4"),
                    (&some[..], "2 4"),
                    (&null[..], "3"),
                    (&less[..], "1 2"),
                ];
                play(&conn, &script).await?;
                each(&conn, end).await?;
                play(&conn, &script).await?;
                let count = kept.query(()).await?.next().await?;
                let count = count.map(|row| row.get_value(0)).transpose()?;
                assert_eq!(count, Some(crate::Value::Integer(4)), "{table}, {only}");
                if end.starts_with("RELEASE") {
                    conn.execute(&format!("DROP INDEX {schema}.i"), ()).await?;
                }
            }
        }
        Ok(())
    })
}

/// The same for what another connection does to an attached file between two transactions.
#[test]
fn an_attached_file_that_another_connection_changes_is_noticed() -> Result<()> {
    run(async {
        let (_directory, path) = on_disk();
        let other = Builder::new_local(&path).build().await?.connect()?;
        each(
            &other,
            "CREATE TABLE t (id INTEGER PRIMARY KEY, a, b);
            INSERT INTO t VALUES (1, 1, 1), (2, 2, 2), (3, NULL, 3), (4, 4, 4)",
        )
        .await?;
        let conn = connection().await?;
        conn.execute(&format!("ATTACH '{path}' AS other"), ())
            .await?;
        let script = [
            ("SELECT id FROM other.t WHERE b > 0", "1 2 3 4"),
            ("SELECT id FROM other.t WHERE b > 0 AND a > 1", "2 4"),
            ("SELECT id FROM other.t WHERE b > 0 AND a IS NULL", "3"),
        ];
        for only in ["a > 1", "a IS NULL", "b > 2"] {
            each(&conn, "BEGIN").await?;
            play(&conn, &script).await?;
            each(&conn, "COMMIT").await?;
            let index = format!("CREATE INDEX i ON t (b) WHERE {only}");
            other.execute(&index, ()).await?;
            each(&conn, "BEGIN").await?;
            play(&conn, &script).await?;
            each(&conn, "COMMIT").await?;
            other.execute("DROP INDEX i", ()).await?;
        }
        Ok(())
    })
}
