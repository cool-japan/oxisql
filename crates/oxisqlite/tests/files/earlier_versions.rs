//! Files of OxiSQL 0.1.5, 0.2.1, 0.3.4 and 0.4.1, whose engine wrote what SQLite and the engine of today read differently.

use super::*;
use limbo::{check_file, upgrade_file, FileCheck, Remedy, UpgradeOptions};

/// Written with the same statements, the last one by a program that was killed.
const TO_BE_CONVERTED: [&str; 5] = ["0.1.5.db", "0.2.1.db", "0.3.4.db", "0.4.1.db", "killed.db"];

fn check(file: &File) -> FileCheck {
    check_file(&file.path()).expect("a check")
}

fn text(result: Result<FileCheck>) -> String {
    result.expect_err("a refusal").to_string()
}

/// The rows as the old version gave them, with the type that their column has. Each index is asked, too.
async fn is_converted(conn: &Connection) {
    for (sql, answer) in [
        ("SELECT * FROM \"My Users\" ORDER BY email", "a@x|Ann|30 b@x|Bob|25"),
        ("SELECT age FROM \"My Users\" WHERE email = 'b@x'", "25"),
        ("SELECT email FROM \"My Users\" WHERE name = 'Ann' AND age = 30", "a@x"),
        ("SELECT * FROM Values_", "5|7|2.0 NULL|x|0.5"),
        ("SELECT typeof(n), typeof(t), typeof(r) FROM Values_ WHERE n = 5 AND t = '7'", "integer|text|real"),
        ("SELECT id, tile_data FROM tiles WHERE zoom_level = 1 AND tile_column = 1 AND tile_row = 2", "7|1/1/2"),
        ("SELECT group_concat(id, ' ') FROM (SELECT id FROM tiles ORDER BY id)", "1 2 3 4 5 6 7 8"),
        ("SELECT * FROM sqlite_sequence", "tiles|8"),
        ("PRAGMA integrity_check", "ok"),
    ] {
        assert_eq!(ask(conn, sql).await, answer, "{sql}");
    }
}

/// Whether a program converts such files without having asked for it is written down in one place.
#[tokio::test]
async fn without_a_word_they_are_refused() {
    assert_eq!(OldFiles::default(), OldFiles::Refuse);
    let file = File::copy("0.4.1.db");
    let error = Builder::new_local(&file.path())
        .build()
        .await
        .expect_err("an error")
        .to_string();
    for part in [
        "was written by OxiSQL 0.1.2 to 0.4.1 and has to be converted",
        "table tiles: it has AUTOINCREMENT, and the table sqlite_sequence is missing",
        "whoever looks for a row through it finds nothing, or a different row",
        "Nothing was changed. Make a copy, then call `upgrade_file`, or open it with `OldFiles::Upgrade`",
    ] {
        assert!(error.contains(part), "{error}");
    }
    assert!(file.is_untouched(), "{:?}", file.names());
}

#[tokio::test]
async fn opening_converts_them() {
    for name in TO_BE_CONVERTED {
        let file = File::copy(name);
        let error = file.open(OldFiles::Refuse).await.expect_err("an error");
        assert!(
            error.to_string().contains("has to be converted"),
            "{name}: {error}"
        );
        assert!(file.is_untouched(), "{name}: {:?}", file.names());
        let database = file
            .open(OldFiles::Upgrade)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        is_converted(&database.connect().expect("a connection")).await;
        drop(database);
        let check = check(&file);
        assert!(check.is_sound(), "{name}: {check}");
        let before = contents(file.directory.path());
        is_converted(&file.connect().await).await;
        assert!(
            contents(file.directory.path()) == before,
            "{name}: opened, read and closed"
        );
    }
}

#[tokio::test]
async fn a_call_converts_them_in_place() {
    for name in TO_BE_CONVERTED {
        let file = File::copy(name);
        let before = check(&file);
        assert!(
            before.earlier_version && !before.is_sound(),
            "{name}: {before}"
        );
        assert_eq!(
            upgrade_file(&file.path(), &UpgradeOptions::new()).expect(name),
            before
        );
        assert_eq!(file.names(), [name], "nothing is left beside it");
        let after = check(&file);
        assert!(
            after.is_sound() && !after.earlier_version,
            "{name}: {after}"
        );
        let conn = file.connect().await;
        is_converted(&conn).await;
        drop(conn);
        let converted = contents(file.directory.path());
        let again = upgrade_file(&file.path(), &UpgradeOptions::new()).expect("nothing to do");
        assert!(again.is_sound());
        assert!(
            contents(file.directory.path()) == converted,
            "{name}: converted twice"
        );
    }
}

