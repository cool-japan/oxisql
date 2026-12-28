//! One connection: its statements, its open results, and whose turn it is.
//!
//! The engine runs a statement step by step and knows nothing of tasks: what two statements of one connection may do at the
//! same time is up to the one who steps them. Three rules hold here:
//!
//! * One step after the other, under a lock that nobody holds while waiting. Who finds it taken, or a file locked by another
//!   program, sleeps a little and asks again. A call that is given up in between leaves nothing behind.
//! * What an open result has still to give is read into memory before a statement of the same connection changes anything:
//!   the engine loses rows otherwise.
//! * A panic of the engine does not get out. It ends the statement, the connection, or the database for everybody, depending
//!   on what can still be trusted after it.

use crate::cache::Cache;
use crate::convert;
use crate::dialect::{
    settle_all, sort_definitions, AtWork, Made, Partial, Scene, Tables as Ordered, AS_IT_IS,
};
use crate::engine::{self, fault, guarded, Attempt, Engine, Use};
use crate::estimates;
use crate::file::upgrade::OldFiles;
use crate::io::{locked, Mode, Refusal, Syncs};
use crate::sql::{self, Kind, Pragma, Target};
use crate::{timer, Error, Result, Value};
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fmt::{self, Write};
use std::num::NonZero;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, TryLockError, Weak};
use std::thread::JoinHandle;
use std::time::Duration;
use turso_core::namespace::NamespaceId;
use turso_core::schema::Schema as Tables;
use turso_core::{LimboError, StepResult};

pub(crate) mod guard;
mod limits;

pub(crate) type Row = Vec<Value>;
type Core = Arc<turso_core::Connection>;
/// Values with the numbers of their parameters.
pub(crate) type Bindings = Vec<(NonZero<usize>, turso_core::Value)>;

/// The time between two looks at a lock.
const MOMENT: Duration = Duration::from_millis(1);

/// How much of one open result is read into memory before a change, in bytes.
const AHEAD: usize = if cfg!(target_family = "wasm") {
    64 << 20
} else {
    512 << 20
};

/// How much a transaction that was taken back may leave in the `-wal`, in bytes. SQLite leaves everything until the last
/// connection is closed.
const LEFT_OVER: u64 = 64 << 20;

/// Why a call cannot go on.
pub(crate) enum Stop {
    /// Somebody else has to do something first: ask again after this time.
    Wait(Duration),
    Failed(Error),
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Stop::Failed(error)
    }
}

fn spill_limit() -> u64 {
    #[cfg(test)]
    if let Some(limit) = fault::left_over() {
        return limit;
    }
    LEFT_OVER
}

fn failure(text: impl Into<String>) -> Error {
    Error::SqlExecutionFailure(text.into())
}

/// What is known about a statement once the engine has compiled it.
pub(crate) struct Facts {
    /// Names and declared types.
    pub(crate) columns: Vec<(String, Option<String>)>,
    kind: Kind,
    /// The names of the parameters, and how many there are.
    names: HashMap<String, NonZero<usize>>,
    parameters: usize,
    /// It leaves every database as it is.
    readonly: bool,
    /// It counts the rows that it changes.
    counts: bool,
    /// The databases that it changes: 0 is the main one, 1 has the temporary tables, the others are attached.
    pub(crate) changes: Vec<usize>,
    /// It has a database open while it runs.
    reads: bool,
    /// It has nothing to do, such as `CREATE TABLE IF NOT EXISTS` for a table that is there, or a `PRAGMA` that nobody knows.
    idle: bool,
    /// The engine reads the schema again when it has run.
    reloads: bool,
    /// It is an `ALTER TABLE`.
    alters: bool,
    /// The partial indexes that it was compiled for.
    partial: Arc<Partial>,
    made: Made,
    program: Weak<turso_core::PreparedProgram>,
}

impl Facts {
    /// Of a text without any statement.
    fn nothing() -> Self {
        Self {
            columns: Vec::new(),
            kind: Kind::Plain,
            names: HashMap::new(),
            parameters: 0,
            readonly: true,
            counts: false,
            changes: Vec::new(),
            reads: false,
            idle: false,
            reloads: false,
            alters: false,
            partial: Arc::default(),
            made: Made::default(),
            program: Weak::new(),
        }
    }

    fn of(sql: &str, kind: Kind, partial: Arc<Partial>, statement: &turso_core::Statement) -> Self {
        let program = statement.get_program().prepared();
        let parameters = statement.parameters();
        // That of the statement which gives the journal mode is ours, not one of the user.
        let answered = matches!(&kind, Kind::Pragma(pragma) if pragma.name == "journal_mode");
        let count = if answered { 0 } else { parameters.count() };
        let names = (1..=count).filter_map(NonZero::new);
        let readonly = program.readonly || kind == Kind::Explain;
        let (mut reads, mut idle) = (
            false,
            !readonly && matches!(kind, Kind::Plain | Kind::Pragma(_) | Kind::Vacuum(_)),
        );
        let mut reloads = false;
        for instruction in &program.insns {
            match Name::of(instruction).as_str() {
                "Init" | "Transaction" | "Goto" | "Halt" => {}
                name => {
                    idle = false;
                    reloads |= name == "ParseSchema";
                    // A virtual table can have statements of its own, which read the database.
                    reads |= matches!(name, "OpenRead" | "OpenWrite")
                        || name == "VOpen" && !is_series(sql);
                }
            }
        }
        // `CREATE INDEX` counts as well, in the eyes of the engine.
        let counts = program.change_cnt_on && !readonly && !reloads;
        let mut changes: Vec<usize> = program.write_databases.iter().collect();
        if readonly {
            changes.clear();
        } else if changes.is_empty() {
            changes.push(turso_core::MAIN_DB_ID);
        }
        if changes.contains(&turso_core::TEMP_DB_ID) && !counts {
            // The engine names the main database for every change of a schema.
            let mut changed = program.insns.iter().filter(|i| {
                !matches!(
                    Name::of(i).as_str(),
                    "Transaction" | "OpenRead" | "ReadCookie"
                )
            });
            if !changed.any(names_main) {
                changes.retain(|id| *id != turso_core::MAIN_DB_ID);
            }
        }
        Self {
            columns: (0..statement.num_columns())
                .map(|i| {
                    (
                        statement.get_column_name(i).into_owned(),
                        statement.get_column_decltype(i),
                    )
                })
                .collect(),
            names: names
                .filter_map(|number| {
                    let name = parameters.name(number)?;
                    Some((sql::parameter_name(name), number))
                })
                .collect(),
            parameters: count,
            readonly,
            counts,
            changes,
            reads,
            idle,
            reloads,
            alters: sql::alters(sql),
            partial,
            made: Made::default(),
            program: Arc::downgrade(program),
            kind,
        }
    }

    /// For the engine, while the statement runs: it can compile it again then.
    fn at_work(&self) -> AtWork {
        AtWork::on(Scene {
            partial: self.partial.clone(),
            alters: self.alters,
            made: self.made.clone(),
            ..Scene::default()
        })
    }

    /// They are those of this program.
    fn are_of(&self, program: &Arc<turso_core::PreparedProgram>) -> bool {
        self.program.as_ptr() == Arc::as_ptr(program)
    }

    /// It creates or drops something, or it does what only one of its kind can do.
    fn changes_schema(&self) -> bool {
        !self.readonly && !self.counts
    }

    /// The names of all parameters, in the order of their numbers.
    pub(crate) fn parameters(&self) -> Vec<Option<String>> {
        let mut all = vec![None; self.parameters];
        for (name, number) in &self.names {
            if let Some(place) = all.get_mut(number.get() - 1) {
                *place = Some(name.clone());
            }
        }
        all
    }

    /// The number of the parameter with this name.
    pub(crate) fn parameter(&self, name: &str) -> Option<NonZero<usize>> {
        self.names.get(name).copied()
    }

    /// Which open results of the connection have to be read to their end before this statement runs.
    fn ends(&self) -> Ends {
        match &self.kind {
            Kind::Explain => Ends::None,
            Kind::Plain if self.readonly || self.idle => Ends::None,
            Kind::Plain if self.counts => Ends::Readers,
            kind @ Kind::Pragma(_) if self.readonly && !kind.acts_at_once() => Ends::None,
            _ => Ends::All,
        }
    }

