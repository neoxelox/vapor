//! Folders that got another name or another place in the cloud while
//! work runs under them on this device.
//!
//! Two moments need care. Before the changes feed reports the rename,
//! a write under the old path finds no folder there, and a provider
//! that made the folder for it would put a second one in the cloud. So
//! a write names the folder that the sync index knows, the provider
//! refuses when that folder is gone, and the work under it waits for
//! what the feed says of it. After the report, this device cannot
//! rename the folder while a transfer runs under it. New work under the
//! old and the new path waits then, the transfer ends, and the folder
//! gets its new name in one step, with its index rows and the work that
//! waits.
//!
//! Each wait has an end. The first one ends when the feed says what
//! became of the folder, or with a read of the feed that began
//! [`LONGEST`] or more after the wait and that ended with no error,
//! also one that names nothing about the folder. An answer that asks
//! for a scan of every folder (the feed lost its place, or a new
//! baseline) does not end the wait: that scan does. A scan that
//! compared the folder ends each wait that began before it, also when
//! the feed never answers: it listed the folder above it in the cloud
//! with no error, so it read the cloud itself. The second wait ends
//! with the rename, or [`LONGEST`] after the end of the work that ran
//! at the report. After an end with no rename, the two paths are worked
//! file by file.
//!
//! The records are in memory. After a start, a scan compares every
//! folder, and where the cloud has ids it pairs a folder that has
//! another name there. A write that runs before the scan gets to the
//! folder meets the same refusal and waits for that scan.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use vapor_providers::{RemoteChange, RemotePath};
use vapor_shared::SyncMode;
use vapor_shared::constants::engine;

use crate::event_intents::PendingIntentKind;
use crate::state_db::{DurableStateDb, StateDbError};

/// How long a wait for news lasts before a read of the feed that names
/// nothing can end it, and how long a rename waits after the end of the
/// work that ran at its report.
pub(crate) const LONGEST: Duration = Duration::from_secs(engine::RENAME_HALF_WAIT_MAX_SECONDS);

/// How long a look at the index stands for the folders that wait.
const INDEX_LOOKS_EVERY: Duration =
    Duration::from_secs(engine::RENAME_HALF_WAIT_LONGEST_DELAY_SECONDS);

/// How many folders the feed's word is kept for. Past it, the oldest
/// one goes, and a write under that folder can wait once for news that
/// came already.
const TOLD_KEPT: usize = 1_024;

/// Work that waits for its folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Hold {
    pub delay: Duration,
    pub reason: &'static str,
}

/// A rename of a folder in the cloud that this device makes when the
/// work under the folder ends.
#[derive(Clone, Debug)]
pub(crate) struct WaitingMove {
    pub from: PathBuf,
    pub to: PathBuf,
    /// The report of the rename, for the tries that follow.
    pub change: RemoteChange,
    pub reported: SystemTime,
    /// When a look first found no work from before the report.
    pub work_ended: Option<SystemTime>,
}

impl WaitingMove {
    /// Whether `path` is at or under one of the two paths.
    fn holds(&self, path: &Path) -> bool {
        path.starts_with(&self.from) || path.starts_with(&self.to)
    }

    /// Whether a change of the folder at `path` touches this rename: the
    /// path is at, under, or above one of the two.
    fn meets(&self, path: &Path) -> bool {
        self.holds(path) || self.from.starts_with(path) || self.to.starts_with(path)
    }
}

/// The waits of the work under folders that are not at their path in
/// the cloud. Paths are paths of this device.
#[derive(Debug, Default)]
pub struct FolderWaits {
    /// The folders that a write found gone, and of which the feed has
    /// said nothing since: when the first write found it.
    gone: BTreeMap<PathBuf, SystemTime>,
    /// The folders whose fate is settled: the feed named their removal
    /// or their rename, or the wait for it is over. A write makes such a
    /// folder, until the cloud is seen to have it again.
    told: BTreeMap<PathBuf, SystemTime>,
    /// The renames that wait, in the order of their reports.
    moves: Vec<WaitingMove>,
    /// When the last look read the index.
    index_looked_at: Option<SystemTime>,
    /// When the scan of every folder that runs began.
    scan_began: Option<SystemTime>,
}

