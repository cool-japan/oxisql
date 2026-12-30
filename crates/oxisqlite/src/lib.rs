//! A SQLite-compatible database engine in pure Rust, with an asynchronous interface: the entry point for the
//! `oxisql-sqlite-compat` backend.
//!
//! The engine itself is [`turso_core`](https://crates.io/crates/turso_core). This crate puts [`Builder`], [`Connection`],
//! [`Statement`] and [`Value`] on top of it, and takes care of what the engine leaves to its caller:
//!
//! * a file that SQLite programs and other processes use as well is locked so that nobody changes it under anybody's feet;
//! * what a statement changes is kept apart from the open results of the same connection;
//! * a fault inside the engine becomes an [`Error`], not a panic;
//! * no runtime is needed: the futures work in every one, and outside of all of them.
//!
//! A statement that waits for nothing runs to its next row, or to its end, on the thread that polls it.
//!
//! ```rust
//! # async fn run() -> limbo::Result<()> {
//! let database = limbo::Builder::new_local(":memory:").build().await?;
//! let connection = database.connect()?;
//! connection.execute("CREATE TABLE t(id INTEGER PRIMARY KEY, name TEXT)", ()).await?;
//! connection.execute("INSERT INTO t(name) VALUES (?1)", ["Ada"]).await?;
//! let mut rows = connection.query("SELECT name FROM t", ()).await?;
//! while let Some(row) = rows.next().await? {
//!     println!("{:?}", row.get_value(0)?);
//! }
//! # Ok(())
//! # }
//! ```

// The types of the engine are nested deeper than the default limit when the compiler looks whether they may go to another
// thread. A later compiler will refuse that instead of going on.
#![recursion_limit = "256"]

mod cache;
mod convert;
mod dialect;
mod engine;
mod estimates;
mod file;
mod io;
mod link;
mod lock;
pub mod params;
mod sql;
#[cfg(test)]
mod tests;
mod timer;
pub mod value;

/// For the crates of this project that are built on this one.
#[doc(hidden)]
pub mod support {
    pub use crate::sql::first_statement;
    pub use crate::timer::{block_on, now, sleep, Sleep};
}

pub use file::upgrade::{upgrade_file, OldFiles, UpgradeOptions};
pub use file::{check_file, FileCheck, Finding, Remedy};
pub use value::Value;

pub use params::params_from_iter;

use crate::engine::Use;
use crate::link::{Bindings, Cursor, Link, Prepared};
use crate::params::*;
use std::fmt::Debug;
use std::num::NonZero;
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("SQL conversion failure: `{0}`")]
    ToSqlConversionFailure(BoxError),
    #[error("Mutex lock error: {0}")]
    MutexError(String),
    #[error("SQL execution failure: `{0}`")]
    SqlExecutionFailure(String),
    /// The database schema changed after this statement was compiled (SQLITE_SCHEMA).
    /// Re-prepare the statement and retry.
    #[error("database schema has changed")]
    SchemaChanged,
}

impl Error {
    /// Returns `true` if this error signals that the database schema changed after
    /// the statement was compiled.  Callers should re-prepare the statement
    /// against the refreshed schema and retry.
    pub fn is_schema_changed(&self) -> bool {
        matches!(self, Error::SchemaChanged)
    }
}

pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub type Result<T> = std::result::Result<T, Error>;

/// Opens a database: a file, or `:memory:`.
pub struct Builder {
    path: String,
    busy_timeout: std::time::Duration,
    old_files: OldFiles,
}

impl Builder {
    pub fn new_local(path: &str) -> Self {
        Self {
            path: path.to_string(),
            busy_timeout: std::time::Duration::ZERO,
            old_files: OldFiles::default(),
        }
    }

    /// What happens to a file of OxiSQL 0.1.2 to 0.4.1 that SQLite and this version would read wrong: whether it is refused
    /// or converted. It holds for the files that a connection of this database attaches, too.
    ///
    /// All of such a file is read before it is opened, as long as it carries the mark of those versions.
    pub fn old_files(mut self, what: OldFiles) -> Self {
        self.old_files = what;
        self
    }

    /// For how long to wait while another program has the file for itself. As a rule not at all.
    #[doc(hidden)]
    pub fn busy_timeout(mut self, time: std::time::Duration) -> Self {
        self.busy_timeout = time;
        self
    }

    /// Opens the database. A missing file is created, and stays empty until something is written.
    ///
    /// # Errors
    ///
    /// When the file is not a database, when it cannot be read, or when another program is writing it. Without permission
    /// to write, the file is opened all the same and refuses changes.
    pub async fn build(self) -> Result<Database> {
        let engine = match self.path.as_str() {
            ":memory:" => engine::open_in_memory(None)?,
            path => engine::open_when_free(path, self.old_files, self.busy_timeout)
                .await
                .map_err(|refusal| Error::SqlExecutionFailure(refusal.into_text()))?,
        };
        Ok(Database {
            engine,
            old_files: self.old_files,
        })
    }
}

