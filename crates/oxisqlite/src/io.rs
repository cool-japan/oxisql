//! The files below the engine.
//!
//! The engine asks for four kinds of files: the database itself, its `-wal`, temporary files, and all of them in memory.
//! What it gets here does more than read and write:
//!
//! * The database is locked so that a SQLite program never sees half of a change and never changes the file under our feet
//!   (see [`MainFile`]).
//! * A file that is only read stays as it is, byte by byte, and gets no `-wal` next to it.
//! * A file in rollback mode stays in rollback mode. The engine knows only WAL mode and is shown WAL mode.
//! * The change counter goes up with the first write, so that a SQLite connection that is already open reads again.
//! * What the operating system refused is remembered in its own words, and all writing can be stopped for good.

use crate::file::hidden::Hidden;
use crate::file::pages::Image;
use crate::lock::{self, Held};
use std::cell::Cell;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, Weak};
use turso_core::io::{get_file_id, FileId, FileSyncType};
use turso_core::{
    io_error, Buffer, Clock, Completion, File, LimboError, MemoryIO, MonotonicInstant, OpenFlags,
    WallClockInstant, IO,
};

/// The lock of a mutex, also when a thread has panicked with it: every value behind one is right after each statement.
pub(crate) fn locked<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

thread_local! {
    static PLAIN: Cell<bool> = const { Cell::new(false) };
}

/// As long as this lives, the files are synced on this thread as `PRAGMA fullfsync` of a connection says.
///
/// On an Apple system `fsync` leaves what was written in the cache of the disk, where a power cut can take it. OxiSQL has always made
/// the disk empty that cache, and goes on doing so for everything that nobody has switched it off for: the engine has a setting for
/// each file, and would do without for an attached one, or for the new file of a `VACUUM INTO`.
pub(crate) struct Syncs(bool);

impl Syncs {
    pub(crate) fn as_set_in(connection: &turso_core::Connection) -> Self {
        let plain =
            cfg!(target_vendor = "apple") && connection.get_sync_type() == FileSyncType::Fsync;
        Self(PLAIN.replace(plain))
    }
}

impl Drop for Syncs {
    fn drop(&mut self) {
        PLAIN.set(self.0);
    }
}

/// Why a database cannot be used now. The text is ready for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Another program has the file; that may be over in a moment.
    Busy(String),
    /// Another program waits for the same file, and we stand in each other's way: waiting would only cost time.
    Crossed(String),
    /// Waiting does not help.
    Never(String),
}

impl Refusal {
    pub(crate) fn into_text(self) -> String {
        match self {
            Refusal::Busy(text) | Refusal::Crossed(text) | Refusal::Never(text) => text,
        }
    }
}

/// What all files of one opened database have in common.
#[derive(Default)]
pub(crate) struct Shared {
    failure: Mutex<Option<String>>,
    stopped: OnceLock<String>,
    sync_failed: AtomicBool,
    pub(crate) spill: Spill,
}

impl Shared {
    /// Takes out what the operating system said last.
    pub(crate) fn take_failure(&self) -> Option<String> {
        locked(&self.failure).take()
    }

    /// From here on nothing is written, cut off or removed any more. The first reason stays.
    pub(crate) fn stop(&self, reason: &str) {
        let _ = self.stopped.set(reason.to_owned());
    }

    /// A `fsync` has failed. What the disk holds is unknown after that, and a second one would not tell.
    pub(crate) fn sync_failed(&self) -> bool {
        self.sync_failed.load(Ordering::Acquire)
    }

    fn note(&self, text: String) {
        *locked(&self.failure) = Some(text);
    }

    fn may_write(&self) -> turso_core::Result<()> {
        match self.stopped.get() {
            Some(reason) => {
                self.note(reason.clone());
                Err(LimboError::InternalError(reason.clone()))
            }
            None => Ok(()),
        }
    }

    fn may_write_log(&self) -> turso_core::Result<()> {
        self.may_write()?;
        let Some(refusal) = locked(&self.spill.refusal).clone() else {
            return Ok(());
        };
        self.note(refusal);
        Err(io_error(io::ErrorKind::OutOfMemory.into(), "write"))
    }
}

/// Counts the pages that one transaction has written to the `-wal` more than once: the sign that the page cache is too
/// small for the statement (see `cache.rs`).
#[derive(Default)]
pub(crate) struct Spill {
    /// One bit for each page.
    seen: Mutex<Vec<u64>>,
    /// All pages since the count began, and those of them that the transaction had written before.
    written: AtomicU64,
    repeats: AtomicU64,
    /// The bytes behind the last frame that commits.
    open: AtomicU64,
    refusal: Mutex<Option<String>>,
}

impl Spill {
    pub(crate) fn repeats(&self) -> u64 {
        self.repeats.load(Ordering::Relaxed)
    }

    pub(crate) fn written(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }

    pub(crate) fn restart_count(&self) {
        self.written.store(0, Ordering::Relaxed);
        self.repeats.store(0, Ordering::Relaxed);
    }

    pub(crate) fn forget(&self) {
        *locked(&self.seen) = Vec::new();
        self.restart_count();
        *locked(&self.refusal) = None;
    }

    /// Nothing more goes to the `-wal` until [`Spill::forget`]: the next page fails as it does on a full disk.
    pub(crate) fn refuse(&self, text: String) {
        *locked(&self.refusal) = Some(text);
    }

    /// What transactions that were taken back have left in the `-wal`, together with what an open one has there.
    pub(crate) fn open(&self) -> u64 {
        self.open.load(Ordering::Relaxed)
    }

    /// The `-wal` is empty.
    pub(crate) fn emptied(&self) {
        self.open.store(0, Ordering::Relaxed);
    }

    /// Each buffer is a frame: the page number, the size of the database in a frame that commits (otherwise 0), sixteen
    /// more bytes, the page. The head of the log is shorter than any frame.
    fn frames<'a>(&self, buffers: impl Iterator<Item = &'a [u8]>) {
        let mut seen = locked(&self.seen);
        for frame in buffers {
            let (Some(page), Some(size)) = (number(frame, 0), number(frame, 4)) else {
                continue;
            };
            if frame.len() < 24 + 512 {
                continue;
            }
            let (word, bit) = (page as usize / 64, 1u64 << (page % 64));
            if seen.len() <= word {
                seen.resize(word + 1, 0);
            }
            self.written.fetch_add(1, Ordering::Relaxed);
            self.open.fetch_add(frame.len() as u64, Ordering::Relaxed);
            if seen[word] & bit != 0 {
                self.repeats.fetch_add(1, Ordering::Relaxed);
            }
            seen[word] |= bit;
            if size != 0 {
                seen.clear();
                self.restart_count();
                self.emptied();
            }
        }
    }
}