impl FolderWaits {
    /// How long work of `kind` at `path` waits before it is looked at
    /// again, and why. `None` when it can go on. A comparison of a
    /// folder waits for a rename, and for no news: it is what finds a
    /// change that the feed did not report. A removal that the cloud
    /// asked for waits for no news either, because it is news. The
    /// removal of a folder above a rename waits for that rename: the
    /// files that the rename takes out of the folder are still in it. A
    /// file above the new path does not wait: it leaves first, because
    /// the cloud has a folder under its name now.
    pub(crate) fn hold(
        &self,
        path: &Path,
        kind: PendingIntentKind,
        now: SystemTime,
    ) -> Option<Hold> {
        let removes = kind == PendingIntentKind::ApplyRemoteDelete;
        if let Some(waiting) = self.moves.iter().find(|waiting| {
            waiting.holds(path)
                || (removes
                    && waiting.meets(path)
                    && std::fs::symlink_metadata(path).is_ok_and(|entry| entry.is_dir()))
        }) {
            return Some(Hold {
                delay: delay(waiting.reported, now),
                reason: if kind == PendingIntentKind::ReconcileSubtree {
                    engine::FOLDER_RENAME_WAITS_FOR_WORK_REASON
                } else {
                    engine::FOLDER_RENAME_WAIT_REASON
                },
            });
        }
        if removes || kind == PendingIntentKind::ReconcileSubtree {
            return None;
        }
        let since = path.ancestors().find_map(|folder| self.gone.get(folder))?;
        Some(Hold {
            delay: delay(*since, now),
            reason: engine::FOLDER_NEWS_WAIT_REASON,
        })
    }

    /// The folder above `path` that a write must not make: the deepest
    /// one that the sync index knows to be in the cloud. `None` when the
    /// write can make what is missing: the index knows no folder there,
    /// the feed said that the folder left, or the wait for that is over.
    ///
    /// Only `two-way` has such a folder. A `push-only` mirror gives the
    /// cloud the tree of this device, a folder that left included.
    pub(crate) fn folder_to_keep(
        &self,
        state_db: &DurableStateDb,
        local_root: &Path,
        sync_mode: SyncMode,
        path: &Path,
    ) -> Result<Option<RemotePath>, StateDbError> {
        if sync_mode != SyncMode::TwoWay {
            return Ok(None);
        }
        for folder in path
            .ancestors()
            .skip(1)
            .take_while(|folder| *folder != local_root && folder.starts_with(local_root))
        {
            if index_knows(state_db, folder)? {
                let told = folder
                    .ancestors()
                    .any(|above| self.told.contains_key(above));
                return Ok((!told)
                    .then(|| RemotePath::from_local(local_root, folder))
                    .flatten());
            }
        }
        Ok(None)
    }

    /// A write found that the cloud no longer has `folder`, the folder
    /// that it must not make. The work under it waits from the first
    /// such word.
    pub(crate) fn found_gone(&mut self, folder: &Path, now: SystemTime) {
        if self.gone.contains_key(folder) {
            return;
        }
        crate::logging::info(
            "A folder is no longer at its path in the cloud; the work under it waits for news of the folder",
            &[("folder", folder.display().to_string())],
        );
        self.gone.insert(folder.to_path_buf(), now);
    }