    fn journal_mode(&self) -> Option<&Pragma> {
        match &self.kind {
            Kind::Pragma(pragma) if pragma.name == "journal_mode" => Some(pragma),
            _ => None,
        }
    }
}

/// Nothing in the statement reads the database by means of a virtual table: the one it has gives numbers.
fn is_series(sql: &str) -> bool {
    let sql = sql.to_ascii_lowercase();
    sql.contains("generate_series") && !sql.contains("pragma_")
}

/// The instruction does something in the main database, or runs a program of its own, which may do so.
fn names_main(instruction: &impl fmt::Debug) -> bool {
    let text = format!("{instruction:?}");
    text.contains("db: 0,") || text.contains("db: 0 ") || text.starts_with("Program")
}

/// The name of an instruction. The type cannot be named here, but it can say what it is.
#[derive(Default)]
struct Name([u8; 24], usize);

impl Name {
    fn of(instruction: &impl fmt::Debug) -> Self {
        let mut name = Self::default();
        // The name comes first; the error ends the rest.
        let _ = write!(name, "{instruction:?}");
        name
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0[..self.1]).unwrap_or_default()
    }
}

impl Write for Name {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.1 = text.len().min(self.0.len());
        self.0[..self.1].copy_from_slice(&text.as_bytes()[..self.1]);
        Err(fmt::Error)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ends {
    None,
    /// Those that have a database open.
    Readers,
    All,
}

struct Slot {
    sql: Arc<str>,
    statement: turso_core::Statement,
    facts: Arc<Facts>,
    /// The same for those who have the statement.
    known: Arc<Mutex<Arc<Facts>>>,
    /// The state of the schema that it was compiled for.
    schema: Schema,
    /// The last run that had started on the connection when this was compiled, and the last statement that acts at once.
    compiled: (u64, u64),
    /// The number of the run; every run of the connection has its own.
    run: u64,
    /// The run has begun and is not over.
    open: bool,
    /// What the SQL function `changes()` said before it.
    changes: i64,
    /// It runs within the savepoint [`CHANGE`].
    saved: bool,
    /// Who gets the rows.
    reader: Weak<Cursor>,
    /// The file that `ATTACH` is about to use.
    file: Option<Use>,
    /// The file that `VACUUM INTO` is about to make.
    copy: Option<String>,
}

impl Slot {
    fn know(&mut self, facts: Facts) {
        self.facts = Arc::new(facts);
        *locked(&self.known) = self.facts.clone();
    }
}

/// Where `ALTER TABLE` begins within a transaction. When the engine refuses to drop a column that a view names, it has changed
/// the schema that it keeps in memory already, and only a savepoint gives it back the right one.
const CHANGE: &str = "\"oxisql: change\"";

/// The version of the main schema, and how many changes of any schema this connection has made.
type Schema = (u32, u64);

/// The partial indexes of all databases, and the schemas in which they stand.
struct Known {
    partial: Arc<Partial>,
    /// The engine makes a new one for every change, and nothing else gets this place in memory as long as it is known here.
    main: Weak<Tables>,
    others: Vec<(usize, usize, u32)>,
    schemas: u64,
    /// One of the views can have a RIGHT or FULL JOIN in it.
    joins_right: bool,
}

#[derive(Default)]
struct State {
    /// `None` when the connection is closed.
    core: Option<Core>,
    /// Why it was closed before its time.
    reason: Option<String>,
    cache: Option<Arc<Cache>>,
    slots: HashMap<u64, Slot>,
    /// The last numbers given to a statement and to a run.
    last_slot: u64,
    last_run: u64,
    /// How many statements have been compiled that act at once.
    last_act: u64,
    /// How many statements have run that can change a schema.
    schemas: u64,
    /// The attached databases with their numbers.
    attached: Vec<(usize, Use)>,
    /// The numbers of all databases that can have indexes, beside the main one.
    others: Vec<usize>,
    known: Option<Known>,
    /// New databases that this connection is making the first change in.
    founding: Vec<Use>,
    /// `ANALYZE` has run, and the engine has not looked at its numbers.
    counted: bool,
}

/// What can go as soon as somebody has the lock.
enum Retired {
    Statement(u64),
    /// This run of this statement.
    Run(u64, u64),
}

pub(crate) struct Link {
    user: Use,
    /// What to do when `ATTACH` meets a file of an earlier version.
    old_files: OldFiles,
    state: Mutex<State>,
    retired: Mutex<Vec<Retired>>,
    /// The number of rows that the last statement has changed.
    changes: AtomicI64,
    in_transaction: AtomicBool,
}

impl Link {
    pub(crate) fn new(user: Use, old_files: OldFiles) -> Result<Arc<Self>> {
        let core = user.connect()?;
        let cache = Cache::watch(&core, &user.shared);
        let link = Arc::new(Self {
            state: Mutex::new(State {
                core: Some(core),
                cache: Some(cache),
                ..State::default()
            }),
            retired: Mutex::default(),
            changes: AtomicI64::new(0),
            in_transaction: AtomicBool::new(false),
            user,
            old_files,
        });
        link.user.register(&link);
        Ok(link)
    }

    pub(crate) fn changes(&self) -> i64 {
        self.changes.load(Ordering::Relaxed)
    }

    /// A transaction is open that ends with `COMMIT` or `ROLLBACK`.
    pub(crate) fn in_transaction(&self) -> bool {
        self.in_transaction.load(Ordering::Acquire)
    }

    /// Runs `work` until it has an answer, each time with the state for itself.
    async fn alone<T>(
        self: &Arc<Self>,
        mut work: impl FnMut(&mut State) -> std::result::Result<T, Stop>,
    ) -> Result<T> {
        let mut rounds = 0u32;
        loop {
            let answer = match self.state.try_lock() {
                Ok(mut state) => self.with(&mut state, &mut work),
                Err(TryLockError::Poisoned(state)) => self.with(&mut state.into_inner(), &mut work),
                Err(TryLockError::WouldBlock) => Err(Stop::Wait(MOMENT)),
            };
            self.tidy();
            match answer {
                Ok(answer) => return Ok(answer),
                Err(Stop::Failed(error)) => return Err(error),
                Err(Stop::Wait(time)) => {
                    rounds = rounds.wrapping_add(1);
                    if time.is_zero() && !rounds.is_multiple_of(64) {
                        timer::give_way().await;
                    } else {
                        timer::sleep(time.max(MOMENT)).await;
                    }
                }
            }
        }
    }

    /// The same at once, on this thread. Nobody holds the lock for longer than one step takes.
    fn now<T>(self: &Arc<Self>, work: impl FnOnce(&mut State) -> T) -> T {
        let answer = self.with(&mut locked(&self.state), work);
        self.tidy();
        answer
    }

    fn with<T>(self: &Arc<Self>, state: &mut State, work: impl FnOnce(&mut State) -> T) -> T {
        state.clear(self);
        let answer = work(state);
        let open = state.core.as_ref().is_some_and(|c| !c.get_auto_commit());
        self.in_transaction.store(open, Ordering::Release);
        answer
    }

    fn retire(self: &Arc<Self>, item: Retired) {
        locked(&self.retired).push(item);
        self.tidy();
    }

    /// Lets go what is not used any more. If somebody else has the state, they look here after they have given it back.
    fn tidy(self: &Arc<Self>) {
        while !locked(&self.retired).is_empty() {
            match self.state.try_lock() {
                Ok(mut state) => self.with(&mut state, |_| ()),
                Err(TryLockError::Poisoned(state)) => self.with(&mut state.into_inner(), |_| ()),
                Err(TryLockError::WouldBlock) => return,
            }
        }
    }

    /// Compiles a statement. A `PRAGMA` with a value has its effect already then, as in SQLite.
    pub(crate) async fn prepare(self: &Arc<Self>, sql: &str) -> Result<Arc<Prepared>> {
        self.alone(|state| Ok(state.prepare(self, sql)?)).await
    }

