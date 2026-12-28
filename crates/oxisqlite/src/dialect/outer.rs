//! `RIGHT JOIN` and `FULL JOIN` beside a subquery that reads one of their tables.
//!
//! The rows of the right table that have no partner come in a pass of their own at the end of the join. The engine does not run
//! every subquery again for them, and gives wrong rows then. There is an error instead.

use super::lower;
use super::walk::{self, Visitor};
use std::collections::{HashMap, HashSet};
use turso_core::ast::{
    As, Expr, FromClause, JoinOperator, JoinType, Name, OneSelect, QualifiedName, ResultColumn,
    Select, SelectTable, Stmt, With,
};
use turso_core::Result;

/// The names of the columns of a table, in small letters. `None`: they are not known.
pub(crate) type Columns = Option<Vec<String>>;

/// The error for it.
pub(crate) const REFUSED: &str = "OxiSQL cannot run a subquery that reads a table of the RIGHT JOIN or FULL JOIN beside it. \
    What to do: write \"b LEFT JOIN a\" for \"a RIGHT JOIN b\", or put the join into a query of its own: \
    SELECT .. FROM (SELECT a.x AS x, b.y AS y FROM a FULL JOIN b ON ..) AS j WHERE EXISTS (SELECT .. WHERE .. = j.x)";

/// Whether there is such a subquery in a statement, and all tables from which it reads.
pub(crate) fn look(
    statement: &mut Stmt,
    columns: &dyn Fn(&QualifiedName) -> Columns,
) -> Result<(bool, Vec<QualifiedName>)> {
    let mut open = HashSet::new();
    loop {
        let before = open.len();
        let mut look = Look {
            columns,
            common: HashMap::new(),
            bodies: Vec::new(),
            open,
            scopes: Vec::new(),
            read: Vec::new(),
            found: false,
        };
        walk::statement(&mut look, statement)?;
        // The queries of a `WITH` can name each other in any order.
        if look.found || look.open.len() == before {
            return Ok((look.found, look.read));
        }
        open = look.open;
    }
}

/// The tables that a name can mean at some place.
struct Scope {
    /// Their names and columns.
    tables: Vec<(String, Columns)>,
    /// They are joined by `RIGHT` or `FULL JOIN`.
    outer: bool,
    /// The way is in a query of this `FROM`, which does not see them.
    aside: bool,
}

struct Look<'a> {
    columns: &'a dyn Fn(&QualifiedName) -> Columns,
    /// The queries that a `WITH` has defined so far.
    common: HashMap<String, Columns>,
    /// Those of them in which the way is, each with the number of the scopes before it.
    bodies: Vec<(String, usize)>,
    /// Those in which a name can belong to a table around the place where they are used.
    open: HashSet<String>,
    scopes: Vec<Scope>,
    read: Vec<QualifiedName>,
    found: bool,
}

impl Visitor for Look<'_> {
    fn with(&mut self, with: &With) {
        for query in &with.ctes {
            let named = query
                .columns
                .iter()
                .map(|column| lower(&column.col_name))
                .collect::<Vec<_>>();
            let columns = if named.is_empty() {
                self.results(&query.select)
            } else {
                Some(named)
            };
            self.common.insert(lower(&query.tbl_name), columns);
        }
    }

    fn body(&mut self, name: Option<&Name>) {
        match name {
            Some(name) => self.bodies.push((lower(name), self.scopes.len())),
            None => _ = self.bodies.pop(),
        }
    }

    fn enter(&mut self, block: &OneSelect) {
        let from = match block {
            OneSelect::Select { from, .. } => from.as_ref(),
            OneSelect::Values(_) => None,
        };
        let is_open = |table: &SelectTable| match table {
            SelectTable::Table(name, ..) => {
                self.is_common(name) && self.open.contains(&lower(&name.name))
            }
            _ => false,
        };
        if from.into_iter().flat_map(sources).any(is_open) {
            self.search(|_| false, 0);
        }
        let tables = from.map(|from| self.tables(from)).unwrap_or_default();
        self.scopes.push(Scope {
            tables,
            outer: from.is_some_and(joins_right),
            aside: false,
        });
        for table in from.into_iter().flat_map(sources) {
            match table {
                SelectTable::Table(name, ..) if !self.is_common(name) => {
                    self.read.push(name.clone())
                }
                _ => {}
            }
        }
    }

    fn leave(&mut self, _: &mut OneSelect) {
        self.scopes.pop();
    }

    fn aside(&mut self, begins: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.aside = begins;
        }
    }

    fn rows(&mut self, table: &QualifiedName, from: Option<&FromClause>) {
        let mut tables = from.map(|from| self.tables(from)).unwrap_or_default();
        tables.push((
            lower(table.alias.as_ref().unwrap_or(&table.name)),
            (self.columns)(table),
        ));
        self.scopes.push(Scope {
            tables,
            outer: from.is_some_and(joins_right),
            aside: false,
        });
    }

    fn done(&mut self) {
        self.scopes.pop();
    }

    fn expression(&mut self, expression: &mut Expr) {
        let (table, column) = match expression {
            Expr::Id(column) | Expr::Name(column) => (None, lower(column)),
            Expr::Qualified(table, column) | Expr::DoublyQualified(_, table, column) => {
                (Some(lower(table)), lower(column))
            }
            _ => return,
        };
        let has = |scope: &Scope| match &table {
            Some(table) => scope.tables.iter().any(|(name, _)| name == table),
            None => scope
                .tables
                .iter()
                .any(|(_, columns)| columns.as_ref().is_some_and(|all| all.contains(&column))),
        };
        self.search(has, 1);
    }
}

