//! What a database is made of: the rows of `sqlite_schema`, put right where an earlier version of OxiSQL has left something in
//! them that SQLite cannot read, or reads as something else.

use super::definition::{self, bare_columns, Affinity, Column, Generated, Key, Part, Term};
use super::pages::{Image, PageSet};
use super::survey::is_marked;
use super::tree::Walker;
use super::values::{decode, stored, Raw, Stored};
use super::{Finding, Remedy};
use crate::sql::{quoted, Definition, Token, Tokens, What};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

/// A row of `sqlite_schema`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) table: String,
    pub(crate) root: u32,
    pub(crate) sql: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Index {
    pub(crate) name: String,
    /// `None`: it belongs to a `PRIMARY KEY` or a `UNIQUE` of the table.
    pub(crate) sql: Option<String>,
    pub(crate) unique: bool,
    pub(crate) parts: Vec<Part>,
    pub(crate) condition: Option<Range<usize>>,
    /// `None`: the file does not have it.
    pub(crate) root: Option<u32>,
}

#[derive(Debug)]
pub(crate) struct Table {
    pub(crate) name: String,
    pub(crate) sql: String,
    pub(crate) definition: definition::Table,
    /// `None`: the file does not have it.
    pub(crate) root: Option<u32>,
    /// Its place among the rows of the file. The last made is the largest.
    age: usize,
    /// `DROP TABLE` of earlier versions can have left it behind.
    pub(crate) perhaps_dropped: bool,
    pub(crate) indexes: Vec<Index>,
    /// The file has it `WITHOUT ROWID`, and the new one gets it with a rowid: the columns as they stand in an entry of the old.
    pub(crate) by_key: Option<Vec<usize>>,
}

/// What the database consists of, in the order in which it was made.
#[derive(Debug)]
pub(crate) enum Object {
    Table(Box<Table>),
    /// A view, a trigger or a virtual table: nothing but its row.
    Row(Row),
}

impl Index {
    /// The index that a table has by itself for this key.
    fn of_key(table: &str, number: u32, key: &Key, root: Option<u32>) -> Self {
        let name = format!("sqlite_autoindex_{table}_{number}");
        Self {
            name,
            sql: None,
            unique: true,
            parts: key.parts.clone(),
            condition: None,
            root,
        }
    }
}

impl Table {
    /// A table that the file does not have.
    pub(crate) fn new(name: String, sql: String, definition: definition::Table) -> Self {
        let (indexes, by_key) = (Vec::new(), None);
        Self {
            name,
            sql,
            definition,
            root: None,
            age: usize::MAX,
            perhaps_dropped: false,
            indexes,
            by_key,
        }
    }

    /// Plans an ordinary table for one `WITHOUT ROWID`, whose rows the engine cannot change: it takes the same rows, and has an
    /// index for its key. `None`: that cannot be done.
    pub(crate) fn give_rowid(&mut self) -> Option<()> {
        let sql = self.definition.with_rowid(&self.sql)?;
        let definition = definition::Table::of(&sql)?;
        let own = (1..)
            .zip(&definition.keys)
            .map(|(number, key)| Index::of_key(&self.name, number, key, None));
        let mut indexes: Vec<Index> = own.collect();
        indexes.extend(self.indexes.drain(..).filter(|index| index.sql.is_some()));
        self.by_key = Some(self.layout());
        (self.sql, self.definition, self.indexes) = (sql, definition, indexes);
        Some(())
    }

    /// Which column stands at which place of an entry. What is computed at every reading stands nowhere.
    pub(crate) fn layout(&self) -> Vec<usize> {
        let columns = &self.definition.columns;
        let mut layout = Vec::with_capacity(columns.len());
        for column in self.key().iter().filter_map(Part::column) {
            if !layout.contains(&column) {
                layout.push(column);
            }
        }
        let first = layout.clone();
        let stands = |column: &usize| {
            columns[*column].generated != Some(Generated::Virtual) && !first.contains(column)
        };
        layout.extend((0..columns.len()).filter(stands));
        layout
    }

    /// The columns by which a table `WITHOUT ROWID` is ordered; nothing for any other.
    pub(crate) fn key(&self) -> &[Part] {
        let key = self
            .definition
            .keys
            .iter()
            .find(|key| key.primary && self.definition.without_rowid);
        key.map_or(&[], |key| key.parts.as_slice())
    }