/// The big-endian number at `at`.
fn number(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// One file of the operating system.
struct Disk {
    path: String,
    /// Empty for a `-wal` that nobody has written yet.
    file: RwLock<Option<Arc<std::fs::File>>>,
    /// The file is new, and its name is not yet safe in the directory.
    unnamed: AtomicBool,
    shared: Arc<Shared>,
}

impl Disk {
    fn new(path: &str, shared: &Arc<Shared>) -> Self {
        Self {
            path: path.to_owned(),
            file: RwLock::new(None),
            unnamed: AtomicBool::new(false),
            shared: shared.clone(),
        }
    }

    /// Opens the file; a missing one comes into being only with `create`. Says whether it can be written.
    fn open(&self, create: bool, write: bool) -> io::Result<bool> {
        let there = Path::new(&self.path).exists();
        let mut options = std::fs::File::options();
        let (file, writable) = match options
            .read(true)
            .write(write)
            .create(create && write)
            .open(&self.path)
        {
            Ok(file) => (file, write),
            Err(error) if write && there && forbidden(&error) => {
                (std::fs::File::open(&self.path)?, false)
            }
            Err(error) => return Err(error),
        };
        self.unnamed.store(!there, Ordering::Relaxed);
        *self.file.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(file));
        Ok(writable)
    }

    fn file(&self) -> Option<Arc<std::fs::File>> {
        self.file
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn present(&self) -> io::Result<Arc<std::fs::File>> {
        self.file()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn failed(&self, what: &'static str, error: io::Error) -> LimboError {
        self.shared
            .note(format!("cannot {what} \"{}\": {error}", self.path));
        io_error(error, what)
    }

    /// Reads until the buffer is full or the file ends.
    fn read(&self, mut pos: u64, buffer: &mut [u8]) -> io::Result<usize> {
        let Some(file) = self.file() else {
            return Ok(0);
        };
        let mut done = 0;
        while done < buffer.len() {
            match platform::read_at(&file, &mut buffer[done..], pos) {
                Ok(0) => break,
                Ok(n) => {
                    done += n;
                    pos += n as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(done)
    }

    fn write(&self, pos: u64, bytes: &[u8]) -> io::Result<()> {
        let file = self.present()?;
        let allowed = fault::space(bytes.len());
        platform::write_all_at(&file, &bytes[..allowed], pos)?;
        if allowed < bytes.len() {
            return Err(fault::full());
        }
        Ok(())
    }

    /// Writes buffers that follow each other with as few calls as possible.
    fn write_all(&self, mut pos: u64, buffers: &[Arc<Buffer>]) -> io::Result<()> {
        const TOGETHER: usize = 1 << 20;
        if let [one] = buffers {
            return self.write(pos, one.as_slice());
        }
        let mut together = Vec::new();
        for buffer in buffers {
            if together.len() + buffer.len() > TOGETHER && !together.is_empty() {
                self.write(pos, &together)?;
                pos += together.len() as u64;
                together.clear();
            }
            together.extend_from_slice(buffer.as_slice());
        }
        self.write(pos, &together)
    }

    fn len(&self) -> io::Result<u64> {
        self.file().map_or(Ok(0), |file| Ok(file.metadata()?.len()))
    }

    fn sync(&self) -> io::Result<()> {
        let Some(file) = self.file() else {
            return Ok(());
        };
        let done = fault::sync().and_then(|()| platform::sync(&file));
        if done.is_err() {
            self.shared.sync_failed.store(true, Ordering::Release);
        }
        done?;
        if self.unnamed.swap(false, Ordering::Relaxed) {
            platform::sync_directory(Path::new(&self.path));
        }
        Ok(())
    }
}

/// The file is there, but this user may not write it.
fn forbidden(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
    )
}

/// How other programs see the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Rollback,
    Wal,
}

/// The first hundred bytes of the database: what is on the disk, and what the engine is to see.
#[derive(Default)]
struct Head {
    /// Bytes 18 and 19 are 1 on the disk and stay so. The engine sees 2.
    rollback: bool,
    /// The number of pages that the engine is to see (bytes 28 to 31) while that on the disk is out of date.
    pages: Option<u32>,
    /// The change counter (bytes 24 to 27) as it has to be on the disk. `None` until we write for the first time.
    counter: Option<u32>,
}

/// A size of the page cache that is only there for earlier versions of OxiSQL, and for the engine: both write it into every
/// file that they make. SQLite never writes a negative number there. Without the mark nobody takes a file for one of theirs.
pub(crate) const MARK: i32 = -2000;

/// Where it stands in the head.
const MARK_AT: usize = 48;

fn is_marked(head: &[u8]) -> bool {
    number(head, MARK_AT) == Some(MARK as u32)
}

impl Head {
    fn show(&self, pos: u64, bytes: &mut [u8]) {
        if pos == 0 && is_marked(bytes) {
            overlay(pos, bytes, MARK_AT as u64, &[0; 4]);
        }
        if self.rollback {
            overlay(pos, bytes, 18, &[2, 2]);
        }
        if let Some(pages) = self.pages {
            overlay(pos, bytes, 28, &pages.to_be_bytes());
        }
    }

    fn store(&self, pos: u64, bytes: &mut [u8]) {
        if pos == 0 && is_marked(bytes) {
            overlay(pos, bytes, MARK_AT as u64, &[0; 4]);
        }
        if self.rollback {
            overlay(pos, bytes, 18, &[1, 1]);
        }
        if let Some(counter) = self.counter {
            // The same number twice says: the number of pages in the head is right.
            overlay(pos, bytes, 24, &counter.to_be_bytes());
            overlay(pos, bytes, 92, &counter.to_be_bytes());
        }
    }
}

/// Puts `new`, which belongs at `at` in the file, into `bytes`, which are those from `pos` on.
fn overlay(pos: u64, bytes: &mut [u8], at: u64, new: &[u8]) {
    for (i, byte) in new.iter().enumerate() {
        let place = (at + i as u64).checked_sub(pos).map(|p| p as usize);
        if let Some(old) = place.and_then(|p| bytes.get_mut(p)) {
            *old = *byte;
        }
    }
}

/// The number of pages by SQLite's rule, if that in the head is out of date: it counts only when a program that keeps it
/// was the last to write, which the two equal numbers say; otherwise the size of the file does.
pub(crate) fn right_pages(head: &[u8], length: u64) -> Option<u32> {
    let size = match u16::from_be_bytes([*head.get(16)?, *head.get(17)?]) {
        1 => 65_536,
        size if size >= 512 && size.is_power_of_two() => u64::from(size),
        _ => return None,
    };
    let (pages, counter, valid) = (number(head, 28)?, number(head, 24)?, number(head, 92)?);
    let real = u32::try_from(length.div_ceil(size)).ok()?;
    ((pages == 0 || counter != valid) && real != pages && real != 0).then_some(real)
}

/// A database on the disk.
///
/// Locks, for as long as it is open. SQLite takes its own only for the time of a transaction; the engine keeps pages in
/// memory and does not ask whether the file has changed, so nobody may change it meanwhile.
///
/// * Reading: a shared lock on everything in front of SQLite's lock bytes keeps other programs with OxiSQL from writing.
///   On the lock bytes a file in rollback mode gets a shared lock: SQLite can read, and cannot write. A SQLite program that
///   has a file in WAL mode open could write next to a shared lock, so such a file gets an exclusive lock on one byte of our
///   own: SQLite and OxiSQL cannot have it open at the same time, any number of readers with OxiSQL can.
/// * Writing: an exclusive lock on the whole file, from the first change until the file is closed.
pub(crate) struct MainFile {
    disk: Disk,
    wal: Disk,
    id: FileId,
    writable: bool,
    held: Mutex<Held>,
    writing: AtomicBool,
    head: Mutex<Head>,
    /// The head of the `-wal`, as long as nothing comes after it: the engine writes it also for a transaction that changes
    /// nothing in this database.
    log_head: Mutex<Option<Vec<u8>>>,
    /// What the engine must not see in it, as soon as somebody has looked.
    hidden: OnceLock<Arc<Hidden>>,
    /// The engine reads the schema: it does that only while it opens the file.
    opening: AtomicBool,
}

/// All databases that are open in this process, by the identity of the file: `ATTACH` can meet one of them.
static MAINS: LazyLock<Mutex<HashMap<FileId, Weak<MainFile>>>> = LazyLock::new(Mutex::default);

/// The open database with this path.
pub(crate) fn main_file(path: &str) -> Option<Arc<MainFile>> {
    let id = get_file_id(path).ok()?;
    locked(&MAINS).get(&id)?.upgrade()
}

impl MainFile {
    fn open(path: &str, flags: OpenFlags, shared: &Arc<Shared>) -> Result<Arc<Self>, Refusal> {
        let never = |error: io::Error| Refusal::Never(format!("cannot open \"{path}\": {error}"));
        let disk = Disk::new(path, shared);
        let (create, write) = (
            flags.contains(OpenFlags::Create),
            !flags.contains(OpenFlags::ReadOnly),
        );
        let writable = disk.open(create, write).map_err(never)?;
        let file = disk.present().map_err(never)?;
        let held = lock::for_reading(&file, writable, || {
            let mut mode = [0; 2];
            Ok(disk.read(18, &mut mode)? == 2 && mode == [2, 2])
        });
        let held = match held {
            Ok(Some(held)) => held,
            Ok(None) => return Err(Refusal::Busy(in_use(path))),
            Err(error) => return Err(Refusal::Never(format!("cannot lock \"{path}\": {error}"))),
        };
        let main = Self {
            wal: Disk::new(&format!("{path}-wal"), shared),
            id: get_file_id(path).map_err(never)?,
            writable,
            writing: AtomicBool::new(false),
            held: Mutex::new(held),
            head: Mutex::new(Head::default()),
            log_head: Mutex::new(None),
            hidden: OnceLock::new(),
            opening: AtomicBool::new(false),
            disk,
        };
        main.inspect().map_err(Refusal::Never)?;
        let main = Arc::new(main);
        locked(&MAINS).insert(main.id, Arc::downgrade(&main));
        Ok(main)
    }

    /// Opens the file for the engine. If that has it open by `ATTACH`, it is that one.
    pub(crate) fn to_open(path: &str, shared: &Arc<Shared>) -> Result<Arc<Self>, Refusal> {
        match main_file(path) {
            Some(main) => Ok(main),
            None => Self::open(path, OpenFlags::empty(), shared),
        }
    }

    /// The same for somebody who reads it without the engine.
    pub(crate) fn to_read(path: &str) -> Result<Arc<Self>, Refusal> {
        Self::to_open(path, &Arc::default())
    }

    /// Opens the file for somebody who puts another database in its place, and takes it for that. A missing `-wal` stays
    /// missing.
    pub(crate) fn to_replace(path: &str) -> Result<Arc<Self>, Refusal> {
        let main = Self::to_read(path)?;
        let taken = main.take_whole();
        if taken.is_err() {
            main.give_up();
        }
        taken.map(|()| main)
    }

    /// Takes an empty file for somebody who is going to put a database in its place.
    pub(crate) fn to_fill(path: &str) -> Result<Arc<Self>, Refusal> {
        let main = Self::to_replace(path)?;
        // Somebody else may have done the same until the lock was ours.
        if main.disk.len().is_ok_and(|length| length == 0)
            && get_file_id(path).is_ok_and(|id| id == main.id)
        {
            return Ok(main);
        }
        Err(Refusal::Never("it is there already".to_owned()))
    }

    /// Puts a finished log in the place of the one that belongs to this file. This is the moment in which the new state holds.
    pub(crate) fn replace_log(&self, new: &str) -> io::Result<()> {
        *self
            .wal
            .file
            .write()
            .unwrap_or_else(PoisonError::into_inner) = None;
        std::fs::rename(new, &self.wal.path)?;
        platform::sync_directory(Path::new(&self.wal.path));
        Ok(())
    }

    /// Everything that was written is on the disk after this, and not only in its cache.
    pub(crate) fn settle(&self) -> io::Result<()> {
        self.wal.sync()?;
        self.disk.sync()
    }

    /// Looks at the head, at a rollback journal and at the `-wal`, with the lock.
    fn inspect(&self) -> Result<(), String> {
        let path = &self.disk.path;
        let failed = |error: io::Error| format!("cannot read \"{path}\": {error}");
        match self.wal.open(false, self.writable) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("cannot open \"{}\": {error}", self.wal.path)),
        }
        let mut bytes = [0; 100];
        let length = self.disk.len().map_err(failed)?;
        if self.disk.read(0, &mut bytes).map_err(failed)? < bytes.len()
            || !bytes.starts_with(b"SQLite format 3\0")
        {
            return Ok(()); // new, or not a database: the engine says which
        }
        if let version @ 3.. = bytes[18].max(bytes[19]) {
            return Err(format!(
                "\"{path}\" has the format version {version}, which neither SQLite nor OxiSQL knows"
            ));
        }
        let mut journal = [0];
        let journal_path = format!("{path}-journal");
        if let Ok(file) = std::fs::File::open(&journal_path) {
            if matches!(platform::read_at(&file, &mut journal, 0), Ok(1)) && journal[0] != 0 {
                return Err(format!(
                    "\"{journal_path}\" holds the pages that a SQLite program had changed when it was interrupted; \
                     open \"{path}\" once with SQLite, which takes the change back"
                ));
            }
        }
        let mut head = locked(&self.head);
        head.rollback = bytes[18..20] == [1, 1];
        // With frames in the log, the log knows the number of pages.
        if self.wal.len().map_err(failed)? < 32 + 24 + 512 {
            head.pages = right_pages(&bytes, length);
        }
        Ok(())
    }

    /// Looks for what the engine must not see. From here on nobody writes the file if there is something.
    pub(crate) fn look(&self) -> &Arc<Hidden> {
        self.hidden.get_or_init(|| {
            Arc::new(match Image::of(self) {
                Ok(Some(image)) => Hidden::of(&image),
                Ok(None) => Hidden::default(),
                Err(error) => Hidden::unread(error),
            })
        })
    }

    /// Lets the engine open the file.
    pub(crate) fn opened<T>(&self, open: impl FnOnce() -> T) -> T {
        self.opening.store(true, Ordering::Release);
        let opened = open();
        self.opening.store(false, Ordering::Release);
        opened
    }

    /// Changes what the engine has read from `pos` on into what it is to see.
    fn show(&self, in_log: bool, pos: u64, bytes: &mut [u8]) {
        if !in_log && pos < 100 {
            locked(&self.head).show(pos, bytes);
        }
        if let Some(hidden) = self.hidden.get() {
            hidden.show_format(bytes);
            if self.opening.load(Ordering::Acquire) {
                hidden.show(in_log, pos, bytes);
            }
        }
    }

    pub(crate) fn path(&self) -> &str {
        &self.disk.path
    }

    /// Nobody writes this file, however long they wait.
    pub(crate) fn is_only_read(&self) -> bool {
        !self.writable || self.hidden.get().is_some_and(|hidden| !hidden.is_nothing())
    }

    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.disk.shared
    }

    /// Nobody has written anything into the file yet.
    pub(crate) fn is_empty(&self) -> bool {
        self.disk.len().is_ok_and(|length| length == 0)
    }

    pub(crate) fn mode(&self) -> Mode {
        match locked(&self.head).rollback {
            true => Mode::Rollback,
            false => Mode::Wal,
        }
    }

    /// Changes how other programs see the file. The caller has taken the file for writing and emptied the `-wal`.
    pub(crate) fn set_mode(&self, mode: Mode) -> Result<(), String> {
        if self.mode() == mode {
            return Ok(());
        }
        let byte = match mode {
            Mode::Rollback => 1,
            Mode::Wal => 2,
        };
        locked(&self.head).rollback = mode == Mode::Rollback;
        if self.is_empty() {
            return Ok(()); // the engine writes the head with the first table
        }
        let done = self
            .write(18, &[byte, byte])
            .and_then(|()| synced(&self.disk));
        done.map(|_| ()).map_err(|error| {
            let said = self.disk.shared.take_failure();
            said.unwrap_or_else(|| error.to_string())
        })
    }

    /// Takes the whole file, for as long as it is open. To be called before the engine starts to change anything: a
    /// refusal leaves no trace. After [`Refusal::Busy`] a place in the queue is held; [`MainFile::give_up`] leaves it.
    pub(crate) fn begin_writing(&self) -> Result<(), Refusal> {
        if self.writing.load(Ordering::Acquire) {
            return Ok(());
        }
        self.take_whole()?;
        if self.wal.file().is_none() {
            let made = self.wal.open(true, true).and_then(|_| {
                let file = self.wal.present()?;
                match file.metadata()?.len() {
                    0 => like(&file, &self.disk.present()?.metadata()?),
                    _ => Ok(()),
                }
            });
            made.map_err(|error| {
                self.read_only(&format!(
                    "cannot create \"{}\" ({error}) next to",
                    self.wal.path
                ))
            })?;
        }
        self.writing.store(true, Ordering::Release);
        Ok(())
    }

    fn read_only(&self, why: &str) -> Refusal {
        Refusal::Never(format!(
            "attempt to write a readonly database: {why} \"{}\"",
            self.disk.path
        ))
    }

    /// Takes the exclusive lock.
    fn take_whole(&self) -> Result<(), Refusal> {
        let path = &self.disk.path;
        if !self.writable {
            return Err(self.read_only("no permission to write"));
        }
        if let Some(text) = self.hidden.get().and_then(|hidden| hidden.refusal(path)) {
            return Err(Refusal::Never(text));
        }
        let mut held = locked(&self.held);
        if *held != Held::Writing {
            let file = self
                .disk
                .present()
                .map_err(|error| Refusal::Never(format!("cannot write \"{path}\": {error}")))?;
            match lock::for_writing(&file, &mut held) {
                Ok(lock::Answer::Taken) => {}
                Ok(lock::Answer::InUse) => return Err(Refusal::Busy(in_use(path))),
                Ok(lock::Answer::Crossed) => return Err(Refusal::Crossed(in_use(path))),
                Err(error) => {
                    return Err(self.read_only(&format!(
                        "no program can lock a file here ({error}), and without a lock it is not safe to write"
                    )))
                }
            }
        }
        Ok(())
    }

    /// Leaves the queue of those who want to write.
    pub(crate) fn give_up(&self) {
        if !self.writing.load(Ordering::Acquire) {
            if let Some(file) = self.disk.file() {
                lock::leave_queue(&file, &locked(&self.held));
            }
        }
    }

    /// The `-wal` holds nothing that the database does not hold.
    pub(crate) fn wal_is_empty(&self) -> bool {
        self.wal.len().is_ok_and(|length| length == 0)
    }

    /// Removes the empty `-wal`, as SQLite does when the last connection goes. Only for the last user of the file.
    pub(crate) fn remove_wal(&self) {
        let ours = self.writing.load(Ordering::Acquire) && self.disk.shared.stopped.get().is_none();
        if ours && self.wal_is_empty() {
            let mut file = self
                .wal
                .file
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if file.take().is_some() {
                let _ = std::fs::remove_file(&self.wal.path);
            }
        }
    }

    /// `begin_writing` for a write of the engine itself: normally the file is taken long before.
    fn take(&self) -> turso_core::Result<()> {
        self.disk.shared.may_write()?;
        self.begin_writing().map_err(|refusal| {
            self.give_up();
            self.disk.shared.note(refusal.clone().into_text());
            match refusal {
                Refusal::Never(_) => LimboError::ReadOnly,
                _ => LimboError::Busy,
            }
        })
    }

    /// Writes to the database; the first time it raises the change counter, too.
    fn write(&self, pos: u64, bytes: &[u8]) -> turso_core::Result<()> {
        self.take()?;
        let mut head = locked(&self.head);
        let first = head.counter.is_none();
        let mut old = [0; 100];
        if first {
            self.disk
                .read(0, &mut old)
                .map_err(|error| self.disk.failed("read", error))?;
            head.counter = Some(number(&old, 24).unwrap_or_default().wrapping_add(1));
        }
        let write = |pos, bytes: &[u8]| {
            self.disk
                .write(pos, bytes)
                .map_err(|error| self.disk.failed("write", error))
        };
        if pos < 100 {
            let mut bytes = bytes.to_vec();
            head.store(pos, &mut bytes);
            write(pos, &bytes)?;
            if pos == 0 {
                head.pages = None;
            }
        } else {
            write(pos, bytes)?;
        }
        if first && pos != 0 {
            let counter = head.counter.unwrap_or_default().to_be_bytes();
            write(24, &counter)?;
            write(92, &counter)?;
            if is_marked(&old) {
                write(MARK_AT as u64, &[0; 4])?;
            }
        }
        Ok(())
    }
}

