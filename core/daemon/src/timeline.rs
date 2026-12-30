//! Bounded in-memory daemon activity timeline.
//!
//! One buffer serves the whole daemon. Every profile runtime appends to
//! it, and the IPC `Timeline` endpoint reads a snapshot. It holds two
//! kinds of entries, each in lists of its own:
//!
//! - the events: state transitions, conflicts, terminal failures, whole
//!   scans, and what happens to the changes feed;
//! - the synced files: one row for each file that synced, in one list
//!   per profile.
//!
//! The `timelineLimit` config key bounds each list by itself, and a full
//! list drops its oldest entries. So a sync of many files never pushes a
//! conflict out, and a busy profile never pushes out the files of
//! another one. One counter numbers all the entries, so the lists read
//! as one by their sequence.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use vapor_shared::constants;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TimelineEventRecord {
    /// Monotonic per-buffer sequence, shared with the file rows.
    pub sequence: u64,
    pub timestamp: SystemTime,
    /// Stable machine-readable kind, one of `constants::timeline::KIND_*`.
    pub kind: String,
    pub profile_id: String,
    pub message: String,
    /// The file that `message` names, in the form of a row's path. A
    /// sentence does not say where a name with spaces ends.
    pub path: Option<Arc<str>>,
}

/// The side that the sync of a file changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileDirection {
    /// This device changed the cloud.
    Up,
    /// The cloud changed this device.
    Down,
}

impl FileDirection {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Up => constants::timeline::DIRECTION_UP,
            Self::Down => constants::timeline::DIRECTION_DOWN,
        }
    }
}

/// What the sync of a file did on the side that it changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileAction {
    Added,
    Changed,
    Moved,
    Removed,
}

impl FileAction {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Added => constants::timeline::ACTION_ADDED,
            Self::Changed => constants::timeline::ACTION_CHANGED,
            Self::Moved => constants::timeline::ACTION_MOVED,
            Self::Removed => constants::timeline::ACTION_REMOVED,
        }
    }
}

/// Why a file that has the name of another one left the cloud.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Twin {
    /// The two held the same, and nobody was asked.
    Equal,
    /// The user chose the other one.
    Other,
}

impl Twin {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Equal => constants::timeline::TWIN_EQUAL,
            Self::Other => constants::timeline::TWIN_OTHER,
        }
    }
}

/// One file that synced, as the work that carried it reports it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncedFile {
    pub path: PathBuf,
    /// Where a moved entry was before.
    pub old_path: Option<PathBuf>,
    pub direction: FileDirection,
    pub action: FileAction,
    pub size_bytes: Option<u64>,
    /// The entry is a folder, carried as one: a rename, or a removal by
    /// a mirror.
    pub is_folder: bool,
    /// Why, where the user did not ask for it at this path: the cause of
    /// a removal, or that a mirror put a file back.
    pub cause: Option<&'static str>,
    /// When the content that went to the cloud was written here, by the
    /// clock of the file system. `None` where nothing says so.
    pub changed_at: Option<SystemTime>,
    /// Another file with the name of `path` was removed, and the one at
    /// `path` stays.
    pub twin: Option<Twin>,
}

impl SyncedFile {
    /// A file whose content went to the side that `direction` names.
    pub fn transferred(
        path: &Path,
        direction: FileDirection,
        action: FileAction,
        size_bytes: u64,
    ) -> Self {
        Self {
            path: path.to_path_buf(),
            old_path: None,
            direction,
            action,
            size_bytes: Some(size_bytes),
            is_folder: false,
            cause: None,
            changed_at: None,
            twin: None,
        }
    }

    /// A file or a folder that took another name or place.
    pub fn moved(old_path: &Path, path: &Path, direction: FileDirection, is_folder: bool) -> Self {
        Self {
            path: path.to_path_buf(),
            old_path: Some(old_path.to_path_buf()),
            direction,
            action: FileAction::Moved,
            size_bytes: None,
            is_folder,
            cause: None,
            changed_at: None,
            twin: None,
        }
    }

    pub fn removed(path: &Path, direction: FileDirection, cause: &'static str) -> Self {
        Self {
            path: path.to_path_buf(),
            old_path: None,
            direction,
            action: FileAction::Removed,
            size_bytes: None,
            is_folder: false,
            cause: Some(cause),
            changed_at: None,
            twin: None,
        }
    }

