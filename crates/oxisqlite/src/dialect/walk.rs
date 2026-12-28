//! A way through a whole statement, into all its subqueries.

use turso_core::ast::{
    CreateTableBody, Expr, FromClause, InsertBody, JoinConstraint, Name, OneSelect, QualifiedName,
    ResultColumn, Select, SelectTable, SortedColumn, Stmt, TriggerCmd, Upsert, UpsertDo, With,
};
use turso_core::{walk_expr_mut, Result, WalkControl};

/// What to do on the way.
pub(super) trait Visitor {
    /// The queries of a `WITH`, before all that can name them.
    fn with(&mut self, _with: &With) {}
    /// One of them begins, or ends. It sees the tables around the place where its name is used.
    fn body(&mut self, _name: Option<&Name>) {}
    /// One `SELECT` of a query, before what is in it. What is in the `ORDER BY` belongs to the last one.
    fn enter(&mut self, _block: &OneSelect) {}
    /// The same one behind that.
    fn leave(&mut self, _block: &mut OneSelect) {}
    /// A query in the `FROM` begins, which does not see the tables beside it, or ends.
    fn aside(&mut self, _begins: bool) {}
    /// The conditions of a query, an `UPDATE` or a `DELETE`, behind what is in them.
    fn conditions(&mut self, _conditions: Conditions<'_>) {}
    /// What follows is worked out for each row that the statement changes in this table, joined with those of the `FROM`.
    fn rows(&mut self, _table: &QualifiedName, _from: Option<&FromClause>) {}
    /// That was all of it.
    fn done(&mut self) {}
    /// Every expression, before what is in it.
    fn expression(&mut self, _expression: &mut Expr) {}
    /// A whole query, behind what is in it.
    fn query(&mut self, _query: &mut Select) {}
    /// The query of `x IN (SELECT ..)`, behind what is in it.
    fn list(&mut self, _query: &mut Select) {}
}

/// Those of the joins in a `FROM`, and those of the `WHERE`.
pub(super) struct Conditions<'a> {
    /// What the query gives. A condition can call it by its name.
    pub(super) results: &'a [ResultColumn],
    /// An `UPDATE` or `DELETE`: there is the table that it changes besides those of the `FROM`.
    pub(super) changes: bool,
    pub(super) from: Option<&'a mut FromClause>,
    pub(super) condition: Option<&'a mut Expr>,
}

impl<'a> Conditions<'a> {
    fn of_change(from: Option<&'a mut FromClause>, condition: Option<&'a mut Expr>) -> Self {
        Self {
            results: &[],
            changes: true,
            from,
            condition,
        }
    }
}

/// All that a statement runs, or that a view or a trigger will run.
pub(super) fn statement(visitor: &mut impl Visitor, statement: &mut Stmt) -> Result<()> {
    match statement {
        Stmt::Select(query)
        | Stmt::CreateView { select: query, .. }
        | Stmt::CreateTable {
            body: CreateTableBody::AsSelect(query),
            ..
        } => select(visitor, query),
        Stmt::Insert {
            with,
            body,
            returning,
            tbl_name,
            ..
        } => {
            common(visitor, with)?;
            let upsert = match body {
                InsertBody::Select(query, upsert) => {
                    select(visitor, query)?;
                    upsert.as_deref_mut()
                }
                InsertBody::DefaultValues => None,
            };
            visitor.rows(tbl_name, None);
            conflict(visitor, upsert)?;
            results(visitor, returning)?;
            visitor.done();
            Ok(())
        }
        Stmt::Update(update) => {
            common(visitor, &mut update.with)?;
            visitor.rows(&update.tbl_name, update.from.as_ref());
            for set in &mut update.sets {
                expression(visitor, &mut set.expr)?;
            }
            if let Some(from) = &mut update.from {
                tables(visitor, from)?;
            }
            each(visitor, &mut update.where_clause)?;
            visitor.conditions(Conditions::of_change(
                update.from.as_mut(),
                update.where_clause.as_deref_mut(),
            ));
            results(visitor, &mut update.returning)?;
            visitor.done();
            Ok(())
        }
        Stmt::Delete {
            with,
            where_clause,
            returning,
            tbl_name,
            ..
        } => {
            common(visitor, with)?;
            visitor.rows(tbl_name, None);
            each(visitor, where_clause)?;
            visitor.conditions(Conditions::of_change(None, where_clause.as_deref_mut()));
            results(visitor, returning)?;
            visitor.done();
            Ok(())
        }
        Stmt::CreateTrigger {
            when_clause,
            commands,
            tbl_name,
            ..
        } => {
            visitor.rows(tbl_name, None);
            each(visitor, when_clause)?;
            self::commands(visitor, commands)?;
            visitor.done();
            Ok(())
        }
        _ => Ok(()),
    }
}

/// What a trigger does.
pub(super) fn commands(visitor: &mut impl Visitor, commands: &mut [TriggerCmd]) -> Result<()> {
    for command in commands {
        match command {
            TriggerCmd::Select(query) => select(visitor, query)?,
            TriggerCmd::Insert {
                select: query,
                upsert,
                returning,
                ..
            } => {
                select(visitor, query)?;
                conflict(visitor, upsert.as_deref_mut())?;
                results(visitor, returning)?;
            }
            TriggerCmd::Update {
                tbl_name,
                sets,
                from,
                where_clause,
                ..
            } => {
                visitor.rows(&QualifiedName::single(tbl_name.clone()), from.as_ref());
                for set in sets {
                    expression(visitor, &mut set.expr)?;
                }
                if let Some(from) = from {
                    tables(visitor, from)?;
                }
                each(visitor, where_clause)?;
                visitor.conditions(Conditions::of_change(
                    from.as_mut(),
                    where_clause.as_deref_mut(),
                ));
                visitor.done();
            }
            TriggerCmd::Delete {
                tbl_name,
                where_clause,
            } => {
                visitor.rows(&QualifiedName::single(tbl_name.clone()), None);
                each(visitor, where_clause)?;
                visitor.conditions(Conditions::of_change(None, where_clause.as_deref_mut()));
                visitor.done();
            }
        }
    }
    Ok(())
}

