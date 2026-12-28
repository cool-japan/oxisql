//! Partial indexes: a query reads through one only where this module says that it may.
//!
//! A partial index holds the rows for which its `WHERE` is true. A query may read through it if it wants no other rows, and that
//! has to follow from its own conditions. The engine takes conditions for a proof that are none, such as that of a `NOT EXISTS`
//! or of an outer join, and loses rows then. So it does not get to see the `WHERE` of an index as it is: in its memory every part
//! `P` is `NOT (NOT (P))`. That is the same truth, so that all writes keep the index as before, but it follows from no condition.
//! Where a condition does prove `P`, this module puts `NOT (NOT (P))` beside it, and that is what the engine finds.
//!
//! (`+(+(P))` would do, too, but then the engine could not guess any more how few rows an index holds.)
//!
//! What keeps this right:
//!
//! * **A term that is added follows from its neighbour.** It stands in the list of conditions, joined by `AND`, in which the one
//!   stands that proves it, and it is made of a copy of that condition: `C` becomes `C AND NOT (NOT (C))`, and `X = 5` becomes
//!   `X = 5 AND NOT (NOT (X IS NOT NULL))`. A list is true for the same rows as before, whatever its names mean and whatever the schema
//!   is. What is known about the indexes only decides whether it is worth it.
//! * **A term is about a table whose rows it filters.** That is a table of the same `FROM` which no outer join can leave out, or, in
//!   the `ON` of a `LEFT JOIN`, the one on its right.
//! * **It is about this table in every schema.** What is known about the indexes can be out of date when the engine compiles a
//!   statement once more. A name goes to a table around the query only if that of the query itself has no such column. So nothing is
//!   added where the name of the table means another one around it. A column that stands alone, in a query with one table, gets the
//!   name of that table in the term: either both are the same column, or the statement is an error.
//! * **Nobody else writes this form.** Where a statement has a `NOT` behind a `NOT`, it gets a `+` between them.
//! * **It is not in the file.** The text of an index stays that of the user. `ALTER TABLE` makes new texts out of those that it
//!   reads, and gets to see them as they are.

use super::order::Tables;
use super::terms::{and, denied, grouped, inner, parts};
use super::walk::{self, Visitor};
use super::{lower, rephrase};
use std::collections::{HashMap, HashSet};
use turso_core::ast::{
    As, Expr, FromClause, Indexed, InsertBody, JoinConstraint, JoinOperator, JoinType,
    LikeOperator, Literal, Name, OneSelect, Operator, QualifiedName, SelectTable, Stmt, TriggerCmd,
    UnaryOperator, Upsert, With,
};
use turso_core::{walk_expr_mut, Result, WalkControl};

/// The parts of what partial indexes say, by the names of their tables. The names are in small letters.
#[derive(Default)]
pub(crate) struct Partial {
    tables: HashMap<String, Vec<Expr>>,
    /// What decides whether rows are read in the order of an index.
    pub(crate) ordered: Tables,
}

impl Partial {
    /// Takes in the `WHERE` of an index as the engine has it. `false` if it is not in the form that only this module writes.
    pub(crate) fn add(&mut self, table: &str, predicate: &Expr) -> bool {
        let mut closed = true;
        let known = self.tables.entry(table.to_ascii_lowercase()).or_default();
        for part in parts(predicate) {
            closed &= is_closed(part);
            match comparable(part, &|name| Some(column(name))) {
                Some(part) if !known.contains(&part) => known.push(part),
                _ => {}
            }
        }
        closed
    }

    fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }
}

/// Hides the `WHERE` of an index from the proofs of the engine.
pub(super) fn close(predicate: &mut Expr) {
    let closed = parts(predicate)
        .into_iter()
        .map(|part| closed(part.clone()));
    if let Some(all) =
        closed.reduce(|all, part| Expr::Binary(Box::new(all), Operator::And, Box::new(part)))
    {
        *predicate = all;
    }
}

/// Does that for a definition out of a file, and makes what a view or a trigger will run a statement [of a user](own).
pub(super) fn stored(definition: &mut Stmt) -> Result<()> {
    match definition {
        Stmt::CreateIndex {
            where_clause: Some(predicate),
            ..
        } => {
            close(predicate);
            Ok(())
        }
        Stmt::CreateView { .. } | Stmt::CreateTrigger { .. } => own(definition),
        _ => Ok(()),
    }
}