impl Look<'_> {
    /// Goes from the inside to the outside. If it is not certain that a name belongs to a table before the join, it can be one of
    /// the join. `own`: the number of the scopes to which the name can belong without being in a subquery.
    fn search(&mut self, has: impl Fn(&Scope) -> bool, own: usize) {
        let first = self.bodies.last().map_or(0, |(_, first)| *first);
        for (number, scope) in self.scopes[first..]
            .iter()
            .rev()
            .filter(|scope| !scope.aside)
            .enumerate()
        {
            if number >= own && scope.outer {
                self.found = true;
                return;
            }
            if has(scope) {
                return;
            }
        }
        if let Some((name, _)) = self.bodies.last() {
            self.open.insert(name.clone());
        }
    }

    fn is_common(&self, name: &QualifiedName) -> bool {
        name.namespace.is_none() && self.common.contains_key(&lower(&name.name))
    }

    fn tables(&self, from: &FromClause) -> Vec<(String, Columns)> {
        let named = |alias: &Option<As>| match alias {
            Some(As::As(name) | As::Elided(name)) => Some(lower(name)),
            _ => None,
        };
        sources(from)
            .into_iter()
            .map(|table| match table {
                SelectTable::Table(name, alias, _) => {
                    let own = lower(&name.name);
                    let columns = if self.is_common(name) {
                        self.common.get(&own).cloned().flatten()
                    } else {
                        (self.columns)(name)
                    };
                    (named(alias).unwrap_or(own), columns)
                }
                SelectTable::TableCall(name, _, alias) => {
                    (named(alias).unwrap_or_else(|| lower(&name.name)), None)
                }
                SelectTable::Select { select, alias, .. } => {
                    (named(alias).unwrap_or_default(), self.results(select))
                }
                SelectTable::Sub(_, alias) => (named(alias).unwrap_or_default(), None),
            })
            .collect()
    }

    /// The names of the columns that a query gives.
    fn results(&self, query: &Select) -> Columns {
        let (columns, from) = match &query.body.select {
            OneSelect::Select { columns, from, .. } => (columns, from),
            OneSelect::Values(rows) => {
                return Some(
                    (1..=rows.first()?.len())
                        .map(|number| format!("column{number}"))
                        .collect(),
                );
            }
        };
        let tables = from
            .as_ref()
            .map(|from| self.tables(from))
            .unwrap_or_default();
        let mut all = Vec::new();
        for column in columns {
            match column {
                ResultColumn::Expr(_, Some(As::As(name) | As::Elided(name))) => {
                    all.push(lower(name))
                }
                ResultColumn::Expr(value, _) => match &**value {
                    Expr::Id(name)
                    | Expr::Qualified(_, name)
                    | Expr::DoublyQualified(_, _, name) => all.push(lower(name)),
                    // Its name is its text.
                    _ => {}
                },
                ResultColumn::Star => {
                    for (_, columns) in &tables {
                        all.extend(columns.clone()?);
                    }
                }
                ResultColumn::TableStar(table) => {
                    let table = lower(table);
                    let columns = tables
                        .iter()
                        .find(|(name, _)| *name == table)
                        .and_then(|(_, columns)| columns.clone());
                    all.extend(columns?);
                }
            }
        }
        Some(all)
    }
}

/// The tables of a `FROM`, those in parentheses too.
fn sources(from: &FromClause) -> Vec<&SelectTable> {
    let all = std::iter::once(&*from.select).chain(from.joins.iter().map(|join| &*join.table));
    all.flat_map(|table| match table {
        SelectTable::Sub(from, None) => sources(from),
        table => vec![table],
    })
    .collect()
}

/// There is a `RIGHT` or `FULL JOIN` in it.
pub(super) fn joins_right(from: &FromClause) -> bool {
    let right = |operator: &JoinOperator| matches!(operator, JoinOperator::TypedJoin(Some(kind)) if kind.contains(JoinType::RIGHT));
    let inside =
        |table: &SelectTable| matches!(table, SelectTable::Sub(from, _) if joins_right(from));
    inside(&from.select)
        || from
            .joins
            .iter()
            .any(|join| right(&join.operator) || inside(&join.table))
}