    /// Takes back an open transaction, at once and on this thread.
    pub(crate) fn roll_back(self: &Arc<Self>) -> Result<()> {
        self.now(|state| state.roll_back(self))
    }

    pub(crate) fn set_busy_timeout(self: &Arc<Self>, time: Duration) -> Result<()> {
        self.now(|state| {
            state.core(self)?.set_busy_timeout(time);
            Ok(())
        })
    }

    /// Closes the connection because the database cannot be used any more. `false`: a statement is running.
    pub(crate) fn let_go(&self) -> bool {
        let reason = self.user.check().err();
        match self.state.try_lock() {
            Ok(mut state) => state.close(&self.user, reason),
            Err(TryLockError::Poisoned(state)) => state.into_inner().close(&self.user, reason),
            Err(TryLockError::WouldBlock) => return false,
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn cache(self: &Arc<Self>) -> Option<Arc<Cache>> {
        self.now(|state| state.cache.clone())
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let state = self.state.get_mut();
        let state = state.unwrap_or_else(std::sync::PoisonError::into_inner);
        state.close(&self.user, None);
    }
}

impl State {
    /// The connection of the engine, if it can still be used.
    fn core(&mut self, link: &Link) -> Result<Core> {
        let attached = self.attached.iter().map(|(_, engine)| engine);
        let broken = std::iter::once(&link.user)
            .chain(attached)
            .find_map(|engine| engine.check().err());
        if broken.is_some() {
            self.close(&link.user, broken);
        }
        match (&self.core, &self.reason) {
            (Some(core), _) => Ok(core.clone()),
            (None, Some(reason)) => Err(failure(reason.clone())),
            (None, None) => Err(failure("the connection is closed")),
        }
    }

    fn close(&mut self, engine: &Engine, reason: Option<String>) {
        for (_, slot) in self.slots.drain() {
            let _ = guarded(|| drop(slot));
        }
        self.cache = None;
        if let Some(core) = self.core.take() {
            engine.disconnect(core);
            self.reason = reason;
        }
        self.founding.drain(..).for_each(|engine| engine.founded());
        self.attached.clear();
    }

    /// Lets go what nobody uses any more.
    fn clear(&mut self, link: &Link) {
        let retired = std::mem::take(&mut *locked(&link.retired));
        for item in retired {
            match item {
                Retired::Run(id, run) => {
                    if self.slots.get(&id).is_some_and(|s| s.open && s.run == run) {
                        self.end(link, id, None);
                    }
                }
                Retired::Statement(id) => {
                    if self.slots.get(&id).is_some_and(|slot| slot.open) {
                        self.end(link, id, None);
                    }
                    let slot = self.slots.remove(&id);
                    let _ = guarded(|| drop(slot));
                }
            }
        }
    }

    /// The database of the connection, and those that are attached to it.
    fn engines<'s>(&'s self, link: &'s Link) -> impl Iterator<Item = &'s Use> {
        std::iter::once(&link.user).chain(self.attached.iter().map(|(_, engine)| engine))
    }

    /// The error of the engine in our words, with what the operating system has said.
    fn error(&self, link: &Link, error: LimboError) -> Error {
        let said = self
            .engines(link)
            .find_map(|engine| engine.shared.take_failure());
        let error = convert::error(error, said);
        match &error {
            // The engine does not know all that is in a file.
            Error::SqlExecutionFailure(text) => self
                .engines(link)
                .find_map(|engine| engine.explain(text))
                .map_or(error, failure),
            _ => error,
        }
    }

    /// The engine does not see a virtual table, and would take a table of that name in a database that is looked through later.
    fn takes_another(&self, link: &Link, core: &Core, sql: &str) -> Result<()> {
        if self.attached.is_empty() {
            return Ok(());
        }
        for (place, engine) in self.engines(link).enumerate() {
            for (name, error) in engine.hidden().tables() {
                let there = |database: &str| {
                    let probe = format!("SELECT 1 FROM {database}{}", sql::quoted(name));
                    guarded(|| core.prepare(&probe).is_ok()).unwrap_or_default()
                };
                let before = || there("temp.") || place > 0 && there("main.");
                if sql::names_alone(sql, name) && there("") && !before() {
                    return Err(failure(error));
                }
            }
        }
        Ok(())
    }

    fn prepare(&mut self, link: &Arc<Link>, sql: &str) -> Result<Arc<Prepared>> {
        if sql::is_empty(sql) {
            let known = Arc::new(Mutex::new(Arc::new(Facts::nothing())));
            return Ok(Prepared::new(link, 0, known));
        }
        self.core(link)?;
        let one = guarded(|| sql::first_statement(sql))
            .map_err(|panic| failure(fault(&panic, "the statement was not run")))?;
        if one.is_some_and(|end| !sql::is_empty(&sql[end..])) {
            return Err(failure(
                "more than one statement: `execute_batch` runs all of them, this call takes one",
            ));
        }
        // Only what this crate writes itself passes with this mark.
        let unmarked = sql.starts_with(AS_IT_IS).then(|| format!(" {sql}"));
        let sql = unmarked.as_deref().unwrap_or(sql);
        let (statement, facts) = self.compile(link, sql)?;
        let facts = Arc::new(facts);
        let known = Arc::new(Mutex::new(facts.clone()));
        self.last_slot += 1;
        let slot = Slot {
            sql: sql.into(),
            statement,
            facts,
            known: known.clone(),
            schema: self.schema(link)?,
            compiled: (self.last_run, self.last_act),
            run: 0,
            open: false,
            changes: 0,
            saved: false,
            reader: Weak::new(),
            file: None,
            copy: None,
        };
        self.slots.insert(self.last_slot, slot);
        Ok(Prepared::new(link, self.last_slot, known))
    }

    fn schema(&mut self, link: &Link) -> Result<Schema> {
        let core = self.core(link)?;
        Ok((core.current_schema().schema_version, self.schemas))
    }

    fn compile(&mut self, link: &Link, sql: &str) -> Result<(turso_core::Statement, Facts)> {
        let core = self.core(link)?;
        let kind = Kind::of(sql);
        let instead = match &kind {
            Kind::Pragma(pragma) => {
                let instead = pragma.instead();
                if !matches!(instead, Ok(None)) {
                    self.check_pragma(link, &core, pragma, sql)?;
                }
                instead.map_err(failure)?
            }
            // There is no file that could become smaller, or nothing in it. The engine refuses it, SQLite does not.
            Kind::Vacuum(None)
                if (link.user.in_memory() || !core.is_db_initialized())
                    && core.get_auto_commit()
                    && sql::is_about_main(sql) =>
            {
                Some(Cow::Borrowed(sql::NOTHING))
            }
            _ => None,
        };
        let text = match sql::with_names_as_they_are(sql) {
            Some((text, words)) => {
                for word in words {
                    guarded(|| core.prepare(format!("DETACH DATABASE {word}")).map(drop))
                        .map_err(|panic| failure(fault(&panic, "the statement was not run")))?
                        .map_err(|error| self.error(link, error))?;
                }
                Cow::Owned(sql::with_readable_names(&text).into_owned())
            }
            None => instead.unwrap_or_else(|| sql::with_readable_names(sql)),
        };
        let text = match self.guard(link, &core, &text)? {
            Some(other) => Cow::Borrowed(other),
            None => text,
        };
        let at_once = kind.acts_at_once();
        self.last_act += u64::from(at_once);
        let changing = self.changing(link, &core, sql);
        if sql::asks_for_columns(&text)
            && core
                .current_schema()
                .views(NamespaceId::ROOT)
                .next()
                .is_some()
        {
            let settled = guarded(|| core.with_schema_mut(settle_all)?);
            settled
                .map_err(|panic| self.broken(link, &panic, false))?
                .map_err(|error| self.error(link, error))?;
        }
        if matches!(&kind, Kind::Pragma(pragma) if pragma.name == "fullfsync" && at_once) {
            // The answer is part of the compiled question, and the engine does not renew it for this setting.
            core.bump_prepare_context_generation();
        }
        let mut partial = self.partial(link, &core)?;
        self.check_joins(&core, &text)?;
        self.check_limit(&core, &text)?;
        self.check_alter(&core, &text)?;
        self.check_drop(&core, &text)?;
        let compiled = guarded(|| {
            let work = AtWork::on(Scene {
                partial: partial.clone(),
                alters: sql::alters(sql),
                changing,
                ..Scene::default()
            });
            let mut statement = core.prepare(&text);
            if statement.is_err() && work.has_added() {
                work.add_nothing();
                partial = Arc::default();
                statement = core.prepare(&text);
            }
            let statement = statement?;
            #[cfg(test)]
            fault::reached(fault::Place::Compiling);
            let facts = Facts::of(sql, kind, partial, &statement);
            Ok((statement, facts))
        });
        match compiled {
            Ok(Ok(done)) => self.takes_another(link, &core, sql).map(|()| done),
            Ok(Err(error)) => Err(self.error(link, limits::explain(&core, error))),
            // Compiling changes nothing, and all its locks are given back on the way out.
            Err(panic) if !at_once && !core.is_nested_stmt() => {
                Err(failure(fault(&panic, "the statement was not run")))
            }
            Err(panic) => Err(self.broken(link, &panic, false)),
        }
    }

    /// What the partial indexes of all databases say.
    fn partial(&mut self, link: &Link, core: &Core) -> Result<Arc<Partial>> {
        let looked = guarded(|| {
            // The engine does this itself when it compiles, but then it is too late for what is worked out here.
            core.maybe_update_schema();
            let mut main = core.current_schema();
            let known = self.known.as_ref();
            if known.is_none_or(|known| known.main.as_ptr() != Arc::as_ptr(&main)) {
                drop(main);
                // Without them a plan can be slow, but not wrong.
                let _ = core.with_schema_mut(|tables| {
                    estimates::fill(tables);
                    sort_definitions(tables)
                });
                main = core.current_schema();
            }
            let place = |id: &usize| {
                core.with_schema(*id, |tables| {
                    (
                        *id,
                        std::ptr::from_ref(tables).addr(),
                        tables.schema_version,
                    )
                })
            };
            let others: Vec<_> = self.others.iter().map(place).collect();
            let same = |known: &&Known| {
                known.main.as_ptr() == Arc::as_ptr(&main)
                    && known.others == others
                    && known.schemas == self.schemas
            };
            if let Some(known) = self.known.as_ref().filter(same) {
                return Ok(known.partial.clone());
            }
            let (mut partial, mut open, mut joins_right) = (Partial::default(), None, false);
            let mut look = |tables: &Tables| {
                joins_right |= tables
                    .views(NamespaceId::ROOT)
                    .any(|(_, view)| sql::joins_right(&view.sql));
                for index in tables.all_indexes() {
                    if index
                        .where_clause
                        .as_ref()
                        .is_some_and(|predicate| !partial.add(&index.table_name, predicate))
                    {
                        open = Some(index.name.as_str().to_owned());
                    }
                }
            };
            look(&main);
            self.others
                .iter()
                .for_each(|id| core.with_schema(*id, &mut look));
            match open {
                Some(index) => Err(index),
                None => {
                    #[cfg(test)]
                    fault::looked();
                    partial.ordered = Ordered::of(&main);
                    let partial = Arc::new(partial);
                    let main = Arc::downgrade(&main);
                    self.known = Some(Known {
                        partial: partial.clone(),
                        main,
                        others,
                        schemas: self.schemas,
                        joins_right,
                    });
                    Ok(partial)
                }
            }
        });
        match looked {
            Ok(Ok(partial)) => Ok(partial),
            // The engine would read through it where that loses rows.
            Ok(Err(index)) => Err(failure(format!(
                "the partial index \"{index}\" was not read as it should be: close all connections of this database and open it again"
            ))),
            Err(panic) => Err(self.broken(link, &panic, false)),
        }
    }

    /// The text of the table to which the statement adds a column, or from which it takes one.
    fn changing(&mut self, link: &Link, core: &Core, sql: &str) -> Option<(String, sql::Change)> {
        let (database, table, change) = sql::changes_columns(sql)?;
        let mut databases = core.list_all_databases();
        // SQLite looks at the temporary tables first.
        databases.sort_by_key(|(id, _, _)| (*id != turso_core::TEMP_DB_ID, *id));
        let table = [(NonZero::<usize>::MIN, turso_core::Value::build_text(table))];
        for (_, name, _) in databases {
            if database
                .as_ref()
                .is_none_or(|database| database.eq_ignore_ascii_case(&name))
            {
                let name = sql::quoted(&name);
                let find = format!("SELECT sql FROM {name}.sqlite_schema WHERE type = 'table' AND lower(name) = lower(?1)");
                let found = self.run_here(link, &find, &table).unwrap_or_default();
                if let Some(Value::Text(text)) = found.into_iter().flatten().next() {
                    return Some((text, change));
                }
            }
        }
        None
    }

    /// After a panic while a statement ran. One that only reads leaves the database as it is, and this connection ends.
    /// After one that changes something, what all connections share may be wrong, and the database ends for this process.
    fn broken(&mut self, link: &Link, panic: &str, changing: bool) -> Error {
        let engines: Vec<Use> = std::iter::once(&link.user)
            .chain(self.attached.iter().map(|(_, engine)| engine))
            .cloned()
            .collect();
        let sync_failed = engines.iter().any(|engine| engine.shared.sync_failed());
        let said = engines.iter().find_map(|e| e.shared.take_failure());
        let what = if changing || sync_failed {
            "close all its connections and open it again"
        } else {
            "close this connection and open another one"
        };
        let text = match said {
            Some(said) if sync_failed => {
                format!("disk I/O error: {said}; what the disk holds is unknown after that: {what}")
            }
            _ => fault(panic, what),
        };
        if changing || sync_failed {
            for engine in engines {
                engine.break_down(text.clone());
            }
        }
        self.close(&link.user, Some(text.clone()));
        failure(text)
    }

    fn slot(&mut self, id: u64) -> Result<&mut Slot> {
        self.slots
            .get_mut(&id)
            .ok_or_else(|| failure("the statement is closed"))
    }

    /// Everything that has to happen before the first step. Gives the number of the run.
    fn begin(
        &mut self,
        link: &Link,
        start: &mut Start,
        reader: &Arc<Cursor>,
    ) -> std::result::Result<u64, Stop> {
        self.core(link)?;
        self.read_rest(link, start.slot)?;
        let facts = self.refresh(link, start.slot)?;
        if facts.ends() != Ends::None {
            let ends = facts.ends();
            let others: Vec<u64> = self
                .slots
                .iter()
                .filter(|(_, slot)| slot.open && (ends == Ends::All || slot.facts.reads))
                .map(|(id, _)| *id)
                .collect();
            for id in others {
                self.read_rest(link, id)?;
            }
        }
        // Reading the rest can have closed the connection.
        let core = self.core(link)?;
        let mut bindings = std::mem::take(&mut start.bindings);
        let changes = core.changes();
        let prepared = self.prepare_ground(link, &core, &facts, &bindings, start);
        core.set_changes(changes);
        let answer = match prepared {
            Ok(answer) => answer,
            Err(stop) => {
                start.bindings = bindings;
                self.settle();
                return Err(stop);
            }
        };
        if let Some(mode) = answer {
            bindings = vec![(NonZero::<usize>::MIN, turso_core::Value::build_text(mode))];
        }
        start.waiting = None;
        link.user.shared.take_failure();

        self.last_run += 1;
        let run = self.last_run;
        let slot = self.slot(start.slot)?;
        if start.fresh {
            slot.statement.clear_bindings();
        }
        for (number, value) in bindings {
            slot.statement
                .bind_at(number, value)
                .map_err(|error| convert::error(error, None))?;
        }
        let saved = facts.alters && !core.get_auto_commit();
        if saved {
            self.run_here(link, &format!("SAVEPOINT {CHANGE}"), &[])?;
        }
        let slot = self.slot(start.slot)?;
        slot.run = run;
        slot.open = true;
        slot.changes = changes;
        slot.saved = saved;
        slot.reader = Arc::downgrade(reader);
        slot.file = start.file.take();
        slot.copy = start.copy.take();
        Ok(run)
    }

    /// Compiles the statement again if what it was compiled for is not so any more.
    fn refresh(&mut self, link: &Link, id: u64) -> Result<Arc<Facts>> {
        let core = self.core(link)?;
        core.maybe_update_schema();
        let schema = self.schema(link)?;
        let now = (self.last_run, self.last_act);
        let slot = self.slot(id)?;
        let program = slot.statement.get_program().prepared();
        let at_once = slot.facts.kind.acts_at_once();
        let stale = if at_once {
            slot.compiled != now
        } else {
            // Others can have changed the schema of an attached database: whether there is nothing to do has to be right.
            slot.facts.changes_schema()
                || slot.schema != schema
                || !program.prepare_context.matches_connection(&core)
        };
        if stale {
            let sql = slot.sql.clone();
            let (statement, facts) = self.compile(link, &sql)?;
            let now = (self.last_run, self.last_act);
            let slot = self.slot(id)?;
            slot.know(facts);
            slot.schema = schema;
            slot.compiled = now;
            // The engine renews the others by itself, and keeps their parameters.
            if at_once {
                slot.statement = statement;
            }
        }
        Ok(self.slot(id)?.facts.clone())
    }

    /// What some statements need, beside the engine: the files for themselves, another file, or an answer of our own.
    fn prepare_ground(
        &mut self,
        link: &Link,
        core: &Core,
        facts: &Facts,
        bindings: &Bindings,
        start: &mut Start,
    ) -> std::result::Result<Option<&'static str>, Stop> {
        if facts.idle {
            return Ok(None);
        }
        if let Some(pragma) = facts.journal_mode() {
            return Ok(Some(self.journal_mode(link, core, pragma, start)?));
        }
        match &facts.kind {
            Kind::Attach(_) | Kind::Detach if !core.get_auto_commit() => {
                return Err(
                    failure("cannot ATTACH or DETACH a database within a transaction").into(),
                )
            }
            Kind::Attach(target) => self.find_file(link, core, target, bindings, start)?,
            Kind::Vacuum(Some(target)) => {
                start.copy = self.name_of(link, target, bindings)?;
            }
            _ => {}
        }
        if facts.reloads {
            self.can_reload(link, core, &facts.changes)?;
        }
        for engine in self.changed(link, facts) {
            self.take(core, &engine, start)?;
        }
        Ok(None)
    }

    /// The engine names an attached database without quotes when it reads the schema again. If it cannot read that, it stops
    /// between two states: better not to begin.
    fn can_reload(&mut self, link: &Link, core: &Core, databases: &[usize]) -> Result<()> {
        let attached = |id: usize| id > turso_core::TEMP_DB_ID && databases.contains(&id);
        if !databases.iter().any(|id| attached(*id)) {
            return Ok(());
        }
        for (_, name, _) in core
            .list_all_databases()
            .into_iter()
            .filter(|(id, _, _)| attached(*id))
        {
            let schema = format!("SELECT * FROM {name}.sqlite_schema");
            if !sql::is_bare(&name) || self.compile(link, &schema).is_err() {
                return Err(failure(format!(
                    "the schema of \"{name}\" cannot be changed: attach this database under a name that needs no quotes"
                )));
            }
        }
        Ok(())
    }

    /// The databases that this statement is going to change.
    fn changed(&self, link: &Link, facts: &Facts) -> Vec<Use> {
        let all = matches!(facts.kind, Kind::Begin { write: true });
        let nothing_to_move = matches!(&facts.kind, Kind::Pragma(p) if p.name == "wal_checkpoint");
        std::iter::once((turso_core::MAIN_DB_ID, &link.user))
            .chain(self.attached.iter().map(|(id, engine)| (*id, engine)))
            // Like SQLite: `BEGIN IMMEDIATE` only reads a database that cannot be written.
            .filter(|(id, engine)| {
                if all {
                    !engine.is_only_read()
                } else {
                    facts.changes.contains(id)
                }
            })
            .map(|(_, engine)| engine.clone())
            .filter(|engine| {
                let empty = || engine.main().is_some_and(|main| main.wal_is_empty());
                !(nothing_to_move && empty())
            })
            .collect()
    }

    /// Makes sure that nobody else writes this database or has its file open.
    fn take(
        &mut self,
        core: &Core,
        engine: &Use,
        start: &mut Start,
    ) -> std::result::Result<(), Stop> {
        let ours = self.founding.iter().any(|e| Arc::ptr_eq(e, engine));
        let found = !ours && engine.is_empty();
        let refusal = if found && !engine.may_found() {
            Refusal::Busy(BUSY.to_owned())
        } else {
            match engine.begin_writing() {
                Ok(()) => {
                    if found {
                        self.founding.push(engine.clone());
                    }
                    return Ok(());
                }
                Err(refusal) => {
                    if found {
                        engine.founded();
                    }
                    refusal
                }
            }
        };
        Err(start.refused(core, refusal, engine))
    }

    /// `PRAGMA journal_mode`: how other programs see the file.
    fn journal_mode(
        &mut self,
        link: &Link,
        core: &Core,
        pragma: &Pragma,
        start: &mut Start,
    ) -> std::result::Result<&'static str, Stop> {
        let name = pragma.schema.as_deref().unwrap_or("main");
        let engine = if name == "main" {
            link.user.clone()
        } else {
            let all = core.list_all_databases();
            let id = all.iter().find(|(_, n, _)| n.eq_ignore_ascii_case(name));
            let id = id.map(|(id, _, _)| *id);
            match self.attached.iter().find(|(other, _)| Some(*other) == id) {
                Some((_, engine)) => engine.clone(),
                None if id.is_some() || name == "temp" => return Ok("memory"),
                None => return Err(failure(format!("unknown database {name}")).into()),
            }
        };
        let Some(main) = engine.main() else {
            return Ok("memory");
        };
        let text = |mode| match mode {
            Mode::Rollback => "delete",
            Mode::Wal => "wal",
        };
        let wanted = pragma.value.as_deref().map(str::to_ascii_lowercase);
        let mode = match wanted.as_deref() {
            Some("wal") => Mode::Wal,
            Some("delete" | "truncate" | "persist" | "memory" | "off") => Mode::Rollback,
            _ => main.mode(),
        };
        // SQLite, too, answers with the old mode if it cannot change it.
        if mode == main.mode() || !engine.hidden().is_nothing() {
            return Ok(text(main.mode()));
        }
        if !core.get_auto_commit() {
            let text = "cannot change the journal mode from within a transaction";
            return Err(failure(text).into());
        }
        self.take(core, &engine, start)?;
        // What is in the `-wal` has to be in the file before others see it in the other mode.
        let rows = self.run_here(
            link,
            &format!("PRAGMA {}.wal_checkpoint(TRUNCATE)", sql::quoted(name)),
            &[],
        )?;
        self.settle();
        if !main.wal_is_empty() || rows.first().and_then(|r| r.first()) != Some(&Value::Integer(0))
        {
            return Err(start.refused(core, Refusal::Busy(BUSY.to_owned()), &engine));
        }
        main.set_mode(mode).map_err(failure)?;
        Ok(text(mode))
    }