/// Earlier versions took `INTEGER(5) PRIMARY KEY` and `INTEGER PRIMARY KEY DESC` for the rowid, and `"INTEGER" PRIMARY KEY` for an
/// ordinary column. SQLite does it the other way round.
#[tokio::test]
async fn a_key_is_the_rowid_where_it_was() {
    let file = File::copy("alias.db");
    upgrade_file(&file.path(), &UpgradeOptions::new()).expect("a conversion");
    let conn = file.connect().await;
    for (sql, answer) in [
        (
            "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name <> 'named' ORDER BY name",
            "CREATE TABLE down (a INTEGER PRIMARY KEY, b TEXT UNIQUE) \
             CREATE TABLE five (a INTEGER PRIMARY KEY, b TEXT) \
             CREATE TABLE quoted (a INT PRIMARY KEY, b TEXT)",
        ),
        ("SELECT rowid, a, b FROM five", "3|3|three 7|7|seven"),
        ("SELECT rowid, a FROM down WHERE b = 'nine'", "9|9"),
        ("SELECT a, b FROM quoted ORDER BY a", "2|two 6|six"),
        ("SELECT b FROM quoted WHERE a = 6", "six"),
        // Earlier versions wrote the names of an index without the quotes that they need.
        (
            "SELECT sql FROM sqlite_schema WHERE type = 'index' AND tbl_name = 'named' ORDER BY name",
            "CREATE INDEX \"named_b\" ON \"named\" (\"x.y\", \"b\" DESC) \
             CREATE UNIQUE INDEX \"named_xy\" ON \"named\" (\"x.y\")",
        ),
        ("PRAGMA integrity_check", "ok"),
    ] {
        assert_eq!(ask(&conn, sql).await, answer, "{sql}");
    }
    let twice = conn.execute("INSERT INTO named VALUES (2, 21)", ()).await;
    assert!(twice.is_err(), "the index is UNIQUE");
}

/// The same with repeated `UNIQUE`s, of which earlier versions made more indexes than SQLite does. The number of the indexes
/// said nothing then, and the keys were NULL after the conversion.
#[tokio::test]
async fn a_key_is_the_rowid_whatever_is_unique_besides() {
    let file = File::copy("rowid-keys.db");
    let found = check(&file).to_string();
    for table in ["eleven", "down", "same"] {
        let wanted = format!("table {table}: the values of the key k are in the rowid");
        assert!(found.contains(&wanted), "{table}: {found}");
    }
    upgrade_file(&file.path(), &UpgradeOptions::new()).expect("a conversion");
    let conn = file.connect().await;
    for (sql, answer) in [
        ("SELECT k, b FROM eleven ORDER BY k", "3|three 7|seven"),
        ("SELECT b FROM eleven WHERE k = 7", "seven"),
        ("SELECT k, b FROM down ORDER BY k", "4|four 9|nine"),
        ("SELECT k FROM down WHERE b = 'nine'", "9"),
        ("SELECT k, b FROM same", "5|five"),
        ("PRAGMA integrity_check", "ok"),
    ] {
        assert_eq!(ask(&conn, sql).await, answer, "{sql}");
    }
}

/// SQLite has added the tables to a file of 0.4.1, and nobody has ever given a key: it is NULL there, and stays so.
#[tokio::test]
async fn a_key_without_a_value_stays_so_in_a_table_of_sqlite() {
    let file = File::copy("keys-of-sqlite.db");
    let found = check(&file).to_string();
    upgrade_file(&file.path(), &UpgradeOptions::new()).expect("a conversion");
    let conn = file.connect().await;
    for table in ["five", "down"] {
        let wanted = format!("table {table}: the key k has no value in any row; SQLite has made the table, so it stays as it is");
        assert!(found.contains(&wanted), "{found}");
        let sql = format!("SELECT rowid, k, b FROM {table} ORDER BY rowid");
        assert_eq!(ask(&conn, &sql).await, "1|NULL|one 2|NULL|two", "{table}");
    }
    assert_eq!(ask(&conn, "PRAGMA integrity_check").await, "ok");
}

