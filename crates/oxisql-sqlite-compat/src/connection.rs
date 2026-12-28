//! [`SqliteConnection`]: the implementation of [`oxisql_core::Connection`] on top of the SQLite-compatible engine.
//!
//! # Who may use a connection at the same time
//!
//! A `SqliteConnection` and all its clones are one connection of the engine, and that has one transaction. Every call has the
//! connection for itself until it is over, and a [`SqliteTransaction`] has it from its `BEGIN` until it is committed, rolled
//! back or dropped. What another task does with the connection in the meantime waits, and never runs inside of a transaction
//! that is not its own. The task that has opened the transaction can go on using the connection, and statements prepared from
//! it: these run inside of its transaction.
//!
//! Nobody waits for ever: behind a transaction that has done nothing for 30 seconds, or behind one that has had the connection
//! for 10 minutes, a call ends with [`OxiSqlError::Timeout`]. Tasks that are to work at the same time need connections of
//! their own, for example from a pool: readers do not wait there, and a second writer waits up to 5 seconds
//! (`PRAGMA busy_timeout`).
//!
//! A `BEGIN` that is sent as an ordinary statement belongs to the connection with all its clones, as in SQLite.
//!
//! # Transactions
//!
//! [`Connection::transaction`] runs `BEGIN`. A transaction that is dropped without [`Transaction::commit`] is rolled back at
//! once, before anybody else has the connection; this needs no runtime. When a statement fails, only that statement is taken
//! back. After some errors, such as a full disk, the whole transaction is gone; then everything that follows in it fails too,
//! instead of running outside of any transaction.
//!
//! # Number of changed rows
//!
//! [`Connection::execute`] gives the number of rows that this statement has changed itself: 0 for `CREATE`, `BEGIN` and all
//! others that are no `INSERT`, `UPDATE` or `DELETE`.
//!
//! # Parameters
//!
//! `$1`, `$2`, … are the first, the second, … value. `?1`, `:1` and `@1` mean the same. A `?`, or a parameter with a name, takes
//! the value with its own number among the parameters of the statement. A parameter without a value is an error.
//!
//! # Compiled statements
//!
//! The last 128 statements (by their text) are kept compiled, and shared by all clones of the connection.
//!
//! # Schema introspection
//!
//! [`Connection::tables`] asks `sqlite_master`; [`Connection::columns`], [`Connection::indexes`] and
//! [`Connection::foreign_keys`] ask `PRAGMA table_info`, `index_list`, `index_info` and `foreign_key_list`.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use limbo::params::Params as LimboParams;
use limbo::{Builder, OldFiles};

use oxisql_core::{
    ColumnInfo, Connection, ForeignKeyInfo, IndexInfo, OxiSqlError, PreparedStatement, Row,
    TableInfo, TableType, ToSqlValue, Transaction, Value,
};

use crate::error::SqliteCompatError;
use crate::turn::{Guard, Turn};
use crate::types::{core_to_limbo, limbo_to_core_typed, split_statements};

/// How many compiled statements a connection keeps.
const STMT_CACHE_CAPACITY: NonZeroUsize = match NonZeroUsize::new(128) {
    Some(capacity) => capacity,
    None => NonZeroUsize::MIN,
};

/// For how long a statement waits for a database that somebody else writes, here or in another program, unless
/// `PRAGMA busy_timeout` says something else.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

// ── statements ────────────────────────────────────────────────────────────────

/// A compiled statement, and which value each of its parameters takes.
struct Compiled {
    statement: limbo::Statement,
    parameters: Vec<Parameter>,
}

struct Parameter {
    /// As it is written, for an error.
    name: String,
    /// Counted from 1.
    value: usize,
}

impl Parameter {
    fn of(number: usize, name: Option<String>) -> Result<Self, SqliteCompatError> {
        let Some(name) = name else {
            return Ok(Self {
                name: format!("?{number}"),
                value: number,
            });
        };
        let mut rest = name.chars();
        rest.next();
        let rest = rest.as_str();
        let value = if rest.starts_with(|c: char| c.is_ascii_digit()) {
            rest.parse().map_err(|_| {
                SqliteCompatError::TypeMap(format!("invalid parameter placeholder: {name}"))
            })?
        } else {
            number
        };
        Ok(Self { name, value })
    }

