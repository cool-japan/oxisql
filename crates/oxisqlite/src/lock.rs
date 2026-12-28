//! Locks between programs, on the bytes that SQLite uses for its own.
//!
//! SQLite locks single bytes that lie behind the data of nearly every database, at 1 GiB: `PENDING`, `RESERVED`, and 510 bytes
//! that readers share. What we lock there is what SQLite asks for. In front of them it locks nothing, so programs with OxiSQL
//! find each other by the bytes in front, and by one more behind for those who wait to write.
//!
//! The locks belong to the open file where the system knows such locks. The older ones belong to the process, and go as soon
//! as any part of the program closes any descriptor of the same file, for example after a copy of it.

use std::fs::File;
use std::io;

/// What this process holds.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) enum Held {
    Reading,
    Writing,
    /// Files cannot be locked here; what the system said.
    Impossible(String),
}

/// What came of the wish to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) enum Answer {
    Taken,
    /// Somebody has the file open. We are the first in the queue.
    InUse,
    /// Somebody has the file open, wants to write as well, and waits for us to close it.
    Crossed,
}

/// Locks the file for reading. `wal` tells whether it is in WAL mode, which can change until the lock is there. `None`: a
/// program that writes has it, or a SQLite program has a file in WAL mode open.
#[cfg(unix)]
pub(crate) fn for_reading(
    file: &File,
    writable: bool,
    wal: impl Fn() -> io::Result<bool>,
) -> io::Result<Option<Held>> {
    use unix::{impossible, set, Kind::*, FIRST, OURS, PENDING, READERS};
    match set(file, Shared, 0, PENDING) {
        Ok(true) => {}
        Ok(false) => return Ok(None),
        Err(error) if impossible(&error) => return Ok(Some(Held::Impossible(error.to_string()))),
        Err(error) => return Err(error),
    }
    let in_wal = wal()?;
    let locked = if in_wal && writable {
        // An exclusive lock needs a descriptor for writing. Without it a SQLite program could write next to us.
        let start = i64::from(std::process::id()) % READERS;
        let mut own = None;
        for i in 0..READERS {
            let byte = FIRST + (start + i) % READERS;
            if set(file, Exclusive, byte, 1)? {
                own = Some(byte);
                break;
            }
        }
        own.is_some()
    } else {
        set(file, Shared, PENDING, OURS - PENDING)?
    };
    // SQLite changes the mode under a lock that ours shuts out from here on.
    if locked && wal()? == in_wal {
        return Ok(Some(Held::Reading));
    }
    set(file, Free, 0, 0)?;
    Ok(None)
}

/// Locks the whole file, on top of the lock for reading, which stays when the answer is no.
#[cfg(unix)]
pub(crate) fn for_writing(file: &File, held: &mut Held) -> io::Result<Answer> {
    use unix::{set, Kind::*, OURS};
    if let Held::Impossible(error) = held {
        return Err(io::Error::other(error.clone()));
    }
    if !set(file, Exclusive, OURS, 1)? {
        return Ok(Answer::Crossed);
    }
    if !set(file, Exclusive, 0, 0)? {
        return Ok(Answer::InUse);
    }
    *held = Held::Writing;
    Ok(Answer::Taken)
}

/// Stops waiting to write.
#[cfg(unix)]
pub(crate) fn leave_queue(file: &File, held: &Held) {
    if *held == Held::Reading {
        let _ = unix::set(file, unix::Kind::Free, unix::OURS, 1);
    }
}

/// Gives everything back. Closing the file does the same, unless a child of this process has inherited it.
#[cfg(unix)]
pub(crate) fn release(file: &File, held: &Held) {
    if !matches!(held, Held::Impossible(_)) {
        let _ = unix::set(file, unix::Kind::Free, 0, 0);
    }
}

