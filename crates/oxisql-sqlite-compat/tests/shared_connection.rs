//! Several tasks with one connection: what one of them does never ends up in the transaction of another one.

use oxisql_core::{Connection, OxiSqlError, Value};
use oxisql_sqlite_compat::SqliteConnection;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;

async fn with_table() -> SqliteConnection {
    let conn = SqliteConnection::open_memory().await.expect("open");
    conn.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, who TEXT)", &[])
        .await
        .expect("create table");
    conn
}

async fn ids(conn: &SqliteConnection) -> Vec<i64> {
    let rows = conn
        .query("SELECT id FROM t ORDER BY id", &[])
        .await
        .expect("select");
    rows.iter()
        .map(|row| match row.get_by_index(0) {
            Some(Value::I64(id)) => *id,
            other => panic!("unexpected id: {other:?}"),
        })
        .collect()
}

/// A row that another task inserts while a transaction is open must not go when the transaction is rolled back.
#[tokio::test]
async fn test_a_write_of_another_task_survives_the_rollback() {
    let conn = with_table().await;
    let mut tx = conn.transaction().await.expect("begin");
    tx.execute("INSERT INTO t VALUES (1, 'transaction')", &[])
        .await
        .expect("insert in the transaction");

    let other = conn.clone();
    let (started, wait) = oneshot::channel();
    let task = tokio::spawn(async move {
        started.send(()).expect("the test is there");
        other
            .execute("INSERT INTO t VALUES (2, 'other task')", &[])
            .await
    });
    wait.await.expect("the task runs");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!task.is_finished(), "it has to wait for the transaction");

    tx.rollback().await.expect("rollback");
    assert_eq!(task.await.expect("task").expect("insert"), 1);
    assert_eq!(ids(&conn).await, [2]);
}

