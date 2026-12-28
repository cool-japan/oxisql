//! Files of SQLite. Those with a virtual table, with a table `WITHOUT ROWID` or with `auto_vacuum` are read and not written.

use super::*;
use limbo::{check_file, upgrade_file, UpgradeOptions};

const ONLY_READ: [&str; 5] = [
    "search.db",
    "roads.gpkg",
    "keys.db",
    "keys-log.db",
    "compact.db",
];

/// Two connections to an ordinary database.
async fn ordinary(directory: &tempfile::TempDir) -> (Connection, Connection) {
    let path = directory.path().join("mine.db");
    let database = Builder::new_local(path.to_str().expect("a path in UTF-8"))
        .build()
        .await
        .expect("open");
    let connect = || database.connect().expect("a connection");
    (connect(), connect())
}

#[tokio::test]
async fn ordinary_tables_beside_a_virtual_one_are_read() {
    let file = File::copy("search.db");
    let conn = file.connect().await;
    for (sql, answer) in [
        ("SELECT * FROM notes WHERE title = 'two'", "2|two|a|2.5"),
        ("SELECT id FROM notes WHERE body = 'b'", "1"),
        ("SELECT id FROM notes INDEXED BY notes_body WHERE body = 'b'", "1"),
        ("SELECT count(*), sum(r), max(title) FROM notes", "3|3.0|two"),
        ("SELECT * FROM titles ORDER BY title DESC", "2|two 1|one 3|Three"),
        ("SELECT a.id, b.id FROM notes a JOIN notes b ON a.r < b.r ORDER BY 1, 2", "1|2 3|1 3|2"),
        (
            "SELECT type, name FROM sqlite_schema WHERE name NOT LIKE 'docs_%'",
            "table|notes index|sqlite_autoindex_notes_1 index|notes_body table|docs trigger|notes_in view|titles",
        ),
        ("SELECT name FROM pragma_table_info('notes')", "id title body r"),
        ("SELECT name FROM pragma_index_list('notes') ORDER BY name", "notes_body sqlite_autoindex_notes_1"),
        ("PRAGMA user_version", "7"),
        ("PRAGMA integrity_check", "ok"),
    ] {
        assert_eq!(ask(&conn, sql).await, answer, "{sql}");
    }
    drop(conn);
    assert!(file.is_untouched());
}

#[tokio::test]
async fn a_virtual_table_is_an_error_that_names_it() {
    let file = File::copy("search.db");
    let conn = file.connect().await;
    run(&conn, "CREATE TEMP VIEW mine AS SELECT * FROM docs").await;
    for sql in [
        "SELECT * FROM docs",
        "SELECT * FROM main.Docs",
        "SELECT id FROM notes WHERE id IN (SELECT rowid FROM docs WHERE docs MATCH 'two')",
        "SELECT * FROM mine",
        "INSERT INTO docs (title) VALUES ('new')",
        "DROP TABLE docs",
        "DROP TABLE IF EXISTS main.docs",
        "PRAGMA table_info(docs)",
        "PRAGMA table_info('docs')",
        "SELECT * FROM pragma_table_info('docs')",
        "CREATE TEMP TABLE copied AS SELECT * FROM docs",
        // Its trigger writes into the virtual table.
        "INSERT INTO notes DEFAULT VALUES",
    ] {
        let error = refused(&conn, sql).await;
        assert!(
            error.contains("no such module: fts5, which the virtual table \"docs\" needs"),
            "{sql}: {error}"
        );
    }
    // `execute` stops at the first row, and the virtual table comes later.
    let error = ask(
        &conn,
        "SELECT m.name, c.name FROM sqlite_schema m JOIN pragma_table_info(m.name) c",
    )
    .await;
    assert!(
        error.contains("no such module: fts5, which the virtual table \"docs\" needs"),
        "{error}"
    );
    let geo = File::copy("roads.gpkg").connect().await;
    let error = refused(&geo, "SELECT id FROM rtree_roads_geom WHERE minx < 50").await;
    assert!(error.contains("no such module: rtree"), "{error}");
}

#[tokio::test]
async fn a_table_without_rowid_is_read_rightly() {
    for name in ["keys.db", "keys-log.db"] {
        let file = File::copy(name);
        let conn = file.connect().await;
        for (sql, answer) in [
            (
                "SELECT * FROM pair WHERE a < 4 ORDER BY a, b",
                "x|1|2.0 y|1|2.5 x|2|NULL z|3|2.0",
            ),
            ("SELECT v FROM pair WHERE a = 1 AND b = 'y'", "2.5"),
            ("SELECT a, b FROM pair WHERE v = 2 ORDER BY a", "1|x 3|z"),
            (
                "SELECT * FROM both WHERE v < 3 ORDER BY name, b",
                "first|x|2.0 first|y|2.5 second|x|2.0 second|y|2.5 third|z|2.0",
            ),
            (
                "SELECT i.name, p.b FROM item i JOIN pair p ON p.v = 2 WHERE i.a < 4 ORDER BY 1, 2",
                "first|x first|z second|x second|z third|x third|z",
            ),
            (
                "SELECT a, count(*), sum(v) FROM pair WHERE a < 4 GROUP BY a",
                "1|2|4.5 2|1|NULL 3|1|2.0",
            ),
            ("SELECT max(b) FROM pair WHERE a < 3", "y"),
            (
                "PRAGMA table_info(pair)",
                "0|b|TEXT|1|NULL|2 1|a|INTEGER|1|NULL|1 2|v|REAL|0|NULL|0",
            ),
            (
                "SELECT type, name FROM sqlite_schema",
                "table|pair index|pair_v table|item index|sqlite_autoindex_item_1 view|both",
            ),
        ] {
            assert_eq!(ask(&conn, sql).await, answer, "{name}: {sql}");
        }
        let new = if name == "keys.db" {
            ""
        } else {
            "fourth|new|7.0"
        };
        assert_eq!(
            ask(&conn, "SELECT * FROM both WHERE v > 3").await,
            new,
            "{name}"
        );
        drop(conn);
        assert!(file.is_untouched(), "{name}");
    }
}