/// `ADD COLUMN` wrote a `PRIMARY KEY` behind each column of a key over several, for which SQLite refuses the whole file, and
/// left out `WITHOUT ROWID`.
#[tokio::test]
async fn a_key_over_several_columns_is_one_key_again() {
    let file = File::copy("several-keys.db");
    let found = check(&file).to_string();
    assert!(found.contains("more than one PRIMARY KEY"), "{found}");
    assert!(found.contains("lacks WITHOUT ROWID"), "{found}");
    upgrade_file(&file.path(), &UpgradeOptions::new()).expect("a conversion");
    let conn = file.connect().await;
    for (sql, answer) in [
        (
            "SELECT * FROM members ORDER BY tenant, id",
            "a|1|one|1 a|2|two|1 b|1|three|1 b|2|four|0",
        ),
        ("SELECT name FROM members WHERE tenant = 'b' AND id = 1", "three"),
        (
            "SELECT sql FROM sqlite_schema WHERE name = 'members'",
            "CREATE TABLE members ( tenant TEXT, id INTEGER, name TEXT, active INTEGER DEFAULT 1, PRIMARY KEY (tenant, id))",
        ),
        (
            "SELECT * FROM settings ORDER BY key",
            "font|serif|0 size|12|0",
        ),
        ("PRAGMA integrity_check", "ok"),
    ] {
        assert_eq!(ask(&conn, sql).await, answer, "{sql}");
    }
    conn.execute("INSERT INTO members VALUES ('b', 3, 'five', 1)", ())
        .await
        .expect("another id");
    conn.execute("INSERT INTO members VALUES ('b', 1, 'six', 1)", ())
        .await
        .expect_err("a pair that is there");
}

/// A row that is set aside keeps what `ADD COLUMN .. DEFAULT` gave it. The conversion ended with "a fault of OxiSQL" there.
#[tokio::test]
async fn a_row_set_aside_has_the_default_of_a_later_column() {
    let file = File::copy("later-default.db");
    let options = UpgradeOptions::new().accept_losses().set_duplicates_aside();
    upgrade_file(&file.path(), &options).expect("a conversion");
    let conn = file.connect().await;
    for (sql, answer) in [
        (
            "SELECT a, b, added, typeof(added) FROM pairs ORDER BY a",
            "1|x|7|integer 3|y|7|integer 4|z|8|integer",
        ),
        (
            "SELECT a, b, added, typeof(added) FROM pairs_duplicates",
            "2|x|7|integer",
        ),
        ("PRAGMA integrity_check", "ok"),
    ] {
        assert_eq!(ask(&conn, sql).await, answer, "{sql}");
    }
}

/// A table with a capital in its name went out of the schema, and its trigger and the text of its rows stayed.
#[tokio::test]
async fn what_was_dropped_is_gone_afterwards() {
    let secret = |file: &File| {
        let bytes = std::fs::read(file.path()).expect("its bytes");
        bytes.windows(13).any(|part| part == b"dropped table")
    };
    let file = File::copy("dropped.db");
    assert!(secret(&file));
    let found = check(&file).to_string();
    let trigger = "the trigger secret_in belongs to the table Secret, which was dropped, and its entry in the schema has stayed";
    // `RENAME` left the name in the trigger and in the row of the table.
    let renamed = "the trigger before_in is for the table Before, which was renamed to later, and has done nothing since then; \
                   its definition becomes CREATE TRIGGER before_in AFTER INSERT ON \"later\" BEGIN";
    for wanted in [trigger, renamed, "later is entered under the name Before"] {
        assert!(found.contains(wanted), "{found}");
    }
    assert!(!found.contains("same"), "NULL breaks no UNIQUE: {found}");
    upgrade_file(&file.path(), &UpgradeOptions::new()).expect("a conversion");
    let conn = file.connect().await;
    for (sql, answer) in [
        (
            "SELECT name FROM sqlite_schema",
            "kept sqlite_autoindex_kept_1 Names later before_in",
        ),
        ("SELECT b FROM Names", "NULL NULL x y eight"),
        ("SELECT a FROM kept WHERE b = 'y'", "2"),
        ("PRAGMA integrity_check", "ok"),
        ("PRAGMA freelist_count", "0"),
        ("INSERT INTO Later VALUES (8) RETURNING a", "8"),
        ("SELECT a FROM kept WHERE b = 'eight' ORDER BY a", "7 8"),
    ] {
        assert_eq!(ask(&conn, sql).await, answer, "{sql}");
    }
    conn.execute("CREATE TABLE Secret (a)", ())
        .await
        .expect("the name is free");
    drop(conn);
    assert!(!secret(&file));
}

/// An `UPDATE` of long rows left them in another order, so that SQLite did not find them by their number.
#[tokio::test]
async fn rows_out_of_order_are_put_right_and_a_row_twice_is_not() {
    let whole = File::copy("alias.db");
    let bytes = std::fs::read(whole.path()).expect("its bytes");
    let text = bytes.windows(5).position(|five| five == b"seven");
    // Behind the eight bytes of its head a page says where its rows stand: 3 and then 7.
    let at = text.expect("a row of the table five") / 4096 * 4096 + 8;
    let (three, seven) = ([bytes[at], bytes[at + 1]], [bytes[at + 2], bytes[at + 3]]);

    let file = File::copy_with("alias.db", at, &[seven, three].concat());
    let found = check(&file).to_string();
    let wanted = "table five: its rows are not in order, so they are not always found; all of them are there";
    assert!(found.contains(wanted), "{found}");
    upgrade_file(&file.path(), &UpgradeOptions::new()).expect("a conversion");
    let conn = file.connect().await;
    assert_eq!(ask(&conn, "SELECT a, b FROM five").await, "3|three 7|seven");
    assert_eq!(ask(&conn, "SELECT b FROM five WHERE a = 3").await, "three");
    drop(conn);

    let file = File::copy_with("alias.db", at, &[seven, seven].concat());
    let found = check(&file).to_string();
    let wanted = "table five: 1 rowids are there twice, for example 7";
    assert!(found.contains(wanted), "{found}");
    text_of_refusal(&file, wanted);
    assert!(file.is_untouched());
}

