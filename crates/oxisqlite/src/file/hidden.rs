//! What stands in the schema of a file and would lead the engine astray.
//!
//! It has no modules for virtual tables. When one stands in the schema, it opens the database without any index, and every
//! change of a table after that leaves the indexes in the file behind. It has no way from an index to a row of a table
//! `WITHOUT ROWID` either: the columns that are not in the index come back as `NULL`. Only other programs write such files.
//! Neither does it keep the map right that a database with `auto_vacuum` has of its pages. Reading does not need it, but SQLite
//! moves pages by this map, and would lose rows with a wrong one.
//!
//! In files with an old schema format SQLite does not heed `DESC` in an index or a key. The engine does not look at the format.
//! Without any `DESC` in the schema the new format says the same: the engine is shown that one, and writes it.
//!
//! So the engine does not get to see these rows. While it reads the schema, their first word, such as `table` or `index`, is
//! shown to it in capitals, which it takes for something that it does not know and passes over. All that is left can be read
//! rightly: the other tables with all their indexes, and those `WITHOUT ROWID` by their key, but for [some](unreadable). Nothing
//! is written into such a file, and where an answer would lack what is hidden, there is an error instead (see `link/guard.rs`).

use super::definition::{Generated, Index, Part, Table};
use super::pages::Image;
use super::plan;
use super::survey::is_marked;
use super::tree::Walker;
use crate::sql::{Token, Tokens};

/// What the engine does not see in a database, and why nobody writes it for that reason.
#[derive(Debug, Default)]
pub(crate) struct Hidden {
    /// An earlier version of OxiSQL has written the file.
    pub(crate) marked: bool,
    /// The virtual tables, each with its module.
    virtual_tables: Vec<(String, String)>,
    without_rowid: Vec<String>,
    /// Those among them that cannot be read, each with the reason.
    unreadable: Vec<(String, &'static str)>,
    /// The indexes of those tables, without the one for the key: that is the table itself.
    indexes: Vec<String>,
    /// The database gets smaller by itself, with a map of its pages.
    auto_vacuum: bool,
    /// The head has an old schema format.
    old_format: bool,
    /// What has a `DESC` nevertheless, for a text.
    descending: Option<String>,
    /// Why the schema could not be read. If the engine cannot read it either, it says so itself.
    unread: Option<String>,
    words: Vec<Word>,
}

/// The first word of a row that the engine does not see.
#[derive(Debug, Clone, Copy)]
struct Word {
    in_log: bool,
    /// Where its page begins in the file or in the log.
    page: u64,
    /// Where it stands in the page.
    at: usize,
}

/// `table` and `index` have the same length, and of `trigger` this is enough.
const LENGTH: usize = 5;

/// The schema format of today, and where it stands in the head.
const FORMAT: u32 = 4;
const FORMAT_AT: usize = 44;

/// Where the head says that texts are in UTF-8. There is nothing before the first table, and earlier versions of OxiSQL left it so.
const ENCODING_AT: usize = 56;

/// Why the engine would read a table wrong.
pub(crate) fn unreadable(table: &Table) -> Option<&'static str> {
    if !table.without_rowid {
        return None;
    }
    let own = |part: &Part| {
        part.column()
            .is_some_and(|column| table.columns[column].collation == part.collation)
    };
    let mut key = table
        .keys
        .iter()
        .filter(|key| key.primary)
        .flat_map(|key| &key.parts);
    if !key.all(own) {
        return Some("its PRIMARY KEY has another COLLATE than the column");
    }
    // An index that the engine makes for one query takes such a column for empty.
    let mut columns = table.columns.iter();
    columns
        .any(|column| column.generated == Some(Generated::Virtual))
        .then_some("it has a generated column that is not STORED")
}

impl Hidden {
    pub(crate) fn of(image: &Image) -> Self {
        let mut hidden = Self {
            marked: is_marked(image),
            auto_vacuum: has_map(image),
            ..Self::default()
        };
        if let Err(error) = hidden.read(image) {
            hidden.words.clear();
            hidden.unread = Some(error);
        }
        hidden
    }