/// Windows locks for everybody, not only for those who ask, and so there is one lock for both: the whole file.
#[cfg(windows)]
pub(crate) fn for_reading(
    file: &File,
    _writable: bool,
    _wal: impl Fn() -> io::Result<bool>,
) -> io::Result<Option<Held>> {
    match file.try_lock() {
        Ok(()) => Ok(Some(Held::Writing)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) if error.kind() == io::ErrorKind::Unsupported => {
            Ok(Some(Held::Impossible(error.to_string())))
        }
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

/// Systems without locks have one program at a time.
#[cfg(not(any(unix, windows)))]
pub(crate) fn for_reading(
    _file: &File,
    _writable: bool,
    _wal: impl Fn() -> io::Result<bool>,
) -> io::Result<Option<Held>> {
    Ok(Some(Held::Writing))
}

#[cfg(not(unix))]
pub(crate) fn for_writing(_file: &File, held: &mut Held) -> io::Result<Answer> {
    match held {
        Held::Impossible(error) => Err(io::Error::other(error.clone())),
        _ => Ok(Answer::Taken),
    }
}

#[cfg(not(unix))]
pub(crate) fn leave_queue(_file: &File, _held: &Held) {}

#[cfg(not(unix))]
pub(crate) fn release(_file: &File, _held: &Held) {}

/// `fsync` as SQLite calls it. The standard library uses a much slower call on Apple systems.
#[cfg(unix)]
pub(crate) fn fsync(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    loop {
        // SAFETY: the descriptor is open for as long as `file` lives.
        if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;

    /// SQLite's lock bytes: `PENDING`, `RESERVED` behind it, then those of the readers.
    pub(super) const PENDING: i64 = 0x4000_0000;
    pub(super) const FIRST: i64 = PENDING + 2;
    pub(super) const READERS: i64 = 510;
    /// Behind them: who holds this byte waits to write.
    pub(super) const OURS: i64 = FIRST + READERS;

    #[derive(Clone, Copy)]
    pub(super) enum Kind {
        Shared,
        Exclusive,
        Free,
    }

    /// The commands for locks that belong to the open file, and for those that belong to the process.
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    const COMMANDS: &[libc::c_int] = &[libc::F_OFD_SETLK as libc::c_int, libc::F_SETLK];
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    const COMMANDS: &[libc::c_int] = &[libc::F_SETLK];

    /// Locks `length` bytes from `start` on (0: to the end and beyond) without waiting. `false`: somebody else holds a part.
    pub(super) fn set(file: &File, kind: Kind, start: i64, length: i64) -> io::Result<bool> {
        #[cfg(test)]
        if let Some(error) = super::fault::lock() {
            return Err(error);
        }
        let mut last = io::Error::from(io::ErrorKind::Unsupported);
        for command in COMMANDS {
            match call(file, *command, kind, start, length) {
                Ok(()) => return Ok(true),
                Err(error) => match error.raw_os_error() {
                    Some(libc::EAGAIN | libc::EACCES) => return Ok(false),
                    _ if impossible(&error) => last = error,
                    _ => return Err(error),
                },
            }
        }
        Err(last)
    }

    fn call(
        file: &File,
        command: libc::c_int,
        kind: Kind,
        start: i64,
        length: i64,
    ) -> io::Result<()> {
        // SAFETY: `flock` is plain numbers, for which zero is a value; some systems have fields of their own in it.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = match kind {
            Kind::Shared => libc::F_RDLCK,
            Kind::Exclusive => libc::F_WRLCK,
            Kind::Free => libc::F_UNLCK,
        } as _;
        lock.l_whence = libc::SEEK_SET as _;
        lock.l_start = start as _;
        lock.l_len = length as _;
        loop {
            // SAFETY: the descriptor is open, and the call reads one `flock`.
            if unsafe { libc::fcntl(file.as_raw_fd(), command, &lock) } != -1 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    /// The file system, or the system, has no such locks.
    pub(super) fn impossible(error: &io::Error) -> bool {
        error.kind() == io::ErrorKind::Unsupported
            || error.raw_os_error().is_some_and(|code| {
                [
                    libc::ENOLCK,
                    libc::ENOTSUP,
                    libc::EOPNOTSUPP,
                    libc::ENOSYS,
                    libc::EINVAL,
                ]
                .contains(&code)
            })
    }
}

/// Faults for the tests: they hold for the thread that sets them.
#[cfg(all(test, unix))]
pub(crate) mod fault {
    use std::cell::Cell;
    use std::io;

    thread_local! {
        static LOCK: Cell<Option<i32>> = const { Cell::new(None) };
    }

    /// Every lock fails with this number of an error.
    pub(crate) fn set_lock(code: Option<i32>) {
        LOCK.set(code);
    }

    pub(super) fn lock() -> Option<io::Error> {
        LOCK.get().map(io::Error::from_raw_os_error)
    }
}
