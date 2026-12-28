//! Database files that others have written: SQLite, and OxiSQL 0.1.5 to 0.4.1. `data/origin.txt` says how they were made. The
//! expected answers are those of SQLite 3.54.

mod earlier_versions;
mod sqlite;

use limbo::{Builder, Connection, Database, OldFiles, Result, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// A copy of one of the files, and of the log next to it, in a directory of its own.
struct File {
    directory: tempfile::TempDir,
    name: &'static str,
    before: BTreeMap<String, Vec<u8>>,
}

impl File {
    fn copy(name: &'static str) -> Self {
        let directory = tempfile::tempdir().expect("a directory");
        for name in [name.to_owned(), format!("{name}-wal")] {
            let from = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/files/data")
                .join(&name);
            if from.exists() {
                std::fs::copy(from, directory.path().join(name)).expect("a copy");
            }
        }
        let before = contents(directory.path());
        Self {
            directory,
            name,
            before,
        }
    }

    /// A copy with other bytes from `at` on.
    fn copy_with(name: &'static str, at: usize, bytes: &[u8]) -> Self {
        let mut file = Self::copy(name);
        let mut all = std::fs::read(file.path()).expect("its bytes");
        all[at..at + bytes.len()].copy_from_slice(bytes);
        std::fs::write(file.path(), &all).expect("written");
        file.before = contents(file.directory.path());
        file
    }

    /// The path of a file in the directory.
    fn at(&self, name: &str) -> String {
        self.directory
            .path()
            .join(name)
            .to_str()
            .expect("a path in UTF-8")
            .to_owned()
    }

    fn path(&self) -> String {
        self.at(self.name)
    }

    async fn open(&self, what: OldFiles) -> Result<Database> {
        Builder::new_local(&self.path())
            .old_files(what)
            .build()
            .await
    }

    async fn connect(&self) -> Connection {
        let database = self.open(OldFiles::Refuse).await.expect("open");
        database.connect().expect("a connection")
    }

    /// No byte is another one, and no file has come or gone.
    fn is_untouched(&self) -> bool {
        contents(self.directory.path()) == self.before
    }

    /// The same for the file itself. An empty log beside it goes away with the last one who uses the file, as with SQLite.
    fn is_the_same_without_log(&self) -> bool {
        self.names() == [self.name]
            && std::fs::read(self.path()).expect("its bytes") == self.before[self.name]
    }

    fn names(&self) -> Vec<String> {
        contents(self.directory.path()).into_keys().collect()
    }
}

fn contents(directory: &Path) -> BTreeMap<String, Vec<u8>> {
    let files = std::fs::read_dir(directory).expect("a directory");
    let read = |entry: std::io::Result<std::fs::DirEntry>| {
        let entry = entry.expect("a file");
        let name = entry
            .file_name()
            .to_str()
            .expect("a name in UTF-8")
            .to_owned();
        (name, std::fs::read(entry.path()).expect("its bytes"))
    };
    files.map(read).collect()
}

/// The rows, with `|` between the columns and a blank between the rows, or the error.
async fn ask(conn: &Connection, sql: &str) -> String {
    match rows(conn, sql).await {
        Ok(rows) => rows.join(" "),
        Err(error) => error.to_string(),
    }
}

async fn rows(conn: &Connection, sql: &str) -> Result<Vec<String>> {
    let text = |value: Value| match value {
        Value::Null => "NULL".to_owned(),
        Value::Integer(number) => number.to_string(),
        Value::Real(number) => format!("{number:?}"),
        Value::Text(text) => text,
        Value::Blob(bytes) => format!("{bytes:x?}"),
    };
    let mut rows = conn.query(sql, ()).await?;
    let mut found = Vec::new();
    while let Some(row) = rows.next().await? {
        let values = (0..row.column_count())
            .map(|i| row.get_value(i).map(text))
            .collect::<Result<Vec<_>>>()?;
        found.push(values.join("|"));
    }
    Ok(found)
}

async fn run(conn: &Connection, sql: &str) {
    if let Err(error) = conn.execute(sql, ()).await {
        panic!("{sql}: {error}");
    }
}

/// The error of a statement that has to fail, through every call.
async fn refused(conn: &Connection, sql: &str) -> String {
    let error = match conn.execute(sql, ()).await {
        Ok(_) => panic!("{sql} succeeded"),
        Err(error) => error.to_string(),
    };
    assert_eq!(ask(conn, sql).await, error, "{sql}");
    error
}