    /// A file of the cloud that had the name of `path`, next to the one
    /// that stays there.
    pub fn twin(path: &Path, twin: Twin) -> Self {
        let cause = match twin {
            Twin::Equal => "it was equal to the one that stays",
            Twin::Other => "you chose the one that stays",
        };
        Self {
            twin: Some(twin),
            ..Self::removed(path, FileDirection::Up, cause)
        }
    }

    pub fn changed_at(mut self, changed_at: Option<SystemTime>) -> Self {
        self.changed_at = changed_at;
        self
    }

    pub fn because(mut self, cause: Option<&'static str>) -> Self {
        self.cause = cause;
        self
    }

    pub fn as_folder(mut self, is_folder: bool) -> Self {
        self.is_folder = is_folder;
        self
    }
}

/// One row of a profile's list of synced files. The paths are relative
/// to the local root, with `/` between the names on every OS, and shared:
/// a snapshot copies no text under the lock.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileRecord {
    pub sequence: u64,
    pub timestamp: SystemTime,
    pub path: Arc<str>,
    pub old_path: Option<Arc<str>>,
    pub direction: FileDirection,
    pub action: FileAction,
    pub size_bytes: Option<u64>,
    pub is_folder: bool,
    pub cause: Option<&'static str>,
    pub twin: Option<Twin>,
}

impl FileRecord {
    /// The row as a sentence, for a reader that shows the text only.
    pub fn message(&self) -> String {
        let path = &self.path;
        let side = match self.direction {
            FileDirection::Up => "the cloud",
            FileDirection::Down => "this device",
        };
        let done = match (self.action, &self.old_path) {
            (FileAction::Moved, Some(old_path)) => {
                let verb = if folder_of(old_path) == folder_of(path) {
                    "renamed"
                } else {
                    "moved"
                };
                let on = match self.direction {
                    FileDirection::Up => "in",
                    FileDirection::Down => "on",
                };
                format!("{verb} {old_path} to {path} {on} {side}")
            }
            (FileAction::Removed, _) if self.twin.is_some() => {
                format!("moved another {path} to the trash of {side}")
            }
            (FileAction::Removed, _) => format!("removed {path} from {side}"),
            _ => match self.direction {
                FileDirection::Up => format!("uploaded {path}"),
                FileDirection::Down => format!("downloaded {path}"),
            },
        };
        match self.cause {
            Some(cause) => format!("{done}: {cause}"),
            None => done,
        }
    }
}

/// The folder part of a path of a row; empty for a name in the root.
fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// The synced files of one profile, as a snapshot gives them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfileFiles {
    pub profile_id: String,
    /// Oldest first.
    pub rows: Vec<FileRecord>,
    /// Every row that this list took since the daemon started, the rows
    /// that fell off included.
    pub recorded: u64,
    /// The rows that the list holds and that the reader has already.
    pub known: u64,
}

/// What the buffer holds, read at one moment.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TimelineSnapshot {
    /// Oldest first.
    pub events: Vec<TimelineEventRecord>,
    /// Every event that each profile id gave since the daemon started,
    /// the events that fell off included.
    pub events_recorded: BTreeMap<String, u64>,
    /// The events that the buffer holds and that the reader has already,
    /// by profile id.
    pub events_known: BTreeMap<String, u64>,
    pub files: Vec<ProfileFiles>,
    /// Names the end of this snapshot, for the next read.
    pub cursor: String,
    /// The entries are those after the cursor of the reader, with none
    /// missing between the two. Otherwise they are everything.
    pub continues: bool,
}

#[derive(Debug, Default)]
struct FileList {
    rows: VecDeque<FileRecord>,
    recorded: u64,
}

#[derive(Debug)]
struct TimelineInner {
    events: VecDeque<TimelineEventRecord>,
    /// The events that each profile id gave, by profile id.
    events_recorded: BTreeMap<String, u64>,
    /// The synced files, by profile id.
    files: BTreeMap<String, FileList>,
    next_sequence: u64,
    /// Tells this run of the daemon from another one, whose entries have
    /// the same sequences: when it started, in milliseconds.
    run: u128,
    /// The configured size of each list.
    limit: usize,
    /// Memory is short: each list keeps a quarter of `limit`.
    squeezed: bool,
}

impl TimelineInner {
    fn max_entries(&self) -> usize {
        if self.squeezed {
            (self.limit / 4)
                .max(constants::timeline::MIN_ENTRIES)
                .min(self.limit)
        } else {
            self.limit
        }
    }

    fn take_sequence(&mut self) -> u64 {
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        sequence
    }

