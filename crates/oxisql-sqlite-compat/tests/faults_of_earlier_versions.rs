//! What versions 0.1.2 to 0.4.1 did wrong, one short test for each fault. The expected answers are those of SQLite 3.54.
//!
//! Each of these tests failed with 0.4.1.

use oxisql_core::{Connection, ToSqlValue, Value};
use oxisql_sqlite_compat::SqliteConnection;

async fn memory() -> SqliteConnection {
    SqliteConnection::open_memory().await.expect("open")
}

async fn run(conn: &SqliteConnection, sql: &str) -> u64 {
    match conn.execute(sql, &[]).await {
        Ok(changed) => changed,
        Err(error) => panic!("{sql}: {error}"),
    }
}

/// The rows, with `|` between the columns and a blank between the rows.
async fn ask(conn: &SqliteConnection, sql: &str) -> String {
    ask_with(conn, sql, &[]).await
}

async fn ask_with(conn: &SqliteConnection, sql: &str, params: &[&dyn ToSqlValue]) -> String {
    let rows = match conn.query(sql, params).await {
        Ok(rows) => rows,
        Err(error) => return format!("{sql}: {error}"),
    };
    let value = |value: &Value| match value {
        Value::Null => "NULL".to_owned(),
        Value::I64(n) => n.to_string(),
        Value::F64(n) => format!("{n:?}"),
        Value::Text(text) => text.clone(),
        other => format!("{other:?}"),
    };
    let rows = rows
        .iter()
        .map(|row| row.values().iter().map(value).collect::<Vec<_>>().join("|"));
    rows.collect::<Vec<_>>().join(" ")
}

/// A file in a directory of its own.
struct File(tempfile::TempDir);

impl File {
    fn new() -> Self {
        Self(tempfile::tempdir().expect("a directory"))
    }

    async fn open(&self) -> SqliteConnection {
        let path = self.0.path().join("test.db");
        SqliteConnection::open(path.to_str().expect("a path in UTF-8"))
            .await
            .expect("open")
    }
}

// ── Lost rows ────────────────────────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_writes_after_a_rollback_are_stored() {
    let file = File::new();
    let conn = file.open().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY)").await;
    let mut tx = conn.transaction().await.expect("begin");
    tx.execute("INSERT INTO t VALUES (1)", &[])
        .await
        .expect("insert");
    tx.rollback().await.expect("rollback");
    run(&conn, "INSERT INTO t VALUES (2)").await;
    let mut tx = conn.transaction().await.expect("begin");
    tx.execute("INSERT INTO t VALUES (3)", &[])
        .await
        .expect("insert");
    tx.commit().await.expect("commit");
    drop(conn);
    assert_eq!(
        ask(&file.open().await, "SELECT id FROM t ORDER BY id").await,
        "2 3"
    );
}

#[tokio::test]
async fn test_the_rollback_of_nothing_takes_nothing_away() {
    let file = File::new();
    let conn = file.open().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY)").await;
    run(&conn, "INSERT INTO t VALUES (1)").await;
    let tx = conn.transaction().await.expect("begin");
    tx.rollback().await.expect("rollback");
    assert_eq!(ask(&conn, "SELECT count(*) FROM t").await, "1");
    drop(conn);
    assert_eq!(ask(&file.open().await, "SELECT count(*) FROM t").await, "1");
}

#[tokio::test]
async fn test_writes_after_a_failed_statement_are_stored() {
    let file = File::new();
    let conn = file.open().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY, v UNIQUE)").await;
    run(&conn, "INSERT INTO t VALUES (1, 'a'), (2, 'b')").await;
    for wrong in [
        "UPDATE t SET v = 'a'",
        "INSERT INTO t VALUES (3, 'c'), (4, 'a')",
    ] {
        assert!(conn.execute(wrong, &[]).await.is_err(), "{wrong}");
    }
    run(&conn, "INSERT INTO t VALUES (5, 'e')").await;
    drop(conn);
    let conn = file.open().await;
    assert_eq!(
        ask(&conn, "SELECT id, v FROM t ORDER BY id").await,
        "1|a 2|b 5|e"
    );
}