    /// What an entry of an index has behind its own columns to find the row, besides the rowid.
    pub(crate) fn tail(&self, index: &Index) -> Vec<Part> {
        let there = |part: &Part| {
            index
                .parts
                .iter()
                .any(|own| own.term == part.term && own.collation == part.collation)
        };
        self.key()
            .iter()
            .filter(|part| !there(part))
            .cloned()
            .collect()
    }

    /// The place of a column in the table's list.
    pub(crate) fn column(&self, name: &str) -> Option<usize> {
        self.definition
            .columns
            .iter()
            .position(|column| column.name.eq_ignore_ascii_case(name))
    }
}

/// The row of the schema in this entry. `None`: it is damaged.
pub(crate) fn row(entry: &[u8]) -> Option<Row> {
    let mut values = Vec::new();
    decode(entry, &mut values)?;
    let text = |value: &Raw| match value {
        Raw::Text(bytes) => String::from_utf8(bytes.to_vec()).ok(),
        _ => None,
    };
    let [kind, name, table, root, sql] = values.as_slice() else {
        return None;
    };
    let root = match root {
        Raw::Integer(root) => u32::try_from(*root).ok()?,
        _ => 0,
    };
    Some(Row {
        kind: text(kind)?,
        name: text(name)?,
        table: text(table)?,
        root,
        sql: text(sql),
    })
}

/// Reads the rows of the schema in their order.
pub(crate) fn rows(walker: &mut Walker) -> Result<Vec<Row>, String> {
    let mut rows = Vec::new();
    let shape = walker.table(1, &mut |entry| {
        rows.push(row(entry.payload).ok_or_else(|| format!("row {} is damaged", entry.rowid))?);
        Ok(())
    })?;
    match (shape.flaw, shape.unordered) {
        (Some(flaw), _) => Err(flaw),
        (None, true) => Err("its rows are not in order".to_owned()),
        _ => Ok(rows),
    }
}

/// What [`Planner::plan`] works with.
pub(crate) struct Planner<'a> {
    pub(crate) image: &'a Image<'a>,
    /// The pages that are free.
    pub(crate) free: &'a PageSet,
    /// The columns that are to be declared TEXT, with their tables.
    pub(crate) declare_text: &'a [(String, String)],
    pub(crate) findings: &'a mut Vec<Finding>,
}

/// The rows of the indexes that a table has by itself, by their number.
type Automatic<'r> = BTreeMap<u32, &'r Row>;

/// Whether the indexes of a table without a key in any row are those that SQLite makes, and not of an earlier version.
/// Where both could have made them (some `UNIQUE`s are over the same columns) nothing in the file tells who it was. The key counts
/// as the rowid then: the other way a table of an earlier version would lose its keys, and this way one of SQLite, in which nobody
/// has given any, gets those that the earlier version has always shown.
fn is_of_sqlite(definition: &definition::Table, indexes: &Automatic) -> bool {
    let uniques = &definition.uniques;
    indexes.len() == definition.keys.len()
        && !(uniques.different..=uniques.all).contains(&indexes.len())
}