/// Takes care that no condition of the user has the form that this module gives to its own, and corrects what the engine would
/// compute wrong as it is written.
pub(super) fn own(statement: &mut Stmt) -> Result<()> {
    walk::statement(&mut Own, statement)?;
    rephrase::statement(statement)?;
    match statement {
        Stmt::Insert {
            body: InsertBody::Select(_, upsert),
            ..
        } => target(upsert),
        Stmt::CreateTrigger { commands, .. } => {
            for command in commands {
                if let TriggerCmd::Insert { upsert, .. } = command {
                    target(upsert);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// `ON CONFLICT (..) WHERE P` names an index, and reads nothing.
fn target(upsert: &mut Option<Box<Upsert>>) {
    let mut next = upsert.as_deref_mut();
    while let Some(upsert) = next {
        if let Some(predicate) = upsert
            .index
            .as_mut()
            .and_then(|index| index.where_clause.as_mut())
        {
            close(predicate);
        }
        next = upsert.next.as_deref_mut();
    }
}

/// Adds the terms that open partial indexes to the engine. Says how many.
pub(super) fn prove(statement: &mut Stmt, partial: &Partial) -> Result<usize> {
    if partial.is_empty() {
        return Ok(0);
    }
    let mut proofs = Proofs {
        partial,
        common: HashSet::new(),
        around: Vec::new(),
        bodies: 0,
        everywhere: Names::new(),
        collects: true,
        added: 0,
    };
    walk::statement(&mut proofs, statement)?;
    (proofs.collects, proofs.common) = (false, HashSet::new());
    let (table, indexed) = match &*statement {
        Stmt::Update(update) if update.from.is_none() => (Some(&update.tbl_name), &update.indexed),
        Stmt::Delete {
            tbl_name, indexed, ..
        } => (Some(tbl_name), indexed),
        _ => (None, &None),
    };
    let changed = table
        .filter(|_| *indexed != Some(Indexed::NotIndexed))
        .map(Source::changed);
    walk::statement(&mut proofs, statement)?;
    if let Some(table) = changed {
        let condition = match statement {
            Stmt::Update(update) => update.where_clause.as_deref_mut(),
            Stmt::Delete { where_clause, .. } => where_clause.as_deref_mut(),
            _ => None,
        };
        if let Some(condition) = condition {
            proofs.extend(condition, &[&table], Alone::Outside);
        }
    }
    Ok(proofs.added)
}

/// Puts a `+` between two `NOT`.
struct Own;

impl Visitor for Own {
    fn expression(&mut self, expression: &mut Expr) {
        apart(expression);
    }
}

/// A table: its database, if that is named, and its name.
pub(super) type Table = (Option<String>, String);

/// The names by which tables are called, and what they mean. `None`: no table, or not always the same one.
type Names = HashMap<String, Option<Table>>;

/// One table of a `FROM`.
pub(super) struct Source {
    /// The name by which its columns are called.
    pub(super) alias: String,
    /// `None`: a query, or something else that has no index.
    pub(super) table: Option<Table>,
    /// It is not `NOT INDEXED`.
    pub(super) indexed: bool,
}

impl Source {
    fn changed(name: &QualifiedName) -> Self {
        let table = (name.namespace.as_ref().map(lower), lower(&name.name));
        Self {
            alias: name.alias.as_ref().map_or_else(|| table.1.clone(), lower),
            table: Some(table),
            indexed: true,
        }
    }

    /// `common`: the names of the queries of a `WITH`.
    pub(super) fn of(table: &SelectTable, common: &HashSet<String>) -> Option<Self> {
        let named = |alias: &Option<As>| match alias {
            Some(As::As(name) | As::Elided(name)) => Some(lower(name)),
            _ => None,
        };
        let other = |alias: Option<String>| Self {
            alias: alias.unwrap_or_default(),
            table: None,
            indexed: false,
        };
        Some(match table {
            SelectTable::Table(name, alias, indexed) => {
                let mut table = Self::changed(name);
                table.alias = named(alias).unwrap_or(table.alias);
                table.table = table
                    .table
                    .filter(|(database, name)| database.is_some() || !common.contains(name));
                table.indexed = *indexed != Some(Indexed::NotIndexed);
                table
            }
            SelectTable::TableCall(name, _, alias) => {
                other(named(alias).or_else(|| Some(lower(&name.name))))
            }
            SelectTable::Select { alias, .. } => other(named(alias)),
            SelectTable::Sub(..) => return None,
        })
    }

    /// Takes its name in with those that are there.
    fn into_names(self, names: &mut Names) {
        let known = names
            .entry(self.alias)
            .or_insert_with(|| self.table.clone());
        if *known != self.table {
            *known = None;
        }
    }
}

/// How the tables of a `FROM` come together.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Join {
    Inner,
    /// Rows of the tables before it come even if this one has none for them.
    Left,
}

impl Join {
    /// `None` if a row can lack another table than the one on the right, or if a name can stand for two columns.
    fn of(operator: &JoinOperator, constraint: &Option<JoinConstraint>) -> Option<Self> {
        if matches!(constraint, Some(JoinConstraint::Using(_))) {
            return None;
        }
        match operator {
            JoinOperator::Comma | JoinOperator::TypedJoin(None) => Some(Self::Inner),
            JoinOperator::TypedJoin(Some(kind))
                if kind.intersects(JoinType::NATURAL | JoinType::RIGHT) =>
            {
                None
            }
            JoinOperator::TypedJoin(Some(kind)) if kind.contains(JoinType::LEFT) => {
                Some(Self::Left)
            }
            JoinOperator::TypedJoin(Some(kind)) if kind.contains(JoinType::OUTER) => None,
            JoinOperator::TypedJoin(Some(_)) => Some(Self::Inner),
        }
    }
}

struct Proofs<'a> {
    partial: &'a Partial,
    /// The names of all queries that a `WITH` has defined so far: they are no tables.
    common: HashSet<String>,
    /// The names that can be used where the way is now, by the query to which they belong.
    around: Vec<Names>,
    /// In how many queries of a `WITH` the way is. They see the tables around the places where they are used, too.
    bodies: usize,
    /// The names of the whole statement.
    everywhere: Names,
    /// This is the first way, which only collects them.
    collects: bool,
    added: usize,
}

/// To what a column belongs that has no table before it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Alone {
    /// To one of several tables.
    Unknown,
    /// To the only table that there is.
    Outside,
    /// To the only table of this query, or to one around it.
    Inside,
}

impl Visitor for Proofs<'_> {
    fn with(&mut self, with: &With) {
        self.common
            .extend(with.ctes.iter().map(|query| lower(&query.tbl_name)));
    }

    fn body(&mut self, name: Option<&Name>) {
        self.bodies = if name.is_some() {
            self.bodies + 1
        } else {
            self.bodies.saturating_sub(1)
        };
    }

    fn enter(&mut self, block: &OneSelect) {
        let from = match block {
            OneSelect::Select { from, .. } => from.as_ref(),
            OneSelect::Values(_) => None,
        };
        self.names(from, None);
    }

    fn rows(&mut self, table: &QualifiedName, from: Option<&FromClause>) {
        self.names(from, Some(Source::changed(table)));
    }

    fn done(&mut self) {
        self.around.pop();
    }

    fn leave(&mut self, block: &mut OneSelect) {
        self.around.pop();
        if let (
            OneSelect::Select {
                from: Some(from),
                where_clause,
                ..
            },
            false,
        ) = (block, self.collects)
        {
            self.block(from, where_clause.as_deref_mut());
        }
    }
}

impl Proofs<'_> {
    /// Takes in the names of the tables that can be used from now on.
    fn names(&mut self, from: Option<&FromClause>, other: Option<Source>) {
        let mut all = from
            .map(|from| names(from, &self.common))
            .unwrap_or_default();
        if let Some(other) = other {
            other.into_names(&mut all);
        }
        if self.collects {
            for (alias, table) in &all {
                Source {
                    alias: alias.clone(),
                    table: table.clone(),
                    indexed: false,
                }
                .into_names(&mut self.everywhere);
            }
        }
        self.around.push(all);
    }

    fn block(&mut self, from: &mut FromClause, condition: Option<&mut Expr>) {
        let joins: Option<Vec<Join>> = from
            .joins
            .iter()
            .map(|join| Join::of(&join.operator, &join.constraint))
            .collect();
        let tables = std::iter::once(&from.select).chain(from.joins.iter().map(|join| &join.table));
        let tables: Option<Vec<Source>> = tables
            .map(|table| Source::of(table, &self.common))
            .collect();
        let (Some(joins), Some(tables)) = (joins, tables) else {
            return;
        };
        if tables
            .iter()
            .map(|table| &table.alias)
            .collect::<HashSet<_>>()
            .len()
            < tables.len()
        {
            return;
        }
        let joined = |number: usize| {
            number
                .checked_sub(1)
                .map_or(Join::Inner, |join| joins[join])
        };
        let always = tables
            .iter()
            .enumerate()
            .filter(|(number, _)| joined(*number) == Join::Inner);
        let always: Vec<&Source> = always.map(|(_, table)| table).collect();
        let alone = match tables.len() {
            1 if self.around.is_empty() && self.bodies == 0 => Alone::Outside,
            1 => Alone::Inside,
            _ => Alone::Unknown,
        };
        for (number, join) in from.joins.iter_mut().enumerate() {
            if let Some(JoinConstraint::On(condition)) = &mut join.constraint {
                match joins[number] {
                    Join::Inner => self.extend(condition, &always, Alone::Unknown),
                    Join::Left => self.extend(condition, &[&tables[number + 1]], Alone::Unknown),
                }
            }
        }
        if let Some(condition) = condition {
            self.extend(condition, &always, alone);
        }
    }

    /// Adds to a list of conditions what follows from them about these tables.
    fn extend(&mut self, list: &mut Expr, tables: &[&Source], alone: Alone) {
        let mut terms = Vec::new();
        for table in tables
            .iter()
            .filter(|table| table.indexed && self.is_clear(table))
        {
            let known = table
                .table
                .as_ref()
                .and_then(|(_, name)| self.partial.tables.get(name));
            let own = |name: &Expr| match name {
                Expr::Qualified(of, column) if of.as_str().eq_ignore_ascii_case(&table.alias) => {
                    Some(lower(column))
                }
                Expr::Id(column) if alone != Alone::Unknown => Some(lower(column)),
                _ => None,
            };
            for wanted in known.into_iter().flatten() {
                let proof = parts(list).into_iter().find_map(|condition| {
                    let itself = std::iter::once_with(|| condition.clone());
                    let mut terms = itself
                        .chain(not_null(condition).into_iter().flatten())
                        .map(closed);
                    terms.find(|term| comparable(term, &own).as_ref() == Some(wanted))
                });
                terms.extend(proof.map(|term| match alone {
                    Alone::Inside => with_table(term, &table.alias),
                    _ => term,
                }));
            }
        }
        self.added += terms.len();
        terms.into_iter().for_each(|term| and(list, term));
    }

    /// The name of the table means this one and no other, wherever it can be used.
    fn is_clear(&self, table: &Source) -> bool {
        let same = |names: &Names| {
            names
                .get(&table.alias)
                .is_none_or(|other| other.is_some() && *other == table.table)
        };
        self.around.iter().all(same) && (self.bodies == 0 || same(&self.everywhere))
    }
}

