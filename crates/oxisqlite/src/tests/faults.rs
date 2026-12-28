//! What is left when the engine, the disk or the file system fails.

use crate::io::fault::{set_panic as set_write_panic, set_space, set_sync};
use crate::link::fault::{set_panic, Place};
use crate::tests::support::{ints, on_disk, one, run};
use crate::{Builder, Connection, Database, Error, Result, Value};

const ROWS: i64 = 3000;

/// A database with a table of [`ROWS`] rows, or as many as wanted, and an index.
async fn filled(path: &str) -> Result<Database> {
    filled_with(path, ROWS).await
}

async fn filled_with(path: &str, rows: i64) -> Result<Database> {
    let database = Builder::new_local(path).build().await?;
    let conn = database.connect()?;
    conn.execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v, w)", ())
        .await?;
    conn.execute("CREATE INDEX tv ON t(v)", ()).await?;
    let sql = "INSERT INTO t(v, w) SELECT value * 7919 % 10007, 'x' FROM generate_series(1, ?1)";
    conn.execute(sql, [rows]).await?;
    Ok(database)
}

async fn sound(conn: &Connection) -> Result<()> {
    assert_eq!(
        one(conn, "PRAGMA integrity_check").await?,
        Value::Text("ok".into())
    );
    Ok(())
}

/// The error of a statement that has to fail.
async fn error(conn: &Connection, sql: &str) -> String {
    match conn.execute(sql, ()).await {
        Ok(_) => panic!("{sql} succeeded"),
        Err(error) => error.to_string(),
    }
}

/// Nothing is left of the change, and the database works.
async fn untouched(conn: &Connection) -> Result<()> {
    let sql = "SELECT count(*) FROM t WHERE w = 'x' UNION ALL SELECT count(*) FROM t INDEXED BY tv";
    assert_eq!(ints(conn, sql).await?, [ROWS, ROWS]);
    sound(conn).await
}

#[test]
fn a_panic_while_compiling_ends_only_the_statement() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let database = filled(&path).await?;
        let (conn, other) = (database.connect()?, database.connect()?);
        let mut open = conn.query("SELECT id FROM t ORDER BY id", ()).await?;
        open.next().await?;
        conn.execute("BEGIN", ()).await?;
        conn.execute("DELETE FROM t WHERE id = 1", ()).await?;
        for sql in [
            "SELECT * FROM t",
            "DELETE FROM t",
            "CREATE TABLE u(a)",
            "SAVEPOINT a",
        ] {
            for _ in 0..250 {
                set_panic(Place::Compiling, 0);
                let text = error(&conn, sql).await;
                assert!(text.contains("made by the test"), "{text}");
                assert!(text.contains("the statement was not run"), "{text}");
            }
        }
        assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [ROWS - 1]);
        conn.execute("COMMIT", ()).await?;
        other.execute("DELETE FROM t WHERE id = 2", ()).await?;
        assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [ROWS - 2]);
        sound(&conn).await
    })
}

/// Panics that the engine is known for (upstream #14264 and #14122). When they are repaired this shows that, too.
#[test]
fn known_panics_do_not_get_out() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let database = Builder::new_local(&path).build().await?;
        let (conn, other) = (database.connect()?, database.connect()?);
        for sql in [
            "CREATE TABLE t(a, d)",
            "CREATE TABLE u(b)",
            "CREATE INDEX i ON t(a) WHERE d IS NOT NULL",
            "CREATE INDEX j ON u((b + 1) * 2, b + 1)",
            "INSERT INTO t VALUES (1, 2)",
            "INSERT INTO u VALUES (2)",
        ] {
            conn.execute(sql, ()).await?;
        }
        for sql in [
            "SELECT t.d FROM u JOIN t ON t.d = u.b WHERE t.a = 1",
            "SELECT b FROM u WHERE (b + 1) * 2 > 4",
        ] {
            for _ in 0..500 {
                match ints(&conn, sql).await {
                    Ok(rows) => assert_eq!(rows, [2]),
                    Err(error) => {
                        let text = error.to_string();
                        assert!(text.contains("the engine has a fault"), "{text}");
                    }
                }
            }
            other.execute("INSERT INTO u VALUES (0)", ()).await?;
            conn.execute("DELETE FROM u WHERE b = 0", ()).await?;
        }
        sound(&conn).await
    })
}