/// Gives a new file the rights of another one, as SQLite does it for a `-wal`: nobody can read there what is hidden here.
fn like(file: &std::fs::File, other: &std::fs::Metadata) -> io::Result<()> {
    file.set_permissions(other.permissions())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Only the system administrator can give a file away, and only there it is needed.
        let _ = std::os::unix::fs::fchown(file, Some(other.uid()), Some(other.gid()));
    }
    Ok(())
}

/// Makes an empty file with the rights of `other`; its owner can write it in any case. An existing one is an error.
pub(crate) fn create_like(path: &str, other: &str) -> io::Result<()> {
    let file = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(path)?;
    let done = std::fs::metadata(other)
        .and_then(|other| like(&file, &other))
        .and_then(|()| {
            let mut permissions = file.metadata()?.permissions();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                permissions.set_mode(permissions.mode() | 0o600);
            }
            #[cfg(not(unix))]
            permissions.set_readonly(false);
            file.set_permissions(permissions)
        });
    if done.is_err() {
        let _ = std::fs::remove_file(path);
    }
    done
}

/// Gives a finished file its name, in the place of the one that has it, and the rights of `other`.
pub(crate) fn put_in_place(finished: &str, name: &str, other: &str) -> io::Result<()> {
    std::fs::set_permissions(finished, std::fs::metadata(other)?.permissions())?;
    std::fs::rename(finished, name)?;
    platform::sync_directory(Path::new(name));
    Ok(())
}

