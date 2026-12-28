//! The form of a database file, read without the engine.
//!
//! OxiSQL 0.1.2 to 0.4.1 had another engine, which wrote files that SQLite and the engine of today read differently, or not at
//! all: indexes in another order, values without the type of their column, names with their quotes. What was written then is
//! right as long as one of those versions reads it. This module finds out what is wrong in such a file, and builds a new
//! database from its rows.

pub(crate) mod build;
pub(crate) mod definition;
pub(crate) mod hidden;
pub(crate) mod pages;
pub(crate) mod plan;
pub(crate) mod survey;
#[cfg(test)]
mod tests;
pub(crate) mod tree;
pub(crate) mod upgrade;
pub(crate) mod values;

use crate::engine;
use crate::io::MainFile;
use crate::{Error, Result};
use pages::Image;
use std::fmt;

/// What has to be done about a [`Finding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Remedy {
    /// Nothing: the file can be used as it is.
    NotNeeded,
    /// [`upgrade_file`](crate::upgrade_file) puts it right, and nothing gets lost.
    Upgrade,
    /// [`upgrade_file`](crate::upgrade_file) puts it right, and something of a value gets lost. So it does it only with
    /// [`accept_losses`](crate::UpgradeOptions::accept_losses), or with
    /// [`declare_text`](crate::UpgradeOptions::declare_text) for the column, which keeps the values as they are.
    AcceptLosses,
    /// The rows have to be changed or deleted, or [`upgrade_file`](crate::upgrade_file) moves them to a table of their own with
    /// [`set_duplicates_aside`](crate::UpgradeOptions::set_duplicates_aside).
    SetDuplicatesAside,
    /// The statement `REINDEX` builds the index anew.
    Reindex,
    /// The file is damaged, or was written in a way that nobody can put right by a rule. What can be read has to go into a new
    /// file.
    Rescue,
    /// The file has something that OxiSQL does not know. SQLite can read it.
    WithSqlite,
}

/// What to do, as a part of a sentence.
impl fmt::Display for Remedy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Remedy::NotNeeded => "nothing has to be done",
            Remedy::Upgrade => "`upgrade_file` puts it right",
            Remedy::AcceptLosses => "`upgrade_file` needs `accept_losses` for it, or `declare_text`, which keeps the values",
            Remedy::SetDuplicatesAside => "change or delete the rows, or call `upgrade_file` with `set_duplicates_aside`",
            Remedy::Reindex => "`REINDEX` puts it right",
            Remedy::Rescue => "what can be read has to go into a new file",
            Remedy::WithSqlite => "SQLite can read it",
        })
    }
}

/// Something that is wrong in a database file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Finding {
    /// The table that it is about, if it is not the whole file.
    pub table: Option<String>,
    pub text: String,
    pub remedy: Remedy,
}

impl Finding {
    /// Nobody converts a file without the mark of the earlier versions.
    fn without_upgrade(&mut self) {
        if matches!(
            self.remedy,
            Remedy::Upgrade | Remedy::AcceptLosses | Remedy::SetDuplicatesAside
        ) {
            self.remedy = Remedy::Rescue;
        }
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.table {
            Some(table) => write!(f, "table {table}: {}", self.text),
            None => f.write_str(&self.text),
        }
    }
}

/// What [`check_file`] has found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FileCheck {
    /// The file carries the mark of OxiSQL 0.1.2 to 0.4.1: one of them has made it, or made it larger.
    pub earlier_version: bool,
    pub findings: Vec<Finding>,
}

impl FileCheck {
    /// The file can be used as it is.
    pub fn is_sound(&self) -> bool {
        self.findings
            .iter()
            .all(|finding| finding.remedy == Remedy::NotNeeded)
    }
}

/// One line for each finding.
impl fmt::Display for FileCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.findings.is_empty() {
            return f.write_str("nothing is wrong");
        }
        for (i, finding) in self.findings.iter().enumerate() {
            let line = if i == 0 { "" } else { "\n" };
            write!(f, "{line}{finding}")?;
        }
        Ok(())
    }
}

/// Looks for damage in a database file, and for what SQLite would read differently, without changing anything.
///
/// It reads the whole file, and a `-wal` next to it. The file must not be open in this program.
///
/// # Errors
///
/// When the file cannot be read, when it is not a database, or when another program is writing it.
pub fn check_file(path: &str) -> Result<FileCheck> {
    let check = engine::alone(path, |path| {
        let main = MainFile::to_read(path).map_err(|refusal| refusal.into_text())?;
        let Some(image) = Image::of(&*main).map_err(|error| format!("\"{path}\": {error}"))? else {
            return Ok(FileCheck {
                earlier_version: false,
                findings: Vec::new(),
            });
        };
        let mut found = survey::survey(&image, &[]);
        upgrade::prove(path, &mut found)?;
        let earlier_version = survey::is_marked(&image);
        let mut findings = found.findings;
        if !earlier_version {
            findings.iter_mut().for_each(Finding::without_upgrade);
        }
        Ok(FileCheck {
            earlier_version,
            findings,
        })
    });
    check.map_err(Error::SqlExecutionFailure)
}
