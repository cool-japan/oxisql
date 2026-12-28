//! The conversion of an old file when the disk does not do its part, at one place after the other. The files are those of
//! `tests/files`.

use super::support::*;
use crate::io::fault::{set_panic, set_space, set_sync, take_synced};
use crate::{check_file, upgrade_file, Builder, Result, UpgradeOptions};
use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

fn contents(directory: &Path) -> BTreeMap<String, Vec<u8>> {
    let files = std::fs::read_dir(directory).expect("a directory");
    let read = |entry: std::io::Result<std::fs::DirEntry>| {
        let path = entry.expect("a file").path();
        let bytes = std::fs::read(&path).expect("its bytes");
        (path.display().to_string(), bytes)
    };
    files.map(read).collect()
}

/// Everything that is in the database.
fn all_of(path: &str) -> Result<Vec<String>> {
    run(async {
        let conn = Builder::new_local(path).build().await?.connect()?;
        let schema = "SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name";
        let mut all = vec![
            answer(&conn, "PRAGMA integrity_check").await?,
            answer(&conn, schema).await?,
        ];
        let tables = "SELECT group_concat(name, char(10)) FROM sqlite_schema WHERE type = 'table'";
        let crate::Value::Text(names) = one(&conn, tables).await? else {
            panic!("no tables");
        };
        for name in names.lines() {
            let name = name.replace('"', "\"\"");
            all.push(answer(&conn, &format!("SELECT * FROM \"{name}\"")).await?);
        }
        Ok(all)
    })
}

/// Converts a copy of the file while something is wrong with the disk. Afterwards all files are as before, and the answer is
/// `None`; or the conversion is complete.
fn convert(name: &str, into: bool, fault: impl Fn()) -> Option<Vec<String>> {
    let directory = tempfile::tempdir().expect("a directory");
    let at = |name: &str| directory.path().join(name).display().to_string();
    for end in ["", "-wal"] {
        let from = format!(
            "{}/tests/files/data/{name}{end}",
            env!("CARGO_MANIFEST_DIR")
        );
        if Path::new(&from).exists() {
            std::fs::copy(from, at(&format!("old.db{end}"))).expect("a copy");
        }
    }
    let before = contents(directory.path());
    let (options, new) = match into {
        true => (UpgradeOptions::new().into_file(at("new.db")), at("new.db")),
        false => (UpgradeOptions::new(), at("old.db")),
    };
    fault();
    take_synced();
    let done = catch_unwind(AssertUnwindSafe(|| upgrade_file(&at("old.db"), &options)));
    set_space(None);
    set_sync(None);
    set_panic(None);
    let (full, plain) = take_synced();
    assert_eq!(
        plain, 0,
        "the new file is on the disk, and not only in its cache"
    );
    let after = contents(directory.path());
    let Ok(Ok(_)) = done else {
        let changed: Vec<&String> = after
            .iter()
            .filter(|(name, bytes)| before.get(*name) != Some(bytes))
            .map(|(name, _)| name)
            .collect();
        assert!(
            changed.is_empty() && after.len() == before.len(),
            "{changed:?} after {done:?}"
        );
        return None;
    };
    assert!(full > 0);
    assert!(!after.keys().any(|name| name.contains("oxisql-upgrade")));
    if into {
        let unchanged = |(name, bytes)| after.get(name) == Some(bytes);
        assert!(before.iter().all(unchanged) && after.len() == before.len() + 1);
    }
    let check = check_file(&new).expect("a check");
    assert!(check.is_sound() && !check.earlier_version, "{check}");
    Some(all_of(&new).expect("it opens"))
}

/// Tries a fault at one place after the other, and some more behind the first one with which the conversion comes to its end.
fn at_every_place(step: usize, more: usize, fault: impl Fn(usize)) {
    for name in ["0.4.1.db", "grown.db"] {
        for into in [false, true] {
            let whole = convert(name, into, || {}).expect("nothing is wrong");
            assert_eq!(whole[0], "'ok'");
            let (mut place, mut converted, mut refused) = (0, 0, 0);
            while converted <= more {
                match convert(name, into, || fault(place)) {
                    Some(all) => {
                        assert_eq!(all, whole, "{name}, into a new file: {into}, {place}");
                        converted += 1;
                    }
                    None => refused += 1,
                }
                place += step;
            }
            assert!(refused > 0, "{name}, {into}: no fault at all");
        }
    }
}

/// An error, and no byte is another one; or a whole database.
#[test]
fn a_full_disk_while_a_file_is_converted() {
    at_every_place(3_001, 12, |bytes| set_space(Some(bytes)));
}

#[test]
fn a_disk_that_fails_while_a_file_is_converted() {
    at_every_place(1, 3, |calls| set_sync(Some(calls as u32)));
}

#[test]
fn a_panic_while_a_file_is_converted() {
    at_every_place(3, 3, |calls| set_panic(Some(calls as u32)));
}
