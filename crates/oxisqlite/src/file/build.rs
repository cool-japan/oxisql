//! Builds a new database out of the rows of an old one.
//!
//! Only the engine writes, and only what it is told in SQL. The tables get names of ours and definitions without constraints
//! at first, so that every row finds its place whatever it holds. An index is a table `WITHOUT ROWID` meanwhile: the two have
//! the same form, and a table can be filled a portion at a time, while `CREATE INDEX` needs memory for the whole index. In the
//! end the rows of the schema get the names and the definitions that belong to them.

use super::definition::{Affinity, Collation, Part, Term};
use super::pages::Image;
use super::plan::{self, Index, Object, Row, Table};
use super::survey::{Sum, Survey, COUNTERS};
use super::tree::Walker;
use super::values::{compare_entries, decode, stored, Raw, Stored};
use super::Remedy;
use crate::convert;
use crate::dialect::AS_IT_IS;
use crate::engine::{fault, guarded, Engine};
use crate::io::Refusal;
use crate::sql::quoted;
use std::cmp::Ordering;
use std::collections::hash_map::{Entry, HashMap};
use std::num::NonZero;
use std::sync::Arc;
use turso_core::{Connection, LimboError, Statement, StepResult, Value};

/// So many bytes of rows go into one transaction.
const PORTION: usize = if cfg!(test) { 20_000 } else { 16 << 20 };

/// The page cache, in KiB. A portion has to fit in.
const CACHE: usize = if cfg!(target_family = "wasm") {
    32 << 10
} else {
    64 << 10
};

/// A connection of the engine for statements that run to their end at once.
struct Session<'e> {
    engine: &'e Engine,
    core: Arc<Connection>,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        self.engine.disconnect(self.core.clone());
    }
}

impl<'e> Session<'e> {
    fn new(engine: &'e Engine) -> Result<Self, String> {
        let core = engine.connect().map_err(|error| error.to_string())?;
        let session = Self { engine, core };
        if engine.keeps_log() {
            session.core.wal_auto_actions_disable();
        }
        session.run(&format!("PRAGMA cache_size = -{CACHE}"), &[])?;
        Ok(session)
    }

    fn said(&self, error: LimboError) -> String {
        match convert::error(error, self.engine.shared.take_failure()) {
            crate::Error::SqlExecutionFailure(text) => text,
            other => other.to_string(),
        }
    }

    fn prepare(&self, sql: &str) -> Result<Statement, String> {
        let prepared = self.core.prepare(sql);
        prepared.map_err(|error| format!("{} (in {sql})", self.said(error)))
    }

    fn step(&self, statement: &mut Statement) -> Result<Option<Vec<Value>>, String> {
        loop {
            let step = statement.step().map_err(|error| self.said(error))?;
            match step {
                StepResult::Row => {
                    let row = statement
                        .row()
                        .map(|row| row.get_values().cloned().collect());
                    return Ok(Some(row.unwrap_or_default()));
                }
                StepResult::Done => return Ok(None),
                StepResult::IO | StepResult::Yield => {
                    self.engine.io.step().map_err(|error| self.said(error))?
                }
                StepResult::Sleep { .. } | StepResult::Busy => {
                    return Err(self.said(LimboError::Busy))
                }
                StepResult::Interrupt => return Err(self.said(LimboError::Interrupt)),
            }
        }
    }

    fn bind(
        &self,
        statement: &mut Statement,
        values: impl IntoIterator<Item = Value>,
    ) -> Result<(), String> {
        for (number, value) in (1..).zip(values) {
            if let Some(number) = NonZero::new(number) {
                statement
                    .bind_at(number, value)
                    .map_err(|error| self.said(error))?;
            }
        }
        Ok(())
    }

    /// Runs a statement once more, with these values.
    fn again(
        &self,
        statement: &mut Statement,
        values: impl IntoIterator<Item = Value>,
    ) -> Result<(), String> {
        statement.reset().map_err(|error| self.said(error))?;
        self.bind(statement, values)?;
        while self.step(statement)?.is_some() {}
        Ok(())
    }

    fn run(&self, sql: &str, values: &[Value]) -> Result<Vec<Vec<Value>>, String> {
        let mut statement = self.prepare(sql)?;
        self.bind(&mut statement, values.iter().cloned())?;
        let mut rows = Vec::new();
        while let Some(row) = self.step(&mut statement)? {
            rows.push(row);
        }
        Ok(rows)
    }

