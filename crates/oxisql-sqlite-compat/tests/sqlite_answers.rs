//! The answers of the engine beside those of SQLite.
//!
//! `sqlite/*.sql` are scripts that SQLite's own shell can read, and `sqlite/*.txt` is what it has answered. The first line of
//! each script says how to write its answers again, after a change of the script.

use oxisql_core::{Connection, OxiSqlError, Value};
use oxisql_sqlite_compat::SqliteConnection;

const QUERIES: (&str, &str) = (
    include_str!("sqlite/queries.sql"),
    include_str!("sqlite/queries.txt"),
);
const WRITES: (&str, &str) = (
    include_str!("sqlite/writes.sql"),
    include_str!("sqlite/writes.txt"),
);

/// A row as the shell prints it with `.mode quote`.
fn row(line: &str) -> Vec<Value> {
    let mut values = Vec::new();
    let mut rest = line;
    loop {
        let hex = rest.strip_prefix("X'").or(rest.strip_prefix("x'"));
        if let Some(text) = hex.or(rest.strip_prefix('\'')) {
            let mut end = 0;
            loop {
                end += text[end..].find('\'').expect("the end of a text");
                if !text[end + 1..].starts_with('\'') {
                    break;
                }
                end += 2;
            }
            let content = text[..end].replace("''", "'");
            values.push(match hex {
                None => Value::Text(content),
                Some(_) => Value::Blob(
                    (0..content.len() / 2)
                        .map(|i| u8::from_str_radix(&content[2 * i..2 * i + 2], 16).expect("hex"))
                        .collect(),
                ),
            });
            rest = &text[end + 1..];
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            values.push(match &rest[..end] {
                "NULL" => Value::Null,
                "Inf" | "9.0e+999" => Value::F64(f64::INFINITY),
                "-Inf" | "-9.0e+999" => Value::F64(f64::NEG_INFINITY),
                number if number.contains(['.', 'e']) => Value::F64(number.parse().expect(number)),
                number => Value::I64(number.parse().expect(number)),
            });
            rest = &rest[end..];
        }
        match rest.strip_prefix(',') {
            Some(more) => rest = more,
            None => return values,
        }
    }
}

struct Part<'a> {
    name: &'a str,
    statements: Vec<&'a str>,
}

/// The parts of a script. The first one has no name and gives no rows.
fn parts(script: &str) -> Vec<Part<'_>> {
    let mut parts = vec![Part {
        name: "the preparation",
        statements: Vec::new(),
    }];
    for line in script.lines() {
        if let Some(name) = line.strip_prefix(".print # ") {
            let statements = Vec::new();
            parts.push(Part { name, statements });
        } else if !line.starts_with("--") && !line.starts_with('.') {
            let part = parts.last_mut().expect("there is always one");
            part.statements.push(line);
        }
    }
    parts
}

fn answers(text: &str) -> Vec<(&str, Vec<Vec<Value>>)> {
    let mut answers: Vec<(&str, Vec<_>)> = Vec::new();
    for line in text.lines() {
        match line.strip_prefix("# ") {
            Some(name) => answers.push((name, Vec::new())),
            None => answers.last_mut().expect("a name").1.push(row(line)),
        }
    }
    answers
}

async fn run(conn: &SqliteConnection, part: &Part<'_>) -> Result<Vec<Vec<Value>>, OxiSqlError> {
    let mut found = Vec::new();
    for (i, statement) in part.statements.iter().enumerate() {
        let answer = conn.query(statement, &[]).await;
        if part.name.ends_with("fails") && i + 1 == part.statements.len() {
            return match answer {
                Err(_) => Ok(found),
                Ok(_) => Err(OxiSqlError::Other(format!("no error: {statement}"))),
            };
        }
        let rows = answer.map_err(|e| OxiSqlError::Other(format!("{e}: {statement}")))?;
        found.extend(rows.into_iter().map(|row| row.into_values()));
    }
    Ok(found)
}

