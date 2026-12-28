//! What the engine reads, corrected where it understands a definition differently than SQLite does.
//!
//! Which indexes a table has by itself, and which column is another name for its rowid, is not written into a database file:
//! whoever opens it works it out from the text of `CREATE TABLE`. The engine comes to other results for some texts. It would
//! refuse sound files then, and SQLite would call its own files damaged.
//!
//! The engine cannot change the rows of a table `WITHOUT ROWID`. So a new one gets a rowid and an index for its key: that is the
//! same table for every statement, and only takes more room. Those in files of other programs are only read: see [`Hidden`].

use crate::file::definition::{Collation, Part, Table};
use crate::file::hidden::{unreadable, Hidden};
use crate::link::guard::named;
use crate::sql::{Change, Token, Tokens};
use std::cell::RefCell;
use std::sync::{Arc, OnceLock};
use turso_core::ast::{
    Cmd, ColumnDefinition, CreateTableBody, Expr, Literal, Name, PragmaBody, QualifiedName,
    ResolveType, SortOrder, Stmt, TriggerCmd, Update,
};
use turso_core::schema::{BTreeTable, ConstraintPlacement, UniqueSet, UniqueSetColumn};
use turso_core::{dialect, Catalog, Dialect, Func, LimboError, Result};
use turso_sqlite::SqliteDialect;

mod grammar;
mod limited;
mod order;
pub(crate) mod outer;
mod partial;
mod rephrase;
mod terms;
#[cfg(test)]
mod tests;
mod views;
mod walk;

pub(crate) use order::{sort_definitions, Tables};
pub(crate) use partial::Partial;
pub(crate) use views::{settle_all, Made};

/// What SQLite makes of the first statement of a text, and where that ends. All of the engine that knows the language stands in
/// this module: the crates `turso_sqlite` and `turso_macros` are used nowhere else.
pub(crate) fn parse(sql: &str) -> Result<(Option<Cmd>, usize)> {
    grammar::read(sql)
}

/// The column that has to be the rowid for an `UPDATE` or `DELETE` with `LIMIT`. `None`: this is no such statement.
pub(crate) fn finds_by(sql: &str) -> Option<&'static str> {
    limited::rewritten(sql).map(|_| limited::ROWID)
}

/// A definition out of the schema, as the engine has to run it.
fn definition(sql: &str) -> Result<(Option<Cmd>, usize)> {
    let (mut command, used) = parse(sql)?;
    if let Some(text) = grammar::without_other_collations(sql) {
        (command, _) = parse(&text)?;
    }
    if let Some(Cmd::Stmt(definition)) = &mut command {
        partial::stored(definition)?;
        refuse_joins(definition)?;
    }
    Ok((command, used))
}

/// The dialect of the engine, for texts that are read as SQLite reads them.
struct Reader;

#[turso_macros::delegate(to = SqliteDialect)]
impl Dialect for Reader {
    fn parse(&self, sql: &str) -> Result<(Option<Cmd>, usize)> {
        parse(sql)
    }

    fn parse_internal(&self, sql: &str) -> Result<(Option<Cmd>, usize)> {
        parse(sql)
    }
}

/// Stands before the text of a table that is to be made exactly as it says, `WITHOUT ROWID` too.
pub(crate) const AS_IT_IS: &str = "/* as it is */ ";

/// The SQL of SQLite, for one database.
#[derive(Default)]
pub(crate) struct Sqlite {
    /// The key of a table takes `NULL`. SQLite does not allow that, but in an index it is an entry like any other, and
    /// [`build`](crate::file::build) fills one as if it were a table.
    nulls_in_keys: bool,
    /// What the engine has not got to see in the database.
    hidden: OnceLock<Arc<Hidden>>,
}

impl Sqlite {
    pub(crate) fn new(nulls_in_keys: bool) -> Self {
        Self {
            nulls_in_keys,
            ..Self::default()
        }
    }

    /// To be called before the first statement.
    pub(crate) fn hide(&self, hidden: Arc<Hidden>) {
        let _ = self.hidden.set(hidden);
    }

    pub(crate) fn hidden(&self) -> Arc<Hidden> {
        self.hidden.get().cloned().unwrap_or_default()
    }
}