    /// The name of the file that a statement is about to use.
    fn name_of(
        &mut self,
        link: &Link,
        target: &Target,
        bindings: &Bindings,
    ) -> Result<Option<String>> {
        let text = match target {
            Target::Name(name) => return Ok(Some(name.clone())),
            Target::Expression(text) => Target::as_text(text),
        };
        let rows = self.run_here(link, &format!("SELECT {text}"), bindings)?;
        Ok(match rows.into_iter().flatten().next() {
            Some(Value::Text(name)) => Some(name),
            _ => None,
        })
    }

    /// Opens the file of an `ATTACH` the way every database is opened, so that the engine finds it opened.
    fn find_file(
        &mut self,
        link: &Link,
        core: &Core,
        target: &Target,
        bindings: &Bindings,
        start: &mut Start,
    ) -> std::result::Result<(), Stop> {
        if start.file.is_some() {
            return Ok(());
        }
        let Some(name) = self.name_of(link, target, bindings)? else {
            return Ok(());
        };
        if name.is_empty() || name.starts_with(":memory:") || name.starts_with("file::memory:") {
            return Ok(());
        }
        if name.starts_with("file:") {
            // Only the engine can read such a name, and it would go past us.
            if link.user.in_memory() {
                let text = format!("cannot attach \"{name}\": give the path of the file");
                return Err(failure(text).into());
            }
            return Ok(());
        }
        let attempt = match start.opening.take() {
            Some(thread) if !thread.is_finished() => {
                start.opening = Some(thread);
                return Err(Stop::Wait(MOMENT));
            }
            Some(thread) => engine::opened_apart(thread),
            None => match engine::open(&name, link.old_files, false) {
                Attempt::Long => match engine::open_apart(&name, link.old_files) {
                    Ok(thread) => {
                        start.opening = Some(thread);
                        return Err(Stop::Wait(MOMENT));
                    }
                    Err(attempt) => attempt,
                },
                attempt => attempt,
            },
        };
        match attempt {
            Attempt::Done(file) => {
                start.file = Some(file);
                Ok(())
            }
            Attempt::Later | Attempt::Long => Err(Stop::Wait(MOMENT)),
            Attempt::Refused(refusal) => Err(start.refused(core, refusal, &link.user)),
        }
    }