#[tokio::test]
async fn test_an_error_keeps_the_statements_before_it() {
    for wrong in [
        "INSERT INTO t VALUES (1, 'z')",
        "INSERT INTO t VALUES (9, 'a')",
        "INSERT INTO t VALUES (9, NULL)",
        "INSERT INTO t VALUES (9, 'y'), (1, 'z')",
        "UPDATE t SET v = 'a'",
    ] {
        let conn = memory().await;
        run(
            &conn,
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT NOT NULL UNIQUE)",
        )
        .await;
        let mut tx = conn.transaction().await.expect("begin");
        tx.execute("INSERT INTO t VALUES (1, 'a')", &[])
            .await
            .expect("insert");
        tx.execute("INSERT INTO t VALUES (2, 'b')", &[])
            .await
            .expect("insert");
        tx.execute(wrong, &[]).await.expect_err(wrong);
        tx.execute("INSERT INTO t VALUES (3, 'c')", &[])
            .await
            .expect("insert");
        tx.commit().await.expect("commit");
        assert_eq!(
            ask(&conn, "SELECT id FROM t ORDER BY id").await,
            "1 2 3",
            "{wrong}"
        );
    }
}

#[tokio::test]
async fn test_a_table_that_was_rolled_back_is_gone() {
    let conn = memory().await;
    let mut tx = conn.transaction().await.expect("begin");
    tx.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)", &[])
        .await
        .expect("create");
    tx.execute("INSERT INTO t VALUES (1)", &[])
        .await
        .expect("insert");
    tx.rollback().await.expect("rollback");
    assert!(conn.execute("INSERT INTO t VALUES (2)", &[]).await.is_err());
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY)").await;
    run(&conn, "INSERT INTO t VALUES (3)").await;
    assert_eq!(ask(&conn, "SELECT id FROM t").await, "3");
}

#[tokio::test]
async fn test_two_connections_to_one_file() {
    let file = File::new();
    let one = file.open().await;
    let other = file.open().await;
    run(&one, "CREATE TABLE t (id INTEGER PRIMARY KEY)").await;
    run(&one, "INSERT INTO t VALUES (1)").await;
    assert_eq!(ask(&other, "SELECT id FROM t").await, "1");
    run(&other, "INSERT INTO t VALUES (2)").await;
    drop(other);
    run(&one, "INSERT INTO t VALUES (3)").await;
    drop(one);
    assert_eq!(
        ask(&file.open().await, "SELECT id FROM t ORDER BY id").await,
        "1 2 3"
    );
}

#[tokio::test]
async fn test_a_transaction_larger_than_the_cache() {
    let file = File::new();
    let conn = file.open().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY, v BLOB)").await;
    let long = vec![7u8; 200_000];
    let mut tx = conn.transaction().await.expect("begin");
    for id in 0..100i64 {
        tx.execute("INSERT INTO t VALUES ($1, $2)", &[&id, &long])
            .await
            .expect("insert");
    }
    tx.commit().await.expect("commit");
    drop(conn);
    let conn = file.open().await;
    assert_eq!(
        ask(&conn, "SELECT count(*), sum(length(v)) FROM t").await,
        "100|20000000"
    );
}

// ── Rows that were deleted or changed too much, or not at all ────────────────────────────────────────────────────────

#[tokio::test]
async fn test_a_range_of_keys() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)").await;
    for id in 1..=40i64 {
        conn.execute("INSERT INTO t VALUES ($1, 'v')", &[&id])
            .await
            .expect("insert");
    }
    assert_eq!(
        run(&conn, "DELETE FROM t WHERE id > 16 AND id < 37").await,
        20
    );
    assert_eq!(
        ask(&conn, "SELECT count(*), sum(id) FROM t").await,
        "20|290"
    );
    assert_eq!(run(&conn, "DELETE FROM t WHERE id >= 7").await, 14);
    assert_eq!(
        ask(&conn, "SELECT id FROM t ORDER BY id").await,
        "1 2 3 4 5 6"
    );
    assert_eq!(
        run(&conn, "UPDATE t SET id = id + 1000 WHERE id > 3").await,
        3
    );
    assert_eq!(
        ask(&conn, "SELECT id FROM t ORDER BY id").await,
        "1 2 3 1004 1005 1006"
    );
}

/// The same numbers in every run (splitmix64).
struct Random(u64);

impl Random {
    fn below(&mut self, bound: i64) -> i64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 1) as i64 % bound
    }

    /// A text of up to `longest` letters that no other row has.
    fn text(&mut self, id: i64, longest: i64) -> String {
        let start = format!("{:04}/{id}/", self.below(10_000));
        let rest = self.below(longest.max(start.len() as i64 + 1) - start.len() as i64);
        start + &"x".repeat(rest as usize)
    }
}

/// Every row is found through the index, and is the right one.
async fn all_are_found(conn: &SqliteConnection, rows: impl Iterator<Item = (i64, String)>) {
    for (id, name) in rows {
        let found = conn
            .query("SELECT id FROM t WHERE name = $1", &[&name])
            .await;
        let found = found.expect("query");
        let ids: Vec<_> = found
            .iter()
            .map(|row| row.get_by_index(0).cloned())
            .collect();
        assert_eq!(
            ids,
            [Some(Value::I64(id))],
            "the row {id} with {} letters",
            name.len()
        );
    }
}