#[test]
fn a_panic_while_reading_ends_the_connection() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let database = filled(&path).await?;
        let (conn, other) = (database.connect()?, database.connect()?);
        let mut stmt = conn.prepare("SELECT id FROM t ORDER BY id").await?;
        let mut rows = stmt.query(()).await?;
        set_panic(Place::Running, 3);
        for _ in 0..3 {
            assert!(rows.next().await?.is_some());
        }
        let text = rows.next().await.expect_err("a panic").to_string();
        assert!(text.contains("made by the test"), "{text}");
        assert!(
            text.contains("close this connection and open another one"),
            "{text}"
        );
        assert!(rows.next().await?.is_none());
        // From here on every call says the same.
        assert_eq!(error(&conn, "SELECT 1").await, text);
        assert_eq!(error(&conn, "ROLLBACK").await, text);
        assert_eq!(
            stmt.execute(())
                .await
                .expect_err("it is closed")
                .to_string(),
            text
        );
        assert_eq!(
            conn.roll_back_now().expect_err("it is closed").to_string(),
            text
        );
        assert!(!conn.in_transaction());
        // The others do not notice anything.
        other.execute("DELETE FROM t WHERE id = 1", ()).await?;
        assert_eq!(
            ints(&database.connect()?, "SELECT count(*) FROM t").await?,
            [ROWS - 1]
        );
        sound(&other).await
    })
}

/// What is shared by all connections can be wrong after that. The file is not: the change is not in it.
#[test]
fn a_panic_within_a_change_ends_the_database() -> Result<()> {
    run(async {
        for how in [
            "alone",
            "in a transaction",
            "while a transaction reads",
            "with rows",
        ] {
            let (_dir, path) = on_disk();
            let database = filled(&path).await?;
            let (conn, other) = (database.connect()?, database.connect()?);
            let mut open = other.query("SELECT id FROM t", ()).await?;
            open.next().await?;
            let mut failing = "UPDATE t SET v = v + 1, w = 'y'";
            match how {
                "in a transaction" => {
                    conn.execute("BEGIN", ()).await?;
                    conn.execute("DELETE FROM t WHERE id > 2900", ()).await?;
                }
                "while a transaction reads" => {
                    conn.execute("BEGIN", ()).await?;
                    conn.execute(failing, ()).await?;
                    failing = "SELECT sum(v + id) FROM t";
                }
                "with rows" => failing = "DELETE FROM t RETURNING id",
                _ => {}
            }
            set_panic(Place::Within, 2);
            let text = error(&conn, failing).await;
            assert!(text.contains("made by the test"), "{text}");
            assert!(
                text.contains("close all its connections and open it again"),
                "{text}"
            );
            assert_eq!(error(&conn, "COMMIT").await, text);
            assert_eq!(error(&other, "SELECT 1").await, text);
            assert_eq!(open.next().await.map(|_| ()).unwrap_or(()), ());
            assert_eq!(
                database.connect().err().expect("it is broken").to_string(),
                text
            );
            // The handles of before are still there. They hold nothing of the engine any more.
            let again = Builder::new_local(&path).build().await?;
            let fresh = again.connect()?;
            untouched(&fresh).await?;
            fresh.execute("DELETE FROM t WHERE id = 1", ()).await?;
            assert_eq!(error(&other, "SELECT 1").await, text);
            drop((conn, other, open, database));
            assert_eq!(ints(&fresh, "SELECT count(*) FROM t").await?, [ROWS - 1]);
            drop((fresh, again));
            assert!(!std::path::Path::new(&format!("{path}-wal")).exists());
        }
        Ok(())
    })
}

