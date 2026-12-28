//! Thousands of changes in tables with indexes, beside a model that is easy to understand.
//!
//! Versions 0.1.2 to 0.4.1 lost entries of indexes and rows here, by ordinary statements.

use oxisql_core::{Connection, Value};
use oxisql_sqlite_compat::SqliteConnection;
use std::collections::BTreeMap;

/// `b` and `a` are unique together.
type Row = (String, i64, Vec<u8>);
type Rows = BTreeMap<i64, Row>;

const SCHEMA: &str = "
    CREATE TABLE t (id INTEGER PRIMARY KEY, a TEXT NOT NULL, b INTEGER, c BLOB, UNIQUE (b, a));
    CREATE INDEX t_a ON t (a);
    CREATE INDEX t_cb ON t (c, b DESC);
    CREATE INDEX t_part ON t (b) WHERE b % 3 = 0;
";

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

    /// Up to `longest` characters; some of them take more than one byte.
    fn text(&mut self, longest: i64) -> String {
        const LETTERS: [char; 5] = ['a', 'b', 'Z', 'é', '日'];
        let length = 1 + self.below(longest);
        let mut letter = || LETTERS[self.below(5) as usize];
        // Long texts begin alike, so that only their end decides.
        let (first, last) = (letter(), letter());
        let mut text = first.to_string().repeat(length as usize - 1);
        text.push(last);
        text.push(letter());
        text
    }

    fn bytes(&mut self) -> Vec<u8> {
        let length = match self.below(12) {
            0 => 6000,
            1..=3 => 0,
            _ => self.below(40),
        };
        (0..length).map(|_| self.below(256) as u8).collect()
    }
}

fn is_free(rows: &Rows, id: i64, a: &str, b: i64) -> bool {
    !rows
        .iter()
        .any(|(i, (x, y, _))| *i != id && *y == b && x == a)
}