fn text_of_refusal(file: &File, wanted: &str) {
    let refusal = text(upgrade_file(&file.path(), &UpgradeOptions::new()));
    assert!(refusal.contains(wanted), "{refusal}");
}

#[tokio::test]
async fn a_call_converts_them_into_a_new_file() {
    for name in TO_BE_CONVERTED {
        let file = File::copy(name);
        let into = UpgradeOptions::new().into_file(file.at("new.db"));
        upgrade_file(&file.path(), &into).expect(name);
        let mut names: Vec<String> = file
            .before
            .keys()
            .cloned()
            .chain(["new.db".to_owned()])
            .collect();
        names.sort();
        assert_eq!(file.names(), names);
        let check = check_file(&file.at("new.db")).expect("a check");
        assert!(
            check.is_sound() && !check.earlier_version,
            "{name}: {check}"
        );
        let database = Builder::new_local(&file.at("new.db"))
            .build()
            .await
            .expect("open");
        is_converted(&database.connect().expect("a connection")).await;
        drop(database);
        assert!(
            text(upgrade_file(&file.path(), &into)).contains("cannot create"),
            "{name}: it is there"
        );
        std::fs::remove_file(file.at("new.db")).expect("removed");
        assert!(file.is_untouched(), "{name}: {:?}", file.names());
    }
}

/// They work like any other file afterwards.
#[tokio::test]
async fn a_converted_file_can_be_written() {
    for name in TO_BE_CONVERTED {
        let file = File::copy(name);
        let database = file.open(OldFiles::Upgrade).await.expect("open");
        let conn = database.connect().expect("a connection");
        for sql in [
            "INSERT INTO tiles (zoom_level, tile_column, tile_row, tile_data) VALUES (2, 0, 0, 'new')",
            "DELETE FROM tiles WHERE tile_column = 0",
            "UPDATE \"My Users\" SET name = 'Zoe' WHERE email = 'a@x'",
            "INSERT INTO \"My Users\" SELECT value, 'user ' || value, value FROM generate_series(1, 500)",
            "ALTER TABLE \"My Users\" ADD COLUMN \"since when\" TEXT DEFAULT 'today'",
            "UPDATE Values_ SET n = n + 1",
            "DROP INDEX values_n",
            "CREATE TABLE \"One more\" (a UNIQUE)",
        ] {
            run(&conn, sql).await;
        }
        let insert = "INSERT INTO tiles (zoom_level, tile_column, tile_row, tile_data) VALUES (1, 1, 2, 'again')";
        assert!(
            refused(&conn, insert)
                .await
                .contains("UNIQUE constraint failed"),
            "{name}"
        );
        assert_eq!(
            ask(&conn, "SELECT id FROM tiles WHERE zoom_level = 1").await,
            "5 6 7 8",
            "{name}"
        );
        run(&conn, "INSERT INTO tiles (zoom_level, tile_column, tile_row, tile_data) VALUES (3, 0, 0, 'last')").await;
        assert_eq!(
            ask(&conn, "SELECT max(id) FROM tiles").await,
            "10",
            "{name}"
        );
        assert_eq!(
            ask(
                &conn,
                "SELECT age FROM \"My Users\" WHERE name = 'user 77' AND age = 77"
            )
            .await,
            "77",
            "{name}"
        );
        drop((conn, database));
        let check = check(&file);
        assert!(
            check.is_sound() && !check.earlier_version,
            "{name}: {check}"
        );
    }
}

