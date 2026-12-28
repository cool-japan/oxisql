//! Statements about what the engine does not see in a database, which [`Hidden`] knows.
//!
//! The engine does not say that something is missing: `DROP TABLE IF EXISTS` does nothing, and a `PRAGMA` has no rows. So a
//! statement is looked at before the engine gets it, if one of the databases of the connection has something hidden, and there
//! is an error instead.

use super::{failure, Core, Link, State};
use crate::dialect;
use crate::engine::guarded;
use crate::file::hidden::Hidden;
use crate::sql::{self, NOTHING};
use crate::Result;
use std::num::NonZero;
use std::sync::Arc;
use turso_core::ast::{
    Cmd, CreateVirtualTable, Expr, Literal, Name, PragmaBody, QualifiedName, Stmt,
};

/// A database of the connection.
struct Place {
    /// Its name in SQL.
    name: String,
    hidden: Arc<Hidden>,
    attached: bool,
}

impl Place {
    fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }
}

impl State {
    /// Looks at a statement before the engine gets it. `Some`: it gets this one instead.
    pub(super) fn guard(
        &mut self,
        link: &Link,
        core: &Core,
        sql: &str,
    ) -> Result<Option<&'static str>> {
        if self
            .engines(link)
            .all(|engine| engine.hidden().is_nothing())
        {
            return Ok(None);
        }
        let Ok(Ok((Some(Cmd::Stmt(statement)), _))) = guarded(|| dialect::parse(sql)) else {
            // The engine says what is wrong with it.
            return Ok(None);
        };
        let places = self.places(link, core);
        let refused = match &statement {
            Stmt::DropTable { tbl_name: name, .. } => {
                let place = self.place_of(link, &places, name, Hidden::has_table)?;
                place.and_then(|place| place.hidden.no_table(name.name.as_str()))
            }
            Stmt::DropIndex { idx_name: name, .. } => {
                let place = self.place_of(link, &places, name, Hidden::has_index)?;
                place.map(|_| {
                    let name = name.name.as_str();
                    format!("the index \"{name}\" belongs to a table WITHOUT ROWID, and OxiSQL does not write such a file")
                })
            }
            Stmt::Reindex { name } => {
                // The name can be that of a collation.
                let one = name.as_ref().filter(|name| {
                    let all = |name: &str| {
                        ["binary", "nocase", "rtrim"]
                            .iter()
                            .any(|other| other.eq_ignore_ascii_case(name))
                    };
                    name.namespace.is_some() || !all(name.name.as_str())
                });
                let refused = match one {
                    Some(name) => self
                        .place_of(link, &places, name, Hidden::has_index_of)?
                        .is_some(),
                    None => places.iter().any(|place| place.hidden.has_indexes()),
                };
                refused.then(|| {
                    "OxiSQL cannot build the indexes of a table WITHOUT ROWID; SQLite can"
                        .to_owned()
                })
            }
            Stmt::Vacuum { name, .. } => {
                let name = name.as_ref().map_or("main", Name::as_str);
                let what = places
                    .iter()
                    .find(|place| place.is(name))
                    .and_then(|place| place.hidden.what());
                what.map(|what| format!("OxiSQL cannot VACUUM a database with {what}; SQLite can"))
            }
            Stmt::Pragma { name, body } => {
                let about = body.as_ref().and_then(|body| match body {
                    PragmaBody::Equals(value) | PragmaBody::Call(value) => named(value),
                });
                let database = name.namespace.as_ref().map(Name::as_str);
                self.asks(
                    link,
                    &places,
                    database,
                    name.name.as_str(),
                    about.as_deref(),
                )?
            }
            Stmt::CreateTable {
                if_not_exists: true,
                temporary: false,
                tbl_name: name,
                ..
            }
            | Stmt::CreateView {
                if_not_exists: true,
                temporary: false,
                view_name: name,
                ..
            }
            | Stmt::CreateIndex {
                if_not_exists: true,
                idx_name: name,
                ..
            }
            | Stmt::CreateVirtualTable(CreateVirtualTable {
                if_not_exists: true,
                tbl_name: name,
                ..
            }) => {
                let database = name.namespace.as_ref().map_or("main", Name::as_str);
                let name = name.name.as_str();
                let there =
                    |place: &&Place| place.hidden.has_table(name) || place.hidden.has_index(name);
                if places
                    .iter()
                    .filter(|place| place.is(database))
                    .any(|place| there(&place))
                {
                    return Ok(Some(NOTHING));
                }
                None
            }
            _ => self.asks_as_table(link, &places, sql)?,
        };
        match refused {
            Some(error) => Err(failure(error)),
            None => Ok(None),
        }
    }

    /// The databases, in the order in which SQLite looks for a name that stands alone.
    fn places(&self, link: &Link, core: &Core) -> Vec<Place> {
        let place = |name: &str, hidden, attached| Place {
            name: name.to_owned(),
            hidden,
            attached,
        };
        let mut all = core.list_all_databases();
        all.sort_by_key(|(id, _, _)| *id);
        let attached = all
            .iter()
            .filter(|(id, _, _)| *id > turso_core::TEMP_DB_ID)
            .map(|(id, name, _)| {
                let engine = self.attached.iter().find(|(other, _)| other == id);
                place(
                    name,
                    engine
                        .map(|(_, engine)| engine.hidden())
                        .unwrap_or_default(),
                    true,
                )
            });
        [
            place("temp", Arc::default(), false),
            place("main", link.user.hidden(), false),
        ]
        .into_iter()
        .chain(attached)
        .collect()
    }

    /// The database has something of this name that the engine sees.
    fn has(&mut self, link: &Link, place: &Place, name: &str) -> bool {
        let find = format!(
            "SELECT 1 FROM {}.sqlite_schema WHERE lower(name) = lower(?1) LIMIT 1",
            sql::quoted(&place.name)
        );
        let name = turso_core::Value::build_text(name.to_owned());
        self.run_here(link, &find, &[(NonZero::<usize>::MIN, name)])
            .is_ok_and(|rows| !rows.is_empty())
    }

    /// The database in which this name stands for something hidden, if none that comes before has the name.
    fn place_of<'p>(
        &mut self,
        link: &Link,
        places: &'p [Place],
        name: &QualifiedName,
        is_hidden: impl Fn(&Hidden, &str) -> bool,
    ) -> Result<Option<&'p Place>> {
        let object = name.name.as_str();
        if let Some(database) = &name.namespace {
            let place = places.iter().find(|place| place.is(database.as_str()));
            return Ok(place.filter(|place| is_hidden(&place.hidden, object)));
        }
        for place in places {
            if is_hidden(&place.hidden, object) {
                return Ok(Some(place));
            }
            if self.has(link, place, object) {
                break;
            }
        }
        Ok(None)
    }

    /// The error for a `PRAGMA` about the schema whose answer would lack something.
    fn asks(
        &mut self,
        link: &Link,
        places: &[Place],
        database: Option<&str>,
        pragma: &str,
        about: Option<&str>,
    ) -> Result<Option<String>> {
        for place in places
            .iter()
            .filter(|place| database.is_none_or(|name| place.is(name)))
        {
            if let Err(error) = place.hidden.may_ask(pragma, about) {
                return Ok(Some(error));
            }
            if database.is_none() && about.is_some_and(|name| self.has(link, place, name)) {
                break;
            }
        }
        Ok(None)
    }

    /// The same for the form of a pragma that is a table. What it is asked can come from another table: the dialect of the
    /// database sees that when it runs, but it does not know the databases that are attached.
    fn asks_as_table(
        &mut self,
        link: &Link,
        places: &[Place],
        sql: &str,
    ) -> Result<Option<String>> {
        if places
            .iter()
            .all(|place| !place.attached || place.hidden.is_nothing())
        {
            return Ok(None);
        }
        for (pragma, about) in sql::pragma_tables(sql) {
            let error = match &about {
                Some(name) => self.asks(link, places, None, &pragma, Some(name))?,
                None => {
                    let attached = places.iter().filter(|place| place.attached);
                    attached
                        .map(|place| place.hidden.may_ask(&pragma, None))
                        .find_map(|answer| answer.err())
                }
            };
            if error.is_some() {
                return Ok(error);
            }
        }
        Ok(None)
    }
}

/// The name in the value of a `PRAGMA`.
pub(crate) fn named(value: &Expr) -> Option<String> {
    match value {
        Expr::Name(name) | Expr::Id(name) => Some(name.as_str().to_owned()),
        Expr::Literal(Literal::String(text)) => sql::Tokens::of(text).next()?.text(),
        _ => None,
    }
}