/// An opened database. Copies of it are the same database, and so is a second one opened from the same file.
#[derive(Clone)]
pub struct Database {
    engine: Use,
    old_files: OldFiles,
}

impl Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Database").finish()
    }
}

impl Database {
    /// A new connection. Each has a transaction of its own; one at a time can write.
    pub fn connect(&self) -> Result<Connection> {
        Ok(Connection {
            link: Link::new(self.engine.clone(), self.old_files)?,
        })
    }

    /// Open an in-memory database preloaded from an existing SQLite database
    /// image `bytes` (e.g. the output of `include_bytes!`, `VACUUM INTO`, or
    /// `sqlite3_serialize()`).
    ///
    /// Mirrors rusqlite's `Connection::deserialize` / SQLite's
    /// `sqlite3_deserialize()`. Unlike [`Builder::build`], this is synchronous
    /// because no real I/O occurs — the bytes are copied into an in-memory
    /// page store. The returned [`Database`] can be [`connect`]ed multiple
    /// times, and all connections share the same preloaded image.
    ///
    /// [`connect`]: Database::connect
    ///
    /// The image of a file that OxiSQL 0.1.2 to 0.4.1 has written is converted if SQLite and this version would read it
    /// wrong, see [`upgrade_file`]; the bytes stay as they are.
    ///
    /// # Errors
    ///
    /// Returns [`Error::SqlExecutionFailure`] if `bytes` is not a valid SQLite
    /// database image (too short, wrong magic, or an invalid page size in the
    /// header). Never panics on malformed input.
    pub fn open_from_bytes(bytes: &[u8]) -> Result<Database> {
        let engine = engine::open_in_memory(Some(bytes))?;
        Ok(Database {
            engine,
            old_files: OldFiles::default(),
        })
    }
}

// A panic of the engine is caught behind these types, and whoever comes next finds a state that can be used, or an error (see
// `engine.rs`). So a program may hold them across a panic of its own as well.
macro_rules! unwind_safe {
    ($($type:ty),*) => {
        $(impl std::panic::UnwindSafe for $type {}
        impl std::panic::RefUnwindSafe for $type {})*
    };
}
unwind_safe!(Database, Connection, Statement, Rows);

/// A connection to a [`Database`]. Copies of it are the same connection and share its transaction.
///
/// Several tasks can use one connection: their statements run one after the other. An open result ([`Rows`]) keeps all its
/// rows when another statement changes the table: what is left of it is read into memory before.
#[derive(Clone)]
pub struct Connection {
    link: Arc<Link>,
}

impl Connection {
    /// Runs a statement and gives its rows.
    pub async fn query(&self, sql: &str, params: impl IntoParams) -> Result<Rows> {
        let mut stmt = self.prepare(sql).await?;
        stmt.query(params).await
    }

    /// Runs a statement without looking at its rows; see [`Statement::execute`] for the number.
    pub async fn execute(&self, sql: &str, params: impl IntoParams) -> Result<u64> {
        let mut stmt = self.prepare(sql).await?;
        stmt.execute(params).await
    }

    /// Compiles a statement. A `PRAGMA` that sets something does so already here, as in SQLite.
    ///
    /// # Errors
    ///
    /// When the text is not valid, and when it holds more than one statement.
    pub async fn prepare(&self, sql: &str) -> Result<Statement> {
        let inner = self.link.prepare(sql).await?;
        Ok(Statement { inner })
    }

    /// Return the number of rows changed by the most recent DML statement on
    /// this connection.  Mirrors `sqlite3_changes()` semantics: DDL statements
    /// and `BEGIN`/`COMMIT`/`ROLLBACK` return 0.
    pub fn changes(&self) -> Result<i64> {
        Ok(self.link.changes())
    }

    /// Calls `f` with each row of `PRAGMA pragma_name`.
    pub fn pragma_query<F>(&self, pragma_name: &str, mut f: F) -> Result<()>
    where
        F: FnMut(&Row) -> Result<()>,
    {
        let rows = timer::block_on(async {
            let mut rows = self.query(&format!("PRAGMA {pragma_name}"), ()).await?;
            let mut all = Vec::new();
            while let Some(row) = rows.next().await? {
                all.push(row);
            }
            Ok::<_, Error>(all)
        })?;
        rows.iter().try_for_each(|row| {
            f(row).map_err(|e| {
                Error::SqlExecutionFailure(format!("Error executing user defined function: {}", e))
            })
        })
    }

    /// Takes back the open transaction, at once and on this thread. Without one it does nothing.
    #[doc(hidden)]
    pub fn roll_back_now(&self) -> Result<()> {
        self.link.roll_back()
    }

    /// A transaction is open that was begun by a `BEGIN`.
    #[doc(hidden)]
    pub fn in_transaction(&self) -> bool {
        self.link.in_transaction()
    }

