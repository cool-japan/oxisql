//! Connections of a pool keep their statements while one of them changes the schema, with the transactions of this library and not
//! with `BEGIN` as a text. After each change every one has to answer as a new database on which all has been done again.
#![cfg(feature = "sqlite")]

use oxisql_core::{Connection, OxiSqlError, Row, Transaction};
use oxisql_pool::sqlite::{new_sqlite_pool, SqlitePool};
use oxisql_sqlite_compat::SqliteConnection;

const START: &[&str] = &[
    "CREATE TABLE parent (id INTEGER PRIMARY KEY)",
    "CREATE TABLE child (id INTEGER PRIMARY KEY, p REFERENCES parent DEFERRABLE INITIALLY DEFERRED)",
    "CREATE TABLE log (id INTEGER PRIMARY KEY, t)",
    "CREATE TABLE t (id INTEGER PRIMARY KEY, a, b)",
    "CREATE INDEX t_b ON t (b)",
    "INSERT INTO t (id, a, b) VALUES (1, 1, 1), (2, 2, 2), (3, NULL, 3), (4, 4, 4), (5, 5, -5)",
];

const CHANGES: &[&[&str]] = &[
    &["CREATE INDEX part ON t (b) WHERE a > 1"],
    &[
        "DROP INDEX part",
        "CREATE INDEX part ON t (b) WHERE a IS NULL",
    ],
    &["ALTER TABLE t ADD COLUMN c DEFAULT 'x'"],
    &["ALTER TABLE t RENAME COLUMN c TO d"],
    &["CREATE TRIGGER noted AFTER INSERT ON t BEGIN INSERT INTO log (t) VALUES (new.id); END"],
    &["DROP TRIGGER noted"],
    &[
        "DROP TABLE t",
        "CREATE TABLE t (id INTEGER PRIMARY KEY, b, e DEFAULT 7, a)",
        "INSERT INTO t (id, a, b) VALUES (1, 1, 1), (2, 2, 2), (3, NULL, 3), (4, 4, 4), (5, 5, -5)",
    ],
    &["CREATE INDEX part ON t (b) WHERE a > 1"],
];

const QUESTIONS: &[&str] = &[
    "SELECT * FROM t ORDER BY id",
    "SELECT id FROM t WHERE b > 0 AND a > 1 ORDER BY id",
    "SELECT id FROM t WHERE b > 0 AND a IS NULL ORDER BY id",
    "SELECT id, t FROM log ORDER BY id",
];

const WRITES: &[&str] = &[
    "UPDATE t SET b = b + 10 WHERE a > 1 AND b > 0",
    "INSERT INTO t (id, a, b) SELECT max(id) + 1, 2, 9 FROM t",
    "DELETE FROM t WHERE b = 3",
    "INSERT INTO t (id, a, b) SELECT max(id) + 1, NULL, 3 FROM t",
];

/// The names of the columns count, too.
fn text(rows: Result<Vec<Row>, OxiSqlError>) -> String {
    let rows = rows.expect("rows");
    let rows: Vec<_> = rows
        .iter()
        .map(|row| (row.columns(), row.values()))
        .collect();
    format!("{rows:?}")
}

async fn fresh(history: &[&str]) -> SqliteConnection {
    let conn = SqliteConnection::open_memory().await.expect("open");
    for sql in history {
        conn.execute(sql, &[]).await.expect("the same again");
    }
    conn
}

async fn check(conn: &dyn Connection, history: &[&str], when: &str) {
    let fresh = fresh(history).await;
    for sql in QUESTIONS {
        let wanted = text(fresh.query(sql, &[]).await);
        assert_eq!(text(conn.query(sql, &[]).await), wanted, "{when}: {sql}");
    }
}

async fn check_within(tx: &mut dyn Transaction, history: &[&str], when: &str) {
    let fresh = fresh(history).await;
    for sql in QUESTIONS {
        let wanted = text(fresh.query(sql, &[]).await);
        assert_eq!(text(tx.query(sql, &[]).await), wanted, "{when}: {sql}");
    }
}

/// A directory of its own, which goes with this value.
struct Directory(std::path::PathBuf);

impl Directory {
    fn new(name: &str) -> Self {
        let name = format!("oxisql-pool-{}-{name}", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).expect("a directory");
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        // If it stays, the system removes it some day.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy, Debug)]
enum End {
    Commit,
    Rollback,
    /// The value goes, and nobody has said what is to become of it.
    Dropped,
    Savepoint,
    /// `commit` is refused because of a foreign key.
    Refused,
}

#[tokio::test]
async fn a_pool_notices_changes_of_the_schema() {
    for end in [
        End::Commit,
        End::Rollback,
        End::Dropped,
        End::Savepoint,
        End::Refused,
    ] {
        let files = Directory::new(&format!("{end:?}"));
        let path = files.0.join("pool.db");
        let pool: SqlitePool = new_sqlite_pool(path.to_str().expect("a path"), 3)
            .await
            .expect("pool");
        let (one, two, three) = (
            pool.get().await.expect("one"),
            pool.get().await.expect("two"),
            pool.get().await.expect("three"),
        );
        let mut history = START.to_vec();
        for sql in START {
            one.execute(sql, &[]).await.expect("start");
        }
        for conn in [&one, &two, &three] {
            conn.execute("PRAGMA foreign_keys = ON", &[])
                .await
                .expect("foreign keys");
            check(&**conn, &history, "at the start").await;
        }
        for change in CHANGES {
            let when = format!("{end:?}, {change:?}");
            // The first one changes it within a transaction, which ends in this way or that.
            let mut tx = one.transaction().await.expect("begin");
            if matches!(end, End::Savepoint) {
                tx.savepoint("s").await.expect("savepoint");
            }
            let before = history.len();
            for sql in change.iter().chain(WRITES) {
                tx.execute(sql, &[]).await.expect(sql);
                history.push(sql);
            }
            check_within(&mut *tx, &history, &when).await;
            // Nobody else sees it yet.
            check(&*two, &history[..before], &when).await;
            let kept = match end {
                End::Commit => {
                    tx.commit().await.expect("commit");
                    true
                }
                End::Rollback => {
                    tx.rollback().await.expect("rollback");
                    false
                }
                End::Dropped => {
                    drop(tx);
                    false
                }
                End::Savepoint => {
                    tx.rollback_to_savepoint("s").await.expect("back");
                    check_within(&mut *tx, &history[..before], &when).await;
                    tx.release_savepoint("s").await.expect("release");
                    tx.commit().await.expect("commit");
                    false
                }
                End::Refused => {
                    tx.execute("INSERT INTO child (p) VALUES (99)", &[])
                        .await
                        .expect("a child without a parent");
                    assert!(tx.commit().await.is_err(), "{when}");
                    false
                }
            };
            if !kept {
                history.truncate(before);
                check(&*one, &history, &when).await;
                for sql in *change {
                    one.execute(sql, &[]).await.expect(sql);
                    history.push(sql);
                }
            }
            for conn in [&two, &three, &one] {
                let mut tx = conn.transaction().await.expect("begin");
                check_within(&mut *tx, &history, &when).await;
                for sql in WRITES {
                    tx.execute(sql, &[]).await.expect(sql);
                    history.push(sql);
                }
                check_within(&mut *tx, &history, &when).await;
                tx.commit().await.expect("commit");
                check(&**conn, &history, &when).await;
            }
        }
        let rows = one.query("PRAGMA integrity_check", &[]).await;
        assert!(text(rows).contains("ok"));
    }
}
