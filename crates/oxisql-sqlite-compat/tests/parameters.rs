//! Every form of a parameter takes its value, or there is an error. None becomes NULL without a word.

use oxisql_core::{Connection, OxiSqlError, ToSqlValue, Value};
use oxisql_sqlite_compat::SqliteConnection;

async fn row(sql: &str, params: &[&dyn ToSqlValue]) -> Result<Vec<Value>, OxiSqlError> {
    let conn = SqliteConnection::open_memory().await?;
    let rows = conn.query(sql, params).await?;
    let row = rows.first().expect("a row");
    Ok(row.values().to_vec())
}

#[tokio::test]
async fn test_all_forms_of_parameters_take_their_values() {
    let numbers: &[&dyn ToSqlValue] = &[&10i64, &20i64, &30i64];
    for (sql, expected) in [
        ("SELECT $1, $2, $3", [10, 20, 30]),
        ("SELECT $3, $1, $2", [30, 10, 20]),
        ("SELECT $2, $2, $1", [20, 20, 10]),
        ("SELECT ?, ?, ?", [10, 20, 30]),
        ("SELECT ?1, ?3, ?2", [10, 30, 20]),
        ("SELECT :1, :3, :2", [10, 30, 20]),
        ("SELECT @3, @2, @1", [30, 20, 10]),
        ("SELECT :first, @second, $third", [10, 20, 30]),
        ("SELECT :first, :second, :first", [10, 20, 10]),
        ("SELECT $1 /* it's */, $2 -- '\n, $3", [10, 20, 30]),
        ("SELECT $1, $2 AS \"$3\", $3 AS [$1]", [10, 20, 30]),
        ("SELECT $1, $1 + $1, length('$2;''$3') + $1", [10, 20, 16]),
    ] {
        let values = row(sql, numbers)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert_eq!(values, expected.map(Value::I64), "{sql}");
    }
}

#[tokio::test]
async fn test_a_parameter_without_a_value_is_an_error() {
    for (sql, name) in [
        ("SELECT $1, $2", "$2"),
        ("SELECT $0", "$0"),
        ("SELECT ?, ?", "?2"),
        ("SELECT ?2", "?2"),
        ("SELECT :a, :b", ":b"),
    ] {
        let error = row(sql, &[&1i64]).await.expect_err(sql).to_string();
        let expected = format!("parameter {name} is out of range (have 1 params)");
        assert!(error.contains(&expected), "{sql}: {error}");
    }
    assert!(row("SELECT ?", &[]).await.is_err());
    // As with PostgreSQL: nobody means the text `::int` as a part of the name.
    let error = row("SELECT $2::int, $1", &[&1i64, &2i64])
        .await
        .expect_err("no cast");
    assert!(error.to_string().contains("$2::int"), "{error}");
    // Values that no parameter asks for are no harm.
    assert_eq!(
        row("SELECT $1", &[&1i64, &2i64]).await.expect("select"),
        [Value::I64(1)]
    );
}

/// A statement that is kept compiled does not remember the values of the call before.
#[tokio::test]
async fn test_values_of_an_earlier_call_do_not_come_back() {
    let conn = SqliteConnection::open_memory().await.expect("open");
    conn.execute("CREATE TABLE t (a, b)", &[])
        .await
        .expect("create");
    let sql = "INSERT INTO t VALUES ($1, $2)";
    conn.execute(sql, &[&1i64, &"secret"])
        .await
        .expect("insert");
    assert!(conn.execute(sql, &[&2i64]).await.is_err());
    conn.execute(sql, &[&3i64, &None::<String>])
        .await
        .expect("insert");
    let rows = conn
        .query("SELECT a, b FROM t ORDER BY a", &[])
        .await
        .expect("select");
    let second = rows.last().expect("two rows");
    assert_eq!(rows.len(), 2);
    assert_eq!(second.get_by_index(1), Some(&Value::Null));
}

/// Texts and names from everywhere, empty ones, and bytes that are no text.
#[tokio::test]
async fn test_values_of_all_kinds_come_back_as_they_went() {
    let conn = SqliteConnection::open_memory().await.expect("open");
    conn.execute("CREATE TABLE \"表 \"\"x\"\"\" (\"né;'\" TEXT, \"#1\")", &[])
        .await
        .expect("create");
    let long = "ü€𝄞".repeat(3_000);
    for text in ["", "é", "日本語", "𝄞", "'; DROP TABLE t; --", "a\0b", &long] {
        let bytes: Vec<u8> = text.bytes().rev().collect();
        conn.execute("DELETE FROM \"表 \"\"x\"\"\"", &[])
            .await
            .expect("delete");
        conn.execute(
            "INSERT INTO \"表 \"\"x\"\"\" VALUES ($1, $2)",
            &[&text, &bytes],
        )
        .await
        .expect("insert");
        let rows = conn
            .query(
                "SELECT \"né;'\", \"#1\", length(\"#1\") FROM \"表 \"\"x\"\"\"",
                &[],
            )
            .await
            .expect("select");
        assert_eq!(rows[0].get_by_index(0), Some(&Value::Text(text.to_owned())));
        assert_eq!(rows[0].get_by_index(1), Some(&Value::Blob(bytes.clone())));
        assert_eq!(
            rows[0].get_by_index(2),
            Some(&Value::I64(bytes.len() as i64))
        );
    }
    let columns = conn.columns("表 \"x\"").await.expect("columns");
    let names: Vec<_> = columns.iter().map(|column| column.name.as_str()).collect();
    assert_eq!(names, ["né;'", "#1"]);
}