    /// For how long a statement waits for a database that somebody else writes. At the beginning it does not wait at all.
    #[doc(hidden)]
    pub fn set_busy_timeout(&self, time: std::time::Duration) -> Result<()> {
        self.link.set_busy_timeout(time)
    }
}

/// A compiled statement. Copies of it are the same statement.
#[derive(Clone)]
pub struct Statement {
    inner: Arc<Prepared>,
}

impl Statement {
    /// Runs the statement and gives its rows. It begins to run when the first one is asked for.
    ///
    /// Parameters that are not given keep the value of the run before.
    pub async fn query(&mut self, params: impl IntoParams) -> Result<Rows> {
        let bindings = self.bind(params)?;
        Ok(Rows {
            inner: self.inner.run(bindings, false),
        })
    }

    /// Runs the statement. Gives 0 when it has run to its end without a row, and 2 when there were rows; see
    /// [`Connection::changes`] for the number of rows changed.
    ///
    /// Parameters that are not given keep the value of the run before.
    pub async fn execute(&mut self, params: impl IntoParams) -> Result<u64> {
        let bindings = self.bind(params)?;
        let done = self.inner.run(bindings, false).execute().await?;
        Ok(if done.rows { 2 } else { 0 })
    }

    /// Runs the statement to its end and gives the number of rows that it has changed, with nobody in between.
    /// Parameters that are not given are NULL.
    #[doc(hidden)]
    pub async fn run(&mut self, params: impl IntoParams) -> Result<u64> {
        let bindings = self.bind(params)?;
        let done = self.inner.run(bindings, true).execute().await?;
        Ok(done.changes.max(0) as u64)
    }

    /// The names of the parameters in the order of their numbers, which begin with 1.
    #[doc(hidden)]
    pub fn parameters(&self) -> Vec<Option<String>> {
        self.inner.facts().parameters()
    }

    /// [`Statement::query`], where parameters that are not given are NULL.
    #[doc(hidden)]
    pub fn rows(&mut self, params: impl IntoParams) -> Result<Rows> {
        let bindings = self.bind(params)?;
        Ok(Rows {
            inner: self.inner.run(bindings, true),
        })
    }

    /// The values with the numbers of their parameters. A name is written as in the statement, with its first character
    /// (`:name`, `@name`, `$name`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::SqlExecutionFailure`] if a name does not match any
    /// placeholder recorded in the prepared statement (e.g. a typo, or a
    /// name for a placeholder absent from the compiled SQL) — the bind is
    /// rejected outright rather than silently skipped.
    fn bind(&self, params: impl IntoParams) -> Result<Bindings> {
        match params.into_params()? {
            params::Params::None => Ok(Vec::new()),
            params::Params::Positional(values) => {
                let numbers = (1..).map_while(NonZero::new);
                let values = values.into_iter().map(convert::to_core);
                Ok(numbers.zip(values).collect())
            }
            params::Params::Named(items) => {
                let facts = self.inner.facts();
                items
                    .into_iter()
                    .map(|(name, value)| {
                        let number = facts.parameter(&name).ok_or_else(|| {
                            Error::SqlExecutionFailure(format!(
                                "no bind parameter named `{name}` in this prepared statement"
                            ))
                        })?;
                        Ok((number, convert::to_core(value)))
                    })
                    .collect()
            }
        }
    }

    pub fn columns(&self) -> Vec<Column> {
        let facts = self.inner.facts();
        let columns = facts.columns.iter();
        columns
            .map(|(name, decl_type)| Column {
                name: name.clone(),
                decl_type: decl_type.clone(),
            })
            .collect()
    }
}

pub struct Column {
    name: String,
    decl_type: Option<String>,
}

impl Column {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn decl_type(&self) -> Option<&str> {
        self.decl_type.as_deref()
    }
}

pub trait IntoValue {
    fn into_value(self) -> Result<Value>;
}

#[derive(Debug, Clone)]
pub enum Params {
    None,
    Positional(Vec<Value>),
    Named(Vec<(String, Value)>),
}
pub struct Transaction {}

/// The rows of a statement, read one after the other. Copies of it share them: each row comes once.
#[derive(Clone)]
pub struct Rows {
    inner: Arc<Cursor>,
}

impl Rows {
    pub async fn next(&mut self) -> Result<Option<Row>> {
        let values = self.inner.next().await?;
        Ok(values.map(|values| Row { values }))
    }
}

#[derive(Debug)]
pub struct Row {
    values: Vec<Value>,
}

impl Row {
    /// The value in the column with this number, counted from 0.
    ///
    /// # Errors
    ///
    /// When the row has no such column.
    pub fn get_value(&self, index: usize) -> Result<Value> {
        self.values.get(index).cloned().ok_or_else(|| {
            Error::SqlExecutionFailure(format!(
                "no column {index} in a row of {}",
                self.values.len()
            ))
        })
    }

    pub fn column_count(&self) -> usize {
        self.values.len()
    }

    #[doc(hidden)]
    pub fn into_values(self) -> Vec<Value> {
        self.values
    }
}
