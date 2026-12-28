//! What several test files need.

use crate::{Builder, Connection, Error, Result, Rows, Value};
use std::future::Future;

/// Runs without any runtime around it.
pub(crate) fn run<F: Future>(future: F) -> F::Output {
    crate::timer::block_on(future)
}

/// Runs in a runtime, on several threads.
pub(crate) fn run_in_tokio<F: Future>(future: F) -> F::Output {
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    let runtime = runtime.worker_threads(4).enable_all().build();
    runtime.expect("a runtime").block_on(future)
}

/// A new database in memory.
pub(crate) async fn connection() -> Result<Connection> {
    Builder::new_local(":memory:").build().await?.connect()
}

/// A directory of its own for the files of a test. When the test is over, none of them may hold what belongs into the memory of the
/// engine only: the form in which it sees the conditions of partial indexes, the names of our own statements, the first page as the
/// engine writes it.
pub(crate) struct Directory(tempfile::TempDir);

impl std::ops::Deref for Directory {
    type Target = tempfile::TempDir;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        for entry in std::fs::read_dir(self.0.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let Ok(bytes) = std::fs::read(entry.path()) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            for own in [
                "\"oxisql: ",
                "/* as it is */",
                "the view was not read to its end",
                "NOT (NOT (",
                "NOT(NOT(",
            ] {
                assert!(!text.contains(own), "{:?} holds {own:?}", entry.path());
            }
            // The form of a collation that nobody knows: see `dialect/grammar.rs`.
            for behind in text.split("COLLATE \"").skip(1) {
                let name = behind.split('"').next().unwrap_or_default();
                assert!(!name.ends_with(' '), "{:?} holds {name:?}", entry.path());
            }
            if bytes.starts_with(b"SQLite format 3\0") {
                assert_eq!(
                    bytes.get(48..52),
                    Some(&[0; 4][..]),
                    "{:?} has the mark of the earlier versions",
                    entry.path()
                );
            }
        }
    }
}

/// The path of a file that is not there yet, in a directory of its own, which goes with the first value.
pub(crate) fn on_disk() -> (Directory, String) {
    let files = tempfile::tempdir().expect("a directory");
    let path = files.path().join("test.db");
    let path = path.to_str().expect("a path in UTF-8").to_owned();
    (Directory(files), path)
}

/// Statements without rows.
pub(crate) async fn each(conn: &Connection, script: &str) -> Result<()> {
    for sql in script.split_terminator(';') {
        conn.execute(sql, ()).await?;
    }
    Ok(())
}

/// How the engine reads what a statement needs.
pub(crate) async fn plan(conn: &Connection, sql: &str) -> Result<String> {
    let mut rows = conn.query(&format!("EXPLAIN QUERY PLAN {sql}"), ()).await?;
    let mut plan = String::new();
    while let Some(row) = rows.next().await? {
        if let Value::Text(line) = row.get_value(3)? {
            plan += &line;
            plan.push('\n');
        }
    }
    Ok(plan)
}

/// The first value of the first row.
pub(crate) async fn one(conn: &Connection, sql: &str) -> Result<Value> {
    let row = conn.query(sql, ()).await?.next().await?;
    row.ok_or_else(|| Error::SqlExecutionFailure("no row".into()))?
        .get_value(0)
}

/// The rows as text, in a fixed order.
pub(crate) async fn shown(mut rows: Rows) -> Result<String> {
    let mut all = Vec::new();
    while let Some(row) = rows.next().await? {
        let values = row.into_values().into_iter().map(|value| match value {
            Value::Null => "NULL".to_owned(),
            Value::Integer(number) => number.to_string(),
            Value::Real(number) => format!("{number:?}"),
            Value::Text(text) => format!("'{text}'"),
            Value::Blob(bytes) => format!(
                "x'{}'",
                bytes
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            ),
        });
        all.push(values.collect::<Vec<_>>().join("|"));
    }
    all.sort();
    Ok(all.join(" "))
}

/// The rows of a statement as text.
pub(crate) async fn answer(conn: &Connection, sql: &str) -> Result<String> {
    shown(conn.query(sql, ()).await?).await
}