/// The engine finds these tables, and gives other values than those that are there.
#[tokio::test]
async fn a_table_without_rowid_that_would_be_read_wrong_is_an_error_that_names_it() {
    let file = File::copy("unread.db");
    let conn = file.connect().await;
    for (sql, answer) in [
        ("SELECT * FROM kept WHERE a = 2", "2|6|18"),
        (
            "SELECT i.name, k.thrice FROM item i JOIN kept k ON k.b > i.id + 3 ORDER BY 1, 2",
            "one|15 one|18 two|18",
        ),
        ("SELECT id FROM item WHERE name = 'two'", "2"),
        (
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table'",
            "4",
        ),
    ] {
        assert_eq!(ask(&conn, sql).await, answer, "{sql}");
    }
    let generated = "OxiSQL cannot read the table \"sums\" WITHOUT ROWID, because it has a generated column that is not STORED; SQLite can";
    let collated = "OxiSQL cannot read the table \"codes\" WITHOUT ROWID, because its PRIMARY KEY has another COLLATE than the column; SQLite can";
    for (sql, expected) in [
        ("SELECT a FROM sums", generated),
        ("SELECT * FROM all_sums", generated),
        (
            "SELECT id FROM item WHERE id IN (SELECT a FROM main.Sums)",
            generated,
        ),
        ("PRAGMA table_info(sums)", generated),
        ("DROP TABLE sums", generated),
        // Its trigger writes into the table.
        ("INSERT INTO item VALUES (3, 'three')", generated),
        ("SELECT v FROM codes WHERE code = 'a'", collated),
        ("CREATE TEMP TABLE copied AS SELECT * FROM codes", collated),
    ] {
        let error = refused(&conn, sql).await;
        assert!(error.contains(expected), "{sql}: {error}");
    }
    let error = refused(&conn, "DELETE FROM item").await;
    assert!(
        error.contains("attempt to write a readonly database"),
        "{error}"
    );
    drop(conn);
    assert!(file.is_untouched());
}

/// A view can stand before what it reads, or read what is gone; and SQLite takes definitions that others do not.
#[tokio::test]
async fn a_file_with_views_that_do_not_work_is_read_and_written() {
    let file = File::copy("views.db");
    let conn = file.connect().await;
    for (sql, answer) in [
        ("SELECT * FROM joined", "1|one|1.5|w"),
        ("SELECT name FROM pragma_table_info('joined')", "x y z w"),
        (
            "SELECT name, \"notnull\" FROM pragma_table_info('child')",
            "id|0 parent|1 note|1 without|0",
        ),
        ("SELECT without FROM child", "o"),
        (
            "SELECT x FROM a WHERE y > 'a' COLLATE NOCASE ORDER BY x",
            "1 2",
        ),
        ("PRAGMA integrity_check", "ok"),
    ] {
        assert_eq!(ask(&conn, sql).await, answer, "{sql}");
    }
    for (sql, expected) in [
        ("SELECT * FROM lost", "no such table: gone"),
        ("SELECT * FROM twice", "view 'twice' could not be loaded"),
        (
            "INSERT INTO joined (x, y) VALUES (5, 6)",
            "cannot modify joined because it is a view, and OxiSQL does not run its INSTEAD OF trigger \"joined_in\"",
        ),
        // The engine would leave the trigger in the file, and SQLite could not open that any more.
        (
            "DROP VIEW joined",
            "OxiSQL cannot drop the view \"joined\" while its trigger \"joined_in\" is there. What to do: DROP the trigger first",
        ),
        ("INSERT INTO child VALUES (8, NULL, 'n', 'o')", "NOT NULL constraint failed: child.parent"),
        ("INSERT INTO child VALUES (8, 1, NULL, 'o')", "NOT NULL constraint failed: child.note"),
    ] {
        let error = refused(&conn, sql).await;
        assert!(error.contains(expected), "{sql}: {error}");
    }
    let changes = [
        "INSERT INTO a VALUES (3, 'three')",
        "DROP TRIGGER joined_in",
        "DROP VIEW joined",
        "DROP VIEW lost",
        "DROP VIEW twice",
    ];
    for sql in changes {
        run(&conn, sql).await;
    }
    assert_eq!(
        ask(&conn, "SELECT name FROM sqlite_schema").await,
        "a sqlite_autoindex_a_1 b child some"
    );
    assert_eq!(
        ask(
            &conn,
            "SELECT x FROM a INDEXED BY some WHERE y > 'a' COLLATE NOCASE ORDER BY y"
        )
        .await,
        "2 1 3"
    );
    drop(conn);
    let check = check_file(&file.path()).expect("a check");
    assert!(check.is_sound() && !check.earlier_version, "{check}");
}

