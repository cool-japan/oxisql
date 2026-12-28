//! Where this version answers otherwise than SQLite 3.54, or not at all. These tests hold fast what it does today, not what would be
//! right: when one fails because the answer is SQLite's now, the difference goes out of the list in the README and out of this file.
//!
//! Beside each statement stand the answer of SQLite and the one of this version, with `|` between the columns and a blank between
//! the rows; `!` begins an error. Where both are the same, the statement prepares the next one, or is a way around.

use oxisql_core::{Connection, Row, Value};
use oxisql_sqlite_compat::SqliteConnection;

fn text(rows: &[Row]) -> String {
    let value = |value: &Value| match value {
        Value::Null => "NULL".to_owned(),
        Value::Text(text) => format!("'{text}'"),
        Value::Blob(bytes) => format!(
            "x'{}'",
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        ),
        Value::F64(real) => format!("{real:?}"),
        Value::I64(whole) => whole.to_string(),
        other => format!("{other:?}"),
    };
    let row = |row: &Row| row.values().iter().map(value).collect::<Vec<_>>().join("|");
    let mut rows: Vec<_> = rows.iter().map(row).collect();
    rows.sort_unstable();
    rows.join(" ")
}

async fn pin(script: &[(&str, &str, &str)]) {
    let conn = SqliteConnection::open_memory().await.expect("open");
    for (sql, sqlite, here) in script {
        let found = match conn.query(sql, &[]).await {
            Ok(rows) => text(&rows),
            Err(error) => format!("! {error}"),
        };
        let is = |wanted: &str| match wanted.strip_prefix("! ") {
            Some(error) => found.starts_with("! ") && found.contains(error),
            None => found == wanted,
        };
        assert!(
            sqlite == here || !is(sqlite),
            "{sql}: SQLite's answer now: {found}"
        );
        assert!(is(here), "{sql}: {found}");
    }
}

/// A REAL that becomes a text has at most 15 digits, in SQLite up to 17, and other limits for the form with an exponent.
#[tokio::test]
async fn known_difference_reals_become_texts_of_15_digits() {
    pin(&[
        ("SELECT CAST(0.1 + 0.2 AS TEXT)", "'0.30000000000000004'", "'0.3'"),
        ("SELECT (1.0 / 3) || ''", "'0.33333333333333332'", "'0.333333333333333'"),
        ("SELECT 1e15 || ''", "'1000000000000000.0'", "'1.0e+15'"),
        ("SELECT 1e16 || ''", "'10000000000000000.0'", "'1.0e+16'"),
        ("SELECT 123456789012345678.0 || ''", "'1.2345678901234568e+17'", "'1.23456789012346e+17'"),
        ("SELECT CAST(CAST(0.1 + 0.2 AS TEXT) AS REAL) = 0.1 + 0.2", "1", "0"),
        ("SELECT 2.5 || '', 7.0 || '', 0.1 || '', -1e300 || '', printf('%.17g', 0.1 + 0.2), 0.1 + 0.2", "'2.5'|'7.0'|'0.1'|'-1.0e+300'|'0.3'|0.30000000000000004", "'2.5'|'7.0'|'0.1'|'-1.0e+300'|'0.3'|0.30000000000000004"),
    ])
    .await;
}