/// At every moment at which the engine writes or syncs. Nothing waits for ever after that, and the file holds the whole change or
/// nothing of it.
#[test]
fn a_panic_at_every_write() -> Result<()> {
    const ROWS: i64 = 300;
    // More than the cache holds, so that the engine writes before the end.
    const CHANGE: &str = "UPDATE t SET v = v + 1, w = zeroblob(3500)";
    let scripts: [(&str, &[&str]); 6] = [
        ("a change", &[CHANGE]),
        (
            "a transaction",
            &["BEGIN", "DELETE FROM t WHERE id > 290", CHANGE, "COMMIT"],
        ),
        (
            "a savepoint",
            &["SAVEPOINT a", CHANGE, "ROLLBACK TO a", CHANGE, "RELEASE a"],
        ),
        (
            "moving the log",
            &[CHANGE, "PRAGMA wal_checkpoint(TRUNCATE)"],
        ),
        ("a new index", &["CREATE INDEX tw ON t(w, v)"]),
        ("VACUUM", &["DELETE FROM t WHERE id % 2 = 1", "VACUUM"]),
    ];
    for (what, script) in scripts {
        let mut calls = 0;
        loop {
            let (_dir, path) = on_disk();
            let database = run(filled_with(&path, ROWS))?;
            let (conn, other) = (database.connect()?, database.connect()?);
            let failed = run(async {
                conn.execute("PRAGMA cache_size = 200", ()).await?;
                set_write_panic(Some(calls));
                let mut failed = None;
                for sql in script {
                    if let Err(error) = conn.execute(sql, ()).await {
                        failed = Some(error.to_string());
                        break;
                    }
                }
                set_write_panic(None);
                Ok::<_, Error>(failed)
            })?;
            let Some(text) = failed else {
                assert!(calls > 1, "{what}: {calls}");
                break;
            };
            assert!(text.contains("made by the test"), "{what} {calls}: {text}");
            assert!(
                text.contains("close all its connections and open it again"),
                "{what} {calls}: {text}"
            );
            run(async {
                assert_eq!(error(&conn, "ROLLBACK").await, text, "{what} {calls}");
                assert_eq!(error(&other, "SELECT 1").await, text, "{what} {calls}");
            });
            drop((conn, other, database));
            run(async {
                let conn = Builder::new_local(&path).build().await?.connect()?;
                let rows = ints(&conn, "SELECT count(*) FROM t").await?;
                let changed = ints(&conn, "SELECT count(*) FROM t WHERE w <> 'x'").await?;
                let index = ints(
                    &conn,
                    "SELECT count(*) FROM sqlite_schema WHERE name = 'tw'",
                )
                .await?;
                let all = match what {
                    "a new index" => rows == [ROWS] && changed == [0] && index[0] < 2,
                    "VACUUM" => (rows == [ROWS] || rows == [ROWS / 2]) && changed == [0],
                    "a transaction" => {
                        rows == [ROWS] && changed == [0] || rows == [290] && changed == [290]
                    }
                    _ => rows == [ROWS] && (changed == [0] || changed == [ROWS]),
                };
                assert!(all, "{what} {calls}: {rows:?} {changed:?} {index:?}");
                conn.execute("DELETE FROM t WHERE id = 2", ()).await?;
                sound(&conn).await
            })?;
            calls += 1;
        }
    }
    Ok(())
}

/// The same in memory, where nothing can be opened again.
#[test]
fn a_panic_within_a_change_in_memory() -> Result<()> {
    run(async {
        let database = filled(":memory:").await?;
        let conn = database.connect()?;
        set_panic(Place::Within, 2);
        let text = error(&conn, "DELETE FROM t WHERE v > 0").await;
        assert!(text.contains("made by the test"), "{text}");
        assert_eq!(
            error(&database.connect().map_or(conn, |c| c), "SELECT 1").await,
            text
        );
        Ok(())
    })
}