#[tokio::test]
async fn test_inserts_of_mixed_length_into_an_index() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)").await;
    run(&conn, "CREATE INDEX t_name ON t (name)").await;
    let mut random = Random(1);
    let names: Vec<_> = (0..1500).map(|id| (id, random.text(id, 900))).collect();
    for (id, name) in &names {
        let sql = "INSERT INTO t VALUES ($1, $2)";
        conn.execute(sql, &[id, name]).await.expect("insert");
    }
    all_are_found(&conn, names.into_iter()).await;
}

#[tokio::test]
async fn test_single_changes_in_a_deep_index() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)").await;
    run(&conn, "CREATE INDEX t_name ON t (name)").await;
    let mut random = Random(2);
    let mut names = std::collections::BTreeMap::new();
    for id in 0..1500 {
        names.insert(id, format!("{:0240}", random.below(i64::MAX)));
        let sql = "INSERT INTO t VALUES ($1, $2)";
        conn.execute(sql, &[&id, &names[&id]])
            .await
            .expect("insert");
    }
    for id in (0..1500).step_by(3) {
        let sql = "DELETE FROM t WHERE id = $1";
        assert_eq!(conn.execute(sql, &[&id]).await.expect("delete"), 1, "{id}");
        names.remove(&id);
        names.insert(id + 1, format!("{:0240}", random.below(i64::MAX)));
        let sql = "UPDATE t SET name = $2 WHERE id = $1";
        let changed = conn.execute(sql, &[&(id + 1), &names[&(id + 1)]]).await;
        assert_eq!(changed.expect("update"), 1, "{}", id + 1);
    }
    assert_eq!(ask(&conn, "PRAGMA integrity_check").await, "ok");
    all_are_found(&conn, names.into_iter()).await;
}

#[tokio::test]
async fn test_updates_of_long_rows() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)").await;
    let mut random = Random(3);
    for id in 0..300i64 {
        let sql = "INSERT INTO t VALUES ($1, $2)";
        conn.execute(sql, &[&id, &random.text(id, 3000)])
            .await
            .expect("insert");
    }
    for i in 0..400 {
        let id = random.below(300);
        let sql = "UPDATE t SET name = $2 WHERE id = $1";
        let changed = conn.execute(sql, &[&id, &random.text(id, 3000)]).await;
        assert_eq!(changed.expect("update"), 1, "change {i}, row {id}");
    }
    for id in 0..300i64 {
        let sql = "DELETE FROM t WHERE id = $1";
        assert_eq!(
            conn.execute(sql, &[&id]).await.expect("delete"),
            1,
            "row {id}"
        );
    }
    assert_eq!(ask(&conn, "SELECT count(*) FROM t").await, "0");
}

#[tokio::test]
async fn test_a_unique_constraint_in_another_order_than_the_alphabet() {
    let conn = memory().await;
    run(
        &conn,
        "CREATE TABLE tile (z INTEGER, x INTEGER, y INTEGER, d, UNIQUE (z, y, x))",
    )
    .await;
    run(
        &conn,
        "INSERT INTO tile VALUES (1, 2, 3, 'a'), (1, 3, 2, 'b'), (2, 1, 1, 'c')",
    )
    .await;
    assert_eq!(
        ask(&conn, "SELECT d FROM tile WHERE z = 1 AND y = 2 AND x = 3").await,
        "b"
    );
    assert!(conn
        .execute("INSERT INTO tile VALUES (1, 3, 2, 'again')", &[])
        .await
        .is_err());
    assert_eq!(
        ask(&conn, "PRAGMA index_info(sqlite_autoindex_tile_1)").await,
        "0|0|z 1|2|y 2|1|x"
    );
    assert_eq!(ask(&conn, "SELECT count(*) FROM tile").await, "3");
}

/// SQLite never gives a number again in such a table.
#[tokio::test]
async fn test_autoincrement_uses_no_number_twice() {
    let file = File::new();
    let conn = file.open().await;
    run(
        &conn,
        "CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, v)",
    )
    .await;
    run(&conn, "INSERT INTO t (v) VALUES ('a'), ('b'), ('c')").await;
    run(&conn, "DELETE FROM t WHERE id > 1").await;
    drop(conn);
    let conn = file.open().await;
    run(&conn, "INSERT INTO t (v) VALUES ('d')").await;
    assert_eq!(
        ask(&conn, "SELECT id, v FROM t ORDER BY id").await,
        "1|a 4|d"
    );
}

