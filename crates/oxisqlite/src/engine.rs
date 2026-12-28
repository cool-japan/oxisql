//! Who has which database open.
//!
//! A database is opened once in a process, however often the program opens it: the engine keeps the state of the `-wal` in
//! memory, and two of them would not know of each other. The last one to use it moves what is in the `-wal` into the file.
//!
//! A fault of the engine (a panic) ends as little as possible. What happens inside of a change can leave the shared state
//! wrong, so then nobody may use the database any more until everybody has let it go; a new start reads it from the disk, as
//! after a crash.

use crate::convert;
use crate::dialect::Sqlite;
use crate::file::hidden::Hidden;
use crate::file::pages::Image;
use crate::file::upgrade::{self, OldFiles};
use crate::io::{self, locked, Files, MainFile, Refusal, Shared};
use crate::link::Link;
use crate::{Error, Result};
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::Duration;
use turso_core::io::{get_file_id, FileId};
use turso_core::{Buffer, Completion, Database, DatabaseOpts, OpenFlags, OpenOptions, IO};

/// Runs a part of the engine. A panic becomes a text.
pub(crate) fn guarded<T>(run: impl FnOnce() -> T) -> std::result::Result<T, String> {
    catch_unwind(AssertUnwindSafe(run)).map_err(|panic| {
        let text = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied());
        text.unwrap_or("no text").to_owned()
    })
}

/// The text of an error after a panic.
pub(crate) fn fault(panic: &str, what: &str) -> String {
    format!("the database file is damaged, or the engine has a fault: {panic} ({what})")
}

/// What is let go after a fault, long before the last handle of the program is gone.
struct Inner {
    core: Arc<Database>,
    main: Option<Arc<MainFile>>,
}

/// An opened database.
pub(crate) struct Engine {
    inner: Mutex<Option<Inner>>,
    /// Tells whether anything of the engine is left.
    core: Weak<Database>,
    pub(crate) io: Arc<dyn IO>,
    pub(crate) shared: Arc<Shared>,
    /// `None` in memory.
    id: Option<FileId>,
    /// How many [`Use`]s there are. Changes only together with the registry, except for copies.
    users: AtomicUsize,
    connections: AtomicUsize,
    links: Mutex<Vec<Weak<Link>>>,
    broken: OnceLock<String>,
    /// Nothing has been written into this database yet.
    empty: AtomicBool,
    /// A connection is writing into the empty database.
    founding: AtomicBool,
    way: Way,
    dialect: Arc<Sqlite>,
}

/// How a database is opened.
#[derive(Clone, Copy, Default)]
pub(crate) struct Way {
    /// What is in the `-wal` stays there, whoever goes.
    pub(crate) keep_log: bool,
    /// The keys of tables take `NULL`: [`Sqlite::nulls_in_keys`].
    pub(crate) nulls_in_keys: bool,
}

enum Entry {
    /// Somebody opens or closes it.
    Moving,
    Open(Arc<Engine>),
}

static OPEN: LazyLock<Mutex<HashMap<FileId, Entry>>> = LazyLock::new(Mutex::default);

/// A user of an opened database. The last one closes it.
pub(crate) struct Use(Arc<Engine>);

impl Clone for Use {
    fn clone(&self) -> Self {
        self.0.users.fetch_add(1, Ordering::Relaxed);
        Self(self.0.clone())
    }
}

impl std::ops::Deref for Use {
    type Target = Arc<Engine>;

    fn deref(&self) -> &Arc<Engine> {
        &self.0
    }
}

impl Drop for Use {
    fn drop(&mut self) {
        let Some(id) = self.0.id else {
            return;
        };
        {
            let mut open = locked(&OPEN);
            if self.0.users.fetch_sub(1, Ordering::AcqRel) != 1 {
                return;
            }
            // After a fault somebody else may have the place already.
            match open.get(&id) {
                Some(Entry::Open(engine)) if Arc::ptr_eq(engine, &self.0) => {}
                _ => return,
            }
            open.insert(id, Entry::Moving);
        }
        let _place = Place(id);
        self.0.move_rest();
        let inner = locked(&self.0.inner).take();
        if let Some(Inner { core, main }) = inner {
            if let Some(main) = &main {
                main.remove_wal();
            }
            let _ = guarded(|| drop(core));
        }
    }
}