    /// The feed says that `folder` left its path, or the wait for that
    /// word is over: a write under it makes the folder.
    pub(crate) fn told(&mut self, folder: &Path, now: SystemTime) {
        self.gone.retain(|gone, _| !gone.starts_with(folder));
        if self.told.len() >= TOLD_KEPT
            && !self.told.contains_key(folder)
            && let Some(oldest) = self
                .told
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(folder, _)| folder.clone())
        {
            self.told.remove(&oldest);
        }
        self.told.insert(folder.to_path_buf(), now);
    }

    /// The cloud has an entry at `path`, so it has each folder above it.
    ///
    /// Returns the folders among them that had left their path before: the
    /// cloud has another folder there now ([`other_folders_are_there_now`]).
    #[must_use]
    pub(crate) fn seen(&mut self, path: &Path) -> Vec<PathBuf> {
        if self.gone.is_empty() && self.told.is_empty() {
            return Vec::new();
        }
        let mut made_again = Vec::new();
        for folder in path.ancestors() {
            self.gone.remove(folder);
            if self.told.remove(folder).is_some() {
                made_again.push(folder.to_path_buf());
            }
        }
        made_again
    }

    /// The cloud had an entry at `path` at `when` or later. A folder that
    /// left its path after `when` can have left after that look too.
    ///
    /// Returns what [`Self::seen`] does.
    #[must_use]
    pub(crate) fn seen_since(&mut self, path: &Path, when: SystemTime) -> Vec<PathBuf> {
        let mut made_again = Vec::new();
        for folder in path.ancestors() {
            let before = |record: &BTreeMap<PathBuf, SystemTime>| {
                record.get(folder).is_some_and(|at| *at <= when)
            };
            if before(&self.gone) {
                self.gone.remove(folder);
            }
            if before(&self.told) {
                self.told.remove(folder);
                made_again.push(folder.to_path_buf());
            }
        }
        made_again
    }

    /// The folder at `folder` has another path on this device now: the
    /// index and the work that waited are there.
    pub(crate) fn left(&mut self, folder: &Path) {
        self.gone.retain(|gone, _| !gone.starts_with(folder));
    }

    /// Ends the waits for news that are over, and returns their folders.
    /// `feed_read` is when the last read of the feed began that answered
    /// for every change before it. One that began [`LONGEST`] or more
    /// after a wait ends that wait, whatever it names. A feed that does
    /// not answer ends none.
    ///
    /// A folder that the index no longer knows waits for nothing. That
    /// look reads the index for each folder, so it is made once in
    /// [`INDEX_LOOKS_EVERY`].
    pub(crate) fn end_old_waits(
        &mut self,
        state_db: &DurableStateDb,
        feed_read: Option<SystemTime>,
        now: SystemTime,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        // A time past now is from before the clock went back.
        let feed_read = feed_read.filter(|began| *began <= now);
        if self.gone.is_empty() {
            return Ok(Vec::new());
        }
        let looks_at_the_index = self.index_looked_at.is_none_or(|looked| {
            now.duration_since(looked)
                .map_or(true, |age| age >= INDEX_LOOKS_EVERY)
        });
        if looks_at_the_index {
            self.index_looked_at = Some(now);
        }
        let mut over = Vec::new();
        for (folder, since) in &mut self.gone {
            // After a clock that went back, the wait counts from now.
            *since = (*since).min(now);
            let no_news = feed_read
                .and_then(|began| began.duration_since(*since).ok())
                .is_some_and(|after| after >= LONGEST);
            if no_news {
                crate::logging::info(
                    "The feed said nothing of a folder that left its path in the cloud; the work under it goes on file by file",
                    &[("folder", folder.display().to_string())],
                );
            }
            if no_news || (looks_at_the_index && !index_knows(state_db, folder)?) {
                over.push(folder.clone());
            }
        }
        for folder in &over {
            self.told(folder, now);
        }
        Ok(over)
    }

    /// A scan of every folder begins.
    pub(crate) fn scan_begins(&mut self, now: SystemTime) {
        self.scan_began = Some(now);
    }

    /// The scan that began last ended. It read the cloud itself: a folder
    /// that it found at its path or under another one waits no more by
    /// now. So it ends the other waits for news that began before it,
    /// also when the feed never answers. Returns their folders. A folder
    /// at or under one of `not_compared` waits on: the scan did not look
    /// at it. A folder that went into one of them in the cloud does not:
    /// the scan did not find it, and this wait needs an end.
    pub(crate) fn scan_ended(&mut self, not_compared: &[PathBuf], now: SystemTime) -> Vec<PathBuf> {
        let Some(began) = self.scan_began.take() else {
            return Vec::new();
        };
        let over: Vec<PathBuf> = self
            .gone
            .iter()
            .filter(|(folder, since)| {
                **since <= began && !not_compared.iter().any(|left| folder.starts_with(left))
            })
            .map(|(folder, _)| folder.clone())
            .collect();
        for folder in &over {
            self.told(folder, now);
        }
        over
    }

    /// Whether a rename that the cloud made of a folder waits already
    /// and touches `from` or `to`. A report that does is made after the
    /// one that waits, in the order of the feed.
    pub(crate) fn a_move_meets(&self, from: &Path, to: &Path) -> bool {
        self.moves
            .iter()
            .any(|waiting| waiting.meets(from) || waiting.meets(to))
    }

    /// The rename `waiting` waits on, after the ones that wait already.
    pub(crate) fn keep(&mut self, waiting: WaitingMove) {
        self.moves.push(waiting);
    }

    /// The two paths of each rename that waits.
    pub(crate) fn places(&self) -> Vec<[PathBuf; 2]> {
        self.moves
            .iter()
            .map(|waiting| [waiting.from.clone(), waiting.to.clone()])
            .collect()
    }

    /// Takes the renames that wait, for one look at each.
    pub(crate) fn take_moves(&mut self) -> std::collections::VecDeque<WaitingMove> {
        std::mem::take(&mut self.moves).into()
    }

    /// Puts back the renames that a look did not get to.
    pub(crate) fn put_back(&mut self, rest: impl IntoIterator<Item = WaitingMove>) {
        self.moves.extend(rest);
    }

    /// Whether nothing waits here.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.gone.is_empty() && self.moves.is_empty()
    }
}

