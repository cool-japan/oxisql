//! The conversion of a file from an earlier version of OxiSQL, in place or into a new file.
//!
//! The new database is built beside the old one. In place it takes over with one step: its log, which holds every page of it,
//! gets the name that the log of the old file has. Before that moment the old state holds, after it the new one, whatever
//! happens to the program or the machine; the file itself is changed when the log is moved into it, as after any other change.

use super::build::{self, build};
use super::pages::Image;
use super::plan::{Object, Table};
use super::survey::{is_marked, survey, Survey};
use super::{definition, FileCheck, Finding, Remedy};
use crate::engine::{self, Attempt, Engine, Way};
use crate::io::{self, MainFile, Refusal, Shared};
use crate::{Error, Result};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

/// What happens when a program opens a file that has to be converted first: one of OxiSQL 0.1.2 to 0.4.1 in which
/// [`check_file`](crate::check_file) finds something.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OldFiles {
    /// The error says what is wrong and what to do. The file stays as it is.
    Refuse,
    /// The file is converted, as [`upgrade_file`] does it in place.
    Upgrade,
}

/// What holds for a program that does not say anything.
const OLD_FILES: OldFiles = OldFiles::Refuse;

impl Default for OldFiles {
    fn default() -> Self {
        OLD_FILES
    }
}

/// How [`upgrade_file`] does its work.
#[derive(Debug, Clone, Default)]
pub struct UpgradeOptions {
    into: Option<String>,
    declare_text: Vec<(String, String)>,
    accept_losses: bool,
    set_duplicates_aside: bool,
}

impl UpgradeOptions {
    /// In place, and only if nothing gets lost.
    pub fn new() -> Self {
        Self::default()
    }

    /// Writes the converted database into this file, which must not be there yet, or be empty. The old one stays as it is.
    pub fn into_file(mut self, path: impl Into<String>) -> Self {
        self.into = Some(path.into());
        self
    }

    /// Declares a column `TEXT`, so that its values stay as they are.
    ///
    /// In a column that is declared `STRING`, `DECIMAL` or `UUID`, to name some, SQLite makes a number out of every text that
    /// looks like one: `'007'` becomes 7. Earlier versions kept the text.
    pub fn declare_text(mut self, table: impl Into<String>, column: impl Into<String>) -> Self {
        self.declare_text.push((table.into(), column.into()));
        self
    }

    /// Lets values become what SQLite makes of them in their column, also where something of them gets lost.
    pub fn accept_losses(mut self) -> Self {
        self.accept_losses = true;
        self
    }

    /// Moves rows that break a `UNIQUE` into a table of their own, `<table>_duplicates`. The first of them stays.
    pub fn set_duplicates_aside(mut self) -> Self {
        self.set_duplicates_aside = true;
        self
    }
}

/// The words for the files that this is about.
const EARLIER: &str = "OxiSQL 0.1.2 to 0.4.1";

/// Converts a file of OxiSQL 0.1.2 to 0.4.1 into one that SQLite and this version read rightly, and says what was wrong.
///
/// Every row and every definition is kept; the indexes are built anew, and values get the type of their column, as SQLite
/// would have stored them. A table `WITHOUT ROWID` becomes an ordinary one with the same key, and `auto_vacuum` is switched off,
/// because this version writes neither. A file without the mark of those versions is not touched; one in which
/// [`check_file`](crate::check_file) finds nothing only loses the mark. The conversion needs free space on the disk for two to
/// three times the size of the file. When it ends with an error, or when the program or the machine stops in the middle of it,
/// the old file is as it was. In the second case files stay whose names end in `-oxisql-upgrade` and `-oxisql-upgrade-wal`; the
/// next call removes them.
///
/// Stop every program that uses the file, and make a copy of it (and of a `-wal` next to it) before: **once it is converted, no
/// program with OxiSQL 0.4.1 or older may open it again.** Those versions would write it wrong once more, and as they take no
/// locks, nobody notices one that still has the file open.
///
/// The call returns when everything is done, which can take a minute for a file of some gigabytes. In an asynchronous program
/// it belongs into a thread of its own.
///
/// # Errors
///
/// When the file is open in this or in another program, when it cannot be written, and when something in it is not understood
/// or would get lost: the text names it, and the option for it if there is one.
pub fn upgrade_file(path: &str, options: &UpgradeOptions) -> Result<FileCheck> {
    let done = engine::alone(path, |path| match &options.into {
        Some(target) => into_new_file(path, target, options),
        None => in_place(path, options),
    });
    let check = done.map_err(Error::SqlExecutionFailure)?;
    if options.into.is_none() && check.earlier_version {
        // The last one to use the file moves the log into it, and the mark goes with the first write. If that fails, the
        // database is right nevertheless.
        if let Attempt::Done(engine) = engine::open(path, OldFiles::Refuse, true) {
            let _ = build::touch(&engine);
        }
    }
    Ok(check)
}

