//! What is wrong in a database, found without the engine and without writing anything.

use super::definition::{Affinity, Collation, Part};
use super::hidden::{has_map, Hidden};
use super::pages::Image;
use super::plan::{self, Index, Object, Planner, Table};
use super::tree::Walker;
use super::values::{compare_entries, decode, stored, Raw, Stored};
use super::{Finding, Remedy};
use crate::io::MARK;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};

/// The entries of an index, or those that it should have: how many, and the sum of their hashes. So it does not matter in
/// which order they come.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sum {
    entries: u64,
    hashes: u64,
}

impl Sum {
    pub(crate) fn add<'v>(&mut self, values: impl Iterator<Item = &'v Raw<'v>>) {
        let mut hash = DefaultHasher::new();
        values.for_each(|value| value.hash(&mut hash));
        self.count(hash.finish());
    }

    fn count(&mut self, hash: u64) {
        self.entries += 1;
        self.hashes = self.hashes.wrapping_add(hash);
    }
}

/// What the wrong values of a column have in common.
#[derive(Debug, Default)]
struct Misfits {
    changed: u64,
    lossy: u64,
    /// One that would lose something.
    example: Option<String>,
}

/// All rows of a table.
#[derive(Debug, Default, Clone, Copy)]
struct Rows {
    sum: Sum,
    /// The same without their rowids.
    values: Sum,
    /// Some have a value that only the engine can tell.
    unknown: bool,
}

/// An index that only the engine can compare with its table: it has expressions, or not all rows.
#[derive(Debug)]
pub(crate) struct Unproven {
    pub(crate) table: String,
    pub(crate) index: String,
    /// What it holds.
    pub(crate) holds: Sum,
    /// So many of its entries have the key of the one before, though it is `UNIQUE`.
    pub(crate) equal: u64,
}

/// What came out of a survey.
#[derive(Debug, Default)]
pub(crate) struct Survey {
    marked: bool,
    pub(crate) objects: Vec<Object>,
    pub(crate) findings: Vec<Finding>,
    /// The rows of each table that break a `UNIQUE`, with the first of all equal ones left out.
    pub(crate) doubles: HashMap<String, HashSet<i64>>,
    /// The tables that take them, by the names of the tables that they come from.
    pub(crate) beside: HashMap<String, String>,
    pub(crate) unproven: Vec<Unproven>,
    rows: HashMap<String, Rows>,
}

impl Survey {
    pub(crate) fn tables(&self) -> impl Iterator<Item = &Table> {
        self.objects.iter().filter_map(|object| match object {
            Object::Table(table) => Some(&**table),
            Object::Row(_) => None,
        })
    }

    /// Compares with what a survey of the new database has found: every row has to be there, with the values that it had to
    /// get.
    pub(crate) fn compare(&self, new: &Survey) -> Result<(), String> {
        let numbered: HashSet<&str> = self
            .tables()
            .filter(|t| t.by_key.is_some())
            .map(|t| t.name.as_str())
            .collect();
        for (table, wanted) in self.rows.iter().filter(|(table, _)| *table != COUNTERS) {
            // Rows that had no rowid have got one.
            let sum = |rows: &Rows| {
                if numbered.contains(table.as_str()) {
                    rows.values
                } else {
                    rows.sum
                }
            };
            let mut there = Sum::default();
            for name in std::iter::once(table).chain(self.beside.get(table)) {
                let part = new.rows.get(name).map(sum).unwrap_or_default();
                there.entries += part.entries;
                there.hashes = there.hashes.wrapping_add(part.hashes);
            }
            let (unknown, wanted) = (wanted.unknown, sum(wanted));
            if there.entries != wanted.entries {
                return Err(format!(
                    "the table {table} has {} rows instead of {}",
                    there.entries, wanted.entries
                ));
            }
            if there != wanted && !unknown {
                return Err(format!("the table {table} has other values than before"));
            }
        }
        Ok(())
    }
}

/// The table with the numbers for AUTOINCREMENT. The conversion raises those that are too low.
pub(crate) const COUNTERS: &str = "sqlite_sequence";

/// An earlier version of OxiSQL has made this file, or made it larger. It writes a size of the page cache into the head that
/// SQLite never writes there.
pub(crate) fn is_marked(image: &Image) -> bool {
    image.field(48) as i32 == MARK
}

/// What a wrong index does to those who use it.
const MISLEADS: &str = "whoever looks for a row through it finds nothing, or a different row";