/// Most of the files of those versions are right. They can be used as they are, and opening them writes nothing.
#[tokio::test]
async fn a_sound_one_stays_as_it_is() {
    for what in [OldFiles::Refuse, OldFiles::Upgrade] {
        let file = File::copy("bag.db3");
        let found = check(&file);
        assert!(found.earlier_version && found.is_sound(), "{found}");
        let database = file.open(what).await.expect("open");
        let conn = database.connect().expect("a connection");
        assert_eq!(
            ask(&conn, "SELECT id FROM messages WHERE timestamp = 3000").await,
            "3"
        );
        assert_eq!(ask(&conn, "SELECT ros_distro FROM schema").await, "jazzy");
        drop((conn, database));
        assert!(
            file.is_the_same_without_log(),
            "{what:?}: {:?}",
            file.names()
        );
        let database = file.open(what).await.expect("open");
        let conn = database.connect().expect("a connection");
        run(
            &conn,
            "INSERT INTO messages (topic_id, timestamp, data) VALUES (1, 9000, 'm9')",
        )
        .await;
        drop((conn, database));
        let after = check(&file);
        assert!(
            after.is_sound() && !after.earlier_version,
            "the first change takes the mark away: {after}"
        );
    }
}

/// `'007'` in a column that is declared `STRING`: SQLite makes 7 of it.
#[tokio::test]
async fn nothing_gets_lost_without_a_word() {
    let file = File::copy("texts.db");
    let remedies: Vec<Remedy> = check(&file)
        .findings
        .iter()
        .map(|finding| finding.remedy)
        .collect();
    assert!(remedies.contains(&Remedy::AcceptLosses), "{remedies:?}");
    let error = file
        .open(OldFiles::Upgrade)
        .await
        .expect_err("an error")
        .to_string();
    for part in [
        "'007' would become 7 (rowid 1)",
        "'2.50' would become 2.5 (rowid 1)",
        "`declare_text`, which keeps the values",
    ] {
        assert!(error.contains(part), "{error}");
        assert!(
            text(upgrade_file(&file.path(), &UpgradeOptions::new())).contains(part),
            "{part}"
        );
    }
    let one = UpgradeOptions::new().declare_text("codes", "code");
    assert!(!text(upgrade_file(&file.path(), &one)).contains("'007'"));
    let unknown = UpgradeOptions::new().declare_text("codes", "cod");
    assert!(text(upgrade_file(&file.path(), &unknown))
        .contains("there is no column cod in a table codes"));
    assert!(file.is_untouched());

    upgrade_file(&file.path(), &one.declare_text("Codes", "Price")).expect("nothing gets lost");
    let conn = file.connect().await;
    assert_eq!(ask(&conn, "SELECT * FROM codes").await, "1|007|2.50 2|A7|3");
    let types = "SELECT type FROM pragma_table_info('codes')";
    assert_eq!(ask(&conn, types).await, "INTEGER TEXT TEXT");

    let file = File::copy("texts.db");
    upgrade_file(&file.path(), &UpgradeOptions::new().accept_losses())
        .expect("the losses are accepted");
    let conn = file.connect().await;
    assert_eq!(ask(&conn, "SELECT * FROM codes").await, "1|7|2.5 2|A7|3");
    assert_eq!(
        ask(&conn, "SELECT id FROM codes WHERE price = 2.5").await,
        "1"
    );
}

/// 7 and `'7'` were two values in a `TEXT` column.
#[tokio::test]
async fn rows_that_break_a_unique_are_named() {
    let file = File::copy("doubles.db");
    for error in [
        file.open(OldFiles::Upgrade)
            .await
            .expect_err("an error")
            .to_string(),
        text(upgrade_file(&file.path(), &UpgradeOptions::new())),
    ] {
        assert!(
            error.contains("table names: 1 values of UNIQUE (code) are there more than once"),
            "{error}"
        );
        assert!(error.contains("rowids 1, 3"), "{error}");
        assert!(error.contains("`set_duplicates_aside`"), "{error}");
    }
    assert!(file.is_untouched());
    upgrade_file(&file.path(), &UpgradeOptions::new().set_duplicates_aside())
        .expect("a table for them");
    let conn = file.connect().await;
    assert_eq!(
        ask(&conn, "SELECT * FROM names ORDER BY id").await,
        "1|7 2|b"
    );
    assert_eq!(
        ask(&conn, "SELECT id, code FROM names_duplicates").await,
        "3|7"
    );
    drop(conn);
    assert!(check(&file).is_sound());
}

/// A statement of 0.4.1 has ended with an error, and has nevertheless left a definition that nobody can read.
#[tokio::test]
async fn what_nobody_understands_is_refused_by_name() {
    let file = File::copy("unreadable.db");
    assert_eq!(check(&file).findings[0].remedy, Remedy::Rescue);
    for what in [OldFiles::Refuse, OldFiles::Upgrade] {
        let error = file.open(what).await.expect_err("an error").to_string();
        assert!(
            error.contains("table t: its definition cannot be read: CREATE TABLE t ("),
            "{error}"
        );
    }
    let into = UpgradeOptions::new()
        .into_file(file.at("new.db"))
        .accept_losses();
    assert!(
        text(upgrade_file(&file.path(), &into)).contains("table t: its definition cannot be read")
    );
    assert!(file.is_untouched(), "{:?}", file.names());
}