fn is_wrong(finding: &Finding) -> bool {
    finding.remedy != Remedy::NotNeeded
}

/// Opens a file for the engine, if it can be used as it is. If not, it is converted before, or refused. `None`: that takes
/// longer than somebody without patience waits.
pub(crate) fn admit(
    path: &str,
    shared: &Arc<Shared>,
    policy: OldFiles,
    patient: bool,
) -> std::result::Result<Option<Arc<MainFile>>, Refusal> {
    let main = MainFile::to_open(path, shared)?;
    if !main.look().marked {
        return main
            .look()
            .unusable(path)
            .map_or(Ok(Some(main)), |text| Err(Refusal::Never(text)));
    }
    if !patient {
        return Ok(None);
    }
    let image = Image::of(&*main).map_err(Refusal::Never)?;
    let Some(mut found) = image.map(|image| survey(&image, &[])) else {
        return Ok(Some(main));
    };
    // Nobody writes a file with a table WITHOUT ROWID or with auto_vacuum, so it becomes another one where that is allowed.
    let better = policy == OldFiles::Upgrade && main.look().goes_with_conversion();
    if found.unproven.is_empty() && !found.findings.iter().any(is_wrong) && !better {
        return Ok(Some(main));
    }
    drop(main);
    if !found.unproven.is_empty() {
        prove(path, &mut found).map_err(Refusal::Never)?;
    }
    match (policy, found.findings.iter().any(is_wrong)) {
        (OldFiles::Refuse, true) => {
            return Err(Refusal::Never(format!(
                "\"{path}\" was written by {EARLIER} and has to be converted, because SQLite and this version would read it \
                 wrong: {}. Nothing was changed. Make a copy, then call `upgrade_file`, or open it with `OldFiles::Upgrade`",
                listed(&found.findings)
            )))
        }
        (OldFiles::Upgrade, wrong) if wrong || better => {
            in_place(path, &UpgradeOptions::new()).map_err(Refusal::Never)?;
        }
        _ => {}
    }
    MainFile::to_open(path, shared).map(Some)
}

/// The same for the bytes of a file, which nobody can convert in place: `Some` are those of a new one.
pub(crate) fn admit_image(bytes: &[u8]) -> std::result::Result<Option<Vec<u8>>, String> {
    let Some(image) = Image::of(&bytes).ok().flatten().filter(is_marked) else {
        return Ok(None);
    };
    let mut found = survey(&image, &[]);
    if !found.unproven.is_empty() && !found.findings.iter().any(is_wrong) {
        build::prove(
            &engine::start_in_memory(Some(bytes), Way::default())?,
            &mut found,
        )?;
    }
    if !found.findings.iter().any(is_wrong) {
        return Ok(None);
    }
    let never = |error: String| {
        format!(
            "this image was written by {EARLIER} and could not be converted: {error}. \
             Write it into a file and call `upgrade_file`, which has options for this"
        )
    };
    let converted = || {
        let (old, _) = prepared(&image, &UpgradeOptions::new())?;
        let engine = engine::start_in_memory(
            None,
            Way {
                nulls_in_keys: true,
                ..Way::default()
            },
        )?;
        build(&image, &old, &engine)?;
        let bytes = engine.image()?;
        let source = bytes.as_slice();
        let new = Image::of(&source)?.ok_or("nothing came of it")?;
        proven(
            &engine::start_in_memory(Some(source), Way::default())?,
            &new,
            &old,
        )?;
        Ok(bytes)
    };
    converted().map(Some).map_err(never)
}

