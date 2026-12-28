//! A transaction that is dropped, that fails, or whose statement fails.

use oxisql_core::{Connection, OxiSqlError, Value};
use oxisql_sqlite_compat::SqliteConnection;

async fn with_table() -> SqliteConnection {
    let conn = SqliteConnection::open_memory().await.expect("open");
    conn.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v)", &[])
        .await
        .expect("create table");
    conn
}

async fn count(conn: &SqliteConnection) -> i64 {
    let rows = conn
        .query("SELECT count(*) FROM t", &[])
        .await
        .expect("count");
    match rows[0].get_by_index(0) {
        Some(Value::I64(n)) => *n,
        other => panic!("unexpected count: {other:?}"),
    }
}

/// The next statement comes after the rollback, without anything in between.
#[tokio::test]
async fn test_the_statement_after_a_dropped_transaction_is_outside_of_it() {
    let conn = with_table().await;
    let mut tx = conn.transaction().await.expect("begin");
    tx.execute("INSERT INTO t VALUES (1, 'dropped')", &[])
        .await
        .expect("insert");
    drop(tx);
    conn.execute("INSERT INTO t VALUES (2, 'kept')", &[])
        .await
        .expect("insert");
    assert_eq!(count(&conn).await, 1);
    // And it is not taken back later.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert_eq!(count(&conn).await, 1);
    let tx = conn.transaction().await.expect("the connection is free");
    tx.commit().await.expect("commit");
}

/// Dropped where there is no runtime any more: no panic, and rolled back all the same.
#[test]
fn test_a_transaction_is_dropped_outside_of_the_runtime() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let conn = runtime.block_on(with_table());
    let mut tx = runtime.block_on(conn.transaction()).expect("begin");
    runtime
        .block_on(tx.execute("INSERT INTO t VALUES (1, 'dropped')", &[]))
        .expect("insert");
    drop(tx);
    assert_eq!(runtime.block_on(count(&conn)), 0);
}

#[tokio::test]
async fn test_a_panic_inside_of_a_transaction() {
    let conn = with_table().await;
    let inner = conn.clone();
    let task = tokio::spawn(async move {
        let mut tx = inner.transaction().await.expect("begin");
        tx.execute("INSERT INTO t VALUES (1, 'panic')", &[])
            .await
            .expect("insert");
        panic!("made by the test");
    });
    assert!(task.await.expect_err("it has panicked").is_panic());
    assert_eq!(count(&conn).await, 0);
    conn.execute("INSERT INTO t VALUES (2, 'after it')", &[])
        .await
        .expect("insert");
    assert_eq!(count(&conn).await, 1);
}

/// `COMMIT` can fail. The transaction is over then, and the connection is free.
#[tokio::test]
async fn test_a_commit_that_fails_leaves_no_transaction_open() {
    let conn = with_table().await;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON; \
         CREATE TABLE child (t REFERENCES t(id) DEFERRABLE INITIALLY DEFERRED)",
    )
    .await
    .expect("schema");
    let mut tx = conn.transaction().await.expect("begin");
    tx.execute("INSERT INTO t VALUES (1, 'gone')", &[])
        .await
        .expect("insert");
    tx.execute("INSERT INTO child VALUES (99)", &[])
        .await
        .expect("not checked yet");
    let error = tx.commit().await.expect_err("there is no 99");
    let text = error.to_string();
    assert!(
        text.contains("COMMIT failed") && text.contains("FOREIGN KEY constraint failed"),
        "{text}"
    );
    assert_eq!(count(&conn).await, 0);
    let mut tx = conn.transaction().await.expect("the connection is free");
    tx.execute("INSERT INTO t VALUES (2, 'kept')", &[])
        .await
        .expect("insert");
    tx.commit().await.expect("commit");
    assert_eq!(count(&conn).await, 1);
}

/// An error in a statement ends the statement and nothing else, in a transaction, too. The answers are those of SQLite 3.54.
#[tokio::test]
async fn test_a_statement_that_fails_does_not_end_the_transaction() {
    for failing in [
        "INSERT INTO t VALUES (1, 'twice')",
        "SELECT abs(-9223372036854775807 - 1)",
        "SELECT json('{x')",
        "SELECT * FROM nothing",
        "INSERT INTO t VALUES (3, json('{x'))",
    ] {
        let conn = with_table().await;
        let mut tx = conn.transaction().await.expect("begin");
        tx.execute("INSERT INTO t VALUES (1, 'first')", &[])
            .await
            .expect("insert");
        assert!(tx.query(failing, &[]).await.is_err(), "{failing}");
        tx.execute("INSERT INTO t VALUES (2, 'second')", &[])
            .await
            .expect("insert");
        tx.commit().await.expect("commit");
        assert_eq!(count(&conn).await, 2, "{failing}");
    }
}

/// Some errors take back the whole transaction. What follows must not run outside of it then.
#[tokio::test]
async fn test_nothing_runs_after_the_transaction_is_gone() {
    let conn = with_table().await;
    conn.execute("INSERT INTO t VALUES (0, 'before')", &[])
        .await
        .expect("insert");
    let mut tx = conn.transaction().await.expect("begin");
    tx.execute("INSERT INTO t VALUES (1, 'gone')", &[])
        .await
        .expect("insert");
    let error = tx
        .execute("INSERT OR ROLLBACK INTO t VALUES (1, 'twice')", &[])
        .await
        .expect_err("1 is there");
    assert!(
        error.to_string().contains("UNIQUE constraint failed: t.id"),
        "{error}"
    );
    let refused = tx
        .execute("INSERT INTO t VALUES (2, 'alone')", &[])
        .await
        .expect_err("there is no transaction any more");
    let OxiSqlError::Execution(text) = refused else {
        panic!("unexpected error: {refused}");
    };
    assert!(text.contains("the transaction is gone"), "{text}");
    assert!(text.contains("UNIQUE constraint failed: t.id"), "{text}");
    assert!(tx.query("SELECT 1", &[]).await.is_err());
    assert!(tx.commit().await.is_err());
    assert_eq!(count(&conn).await, 1);

    // Rolling back what is gone is no error.
    let mut tx = conn.transaction().await.expect("begin");
    let failing = "INSERT OR ROLLBACK INTO t VALUES (0, 'twice')";
    assert!(tx.execute(failing, &[]).await.is_err());
    tx.rollback().await.expect("rollback");
    assert_eq!(count(&conn).await, 1);
}

/// A long load that commits from time to time within one transaction object.
#[tokio::test]
async fn test_a_transaction_can_be_ended_and_begun_by_statements() {
    let conn = with_table().await;
    let mut tx = conn.transaction().await.expect("begin");
    for id in 0i64..6 {
        tx.execute("INSERT INTO t VALUES ($1, 'part')", &[&id])
            .await
            .expect("insert");
        if id % 2 == 1 {
            tx.execute("COMMIT", &[]).await.expect("commit");
            tx.execute("BEGIN", &[]).await.expect("begin");
        }
    }
    tx.execute("INSERT INTO t VALUES (6, 'last')", &[])
        .await
        .expect("insert");
    tx.rollback().await.expect("rollback");
    assert_eq!(count(&conn).await, 6);
}
