//! Conditions that the engine computes wrong as they are written. They get another form that says the same.
//!
//! * `x IN (SELECT .. EXCEPT ..)`. The engine would compare `x` with the values as they are stored, and not as `=` does. It does what
//!   it should for `x IN (SELECT * FROM (SELECT .. EXCEPT ..))`.
//! * `NOT EXISTS (..)` beside a second `EXISTS`, `NOT EXISTS` or `IN (SELECT ..)`. The engine makes joins of all these. If that of the
//!   `NOT EXISTS` is a hash join, it gives its rows only behind the loop over the outer table, and the next join goes on with that
//!   loop as soon as it has decided about the first of them: the others are lost.
//!
//!   A hash join needs an `=` between the two tables, and the engine does without one if a subquery reads the outer table. So it
//!   gets one that is always true: `EXISTS (SELECT p.a)` for a condition `s.k = p.a`. The name is copied from inside the
//!   `NOT EXISTS`, and means the same outside if it is not that of the table inside.
//!
//!   Where no column says to which outer table it belongs, as in `k = a`, only the schema tells which one is the outer one. Such a
//!   condition becomes `k >= a AND k <= a`. That is the same for all values, `NULL` too, and no `=`.
//! * `p.id = (SELECT max(o.x) FROM o WHERE o.y = r.z)` in a query over several tables, or another comparison with what a subquery
//!   gives. The engine can look up the rows of `p` by this value. If it collects them for a hash join, it does so before it has run
//!   the subquery, and finds none. So there is no hash join in such a query: another `EXISTS`, as above, reads one column of each
//!   table that its conditions name.
//!
//! Whether a subquery reads the tables around it can depend on the schema, and nothing here does. So this is done for some that do
//! not. It costs little: the engine looks up the rows by an index then, or by one that it makes for the statement.

use super::lower;
use super::outer::joins_right;
use super::terms::{and, denied, each_part, grouped, inner, inner_mut, parts, query};
use super::walk::{self, Conditions, Visitor};
use turso_core::ast::{
    As, CompoundOperator, Expr, FromClause, JoinConstraint, Name, OneSelect, Operator,
    ResultColumn, Select, SelectTable, Stmt, UnaryOperator,
};
use turso_core::{walk_expr, walk_expr_mut, Result, WalkControl};

pub(super) fn statement(statement: &mut Stmt) -> Result<()> {
    walk::statement(&mut Rephrase, statement)
}

struct Rephrase;

impl Visitor for Rephrase {
    fn list(&mut self, list: &mut Select) {
        if list
            .body
            .compounds
            .iter()
            .any(|part| part.operator == CompoundOperator::Except)
        {
            let inside = std::mem::replace(list, query(vec![ResultColumn::Star]));
            if let OneSelect::Select { from, .. } = &mut list.body.select {
                let inside = SelectTable::Select {
                    select: inside,
                    alias: None,
                    lateral: false,
                };
                *from = Some(FromClause {
                    select: Box::new(inside),
                    joins: Vec::new(),
                });
            }
        }
    }

    fn conditions(&mut self, block: Conditions<'_>) {
        let (mut lists, mut tables) = (Vec::new(), usize::from(block.changes));
        if let Some(from) = block.from {
            // The engine makes no join of a subquery beside them, and one that reads their tables is an error.
            if joins_right(from) {
                return;
            }
            tables += on(from, &mut lists);
        }
        lists.extend(block.condition);
        let looks_up = tables > 1 && lists.iter().any(|list| looks_up(list, block.results));
        let is_join = |part: &&Expr| {
            matches!(
                denied(part).unwrap_or(part),
                Expr::Exists(_) | Expr::InSelect { .. }
            )
        };
        if !looks_up
            && lists
                .iter()
                .flat_map(|list| parts(list))
                .filter(is_join)
                .count()
                < 2
        {
            return;
        }
        for list in lists {
            let mut read = Vec::new();
            if looks_up {
                columns(list)
                    .into_iter()
                    .for_each(|column| take(column, &mut read));
            }
            each_part(list, |part| {
                if let Expr::Unary(UnaryOperator::Not, denied) = part {
                    if let Expr::Exists(inside) = inner_mut(denied) {
                        no_hash_join(inside, &mut read);
                    }
                }
            });
            if !read.is_empty() {
                let columns = read
                    .into_iter()
                    .map(|column| ResultColumn::Expr(Box::new(column), None))
                    .collect();
                and(list, Expr::Exists(Box::new(query(columns))));
            }
        }
    }
}

/// Can one of these conditions look up rows by what a subquery gives? Those that only say which rows are right cannot.
fn looks_up(list: &Expr, results: &[ResultColumn]) -> bool {
    let mut ahead = vec![list];
    while let Some(next) = ahead.pop() {
        match inner(next) {
            Expr::Binary(left, Operator::And | Operator::Or, right) => {
                ahead.extend([&**left, &**right])
            }
            Expr::Unary(UnaryOperator::Not, denied) => ahead.push(denied),
            Expr::Exists(_) | Expr::InSelect { .. } => {}
            other if has_query(other, results) => return true,
            _ => {}
        }
    }
    false
}