/// In the old schema format SQLite does not heed `DESC`. The engine does: with the first change of the schema the file gets the
/// format in which both do.
#[tokio::test]
async fn an_old_schema_format_becomes_the_new_one() {
    let format = |path: &str| std::fs::read(path).expect("its bytes")[44..48].to_vec();
    for mode in ["delete", "wal"] {
        let file = File::copy("format1.db");
        let conn = file.connect().await;
        for (sql, answer) in [
            ("SELECT id FROM item WHERE desc = 'b'", "1"),
            (
                "SELECT id FROM item WHERE desc > 'a' ORDER BY desc DESC",
                "4 1",
            ),
            ("SELECT id FROM number WHERE id > 5", "7"),
            ("PRAGMA integrity_check", "ok"),
        ] {
            assert_eq!(ask(&conn, sql).await, answer, "{sql}");
        }
        drop(conn);
        assert!(file.is_untouched());
        let conn = file.connect().await;
        assert_eq!(
            ask(&conn, &format!("PRAGMA journal_mode = {mode}")).await,
            mode
        );
        run(&conn, "UPDATE item SET desc = 'bb' WHERE id = 1").await;
        for sql in [
            "CREATE INDEX item_down ON item (name DESC, id)",
            "CREATE TABLE late (a, b, UNIQUE (a DESC, b))",
            "INSERT INTO late VALUES (1, 'x'), (2, 'y'), (3, 'z')",
            "INSERT INTO item VALUES (5, 'fifth', 'd')",
        ] {
            run(&conn, sql).await;
        }
        // What stands in the log counts, too: a program that ends here has to leave a right file.
        let copy = tempfile::tempdir().expect("a directory");
        for name in file.names() {
            std::fs::copy(file.at(&name), copy.path().join(&name)).expect("a copy");
        }
        let check = check_file(
            copy.path()
                .join("format1.db")
                .to_str()
                .expect("a path in UTF-8"),
        )
        .expect("a check");
        assert!(check.findings.is_empty(), "{mode}: {check}");
        assert_eq!(
            ask(
                &conn,
                "SELECT name FROM item WHERE name > 'first' ORDER BY name DESC"
            )
            .await,
            "third second fourth"
        );
        assert_eq!(ask(&conn, "SELECT b FROM late WHERE a = 2").await, "y");
        drop(conn);
        assert_eq!(format(&file.path()), [0, 0, 0, 4], "{mode}");
        let check = check_file(&file.path()).expect("a check");
        assert!(check.findings.is_empty(), "{mode}: {check}");
    }
}

/// An index with `DESC` is in another order in such a file than the engine takes it for: lookups would find nothing.
#[tokio::test]
async fn an_old_schema_format_with_a_descending_index_is_refused() {
    let because = "the index \"item_down\" has DESC, which SQLite does not heed in the old schema format of this file";
    let file = File::copy("format1-desc.db");
    for what in [OldFiles::Refuse, OldFiles::Upgrade] {
        let error = file.open(what).await.expect_err("an error").to_string();
        assert!(
            error.contains(because) && error.contains("VACUUM it once with SQLite"),
            "{error}"
        );
    }
    let main = Builder::new_local(&file.at("main.db"))
        .build()
        .await
        .expect("open")
        .connect()
        .expect("a connection");
    run(&main, "PRAGMA page_size = 512").await;
    let error = refused(&main, &format!("ATTACH '{}' AS old", file.path())).await;
    assert!(error.contains(because), "{error}");
    drop(main);
    let check = check_file(&file.path()).expect("a check");
    assert!(
        !check.is_sound() && check.to_string().contains(because),
        "{check}"
    );
    let error = Database::open_from_bytes(&std::fs::read(file.path()).expect("its bytes"))
        .expect_err("an error")
        .to_string();
    assert!(error.contains(because), "{error}");
    // One in which an earlier version of OxiSQL has written can be converted.
    let file = File::copy_with("format1-desc.db", 48, &(-2000_i32).to_be_bytes());
    let error = file
        .open(OldFiles::Refuse)
        .await
        .expect_err("an error")
        .to_string();
    assert!(
        error.contains(because) && error.contains("has to be converted"),
        "{error}"
    );
    assert!(file.is_untouched());
    let conn = file
        .open(OldFiles::Upgrade)
        .await
        .expect("open")
        .connect()
        .expect("a connection");
    let sql = "SELECT name FROM item INDEXED BY item_down WHERE name > 'first' ORDER BY name DESC";
    assert_eq!(ask(&conn, sql).await, "third second fourth");
    run(&conn, "DELETE FROM item WHERE name = 'third'").await;
    drop(conn);
    let check = check_file(&file.path()).expect("a check");
    assert!(check.findings.is_empty(), "{check}");
}