#[tokio::test]
async fn test_an_update_of_a_table_without_rowid() {
    let conn = memory().await;
    run(
        &conn,
        "CREATE TABLE w (k TEXT PRIMARY KEY, v INTEGER) WITHOUT ROWID",
    )
    .await;
    assert_eq!(
        run(&conn, "INSERT INTO w VALUES ('a', 1), ('b', 1)").await,
        2
    );
    assert_eq!(run(&conn, "UPDATE w SET v = 2 WHERE k = 'a'").await, 1);
    assert_eq!(ask(&conn, "SELECT k, v FROM w ORDER BY k").await, "a|2 b|1");
}

// ── Wrong answers ────────────────────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_left_joins() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE a (id INTEGER PRIMARY KEY, b_id)").await;
    run(&conn, "CREATE TABLE b (id INTEGER PRIMARY KEY, v)").await;
    run(&conn, "INSERT INTO a VALUES (1, 1), (2, 2), (3, NULL)").await;
    run(&conn, "INSERT INTO b VALUES (1, 5), (2, 6)").await;
    let join = "SELECT a.id, b.v FROM a LEFT JOIN b ON b.id = a.b_id";
    assert_eq!(ask(&conn, &format!("{join} WHERE b.v = 5")).await, "1|5");
    assert_eq!(
        ask(&conn, &format!("{join} WHERE b.id IS NULL")).await,
        "3|NULL"
    );
    let also = format!("{join} AND b.v > 5 ORDER BY a.id");
    assert_eq!(ask(&conn, &also).await, "1|NULL 2|6 3|NULL");
}

async fn with_nulls() -> SqliteConnection {
    let conn = memory().await;
    run(
        &conn,
        "CREATE TABLE n (id INTEGER PRIMARY KEY, x INTEGER, s TEXT)",
    )
    .await;
    run(
        &conn,
        "INSERT INTO n VALUES (1, 10, 'one'), (2, NULL, NULL), (3, 20, 'zwölf'), (4, 40, '日本語')",
    )
    .await;
    conn
}

#[tokio::test]
async fn test_null_in_functions() {
    let conn = with_nulls().await;
    let all = "SELECT avg(x), sum(x), min(x), max(x), count(x) FROM n";
    assert_eq!(ask(&conn, all).await, "23.333333333333332|70|10|40|3");
    assert_eq!(
        ask(&conn, "SELECT sum(x) FROM n WHERE x IS NULL").await,
        "NULL"
    );
    assert_eq!(
        ask(&conn, "SELECT round(NULL), max(x, 3) FROM n WHERE id = 2").await,
        "NULL|NULL"
    );
    assert_eq!(
        ask(&conn, "SELECT NULL NOT IN (SELECT 1 WHERE 0)").await,
        "1"
    );
}

#[tokio::test]
async fn test_an_index_with_null() {
    let conn = with_nulls().await;
    run(&conn, "CREATE INDEX n_x ON n (x)").await;
    assert_eq!(ask(&conn, "SELECT min(x), max(x) FROM n").await, "10|40");
    assert_eq!(ask(&conn, "SELECT id FROM n WHERE x < 20").await, "1");
}

#[tokio::test]
async fn test_an_indexed_number_is_compared_with_a_text() {
    let conn = with_nulls().await;
    run(&conn, "CREATE INDEX n_x ON n (x)").await;
    assert_eq!(ask(&conn, "SELECT id FROM n WHERE x = '20'").await, "3");
    assert_eq!(
        ask(&conn, "SELECT id FROM n WHERE x > '3' ORDER BY id").await,
        "1 3 4"
    );
}

#[tokio::test]
async fn test_texts_with_null_and_other_letters() {
    let conn = with_nulls().await;
    let sql = "SELECT id, s GLOB 'z*', substr(s, 2, 2), instr(s, 'ö'), length(s), replace(s, '本', 'x'), \
               trim(s, '日') FROM n ORDER BY id";
    let expected = "1|0|ne|0|3|one|one 2|NULL|NULL|NULL|NULL|NULL|NULL 3|1|wö|3|5|zwölf|zwölf 4|0|本語|0|3|日x語|本語";
    assert_eq!(ask(&conn, sql).await, expected);
}

/// A `REAL` column makes 7.0 of a 7, and 7.0 is what every expression gets.
#[tokio::test]
async fn test_a_whole_number_in_a_real_column() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE r (v REAL)").await;
    run(&conn, "INSERT INTO r VALUES (7), (7.5), (-2)").await;
    assert_eq!(ask(&conn, "SELECT v || '' FROM r").await, "7.0 7.5 -2.0");
    assert_eq!(
        ask(&conn, "SELECT v FROM r WHERE v || '' = '7.0'").await,
        "7.0"
    );
}