#[test]
fn a_full_disk_takes_back_the_change() -> Result<()> {
    let all: &[usize] = &[
        0, 1, 31, 32, 60, 4_000, 4_152, 8_272, 50_000, 200_000, 400_000,
    ];
    for (in_transaction, steps) in [(false, all), (true, &[0, 32, 4_152, 50_000, 400_000])] {
        for &space in steps {
            let (_dir, path) = on_disk();
            run(async {
                let database = filled(&path).await?;
                let conn = database.connect()?;
                conn.execute("PRAGMA cache_size = 200", ()).await?;
                conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await?;
                if in_transaction {
                    conn.execute("BEGIN", ()).await?;
                }
                set_space(Some(space));
                let mut done = conn
                    .execute("UPDATE t SET v = -v, w = zeroblob(500)", ())
                    .await;
                if in_transaction && done.is_ok() {
                    done = conn.execute("COMMIT", ()).await;
                }
                set_space(None);
                let text = done.expect_err("the disk is full").to_string();
                assert!(text.contains("database or disk is full"), "{space}: {text}");
                if in_transaction {
                    conn.roll_back_now()?;
                }
                assert!(!conn.in_transaction());
                untouched(&conn).await?;
                // The next change has room again, and is complete.
                conn.execute("DELETE FROM t WHERE id > 100", ()).await?;
                assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [100]);
                sound(&conn).await?;
                drop((conn, database));
                assert!(!std::path::Path::new(&format!("{path}-wal")).exists());
                let conn = Builder::new_local(&path).build().await?.connect()?;
                assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [100]);
                sound(&conn).await
            })
            .map_err(|error| {
                Error::SqlExecutionFailure(format!("{in_transaction} {space}: {error}"))
            })?;
        }
    }
    Ok(())
}

/// Who goes on after the error and commits has whole statements in the file, or nothing.
#[test]
fn a_commit_after_a_full_disk() -> Result<()> {
    for space in [0, 4_152, 50_000, 200_000] {
        let (_dir, path) = on_disk();
        run(async {
            let database = filled(&path).await?;
            let conn = database.connect()?;
            conn.execute("PRAGMA cache_size = 200", ()).await?;
            conn.execute("CREATE TABLE other(v)", ()).await?;
            conn.execute("BEGIN", ()).await?;
            conn.execute("INSERT INTO other VALUES (1)", ()).await?;
            set_space(Some(space));
            let failing = "UPDATE t SET v = -v, w = zeroblob(500)";
            let text = error(&conn, failing).await;
            assert!(text.contains("database or disk is full"), "{text}");
            set_space(None);
            let committed = conn.execute("COMMIT", ()).await.is_ok();
            if !committed {
                conn.roll_back_now()?;
            }
            drop((conn, database));
            let conn = Builder::new_local(&path).build().await?.connect()?;
            assert_eq!(
                ints(&conn, "SELECT count(*) FROM other").await?,
                [i64::from(committed)]
            );
            untouched(&conn).await
        })
        .map_err(|error| Error::SqlExecutionFailure(format!("{space}: {error}")))?;
    }
    Ok(())
}

/// The change is safe in the `-wal`; only moving it into the file fails.
#[test]
fn a_full_disk_while_the_wal_is_moved() -> Result<()> {
    for space in [0, 100, 4_096, 5_000, 20_000] {
        let (_dir, path) = on_disk();
        run(async {
            let database = filled(&path).await?;
            let conn = database.connect()?;
            conn.execute("UPDATE t SET w = 'y'", ()).await?;
            set_space(Some(space));
            let moved = conn.query("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
            let failed = match moved {
                Ok(mut rows) => match rows.next().await {
                    Ok(row) => row.expect("a row").get_value(0)? != Value::Integer(0),
                    Err(_) => true,
                },
                Err(_) => true,
            };
            assert!(failed, "{space}");
            assert_eq!(
                ints(&conn, "SELECT count(*) FROM t WHERE w = 'y'").await?,
                [ROWS]
            );
            // Closed while there is no room: everything stays where it is.
            drop((conn, database));
            set_space(None);
            let conn = Builder::new_local(&path).build().await?.connect()?;
            assert_eq!(
                ints(&conn, "SELECT count(*) FROM t WHERE w = 'y'").await?,
                [ROWS]
            );
            sound(&conn).await?;
            conn.execute("DELETE FROM t WHERE id = 1", ()).await?;
            drop(conn);
            let conn = Builder::new_local(&path).build().await?.connect()?;
            assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [ROWS - 1]);
            sound(&conn).await
        })
        .map_err(|error| Error::SqlExecutionFailure(format!("{space}: {error}")))?;
    }
    Ok(())
}