    /// The last sequence that the holder of `cursor` has. `None` when it
    /// is of another run, and when an entry after it can be gone.
    fn known_until(&self, cursor: &str) -> Option<u64> {
        let (run, sequence) = cursor.split_once('-')?;
        let known: u64 = sequence.parse().ok()?;
        let has_no_gap = |oldest: Option<u64>, held: usize, recorded: u64| {
            held as u64 == recorded || oldest.is_some_and(|oldest| oldest <= known + 1)
        };
        let events_recorded = self.events_recorded.values().sum();
        let events = self.events.front().map(|event| event.sequence);
        (run == self.run.to_string()
            && known < self.next_sequence
            && has_no_gap(events, self.events.len(), events_recorded)
            && self.files.values().all(|list| {
                let oldest = list.rows.front().map(|row| row.sequence);
                has_no_gap(oldest, list.rows.len(), list.recorded)
            }))
        .then_some(known)
    }

    /// Drops what no longer fits after the size of the lists changed,
    /// and gives the room back.
    fn trim(&mut self) {
        let max_entries = self.max_entries();
        keep_newest(&mut self.events, max_entries);
        self.events.shrink_to(max_entries);
        for list in self.files.values_mut() {
            keep_newest(&mut list.rows, max_entries);
            list.rows.shrink_to(max_entries);
        }
    }
}

fn keep_newest<T>(list: &mut VecDeque<T>, max_entries: usize) {
    let excess = list.len().saturating_sub(max_entries);
    list.drain(..excess);
}

#[derive(Debug)]
pub struct TimelineBuffer {
    inner: Mutex<TimelineInner>,
}