impl Survey {
    /// An index has other entries than its definition says.
    pub(crate) fn wrong_index(&mut self, table: &str, index: &str, holds: Sum, expected: Sum) {
        let text = match expected.entries == holds.entries {
            true => format!("the index {index} holds other values than its definition says"),
            false => format!(
                "the index {index} has {} entries where {} belong",
                holds.entries, expected.entries
            ),
        };
        self.about_index(table, format!("{text}: {MISLEADS}"));
    }

    fn about_index(&mut self, table: &str, text: String) {
        let remedy = if self.marked {
            Remedy::Upgrade
        } else {
            Remedy::Reindex
        };
        self.findings.push(Finding {
            table: Some(table.to_owned()),
            text,
            remedy,
        });
    }
}

/// So many equal keys are named one by one.
const NAMED: usize = 5;

/// So many hashes of keys are kept at a time.
const TOGETHER: u64 = if cfg!(test) { 100 } else { 8 << 20 };

struct Surveyor<'a> {
    image: &'a Image<'a>,
    walker: Walker<'a>,
    survey: Survey,
}

/// Looks at everything in the database. `declare_text`: columns that are to be declared TEXT, with their tables.
pub(crate) fn survey(image: &Image, declare_text: &[(String, String)]) -> Survey {
    let survey = Survey {
        marked: is_marked(image),
        ..Survey::default()
    };
    let mut surveyor = Surveyor {
        image,
        walker: Walker::new(image),
        survey,
    };
    surveyor.run(declare_text);
    surveyor.survey
}