fn in_use(path: &str) -> String {
    format!("database is locked: another program has \"{path}\" open, and this database is busy until it closes the file")
}

impl crate::file::pages::Source for MainFile {
    fn length(&self) -> io::Result<u64> {
        self.disk.len()
    }

    fn read(&self, pos: u64, buffer: &mut [u8]) -> io::Result<usize> {
        self.disk.read(pos, buffer)
    }

    fn read_log(&self, pos: u64, buffer: &mut [u8]) -> io::Result<usize> {
        self.wal.read(pos, buffer)
    }
}

impl Drop for MainFile {
    fn drop(&mut self) {
        let mut mains = locked(&MAINS);
        if mains.get(&self.id).is_some_and(|m| m.strong_count() == 0) {
            mains.remove(&self.id);
        }
        if let Some(file) = self.disk.file() {
            lock::release(&file, &locked(&self.held));
        }
    }
}

/// Hands the result of a call that is over to the one who waits for it.
fn complete(c: Completion, done: turso_core::Result<usize>) -> turso_core::Result<Completion> {
    c.complete(done? as i32);
    Ok(c)
}

/// Fills the buffer of a read from `pos` on.
fn fill(disk: &Disk, pos: u64, c: &Completion) -> turso_core::Result<usize> {
    disk.read(pos, c.as_read().buf().as_mut_slice())
        .map_err(|error| disk.failed("read", error))
}

