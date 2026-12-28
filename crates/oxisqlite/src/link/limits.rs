//! What the engine would answer or write wrong, and what is an error for that reason.

use super::{failure, Core, Link, State};
use crate::dialect::{self, outer};
use crate::engine::{fault, guarded};
use crate::sql::{self, Change, Pragma};
use crate::Result;
use std::collections::HashSet;
use std::sync::Arc;
use turso_core::ast::{Cmd, QualifiedName, Select, Stmt};
use turso_core::namespace::NamespaceId;
use turso_core::schema::{Column, Schema, Trigger};
use turso_core::{LimboError, TEMP_DB_ID};

impl State {
    /// The engine gets another text for this pragma, and nobody else would say that something is wrong in the one of the user.
    pub(super) fn check_pragma(
        &self,
        link: &Link,
        core: &Core,
        pragma: &Pragma,
        sql: &str,
    ) -> Result<()> {
        guarded(|| dialect::parse(sql))
            .map_err(|panic| failure(fault(&panic, "the statement was not run")))?
            .map_err(|error| self.error(link, error))?;
        match pragma.schema.as_deref() {
            None | Some("main" | "temp") => Ok(()),
            Some(schema) => {
                let mut all = core.list_all_databases().into_iter();
                if all.any(|(_, name, _)| name.eq_ignore_ascii_case(schema)) {
                    return Ok(());
                }
                Err(failure(format!("unknown database {schema}")))
            }
        }
    }

    /// `ALTER TABLE .. RENAME` lets the engine write all views and triggers anew. Where it has another form of one than the file,
    /// the file would get that form, or the engine lose it.
    ///
    /// And it overlooks some places in triggers that name a column. Such a trigger could not run any more.
    pub(super) fn check_alter(&self, core: &Core, sql: &str) -> Result<()> {
        if !sql::alters(sql) {
            return Ok(());
        }
        if let Some((_, table, Change::Drop(column) | Change::Rename(column))) =
            sql::changes_columns(sql)
        {
            let looked = guarded(|| {
                let mut names = core
                    .list_all_databases()
                    .into_iter()
                    .flat_map(|(id, _, _)| {
                        let hides = |text: &str| sql::names_inside(text, &table, &column);
                        let name = |trigger: &Arc<Trigger>| {
                            hides(&trigger.sql).then(|| trigger.name.clone())
                        };
                        core.with_schema(id, |schema| {
                            schema
                                .triggers(NamespaceId::ROOT)
                                .filter_map(name)
                                .collect::<Vec<_>>()
                        })
                    });
                names.next()
            });
            if let Ok(Some(name)) = looked {
                return Err(failure(format!(
                    "OxiSQL cannot rename or drop the column \"{column}\" while the trigger \"{name}\" is there, which names it in a \
                     subquery or behind ON CONFLICT. What to do: DROP the trigger, and CREATE it again afterwards"
                )));
            }
        }
        if !sql::renames(sql) {
            return Ok(());
        }
        let looked =
            guarded(|| {
                let mut all = Vec::new();
                for (id, _, _) in core.list_all_databases() {
                    core.with_schema(id, |schema| {
                        let views = schema
                            .views(NamespaceId::ROOT)
                            .map(|(_, view)| ("view", view.name.clone(), view.sql.clone()));
                        let triggers = schema.triggers(NamespaceId::ROOT);
                        all.extend(views.chain(triggers.map(|trigger| {
                            ("trigger", trigger.name.clone(), trigger.sql.clone())
                        })));
                    });
                }
                all.into_iter()
                    .find(|(_, _, text)| dialect::rewrites(text).unwrap_or_default())
            });
        match looked {
            Ok(Some((kind, name, text))) => {
                let way = if dialect::has_other_collation(&text) {
                    "use the program that has its COLLATE"
                } else {
                    "DROP it, and CREATE it again afterwards"
                };
                Err(failure(format!(
                    "OxiSQL cannot rename while the {kind} \"{name}\" is there, which it runs in another form than the written one. \
                     What to do: {way}"
                )))
            }
            // The engine says what is wrong with the statement.
            _ => Ok(()),
        }
    }