/// Records a rename that waits for the work under its folder, and
/// queues the comparison that follows it. The row of that comparison
/// says in the status that the folder waits. Returns how many rows it
/// added to the queue.
pub(crate) fn wait_for_the_work(
    state_db: &mut DurableStateDb,
    waits: &mut FolderWaits,
    waiting: WaitingMove,
    now: SystemTime,
) -> Result<usize, StateDbError> {
    crate::logging::info(
        "A folder got another name or place in the cloud; its rename on this device waits for the work under it",
        &[
            ("from", waiting.from.display().to_string()),
            ("to", waiting.to.display().to_string()),
        ],
    );
    let queued = state_db.enqueue_intents_coalesced(
        &[(waiting.to.clone(), PendingIntentKind::ReconcileSubtree, now)],
        crate::safeguards::IntentSource::Fresh,
    )?;
    // The feed said what became of the folder.
    waits.left(&waiting.from);
    waits.keep(waiting);
    Ok(queued)
}

/// The cloud has another folder at each path of `made_again`: the feed said
/// that the one that the index knew left the path, and something made one
/// there since. The id that the index holds for the path is the one of the
/// folder that left. A scan that finds that folder at its new place asks the
/// index for the id, and would take the folder that this device has at the
/// old path for it. So the path gets the id that `named` has for it, from an
/// upload that went through the folder, with what told the folder that the
/// file went up from. With none there it gets no id: the next scan that sees
/// the folder on both sides writes it.
pub(crate) fn other_folders_are_there_now(
    state_db: &mut DurableStateDb,
    made_again: &[PathBuf],
    named: &[(PathBuf, &str, Option<String>)],
    now: SystemTime,
) -> Result<(), StateDbError> {
    for folder in made_again {
        match named.iter().find(|(path, ..)| path == folder) {
            Some((_, id, folder_here)) => {
                state_db.record_synced_folder_as(folder, id, folder_here.clone(), now)?;
            }
            None => state_db.forget_synced_folder_id(folder, now)?,
        }
    }
    Ok(())
}

/// Whether the index knows that the cloud had `folder`: a scan recorded
/// its id, or a file synced under it.
pub(crate) fn index_knows(state_db: &DurableStateDb, folder: &Path) -> Result<bool, StateDbError> {
    Ok(state_db.synced_folder_id(folder)?.is_some()
        || state_db.sync_index_has_unhidden_rows_under(folder)?)
}