#[turso_macros::delegate(to = SqliteDialect)]
impl Dialect for Sqlite {
    fn name(&self) -> &'static str {
        SqliteDialect.name()
    }

    fn parse(&self, sql: &str) -> Result<(Option<Cmd>, usize)> {
        if let Some(rest) = sql.strip_prefix(AS_IT_IS) {
            let (command, used) = parse(rest)?;
            return Ok((command, AS_IT_IS.len() + used));
        }
        let (mut command, used) = parse(sql)?;
        if let Some(
            Cmd::Stmt(statement)
            | Cmd::Explain(statement)
            | Cmd::ExplainQueryPlan {
                stmt: statement, ..
            },
        ) = &mut command
        {
            grammar::check(statement, sql.get(..used).unwrap_or(sql))?;
            // The file gets the text of an index, a view or a trigger from here.
            if !matches!(
                statement,
                Stmt::CreateIndex { .. } | Stmt::CreateView { .. } | Stmt::CreateTrigger { .. }
            ) {
                partial::own(statement)?;
                let known = SCENE.with_borrow(|scene| scene.partial.clone());
                let added = partial::prove(statement, &known)? + order::sort(statement, &known)?;
                SCENE.with_borrow_mut(|scene| scene.added += added);
            }
        }
        if !matches!(command, Some(Cmd::Stmt(Stmt::CreateTable { .. }))) {
            return Ok((command, used));
        }
        let Some(mut definition) = sql.get(..used).and_then(Table::of) else {
            return Ok((command, used));
        };
        check(&definition)?;
        if let Some(text) = definition.with_rowid(sql) {
            (command, _) = parse(&text)?;
            definition = Table::of(&text).unwrap_or(definition);
        }
        if let Some(Cmd::Stmt(Stmt::CreateTable {
            body: CreateTableBody::ColumnsAndConstraints { columns, .. },
            ..
        })) = &mut command
        {
            name_the_rowid(columns, &definition);
        }
        Ok((command, used))
    }

    /// The form of a pragma that is a table, such as `pragma_table_info('t')`, runs the pragma as a statement of the engine.
    fn parse_internal(&self, sql: &str) -> Result<(Option<Cmd>, usize)> {
        let (mut command, used) = parse(sql)?;
        match &mut command {
            Some(Cmd::Stmt(Stmt::Pragma { name, body })) => {
                let about = body.as_ref().and_then(|body| match body {
                    PragmaBody::Equals(value) | PragmaBody::Call(value) => named(value),
                });
                self.hidden()
                    .may_ask(name.name.as_str(), about.as_deref())
                    .map_err(LimboError::ParseError)?;
            }
            Some(Cmd::Stmt(Stmt::Update(update))) => keep_text(update),
            Some(Cmd::Stmt(_)) if SCENE.with_borrow(|scene| scene.alters) => {}
            Some(Cmd::Stmt(Stmt::CreateView { view_name, .. }))
                if views::is_made(view_name.name.as_str()) =>
            {
                // The engine passes over a row that says something else.
                return Ok((Some(Cmd::Stmt(Stmt::Commit { name: None })), used));
            }
            Some(Cmd::Stmt(Stmt::CreateView { select, .. })) if views::may_fail(sql) => {
                views::stand_in(select)?
            }
            Some(Cmd::Stmt(_)) => return definition(sql),
            _ => {}
        }
        Ok((command, used))
    }

    fn catalog(&self) -> &dyn Catalog {
        &views::Rows
    }

    fn parse_table_sql(&self, sql: &str, root_page: i64) -> Result<BTreeTable> {
        let other = grammar::without_other_collations(sql);
        let text = other.as_deref().unwrap_or(sql);
        let mut table = BTreeTable::from_stored_sql(&Reader, text, root_page, false)?;
        if let Some(definition) = Table::of(sql) {
            correct(&mut table, &definition, sql)?;
        }
        if self.nulls_in_keys {
            table
                .columns_mut()
                .iter_mut()
                .for_each(|column| column.set_notnull(false));
            // The engine finds the place of a row while it checks the key, which it does not do if there is a NULL in it. With
            // this clause it looks for the place once more. It does not replace anything in a table WITHOUT ROWID.
            if !table.has_rowid {
                table.rowid_alias_conflict_clause = Some(ResolveType::Replace);
            }
        }
        Ok(table)
    }

    fn parse_table_sql_ast(&self, sql: &str) -> Result<Stmt> {
        dialect::reject_postgres_table_sql(sql)?;
        dialect::parse_table_sql_ast(&Reader, sql)
    }

    fn table_sql_for_replay(&self, sql: &str) -> Result<String> {
        dialect::reject_postgres_table_sql(sql)?;
        let sql = dialect::table_sql_for_replay(&Reader, sql)?;
        Ok(match Table::of(&sql) {
            Some(table) if table.without_rowid => format!("{AS_IT_IS}{sql}"),
            _ => sql,
        })
    }

    /// SQLite keeps the text as the user has written it.
    fn format_table_sql(
        &self,
        input: &str,
        tbl_name: &QualifiedName,
        body: &CreateTableBody,
    ) -> Result<String> {
        let stored = || match input.strip_prefix(AS_IT_IS) {
            Some(text) => Table::of(text)?.stored(text),
            None => {
                let table = Table::of(input)?;
                match table.with_rowid(input) {
                    Some(text) => Table::of(&text)?.stored(&text),
                    None => table.stored(input),
                }
            }
        };
        match stored() {
            Some(text) => Ok(text),
            None => SqliteDialect.format_table_sql(input, tbl_name, body),
        }
    }

    /// `ALTER TABLE` changes a definition, but not the form of the table.
    fn format_rewritten_table_sql(&self, stmt: &Stmt) -> Result<String> {
        SqliteDialect.format_rewritten_table_sql(stmt)
    }

    fn resolve_function(&self, name: &str, arg_count: usize) -> Result<Option<Func>> {
        if name.eq_ignore_ascii_case("group_concat") && !matches!(arg_count, 1 | 2) {
            // The engine says the same, and prints the number before.
            return Err(LimboError::ParseError(format!(
                "wrong number of arguments to function {name}()"
            )));
        }
        SqliteDialect.resolve_function(name, arg_count)
    }
}