/// Lets the engine have a look at a file in which nothing else is wrong. The file stays as it is.
pub(super) fn prove(path: &str, found: &mut Survey) -> std::result::Result<(), String> {
    if found.findings.iter().any(is_wrong) {
        return Ok(());
    }
    match engine::open_aside(
        path,
        Way {
            keep_log: true,
            ..Way::default()
        },
    ) {
        Ok(engine) => build::prove(&engine, found),
        Err(Refusal::Never(text)) => {
            let text = format!("OxiSQL cannot open it: {text}");
            found.findings.push(Finding {
                table: None,
                text,
                remedy: Remedy::WithSqlite,
            });
            Ok(())
        }
        Err(busy) => Err(busy.into_text()),
    }
}

/// Some of the findings, for an error, and what to do about those that `upgrade_file` cannot put right by itself.
fn listed(findings: &[Finding]) -> String {
    const SOME: usize = 5;
    let line = |finding: &Finding| match finding.remedy {
        Remedy::Upgrade => finding.to_string(),
        remedy => format!("{finding} ({remedy})"),
    };
    let mut wrong: Vec<&Finding> = findings
        .iter()
        .filter(|finding| is_wrong(finding))
        .collect();
    wrong.sort_by_key(|finding| finding.remedy == Remedy::Upgrade);
    let more = match wrong.len().saturating_sub(SOME) {
        0 => String::new(),
        more => format!("; and {more} more, which `check_file` lists"),
    };
    let lines: Vec<String> = wrong.into_iter().take(SOME).map(line).collect();
    format!("{}{more}", lines.join("; "))
}

fn in_place(path: &str, options: &UpgradeOptions) -> std::result::Result<FileCheck, String> {
    let never = |error: String| format!("\"{path}\" was not converted: {error}");
    let main = MainFile::to_replace(path).map_err(Refusal::into_text)?;
    let Some(image) = Image::of(&*main).map_err(never)? else {
        return Ok(FileCheck {
            earlier_version: false,
            findings: Vec::new(),
        });
    };
    let (survey, check) = prepared(&image, options).map_err(never)?;
    // Another type for a column is a change of its own, and there can be nothing left to find with it.
    let nothing_to_do =
        check.findings.is_empty() && survey.unproven.is_empty() && options.declare_text.is_empty();
    if !check.earlier_version || nothing_to_do {
        return Ok(check);
    }
    let temporary = Temporary::beside(path, path).map_err(never)?;
    fill(&image, &survey, &temporary, true).map_err(never)?;
    // Its log holds all of it. So the next step is the last one, and nothing stays behind it.
    std::fs::remove_file(&temporary.path).map_err(|error| never(error.to_string()))?;
    main.replace_log(&temporary.log())
        .map_err(|error| never(error.to_string()))?;
    Ok(check)
}