/// Every column that stands alone gets the name of this table.
fn with_table(mut term: Expr, table: &str) -> Expr {
    // This cannot fail: the function gives no error.
    let _ = walk_expr_mut(&mut term, &mut |part| {
        if let Expr::Id(column) = part {
            *part = Expr::Qualified(Name::exact(table.to_owned()), column.clone());
        }
        Ok(WalkControl::Continue)
    });
    term
}

/// What a condition says besides, if it is true: that these columns are not `NULL`.
fn not_null(condition: &Expr) -> Option<Vec<Expr>> {
    let sides = match inner(condition) {
        Expr::Binary(
            left,
            Operator::Equals
            | Operator::NotEquals
            | Operator::Less
            | Operator::LessEquals
            | Operator::Greater
            | Operator::GreaterEquals,
            right,
        ) => vec![left, right],
        // Not with `NOT`: nothing is in an empty list, not even `NULL`.
        Expr::InList {
            lhs, not: false, ..
        }
        | Expr::InSelect {
            lhs, not: false, ..
        }
        | Expr::Between {
            lhs, not: false, ..
        }
        | Expr::Like {
            lhs,
            not: false,
            op: LikeOperator::Like | LikeOperator::Glob,
            ..
        } => vec![lhs],
        _ => return None,
    };
    let columns = sides
        .into_iter()
        .filter(|side| matches!(***side, Expr::Id(_) | Expr::Qualified(..)));
    Some(
        columns
            .map(|column| Expr::NotNull(column.clone()))
            .collect(),
    )
}

