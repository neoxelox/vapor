//! What came into the queue, and how large its files are.
//!
//! The queue table holds neither. A row that leaves it is gone, and no
//! row has a size. Counters of SQLite (triggers) made each enqueue 15 %
//! slower, measured with 100 000 rows, so the count lives here: rows come
//! in at one place of the code, and what still waits is one query.
//!
//! Rows leave the table at many places, some of them many at a time. A
//! size whose row went that way stays here until [`QueueTally::has_strays`]
//! sees it, and the rows that are there then say which sizes to keep.
//!
//! A scan can queue a file that runs one more time, in a row of its own.
//! That is no other file, so the row counts nowhere until it runs itself.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::event_intents::PendingIntentKind;

#[derive(Debug, Default)]
pub(crate) struct QueueTally {
    /// Every file that came in since the open.
    files: u64,
    /// The bytes that a queued transfer moves, by the id of its row.
    sizes: HashMap<i64, u64>,
    bytes: u64,
    /// The sizes that a caller knows of what it is about to queue.
    offered: HashMap<PathBuf, u64>,
    /// The files that run, each with its rows: a second one is tried now
    /// and then, and waits again while the first runs.
    running: HashMap<PathBuf, Vec<i64>>,
}

impl QueueTally {
    /// What waited at the open came in too.
    pub fn starting_with(waiting: u64) -> Self {
        Self {
            files: waiting,
            ..Self::default()
        }
    }

    pub fn files(&self) -> u64 {
        self.files
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn size_of(&self, id: i64) -> u64 {
        self.sizes.get(&id).copied().unwrap_or(0)
    }

    pub fn offer(&mut self, sizes: impl IntoIterator<Item = (PathBuf, u64)>) {
        self.offered.extend(sizes);
    }

    /// The caller queued what it had.
    pub fn end_the_offer(&mut self) {
        self.offered.clear();
    }

    /// A row came in for `path`, or one that waits there was asked for
    /// again: its size is the one that is offered now.
    pub fn came(&mut self, id: i64, kind: PendingIntentKind, path: &Path, is_new: bool) {
        if kind == PendingIntentKind::ReconcileSubtree || self.running.contains_key(path) {
            return;
        }
        self.files += u64::from(is_new);
        if let Some(size) = self.offered.get(path).copied() {
            let before = self.sizes.insert(id, size).unwrap_or(0);
            self.bytes = self.bytes - before + size;
        }
    }

    /// The row was leased.
    pub fn runs(&mut self, id: i64, kind: PendingIntentKind, path: &Path) {
        if kind != PendingIntentKind::ReconcileSubtree {
            self.running.entry(path.to_path_buf()).or_default().push(id);
        }
    }

    /// Only these rows run now: the others wait again, or are gone.
    pub fn only_these_run(&mut self, rows: &HashSet<i64>) {
        self.keep_running(|id| rows.contains(&id));
    }

    pub fn went(&mut self, id: i64) {
        self.keep_running(|running| running != id);
        if let Some(size) = self.sizes.remove(&id) {
            self.bytes -= size;
        }
    }

    fn keep_running(&mut self, stays: impl Fn(i64) -> bool) {
        self.running.retain(|_, rows| {
            rows.retain(|id| stays(*id));
            !rows.is_empty()
        });
    }

    /// There are more sizes than rows that wait.
    pub fn has_strays(&self, waiting: u64) -> bool {
        self.sizes.len() as u64 > waiting
    }

    pub fn keep_only(&mut self, rows: &HashSet<i64>) {
        self.sizes.retain(|id, _| rows.contains(id));
        self.bytes = self.sizes.values().sum();
    }
}

/// The queue of a profile at one moment.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QueueCount {
    /// Every file that came in since the daemon opened the database, those
    /// that waited then included. It only grows.
    pub files: u64,
    /// The files that wait or run. One that runs and waits again is one.
    pub waiting: u64,
    /// The files of them that cannot sync for now.
    pub blocked: u64,
    /// The scans of folders that wait or run and are not blocked.
    pub scans: u64,
    /// The bytes of them, where the size is known.
    pub bytes: u64,
}

/// How far the first sync of a profile is, from one look at the database.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FirstSyncCount {
    /// The files with a row in the sync index.
    pub synced: u64,
    /// The files that wait or run and have none. One that synced and changed
    /// again is not one of them.
    pub waiting: u64,
}