/// What has to be known here about the statement that the engine compiles or runs.
#[derive(Default)]
pub(crate) struct Scene {
    /// The partial indexes that it can read through.
    pub(crate) partial: Arc<Partial>,
    /// It is an `ALTER TABLE`. That makes new texts out of those in the file, and has to see them as they are.
    pub(crate) alters: bool,
    /// The text of a table, and what the statement does to its columns: only the place of the column changes in the text, as with
    /// SQLite. The engine writes the whole text anew, without the comments and the names of the constraints, and with the types
    /// in its own spelling.
    pub(crate) changing: Option<(String, Change)>,
    /// How many terms have been added to it.
    pub(crate) added: usize,
    pub(crate) made: Made,
}

thread_local! {
    static SCENE: RefCell<Scene> = RefCell::default();
}

/// As long as this lives, the engine is at work on this thread for one statement.
pub(crate) struct AtWork;

impl AtWork {
    pub(crate) fn on(scene: Scene) -> Self {
        SCENE.set(scene);
        Self
    }

    /// Whether something was [added](partial::prove) to the statement.
    pub(crate) fn has_added(&self) -> bool {
        SCENE.with_borrow(|scene| scene.added > 0)
    }

    /// From now on nothing is added any more.
    pub(crate) fn add_nothing(&self) {
        SCENE.with_borrow_mut(|scene| (scene.partial, scene.added) = Default::default());
    }
}

impl Drop for AtWork {
    fn drop(&mut self) {
        SCENE.take();
    }
}

fn lower(name: &Name) -> String {
    name.as_str().to_ascii_lowercase()
}

/// A trigger with a join that the engine would [answer wrong](outer) ends the statement that fires it.
fn refuse_joins(definition: &mut Stmt) -> Result<()> {
    if !matches!(definition, Stmt::CreateTrigger { .. }) || !outer::look(definition, &|_| None)?.0 {
        return Ok(());
    }
    let error = format!("SELECT RAISE(ABORT, '{}')", outer::REFUSED);
    let Some(Cmd::Stmt(Stmt::Select(error))) = parse(&error)?.0 else {
        return Ok(());
    };
    if let Stmt::CreateTrigger { commands, .. } = definition {
        *commands = vec![TriggerCmd::Select(error)];
    }
    let in_condition = outer::look(definition, &|_| None)?.0;
    if let (Stmt::CreateTrigger { when_clause, .. }, true) = (definition, in_condition) {
        *when_clause = None;
    }
    Ok(())
}

/// The engine gets this view or trigger in another form than the one in its text.
pub(crate) fn rewrites(text: &str) -> Result<bool> {
    Ok(definition(text)?.0 != parse(text)?.0)
}

/// The definition names a collation that only the program knows which has made the file.
pub(crate) fn has_other_collation(definition: &str) -> bool {
    grammar::without_other_collations(definition).is_some()
}

/// `update` writes the new text of a table into the schema.
fn keep_text(update: &mut Update) {
    SCENE.with_borrow(|scene| {
        let Some((old, change)) = &scene.changing else {
            return;
        };
        for set in &mut update.sets {
            let Expr::Literal(Literal::String(literal)) = set.expr.as_mut() else {
                continue;
            };
            let written = Tokens::of(literal).next().and_then(Token::text);
            let written = written.as_deref().and_then(Table::of);
            let kept = Table::changed(old, change).filter(|text| {
                // It has to be the same table for everybody who reads it.
                Table::of(text)
                    .zip(written.as_ref())
                    .is_some_and(|(kept, written)| {
                        let names = |table: &Table| {
                            table
                                .columns
                                .iter()
                                .map(|column| column.name.clone())
                                .collect::<Vec<_>>()
                        };
                        names(&kept) == names(written) && kept.rowid == written.rowid
                    })
            });
            if let Some(text) = kept {
                *literal = format!("'{}'", text.replace('\'', "''"));
            }
        }
    });
}