/// Statements, and beside each its rows.
pub(crate) async fn play(conn: &Connection, script: &[(&str, &str)]) -> Result<()> {
    for (sql, wanted) in script {
        let found = answer(conn, sql)
            .await
            .map_err(|error| Error::SqlExecutionFailure(format!("{sql}: {error}")))?;
        assert_eq!(found, *wanted, "{sql}");
    }
    Ok(())
}

/// The first column, which has only whole numbers.
pub(crate) async fn ints(conn: &Connection, sql: &str) -> Result<Vec<i64>> {
    let mut rows = conn.query(sql, ()).await?;
    let mut all = Vec::new();
    while let Some(row) = rows.next().await? {
        match row.get_value(0)? {
            Value::Integer(number) => all.push(number),
            other => panic!("{other:?} is no whole number"),
        }
    }
    Ok(all)
}

/// Another program with this crate: this test program once more, which does what it is told.
#[cfg(not(target_family = "wasm"))]
pub(crate) struct Other {
    child: std::process::Child,
    answers: std::io::Lines<std::io::BufReader<std::process::ChildStdout>>,
}

#[cfg(not(target_family = "wasm"))]
const PATH: &str = "OXISQLITE_OTHER_PROGRAM";

#[cfg(not(target_family = "wasm"))]
impl Other {
    /// Starts it. It opens the file; what comes of it is the second value: "open", or the error.
    pub(crate) fn start(path: &str) -> (Self, String) {
        use std::io::BufRead;
        use std::process::{Command, Stdio};
        let mut child = Command::new(std::env::current_exe().expect("a path"))
            .args(["--exact", "tests::support::other_program", "--nocapture"])
            .env(PATH, path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("another process");
        let answers = std::io::BufReader::new(child.stdout.take().expect("its output")).lines();
        let mut other = Self { child, answers };
        let opened = other.answer();
        (other, opened)
    }

    /// Runs a statement: the number of rows that it has changed, the first column of its rows, or the error.
    pub(crate) fn ask(&mut self, sql: &str) -> String {
        self.tell(sql);
        self.answer()
    }

    pub(crate) fn tell(&mut self, sql: &str) {
        use std::io::Write;
        let input = self.child.stdin.as_mut().expect("its input");
        writeln!(input, "{sql}").expect("it listens");
    }

    pub(crate) fn answer(&mut self) -> String {
        for line in self.answers.by_ref() {
            let line = line.expect("its output");
            // Everything else comes from the test program itself.
            if let Some(answer) = line.split_once("answer: ").map(|(_, answer)| answer) {
                return answer.to_owned();
            }
        }
        "it has ended".to_owned()
    }

    /// Ends it in good order.
    pub(crate) fn end(mut self) {
        drop(self.child.stdin.take());
        self.child.wait().expect("its end");
    }

    /// Ends it as a power failure would.
    pub(crate) fn kill(mut self) {
        self.child.kill().expect("its end");
        self.child.wait().expect("its end");
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn other_program() {
    let Ok(path) = std::env::var(PATH) else {
        return; // an ordinary test run
    };
    let opened = run(async {
        let database = Builder::new_local(&path).build().await?;
        Ok::<_, Error>(database)
    });
    let conn = match opened.and_then(|database| database.connect()) {
        Ok(conn) => conn,
        Err(error) => {
            println!("answer: {error}");
            return;
        }
    };
    println!("answer: open");
    for sql in std::io::stdin().lines() {
        let sql = sql.expect("an order");
        let answer = run(async {
            let mut rows = conn.query(&sql, ()).await?;
            let mut all = Vec::new();
            while let Some(row) = rows.next().await? {
                all.push(match row.get_value(0)? {
                    Value::Integer(number) => number.to_string(),
                    Value::Text(text) => text,
                    other => format!("{other:?}"),
                });
            }
            Ok::<_, Error>(if all.is_empty() {
                format!("changed {}", conn.changes()?)
            } else {
                all.join(",")
            })
        });
        println!(
            "answer: {}",
            answer.unwrap_or_else(|error| error.to_string())
        );
    }
}