/// A blob that becomes a text has U+FFFD in the place of bytes that are no UTF-8. Two blobs with `||` stay a blob.
#[tokio::test]
async fn known_difference_texts_from_blobs_that_are_no_texts() {
    pin(&[
        ("SELECT hex(CAST(x'41e4' AS TEXT))", "'41E4'", "'41EFBFBD'"),
        ("SELECT hex(x'e4' || 'a')", "'E461'", "'EFBFBD61'"),
        ("SELECT hex(printf('%s', x'e4'))", "'E4'", "'EFBFBD'"),
        ("SELECT hex(group_concat(x'e4'))", "'E4'", "'EFBFBD'"),
        ("SELECT hex(replace(x'41e4', 'A', 'B'))", "'42E4'", "'42EFBFBD'"),
        ("SELECT typeof(x'41' || x'42')", "'text'", "'blob'"),
        ("SELECT hex(x'41' || x'42'), typeof(x'41' || '')", "'4142'|'text'", "'4142'|'text'"),
        ("SELECT hex(lower(x'41ff42'))", "'61FF62'", "'61EFBFBD62'"),
        ("SELECT hex(upper(x'61ff62'))", "'41FF42'", "'41EFBFBD42'"),
        ("SELECT hex(trim(x'2041ff20'))", "'41FF'", "'41EFBFBD'"),
        ("SELECT lower(x'4142'), hex(substr(x'41ff42', 2)), hex(replace(x'41ff', x'ff', 'b')), x'41ff42', length(x'ff00')", "'ab'|'FF42'|'4162'|x'41ff42'|2", "'ab'|'FF42'|'4162'|x'41ff42'|2"),
    ])
    .await;
}

/// `UNION`, `INTERSECT` and `EXCEPT` on a column with NOCASE or RTRIM: several values are equal, and which one is shown is another.
#[tokio::test]
async fn known_difference_which_of_several_equal_values() {
    pin(&[
        ("CREATE TABLE n (id INTEGER PRIMARY KEY, a TEXT COLLATE NOCASE, b TEXT, r TEXT COLLATE RTRIM)", "", ""),
        ("CREATE TABLE m (id INTEGER PRIMARY KEY, a TEXT COLLATE NOCASE, b TEXT, r TEXT COLLATE RTRIM)", "", ""),
        ("INSERT INTO n VALUES (1, 'abc', 'abc', 'abc'), (2, 'ABC', 'ABC', 'abc '), (3, 'Abc', 'Abc', 'ABC'), (4, 'x', 'x', 'x'), (5, NULL, NULL, NULL)", "", ""),
        ("INSERT INTO m VALUES (1, 'ABC', 'ABC', 'abc  '), (2, 'X', 'X', 'x '), (3, 'q', 'q', 'q')", "", ""),
        ("SELECT a FROM n INTERSECT SELECT a FROM m", "'abc' 'x'", "'Abc' 'x'"),
        ("SELECT a FROM n INTERSECT SELECT b FROM m", "'abc' 'x'", "'Abc' 'x'"),
        ("SELECT a FROM n UNION SELECT r FROM m", "'abc  ' 'abc' 'q' 'x ' 'x' NULL", "'Abc' 'abc  ' 'q' 'x ' 'x' NULL"),
        ("SELECT a FROM n EXCEPT SELECT r FROM m", "'abc' 'x' NULL", "'Abc' 'x' NULL"),
        ("SELECT r FROM n UNION SELECT a FROM m", "'ABC' 'X' 'abc' 'q' 'x' NULL", "'ABC' 'X' 'abc ' 'q' 'x' NULL"),
        ("SELECT r FROM n EXCEPT SELECT a FROM m", "'abc' 'x' NULL", "'abc ' 'x' NULL"),
        ("SELECT r FROM n UNION SELECT b FROM m", "'ABC' 'X' 'abc' 'q' 'x' NULL", "'ABC' 'X' 'abc ' 'q' 'x' NULL"),
        ("SELECT r FROM n EXCEPT SELECT b FROM m", "'abc' 'x' NULL", "'abc ' 'x' NULL"),
        ("SELECT r FROM n INTERSECT SELECT r FROM m", "'abc' 'x'", "'abc ' 'x'"),
        ("SELECT r FROM n UNION SELECT 'ABC'", "'ABC' 'abc' 'x' NULL", "'ABC' 'abc ' 'x' NULL"),
        ("SELECT +r FROM n UNION SELECT 'ABC'", "'ABC' 'abc' 'x' NULL", "'ABC' 'abc ' 'x' NULL"),
        ("SELECT CAST(r AS TEXT) FROM n UNION SELECT 'ABC'", "'ABC' 'abc' 'x' NULL", "'ABC' 'abc ' 'x' NULL"),
        ("SELECT (r) FROM n UNION SELECT 'ABC'", "'ABC' 'abc' 'x' NULL", "'ABC' 'abc ' 'x' NULL"),
    ])
    .await;
}