/// 0.4.1 panicked here.
#[tokio::test]
async fn test_not_exists_with_two_indexes() {
    let conn = memory().await;
    for sql in [
        "CREATE TABLE x (k INTEGER)",
        "CREATE TABLE y (k INTEGER)",
        "INSERT INTO x VALUES (1), (2), (3)",
        "INSERT INTO y VALUES (101), (103)",
        "CREATE INDEX y_k ON y (k)",
        "CREATE INDEX x_k ON x (k)",
    ] {
        run(&conn, sql).await;
    }
    let sql = "SELECT k FROM x WHERE NOT EXISTS (SELECT 1 FROM y WHERE y.k = x.k + 100)";
    assert_eq!(ask(&conn, sql).await, "2");
}

#[tokio::test]
async fn test_a_left_join_on_the_number_of_a_row() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE x (a INTEGER, d TEXT)").await;
    run(
        &conn,
        "INSERT INTO x VALUES (1, 'one'), (2, 'two'), (NULL, 'none')",
    )
    .await;
    run(&conn, "CREATE TABLE y (k INTEGER PRIMARY KEY)").await;
    run(&conn, "INSERT INTO y VALUES (1)").await;
    let sql = "SELECT d FROM x LEFT JOIN y ON y.k = x.a WHERE y.k IS NULL ORDER BY d";
    assert_eq!(ask(&conn, sql).await, "none two");
}

#[tokio::test]
async fn test_right_and_full_joins() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE a (id INTEGER, x TEXT)").await;
    run(&conn, "INSERT INTO a VALUES (1, 'a1'), (2, 'a2')").await;
    run(&conn, "CREATE TABLE b (id INTEGER, y TEXT)").await;
    run(&conn, "INSERT INTO b VALUES (2, 'b2'), (3, 'b3')").await;
    let right = "SELECT x, y FROM a RIGHT JOIN b ON a.id = b.id ORDER BY b.id";
    assert_eq!(ask(&conn, right).await, "a2|b2 NULL|b3");
    let full = "SELECT x, y FROM a FULL JOIN b ON a.id = b.id ORDER BY coalesce(a.id, b.id)";
    assert_eq!(ask(&conn, full).await, "a1|NULL a2|b2 NULL|b3");
}

#[tokio::test]
async fn test_a_join_whose_row_a_subquery_looks_up() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE c (id INTEGER, name TEXT)").await;
    run(&conn, "INSERT INTO c VALUES (1, 'ann'), (2, 'bob')").await;
    run(&conn, "CREATE TABLE o (id INTEGER, c INTEGER)").await;
    run(&conn, "INSERT INTO o VALUES (1, 1), (2, 1), (3, 2)").await;
    let sql = "SELECT c.name, o.id FROM c JOIN o ON o.id = (SELECT max(p.id) FROM o p WHERE p.c = c.id) ORDER BY c.id";
    assert_eq!(ask(&conn, sql).await, "ann|2 bob|3");
}

#[tokio::test]
async fn test_not_exists_with_a_partial_index() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE x (d INTEGER, a INTEGER)").await;
    run(&conn, "CREATE INDEX x_a ON x (d, a) WHERE a IS NOT NULL").await;
    run(&conn, "INSERT INTO x VALUES (1, 5), (2, NULL), (3, 6)").await;
    run(&conn, "CREATE TABLE y (k INTEGER PRIMARY KEY)").await;
    run(&conn, "INSERT INTO y VALUES (5)").await;
    let sql = "SELECT d FROM x WHERE NOT EXISTS (SELECT 1 FROM y WHERE y.k = x.a) ORDER BY d";
    assert_eq!(ask(&conn, sql).await, "2 3");
}

/// The index had lost its `WHERE`.
#[tokio::test]
async fn test_a_partial_unique_index_is_only_about_its_rows() {
    let conn = memory().await;
    run(
        &conn,
        "CREATE TABLE p (id INTEGER PRIMARY KEY, name TEXT, gone INTEGER)",
    )
    .await;
    run(
        &conn,
        "CREATE UNIQUE INDEX one_name ON p (name) WHERE gone = 0",
    )
    .await;
    run(&conn, "INSERT INTO p VALUES (1, 'a', 1)").await;
    run(&conn, "INSERT INTO p VALUES (2, 'a', 1)").await;
    run(&conn, "INSERT INTO p VALUES (3, 'a', 0)").await;
    let second = "INSERT INTO p VALUES (4, 'a', 0)";
    let error = conn.execute(second, &[]).await.expect_err("a second one");
    assert!(error.to_string().contains("UNIQUE"), "{error}");
    assert_eq!(ask(&conn, "SELECT id FROM p ORDER BY id").await, "1 2 3");
}