fn into_new_file(
    path: &str,
    target: &str,
    options: &UpgradeOptions,
) -> std::result::Result<FileCheck, String> {
    let never = |error: String| format!("\"{path}\" was not converted: {error}");
    let main = MainFile::to_read(path).map_err(Refusal::into_text)?;
    let image = Image::of(&*main)
        .map_err(never)?
        .ok_or_else(|| never("it is empty".to_owned()))?;
    let (survey, check) = prepared(&image, options).map_err(never)?;
    if !check.earlier_version {
        return Err(never(format!("it does not carry the mark of {EARLIER}")));
    }
    let cannot = |error: String| never(format!("cannot create \"{target}\": {error}"));
    // An empty file is what an attempt leaves that was interrupted.
    match io::create_like(target, path) {
        Err(error) if !std::fs::metadata(target).is_ok_and(|there| there.len() == 0) => {
            return Err(cannot(error.to_string()));
        }
        _ => {}
    }
    engine::alone(target, |target| {
        let _place = Place::take(target)?;
        let build = |temporary: Temporary| {
            fill(&image, &survey, &temporary, false)?;
            let new = MainFile::to_replace(&temporary.path).map_err(Refusal::into_text)?;
            if !new.wal_is_empty() {
                return Err("its log could not be moved into the file".to_owned());
            }
            new.set_mode(main.mode())?;
            drop(new);
            // The next step is the last one here, too.
            let _ = std::fs::remove_file(temporary.log());
            io::put_in_place(&temporary.path, target, path).map_err(|error| error.to_string())
        };
        // An old log would be taken for that of the new file.
        let log = format!("{target}-wal");
        match Path::new(&log).exists() {
            true => Err(format!("\"{log}\" is in the way")),
            false => Temporary::beside(target, path).and_then(build),
        }
    })
    .map_err(cannot)?;
    Ok(check)
}

/// Looks at the old file and applies what the options say. The error lists what stands in the way.
fn prepared(
    image: &Image,
    options: &UpgradeOptions,
) -> std::result::Result<(Survey, FileCheck), String> {
    let mut found = survey(image, &options.declare_text);
    let check = FileCheck {
        earlier_version: is_marked(image),
        findings: found.findings.clone(),
    };
    if !check.earlier_version {
        return match check.is_sound() {
            true => Ok((found, check)),
            false => Err(format!(
                "it does not carry the mark of {EARLIER}, and nothing without it is changed. Wrong in it is: {}",
                listed(&check.findings)
            )),
        };
    }
    for (table, column) in &options.declare_text {
        let known = found
            .tables()
            .any(|t| t.name.eq_ignore_ascii_case(table) && t.column(column).is_some());
        if !known {
            return Err(format!(
                "there is no column {column} in a table {table} to be declared TEXT"
            ));
        }
    }
    let stops = |finding: &&Finding| match finding.remedy {
        Remedy::NotNeeded | Remedy::Upgrade => false,
        Remedy::AcceptLosses => !options.accept_losses,
        Remedy::SetDuplicatesAside => !options.set_duplicates_aside,
        Remedy::Reindex | Remedy::Rescue | Remedy::WithSqlite => true,
    };
    let stopping: Vec<Finding> = found.findings.iter().filter(stops).cloned().collect();
    if !stopping.is_empty() {
        return Err(listed(&stopping));
    }
    set_aside(&mut found);
    for object in &mut found.objects {
        if let Object::Table(table) = object {
            if table.definition.without_rowid && table.give_rowid().is_none() {
                return Err(format!(
                    "table {}: OxiSQL cannot make an ordinary table of it, and needs one: {}",
                    table.name, table.sql
                ));
            }
        }
    }
    Ok((found, check))
}

/// Plans a table for the rows that break a `UNIQUE`.
fn set_aside(survey: &mut Survey) {
    let mut names: HashSet<String> = survey
        .tables()
        .map(|table| table.name.to_ascii_lowercase())
        .collect();
    let mut tables: Vec<String> = survey.doubles.keys().cloned().collect();
    tables.sort_unstable();
    for table in tables {
        let Some(place) = survey
            .objects
            .iter()
            .position(|o| matches!(o, Object::Table(t) if t.name == table))
        else {
            continue;
        };
        let Object::Table(of) = &survey.objects[place] else {
            continue;
        };
        let (name, sql) = build::beside(of, |name| names.contains(&name.to_ascii_lowercase()));
        let Some(definition) = definition::Table::of(&sql) else {
            continue;
        };
        names.insert(name.to_ascii_lowercase());
        survey.beside.insert(table, name.clone());
        let new = Table::new(name, sql, definition);
        survey
            .objects
            .insert(place + 1, Object::Table(Box::new(new)));
    }
}