/// The first table of a new file is a case of its own for the engine.
#[test]
fn a_full_disk_with_the_first_table() -> Result<()> {
    for space in [0, 1, 32, 100, 4_096, 4_152, 8_000] {
        let (_dir, path) = on_disk();
        run(async {
            let database = Builder::new_local(&path).build().await?;
            let (conn, other) = (database.connect()?, database.connect()?);
            set_space(Some(space));
            let text = error(&conn, "CREATE TABLE t(v)").await;
            set_space(None);
            assert!(text.contains("database or disk is full"), "{space}: {text}");
            for conn in [&other, &conn] {
                let sql = "CREATE TABLE IF NOT EXISTS t(v)";
                if conn.execute(sql, ()).await.is_ok() {
                    conn.execute("INSERT INTO t VALUES (1)", ()).await?;
                }
            }
            let rows = ints(&other, "SELECT count(*) FROM t")
                .await
                .unwrap_or_default();
            drop((conn, other, database));
            let conn = Builder::new_local(&path).build().await?.connect()?;
            conn.execute("CREATE TABLE IF NOT EXISTS t(v)", ()).await?;
            let sum = rows.iter().sum::<i64>();
            assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [sum]);
            conn.execute("INSERT INTO t VALUES (1)", ()).await?;
            drop(conn);
            let conn = Builder::new_local(&path).build().await?.connect()?;
            assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [sum + 1]);
            sound(&conn).await
        })
        .map_err(|error| Error::SqlExecutionFailure(format!("{space}: {error}")))?;
    }
    Ok(())
}

/// Nobody knows what the disk holds after that. To go on as if nothing had happened would lose rows later.
#[test]
fn a_disk_that_cannot_keep_what_it_got_ends_the_database() -> Result<()> {
    for calls in 0..4 {
        let (_dir, path) = on_disk();
        run(async {
            let database = filled(&path).await?;
            let (conn, other) = (database.connect()?, database.connect()?);
            for sql in ["PRAGMA synchronous = FULL", "DELETE FROM t WHERE id = 1"] {
                conn.execute(sql, ()).await?;
            }
            set_sync(Some(calls));
            let mut failed = None;
            for id in 2..20 {
                if let Err(error) = conn.execute("DELETE FROM t WHERE id = ?1", [id]).await {
                    failed = Some((id, error.to_string()));
                    break;
                }
            }
            set_sync(None);
            let (id, text) = failed.expect("a failed fsync");
            assert!(text.contains("disk I/O error"), "{text}");
            assert!(text.contains("unknown after that"), "{text}");
            assert_eq!(error(&other, "SELECT 1").await, text);
            let conn = Builder::new_local(&path).build().await?.connect()?;
            let left = ints(&conn, "SELECT count(*) FROM t").await?;
            assert!(
                left == [ROWS - id] || left == [ROWS - id + 1],
                "{id}: {left:?}"
            );
            sound(&conn).await
        })
        .map_err(|error| Error::SqlExecutionFailure(format!("{calls}: {error}")))?;
    }
    Ok(())
}

#[cfg(unix)]
mod permissions {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn set(path: &std::path::Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("a mode");
    }

    /// Nothing is forbidden to `root`.
    fn holds(path: &str) -> bool {
        std::fs::File::options().write(true).open(path).is_err()
    }

