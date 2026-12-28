//! The views of a database, read when everything that they read is known.
//!
//! The engine works out the columns of a view while it reads the schema, row by row. If a view joins with `USING` and stands in
//! the file before a table or another view that it reads, or if that is gone, the engine would not open the file at all. To make
//! a table anew that a view reads is enough for that. It refuses `CREATE VIEW` for the same reason if the table comes later, or
//! is not in the same database as a view that is temporary.
//!
//! So such a view is first read as a [stand-in](stand_in) without any column. When the schema is there, each view gets its query
//! and its columns, those that others read first. One that cannot work gets no columns: whoever uses it gets the error that
//! SQLite gives as well.

use super::{definition, parse, SCENE};
use crate::sql::{Token, Tokens};
use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use turso_core::alloc::{self, TryClone};
use turso_core::ast::{Cmd, OneSelect, Select, SelectTable, Stmt};
use turso_core::namespace::NamespaceId;
use turso_core::schema::view::{extract_view_columns, referenced_tables};
use turso_core::schema::{Column, Schema, View};
use turso_core::{
    Catalog, CatalogApply, CatalogCmd, CmdContext, Insn, LoadQuery, LoadStep, ProgramBuilder,
    Result, Row, SchemaLoad, SqliteCatalog, Value, TEMP_DB_ID,
};

/// Stands where the name of a table stands, so that a view which nobody has settled is an error for those who use it.
const NOT_SETTLED: &str =
    "the view was not read to its end: close all connections of this database and open it again";

/// The name of the view that the statement at work has made and settled already.
pub(crate) type Made = Arc<Mutex<Option<String>>>;

/// The engine cannot always work out the columns of this view at once.
pub(super) fn may_fail(sql: &str) -> bool {
    Tokens::of(sql).any(|token| {
        matches!(token, Token::Word(word) if word.eq_ignore_ascii_case("using") || word.eq_ignore_ascii_case("natural"))
    })
}

pub(super) fn stand_in(query: &mut Select) -> Result<()> {
    if let Some(Cmd::Stmt(Stmt::Select(other))) =
        parse(&format!("SELECT * FROM \"{NOT_SETTLED}\""))?.0
    {
        *query = other;
    }
    Ok(())
}

fn stands_in(query: &Select) -> bool {
    let OneSelect::Select {
        from: Some(from), ..
    } = &query.body.select
    else {
        return false;
    };
    matches!(from.select.as_ref(), SelectTable::Table(name, ..) if name.name.as_str() == NOT_SETTLED)
}

/// The query as the engine has to run it.
fn query(view: &View) -> Result<Select> {
    if stands_in(&view.select_stmt) {
        if let Some(Cmd::Stmt(Stmt::CreateView { select, .. })) = definition(&view.sql)?.0 {
            return Ok(select);
        }
    }
    Ok(view.select_stmt.clone())
}

/// Gives all views their queries and columns. The engine does not look at them again when a table changes that they read.
pub(crate) fn settle_all(schema: &mut Schema) -> Result<()> {
    let views = schema
        .views(NamespaceId::ROOT)
        .map(|(name, _)| name.to_owned())
        .collect();
    settle(schema, None, views)
}

/// Gives these views their queries and columns, after those that they read. `main`: they are temporary, and can read what is there.
fn settle(schema: &mut Schema, main: Option<&Schema>, views: Vec<String>) -> Result<()> {
    let mut seen = HashSet::new();
    let mut open: Vec<_> = views.into_iter().map(|name| (name, None)).collect();
    while let Some((name, read)) = open.pop() {
        if let Some(query) = read {
            fill(schema, main, &name, query);
            continue;
        }
        let Some(view) = schema.get_view(NamespaceId::ROOT, &name) else {
            continue; // a table, or nothing
        };
        // Views in a circle end here as well. They have no columns, like all that cannot work.
        if seen.insert(name.clone()) {
            let query = query(&view)?;
            drop(view);
            if let Some(view) = schema.view_mut(NamespaceId::ROOT, &name) {
                Arc::make_mut(view).columns.clear();
            }
            let tables = referenced_tables(schema.ident_rules(), &query);
            open.push((name, Some(query)));
            open.extend(tables.into_iter().map(|(_, table)| (table, None)));
        }
    }
    Ok(())
}