impl Planner<'_> {
    fn find(&mut self, table: Option<&str>, remedy: Remedy, text: String) {
        self.findings.push(Finding {
            table: table.map(str::to_owned),
            text,
            remedy,
        });
    }

    /// Makes out of the rows of the file what they should be.
    pub(crate) fn plan(&mut self, rows: Vec<Row>) -> Vec<Object> {
        let dropped = self.dropped(&rows);
        let mut objects = Vec::new();
        // The tables by the name in their row, which is how the rows of their indexes call them, and by the right one.
        let mut places: HashMap<String, usize> = HashMap::new();
        for (age, row) in rows.iter().enumerate() {
            if row.kind != "table" || dropped[age] || is_virtual(row) {
                continue;
            }
            if let Some(table) = self.table(row, age) {
                let place = objects.len();
                let taken = places.insert(table.name.to_ascii_lowercase(), place);
                places.insert(row.name.to_ascii_lowercase(), place);
                if taken.is_some_and(|other| other != place) {
                    self.find(
                        Some(&table.name),
                        Remedy::Rescue,
                        "there are two tables with this name".to_owned(),
                    );
                }
                objects.push((age, Object::Table(Box::new(table))));
            }
        }
        let mut automatic: HashMap<usize, Automatic> = HashMap::new();
        let mut explicit: HashMap<usize, Vec<&Row>> = HashMap::new();
        for (age, row) in rows.iter().enumerate() {
            let owner = |name: &str| places.get(&name.to_ascii_lowercase()).copied();
            match row.kind.as_str() {
                "table" if is_virtual(row) => objects.push((age, Object::Row(self.named(row)))),
                "view" => objects.push((age, Object::Row(self.named(row)))),
                "trigger" => {
                    let on = Definition::of(row.sql.as_deref().unwrap_or_default());
                    let on = on
                        .and_then(|definition| definition.table)
                        .and_then(Token::text);
                    let is_view = |name: &str| {
                        rows.iter().any(|row| {
                            row.kind == "view" && right_name(row).eq_ignore_ascii_case(name)
                        })
                    };
                    // By the right name: a table that was renamed is still entered under the old one.
                    let is_table = |name: &str| {
                        objects.iter().any(|(_, object)| {
                            matches!(object, Object::Table(table) if table.name.eq_ignore_ascii_case(name))
                        })
                    };
                    let row = match on {
                        Some(on) if !is_table(&on) && !is_view(&on) => {
                            let now = owner(&row.table).and_then(|place| objects.get(place));
                            let now = now.and_then(|(_, object)| match object {
                                Object::Table(table) => Some(table.name.clone()),
                                Object::Row(_) => None,
                            });
                            self.trigger_without_table(row, &on, now.as_deref())
                        }
                        _ => Some(self.named(row)),
                    };
                    objects.extend(row.map(|row| (age, Object::Row(row))));
                }
                "index" => match (owner(&row.table), &row.sql) {
                    (Some(_), None) if dropped[age] => {}
                    (Some(owner), None) => {
                        let number = row
                            .name
                            .rsplit('_')
                            .next()
                            .and_then(|number| number.parse().ok());
                        automatic
                            .entry(owner)
                            .or_default()
                            .insert(number.unwrap_or(0), row);
                    }
                    (Some(_), Some(_)) if dropped[age] => {
                        let text = format!(
                            "the index {} was dropped, and its entry in the schema has stayed",
                            row.name
                        );
                        self.find(Some(&row.table), Remedy::Upgrade, text);
                    }
                    (Some(owner), Some(_)) => explicit.entry(owner).or_default().push(row),
                    (None, _) if self.is_of_dropped(row, &rows, &dropped) => {}
                    (None, _) => {
                        let text = format!("the index {} belongs to no table", row.name);
                        self.find(None, Remedy::Upgrade, text);
                    }
                },
                "table" => {}
                kind => {
                    let text = format!(
                        "the schema has an entry {} of the unknown kind {kind}",
                        row.name
                    );
                    self.find(None, Remedy::Rescue, text);
                }
            }
        }
        for (place, (_, object)) in objects.iter_mut().enumerate() {
            if let Object::Table(table) = object {
                self.automatic(table, &automatic.remove(&place).unwrap_or_default());
                self.explicit(table, &explicit.remove(&place).unwrap_or_default());
            }
        }
        self.sequence(&mut objects);
        objects.sort_by_key(|(age, _)| *age);
        objects.into_iter().map(|(_, object)| object).collect()
    }

    /// Which rows belong to something that was dropped: `DROP TABLE` of earlier versions gives the pages away, and leaves the
    /// rows if the name has capitals or was created in quotes.
    fn dropped(&mut self, rows: &[Row]) -> Vec<bool> {
        let mut owners = HashMap::new();
        let mut dropped = vec![false; rows.len()];
        for (age, row) in rows
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, row)| row.root != 0)
        {
            // What was made later has got the pages.
            let given_away = owners.insert(row.root, age).is_some();
            dropped[age] = given_away || self.free.contains(row.root);
        }
        for (age, row) in rows.iter().enumerate() {
            if !dropped[age] || row.kind != "table" {
                continue;
            }
            let name = right_name(row);
            if is_missed_by_drop(&row.name) {
                let text = "it was dropped, and its entry in the schema has stayed".to_owned();
                self.find(Some(&name), Remedy::Upgrade, text);
            } else {
                let text = "its first page is free, or belongs to something that was made later"
                    .to_owned();
                self.find(Some(&name), Remedy::Rescue, text);
            }
        }
        dropped
    }

    /// The row of an index whose table was dropped, too.
    fn is_of_dropped(&self, index: &Row, rows: &[Row], dropped: &[bool]) -> bool {
        let same = |(row, dropped): (&Row, &bool)| {
            *dropped && row.kind == "table" && row.name.eq_ignore_ascii_case(&index.table)
        };
        rows.iter().zip(dropped).any(same)
    }

    /// A view, a trigger or a virtual table with the names from its definition.
    fn named(&mut self, row: &Row) -> Row {
        let mut new = row.clone();
        let text = row.sql.as_deref().unwrap_or_default();
        let Some(definition) = Definition::of(text) else {
            self.find(
                None,
                Remedy::Rescue,
                format!(
                    "the {} {} has a definition that cannot be read",
                    row.kind, row.name
                ),
            );
            return new;
        };
        if let Some(name) = definition.name.text() {
            new.name = name;
        }
        new.table = match definition.table.and_then(Token::text) {
            Some(table) => table,
            None => new.name.clone(),
        };
        self.renamed(None, row, &new.name, &new.table);
        if !is_virtual(row) && !is_readable(text) {
            let text = format!(
                "the {} {} uses something that OxiSQL cannot read; it stays as it is",
                row.kind, new.name
            );
            self.find(None, Remedy::NotNeeded, text);
        }
        new
    }

    /// A trigger on a table that is not there. Earlier versions left its text as it was when the table got another name, and the
    /// whole trigger when a table with capitals was dropped. It has done nothing since then, and SQLite refuses the whole file.
    fn trigger_without_table(&mut self, row: &Row, on: &str, now: Option<&str>) -> Option<Row> {
        let Some(now) = now else {
            let text = format!("the trigger {} belongs to the table {on}, which was dropped, and its entry in the schema has stayed", row.name);
            self.find(None, Remedy::Upgrade, text);
            return None;
        };
        let sql = row.sql.as_deref().unwrap_or_default();
        let table = Definition::of(sql).and_then(|definition| definition.table)?;
        let new = match table {
            Token::Word(_) => table.replaced(sql, &quoted(now)),
            _ => table.replaced(sql, now),
        }?;
        let text = format!("the trigger {} is for the table {on}, which was renamed to {now}, and has done nothing since then; its definition becomes {new}", row.name);
        self.find(None, Remedy::Upgrade, text);
        Some(self.named(&Row {
            sql: Some(new),
            table: now.to_owned(),
            ..row.clone()
        }))
    }

    /// Says that a row gets other names. A difference in capitals matters only for SQLite, when it drops or renames.
    fn renamed(&mut self, table: Option<&str>, row: &Row, name: &str, on: &str) {
        if row.name == name && row.table == on {
            return;
        }
        let only_capitals =
            row.name.eq_ignore_ascii_case(name) && row.table.eq_ignore_ascii_case(on);
        let (remedy, text) = match only_capitals {
            true => (
                Remedy::NotNeeded,
                format!(
                    "the {} {name} is entered with other capitals than SQLite writes",
                    row.kind
                ),
            ),
            false => {
                let entered = if row.name == name {
                    &row.table
                } else {
                    &row.name
                };
                (
                    Remedy::Upgrade,
                    format!(
                        "the {} {name} is entered under the name {entered}",
                        row.kind
                    ),
                )
            }
        };
        self.find(table, remedy, text);
    }

    fn table(&mut self, row: &Row, age: usize) -> Option<Table> {
        let mut name = right_name(row);
        let mut sql = row.sql.clone().unwrap_or_default();
        self.renamed(Some(&name), row, &name, &name);
        // `ADD COLUMN` and `DROP COLUMN` of earlier versions wrote the text anew, with small letters. The row has kept the name.
        if row.name != name && row.name.to_ascii_lowercase() == name {
            let written = Definition::of(&sql)
                .and_then(|definition| definition.name.replaced(&sql, &row.name));
            if let Some(written) = written.filter(|sql| {
                Definition::of(sql).and_then(|d| d.name.text()).as_ref() == Some(&row.name)
            }) {
                (name, sql) = (row.name.clone(), written);
            }
        }
        if let Some(new) = definition::Table::with_one_key(&sql) {
            let text = format!("its definition has more than one PRIMARY KEY, so SQLite cannot read it; it becomes {new}");
            self.find(Some(&name), Remedy::Upgrade, text);
            sql = new;
        }
        for (_, column) in self
            .declare_text
            .iter()
            .filter(|(table, _)| table.eq_ignore_ascii_case(&name))
        {
            let changed = definition::Table::of(&sql).and_then(|definition| {
                let place = definition
                    .columns
                    .iter()
                    .position(|c| c.name.eq_ignore_ascii_case(column))?;
                definition.with_type(&sql, place, "TEXT")
            });
            sql = changed.unwrap_or(sql);
        }
        if let Some(new) =
            definition::Table::of(&sql).and_then(|definition| definition.with_comma(&sql))
        {
            let text =
                format!("its definition lacks a comma, so SQLite cannot read it; it becomes {new}");
            self.find(Some(&name), Remedy::Upgrade, text);
            sql = new;
        }
        // `ADD COLUMN` and `DROP COLUMN` left out the option, too. The pages of such a table are those of an index.
        let is_index = self
            .image
            .page(row.root)
            .is_ok_and(|page| matches!(page.first(), Some(2 | 10)));
        let has_rowid =
            |table: definition::Table| !table.without_rowid && !table.primary_key().is_empty();
        if is_index && definition::Table::of(&sql).is_some_and(has_rowid) {
            sql.push_str(" WITHOUT ROWID");
            let text =
                "its definition lacks WITHOUT ROWID, and its pages are those of such a table"
                    .to_owned();
            self.find(Some(&name), Remedy::Upgrade, text);
        }
        let Some(definition) = definition::Table::of(&sql).filter(|_| is_readable(&sql)) else {
            self.find(
                Some(&name),
                Remedy::Rescue,
                format!("its definition cannot be read: {sql}"),
            );
            return None;
        };
        Some(Table {
            perhaps_dropped: is_missed_by_drop(&row.name),
            name,
            sql,
            definition,
            root: Some(row.root),
            age,
            indexes: Vec::new(),
            by_key: None,
        })
    }

    /// The indexes that a table has by itself, and what earlier versions understood under `INTEGER PRIMARY KEY`.
    fn automatic(&mut self, table: &mut Table, there: &Automatic) {
        self.key_as_it_was_meant(table, there);
        let table_name = table.name.clone();
        let mut left = there.clone();
        for (number, key) in (1..).zip(&table.definition.keys) {
            if table.definition.without_rowid && key.primary {
                continue; // the table itself
            }
            let row = left.remove(&number);
            let index = Index::of_key(&table_name, number, key, row.map(|row| row.root));
            let name = &index.name;
            match row {
                // Names that differ as the table's own do have been spoken of with the table.
                Some(row)
                    if row.name.eq_ignore_ascii_case(&format!(
                        "sqlite_autoindex_{}_{number}",
                        row.table
                    )) => {}
                Some(row) => self.renamed(Some(&table_name), row, name, &table_name),
                None => self.find(
                    Some(&table_name),
                    Remedy::Upgrade,
                    format!("the index {name} is missing"),
                ),
            }
            table.indexes.push(index);
        }
        for row in left.into_values() {
            let text = format!(
                "the index {} belongs to nothing in the definition",
                row.name
            );
            self.find(Some(&table_name), Remedy::Upgrade, text);
        }
    }

    /// `INTEGER PRIMARY KEY DESC` and `INTEGER(5) PRIMARY KEY` are other names of the rowid for earlier versions, and an
    /// ordinary column for SQLite. `"INTEGER" PRIMARY KEY` is the other way round. The rows tell who has made the table, and
    /// where they have no key, the indexes do.
    fn key_as_it_was_meant(&mut self, table: &mut Table, indexes: &Automatic) {
        let there = indexes.len();
        let definition = &table.definition;
        let Some(column) = definition
            .integer_key
            .or(definition.rowid)
            .filter(|_| !definition.without_rowid)
        else {
            return;
        };
        let wanted = definition.keys.len();
        let is_rowid = definition.rowid == Some(column);
        if is_rowid
            && !definition
                .declared(&table.sql, column)
                .trim_start()
                .starts_with(['"', '\'', '`', '['])
        {
            return; // another name of the rowid for everybody
        }
        // The number of the indexes fits what SQLite makes. That is not enough if the key has a `UNIQUE` besides.
        let fits = if is_rowid {
            there <= wanted
        } else {
            there >= wanted
        };
        if fits && (is_rowid || !is_marked(self.image)) {
            return;
        }
        let name = definition.columns[column].name.clone();
        let (mut given, mut empty) = (0u64, 0u64);
        let place = table.layout().iter().position(|c| *c == column);
        let read = Walker::new(self.image).table(table.root.unwrap_or_default(), &mut |entry| {
            let mut values = Vec::new();
            decode(entry.payload, &mut values).ok_or("a row is damaged")?;
            match place.and_then(|place| values.get(place)) {
                None | Some(Raw::Null) => empty += 1,
                Some(_) => given += 1,
            }
            Ok(())
        });
        if read.is_err() {
            return; // the survey reads it once more and says what is wrong
        }
        let changed = match (is_rowid, given, empty) {
            (true, 0, 0) => return,
            (true, _, _) => definition.with_type(&table.sql, column, "INT"),
            (false, 1.., 0) if fits => return,
            (false, 0, _) if is_of_sqlite(definition, indexes) => {
                let text = format!("the key {name} has no value in any row; SQLite has made the table, so it stays as it is");
                self.find(Some(&table.name), Remedy::NotNeeded, text);
                return;
            }
            (false, 0, _) => {
                let mut sql = Some(table.sql.clone());
                if definition.declared(&table.sql, column).trim().len() != "integer".len() {
                    sql = definition.with_type(&table.sql, column, "INTEGER");
                }
                sql.map(|sql| {
                    let again = definition::Table::of(&sql);
                    again
                        .and_then(|definition| definition.without_descending(&sql, column))
                        .unwrap_or(sql)
                })
            }
            _ => None,
        };
        let new = changed.and_then(|sql| Some((definition::Table::of(&sql)?, sql)));
        match new.filter(|(definition, _)| {
            (definition.rowid == Some(column)) != is_rowid
                && (!is_rowid || definition.keys.len() == there)
        }) {
            Some((definition, sql)) => {
                let text = match is_rowid {
                    true => format!("the values of the key {name} are not in the rowid, where SQLite looks for them"),
                    false => format!("the values of the key {name} are in the rowid, where SQLite does not look for them"),
                };
                self.find(
                    Some(&table.name),
                    Remedy::Upgrade,
                    format!("{text}; the definition becomes {sql}"),
                );
                (table.definition, table.sql) = (definition, sql);
            }
            None => {
                let text = format!("the key {name} has been written in two ways, and nothing tells which is the right one");
                self.find(Some(&table.name), Remedy::Rescue, text);
            }
        }
    }

    fn explicit(&mut self, table: &mut Table, rows: &[&Row]) {
        for row in rows {
            let mut sql = row.sql.clone().unwrap_or_default();
            match Unquoted::of(table, row, &sql) {
                Unquoted::Right => {}
                Unquoted::Failed => {
                    let text = format!(
                        "the index {} could not be made, and its entry in the schema has stayed",
                        row.name
                    );
                    self.find(Some(&table.name), Remedy::Upgrade, text);
                    continue;
                }
                Unquoted::Misread(new) => {
                    let text = format!("the index {} has names without the quotes that they need; its definition becomes {new}", row.name);
                    self.find(Some(&table.name), Remedy::Upgrade, text);
                    sql = new;
                }
            }
            let index = definition::Index::of(&sql, &table.definition.columns);
            let index = index.filter(|index| {
                is_readable(&sql) && index.parts.iter().all(|part| can_be_computed(part, &sql))
            });
            let (Some(index), Some(Definition { name, .. })) = (index, Definition::of(&sql)) else {
                let text = format!(
                    "the index {} has a definition that does not fit the table: {sql}",
                    row.name
                );
                self.find(Some(&table.name), Remedy::Rescue, text);
                continue;
            };
            let name = name.text().unwrap_or_default();
            self.renamed(Some(&table.name), row, &name, &table.name);
            if table
                .indexes
                .iter()
                .any(|other| other.name.eq_ignore_ascii_case(&name))
            {
                self.find(
                    Some(&table.name),
                    Remedy::Rescue,
                    format!("there are two indexes {name}"),
                );
            }
            let definition::Index {
                unique,
                parts,
                condition,
            } = index;
            table.indexes.push(Index {
                name,
                sql: Some(sql),
                unique,
                parts,
                condition,
                root: Some(row.root),
            });
        }
    }

    /// Earlier versions never made `sqlite_sequence`, without which nobody else can write into a table with AUTOINCREMENT.
    fn sequence(&mut self, objects: &mut Vec<(usize, Object)>) {
        let tables = || {
            objects.iter().filter_map(|(_, object)| match object {
                Object::Table(table) => Some(table),
                Object::Row(_) => None,
            })
        };
        let mut counting = tables()
            .filter(|table| table.definition.autoincrement)
            .map(|table| table.name.clone());
        let (first, others) = (counting.next(), counting.count());
        if tables().any(|table| table.name.eq_ignore_ascii_case("sqlite_sequence")) {
            return;
        }
        let (Some(first), sql) = (first, "CREATE TABLE sqlite_sequence(name,seq)") else {
            return;
        };
        let more = if others > 0 {
            format!("; so do {others} more tables")
        } else {
            String::new()
        };
        let text = format!("it has AUTOINCREMENT, and the table sqlite_sequence is missing{more}");
        self.find(Some(&first), Remedy::Upgrade, text);
        if let Some(definition) = definition::Table::of(sql) {
            let table = Table::new("sqlite_sequence".to_owned(), sql.to_owned(), definition);
            objects.push((table.age, Object::Table(Box::new(table))));
        }
    }
}