/// This version writes no table `WITHOUT ROWID`: a file with one can be read, and the conversion makes an ordinary table of it.
#[tokio::test]
async fn a_table_without_rowid_becomes_an_ordinary_one() {
    let file = File::copy("without.db");
    let conn = file.connect().await;
    assert_eq!(
        ask(&conn, "SELECT * FROM pair ORDER BY a, b").await,
        "1|a|7.0 1|x|2.5"
    );
    assert!(refused(&conn, "DELETE FROM pair")
        .await
        .contains("`upgrade_file` gives every table a rowid"));
    drop(conn);
    assert!(file.is_untouched());
    let database = file.open(OldFiles::Upgrade).await.expect("open");
    let conn = database.connect().expect("a connection");
    run(&conn, "UPDATE pair SET v = v + 1 WHERE b = 'a'").await;
    assert_eq!(
        ask(&conn, "SELECT * FROM pair ORDER BY a, b").await,
        "1|a|8.0 1|x|2.5"
    );
    assert!(refused(&conn, "INSERT INTO pair VALUES (1, 'x', 0)")
        .await
        .contains("UNIQUE constraint failed"));
    assert!(refused(&conn, "INSERT INTO pair VALUES (1, NULL, 0)")
        .await
        .contains("NOT NULL constraint failed"));
    let sql = ask(&conn, "SELECT sql FROM sqlite_schema WHERE type = 'table'").await;
    assert!(!sql.to_ascii_lowercase().contains("rowid"), "{sql}");
}

/// The same for `auto_vacuum`, for which earlier versions left a wrong map in the file.
#[tokio::test]
async fn auto_vacuum_is_switched_off() {
    let file = File::copy("grown.db");
    let findings = check(&file).to_string();
    for part in [
        "6 pages are entered wrongly in the map for auto_vacuum",
        "OxiSQL only reads a file with auto_vacuum; `upgrade_file` makes a database without it",
    ] {
        assert!(findings.contains(part), "{findings}");
    }
    let error = file
        .open(OldFiles::Refuse)
        .await
        .expect_err("an error")
        .to_string();
    assert!(error.contains("has to be converted"), "{error}");
    assert!(file.is_untouched());
    // One with a right map, in which those versions have written nothing but their mark.
    let sound = File::copy_with("compact.db", 48, &(-2000_i32).to_be_bytes());
    assert!(check(&sound).is_sound() && check(&sound).earlier_version);
    let conn = sound.connect().await;
    assert_eq!(
        ask(&conn, "SELECT count(*), sum(id) FROM item").await,
        "14|165"
    );
    let error = refused(&conn, "DELETE FROM item").await;
    assert!(
        error.contains(
            "because of auto_vacuum. What to do: `upgrade_file` makes a database without it"
        ),
        "{error}"
    );
    drop(conn);
    assert!(sound.is_untouched());
    for (file, rows) in [(file, "29|720"), (sound, "14|165")] {
        let conn = file
            .open(OldFiles::Upgrade)
            .await
            .expect("open")
            .connect()
            .expect("a connection");
        assert_eq!(ask(&conn, "SELECT count(*), sum(id) FROM item").await, rows);
        run(&conn, "DELETE FROM item WHERE name = 'third'").await;
        assert_eq!(ask(&conn, "PRAGMA auto_vacuum").await, "0");
        assert_eq!(ask(&conn, "PRAGMA integrity_check").await, "ok");
        drop(conn);
        assert!(check(&file).findings.is_empty(), "{}", check(&file));
    }
}

/// What holds for the database that is opened holds for those that it attaches.
#[tokio::test]
async fn an_attached_file_is_refused_or_converted_too() {
    for what in [OldFiles::Refuse, OldFiles::Upgrade] {
        let file = File::copy("0.4.1.db");
        let main = file.at("main.db");
        let database = Builder::new_local(&main)
            .old_files(what)
            .build()
            .await
            .expect("open");
        let conn = database.connect().expect("a connection");
        let attach = format!("ATTACH '{}' AS old", file.path());
        if what == OldFiles::Upgrade {
            run(&conn, &attach).await;
            let sql = "SELECT id FROM old.tiles WHERE zoom_level = 1 AND tile_column = 1 AND tile_row = 2";
            assert_eq!(ask(&conn, sql).await, "7");
        } else {
            assert!(refused(&conn, &attach)
                .await
                .contains("has to be converted"));
            assert_eq!(
                ask(&conn, "SELECT count(*) FROM pragma_database_list").await,
                "1"
            );
        }
        drop((conn, database));
        assert_eq!(check(&file).is_sound(), what == OldFiles::Upgrade);
    }
}

