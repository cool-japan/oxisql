//! A page cache that grows with the statement that needs it.
//!
//! Upstream issue #13378: as soon as the cache is full of changed pages, the engine writes them to the `-wal`, and writes them
//! again each time they are read back and changed once more. An index whose entries come in random order touches its pages
//! again and again, so that one `DELETE` on a file of 72 MB writes more than 10 GB. SQLite overwrites such a page in its
//! place. Until a stable version of the engine does so too, the cache is doubled when a transaction writes pages a second
//! time, up to [`BOUND`], and goes back to its size when the transaction is over. A transaction that would need more ends
//! with an error, instead of filling the disk.
//!
//! Only the main database of a connection has this; the cache of an attached one keeps its size.

use crate::io::Shared;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use turso_core::Connection;

/// The size in bytes up to which the cache grows by itself. A larger `PRAGMA cache_size` holds as it is.
///
/// It is a bound for the case that nobody can afford, not a way to save memory: for `COMMIT` the engine reads everything that
/// it has written out back into memory, whatever the size of the cache was.
const BOUND: usize = if cfg!(target_family = "wasm") {
    64 << 20
} else if cfg!(target_pointer_width = "64") {
    2 << 30
} else {
    512 << 20
};

/// How often the engine asks us while a statement runs, in its own instructions.
const STEPS: u64 = 1000;

pub(crate) struct Cache {
    connection: Weak<Connection>,
    shared: Arc<Shared>,
    /// The size in pages that it has now by our wish. 0: it is as the user wants it.
    grown: AtomicUsize,
    bound: AtomicUsize,
    /// The open transaction of this connection has been told to stop.
    refused: AtomicBool,
}

impl Cache {
    /// Watches over the cache of this connection for as long as it lives.
    pub(crate) fn watch(connection: &Arc<Connection>, shared: &Arc<Shared>) -> Arc<Self> {
        let cache = Arc::new(Self {
            connection: Arc::downgrade(connection),
            shared: shared.clone(),
            grown: AtomicUsize::new(0),
            bound: AtomicUsize::new(BOUND),
            refused: AtomicBool::new(false),
        });
        let watcher = cache.clone();
        let look = move || {
            #[cfg(test)]
            crate::link::fault::reached(crate::link::fault::Place::Within);
            watcher.look();
            false // go on
        };
        connection.set_progress_handler(STEPS, Some(Box::new(look)));
        cache
    }

    /// Lets the cache grow if the open transaction has written many pages more than once.
    pub(crate) fn look(&self) {
        let repeats = self.shared.spill.repeats();
        if repeats <= 50 {
            return;
        }
        let Some(connection) = self.connection.upgrade() else {
            return;
        };
        let wanted = wanted(&connection);
        let now = self.grown.load(Ordering::Relaxed).max(wanted);
        let page = connection.get_page_size().get() as usize;
        let bound = self.bound.load(Ordering::Relaxed) / page;
        if repeats <= now as u64 / 4 || !connection.is_in_write_tx() {
            return;
        }
        if now >= bound {
            // One that only adds rows writes hardly any page again, however large it is.
            if repeats * 4 > self.shared.spill.written() {
                self.refused.store(true, Ordering::Relaxed);
                self.shared.spill.refuse(too_large(now, page));
            }
            return;
        }
        let next = (now * 2).min(bound);
        if connection.get_pager().change_page_cache_size(next).is_ok() {
            self.grown.store(next, Ordering::Relaxed);
            self.shared.spill.restart_count();
        }
    }

    /// Gives the memory back once no transaction is open any more.
    pub(crate) fn rest(&self) {
        if self.grown.load(Ordering::Relaxed) == 0 && !self.refused.load(Ordering::Relaxed) {
            return;
        }
        let Some(connection) = self.connection.upgrade() else {
            return;
        };
        if !connection.get_auto_commit() {
            return;
        }
        let wanted = wanted(&connection);
        if connection
            .get_pager()
            .change_page_cache_size(wanted)
            .is_ok()
        {
            self.grown.store(0, Ordering::Relaxed);
            self.refused.store(false, Ordering::Relaxed);
            self.shared.spill.forget();
        }
    }

    #[cfg(test)]
    pub(crate) fn pages(&self) -> usize {
        let wanted = self
            .connection
            .upgrade()
            .map_or(0, |connection| wanted(&connection));
        self.grown.load(Ordering::Relaxed).max(wanted)
    }

    #[cfg(test)]
    pub(crate) fn set_bound(&self, bytes: usize) {
        self.bound.store(bytes, Ordering::Relaxed);
    }
}

/// The error of a transaction that has outgrown the cache, with a size in pages and that of a page.
fn too_large(pages: usize, page: usize) -> String {
    let size = pages as u64 * page as u64 / 1024;
    format!(
        "the transaction is too large for a page cache of {} MB: it changes the same pages again and again, and would write \
         each of them to the disk every time. Change the table in several transactions; or set `PRAGMA cache_size = -{}` (or \
         more), if there is enough memory: about 2.5 times what the transaction changes",
        size / 1024,
        size * 2
    )
}

/// The size that the user has set, in pages, as the engine reads it.
fn wanted(connection: &Connection) -> usize {
    match connection.get_cache_size() {
        // Also the value where nobody has set anything: then it means pages.
        -2000 => 2000,
        kib if kib < 0 => {
            let page = connection.get_page_size().get() as usize;
            (kib.unsigned_abs() as usize * 1024 / page).max(200)
        }
        pages => (pages as usize).max(200),
    }
}