/// One change, in the database and in the model.
async fn change(conn: &SqliteConnection, random: &mut Random, rows: &mut Rows, longest: i64) {
    let (id, b) = (1 + random.below(4000), random.below(40));
    let (a, c) = (random.text(longest), random.bytes());
    let to = id + random.below(60);
    let before = rows.clone();
    let mut possible = true;
    let kind = random.below(16);
    let answer = match kind {
        0..=4 => {
            possible = !rows.contains_key(&id) && is_free(rows, id, &a, b);
            rows.insert(id, (a.clone(), b, c.clone()));
            let sql = "INSERT INTO t VALUES ($1, $2, $3, $4)";
            conn.execute(sql, &[&id, &a, &b, &c]).await
        }
        5 => {
            rows.retain(|_, (x, y, _)| *y != b || *x != a);
            rows.insert(id, (a.clone(), b, c.clone()));
            let sql = "INSERT OR REPLACE INTO t VALUES ($1, $2, $3, $4)";
            conn.execute(sql, &[&id, &a, &b, &c]).await
        }
        6 | 7 => {
            possible = match rows.get(&id).cloned() {
                None => {
                    is_free(rows, id, &a, b) && rows.insert(id, (a.clone(), b, c.clone())).is_none()
                }
                Some((old, kept, _)) => {
                    let new = format!("{a}/{old}");
                    let free = is_free(rows, id, &new, kept);
                    rows.insert(id, (new, kept, c.clone()));
                    free
                }
            };
            let sql = "INSERT INTO t VALUES ($1, $2, $3, $4) \
                       ON CONFLICT (id) DO UPDATE SET a = excluded.a || '/' || a, c = excluded.c";
            conn.execute(sql, &[&id, &a, &b, &c]).await
        }
        8 => {
            // Many rows by one statement: all of them, or none.
            for i in 0..25 {
                possible &=
                    !rows.contains_key(&(id + i)) && is_free(rows, id + i, &format!("{a}{i}"), b);
                rows.insert(id + i, (format!("{a}{i}"), b, c.clone()));
            }
            let sql =
                "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 24) \
                       INSERT INTO t SELECT $1 + i, $2 || i, $3, $4 FROM n";
            conn.execute(sql, &[&id, &a, &b, &c]).await
        }
        9 => {
            let ids: Vec<_> = rows.range(id..=to).map(|(i, row)| (*i, row.1)).collect();
            for (i, b) in ids {
                let new = format!("{i}:{b}");
                possible &= is_free(rows, i, &new, b);
                rows.entry(i).and_modify(|row| row.0 = new);
            }
            let sql = "UPDATE t SET a = id || ':' || b WHERE id BETWEEN $1 AND $2";
            conn.execute(sql, &[&id, &to]).await
        }
        10 => {
            for row in rows.values_mut().filter(|row| row.1 == b) {
                row.2 = c.clone();
            }
            conn.execute("UPDATE t SET c = $1 WHERE b = $2", &[&c, &b])
                .await
        }
        11 => {
            let moved: Vec<_> = rows.range(id..=to.min(4999)).map(|(i, _)| *i).collect();
            for i in moved {
                possible &= !rows.contains_key(&(i + 5000));
                if let Some(row) = rows.remove(&i) {
                    rows.insert(i + 5000, row);
                }
            }
            let sql = "UPDATE t SET id = id + 5000 WHERE id >= $1 AND id <= $2 AND id < 5000";
            conn.execute(sql, &[&id, &to]).await
        }
        12 => {
            rows.remove(&id);
            conn.execute("DELETE FROM t WHERE id = $1", &[&id]).await
        }
        13 => {
            rows.retain(|i, _| *i < id || *i > to);
            conn.execute("DELETE FROM t WHERE id >= $1 AND id <= $2", &[&id, &to])
                .await
        }
        14 => {
            rows.retain(|_, row| row.1 != b || row.0 <= a);
            conn.execute("DELETE FROM t WHERE b = $1 AND a > $2", &[&b, &a])
                .await
        }
        _ => {
            rows.retain(|_, row| row.0 != a);
            conn.execute("DELETE FROM t WHERE a = $1", &[&a]).await
        }
    };
    let changed = match kind {
        0..=7 => 1,
        8 => 25,
        12..=15 => before.len() - rows.len(),
        9 => before.range(id..=to).count(),
        10 => before.values().filter(|row| row.1 == b).count(),
        _ => before.range(id..=to.min(4999)).count(),
    };
    if possible {
        assert_eq!(
            answer.unwrap_or_else(|e| panic!("{kind}: {e}")),
            changed as u64,
            "{kind}"
        );
    } else {
        let error = answer.expect_err("a key is taken").to_string();
        assert!(
            error.contains("UNIQUE constraint failed"),
            "{kind}: {error}"
        );
        *rows = before;
    }
}

