//! Reads the rows that a query wants and sorts them, where the engine would walk through a whole table because an index has them in
//! the right order.
//!
//! ```sql
//! SELECT * FROM job WHERE owner = ? AND state = ? ORDER BY id
//! ```
//!
//! With an index on `(owner, state)` and one for `id`, the engine takes that for `id`: it counts for it what it would cost to sort the
//! whole table, and not only the rows that are found. That goes for `GROUP BY`, `min` and `max`, too. Such a query becomes
//! `ORDER BY +id`. That is the same order, with the same collation, but no index has it.
//!
//! Which way is better is worked out as SQLite does it (`whereLoopAddBtree` and `whereSortingCost`), with the results of `ANALYZE` if
//! there are some, and with SQLite's default numbers if not. So `WHERE flag = ? ORDER BY id LIMIT 10` goes on reading in the order
//! of `id` if `ANALYZE` has found that half of the rows have this flag.
//!
//! What is known here about the tables can be out of date when the engine compiles a statement once more. Then it is a slower way, and
//! no other answer.
//!
//! Views and triggers are changed in the memory of the connection only. Their texts in the file stay as they were written.

use super::lower;
use super::partial::{comparable, Partial, Source};
use super::terms::{inner, inner_mut, parts};
use super::walk::{self, Visitor};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use turso_core::ast::{
    As, Expr, FromClause, JoinConstraint, JoinOperator, JoinType, Literal, NullsOrder, OneSelect,
    Operator, Over, ResultColumn, Select, SortOrder, SortedColumn, Stmt, UnaryOperator, Window,
    With,
};
use turso_core::namespace::NamespaceId;
use turso_core::schema::Schema;
use turso_core::{walk_expr, walk_expr_mut, Result, WalkControl};

/// Rows of a table that nobody has counted, and those that SQLite expects for one value of `x IN (SELECT ..)`.
const ROWS: f64 = 1_000_000.0;
const IN_QUERY: f64 = 25.0;
/// What a row costs in an index, and what it costs more to fetch it from the table.
const IN_INDEX: f64 = 1.3;
const FROM_TABLE: f64 = 3.0;

/// The tables of the database that have an index, by their names in small letters.
#[derive(Default)]
pub(crate) struct Tables(HashMap<String, Table>);

struct Table {
    rows: f64,
    columns: HashSet<String>,
    /// The column that is another name for the rowid.
    rowid: Option<String>,
    indexes: Vec<Index>,
}

struct Index {
    /// `None`: an expression, or a column with another collation than its own.
    columns: Vec<Option<(String, SortOrder)>>,
    /// How many rows there are for one value of the first column, of the first two, and so on.
    rows: Vec<f64>,
    unique: bool,
    /// The parts of its `WHERE`.
    only: Vec<Option<Expr>>,
}

impl Tables {
    pub(crate) fn of(schema: &Schema) -> Self {
        let mut all = HashMap::new();
        for index in schema.all_indexes() {
            if index.index_method.is_some() {
                continue;
            }
            let Some(definition) = schema.get_btree_table(NamespaceId::ROOT, &index.table_name)
            else {
                continue;
            };
            let known = schema
                .analyze_stats
                .table_stats(NamespaceId::ROOT, &index.table_name);
            let table = all
                .entry(index.table_name.to_ascii_lowercase())
                .or_insert_with(|| Table {
                    rows: known
                        .and_then(|known| known.row_count)
                        .map_or(ROWS, |rows| rows as f64),
                    columns: definition
                        .columns()
                        .iter()
                        .filter_map(|column| column.name.as_deref())
                        .map(str::to_ascii_lowercase)
                        .collect(),
                    rowid: definition
                        .get_rowid_alias_column()
                        .and_then(|(_, column)| column.name.as_deref())
                        .map(str::to_ascii_lowercase),
                    indexes: Vec::new(),
                });
            let columns = index.columns.iter().map(|column| {
                let own = definition.columns().get(column.pos_in_table)?;
                let plain = column.expr.is_none() && own.collation() == column.collation;
                plain.then(|| (column.name.to_ascii_lowercase(), column.order))
            });
            let rows = known
                .and_then(|known| known.index_stat(&index.name))
                .map(|known| &known.avg_rows_per_distinct_prefix[..])
                .unwrap_or_default();
            table.indexes.push(Index {
                columns: columns.collect(),
                rows: rows.iter().map(|rows| *rows as f64).collect(),
                unique: index.unique,
                only: index
                    .where_clause
                    .iter()
                    .flat_map(|only| parts(only))
                    .map(|part| comparable(part, &|name| Some(super::partial::column(name))))
                    .collect(),
            });
        }
        Self(all)
    }
}

