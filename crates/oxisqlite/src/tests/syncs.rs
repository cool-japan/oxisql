//! Every commit is on the disk, and not only in its cache, unless a connection says that it does not need this.

use super::support::{on_disk, one, run};
use crate::io::fault::take_synced;
use crate::{Builder, Connection, Result, Value};

const APPLE: bool = cfg!(target_vendor = "apple");

async fn open(path: &str) -> Result<Connection> {
    Builder::new_local(path).build().await?.connect()
}

async fn setting(connection: &Connection) -> Result<Value> {
    one(connection, "PRAGMA fullfsync").await
}

/// How often the disk emptied its cache for a hundred commits, and how often a plain `fsync` was enough.
async fn hundred(connection: &Connection, table: &str) -> Result<(u32, u32)> {
    take_synced();
    for number in 0..100 {
        let sql = format!("INSERT INTO {table} VALUES ({number})");
        connection.execute(&sql, ()).await?;
    }
    Ok(take_synced())
}

fn all_full((full, plain): (u32, u32)) {
    assert!(full >= 100, "{full} for 100 commits");
    assert_eq!(plain, 0);
}

#[test]
fn a_commit_empties_the_cache_of_the_disk_however_the_file_was_opened() -> Result<()> {
    run(async {
        let (_directory, path) = on_disk();
        let database = Builder::new_local(&path).build().await?;
        let (first, second) = (database.connect()?, database.connect()?);
        first.execute("CREATE TABLE t (a)", ()).await?;
        all_full(hundred(&first, "t").await?);
        all_full(hundred(&second, "t").await?);
        all_full(hundred(&first.clone(), "t").await?);
        assert!(first
            .execute("INSERT INTO nothing VALUES (1)", ())
            .await
            .is_err());
        all_full(hundred(&first, "t").await?);
        first.execute("BEGIN", ()).await?;
        first.execute("INSERT INTO t VALUES (1)", ()).await?;
        first.execute("ROLLBACK", ()).await?;
        all_full(hundred(&first, "t").await?);
        drop((first, second, database));
        let again = open(&path).await?;
        assert_eq!(setting(&again).await?, Value::Integer(i64::from(APPLE)));
        all_full(hundred(&again, "t").await?);
        again.query("PRAGMA journal_mode = DELETE", ()).await?;
        all_full(hundred(&again, "t").await?);
        Ok(())
    })
}

#[test]
fn a_connection_can_do_without_and_others_are_not_affected() -> Result<()> {
    run(async {
        let (_directory, path) = on_disk();
        let database = Builder::new_local(&path).build().await?;
        let (first, second) = (database.connect()?, database.connect()?);
        first.execute("CREATE TABLE t (a)", ()).await?;
        first.execute("PRAGMA fullfsync = 0", ()).await?;
        assert_eq!(setting(&first).await?, Value::Integer(0));
        assert_eq!(setting(&second).await?, Value::Integer(i64::from(APPLE)));
        let (full, plain) = hundred(&first, "t").await?;
        assert_eq!(full == 0, APPLE);
        assert_eq!(plain >= 100, APPLE);
        all_full(hundred(&second, "t").await?);
        first.execute("PRAGMA fullfsync = 1", ()).await?;
        assert_eq!(setting(&first).await?, Value::Integer(i64::from(APPLE)));
        all_full(hundred(&first, "t").await?);
        Ok(())
    })
}

/// A statement that was compiled before the setting changed does not give the old answer.
#[test]
fn the_setting_reads_back_as_it_was_set() -> Result<()> {
    run(async {
        let (_directory, path) = on_disk();
        let connection = open(&path).await?;
        let mut asks = connection.prepare("PRAGMA fullfsync").await?;
        let mut off = connection.prepare("PRAGMA fullfsync = 0").await?;
        let mut on = connection.prepare("PRAGMA fullfsync = 1").await?;
        for _ in 0..2 {
            for (sets, value) in [(&mut off, false), (&mut on, true)] {
                sets.execute(()).await?;
                let row = asks.query(()).await?.next().await?;
                let read = row.map(|row| row.get_value(0)).transpose()?;
                let value = Value::Integer(i64::from(value && APPLE));
                assert_eq!(read, Some(value.clone()));
                assert_eq!(setting(&connection).await?, value);
            }
        }
        for (word, value) in [
            ("off", 0),
            ("yes", 1),
            ("no", 0),
            ("2", 1),
            ("FALSE", 0),
            ("TRUE", 1),
        ] {
            connection
                .execute(&format!("PRAGMA fullfsync = {word}"), ())
                .await?;
            let value = if APPLE { value } else { 0 };
            assert_eq!(setting(&connection).await?, Value::Integer(value), "{word}");
        }
        Ok(())
    })
}

#[test]
fn attached_files_checkpoints_and_vacuum_keep_the_promise() -> Result<()> {
    run(async {
        let (directory, _) = on_disk();
        let place = |name: &str| directory.path().join(name).display().to_string();
        let connection = open(&place("a.db")).await?;
        connection.execute("CREATE TABLE t (a)", ()).await?;
        connection
            .execute(&format!("ATTACH '{}' AS b", place("b.db")), ())
            .await?;
        connection.execute("CREATE TABLE b.u (a)", ()).await?;
        all_full(hundred(&connection, "b.u").await?);
        connection.execute("DETACH b", ()).await?;
        for statement in [
            "PRAGMA wal_checkpoint(TRUNCATE)".to_owned(),
            "VACUUM".to_owned(),
            format!("VACUUM INTO '{}'", place("c.db")),
        ] {
            connection.execute("INSERT INTO t VALUES (1)", ()).await?;
            take_synced();
            let mut rows = connection.query(&statement, ()).await?;
            while rows.next().await?.is_some() {}
            let (full, plain) = take_synced();
            assert!(full > 0, "{statement}");
            assert_eq!(plain, 0, "{statement}");
        }
        connection.execute("INSERT INTO t VALUES (1)", ()).await?;
        take_synced();
        drop(connection);
        let (full, plain) = take_synced();
        assert!(full > 0 && plain == 0, "the last connection of a file");
        Ok(())
    })
}