/// Frees the place in the registry, whatever happens.
struct Place(FileId);

impl Drop for Place {
    fn drop(&mut self) {
        let mut open = locked(&OPEN);
        if matches!(open.get(&self.0), Some(Entry::Moving)) {
            open.remove(&self.0);
        }
    }
}

/// What came of an attempt to open a database.
pub(crate) enum Attempt {
    Done(Use),
    /// Another part of this program opens or closes it just now.
    Later,
    /// An earlier version of OxiSQL has written the file, and all of it has to be read first. That can take long.
    Long,
    Refused(Refusal),
}

impl Attempt {
    fn never(text: String) -> Self {
        Attempt::Refused(Refusal::Never(text))
    }
}

fn options(dialect: &Arc<Sqlite>) -> OpenOptions {
    // Without `autovacuum` the engine would not write any database beside one that has it. Nobody writes that one: see `Hidden`.
    let options = DatabaseOpts::new()
        .with_views(true)
        .with_attach(true)
        .with_without_rowid(true)
        .with_autovacuum(true)
        .with_vacuum(true);
    OpenOptions::new(dialect.clone()).db_opts(options)
}

/// The name of the file without symbolic links, so that the `-wal` lies next to the file itself, where SQLite looks for it.
/// Earlier versions put it next to the link: if one with rows in it is left there, it stays the right one.
fn real_path(path: &str) -> String {
    let real = match std::fs::canonicalize(path) {
        Ok(real) => real,
        Err(_) => match std::path::absolute(path) {
            Ok(real) => real,
            Err(_) => return path.to_owned(),
        },
    };
    let Some(real) = real.to_str() else {
        return path.to_owned();
    };
    let has_rows =
        |path: &str| std::fs::metadata(format!("{path}-wal")).is_ok_and(|wal| wal.len() > 32 + 24);
    if !has_rows(real) && has_rows(path) {
        let given = std::path::absolute(path).ok();
        return match given.as_deref().and_then(std::path::Path::to_str) {
            Some(given) => given.to_owned(),
            None => path.to_owned(),
        };
    }
    real.to_owned()
}

/// Which file it is. A missing one is made, because only a file has an identity.
fn identity(path: &str) -> std::io::Result<FileId> {
    match get_file_id(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut options = std::fs::File::options();
            match options.write(true).create_new(true).open(path) {
                Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => Err(error),
                _ => get_file_id(path),
            }
        }
        id => id,
    }
}

/// Opens a file, or finds it opened already. `patient`: also if that takes long.
pub(crate) fn open(path: &str, old_files: OldFiles, patient: bool) -> Attempt {
    if path.is_empty() {
        return Attempt::never("cannot open \"\": the name of the file is empty".to_owned());
    }
    let path = real_path(path);
    let id = match identity(&path) {
        Ok(id) => id,
        Err(error) => return Attempt::never(format!("cannot open \"{path}\": {error}")),
    };
    {
        let mut open = locked(&OPEN);
        match open.get(&id) {
            Some(Entry::Moving) => return Attempt::Later,
            Some(Entry::Open(engine)) if engine.broken.get().is_none() => {
                engine.users.fetch_add(1, Ordering::Relaxed);
                return Attempt::Done(Use(engine.clone()));
            }
            Some(Entry::Open(engine)) => {
                let engine = engine.clone();
                drop(open);
                return clear_away(&engine, id, &path);
            }
            None => open.insert(id, Entry::Moving),
        };
    }
    let _place = Place(id);
    let files = Files::on_disk();
    let main = match upgrade::admit(&path, &files.shared, old_files, patient) {
        Ok(Some(main)) => main,
        Ok(None) => return Attempt::Long,
        Err(refusal) => return Attempt::Refused(refusal),
    };
    match Engine::start(files, &path, Some((id, main)), Way::default()) {
        Ok(engine) => {
            let engine = Arc::new(engine);
            locked(&OPEN).insert(id, Entry::Open(engine.clone()));
            Attempt::Done(Use(engine))
        }
        Err(refusal) => Attempt::Refused(refusal),
    }
}

