//! Synchronous (blocking) wrappers around [`SqliteConnection`].
//!
//! Enable with the `blocking` feature flag. Each method runs the asynchronous one to its end on the calling thread. No
//! runtime is needed, and inside of one the methods work, too; they hold up its thread for as long as they take.
//!
//! # Example
//!
//! ```rust,no_run
//! # #[cfg(feature = "blocking")]
//! # {
//! use oxisql_sqlite_compat::blocking::SqliteConnectionBlocking;
//!
//! let conn = SqliteConnectionBlocking::open_memory().expect("open in-memory db");
//! conn.execute("CREATE TABLE t (id INTEGER)", &[]).expect("create table");
//! # }
//! ```

use oxisql_core::{
    ColumnInfo, Connection, ForeignKeyInfo, IndexInfo, OxiSqlError, PreparedStatement, Row,
    TableInfo, ToSqlValue, Transaction,
};

use crate::connection::SqliteConnection;
use crate::OldFiles;
use std::future::Future;

/// Runs a call to its end on this thread. No runtime is needed, and inside of one it works, too.
fn block_on<T>(call: impl Future<Output = Result<T, OxiSqlError>>) -> Result<T, OxiSqlError> {
    limbo::support::block_on(call)
}

// ── SqliteConnectionBlocking ────────────────────────────────────────────────────

/// A synchronous (blocking) wrapper around [`SqliteConnection`].
///
/// All methods run the asynchronous API to its end on the calling thread. Activate via `--features blocking`.
#[derive(Clone)]
pub struct SqliteConnectionBlocking(SqliteConnection);

impl SqliteConnectionBlocking {
    /// Open a SQLite database at the given file path.
    ///
    /// Pass `":memory:"` for an in-memory database or use
    /// [`open_memory`](Self::open_memory) for clarity.
    ///
    /// # Errors
    ///
    /// Returns [`OxiSqlError`] if the file cannot be opened or created.
    pub fn open(path: &str) -> Result<Self, OxiSqlError> {
        let inner = block_on(SqliteConnection::open(path))?;
        Ok(Self(inner))
    }

    /// The synchronous counterpart of [`SqliteConnection::open_with`]: what happens to a file of an earlier version that has
    /// to be converted.
    ///
    /// # Errors
    ///
    /// Returns [`OxiSqlError`] if the file cannot be opened, created or converted.
    pub fn open_with(path: &str, old_files: OldFiles) -> Result<Self, OxiSqlError> {
        let inner = block_on(SqliteConnection::open_with(path, old_files))?;
        Ok(Self(inner))
    }

    /// Open a fresh in-memory SQLite database.
    ///
    /// # Errors
    ///
    /// Returns [`OxiSqlError`] if the engine cannot be initialised.
    pub fn open_memory() -> Result<Self, OxiSqlError> {
        Self::open(":memory:")
    }

    /// Open a SQLite connection from an in-memory database image (blocking).
    ///
    /// The synchronous counterpart of
    /// [`SqliteConnection::open_from_bytes`](crate::connection::SqliteConnection::open_from_bytes):
    /// the `bytes` are copied into an in-memory page store, so no temporary
    /// file is ever created.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # #[cfg(feature = "blocking")]
    /// # fn run() -> Result<(), oxisql_core::OxiSqlError> {
    /// use oxisql_sqlite_compat::blocking::SqliteConnectionBlocking;
    ///
    /// let image: &[u8] = include_bytes_placeholder();
    /// let conn = SqliteConnectionBlocking::open_from_bytes(image)?;
    /// conn.execute("CREATE TABLE t (id INTEGER)", &[])?;
    /// # Ok(())
    /// # }
    /// # fn include_bytes_placeholder() -> &'static [u8] { &[] }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`OxiSqlError`] if `bytes` is not a valid SQLite database image.
    pub fn open_from_bytes(bytes: &[u8]) -> Result<Self, OxiSqlError> {
        let inner = block_on(SqliteConnection::open_from_bytes(bytes))?;
        Ok(Self(inner))
    }

    /// Return the path this connection was opened with.
    pub fn path(&self) -> &str {
        self.0.path()
    }

    /// Execute a DML/DDL statement and return the number of rows affected.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`oxisql_core::Connection::execute`].
    pub fn execute(&self, sql: &str, params: &[&dyn ToSqlValue]) -> Result<u64, OxiSqlError> {
        block_on(self.0.execute(sql, params))
    }

    /// Execute a `SELECT` statement and return all result rows.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`oxisql_core::Connection::query`].
    pub fn query(&self, sql: &str, params: &[&dyn ToSqlValue]) -> Result<Vec<Row>, OxiSqlError> {
        block_on(self.0.query(sql, params))
    }