    fn read(&mut self, image: &Image) -> Result<(), String> {
        let mut rows = Vec::new();
        Walker::new(image).table(1, &mut |entry| {
            let row = plan::row(entry.payload)
                .ok_or_else(|| format!("row {} is damaged", entry.rowid))?;
            let (page, from) = entry.place;
            // The head of the entry comes before the first value, and says with its first byte how long it is.
            let at = from + usize::from(entry.payload.first().copied().unwrap_or_default());
            let (in_log, page) = image.place(page);
            rows.push((row, Word { in_log, page, at }));
            Ok(())
        })?;
        // Before the first table there is no format, and the engine writes the new one with that.
        let format = image.field(FORMAT_AT);
        self.old_format = format < FORMAT && (format > 0 || !rows.is_empty());
        if self.old_format {
            let rows = || rows.iter().map(|(row, _)| row);
            self.descending = rows()
                .find(|row| has_descending(row, rows()))
                .map(|row| format!("the {} \"{}\"", row.kind, row.name));
        }
        for (row, word) in rows.iter().filter(|(row, _)| row.kind == "table") {
            let sql = row.sql.as_deref().unwrap_or_default();
            if let (0, Some(module)) = (row.root, module(sql)) {
                self.virtual_tables.push((row.name.clone(), module));
                self.words.push(*word);
            } else if let Some(table) = Table::of(sql).filter(|table| table.without_rowid) {
                self.without_rowid.push(row.name.clone());
                if let Some(reason) = unreadable(&table) {
                    self.unreadable.push((row.name.clone(), reason));
                    self.words.push(*word);
                }
            }
        }
        for (row, word) in rows.iter().filter(|(row, _)| row.kind == "index") {
            if is_among(&self.without_rowid, &row.table) {
                self.indexes.push(row.name.clone());
                self.words.push(*word);
            }
        }
        for (row, word) in rows.iter().filter(|(row, _)| row.kind == "trigger") {
            if self
                .unreadable
                .iter()
                .any(|(table, _)| table.eq_ignore_ascii_case(&row.table))
            {
                self.words.push(*word);
            }
        }
        Ok(())
    }

    /// For a file of which not even the head can be read.
    pub(crate) fn unread(error: String) -> Self {
        Self {
            unread: Some(error),
            ..Self::default()
        }
    }

    /// The database can be read and written like any other.
    pub(crate) fn is_nothing(&self) -> bool {
        self.virtual_tables.is_empty()
            && self.without_rowid.is_empty()
            && !self.auto_vacuum
            && self.unread.is_none()
    }

    /// What keeps everybody from writing the database is gone when it has been converted.
    pub(crate) fn goes_with_conversion(&self) -> bool {
        !self.without_rowid.is_empty() || self.auto_vacuum
    }

    /// The engine would see something else if it read the schema once more.
    pub(crate) fn has_words(&self) -> bool {
        !self.words.is_empty()
    }

    pub(crate) fn has_without_rowid(&self) -> bool {
        !self.without_rowid.is_empty()
    }

    /// Changes what has been read from `pos` on in the file, or in its log, into what the engine is to see. It asks for a page
    /// in the log by itself; whoever reads the log in larger pieces wants to prove its sums.
    pub(crate) fn show(&self, in_log: bool, pos: u64, bytes: &mut [u8]) {
        for word in self
            .words
            .iter()
            .filter(|word| word.in_log == in_log && (!in_log || word.page == pos))
        {
            for i in 0..LENGTH {
                let place = (word.page + (word.at + i) as u64)
                    .checked_sub(pos)
                    .and_then(|i| usize::try_from(i).ok());
                if let Some(byte) = place.and_then(|i| bytes.get_mut(i)) {
                    byte.make_ascii_uppercase();
                }
            }
        }
    }

    /// Lets the engine see the schema format of today, whenever it reads the first page.
    pub(crate) fn show_format(&self, bytes: &mut [u8]) {
        if self.old_format && bytes.len() >= 100 && bytes.starts_with(b"SQLite format 3\0") {
            bytes[FORMAT_AT..FORMAT_AT + 4].copy_from_slice(&FORMAT.to_be_bytes());
            if bytes[ENCODING_AT..ENCODING_AT + 4] == [0; 4] {
                bytes[ENCODING_AT + 3] = 1;
            }
        }
    }

    /// What is in another order than its definition says, for a text.
    pub(crate) fn descending(&self) -> Option<&str> {
        self.descending.as_deref()
    }

    /// Why the engine would read and write the database wrong, and what to do.
    pub(crate) fn unusable(&self, path: &str) -> Option<String> {
        let what = self.descending()?;
        Some(format!(
            "OxiSQL cannot use \"{path}\": {what} has DESC, which SQLite does not heed in the old schema format of this file. \
             What to do: VACUUM it once with SQLite, which gives it the new one"
        ))
    }