/// Opens a file for work of our own on it, while nobody else in this program can.
pub(crate) fn open_aside(path: &str, way: Way) -> std::result::Result<Engine, Refusal> {
    let id = get_file_id(path)
        .map_err(|error| Refusal::Never(format!("cannot open \"{path}\": {error}")))?;
    let files = Files::on_disk();
    let main = MainFile::to_open(path, &files.shared)?;
    Engine::start(files, path, Some((id, main)), way)
}

/// Opens a file in a thread of its own, so that other tasks of the program can go on. Without threads it is done here.
pub(crate) fn open_apart(
    path: &str,
    old_files: OldFiles,
) -> std::result::Result<JoinHandle<Attempt>, Attempt> {
    if cfg!(target_family = "wasm") {
        return Err(open(path, old_files, true));
    }
    let name = path.to_owned();
    let thread = std::thread::Builder::new().name("oxisql-open".to_owned());
    // If nobody waits for it any more when it is done, the database is closed again.
    thread
        .spawn(move || open(&name, old_files, true))
        .map_err(|_| open(path, old_files, true))
}

/// What a thread of [`open_apart`] has got.
pub(crate) fn opened_apart(thread: JoinHandle<Attempt>) -> Attempt {
    let panicked = |_| Attempt::never(fault("a thread has panicked", "it was not opened"));
    thread.join().unwrap_or_else(panicked)
}