    fn bind(&self, params: &[&dyn ToSqlValue]) -> Result<limbo::Value, SqliteCompatError> {
        let value = self
            .value
            .checked_sub(1)
            .and_then(|place| params.get(place));
        let value = value.ok_or_else(|| {
            SqliteCompatError::TypeMap(format!(
                "parameter {} is out of range (have {} params)",
                self.name,
                params.len()
            ))
        })?;
        core_to_limbo(&value.to_value())
    }
}

impl Compiled {
    fn bind(&self, params: &[&dyn ToSqlValue]) -> Result<LimboParams, SqliteCompatError> {
        if self.parameters.is_empty() {
            return Ok(LimboParams::None);
        }
        let values = self
            .parameters
            .iter()
            .map(|parameter| parameter.bind(params));
        Ok(LimboParams::Positional(values.collect::<Result<_, _>>()?))
    }
}

/// What all clones of a connection share.
struct Shared {
    conn: limbo::Connection,
    turn: Turn,
    statements: StdMutex<lru::LruCache<String, Compiled>>,
    /// A transaction was dropped and could not be rolled back.
    unfinished: AtomicBool,
}

impl Shared {
    fn new(conn: limbo::Connection) -> Result<Arc<Self>, OxiSqlError> {
        conn.set_busy_timeout(BUSY_TIMEOUT)
            .map_err(SqliteCompatError::from)?;
        Ok(Arc::new(Self {
            conn,
            turn: Turn::default(),
            statements: StdMutex::new(lru::LruCache::new(STMT_CACHE_CAPACITY)),
            unfinished: AtomicBool::new(false),
        }))
    }

    /// The turn on the connection, for one call.
    async fn enter(&self) -> Result<Guard<'_>, OxiSqlError> {
        let guard = self.turn.enter().await?;
        self.finish()?;
        Ok(guard)
    }

    /// Nobody goes on inside of a transaction that has been given up.
    fn finish(&self) -> Result<(), OxiSqlError> {
        if self.unfinished.load(Ordering::Acquire) {
            self.conn.roll_back_now().map_err(SqliteCompatError::from)?;
            self.unfinished.store(false, Ordering::Release);
        }
        Ok(())
    }

    async fn compiled(&self, sql: &str) -> Result<Compiled, SqliteCompatError> {
        let kept = self
            .statements
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop(sql);
        if let Some(compiled) = kept {
            return Ok(compiled);
        }
        let statement = self.conn.prepare(sql).await?;
        let parameters = (1..).zip(statement.parameters());
        let parameters = parameters.map(|(number, name)| Parameter::of(number, name));
        Ok(Compiled {
            parameters: parameters.collect::<Result<_, _>>()?,
            statement,
        })
    }

    fn keep(&self, sql: &str, compiled: Compiled) {
        self.statements
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .put(sql.to_owned(), compiled);
    }

    /// Runs a statement and gives the number of rows that it has changed.
    async fn run(&self, sql: &str, params: &[&dyn ToSqlValue]) -> Result<u64, SqliteCompatError> {
        let mut compiled = self.compiled(sql).await?;
        let values = compiled.bind(params)?;
        let changed = compiled.statement.run(values).await?;
        self.keep(sql, compiled);
        Ok(changed)
    }

    /// Runs a statement and gives its rows. What the table says about the type of a column ("DATE", "UUID", …) decides how its
    /// values are given; see [`limbo_to_core_typed`].
    async fn rows(
        &self,
        sql: &str,
        params: &[&dyn ToSqlValue],
    ) -> Result<Vec<Row>, SqliteCompatError> {
        let mut compiled = self.compiled(sql).await?;
        let values = compiled.bind(params)?;
        let mut found = compiled.statement.rows(values)?;
        let mut rows = Vec::new();
        let mut columns: Option<(Vec<String>, Vec<Option<String>>)> = None;
        while let Some(row) = found.next().await? {
            // Only now they are certain: the table can have changed since the statement was compiled.
            let (names, types) = columns.get_or_insert_with(|| {
                let columns = compiled.statement.columns().into_iter();
                columns
                    .map(|c| (c.name().to_owned(), c.decl_type().map(str::to_owned)))
                    .unzip()
            });
            let mut types = types.iter().map(Option::as_deref);
            let values = row.into_values().into_iter();
            let values = values.map(|value| limbo_to_core_typed(value, types.next().flatten()));
            rows.push(Row::new(names.clone(), values.collect::<Result<_, _>>()?));
        }
        drop(found);
        self.keep(sql, compiled);
        Ok(rows)
    }
}