    /// The first value of the first row, if it is an integer.
    fn number(&self, sql: &str) -> Result<Option<i64>, String> {
        let rows = self.run(sql, &[])?;
        Ok(
            match rows.first().and_then(|row| row.first()).map(Raw::of) {
                Some(Raw::Integer(number)) => Some(number),
                _ => None,
            },
        )
    }
}

/// Runs a part of the work in which the engine has a hand.
fn done<T>(what: &str, work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    guarded(work).unwrap_or_else(|panic| Err(fault(&panic, what)))
}

/// Fills an empty database with everything that the survey has found in the old one.
pub(super) fn build(image: &Image, survey: &Survey, engine: &Engine) -> Result<(), String> {
    done("the new database was not finished", || {
        let writer = Session::new(engine)?;
        writer.run(&format!("PRAGMA page_size = {}", image.page_size), &[])?;
        // One `fsync` at the end is enough for a file that nobody knows yet.
        writer.run("PRAGMA synchronous = OFF", &[])?;
        Builder {
            image,
            survey,
            writer,
            open: 0,
        }
        .run()
    })
}

/// Lets the engine compare what only it can compute, and says what is wrong. It only reads.
pub(super) fn prove(engine: &Engine, survey: &mut Survey) -> Result<(), String> {
    let found = done("the indexes were not compared", || {
        let session = Session::new(engine)?;
        let mut found = Vec::new();
        for unproven in &survey.unproven {
            let table = survey.tables().find(|table| table.name == unproven.table);
            let index = table.and_then(|table| {
                table
                    .indexes
                    .iter()
                    .find(|index| index.name == unproven.index)
            });
            let (Some(table), Some(index)) = (table, index) else {
                continue;
            };
            let Select {
                terms, condition, ..
            } = Select::of(table, index)?;
            let name = quoted(&table.name);
            let sql = format!(
                "SELECT {} FROM {name} NOT INDEXED{condition}",
                terms.join(", ")
            );
            let (mut rows, mut sum) = (session.prepare(&sql)?, Sum::default());
            while let Some(row) = session.step(&mut rows)? {
                let row: Vec<Raw> = row.iter().map(Raw::of).collect();
                sum.add(row.iter());
            }
            found.push((
                unproven.table.clone(),
                unproven.index.clone(),
                unproven.holds,
                sum,
                unproven.equal,
            ));
        }
        Ok(found)
    })?;
    survey.unproven.clear();
    for (table, index, holds, expected, equal) in found {
        if holds != expected {
            survey.wrong_index(&table, &index, holds, expected);
        } else if equal > 0 {
            let text = format!("the index {index} is UNIQUE, and {equal} rows have the values of another one; change or delete them");
            survey.findings.push(super::Finding {
                table: Some(table),
                text,
                remedy: Remedy::Rescue,
            });
        }
    }
    Ok(())
}

/// Writes what the file holds already: with that the mark of earlier versions goes.
pub(super) fn touch(engine: &Engine) -> Result<(), String> {
    done("nothing was written", || {
        let session = Session::new(engine)?;
        let main = engine.main().ok_or("it is not a file")?;
        main.begin_writing().map_err(Refusal::into_text)?;
        let version = session.number("PRAGMA user_version")?.unwrap_or_default();
        session
            .run(&format!("PRAGMA user_version = {version}"), &[])
            .map(|_| ())
    })
}

/// Reads something of every table through the engine.
pub(super) fn try_out(engine: &Engine, survey: &Survey) -> Result<(), String> {
    done("the new database was not read", || {
        let session = Session::new(engine)?;
        for table in survey.tables() {
            session.run(
                &format!("SELECT * FROM {} LIMIT 1", quoted(&table.name)),
                &[],
            )?;
        }
        Ok(())
    })
}

struct Builder<'a> {
    image: &'a Image<'a>,
    survey: &'a Survey,
    writer: Session<'a>,
    /// The bytes of the rows in the open transaction.
    open: usize,
}

/// The name of an object until everything is done.
fn working_name(number: usize) -> String {
    format!("oxisql {number}")
}