    #[test]
    fn a_file_that_may_not_be_written() -> Result<()> {
        for wal in [true, false] {
            let (dir, path) = on_disk();
            run(async {
                drop(filled(&path).await?);
                if !wal {
                    let conn = Builder::new_local(&path).build().await?.connect()?;
                    conn.execute("PRAGMA journal_mode = DELETE", ()).await?;
                }
                let before = std::fs::read(&path).expect("a file");
                set(path.as_ref(), 0o444);
                if !holds(&path) {
                    return Ok(());
                }
                let conn = Builder::new_local(&path).build().await?.connect()?;
                untouched(&conn).await?;
                for sql in ["DELETE FROM t", "CREATE TABLE u(a)", "VACUUM"] {
                    let text = error(&conn, sql).await;
                    assert!(
                        text.contains("attempt to write a readonly database"),
                        "{sql}: {text}"
                    );
                    assert!(text.contains("no permission to write"), "{sql}: {text}");
                }
                // SQLite begins, too, and refuses the first change.
                conn.execute("BEGIN IMMEDIATE", ()).await?;
                let text = error(&conn, "DELETE FROM t").await;
                assert!(
                    text.contains("attempt to write a readonly database"),
                    "{text}"
                );
                conn.execute("COMMIT", ()).await?;
                conn.execute("BEGIN", ()).await?;
                untouched(&conn).await?;
                conn.execute("COMMIT", ()).await?;
                conn.execute("CREATE TEMP TABLE mine(a)", ()).await?;
                conn.execute("INSERT INTO mine SELECT id FROM t", ())
                    .await?;
                assert_eq!(ints(&conn, "SELECT count(*) FROM mine").await?, [ROWS]);
                drop(conn);
                assert!(before == std::fs::read(&path).expect("a file"));
                let names = std::fs::read_dir(dir.path()).expect("a directory").count();
                assert_eq!(names, 1);
                set(path.as_ref(), 0o644);
                Ok::<_, Error>(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn a_directory_that_may_not_be_written() -> Result<()> {
        let (dir, path) = on_disk();
        run(async {
            drop(filled(&path).await?);
            set(dir.path(), 0o555);
            let inside = dir.path().join("other");
            let free = std::fs::write(&inside, "x").is_ok();
            let answer = async {
                let conn = Builder::new_local(&path).build().await?.connect()?;
                untouched(&conn).await?;
                let text = error(&conn, "DELETE FROM t").await;
                assert!(
                    text.contains("attempt to write a readonly database"),
                    "{text}"
                );
                assert!(text.contains("-wal"), "{text}");
                untouched(&conn).await
            };
            let answer = if free { Ok(()) } else { answer.await };
            set(dir.path(), 0o755);
            answer
        })
    }

    /// The file has rows in its `-wal`, and nobody may move them.
    #[test]
    fn rows_in_the_wal_of_a_file_that_may_not_be_written() -> Result<()> {
        let (dir, path) = on_disk();
        run(async {
            let database = filled(&path).await?;
            let copy = dir.path().join("copy.db");
            let copy = copy.to_str().expect("a path").to_owned();
            for end in ["", "-wal"] {
                let (from, to) = (format!("{path}{end}"), format!("{copy}{end}"));
                std::fs::copy(from, &to).expect("a copy");
                set(to.as_ref(), 0o444);
            }
            drop(database);
            if !holds(&copy) {
                return Ok(());
            }
            let before = std::fs::read(format!("{copy}-wal")).expect("a file");
            let conn = Builder::new_local(&copy).build().await?.connect()?;
            untouched(&conn).await?;
            drop(conn);
            assert!(before == std::fs::read(format!("{copy}-wal")).expect("a file"));
            Ok(())
        })
    }

    /// Some network file systems have no locks. Reading goes on; for the refusal to write the true reason is given.
    #[test]
    fn a_file_system_without_locks() -> Result<()> {
        for code in [libc::ENOLCK, libc::ENOTSUP, libc::EOPNOTSUPP] {
            let (_dir, path) = on_disk();
            run(async {
                drop(filled(&path).await?);
                crate::lock::fault::set_lock(Some(code));
                let answer = async {
                    let conn = Builder::new_local(&path).build().await?.connect()?;
                    untouched(&conn).await?;
                    let text = error(&conn, "DELETE FROM t").await;
                    assert!(text.contains("no program can lock a file here"), "{text}");
                    assert!(!text.contains("another program"), "{text}");
                    untouched(&conn).await
                };
                let answer = answer.await;
                crate::lock::fault::set_lock(None);
                answer
            })?;
        }
        Ok(())
    }
}