/// SQLite moves pages by a map that stands in such a file. The engine would leave a wrong one behind.
#[tokio::test]
async fn a_file_with_auto_vacuum_is_read_and_not_written() {
    // The same file says with another number that it gets smaller only when it is told to.
    for (mode, number) in [("FULL", 0), ("INCREMENTAL", 1)] {
        let file = File::copy_with("compact.db", 67, &[number]);
        let conn = file.connect().await;
        for (sql, answer) in [
            ("SELECT count(*), sum(id) FROM item", "14|165"),
            ("SELECT id FROM item WHERE name = 'third'", "3"),
            ("SELECT id FROM item WHERE note = 'a'", "2"),
            ("SELECT max(name) FROM item WHERE note < 'b'", "second"),
            ("PRAGMA auto_vacuum", if number == 0 { "1" } else { "2" }),
            ("PRAGMA auto_vacuum = NONE", ""),
            ("PRAGMA incremental_vacuum", ""),
            ("PRAGMA integrity_check", "ok"),
        ] {
            assert_eq!(ask(&conn, sql).await, answer, "{mode}: {sql}");
        }
        let copy = file.at("copy.db");
        for sql in ["VACUUM", &format!("VACUUM INTO '{copy}'")] {
            let error = refused(&conn, sql).await;
            assert!(
                error.contains("OxiSQL cannot VACUUM a database with auto_vacuum; SQLite can"),
                "{mode}: {error}"
            );
        }
        drop(conn);
        assert!(file.is_untouched(), "{mode}: {:?}", file.names());
    }
}

#[tokio::test]
async fn a_new_file_never_has_auto_vacuum() {
    for mode in ["FULL", "INCREMENTAL", "1", "2"] {
        let directory = tempfile::tempdir().expect("a directory");
        let (conn, _) = ordinary(&directory).await;
        for sql in [
            &format!("PRAGMA auto_vacuum = {mode}"),
            "CREATE TABLE t (a UNIQUE)",
            "INSERT INTO t VALUES (1)",
            "VACUUM",
        ] {
            run(&conn, sql).await;
        }
        assert_eq!(ask(&conn, "PRAGMA auto_vacuum").await, "0", "{mode}");
        assert_eq!(ask(&conn, "PRAGMA page_count").await, "3", "{mode}");
        run(&conn, "PRAGMA wal_checkpoint(TRUNCATE)").await;
        let bytes = std::fs::read(directory.path().join("mine.db")).expect("its bytes");
        assert_eq!(
            (&bytes[52..56], &bytes[64..68]),
            (&[0; 4][..], &[0; 4][..]),
            "{mode}"
        );
    }
}

/// SQLite has no objection to any of these. Each file is made under another name of the same length, which is then replaced.
#[tokio::test]
async fn known_difference_files_that_are_not_opened() {
    let table = "CREATE TABLE t (a)";
    for (setup, ours, theirs, expected) in [
        // The engine has table-valued functions of these names, and enters them as tables before it reads the file.
        (["CREATE TABLE xenerate_series (a)", table], "xenerate_series", "generate_series", "table generate_series already exists"),
        (["CREATE VIEW xson_each AS SELECT 1 AS a", table], "xson_each", "json_each", "table json_each already exists"),
        ([table, "CREATE INDEX xson_tree ON t (a)"], "xson_tree", "json_tree", "there is already a table named json_tree"),
        // SQLite takes another name for the table that a trigger changes since a version after 3.46.
        (
            ["CREATE TABLE u_as_q (a)", "CREATE TRIGGER g AFTER INSERT ON u_as_q BEGIN UPDATE u_as_q SET a = 1; END"],
            "UPDATE u_as_q",
            "UPDATE u AS q",
            "invalid trigger sql: CREATE TRIGGER g AFTER INSERT ON u_as_q BEGIN UPDATE u AS q SET a = 1",
        ),
        // Only the program that has made the file knows its collation.
        ([table, "CREATE TABLE u (a TEXT COLLATE NOCASE)"], "COLLATE NOCASE", "COLLATE nordic", "no such collation sequence: nordic"),
        // The engine would take this one for the order of German, and the index would be wrong for that program.
        ([table, "CREATE TABLE u (a TEXT COLLATE RTRIM)"], "COLLATE RTRIM", "COLLATE \"de\" ", "no such collation sequence: de"),
        ([table, "CREATE INDEX i ON t (a COLLATE RTRIM)"], "COLLATE RTRIM", "COLLATE 'de' ", "no such collation sequence: de"),
        ([table, "CREATE TABLE u (a strukt(10))"], "strukt(10)", "struct(10)", "inline STRUCT/UNION column types are not supported"),
        ([table, "PRAGMA user_version = 7"], "\0\0\0\x01\0\0\0\x07", "\0\0\0\x02\0\0\0\x07", "Unsupported text encoding: UTF-16le"),
    ] {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("theirs.db");
        let open = || async { Builder::new_local(path.to_str().expect("a path in UTF-8")).build().await };
        let conn = open().await.expect("open").connect().expect("a connection");
        for sql in setup {
            run(&conn, sql).await;
        }
        drop(conn);
        let mut bytes = std::fs::read(&path).expect("its bytes");
        let places: Vec<usize> = (0..bytes.len()).filter(|at| bytes[*at..].starts_with(ours.as_bytes())).collect();
        assert!(!places.is_empty() && ours.len() == theirs.len(), "{ours}");
        for at in places {
            bytes[at..at + ours.len()].copy_from_slice(theirs.as_bytes());
        }
        std::fs::write(&path, &bytes).expect("written");
        let error = open().await.expect_err("an error").to_string();
        assert!(error.contains(expected), "{theirs}: {error}");
        assert!(contents(directory.path()) == BTreeMap::from([("theirs.db".to_owned(), bytes)]), "{theirs}");
    }
}

