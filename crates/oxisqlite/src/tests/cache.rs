//! The page cache that grows with its statement (upstream #13378).

use crate::link::fault::set_left_over;
use crate::tests::support::{connection, ints, on_disk, one, run};
use crate::{Builder, Connection, Result, Value};

const BASE: usize = 200;

/// A table with an index in random order, larger than the cache of the connection.
async fn filled(conn: &Connection, rows: i64) -> Result<()> {
    conn.execute("PRAGMA cache_size = 200", ()).await?;
    conn.execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v, w)", ())
        .await?;
    conn.execute("CREATE INDEX tv ON t(v, w)", ()).await?;
    let sql = "INSERT INTO t(v, w) SELECT value * 7919 % 1000003, 'some more bytes for the index' \
               FROM generate_series(1, ?1)";
    conn.execute(sql, [rows]).await?;
    Ok(())
}

fn pages(conn: &Connection) -> usize {
    conn.link.cache().expect("an open connection").pages()
}

#[test]
fn it_grows_with_the_statement_and_goes_back() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        for path in [path.as_str(), ":memory:"] {
            let conn = Builder::new_local(path).build().await?.connect()?;
            filled(&conn, 20_000).await?;
            assert_eq!(pages(&conn), BASE, "after a statement of its own");
            for end in ["ROLLBACK", "by hand", "COMMIT"] {
                conn.execute("BEGIN", ()).await?;
                conn.execute("DELETE FROM t WHERE id % 20 != 0", ()).await?;
                assert!(pages(&conn) > BASE, "{end}: it did not grow");
                match end {
                    "by hand" => conn.roll_back_now()?,
                    sql => {
                        conn.execute(sql, ()).await?;
                    }
                }
                assert_eq!(pages(&conn), BASE, "after {end}");
            }
            assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [1000]);
        }
        Ok(())
    })
}

#[test]
fn it_goes_back_after_an_error() -> Result<()> {
    run(async {
        let conn = connection().await?;
        filled(&conn, 20_000).await?;
        // The last row is refused, after all the others have been changed.
        conn.execute("CREATE TABLE u(a CHECK (a < 0), b)", ())
            .await?;
        conn.execute("CREATE INDEX ub ON u(b)", ()).await?;
        let sql = "INSERT INTO u SELECT CASE WHEN id = 20000 THEN 1 ELSE -1 END, v || w FROM t ORDER BY id";
        let error = conn.execute(sql, ()).await.expect_err("a constraint");
        assert!(
            error.to_string().contains("CHECK constraint failed"),
            "{error}"
        );
        assert_eq!(pages(&conn), BASE);
        assert_eq!(ints(&conn, "SELECT count(*) FROM u").await?, [0]);
        Ok(())
    })
}

/// The reader goes away while the statement is still open.
#[test]
fn it_goes_back_after_a_result_that_was_dropped() -> Result<()> {
    run(async {
        let conn = connection().await?;
        filled(&conn, 20_000).await?;
        let mut rows = conn.query("DELETE FROM t RETURNING id", ()).await?;
        assert!(rows.next().await?.is_some());
        assert!(pages(&conn) > BASE, "it did not grow");
        drop(rows);
        assert_eq!(pages(&conn), BASE);
        assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [0]);
        Ok(())
    })
}

/// At the bound a statement that would write the same pages again and again ends, before it fills the disk.
#[test]
fn a_transaction_that_outgrows_the_bound_is_taken_back() -> Result<()> {
    const BOUND: usize = 300 * 4096;
    let (_dir, path) = on_disk();
    run(async {
        for path in [path.as_str(), ":memory:"] {
            let conn = Builder::new_local(path).build().await?.connect()?;
            filled(&conn, 20_000).await?;
            conn.execute("CREATE TABLE other(v)", ()).await?;
            conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await?;
            let bound = |bytes| {
                conn.link
                    .cache()
                    .expect("an open connection")
                    .set_bound(bytes)
            };
            bound(BOUND);
            let sound = async || -> Result<()> {
                let sql = "SELECT count(*) FROM t INDEXED BY tv UNION ALL SELECT sum(id) FROM t";
                assert_eq!(ints(&conn, sql).await?, [20_000, 20_000 * 20_001 / 2]);
                assert_eq!(
                    one(&conn, "PRAGMA integrity_check").await?,
                    Value::Text("ok".into())
                );
                assert_eq!(pages(&conn), BASE);
                Ok(())
            };
            let size = || std::fs::metadata(format!("{path}-wal")).map_or(0, |wal| wal.len());
            for transaction in [false, true] {
                if transaction {
                    conn.execute("BEGIN", ()).await?;
                    conn.execute("INSERT INTO other VALUES (1)", ()).await?;
                }
                set_left_over((!transaction).then_some(BOUND as u64));
                let error = conn.execute("UPDATE t SET v = v + 1", ()).await;
                let text = error.expect_err("it is too large").to_string();
                assert!(
                    text.contains("too large for a page cache of 1 MB"),
                    "{text}"
                );
                assert!(text.contains("PRAGMA cache_size = -2400"), "{text}");
                assert!(!text.contains("disk I/O error"), "{text}");
                if transaction {
                    assert!(size() < 8 * BOUND as u64, "{}", size());
                } else {
                    assert_eq!(size(), 0);
                }
                assert!(!conn.in_transaction());
                assert_eq!(ints(&conn, "SELECT count(*) FROM other").await?, [0]);
                sound().await?;
            }
            // One that only adds rows is no danger for the disk.
            conn.execute("BEGIN", ()).await?;
            conn.execute("INSERT INTO other SELECT zeroblob(800) FROM t", ())
                .await?;
            conn.execute("COMMIT", ()).await?;
            assert_eq!(ints(&conn, "SELECT count(*) FROM other").await?, [20_000]);
            sound().await?;
            // What the user sets counts more than the bound.
            conn.execute("PRAGMA cache_size = -2400", ()).await?;
            conn.execute("UPDATE t SET v = v + 1", ()).await?;
            assert_eq!(pages(&conn), 600);
            assert_eq!(
                one(&conn, "PRAGMA integrity_check").await?,
                Value::Text("ok".into())
            );
            set_left_over(None);
        }
        Ok(())
    })
}

/// Only one connection can write, so only one has a large cache.
#[test]
fn it_does_not_add_up_in_a_pool() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let database = Builder::new_local(&path).build().await?;
        let pool: Vec<Connection> = (0..4).map(|_| database.connect()).collect::<Result<_>>()?;
        filled(&pool[0], 20_000).await?;
        for conn in &pool {
            conn.execute("PRAGMA cache_size = 200", ()).await?;
        }
        for conn in &pool {
            conn.execute("BEGIN", ()).await?;
            conn.execute("UPDATE t SET v = v + 1", ()).await?;
            assert!(pages(conn) > BASE);
            let large = pool.iter().filter(|conn| pages(conn) > BASE).count();
            assert_eq!(large, 1);
            conn.execute("COMMIT", ()).await?;
        }
        assert!(pool.iter().all(|conn| pages(conn) == BASE));
        Ok(())
    })
}