/// The table, each index, and SQLite's own rules for a file.
async fn check(conn: &SqliteConnection, rows: &Rows, round: usize) {
    let answer = conn
        .query("PRAGMA integrity_check", &[])
        .await
        .expect("check");
    let answer: Vec<_> = answer.iter().map(|row| row.values().to_vec()).collect();
    assert_eq!(answer, [[Value::Text("ok".into())]], "round {round}");

    let found = conn
        .query("SELECT id, a, b, c FROM t NOT INDEXED ORDER BY id", &[])
        .await;
    let found: Vec<_> = found
        .expect("select")
        .into_iter()
        .map(|row| row.into_values())
        .collect();
    let expected = rows.iter().map(|(id, (a, b, c))| {
        vec![
            Value::I64(*id),
            Value::Text(a.clone()),
            Value::I64(*b),
            Value::Blob(c.clone()),
        ]
    });
    assert!(
        found == expected.collect::<Vec<_>>(),
        "the rows are wrong in round {round}"
    );

    let mut all: Vec<_> = rows.iter().collect();
    let same = async |name: &str, sql: &str, all: &[(&i64, &Row)]| {
        let found = conn.query(sql, &[]).await.expect("select");
        let found: Vec<_> = found.into_iter().map(|row| row.into_values()).collect();
        let expected: Vec<_> = all.iter().map(|(id, _)| vec![Value::I64(**id)]).collect();
        assert!(found == expected, "{name} is wrong in round {round}");
    };
    all.sort_by(|x, y| x.1 .0.cmp(&y.1 .0).then(x.0.cmp(y.0)));
    let sql = "SELECT id FROM t INDEXED BY t_a WHERE a > '' ORDER BY a, id";
    same("t_a", sql, &all).await;
    all.sort_by(|x, y| {
        x.1 .2
            .cmp(&y.1 .2)
            .then(y.1 .1.cmp(&x.1 .1))
            .then(x.0.cmp(y.0))
    });
    let sql = "SELECT id FROM t INDEXED BY t_cb WHERE c >= x'' ORDER BY c, b DESC, id";
    same("t_cb", sql, &all).await;
    all.sort_by(|x, y| x.1 .1.cmp(&y.1 .1).then(x.1 .0.cmp(&y.1 .0)));
    all.retain(|row| row.1 .1 < 30);
    let sql = "SELECT id FROM t WHERE b >= 0 AND b < 30 ORDER BY b, a";
    same("the unique index", sql, &all).await;
    all.retain(|row| row.1 .1 % 3 == 0);
    all.sort_by_key(|row| (row.1 .1, *row.0));
    let sql = "SELECT id FROM t INDEXED BY t_part WHERE b % 3 = 0 AND b < 30 ORDER BY b, id";
    same("t_part", sql, &all).await;
}

/// Some changes, each for itself or all in one transaction.
async fn some_changes(conn: &SqliteConnection, random: &mut Random, rows: &mut Rows, longest: i64) {
    let before = rows.clone();
    let tx = match random.below(3) {
        0 => None,
        _ => Some(conn.transaction().await.expect("begin")),
    };
    for _ in 0..=random.below(14) {
        change(conn, random, rows, longest).await;
    }
    let end = random.below(5);
    match tx {
        Some(tx) if end == 0 => {
            tx.rollback().await.expect("rollback");
            *rows = before;
        }
        Some(tx) if end == 1 => {
            drop(tx);
            *rows = before;
        }
        Some(tx) => tx.commit().await.expect("commit"),
        None => {}
    }
}

/// The file is opened again from time to time.
async fn storm(seed: u64, longest: i64, page_size: u32) {
    let directory = tempfile::tempdir().expect("directory");
    let path = directory.path().join("many.db");
    let path = path.to_str().expect("a path in UTF-8");
    let mut conn = SqliteConnection::open(path).await.expect("open");
    if page_size != 4096 {
        let sql = format!("PRAGMA page_size = {page_size}");
        conn.execute(&sql, &[]).await.expect("page size");
    }
    conn.execute_batch(SCHEMA).await.expect("schema");
    let mut random = Random(seed);
    let mut rows = Rows::new();
    for round in 0..160 {
        some_changes(&conn, &mut random, &mut rows, longest).await;
        if round % 16 == 15 {
            check(&conn, &rows, round).await;
            drop(conn);
            conn = SqliteConnection::open(path).await.expect("open again");
            check(&conn, &rows, round).await;
        }
    }
    assert!(rows.len() > 200, "{} rows are few", rows.len());
}

#[tokio::test]
async fn test_short_keys() {
    for seed in 0..3 {
        storm(seed, 12, 4096).await;
    }
}

/// Keys of very different length make indexes of three and more levels.
#[tokio::test]
async fn test_keys_of_mixed_length() {
    for seed in 10..13 {
        storm(seed, 700, 4096).await;
    }
}

#[tokio::test]
async fn test_small_pages() {
    for seed in 20..23 {
        storm(seed, 150, 512).await;
    }
}