/// Does something with a file that nobody else in this program uses meanwhile. It gets the name without links.
pub(crate) fn alone<T>(
    path: &str,
    run: impl FnOnce(&str) -> std::result::Result<T, String>,
) -> std::result::Result<T, String> {
    let path = real_path(path);
    let id = get_file_id(&path).map_err(|error| format!("cannot open \"{path}\": {error}"))?;
    let _place = loop {
        {
            let mut open = locked(&OPEN);
            match open.get(&id) {
                None => {
                    open.insert(id, Entry::Moving);
                    break Place(id);
                }
                Some(Entry::Open(_)) => {
                    return Err(format!(
                        "\"{path}\" is open in this program; close it first"
                    ))
                }
                Some(Entry::Moving) => {}
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    run(&path)
}

/// Makes place for a new start after a fault.
fn clear_away(engine: &Arc<Engine>, id: FileId, path: &str) -> Attempt {
    if !engine.is_gone() {
        let reason = engine.check().err().unwrap_or_default();
        return Attempt::never(format!(
            "\"{path}\" cannot be opened again while a statement still runs in it after this: {reason}"
        ));
    }
    let mut open = locked(&OPEN);
    if matches!(open.get(&id), Some(Entry::Open(now)) if Arc::ptr_eq(now, engine)) {
        open.remove(&id);
    }
    Attempt::Later
}

/// Opens a file, and waits while another part of this program closes it, or, for as long as `patience` says, while another
/// program has it for itself.
pub(crate) async fn open_when_free(
    path: &str,
    old_files: OldFiles,
    patience: Duration,
) -> std::result::Result<Use, Refusal> {
    let begin = crate::timer::now();
    let mut long = false;
    loop {
        let waited = crate::timer::now().saturating_sub(begin);
        let attempt = match std::mem::take(&mut long) {
            false => open(path, old_files, false),
            true => match open_apart(path, old_files) {
                Ok(thread) => {
                    while !thread.is_finished() {
                        crate::timer::sleep(Duration::from_millis(1)).await;
                    }
                    opened_apart(thread)
                }
                Err(attempt) => attempt,
            },
        };
        match attempt {
            Attempt::Done(engine) => return Ok(engine),
            Attempt::Long => long = true,
            Attempt::Refused(Refusal::Busy(_)) if waited < patience => {
                crate::timer::sleep(Duration::from_millis(10)).await;
            }
            Attempt::Refused(refusal) => return Err(refusal),
            Attempt::Later => crate::timer::sleep(Duration::from_millis(1)).await,
        }
    }
}

const MEMORY: &str = ":memory:";

/// A database in memory, empty or with the contents of a file. One of an earlier version of OxiSQL is converted.
pub(crate) fn open_in_memory(image: Option<&[u8]>) -> Result<Use> {
    let engine = match image {
        Some(image) => upgrade::admit_image(image)
            .and_then(|new| start_in_memory(new.as_deref().or(Some(image)), Way::default())),
        None => start_in_memory(None, Way::default()),
    };
    engine
        .map(|engine| Use(Arc::new(engine)))
        .map_err(Error::SqlExecutionFailure)
}

pub(crate) fn start_in_memory(
    image: Option<&[u8]>,
    way: Way,
) -> std::result::Result<Engine, String> {
    let files = Files::in_memory();
    let Some(image) = image else {
        return Engine::start(files, MEMORY, None, way).map_err(Refusal::into_text);
    };
    let hidden = match Image::of(&image) {
        Ok(Some(image)) => Hidden::of(&image),
        _ => Hidden::default(), // the engine says what is wrong
    };
    if let Some(text) = hidden.unusable("this image") {
        return Err(text);
    }
    // It reads the schema only while it opens the database, and is shown it without what is hidden.
    let right = || {
        let mut image = right(image)?;
        hidden.show_format(&mut image);
        Ok::<_, String>(image)
    };
    let mut shown = right()?;
    hidden.show(false, 0, &mut shown);
    load(&files, shown)?;
    let mut engine = Engine::start(files.clone(), MEMORY, None, way).map_err(Refusal::into_text)?;
    engine.empty = AtomicBool::new(false);
    if hidden.has_words() {
        load(&files, right()?)?;
    }
    engine.dialect.hide(Arc::new(hidden));
    Ok(engine)
}

/// The image as the engine needs it.
fn right(image: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let bad = |why: String| format!("not an image of a SQLite database: {why}");
    if image.len() < 512 || !image.starts_with(b"SQLite format 3\0") {
        return Err(bad(format!(
            "{} bytes that do not begin with the head of a database",
            image.len()
        )));
    }
    let size = match u16::from_be_bytes([image[16], image[17]]) {
        1 => 65_536,
        size => usize::from(size),
    };
    if !size.is_power_of_two() || size < 512 {
        return Err(bad(format!("a page size of {size}")));
    }
    if let version @ 3.. = image[18].max(image[19]) {
        return Err(bad(format!("the format version {version}")));
    }
    let mut image = image.to_vec();
    if let Some(pages) = io::right_pages(&image, image.len() as u64) {
        image[28..32].copy_from_slice(&pages.to_be_bytes());
    }
    Ok(image)
}

/// Puts the bytes where the engine looks for its file.
fn load(files: &Arc<Files>, image: Vec<u8>) -> std::result::Result<(), String> {
    let done = files
        .open_file(MEMORY, OpenFlags::Create, true)
        .and_then(|file| {
            file.pwrite(
                0,
                Arc::new(Buffer::new(image)),
                Completion::new_write(|_| {}),
            )
        });
    done.map(|_| ()).map_err(|error| error.to_string())
}

impl Engine {
    /// Opens a database; without a file it is in memory.
    fn start(
        files: Arc<Files>,
        path: &str,
        file: Option<(FileId, Arc<MainFile>)>,
        way: Way,
    ) -> std::result::Result<Self, Refusal> {
        let io: Arc<dyn IO> = files.clone();
        let dialect = Arc::new(Sqlite::new(way.nulls_in_keys));
        let (id, main) = file.unzip();
        let open = || guarded(|| Database::open(io.clone(), path, options(&dialect)));
        files.set_ready(main.as_ref());
        let opened = match &main {
            Some(main) => {
                if !way.nulls_in_keys {
                    dialect.hide(main.look().clone());
                }
                main.opened(open)
            }
            None => open(),
        };
        // If the engine had the file open already, it has not asked for it.
        files.set_ready(None);
        let core = match opened {
            Ok(Ok(core)) => core,
            Ok(Err(error)) => {
                return Err(files.take_refusal().unwrap_or_else(|| {
                    Refusal::Never(plain(convert::error(error, files.shared.take_failure())))
                }))
            }
            Err(panic) => return Err(Refusal::Never(fault(&panic, "it was not opened"))),
        };
        // `ATTACH` with a name that only the engine could read has opened the file with the files of its own database.
        let io = core.io.clone();
        let shared = match &main {
            Some(main) => main.shared().clone(),
            None => files.shared.clone(),
        };
        let empty = main.as_ref().is_none_or(|main| main.is_empty());
        Ok(Self {
            core: Arc::downgrade(&core),
            inner: Mutex::new(Some(Inner { core, main })),
            io,
            shared,
            id,
            users: AtomicUsize::new(1),
            connections: AtomicUsize::new(0),
            links: Mutex::default(),
            broken: OnceLock::new(),
            empty: AtomicBool::new(empty),
            founding: AtomicBool::new(false),
            way,
            dialect,
        })
    }

    /// What is in the `-wal` stays there, whoever goes.
    pub(crate) fn keeps_log(&self) -> bool {
        self.way.keep_log
    }

    /// All bytes of a database in memory. Its log has been moved into them.
    pub(crate) fn image(&self) -> std::result::Result<Vec<u8>, String> {
        let read = || {
            let file = self.io.open_file(MEMORY, OpenFlags::None, true)?;
            let buffer = Arc::new(Buffer::new_temporary(file.size()? as usize));
            let read = file.pread(0, Completion::new_read(buffer.clone(), |_| None))?;
            self.io.wait_for_completion(read)?;
            Ok::<_, turso_core::LimboError>(buffer.as_slice().to_vec())
        };
        read().map_err(|error| error.to_string())
    }

    pub(crate) fn in_memory(&self) -> bool {
        self.id.is_none()
    }

    pub(crate) fn main(&self) -> Option<Arc<MainFile>> {
        locked(&self.inner).as_ref()?.main.clone()
    }

    /// What the engine has not got to see when it opened this database.
    pub(crate) fn hidden(&self) -> Arc<Hidden> {
        self.dialect.hidden()
    }

    /// The right words for an error of the engine that comes from what it does not see, or cannot write.
    pub(crate) fn explain(&self, error: &str) -> Option<String> {
        let hidden = self.hidden();
        let of_a_write = [
            "WITHOUT ROWID tables",
            "ANALYZE on tables without rowid",
            // It does not see the key of such a table there.
            "ON CONFLICT clause does not match",
        ];
        let is_write = of_a_write.iter().any(|text| error.contains(text));
        if is_write && !error.contains("INDEXED BY") && hidden.has_without_rowid() {
            return self.refusal();
        }
        hidden.explain(error)
    }

    /// Why nobody writes this database. `None`: everybody may who has the rights.
    fn refusal(&self) -> Option<String> {
        let main = self.main();
        self.hidden()
            .refusal(main.as_ref().map_or(MEMORY, |main| main.path()))
    }

    /// Takes the database for writing, before the engine begins to change something.
    pub(crate) fn begin_writing(&self) -> std::result::Result<(), Refusal> {
        match self.main() {
            Some(main) => main.begin_writing(),
            None => self
                .refusal()
                .map_or(Ok(()), |text| Err(Refusal::Never(text))),
        }
    }

    /// Nobody writes this database, however long they wait.
    pub(crate) fn is_only_read(&self) -> bool {
        self.main()
            .map_or_else(|| !self.hidden().is_nothing(), |main| main.is_only_read())
    }

    /// The error of everybody after a fault inside of a change.
    pub(crate) fn check(&self) -> std::result::Result<(), String> {
        match self.broken.get() {
            Some(reason) => Err(reason.clone()),
            None => Ok(()),
        }
    }

    /// A new connection of the engine.
    pub(crate) fn connect(&self) -> Result<Arc<turso_core::Connection>> {
        self.check().map_err(Error::SqlExecutionFailure)?;
        let core = match locked(&self.inner).as_ref() {
            Some(inner) => inner.core.clone(),
            None => return Err(Error::SqlExecutionFailure("the database is closed".into())),
        };
        let connection = guarded(|| {
            core.connect(turso_core::ConnectOpts::new(
                turso_core::SessionRole::Superuser,
            ))
        })
        .map_err(|panic| Error::SqlExecutionFailure(fault(&panic, "it was not opened")))?
        .map_err(|error| convert::error(error, self.shared.take_failure()))?;
        // The answer to `PRAGMA fullfsync`, and what [`io::Syncs`] goes by. Only Apple systems know it.
        connection.set_sync_type(turso_core::io::FileSyncType::FullFsync);
        // It reads the schema again with a new module, and would see what is hidden from it.
        #[cfg(feature = "load-extension")]
        connection.set_load_extension_enabled(!self.hidden().has_without_rowid());
        self.connections.fetch_add(1, Ordering::AcqRel);
        Ok(connection)
    }

    pub(crate) fn register(&self, link: &Arc<Link>) {
        let mut links = locked(&self.links);
        links.retain(|link| link.strong_count() > 0);
        links.push(Arc::downgrade(link));
    }

    /// Ends a connection of the engine: takes back what is open, and as the last one moves the `-wal` into the file.
    pub(crate) fn disconnect(&self, connection: Arc<turso_core::Connection>) {
        let last = self.connections.fetch_sub(1, Ordering::AcqRel) == 1;
        // Another program may be reading. Then the rows stay in the `-wal`, where everybody finds them.
        let may_move = last
            && !self.way.keep_log
            && self.broken.get().is_none()
            && self.main().is_some_and(|main| {
                !main.wal_is_empty() && {
                    let taken = main.begin_writing().is_ok();
                    main.give_up();
                    taken
                }
            });
        let _ = guarded(|| {
            let _syncs = io::Syncs::as_set_in(&connection);
            if !may_move {
                connection.wal_auto_actions_disable();
            }
            connection.close()
        });
        let _ = guarded(|| drop(connection));
    }

    /// Moves what is still in the `-wal` into the file. An attached database has had no connection of its own to do it.
    fn move_rest(&self) {
        let rows = |main: Arc<MainFile>| !main.wal_is_empty();
        if self.broken.get().is_none() && self.main().is_some_and(rows) {
            if let Ok(connection) = self.connect() {
                self.disconnect(connection);
            }
        }
    }

    /// The first change of an empty database is for one connection alone: the engine makes the first page with it.
    /// `false`: another connection is at it.
    pub(crate) fn may_found(&self) -> bool {
        !self.founding.swap(true, Ordering::AcqRel)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.empty.load(Ordering::Acquire)
    }

    pub(crate) fn founded(&self) {
        let still_empty = self.main().is_some_and(|main| main.is_empty());
        self.empty.store(still_empty, Ordering::Release);
        self.founding.store(false, Ordering::Release);
    }

    /// Nobody may use this database any more. The connections that rest let go at once, the others after their step.
    pub(crate) fn break_down(&self, reason: String) {
        // The order matters: what the engine does while it is taken down must not reach the disk.
        self.shared.stop(&reason);
        let _ = self.broken.set(reason);
        self.is_gone();
    }

    /// After a fault: takes down what rests. `true` when nothing of the engine is left.
    fn is_gone(&self) -> bool {
        let links: Vec<Arc<Link>> = locked(&self.links)
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        // Every one is asked, also behind one that is at work.
        let at_work = links.iter().filter(|link| !link.let_go()).count();
        let resting = at_work == 0;
        if resting {
            let inner = locked(&self.inner).take();
            let _ = guarded(|| drop(inner));
        }
        resting && self.core.strong_count() == 0
    }
}

/// The text of an error without the words that its kind puts around it.
fn plain(error: Error) -> String {
    match error {
        Error::SqlExecutionFailure(text) => text,
        other => other.to_string(),
    }
}