    /// Execute multiple semicolon-separated SQL statements.
    ///
    /// Returns the total number of rows affected across all statements.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`oxisql_core::Connection::execute_batch`].
    pub fn execute_batch(&self, sql: &str) -> Result<u64, OxiSqlError> {
        block_on(self.0.execute_batch(sql))
    }

    /// Lightweight connectivity check (executes `SELECT 1`).
    ///
    /// # Errors
    ///
    /// Returns an error if the connection is broken.
    pub fn ping(&self) -> Result<(), OxiSqlError> {
        block_on(self.0.ping())
    }

    /// Compile a SQL statement for repeated synchronous execution.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`oxisql_core::Connection::prepare`].
    pub fn prepare(&self, sql: &str) -> Result<SqliteBlockingPrepared<'_>, OxiSqlError> {
        let inner = block_on(self.0.prepare(sql))?;
        Ok(SqliteBlockingPrepared(inner))
    }

    /// Begin a synchronous transaction.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`oxisql_core::Connection::transaction`].
    pub fn transaction(&self) -> Result<SqliteBlockingTransaction<'_>, OxiSqlError> {
        let inner = block_on(self.0.transaction())?;
        Ok(SqliteBlockingTransaction(inner))
    }

    /// List all tables visible to the current connection.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`oxisql_core::Connection::tables`].
    pub fn tables(&self) -> Result<Vec<TableInfo>, OxiSqlError> {
        block_on(self.0.tables())
    }

    /// List all columns of the named table.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`oxisql_core::Connection::columns`].
    pub fn columns(&self, table: &str) -> Result<Vec<ColumnInfo>, OxiSqlError> {
        block_on(self.0.columns(table))
    }

    /// List all indexes defined on the named table.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`oxisql_core::Connection::indexes`].
    pub fn indexes(&self, table: &str) -> Result<Vec<IndexInfo>, OxiSqlError> {
        block_on(self.0.indexes(table))
    }

    /// List all foreign-key constraints on the named table.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`oxisql_core::Connection::foreign_keys`].
    pub fn foreign_keys(&self, table: &str) -> Result<Vec<ForeignKeyInfo>, OxiSqlError> {
        block_on(self.0.foreign_keys(table))
    }
}

impl std::fmt::Debug for SqliteConnectionBlocking {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SqliteConnectionBlocking")
            .field(&self.0)
            .finish()
    }
}

// ── SqliteBlockingTransaction ───────────────────────────────────────────────────

/// A synchronous transaction wrapper around a boxed async [`Transaction`].
///
/// Obtain via [`SqliteConnectionBlocking::transaction`].
pub struct SqliteBlockingTransaction<'a>(Box<dyn Transaction + 'a>);

impl<'a> SqliteBlockingTransaction<'a> {
    /// Execute a DML/DDL statement within the transaction.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`Transaction::execute`].
    pub fn execute(&mut self, sql: &str, params: &[&dyn ToSqlValue]) -> Result<u64, OxiSqlError> {
        block_on(self.0.execute(sql, params))
    }

    /// Execute a `SELECT` statement within the transaction.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`Transaction::query`].
    pub fn query(
        &mut self,
        sql: &str,
        params: &[&dyn ToSqlValue],
    ) -> Result<Vec<Row>, OxiSqlError> {
        block_on(self.0.query(sql, params))
    }

    /// Commit all changes made within this transaction.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`Transaction::commit`].
    pub fn commit(self) -> Result<(), OxiSqlError> {
        block_on(self.0.commit())
    }

    /// Roll back all changes made within this transaction.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`Transaction::rollback`].
    pub fn rollback(self) -> Result<(), OxiSqlError> {
        block_on(self.0.rollback())
    }
}

// ── SqliteBlockingPrepared ──────────────────────────────────────────────────────

/// A synchronous prepared-statement wrapper around a boxed async [`PreparedStatement`].
///
/// Obtain via [`SqliteConnectionBlocking::prepare`].
pub struct SqliteBlockingPrepared<'a>(Box<dyn PreparedStatement + 'a>);

impl<'a> SqliteBlockingPrepared<'a> {
    /// Execute the prepared statement and return the number of rows affected.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`PreparedStatement::execute`].
    pub fn execute(&mut self, params: &[&dyn ToSqlValue]) -> Result<u64, OxiSqlError> {
        block_on(self.0.execute(params))
    }

    /// Execute the prepared statement as a query and return all result rows.
    ///
    /// # Errors
    ///
    /// Propagates any error from the underlying async [`PreparedStatement::query`].
    pub fn query(&mut self, params: &[&dyn ToSqlValue]) -> Result<Vec<Row>, OxiSqlError> {
        block_on(self.0.query(params))
    }

    /// Return the original SQL string this statement was prepared with.
    pub fn sql(&self) -> &str {
        self.0.sql()
    }
}