impl<'a> Builder<'a> {
    fn run(mut self) -> Result<(), String> {
        let rows = self.create()?;
        // Sorts what the writer puts into the indexes. A connection of its own does not mind when the other one commits.
        let reader = Session::new(self.writer.engine)?;
        let mut number = 0;
        for object in &self.survey.objects {
            let Object::Table(table) = object else {
                number += 1;
                continue;
            };
            let about = |error: String| format!("table {}: {error}", table.name);
            self.rows(table, number).map_err(about)?;
            for (place, index) in table.indexes.iter().enumerate() {
                let about = |error: String| about(format!("index {}: {error}", index.name));
                self.index(&reader, table, index, number, number + 1 + place)
                    .map_err(about)?;
            }
            number += 1 + table.indexes.len();
        }
        self.counters(&rows)?;
        self.names(&rows)?;
        drop(reader);
        if !self.writer.engine.keeps_log() {
            let left = self.writer.number("PRAGMA wal_checkpoint(TRUNCATE)")?;
            if left != Some(0) {
                return Err("its log could not be moved into the file".to_owned());
            }
        }
        Ok(())
    }

    /// Makes every object under a name of ours. Gives the rows that the schema gets for them in the end, in the same order.
    fn create(&mut self) -> Result<Vec<Row>, String> {
        let mut rows = Vec::new();
        self.writer.run("BEGIN", &[])?;
        for object in &self.survey.objects {
            match object {
                Object::Table(table) => {
                    let row = |kind: &str, name: &str, sql: Option<&String>| Row {
                        kind: kind.to_owned(),
                        name: name.to_owned(),
                        table: table.name.clone(),
                        root: 0,
                        sql: sql.cloned(),
                    };
                    self.create_table(rows.len(), &working_definition(table))?;
                    rows.push(row("table", &table.name, Some(&table.sql)));
                    for index in &table.indexes {
                        self.create_table(rows.len(), &working_index(index))?;
                        rows.push(row("index", &index.name, index.sql.as_ref()));
                    }
                }
                Object::Row(row) => {
                    let name = quoted(&working_name(rows.len()));
                    self.writer
                        .run(&format!("CREATE VIEW {name} AS SELECT 1"), &[])?;
                    rows.push(row.clone());
                }
            }
        }
        self.writer.run("COMMIT", &[])?;
        // Whoever has the old file open looks at this number to see that the schema is another one.
        let old = i64::from(self.image.field(40));
        if self.writer.number("PRAGMA schema_version")? == Some(old) {
            let name = quoted(&working_name(rows.len()));
            self.writer
                .run(&format!("CREATE VIEW {name} AS SELECT 1"), &[])?;
            self.writer.run(&format!("DROP VIEW {name}"), &[])?;
        }
        Ok(rows)
    }

    fn create_table(&self, number: usize, definition: &str) -> Result<(), String> {
        let sql = format!(
            "{AS_IT_IS}CREATE TABLE {} {definition}",
            quoted(&working_name(number))
        );
        self.writer.run(&sql, &[]).map(|_| ())
    }

    /// Begins a transaction, or a new one when enough has been written.
    fn portion(&mut self, bytes: usize) -> Result<(), String> {
        if self.open > PORTION {
            self.finish()?;
        }
        if self.open == 0 {
            self.writer.run("BEGIN", &[])?;
        }
        self.open += bytes.max(1);
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        if self.open > 0 {
            self.writer.run("COMMIT", &[])?;
            self.open = 0;
        }
        Ok(())
    }

    fn rows(&mut self, table: &Table, number: usize) -> Result<(), String> {
        let Some(root) = table.root else {
            return Ok(());
        };
        let mut into = Target::new(table, number, false)?;
        let mut aside = match self.survey.beside.contains_key(&table.name) {
            true => Some(Target::new(table, number + 1 + table.indexes.len(), true)?),
            false => None,
        };
        let doubles = self.survey.doubles.get(&table.name);
        let mut count = 0;
        Walker::new(self.image).walk(root, table.by_key.is_some(), &mut |entry| {
            let mut record = Vec::with_capacity(into.layout.len());
            decode(entry.payload, &mut record).ok_or("a row is damaged")?;
            self.portion(entry.payload.len())?;
            count += 1;
            let rowid = if table.by_key.is_some() {
                count
            } else {
                entry.rowid
            };
            let is_double = doubles.is_some_and(|doubles| doubles.contains(&rowid));
            let target = match &mut aside {
                Some(aside) if is_double => aside,
                _ => &mut into,
            };
            let done = target.insert(&self.writer, rowid, &record);
            done.map_err(|error| format!("the row with the rowid {rowid}: {error}"))
        })?;
        drop((into, aside));
        self.finish()
    }