/// Does the same as [`sort`] for the views and triggers that the engine has in its memory.
pub(crate) fn sort_definitions(schema: &mut Schema) -> Result<()> {
    let tables = Tables::of(schema);
    let mut sorts = Sorts::new(&tables);
    let mut views = Vec::new();
    for (name, view) in schema.views(NamespaceId::ROOT) {
        let mut query = view.select_stmt.clone();
        walk::select(&mut sorts, &mut query)?;
        if std::mem::take(&mut sorts.changed) > 0 {
            views.push((name.to_owned(), query));
        }
    }
    let mut triggers = Vec::new();
    for trigger in schema.triggers(NamespaceId::ROOT) {
        let mut commands = trigger.commands.clone();
        walk::commands(&mut sorts, &mut commands)?;
        if std::mem::take(&mut sorts.changed) > 0 {
            triggers.push((trigger.name.clone(), commands));
        }
    }
    for (name, query) in views {
        if let Some(view) = schema.view_mut(NamespaceId::ROOT, &name) {
            Arc::make_mut(view).select_stmt = query;
        }
    }
    for (name, commands) in triggers {
        if let Some(trigger) = schema.trigger_mut(NamespaceId::ROOT, &name) {
            Arc::make_mut(trigger).commands = commands;
        }
    }
    Ok(())
}

/// Changes what the engine would read in the wrong way. Says how many places.
pub(super) fn sort(statement: &mut Stmt, partial: &Partial) -> Result<usize> {
    let mut sorts = Sorts::new(&partial.ordered);
    if !sorts.tables.0.is_empty() {
        walk::statement(&mut sorts, statement)?;
    }
    Ok(sorts.changed)
}

struct Sorts<'a> {
    tables: &'a Tables,
    /// The names of all queries of a `WITH`: they are no tables.
    common: HashSet<String>,
    changed: usize,
}

impl Visitor for Sorts<'_> {
    fn with(&mut self, with: &With) {
        self.common
            .extend(with.ctes.iter().map(|query| lower(&query.tbl_name)));
    }

    fn query(&mut self, query: &mut Select) {
        if let Some(wanted) = self.wanted(query) {
            self.changed += usize::from(change(query, wanted));
        }
    }
}

/// Which expression loses its order.
struct Wanted {
    place: Place,
    term: usize,
    /// It is written otherwise there: `ORDER BY 2`, or by the name of a result.
    column: Expr,
}

#[derive(Clone, Copy)]
enum Place {
    Order,
    Group,
    /// `min` or `max`.
    End,
    Window,
}