impl Surveyor<'_> {
    fn find(&mut self, table: Option<&str>, remedy: Remedy, text: String) {
        self.survey.findings.push(Finding {
            table: table.map(str::to_owned),
            text,
            remedy,
        });
    }

    fn run(&mut self, declare_text: &[(String, String)]) {
        if self.image.field(56) > 1 {
            self.find(
                None,
                Remedy::WithSqlite,
                "its texts are in UTF-16, which OxiSQL cannot read".to_owned(),
            );
            return;
        }
        match self.image.missing() {
            0 => {}
            missing => self.find(
                None,
                Remedy::Upgrade,
                format!("the file is too short: {missing} of its pages are missing"),
            ),
        }
        let rows = match plan::rows(&mut self.walker) {
            Ok(rows) => rows,
            Err(flaw) => {
                self.find(
                    None,
                    Remedy::Rescue,
                    format!("the list of its tables is damaged: {flaw}"),
                );
                return;
            }
        };
        // The list may be wrong; what it says is needed to understand the schema.
        let mut free = Walker::new(self.image);
        let _ = free.free();
        let mut planner = Planner {
            image: self.image,
            free: &free.used,
            declare_text,
            findings: &mut self.survey.findings,
        };
        let mut objects = planner.plan(rows);
        let mut expected = HashMap::new();
        self.tables(&mut objects, &mut expected);
        for object in &objects {
            if let Object::Table(table) = object {
                self.indexes(table, expected.remove(&table.name).unwrap_or_default());
            }
        }
        if let Err(flaw) = self.walker.free() {
            self.find(
                None,
                Remedy::Upgrade,
                format!("the list of its free pages is damaged: {flaw}"),
            );
        }
        let rescue = self
            .survey
            .findings
            .iter()
            .any(|finding| finding.remedy == Remedy::Rescue);
        match self.walker.unused() {
            // What cannot be read takes its pages with it.
            unused if unused > 0 && !rescue => {
                self.find(
                    None,
                    Remedy::NotNeeded,
                    format!("{unused} pages belong to nothing"),
                );
            }
            _ => {}
        }
        match self.walker.misplaced() {
            0 => {}
            wrong => self.find(
                None,
                Remedy::Upgrade,
                format!("{wrong} pages are entered wrongly in the map for auto_vacuum"),
            ),
        }
        if let Some(what) = Hidden::of(self.image).descending() {
            let (remedy, way) = match self.survey.marked {
                true => (Remedy::Upgrade, ""),
                false => (Remedy::WithSqlite, "; VACUUM gives the file the new one"),
            };
            let text = format!("{what} has DESC, which SQLite does not heed in the old schema format of this file, but OxiSQL does{way}");
            self.find(None, remedy, text);
        }
        if has_map(self.image) {
            let way = if self.survey.marked {
                "; `upgrade_file` makes a database without it"
            } else {
                ""
            };
            self.find(
                None,
                Remedy::NotNeeded,
                format!("OxiSQL only reads a file with auto_vacuum{way}"),
            );
        }
        self.survey.objects = objects;
    }

    /// Reads all tables. Those that may have been dropped come last, the newest of them first: their pages can belong to
    /// something else.
    fn tables(
        &mut self,
        objects: &mut Vec<Object>,
        expected: &mut HashMap<String, Vec<Option<Sum>>>,
    ) {
        let suspects: Vec<bool> = objects
            .iter()
            .map(|object| matches!(object, Object::Table(table) if table.perhaps_dropped))
            .collect();
        let sure = (0..objects.len()).filter(|place| !suspects[*place]);
        let perhaps = (0..objects.len()).rev().filter(|place| suspects[*place]);
        let mut dropped = Vec::new();
        for place in sure.chain(perhaps) {
            let Object::Table(table) = &objects[place] else {
                continue;
            };
            let gone = table
                .root
                .is_some_and(|root| self.walker.used.contains(root));
            if table.perhaps_dropped && gone {
                let text = "it was dropped, and its entry in the schema has stayed".to_owned();
                self.find(Some(&table.name), Remedy::Upgrade, text);
                dropped.push(place);
                continue;
            }
            let sums = self.table(table);
            expected.insert(table.name.clone(), sums);
        }
        dropped.sort_unstable();
        for place in dropped.into_iter().rev() {
            objects.remove(place);
        }
    }

    /// Reads a table and works out what its indexes have to hold.
    fn table(&mut self, table: &Table) -> Vec<Option<Sum>> {
        let definition = &table.definition;
        let columns = &definition.columns;
        let affinities = plan::affinities(table);
        let layout = table.layout();
        let key = table.key();
        let defaults: Vec<_> = columns
            .iter()
            .map(|column| plan::default(column, &table.sql))
            .collect();
        let computed = |column: usize| columns[column].generated.is_some();
        let comparable = |index: &Index| {
            index.condition.is_none()
                && index
                    .parts
                    .iter()
                    .all(|part| part.column().is_some_and(|column| !computed(column)))
        };
        let tails: Vec<_> = table
            .indexes
            .iter()
            .map(|index| table.tail(index))
            .collect();
        let mut sums: Vec<_> = table
            .indexes
            .iter()
            .map(|index| comparable(index).then(Sum::default))
            .collect();
        let Some(root) = table.root else {
            return sums;
        };
        let mut misfits: Vec<Misfits> = columns.iter().map(|_| Misfits::default()).collect();
        let (mut missing, mut unknown) = (vec![0u64; columns.len()], vec![false; columns.len()]);
        let (mut strangers, mut outside, mut equal) = (0u64, 0u64, 0u64);
        let (mut rows, mut values) = (Sum::default(), Sum::default());
        let mut before = Vec::new();
        let mut each = |entry: super::tree::Entry| {
            let mut record = Vec::with_capacity(layout.len());
            decode(entry.payload, &mut record).ok_or("a row is damaged")?;
            if record.len() > layout.len() {
                return Err(format!(
                    "a row has {} values for {} columns",
                    record.len(),
                    layout.len()
                ));
            }
            if !key.is_empty() && !before.is_empty() {
                let mut old = Vec::with_capacity(layout.len());
                let _ = decode(&before, &mut old);
                match compare_entries(
                    &old[..key.len().min(old.len())],
                    &record[..key.len().min(record.len())],
                    key,
                ) {
                    Ordering::Less => {}
                    Ordering::Equal => equal += 1,
                    Ordering::Greater => outside += 1,
                }
            }
            if !key.is_empty() {
                before.clear();
                before.extend_from_slice(entry.payload);
            }
            let short = record.len();
            let mut row = vec![Raw::Null; columns.len()];
            for (value, column) in record.into_iter().zip(&layout) {
                row[*column] = value;
            }
            for column in &layout[short..] {
                match &defaults[*column] {
                    Some(value) => row[*column] = value.clone(),
                    None => unknown[*column] = true,
                }
            }
            for (column, value) in row.iter_mut().enumerate() {
                if definition.rowid == Some(column) {
                    if !matches!(value, Raw::Null) && *value != Raw::Integer(entry.rowid) {
                        strangers += 1;
                    }
                    *value = Raw::Integer(entry.rowid);
                    continue;
                }
                if matches!(value, Raw::Null) {
                    missing[column] += u64::from(columns[column].not_null && !computed(column));
                    continue;
                }
                let new = match stored(value, affinities[column]) {
                    Stored::AsItIs => continue,
                    Stored::Changed(new) => {
                        misfits[column].changed += 1;
                        new
                    }
                    Stored::Lossy(new) => {
                        let (old, becomes) = (shown(value), shown(&new));
                        let example =
                            || format!("{old} would become {becomes} (rowid {})", entry.rowid);
                        misfits[column].lossy += 1;
                        misfits[column].example.get_or_insert_with(example);
                        new
                    }
                };
                *value = new;
            }
            let rowid = Raw::Integer(entry.rowid);
            let given = row
                .iter()
                .zip(columns)
                .filter(|(_, column)| column.generated.is_none());
            let mut hash = DefaultHasher::new();
            given.for_each(|(value, _)| value.hash(&mut hash));
            values.count(hash.finish());
            rowid.hash(&mut hash);
            rows.count(hash.finish());
            for ((index, tail), sum) in table.indexes.iter().zip(&tails).zip(&mut sums) {
                let Some(sum) = sum else {
                    continue;
                };
                let parts = index
                    .parts
                    .iter()
                    .chain(tail)
                    .filter_map(Part::column)
                    .map(|column| &row[column]);
                sum.add(parts.chain(key.is_empty().then_some(&rowid)));
            }
            Ok(())
        };
        let read = match key.is_empty() {
            true => self.walker.table(root, &mut each),
            false => self.walker.index(root, &mut each),
        };
        let name = Some(table.name.as_str());
        let shape = match read {
            Ok(shape) => shape,
            Err(flaw) => {
                self.find(name, Remedy::Rescue, format!("it is damaged: {flaw}"));
                return vec![None; sums.len()];
            }
        };
        if let Some(flaw) = shape.flaw {
            self.find(
                name,
                Remedy::Upgrade,
                format!("it is damaged, and can be read: {flaw}"),
            );
        }
        if equal > 0 {
            self.find(
                name,
                Remedy::Rescue,
                format!("{equal} rows have the key of the row before them"),
            );
        }
        if strangers > 0 {
            let text = format!("{strangers} rows have a key of their own besides the rowid, which SQLite takes for the key");
            self.find(name, Remedy::Rescue, text);
        }
        if outside > 0 {
            self.find(
                name,
                Remedy::Upgrade,
                format!(
                    "{outside} rows are not in the order of the key, so they are not always found"
                ),
            );
        } else if shape.unordered {
            self.disorder(table, root);
        }
        for (column, count) in columns.iter().zip(missing).filter(|(_, count)| *count > 0) {
            let text = format!(
                "{count} rows have no value in the column {}, which is NOT NULL; they stay so",
                column.name
            );
            self.find(name, Remedy::NotNeeded, text);
        }
        for (column, misfits) in columns.iter().zip(misfits) {
            self.misfits(table, column, misfits);
        }
        for (index, sum) in table.indexes.iter().zip(&mut sums) {
            let mut columns = index.parts.iter().filter_map(Part::column);
            if columns.any(|column| unknown[column]) {
                *sum = None;
            }
        }
        if definition.without_rowid {
            let way = if self.survey.marked {
                "; `upgrade_file` makes an ordinary table of it"
            } else {
                ""
            };
            let text = format!(
                "OxiSQL only reads a file with such a table, because it is WITHOUT ROWID{way}"
            );
            self.find(name, Remedy::NotNeeded, text);
        }
        self.survey.rows.insert(
            table.name.clone(),
            Rows {
                sum: rows,
                values,
                unknown: unknown.contains(&true),
            },
        );
        sums
    }

    fn misfits(&mut self, table: &Table, column: &super::definition::Column, misfits: Misfits) {
        let Misfits {
            changed,
            lossy,
            example,
        } = misfits;
        let name = &column.name;
        let declared = table
            .sql
            .get(column.declared.clone())
            .filter(|declared| !declared.is_empty())
            .unwrap_or("no type");
        let kind = if column.affinity == Affinity::Text {
            "texts"
        } else {
            "numbers"
        };
        if changed > 0 {
            let text = format!("{changed} values in the column {name} ({declared}) are not of its type, and become {kind}");
            self.find(Some(&table.name), Remedy::Upgrade, text);
        }
        if let Some(example) = example {
            let text = format!("{lossy} values in the column {name} ({declared}) lose something when they become {kind}: {example}");
            self.find(Some(&table.name), Remedy::AcceptLosses, text);
        }
    }

    /// A table whose rowids do not ascend: every row can be read, but nobody who looks for one is sure to find it.
    fn disorder(&mut self, table: &Table, root: u32) {
        let twice = self.equal_keys(table, root, &mut |rowid, _| Some(rowid as u64));
        let name = Some(table.name.as_str());
        match twice {
            Ok(twice) if twice.is_empty() => {
                let text = "its rows are not in order, so they are not always found; all of them are there".to_owned();
                self.find(name, Remedy::Upgrade, text);
            }
            Ok(twice) => {
                let text = format!(
                    "{} rowids are there twice, for example {}",
                    twice.len(),
                    twice[0][0]
                );
                self.find(name, Remedy::Rescue, text);
            }
            Err(flaw) => self.find(name, Remedy::Rescue, format!("it is damaged: {flaw}")),
        }
    }

    fn indexes(&mut self, table: &Table, expected: Vec<Option<Sum>>) {
        for (index, expected) in table.indexes.iter().zip(expected) {
            let mut fits = false;
            let mut equal = 0;
            if let Some(root) = index.root {
                match self.index(table, index, root) {
                    Ok((sum, twice)) => {
                        equal = twice;
                        fits = expected.is_none_or(|expected| expected == sum);
                        if expected.is_none() {
                            let (table, index) = (table.name.clone(), index.name.clone());
                            self.survey.unproven.push(Unproven {
                                table,
                                index,
                                holds: sum,
                                equal,
                            });
                        }
                        if let Some(expected) = expected.filter(|expected| *expected != sum) {
                            self.survey
                                .wrong_index(&table.name, &index.name, sum, expected);
                        }
                    }
                    Err(flaw) => {
                        let text =
                            format!("the index {} is damaged: {flaw}; {MISLEADS}", index.name);
                        self.survey.about_index(&table.name, text);
                    }
                }
            }
            let comparable =
                index.condition.is_none() && index.parts.iter().all(|part| part.column().is_some());
            if index.unique && comparable && (!fits || equal > 0) {
                self.doubles(table, index);
            }
        }
    }

    /// Reads an index: what it holds, and how many of its entries have the same key as the one before.
    fn index(&mut self, table: &Table, index: &Index, root: u32) -> Result<(Sum, u64), String> {
        let tail = table.tail(index);
        let mut parts: Vec<Part> = index.parts.iter().chain(&tail).cloned().collect();
        if self.image.field(44) < 4 {
            // Before this format `DESC` was only read.
            parts.iter_mut().for_each(|part| part.descending = false);
        }
        let width = parts.len() + usize::from(table.key().is_empty());
        let keys = index.parts.len();
        let (mut sum, mut equal, mut before) = (Sum::default(), 0, Vec::new());
        let shape = self.walker.index(root, &mut |entry| {
            let mut now = Vec::with_capacity(width);
            decode(entry.payload, &mut now).ok_or("an entry is damaged")?;
            if now.len() != width {
                return Err(format!(
                    "an entry has {} values instead of {width}",
                    now.len()
                ));
            }
            if sum.entries > 0 {
                let mut old = Vec::with_capacity(width);
                let _ = decode(&before, &mut old);
                if compare_entries(&old, &now, &parts) != Ordering::Less {
                    return Err("its entries are not in order".to_owned());
                }
                let nothing = now[..keys].iter().any(|value| matches!(value, Raw::Null));
                if index.unique
                    && !nothing
                    && compare_entries(&old[..keys], &now[..keys], &parts) == Ordering::Equal
                {
                    equal += 1;
                }
            }
            sum.add(now.iter());
            before.clear();
            before.extend_from_slice(entry.payload);
            Ok(())
        })?;
        match shape.flaw {
            Some(flaw) => Err(flaw),
            None => Ok((sum, equal)),
        }
    }

    /// Looks for rows that a `UNIQUE` does not allow: an index that did not find the first has let the second one in.
    fn doubles(&mut self, table: &Table, index: &Index) {
        let Some(root) = table.root else {
            return;
        };
        let (layout, affinities) = (table.layout(), plan::affinities(table));
        let columns = &table.definition.columns;
        let defaults: Vec<_> = columns
            .iter()
            .map(|column| plan::default(column, &table.sql))
            .collect();
        let parts: Vec<(usize, Collation)> = index
            .parts
            .iter()
            .filter_map(|part| Some((part.column()?, part.collation)))
            .collect();
        let mut key = |_: i64, record: &[Raw]| {
            let mut hash = DefaultHasher::new();
            for (column, collation) in &parts {
                if table.definition.rowid == Some(*column) {
                    return None; // it is unique by itself
                }
                let place = layout.iter().position(|c| c == column)?;
                let value = record.get(place).or(defaults[*column].as_ref())?;
                let value = match stored(value, affinities[*column]) {
                    Stored::AsItIs => value.clone(),
                    Stored::Changed(new) | Stored::Lossy(new) => new,
                };
                if matches!(value, Raw::Null) {
                    return None;
                }
                value.hash_as_key(*collation, &mut hash);
            }
            Some(hash.finish())
        };
        let Ok(equal) = self.equal_keys(table, root, &mut key) else {
            return; // said already
        };
        if equal.is_empty() {
            return;
        }
        let names: Vec<&str> = parts
            .iter()
            .map(|(column, _)| columns[*column].name.as_str())
            .collect();
        let list = |rowids: &Vec<i64>| {
            let rowids: Vec<String> = rowids.iter().take(NAMED).map(i64::to_string).collect();
            rowids.join(", ")
        };
        let examples: Vec<String> = equal.iter().take(NAMED).map(list).collect();
        let rows = if table.key().is_empty() {
            "with the rowids"
        } else {
            "that are, in the order of the PRIMARY KEY, number"
        };
        let text = format!(
            "{} values of UNIQUE ({}) are there more than once, in the rows {rows} {}",
            equal.len(),
            names.join(", "),
            examples.join("; ")
        );
        self.find(Some(&table.name), Remedy::SetDuplicatesAside, text);
        let doubles = self.survey.doubles.entry(table.name.clone()).or_default();
        doubles.extend(
            equal
                .into_iter()
                .flat_map(|rowids| rowids.into_iter().skip(1)),
        );
    }

    /// The rowids of all rows for which `key` gives the same number, together with each other and in ascending order; for a table
    /// `WITHOUT ROWID` the place of each row in it, beginning with 1. Reads the table several times instead of keeping everything.
    fn equal_keys(
        &self,
        table: &Table,
        root: u32,
        key: &mut dyn FnMut(i64, &[Raw]) -> Option<u64>,
    ) -> Result<Vec<Vec<i64>>, String> {
        let (width, by_key) = (table.definition.columns.len(), !table.key().is_empty());
        let mut read = |each: &mut dyn FnMut(u64, i64)| {
            let mut count = 0;
            Walker::new(self.image).walk(root, by_key, &mut |entry| {
                let mut record = Vec::with_capacity(width);
                decode(entry.payload, &mut record).ok_or("a row is damaged")?;
                count += 1;
                let rowid = if by_key { count } else { entry.rowid };
                if let Some(key) = key(rowid, &record) {
                    each(key, rowid);
                }
                Ok(())
            })
        };
        let rows = read(&mut |_, _| {})?.entries;
        let parts = rows / TOGETHER + 1;
        let mut twice = HashMap::new();
        for part in 0..parts {
            let mut keys = Vec::new();
            read(&mut |key, _| {
                if key % parts == part {
                    keys.push(key);
                }
            })?;
            keys.sort_unstable();
            twice.extend(
                keys.windows(2)
                    .filter(|pair| pair[0] == pair[1])
                    .map(|pair| (pair[0], Vec::new())),
            );
        }
        if twice.is_empty() {
            return Ok(Vec::new());
        }
        read(&mut |key, rowid| {
            if let Some(rowids) = twice.get_mut(&key) {
                rowids.push(rowid);
            }
        })?;
        let mut twice: Vec<Vec<i64>> = twice.into_values().collect();
        twice.iter_mut().for_each(|rowids| rowids.sort_unstable());
        twice.sort_unstable();
        Ok(twice)
    }
}

/// A value for the reader of a message.
fn shown(value: &Raw) -> String {
    match value {
        Raw::Null => "NULL".to_owned(),
        Raw::Integer(number) => number.to_string(),
        Raw::Real(number) => format!("{number:?}"),
        Raw::Text(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            let short: String = text.chars().take(40).collect();
            let more = if short.len() < text.len() { "..." } else { "" };
            format!("'{short}{more}'")
        }
        Raw::Blob(bytes) => format!("a blob of {} bytes", bytes.len()),
    }
}