/// What has become of an index of earlier versions, which wrote its definition without any quotes.
enum Unquoted {
    /// No name in it needs any.
    Right,
    /// `CREATE INDEX` could not read its own text and ended with an error, but the row was written. Nobody has used it since.
    Failed,
    /// It could read it, and has kept up the index, while the text says something else. This is what it should say.
    Misread(String),
}

impl Unquoted {
    fn of(table: &Table, row: &Row, sql: &str) -> Self {
        let Some(columns) = bare_columns(sql, &row.name, &row.table) else {
            return Unquoted::Right;
        };
        // Everything in front of the columns.
        let head = &sql[..sql.len() - columns.len() - 1];
        let columns: Vec<(&str, &str)> = columns
            .split(", ")
            .map(|column| {
                let name = column
                    .strip_suffix(" DESC")
                    .or(column.strip_suffix(" ASC"))
                    .unwrap_or(column);
                (name, &column[name.len()..])
            })
            .collect();
        let known: Option<Vec<usize>> = columns
            .iter()
            .map(|(name, _)| table.column(&name.replace("\"\"", "\"")))
            .collect();
        let Some(known) = known else {
            return Unquoted::Right; // it is not one of theirs
        };
        let says = Definition::of(sql);
        let on = says
            .as_ref()
            .and_then(|definition| definition.table)
            .and_then(Token::text);
        let on_table = on.is_some_and(|on| on.eq_ignore_ascii_case(&row.table));
        // A parameter was a name like any other.
        let names: Vec<String> = columns
            .iter()
            .map(|(name, _)| name.replace(['$', '@', ':', '?', '#'], "_"))
            .collect();
        let readable = is_readable(&format!("{head}{})", names.join(", ")));
        let names = columns.iter().all(|(name, _)| was_a_name(name));
        if !on_table
            || !readable
            || !names
            || row.name.contains('\'')
            || [&row.name, &row.table].iter().any(|n| was_refused(n))
        {
            return Unquoted::Failed;
        }
        let name = says.and_then(|definition| definition.name.text());
        let index =
            definition::Index::of(sql, &table.definition.columns).filter(|_| is_readable(sql));
        let says_so = |index: definition::Index| {
            index
                .parts
                .iter()
                .map(Part::column)
                .eq(known.iter().copied().map(Some))
        };
        if name.is_some_and(|name| name.eq_ignore_ascii_case(&row.name))
            && index.is_some_and(says_so)
        {
            return Unquoted::Right;
        }
        let parts = known.iter().zip(&columns);
        let parts = parts.map(|(column, (_, order))| {
            format!("{}{order}", quoted(&table.definition.columns[*column].name))
        });
        let parts: Vec<String> = parts.collect();
        let unique = if sql.starts_with("CREATE UNIQUE ") {
            "UNIQUE "
        } else {
            ""
        };
        Unquoted::Misread(format!(
            "CREATE {unique}INDEX {} ON {} ({})",
            quoted(&row.name),
            quoted(&table.name),
            parts.join(", ")
        ))
    }
}