    /// Runs a statement of our own from its beginning to its end.
    fn run_here(
        &mut self,
        link: &Link,
        sql: &str,
        bindings: &[(NonZero<usize>, turso_core::Value)],
    ) -> Result<Vec<Row>> {
        let (statement, facts) = self.compile(link, sql)?;
        let run = self.run_to_end(link, statement, &facts, bindings);
        run.map_err(|stop| match stop {
            Stop::Failed(error) => error,
            Stop::Wait(_) => failure(BUSY),
        })
    }

    fn run_to_end(
        &mut self,
        link: &Link,
        mut statement: turso_core::Statement,
        facts: &Facts,
        bindings: &[(NonZero<usize>, turso_core::Value)],
    ) -> std::result::Result<Vec<Row>, Stop> {
        let io = link.user.io.clone();
        let core = self.core.clone();
        let run = guarded(|| {
            let _work = facts.at_work();
            let _syncs = core.as_deref().map(Syncs::as_set_in);
            let count = statement.parameters_count();
            for (number, value) in bindings.iter().filter(|(n, _)| n.get() <= count) {
                statement.bind_at(*number, value.clone())?;
            }
            let mut rows = Vec::new();
            loop {
                match statement.step()? {
                    StepResult::Row => rows.extend(row(&statement)),
                    StepResult::Done => break,
                    StepResult::IO | StepResult::Yield => io.step()?,
                    StepResult::Sleep { .. } | StepResult::Busy => return Err(LimboError::Busy),
                    StepResult::Interrupt => return Err(LimboError::Interrupt),
                }
            }
            drop(statement);
            Ok(rows)
        });
        match run {
            Ok(Ok(rows)) => Ok(rows),
            Ok(Err(LimboError::Busy)) => Err(Stop::Wait(MOMENT)),
            Ok(Err(error)) => Err(self.error(link, error).into()),
            Err(panic) => Err(self.broken(link, &panic, !facts.readonly).into()),
        }
    }