/// Where no index depends on it, the collation of another program keeps nobody from the rest of the file.
#[tokio::test]
async fn a_collation_of_another_program_is_an_error_where_it_is_used() {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("theirs.db");
    let open = || async {
        let database = Builder::new_local(path.to_str().expect("a path in UTF-8"));
        let database = database.build().await.expect("open");
        database.connect().expect("a connection")
    };
    let conn = open().await;
    for sql in [
        "CREATE TABLE t (a)",
        "CREATE TABLE log (a)",
        "CREATE TABLE u (a CHECK (a > 'a' COLLATE RTRIM))",
        "CREATE VIEW v AS SELECT a FROM t ORDER BY a COLLATE RTRIM",
        "CREATE TRIGGER g AFTER INSERT ON t WHEN new.a > 'a' COLLATE RTRIM BEGIN INSERT INTO log VALUES (new.a); END",
        "INSERT INTO t VALUES ('a')",
    ] {
        run(&conn, sql).await;
    }
    drop(conn);
    let mut bytes = std::fs::read(&path).expect("its bytes");
    let (ours, theirs) = (b"COLLATE RTRIM", b"COLLATE \"de\" ");
    let places: Vec<usize> = (0..bytes.len())
        .filter(|at| bytes[*at..].starts_with(ours))
        .collect();
    assert_eq!(places.len(), 3);
    for at in places {
        bytes[at..at + ours.len()].copy_from_slice(theirs);
    }
    std::fs::write(&path, &bytes).expect("written");
    let conn = open().await;
    for sql in [
        "SELECT * FROM v",
        "INSERT INTO t VALUES ('b')",
        "INSERT INTO u VALUES ('b')",
    ] {
        let error = conn.execute(sql, ()).await.expect_err(sql).to_string();
        assert!(
            error.contains("no such collation sequence: de`"),
            "{sql}: {error}"
        );
    }
    run(&conn, "INSERT INTO log SELECT a FROM t").await;
    let mut rows = conn
        .query("SELECT count(*) FROM log, t", ())
        .await
        .expect("rows");
    let row = rows.next().await.expect("a row").expect("a row");
    assert_eq!(row.get_value(0).expect("a value"), Value::Integer(1));
    // What writes the definitions anew is an error, or leaves them as they are.
    for (sql, expected) in [
        ("VACUUM", "no such collation sequence: de`"),
        (
            "ALTER TABLE log RENAME TO other",
            "What to do: use the program that has its COLLATE",
        ),
    ] {
        let error = conn.execute(sql, ()).await.expect_err(sql).to_string();
        assert!(error.contains(expected), "{sql}: {error}");
    }
    run(&conn, "ALTER TABLE u ADD COLUMN b").await;
    run(&conn, "ALTER TABLE log ADD COLUMN b").await;
    let known = "SELECT count(*) FROM sqlite_schema WHERE sql LIKE '%COLLATE \"de\" %'";
    let mut rows = conn.query(known, ()).await.expect("rows");
    let row = rows.next().await.expect("a row").expect("a row");
    assert_eq!(row.get_value(0).expect("a value"), Value::Integer(3));
}

/// The error comes before the first page is changed, and says what to do.
#[tokio::test]
async fn a_file_with_something_hidden_is_not_written() {
    for name in ONLY_READ {
        let file = File::copy(name);
        let conn = file.connect().await;
        let (table, column) = match name {
            "search.db" => ("notes", "title"),
            "roads.gpkg" => ("gpkg_ogr_contents", "feature_count"),
            _ => ("item", "name"),
        };
        let because = match name {
            "search.db" => "the virtual table \"docs\" (module fts5)",
            "roads.gpkg" => "the virtual table \"rtree_roads_geom\" (module rtree)",
            "compact.db" => "because of auto_vacuum",
            _ => "the table \"pair\" WITHOUT ROWID",
        };
        let advice = match name {
            "compact.db" => "switch it off with SQLite (PRAGMA auto_vacuum = NONE, and then VACUUM), or ATTACH it to a new database",
            _ => "write it with SQLite, or ATTACH it to a new database",
        };
        let mut changes = vec![
            format!("UPDATE {table} SET rowid = rowid"),
            format!("DELETE FROM {table}"),
            format!("DROP TABLE {table}"),
            format!("CREATE INDEX mine ON {table} ({column})"),
            format!("ALTER TABLE {table} ADD COLUMN extra"),
            "CREATE TABLE mine (a)".to_owned(),
            "CREATE VIEW mine AS SELECT 1".to_owned(),
            "PRAGMA user_version = 8".to_owned(),
            format!("ANALYZE {table}"),
            "ANALYZE".to_owned(),
        ];
        if because.contains("\"pair\"") {
            let insert = "INSERT INTO pair (a, b) VALUES (1, 'x') ON CONFLICT (a, b)";
            changes.push(format!("{insert} DO NOTHING"));
            changes.push(format!("{insert} DO UPDATE SET v = 1"));
        }
        for transaction in [false, true] {
            if transaction {
                run(&conn, "BEGIN IMMEDIATE").await;
            }
            for sql in &changes {
                let error = refused(&conn, sql).await;
                assert!(
                    error.contains("attempt to write a readonly database"),
                    "{name}: {sql}: {error}"
                );
                assert!(error.contains(because), "{name}: {sql}: {error}");
                assert!(error.contains(advice), "{name}: {error}");
            }
        }
        run(&conn, "COMMIT").await;
        drop(conn);
        assert!(file.is_untouched(), "{name}: {:?}", file.names());
    }
}