/// The delay of a wait that began at `since`: its age, from the settle
/// window up to the longest delay. What ends a wait wakes its work.
fn delay(since: SystemTime, now: SystemTime) -> Duration {
    now.duration_since(since).unwrap_or_default().clamp(
        Duration::from_secs(engine::MOVE_SETTLE_DELAY_SECONDS),
        Duration::from_secs(engine::RENAME_HALF_WAIT_LONGEST_DELAY_SECONDS),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    const UPLOAD: PendingIntentKind = PendingIntentKind::Upload;

    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        state_db: DurableStateDb,
        waits: FolderWaits,
    }

    impl Fixture {
        /// An index that knows the folders `docs` and `docs/deep`.
        fn new() -> Self {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let root = temp.path().join("sync");
            let mut state_db =
                DurableStateDb::open(temp.path().join("vapor.sqlite")).expect("state db");
            for (folder, id) in [
                (root.join("docs"), "id-docs"),
                (root.join("docs").join("deep"), "id-deep"),
            ] {
                state_db
                    .record_synced_folder(&folder, id, at(0))
                    .expect("record");
            }
            Self {
                _temp: temp,
                root,
                state_db,
                waits: FolderWaits::default(),
            }
        }

        fn docs(&self) -> PathBuf {
            self.root.join("docs")
        }

        fn kept_above(&self, path: &Path, sync_mode: SyncMode) -> Option<String> {
            self.waits
                .folder_to_keep(&self.state_db, &self.root, sync_mode, path)
                .expect("read")
                .map(|folder| folder.as_str().to_string())
        }

        fn ended(&mut self, feed_read: Option<SystemTime>, now: SystemTime) -> Vec<PathBuf> {
            self.waits
                .end_old_waits(&self.state_db, feed_read, now)
                .expect("end")
        }
    }

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_000_000 + seconds)
    }

    #[test]
    fn a_write_keeps_the_deepest_folder_that_the_index_knows_and_only_in_two_way() {
        let fixture = Fixture::new();
        let new_below = fixture.docs().join("deep").join("new").join("a.txt");
        assert_eq!(
            fixture.kept_above(&new_below, SyncMode::TwoWay).as_deref(),
            Some("docs/deep")
        );
        assert_eq!(
            fixture
                .kept_above(&fixture.docs().join("a.txt"), SyncMode::TwoWay)
                .as_deref(),
            Some("docs")
        );
        for other in [fixture.root.join("a.txt"), fixture.docs()] {
            assert_eq!(fixture.kept_above(&other, SyncMode::TwoWay), None);
        }
        for mirror in [SyncMode::PullOnly, SyncMode::PushOnly] {
            assert_eq!(fixture.kept_above(&new_below, mirror), None, "{mirror:?}");
        }
    }

    #[test]
    fn work_under_a_folder_that_left_waits_until_the_feed_names_the_folder() {
        let mut fixture = Fixture::new();
        let save = fixture.docs().join("a.txt");
        fixture.waits.found_gone(&fixture.docs(), at(0));

        let hold = fixture.waits.hold(&save, UPLOAD, at(1)).expect("it waits");
        assert_eq!(hold.reason, engine::FOLDER_NEWS_WAIT_REASON);
        // What brings the news waits for none.
        for kind in [
            PendingIntentKind::ReconcileSubtree,
            PendingIntentKind::ApplyRemoteDelete,
        ] {
            assert_eq!(fixture.waits.hold(&save, kind, at(1)), None, "{kind:?}");
        }
        assert_eq!(
            fixture
                .waits
                .hold(&fixture.root.join("docs.txt"), UPLOAD, at(1)),
            None
        );

        // The removal of a folder above says it too.
        fixture.waits.told(&fixture.docs(), at(2));
        assert_eq!(fixture.waits.hold(&save, UPLOAD, at(2)), None);
        let deep = fixture.docs().join("deep").join("b.txt");
        assert_eq!(fixture.kept_above(&deep, SyncMode::TwoWay), None);

        // The cloud has the folder again, so a write makes none.
        let _ = fixture.waits.seen(&save);
        assert_eq!(
            fixture.kept_above(&save, SyncMode::TwoWay).as_deref(),
            Some("docs")
        );
    }

    #[test]
    fn a_wait_for_news_ends_with_a_read_that_began_after_its_longest_time() {
        let mut fixture = Fixture::new();
        let save = fixture.docs().join("a.txt");
        fixture.waits.found_gone(&fixture.docs(), at(0));
        // Another write under the folder does not start the time again.
        fixture.waits.found_gone(&fixture.docs(), at(100));
        let longest = LONGEST.as_secs();

        // No read, a read from too early, and one from before the clock
        // went back, however long the wait is.
        for read in [None, Some(at(longest - 1)), Some(at(longest * 11))] {
            assert!(fixture.ended(read, at(longest * 10)).is_empty());
        }
        assert!(
            fixture
                .waits
                .hold(&save, UPLOAD, at(longest * 10))
                .is_some()
        );
        assert_eq!(
            fixture.ended(Some(at(longest)), at(longest * 10)),
            [fixture.docs()]
        );
        assert_eq!(fixture.waits.hold(&save, UPLOAD, at(longest * 10)), None);
        assert_eq!(fixture.kept_above(&save, SyncMode::TwoWay), None);
        assert!(fixture.waits.is_empty());
    }

    #[test]
    fn a_scan_ends_the_waits_that_began_before_it_for_the_folders_that_it_compared() {
        let mut fixture = Fixture::new();
        let (docs, other) = (fixture.docs(), fixture.root.join("other"));
        fixture.waits.found_gone(&docs, at(0));
        fixture.waits.found_gone(&other.join("deep"), at(1));
        fixture.waits.scan_begins(at(1));
        fixture.waits.found_gone(&fixture.root.join("late"), at(2));
        assert_eq!(
            fixture
                .waits
                .scan_ended(std::slice::from_ref(&other), at(3)),
            [docs]
        );
        // The scan said all that it had to say.
        assert!(fixture.waits.scan_ended(&[], at(4)).is_empty());
        fixture.waits.scan_begins(at(5));
        assert_eq!(fixture.waits.scan_ended(&[], at(6)).len(), 2);
        assert!(fixture.waits.is_empty());
    }

    #[test]
    fn a_look_from_before_a_folder_left_does_not_say_that_it_is_back() {
        let mut fixture = Fixture::new();
        let save = fixture.docs().join("a.txt");
        fixture.waits.told(&fixture.docs(), at(10));
        let _ = fixture.waits.seen_since(&save, at(9));
        assert_eq!(fixture.kept_above(&save, SyncMode::TwoWay), None);
        let _ = fixture.waits.seen_since(&save, at(10));
        assert_eq!(
            fixture.kept_above(&save, SyncMode::TwoWay).as_deref(),
            Some("docs")
        );
    }

    #[test]
    fn a_wait_ends_when_the_index_no_longer_knows_the_folder() {
        let mut fixture = Fixture::new();
        fixture.waits.found_gone(&fixture.docs(), at(0));
        assert!(fixture.ended(None, at(0)).is_empty());
        fixture
            .state_db
            .remove_sync_index_tree(&fixture.docs())
            .expect("forget");
        // The index is not read at each look.
        let next = INDEX_LOOKS_EVERY.as_secs();
        assert!(fixture.ended(None, at(next - 1)).is_empty());
        assert_eq!(fixture.ended(None, at(next)), [fixture.docs()]);
    }

    #[test]
    fn both_paths_of_a_waiting_rename_hold_every_kind_of_work() {
        let mut fixture = Fixture::new();
        let (from, to) = (fixture.docs(), fixture.root.join("papers"));
        let change = RemoteChange {
            path: RemotePath::new("papers").expect("path"),
            kind: vapor_providers::RemoteChangeKind::Moved {
                from: RemotePath::new("docs").expect("path"),
                entry_kind: vapor_providers::RemoteEntryKind::Directory,
            },
            observed_at: at(0),
            op_id: None,
            content_hash: None,
            size_bytes: None,
            modified_at: None,
            id: Some("id".to_string()),
            changed_at: None,
        };
        let waiting = WaitingMove {
            from: from.clone(),
            to: to.clone(),
            change,
            reported: at(0),
            work_ended: None,
        };
        let queued = wait_for_the_work(&mut fixture.state_db, &mut fixture.waits, waiting, at(0))
            .expect("keep");
        assert_eq!(queued, 1, "the comparison of the new folder is queued");

        for (path, kind, reason) in [
            (from.join("a"), UPLOAD, engine::FOLDER_RENAME_WAIT_REASON),
            (
                to.join("a"),
                PendingIntentKind::ApplyRemoteDelete,
                engine::FOLDER_RENAME_WAIT_REASON,
            ),
            (
                to.clone(),
                PendingIntentKind::ReconcileSubtree,
                engine::FOLDER_RENAME_WAITS_FOR_WORK_REASON,
            ),
        ] {
            let hold = fixture.waits.hold(&path, kind, at(1)).expect("it waits");
            assert_eq!(hold.reason, reason, "{kind:?}");
        }
        let other = fixture.root.join("other");
        assert_eq!(fixture.waits.hold(&other, UPLOAD, at(1)), None);
        // The removal of the folder above would take the files that the
        // rename takes out of it. Other work there goes on.
        // A file there holds the name of the folder, and leaves first.
        let root = fixture.root.clone();
        let removal = PendingIntentKind::ApplyRemoteDelete;
        std::fs::write(&root, b"a file").expect("a file");
        assert_eq!(fixture.waits.hold(&root, removal, at(1)), None);
        std::fs::remove_file(&root).expect("remove");
        std::fs::create_dir(&root).expect("a folder");
        assert!(fixture.waits.hold(&root, removal, at(1)).is_some());
        assert_eq!(fixture.waits.hold(&root, UPLOAD, at(1)), None);
        // A later rename that touches one of the two goes after it.
        assert!(fixture.waits.a_move_meets(&to, &other));
        assert!(fixture.waits.a_move_meets(&other, &from.join("deep")));
        assert!(
            !fixture
                .waits
                .a_move_meets(&other, &fixture.root.join("else"))
        );
    }
}