/// An `UPDATE` whose subquery reads the column that it changes, in other rows of the same table: what it sees depends on the order in which the rows are changed, and so on the index that is walked. SQLite's own answer depends on that, too.
#[tokio::test]
async fn known_difference_an_update_that_reads_what_it_changes() {
    pin(&[
        ("CREATE TABLE u (id INTEGER PRIMARY KEY, d, c)", "", ""),
        ("INSERT INTO u (d) VALUES (2), (2)", "", ""),
        (
            "UPDATE u SET d = 1, c = (SELECT count(*) FROM u p JOIN u r WHERE r.d >= u.d)",
            "",
            "",
        ),
        ("SELECT * FROM u", "1|1|4 2|1|2", "1|1|4 2|1|4"),
        ("CREATE TABLE v (id INTEGER PRIMARY KEY, d)", "", ""),
        ("INSERT INTO v (d) VALUES (30), (10), (20), (40)", "", ""),
        (
            "UPDATE v SET d = (SELECT count(*) FROM v p WHERE p.d < v.d)",
            "",
            "",
        ),
        ("SELECT * FROM v", "1|2 2|1 3|2 4|3", "1|2 2|1 3|2 4|3"),
        (
            "CREATE TABLE w (id INTEGER PRIMARY KEY, g INTEGER, pos INTEGER, n INTEGER)",
            "",
            "",
        ),
        (
            "INSERT INTO w VALUES (1, 1, 30, 5), (2, 1, 10, 7), (3, 1, 40, 2)",
            "",
            "",
        ),
        ("CREATE INDEX w_g ON w (g, pos)", "", ""),
        (
            "UPDATE w SET n = (SELECT sum(p.n) FROM w AS p WHERE p.g = w.g)",
            "",
            "",
        ),
        ("SELECT id, n FROM w", "1|14 2|23 3|39", "1|21 2|14 3|37"),
    ])
    .await;
}

/// A subquery cannot group by a column of the query around it; a bare `rowid` beside a query in the FROM needs the name of its table; a view sees the columns of the query around its use.
#[tokio::test]
async fn known_difference_names_in_subqueries() {
    pin(&[
        ("CREATE TABLE p (id INTEGER PRIMARY KEY, x)", "", ""),
        ("CREATE TABLE q (y)", "", ""),
        ("INSERT INTO p VALUES (1, 5), (2, 6)", "", ""),
        ("INSERT INTO q VALUES (5), (5), (7)", "", ""),
        (
            "SELECT (SELECT count(*) FROM q GROUP BY p.x) FROM p",
            "3 3",
            "! no such column: p.x",
        ),
        (
            "SELECT rowid FROM p, (SELECT 1 AS one)",
            "1 2",
            "! ROWID is ambiguous",
        ),
        ("SELECT p.rowid FROM p, (SELECT 1 AS one)", "1 2", "1 2"),
        ("CREATE VIEW v AS SELECT y FROM q WHERE y = p.x", "", ""),
        (
            "SELECT id FROM p WHERE EXISTS (SELECT 1 FROM v)",
            "! no such column: p.x",
            "1",
        ),
    ])
    .await;
}