// ── SqliteConnection ──────────────────────────────────────────────────────────

/// A connection to a SQLite database, implementing [`Connection`].
///
/// Create it with [`SqliteConnection::open`] (a file) or [`SqliteConnection::open_memory`]. Clones are the same connection and
/// share its transaction; see the [module documentation](self) for who may use it at the same time.
///
/// # Statement cache
///
/// The last 128 statements are kept compiled, for all clones together.
#[derive(Clone)]
pub struct SqliteConnection {
    shared: Arc<Shared>,
    path: String,
}

impl std::fmt::Debug for SqliteConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let statements = self.shared.statements.lock();
        let kept = statements.unwrap_or_else(PoisonError::into_inner).len();
        f.debug_struct("SqliteConnection")
            .field("path", &self.path)
            .field("stmt_cache_len", &kept)
            .finish_non_exhaustive()
    }
}

impl SqliteConnection {
    /// Open the database at the given file path. A missing file is created.
    ///
    /// Pass `":memory:"` for an in-memory database, or use
    /// [`open_memory`][Self::open_memory] for clarity.
    ///
    /// A file of OxiSQL 0.1.2 to 0.4.1 may have to be converted first, see [`upgrade_file`](crate::upgrade_file).
    ///
    /// # Errors
    ///
    /// Returns [`OxiSqlError`] if the file cannot be opened or created.
    pub async fn open(path: &str) -> Result<Self, OxiSqlError> {
        Self::open_with(path, OldFiles::default()).await
    }

    /// [`open`][Self::open], with the decision what happens to a file that OxiSQL 0.1.2 to 0.4.1 have written and that has
    /// to be converted: an error, or the conversion.
    ///
    /// Make a copy of such a file before. Once it is converted, no program with OxiSQL 0.4.1 or older may open it again.
    ///
    /// ```rust,no_run
    /// # async fn run() -> Result<(), oxisql_core::OxiSqlError> {
    /// use oxisql_sqlite_compat::{OldFiles, SqliteConnection};
    ///
    /// let conn = SqliteConnection::open_with("app.db", OldFiles::Upgrade).await?;
    /// # drop(conn);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`OxiSqlError`] if the file cannot be opened, created or converted.
    pub async fn open_with(path: &str, old_files: OldFiles) -> Result<Self, OxiSqlError> {
        let db = Builder::new_local(path)
            .busy_timeout(BUSY_TIMEOUT)
            .old_files(old_files)
            .build()
            .await
            .map_err(|e| OxiSqlError::Other(format!("limbo open error: {e}")))?;
        Self::connect(&db, path)
    }

    fn connect(db: &limbo::Database, path: &str) -> Result<Self, OxiSqlError> {
        let conn = db
            .connect()
            .map_err(|e| OxiSqlError::Other(format!("limbo connect error: {e}")))?;
        Ok(Self {
            shared: Shared::new(conn)?,
            path: path.to_owned(),
        })
    }

    /// Open a fresh in-memory database.
    ///
    /// # Errors
    ///
    /// Returns [`OxiSqlError`] if the engine cannot be initialised.
    pub async fn open_memory() -> Result<Self, OxiSqlError> {
        Self::open(":memory:").await
    }