/// Refuses what SQLite refuses and the engine would take, and what the engine would make a wrong file of.
fn check(definition: &Table) -> Result<()> {
    let refused = |text: &str| Err(LimboError::ParseError(text.to_owned()));
    if definition.autoincrement && definition.without_rowid {
        return refused("AUTOINCREMENT not allowed on WITHOUT ROWID tables");
    }
    if definition.autoincrement && definition.rowid.is_none() {
        return refused("AUTOINCREMENT is only allowed on an INTEGER PRIMARY KEY");
    }
    let columns = |number: usize| definition.keys[number].parts.iter().map(Part::column);
    let twice = |number: usize| (0..number).any(|before| columns(before).eq(columns(number)));
    if (0..definition.keys.len()).any(twice) {
        return refused(
            "two keys over the same columns that differ only in COLLATE are not supported",
        );
    }
    Ok(())
}

/// The engine takes `INTEGER(11) PRIMARY KEY` for the rowid, and `"INTEGER" PRIMARY KEY` not. SQLite does the opposite. This is
/// only for the statement that makes the table: the file gets the text as it is written.
fn name_the_rowid(columns: &mut [ColumnDefinition], definition: &Table) {
    let [key] = definition.primary_key()[..] else {
        return;
    };
    let Some(declared) = columns
        .get_mut(key)
        .and_then(|column| column.col_type.as_mut())
    else {
        return;
    };
    if definition.rowid == Some(key) {
        declared.name = "INTEGER".to_owned();
        declared.size = None;
    } else if declared.name.eq_ignore_ascii_case("integer") {
        declared.name = "INT".to_owned();
    }
}

/// Gives a table of the engine the rowid and the indexes that its definition has for SQLite.
fn correct(table: &mut BTreeTable, definition: &Table, sql: &str) -> Result<()> {
    if let Some(reason) = unreadable(definition) {
        // Those that are in a file are hidden.
        let name = definition.stored(sql).unwrap_or_default();
        return Err(LimboError::ParseError(format!(
            "OxiSQL cannot read a table WITHOUT ROWID, because {reason}: {name}"
        )));
    }
    let is_rowid = |number: usize| definition.rowid == Some(number);
    if table
        .columns()
        .iter()
        .enumerate()
        .any(|(number, column)| column.is_rowid_alias() != is_rowid(number))
    {
        for (number, column) in table.columns_mut().iter_mut().enumerate() {
            column.set_rowid_alias(is_rowid(number));
        }
    }
    // Only a table can name the collations of the engine.
    let known = BTreeTable::from_stored_sql(
        &SqliteDialect,
        "CREATE TABLE c (a COLLATE BINARY, b COLLATE NOCASE, c COLLATE RTRIM)",
        0,
        false,
    )?;
    let column = |part: &Part| {
        let column = &definition.columns[part.column()?];
        let place = match part.collation {
            Collation::Binary => 0,
            Collation::NoCase => 1,
            Collation::RTrim => 2,
        };
        Some(UniqueSetColumn {
            name: column.name.to_ascii_lowercase(),
            sort_order: if part.descending {
                SortOrder::Desc
            } else {
                SortOrder::Asc
            },
            collation: known.columns()[place].text_collation(),
            nulls_order: None,
        })
    };
    // The key of a table WITHOUT ROWID is the table, and the engine does not get to see its other indexes.
    let keys = definition.keys.iter().filter(|_| !definition.without_rowid);
    let set = |parts: &[Part], conflict: Option<&str>| UniqueSet {
        columns: parts.iter().filter_map(column).collect(),
        // The engine would take the order of the columns from another place.
        is_primary_key: false,
        placement: ConstraintPlacement::Table,
        constraint_name: None,
        conflict_clause: conflict.and_then(resolution),
    };
    let place =
        |key: &crate::file::definition::Key| key.conflict.clone().and_then(|place| sql.get(place));
    table.unique_sets = keys.map(|key| set(&key.parts, place(key))).collect();
    Ok(())
}

/// The word behind `ON CONFLICT`.
fn resolution(word: &str) -> Option<ResolveType> {
    Some(match word.to_ascii_lowercase().as_str() {
        "rollback" => ResolveType::Rollback,
        "abort" => ResolveType::Abort,
        "fail" => ResolveType::Fail,
        "ignore" => ResolveType::Ignore,
        "replace" => ResolveType::Replace,
        _ => return None,
    })
}