pub(super) fn select(visitor: &mut impl Visitor, query: &mut Select) -> Result<()> {
    common(visitor, &mut query.with)?;
    let rest = query.body.compounds.iter_mut().map(|part| &mut part.select);
    let mut blocks = std::iter::once(&mut query.body.select)
        .chain(rest)
        .peekable();
    while let Some(one) = blocks.next() {
        visitor.enter(one);
        block(visitor, one)?;
        if blocks.peek().is_none() {
            sorted(visitor, &mut query.order_by)?;
            if let Some(limit) = &mut query.limit {
                expression(visitor, &mut limit.expr)?;
                each(visitor, &mut limit.offset)?;
            }
        }
        visitor.leave(one);
    }
    visitor.query(query);
    Ok(())
}

fn block(visitor: &mut impl Visitor, block: &mut OneSelect) -> Result<()> {
    let (columns, from, condition, group, windows) = match block {
        OneSelect::Values(rows) => {
            return rows
                .iter_mut()
                .flatten()
                .try_for_each(|value| expression(visitor, value));
        }
        OneSelect::Select {
            columns,
            from,
            where_clause,
            group_by,
            window_clause,
            ..
        } => (columns, from, where_clause, group_by, window_clause),
    };
    if let Some(from) = from {
        tables(visitor, from)?;
    }
    results(visitor, columns)?;
    each(visitor, condition)?;
    visitor.conditions(Conditions {
        results: columns,
        changes: false,
        from: from.as_mut(),
        condition: condition.as_deref_mut(),
    });
    if let Some(group) = group {
        for key in &mut group.exprs {
            expression(visitor, key)?;
        }
        each(visitor, &mut group.having)?;
    }
    for window in windows {
        for key in &mut window.window.partition_by {
            expression(visitor, key)?;
        }
        sorted(visitor, &mut window.window.order_by)?;
    }
    Ok(())
}

fn tables(visitor: &mut impl Visitor, from: &mut FromClause) -> Result<()> {
    table(visitor, &mut from.select)?;
    for join in &mut from.joins {
        table(visitor, &mut join.table)?;
        if let Some(JoinConstraint::On(condition)) = &mut join.constraint {
            expression(visitor, condition)?;
        }
    }
    Ok(())
}

fn table(visitor: &mut impl Visitor, source: &mut SelectTable) -> Result<()> {
    match source {
        SelectTable::Table(..) => Ok(()),
        SelectTable::TableCall(_, arguments, _) => arguments
            .iter_mut()
            .try_for_each(|argument| expression(visitor, argument)),
        SelectTable::Select { select: query, .. } => {
            visitor.aside(true);
            select(visitor, query)?;
            visitor.aside(false);
            Ok(())
        }
        SelectTable::Sub(from, _) => tables(visitor, from),
    }
}

fn common(visitor: &mut impl Visitor, with: &mut Option<With>) -> Result<()> {
    let Some(with) = with else {
        return Ok(());
    };
    visitor.with(with);
    with.ctes.iter_mut().try_for_each(|query| {
        visitor.body(Some(&query.tbl_name));
        select(visitor, &mut query.select)?;
        visitor.body(None);
        Ok(())
    })
}

fn conflict(visitor: &mut impl Visitor, mut next: Option<&mut Upsert>) -> Result<()> {
    while let Some(upsert) = next {
        if let UpsertDo::Set { sets, where_clause } = &mut upsert.do_clause {
            for set in sets {
                expression(visitor, &mut set.expr)?;
            }
            each(visitor, where_clause)?;
        }
        next = upsert.next.as_deref_mut();
    }
    Ok(())
}

fn results(visitor: &mut impl Visitor, columns: &mut [ResultColumn]) -> Result<()> {
    columns.iter_mut().try_for_each(|column| match column {
        ResultColumn::Expr(value, _) => expression(visitor, value),
        ResultColumn::Star | ResultColumn::TableStar(_) => Ok(()),
    })
}

fn sorted(visitor: &mut impl Visitor, keys: &mut [SortedColumn]) -> Result<()> {
    keys.iter_mut()
        .try_for_each(|key| expression(visitor, &mut key.expr))
}

fn each(visitor: &mut impl Visitor, condition: &mut Option<Box<Expr>>) -> Result<()> {
    condition
        .as_mut()
        .map_or(Ok(()), |condition| expression(visitor, condition))
}

fn expression(visitor: &mut impl Visitor, whole: &mut Expr) -> Result<()> {
    walk_expr_mut(whole, &mut |part| {
        visitor.expression(part);
        match part {
            Expr::Exists(query) | Expr::Subquery(query) => select(visitor, query)?,
            Expr::InSelect { rhs, .. } => {
                select(visitor, rhs)?;
                visitor.list(rhs);
            }
            _ => {}
        }
        Ok(WalkControl::Continue)
    })
    .map(|_| ())
}