/// When the first query after the writes had no `FROM` of its own, the table was empty for it and for every later one.
#[tokio::test]
async fn test_a_table_that_only_a_subquery_reads() {
    let file = File::new();
    let conn = file.open().await;
    run(&conn, "CREATE TABLE t (a INTEGER)").await;
    run(&conn, "INSERT INTO t VALUES (1), (2)").await;
    let sql = "SELECT (SELECT count(*) FROM t)";
    assert_eq!(ask(&conn, sql).await, "2");
    assert_eq!(ask(&conn, "SELECT a FROM t ORDER BY a").await, "1 2");
}

#[tokio::test]
async fn test_a_part_of_the_rows_in_an_aggregate() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE t (g TEXT, v INTEGER)").await;
    run(
        &conn,
        "INSERT INTO t VALUES ('x', 1), ('x', 5), ('y', 7), ('x', 3)",
    )
    .await;
    let filter = "SELECT g, count(*) FILTER (WHERE v > 2), sum(v) FILTER (WHERE v < 6) FROM t GROUP BY g ORDER BY g";
    assert_eq!(ask(&conn, filter).await, "x|2|9 y|1|NULL");
    let ordered = "SELECT g, group_concat(v, ',' ORDER BY v DESC) FROM t GROUP BY g ORDER BY g";
    assert_eq!(ask(&conn, ordered).await, "x|5,3,1 y|7");
    let parameter = "SELECT sum(v * $1), count(CASE WHEN v > $2 THEN 1 END) FROM t";
    let found = ask_with(&conn, parameter, &[&10_i64, &2_i64]).await;
    assert_eq!(found, "160|3");
}

#[tokio::test]
async fn test_queries_that_were_refused() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE t (a INTEGER, b INTEGER)").await;
    run(&conn, "INSERT INTO t VALUES (1, 2), (2, NULL), (1, 3)").await;
    for (sql, answer) in [
        (
            "SELECT b FROM t WHERE b IN (SELECT 2 UNION SELECT 3) ORDER BY b",
            "2 3",
        ),
        (
            "SELECT a, b FROM t WHERE (a, b) > (1, 2) ORDER BY a, b",
            "1|3 2|NULL",
        ),
        ("SELECT a, b FROM t WHERE (a, b) IN (SELECT 1, 3)", "1|3"),
        ("SELECT sum(a) FROM t HAVING sum(a) > 1", "4"),
        ("SELECT b FROM t ORDER BY b NULLS LAST", "2 3 NULL"),
        (
            "UPDATE t SET b = n.b FROM (SELECT 2 AS a, 9 AS b) AS n WHERE n.a = t.a RETURNING t.b",
            "9",
        ),
    ] {
        assert_eq!(ask(&conn, sql).await, answer, "{sql}");
    }
}

#[tokio::test]
async fn test_a_column_beside_max_is_from_the_same_row() {
    let conn = memory().await;
    run(
        &conn,
        "CREATE TABLE m (id INTEGER PRIMARY KEY, day TEXT, v INTEGER)",
    )
    .await;
    run(
        &conn,
        "INSERT INTO m VALUES (1, 'mo', 5), (2, 'mo', 9), (3, 'mo', 7), (4, 'tu', 2)",
    )
    .await;
    assert_eq!(
        ask(&conn, "SELECT day, id, max(v) FROM m GROUP BY day").await,
        "mo|2|9 tu|4|2"
    );
    assert_eq!(ask(&conn, "SELECT id, min(v) FROM m").await, "4|2");
}

#[tokio::test]
async fn test_a_column_without_capitals_in_compound_queries() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE c (a TEXT COLLATE NOCASE)").await;
    run(&conn, "INSERT INTO c VALUES ('abc'), ('Def'), ('x')").await;
    let all = "SELECT count(DISTINCT a) FROM (SELECT a FROM c UNION ALL SELECT upper(a) FROM c)";
    assert_eq!(ask(&conn, all).await, "3");
    let union = "SELECT count(*) FROM (SELECT a FROM c UNION SELECT 'ABC')";
    assert_eq!(ask(&conn, union).await, "3");
}

#[tokio::test]
async fn test_generated_columns() {
    let conn = memory().await;
    run(
        &conn,
        "CREATE TABLE g (a INTEGER, b INTEGER GENERATED ALWAYS AS (a * 2), c AS (a + b) STORED)",
    )
    .await;
    run(&conn, "INSERT INTO g (a) VALUES (1), (2)").await;
    assert_eq!(ask(&conn, "SELECT a, b, c FROM g").await, "1|2|3 2|4|6");
    assert_eq!(ask(&conn, "SELECT a FROM g WHERE b = 4").await, "2");
}