/// Nor may another task see what the transaction has not committed.
#[tokio::test]
async fn test_a_read_of_another_task_sees_only_what_is_committed() {
    let conn = with_table().await;
    let mut tx = conn.transaction().await.expect("begin");
    tx.execute("INSERT INTO t VALUES (1, 'transaction')", &[])
        .await
        .expect("insert");
    let other = conn.clone();
    let reader = tokio::spawn(async move { ids(&other).await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    drop(tx);
    assert_eq!(reader.await.expect("reader"), Vec::<i64>::new());
}

/// The task of the transaction can go on with the connection, and with statements that it has prepared before.
#[tokio::test]
async fn test_the_same_task_works_inside_of_its_transaction() {
    let conn = with_table().await;
    let mut insert = conn
        .prepare("INSERT INTO t VALUES ($1, 'prepared')")
        .await
        .expect("prepare");
    for commit in [false, true] {
        let tx = conn.transaction().await.expect("begin");
        for id in 1i64..=3 {
            assert_eq!(insert.execute(&[&id]).await.expect("insert"), 1);
        }
        assert_eq!(ids(&conn).await, [1, 2, 3]);
        if commit {
            tx.commit().await.expect("commit");
        } else {
            tx.rollback().await.expect("rollback");
            assert_eq!(ids(&conn).await, Vec::<i64>::new());
        }
    }
    assert_eq!(ids(&conn).await, [1, 2, 3]);
}

/// Transactions of many tasks on clones of one connection run one after the other, and each is whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_many_transactions_on_one_connection() {
    let conn = with_table().await;
    conn.execute("CREATE TABLE sum (n INTEGER)", &[])
        .await
        .expect("create");
    conn.execute("INSERT INTO sum VALUES (0)", &[])
        .await
        .expect("insert");
    let tasks: Vec<_> = (0i64..40)
        .map(|i| {
            let conn = conn.clone();
            tokio::spawn(async move {
                let mut tx = conn.transaction().await?;
                let rows = tx.query("SELECT n FROM sum", &[]).await?;
                let Some(Value::I64(n)) = rows[0].get_by_index(0).cloned() else {
                    panic!("no number: {rows:?}");
                };
                tokio::task::yield_now().await;
                tx.execute("UPDATE sum SET n = $1", &[&(n + 1)]).await?;
                tx.execute("INSERT INTO t VALUES ($1, 'task')", &[&i])
                    .await?;
                match i % 4 {
                    0 => tx.rollback().await,
                    1 => {
                        drop(tx);
                        Ok(())
                    }
                    _ => tx.commit().await,
                }
            })
        })
        .collect();
    for task in tasks {
        task.await.expect("task").expect("transaction");
    }
    let rows = conn.query("SELECT n FROM sum", &[]).await.expect("select");
    assert_eq!(rows[0].get_by_index(0), Some(&Value::I64(20)));
    let expected: Vec<i64> = (0..40).filter(|i| i % 4 > 1).collect();
    assert_eq!(ids(&conn).await, expected);
}

/// Futures that one task drives together take turns with their transactions, too.
#[tokio::test]
async fn test_transactions_joined_in_one_task() {
    let conn = with_table().await;
    let add = |id: i64| {
        let conn = &conn;
        async move {
            let mut tx = conn.transaction().await?;
            tokio::task::yield_now().await;
            tx.execute("INSERT INTO t VALUES ($1, 'joined')", &[&id])
                .await?;
            tokio::task::yield_now().await;
            tx.commit().await
        }
    };
    let (a, b, c) = tokio::join!(add(1), add(2), add(3));
    for answer in [a, b, c] {
        answer.expect("transaction");
    }
    assert_eq!(ids(&conn).await, [1, 2, 3]);
}

/// A transaction whose task is given up in the middle leaves nothing behind, and the connection is free at once.
#[tokio::test]
async fn test_a_cancelled_transaction_is_rolled_back() {
    let conn = Arc::new(with_table().await);
    let inner = conn.clone();
    let work = async move {
        let mut tx = inner.transaction().await?;
        tx.execute("INSERT INTO t VALUES (1, 'cancelled')", &[])
            .await?;
        std::future::pending::<()>().await;
        tx.commit().await
    };
    let answer = tokio::time::timeout(Duration::from_millis(20), work).await;
    assert!(answer.is_err(), "it never ends by itself");
    conn.execute("INSERT INTO t VALUES (2, 'after it')", &[])
        .await
        .expect("insert");
    assert_eq!(ids(&conn).await, [2]);

    // The same with a task that is aborted.
    let inner = conn.clone();
    let (started, wait) = oneshot::channel();
    let task = tokio::spawn(async move {
        let mut tx = inner.transaction().await.expect("begin");
        tx.execute("DELETE FROM t", &[]).await.expect("delete");
        started.send(()).expect("the test is there");
        std::future::pending::<()>().await;
    });
    wait.await.expect("the task runs");
    task.abort();
    assert!(task.await.is_err());
    assert_eq!(ids(&conn).await, [2]);
}

/// A `BEGIN` that is sent as a statement belongs to the connection, with all its clones.
#[tokio::test]
async fn test_a_raw_begin_belongs_to_all_clones() {
    let conn = with_table().await;
    conn.execute("BEGIN", &[]).await.expect("begin");
    let other = conn.clone();
    tokio::spawn(async move {
        other
            .execute("INSERT INTO t VALUES (1, 'clone')", &[])
            .await
    })
    .await
    .expect("task")
    .expect("insert");
    let error = match conn.transaction().await {
        Err(OxiSqlError::Other(text)) => text,
        Err(other) => panic!("unexpected error: {other}"),
        Ok(_) => panic!("a transaction within a transaction"),
    };
    assert!(error.starts_with("BEGIN failed: "), "{error}");
    conn.execute("ROLLBACK", &[]).await.expect("rollback");
    assert_eq!(ids(&conn).await, Vec::<i64>::new());
}

/// The same connection, and nothing of tokio around it.
#[test]
fn test_threads_without_a_runtime_share_a_connection() {
    let conn = block_on(with_table());
    let threads: Vec<_> = (0i64..4)
        .map(|thread| {
            let conn = conn.clone();
            std::thread::spawn(move || {
                block_on(async {
                    for i in 0i64..10 {
                        let mut tx = conn.transaction().await?;
                        tx.execute(
                            "INSERT INTO t VALUES ($1, 'thread')",
                            &[&(thread * 100 + i)],
                        )
                        .await?;
                        if i % 2 == 0 {
                            tx.commit().await?;
                        }
                    }
                    Ok::<_, OxiSqlError>(())
                })
            })
        })
        .collect();
    for thread in threads {
        thread.join().expect("thread").expect("transaction");
    }
    assert_eq!(block_on(ids(&conn)).len(), 20);
}

/// The smallest executor there is.
fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Arc::new(Unpark(std::thread::current())).into();
    let mut future = std::pin::pin!(future);
    loop {
        if let std::task::Poll::Ready(output) = future
            .as_mut()
            .poll(&mut std::task::Context::from_waker(&waker))
        {
            return output;
        }
        std::thread::park();
    }
}