/// A subquery cannot read a table of a `RIGHT JOIN` or `FULL JOIN` beside it. Two other forms can.
#[tokio::test]
async fn known_difference_a_subquery_beside_a_right_or_full_join() {
    pin(&[
        ("CREATE TABLE a (id INTEGER PRIMARY KEY, x)", "", ""),
        ("CREATE TABLE b (id INTEGER PRIMARY KEY, y)", "", ""),
        ("INSERT INTO a VALUES (1, 5), (2, 6), (3, NULL)", "", ""),
        ("INSERT INTO b VALUES (1, 5), (2, 7)", "", ""),
        ("SELECT a.id, b.id FROM a RIGHT JOIN b ON a.x = b.y WHERE EXISTS (SELECT 1 FROM a c WHERE c.id = b.id)", "1|1 NULL|2", "! OxiSQL cannot run a subquery that reads a table of the RIGHT JOIN or FULL JOIN beside it. What to do: write \"b LEFT JOIN a\" for \"a RIGHT JOIN b\", or put the join into a query of its own: SELECT .. FROM (SELECT a.x AS x, b.y AS y FROM a FULL JOIN b ON ..) AS j WHERE EXISTS (SELECT .. WHERE .. = j.x)"),
        ("SELECT a.id, b.id FROM b LEFT JOIN a ON a.x = b.y WHERE EXISTS (SELECT 1 FROM a c WHERE c.id = b.id)", "1|1 NULL|2", "1|1 NULL|2"),
        ("SELECT a.id, (SELECT max(c.id) FROM a c WHERE c.id <= b.id) FROM a FULL JOIN b ON a.x = b.y", "1|1 2|NULL 3|NULL NULL|2", "! OxiSQL cannot run a subquery that reads a table of the RIGHT JOIN or FULL JOIN beside it. What to do: write \"b LEFT JOIN a\" for \"a RIGHT JOIN b\", or put the join into a query of its own: SELECT .. FROM (SELECT a.x AS x, b.y AS y FROM a FULL JOIN b ON ..) AS j WHERE EXISTS (SELECT .. WHERE .. = j.x)"),
        ("SELECT j.i, (SELECT max(c.id) FROM a c WHERE c.id <= j.k) FROM (SELECT a.id AS i, b.id AS k FROM a FULL JOIN b ON a.x = b.y) AS j", "1|1 2|NULL 3|NULL NULL|2", "1|1 2|NULL 3|NULL NULL|2"),
        ("SELECT a.id, b.id FROM a FULL JOIN b ON a.x = b.y WHERE a.id IN (SELECT id FROM b) OR b.id = 2", "1|1 2|NULL NULL|2", "1|1 2|NULL NULL|2"),
    ])
    .await;
}

/// `sqlite_schema` holds the text of a table as the user wrote it. That of an index, a view and a trigger is written anew, without comments; that of a table, too, after `RENAME`.
#[tokio::test]
async fn known_difference_definitions_have_a_uniform_text() {
    pin(&[
        ("CREATE TABLE n (r TEXT COLLATE NOCASE, s TEXT, x REAL) -- mine", "", ""),
        ("SELECT sql FROM sqlite_schema WHERE name = 'n'", "'CREATE TABLE n (r TEXT COLLATE NOCASE, s TEXT, x REAL)'", "'CREATE TABLE n (r TEXT COLLATE NOCASE, s TEXT, x REAL)'"),
        ("CREATE INDEX  i ON n (lower( s ),x  desc)  WHERE s  NOTNULL", "", ""),
        ("SELECT sql FROM sqlite_schema WHERE name = 'i'", "'CREATE INDEX i ON n (lower( s ),x  desc)  WHERE s  NOTNULL'", "'CREATE INDEX i ON n (lower (s), x DESC) WHERE s NOTNULL'"),
        ("CREATE VIEW w AS SELECT  a.r, MAX(a.x)  FROM n a RIGHT JOIN n b ON a.x=b.x /* mine */", "", ""),
        ("SELECT sql FROM sqlite_schema WHERE name = 'w'", "'CREATE VIEW w AS SELECT  a.r, MAX(a.x)  FROM n a RIGHT JOIN n b ON a.x=b.x /* mine */'", "'CREATE VIEW w AS SELECT a.r, MAX (a.x) FROM n a RIGHT OUTER JOIN n b ON a.x = b.x'"),
        ("CREATE TRIGGER g after insert on n begin update n set x=1 where s=new.s; end", "", ""),
        ("SELECT sql FROM sqlite_schema WHERE name = 'g'", "'CREATE TRIGGER g after insert on n begin update n set x=1 where s=new.s; end'", "'CREATE TRIGGER g AFTER INSERT ON n BEGIN UPDATE n SET x = 1 WHERE s = new.s; END'"),
        ("ALTER TABLE n ADD COLUMN  z  int  default  5", "", ""),
        ("SELECT sql FROM sqlite_schema WHERE name = 'n'", "'CREATE TABLE n (r TEXT COLLATE NOCASE, s TEXT, x REAL, z  int  default  5)'", "'CREATE TABLE n (r TEXT COLLATE NOCASE, s TEXT, x REAL, z  int  default  5)'"),
        ("DROP VIEW w", "", ""),
        ("ALTER TABLE n RENAME COLUMN r TO \"my r\"", "", ""),
        ("SELECT sql FROM sqlite_schema WHERE name = 'n'", "'CREATE TABLE n (\"my r\" TEXT COLLATE NOCASE, s TEXT, x REAL, z  int  default  5)'", "'CREATE TABLE n (\"my r\" TEXT COLLATE NOCASE, s TEXT, x REAL, z int DEFAULT 5)'"),
    ])
    .await;
}