fn synced(disk: &Disk) -> turso_core::Result<usize> {
    disk.shared.may_write()?;
    disk.sync()
        .map_err(|error| disk.failed("write to the disk", error))?;
    Ok(0)
}

fn cut(disk: &Disk, length: u64) -> turso_core::Result<usize> {
    disk.present()
        .and_then(|file| file.set_len(length))
        .map_err(|error| disk.failed("change the size of", error))?;
    Ok(0)
}

fn length(disk: &Disk) -> turso_core::Result<u64> {
    disk.len().map_err(|error| disk.failed("read", error))
}

fn total(buffers: &[Arc<Buffer>]) -> usize {
    buffers.iter().map(|buffer| buffer.len()).sum()
}

impl File for MainFile {
    /// The locks are taken when the file is opened and before it is changed.
    fn lock_file(&self, _exclusive: bool) -> turso_core::Result<()> {
        Ok(())
    }

    fn unlock_file(&self) -> turso_core::Result<()> {
        Ok(())
    }

    fn pread(&self, pos: u64, c: Completion) -> turso_core::Result<Completion> {
        let n = fill(&self.disk, pos, &c)?;
        self.show(false, pos, &mut c.as_read().buf().as_mut_slice()[..n]);
        complete(c, Ok(n))
    }

    fn pwrite(
        &self,
        pos: u64,
        buffer: Arc<Buffer>,
        c: Completion,
    ) -> turso_core::Result<Completion> {
        if pos == 0 && is_marked(buffer.as_slice()) {
            // The first page of a new database. It is the engine's own copy, which it writes into the log later.
            overlay(pos, buffer.as_mut_slice(), MARK_AT as u64, &[0; 4]);
        }
        self.write(pos, buffer.as_slice())?;
        complete(c, Ok(buffer.len()))
    }