/// Each part of a statement (a subquery, the second `SELECT` of a `UNION`, `LIMIT`) began with the first one again.
#[tokio::test]
async fn test_parameters_in_every_part_of_a_statement() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY, a INTEGER)").await;
    run(
        &conn,
        "INSERT INTO t VALUES (1, 1), (2, 2), (3, 3), (4, 4), (5, 5)",
    )
    .await;
    let ordered = [
        (
            "SELECT id FROM t WHERE a > $1 ORDER BY id LIMIT $2",
            2,
            1,
            "3",
        ),
        (
            "SELECT id FROM t WHERE a > $1 ORDER BY id LIMIT 2 OFFSET $2",
            1,
            2,
            "4 5",
        ),
        (
            "SELECT id FROM t WHERE a = $1 UNION ALL SELECT id FROM t WHERE a = $2",
            1,
            3,
            "1 3",
        ),
        (
            "SELECT x.id FROM (SELECT id, a FROM t WHERE a > $1) x WHERE x.a < $2 ORDER BY 1",
            1,
            4,
            "2 3",
        ),
        (
            "WITH w AS (SELECT id, a FROM t WHERE a > $1) SELECT id FROM w WHERE a < $2 ORDER BY 1",
            1,
            4,
            "2 3",
        ),
        (
            "SELECT id FROM t WHERE id IN (SELECT id FROM t WHERE a > $1) AND a < $2 ORDER BY 1",
            1,
            4,
            "2 3",
        ),
    ];
    for (sql, first, second, answer) in ordered {
        let found = ask_with(&conn, sql, &[&i64::from(first), &i64::from(second)]).await;
        assert_eq!(found, answer, "{sql}");
    }
    let sql = "DELETE FROM t WHERE id IN (SELECT id FROM t WHERE a > $1 ORDER BY a LIMIT $2)";
    assert_eq!(conn.execute(sql, &[&2_i64, &1_i64]).await.expect(sql), 1);
    assert_eq!(ask(&conn, "SELECT id FROM t ORDER BY id").await, "1 2 4 5");
}

#[tokio::test]
async fn test_window_functions() {
    let conn = with_nulls().await;
    let sql = "SELECT id, row_number() OVER (ORDER BY x DESC), sum(x) OVER (ORDER BY id) FROM n ORDER BY id";
    assert_eq!(ask(&conn, sql).await, "1|3|10 2|4|10 3|2|30 4|1|70");
}

#[tokio::test]
async fn test_recursive_queries() {
    let sql = "WITH RECURSIVE f(a, b) AS (SELECT 1, 1 UNION ALL SELECT b, a + b FROM f WHERE b < 50) SELECT a FROM f";
    assert_eq!(ask(&memory().await, sql).await, "1 1 2 3 5 8 13 21 34");
}

#[tokio::test]
async fn test_count_of_a_table_with_many_pages() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY, v BLOB)").await;
    for part in 0..10i64 {
        let mut tx = conn.transaction().await.expect("begin");
        for i in 0..300i64 {
            let sql = "INSERT INTO t VALUES ($1, zeroblob(3000))";
            tx.execute(sql, &[&(part * 300 + i)]).await.expect("insert");
        }
        tx.commit().await.expect("commit");
    }
    assert_eq!(ask(&conn, "SELECT count(*) FROM t").await, "3000");
}

// ── Numbers of changed rows, errors ──────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_changed_rows_inside_of_a_transaction() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY, v)").await;
    let mut tx = conn.transaction().await.expect("begin");
    for (sql, changed) in [
        ("INSERT INTO t VALUES (1, 1), (2, 2), (3, 3)", 3),
        ("UPDATE t SET v = 0 WHERE id = 9", 0),
        ("UPDATE t SET v = 0 WHERE id < 3", 2),
        ("INSERT INTO t SELECT id + 10, v FROM t", 3),
        (
            "INSERT INTO t VALUES (1, 5), (4, 5) ON CONFLICT DO UPDATE SET v = 7",
            2,
        ),
        ("REPLACE INTO t VALUES (1, 6)", 1),
        ("DELETE FROM t WHERE id > 10", 3),
    ] {
        assert_eq!(tx.execute(sql, &[]).await.expect(sql), changed, "{sql}");
    }
    tx.commit().await.expect("commit");
}

#[tokio::test]
async fn test_an_error_while_rows_are_read() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY, v)").await;
    run(
        &conn,
        "INSERT INTO t VALUES (1, 1), (2, -9223372036854775808)",
    )
    .await;
    assert!(conn.query("SELECT abs(v) FROM t", &[]).await.is_err());
    let again = "INSERT INTO t VALUES (1, 'again') RETURNING id";
    assert!(conn.query(again, &[]).await.is_err());
}