/// The names of the tables of a `FROM`.
fn names(from: &FromClause, common: &HashSet<String>) -> Names {
    let mut all = Names::new();
    for table in std::iter::once(&from.select).chain(from.joins.iter().map(|join| &join.table)) {
        match (&**table, Source::of(table, common)) {
            (_, Some(source)) => source.into_names(&mut all),
            (SelectTable::Sub(from, alias), None) => {
                all.extend(names(from, common));
                if let Some(As::As(name) | As::Elided(name)) = alias {
                    all.insert(lower(name), None);
                }
            }
            _ => {}
        }
    }
    all
}

/// It has the form that only this module writes.
fn is_closed(part: &Expr) -> bool {
    denied(part).and_then(denied).is_some()
}

/// Puts a `+` between this `NOT` and one that follows. That changes no value.
fn apart(expression: &mut Expr) {
    if is_closed(expression) {
        if let Expr::Unary(_, second) = expression {
            let one = std::mem::replace(&mut **second, Expr::Parenthesized(Vec::new()));
            **second = Expr::Unary(UnaryOperator::Positive, Box::new(grouped(one)));
        }
    }
}

fn not(expression: Expr) -> Expr {
    Expr::Unary(UnaryOperator::Not, Box::new(grouped(expression)))
}

/// The form in which the engine gets to see a part of a `WHERE`. A test for `NULL` can be written in several ways, and here it gets
/// always the same: the engine compares the terms part by part.
fn closed(mut part: Expr) -> Expr {
    // This cannot fail: the function gives no error.
    let _ = walk_expr_mut(&mut part, &mut |part| {
        apart(part);
        if let Expr::Binary(tested, operator @ (Operator::Is | Operator::IsNot), other) = part {
            if matches!(**other, Expr::Literal(Literal::Null)) {
                let tested = std::mem::replace(tested, Box::new(Expr::Parenthesized(Vec::new())));
                *part = if *operator == Operator::Is {
                    Expr::IsNull(tested)
                } else {
                    Expr::NotNull(tested)
                };
            }
        }
        Ok(WalkControl::Continue)
    });
    not(not(part))
}

