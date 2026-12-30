# oxisqlite

A SQLite-compatible database in Pure Rust with an asynchronous interface. This crate is the
layer between the storage engine [`turso_core`](https://crates.io/crates/turso_core) and the
OxiSQL backend [`oxisql-sqlite-compat`](../oxisql-sqlite-compat/README.md); most programs want
that one. The library is called `limbo`.

```toml
[dependencies]
oxisqlite = "0.4.3"
```

```rust
use limbo::Builder;

#[tokio::main]
async fn main() -> limbo::Result<()> {
    let database = Builder::new_local(":memory:").build().await?;
    let connection = database.connect()?;
    connection
        .execute("CREATE TABLE t(id INTEGER PRIMARY KEY, name TEXT)", ())
        .await?;
    connection
        .execute("INSERT INTO t(name) VALUES (?1)", ["Ada"])
        .await?;
    let mut rows = connection.query("SELECT name FROM t", ()).await?;
    while let Some(row) = rows.next().await? {
        println!("{:?}", row.get_value(0)?);
    }
    Ok(())
}
```

## What this crate adds to the engine

- **Interface:** `Builder`, `Database`, `Connection`, `Statement`, `Rows`, `Row`, `Value`, and
  parameters by position or by name (`params!`, `named_params!`, `params_from_iter`;
  `:name`, `@name`, `$name`, `#name`). The futures need no runtime.
- **`Database::open_from_bytes(bytes)`:** a database from an image in memory
  (`include_bytes!`, `VACUUM INTO`, `sqlite3_serialize()`), without a file: for WASI, browsers and
  read-only file systems. All connections of the `Database` share the image.
- **Files that others use, too:** locks between processes that SQLite programs understand; the
  table in the README of [`oxisql-sqlite-compat`](../oxisql-sqlite-compat/README.md#files-that-several-programs-use)
  says who can have a file open at the same time. A file in rollback mode stays in that mode, and
  a file that is only read is not changed. A file without permission to write can be read.
- **Files of earlier versions:** `check_file` says what is wrong in a database file, and
  `upgrade_file` converts one of OxiSQL 0.1.2 to 0.4.1. `Builder::old_files` decides what happens when
  a program opens such a file: an error (the default), or the conversion. See
  [Files of earlier versions](../oxisql-sqlite-compat/README.md#files-of-earlier-versions).
- **One connection, several users:** the open results of a connection are read to their end
  before another statement of it changes something.
- **Faults:** an error, not a panic, when the engine finds a damaged file or makes a mistake. What
  it might have left behind is never used again: depending on what it was doing, the statement, the
  connection or the database answers with this error from then on.
- **Large changes:** the page cache grows with the open transaction.
- **Queries:** some forms that the engine answers wrongly today are rewritten or refused. What is not as in SQLite
  stands in [Differences from SQLite](../oxisql-sqlite-compat/README.md#differences-from-sqlite), and which files of SQLite
  are only read, or not opened, in [Files of SQLite](../oxisql-sqlite-compat/README.md#files-of-sqlite).

A statement runs on the thread that polls it, up to its next row or its end. While another
connection has the write lock, `Connection` answers "database is locked" at once; the waiting is
done in `oxisql-sqlite-compat`.

## Features

| Feature | Effect |
|---------|--------|
| `load-extension` | `SELECT load_extension('…')` loads extensions of the engine from dynamic libraries |
| `index_experimental`, `native-io`, `io_uring` | none any more, kept for programs that name them |

## Pure Rust

No C: no C library, no C parser generator, no `cc` or `build.rs` that compiles C in the
dependencies. `CC=/usr/bin/false cargo build` succeeds.

## Origin and licence

Up to version 0.4.1 the engine was OxiSQL's own fork of
[limbo](https://github.com/tursodatabase/limbo) 0.0.22 (`oxisqlite-core` and its companions, still
in this repository, no longer used here). **Those versions can damage a database, lose rows and give
wrong answers**: see [Files of earlier versions](../oxisql-sqlite-compat/README.md#files-of-earlier-versions).
`turso_core` is a later state of the same project, [Turso Database](https://github.com/tursodatabase/turso)
(MIT). The interface of this crate comes from limbo's Rust binding (MIT). See
[`/NOTICE`](../../NOTICE).

Copyright © 2024–2026 COOLJAPAN OU (Team KitaSan). COOLJAPAN code is licensed
under **Apache-2.0**; upstream limbo code remains under MIT (see
[`/NOTICE`](../../NOTICE)).

Part of the [OxiSQL](../../README.md) workspace.