/// `PRAGMA table_info` shows a default in the uniform form, and no type for a column of a view that has none of its own.
#[tokio::test]
async fn known_difference_what_table_info_says() {
    pin(&[
        ("CREATE TABLE t (a DEFAULT (1 + 2), b DEFAULT -5, c DEFAULT +5.0, d DEFAULT ( 'a' || 'b' ), e VARCHAR ( 5 ), f DEFAULT 'x', g DEFAULT CURRENT_DATE)", "", ""),
        ("SELECT name, type, dflt_value FROM pragma_table_info('t')", "'a'|''|'1 + 2' 'b'|''|'-5' 'c'|''|'+5.0' 'd'|''|''a' || 'b'' 'e'|'VARCHAR ( 5 )'|NULL 'f'|''|''x'' 'g'|''|'CURRENT_DATE'", "'a'|''|'(1 + 2)' 'b'|''|'- 5' 'c'|''|'+ 5.0' 'd'|''|'('a' || 'b')' 'e'|'VARCHAR(5)'|NULL 'f'|''|''x'' 'g'|''|'CURRENT_DATE'"),
        ("CREATE VIEW v AS SELECT a, e, 5 AS f, a + 1 AS g FROM t", "", ""),
        ("SELECT name, type FROM pragma_table_info('v')", "'a'|'BLOB' 'e'|'VARCHAR ( 5 )' 'f'|'' 'g'|''", "'a'|'' 'e'|'VARCHAR' 'f'|'' 'g'|''"),
        ("CREATE VIEW w AS VALUES (1, 'a')", "", ""),
        ("SELECT name FROM pragma_table_info('w')", "'column1' 'column2'", ""),
        ("SELECT * FROM w", "1|'a'", "1|'a'"),
        ("CREATE VIEW x AS SELECT * FROM gone", "", ""),
        ("SELECT name FROM pragma_table_info('x')", "! no such table: main.gone", ""),
        ("SELECT name FROM pragma_table_info('t', 'main')", "'a' 'b' 'c' 'd' 'e' 'f' 'g'", "! Schema argument is not supported yet (got schema: 'main')"),
    ])
    .await;
}

/// `WITHOUT ROWID` in a new table: its rules hold (the key cannot be NULL and has to be there), but the table is an ordinary one.
#[tokio::test]
async fn known_difference_a_new_table_without_rowid_is_an_ordinary_one() {
    pin(&[
        (
            "CREATE TABLE k (a TEXT PRIMARY KEY, b) WITHOUT ROWID",
            "",
            "",
        ),
        ("INSERT INTO k VALUES ('b', 1), ('a', 2)", "", ""),
        (
            "SELECT sql FROM sqlite_schema WHERE name = 'k'",
            "'CREATE TABLE k (a TEXT PRIMARY KEY, b) WITHOUT ROWID'",
            "'CREATE TABLE k (a TEXT NOT NULL PRIMARY KEY, b)'",
        ),
        (
            "SELECT rowid, a FROM k",
            "! no such column: rowid",
            "1|'b' 2|'a'",
        ),
        (
            "SELECT name, wr FROM pragma_table_list('k')",
            "'k'|1",
            "'k'|0",
        ),
        ("SELECT last_insert_rowid()", "0", "2"),
        ("ANALYZE", "", ""),
        (
            "SELECT tbl, idx FROM sqlite_stat1",
            "'k'|'k'",
            "'k'|'sqlite_autoindex_k_1'",
        ),
    ])
    .await;
}