/// What a query is sorted by.
enum By<'a> {
    Order(Vec<(&'a Expr, SortOrder)>),
    Group(Vec<(&'a Expr, SortOrder)>),
    /// `min` or `max`.
    End(&'a Expr),
    /// All windows, if they are the same one: its `PARTITION BY`, and its `ORDER BY` behind that.
    Window(Vec<(&'a Expr, SortOrder)>),
}

impl<'a> Sorts<'a> {
    fn new(tables: &'a Tables) -> Self {
        Self {
            tables,
            common: HashSet::new(),
            changed: 0,
        }
    }

    fn wanted(&self, query: &Select) -> Option<Wanted> {
        let OneSelect::Select {
            columns: results,
            from: Some(from),
            where_clause,
            ..
        } = &query.body.select
        else {
            return None;
        };
        let condition = where_clause.as_deref()?;
        if !query.body.compounds.is_empty() {
            return None;
        }
        let by = by(query, results)?;
        let block = Block::of(self, from, condition)?;
        let terms: Vec<(&Expr, SortOrder)> = match &by {
            By::Order(terms) => terms
                .iter()
                .map(|(term, order)| Some((result(term, results)?, *order)))
                .collect::<Option<_>>()?,
            By::Group(terms) | By::Window(terms) => terms.clone(),
            By::End(column) => vec![(*column, SortOrder::Asc)],
        };
        let mut place = None;
        let mut names = Vec::new();
        for (term, order) in &terms {
            let (table, name) = block.column(term)?;
            if *place.get_or_insert(table) != table {
                return None;
            }
            names.push((name, *order));
        }
        let place = place?;
        let table = block.tables[place].1?;
        let given = block.given(place);
        let kept: Vec<&(String, SortOrder)> = names
            .iter()
            .filter(|(name, _)| !given.same.contains(name))
            .collect();
        let limit = match &by {
            By::Order(_) => query.limit.as_ref().map(|limit| match inner(&limit.expr) {
                Expr::Literal(Literal::Numeric(rows)) => rows.parse().unwrap_or(f64::MAX),
                _ => f64::MAX,
            }),
            _ => None,
        };
        let width = (results.len() as f64 + 59.0) / 30.0;
        let sorted = |rows: f64| match by {
            By::End(_) => 0.0,
            _ => sorting(rows, width, limit),
        };
        let walk = table.in_order(&given, &kept)?;
        let search = table.search(&given)?;
        if search.cost + sorted(search.rows) >= walk {
            return None;
        }
        let term = names
            .iter()
            .position(|(name, _)| !given.same.contains(name))?;
        Some(Wanted {
            place: match by {
                By::Order(_) => Place::Order,
                By::Group(_) => Place::Group,
                By::End(_) => Place::End,
                By::Window(_) => Place::Window,
            },
            term,
            column: terms[term].0.clone(),
        })
    }
}

/// `ORDER BY`, `GROUP BY`, or the only result if that is `min` or `max` of a column.
fn by<'a>(query: &'a Select, results: &'a [ResultColumn]) -> Option<By<'a>> {
    let OneSelect::Select { group_by, .. } = &query.body.select else {
        return None;
    };
    if let Some(group) = group_by.as_ref().filter(|group| !group.exprs.is_empty()) {
        let terms = group.exprs.iter().map(|term| (&**term, SortOrder::Asc));
        return Some(By::Group(terms.collect()));
    }
    if group_by.is_some() {
        return None;
    }
    let windows = windows(query, results)?;
    match windows.first() {
        None => {}
        Some(Window {
            base: None,
            partition_by,
            order_by,
            ..
        }) if windows.iter().all(|one| *one == windows[0]) => {
            let mut terms: Vec<_> = partition_by
                .iter()
                .map(|term| (&**term, SortOrder::Asc))
                .collect();
            terms.extend(sorted(order_by)?);
            return (!terms.is_empty()).then_some(By::Window(terms));
        }
        _ => return None,
    }
    if !query.order_by.is_empty() {
        return sorted(&query.order_by).map(By::Order);
    }
    match results {
        [ResultColumn::Expr(only, _)] => end(only).map(By::End),
        _ => None,
    }
}

/// The terms of an `ORDER BY`. `None`: `NULL` does not come where an index has it.
fn sorted(terms: &[SortedColumn]) -> Option<Vec<(&Expr, SortOrder)>> {
    let each = terms.iter().map(|term| {
        let order = term.order.unwrap_or(SortOrder::Asc);
        let usual = match order {
            SortOrder::Asc => NullsOrder::First,
            SortOrder::Desc => NullsOrder::Last,
        };
        term.nulls
            .is_none_or(|nulls| nulls == usual)
            .then_some((&*term.expr, order))
    });
    each.collect()
}

/// The windows of a query. `None`: one of them is named, but not here.
fn windows<'a>(query: &'a Select, results: &'a [ResultColumn]) -> Option<Vec<&'a Window>> {
    let OneSelect::Select { window_clause, .. } = &query.body.select else {
        return None;
    };
    let mut all: Vec<&Window> = window_clause.iter().map(|one| &one.window).collect();
    let results = results.iter().filter_map(|one| match one {
        ResultColumn::Expr(value, _) => Some(&**value),
        _ => None,
    });
    let mut known = true;
    for expression in results.chain(query.order_by.iter().map(|term| &*term.expr)) {
        // This cannot fail: the function gives no error.
        let _ = walk_expr(expression, &mut |part| {
            if let Expr::FunctionCall { filter_over, .. }
            | Expr::FunctionCallStar { filter_over, .. } = part
            {
                match filter_over.over_clause.as_deref() {
                    Some(Over::Window(window)) => all.push(window),
                    Some(Over::Name(name)) => {
                        known &= window_clause
                            .iter()
                            .any(|one| lower(&one.name) == lower(name));
                    }
                    None => {}
                }
            }
            Ok(WalkControl::Continue)
        });
    }
    known.then_some(all)
}

/// The argument of `min` or `max`.
fn end(result: &Expr) -> Option<&Expr> {
    match inner(result) {
        Expr::FunctionCall {
            name,
            distinctness: None,
            args,
            order_by,
            ..
        } if args.len() == 1
            && order_by.is_empty()
            && matches!(&lower(name)[..], "min" | "max") =>
        {
            args.first().map(|only| &**only)
        }
        _ => None,
    }
}

/// What a term of an `ORDER BY` means that names a result, or says its number.
fn result<'a>(term: &'a Expr, results: &'a [ResultColumn]) -> Option<&'a Expr> {
    match inner(term) {
        Expr::Literal(Literal::Numeric(number)) => {
            let number: usize = number.parse().ok()?;
            let before = results.get(..number)?;
            match before.last()? {
                ResultColumn::Expr(value, _)
                    if before
                        .iter()
                        .all(|one| matches!(one, ResultColumn::Expr(..))) =>
                {
                    Some(value)
                }
                _ => None,
            }
        }
        Expr::Id(name) => {
            let mut named = results.iter().filter_map(|one| match one {
                ResultColumn::Expr(value, Some(As::As(alias) | As::Elided(alias)))
                    if lower(alias) == lower(name) =>
                {
                    Some(&**value)
                }
                _ => None,
            });
            Some(named.next().unwrap_or(term))
        }
        _ => Some(term),
    }
}

/// Writes the `+`.
fn change(query: &mut Select, wanted: Wanted) -> bool {
    let Wanted {
        place,
        term,
        column,
    } = wanted;
    let mut changed = false;
    let mut write = |place: Option<&mut Box<Expr>>| {
        if let Some(place) = place {
            **place = Expr::Unary(UnaryOperator::Positive, Box::new(column.clone()));
            changed = true;
        }
    };
    let OneSelect::Select {
        columns: results,
        group_by,
        window_clause,
        ..
    } = &mut query.body.select
    else {
        return false;
    };
    match place {
        Place::Order => write(query.order_by.get_mut(term).map(|term| &mut term.expr)),
        Place::Group => write(
            group_by
                .as_mut()
                .and_then(|group| group.exprs.get_mut(term)),
        ),
        Place::End => {
            if let Some(ResultColumn::Expr(only, _)) = results.first_mut() {
                if let Expr::FunctionCall { args, .. } = inner_mut(only) {
                    write(args.first_mut());
                }
            }
        }
        Place::Window => {
            let mut change = |window: &mut Window| {
                let ahead = window.partition_by.len();
                match term.checked_sub(ahead) {
                    None => write(window.partition_by.get_mut(term)),
                    Some(term) => write(window.order_by.get_mut(term).map(|term| &mut term.expr)),
                }
            };
            window_clause
                .iter_mut()
                .for_each(|one| change(&mut one.window));
            let results = results.iter_mut().filter_map(|one| match one {
                ResultColumn::Expr(value, _) => Some(&mut **value),
                _ => None,
            });
            let sorted = query.order_by.iter_mut().map(|term| &mut *term.expr);
            for expression in results.chain(sorted) {
                // This cannot fail: the function gives no error.
                let _ = walk_expr_mut(expression, &mut |part| {
                    if let Expr::FunctionCall { filter_over, .. }
                    | Expr::FunctionCallStar { filter_over, .. } = part
                    {
                        if let Some(Over::Window(window)) = filter_over.over_clause.as_deref_mut() {
                            change(window);
                        }
                    }
                    Ok(WalkControl::Continue)
                });
            }
        }
    }
    changed
}

/// The tables of a `FROM`, and the conditions that hold for every row.
struct Block<'a> {
    tables: Vec<(Source, Option<&'a Table>)>,
    conditions: Vec<&'a Expr>,
}

/// What the conditions say about the columns of one table.
#[derive(Default)]
struct Given {
    /// These have one value.
    same: HashSet<String>,
    /// These have one out of so many.
    among: HashMap<String, f64>,
    /// These lie between two values, or on one side of one: how many sides are known.
    between: HashMap<String, (bool, bool)>,
    /// All conditions, in the form in which those of the partial indexes are kept.
    all: Vec<Expr>,
}

impl<'a> Block<'a> {
    fn of(sorts: &Sorts<'a>, from: &'a FromClause, condition: &'a Expr) -> Option<Self> {
        let mut tables = Vec::new();
        let mut conditions = parts(condition);
        let mut add = |table| {
            let source = Source::of(table, &sorts.common)?;
            let own = source.table.as_ref().filter(|(database, _)| {
                source.indexed && database.as_deref().is_none_or(|name| name == "main")
            });
            let known = own.and_then(|(_, name)| sorts.tables.0.get(name));
            tables.push((source, known));
            Some(())
        };
        add(&from.select)?;
        for join in &from.joins {
            add(&join.table)?;
            let kind = match &join.operator {
                JoinOperator::Comma | JoinOperator::TypedJoin(None) => JoinType::INNER,
                JoinOperator::TypedJoin(Some(kind)) => *kind,
            };
            if kind.intersects(JoinType::NATURAL | JoinType::RIGHT) {
                return None;
            }
            match &join.constraint {
                Some(JoinConstraint::On(on)) if !kind.contains(JoinType::OUTER) => {
                    conditions.extend(parts(on))
                }
                Some(JoinConstraint::Using(_)) => return None,
                _ => {}
            }
        }
        Some(Self { tables, conditions })
    }

    /// The table and the name of a column. `None`: it is something else, or not certain.
    fn column(&self, expression: &Expr) -> Option<(usize, String)> {
        match inner(expression) {
            Expr::Qualified(of, name) => {
                let of = lower(of);
                let place = self.tables.iter().position(|(one, _)| one.alias == of)?;
                let table = self.tables[place].1?;
                Some((place, table.named(lower(name))?))
            }
            Expr::Id(name) => {
                let name = lower(name);
                let mut found = None;
                for (place, (_, table)) in self.tables.iter().enumerate() {
                    // It can belong to a table that is not known here.
                    if let Some(name) = (*table)?.named(name.clone()) {
                        if found.replace((place, name)).is_some() {
                            return None;
                        }
                    }
                }
                found
            }
            _ => None,
        }
    }

    /// It has the same value for all rows of these tables.
    fn is_fixed(&self, expression: &Expr) -> bool {
        let mut fixed = true;
        // This cannot fail: the function gives no error.
        let _ = walk_expr(expression, &mut |part| {
            fixed &= match part {
                Expr::Qualified(of, _) => {
                    let of = lower(of);
                    self.tables.iter().all(|(one, _)| one.alias != of)
                }
                Expr::Id(name) => {
                    let name = lower(name);
                    self.tables.iter().all(|(_, table)| {
                        table.is_some_and(|one| one.named(name.clone()).is_none())
                    })
                }
                Expr::Name(_) | Expr::DoublyQualified(..) => false,
                // Whether it reads these tables is not looked at.
                Expr::Exists(_) | Expr::Subquery(_) | Expr::InSelect { .. } => false,
                _ => true,
            };
            Ok(WalkControl::Continue)
        });
        fixed
    }

    fn given(&self, place: usize) -> Given {
        let mut given = Given::default();
        let own = |expression: &Expr| {
            self.column(expression)
                .filter(|(of, _)| *of == place)
                .map(|(_, name)| name)
        };
        for condition in &self.conditions {
            let known = comparable(condition, &|name| own(name));
            given.all.extend(known);
            match inner(condition) {
                Expr::Binary(left, operator, right) => {
                    let (name, turned) = match (own(left), own(right)) {
                        (Some(name), None) if self.is_fixed(right) => (name, false),
                        (None, Some(name)) if self.is_fixed(left) => (name, true),
                        _ => continue,
                    };
                    let side = match operator {
                        Operator::Equals => {
                            given.same.insert(name);
                            continue;
                        }
                        Operator::Greater | Operator::GreaterEquals => !turned,
                        Operator::Less | Operator::LessEquals => turned,
                        _ => continue,
                    };
                    let known = given.between.entry(name).or_default();
                    match side {
                        true => known.0 = true,
                        false => known.1 = true,
                    }
                }
                Expr::Between {
                    lhs,
                    not: false,
                    start,
                    end,
                } if self.is_fixed(start) && self.is_fixed(end) => {
                    if let Some(name) = own(lhs) {
                        given.between.insert(name, (true, true));
                    }
                }
                Expr::InList {
                    lhs,
                    not: false,
                    rhs,
                } if rhs.iter().all(|value| self.is_fixed(value)) => {
                    given
                        .among
                        .extend(own(lhs).map(|name| (name, rhs.len() as f64)));
                }
                Expr::InSelect {
                    lhs, not: false, ..
                } => given.among.extend(own(lhs).map(|name| (name, IN_QUERY))),
                Expr::IsNull(tested) => {
                    given.same.extend(own(tested));
                }
                _ => {}
            }
        }
        given
    }
}

/// A way to rows of a table.
struct Way {
    rows: f64,
    cost: f64,
}

impl Table {
    /// The name of a column as it is used here. All names of the rowid are one.
    fn named(&self, name: String) -> Option<String> {
        if self.rowid.as_ref() == Some(&name) {
            return Some("rowid".to_owned());
        }
        if self.columns.contains(&name) {
            return Some(name);
        }
        matches!(&name[..], "rowid" | "oid" | "_rowid_").then(|| "rowid".to_owned())
    }

    /// The best way through an index of which the conditions give the first columns.
    fn search(&self, given: &Given) -> Option<Way> {
        let ways = self.indexes.iter().filter_map(|index| {
            let (columns, rows) = index.rows(self, given)?;
            (columns > 0 || rows < index.all(self)).then(|| self.way(rows))
        });
        ways.min_by(|one, other| one.cost.total_cmp(&other.cost))
    }

    fn way(&self, rows: f64) -> Way {
        Way {
            rows,
            cost: rows * (IN_INDEX + FROM_TABLE) + self.rows.max(2.0).log2(),
        }
    }

    /// What it costs to read the rows in this order. `None`: that is not possible.
    fn in_order(&self, given: &Given, wanted: &[&(String, SortOrder)]) -> Option<f64> {
        let first = wanted.first()?;
        let by_rowid = (first.0 == "rowid").then(|| {
            let part = given.part("rowid");
            self.rows * part * FROM_TABLE
        });
        let by_index = self.indexes.iter().filter_map(|index| {
            let (_, rows) = index.rows(self, given)?;
            index.has_order(given, wanted).then(|| self.way(rows).cost)
        });
        by_index.chain(by_rowid).min_by(f64::total_cmp)
    }
}

impl Given {
    /// How many values of a column are wanted.
    fn values(&self, column: &str) -> Option<f64> {
        match self.same.contains(column) {
            true => Some(1.0),
            false => self.among.get(column).copied(),
        }
    }

    /// Which part of the rows lies between the values that are known for a column, as SQLite supposes.
    fn part(&self, column: &str) -> f64 {
        match self.between.get(column) {
            Some((true, true)) => 1.0 / 64.0,
            Some(_) => 0.25,
            None => 1.0,
        }
    }
}

impl Index {
    /// All its rows.
    fn all(&self, table: &Table) -> f64 {
        // SQLite supposes this for a partial index that nobody has counted.
        match self.only.is_empty() {
            true => table.rows,
            false => table.rows / 2.0,
        }
    }

    /// Of how many of its first columns the conditions give the value, and how many rows it has then. `None`: it does not have all
    /// rows that are wanted.
    fn rows(&self, table: &Table, given: &Given) -> Option<(usize, f64)> {
        let has = |part: &Option<Expr>| part.as_ref().is_some_and(|part| given.all.contains(part));
        if !self.only.iter().all(has) {
            return None;
        }
        let (mut columns, mut values) = (0_usize, 1.0);
        for column in &self.columns {
            let Some(count) = column.as_ref().and_then(|(name, _)| given.values(name)) else {
                break;
            };
            values *= count;
            columns += 1;
        }
        let all = self.all(table);
        let mut rows = match columns.checked_sub(1) {
            Some(last) => self.rows.get(last).copied().unwrap_or(all) * values,
            None => all,
        };
        if let Some(Some((name, _))) = self.columns.get(columns) {
            let part = given.part(name);
            if part < 1.0 {
                rows = (rows * part).max(2.0);
            }
        }
        Some((columns, rows.min(all)))
    }

    /// Its rows come in this order, or in the opposite one.
    fn has_order(&self, given: &Given, wanted: &[&(String, SortOrder)]) -> bool {
        let mut own = self
            .columns
            .iter()
            .filter(|column| !matches!(column, Some((name, _)) if given.same.contains(name)));
        let mut turned = None;
        for (name, order) in wanted {
            let forwards = match own.next() {
                Some(Some((column, own))) if column == name => own == order,
                // Behind all its columns stands the rowid. If it is unique, there is nothing left to sort.
                None if self.unique => return true,
                None if name == "rowid" => *order == SortOrder::Asc,
                _ => return false,
            };
            if *turned.get_or_insert(forwards) != forwards {
                return false;
            }
        }
        true
    }
}

/// What SQLite counts for sorting.
fn sorting(rows: f64, width: f64, limit: Option<f64>) -> f64 {
    let twice = if limit.is_some() { 2.0 } else { 1.0 };
    let kept = limit.map_or(rows, |limit| rows.min(limit));
    rows * width * twice * kept.max(2.0).log2()
}
