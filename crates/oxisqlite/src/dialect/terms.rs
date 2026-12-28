//! The conditions of a list that are joined by `AND`, and what they are made of.

use turso_core::ast::{Expr, OneSelect, Operator, ResultColumn, Select, SelectBody, UnaryOperator};

/// The conditions of a list.
pub(super) fn parts(list: &Expr) -> Vec<&Expr> {
    let (mut found, mut ahead) = (Vec::new(), vec![list]);
    while let Some(next) = ahead.pop() {
        match inner(next) {
            Expr::Binary(left, Operator::And, right) => ahead.extend([&**right, &**left]),
            part => found.push(part),
        }
    }
    found
}

/// The same, to change them.
pub(super) fn each_part<'a>(list: &'a mut Expr, mut change: impl FnMut(&'a mut Expr)) {
    let mut ahead = vec![list];
    while let Some(next) = ahead.pop() {
        match inner_mut(next) {
            Expr::Binary(left, Operator::And, right) => ahead.extend([&mut **right, &mut **left]),
            part => change(part),
        }
    }
}

/// What stands in parentheses.
pub(super) fn inner(mut expression: &Expr) -> &Expr {
    while let Expr::Parenthesized(one) = expression {
        match &one[..] {
            [only] => expression = only,
            _ => break,
        }
    }
    expression
}

/// The same, to change it.
pub(super) fn inner_mut(expression: &mut Expr) -> &mut Expr {
    if !matches!(expression, Expr::Parenthesized(one) if one.len() == 1) {
        return expression;
    }
    match expression {
        Expr::Parenthesized(one) => inner_mut(&mut one[0]),
        other => other,
    }
}

/// What `NOT` denies.
pub(super) fn denied(expression: &Expr) -> Option<&Expr> {
    match expression {
        Expr::Unary(UnaryOperator::Not, denied) => Some(inner(denied)),
        _ => None,
    }
}

pub(super) fn grouped(expression: Expr) -> Expr {
    match expression {
        Expr::Parenthesized(_) => expression,
        _ => Expr::Parenthesized(vec![Box::new(expression)]),
    }
}

/// Adds a condition to a list.
pub(super) fn and(list: &mut Expr, term: Expr) {
    let before = std::mem::replace(list, Expr::Parenthesized(Vec::new()));
    *list = Expr::Binary(Box::new(grouped(before)), Operator::And, Box::new(term));
}

/// `SELECT` with these columns, and without a table.
pub(super) fn query(columns: Vec<ResultColumn>) -> Select {
    let select = OneSelect::Select {
        distinctness: None,
        columns,
        from: None,
        where_clause: None,
        group_by: None,
        window_clause: Vec::new(),
    };
    Select {
        with: None,
        body: SelectBody {
            select,
            compounds: Vec::new(),
        },
        order_by: Vec::new(),
        limit: None,
    }
}