/// More functions than SQLite has, and another version. A view, a CHECK or an index that uses one of them works only here.
#[tokio::test]
async fn known_difference_functions_that_sqlite_does_not_have() {
    pin(&[
        (
            "SELECT count(*) FROM generate_series(1, 5)",
            "! no such table: generate_series",
            "5",
        ),
        ("SELECT 'abc' REGEXP 'b'", "! no such function: REGEXP", "1"),
        (
            "SELECT soundex('Robert')",
            "! no such function: soundex",
            "'R163'",
        ),
        (
            "SELECT typeof(uuid4())",
            "! no such function: uuid4",
            "'blob'",
        ),
        ("SELECT sqlite_version()", "'3.54.1'", "'3.50.4'"),
    ])
    .await;
}

/// Statements that this version does not have.
#[tokio::test]
async fn known_difference_statements_that_are_errors() {
    pin(&[
        ("CREATE TABLE t (a, b)", "", ""),
        ("CREATE TABLE u (x, y)", "", ""),
        ("CREATE VIEW v AS SELECT a FROM t", "", ""),
        ("INSERT INTO t VALUES (1, 2)", "", ""),
        ("INSERT INTO u VALUES (1, 2)", "", ""),
        ("CREATE TRIGGER g INSTEAD OF INSERT ON v BEGIN INSERT INTO t (a) VALUES (new.a); END", "", "! INSTEAD OF triggers are not supported yet"),
        ("CREATE TRIGGER h AFTER INSERT ON t BEGIN UPDATE u AS z SET x = 1 WHERE z.y = new.b; END", "", "! near \"AS\": syntax error"),
        ("CREATE TEMP TRIGGER i AFTER INSERT ON t BEGIN DELETE FROM main.u WHERE x = new.b; END", "", "! near \".\": syntax error"),
        ("CREATE TRIGGER j AFTER INSERT ON t BEGIN UPDATE u SET x = 1 WHERE u.y = new.b; END", "", ""),
        ("INSERT INTO t VALUES (3, 5)", "", ""),
        ("ALTER TABLE t ALTER COLUMN a SET NOT NULL", "", "! near \"SET\": syntax error"),
        ("ALTER TABLE t ADD CONSTRAINT c CHECK (a > 0)", "", "! near \"CONSTRAINT\": syntax error"),
        ("ALTER TABLE t ADD CHECK (a > 0)", "", "! near \"CHECK\": syntax error"),
        ("CREATE TABLE s (e TEXT CHECK (e <> 0)) STRICT", "", "! type mismatch in CHECK constraint: cannot compare TEXT with INTEGER"),
        ("CREATE TABLE s2 (e TEXT CHECK (e <> '0'), f INT CHECK (f IN (0, 1))) STRICT", "", ""),
        ("CREATE VIRTUAL TABLE f USING fts5 (a)", "", "! no such module: fts5"),
        ("CREATE VIRTUAL TABLE r USING rtree (id, a, b)", "", "! no such module: rtree"),
        ("SELECT count(*) > 0 FROM dbstat", "1", "! no such table: dbstat"),
        ("SELECT a FROM t WHERE a COLLATE NOCASE", "1 3", "! Collate in WHERE clause is not supported"),
        ("SELECT a FROM t WHERE a = 1 COLLATE NOCASE", "1", "1"),
        ("SELECT 1 WHERE (SELECT a, b FROM t) IN (SELECT x, y FROM u)", "1", "! sub-select returns 2 columns - expected 1"),
        ("SELECT 1 FROM t WHERE (a, b) IN (SELECT x, y FROM u)", "1", "1"),
        ("VACUUM", "", ""),
        ("ATTACH ':memory:' AS m", "", ""),
        ("VACUUM m", "", "! VACUUM is only supported for the main database; schema 'm' is not supported yet"),
    ])
    .await;
}