/// What the error advises.
#[tokio::test]
async fn its_rows_can_be_copied_into_a_new_database() {
    for name in ["keys.db", "keys-log.db"] {
        for transaction in [false, true] {
            let file = File::copy(name);
            let directory = tempfile::tempdir().expect("a directory");
            let (conn, other) = ordinary(&directory).await;
            let attach = format!("ATTACH '{}' AS old", file.path());
            let error = refused(&conn, &attach).await;
            assert!(
                error.contains("cannot attach a database whose pages have 512 bytes"),
                "{error}"
            );
            assert!(
                error.contains(
                    "`PRAGMA page_size = 512` before the first table of a new main database"
                ),
                "{error}"
            );
            run(&conn, "PRAGMA page_size = 512").await;
            run(&conn, &attach).await;
            if transaction {
                run(&conn, "BEGIN IMMEDIATE").await;
            }
            run(
                &conn,
                "CREATE TABLE pair (b TEXT, a INTEGER, v REAL, PRIMARY KEY (a, b))",
            )
            .await;
            run(&conn, "INSERT INTO pair SELECT * FROM old.pair").await;
            let error = refused(&conn, "DELETE FROM old.pair").await;
            assert!(
                error.contains("attempt to write a readonly database"),
                "{error}"
            );
            if transaction {
                run(&conn, "COMMIT").await;
            }
            let count = if name == "keys.db" { "4" } else { "5" };
            assert_eq!(ask(&other, "SELECT count(*) FROM pair").await, count);
            assert_eq!(ask(&other, "PRAGMA integrity_check").await, "ok");
            run(&conn, "DETACH old").await;
            assert!(file.is_untouched(), "{name}");
        }
    }
}

/// Many programs run such statements whenever they start.
#[tokio::test]
async fn the_schema_setup_of_a_program_passes() {
    let file = File::copy("search.db");
    let conn = file.connect().await;
    for sql in [
        "PRAGMA journal_mode = WAL",
        "PRAGMA foreign_keys = ON",
        "PRAGMA synchronous = NORMAL",
        "PRAGMA encoding = 'UTF-8'",
        "PRAGMA auto_vacuum = INCREMENTAL",
        "PRAGMA mmap_size = 268435456",
        "PRAGMA not_known = 1",
        "CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY)",
        "CREATE VIRTUAL TABLE IF NOT EXISTS docs USING fts5 (title, body)",
        "CREATE VIRTUAL TABLE IF NOT EXISTS main.docs USING fts5 (title, body)",
        "CREATE INDEX IF NOT EXISTS notes_body ON notes (body)",
        "CREATE TRIGGER IF NOT EXISTS notes_in AFTER INSERT ON notes BEGIN SELECT 1; END",
        "DROP TABLE IF EXISTS not_there",
        "BEGIN IMMEDIATE",
        "COMMIT",
    ] {
        run(&conn, sql).await;
    }
    drop(conn);
    assert!(file.is_untouched());
    let file = File::copy("keys.db");
    let conn = file.connect().await;
    run(
        &conn,
        "CREATE TABLE IF NOT EXISTS pair (a, b, PRIMARY KEY (a, b)) WITHOUT ROWID",
    )
    .await;
    run(&conn, "CREATE INDEX IF NOT EXISTS pair_v ON pair (v)").await;
    drop(conn);
    assert!(file.is_untouched());
}

