//! Values and errors on their way to the engine and back.

use crate::link::BUSY;
use crate::{Error, Value};
use turso_core::{CompletionError, LimboError, Numeric};

pub(crate) fn to_core(value: Value) -> turso_core::Value {
    match value {
        Value::Null => turso_core::Value::Null,
        Value::Integer(number) => turso_core::Value::from_i64(number),
        // SQLite has no such number.
        Value::Real(number) if number.is_nan() => turso_core::Value::Null,
        Value::Real(number) => turso_core::Value::from_f64(number),
        Value::Text(text) => turso_core::Value::build_text(text),
        Value::Blob(bytes) => turso_core::Value::from_blob(bytes),
    }
}

pub(crate) fn from_core(value: &turso_core::Value) -> Value {
    match value {
        turso_core::Value::Null => Value::Null,
        turso_core::Value::Numeric(Numeric::Integer(number)) => Value::Integer(*number),
        turso_core::Value::Numeric(Numeric::Float(number)) => Value::Real(f64::from(*number)),
        turso_core::Value::Text(text) => Value::Text(text.as_str().to_owned()),
        turso_core::Value::Blob(bytes) => Value::Blob(bytes.to_vec()),
    }
}

/// The error as this crate gives it. `said` is what the operating system said about a file last, of which the engine keeps
/// only the kind, or the reason why we have refused something.
pub(crate) fn error(error: LimboError, said: Option<String>) -> Error {
    let text = match error {
        LimboError::SchemaUpdated | LimboError::SchemaConflict => return Error::SchemaChanged,
        LimboError::CompletionError(CompletionError::IOError(kind, _)) => {
            let text = said.unwrap_or_else(|| error.to_string());
            match kind {
                std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => {
                    format!("database or disk is full: {text}")
                }
                // Our own: see `cache.rs`.
                std::io::ErrorKind::OutOfMemory => text,
                _ => format!("disk I/O error: {text}"),
            }
        }
        LimboError::Busy | LimboError::ReadOnly | LimboError::InternalError(_)
            if said.is_some() =>
        {
            said.unwrap_or_default()
        }
        LimboError::Busy => BUSY.to_owned(),
        LimboError::Interrupt => "interrupted".to_owned(),
        LimboError::BusySnapshot => {
            "database is locked: another connection has changed what this transaction has read; \
             roll it back and run it again from its beginning"
                .to_owned()
        }
        LimboError::Constraint(text) => constraint(text),
        // Such a text comes from a program that has given SQLite bytes in another encoding. SQLite takes them as they are.
        LimboError::Corrupt(text) if text.ends_with("invalid UTF-8") => {
            "a text in the database is not UTF-8, and this version reads no others: write it anew with the program that it \
             comes from, or with SQLite"
                .to_owned()
        }
        other => {
            let text = other.to_string();
            if text.starts_with("no such collation sequence: ") {
                // The blank at the end is our own: see `dialect/grammar.rs`.
                return Error::SqlExecutionFailure(text.trim_end().to_owned());
            }
            page_sizes(&text).unwrap_or(text)
        }
    };
    Error::SqlExecutionFailure(text)
}

/// The engine names the columns of a constraint over several as `t.(a, b)`; SQLite, and this crate until now, as `t.a, t.b`.
fn constraint(text: String) -> String {
    let named = text
        .split_once(" constraint failed: ")
        .and_then(|(kind, names)| {
            let (table, columns) = names.strip_suffix(')')?.split_once(".(")?;
            let columns: Vec<String> = columns
                .split(", ")
                .map(|column| format!("{table}.{column}"))
                .collect();
            Some(format!("{kind} constraint failed: {}", columns.join(", ")))
        });
    named.unwrap_or(text)
}

/// The engine wants pages of one size in all the databases of a connection, and SQLite does not.
fn page_sizes(text: &str) -> Option<String> {
    let numbers = text.split_once("page size mismatch: requested ")?.1;
    let (own, other) = numbers.split_once(" bytes, database uses ")?;
    let other = other.strip_suffix(" bytes")?;
    Some(format!(
        "cannot attach a database whose pages have {other} bytes, because those of the main database have {own}. \
         `PRAGMA page_size = {other}` before the first table of a new main database makes them equal"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_columns_of_a_constraint_are_named_as_sqlite_names_them() {
        let name = |text: &str| constraint(text.to_owned());
        assert_eq!(
            name("UNIQUE constraint failed: two.(a, b)"),
            "UNIQUE constraint failed: two.a, two.b"
        );
        assert_eq!(
            name("UNIQUE constraint failed: t.a"),
            "UNIQUE constraint failed: t.a"
        );
        assert_eq!(
            name("CHECK constraint failed: n > (0)"),
            "CHECK constraint failed: n > (0)"
        );
    }

    #[test]
    fn a_number_that_is_none_becomes_null() {
        assert_eq!(from_core(&to_core(Value::Real(f64::NAN))), Value::Null);
        assert_eq!(
            from_core(&to_core(Value::Real(f64::NEG_INFINITY))),
            Value::Real(f64::NEG_INFINITY)
        );
    }
}