    fn pwritev(
        &self,
        pos: u64,
        buffers: Vec<Arc<Buffer>>,
        c: Completion,
    ) -> turso_core::Result<Completion> {
        // The first page needs its own look, and raises the counter; the others go together.
        let (first, rest) = match buffers.split_first() {
            Some((first, rest)) => (first, rest),
            None => return complete(c, Ok(0)),
        };
        self.write(pos, first.as_slice())?;
        if !rest.is_empty() {
            self.disk
                .write_all(pos + first.len() as u64, rest)
                .map_err(|error| self.disk.failed("write", error))?;
        }
        complete(c, Ok(total(&buffers)))
    }

    fn sync(&self, c: Completion, _kind: FileSyncType) -> turso_core::Result<Completion> {
        complete(c, synced(&self.disk))
    }

    fn size(&self) -> turso_core::Result<u64> {
        length(&self.disk)
    }

    fn truncate(&self, len: u64, c: Completion) -> turso_core::Result<Completion> {
        self.take()?;
        complete(c, cut(&self.disk, len))
    }
}

/// The `-wal` of a database on the disk. It comes into being when the database is taken for writing.
struct WalFile(Arc<MainFile>);

impl WalFile {
    fn log(&self) -> &Disk {
        &self.0.wal
    }
}

impl File for WalFile {
    fn lock_file(&self, _exclusive: bool) -> turso_core::Result<()> {
        Ok(())
    }

    fn unlock_file(&self) -> turso_core::Result<()> {
        Ok(())
    }

    fn pread(&self, pos: u64, c: Completion) -> turso_core::Result<Completion> {
        let mut n = fill(self.log(), pos, &c)?;
        if let (0, Some(head)) = (n, &*locked(&self.0.log_head)) {
            let mut buffer = c.as_read().buf().as_mut_slice();
            let there = head.get(pos as usize..).unwrap_or_default();
            n = io::Write::write(&mut buffer, there).unwrap_or_default();
        }
        self.0
            .show(true, pos, &mut c.as_read().buf().as_mut_slice()[..n]);
        complete(c, Ok(n))
    }

    fn pwrite(
        &self,
        pos: u64,
        buffer: Arc<Buffer>,
        c: Completion,
    ) -> turso_core::Result<Completion> {
        self.pwritev(pos, vec![buffer], c)
    }

    fn pwritev(
        &self,
        pos: u64,
        buffers: Vec<Arc<Buffer>>,
        c: Completion,
    ) -> turso_core::Result<Completion> {
        let disk = self.log();
        disk.shared.may_write_log()?;
        if let ([head], 0, true) = (buffers.as_slice(), pos, self.0.wal_is_empty()) {
            // Without a frame behind it the head says nothing. With old frames behind it, it has to be on the disk first.
            *locked(&self.0.log_head) = Some(head.as_slice().to_vec());
            return complete(c, Ok(head.len()));
        }
        self.0.take()?;
        let head = locked(&self.0.log_head).take();
        head.map_or(Ok(()), |head| disk.write(0, &head))
            .and_then(|()| disk.write_all(pos, &buffers))
            .map_err(|error| disk.failed("write", error))?;
        disk.shared
            .spill
            .frames(buffers.iter().map(|b| b.as_slice()));
        complete(c, Ok(total(&buffers)))
    }

    fn sync(&self, c: Completion, _kind: FileSyncType) -> turso_core::Result<Completion> {
        complete(c, synced(self.log()))
    }

    fn size(&self) -> turso_core::Result<u64> {
        length(self.log())
    }

    fn truncate(&self, len: u64, c: Completion) -> turso_core::Result<Completion> {
        *locked(&self.0.log_head) = None;
        if self.size()? == len {
            return complete(c, Ok(0)); // nothing to cut off, and a reader may not write
        }
        self.0.take()?;
        complete(c, cut(self.log(), len))
    }
}

/// The `-wal` of a database in memory: only counted.
struct MemoryWal(Arc<dyn File>, Arc<Shared>);

impl File for MemoryWal {
    fn lock_file(&self, exclusive: bool) -> turso_core::Result<()> {
        self.0.lock_file(exclusive)
    }

    fn unlock_file(&self) -> turso_core::Result<()> {
        self.0.unlock_file()
    }

    fn pread(&self, pos: u64, c: Completion) -> turso_core::Result<Completion> {
        self.0.pread(pos, c)
    }

    fn pwrite(
        &self,
        pos: u64,
        buffer: Arc<Buffer>,
        c: Completion,
    ) -> turso_core::Result<Completion> {
        self.1.may_write_log()?;
        self.1.spill.frames(std::iter::once(buffer.as_slice()));
        self.0.pwrite(pos, buffer, c)
    }

    fn pwritev(
        &self,
        pos: u64,
        buffers: Vec<Arc<Buffer>>,
        c: Completion,
    ) -> turso_core::Result<Completion> {
        self.1.may_write_log()?;
        self.1.spill.frames(buffers.iter().map(|b| b.as_slice()));
        self.0.pwritev(pos, buffers, c)
    }

