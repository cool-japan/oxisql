#![forbid(unsafe_code)]
#![warn(missing_docs)]
// See `oxisqlite`: the types of the engine are nested deeper than the default limit.
#![recursion_limit = "256"]

//! `oxisql-sqlite-compat` — Pure-Rust SQLite-compatible backend for OxiSQL.
//!
//! Implements [`Connection`] on top of `oxisqlite`, OxiSQL's own asynchronous interface to the engine `turso_core`, so that
//! any OxiSQL consumer can use SQLite files without linking `libsqlite3` or any other C/C++ dependency.
//!
//! # Quick start
//!
//! ```rust,no_run
//! # #[tokio::main]
//! # async fn main() -> Result<(), oxisql_core::OxiSqlError> {
//! use oxisql_sqlite_compat::SqliteConnection;
//! use oxisql_core::Connection;
//!
//! // In-memory database (destroyed when the connection is dropped).
//! let conn = SqliteConnection::open_memory().await?;
//!
//! conn.execute("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)", &[]).await?;
//! conn.execute("INSERT INTO users VALUES ($1, $2)", &[&1i64, &"Alice"]).await?;
//!
//! let rows = conn.query("SELECT id, name FROM users", &[]).await?;
//! assert_eq!(rows.len(), 1);
//! # Ok(())
//! # }
//! ```
//!
//! # File-backed database
//!
//! ```rust,no_run
//! # #[tokio::main]
//! # async fn main() -> Result<(), oxisql_core::OxiSqlError> {
//! use oxisql_sqlite_compat::SqliteConnection;
//!
//! # let path = std::env::temp_dir().join("mydb.sqlite3");
//! let conn = SqliteConnection::open(path.to_str().unwrap()).await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Files of earlier versions
//!
//! Versions 0.1.2 to 0.4.1 had another engine and have written files that SQLite and this version read differently. Such a file
//! is not opened before it is converted: [`upgrade_file`] does that, [`check_file`] says what is wrong, and
//! [`SqliteConnection::open_with`] does both when a program starts. Make a copy before. Once a file is converted, no program
//! with OxiSQL 0.4.1 or older may open it again.
//!
//! # What to know
//!
//! - `execute`, `query` and `prepare` take one statement; `execute_batch` runs all of a text.
//! - Placeholders are `$1`, `$2`, … (the N-th value), `?`, `?1`, and names (`:name`, `@name`, `$name`). One without a value is
//!   an error.
//! - All clones of a [`SqliteConnection`] are one connection with one transaction. What other tasks do waits for its end.
//! - Savepoints work: `savepoint`, `release_savepoint` and `rollback_to_savepoint` of a transaction.
//! - Between processes, a file belongs to the one that writes it until it closes the file.
//!
//! The README describes each of these.
//!
//! [`Connection`]: oxisql_core::Connection

pub mod connection;
pub mod error;
mod turn;
pub mod types;

#[cfg(feature = "blocking")]
pub mod blocking;
#[cfg(feature = "blocking")]
pub use blocking::{SqliteBlockingPrepared, SqliteBlockingTransaction, SqliteConnectionBlocking};

/// The examples of the README, which are compiled as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

pub use connection::SqliteConnection;
pub use error::SqliteCompatError;
pub use limbo::{check_file, upgrade_file, FileCheck, Finding, OldFiles, Remedy, UpgradeOptions};