#[tokio::test]
async fn test_returning_inside_of_a_transaction() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY, v)").await;
    let mut tx = conn.transaction().await.expect("begin");
    for (sql, rows) in [
        ("INSERT INTO t VALUES (1, 'a'), (2, 'b') RETURNING id", 2),
        (
            "INSERT INTO t VALUES (2, 'c') ON CONFLICT DO UPDATE SET v = excluded.v RETURNING v",
            1,
        ),
        ("DELETE FROM t RETURNING id, v", 2),
    ] {
        assert_eq!(tx.query(sql, &[]).await.expect(sql).len(), rows, "{sql}");
    }
    tx.commit().await.expect("commit");
}

#[tokio::test]
async fn test_check_and_foreign_keys() {
    let conn = memory().await;
    run(&conn, "PRAGMA foreign_keys = ON").await;
    run(
        &conn,
        "CREATE TABLE p (id INTEGER PRIMARY KEY, v INTEGER CHECK (v > 0))",
    )
    .await;
    run(&conn, "CREATE TABLE c (p INTEGER REFERENCES p (id))").await;
    assert!(conn
        .execute("INSERT INTO p VALUES (1, 0)", &[])
        .await
        .is_err());
    assert!(conn.execute("INSERT INTO c VALUES (9)", &[]).await.is_err());
}

#[tokio::test]
async fn test_reindex() {
    let conn = with_nulls().await;
    run(&conn, "CREATE INDEX n_x ON n (x)").await;
    run(&conn, "REINDEX").await;
    assert_eq!(ask(&conn, "SELECT id FROM n WHERE x = 20").await, "3");
}

/// 0.4.1 panicked here, too.
#[tokio::test]
async fn test_alter_table_with_keys_over_two_columns() {
    let file = File::new();
    let conn = file.open().await;
    run(
        &conn,
        "CREATE TABLE u (a TEXT, b TEXT, c TEXT, UNIQUE (b, a), PRIMARY KEY (a))",
    )
    .await;
    run(
        &conn,
        "INSERT INTO u VALUES ('k1', 'v1', 'x'), ('k2', 'v2', 'y')",
    )
    .await;
    run(&conn, "ALTER TABLE u ADD COLUMN d INTEGER DEFAULT 5").await;
    run(&conn, "ALTER TABLE u DROP COLUMN c").await;
    drop(conn);
    let conn = file.open().await;
    run(&conn, "INSERT INTO u VALUES ('k3', 'v3', 6)").await;
    assert_eq!(
        ask(&conn, "SELECT d FROM u WHERE b = 'v2' AND a = 'k2'").await,
        "5"
    );
    assert_eq!(
        ask(&conn, "SELECT * FROM u ORDER BY a").await,
        "k1|v1|5 k2|v2|5 k3|v3|6"
    );
    assert!(conn
        .execute("INSERT INTO u VALUES ('k3', 'v4', 7)", &[])
        .await
        .is_err());
}

/// The view was broken afterwards.
#[tokio::test]
async fn test_a_column_that_a_view_names_is_not_dropped() {
    let conn = memory().await;
    run(&conn, "CREATE TABLE t (a INTEGER, b INTEGER)").await;
    run(&conn, "INSERT INTO t VALUES (1, 2)").await;
    run(&conn, "CREATE VIEW v AS SELECT a, b FROM t").await;
    let drop = "ALTER TABLE t DROP COLUMN b";
    let error = conn.execute(drop, &[]).await.expect_err("a view needs it");
    assert!(error.to_string().contains("VIEW v"), "{error}");
    assert_eq!(ask(&conn, "SELECT a, b FROM v").await, "1|2");
}

// ── Names in quotes ──────────────────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_names_in_quotes() {
    let file = File::new();
    let conn = file.open().await;
    let table = r#""my ""own"" table""#;
    run(
        &conn,
        &format!(
            r#"CREATE TABLE {table} ("the key" TEXT PRIMARY KEY, [order] INTEGER, `from` UNIQUE)"#
        ),
    )
    .await;
    run(
        &conn,
        &format!(r#"CREATE INDEX "an index" ON {table} ("order" DESC)"#),
    )
    .await;
    run(&conn, &format!("INSERT INTO {table} VALUES ('k', 1, 2)")).await;
    drop(conn);
    let conn = file.open().await;
    assert_eq!(
        ask(
            &conn,
            &format!(r#"SELECT "from" FROM {table} WHERE "order" = 1"#)
        )
        .await,
        "2"
    );
    let names =
        "SELECT name FROM sqlite_schema WHERE type = 'table' OR name LIKE 'an%' ORDER BY name";
    assert_eq!(ask(&conn, names).await, r#"an index my "own" table"#);
    run(&conn, &format!("DROP TABLE {table}")).await;
    assert_eq!(ask(&conn, "SELECT count(*) FROM sqlite_schema").await, "0");
}
