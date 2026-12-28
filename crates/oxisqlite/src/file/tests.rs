//! Texts that are made out of others: what SQLite 3.54 writes for the same statement, or what has the same meaning for it.

use super::definition::{Affinity, Table};
use super::pages::Image;
use super::survey::survey;
use super::{FileCheck, Finding, Remedy};
use crate::sql::Change;

#[test]
fn a_table_without_rowid_gets_one() {
    for (body, wanted) in [
        // A single INTEGER key would become another name for the rowid.
        (
            "(k INTEGER PRIMARY KEY, v) WITHOUT ROWID",
            "(k INT NOT NULL PRIMARY KEY, v)",
        ),
        (
            "(k TEXT PRIMARY KEY, v INTEGER) WITHOUT ROWID",
            "(k TEXT NOT NULL PRIMARY KEY, v INTEGER)",
        ),
        (
            "(a INTEGER, b TEXT NOT NULL, PRIMARY KEY (b, A)) WITHOUT ROWID",
            "(a INTEGER NOT NULL, b TEXT NOT NULL, PRIMARY KEY (b, A))",
        ),
        (
            "(k \"integer\", v ANY, PRIMARY KEY (k)) STRICT, WITHOUT ROWID",
            "(k INT NOT NULL, v ANY, PRIMARY KEY (k)) STRICT",
        ),
    ] {
        let sql = format!("CREATE TABLE t {body}");
        let changed = Table::of(&sql).and_then(|table| table.with_rowid(&sql));
        assert_eq!(changed, Some(format!("CREATE TABLE t {wanted}")), "{sql}");
    }
    for sql in [
        "CREATE TABLE t (k PRIMARY KEY, v)",
        "CREATE TABLE t (k, v) WITHOUT ROWID",
    ] {
        let changed = Table::of(sql).and_then(|table| table.with_rowid(sql));
        assert_eq!(changed, None, "{sql}");
    }
}

#[test]
fn a_comma_that_an_earlier_version_left_away_comes_back() {
    let comma = |sql: &str| Table::of(sql).and_then(|table| table.with_comma(sql));
    assert_eq!(
        comma("CREATE TABLE t (k INT PRIMARY KEY) WITHOUT ROWID STRICT"),
        Some("CREATE TABLE t (k INT PRIMARY KEY) WITHOUT ROWID, STRICT".to_owned())
    );
    for sql in [
        "CREATE TABLE t (k INT PRIMARY KEY) WITHOUT ROWID, STRICT",
        "CREATE TABLE t (k INT PRIMARY KEY) WITHOUT ROWID",
        "CREATE TABLE t (k INT PRIMARY KEY) STRICT",
    ] {
        assert_eq!(comma(sql), None, "{sql}");
    }
}

#[test]
fn alter_table_changes_only_the_place_of_the_column() {
    let add = |text: &str| Change::Add(text.to_owned());
    let drop = |name: &str| Change::Drop(name.to_owned());
    for (body, change, wanted) in [
        (
            "(a, b TEXT UNIQUE, c, UNIQUE (c, b))",
            add("d INT DEFAULT 5"),
            "(a, b TEXT UNIQUE, c, d INT DEFAULT 5, UNIQUE (c, b))",
        ),
        (
            "(a, b, c DEFAULT 'x, y', UNIQUE (c, a))",
            drop("b"),
            "(a, c DEFAULT 'x, y', UNIQUE (c, a))",
        ),
        ("(a INT, b, C, d)", drop("d"), "(a INT, b, C)"),
        ("(a INT, b, C, d)", drop("a"), "(b, C, d)"),
        (
            "(a, b PRIMARY KEY, id INTEGER)",
            drop("a"),
            "(b PRIMARY KEY, id INTEGER)",
        ),
        (
            "(x, id INTEGER PRIMARY KEY, b)",
            drop("X"),
            "(id INTEGER PRIMARY KEY, b)",
        ),
    ] {
        let sql = format!("CREATE TABLE t {body}");
        let changed = Table::changed(&sql, &change);
        assert_eq!(changed, Some(format!("CREATE TABLE t {wanted}")), "{sql}");
    }
    for change in [
        drop("a"),
        drop("nothing"),
        Change::Rename("b".to_owned()),
        add("d UNIQUE"),
    ] {
        let changed = Table::changed("CREATE TABLE t (a, b, UNIQUE (a))", &change);
        assert_eq!(changed, None, "{change:?}");
    }
}

/// `ANY` keeps every value in a `STRICT` table. In others it is a type that nobody knows, and those are for numbers.
#[test]
fn any_is_a_type_of_strict_tables() {
    let affinity = |sql: &str| Table::of(sql).map(|table| table.columns[0].affinity);
    let strict = affinity("CREATE TABLE t (a ANY, b INT) STRICT");
    assert_eq!(strict, Some(Affinity::Blob));
    let other = affinity("CREATE TABLE t (a ANY, b INT)");
    assert_eq!(other, Some(Affinity::Numeric));
}

#[test]
fn names_and_texts_that_look_like_words_of_the_grammar() {
    let columns = |sql: &str| {
        let table = Table::of(sql)?;
        let names = table.columns.into_iter().map(|column| column.name);
        Some(names.collect::<Vec<_>>().join(" "))
    };
    for (sql, wanted) in [
        (
            "CREATE TABLE t (a DEFAULT x'00', b DEFAULT 'x')",
            Some("a b"),
        ),
        ("CREATE TABLE t (a DEFAULT 'b' 'c', d)", None),
        ("CREATE TABLE t (a DEFAULT -'5', b)", Some("a b")),
        ("CREATE TABLE t (a DEFAULT \"5\", b)", Some("a b")),
        ("CREATE TABLE t (a DEFAULT -\"5\", b)", None),
    ] {
        assert_eq!(columns(sql).as_deref(), wanted, "{sql}");
    }
}

#[test]
fn a_check_has_a_line_for_each_finding() {
    let finding = |table: Option<&str>, text: &str| Finding {
        table: table.map(str::to_owned),
        text: text.to_owned(),
        remedy: Remedy::Upgrade,
    };
    let mut check = FileCheck {
        earlier_version: true,
        findings: Vec::new(),
    };
    assert_eq!(check.to_string(), "nothing is wrong");
    check.findings = vec![finding(Some("t"), "one"), finding(None, "two")];
    assert_eq!(check.to_string(), "table t: one\ntwo");
}

/// This is the last look at a new database before it takes the place of the old one.
#[test]
fn another_value_or_a_missing_row_is_noticed() {
    let whole = include_bytes!("../../tests/files/data/alias.db");
    let at = whole.windows(5).position(|five| five == b"seven");
    let at = at.expect("a text in the table five");
    let compared = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = whole.to_vec();
        change(&mut bytes);
        let (old, new) = (&whole[..], &bytes[..]);
        let old = Image::of(&old).expect("a file").expect("a database");
        let new = Image::of(&new).expect("a file").expect("a database");
        survey(&old, &[]).compare(&survey(&new, &[]))
    };
    assert_eq!(compared(&|_| {}), Ok(()));
    let value = compared(&|bytes| bytes[at] = b'S');
    assert_eq!(
        value,
        Err("the table five has other values than before".to_owned())
    );
    // The fourth and fifth byte of a page say how many rows it has.
    let row = compared(&|bytes| bytes[at / 4096 * 4096 + 4] = 1);
    assert_eq!(
        row,
        Err("the table five has 1 rows instead of 2".to_owned())
    );
}