    /// One step of a run. `None`: the run is over.
    fn step(&mut self, link: &Link, id: u64, run: u64) -> std::result::Result<Option<Row>, Stop> {
        enum Came {
            Row(Row),
            Wait(Duration),
            End(i64),
        }
        let core = self.core(link)?;
        let slot = self.slots.get_mut(&id).filter(|s| s.run == run);
        let slot = match slot {
            Some(slot) if slot.open => slot,
            _ => return Ok(None),
        };
        if slot.facts.idle {
            // The engine would wait for its turn to write.
            self.end(link, id, Some(0));
            return Ok(None);
        }
        let came = guarded(|| {
            let _work = slot.facts.at_work();
            let _syncs = Syncs::as_set_in(&core);
            let step = slot.statement.step()?;
            #[cfg(test)]
            fault::reached(fault::Place::Running);
            if !slot.facts.are_of(slot.statement.get_program().prepared()) {
                // The engine has compiled it again.
                let facts = Facts::of(
                    &slot.sql,
                    slot.facts.kind.clone(),
                    slot.facts.partial.clone(),
                    &slot.statement,
                );
                slot.know(facts);
            }
            Ok(match step {
                StepResult::Row => Came::Row(row(&slot.statement).unwrap_or_default()),
                StepResult::Done => Came::End(slot.statement.n_change()),
                StepResult::IO | StepResult::Yield => {
                    link.user.io.step()?;
                    Came::Wait(Duration::ZERO)
                }
                StepResult::Sleep { duration } => Came::Wait(duration),
                StepResult::Busy => return Err(LimboError::Busy),
                StepResult::Interrupt => return Err(LimboError::Interrupt),
            })
        });
        match came {
            Ok(Ok(Came::Row(row))) => Ok(Some(row)),
            Ok(Ok(Came::Wait(time))) => Err(Stop::Wait(time)),
            Ok(Ok(Came::End(changed))) => {
                self.end(link, id, Some(changed));
                Ok(None)
            }
            Ok(Err(error)) => {
                if link.user.shared.sync_failed() {
                    return Err(self.broken(link, "", true).into());
                }
                let error = self.error(link, error);
                self.end(link, id, None);
                Err(error.into())
            }
            Err(panic) => {
                let changing = !slot.facts.readonly
                    || !matches!(slot.facts.kind, Kind::Plain | Kind::Pragma(_))
                    || guarded(|| core.is_in_write_tx()).unwrap_or(true);
                Err(self.broken(link, &panic, changing).into())
            }
        }
    }

    /// Ends a run: at its end, with the number of rows that it has changed, or before.
    fn end(&mut self, link: &Link, id: u64, changed: Option<i64>) {
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        slot.open = false;
        slot.reader = Weak::new();
        let file = slot.file.take();
        let copy = slot.copy.take();
        let facts = slot.facts.clone();
        let changes = (facts.changes_schema() && slot.run == self.last_run).then_some(slot.changes);
        let sql = slot.sql.clone();
        let saved = std::mem::take(&mut slot.saved);
        // An unfinished change is taken back. That of a statement that has given back rows was complete before the first.
        let reset = guarded(|| {
            let _syncs = self.core.as_deref().map(Syncs::as_set_in);
            slot.statement.reset()
        });
        if let Err(panic) = reset {
            self.broken(link, &panic, !facts.readonly);
            return;
        }
        if saved {
            // If the whole transaction has ended, there is nothing to do.
            if changed.is_none() {
                let _ = self.run_here(link, &format!("ROLLBACK TO {CHANGE}"), &[]);
            }
            let _ = self.run_here(link, &format!("RELEASE {CHANGE}"), &[]);
        }
        // A transaction that begins or is written leaves every schema as this connection sees it. One that is taken back does not.
        let kept = match facts.kind {
            Kind::Begin { .. } => true,
            Kind::Transaction => sql::first_word(&sql) != "rollback",
            _ => false,
        };
        if facts.ends() == Ends::All && !kept {
            self.schemas += 1;
        }
        if sql::first_word(&sql) == "analyze" {
            if let Some(core) = &self.core {
                // It does not know the statement behind a comment, either.
                let known = sql
                    .trim_start()
                    .get(..7)
                    .is_some_and(|word| word.eq_ignore_ascii_case("analyze"));
                self.counted |= !known || !core.get_auto_commit();
                // The engine keeps the plans of what it has compiled. SQLite makes new ones.
                core.bump_prepare_context_generation();
            }
        }
        if facts.changes.contains(&turso_core::TEMP_DB_ID)
            && !self.others.contains(&turso_core::TEMP_DB_ID)
        {
            self.others.push(turso_core::TEMP_DB_ID);
        }
        if let Some(changed) = changed {
            if facts.counts {
                link.changes.store(changed, Ordering::Relaxed);
            } else if !matches!(facts.kind, Kind::Plain | Kind::Pragma(_) | Kind::Explain)
                || !facts.readonly
            {
                link.changes.store(0, Ordering::Relaxed);
            }
            match &facts.kind {
                Kind::Attach(_) | Kind::Detach => self.attached_now(file),
                Kind::Vacuum(None) => self.drop_own_tables(link, &facts.changes, true),
                Kind::Vacuum(Some(_)) => {
                    if let Some(copy) = copy {
                        drop_own_tables_of(&sql::path_of(&copy));
                    }
                }
                Kind::Plain if facts.reloads && sql::creates_a_counter(&sql) => {
                    self.drop_own_tables(link, &facts.changes, false);
                }
                _ => {}
            }
        }
        if let (Some(changes), Some(core)) = (changes, &self.core) {
            // `CREATE INDEX` counts for the engine.
            core.set_changes(changes);
        }
        self.settle();
        if !facts.readonly || facts.kind == Kind::Transaction {
            self.clean_up(link);
            self.look_at_numbers(link);
        }
    }