    fn sync(&self, c: Completion, kind: FileSyncType) -> turso_core::Result<Completion> {
        self.0.sync(c, kind)
    }

    fn size(&self) -> turso_core::Result<u64> {
        self.0.size()
    }

    fn truncate(&self, len: u64, c: Completion) -> turso_core::Result<Completion> {
        self.0.truncate(len, c)
    }
}

/// A temporary file, for sorting more than fits into memory.
struct Plain(Disk);

impl File for Plain {
    fn lock_file(&self, _exclusive: bool) -> turso_core::Result<()> {
        Ok(())
    }

    fn unlock_file(&self) -> turso_core::Result<()> {
        Ok(())
    }

    fn pread(&self, pos: u64, c: Completion) -> turso_core::Result<Completion> {
        let done = fill(&self.0, pos, &c);
        complete(c, done)
    }

    fn pwrite(
        &self,
        pos: u64,
        buffer: Arc<Buffer>,
        c: Completion,
    ) -> turso_core::Result<Completion> {
        self.pwritev(pos, vec![buffer], c)
    }

    fn pwritev(
        &self,
        pos: u64,
        buffers: Vec<Arc<Buffer>>,
        c: Completion,
    ) -> turso_core::Result<Completion> {
        self.0
            .write_all(pos, &buffers)
            .map_err(|error| self.0.failed("write", error))?;
        complete(c, Ok(total(&buffers)))
    }

    fn sync(&self, c: Completion, _kind: FileSyncType) -> turso_core::Result<Completion> {
        complete(c, Ok(0)) // nobody reads it after a crash
    }

    fn size(&self) -> turso_core::Result<u64> {
        length(&self.0)
    }

    fn truncate(&self, len: u64, c: Completion) -> turso_core::Result<Completion> {
        complete(c, cut(&self.0, len))
    }
}

/// The files of one opened database.
pub(crate) struct Files {
    memory: Option<MemoryIO>,
    pub(crate) shared: Arc<Shared>,
    /// Why the last database could not be opened: the engine has no error for it.
    refusal: Mutex<Option<Refusal>>,
    /// The file that the engine is about to open. Somebody has looked at it.
    ready: Mutex<Option<Arc<MainFile>>>,
}

impl Files {
    pub(crate) fn on_disk() -> Arc<Self> {
        Arc::new(Self {
            memory: None,
            shared: Arc::default(),
            refusal: Mutex::new(None),
            ready: Mutex::new(None),
        })
    }

    pub(crate) fn in_memory() -> Arc<Self> {
        Arc::new(Self {
            memory: Some(MemoryIO::new()),
            shared: Arc::default(),
            refusal: Mutex::new(None),
            ready: Mutex::new(None),
        })
    }

    pub(crate) fn take_refusal(&self) -> Option<Refusal> {
        locked(&self.refusal).take()
    }

    /// The next database that the engine opens is this one.
    pub(crate) fn set_ready(&self, main: Option<&Arc<MainFile>>) {
        *locked(&self.ready) = main.cloned();
    }

    /// Opens a database of which only the engine knows: `ATTACH` with a name that begins with `file:`.
    fn main_by_name(&self, path: &str, flags: OpenFlags) -> Result<Arc<MainFile>, Refusal> {
        let main = MainFile::open(path, flags, &self.shared)?;
        let hidden = main.look();
        // If it is new or no database, the engine says which.
        if hidden.marked
            || hidden.has_words()
            || hidden.has_without_rowid()
            || hidden.descending().is_some()
        {
            let text = format!("cannot open \"{path}\" under this name: give the path of the file");
            return Err(Refusal::Never(text));
        }
        Ok(main)
    }
}

impl Clock for Files {
    fn current_time_monotonic(&self) -> MonotonicInstant {
        platform::monotonic()
    }

    fn current_time_wall_clock(&self) -> WallClockInstant {
        platform::wall_clock()
    }
}

impl IO for Files {
    /// `direct` is set for databases, and only for them.
    fn open_file(
        &self,
        path: &str,
        flags: OpenFlags,
        direct: bool,
    ) -> turso_core::Result<Arc<dyn File>> {
        if let Some(memory) = &self.memory {
            if direct {
                return memory.open_file(path, flags, direct);
            }
            if path.ends_with("-wal") {
                let file = memory.open_file(path, flags, direct)?;
                return Ok(Arc::new(MemoryWal(file, self.shared.clone())));
            }
            // Its memory is free again as soon as the engine has done with it.
            return MemoryIO::new().open_file(path, flags, direct);
        }
        if direct {
            let ready = locked(&self.ready).take();
            return match ready.map_or_else(|| self.main_by_name(path, flags), Ok) {
                Ok(file) => Ok(file),
                Err(refusal) => {
                    let text = refusal.clone().into_text();
                    *locked(&self.refusal) = Some(refusal);
                    Err(LimboError::LockingError(text))
                }
            };
        }
        if let Some(main) = path.strip_suffix("-wal").and_then(main_file) {
            return Ok(Arc::new(WalFile(main)));
        }
        let disk = Disk::new(path, &self.shared);
        disk.open(true, true)
            .map_err(|error| disk.failed("create", error))?;
        Ok(Arc::new(Plain(disk)))
    }

    /// The engine removes a `-wal` that it finds next to an empty database: the database was deleted without it.
    fn remove_file(&self, path: &str) -> turso_core::Result<()> {
        if let Some(memory) = &self.memory {
            return memory.remove_file(path);
        }
        self.shared.may_write()?;
        if let Some(main) = path.strip_suffix("-wal").and_then(main_file) {
            main.take()?;
            return main.write_nothing_from_before();
        }
        std::fs::remove_file(path).map_err(|error| io_error(error, "remove"))
    }

    fn file_id(&self, path: &str) -> turso_core::Result<FileId> {
        match &self.memory {
            Some(memory) => memory.file_id(path),
            None => get_file_id(path).map_err(|error| io_error(error, "find")),
        }
    }
}

impl MainFile {
    /// Empties the `-wal`, which is the same as removing it, and safe while others look for it by its name.
    fn write_nothing_from_before(&self) -> turso_core::Result<()> {
        cut(&self.wal, 0).map(|_| ())
    }
}

/// The time since the start of the program, where the standard library has no clock.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub(crate) fn since_start() -> std::time::Duration {
    std::time::Duration::from_millis(js_sys::Date::now().max(0.0) as u64)
}