    fn index(
        &mut self,
        reader: &Session,
        table: &Table,
        index: &Index,
        from: usize,
        to: usize,
    ) -> Result<(), String> {
        let Select {
            terms,
            order,
            condition,
        } = Select::of(table, index)?;
        let from = quoted(&working_name(from));
        let select = format!(
            "SELECT {} FROM {from}{condition} ORDER BY {}",
            terms.join(", "),
            order.join(", ")
        );
        let insert = format!(
            "INSERT INTO {} VALUES ({})",
            quoted(&working_name(to)),
            marks(terms.len())
        );
        let (mut sorted, mut insert) = (reader.prepare(&select)?, self.writer.prepare(&insert)?);
        let keys = index.parts.len();
        let mut before: Vec<Value> = Vec::new();
        while let Some(row) = reader.step(&mut sorted)? {
            if index.unique {
                let (old, new) = (raw(&before, keys), raw(&row, keys));
                let nothing = new.iter().any(|value| matches!(value, Raw::Null));
                if !nothing && compare_entries(&old, &new, &index.parts) == Ordering::Equal {
                    let which = match (before.last(), row.last()) {
                        (Some(first), Some(second)) if table.by_key.is_none() => {
                            format!("the rows with the rowids {first} and {second}")
                        }
                        _ => "two rows".to_owned(),
                    };
                    return Err(format!("it is UNIQUE, and {which} have the same values; change or delete one of them"));
                }
            }
            self.portion(row.iter().map(size).sum())?;
            self.writer.again(&mut insert, row.iter().cloned())?;
            before = row;
        }
        drop((sorted, insert));
        self.finish()
    }

    /// AUTOINCREMENT counts in a table of its own. Earlier versions did not, so a number there can be too low, or missing.
    fn counters(&mut self, rows: &[Row]) -> Result<(), String> {
        let place = |name: &str| {
            rows.iter()
                .position(|row| row.kind == "table" && row.name == name)
        };
        let Some(counters) = place(COUNTERS).map(|number| quoted(&working_name(number))) else {
            return Ok(());
        };
        for table in self
            .survey
            .tables()
            .filter(|table| table.definition.autoincrement)
        {
            let Some(from) = place(&table.name).map(|number| quoted(&working_name(number))) else {
                continue;
            };
            let Some(last) = self
                .writer
                .number(&format!("SELECT max(rowid) FROM {from}"))?
            else {
                continue;
            };
            let values = [Value::from_i64(last), Value::build_text(table.name.clone())];
            let known = format!("SELECT 1 FROM {counters} WHERE name = ?1");
            let sql = match self.writer.run(&known, &values[1..])?.is_empty() {
                true => format!("INSERT INTO {counters} (seq, name) VALUES (?1, ?2)"),
                false => format!(
                    "UPDATE {counters} SET seq = ?1 WHERE name = ?2 AND coalesce(seq, 0) < ?1"
                ),
            };
            self.writer.run(&sql, &values)?;
        }
        Ok(())
    }

    /// Gives everything its name and its definition, and sets what the head of the old file says.
    fn names(&mut self, rows: &[Row]) -> Result<(), String> {
        self.writer.run("BEGIN", &[])?;
        let sql = "UPDATE sqlite_schema SET type = ?1, name = ?2, tbl_name = ?3, sql = ?4 WHERE rowid = ?5 AND name = ?6";
        // The engine changes these rows only for itself.
        self.writer.core.start_nested();
        let update = self.writer.prepare(sql);
        self.writer.core.end_nested();
        let mut update = update?;
        for (number, row) in rows.iter().enumerate() {
            let text = |text: &str| Value::build_text(text.to_owned());
            let sql = row.sql.as_deref().map_or(Value::Null, text);
            let place = Value::from_i64(number as i64 + 1);
            let values = [
                text(&row.kind),
                text(&row.name),
                text(&row.table),
                sql,
                place,
                text(&working_name(number)),
            ];
            self.writer.again(&mut update, values)?;
        }
        drop(update);
        // The engine says nothing about rows that it has not found.
        let there = self.writer.run(
            "SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY rowid",
            &[],
        )?;
        let is_right = |(there, row): (&Vec<Value>, &Row)| {
            let wanted = [
                Some(&row.kind),
                Some(&row.name),
                Some(&row.table),
                row.sql.as_ref(),
            ];
            there
                .iter()
                .map(Value::to_text)
                .eq(wanted.map(|text| text.map(String::as_str)))
        };
        if there.len() != rows.len() || !there.iter().zip(rows).all(is_right) {
            return Err("the schema of the new database is not what it should be".to_owned());
        }
        for (name, at) in [("user_version", 60), ("application_id", 68)] {
            self.writer.run(
                &format!("PRAGMA {name} = {}", self.image.field(at) as i32),
                &[],
            )?;
        }
        self.writer.run("COMMIT", &[])?;
        Ok(())
    }
}