impl TimelineBuffer {
    pub fn new(max_entries: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(TimelineInner {
                events: VecDeque::new(),
                events_recorded: BTreeMap::new(),
                files: BTreeMap::new(),
                next_sequence: 1,
                run: SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .map_or(0, |since| since.as_millis()),
                limit: max_entries.max(1),
                squeezed: false,
            }),
        })
    }

    pub fn push(
        &self,
        kind: impl Into<String>,
        profile_id: impl Into<String>,
        message: impl Into<String>,
        now: SystemTime,
    ) {
        self.push_event(kind.into(), profile_id.into(), message.into(), None, now);
    }

    /// Adds an event about one file. `message` gets its path as a row
    /// shows it: relative to the local root.
    pub fn push_about(
        &self,
        kind: &str,
        profile_id: &str,
        (local_root, path): (Option<&Path>, &Path),
        message: impl FnOnce(&str) -> String,
        now: SystemTime,
    ) {
        let path = shown_path(local_root, path);
        let message = message(&path);
        self.push_event(kind.into(), profile_id.into(), message, Some(path), now);
    }

    fn push_event(
        &self,
        kind: String,
        profile_id: String,
        message: String,
        path: Option<Arc<str>>,
        now: SystemTime,
    ) {
        let mut inner = self.lock();
        let sequence = inner.take_sequence();
        let max_entries = inner.max_entries();
        *inner.events_recorded.entry(profile_id.clone()).or_default() += 1;
        inner.events.push_back(TimelineEventRecord {
            sequence,
            timestamp: now,
            kind,
            profile_id,
            message,
            path,
        });
        keep_newest(&mut inner.events, max_entries);
    }

    /// Adds the files that one profile synced to its list, in order.
    /// `local_root` is the folder that the paths are shown relative to.
    pub fn push_files(
        &self,
        profile_id: &str,
        local_root: Option<&Path>,
        files: &[SyncedFile],
        now: SystemTime,
    ) {
        if files.is_empty() {
            return;
        }
        let shown = |path: &Path| shown_path(local_root, path);
        // The text is made before the lock is taken, and only for the
        // rows that the list keeps.
        let older = files.len().saturating_sub(self.max_entries());
        let mut records: Vec<FileRecord> = files[older..]
            .iter()
            .map(|file| FileRecord {
                sequence: 0,
                timestamp: now,
                path: shown(&file.path),
                old_path: file.old_path.as_deref().map(shown),
                direction: file.direction,
                action: file.action,
                size_bytes: file.size_bytes,
                is_folder: file.is_folder,
                cause: file.cause,
                twin: file.twin,
            })
            .collect();
        let mut inner = self.lock();
        inner.next_sequence += older as u64;
        for record in &mut records {
            record.sequence = inner.take_sequence();
        }
        let max_entries = inner.max_entries();
        if !inner.files.contains_key(profile_id) {
            inner
                .files
                .insert(profile_id.to_string(), FileList::default());
        }
        if let Some(list) = inner.files.get_mut(profile_id) {
            list.recorded += files.len() as u64;
            keep_newest(&mut list.rows, max_entries.saturating_sub(records.len()));
            list.rows.extend(records);
        }
    }

    /// Drops the synced files of every profile that `is_configured` does
    /// not know.
    pub fn keep_files_of(&self, is_configured: impl Fn(&str) -> bool) {
        let mut inner = self.lock();
        let before = inner.files.len();
        inner
            .files
            .retain(|profile_id, _| is_configured(profile_id));
        if inner.files.len() != before {
            // A reader still has the rows that went.
            inner.run += 1;
        }
    }

    /// Oldest-to-newest snapshot of the events, optionally capped to the
    /// newest `limit` entries.
    pub fn snapshot(&self, limit: Option<usize>) -> Vec<TimelineEventRecord> {
        let inner = self.lock();
        let take_from = match limit {
            Some(limit) => inner.events.len().saturating_sub(limit),
            None => 0,
        };
        inner.events.iter().skip(take_from).cloned().collect()
    }

    /// The events and the synced files, read together.
    pub fn read(&self) -> TimelineSnapshot {
        self.read_after(None)
    }

    /// Only the entries after `cursor`, the end of an earlier snapshot.
    /// Everything when that cannot be told.
    pub fn read_after(&self, cursor: Option<&str>) -> TimelineSnapshot {
        let inner = self.lock();
        let continues_after = cursor.and_then(|cursor| inner.known_until(cursor));
        let known = continues_after.unwrap_or(0);
        let first_event = inner
            .events
            .partition_point(|event| event.sequence <= known);
        let mut events_known = BTreeMap::new();
        for event in inner.events.range(..first_event) {
            *events_known.entry(event.profile_id.clone()).or_default() += 1;
        }
        TimelineSnapshot {
            events: inner.events.range(first_event..).cloned().collect(),
            events_recorded: inner.events_recorded.clone(),
            events_known,
            files: inner
                .files
                .iter()
                .map(|(profile_id, list)| {
                    let first = list.rows.partition_point(|row| row.sequence <= known);
                    ProfileFiles {
                        profile_id: profile_id.clone(),
                        rows: list.rows.range(first..).cloned().collect(),
                        recorded: list.recorded,
                        known: first as u64,
                    }
                })
                .collect(),
            cursor: format!("{}-{}", inner.run, inner.next_sequence - 1),
            continues: continues_after.is_some(),
        }
    }

    /// Sets the configured size of each list, within the floor and the
    /// ceiling of `timelineLimit`.
    pub fn set_max_entries(&self, max_entries: usize) {
        let mut inner = self.lock();
        inner.limit = max_entries.clamp(
            constants::timeline::MIN_ENTRIES,
            constants::config::MAX_TIMELINE_LIMIT as usize,
        );
        inner.trim();
    }

    /// Cuts every list to a quarter of its configured size while memory
    /// is short, and gives the size back after. Every profile runtime
    /// calls this for the one buffer, so the configured size stays here:
    /// a runtime that kept it would read the cut size of another one.
    pub fn squeeze(&self, squeezed: bool) {
        let mut inner = self.lock();
        if inner.squeezed != squeezed {
            inner.squeezed = squeezed;
            inner.trim();
        }
    }

    /// The sequence of the newest entry, 0 before the first one.
    pub fn last_sequence(&self) -> u64 {
        self.lock().next_sequence - 1
    }

    /// How many entries each list keeps now.
    pub fn max_entries(&self) -> usize {
        self.lock().max_entries()
    }

    /// The number of events held.
    pub fn len(&self) -> usize {
        self.lock().events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TimelineInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// A path as a row shows it: relative to the local root, with `/`
/// between the names.
fn shown_path(local_root: Option<&Path>, path: &Path) -> Arc<str> {
    let relative = local_root
        .and_then(|root| path.strip_prefix(root).ok())
        .unwrap_or(path);
    let text = relative.to_string_lossy();
    if std::path::MAIN_SEPARATOR == '/' {
        Arc::from(text.as_ref())
    } else {
        Arc::from(text.replace(std::path::MAIN_SEPARATOR, "/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn ts(ms: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(ms)
    }

    fn root() -> PathBuf {
        PathBuf::from("/Users/sam/Vapor")
    }

    fn uploaded(name: &str) -> SyncedFile {
        SyncedFile::transferred(&root().join(name), FileDirection::Up, FileAction::Added, 3)
    }

    /// Gives `profile_id` one synced file for each number.
    fn push_numbered(buffer: &TimelineBuffer, profile_id: &str, numbers: std::ops::Range<usize>) {
        let files: Vec<SyncedFile> = numbers
            .map(|number| uploaded(&format!("{number}.txt")))
            .collect();
        buffer.push_files(profile_id, Some(&root()), &files, ts(1));
    }

    /// The rows and the count of one profile.
    fn files_of(buffer: &TimelineBuffer, profile_id: &str) -> (Vec<String>, u64) {
        buffer
            .read()
            .files
            .into_iter()
            .find(|list| list.profile_id == profile_id)
            .map(|list| {
                let names = list.rows.iter().map(|row| row.path.to_string()).collect();
                (names, list.recorded)
            })
            .unwrap_or_default()
    }

    #[test]
    fn entries_are_ordered_and_sequenced() {
        let buffer = TimelineBuffer::new(10);
        buffer.push("run-state", "default", "running", ts(1));
        buffer.push("throttle", "default", "idle", ts(2));

        let entries = buffer.snapshot(None);
        assert_eq!(entries.len(), 2);
        assert!(entries[0].sequence < entries[1].sequence);
        assert!(entries[0].timestamp <= entries[1].timestamp);
        assert_eq!(entries[0].kind, "run-state");
    }

    #[test]
    fn buffer_truncates_oldest_when_full() {
        let buffer = TimelineBuffer::new(3);
        for index in 0..5 {
            buffer.push("k", "p", format!("event-{index}"), ts(index));
        }
        let entries = buffer.snapshot(None);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].message, "event-2", "oldest entries fall off");
        // Sequence gap reveals the truncation.
        assert_eq!(entries[0].sequence, 3);
    }

    #[test]
    fn snapshot_limit_returns_the_newest_entries() {
        let buffer = TimelineBuffer::new(10);
        for index in 0..6 {
            buffer.push("k", "p", format!("event-{index}"), ts(index));
        }
        let entries = buffer.snapshot(Some(2));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].message, "event-5");
    }

    #[test]
    fn one_sequence_orders_the_events_and_the_files_of_every_profile() {
        let buffer = TimelineBuffer::new(10);
        buffer.push("run-state", "home", "running", ts(1));
        push_numbered(&buffer, "home", 0..2);
        push_numbered(&buffer, "work", 0..1);
        buffer.push("conflict", "work", "kept both versions", ts(2));

        let read = buffer.read();
        let events: Vec<u64> = read.events.iter().map(|event| event.sequence).collect();
        let files: Vec<(&str, Vec<u64>)> = read
            .files
            .iter()
            .map(|list| {
                let sequences = list.rows.iter().map(|row| row.sequence).collect();
                (list.profile_id.as_str(), sequences)
            })
            .collect();
        assert_eq!(events, [1, 5]);
        assert_eq!(files, [("home", vec![2, 3]), ("work", vec![4])]);
    }

    #[test]
    fn a_large_sync_pushes_out_no_event_and_no_file_of_another_profile() {
        let buffer = TimelineBuffer::new(100);
        buffer.push("conflict", "home", "kept both versions of a.txt", ts(1));
        push_numbered(&buffer, "work", 0..1);
        for start in 0..50 {
            push_numbered(&buffer, "home", start * 100..(start + 1) * 100);
        }

        assert_eq!(buffer.snapshot(None).len(), 1);
        assert_eq!(files_of(&buffer, "work"), (vec!["0.txt".to_string()], 1));
        let (names, recorded) = files_of(&buffer, "home");
        assert_eq!((names.len(), recorded), (100, 5_000));
        assert_eq!(names[0], "4900.txt", "the newest files stay");
    }

    #[test]
    fn a_row_costs_the_same_in_a_full_list() {
        const LIMIT: usize = 10_000;
        let buffer = TimelineBuffer::new(LIMIT);
        let start = std::time::Instant::now();
        for start in 0..LIMIT / 10 {
            push_numbered(&buffer, "home", start * 100..(start + 1) * 100);
        }
        let elapsed = start.elapsed();

        let (names, recorded) = files_of(&buffer, "home");
        assert_eq!((names.len(), recorded), (LIMIT, 10 * LIMIT as u64));
        // A cost that grows with the list goes far over this.
        assert!(
            elapsed < Duration::from_secs(5),
            "100 000 rows took {elapsed:?}, expected < 5s"
        );
    }

    #[test]
    fn a_batch_larger_than_the_list_costs_the_rows_that_stay() {
        const LIMIT: usize = 64;
        let buffer = TimelineBuffer::new(LIMIT);
        push_numbered(&buffer, "home", 0..10);
        push_numbered(&buffer, "home", 10..10_000);
        push_numbered(&buffer, "home", 10_000..10_001);

        let inner = buffer.lock();
        let list = &inner.files["home"];
        assert!(
            list.rows.capacity() <= 4 * LIMIT,
            "{}",
            list.rows.capacity()
        );
        assert_eq!(list.recorded, 10_001);
        // The numbers of the rows that no list took are used up.
        let sequences: Vec<u64> = list.rows.iter().map(|row| row.sequence).collect();
        assert_eq!(
            sequences,
            (10_001 - LIMIT as u64 + 1..=10_001).collect::<Vec<u64>>()
        );
        assert_eq!(inner.next_sequence, 10_002);
    }

    #[test]
    fn a_new_limit_holds_for_every_list_at_once() {
        let buffer = TimelineBuffer::new(1_000);
        for index in 0..200 {
            buffer.push("k", "p", format!("event-{index}"), ts(index));
        }
        push_numbered(&buffer, "home", 0..200);
        push_numbered(&buffer, "work", 0..90);
        buffer.set_max_entries(100);
        assert_eq!(buffer.len(), 100);
        assert_eq!(files_of(&buffer, "home").0.len(), 100);
        assert_eq!(files_of(&buffer, "work").0.len(), 90);

        buffer.set_max_entries(1);
        assert_eq!(buffer.len(), 64, "the floor keeps diagnostics usable");
        assert_eq!(files_of(&buffer, "work"), {
            let names = (26..90).map(|number| format!("{number}.txt")).collect();
            (names, 90)
        });
    }

    #[test]
    fn a_new_limit_during_a_squeeze_holds_after_it() {
        let buffer = TimelineBuffer::new(1_000);
        // Two profiles find the memory short, one after the other.
        buffer.squeeze(true);
        buffer.squeeze(true);
        assert_eq!(buffer.max_entries(), 250, "one cut, not one for each");
        buffer.set_max_entries(2_000);
        assert_eq!(buffer.max_entries(), 500);
        buffer.squeeze(false);
        buffer.squeeze(false);
        assert_eq!(buffer.max_entries(), 2_000);
    }

    #[test]
    fn the_files_of_a_profile_that_left_go_and_the_others_stay() {
        let buffer = TimelineBuffer::new(10);
        push_numbered(&buffer, "home", 0..1);
        push_numbered(&buffer, "work", 0..1);
        buffer.keep_files_of(|profile_id| profile_id == "work");
        assert_eq!(files_of(&buffer, "home"), (Vec::new(), 0));
        assert_eq!(files_of(&buffer, "work").1, 1);
    }

    #[test]
    fn a_row_says_in_words_what_happened_to_the_file() {
        use FileAction::{Added, Changed};
        use FileDirection::{Down, Up};
        let at = |name: &str| root().join("docs").join(name);
        let cases = [
            (
                SyncedFile::transferred(&at("a.txt"), Up, Changed, 1),
                "uploaded docs/a.txt",
            ),
            (
                SyncedFile::transferred(&at("a.txt"), Down, Added, 1)
                    .because(Some("pull-only mirror: it was put back")),
                "downloaded docs/a.txt: pull-only mirror: it was put back",
            ),
            (
                SyncedFile::moved(&at("a.txt"), &at("b.txt"), Up, false),
                "renamed docs/a.txt to docs/b.txt in the cloud",
            ),
            (
                SyncedFile::moved(&at("old"), &root().join("old"), Down, true),
                "moved docs/old to old on this device",
            ),
            (
                SyncedFile::removed(&at("a.txt"), Up, "it was deleted on this device"),
                "removed docs/a.txt from the cloud: it was deleted on this device",
            ),
            (
                SyncedFile::twin(&at("a.txt"), Twin::Equal),
                "moved another docs/a.txt to the trash of the cloud: it was equal to the one that stays",
            ),
        ];
        let buffer = TimelineBuffer::new(10);
        let files: Vec<SyncedFile> = cases.iter().map(|(file, _)| file.clone()).collect();
        buffer.push_files("home", Some(&root()), &files, ts(1));
        let messages: Vec<String> = buffer.read().files[0]
            .rows
            .iter()
            .map(FileRecord::message)
            .collect();
        assert_eq!(messages, cases.map(|(_, message)| message));
    }
}