/// The name `without` has to stand in quotes behind a comma.
#[tokio::test]
async fn known_difference_a_column_called_without() {
    pin(&[
        ("CREATE TABLE t (a, without)", "", ""),
        ("INSERT INTO t VALUES (1, 2)", "", ""),
        (
            "SELECT without, a FROM t WHERE without > 1 ORDER BY without",
            "2|1",
            "2|1",
        ),
        (
            "SELECT a FROM t ORDER BY a, without DESC",
            "1",
            "! near \"without\": syntax error",
        ),
        ("SELECT a FROM t ORDER BY a, \"without\" DESC", "1", "1"),
    ])
    .await;
}

/// This version takes a few statements that are errors in SQLite. The file stays one that SQLite reads.
#[tokio::test]
async fn known_difference_statements_that_sqlite_refuses() {
    pin(&[
        ("CREATE TABLE z (id INTEGER PRIMARY KEY, d)", "", ""),
        ("CREATE UNIQUE INDEX zz ON z (id, d)", "", ""),
        (
            "INSERT INTO z VALUES (1, 1) ON CONFLICT (id, d) DO NOTHING",
            "! ON CONFLICT clause does not match any PRIMARY KEY or UNIQUE constraint",
            "",
        ),
        (
            "CREATE VIEW w (a ASC, b DESC) AS SELECT 1, 2",
            "! syntax error after column name \"a\"",
            "",
        ),
        (
            "ALTER TABLE z RENAME COLUMN d TO oid",
            "! cannot rename to rowid alias: oid",
            "",
        ),
    ])
    .await;
}

/// `RENAME` beside a view or a trigger that this version runs in another form than the written one, `RENAME COLUMN` and `DROP COLUMN` beside a trigger that names the column in a subquery. The way: `DROP` and `CREATE` them anew.
#[tokio::test]
async fn known_difference_changes_of_a_schema_beside_views_and_triggers() {
    pin(&[
        ("CREATE TABLE a (id INTEGER PRIMARY KEY, x)", "", ""),
        ("CREATE TABLE b (id INTEGER PRIMARY KEY, y)", "", ""),
        ("CREATE TABLE c (z, k)", "", ""),
        ("CREATE TABLE d (z)", "", ""),
        ("CREATE VIEW v AS SELECT x FROM a WHERE x IN (SELECT y FROM b EXCEPT SELECT z FROM c)", "", ""),
        ("ALTER TABLE c RENAME COLUMN z TO w", "", "! OxiSQL cannot rename while the view \"v\" is there, which it runs in another form than the written one. What to do: DROP it, and CREATE it again afterwards"),
        ("ALTER TABLE d RENAME TO dd", "", "! OxiSQL cannot rename while the view \"v\" is there, which it runs in another form than the written one. What to do: DROP it, and CREATE it again afterwards"),
        ("DROP VIEW v", "", ""),
        ("CREATE TABLE e (z)", "", ""),
        ("CREATE TRIGGER g AFTER INSERT ON a BEGIN UPDATE b SET y = 1 WHERE id IN (SELECT z FROM e); END", "", ""),
        ("ALTER TABLE e RENAME COLUMN z TO w", "", "! OxiSQL cannot rename or drop the column \"z\" while the trigger \"g\" is there, which names it in a subquery or behind ON CONFLICT. What to do: DROP the trigger, and CREATE it again afterwards"),
        ("ALTER TABLE a RENAME COLUMN x TO xx", "", ""),
        ("DROP TRIGGER g", "", ""),
        ("ALTER TABLE b RENAME TO bb", "", ""),
    ])
    .await;
}

/// What SQLite says when a view is asked for its columns or a table gets another name, this version says only when the view is read.
#[tokio::test]
async fn known_difference_a_view_that_does_not_work_any_more() {
    pin(&[
        ("CREATE TABLE a (x)", "", ""),
        ("CREATE TABLE b (x, y)", "", ""),
        ("CREATE VIEW v AS SELECT * FROM b", "", ""),
        ("CREATE VIEW w (p, q) AS SELECT * FROM b", "", ""),
        ("DROP TABLE b", "", ""),
        (
            "SELECT name FROM pragma_table_info('v')",
            "! no such table: main.b",
            "",
        ),
        (
            "ALTER TABLE a RENAME TO aa",
            "! error in view v: no such table: main.b",
            "",
        ),
        ("CREATE TABLE b (x)", "", ""),
        ("INSERT INTO b VALUES (1)", "", ""),
        (
            "SELECT * FROM w",
            "! expected 2 columns for 'w' but got 1",
            "1",
        ),
    ])
    .await;
}