/// Earlier versions found a column by the whole text that stands in the place of its name, as long as it was a name with dots, a
/// value, a parameter or something in brackets. With an operator or a call it was an error.
fn was_a_name(text: &str) -> bool {
    if was_refused(text) || text.eq_ignore_ascii_case("default") {
        return false;
    }
    let mut before = None;
    Tokens::of(text).all(|token| {
        let fits = match token {
            Token::Sign('(') => !matches!(before, Some(Token::Word(_))),
            Token::Sign('@' | ':' | '?' | '#') => before.is_none(),
            Token::Sign(sign) => matches!(sign, '.' | ')'),
            _ => true,
        };
        before = Some(token);
        fits
    })
}

/// Earlier versions did not take these words for names, today's engine does.
fn was_refused(word: &str) -> bool {
    ["except", "intersect", "union"]
        .iter()
        .any(|refused| word.eq_ignore_ascii_case(refused))
}

/// The engine can read the text.
fn is_readable(sql: &str) -> bool {
    matches!(crate::dialect::parse(sql), Ok((Some(_), _)))
}

fn is_virtual(row: &Row) -> bool {
    let mut words = Tokens::of(row.sql.as_deref().unwrap_or_default());
    words.nth(1).is_some_and(
        |word| matches!(word, Token::Word(word) if word.eq_ignore_ascii_case("virtual")),
    )
}