/// Where the engine would leave out what it does not see.
#[tokio::test]
async fn half_an_answer_is_an_error() {
    let file = File::copy("keys.db");
    let conn = file.connect().await;
    let copy = file.at("copy.db");
    for (sql, expected) in [
        (
            "VACUUM",
            "OxiSQL cannot VACUUM a database with the table \"pair\" WITHOUT ROWID; SQLite can",
        ),
        (
            &format!("VACUUM INTO '{copy}'"),
            "OxiSQL cannot VACUUM a database with the table \"pair\" WITHOUT ROWID",
        ),
        (
            "REINDEX",
            "OxiSQL cannot build the indexes of a table WITHOUT ROWID; SQLite can",
        ),
        (
            "REINDEX pair",
            "OxiSQL cannot build the indexes of a table WITHOUT ROWID; SQLite can",
        ),
        (
            "REINDEX pair_v",
            "OxiSQL cannot build the indexes of a table WITHOUT ROWID; SQLite can",
        ),
        (
            "DROP INDEX pair_v",
            "the index \"pair_v\" belongs to a table WITHOUT ROWID",
        ),
        (
            "DROP INDEX IF EXISTS pair_v",
            "the index \"pair_v\" belongs to a table WITHOUT ROWID",
        ),
        ("PRAGMA integrity_check", "`check_file` does it"),
        (
            "PRAGMA index_list(pair)",
            "OxiSQL cannot tell the indexes of a table WITHOUT ROWID: \"pair\"",
        ),
        (
            "SELECT * FROM pragma_index_list('pair')",
            "OxiSQL cannot tell the indexes of a table WITHOUT ROWID",
        ),
        (
            "PRAGMA index_info(pair_v)",
            "OxiSQL cannot tell the indexes of a table WITHOUT ROWID",
        ),
        (
            "SELECT * FROM pair INDEXED BY pair_v",
            "OxiSQL reads a table WITHOUT ROWID without its indexes: INDEXED BY \"pair_v\"",
        ),
        (
            "SELECT * FROM pair INDEXED BY pair_a",
            "INDEXED BY is not supported on WITHOUT ROWID tables: pair_a",
        ),
        (
            "SELECT * FROM item INDEXED BY pair_v",
            "no such index: pair_v",
        ),
    ] {
        let error = refused(&conn, sql).await;
        assert!(error.contains(expected), "{sql}: {error}");
    }
    assert_eq!(
        ask(&conn, "PRAGMA index_list(item)").await,
        "0|sqlite_autoindex_item_1|1|u|0"
    );
    assert_eq!(ask(&conn, "PRAGMA foreign_key_check").await, "");
    drop(conn);
    assert!(file.is_untouched(), "{:?}", file.names());
}

/// What one connection has attached is no matter of the others.
#[tokio::test]
async fn only_the_connection_with_the_attached_file_is_careful() {
    let (keys, search) = (File::copy("keys.db"), File::copy("search.db"));
    let directory = tempfile::tempdir().expect("a directory");
    let (conn, other) = ordinary(&directory).await;
    run(&conn, "PRAGMA page_size = 512").await;
    run(&conn, "CREATE TABLE docs (a)").await;
    run(&conn, "CREATE TABLE t (a, b UNIQUE)").await;
    run(&other, &format!("ATTACH '{}' AS keys", keys.path())).await;
    run(&other, &format!("ATTACH '{}' AS search", search.path())).await;
    for conn in [&conn, &other] {
        for sql in [
            "VACUUM",
            "REINDEX t",
            "ANALYZE t",
            "DROP TABLE docs",
            "CREATE TABLE docs (a)",
        ] {
            run(conn, sql).await;
        }
        assert_eq!(ask(conn, "PRAGMA main.integrity_check").await, "ok");
        assert_eq!(
            ask(conn, "SELECT name FROM pragma_table_info('docs')").await,
            "a"
        );
        assert_eq!(
            ask(conn, "PRAGMA index_list(t)").await,
            "0|sqlite_autoindex_t_1|1|u|0"
        );
    }
    for sql in ["PRAGMA integrity_check", "REINDEX", "PRAGMA table_info"] {
        assert!(rows(&conn, sql).await.is_ok(), "{sql}");
        assert!(rows(&other, sql).await.is_err(), "{sql}");
    }
    for (sql, expected) in [
        ("DROP TABLE search.docs", "no such module: fts5"),
        ("SELECT * FROM search.docs", "no such module: fts5"),
        ("VACUUM keys", "OxiSQL cannot VACUUM"),
        ("PRAGMA keys.integrity_check", "`check_file` does it"),
        ("PRAGMA index_list(pair)", "OxiSQL cannot tell the indexes"),
        ("DROP INDEX pair_v", "belongs to a table WITHOUT ROWID"),
    ] {
        let error = refused(&other, sql).await;
        assert!(error.contains(expected), "{sql}: {error}");
    }
    run(&other, "DROP TABLE docs").await;
    let error = refused(&other, "DROP TABLE docs").await;
    assert!(error.contains("no such module: fts5"), "{error}");
    run(&other, "DETACH search").await;
    let error = refused(&other, "DROP TABLE docs").await;
    assert!(error.contains("no such table: docs"), "{error}");
    drop(other);
    assert!(keys.is_untouched() && search.is_untouched());
}

#[tokio::test]
async fn the_bytes_of_such_a_file_are_read_and_not_written() {
    for (name, sql, answer) in [
        ("search.db", "SELECT id FROM notes WHERE title = 'two'", "2"),
        ("keys.db", "SELECT b FROM pair WHERE v = 2.5", "y"),
        (
            "roads.gpkg",
            "SELECT feature_count FROM gpkg_ogr_contents",
            "8",
        ),
        (
            "compact.db",
            "SELECT id FROM item WHERE name = 'second'",
            "2",
        ),
    ] {
        let file = File::copy(name);
        let bytes = std::fs::read(file.path()).expect("its bytes");
        let conn = Database::open_from_bytes(&bytes)
            .expect("open")
            .connect()
            .expect("a connection");
        assert_eq!(ask(&conn, sql).await, answer, "{name}");
        let error = refused(&conn, "CREATE TABLE mine (a)").await;
        assert!(
            error.contains("attempt to write a readonly database"),
            "{name}: {error}"
        );
        assert!(
            ask(
                &conn,
                "SELECT count(*) FROM sqlite_schema WHERE type = 'table'"
            )
            .await
                != "0",
            "{name}"
        );
    }
}