/// A TEMP view keeps the columns that it had when it was made, in `table_info`, and the names of the tables that it reads.
#[tokio::test]
async fn known_difference_temporary_views_after_a_change_of_the_file() {
    pin(&[
        ("CREATE TABLE a (x, y)", "", ""),
        ("INSERT INTO a VALUES (1, 2)", "", ""),
        ("CREATE TEMP VIEW t AS SELECT * FROM a", "", ""),
        ("ALTER TABLE a ADD COLUMN z", "", ""),
        ("SELECT * FROM t", "1|2|NULL", "1|2|NULL"),
        (
            "SELECT name FROM pragma_table_info('t')",
            "'x' 'y' 'z'",
            "'x' 'y'",
        ),
        ("ALTER TABLE a RENAME TO b", "", ""),
        ("SELECT * FROM t", "1|2|NULL", "! no such table: a"),
    ])
    .await;
}

/// A TEMP trigger cannot name the database of a table that it changes.
#[tokio::test]
async fn known_difference_a_table_with_its_database_in_a_temporary_trigger() {
    pin(&[
        ("CREATE TABLE t (a)", "", ""),
        ("CREATE TEMP TABLE log (a)", "", ""),
        ("CREATE TEMP TRIGGER g AFTER INSERT ON main.t BEGIN INSERT INTO temp.log VALUES (new.a); END", "", "! near \".\": syntax error"),
        ("CREATE TEMP TRIGGER h AFTER INSERT ON main.t BEGIN INSERT INTO log VALUES (new.a); END", "", ""),
    ])
    .await;
}

/// Pragmas that do nothing or answer otherwise.
#[tokio::test]
async fn known_difference_pragmas() {
    pin(&[
        ("PRAGMA auto_vacuum = FULL", "", ""),
        ("PRAGMA auto_vacuum", "1", "0"),
        ("PRAGMA schema_version = 77", "", ""),
        ("PRAGMA schema_version", "77", "0"),
        ("CREATE TABLE t (a, b)", "", ""),
        (
            "PRAGMA data_version",
            "1",
            "! OxiSQL does not have PRAGMA data_version",
        ),
        ("PRAGMA recursive_triggers", "0", "0"),
        ("PRAGMA secure_delete", "0", "0"),
        ("PRAGMA locking_mode", "'normal'", "'exclusive'"),
        ("PRAGMA threads = 4", "4", "0"),
        ("PRAGMA analysis_limit = 400", "400", "0"),
        ("PRAGMA mmap_size = 65536", "", "0"),
        ("PRAGMA journal_size_limit = 65536", "65536", "-1"),
        ("PRAGMA cache_size = 50", "", ""),
        ("PRAGMA cache_size", "50", "200"),
        ("PRAGMA synchronous = EXTRA", "", ""),
        ("PRAGMA synchronous", "3", "2"),
        (
            "PRAGMA wal_checkpoint(anything)",
            "0|-1|-1",
            "! Unknown Checkpoint Mode: Matching variant not found",
        ),
        (
            "PRAGMA case_sensitive_like = ON",
            "",
            "! OxiSQL does not have PRAGMA case_sensitive_like",
        ),
        (
            "PRAGMA recursive_triggers = ON",
            "",
            "! OxiSQL does not have PRAGMA recursive_triggers",
        ),
        (
            "PRAGMA encoding = 'UTF-16le'",
            "",
            "! OxiSQL writes texts only in UTF-8",
        ),
        (
            "PRAGMA user_version = five",
            "",
            "! signed-number must follow the format: ([+|-] numeric-literal)",
        ),
    ])
    .await;
}