/// What differs between the systems.
mod platform {
    use std::io;
    use std::path::Path;
    use turso_core::{MonotonicInstant, WallClockInstant};

    #[cfg(unix)]
    pub(super) fn read_at(file: &std::fs::File, buffer: &mut [u8], pos: u64) -> io::Result<usize> {
        std::os::unix::fs::FileExt::read_at(file, buffer, pos)
    }

    #[cfg(unix)]
    pub(super) fn write_all_at(file: &std::fs::File, bytes: &[u8], pos: u64) -> io::Result<()> {
        std::os::unix::fs::FileExt::write_all_at(file, bytes, pos)
    }

    #[cfg(windows)]
    pub(super) fn read_at(file: &std::fs::File, buffer: &mut [u8], pos: u64) -> io::Result<usize> {
        std::os::windows::fs::FileExt::seek_read(file, buffer, pos)
    }

    #[cfg(windows)]
    pub(super) fn write_all_at(
        file: &std::fs::File,
        mut bytes: &[u8],
        mut pos: u64,
    ) -> io::Result<()> {
        while !bytes.is_empty() {
            match std::os::windows::fs::FileExt::seek_write(file, bytes, pos) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    bytes = &bytes[n..];
                    pos += n as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Everywhere else the position belongs to the file, so one call after the other.
    #[cfg(not(any(unix, windows)))]
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(not(any(unix, windows)))]
    pub(super) fn read_at(
        mut file: &std::fs::File,
        buffer: &mut [u8],
        pos: u64,
    ) -> io::Result<usize> {
        use std::io::{Read, Seek};
        let _one = super::locked(&ONE);
        file.seek(io::SeekFrom::Start(pos))?;
        file.read(buffer)
    }

    #[cfg(not(any(unix, windows)))]
    pub(super) fn write_all_at(mut file: &std::fs::File, bytes: &[u8], pos: u64) -> io::Result<()> {
        use std::io::{Seek, Write};
        let _one = super::locked(&ONE);
        file.seek(io::SeekFrom::Start(pos))?;
        file.write_all(bytes)
    }

    /// The standard library makes an Apple disk empty its own cache, too. SQLite does that only on demand, because it takes many
    /// times as long: see [`Syncs`](super::Syncs).
    pub(super) fn sync(file: &std::fs::File) -> io::Result<()> {
        let plain = super::PLAIN.get();
        super::fault::synced(plain);
        #[cfg(unix)]
        if plain {
            return crate::lock::fsync(file);
        }
        file.sync_all()
    }

    /// Makes the name of a new file safe. As in SQLite an error is no error: not every file system can do it.
    pub(super) fn sync_directory(path: &Path) {
        if cfg!(unix) {
            let directory = match path.parent() {
                Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
                Some(parent) => parent,
                None => return,
            };
            if let Ok(directory) = std::fs::File::open(directory) {
                let _ = sync(&directory);
            }
        }
    }

    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    pub(super) fn monotonic() -> MonotonicInstant {
        MonotonicInstant::now()
    }

    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    pub(super) fn wall_clock() -> WallClockInstant {
        WallClockInstant::now()
    }

    /// The standard library has no clock in a browser and panics; JavaScript has one.
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    pub(super) fn monotonic() -> MonotonicInstant {
        MonotonicInstant::from_nanos((js_sys::Date::now().max(0.0) * 1e6) as u128)
    }

    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    pub(super) fn wall_clock() -> WallClockInstant {
        let millis = js_sys::Date::now() as i64;
        WallClockInstant {
            secs: millis.div_euclid(1000),
            micros: (millis.rem_euclid(1000) * 1000) as u32,
        }
    }
}

/// Faults for the tests: they hold for the thread that sets them.
#[cfg(test)]
pub(crate) mod fault {
    use std::cell::Cell;
    use std::io;

    thread_local! {
        static SPACE: Cell<Option<usize>> = const { Cell::new(None) };
        static SYNC: Cell<Option<u32>> = const { Cell::new(None) };
        static PANIC: Cell<Option<u32>> = const { Cell::new(None) };
        static SYNCED: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
    }

    /// The disk takes this many bytes more.
    pub(crate) fn set_space(bytes: Option<usize>) {
        SPACE.set(bytes);
    }

    /// This many calls of `fsync` succeed, the next one fails.
    pub(crate) fn set_sync(calls: Option<u32>) {
        SYNC.set(calls);
    }

    /// This many calls that write or `fsync` go through. The next one is a panic in the middle of the engine.
    pub(crate) fn set_panic(calls: Option<u32>) {
        PANIC.set(calls);
    }

    /// How often a disk has emptied its cache since the last question, and how often a plain `fsync` was enough.
    pub(crate) fn take_synced() -> (u32, u32) {
        SYNCED.take()
    }

    pub(super) fn synced(plain: bool) {
        let (full, others) = SYNCED.get();
        SYNCED.set(if plain {
            (full, others + 1)
        } else {
            (full + 1, others)
        });
    }

    fn called() {
        match PANIC.replace(None) {
            Some(0) => panic!("made by the test"),
            Some(left) => PANIC.set(Some(left - 1)),
            None => {}
        }
    }

    pub(super) fn space(wanted: usize) -> usize {
        called();
        match SPACE.get() {
            Some(left) => {
                let allowed = left.min(wanted);
                SPACE.set(Some(left - allowed));
                allowed
            }
            None => wanted,
        }
    }

    pub(super) fn full() -> io::Error {
        io::Error::from_raw_os_error(28)
    }

    pub(super) fn sync() -> io::Result<()> {
        called();
        match SYNC.get() {
            Some(0) => Err(io::Error::from_raw_os_error(5)),
            Some(left) => {
                SYNC.set(Some(left - 1));
                Ok(())
            }
            None => Ok(()),
        }
    }
}

#[cfg(not(test))]
mod fault {
    use std::io;

    pub(super) fn space(wanted: usize) -> usize {
        wanted
    }

    pub(super) fn full() -> io::Error {
        io::ErrorKind::StorageFull.into()
    }

    pub(super) fn sync() -> io::Result<()> {
        Ok(())
    }

    pub(super) fn synced(_plain: bool) {}
}