/// Runs a script and gives the parts whose answers are not those of SQLite. `more` runs after the preparation.
async fn differences(conn: &SqliteConnection, script: (&str, &str), more: &str) -> Vec<String> {
    let parts = parts(script.0);
    let answers = answers(script.1);
    assert_eq!(
        parts.len(),
        answers.len() + 1,
        "the answers do not fit the script"
    );
    run(conn, &parts[0]).await.expect("the preparation");
    conn.execute_batch(more)
        .await
        .expect("what comes after the preparation");
    let mut differences = Vec::new();
    for (part, (name, expected)) in parts[1..].iter().zip(answers) {
        assert_eq!(part.name, name, "the answers do not fit the script");
        let difference = match run(conn, part).await {
            Err(error) => error.to_string(),
            Ok(found) => {
                let lines = |rows: &[Vec<Value>]| {
                    let mut lines: Vec<_> = rows.iter().map(|row| format!("{row:?}")).collect();
                    if !name.ends_with("in order") {
                        lines.sort();
                    }
                    lines
                };
                let (found, expected) = (lines(&found), lines(&expected));
                if found == expected {
                    continue;
                }
                format!("SQLite: {expected:?}\n   here: {found:?}")
            }
        };
        let statements = part.statements.join("\n        ");
        differences.push(format!("{name}: {statements}\n {difference}"));
    }
    differences
}

fn no_differences(differences: Vec<String>) {
    let count = differences.len();
    assert_eq!(count, 0, "{count} wrong:\n{}", differences.join("\n"));
}

const INDEXES: &str = "
    CREATE INDEX t1 ON t (n);
    CREATE INDEX t2 ON t (c, n DESC);
    CREATE INDEX t3 ON t (s);
    CREATE INDEX t4 ON t (r);
    CREATE INDEX t5 ON t (s COLLATE NOCASE);
    CREATE UNIQUE INDEX u1 ON u (t_id, v, id);
    CREATE INDEX u2 ON u (v) WHERE v > 2;
    ANALYZE;
";

#[tokio::test]
async fn test_queries() {
    let conn = SqliteConnection::open_memory().await.expect("open");
    no_differences(differences(&conn, QUERIES, "").await);
}

/// An index changes the way to an answer, and never the answer.
#[tokio::test]
async fn test_queries_with_indexes() {
    let conn = SqliteConnection::open_memory().await.expect("open");
    no_differences(differences(&conn, QUERIES, INDEXES).await);
}

#[tokio::test]
async fn test_changes() {
    let conn = SqliteConnection::open_memory().await.expect("open");
    no_differences(differences(&conn, WRITES, "").await);
}

/// The schema and the rows of all tables.
async fn contents(conn: &SqliteConnection) -> Vec<Vec<Value>> {
    let schema = "SELECT type, name, sql FROM sqlite_schema ORDER BY type, name";
    let schema = conn.query(schema, &[]).await.expect("schema");
    let mut contents: Vec<_> = schema.into_iter().map(|row| row.into_values()).collect();
    for table in conn.tables().await.expect("tables") {
        contents.push(vec![Value::Text(table.name.clone())]);
        let rows = format!("SELECT * FROM \"{}\" NOT INDEXED", table.name);
        let rows = conn.query(&rows, &[]).await.expect("rows");
        contents.extend(rows.into_iter().map(|row| row.into_values()));
    }
    contents
}

/// The same with a file, and what is there after it is opened again.
#[tokio::test]
async fn test_changes_in_a_file() {
    let directory = tempfile::tempdir().expect("directory");
    let path = directory.path().join("changes.db");
    let path = path.to_str().expect("a path in UTF-8");
    let conn = SqliteConnection::open(path).await.expect("open");
    no_differences(differences(&conn, WRITES, "").await);
    let before = contents(&conn).await;
    drop(conn);
    let conn = SqliteConnection::open(path).await.expect("open again");
    assert!(before.len() > 50, "{before:?}");
    assert_eq!(contents(&conn).await, before);
    let answer = conn
        .query("PRAGMA integrity_check", &[])
        .await
        .expect("check");
    assert_eq!(answer[0].get_by_index(0), Some(&Value::Text("ok".into())));
}