    /// Open a connection to an in-memory database that begins as the given SQLite database image.
    ///
    /// The `bytes` are copied into an in-memory page store; no temporary file
    /// is ever created, so this works on WASI, in the browser, and on
    /// read-only filesystems. Mirrors SQLite's `sqlite3_deserialize()` /
    /// rusqlite's `Connection::deserialize`. See
    /// [`limbo::Database::open_from_bytes`].
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # async fn run() -> Result<(), oxisql_core::OxiSqlError> {
    /// use oxisql_core::Connection;
    /// use oxisql_sqlite_compat::SqliteConnection;
    ///
    /// // `image` is a complete SQLite database file loaded into memory,
    /// // e.g. `include_bytes!("../data/app.db")`.
    /// let image: &[u8] = get_database_image();
    /// let conn = SqliteConnection::open_from_bytes(image).await?;
    /// let rows = conn.query("SELECT count(*) FROM sqlite_master", &[]).await?;
    /// # let _ = rows;
    /// # Ok(())
    /// # }
    /// # fn get_database_image() -> &'static [u8] { &[] }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`OxiSqlError`] if `bytes` is not a valid SQLite database image
    /// (too short, wrong magic header, or an invalid page size). Never panics
    /// on malformed input.
    pub async fn open_from_bytes(bytes: &[u8]) -> Result<Self, OxiSqlError> {
        let db = limbo::Database::open_from_bytes(bytes)
            .map_err(|e| OxiSqlError::Other(format!("limbo open_from_bytes error: {e}")))?;
        Self::connect(&db, "<memory:bytes>")
    }

    /// For a pool, before it gives a returned connection to somebody else: a transaction that was forgotten is rolled back. The
    /// answer is an error when the connection cannot be used any more, or when a clone of it still has a statement or a
    /// transaction open.
    #[doc(hidden)]
    pub async fn recycle(&self) -> Result<(), OxiSqlError> {
        let turn = self.shared.turn.try_enter().ok_or_else(|| {
            OxiSqlError::Other("the connection is still in use, by a clone of it".to_owned())
        })?;
        let _work = turn.work();
        self.shared.finish()?;
        if self.shared.conn.in_transaction() {
            self.shared
                .conn
                .roll_back_now()
                .map_err(SqliteCompatError::from)?;
        }
        self.shared.rows("SELECT 1", &[]).await?;
        Ok(())
    }

    /// Return the path this connection was opened with.
    pub fn path(&self) -> &str {
        &self.path
    }
}

// ── Connection impl ───────────────────────────────────────────────────────────

#[async_trait]
impl Connection for SqliteConnection {
    async fn execute(&self, sql: &str, params: &[&dyn ToSqlValue]) -> Result<u64, OxiSqlError> {
        let turn = self.shared.enter().await?;
        let _work = turn.work();
        Ok(self.shared.run(sql, params).await?)
    }

    async fn query(&self, sql: &str, params: &[&dyn ToSqlValue]) -> Result<Vec<Row>, OxiSqlError> {
        let turn = self.shared.enter().await?;
        let _work = turn.work();
        Ok(self.shared.rows(sql, params).await?)
    }