/// A table that gets rows of an old one.
struct Target<'t> {
    table: &'t Table,
    name: String,
    /// What the rowid is called, if there is one.
    rowid: Option<String>,
    /// For each place of a row the column that it is given to.
    layout: Vec<Option<usize>>,
    affinities: Vec<Affinity>,
    /// The table is one for rows that are set aside: the column that is the rowid in the old one is an ordinary one here.
    aside: bool,
    /// By the number of values that a row has.
    statements: HashMap<usize, Statement>,
}

impl<'t> Target<'t> {
    fn new(table: &'t Table, number: usize, aside: bool) -> Result<Self, String> {
        let definition = &table.definition;
        // What is computed is not given, and what is in the rowid is given with it.
        let given = |column: &usize| {
            definition.rowid != Some(*column) && definition.columns[*column].generated.is_none()
        };
        let layout = table.by_key.clone().unwrap_or_else(|| table.layout());
        Ok(Self {
            table,
            name: working_name(number),
            rowid: if aside {
                hidden_rowid(table)?
            } else {
                rowid_name(table)?
            },
            layout: layout
                .into_iter()
                .map(|column| Some(column).filter(given))
                .collect(),
            affinities: plan::affinities(table),
            aside,
            statements: HashMap::new(),
        })
    }

    fn insert(&mut self, writer: &Session, rowid: i64, record: &[Raw]) -> Result<(), String> {
        let alias = self.table.definition.rowid.filter(|_| self.aside);
        let mut values = Vec::with_capacity(record.len() + 2);
        values.extend(self.rowid.is_some().then(|| Value::from_i64(rowid)));
        values.extend(alias.map(|_| Value::from_i64(rowid)));
        for (value, column) in record.iter().zip(&self.layout) {
            let Some(column) = column else {
                continue;
            };
            let value = match stored(value, self.affinities[*column]) {
                Stored::AsItIs => value.to_value(),
                Stored::Changed(new) | Stored::Lossy(new) => new.to_value(),
            };
            values.push(value.ok_or("a text in it is not UTF-8")?);
        }
        let statement = match self.statements.entry(record.len()) {
            Entry::Occupied(there) => there.into_mut(),
            Entry::Vacant(place) => {
                // A column that was added later is missing in older rows, and gets its default value.
                let columns = alias
                    .iter()
                    .chain(self.layout.iter().take(record.len()).flatten());
                let names =
                    columns.map(|column| quoted(&self.table.definition.columns[*column].name));
                let names: Vec<String> = self.rowid.clone().into_iter().chain(names).collect();
                let name = quoted(&self.name);
                let sql = match names.len() {
                    0 => format!("INSERT INTO {name} DEFAULT VALUES"),
                    count => format!(
                        "INSERT INTO {name} ({}) VALUES ({})",
                        names.join(", "),
                        marks(count)
                    ),
                };
                place.insert(writer.prepare(&sql)?)
            }
        };
        writer.again(statement, values)
    }
}

/// The parts of a statement that reads what belongs into an index.
struct Select {
    terms: Vec<String>,
    order: Vec<String>,
    condition: String,
}

impl Select {
    fn of(table: &Table, index: &Index) -> Result<Self, String> {
        let tail = table.tail(index);
        let sql = index.sql.as_deref().unwrap_or_default();
        let term = |part: &Part| match &part.term {
            Term::Column(column) => quoted(&table.definition.columns[*column].name),
            Term::Expression(place) => format!("({})", sql.get(place.clone()).unwrap_or_default()),
        };
        let rowid = rowid_name(table)?;
        let parts = || index.parts.iter().chain(&tail);
        let order = parts().map(|part| {
            let direction = if part.descending { " DESC" } else { "" };
            format!(
                "{} COLLATE {}{direction}",
                term(part),
                collation(part.collation)
            )
        });
        let condition = index.condition.clone().and_then(|place| sql.get(place));
        Ok(Self {
            terms: parts().map(term).chain(rowid.clone()).collect(),
            order: order.chain(rowid).collect(),
            condition: condition
                .map(|condition| format!(" WHERE {condition}"))
                .unwrap_or_default(),
        })
    }
}

