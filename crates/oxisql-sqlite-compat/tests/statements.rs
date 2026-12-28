//! Every kind of statement through every call, with the numbers of changed rows and the rows that SQLite 3.54 gives.

use oxisql_core::{Connection, OxiSqlError, Row, Value};
use oxisql_sqlite_compat::SqliteConnection;

const SETUP: &str = "
    CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, n REAL DEFAULT 1.5);
    CREATE INDEX t_n ON t (n);
    CREATE VIEW v AS SELECT id, name FROM t;
    INSERT INTO t VALUES (1, 'one', 1), (2, 'two', 2.5), (3, 'three', NULL);
    CREATE TABLE c (t INTEGER REFERENCES t (id));
    INSERT INTO c VALUES (2);
    CREATE TRIGGER g AFTER INSERT ON c BEGIN UPDATE t SET n = 9 WHERE id = new.t; END;";

/// The statement, the number of changed rows, and its rows with `|` between the columns and a blank between the rows. One is
/// not as in SQLite: `mmap_size` is always 0 here.
#[rustfmt::skip]
const STATEMENTS: &[(&str, u64, &str)] = &[
    ("PRAGMA journal_mode", 0, "wal"),
    ("PRAGMA journal_mode = WAL", 0, "wal"),
    ("PRAGMA journal_mode=DELETE", 0, "delete"),
    ("PRAGMA main.journal_mode = 'wal'", 0, "wal"),
    ("pragma JOURNAL_MODE(wal)", 0, "wal"),
    ("PRAGMA user_version", 0, "0"),
    ("PRAGMA user_version = 7", 0, ""),
    ("PRAGMA application_id = 5", 0, ""),
    ("PRAGMA foreign_keys", 0, "0"),
    ("PRAGMA foreign_keys = ON", 0, ""),
    ("PRAGMA synchronous = NORMAL", 0, ""),
    ("PRAGMA busy_timeout = 1000", 0, "1000"),
    ("PRAGMA cache_size = -2000", 0, ""),
    ("PRAGMA cache_size", 0, "-2000"),
    ("PRAGMA temp_store = MEMORY", 0, ""),
    ("PRAGMA mmap_size = 268435456", 0, "0"),
    ("PRAGMA page_size", 0, "4096"),
    ("PRAGMA page_count", 0, "5"),
    ("PRAGMA freelist_count", 0, "0"),
    ("PRAGMA encoding", 0, "UTF-8"),
    ("PRAGMA encoding = 'UTF-8'", 0, ""),
    ("PRAGMA auto_vacuum", 0, "0"),
    ("PRAGMA query_only = ON", 0, ""),
    ("PRAGMA query_only", 0, "0"),
    ("PRAGMA wal_autocheckpoint", 0, "1000"),
    ("PRAGMA wal_checkpoint(TRUNCATE)", 0, "0|0|0"),
    ("PRAGMA table_info(t)", 0, "0|id|INTEGER|0|NULL|1 1|name|TEXT|1|NULL|0 2|n|REAL|0|1.5|0"),
    ("PRAGMA main.table_info('t')", 0, "0|id|INTEGER|0|NULL|1 1|name|TEXT|1|NULL|0 2|n|REAL|0|1.5|0"),
    ("PRAGMA table_xinfo(t)", 0, "0|id|INTEGER|0|NULL|1|0 1|name|TEXT|1|NULL|0|0 2|n|REAL|0|1.5|0|0"),
    ("PRAGMA table_list(t)", 0, "main|t|table|3|0|0"),
    ("PRAGMA index_list(t)", 0, "0|t_n|0|c|0 1|sqlite_autoindex_t_1|1|u|0"),
    ("PRAGMA index_info(t_n)", 0, "0|2|n"),
    ("PRAGMA foreign_key_list(c)", 0, "0|0|t|t|id|NO ACTION|NO ACTION|NONE"),
    ("PRAGMA foreign_key_check", 0, ""),
    ("PRAGMA integrity_check", 0, "ok"),
    ("PRAGMA quick_check", 0, "ok"),
    ("PRAGMA optimize", 0, ""),
    ("PRAGMA shrink_memory", 0, ""),
    ("PRAGMA secure_delete = OFF", 0, "0"),
    ("PRAGMA nothing_like_this", 0, ""),
    ("SELECT * FROM t ORDER BY id", 0, "1|one|1.0 2|two|2.5 3|three|NULL"),
    ("VALUES (1, 'a'), (2, 'b')", 0, "1|a 2|b"),
    ("WITH w AS (SELECT 5 AS x) SELECT x FROM w", 0, "5"),
    ("SELECT name, pk FROM pragma_table_info('t')", 0, "id|1 name|0 n|0"),
    ("INSERT INTO t (name) VALUES ('four')", 1, ""),
    ("INSERT INTO t (name) VALUES ('five'), ('six') RETURNING id, name", 2, "4|five 5|six"),
    ("REPLACE INTO t (id, name) VALUES (1, 'uno')", 1, ""),
    ("INSERT INTO t (name) VALUES ('one') ON CONFLICT (name) DO UPDATE SET n = 7", 1, ""),
    ("INSERT OR IGNORE INTO t (name) VALUES ('one')", 0, ""),
    ("INSERT INTO c SELECT id FROM t", 3, ""),
    ("UPDATE t SET n = 0", 3, ""),
    ("UPDATE t SET n = 5 WHERE id = 1 RETURNING n", 1, "5.0"),
    ("UPDATE t SET n = c.t FROM c WHERE c.t = t.id", 1, ""),
    ("DELETE FROM t WHERE id = 3 RETURNING *", 1, "3|three|NULL"),
    ("DELETE FROM t", 3, ""),
    ("CREATE TABLE u (a, b)", 0, ""),
    ("CREATE TABLE IF NOT EXISTS t (a)", 0, ""),
    ("CREATE TABLE u AS SELECT * FROM t", 0, ""),
    ("CREATE TEMP TABLE u (a)", 0, ""),
    ("CREATE TABLE u (a INTEGER PRIMARY KEY AUTOINCREMENT, b)", 0, ""),
    ("CREATE TABLE u (a TEXT PRIMARY KEY, b) WITHOUT ROWID", 0, ""),
    ("CREATE TABLE u (a INT) STRICT", 0, ""),
    ("CREATE UNIQUE INDEX i ON t (name, n)", 0, ""),
    ("CREATE INDEX IF NOT EXISTS t_n ON t (n)", 0, ""),
    ("CREATE INDEX i ON t (n) WHERE n > 1", 0, ""),
    ("CREATE INDEX i ON t (lower(name))", 0, ""),
    ("CREATE VIEW w (x) AS SELECT id FROM t", 0, ""),
    ("CREATE TEMP VIEW w AS SELECT id FROM t", 0, ""),
    ("CREATE TRIGGER h BEFORE DELETE ON t BEGIN SELECT raise(ABORT, 'no'); END", 0, ""),
    ("DROP TRIGGER g", 0, ""),
    ("DROP VIEW v", 0, ""),
    ("DROP INDEX t_n", 0, ""),
    ("DROP INDEX IF EXISTS none_such", 0, ""),
    ("DROP TABLE c", 0, ""),
    ("DROP TABLE IF EXISTS none_such", 0, ""),
    ("ALTER TABLE t RENAME TO tt", 0, ""),
    ("ALTER TABLE t RENAME COLUMN n TO number", 0, ""),
    ("ALTER TABLE t ADD COLUMN more TEXT DEFAULT 'x'", 0, ""),
    ("REINDEX", 0, ""),
    ("REINDEX t", 0, ""),
    ("ANALYZE", 0, ""),
    ("VACUUM", 0, ""),
    ("BEGIN", 0, ""),
    ("BEGIN IMMEDIATE", 0, ""),
    ("BEGIN EXCLUSIVE TRANSACTION", 0, ""),
    ("SAVEPOINT s", 0, ""),
    ("ATTACH ':memory:' AS m", 0, ""),
    ("SELECT last_insert_rowid(), changes(), total_changes()", 0, "1|1|4"),
    ("SELECT 'a;b';", 0, "a;b"),
    ("-- nothing", 0, ""),
    ("/* first */ SELECT 2 -- last", 0, "2"),
    ("PRAGMA application_id", 0, "0"),
    ("PRAGMA application_id = 0", 0, ""),
    ("PRAGMA application_id = 0x47504b47", 0, ""),
    ("PRAGMA application_id = 1196444487", 0, ""),
    ("PRAGMA main.user_version", 0, "0"),
    ("PRAGMA user_version = 10300", 0, ""),
    ("/* the schema */ PRAGMA schema_version -- and nothing else", 0, "5"),
    ("PRAGMA cache_size = 2000", 0, ""),
    ("PRAGMA integrity_check(5)", 0, "ok"),
    ("PRAGMA wal_checkpoint", 0, "0|0|0"),
    ("PRAGMA wal_checkpoint(passive)", 0, "0|0|0"),
    ("PRAGMA main.index_list ( t )", 0, "0|t_n|0|c|0 1|sqlite_autoindex_t_1|1|u|0"),
    ("PRAGMA foreign_key_list(t)", 0, ""),
    ("PRAGMA user_version = '7'", 0, ""),
    (r#"PRAGMA cache_size = "-2000""#, 0, ""),
    ("PRAGMA analysis_limit", 0, "0"),
    ("PRAGMA journal_size_limit", 0, "-1"),
    ("PRAGMA threads", 0, "0"),
    ("SELECT id FROM t INDEXED BY t_n WHERE n > 1 ORDER BY id", 0, "2"),
    ("SELECT id, row_number() OVER (ORDER BY name) FROM t ORDER BY id", 0, "1|1 2|3 3|2"),
    ("SELECT count(*) FILTER (WHERE n > 1), total(n) FROM t", 0, "1|3.5"),
    ("WITH RECURSIVE k(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM k WHERE x < 3) SELECT x FROM k", 0, "1 2 3"),
    ("WITH w AS (SELECT 2 AS x) DELETE FROM t WHERE id IN (SELECT x FROM w)", 1, ""),
    ("WITH w AS (SELECT 'w' AS x) INSERT INTO t (name) SELECT x FROM w RETURNING id", 1, "4"),
    ("SELECT name FROM sqlite_master WHERE type = 'index' ORDER BY name", 0, "sqlite_autoindex_t_1 t_n"),
    ("SELECT name FROM t WHERE name LIKE 'T%' AND name GLOB 't*' ORDER BY id", 0, "two three"),
    ("SELECT strftime('%Y-%m-%d', 0, 'unixepoch')", 0, "1970-01-01"),
    ("SELECT t.id, c.t FROM t LEFT JOIN c ON c.t = t.id ORDER BY 1", 0, "1|NULL 2|2 3|NULL"),
    ("SELECT 3 UNION SELECT 1 ORDER BY 1", 0, "1 3"),
    ("CREATE TABLE u (a TEXT NOT NULL DEFAULT (strftime('%Y', 'now')), b INTEGER REFERENCES t (id) NOT NULL)", 0, ""),
    ("CREATE TABLE u (a, b, UNIQUE (b, a))", 0, ""),
    ("CREATE UNIQUE INDEX i ON t (name) WHERE n IS NOT NULL", 0, ""),
    ("CREATE TRIGGER h AFTER UPDATE OF n ON t WHEN new.n > 3 BEGIN INSERT INTO c VALUES (new.id); DELETE FROM c WHERE t = old.id; END", 0, ""),
    ("INSERT INTO t (id, name) SELECT id + 10, name || 'x' FROM t", 3, ""),
    ("INSERT INTO c VALUES (1) RETURNING t", 1, "1"),
    ("INSERT INTO c DEFAULT VALUES", 1, ""),
    ("INSERT OR REPLACE INTO t (id, name, n) VALUES (1, 'two', 5)", 1, ""),
    ("UPDATE t SET (name, n) = ('x', 2) WHERE id = 1", 1, ""),
    ("UPDATE OR IGNORE t SET name = 'two'", 1, ""),
    ("DELETE FROM t WHERE id IN (SELECT t FROM c)", 1, ""),
    ("DELETE FROM t WHERE id = 99", 0, ""),
];

/// These are errors, because nothing would happen where SQLite does something.
const REFUSED: &[(&str, &str)] = &[
    (
        "PRAGMA case_sensitive_like = ON",
        "does not have PRAGMA case_sensitive_like",
    ),
    (
        "PRAGMA recursive_triggers = 1",
        "does not have PRAGMA recursive_triggers",
    ),
    (
        "PRAGMA secure_delete = FAST",
        "does not have PRAGMA secure_delete",
    ),
    (
        "PRAGMA legacy_alter_table = yes",
        "does not have PRAGMA legacy_alter_table",
    ),
    (
        "PRAGMA writable_schema = ON",
        "does not have PRAGMA writable_schema",
    ),
    ("PRAGMA encoding = 'UTF-16le'", "only in UTF-8"),
    ("PRAGMA data_version", "does not have PRAGMA data_version"),
];

fn text(rows: &[Row]) -> String {
    let value = |value: &Value| match value {
        Value::Null => "NULL".to_owned(),
        Value::I64(n) => n.to_string(),
        Value::F64(n) => format!("{n:?}"),
        Value::Text(text) => text.clone(),
        other => format!("{other:?}"),
    };
    let row = |row: &Row| row.values().iter().map(value).collect::<Vec<_>>().join("|");
    rows.iter().map(row).collect::<Vec<_>>().join(" ")
}

/// What each call says: the number of changed rows, or the rows.
async fn call(
    conn: &SqliteConnection,
    name: &str,
    sql: &str,
) -> Result<(Option<u64>, Option<String>), OxiSqlError> {
    Ok(match name {
        "execute" => (Some(conn.execute(sql, &[]).await?), None),
        "execute_batch" => (Some(conn.execute_batch(sql).await?), None),
        "query" => (None, Some(text(&conn.query(sql, &[]).await?))),
        "prepare, execute" => (Some(conn.prepare(sql).await?.execute(&[]).await?), None),
        _ => (
            None,
            Some(text(&conn.prepare(sql).await?.query(&[]).await?)),
        ),
    })
}

const CALLS: [&str; 5] = [
    "execute",
    "execute_batch",
    "query",
    "prepare, execute",
    "prepare, query",
];

async fn file(directory: &tempfile::TempDir) -> SqliteConnection {
    let path = directory.path().join("test.db");
    let conn = SqliteConnection::open(path.to_str().expect("a path in UTF-8"))
        .await
        .expect("open");
    conn.query("PRAGMA journal_mode = WAL", &[])
        .await
        .expect("the journal mode");
    conn.execute_batch(SETUP).await.expect("the tables");
    conn
}

#[tokio::test]
async fn test_every_statement_through_every_call() {
    for (sql, changed, rows) in STATEMENTS {
        for name in CALLS {
            let directory = tempfile::tempdir().expect("a directory");
            let mut conn = file(&directory).await;
            if !sql.contains("total_changes") {
                let path = conn.path().to_owned();
                drop(conn);
                conn = SqliteConnection::open(&path).await.expect("open");
            }
            let (count, answer) = call(&conn, name, sql)
                .await
                .unwrap_or_else(|error| panic!("{name}: {sql}: {error}"));
            assert_eq!(count.unwrap_or(*changed), *changed, "{name}: {sql}");
            assert_eq!(answer.as_deref().unwrap_or(rows), *rows, "{name}: {sql}");
            let after = conn
                .query("SELECT count(*) > 0 FROM sqlite_schema", &[])
                .await
                .expect(sql);
            assert_eq!(text(&after), "1", "{name}: {sql}");
        }
    }
}

#[tokio::test]
async fn test_explain_runs_nothing() {
    let directory = tempfile::tempdir().expect("a directory");
    let conn = file(&directory).await;
    for explain in ["EXPLAIN", "EXPLAIN QUERY PLAN"] {
        for sql in [
            "SELECT * FROM t WHERE id = 1",
            "INSERT INTO c VALUES (3)",
            "DELETE FROM t WHERE n > 0",
            "DROP TABLE c",
        ] {
            for name in CALLS {
                let (count, rows) = call(&conn, name, &format!("{explain} {sql}"))
                    .await
                    .unwrap_or_else(|error| panic!("{name}: {sql}: {error}"));
                assert_eq!(count.unwrap_or(0), 0, "{name}: {explain} {sql}");
                // `EXPLAIN QUERY PLAN` has no rows where nothing is searched.
                let searched = sql.contains("WHERE") || explain == "EXPLAIN";
                assert!(
                    rows.is_none_or(|rows| !rows.is_empty() || !searched),
                    "{name}: {explain} {sql}"
                );
            }
        }
    }
    let rows = conn
        .query(
            "SELECT (SELECT count(*) FROM t), (SELECT count(*) FROM c)",
            &[],
        )
        .await
        .expect("the tables");
    assert_eq!(text(&rows), "3|1");
}

#[tokio::test]
async fn test_a_pragma_that_would_do_nothing_is_an_error() {
    let directory = tempfile::tempdir().expect("a directory");
    let conn = file(&directory).await;
    for (sql, expected) in REFUSED {
        for name in CALLS {
            let error = call(&conn, name, sql).await.expect_err(sql).to_string();
            assert!(error.contains(expected), "{name}: {sql}: {error}");
        }
    }
    for (sql, rows) in [
        ("PRAGMA case_sensitive_like = OFF", ""),
        ("PRAGMA secure_delete = 0", "0"),
        ("PRAGMA recursive_triggers = 0", ""),
        ("PRAGMA recursive_triggers", "0"),
    ] {
        assert_eq!(text(&conn.query(sql, &[]).await.expect(sql)), rows, "{sql}");
    }
}