    async fn transaction(&self) -> Result<Box<dyn Transaction + '_>, OxiSqlError> {
        let turn = self.shared.turn.begin().await?;
        self.shared.finish()?;
        let work = turn.work();
        self.shared
            .conn
            .execute("BEGIN", LimboParams::None)
            .await
            .map_err(|e| OxiSqlError::Other(format!("BEGIN failed: {e}")))?;
        drop(work);
        Ok(Box::new(SqliteTransaction {
            shared: &self.shared,
            turn,
            done: false,
            lost: None,
        }))
    }

    async fn execute_batch(&self, sql: &str) -> Result<u64, OxiSqlError> {
        let turn = self.shared.enter().await?;
        let _work = turn.work();
        let mut total = 0u64;
        for statement in split_statements(sql) {
            total += self.shared.run(statement, &[]).await?;
        }
        Ok(total)
    }

    async fn ping(&self) -> Result<(), OxiSqlError> {
        // It asks for nothing and changes nothing, so it waits for nobody.
        self.shared.rows("SELECT 1", &[]).await?;
        Ok(())
    }

    async fn prepare(&self, sql: &str) -> Result<Box<dyn PreparedStatement + '_>, OxiSqlError> {
        Ok(Box::new(SqlitePrepared {
            shared: &self.shared,
            sql: sql.to_owned(),
        }))
    }

    // ── Schema introspection ──────────────────────────────────────────────────

    async fn tables(&self) -> Result<Vec<TableInfo>, OxiSqlError> {
        let rows = self
            .query(
                "SELECT name, type FROM sqlite_master \
                 WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' \
                 AND substr(name, 1, 17) <> '__turso_internal_' \
                 ORDER BY name",
                &[],
            )
            .await?;

        let infos = rows
            .into_iter()
            .map(|row| {
                let name = row
                    .get_by_index(0)
                    .and_then(|v| {
                        if let Value::Text(s) = v {
                            Some(s.clone())
                        } else {
                            None
                        }
                    })
                    .unwrap_or_default();
                let ttype_str = row
                    .get_by_index(1)
                    .and_then(|v| {
                        if let Value::Text(s) = v {
                            Some(s.as_str())
                        } else {
                            None
                        }
                    })
                    .unwrap_or("table");
                let table_type = match ttype_str {
                    "view" => TableType::View,
                    _ => TableType::Base,
                };
                TableInfo {
                    name,
                    schema: None,
                    table_type,
                }
            })
            .collect();
        Ok(infos)
    }

    async fn columns(&self, table: &str) -> Result<Vec<ColumnInfo>, OxiSqlError> {
        // PRAGMA table_info returns: cid, name, type, notnull, dflt_value, pk
        let sql = format!("PRAGMA table_info({})", quoted(table));
        let rows = self.query(&sql, &[]).await?;

        let infos = rows
            .into_iter()
            .map(|row| {
                // Helper: get column by index as string or empty string.
                let text_at = |r: &Row, idx: usize| -> String {
                    r.get_by_index(idx)
                        .and_then(|v| match v {
                            Value::Text(s) => Some(s.clone()),
                            Value::I64(n) => Some(n.to_string()),
                            Value::Null => Some(String::new()),
                            _ => None,
                        })
                        .unwrap_or_default()
                };
                let i64_at = |r: &Row, idx: usize| -> i64 {
                    r.get_by_index(idx)
                        .and_then(|v| {
                            if let Value::I64(n) = v {
                                Some(*n)
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0)
                };

                let ordinal = i64_at(&row, 0) as u32 + 1; // cid is 0-based
                let name = text_at(&row, 1);
                let data_type = text_at(&row, 2);
                let notnull = i64_at(&row, 3) != 0;
                let default_val = row.get_by_index(4).and_then(|v| match v {
                    Value::Text(s) => Some(s.clone()),
                    Value::Null => None,
                    other => Some(format!("{other:?}")),
                });

                ColumnInfo {
                    name,
                    ordinal_position: ordinal,
                    data_type,
                    nullable: !notnull,
                    default: default_val,
                    max_length: None,
                    numeric_precision: None,
                    numeric_scale: None,
                }
            })
            .collect();
        Ok(infos)
    }

    async fn indexes(&self, table: &str) -> Result<Vec<IndexInfo>, OxiSqlError> {
        // Use PRAGMA index_list / index_info — the engine now surfaces index
        // metadata directly from its in-memory schema, so the column list is
        // taken from the parsed index definition rather than by string-splitting
        // the CREATE INDEX DDL (which mishandled `DESC`, `COLLATE`, quoted
        // identifiers and multi-column keys).
        let turn = self.shared.enter().await?;
        let _work = turn.work();
        let list_sql = format!("PRAGMA index_list({})", quoted(table));
        let list_rows = self.shared.rows(&list_sql, &[]).await?;

        // PRAGMA index_list columns (by index): 0:seq 1:name 2:unique 3:origin 4:partial
        let mut infos: Vec<IndexInfo> = Vec::with_capacity(list_rows.len());
        for row in &list_rows {
            let name = match row.get_by_index(1) {
                Some(Value::Text(s)) => s.clone(),
                _ => continue,
            };
            // Preserve the historical contract of this trait method: internal
            // auto-indexes (`sqlite_autoindex_*`) are not surfaced.
            if name.starts_with("sqlite_") {
                continue;
            }
            let unique = matches!(row.get_by_index(2), Some(Value::I64(n)) if *n != 0);

            // PRAGMA index_info(index) columns: 0:seqno 1:cid 2:name
            let info_sql = format!("PRAGMA index_info({})", quoted(&name));
            let info_rows = self.shared.rows(&info_sql, &[]).await?;
            let columns: Vec<String> = info_rows
                .iter()
                .filter_map(|r| match r.get_by_index(2) {
                    Some(Value::Text(s)) => Some(s.clone()),
                    _ => None,
                })
                .collect();

            infos.push(IndexInfo {
                name,
                columns,
                unique,
                primary: false,
            });
        }
        Ok(infos)
    }

    async fn foreign_keys(&self, table: &str) -> Result<Vec<ForeignKeyInfo>, OxiSqlError> {
        // Use PRAGMA foreign_key_list — the engine now surfaces FK metadata
        // directly from the in-memory schema, avoiding brittle DDL text parsing.
        let sql = format!("PRAGMA foreign_key_list({})", quoted(table));
        let rows = self.query(&sql, &[]).await?;

        // PRAGMA foreign_key_list columns (by index):
        //  0: id INTEGER   — FK index within the table
        //  1: seq INTEGER  — column position within a composite FK
        //  2: table TEXT   — parent table name
        //  3: from TEXT    — child column name
        //  4: to TEXT/NULL — parent column name (NULL = implicit PK ref)
        //  5: on_update TEXT
        //  6: on_delete TEXT
        //  7: match TEXT
        let mut infos: Vec<ForeignKeyInfo> = Vec::with_capacity(rows.len());
        for row in &rows {
            let id = match row.get_by_index(0) {
                Some(Value::I64(v)) => *v,
                _ => 0,
            };
            let from_col = match row.get_by_index(3) {
                Some(Value::Text(s)) => s.clone(),
                _ => continue,
            };
            let foreign_table = match row.get_by_index(2) {
                Some(Value::Text(s)) => s.clone(),
                _ => continue,
            };
            let foreign_column = match row.get_by_index(4) {
                Some(Value::Text(s)) => s.clone(),
                _ => String::new(),
            };
            let on_update = match row.get_by_index(5) {
                Some(Value::Text(s)) => Some(s.clone()),
                _ => None,
            };
            let on_delete = match row.get_by_index(6) {
                Some(Value::Text(s)) => Some(s.clone()),
                _ => None,
            };
            let constraint_name = format!("fk_{table}_{id}");
            infos.push(ForeignKeyInfo {
                constraint_name,
                column: from_col,
                foreign_table,
                foreign_column,
                on_update,
                on_delete,
            });
        }
        Ok(infos)
    }
}

/// A name as SQL takes it.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

// ── SqliteTransaction ─────────────────────────────────────────────────────────

/// A transaction, from its `BEGIN` until it is committed, rolled back or dropped.
///
/// It has the connection for itself; see the [module documentation](self). Dropped without
/// [`commit`](Transaction::commit) it is rolled back at once, on the thread that drops it.
pub struct SqliteTransaction<'a> {
    shared: &'a Shared,
    turn: Guard<'a>,
    done: bool,
    /// The error that has taken back all of it.
    lost: Option<String>,
}