/// The first values of a row.
fn raw(row: &[Value], count: usize) -> Vec<Raw<'_>> {
    row.iter().take(count).map(Raw::of).collect()
}

/// `?1, ?2, …`
fn marks(count: usize) -> String {
    let marks: Vec<String> = (1..=count).map(|mark| format!("?{mark}")).collect();
    marks.join(", ")
}

fn size(value: &Value) -> usize {
    match value {
        Value::Text(text) => text.as_str().len(),
        Value::Blob(bytes) => bytes.len(),
        _ => 8,
    }
}

fn collation(collation: Collation) -> &'static str {
    match collation {
        Collation::Binary => "BINARY",
        Collation::NoCase => "NOCASE",
        Collation::RTrim => "RTRIM",
    }
}

/// How SQL calls the rowid of the table. `None`: it has none.
fn rowid_name(table: &Table) -> Result<Option<String>, String> {
    if table.definition.without_rowid {
        return Ok(None);
    }
    match table.definition.rowid {
        Some(column) => Ok(Some(quoted(&table.definition.columns[column].name))),
        None => hidden_rowid(table),
    }
}

/// The same for a rowid that is no column.
fn hidden_rowid(table: &Table) -> Result<Option<String>, String> {
    let free = ["rowid", "_rowid_", "oid"]
        .into_iter()
        .find(|name| table.column(name).is_none());
    let taken =
        || "its columns have taken all names of the rowid, so nobody can ask for it".to_owned();
    free.map(|name| Some(name.to_owned())).ok_or_else(taken)
}

/// The definition without what a row could break, and without what would make an index.
fn working_definition(table: &Table) -> String {
    let definition = &table.definition;
    let place = |place: &std::ops::Range<usize>| table.sql.get(place.clone()).unwrap_or_default();
    let mut parts = Vec::new();
    for (number, column) in definition.columns.iter().enumerate() {
        let mut part = vec![quoted(&column.name), place(&column.declared).to_owned()];
        if definition.rowid == Some(number) {
            part[1] = "INTEGER PRIMARY KEY".to_owned();
        }
        part.extend(column.clauses.iter().map(|clause| place(clause).to_owned()));
        parts.push(part.join(" "));
    }
    format!(
        "({}){}",
        parts.join(", "),
        if definition.strict { " STRICT" } else { "" }
    )
}

/// A table that has the form of the index. The engine takes the collations of a key only from its columns.
fn working_index(index: &Index) -> String {
    let (mut columns, mut key) = (Vec::new(), Vec::new());
    for (number, part) in index.parts.iter().enumerate() {
        columns.push(format!("k{number} COLLATE {}", collation(part.collation)));
        key.push(format!(
            "k{number}{}",
            if part.descending { " DESC" } else { "" }
        ));
    }
    format!(
        "({}, r, PRIMARY KEY ({}, r)) WITHOUT ROWID",
        columns.join(", "),
        key.join(", ")
    )
}

/// A table for the rows that break a `UNIQUE` of another one: its name, and its definition. What is computed is left out.
pub(super) fn beside(table: &Table, taken: impl Fn(&str) -> bool) -> (String, String) {
    let mut name = format!("{}_duplicates", table.name);
    let mut number = 2;
    while taken(&name) {
        name = format!("{}_duplicates_{number}", table.name);
        number += 1;
    }
    let columns = table
        .definition
        .columns
        .iter()
        .filter(|column| column.generated.is_none());
    let columns = columns.map(|column| {
        let declared = table.sql.get(column.declared.clone()).unwrap_or_default();
        // Rows from before the column was added have its default value.
        let default = plan::default_clause(column, &table.sql).unwrap_or_default();
        let words = [
            quoted(&column.name),
            declared.to_owned(),
            default.to_owned(),
        ];
        let words: Vec<String> = words.into_iter().filter(|word| !word.is_empty()).collect();
        words.join(" ")
    });
    let columns: Vec<String> = columns.collect();
    let sql = format!("CREATE TABLE {} ({})", quoted(&name), columns.join(", "));
    (name, sql)
}