/// Definitions that the engine alone would read in another way than SQLite.
#[tokio::test]
async fn every_definition_is_read_as_sqlite_reads_it() {
    let questions = [
        (
            "SELECT * FROM \"Two Words\" WHERE \"order\" = 'SIX'",
            "6|six|2",
        ),
        (
            "SELECT id, x FROM \"two words\" ORDER BY x DESC",
            "7|3 6|2 5|1",
        ),
        ("SELECT * FROM \"Two Words\" WHERE id = 5", "5|Five|1"),
        ("SELECT * FROM quoted WHERE k = 1", "1|a"),
        ("SELECT a FROM late WHERE b = 'B2'", "a2"),
        ("SELECT b FROM late WHERE a = 'a1'", "b1"),
        ("SELECT a FROM late WHERE lower(b) = 'b2'", "a2"),
        ("SELECT * FROM counted WHERE twice = 6", "1|3|6|1.5"),
        ("SELECT * FROM strict", "1|x 2|2.5"),
        ("SELECT * FROM names", "NULL Five six"),
        ("SELECT * FROM sqlite_sequence", "counted|2"),
        ("PRAGMA integrity_check", "ok"),
    ];
    for mode in ["delete", "wal"] {
        let file = File::copy("definitions.db");
        let conn = file.connect().await;
        assert_eq!(
            ask(&conn, &format!("PRAGMA journal_mode = {mode}")).await,
            mode
        );
        drop(conn);
        let mode_is_another = !file.is_untouched();
        assert_eq!(mode_is_another, mode == "wal");
        let before = contents(file.directory.path());
        let conn = file.connect().await;
        for (sql, answer) in questions {
            assert_eq!(ask(&conn, sql).await, answer, "{sql}");
        }
        drop(conn);
        assert!(
            contents(file.directory.path()) == before,
            "opened, read and closed"
        );
        let conn = file.connect().await;
        for sql in [
            "INSERT INTO \"Two Words\" VALUES (8, 'eight', 4)",
            "UPDATE \"Two Words\" SET \"order\" = 'SEVEN' WHERE id = 7",
            "INSERT INTO quoted VALUES (2, 'b')",
            "INSERT INTO late VALUES ('b3', 'a3')",
            "INSERT INTO counted (a) VALUES (5)",
            "DELETE FROM late WHERE lower(b) = 'b1'",
            "ALTER TABLE quoted ADD COLUMN w TEXT DEFAULT 'more'",
        ] {
            run(&conn, sql).await;
        }
        assert_eq!(
            ask(&conn, "SELECT a, b FROM strict ORDER BY rowid").await,
            "1|x 2|2.5 1|a1"
        );
        assert_eq!(
            ask(&conn, "SELECT id, twice, half FROM counted ORDER BY id").await,
            "1|6|1.5 3|10|2.5"
        );
        assert_eq!(
            ask(
                &conn,
                "SELECT id FROM \"Two Words\" WHERE \"order\" = 'seven'"
            )
            .await,
            "7"
        );
        for sql in [
            "INSERT INTO \"Two Words\" VALUES (9, 'FIVE', 9)",
            "INSERT INTO quoted VALUES (3, 'x', 'y')",
        ] {
            assert!(
                refused(&conn, sql)
                    .await
                    .contains("UNIQUE constraint failed"),
                "{sql}"
            );
        }
        drop(conn);
        let check = check_file(&file.path()).expect("a check");
        assert!(check.is_sound() && !check.earlier_version, "{check}");
    }
}

/// A file without the mark of the earlier versions is never converted.
#[tokio::test]
async fn nobody_converts_a_file_of_sqlite() {
    for name in ONLY_READ
        .into_iter()
        .chain(["unread.db", "definitions.db", "views.db"])
    {
        let file = File::copy(name);
        let check = check_file(&file.path()).expect("a check");
        assert!(
            check.is_sound() && !check.earlier_version,
            "{name}: {check}"
        );
        assert_eq!(
            upgrade_file(&file.path(), &UpgradeOptions::new()).expect("nothing to do"),
            check,
            "{name}"
        );
        drop(
            file.open(OldFiles::Upgrade)
                .await
                .expect("open")
                .connect()
                .expect("a connection"),
        );
        let into = UpgradeOptions::new().into_file(file.at("new.db"));
        let error = upgrade_file(&file.path(), &into)
            .expect_err("nothing to convert")
            .to_string();
        assert!(
            error.contains("does not carry the mark of OxiSQL 0.1.2 to 0.4.1"),
            "{name}: {error}"
        );
        assert!(file.is_untouched(), "{name}: {:?}", file.names());
    }
}