/// Builds the new database in its file, and leaves it on the disk.
fn fill(
    image: &Image,
    old: &Survey,
    temporary: &Temporary,
    keep_log: bool,
) -> std::result::Result<(), String> {
    let engine = |nulls_in_keys| {
        engine::open_aside(
            &temporary.path,
            Way {
                keep_log,
                nulls_in_keys,
            },
        )
        .map_err(Refusal::into_text)
    };
    build(image, old, &engine(true)?)?;
    // The engine has written it under other names, so it reads it once with the right ones.
    let engine = engine(false)?;
    let main = engine.main().ok_or("it is not a file")?;
    let new = Image::of(&*main)?.ok_or("nothing came of it")?;
    proven(&engine, &new, old)?;
    if is_marked(&new) || keep_log && !new.is_all_in_log() {
        return Err("the new database is not complete, which is a fault of OxiSQL".to_owned());
    }
    main.settle().map_err(|error| {
        format!(
            "\"{}\" cannot be written to the disk: {error}",
            temporary.path
        )
    })
}

/// Proves that nothing is missing in the new database, and that nothing is wrong with it.
fn proven(engine: &Engine, new: &Image, old: &Survey) -> std::result::Result<(), String> {
    let prove = || {
        build::try_out(engine, old)?;
        let mut found = survey(new, &[]);
        build::prove(engine, &mut found)?;
        if found.findings.iter().any(is_wrong) {
            return Err(listed(&found.findings));
        }
        old.compare(&found)
    };
    prove().map_err(|what| {
        format!("the new database is not right, which is a fault of OxiSQL: {what}")
    })
}

/// The name of a new file. An empty one has it until the database is finished, and the lock on that says that it is taken.
struct Place {
    path: String,
    _lock: Arc<MainFile>,
}

impl Place {
    fn take(path: &str) -> std::result::Result<Self, String> {
        Ok(Self {
            path: path.to_owned(),
            _lock: MainFile::to_fill(path).map_err(Refusal::into_text)?,
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        // A finished database is not empty.
        if std::fs::metadata(&self.path).is_ok_and(|there| there.len() == 0) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The files of the new database until it is finished. They go when it is not.
struct Temporary {
    path: String,
}

impl Temporary {
    /// Next to `target`, with the rights of the old file.
    fn beside(target: &str, old: &str) -> std::result::Result<Self, String> {
        let path = format!("{target}-oxisql-upgrade");
        let log = format!("{path}-wal");
        // An attempt that was interrupted has left its files. Nobody else is at it: we have the lock on `target`.
        for (path, start) in [
            (&path, &b"SQLite format 3\0"[..]),
            (&log, &[0x37, 0x7f, 0x06]),
        ] {
            match begins_with(path, start) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Ok(true) => std::fs::remove_file(path)
                    .map_err(|error| format!("cannot remove \"{path}\": {error}"))?,
                Ok(false) => {
                    return Err(format!(
                        "\"{path}\" is in the way, and OxiSQL has not made it"
                    ))
                }
                Err(error) => return Err(format!("cannot read \"{path}\": {error}")),
            }
        }
        io::create_like(&path, old)
            .map_err(|error| format!("cannot create \"{path}\": {error}"))?;
        Ok(Self { path })
    }

    fn log(&self) -> String {
        format!("{}-wal", self.path)
    }
}

/// The file is empty or begins with these bytes.
fn begins_with(path: &str, start: &[u8]) -> std::io::Result<bool> {
    let mut there = Vec::new();
    let file = std::fs::File::open(path)?;
    std::io::Read::read_to_end(
        &mut std::io::Read::take(file, start.len() as u64),
        &mut there,
    )?;
    Ok(there.is_empty() || there == start)
}

impl Drop for Temporary {
    fn drop(&mut self) {
        // What has got its place is not here any more.
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.log());
    }
}