/// Nobody can convert the bytes of a file in place, and nothing else can go wrong: they are converted in memory.
#[tokio::test]
async fn the_bytes_of_an_old_file_are_converted_in_memory() {
    for name in ["0.2.1.db", "0.3.4.db", "0.4.1.db"] {
        let bytes = std::fs::read(File::copy(name).path()).expect("its bytes");
        let database =
            Database::open_from_bytes(&bytes).unwrap_or_else(|error| panic!("{name}: {error}"));
        let conn = database.connect().expect("a connection");
        is_converted(&conn).await;
        run(&conn, "INSERT INTO Values_ VALUES (1, 2, 3)").await;
        assert_eq!(
            ask(&conn, "SELECT t, r FROM Values_ WHERE n = 1").await,
            "2|3.0"
        );
    }
    for (name, expected) in [
        ("texts.db", "'007' would become 7"),
        ("doubles.db", "are there more than once"),
        ("unreadable.db", "its definition cannot be read"),
    ] {
        let file = File::copy(name);
        if name == "unreadable.db" {
            // The bytes have to be all of it, without a log beside them.
            continue;
        }
        let bytes = std::fs::read(file.path()).expect("its bytes");
        let error = Database::open_from_bytes(&bytes)
            .expect_err("an error")
            .to_string();
        assert!(error.contains(expected), "{name}: {error}");
        assert!(
            error.contains("Write it into a file and call `upgrade_file`"),
            "{name}: {error}"
        );
    }
}

/// What an attempt has left that was interrupted goes away; what somebody else has put there does not.
#[tokio::test]
async fn the_working_file_of_an_interrupted_attempt() {
    let file = File::copy("0.4.1.db");
    let working = format!("{}-oxisql-upgrade", file.path());
    std::fs::write(&working, b"SQLite format 3\0 and no more").expect("written");
    std::fs::write(format!("{working}-wal"), [0x37, 0x7f, 0x06, 0x82, 1, 2, 3]).expect("written");
    upgrade_file(&file.path(), &UpgradeOptions::new()).expect("the leftovers are ours");
    assert_eq!(file.names(), ["0.4.1.db"]);
    is_converted(&file.connect().await).await;

    let file = File::copy("0.4.1.db");
    let working = format!("{}-oxisql-upgrade", file.path());
    std::fs::write(&working, b"somebody's text").expect("written");
    let error = text(upgrade_file(&file.path(), &UpgradeOptions::new()));
    assert!(
        error.contains("is in the way, and OxiSQL has not made it"),
        "{error}"
    );
    assert_eq!(
        std::fs::read(&working).expect("still there"),
        b"somebody's text"
    );
    std::fs::remove_file(&working).expect("removed");
    assert!(file.is_untouched());
}

/// The same for a new file: its name is taken with an empty one from the beginning.
#[tokio::test]
async fn a_new_file_that_an_interrupted_attempt_has_left_empty() {
    let file = File::copy("0.4.1.db");
    let (new, before) = (file.at("new.db"), file.names());
    let into = UpgradeOptions::new().into_file(new.clone());
    std::fs::write(&new, b"").expect("written");
    std::fs::write(format!("{new}-oxisql-upgrade"), b"").expect("written");
    std::fs::write(format!("{new}-oxisql-upgrade-wal"), b"").expect("written");
    // While somebody has it open, here or elsewhere, it is theirs.
    let database = Builder::new_local(&new).build().await.expect("open");
    let error = text(upgrade_file(&file.path(), &into));
    assert!(
        error.contains("cannot create") && error.contains("open"),
        "{error}"
    );
    assert_eq!(std::fs::read(&new).expect("still there"), b"");
    drop(database);
    upgrade_file(&file.path(), &into).expect("the leftovers are ours");
    let database = Builder::new_local(&new).build().await.expect("open");
    is_converted(&database.connect().expect("a connection")).await;
    drop(database);
    std::fs::remove_file(&new).expect("removed");
    assert_eq!(file.names(), before);

    // What is not empty belongs to somebody, and so does a log.
    std::fs::write(&new, b"somebody's text").expect("written");
    let error = text(upgrade_file(&file.path(), &into));
    assert!(error.contains("cannot create"), "{error}");
    assert_eq!(std::fs::read(&new).expect("there"), b"somebody's text");
    std::fs::remove_file(&new).expect("removed");
    std::fs::write(format!("{new}-wal"), b"somebody's text").expect("written");
    let error = text(upgrade_file(&file.path(), &into));
    assert!(error.contains("is in the way"), "{error}");
    std::fs::remove_file(format!("{new}-wal")).expect("removed");
    assert!(file.is_untouched(), "{:?}", file.names());
}