    /// The engine reads what `ANALYZE` has counted when that ends, but not within a transaction, and then not at all until the file
    /// is opened again. Here it does when the transaction is over.
    fn look_at_numbers(&mut self, link: &Link) {
        let Some(core) = self.core.clone().filter(|core| {
            self.counted && core.get_auto_commit() && !self.slots.values().any(|slot| slot.open)
        }) else {
            return;
        };
        match guarded(|| core.force_reparse_schema_without_publish()) {
            Ok(Ok(())) => {
                self.counted = false;
                core.bump_prepare_context_generation();
            }
            // Somebody else is at work: the next time. Until then the plans are the old ones.
            Ok(Err(_)) => {}
            Err(panic) => {
                self.broken(link, &panic, true);
            }
        }
    }

    /// The engine makes a table of its own for each one with AUTOINCREMENT. It is used only in a journal mode that is not to be
    /// had here, and everybody who opens the file would see it.
    fn drop_own_tables(&mut self, link: &Link, databases: &[usize], remade: bool) {
        const TABLE: &str = "__turso_internal_seq_";
        let Some(core) = self.core.clone() else {
            return;
        };
        for (_, name, _) in core
            .list_all_databases()
            .iter()
            .filter(|(id, _, _)| databases.contains(id))
        {
            let database = sql::quoted(name);
            let begin = format!("{TABLE}__turso_internal_autoincrement_");
            let sql = format!(
                "SELECT name FROM {database}.sqlite_schema WHERE type = 'table' AND substr(name, 1, {}) = '{begin}'",
                begin.len(),
            );
            // What cannot be dropped just now does no harm.
            let own = self.run_here(link, &sql, &[]).unwrap_or_default();
            if remade && !own.is_empty() {
                // After `VACUUM` the engine does not know them until it reads the schema from its beginning.
                match guarded(|| core.force_reparse_schema_without_publish()) {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => break,
                    Err(panic) => {
                        self.broken(link, &panic, true);
                        return;
                    }
                }
            }
            for row in own {
                let Some(Value::Text(table)) = row.first() else {
                    continue;
                };
                let used = format!(
                    "SELECT 1 FROM {database}.{} WHERE is_called LIMIT 1",
                    sql::quoted(table)
                );
                if self
                    .run_here(link, &used, &[])
                    .is_ok_and(|rows| rows.is_empty())
                {
                    let sequence = sql::quoted(&table[TABLE.len()..]);
                    let _ = self.run_here(
                        link,
                        &format!("{AS_IT_IS}DROP SEQUENCE {database}.{sequence}"),
                        &[],
                    );
                }
            }
        }
        link.user.shared.take_failure();
    }

    /// Gives back the disk space of a large change that did not come to its end.
    fn clean_up(&mut self, link: &Link) {
        let spill = &link.user.shared.spill;
        let over = self
            .core
            .as_ref()
            .is_some_and(|core| core.get_auto_commit());
        if !over || spill.open() < spill_limit() || self.slots.values().any(|slot| slot.open) {
            return;
        }
        let rows = self.run_here(link, "PRAGMA main.wal_checkpoint(TRUNCATE)", &[]);
        if rows.is_ok_and(|rows| rows.first().and_then(|r| r.first()) == Some(&Value::Integer(0))) {
            spill.emptied();
        }
        link.user.shared.take_failure();
    }

    /// The databases that are attached after `ATTACH`, which has used `file`, or after `DETACH`.
    fn attached_now(&mut self, mut file: Option<Use>) {
        let Some(core) = &self.core else {
            return;
        };
        let all = core.list_all_databases();
        self.others = all
            .iter()
            .map(|(id, _, _)| *id)
            .filter(|id| *id != turso_core::MAIN_DB_ID)
            .collect();
        self.attached
            .retain(|(id, _)| all.iter().any(|(other, _, _)| id == other));
        for (id, _, path) in all {
            let known = self.attached.iter().any(|(other, _)| *other == id);
            if id > turso_core::MAIN_DB_ID + 1 && !known && !path.is_empty() {
                let file =
                    file.take()
                        .or_else(|| match engine::open(&path, OldFiles::Refuse, true) {
                            Attempt::Done(file) => Some(file),
                            _ => None,
                        });
                if let Some(file) = file {
                    self.attached.push((id, file));
                }
            }
        }
    }

    /// Notes that no transaction is open any more, if that is so.
    fn settle(&mut self) {
        if let Some(cache) = &self.cache {
            cache.look();
            cache.rest();
        }
        if self.core.as_ref().is_some_and(|c| c.get_auto_commit()) {
            self.founding.drain(..).for_each(|engine| engine.founded());
        }
    }

    /// Ends the open run of a statement. What it has still to give goes into the memory of the one who reads it.
    fn read_rest(&mut self, link: &Link, id: u64) -> Result<()> {
        let Some(slot) = self.slots.get(&id).filter(|slot| slot.open) else {
            return Ok(());
        };
        let run = slot.run;
        let Some(reader) = slot.reader.upgrade() else {
            self.end(link, id, None);
            return Ok(());
        };
        let mut reading = locked(&reader.reading);
        let mut size = 0;
        loop {
            match self.step(link, id, run) {
                Ok(Some(row)) => {
                    size += weight(&row);
                    reading.rows.push_back(row);
                    if size > AHEAD {
                        return Err(failure(
                            "an open result of this connection has too many rows left: read or drop it before a change",
                        ));
                    }
                }
                Ok(None) => {
                    reading.stage = Stage::Over(None);
                    return Ok(());
                }
                // It is an error of the one who reads.
                Err(Stop::Failed(error)) => {
                    reading.stage = Stage::Over(Some(error));
                    return Ok(());
                }
                Err(Stop::Wait(time)) if time.is_zero() => {}
                Err(Stop::Wait(_)) => {
                    self.end(link, id, None);
                    reading.stage = Stage::Over(Some(failure(BUSY)));
                    return Ok(());
                }
            }
        }
    }