/// There is a subquery in it, or in a result that it calls by its name.
fn has_query(expression: &Expr, results: &[ResultColumn]) -> bool {
    let named = |name: &Name| {
        results.iter().any(|result| match result {
            ResultColumn::Expr(value, Some(As::As(alias) | As::Elided(alias))) => {
                lower(alias) == lower(name) && has_query(value, &[])
            }
            _ => false,
        })
    };
    let mut found = false;
    // This cannot fail: the function gives no error.
    let _ = walk_expr(expression, &mut |part| {
        found |= match part {
            Expr::Exists(_) | Expr::Subquery(_) | Expr::InSelect { .. } => true,
            Expr::Id(name) | Expr::Name(name) => named(name),
            _ => false,
        };
        Ok(WalkControl::Continue)
    });
    found
}

/// The conditions of all joins. Says how many tables there are.
fn on<'a>(from: &'a mut FromClause, lists: &mut Vec<&'a mut Expr>) -> usize {
    let FromClause { select, joins } = from;
    let mut tables = vec![&mut **select];
    for join in joins {
        tables.push(&mut join.table);
        if let Some(JoinConstraint::On(condition)) = &mut join.constraint {
            lists.push(condition);
        }
    }
    let count = |table: &'a mut SelectTable| match table {
        SelectTable::Sub(from, _) => on(from, lists),
        _ => 1,
    };
    tables.into_iter().map(count).sum()
}

/// Takes care that no `=` in the query of a `NOT EXISTS` can become a hash join with a table around it. `read`: one column of each
/// of these tables.
fn no_hash_join(inside: &mut Select, read: &mut Vec<Expr>) {
    let OneSelect::Select {
        from: Some(from),
        where_clause: Some(condition),
        ..
    } = &mut inside.body.select
    else {
        return;
    };
    // The engine makes a join only of a query with one table.
    let own = match (&*from.select, &from.joins[..]) {
        (SelectTable::Table(_, Some(As::As(alias) | As::Elided(alias)), _), []) => lower(alias),
        (SelectTable::Table(name, ..), []) => lower(&name.name),
        _ => return,
    };
    // This cannot fail: the function gives no error.
    let _ = walk_expr_mut(condition, &mut |part| {
        let Expr::Binary(left, Operator::Equals, right) = part else {
            return Ok(WalkControl::Continue);
        };
        // `(a, b) = (c, d)` is compared as it stands.
        if [&*left, &*right]
            .iter()
            .any(|side| matches!(inner(side), Expr::Parenthesized(_)))
        {
            return Ok(WalkControl::SkipChildren);
        }
        let sides = [columns(left), columns(right)];
        let other = |column: &&Expr| table(column).is_some_and(|table| table != own);
        let others: Vec<&Expr> = sides.iter().flatten().copied().filter(other).collect();
        others.iter().for_each(|column| take(column, read));
        let has_own = |side: &Vec<&Expr>| side.iter().any(|column| table(column).is_some());
        if others.is_empty()
            && sides.iter().all(|side| !side.is_empty())
            && !sides.iter().all(has_own)
        {
            let compared = |operator| Expr::Binary(left.clone(), operator, right.clone());
            let both = Expr::Binary(
                Box::new(compared(Operator::GreaterEquals)),
                Operator::And,
                Box::new(compared(Operator::LessEquals)),
            );
            *part = grouped(both);
            return Ok(WalkControl::SkipChildren);
        }
        Ok(WalkControl::Continue)
    });
}

/// One column of each table is enough. One that does not name its table can belong to any of them.
fn take(column: &Expr, read: &mut Vec<Expr>) {
    let key = |column: &Expr| match column {
        Expr::DoublyQualified(database, table, _) => {
            (Some(lower(database)), Some(lower(table)), None)
        }
        Expr::Qualified(table, _) => (None, Some(lower(table)), None),
        Expr::Id(column) | Expr::Name(column) => (None, None, Some(lower(column))),
        _ => (None, None, None),
    };
    let own = key(column);
    // Among several tables, `rowid` alone belongs to the only one that has one, and that has nobody for a hash join.
    let is_rowid = own
        .2
        .as_deref()
        .is_some_and(|name| matches!(name, "rowid" | "oid" | "_rowid_"));
    if !is_rowid && read.iter().all(|known| key(known) != own) {
        read.push(column.clone());
    }
}

/// The table that a column names.
fn table(column: &Expr) -> Option<String> {
    match column {
        Expr::Qualified(table, _) | Expr::DoublyQualified(_, table, _) => Some(lower(table)),
        _ => None,
    }
}

/// All columns of an expression.
fn columns(expression: &Expr) -> Vec<&Expr> {
    let mut found = Vec::new();
    // This cannot fail: the function gives no error.
    let _ = walk_expr(expression, &mut |part| {
        if matches!(
            part,
            Expr::Id(_) | Expr::Name(_) | Expr::Qualified(..) | Expr::DoublyQualified(..)
        ) {
            found.push(part);
        }
        Ok(WalkControl::Continue)
    });
    found
}