    /// Why nobody writes this database, and what to do. `None`: everybody may.
    pub(crate) fn refusal(&self, path: &str) -> Option<String> {
        let begin =
            format!("attempt to write a readonly database: OxiSQL only reads \"{path}\", because");
        if let Some(error) = &self.unread {
            return Some(format!(
                "{begin} its schema is not as it should be: {error}"
            ));
        }
        let what = self.what()?;
        let copy = "ATTACH it to a new database and copy the rows there with INSERT INTO .. SELECT";
        let way = match (
            self.marked && self.virtual_tables.is_empty(),
            self.auto_vacuum,
        ) {
            (true, false) => "`upgrade_file` gives every table a rowid".to_owned(),
            (true, true) => "`upgrade_file` makes a database without it".to_owned(),
            (false, true) if self.virtual_tables.is_empty() && self.without_rowid.is_empty() => {
                format!("switch it off with SQLite (PRAGMA auto_vacuum = NONE, and then VACUUM), or {copy}")
            }
            _ => format!("write it with SQLite, or {copy}"),
        };
        Some(format!("{begin} of {what}. What to do: {way}"))
    }

    /// What is the reason, for a text.
    pub(crate) fn what(&self) -> Option<String> {
        const SOME: usize = 3;
        let list = |names: Vec<String>, kind: &str| {
            let more = match names.len().saturating_sub(SOME) {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            let some = names
                .iter()
                .take(SOME)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let kind = if names.len() == 1 {
                kind.to_owned()
            } else {
                format!("{kind}s")
            };
            (!names.is_empty()).then(|| format!("the {kind} {some}{more}"))
        };
        // A module keeps its data in tables of its own, whose names begin with that of the virtual table.
        let of_module = |name: &String| {
            let begins = |table: &str| {
                name.get(..table.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(table))
            };
            self.virtual_tables
                .iter()
                .any(|(table, _)| begins(table) && name[table.len()..].starts_with('_'))
        };
        let virtual_tables = self
            .virtual_tables
            .iter()
            .map(|(name, module)| format!("\"{name}\" (module {module})"));
        let without_rowid = self
            .without_rowid
            .iter()
            .filter(|name| !of_module(name))
            .map(|name| format!("\"{name}\""));
        let virtual_tables = list(virtual_tables.collect(), "virtual table");
        let without_rowid =
            list(without_rowid.collect(), "table").map(|tables| format!("{tables} WITHOUT ROWID"));
        let auto_vacuum = self.auto_vacuum.then(|| "auto_vacuum".to_owned());
        let all: Vec<String> = [virtual_tables, without_rowid, auto_vacuum]
            .into_iter()
            .flatten()
            .collect();
        (!all.is_empty()).then(|| all.join(" and "))
    }

    /// What to say to somebody who uses a table that is hidden. `None`: there is none of this name.
    pub(crate) fn no_table(&self, name: &str) -> Option<String> {
        if let Some((name, reason)) = self
            .unreadable
            .iter()
            .find(|(table, _)| table.eq_ignore_ascii_case(name))
        {
            return Some(format!("OxiSQL cannot read the table \"{name}\" WITHOUT ROWID, because {reason}; SQLite can"));
        }
        let (name, module) = self
            .virtual_tables
            .iter()
            .find(|(table, _)| table.eq_ignore_ascii_case(name))?;
        Some(format!(
            "no such module: {module}, which the virtual table \"{name}\" needs"
        ))
    }

    /// The names of the tables that are hidden, each with the error for those who use it.
    pub(crate) fn tables(&self) -> impl Iterator<Item = (&str, String)> {
        let unreadable = self.unreadable.iter().map(|(name, _)| name);
        let names = self
            .virtual_tables
            .iter()
            .map(|(name, _)| name)
            .chain(unreadable);
        names.filter_map(|name| Some((name.as_str(), self.no_table(name)?)))
    }

    /// The right words for an error of the engine, which has not found something that is there.
    pub(crate) fn explain(&self, error: &str) -> Option<String> {
        if let Some((_, index)) =
            error.split_once("INDEXED BY is not supported on WITHOUT ROWID tables: ")
        {
            let text = || {
                format!("OxiSQL reads a table WITHOUT ROWID without its indexes: INDEXED BY \"{index}\" is not possible")
            };
            return self.has_index(index).then(text);
        }
        let begins = [
            "no such table: ",
            "no such table or index: ",
            "No such table-valued function: ",
        ];
        let name = begins.iter().find_map(|begin| {
            let (_, name) = error.split_once(begin)?;
            Some(name.trim())
        })?;
        self.no_table(name)
            .or_else(|| self.no_table(name.split_once('.')?.1))
    }

    /// Whether the answer to a `PRAGMA` about the schema would be right. `None`: it is about everything, or about what is not
    /// known.
    pub(crate) fn may_ask(&self, pragma: &str, about: Option<&str>) -> Result<(), String> {
        let pragma = pragma.to_ascii_lowercase();
        let of_key = |name: &str| {
            let rest = name
                .get(..17)
                .filter(|start| start.eq_ignore_ascii_case("sqlite_autoindex_"))
                .map(|_| &name[17..]);
            rest.and_then(|rest| rest.rsplit_once('_'))
                .is_some_and(|(table, _)| is_among(&self.without_rowid, table))
        };
        match (pragma.as_str(), about) {
            ("table_info" | "table_xinfo" | "table_list", about) => {
                let error = match about {
                    Some(name) => self.no_table(name),
                    None => self.tables().next().map(|(_, error)| error),
                };
                error.map_or(Ok(()), Err)
            }
            ("index_list" | "index_info" | "index_xinfo", Some(name))
                if is_among(&self.without_rowid, name) || is_among(&self.indexes, name) || of_key(name) =>
            {
                Err(format!("OxiSQL cannot tell the indexes of a table WITHOUT ROWID: \"{name}\""))
            }
            ("index_list" | "index_info" | "index_xinfo", None) if self.has_indexes() => {
                Err(format!("OxiSQL cannot tell the indexes of tables WITHOUT ROWID: \"{}\"", self.indexes.join("\", \"")))
            }
            ("integrity_check" | "quick_check", _) if !self.indexes.is_empty() => Err(format!(
                "OxiSQL cannot check the indexes of tables WITHOUT ROWID here: \"{}\"; `check_file` does it",
                self.indexes.join("\", \"")
            )),
            _ => Ok(()),
        }
    }

    pub(crate) fn has_table(&self, name: &str) -> bool {
        self.no_table(name).is_some()
    }

    pub(crate) fn has_index(&self, name: &str) -> bool {
        is_among(&self.indexes, name)
    }

    /// The same if it is the name of the table.
    pub(crate) fn has_index_of(&self, name: &str) -> bool {
        self.has_index(name) || self.has_indexes() && is_among(&self.without_rowid, name)
    }

    pub(crate) fn has_indexes(&self) -> bool {
        !self.indexes.is_empty()
    }
}

/// A map of its pages stands in the database, for `auto_vacuum`.
pub(super) fn has_map(image: &Image) -> bool {
    image.field(52) != 0
}

/// There is a `DESC` in the definition of an index, or in a key of a table for which there is one.
fn has_descending<'r>(row: &plan::Row, mut rows: impl Iterator<Item = &'r plan::Row>) -> bool {
    let sql = row.sql.as_deref().unwrap_or_default();
    let parts = match row.kind.as_str() {
        "table" => {
            Table::of(sql).map(|table| table.keys.into_iter().flat_map(|key| key.parts).collect())
        }
        "index" if row.sql.is_some() => {
            let of = rows.find(|of| of.kind == "table" && of.name.eq_ignore_ascii_case(&row.table));
            let table = of.and_then(|of| Table::of(of.sql.as_deref()?));
            table
                .and_then(|table| Index::of(sql, &table.columns))
                .map(|index| index.parts)
        }
        _ => return false,
    };
    // Of a text that nobody understands only the word is known. A virtual table has no keys.
    let word = || {
        row.root != 0
            && Tokens::of(sql).any(
                |token| matches!(token, Token::Word(word) if word.eq_ignore_ascii_case("desc")),
            )
    };
    parts.map_or_else(word, |parts: Vec<Part>| {
        parts.iter().any(|part| part.descending)
    })
}

fn is_among(names: &[String], name: &str) -> bool {
    names.iter().any(|other| other.eq_ignore_ascii_case(name))
}

/// The module of a virtual table.
fn module(sql: &str) -> Option<String> {
    let mut tokens = Tokens::of(sql);
    let mut next = |word: &str| matches!(tokens.next(), Some(Token::Word(next)) if next.eq_ignore_ascii_case(word));
    if !next("create") || !next("virtual") {
        return None;
    }
    tokens
        .find(|token| matches!(token, Token::Word(word) if word.eq_ignore_ascii_case("using")))?;
    tokens.next()?.text()
}
