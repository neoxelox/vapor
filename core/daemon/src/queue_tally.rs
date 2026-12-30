//! What came into the queue, and how large its files are.
//!
//! The queue table holds neither. A row that leaves it is gone, and no
//! row has a size. Counters of SQLite (triggers) made each enqueue 15 %
//! slower, measured with 100 000 rows, so the count lives here: rows come
//! in at one place of the code, and what still waits is one query.
//!
//! Rows leave the table at many places, some of them many at a time. So the
//! count of the rows is here too. When the table has another number, rows
//! went that nobody told of, and the ones that are there say what to keep.
//!
//! A scan can queue a file that runs one more time, in a row of its own.
//! That is no other file, so the row counts nowhere until it runs itself. Its
//! size goes to the row that runs when that one has none.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::event_intents::PendingIntentKind;

#[derive(Debug, Default)]
pub(crate) struct QueueTally {
    /// Every file that came in since the open.
    files: u64,
    /// The rows of the table, scans included.
    rows: u64,
    /// The bytes that a queued transfer moves, by the id of its row.
    sizes: HashMap<i64, u64>,
    bytes: u64,
    /// The sizes that a caller knows of what it is about to queue.
    offered: HashMap<PathBuf, u64>,
    /// The files that run, each with its rows: a second one is tried now
    /// and then, and waits again while the first runs.
    running: HashMap<PathBuf, Vec<(i64, PendingIntentKind)>>,
    /// The rows whose last try failed. Their size does not count until a
    /// transfer begins: nobody knows whether one ever will.
    failed: HashSet<i64>,
}

impl QueueTally {
    /// What waited at the open came in too.
    pub fn starting_with(files: u64, rows: u64) -> Self {
        Self {
            files,
            rows,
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
        self.rows += u64::from(is_new);
        if kind == PendingIntentKind::ReconcileSubtree {
            return;
        }
        let running = self.running.get(path);
        self.files += u64::from(is_new && running.is_none());
        if !moves_bytes(kind) {
            return;
        }
        // After a start of the daemon a file can run before the scan finds
        // it, and only the scan knows its size.
        let transfers: Vec<i64> = (running.into_iter().flatten())
            .filter(|(_, kind)| moves_bytes(*kind))
            .map(|(row, _)| *row)
            .collect();
        match transfers.first() {
            None => self.take_size(id, path),
            Some(first) if !transfers.iter().any(|row| self.sizes.contains_key(row)) => {
                self.take_size(*first, path);
            }
            Some(_) => {}
        }
    }

    /// Gives a row the size that is offered for its file.
    fn take_size(&mut self, id: i64, path: &Path) {
        if !self.failed.contains(&id)
            && let Some(size) = self.offered.get(path).copied()
        {
            let before = self.sizes.insert(id, size).unwrap_or(0);
            self.bytes = self.bytes - before + size;
        }
    }

    /// The row was leased.
    pub fn runs(&mut self, id: i64, kind: PendingIntentKind, path: &Path) {
        if kind != PendingIntentKind::ReconcileSubtree {
            let rows = self.running.entry(path.to_path_buf()).or_default();
            rows.push((id, kind));
        }
    }

    /// Only these rows run now: the others wait again, or are gone.
    pub fn only_these_run(&mut self, rows: &HashSet<i64>) {
        self.keep_running(|id| rows.contains(&id));
    }

    pub fn went(&mut self, id: i64) {
        self.rows = self.rows.saturating_sub(1);
        self.keep_running(|running| running != id);
        self.failed.remove(&id);
        self.drop_size(id);
    }

    /// The row went, and `to` carries on with its work.
    pub fn handed_over(&mut self, id: i64, to: i64) {
        let size = self.sizes.get(&id).copied();
        self.went(id);
        if let Some(size) = size
            && !self.failed.contains(&to)
            && !self.sizes.contains_key(&to)
        {
            self.sizes.insert(to, size);
            self.bytes += size;
        }
    }

    pub fn all_went(&mut self, ids: impl IntoIterator<Item = i64>) {
        for id in ids {
            self.went(id);
        }
    }

    /// The try of a row failed, and it waits for the next one.
    pub fn failed(&mut self, id: i64) {
        self.failed.insert(id);
        self.drop_size(id);
    }

    fn drop_size(&mut self, id: i64) {
        if let Some(size) = self.sizes.remove(&id) {
            self.bytes -= size;
        }
    }

    fn keep_running(&mut self, stays: impl Fn(i64) -> bool) {
        self.running.retain(|_, rows| {
            rows.retain(|(id, _)| stays(*id));
            !rows.is_empty()
        });
    }

    /// The table has another number of rows than came and went here.
    pub fn misses_rows(&self, rows: u64) -> bool {
        self.rows != rows
    }

    pub fn keep_only(&mut self, rows: &HashSet<i64>) {
        self.rows = rows.len() as u64;
        self.sizes.retain(|id, _| rows.contains(id));
        self.failed.retain(|id| rows.contains(id));
        self.bytes = self.sizes.values().sum();
    }
}

/// A removal moves none. The size that a scan offers for its path is the one of
/// a file that is there again.
fn moves_bytes(kind: PendingIntentKind) -> bool {
    use PendingIntentKind::{ApplyRemoteDelete, Delete, ReconcileSubtree};
    !matches!(kind, Delete | ApplyRemoteDelete | ReconcileSubtree)
}

/// The queue of a profile at one moment.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QueueCount {
    /// Every file that came in since the daemon opened the database, those
    /// that waited then included. It only grows.
    pub files: u64,
    /// The files that wait or run. One that runs and waits again is one.
    pub waiting: u64,
    /// The files of them that cannot sync for now, also while Vapor tries one
    /// of them again.
    pub blocked: u64,
    /// The scans of folders that run or are due, and are not blocked.
    pub scans: u64,
    /// The bytes of the files whose size is known and whose last try did not
    /// fail.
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
