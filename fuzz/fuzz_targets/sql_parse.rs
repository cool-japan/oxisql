#![no_main]

//! Fuzz the reading of SQL text, independent of any on-disk file format: the
//! text is taken apart into its statements, as `execute_batch` does it.
//!
//! The only failure modes being searched for are a panic, and an end of a
//! statement that does not lie within the text.

use libfuzzer_sys::fuzz_target;
use limbo::support::first_statement;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let mut rest = text.as_ref();
    while let Some(end) = first_statement(rest) {
        assert!(end > 0);
        rest = &rest[end..];
    }
});