/// Two files into one: the second one is told so, and the first result stays.
#[test]
fn two_conversions_into_one_new_file() {
    let (first, second) = (File::copy("0.4.1.db"), File::copy("0.3.4.db"));
    for round in 0..10 {
        let new = first.at(&format!("new{round}.db"));
        let into = UpgradeOptions::new().into_file(new.clone());
        let mut results: Vec<_> = std::thread::scope(|threads| {
            let convert = |file: &File| {
                let (path, into) = (file.path(), into.clone());
                threads.spawn(move || upgrade_file(&path, &into))
            };
            let all = [convert(&first), convert(&second), convert(&first)];
            all.into_iter()
                .map(|thread| thread.join().expect("no panic"))
                .collect()
        });
        results.retain(Result::is_err);
        assert_eq!(results.len(), 2, "{results:?}");
        for error in results {
            assert!(text(error).contains("cannot create"));
        }
        assert!(check_file(&new).expect("a check").is_sound());
        std::fs::remove_file(&new).expect("removed");
    }
    assert!(first.is_untouched() && second.is_untouched());
}

/// Whoever may not write the file or its directory cannot convert it, and does not change it.
#[cfg(unix)]
#[tokio::test]
async fn without_permission_nothing_happens() {
    use std::os::unix::fs::PermissionsExt;
    let set = |path: &str, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("a mode");
    };
    let file = File::copy("0.4.1.db");
    set(&file.path(), 0o444);
    // Nothing is forbidden to `root`.
    if std::fs::File::options()
        .write(true)
        .open(file.path())
        .is_ok()
    {
        return;
    }
    let error = text(upgrade_file(&file.path(), &UpgradeOptions::new()));
    assert!(error.contains("no permission to write"), "{error}");
    assert!(file.open(OldFiles::Upgrade).await.is_err());
    set(&file.path(), 0o644);
    set(&file.at(""), 0o555);
    let error = text(upgrade_file(&file.path(), &UpgradeOptions::new()));
    assert!(error.contains("cannot create"), "{error}");
    assert!(file.open(OldFiles::Upgrade).await.is_err());
    set(&file.at(""), 0o755);
    assert!(file.is_untouched(), "{:?}", file.names());
    upgrade_file(&file.path(), &UpgradeOptions::new()).expect("now it may");
    let mode = std::fs::metadata(file.path())
        .expect("a file")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o644);
}

/// Nobody may use the file meanwhile: not in this program either.
#[tokio::test]
async fn a_file_that_is_open_is_not_converted() {
    let file = File::copy("bag.db3");
    let conn = file.connect().await;
    let error = text(upgrade_file(&file.path(), &UpgradeOptions::new()));
    assert!(error.contains("open"), "{error}");
    let error = check_file(&file.path())
        .expect_err("it is open")
        .to_string();
    assert!(error.contains("open"), "{error}");
    assert_eq!(ask(&conn, "SELECT count(*) FROM messages").await, "8");
    drop(conn);
    assert!(file.is_the_same_without_log());
}

/// Whatever is in the bytes: an answer or an error, and no panic. The same numbers come in every run.
#[tokio::test]
async fn damaged_files_end_with_an_error() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state % below as u64).expect("a small number")
    };
    let names = [
        "0.4.1.db",
        "killed.db",
        "texts.db",
        "definitions.db",
        "keys-log.db",
        "search.db",
        "roads.gpkg",
    ];
    for (round, name) in names.into_iter().cycle().take(210).enumerate() {
        let file = File::copy(name);
        for path in [file.path(), format!("{}-wal", file.path())] {
            let Ok(mut bytes) = std::fs::read(&path) else {
                continue;
            };
            for _ in 0..=random(12) {
                let at = if round % 3 == 0 {
                    random(100.min(bytes.len()))
                } else {
                    random(bytes.len())
                };
                bytes[at] = u8::try_from(random(256)).expect("a byte");
            }
            if round % 10 == 9 {
                bytes.truncate(random(bytes.len()));
            }
            std::fs::write(&path, bytes).expect("written");
        }
        let _ = check_file(&file.path());
        let into = UpgradeOptions::new()
            .into_file(file.at("new.db"))
            .accept_losses()
            .set_duplicates_aside();
        if upgrade_file(&file.path(), &into).is_ok() {
            let check = check_file(&file.at("new.db")).expect("a check");
            assert!(
                check.is_sound() && !check.earlier_version,
                "{round} {name}: {check}"
            );
        }
        for what in [OldFiles::Refuse, OldFiles::Upgrade] {
            if let Ok(database) = file.open(what).await {
                if let Ok(conn) = database.connect() {
                    let _ = ask(&conn, "SELECT count(*) FROM sqlite_schema").await;
                    let _ = ask(&conn, "PRAGMA integrity_check").await;
                }
            }
        }
    }
}