    /// `DROP` of something else than what it says is an error, also with `IF EXISTS`. And the engine would leave the triggers of a
    /// view behind. SQLite could not open the file any more.
    pub(super) fn check_drop(&self, core: &Core, sql: &str) -> Result<()> {
        if sql::first_word(sql) != "drop" {
            return Ok(());
        }
        let looked = guarded(|| {
            let (name, takes_views) = match dialect::parse(sql)?.0 {
                Some(Cmd::Stmt(Stmt::DropTable { tbl_name, .. })) => (tbl_name, false),
                Some(Cmd::Stmt(Stmt::DropView { view_name, .. })) => (view_name, true),
                _ => return Ok(None),
            };
            let text = name.name.as_str();
            let found = first(core, &databases(core), &name, |schema| {
                let is_view = schema.get_view(NamespaceId::ROOT, text).is_some();
                if !is_view && schema.get_table(NamespaceId::ROOT, text).is_none() {
                    return None;
                }
                Some(match trigger_of(schema, text) {
                    _ if is_view && !takes_views => Some(format!("use DROP VIEW to delete view {text}")),
                    _ if !is_view && takes_views => Some(format!("use DROP TABLE to delete table {text}")),
                    Some(trigger) if is_view => Some(format!(
                        "OxiSQL cannot drop the view \"{text}\" while its trigger \"{trigger}\" is there. What to do: DROP the trigger first"
                    )),
                    _ => None,
                })
            });
            Ok::<_, LimboError>(found.flatten())
        });
        match looked {
            Ok(Ok(Some(text))) => Err(failure(text)),
            // The engine says what is wrong with the statement.
            _ => Ok(()),
        }
    }

    /// An `UPDATE` or `DELETE` with `LIMIT` finds its rows by the rowid, which another column must not hide.
    pub(super) fn check_limit(&self, core: &Core, sql: &str) -> Result<()> {
        let Some(rowid) = dialect::finds_by(sql) else {
            return Ok(());
        };
        let looked = guarded(|| {
            let name = match dialect::parse(sql)?.0 {
                Some(
                    Cmd::Stmt(statement)
                    | Cmd::Explain(statement)
                    | Cmd::ExplainQueryPlan {
                        stmt: statement, ..
                    },
                ) => match statement {
                    Stmt::Update(update) => update.tbl_name,
                    Stmt::Delete { tbl_name, .. } => tbl_name,
                    _ => return Ok(false),
                },
                None => return Ok(false),
            };
            let hides = first(core, &databases(core), &name, |schema| {
                let table = schema.get_table(NamespaceId::ROOT, name.name.as_str())?;
                let is_rowid = |column: &Column| {
                    let name = column.name.as_deref();
                    name.is_some_and(|name| name.eq_ignore_ascii_case(rowid))
                };
                Some(table.columns().iter().any(is_rowid))
            });
            Ok::<_, LimboError>(hides.unwrap_or_default())
        });
        match looked {
            Ok(Ok(true)) => Err(failure(format!(
                "OxiSQL cannot run an UPDATE or a DELETE with LIMIT on a table that has a column \"{rowid}\""
            ))),
            // The engine says what is wrong with the statement.
            _ => Ok(()),
        }
    }