/// The name of a table in its definition. Earlier versions wrote a name in quotes into the row together with the quotes.
fn right_name(row: &Row) -> String {
    let definition = Definition::of(row.sql.as_deref().unwrap_or_default());
    let name = definition
        .filter(|d| d.what == What::Table)
        .and_then(|d| d.name.text());
    name.unwrap_or_else(|| row.name.clone())
}

/// `DROP TABLE` of earlier versions looks for the name in small letters and without quotes, `DROP TABLE "t"` for one with them.
fn is_missed_by_drop(name: &str) -> bool {
    name.bytes().any(|byte| byte.is_ascii_uppercase()) || name.starts_with(['"', '\'', '`', '['])
}

/// The engine can work it out: an expression that is nothing but a word is the name of a column that the table does not have.
fn can_be_computed(part: &Part, sql: &str) -> bool {
    let Term::Expression(place) = &part.term else {
        return true;
    };
    let mut tokens = Tokens::of(sql.get(place.clone()).unwrap_or_default());
    match (tokens.next(), tokens.next()) {
        (Some(Token::Word(word)), None) => {
            let known = ["rowid", "oid", "_rowid_", "null", "true", "false"];
            word.starts_with(|c: char| c.is_ascii_digit())
                || known.iter().any(|k| word.eq_ignore_ascii_case(k))
        }
        (Some(Token::Quoted(quoted)), None) => quoted.starts_with('\''),
        _ => true,
    }
}