/// The column that an expression in the text of an index names.
pub(super) fn column(name: &Expr) -> String {
    match name {
        Expr::Id(column)
        | Expr::Name(column)
        | Expr::Qualified(_, column)
        | Expr::DoublyQualified(_, _, column) => lower(column),
        _ => String::new(),
    }
}

/// The expression without its parentheses, and with every column in the form that `column` gives to it. `None` if that knows
/// one of the names not, or if there is a query in it.
pub(super) fn comparable(
    expression: &Expr,
    column: &dyn Fn(&Expr) -> Option<String>,
) -> Option<Expr> {
    let (mut all, mut known) = (expression.clone(), true);
    let walked = walk_expr_mut(&mut all, &mut |part| {
        while let Expr::Parenthesized(one) = part {
            match one.pop() {
                Some(only) if one.is_empty() => *part = *only,
                last => {
                    one.extend(last);
                    break;
                }
            }
        }
        match part {
            Expr::Id(_) | Expr::Name(_) | Expr::Qualified(..) | Expr::DoublyQualified(..) => {
                match column(part) {
                    Some(name) => *part = Expr::Id(Name::exact(name)),
                    None => known = false,
                }
            }
            Expr::Exists(_) | Expr::Subquery(_) | Expr::InSelect { .. } => known = false,
            Expr::FunctionCall { name, .. } => *name = Name::exact(lower(name)),
            _ => {}
        }
        Ok(WalkControl::Continue)
    });
    Some(all).filter(|_| known && walked.is_ok())
}