    fn roll_back(&mut self, link: &Link) -> Result<()> {
        if self.core(link)?.get_auto_commit() {
            return Ok(());
        }
        let open: Vec<u64> = self
            .slots
            .iter()
            .filter(|(_, s)| s.open)
            .map(|(id, _)| *id)
            .collect();
        for id in open {
            self.read_rest(link, id)?;
        }
        // The rest of a result can have ended the connection, and with it the transaction.
        if self.core(link)?.get_auto_commit() {
            return Ok(());
        }
        let done = self.run_here(link, "ROLLBACK", &[]);
        self.settle();
        self.clean_up(link);
        done.map(|_| ())
    }
}

/// Leaves in a file that `VACUUM INTO` has made nothing that SQLite would not write.
fn drop_own_tables_of(file: &str) {
    // Opening it would make it.
    if !std::path::Path::new(file).is_file() {
        return;
    }
    if let Attempt::Done(user) = engine::open(file, OldFiles::Refuse, true) {
        if let Ok(link) = Link::new(user, OldFiles::Refuse) {
            link.now(|state| state.drop_own_tables(&link, &[turso_core::MAIN_DB_ID], false));
        }
    }
}

/// The text of a refusal without a better one: both what SQLite says and what the engine and earlier versions say.
pub(crate) const BUSY: &str =
    "database is locked: another connection is writing (Database is busy)";

fn row(statement: &turso_core::Statement) -> Option<Row> {
    let row = statement.row()?;
    Some(row.get_values().map(convert::from_core).collect())
}

/// About what a row takes in memory.
fn weight(row: &Row) -> usize {
    let values = row.iter().map(|value| match value {
        Value::Text(text) => text.len(),
        Value::Blob(bytes) => bytes.len(),
        _ => 0,
    });
    size_of::<Row>() + size_of_val(row.as_slice()) + values.sum::<usize>()
}

/// A run that is to begin.
struct Start {
    slot: u64,
    bindings: Bindings,
    /// Parameters without a value are NULL, instead of what they were in the run before.
    fresh: bool,
    /// Since when it waits for a database, and for which one.
    waiting: Option<(Duration, Use)>,
    /// The file of `ATTACH`.
    file: Option<Use>,
    /// The file of `VACUUM INTO`.
    copy: Option<String>,
    /// Somebody who opens it, because that takes long.
    opening: Option<JoinHandle<Attempt>>,
}

impl Start {
    /// Waits for as long as the busy timeout of the connection allows.
    fn refused(&mut self, core: &Core, refusal: Refusal, engine: &Use) -> Stop {
        let text = match refusal {
            Refusal::Busy(text) => text,
            other => return Stop::Failed(failure(other.into_text())),
        };
        let now = timer::now();
        let since = match &self.waiting {
            Some((since, _)) => *since,
            None => now,
        };
        self.waiting = Some((since, engine.clone()));
        let waited = now.saturating_sub(since);
        if waited >= core.get_busy_timeout() {
            return Stop::Failed(failure(text));
        }
        Stop::Wait((waited / 10).clamp(MOMENT, Duration::from_millis(25)))
    }
}

impl Drop for Start {
    fn drop(&mut self) {
        if let Some(main) = self.waiting.as_ref().and_then(|(_, engine)| engine.main()) {
            main.give_up();
        }
    }
}

/// A compiled statement.
pub(crate) struct Prepared {
    link: Arc<Link>,
    /// 0 for a text without a statement.
    slot: u64,
    facts: Arc<Mutex<Arc<Facts>>>,
}

impl Prepared {
    fn new(link: &Arc<Link>, slot: u64, facts: Arc<Mutex<Arc<Facts>>>) -> Arc<Self> {
        Arc::new(Self {
            link: link.clone(),
            slot,
            facts,
        })
    }

    pub(crate) fn facts(&self) -> Arc<Facts> {
        locked(&self.facts).clone()
    }

    /// The result of one run, which begins with the first row that is asked for.
    pub(crate) fn run(self: &Arc<Self>, bindings: Bindings, fresh: bool) -> Arc<Cursor> {
        let stage = match self.slot {
            0 => Stage::Over(None),
            slot => Stage::New(Box::new(Start {
                slot,
                bindings,
                fresh,
                waiting: None,
                file: None,
                copy: None,
                opening: None,
            })),
        };
        Arc::new(Cursor {
            prepared: self.clone(),
            reading: Mutex::new(Reading {
                rows: VecDeque::new(),
                stage,
            }),
        })
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if self.slot != 0 {
            self.link.retire(Retired::Statement(self.slot));
        }
    }
}

/// The rows of one run.
pub(crate) struct Cursor {
    prepared: Arc<Prepared>,
    /// To be locked after the state of the connection.
    reading: Mutex<Reading>,
}

struct Reading {
    /// Read before they were asked for.
    rows: VecDeque<Row>,
    stage: Stage,
}

enum Stage {
    New(Box<Start>),
    /// This run of the statement is open.
    Running(u64),
    /// Nothing comes after the rows that are there, or only this error.
    Over(Option<Error>),
}

/// What `execute` has seen.
pub(crate) struct Executed {
    pub(crate) rows: bool,
    pub(crate) changes: i64,
}

impl Cursor {
    pub(crate) async fn next(self: &Arc<Self>) -> Result<Option<Row>> {
        if let Some(row) = locked(&self.reading).rows.pop_front() {
            return Ok(Some(row));
        }
        let link = &self.prepared.link;
        link.alone(|state| self.advance(state)).await
    }

    /// Runs the statement to its end. One that changes nothing is over with its first row, which nobody gets.
    pub(crate) async fn execute(self: &Arc<Self>) -> Result<Executed> {
        let link = &self.prepared.link;
        let mut rows = false;
        link.alone(|state| {
            while self.advance(state)?.is_some() {
                rows = true;
                if self.prepared.facts().readonly {
                    state.end(link, self.prepared.slot, None);
                    locked(&self.reading).stage = Stage::Over(None);
                    break;
                }
            }
            let counts = self.prepared.facts().counts;
            Ok(Executed {
                rows,
                changes: if counts { link.changes() } else { 0 },
            })
        })
        .await
    }

    fn advance(self: &Arc<Self>, state: &mut State) -> std::result::Result<Option<Row>, Stop> {
        let (link, slot) = (&self.prepared.link, self.prepared.slot);
        let mut reading = locked(&self.reading);
        if let Some(row) = reading.rows.pop_front() {
            return Ok(Some(row));
        }
        if let Stage::New(start) = &mut reading.stage {
            match state.begin(link, start, self) {
                Ok(run) => reading.stage = Stage::Running(run),
                Err(Stop::Failed(error)) => {
                    reading.stage = Stage::Over(None);
                    return Err(error.into());
                }
                Err(wait) => return Err(wait),
            }
        }
        match &mut reading.stage {
            Stage::Running(run) => {
                let step = state.step(link, slot, *run);
                if matches!(step, Ok(None) | Err(Stop::Failed(_))) {
                    reading.stage = Stage::Over(None);
                }
                step
            }
            Stage::Over(error) => match error.take() {
                Some(error) => Err(error.into()),
                None => Ok(None),
            },
            Stage::New(_) => Ok(None),
        }
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        let reading = self.reading.get_mut();
        let reading = reading.unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Stage::Running(run) = reading.stage {
            let prepared = &self.prepared;
            prepared.link.retire(Retired::Run(prepared.slot, run));
        }
    }
}

/// Panics for the tests: they hold for the thread that sets them.
#[cfg(test)]
pub(crate) mod fault {
    use std::cell::Cell;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Place {
        /// After a statement has been compiled.
        Compiling,
        /// After a step.
        Running,
        /// In the middle of a step that takes long.
        Within,
    }

    thread_local! {
        static PANIC: Cell<Option<(Place, u32)>> = const { Cell::new(None) };
        static LEFT_OVER: Cell<Option<u64>> = const { Cell::new(None) };
        static WORK: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
    }

    /// How many statements have been compiled since the last call, and how often all indexes were looked at for that.
    pub(crate) fn take_work() -> (u32, u32) {
        WORK.take()
    }

    pub(super) fn looked() {
        let (compiled, looked) = WORK.get();
        WORK.set((compiled, looked + 1));
    }

    /// A limit of its own for what may be left over in the `-wal`.
    pub(crate) fn set_left_over(bytes: Option<u64>) {
        LEFT_OVER.set(bytes);
    }

    pub(super) fn left_over() -> Option<u64> {
        LEFT_OVER.get()
    }

    /// The engine panics once at this place, after it has been there `times` times.
    pub(crate) fn set_panic(place: Place, times: u32) {
        PANIC.set(Some((place, times)));
    }

    pub(crate) fn reached(place: Place) {
        if place == Place::Compiling {
            let (compiled, looked) = WORK.get();
            WORK.set((compiled + 1, looked));
        }
        match PANIC.get() {
            Some((at, 0)) if at == place => {
                PANIC.set(None);
                panic!("made by the test");
            }
            Some((at, times)) if at == place => PANIC.set(Some((at, times - 1))),
            _ => {}
        }
    }
}