    /// Refuses a statement with a join in it that the engine [answers wrong](outer), or in a view that it reads.
    pub(super) fn check_joins(&self, core: &Core, sql: &str) -> Result<()> {
        if !self.known.as_ref().is_some_and(|known| known.joins_right) && !sql::joins_right(sql) {
            return Ok(());
        }
        let looked = guarded(|| {
            let Some(
                Cmd::Stmt(statement)
                | Cmd::Explain(statement)
                | Cmd::ExplainQueryPlan {
                    stmt: statement, ..
                },
            ) = dialect::parse(sql)?.0
            else {
                return Ok(false);
            };
            // A definition does not run what is in it.
            if matches!(
                statement,
                Stmt::CreateView { .. } | Stmt::CreateTrigger { .. }
            ) {
                return Ok::<_, LimboError>(false);
            }
            let databases = databases(core);
            let find = |name: &QualifiedName| {
                first(core, &databases, name, |schema| {
                    read(schema, name.name.as_str())
                })
            };
            let (mut ahead, mut seen) = (vec![statement], HashSet::new());
            while let Some(mut statement) = ahead.pop() {
                let (found, tables) = outer::look(&mut statement, &|name| {
                    find(name).map(|(columns, _)| columns)
                })?;
                if found {
                    return Ok(true);
                }
                for name in tables
                    .into_iter()
                    .filter(|name| seen.insert(name.to_string()))
                {
                    ahead.extend(find(&name).and_then(|(_, query)| query).map(Stmt::Select));
                }
            }
            Ok(false)
        });
        match looked {
            Ok(Ok(true)) => Err(failure(outer::REFUSED)),
            // The engine says what is wrong with the statement.
            _ => Ok(()),
        }
    }
}

/// The engine says of a view that is to be changed that there is no such table.
pub(super) fn explain(core: &Core, error: LimboError) -> LimboError {
    let name = match &error {
        LimboError::ParseError(text) => text.strip_prefix("no such table: "),
        _ => None,
    };
    let looked = guarded(|| {
        let of = |(id, database, _): (usize, String, String)| {
            let name =
                name.map(|name| name.strip_prefix(&format!("{database}.")).unwrap_or(name))?;
            core.with_schema(id, |schema| {
                schema.get_view(NamespaceId::ROOT, name)?;
                let trigger = trigger_of(schema, name);
                let more = trigger.map(|trigger| {
                    format!(", and OxiSQL does not run its INSTEAD OF trigger \"{trigger}\"")
                });
                Some(format!(
                    "cannot modify {name} because it is a view{}",
                    more.unwrap_or_default()
                ))
            })
        };
        core.list_all_databases().into_iter().find_map(of)
    });
    looked.ok().flatten().map_or(error, LimboError::ParseError)
}

/// All databases, in the order in which SQLite looks through them.
fn databases(core: &Core) -> Vec<(usize, String, String)> {
    let mut all = core.list_all_databases();
    all.sort_by_key(|(id, _, _)| (*id != TEMP_DB_ID, *id));
    all
}

/// What there is under this name in the first database that has something.
fn first<T>(
    core: &Core,
    databases: &[(usize, String, String)],
    name: &QualifiedName,
    look: impl Fn(&Schema) -> Option<T>,
) -> Option<T> {
    let named = |database: &str| {
        name.namespace
            .as_ref()
            .is_none_or(|wanted| wanted.as_str().eq_ignore_ascii_case(database))
    };
    let there = databases.iter().filter(|(_, database, _)| named(database));
    there
        .map(|(id, _, _)| core.with_schema(*id, &look))
        .find_map(|found| found)
}

fn trigger_of(schema: &Schema, table: &str) -> Option<String> {
    let trigger = schema
        .triggers(NamespaceId::ROOT)
        .find(|trigger| trigger.table_name.eq_ignore_ascii_case(table))?;
    Some(trigger.name.clone())
}

/// The columns of a table or a view, and the query of the view.
fn read(schema: &Schema, name: &str) -> Option<(Vec<String>, Option<Select>)> {
    let names = |columns: &[Column]| {
        columns
            .iter()
            .filter_map(|column| Some(column.name.as_ref()?.to_ascii_lowercase()))
            .collect::<Vec<_>>()
    };
    if let Some(view) = schema.get_view(NamespaceId::ROOT, name) {
        return Some((names(&view.columns), Some(view.select_stmt.clone())));
    }
    let mut all = names(schema.get_table(NamespaceId::ROOT, name)?.columns());
    all.extend(["rowid", "_rowid_", "oid"].map(str::to_owned));
    Some((all, None))
}