fn fill(schema: &mut Schema, main: Option<&Schema>, name: &str, query: Select) {
    let mut columns = columns(schema, main, &query).unwrap_or_default();
    // It stands for those of something that is not there.
    if columns
        .iter()
        .any(|column| column.name.as_deref() == Some("*"))
    {
        columns.clear();
    }
    if let Some(view) = schema.view_mut(NamespaceId::ROOT, name) {
        let view = Arc::make_mut(view);
        if !view.explicit_columns.is_empty() {
            columns.truncate(view.explicit_columns.len());
        }
        for (column, name) in columns.iter_mut().zip(&view.explicit_columns) {
            column.name = Some(name.clone());
        }
        (view.select_stmt, view.columns) = (query, columns);
    }
}

fn columns(schema: &Schema, main: Option<&Schema>, query: &Select) -> Result<alloc::Vec<Column>> {
    let Some(main) = main else {
        return extract_view_columns(NamespaceId::ROOT, query, schema)?.flat_columns();
    };
    let mut both = schema.try_clone()?;
    for (_, name) in referenced_tables(schema.ident_rules(), query) {
        if both.has_table(NamespaceId::ROOT, &name)
            || both.get_view(NamespaceId::ROOT, &name).is_some()
        {
            continue;
        }
        if let Some(table) = main.get_table(NamespaceId::ROOT, &name) {
            both.insert_table(NamespaceId::ROOT, name, table);
        } else if let Some(view) = main.get_view(NamespaceId::ROOT, &name) {
            both.add_view(NamespaceId::ROOT, View::clone(&view))?;
        }
    }
    columns(&both, None, query)
}

/// The way in which SQLite keeps a schema in the file. The views are settled whenever it has been read.
pub(super) struct Rows;

impl Catalog for Rows {
    fn emit(
        &self,
        program: &mut ProgramBuilder,
        context: &CmdContext<'_>,
        command: &CatalogCmd<'_>,
    ) -> Result<()> {
        SqliteCatalog.emit(program, context, command)?;
        if let CatalogCmd::CreateView(view) = command {
            // The engine reads the row of the view after this, and then nothing can come any more that settles it. So it is read
            // here already, and passed over there.
            let (db, name) = (context.database_id, view.written_name.as_str());
            let main = (db == TEMP_DB_ID).then(|| context.connection.current_schema());
            program.emit_insn(Insn::CatalogApply {
                db,
                apply: Arc::new(Begin),
                value_regs: Vec::new(),
            });
            program.emit_insn(Insn::ParseSchema {
                db,
                where_clause: Some(format!(
                    "name = '{}' AND type = 'view'",
                    name.replace('\'', "''")
                )),
                trigger_target_database_id: None,
            });
            let settle = Settle {
                name: name.to_owned(),
                main,
            };
            program.emit_insn(Insn::CatalogApply {
                db,
                apply: Arc::new(settle),
                value_regs: Vec::new(),
            });
        }
        Ok(())
    }

    /// The engine takes these steps when it has read a schema, at the opening and later.
    fn load_steps(&self) -> Vec<Box<dyn LoadStep>> {
        vec![Box::new(SettleAll)]
    }
}

struct SettleAll;

impl LoadStep for SettleAll {
    fn next_query(&mut self, load: &mut SchemaLoad) -> Result<Option<LoadQuery>> {
        if load.schema().views(NamespaceId::ROOT).next().is_some() {
            settle_all(load.schema_mut()?)?;
        }
        Ok(None)
    }

    fn row(&mut self, _load: &mut SchemaLoad, _row: &Row) -> Result<()> {
        Ok(())
    }
}

/// Forgets what an earlier run of the statement has left, which did not come to its end.
#[derive(Debug)]
struct Begin;

impl CatalogApply for Begin {
    fn apply(&self, _schema: &mut Schema, _values: &[Value]) -> Result<()> {
        with_made(|made| *made = None);
        Ok(())
    }
}

/// The view that the statement has just made.
struct Settle {
    name: String,
    main: Option<Arc<Schema>>,
}

impl fmt::Debug for Settle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Settle").field(&self.name).finish()
    }
}

impl CatalogApply for Settle {
    fn apply(&self, schema: &mut Schema, _values: &[Value]) -> Result<()> {
        settle(
            schema,
            self.main.as_deref(),
            vec![self.name.to_ascii_lowercase()],
        )?;
        with_made(|made| *made = Some(self.name.clone()));
        Ok(())
    }
}

/// Whether this row was read already by the statement at work.
pub(super) fn is_made(name: &str) -> bool {
    with_made(|made| made.take_if(|made| made == name).is_some())
}

fn with_made<T>(look: impl FnOnce(&mut Option<String>) -> T) -> T {
    SCENE.with_borrow(|scene| look(&mut scene.made.lock().unwrap_or_else(PoisonError::into_inner)))
}