/// The clause `DEFAULT` of a column.
pub(crate) fn default_clause<'s>(column: &Column, sql: &'s str) -> Option<&'s str> {
    let mut clauses = column
        .clauses
        .iter()
        .filter_map(|place| sql.get(place.clone()));
    clauses.find(|clause| {
        let word = clause.get(.."default".len());
        word.is_some_and(|word| word.eq_ignore_ascii_case("default"))
    })
}

/// What rows have in a column that was added after them. `None`: nobody but the engine can tell.
pub(crate) fn default(column: &Column, sql: &str) -> Option<Raw<'static>> {
    let value = default_clause(column, sql).and_then(|clause| clause.get("default".len()..));
    let value = value.map_or(Some(Raw::Null), constant)?;
    Some(match stored(&value, column.affinity) {
        Stored::AsItIs => value,
        Stored::Changed(new) | Stored::Lossy(new) => new,
    })
}

/// The value of a constant as SQL has it. `None`: it is none, or one that is seldom written so.
fn constant(sql: &str) -> Option<Raw<'static>> {
    let sql = sql.trim();
    if let Some(inner) = sql.strip_prefix('(').and_then(|sql| sql.strip_suffix(')')) {
        return constant(inner);
    }
    let (sign, number) = match sql.strip_prefix('-') {
        Some(number) => (-1, number),
        None => (1, sql.strip_prefix('+').unwrap_or(sql)),
    };
    let number = number.trim_start();
    if number.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return match number.parse::<i64>() {
            Ok(integer) => Some(Raw::Integer(sign * integer)),
            Err(_) => Some(Raw::Real(sign as f64 * number.parse::<f64>().ok()?)),
        };
    }
    let mut tokens = Tokens::of(sql);
    let (first, None) = (tokens.next()?, tokens.next()) else {
        return None;
    };
    let text = || Some(Raw::Text(Cow::Owned(first.text()?.into_bytes())));
    match first {
        Token::Word(word) => match word.to_ascii_lowercase().as_str() {
            "null" => Some(Raw::Null),
            "true" => Some(Raw::Integer(1)),
            "false" => Some(Raw::Integer(0)),
            "current_date" | "current_time" | "current_timestamp" => None,
            _ => text(),
        },
        _ => text(),
    }
}

/// The affinity of each column.
pub(crate) fn affinities(table: &Table) -> Vec<Affinity> {
    table
        .definition
        .columns
        .iter()
        .map(|column| column.affinity)
        .collect()
}