impl SqliteTransaction<'_> {
    /// What comes after such an error must not run as if nothing had happened: it would be outside of any transaction.
    fn still_there(&self) -> Result<(), OxiSqlError> {
        match &self.lost {
            None => Ok(()),
            Some(error) => Err(OxiSqlError::Execution(format!(
                "the transaction is gone, all of it was taken back when a statement failed: {error}"
            ))),
        }
    }

    /// Looks what an error has left of the transaction.
    fn after<T>(&mut self, answer: Result<T, SqliteCompatError>) -> Result<T, OxiSqlError> {
        answer.map_err(|error| {
            let error = OxiSqlError::from(error);
            if !self.shared.conn.in_transaction() {
                self.lost = Some(error.to_string());
            }
            error
        })
    }
}

impl Drop for SqliteTransaction<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        // The turn ends after this.
        if let Err(error) = self.shared.conn.roll_back_now() {
            log::warn!("SqliteTransaction drop: ROLLBACK failed: {error}");
            self.shared.unfinished.store(true, Ordering::Release);
        }
    }
}

#[async_trait]
impl Transaction for SqliteTransaction<'_> {
    async fn execute(&mut self, sql: &str, params: &[&dyn ToSqlValue]) -> Result<u64, OxiSqlError> {
        self.still_there()?;
        let _work = self.turn.work();
        let answer = self.shared.run(sql, params).await;
        self.after(answer)
    }

    async fn query(
        &mut self,
        sql: &str,
        params: &[&dyn ToSqlValue],
    ) -> Result<Vec<Row>, OxiSqlError> {
        self.still_there()?;
        let _work = self.turn.work();
        let answer = self.shared.rows(sql, params).await;
        self.after(answer)
    }

    async fn commit(mut self: Box<Self>) -> Result<(), OxiSqlError> {
        let failed = |e: String| OxiSqlError::Other(format!("COMMIT failed: {e}"));
        self.still_there().map_err(|e| failed(e.to_string()))?;
        let _work = self.turn.work();
        // After an error, and when the call is given up, what is still open is rolled back by `drop`.
        self.shared
            .conn
            .execute("COMMIT", LimboParams::None)
            .await
            .map_err(|e| failed(e.to_string()))?;
        self.done = true;
        Ok(())
    }

    async fn rollback(mut self: Box<Self>) -> Result<(), OxiSqlError> {
        self.shared
            .conn
            .roll_back_now()
            .map_err(|e| OxiSqlError::Other(format!("ROLLBACK failed: {e}")))?;
        self.done = true;
        Ok(())
    }

    async fn savepoint(&mut self, name: &str) -> Result<(), OxiSqlError> {
        let sql = format!("SAVEPOINT {}", quoted(name));
        self.execute(&sql, &[]).await.map(|_| ())
    }

    async fn release_savepoint(&mut self, name: &str) -> Result<(), OxiSqlError> {
        let sql = format!("RELEASE {}", quoted(name));
        self.execute(&sql, &[]).await.map(|_| ())
    }

    async fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), OxiSqlError> {
        let sql = format!("ROLLBACK TO {}", quoted(name));
        self.execute(&sql, &[]).await.map(|_| ())
    }
}

// ── SqlitePrepared ────────────────────────────────────────────────────────────

/// A statement that is compiled once and run many times. The connection keeps it compiled among its last 128 statements.
pub struct SqlitePrepared<'a> {
    shared: &'a Shared,
    sql: String,
}

// Like the connection that it belongs to.
impl std::panic::UnwindSafe for SqlitePrepared<'_> {}
impl std::panic::RefUnwindSafe for SqlitePrepared<'_> {}

#[async_trait]
impl PreparedStatement for SqlitePrepared<'_> {
    async fn execute(&mut self, params: &[&dyn ToSqlValue]) -> Result<u64, OxiSqlError> {
        let turn = self.shared.enter().await?;
        let _work = turn.work();
        Ok(self.shared.run(&self.sql, params).await?)
    }

    async fn query(&mut self, params: &[&dyn ToSqlValue]) -> Result<Vec<Row>, OxiSqlError> {
        let turn = self.shared.enter().await?;
        let _work = turn.work();
        Ok(self.shared.rows(&self.sql, params).await?)
    }

    fn sql(&self) -> &str {
        &self.sql
    }
}
