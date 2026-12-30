# oxisql-sqlite-compat — Pure-Rust SQLite-compatible backend for OxiSQL

[![Crates.io](https://img.shields.io/crates/v/oxisql-sqlite-compat.svg)](https://crates.io/crates/oxisql-sqlite-compat)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

Pure-Rust SQLite-compatible backend implementing `oxisql_core::Connection`. **No
`libsqlite3`, no C/C++.**

**Status: Alpha.**

> **Versions before 0.4.2 can damage a database, lose rows and give wrong answers.**
> Please update. Files that they have written may have to be converted once: see
> [Files of earlier versions](#files-of-earlier-versions).

## What it is

`oxisql-sqlite-compat` implements `oxisql_core::Connection` on top of
[`oxisqlite`](../oxisqlite/README.md), OxiSQL's own asynchronous interface to the
storage engine [`turso_core`](https://crates.io/crates/turso_core) (the SQLite-compatible
engine of [Turso Database](https://github.com/tursodatabase/turso), MIT). Any OxiSQL
consumer can use SQLite files without linking `libsqlite3` or any other C/C++ code.
Up to version 0.4.1 the engine was a fork of `limbo` 0.0.22, an early state of the
same project.

This crate itself contains no `unsafe` (`#![forbid(unsafe_code)]`).

## Installation

```toml
[dependencies]
oxisql-sqlite-compat = "0.4.3"
```

- MSRV: **1.89** (with `cargo update -p roaring --precise 0.11.3`; newer ones ask for 1.90) · edition **2021** · `#![forbid(unsafe_code)]`

## Quick start

```rust
use oxisql_sqlite_compat::SqliteConnection;
use oxisql_core::Connection;

#[tokio::main]
async fn main() -> Result<(), oxisql_core::OxiSqlError> {
    // In-memory database (destroyed when the connection is dropped).
    let conn = SqliteConnection::open_memory().await?;

    conn.execute(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)",
        &[],
    ).await?;

    conn.execute(
        "INSERT INTO users VALUES ($1, $2)",
        &[&1i64, &"Alice"],
    ).await?;

    let rows = conn.query("SELECT id, name FROM users", &[]).await?;
    assert_eq!(rows.len(), 1);

    let id: i64 = rows[0].try_get("id")?;
    let name: String = rows[0].try_get("name")?;
    println!("{id}: {name}");
    Ok(())
}
```

### Transactions

A transaction that is dropped without `commit()`, for example by a `?`, is rolled back
at once, before the next statement of the connection runs:

```rust
use oxisql_sqlite_compat::SqliteConnection;
use oxisql_core::{Connection, Value};

#[tokio::main]
async fn main() -> Result<(), oxisql_core::OxiSqlError> {
    let conn = SqliteConnection::open_memory().await?;
    conn.execute("CREATE TABLE t (id INTEGER)", &[]).await?;

    // BEGIN; INSERT; ROLLBACK — the row is discarded.
    let mut txn = conn.transaction().await?;
    txn.execute("INSERT INTO t VALUES (1)", &[]).await?;
    txn.rollback().await?;                       // ← or simply drop(txn)

    let rows = conn.query("SELECT COUNT(*) FROM t", &[]).await?;
    assert_eq!(rows[0].get_by_index(0), Some(&Value::I64(0))); // 0 rows after rollback

    let mut txn = conn.transaction().await?;
    txn.execute("INSERT INTO t VALUES (42)", &[]).await?;
    txn.commit().await?;
    let rows = conn.query("SELECT COUNT(*) FROM t", &[]).await?;
    assert_eq!(rows[0].get_by_index(0), Some(&Value::I64(1)));
    Ok(())
}
```

`savepoint(name)`, `release_savepoint(name)` and `rollback_to_savepoint(name)` take back a part
of a transaction. A statement that fails is taken back, and the transaction goes on, as in SQLite. After a
few errors (a full disk, `INSERT OR ROLLBACK`) the whole transaction is gone; every
further call on it is an error then.

### File-backed database

```rust
# async fn demo() -> Result<(), oxisql_core::OxiSqlError> {
use oxisql_sqlite_compat::SqliteConnection;

let conn = SqliteConnection::open("/path/to/mydb.sqlite3").await?;
# Ok(())
# }
```

### Open a database from an in-memory image (`open_from_bytes`)

`SqliteConnection::open_from_bytes(bytes: &[u8])` opens a database directly from
a byte buffer — e.g. `include_bytes!`, a `VACUUM INTO` target, or
`sqlite3_serialize()` output — with **no temporary file**, so it works on WASI,
in the browser, and on read-only filesystems. It mirrors SQLite's
`sqlite3_deserialize()`.

```rust
# async fn demo(image: &[u8]) -> Result<(), oxisql_core::OxiSqlError> {
use oxisql_core::Connection;
use oxisql_sqlite_compat::SqliteConnection;

// `image` is a complete SQLite database file loaded into memory —
// e.g. `include_bytes!("app.db")`, a `VACUUM INTO` target, or
// `sqlite3_serialize()` output.
let conn = SqliteConnection::open_from_bytes(image).await?;
let rows = conn.query("SELECT count(*) FROM sqlite_master", &[]).await?;
# let _ = rows;
# Ok(())
# }
```

A synchronous counterpart, `SqliteConnectionBlocking::open_from_bytes(bytes: &[u8])`
(behind the `blocking` feature), does the same without `async`. Malformed input (too
short, wrong magic header, or an invalid page size) returns a typed `OxiSqlError` and
never panics. Every page size of SQLite (512 through 65536) can be read and written.

## One connection, several tasks

`SqliteConnection` is `Clone + Send + Sync`. All clones are **one** connection, with one
transaction:

- Calls run one after the other. A `SqliteTransaction` has the connection from its `BEGIN`
  until `commit()`, `rollback()` or drop: what other tasks do with a clone waits, and never
  runs inside of a transaction that is not theirs.
- The task that has opened the transaction may go on using the connection, and statements
  that it has prepared: they run inside of its transaction. Two halves of a `join!` are the
  same task.
- Nobody waits for ever: behind a transaction that has done nothing for 30 seconds, or behind
  one that has had the connection for 10 minutes, a call ends with `OxiSqlError::Timeout`,
  whose text says who has the connection.
- A `BEGIN` that is sent through `execute` belongs to the connection with all its clones, as in
  SQLite.

Tasks that are to work at the same time need connections of their own, for example from
[`oxisql-pool`](../oxisql-pool/README.md). There, readers do not wait for the writer; a
second writer waits up to 5 seconds (`PRAGMA busy_timeout`), then its statement fails with
"database is locked".

## What a commit promises

A commit is on the disk when the call comes back (`PRAGMA synchronous` is `FULL`). It is there
after a crash of the program or of the system, and after a power cut if the disk keeps what it
has reported as written.

On Apple systems a plain `fsync` leaves the data in the cache of the disk. So OxiSQL makes the
disk write its cache with every commit, checkpoint, `VACUUM` and conversion, for attached files,
too, as versions up to 0.4.1 did. SQLite does not do that by default. It costs some milliseconds
(5.5 ms for a commit of one row in our measurement, 0.08 ms without). Put many small changes
into one transaction, or, if the last commits may be lost in a power cut, switch it off, once
for each connection:

```sql
PRAGMA fullfsync = 0
```

In a pool (`oxisql-pool`) the setting stays with its connection, also for the next one who gets it,
as all settings do. On systems other than Apple's it has no effect, and reads as 0.

## Files that several programs use

A connection of the same process can always open the file, too. Between processes:

| The file is open in … | OxiSQL program reads | OxiSQL program writes | SQLite program reads | SQLite program writes |
|---|---|---|---|---|
| an OxiSQL program that has only read, file in WAL mode | yes | waits | waits | waits |
| an OxiSQL program that has only read, file in rollback mode | yes | waits | yes | waits |
| an OxiSQL program that has written | waits | waits | waits | waits |
| a SQLite program, file in WAL mode | waits | waits | SQLite's rules | SQLite's rules |
| a SQLite program, file in rollback mode | yes | yes; the SQLite program waits from then on | SQLite's rules | SQLite's rules |

"Waits": for up to 5 seconds (`PRAGMA busy_timeout`; a SQLite program has its own time), then
there is an error that says "database is locked" and names the file. The file is free again when
the last connection of the process is closed, not at the end of a transaction. Files that OxiSQL
makes are in WAL mode; `PRAGMA journal_mode` shows and changes the mode. A service that is to be
the only writer takes the file when it starts:

```sql
BEGIN IMMEDIATE; COMMIT;
```

Statements that have nothing to do (`CREATE TABLE IF NOT EXISTS` for a table that is there,
`PRAGMA journal_mode = WAL` on such a file) take nothing, so that two programs that run their
schema setup and then only read do not disturb each other.

On a file system without locks a file can be read, and not written.

The locking of files on Windows has been compiled only and never run.

## Large transactions

A transaction needs about 2.5 times the memory of what it changes, until its `COMMIT`:

| One transaction | OxiSQL | SQLite 3.54 |
|---|---|---|
| 1,000 rows of 200 kB (200 MB) | 509 MB | 93 MB |
| 300,000 rows of 100 bytes (30 MB) | 96 MB | 37 MB |
| `DELETE` of all 600,000 rows of a file of 67 MB with one index | 179 MB | 75 MB |
| the same in portions of 100,000 rows | 64 MB | 71 MB |
| `UPDATE` of all rows of that file, of a column with an index | 186 MB | 75 MB |
| `VACUUM` of that file | 255 MB | 148 MB |
| file of 1 GB with two indexes: `UPDATE` of every 25th row | 1,646 MB | |
| the same file: `DELETE` of 28 % of the rows, spread over the file | 2,309 MB | |
| the same file: `VACUUM` | 1,958 MB | |

(Largest resident memory of the whole process, WAL mode, on macOS with 64 bits.) What counts are the pages that
change, not the rows: rows that are spread over the file change nearly every page of it.

So change large tables in several transactions, for example `DELETE FROM t WHERE id IN
(SELECT id FROM t WHERE … LIMIT 100000)` until nothing is left. A transaction that writes more
than 2 GB of pages again and again (512 MB on 32-bit systems, 64 MB in a browser) is refused
with an error and taken back; `PRAGMA cache_size` with a larger value moves this bound.

## Key API

| Item | Description |
|------|-------------|
| `SqliteConnection::open_memory()` | Create an in-memory SQLite database |
| `SqliteConnection::open(path)` | Open or create a file-backed SQLite database |
| `SqliteConnection::open_with(path, OldFiles::Upgrade)` | The same; a file of OxiSQL 0.1.2 to 0.4.1 is converted first when it needs that |
| `check_file(path)` | Look for damage in a file, and for what SQLite would read differently, without changing anything |
| `upgrade_file(path, &options)` | Convert a file of OxiSQL 0.1.2 to 0.4.1, in place or into a new file |
| `SqliteConnection::open_from_bytes(bytes)` | Open directly from an in-memory database image — no temporary file; mirrors `sqlite3_deserialize()`. Sync counterpart: `SqliteConnectionBlocking::open_from_bytes` (`blocking` feature) |
| `SqliteConnection` | Implements `oxisql_core::Connection` (`execute`, `query`, `transaction`, `execute_batch`, `ping`, `prepare`, `tables`, `columns`, `indexes`, `foreign_keys`, `query_stream`) |
| `SqliteTransaction` | Implements `Transaction`; `commit()` persists, `rollback()` and drop discard all pending changes |
| `SqlitePrepared` | Implements `PreparedStatement` |
| `SqliteCompatError` | Wraps `oxisqlite` errors and maps them to `OxiSqlError` variants |
| `SqliteConnectionBlocking` (`blocking` feature) | Synchronous counterpart to `SqliteConnection`: each method runs the asynchronous one to its end on the calling thread. No runtime is needed |

### Type mapping

| SQLite affinity | OxiSQL `Value` variant |
|-----------------|------------------------|
| `INTEGER` | `Value::I64` |
| `REAL` | `Value::F64` |
| `TEXT` | `Value::Text` |
| `BLOB` | `Value::Blob` |
| `NULL` | `Value::Null` |

SQLite has no native `DATE` / `TIMESTAMP` / `TIME` / `UUID` storage class, but when a
column's **declared** SQL type names one of them, query results are lifted into the
matching richer `Value` variant instead of the generic mapping above (the match is
case-insensitive and prefix-based, so e.g. `"TIMESTAMP WITH TZ"` still triggers
`TIMESTAMP` handling):

| Declared column type | Storage | Produced `Value` |
|-----------------------|----------------|--------------------------|
| `DATE` (not `DATETIME`) | Text / Integer | `Value::Date` (days since epoch) |
| `DATETIME` / `TIMESTAMP` | Text / Integer | `Value::Timestamp` (µs since epoch) |
| `TIME` (not `TIMESTAMP`) | Text / Integer | `Value::Time` (µs since midnight) |
| `UUID` | Text / 16-byte `BLOB` | `Value::Uuid` (`u128`) |

A column with no declared type — or declared-type text that fails to parse — falls
back to the generic `Value::Text` / `Value::I64` / `Value::Blob` mapping rather than
erroring.

### Positional & named parameters

OxiSQL uses `$1`, `$2`, … placeholders: `$N` is the N-th value. `?1`, `:1` and `@1` mean
the same. A `?`, and a parameter with a name (`:name`, `$name`, `@name`), takes the value
with its own number among the parameters of the statement. A parameter without a value is an
error. `execute_named` / `query_named` of `oxisql-core` bind by name.

`execute`, `query` and `prepare` take **one** statement; a text with several is an error.
`execute_batch` runs all statements of a text (triggers included), without parameters.

### Schema introspection

- `tables()` asks `sqlite_master`, `columns(table)` asks `PRAGMA table_info`.
- `indexes(table)` asks `PRAGMA index_list` and `PRAGMA index_info`.
- `foreign_keys(table)` asks `PRAGMA foreign_key_list`.

### Affected-row counts

`execute()` gives the number of rows that this statement has changed itself, without those
that triggers and foreign keys have changed; 0 for everything that is no `INSERT`, `UPDATE`
or `DELETE`.

### Statement cache

The last 128 statements (by their text) are kept compiled, for all clones of a connection
together. When the schema has changed they are compiled again.

## Feature flags

| Feature | Effect |
|---------|--------|
| `blocking` | Synchronous wrappers around `SqliteConnection` (`SqliteConnectionBlocking`, `SqliteBlockingTransaction`, `SqliteBlockingPrepared`), for call sites without `async` |

## Files of earlier versions

Versions 0.1.2 to 0.4.1 had another engine, and it wrote files that SQLite, and this version, read
wrong. That concerns files with

- a `UNIQUE` over several columns in a `CREATE TABLE`, unless it names them in alphabetical order.
  Typical is `UNIQUE (zoom_level, tile_column, tile_row)` in the tile tables of a GeoPackage. A
  search by these columns finds nothing, or **another row**;
- a table whose name stands in quotes in its `CREATE TABLE`;
- values that are not of the type of their column, for example the number 5 in a `TEXT` column;
- `AUTOINCREMENT` (SQLite refuses every `INSERT` into such a table);
- a key over several columns in a table that got or lost a column with `ALTER TABLE` (SQLite refuses the whole file);
- indexes that ordinary changes have damaged, which can happen in any file with an index.

`SqliteConnection::open` looks at a file of these versions first. If it finds nothing, it opens the file as
any other. If it finds something, it ends with an error that says what, and **changes nothing**.
What to do then:

1. **Stop every program that uses the file, and make a copy** of it, and of a `-wal` next to it. The copy is the only
   way back. A program with an earlier version takes no lock, so the conversion cannot notice it. If a SQLite program or one
   with this version has the file open, the conversion ends with `database is locked` and changes nothing.
2. **Convert the file, once:**

   ```rust,no_run
   use oxisql_sqlite_compat::{check_file, upgrade_file, UpgradeOptions};

   fn main() -> Result<(), Box<dyn std::error::Error>> {
       println!("{}", check_file("app.db")?); // what is wrong; changes nothing
       upgrade_file("app.db", &UpgradeOptions::new())?; // puts it right: completely, or not at all
       Ok(())
   }
   ```

   A program can do the same whenever it opens a file: `SqliteConnection::open_with("app.db",
   OldFiles::Upgrade)`.
3. **Update every program that uses the file. Once it is converted, no program with OxiSQL 0.4.1 or
   older may open it again**: it would write it wrong once more, and that cannot always be seen
   afterwards.

What the conversion does, and what it asks for:

- All rows and definitions are kept, and all indexes are built anew. Values get the type of their column, as SQLite
  would have stored them: the number 5 in a `TEXT` column becomes the text `5`.
- **Nothing gets lost without your word.** A text in a column for numbers may read differently afterwards: `007`
  becomes 7. SQLite takes columns that are declared `STRING`, `DECIMAL` or `UUID` for such, too. `upgrade_file` ends
  with an error then; `UpgradeOptions::declare_text(table, column)` declares the column `TEXT` and keeps the values,
  `accept_losses()` lets them become numbers. `set_duplicates_aside()` moves rows that break a `UNIQUE` into the
  table `<table>_duplicates`.
- A table `WITHOUT ROWID` becomes an ordinary one with the same key, and `auto_vacuum` is switched off. Rows that an
  earlier version has let in against a `CHECK`, a `NOT NULL` or a foreign key stay as they are; `PRAGMA integrity_check` and
  `PRAGMA foreign_key_check` find them.
- It needs free space on the disk for two to three times the size of the file, and memory: 45 MB for a file of 10 MB, 218 MB for
  80 MB, at least 740 MB for 1 GB (measured there as resident memory, which can be too low).
  `UpgradeOptions::new().into_file("new.db")` writes a new file and leaves the old one as it is; it needs about the same.
- When the program or the machine stops in the middle of it, the old file is as it was, and files whose names end in
  `-oxisql-upgrade` and `-oxisql-upgrade-wal` can stay. The next attempt removes them and goes through.
- A definition that an earlier version has left unreadable is an error that names it; nothing is guessed.
- `ALTER TABLE … ADD COLUMN` and `DROP COLUMN` of earlier versions dropped `NOT NULL`, `CHECK`, `REFERENCES`, `COLLATE` and
  `AUTOINCREMENT` from the definition of the table, and `CREATE INDEX` dropped the `WHERE` of a partial index. Nothing in the
  file tells of them, so the conversion cannot put them back. The surest way: let your program make a new database with this
  version, compare the texts in `sqlite_schema`, and copy the rows of the converted file into the new one.

An image for `open_from_bytes` is converted in the memory, without asking, if nothing gets lost by that.

**What this version cannot see:** an earlier version that has only changed a file of another program, without making it
larger, has left no mark in it. Such a file opens without a question. `check_file` tells for any file whether it is sound.

## Files of SQLite

Files of SQLite are read and written in place, with these exceptions. All of them are errors that say why; none of
these files is changed.

**Files that are only read.** The file opens, and its ordinary tables are read as usual. Whatever would write ends with
`attempt to write a readonly database: OxiSQL only reads "app.db", because of …`. The ways out: write it with SQLite, or
`ATTACH` it to a new database and copy the rows with `INSERT INTO … SELECT`.

| … because of | Besides |
|---|---|
| `the virtual table "docs" (module fts5)`: full-text search, R-trees (many GeoPackages have one), and so on | A query on the virtual table itself: `no such module: fts5, which the virtual table "docs" needs` |
| `the table "pair" WITHOUT ROWID` | Such a table is read from its beginning to its end; its indexes are not used, and `INDEXED BY`, `REINDEX`, `PRAGMA index_list` and `integrity_check` say so. Two forms cannot be read at all: `OxiSQL cannot read the table "x" WITHOUT ROWID, because it has a generated column that is not STORED` and `… because its PRIMARY KEY has another COLLATE than the column` |
| `auto_vacuum` | Switch it off once with SQLite: `sqlite3 app.db "PRAGMA auto_vacuum = NONE; VACUUM;"` |

`VACUUM` ends with `OxiSQL cannot VACUUM a database with …; SQLite can`.

**Files that are not opened.**

| The file has | The error | What to do with SQLite |
|---|---|---|
| texts in UTF-16 | `Unsupported text encoding: UTF-16le. Only UTF-8 is supported.` | `sqlite3 old.db .dump \| sqlite3 new.db`; set `user_version` again if the program uses it |
| `DESC` in an index or a key, and an old schema format (SQLite itself does not heed the `DESC` there) | `OxiSQL cannot use "app.db": the index "i" has DESC, which SQLite does not heed in the old schema format of this file` | `VACUUM` |
| a `COLLATE` of its own in a column, a key or an index | `no such collation sequence: nordic` | make the table anew without it |
| a trigger that gives the table which it changes another name (`UPDATE u AS q SET …`) | `invalid trigger sql: CREATE TRIGGER …` | make the trigger anew without the `AS` |
| a table, view or index with the name `generate_series`, `json_each`, `json_tree` or `pragma_…` | `table json_each already exists`, `there is already a table named …` | another name |
| a column with a type that is written `STRUCT(…)` | `inline STRUCT/UNION column types are not supported` | another type |

A view of SQLite that has an `INSTEAD OF` trigger, or that names one of its columns twice, does not stop a file from
opening: `cannot modify v because it is a view, and OxiSQL does not run its INSTEAD OF trigger "g"`, and
`view 'v' could not be loaded`. `VACUUM` works when they have been dropped. Neither does a view, a trigger or a `CHECK` with a
function or a `COLLATE` that only another program has: whoever uses it gets `no such function: …` or
`no such collation sequence: …`, as in SQLite. `VACUUM` can end with the same error there, and `ALTER TABLE` can refuse to
rename something beside such a `COLLATE`; the program that has them can do both.

## Differences from SQLite

Compared with SQLite 3.54. `tests/known_differences.rs` holds most of them, with both answers, and
fails as soon as one of them has gone.

**Other answers**

- **A `REAL` that becomes a text has at most 15 digits**, in SQLite 17: `CAST(0.1 + 0.2 AS TEXT)` is `0.3`, and
  `1e15 || ''` is `1.0e+15`. So a `REAL` that is stored in a `TEXT` column can lose digits; a column that is declared `REAL`
  keeps them.
- `UNION`, `INTERSECT` and `EXCEPT` on a column with `COLLATE NOCASE` or `RTRIM` may show another one of several equal
  values. Without an `ORDER BY`, rows may come in another order.
- An `UPDATE` whose subquery reads the column that it changes, in other rows of the same table (`SET n = (SELECT sum(p.n) FROM t
  AS p WHERE p.g = t.g)`), sees some rows as they were and others as they are now, or all as they were. That depends on
  how the table is read, here as in SQLite, but the two may read it in different ways, and then the numbers differ. Write what you need into a
  temporary table first; then both give the same.
- A blob that becomes a text (`CAST`, `||`, `lower`, `trim`, `printf`, …) has U+FFFD in the place of bytes that are no UTF-8.
  `||` of two blobs is a blob, in SQLite a text.
- `sqlite_version()` is `3.50.4`. There are more functions than in SQLite, for example `generate_series`, `REGEXP`,
  `soundex` and `uuid4()`; a view, a `CHECK` or an index with one of them works only in OxiSQL.

**More than SQLite**

- `UPDATE` and `DELETE` with `LIMIT` (`UPDATE job SET … WHERE … RETURNING id ORDER BY due LIMIT 1`), which SQLite has only when it is
  built with `SQLITE_ENABLE_UPDATE_DELETE_LIMIT`. Not for a table that has a column called `_rowid_`.

**Queries that are errors**

- A subquery that reads a table of a `RIGHT JOIN` or `FULL JOIN` beside it. The error names two other forms: `b LEFT JOIN a`
  for `a RIGHT JOIN b`, or the join in a query of its own in the `FROM`.
- `GROUP BY` a column of the outer query within a subquery; `rowid` without the name of its table beside a subquery in the
  `FROM`; `(SELECT a, b …) IN (SELECT …)`; `x COLLATE …` alone as a condition.

**Definitions**

- **A new table `WITHOUT ROWID` becomes an ordinary one** with the same key, whose columns are `NOT NULL`. The clause is not in
  `sqlite_schema` then, `rowid` can be selected, `last_insert_rowid()` counts its rows, and SQLite reads it as an ordinary
  table, too. Without an `ORDER BY` the rows mostly come as they were inserted, not by the key, and an `UPDATE OR IGNORE` or
  `OR REPLACE` of several rows may keep another one of two rows that exclude each other.
- `COLLATE` knows `BINARY`, `NOCASE` and `RTRIM`. Another name is an error in every statement, in SQLite not before it is used.
- Not there: `CREATE VIRTUAL TABLE` with `fts5` or `rtree`, `INSTEAD OF` triggers, another name for the table that a trigger
  changes (`UPDATE u AS q SET …`), its database in the body of a `TEMP` trigger (`INSERT INTO temp.log …`), `ALTER TABLE` with `ALTER COLUMN`, `ADD CONSTRAINT` or `ADD CHECK`, a `CHECK` in a `STRICT`
  table that compares unlike types (`e TEXT CHECK (e <> 0)`), `VACUUM` of an attached database, `ATTACH` of a database with
  another page size than the main one.
- `ALTER TABLE … RENAME` ends with an error that names a view or a trigger in its way, if there is one with, for example,
  `IN (… EXCEPT …)`, a `NOT EXISTS` beside another subquery, or a join beside a comparison with a subquery. `RENAME COLUMN` and
  `DROP COLUMN` do the same for a trigger that names the column in a subquery or behind `ON CONFLICT`. `DROP` it, change the
  table, and `CREATE` it again.
- `sqlite_schema` shows a table as it was written. Indexes, views, triggers, and tables after a `RENAME` have a uniform
  text there.
- `PRAGMA table_info` shows defaults in that form, too (`(1 + 2)`), and no columns for a view that begins with `VALUES` or
  whose table is missing. A `TEMP` view keeps the columns that it had when it was made.
- A view whose table is gone is an error when it is read, not for `ALTER TABLE` or `table_info`.

**Pragmas**

- Without any effect: `auto_vacuum = …` and `schema_version = …`.
- Some settings have only one value here, and always answer with it: `analysis_limit`, `mmap_size`, `threads`,
  `recursive_triggers`, `secure_delete`, `read_uncommitted`, `soft_heap_limit` and `hard_heap_limit` with `0`,
  `journal_size_limit` with `-1`, and `locking_mode` with `exclusive`, see
  [Files that several programs use](#files-that-several-programs-use). `cache_size` is at least 200 pages, `synchronous` at
  most `2` (`FULL`).
- Errors: `case_sensitive_like`, `data_version`, switching on `recursive_triggers`, `secure_delete` or `writable_schema`, an
  `encoding` other than UTF-8, `key` (this version does not encrypt), and a word where a number belongs
  (`user_version = five`, in SQLite 0).

**Speed**

- A partial index (`CREATE INDEX … WHERE …`) is kept and enforced everywhere, but it helps only a query that says itself that
  the condition holds: by the same condition, or by a comparison (`email = $1` for `WHERE email IS NOT NULL`). It does not help
  through a view, in a trigger, with `a = 1 OR a = 2`, and in a query over several tables when the column stands there without
  its table (`email = author` instead of `u.email = n.author`). An index without `WHERE` helps in these cases.
- An index that gives only the first part of the order does not save the sorting: `WHERE tenant = $1 ORDER BY at, id LIMIT 10`
  with an index on `(tenant, at)` reads and sorts all rows of the tenant. With `(tenant, at, id)` it reads ten.
- A condition or an `ORDER BY` that is put on a view, a `WITH` or a subquery from outside does not go into it:
  `SELECT … FROM (SELECT … FROM job) WHERE owner = $1` reads all of `job`. Write the condition inside.
- `x NOT IN (SELECT …)` reads the inner query to its end first, also when no row outside is left to compare.
- `(SELECT count(*) FROM item WHERE item.job = job.id)` in a condition, or beside one, is mostly worked out for all jobs at once, in
  one pass over `item`. That is good when many jobs are asked for. For a few of them, `… WHERE item.job = job.id LIMIT 1 OFFSET 0)`
  gives the same answer and uses the index for each. The same holds for `avg`, `min`, `max` and `total`.
- `ANALYZE` helps the choice between several indexes. Within a transaction its numbers count as soon as that is over, in SQLite
  at once. They stay as they are when the table changes. Run it on filled
  tables, and again when they have grown much: with the numbers of a table that had one row then, or some, queries can read
  the whole table. There are no samples of single values (`sqlite_stat4`): a value that is rare counts as any other.

## Known limitations

| Limitation | Detail |
|------------|--------|
| **Date/time/UUID without a declared column type** | A column with no declared SQL type (or declared-type text that fails to parse) still returns the generic `Value::Text` / `Value::I64` / `Value::Blob` mapping — see [Type mapping](#type-mapping) above for the declared-type-aware richer mapping. |
| **Long statements** | A statement runs on the thread that polls it, up to its next row or its end. Long ones belong into `tokio::task::spawn_blocking`, with the `blocking` feature. |
| **Room for sorting** | `CREATE INDEX`, `REINDEX`, `VACUUM` and a large `ORDER BY` or `GROUP BY` can write files into the temporary directory of the system (`TMPDIR`), about as large as the sorted data: 143 MB for an index on 1,500,000 texts of 80 letters. Without room there the statement ends with an error, and the database stays as it was. |
| **A damaged file** | An error inside of the engine ends the statement, the connection, or all connections of the database, with an error that says so. This needs `panic = "unwind"` (the default). With `panic = "abort"`, and on wasm32, the program ends at that place. The file is then as after any other end of the program: it holds the last transaction completely, or not at all. |
| **Texts in UTF-8 only** | A database with texts in UTF-16 is not opened, and none is made. A single text in another encoding, as a program leaves that writes Latin-1, is an error where it is read or compared, also when a row comes into an index beside it; an earlier version handed out its bytes in a `String`. If all texts of the file are in Latin-1, `sqlite3 old.db .dump \| iconv -f LATIN1 -t UTF-8 \| sqlite3 new.db` makes a file that this version reads; else `UPDATE` the text with SQLite, or here after a `DROP INDEX` for each index on it. |

## Test coverage

Beside the tests of the interface, `tests/sqlite_answers.rs` compares about 200 questions and
changes with the answers of SQLite's own shell, which are written down in `tests/sqlite/`;
`tests/statements.rs` sends every kind of statement through every call;
`tests/faults_of_earlier_versions.rs` has a test for each fault of the versions before 0.4.2;
`tests/known_differences.rs` holds what is not as in SQLite;
`tests/many_changes.rs` makes thousands of changes in tables with indexes and compares every
index with a simple model; `tests/shared_connection.rs` and `tests/dropped_transaction.rs` use
one connection from many tasks.

## Connection pool via `SqliteCompatPool`

Use `oxisql_pool::sqlite_compat::SqliteCompatPool` (also aliased
`oxisql_pool::sqlite::SqlitePool`) for pooled access. See
[`oxisql-pool`](../oxisql-pool/README.md).

## See also

This crate is one of an 18-crate Pure-Rust workspace. See the
[workspace README](../../README.md).

## License

Apache-2.0 — Copyright © 2024–2026 COOLJAPAN OU (Team KitaSan).
