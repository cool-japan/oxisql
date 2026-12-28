#![no_main]

//! Fuzz `SqliteConnectionBlocking::open_from_bytes`: reinterprets arbitrary
//! input bytes as a full on-disk SQLite database image (header, pager,
//! B-tree pages, cell/record encoding, overflow chains).
//!
//! No input, however malformed, may ever panic the process: a corrupt image
//! must come back as `Err`, from opening it or from the first look into it.

use libfuzzer_sys::fuzz_target;
use oxisql_sqlite_compat::blocking::SqliteConnectionBlocking;

fuzz_target!(|data: &[u8]| {
    // The answers are deliberately discarded: `Ok` and `Err` are both valid
    // outcomes for arbitrary input. A panic (caught by libFuzzer as a crash)
    // is the only failure mode this target is looking for.
    let Ok(conn) = SqliteConnectionBlocking::open_from_bytes(data) else {
        return;
    };
    if let Ok(tables) = conn.tables() {
        for table in tables.iter().take(4) {
            let name = table.name.replace('"', "\"\"");
            let _ = conn.query(&format!("SELECT * FROM \"{name}\" LIMIT 100"), &[]);
        }
    }
});
