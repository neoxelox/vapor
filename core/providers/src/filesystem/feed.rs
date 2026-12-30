//! Filesystem-backed remote changes feed.
//!
//! A `core/platform/fs_watch` watcher on the remote root feeds a
//! bounded in-memory ring of [`RemoteChange`]s, each tagged with a
//! monotonic sequence number that doubles as the feed cursor. The
//! watcher callback keeps the fs-watch discipline (push-only, no
//! hashing / tag reads); normalization, internal-file filtering, and
//! op-id lookup run inside [`ChangesFeed::poll_within`] on the engine's
//! runtime thread.
//!
//! The ring is in-memory by design: a daemon restart (or a ring
//! overflow) invalidates old cursors, and [`ChangesPoll::CursorExpired`]
//! tells the engine to run a whole-scope reconcile and re-baseline:
//! the same convergence path a real cloud provider needs when its
//! server-side cursor expires.
//!
//! A file that was written is reported when it stays the same: when
//! its size and its modification time did not change for the quiet
//! window that a file on this device gets. A program can write a file
//! for minutes, and a download of a file that is not complete fetches
//! no version of it. A file that went waits the same window, as on
//! this device, so the two halves of a rename come together. Each poll
//! looks at each path that waits, one stat each, so a file that a
//! program never stops writing costs that stat and nothing else.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use vapor_platform::fs_ops::{Asked, NodeId, node_of_metadata};
use vapor_platform::fs_watch::{
    FsWatcher, WatchEvent, WatchEventKind, start_native_watcher_with_error_handler,
};
use vapor_shared::constants;

use super::folder_ids::FolderIds;
use super::{FileVersion, VolumeEdge, claim, is_internal_file_name, taken_root};
use crate::logging;
use crate::tags::OpIdTagStore;
use crate::{
    ChangesPoll, ProviderError, RemoteChange, RemoteChangeKind, RemoteChangesPage, RemotePath,
};

#[cfg(test)]
thread_local! {
    /// Runs once in a new watch, after the lock of the watch is let go
    /// and before the old watcher stops: another poll at that moment.
    pub(crate) static WHILE_THE_OLD_WATCH_ENDS: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs once right after the look that says which folder came.
    static AFTER_THE_LOOK_AT_A_FOLDER: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Test hook: pushes synthetic watch events into the feed exactly the
/// way the native watcher would, so daemon integration tests drive the
/// remote pipeline deterministically.
#[derive(Clone)]
pub struct ManualFeedHandle {
    sender: Sender<WatchEvent>,
    poll_time: Arc<Mutex<Option<SystemTime>>>,
}

impl ManualFeedHandle {
    /// Sets the time the feed takes for "now" at its next polls: what
    /// the clock of the daemon says. A feed with a native watcher reads
    /// the system clock, which is that clock outside a test.
    pub fn set_poll_time(&self, now: SystemTime) {
        *self
            .poll_time
            .lock()
            .expect("changes feed poll time mutex poisoned") = Some(now);
    }

    pub fn emit(
        &self,
        path: impl Into<std::path::PathBuf>,
        kind: WatchEventKind,
        observed_at: SystemTime,
    ) {
        let _ = self.sender.send(WatchEvent {
            path: path.into(),
            kind,
            observed_at,
        });
    }

    pub fn emit_created(&self, path: impl Into<std::path::PathBuf>, observed_at: SystemTime) {
        self.emit(path, WatchEventKind::Created, observed_at);
    }

    pub fn emit_modified(&self, path: impl Into<std::path::PathBuf>, observed_at: SystemTime) {
        self.emit(path, WatchEventKind::Modified, observed_at);
    }

    pub fn emit_removed(&self, path: impl Into<std::path::PathBuf>, observed_at: SystemTime) {
        self.emit(path, WatchEventKind::Removed, observed_at);
    }
}

pub(crate) struct ChangesFeed {
    sender: Sender<WatchEvent>,
    receiver: Mutex<Receiver<WatchEvent>>,
    /// The root that the feed reports for, and the watcher on it when
    /// the feed is native.
    watch: Mutex<RootWatch>,
    ring: Mutex<FeedRing>,
    /// The time of a poll, when a test drives the feed by hand.
    poll_time: Arc<Mutex<Option<SystemTime>>>,
    /// The written files that waited for their writer at the end of the
    /// last poll ([`FeedRing::writes_waiting_longer_than`]). A lock of
    /// its own, apart from the ring, whose lock a poll holds while it
    /// reads the files: a poll holds this one only to put the list in.
    waiting_for_writer: Mutex<Vec<RemotePath>>,
    /// What the feed knows of each folder, to report a folder that got
    /// another name as one move. A listing takes this lock only. A poll
    /// takes it after the ring and holds it while it reads folders, so
    /// a listing waits for that part of a poll.
    folders: Mutex<FolderPrints>,
    /// The folders that came and that the engine walks: the next poll
    /// reports each as one that has to be walked, after the events.
    to_walk: Mutex<BTreeSet<PathBuf>>,
}

/// One print of each folder of the cloud folder that a listing or the
/// feed read, by a 64-bit hash of its path. A folder that is removed in
/// one moment while a folder appears in another place with the same
/// evidence got another name.
#[derive(Default)]
struct FolderPrints {
    by_path: HashMap<u64, FolderPrint>,
    /// The number that the next folder to take a path gets.
    next_placement: u32,
}

/// What the feed read of one folder.
#[derive(Clone, Copy)]
struct FolderPrint {
    /// A hash of the path, the node of the folder (its device number
    /// and its inode), and its first entries: a volume can give the
    /// node of a removed folder to a new one. None when a poll could
    /// not read the entries: the folder then pairs with nothing, and it
    /// still holds the chain of the folders under it.
    evidence: Option<NonZeroU64>,
    /// A hash of the node of the folder.
    node: u32,
    /// A number that the folder got when it took the path. It stays
    /// while the folder stays there, and a folder that leaves the path
    /// and comes back gets a new one.
    placement: u32,
    /// For a folder right under the cloud root, a hash of the node of
    /// the root. For any other folder, the placement of the folder
    /// that held it at that path, or 0 when the feed had no print of
    /// that folder.
    parent: u32,
}

impl FolderPrints {
    /// Keeps the print of the folder at `path`, with the evidence of
    /// its `first` entries when the read covered them. `parent` is the
    /// node tag of the folder that holds it now. A full map takes the
    /// print of a path that it holds, and no new path.
    ///
    /// A folder that holds the path already, in the same folder as
    /// before, keeps its placement. A folder that takes the path gets a
    /// new one, and so does a folder whose folder got a new one, so the
    /// prints that stayed under the path from an earlier time, when this
    /// folder or another one was there, are no part of its chain.
    fn note(&mut self, path: &str, node: NodeId, parent: u32, first: Option<&FirstEntries>) {
        let key = path_key(path);
        if self.by_path.len() >= constants::provider::CHANGES_FEED_FOLDER_PRINTS_MAX
            && !self.by_path.contains_key(&key)
        {
            return;
        }
        let tag = node_tag(node);
        let parent = match path.rsplit_once('/') {
            None => parent,
            Some((above, _)) => self
                .by_path
                .get(&path_key(above))
                .filter(|held| held.node == parent)
                .map_or(0, |held| held.placement),
        };
        let placement = match self.by_path.get(&key) {
            Some(print) if print.node == tag && print.parent == parent => print.placement,
            _ => {
                // 0 is the parent of a folder whose folder had no print.
                self.next_placement = self.next_placement.wrapping_add(1).max(1);
                self.next_placement
            }
        };
        self.by_path.insert(
            key,
            FolderPrint {
                evidence: first.map(|first| evidence_of(path, node, first)),
                node: tag,
                placement,
                parent,
            },
        );
    }

    fn forget(&mut self, path: &str) {
        self.by_path.remove(&path_key(path));
    }

    /// Forgets the print of `path` unless it is the print of the
    /// folder with `node`: another folder took the path.
    fn forget_unless_of(&mut self, path: &str, node: Option<NodeId>) {
        let key = path_key(path);
        if self
            .by_path
            .get(&key)
            .is_some_and(|print| node.map(node_tag) != Some(print.node))
        {
            self.by_path.remove(&key);
        }
    }

    fn clear(&mut self) {
        self.by_path.clear();
    }

    fn holds(&self, path: &str) -> bool {
        self.by_path.contains_key(&path_key(path))
    }

    /// Whether the print of `path` is of another folder than the one with
    /// `node`. A path with no print says nothing.
    fn is_of_another(&self, path: &str, node: NodeId) -> bool {
        self.by_path
            .get(&path_key(path))
            .is_some_and(|print| print.node != node_tag(node))
    }

    /// Whether the folder at `path` can pair: its print has the
    /// evidence of its entries.
    fn may_pair(&self, path: &str) -> bool {
        self.by_path
            .get(&path_key(path))
            .is_some_and(|print| print.evidence.is_some())
    }

    /// Whether the folder that was at `path` is the folder with `node`
    /// and `first` entries, and each folder above that path is still
    /// the folder that held it: its print has the placement that the
    /// print below it took for its parent. A folder that moved, left,
    /// or was replaced breaks the chain of each print under it, which
    /// can be true of its folder and no longer of its path, also when
    /// the folder comes back to the path later. The chain ends at the
    /// cloud root, which has no print: a folder right under the root
    /// holds when `root` is the node that it took for its parent.
    ///
    /// The evidence takes `path` in, so a print found through two paths
    /// whose keys are the same 64 bits is the print of the other path,
    /// and does not match: a clash of keys loses a pair and never makes
    /// one.
    fn was_at(&self, path: &str, node: NodeId, first: &FirstEntries, root: u32) -> bool {
        let Some(print) = self.by_path.get(&path_key(path)) else {
            return false;
        };
        if print.evidence != Some(evidence_of(path, node, first)) {
            return false;
        }
        let mut below = print;
        let mut at = path;
        while let Some((above, _)) = at.rsplit_once('/') {
            let Some(held) = self.by_path.get(&path_key(above)) else {
                return false;
            };
            if held.placement != below.parent {
                return false;
            }
            below = held;
            at = above;
        }
        below.parent == root
    }
}

fn path_key(path: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    0u8.hash(&mut hasher);
    path.hash(&mut hasher);
    hasher.finish()
}

fn evidence_of(path: &str, node: NodeId, first: &FirstEntries) -> NonZeroU64 {
    let mut hasher = DefaultHasher::new();
    1u8.hash(&mut hasher);
    path.hash(&mut hasher);
    node.hash(&mut hasher);
    first.entries.hash(&mut hasher);
    NonZeroU64::new(hasher.finish()).unwrap_or(NonZeroU64::MIN)
}

/// 32 bits of the node of a folder: enough to see that the folder at a
/// path is another one, at 4 bytes for each print.
fn node_tag(node: NodeId) -> u32 {
    let mut hasher = DefaultHasher::new();
    2u8.hash(&mut hasher);
    node.hash(&mut hasher);
    hasher.finish() as u32
}

/// The node tag of the folder at `path` now.
fn node_tag_at(path: &Path) -> Option<u32> {
    fs::symlink_metadata(path)
        .ok()
        .filter(fs::Metadata::is_dir)
        .and_then(|metadata| node_of_metadata(&metadata))
        .map(node_tag)
}

/// The first entries of a folder by name: for a file its size and its
/// time, for a folder its node. They must all be the same for a folder
/// under another path to be this one. A folder with no entry is known
/// by its node alone. The files that an OS writes into a folder by
/// itself are left out, as the engine leaves them out.
#[derive(Default)]
pub(crate) struct FirstEntries {
    entries: Vec<(String, EntryMark)>,
}

#[derive(Hash)]
enum EntryMark {
    File {
        len: u64,
        modified: Option<SystemTime>,
    },
    Folder(Option<NodeId>),
}

/// Whether an OS writes files with this name into a folder by itself.
/// They come and go with the device that looks at the folder, so they
/// say nothing about which folder it is.
fn is_written_by_an_os(name: &str) -> bool {
    constants::filtering::is_os_folder_file(name) || constants::filtering::is_apple_double(name)
}

impl FirstEntries {
    /// Takes the entry `name` of the folder, which `metadata` describes
    /// with no link followed. A link, a pipe, and a socket are no entry.
    pub(crate) fn offer(&mut self, name: &str, metadata: &fs::Metadata) {
        if is_written_by_an_os(name) {
            return;
        }
        let file_type = metadata.file_type();
        let mark = if file_type.is_dir() {
            EntryMark::Folder(node_of_metadata(metadata))
        } else if file_type.is_file() {
            EntryMark::File {
                len: metadata.len(),
                modified: metadata.modified().ok(),
            }
        } else {
            return;
        };
        let Err(at) = self
            .entries
            .binary_search_by(|(held, _)| held.as_str().cmp(name))
        else {
            return;
        };
        if at >= constants::engine::SAME_FOLDER_EVIDENCE_ENTRIES {
            return;
        }
        self.entries.insert(at, (name.to_string(), mark));
        self.entries
            .truncate(constants::engine::SAME_FOLDER_EVIDENCE_ENTRIES);
    }
}

/// The reads of one batch for the prints of folders: what the poll may
/// still read, and the folders that it read. The bound holds whatever
/// happens in the cloud folder. A look at a folder that appeared counts
/// in the folders, and has a bound of its own for the names.
struct BatchReads {
    folders_left: usize,
    names_left: usize,
    /// The path keys of the folders whose print this batch took.
    read: HashSet<u64>,
}

impl BatchReads {
    fn of_a_poll() -> Self {
        Self {
            folders_left: constants::provider::CHANGES_FEED_FOLDER_READS_PER_POLL,
            names_left: constants::provider::CHANGES_FEED_NAMES_READ_PER_POLL,
            read: HashSet::new(),
        }
    }
}

/// What a read of a folder for its print found.
enum FolderRead {
    /// The node and the first entries of the folder, and the name of
    /// each entry with whether it is a folder. `metadata` is the look
    /// that gave the node.
    Read {
        metadata: Box<fs::Metadata>,
        node: NodeId,
        first: FirstEntries,
        children: Vec<(String, bool)>,
    },
    /// No folder of the cloud folder is there.
    NoFolder,
    /// The folder with `node` is there, and the reads left do not
    /// cover its entries.
    OverBudget { node: NodeId },
    /// The folder with `node` is there, and its entries cannot be read.
    Unreadable { node: NodeId },
}

/// Reads the node and the first entries of the folder at `folder` now,
/// with the rules of a listing, within the folders and the names that
/// are left. Only the first entries by name are read beyond their name.
fn read_folder(
    edge: &VolumeEdge,
    folder: &Path,
    remote: &RemotePath,
    folders_left: &mut usize,
    names_left: &mut usize,
) -> FolderRead {
    let Ok(metadata) = fs::symlink_metadata(folder) else {
        return FolderRead::NoFolder;
    };
    if !metadata.is_dir() || edge.entry_is_beyond(folder, &metadata) {
        return FolderRead::NoFolder;
    }
    let Some(node) = node_of_metadata(&metadata) else {
        return FolderRead::NoFolder;
    };
    if *folders_left == 0 || *names_left == 0 {
        return FolderRead::OverBudget { node };
    }
    *folders_left -= 1;
    let Ok(reader) = fs::read_dir(folder) else {
        return FolderRead::Unreadable { node };
    };
    let limit = constants::engine::SAME_FOLDER_EVIDENCE_ENTRIES;
    // A few more names than the print takes: a name can turn out to be
    // no entry when it is read.
    let mut names: Vec<String> = Vec::new();
    let mut children = Vec::new();
    for entry in reader.flatten() {
        if *names_left == 0 {
            return FolderRead::OverBudget { node };
        }
        *names_left -= 1;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let kind = entry.file_type().ok();
        if is_internal_file_name(name)
            || remote.join(name).is_err()
            || kind.is_some_and(|kind| !kind.is_dir() && !kind.is_file())
        {
            continue;
        }
        children.push((name.to_string(), kind.is_some_and(|kind| kind.is_dir())));
        if is_written_by_an_os(name) {
            continue;
        }
        let Err(at) = names.binary_search_by(|held| held.as_str().cmp(name)) else {
            continue;
        };
        if at < 2 * limit {
            names.insert(at, name.to_string());
            names.truncate(2 * limit);
        }
    }
    let mut first = FirstEntries::default();
    for name in names {
        if first.entries.len() >= limit {
            break;
        }
        let path = folder.join(&name);
        if edge.mount_at_or_above(&path).is_some() {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if edge.entry_is_beyond(&path, &metadata) {
            continue;
        }
        first.offer(&name, &metadata);
    }
    FolderRead::Read {
        metadata: Box::new(metadata),
        node,
        first,
        children,
    }
}

struct FeedRing {
    entries: VecDeque<(u64, RemoteChange)>,
    /// Sequence the next appended change receives; the head cursor is
    /// `next_sequence - 1`.
    next_sequence: u64,
    /// The watcher reported dropped events (a full kernel queue, an
    /// FSEvents rescan flag), so the ring may be missing changes.
    /// Every cursor from before is expired once, which makes the
    /// engine re-baseline behind a whole-scope reconcile, the same
    /// answer the local side gives the same signal.
    lost_events: bool,
    /// Paths that changed and are not reported yet, by remote path.
    settling: BTreeMap<String, SettlingPath>,
    /// The place in the order of the events that the next path that
    /// starts to wait gets.
    next_settling_order: u64,
    /// The paths of the downloads that failed because their file was
    /// being written: a refusal at the begin, or a file that changed
    /// while it was read. The report of such a path is what starts its
    /// download again, also for a change from before a baseline.
    refusals: BTreeSet<String>,
    /// The mount points inside the root at the last poll whose list of
    /// the mounts could be read.
    mount_points: Option<Vec<PathBuf>>,
}

/// A path of the cloud folder that changed and is not reported yet: a
/// file that was written, or a file that went. A removal waits as a
/// removal on this device does, so the two halves of a rename reach
/// the engine together, which is how it pairs them.
struct SettlingPath {
    /// Where the first event of the path was in the order of the
    /// events: paths that are reported in one poll keep that order.
    order: u64,
    remote_path: RemotePath,
    /// The version the last look found; `None` while the path is gone.
    seen: Option<FileVersion>,
    /// The poll that first found the path changed, and the last one.
    first_changed_at: SystemTime,
    last_changed_at: SystemTime,
    /// When the watcher reported the state in `seen`, or the poll that
    /// found it.
    reported_at: SystemTime,
    /// The time the removal carries: when the watcher saw it, or the
    /// poll that found the file gone. With none, the poll that reports
    /// it.
    removed_at: Option<SystemTime>,
    /// The path changed before the last poll with no cursor. The scan
    /// that follows such a poll compares the path, so it is reported
    /// only when a download of it was refused: that report is what
    /// starts the download again.
    before_baseline: bool,
    /// The log said that the file waits for its writer.
    told_waiting: bool,
}

/// A file that waits this long for its writer gets a line in the log,
/// and one more when it is reported: a user who wonders why a file
/// does not come down finds the reason there.
const WAIT_WORTH_A_LOG_LINE: Duration = Duration::from_secs(60);

/// The short quiet window, and the slack within which a write can be
/// the second half of a rename whose first half is a removal.
const SHORT_WINDOW: Duration =
    Duration::from_millis(constants::engine::SETTLED_FILE_DEBOUNCE_WINDOW_MILLIS);

/// The long quiet window: the most that a removal waits for a write
/// that can be the other half of its rename.
const LONG_WINDOW: Duration =
    Duration::from_millis(constants::engine::DEFAULT_DEBOUNCE_WINDOW_MILLIS);

impl SettlingPath {
    /// Whether the path kept its state for its quiet window at `now`.
    /// The windows are the ones of a file with no class on this device:
    /// the short one for a file written in one go, the long one for a
    /// file whose writes are spread over more than a second.
    fn is_quiet(&self, now: SystemTime) -> bool {
        let span = self
            .last_changed_at
            .duration_since(self.first_changed_at)
            .unwrap_or_default();
        let window = if span > Duration::from_millis(constants::engine::GROWING_FILE_SPAN_MILLIS) {
            LONG_WINDOW
        } else {
            SHORT_WINDOW
        };
        now.duration_since(self.last_changed_at)
            .is_ok_and(|quiet| quiet >= window)
    }
}

fn change_of(
    remote_path: &RemotePath,
    kind: RemoteChangeKind,
    observed_at: SystemTime,
) -> RemoteChange {
    RemoteChange {
        path: remote_path.clone(),
        kind,
        observed_at,
        op_id: None,
        content_hash: None,
        size_bytes: None,
        modified_at: None,
        id: None,
        changed_at: None,
    }
}

impl FeedRing {
    /// Oldest sequence still replayable. A cursor below
    /// `floor_sequence - 1` has lost events and must be expired.
    fn floor_sequence(&self) -> u64 {
        self.entries
            .front()
            .map(|(sequence, _)| *sequence)
            .unwrap_or(self.next_sequence)
    }

    fn head_cursor(&self) -> u64 {
        self.next_sequence - 1
    }

    fn push(&mut self, change: RemoteChange) {
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        self.entries.push_back((sequence, change));
        while self.entries.len() > constants::provider::CHANGES_FEED_RING_MAX_EVENTS {
            self.entries.pop_front();
        }
    }

    /// Takes a change that a watcher event gave. A file that was
    /// written, or that went, waits until its path stays the same. With
    /// no clock (a feed that a test drives with no time set) nothing can
    /// be seen to stay the same, and nothing waits.
    fn take(&mut self, change: RemoteChange, now: Option<SystemTime>) {
        let state = match (&change.kind, change.size_bytes) {
            (RemoteChangeKind::CreatedOrModified, Some(len)) => Some(Some(FileVersion {
                len,
                modified: change.modified_at,
            })),
            (RemoteChangeKind::Removed, _) => Some(None),
            // A change whose file could not be read is reported as it
            // is: the engine looks at the object before it acts.
            _ => None,
        };
        let (Some(now), Some(seen)) = (now, state) else {
            // A state of the path that waits is older than this change,
            // and a report of it after this one would put the two in
            // the wrong order.
            self.settling.remove(change.path.as_str());
            self.push(change);
            return;
        };
        let removed_at = seen.is_none().then_some(change.observed_at);
        match self.settling.entry(change.path.as_str().to_string()) {
            std::collections::btree_map::Entry::Occupied(mut waiting) => {
                let waiting = waiting.get_mut();
                if waiting.seen != seen {
                    waiting.seen = seen;
                    waiting.last_changed_at = now;
                    waiting.reported_at = change.observed_at;
                    waiting.before_baseline = false;
                }
                waiting.removed_at = match (waiting.removed_at, removed_at) {
                    (_, None) => None,
                    (Some(before), Some(after)) => Some(before.max(after)),
                    (None, after) => after,
                };
            }
            std::collections::btree_map::Entry::Vacant(slot) => {
                self.next_settling_order += 1;
                slot.insert(SettlingPath {
                    order: self.next_settling_order,
                    remote_path: change.path,
                    seen,
                    first_changed_at: now,
                    last_changed_at: now,
                    reported_at: change.observed_at,
                    removed_at,
                    before_baseline: false,
                    told_waiting: false,
                });
            }
        }
        if self.settling.len() > constants::provider::CHANGES_FEED_RING_MAX_EVENTS {
            // As many paths as the ring holds changes: the same answer
            // as a ring that overflows, a scan of everything.
            logging::info(
                "More paths of the cloud folder wait to stay the same than the feed keeps; the next poll expires the cursor",
                &[("paths", self.settling.len().to_string())],
            );
            self.settling.clear();
            self.lost_events = true;
        }
    }

    /// Reports each disk that left since the last poll. What the disk
    /// hid is in sight again, and no event says so: the watcher reports
    /// the mount point, which is a folder before and after. The change
    /// asks the engine to walk the folder that holds the mount point,
    /// which compares what the disk hid with this device. Disks stacked
    /// at one folder that leave together are one change.
    fn note_mount_points(&mut self, edge: &VolumeEdge, now: SystemTime) {
        let Some(read) = edge.mount_points_read() else {
            return;
        };
        let Some(before) = self.mount_points.replace(read.to_vec()) else {
            return;
        };
        let left: BTreeSet<RemotePath> = before
            .iter()
            .filter(|point| !read.contains(point))
            .filter_map(|point| edge.remote_path_of_mount(point))
            .collect();
        for path in left {
            logging::info(
                "A disk mounted inside the cloud folder left; the folder that held it is walked again",
                &[("path", path.as_str().to_string())],
            );
            self.push(RemoteChange {
                path,
                kind: RemoteChangeKind::FolderMoved,
                observed_at: now,
                op_id: None,
                content_hash: None,
                size_bytes: None,
                modified_at: None,
                id: None,
                changed_at: None,
            });
        }
    }

    /// The written files that have waited longer than `longer_than` at
    /// `now`: their writer is still at work. A removal waits for no
    /// writer.
    fn writes_waiting_longer_than(
        &self,
        now: SystemTime,
        longer_than: Duration,
    ) -> Vec<RemotePath> {
        self.settling
            .values()
            .filter(|waiting| waiting.seen.is_some())
            .filter(|waiting| {
                now.duration_since(waiting.first_changed_at)
                    .is_ok_and(|waited| waited > longer_than)
            })
            .map(|waiting| waiting.remote_path.clone())
            .collect()
    }

    /// The folder at each old path of `moves` got its new path. The
    /// removal of each is its move now, and each path that waits under
    /// an old path waits under the new path of the deepest folder that
    /// moved from above it: a file written just before the rename is
    /// reported where it is. The paths that wait are taken as they were
    /// before the moves, so a path of the new names is never carried.
    /// Gives the new path of each path that it carried, with the move
    /// that carried it.
    fn carry_waiting_paths(
        &mut self,
        folders: &mut FolderPrints,
        moves: &[(RemotePath, RemotePath)],
    ) -> Vec<(RemotePath, usize)> {
        for (from, _) in moves {
            self.settling.remove(from.as_str());
            self.refusals.remove(from.as_str());
        }
        // Each path under an old path, with the length of the deepest
        // old path above it and the move of that path.
        let mut under: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for (at, (from, _)) in moves.iter().enumerate() {
            let prefix = format!("{}/", from.as_str());
            for (key, _) in self
                .settling
                .range(prefix.clone()..)
                .take_while(|(key, _)| key.starts_with(&prefix))
            {
                if under
                    .get(key)
                    .is_none_or(|(deepest, _)| prefix.len() > *deepest)
                {
                    under.insert(key.clone(), (prefix.len(), at));
                }
            }
        }
        let mut taken = Vec::with_capacity(under.len());
        for (key, (length, at)) in under {
            let Ok(path) = RemotePath::new(format!("{}/{}", moves[at].1.as_str(), &key[length..]))
            else {
                continue;
            };
            let Some(waiting) = self.settling.remove(&key) else {
                continue;
            };
            // No folder is at the old path now.
            folders.forget(&key);
            taken.push((path, at, waiting, self.refusals.remove(&key)));
        }
        let mut carried = Vec::with_capacity(taken.len());
        for (path, at, mut waiting, refused) in taken {
            if refused {
                self.refusals.insert(path.as_str().to_string());
            }
            waiting.remote_path = path.clone();
            carried.push((path.clone(), at));
            match self.settling.entry(path.as_str().to_string()) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(waiting);
                }
                // An event of the batch under the new path came first
                // and says more of it: the next look reads the path
                // either way. A change after the baseline stays one.
                std::collections::btree_map::Entry::Occupied(mut held) => {
                    held.get_mut().before_baseline &= waiting.before_baseline;
                }
            }
        }
        // The engine renames the entries of the folder at the move, and
        // takes a removal under the new path that is older than the
        // move as a change from before it. Each removal that waits under
        // the new path carries the time of the poll that reports it.
        for (_, to) in moves {
            let prefix = format!("{}/", to.as_str());
            for (_, waiting) in self
                .settling
                .range_mut(prefix.clone()..)
                .take_while(|(key, _)| key.starts_with(&prefix))
            {
                waiting.removed_at = None;
            }
        }
        carried
    }

    /// A poll with no cursor: the engine scans everything after it, so
    /// what waits now is a change from before.
    /// The feed reports for another root now. What waits to be
    /// reported, and what a download refused, is about the paths of the
    /// root before, which name other files under the new one: it goes,
    /// and every cursor from before expires once.
    fn start_over_for_another_root(&mut self) {
        self.lost_events = true;
        self.settling.clear();
        self.refusals.clear();
        self.mount_points = None;
    }

    fn mark_baseline(&mut self) {
        for waiting in self.settling.values_mut() {
            waiting.before_baseline = true;
        }
    }

    /// Looks at each path that waits, and reports the ones that stayed
    /// the same for their quiet window. One stat for each path, a question
    /// to the server of a share for one that is due, and one more reading
    /// of the mounts for the paths that are gone.
    fn release_settled(
        &mut self,
        root: &Path,
        tags: &OpIdTagStore,
        edge: &VolumeEdge,
        folders: &mut FolderPrints,
        now: SystemTime,
    ) {
        let FeedRing {
            settling, refusals, ..
        } = self;
        let is_shared =
            !settling.is_empty() && taken_root::is_a_folder_on_a_share(root).unwrap_or(false);
        let mut asked = Asked::default();
        let mut mounts_now: Option<VolumeEdge> = None;
        let mut done = Vec::new();
        let mut reports = Vec::new();
        let mut removals = Vec::new();
        // The last change of each written file that still waits.
        let mut writes_waiting = Vec::new();
        for (key, waiting) in settling.iter_mut() {
            let waited = now
                .duration_since(waiting.first_changed_at)
                .unwrap_or_default();
            if waiting.seen.is_some() && waited >= WAIT_WORTH_A_LOG_LINE && !waiting.told_waiting {
                waiting.told_waiting = true;
                logging::info(
                    "A file in the cloud folder waits for the program that writes it; it comes down when it stays the same",
                    &[
                        ("path", waiting.remote_path.to_string()),
                        ("waited_seconds", waited.as_secs().to_string()),
                    ],
                );
            }
            if waiting.last_changed_at >= now {
                // The events of this poll looked at it a moment ago, or
                // the clock went back.
                waiting.first_changed_at = waiting.first_changed_at.min(now);
                waiting.last_changed_at = now;
                if waiting.seen.is_some() {
                    writes_waiting.push(now);
                }
                continue;
            }
            let path = waiting.remote_path.to_local(root);
            // On a share two looks can give the same old answer, so the
            // last one before the report asks the server.
            let found = if !is_shared {
                claim::metadata_at(&path)
            } else if waiting.is_quiet(now) {
                claim::metadata_now(&path, &mut asked)
            } else {
                claim::remembered_at(&path)
            };
            match &found {
                // Something that is not a folder is at the path: a
                // print there is the print of a folder that left.
                Ok(metadata) if !metadata.is_dir() => folders.forget(key),
                // A volume that folds names answers for another
                // spelling too. Another folder at the path took the
                // place of the folder of the print.
                Ok(metadata) => folders.forget_unless_of(key, node_of_metadata(metadata)),
                Err(_) => {}
            }
            let state = match found {
                Ok(metadata)
                    if metadata.file_type().is_file()
                        && !edge.entry_is_beyond(&path, &metadata) =>
                {
                    // A volume that folds names answers for another
                    // spelling. The object of this name went, and the
                    // object under the other spelling has changes of
                    // its own.
                    if edge.folds_names()
                        && matches!(
                            vapor_shared::paths::stored_spelling(&path),
                            vapor_shared::paths::StoredSpelling::Other(_)
                        )
                    {
                        done.push(key.clone());
                        continue;
                    }
                    Some(FileVersion::of_metadata(&metadata))
                }
                // A folder, a link, a pipe, or a file of a disk that
                // was mounted over its folder: no object, as for an
                // event. A folder where something was gone is another
                // one ([`folder_made_again`]), or it is back and can have
                // lost files where nobody watches.
                Ok(metadata) => {
                    if waiting.seen.is_none()
                        && !waiting.before_baseline
                        && metadata.is_dir()
                        && !edge.entry_is_beyond(&path, &metadata)
                    {
                        let kind = RemoteChangeKind::FolderMoved;
                        let change = change_of(&waiting.remote_path, kind, now);
                        reports.push((waiting.order, change));
                    }
                    done.push(key.clone());
                    continue;
                }
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        || error.kind() == io::ErrorKind::NotADirectory =>
                {
                    // A disk that was mounted over the path makes the
                    // object under it look gone. That is no removal.
                    let mounts_now = mounts_now.get_or_insert_with(|| edge.read_again());
                    if mounts_now.mount_at_or_above(&path).is_some() || edge.path_is_beyond(&path) {
                        done.push(key.clone());
                        continue;
                    }
                    None
                }
                // As for an event whose file cannot be read: the change
                // is reported, and the engine looks at the object
                // before it acts.
                Err(error) => {
                    logging::warning(
                        "Reporting a change of the cloud folder whose file cannot be read",
                        &[
                            ("path", waiting.remote_path.to_string()),
                            ("error", error.to_string()),
                        ],
                    );
                    reports.push((
                        waiting.order,
                        change_of(
                            &waiting.remote_path,
                            RemoteChangeKind::CreatedOrModified,
                            now,
                        ),
                    ));
                    done.push(key.clone());
                    continue;
                }
            };
            if state != waiting.seen {
                waiting.removed_at = state.is_none().then_some(now);
                waiting.seen = state;
                waiting.last_changed_at = now;
                waiting.reported_at = now;
                waiting.before_baseline = false;
                if state.is_some() {
                    writes_waiting.push(now);
                }
                continue;
            }
            match state {
                Some(version) => {
                    if !waiting.is_quiet(now) {
                        writes_waiting.push(waiting.last_changed_at);
                        continue;
                    }
                    done.push(key.clone());
                    if waiting.before_baseline && !refusals.contains(key) {
                        continue;
                    }
                    if waiting.told_waiting {
                        logging::info(
                            "A file in the cloud folder that waited for its writer stays the same now; it comes down",
                            &[
                                ("path", waiting.remote_path.to_string()),
                                ("waited_seconds", waited.as_secs().to_string()),
                            ],
                        );
                    }
                    reports.push((
                        waiting.order,
                        RemoteChange {
                            op_id: tags.read_op_id(&path),
                            size_bytes: Some(version.len),
                            modified_at: version.modified,
                            changed_at: Some(waiting.reported_at),
                            ..change_of(
                                &waiting.remote_path,
                                RemoteChangeKind::CreatedOrModified,
                                now,
                            )
                        },
                    ));
                }
                None if waiting.is_quiet(now) => {
                    if waiting.before_baseline {
                        folders.forget(key);
                        done.push(key.clone());
                        continue;
                    }
                    removals.push((
                        key.clone(),
                        waiting.order,
                        waiting.last_changed_at,
                        change_of(
                            &waiting.remote_path,
                            RemoteChangeKind::Removed,
                            waiting.removed_at.unwrap_or(now),
                        ),
                    ));
                }
                None => {}
            }
        }
        // A removal can be the first half of a rename whose second half
        // came a poll later, or that landed on a file that still waits.
        // It waits for such a write, one long window at most, so that
        // the engine gets the two halves in one page.
        for (key, order, changed_at, change) in removals {
            let partner_waits = writes_waiting
                .iter()
                .any(|write| *write + SHORT_WINDOW >= changed_at);
            let waited_long = now
                .duration_since(changed_at)
                .is_ok_and(|waited| waited >= LONG_WINDOW);
            if partner_waits && !waited_long {
                continue;
            }
            // A folder that is reported removed has no print to keep.
            folders.forget(&key);
            reports.push((order, change));
            done.push(key);
        }
        for key in done {
            settling.remove(&key);
            refusals.remove(&key);
        }
        // A refusal of a path that no longer waits has done its work:
        // the events of a write are taken before this look.
        refusals.retain(|key| settling.contains_key(key));
        reports.sort_by_key(|(order, _)| *order);
        for (_, change) in reports {
            self.push(change);
        }
    }
}

/// The root of the cloud folder that the feed watches.
#[derive(Default)]
struct RootWatch {
    /// The path of the root at the start of the watch.
    root: Option<PathBuf>,
    /// The watcher of a native feed.
    watcher: Option<Box<dyn FsWatcher>>,
}

impl ChangesFeed {
    pub(crate) fn new() -> Self {
        let (sender, receiver) = channel();
        Self {
            sender,
            receiver: Mutex::new(receiver),
            watch: Mutex::new(RootWatch::default()),
            ring: Mutex::new(FeedRing {
                entries: VecDeque::new(),
                next_sequence: 1,
                lost_events: false,
                settling: BTreeMap::new(),
                next_settling_order: 0,
                refusals: BTreeSet::new(),
                mount_points: None,
            }),
            poll_time: Arc::new(Mutex::new(None)),
            waiting_for_writer: Mutex::new(Vec::new()),
            folders: Mutex::new(FolderPrints::default()),
            to_walk: Mutex::new(BTreeSet::new()),
        }
    }

    /// Keeps the print of the folder `directory` at `resolved`, whose
    /// listing offered each of its entries to `first`. The root gets no
    /// print: it never gets another name through the feed.
    pub(crate) fn note_listed_folder(
        &self,
        directory: &RemotePath,
        resolved: &Path,
        first: &FirstEntries,
    ) {
        if directory.is_root() {
            return;
        }
        let Some(node) = fs::symlink_metadata(resolved)
            .ok()
            .filter(fs::Metadata::is_dir)
            .and_then(|metadata| node_of_metadata(&metadata))
        else {
            return;
        };
        let Some(parent) = resolved.parent().and_then(node_tag_at) else {
            return;
        };
        self.folders
            .lock()
            .expect("changes feed folder mutex poisoned")
            .note(directory.as_str(), node, parent, Some(first));
    }

    /// The files of the cloud folder that waited for their writer, each
    /// for longer than the longest quiet window, at the end of the last
    /// poll. Waits for no poll.
    pub(crate) fn files_waiting_for_writer(&self) -> Vec<RemotePath> {
        self.waiting_for_writer
            .lock()
            .expect("changes feed writer list mutex poisoned")
            .clone()
    }

    pub(crate) fn manual_handle(&self) -> ManualFeedHandle {
        ManualFeedHandle {
            sender: self.sender.clone(),
            poll_time: self.poll_time.clone(),
        }
    }

    /// The time of this poll. With a native watcher it is the system
    /// clock. A feed that a test drives by hand has the time the test
    /// set, or none.
    fn time_of_poll(&self) -> Option<SystemTime> {
        let set = *self
            .poll_time
            .lock()
            .expect("changes feed poll time mutex poisoned");
        set.or_else(|| {
            self.watch
                .lock()
                .expect("changes feed watch mutex poisoned")
                .watcher
                .is_some()
                .then(SystemTime::now)
        })
    }

    /// Whether a download of `remote_path`, which found the file at
    /// `version`, must wait: the file waits to stay the same here, and
    /// it changed since the last poll or within its quiet window. A
    /// refusal is noted, so the report of the file comes when the
    /// engine tries the download again for it.
    pub(crate) fn refuses_while_written(
        &self,
        remote_path: &RemotePath,
        version: FileVersion,
    ) -> bool {
        let Some(now) = self.time_of_poll() else {
            return false;
        };
        let mut ring = self.ring.lock().expect("changes feed ring mutex poisoned");
        let Some(waiting) = ring.settling.get(remote_path.as_str()) else {
            return false;
        };
        if waiting.seen == Some(version) && waiting.is_quiet(now) {
            return false;
        }
        ring.refusals.insert(remote_path.as_str().to_string());
        true
    }

    /// A download of `remote_path` found the file changed while it read
    /// it. The writes that changed it reach the feed, and their report,
    /// when the file stays the same, starts the download again.
    pub(crate) fn note_refusal(&self, remote_path: &RemotePath) {
        self.ring
            .lock()
            .expect("changes feed ring mutex poisoned")
            .refusals
            .insert(remote_path.as_str().to_string());
    }

    /// The root that the feed reports for now.
    #[cfg(test)]
    pub(crate) fn watched_root(&self) -> Option<PathBuf> {
        self.watch
            .lock()
            .expect("changes feed watch mutex poisoned")
            .root
            .clone()
    }

    /// Has the feed report for the cloud root at `root`, with a native
    /// watcher on it when `native`. A root at another path than at the
    /// start of the watch (the same folder under another spelling, or
    /// another folder) ends that watch, which reports nothing from a
    /// folder that is no longer at its path, and expires every cursor
    /// from before once: they name paths of the root before.
    pub(crate) fn watch_root(&self, root: &Path, native: bool) -> Result<(), ProviderError> {
        loop {
            let mut watch = self
                .watch
                .lock()
                .expect("changes feed watch mutex poisoned");
            match watch.root.as_deref() {
                Some(watched) if watched != root => {
                    // Under the lock of the watch: a call that starts
                    // the next watch finds every cursor expired.
                    self.ring
                        .lock()
                        .expect("changes feed ring mutex poisoned")
                        .start_over_for_another_root();
                    self.folders
                        .lock()
                        .expect("changes feed folder mutex poisoned")
                        .clear();
                    watch.root = None;
                    let ended = watch.watcher.take();
                    drop(watch);
                    #[cfg(test)]
                    WHILE_THE_OLD_WATCH_ENDS
                        .with(|hook| hook.borrow_mut().take().map(|hook| hook()));
                    // Stopped with no lock held: a watcher can wait for
                    // its thread.
                    drop(ended);
                    continue;
                }
                Some(_) if !native || watch.watcher.is_some() => return Ok(()),
                _ => {}
            }
            if native {
                // The feed re-derives change kinds by stat, so a lost
                // event only delays convergence until the next
                // reconcile, but a watcher backend error should still be
                // visible in the logs.
                let on_error = std::sync::Arc::new(|description: &str| {
                    logging::warning(
                        "Filesystem changes-feed watcher reported an error",
                        &[("error", description.to_string())],
                    );
                });
                let started = start_native_watcher_with_error_handler(
                    root.to_path_buf(),
                    self.sender.clone(),
                    Some(on_error),
                )
                .map_err(|error| {
                    ProviderError::transient(format!(
                        "cannot start remote changes watcher on {}: {error}",
                        root.display()
                    ))
                })?;
                watch.watcher = Some(started);
            }
            watch.root = Some(root.to_path_buf());
            return Ok(());
        }
    }

    /// Has the engine walk the folder at `path`, which came. It is one event
    /// too, so that it can be the other half of a removal.
    pub(crate) fn hand_in_a_folder(&self, path: PathBuf) {
        self.to_walk
            .lock()
            .expect("changes feed walk mutex poisoned")
            .insert(path.clone());
        self.hand_in(path, WatchEventKind::Created);
    }

    /// Takes a change of the root that no watcher reports.
    pub(crate) fn hand_in(&self, path: PathBuf, kind: WatchEventKind) {
        let observed_at = self.time_of_poll().unwrap_or_else(SystemTime::now);
        // The receiver lives as long as this feed.
        let _ = self.sender.send(WatchEvent {
            path,
            kind,
            observed_at,
        });
    }

    pub(crate) fn poll_within(
        &self,
        root: &Path,
        tags: &OpIdTagStore,
        edge: &VolumeEdge,
        cursor: Option<&str>,
        max_changes: usize,
    ) -> Result<ChangesPoll, ProviderError> {
        self.drain_watch_events(root, tags, edge);

        let mut ring = self.ring.lock().expect("changes feed ring mutex poisoned");
        let Some(cursor) = cursor else {
            // Baseline: changes before this poll are the reconcile's
            // job; the feed starts reporting from "now".
            ring.lost_events = false;
            ring.mark_baseline();
            // The scan that follows lists every folder again, and its
            // prints are the ones to trust.
            self.folders
                .lock()
                .expect("changes feed folder mutex poisoned")
                .clear();
            return Ok(ChangesPoll::Page(RemoteChangesPage {
                changes: Vec::new(),
                next_cursor: ring.head_cursor().to_string(),
                root_changed: false,
                has_more: false,
            }));
        };
        if ring.lost_events {
            ring.lost_events = false;
            return Ok(ChangesPoll::CursorExpired);
        }

        let Ok(cursor) = cursor.parse::<u64>() else {
            return Ok(ChangesPoll::CursorExpired);
        };
        if cursor > ring.head_cursor() || cursor + 1 < ring.floor_sequence() {
            return Ok(ChangesPoll::CursorExpired);
        }

        let mut changes = Vec::new();
        let mut next_cursor = cursor;
        for (sequence, change) in ring.entries.iter() {
            if *sequence <= cursor {
                continue;
            }
            if changes.len() >= max_changes {
                break;
            }
            changes.push(change.clone());
            next_cursor = *sequence;
        }
        Ok(ChangesPoll::Page(RemoteChangesPage {
            changes,
            next_cursor: next_cursor.to_string(),
            root_changed: false,
            has_more: next_cursor < ring.head_cursor(),
        }))
    }

    fn drain_watch_events(&self, root: &Path, tags: &OpIdTagStore, edge: &VolumeEdge) {
        // Read before the ring is locked: a new watch locks the ring
        // while it holds the lock of the watch.
        let now = self.time_of_poll();
        let receiver = self
            .receiver
            .lock()
            .expect("changes feed receiver mutex poisoned");
        let mut ring = self.ring.lock().expect("changes feed ring mutex poisoned");
        let mut folders = self
            .folders
            .lock()
            .expect("changes feed folder mutex poisoned");
        let events: Vec<WatchEvent> = receiver.try_iter().collect();
        // When an object that is gone now was found gone: at this poll.
        // The newest thing the watcher said in this batch is the least
        // that time can be, for a feed with no clock.
        if let Some(newest) = events.iter().map(|event| event.observed_at).max() {
            let found_gone_at = now.map_or(newest, |now| now.max(newest));
            let to_walk = std::mem::take(
                &mut *self
                    .to_walk
                    .lock()
                    .expect("changes feed walk mutex poisoned"),
            );
            let batch = Batch {
                root,
                tags,
                edge,
                now,
                found_gone_at,
                to_walk: &to_walk,
            };
            batch.take(&mut ring, &mut folders, events);
            // After the moves of the batch: the walk is of the new place.
            for folder in &to_walk {
                if let Some(path) = RemotePath::from_local(root, folder) {
                    ring.push(change_of(
                        &path,
                        RemoteChangeKind::FolderMoved,
                        found_gone_at,
                    ));
                }
            }
        }
        if let Some(now) = now {
            ring.release_settled(root, tags, edge, &mut folders, now);
            let waiting = ring.writes_waiting_longer_than(
                now,
                Duration::from_millis(constants::engine::MAX_DEBOUNCE_WINDOW_MILLIS),
            );
            *self
                .waiting_for_writer
                .lock()
                .expect("changes feed writer list mutex poisoned") = waiting;
        }
        ring.note_mount_points(edge, now.unwrap_or_else(SystemTime::now));
    }
}

/// One batch of watcher events, and what the poll that takes it knows.
struct Batch<'a> {
    root: &'a Path,
    tags: &'a OpIdTagStore,
    edge: &'a VolumeEdge,
    now: Option<SystemTime>,
    /// When an object that is gone now was found gone.
    found_gone_at: SystemTime,
    /// The folders that the engine walks, so the feed does not.
    to_walk: &'a BTreeSet<PathBuf>,
}

/// A folder that appeared and the removed folder that it is.
struct FolderPair {
    from: RemotePath,
    to: RemotePath,
    /// The id of the folder that the pairing looked at. Another folder can
    /// have the path when the move is reported.
    id: Option<String>,
    node: NodeId,
    first: FirstEntries,
    children: Vec<(String, bool)>,
}

/// The removals that wait and that can be a folder that got another
/// name, and the node tag of the cloud root, which ends the chain of
/// each print.
struct RemovedFolders {
    keys: Vec<String>,
    root: u32,
}

/// Whether `path` is a path under `folder`.
fn is_under(path: &RemotePath, folder: &RemotePath) -> bool {
    path.as_str()
        .strip_prefix(folder.as_str())
        .is_some_and(|rest| rest.starts_with('/'))
}

fn is_at_or_under(path: &RemotePath, folder: &RemotePath) -> bool {
    path == folder || is_under(path, folder)
}

/// `path` with the folder `from` on its way replaced by `to`. None when
/// `path` is not under `from`.
fn moved_with(path: &RemotePath, from: &RemotePath, to: &RemotePath) -> Option<RemotePath> {
    let rest = path
        .as_str()
        .strip_prefix(from.as_str())?
        .strip_prefix('/')?;
    RemotePath::new(format!("{}/{rest}", to.as_str())).ok()
}

impl Batch<'_> {
    /// Puts the changes of the batch into the ring, or into the files
    /// that wait to stay the same. A folder that appeared is taken after
    /// the other events, so that a removal of the batch can be the other
    /// half of its rename in either order.
    fn take(&self, ring: &mut FeedRing, folders: &mut FolderPrints, events: Vec<WatchEvent>) {
        let root = self.root;
        let mut appeared = Vec::new();
        let mut appeared_paths = HashSet::new();
        let mut made_again = BTreeSet::new();
        // The folders that hold a path of the batch: an entry of each
        // changed, so its print may have changed.
        let mut touched = BTreeSet::new();
        for event in events {
            logging::debug(
                "Changes-feed watcher event",
                &[
                    ("path", event.path.display().to_string()),
                    ("kind", format!("{:?}", event.kind)),
                ],
            );
            if event.path == root && event.kind == WatchEventKind::Other {
                // Dropped events, or the root itself changed; either
                // way the ring may be missing changes.
                logging::info(
                    "The cloud root watcher asked for a rescan; the next poll expires the cursor",
                    &[("root", root.display().to_string())],
                );
                ring.lost_events = true;
                continue;
            }
            if self.edge.path_is_beyond(&event.path) {
                // A disk mounted at a folder of the cloud folder: the
                // mount point itself, or a path of the disk. Nothing
                // there is an object of the cloud folder. A path that
                // is not on the disk says nothing either about the
                // object that the disk hides under the same name.
                continue;
            }
            if let Some(folder) = event.path.parent() {
                touched.insert(folder.to_path_buf());
            }
            // A disk that left its mount point has its own report.
            let had_a_disk =
                (ring.mount_points.as_ref()).is_some_and(|points| points.contains(&event.path));
            if !had_a_disk && let Some(folder) = folder_made_again(root, folders, &event) {
                made_again.insert(folder);
            }
            if directory_appeared(root, &event) {
                // The paths of the files take the spelling that the
                // folder stores, as the path of an event does, so a
                // download that asks for one finds it. A print under
                // another spelling is the print of no folder.
                let stored = match vapor_shared::paths::stored_spelling(&event.path) {
                    vapor_shared::paths::StoredSpelling::Other(stored)
                        if stored.starts_with(root) =>
                    {
                        if let Some(spelled) = RemotePath::from_local(root, &event.path) {
                            folders.forget(spelled.as_str());
                        }
                        stored
                    }
                    _ => event.path.clone(),
                };
                // One look at a folder, whatever the events of it.
                if appeared_paths.insert(stored.clone()) {
                    appeared.push((stored, event.observed_at));
                }
                continue;
            }
            if let Some(change) = normalize_watch_event(
                root,
                self.tags,
                self.edge,
                folders,
                event,
                self.found_gone_at,
            ) {
                if change.kind == RemoteChangeKind::CreatedOrModified {
                    // A file is at the path now: a print there is the
                    // print of a folder that left.
                    folders.forget(change.path.as_str());
                }
                ring.take(change, self.now);
            }
        }
        let mut reads = BatchReads::of_a_poll();
        if !appeared.is_empty() {
            self.take_appeared_folders(ring, folders, &mut reads, appeared);
        }
        if ring.lost_events {
            // A change that the watcher dropped can be in any folder:
            // no print is trusted, and the scan that follows the next
            // poll gives them back.
            folders.clear();
            return;
        }
        // The event of a file can come a poll before the ones of its folder.
        made_again.extend(
            (touched.iter())
                .filter_map(|folder| self.read_print_again(folders, &mut reads, folder)),
        );
        // After the moves of the batch, which can bring the folder. A removal of the old folder
        // that waits ends here, so the folder is not reported twice.
        for folder in &made_again {
            let kind = RemoteChangeKind::FolderMoved;
            ring.take(change_of(folder, kind, self.found_gone_at), self.now);
        }
    }

    /// The directories that appeared (created, renamed in), by the
    /// spelling that each stores. One that is a folder of a removal
    /// that waits, under another path, is one move. Else it may already
    /// hold files the watcher never reported: on inotify anything that
    /// lands before the new watch is attached, on every backend the
    /// contents of a moved tree. They are reported as the changes the
    /// watcher would have delivered one by one. A tree larger than the
    /// ring rolls the cursor over, which the engine answers with a
    /// reconcile.
    fn take_appeared_folders(
        &self,
        ring: &mut FeedRing,
        folders: &mut FolderPrints,
        reads: &mut BatchReads,
        appeared: Vec<(PathBuf, SystemTime)>,
    ) {
        let (root, now) = (self.root, self.now);
        let mut keys: Vec<String> = ring
            .settling
            .iter()
            .filter(|(key, waiting)| {
                waiting.seen.is_none() && !waiting.before_baseline && folders.may_pair(key)
            })
            .map(|(key, _)| key.clone())
            .collect();
        let root_node = if keys.is_empty() {
            None
        } else {
            node_tag_at(root)
        };
        if root_node.is_none() {
            keys.clear();
        }
        let mut removed = RemovedFolders {
            keys,
            root: root_node.unwrap_or_default(),
        };
        // Each folder is looked at before a moved tree is read, so the
        // reads of the poll go to these looks first.
        let mut pairs = Vec::new();
        let mut walks = Vec::new();
        for (folder, observed_at) in appeared {
            let pair = RemotePath::from_local(root, &folder)
                .and_then(|to| self.folder_it_was(ring, folders, &removed, reads, &folder, to));
            match pair {
                Some(pair) => {
                    removed.keys.retain(|key| key != pair.from.as_str());
                    pairs.push((pair, observed_at));
                }
                None => walks.push((folder, observed_at)),
            }
        }
        // The engine makes the moves on this device one after the
        // other, and a folder that an earlier move carried has the path
        // that the move gave it. A move goes when no move that is left
        // makes a folder above its new path, and no folder that is left
        // to move is at its new path or above it. Moves that wait on
        // each other, as for two folders that swap names, are walked
        // file by file. The moves come before the files of the folders
        // that are walked, which can be in them.
        let on_device = |made: &[(RemotePath, RemotePath)], from: &RemotePath| {
            made.iter().fold(from.clone(), |from, (before, after)| {
                moved_with(&from, before, after).unwrap_or(from)
            })
        };
        let mut made: Vec<(RemotePath, RemotePath)> = Vec::with_capacity(pairs.len());
        let mut ordered = Vec::with_capacity(pairs.len());
        while !pairs.is_empty() {
            let ready = (0..pairs.len()).find(|&at| {
                let to = &pairs[at].0.to;
                pairs.iter().enumerate().all(|(other_at, (other, _))| {
                    other_at == at
                        || !(is_under(to, &other.to)
                            || is_at_or_under(to, &on_device(&made, &other.from)))
                })
            });
            let Some(ready) = ready else {
                for (pair, observed_at) in pairs.drain(..) {
                    logging::info(
                        "Folders of the cloud folder took each other's places; each is reported file by file",
                        &[
                            ("from", pair.from.as_str().to_string()),
                            ("to", pair.to.as_str().to_string()),
                        ],
                    );
                    walks.push((pair.to.to_local(root), observed_at));
                }
                break;
            };
            let (pair, observed_at) = pairs.remove(ready);
            let from = on_device(&made, &pair.from);
            made.push((from.clone(), pair.to.clone()));
            ordered.push((pair, from, observed_at));
        }
        let moves: Vec<(RemotePath, RemotePath)> = ordered
            .iter()
            .map(|(pair, ..)| (pair.from.clone(), pair.to.clone()))
            .collect();
        for (carried, at) in ring.carry_waiting_paths(folders, &moves) {
            // A folder that got its name in the folder before the move
            // has its old name on this device. Its files are reported,
            // as for a folder that appeared.
            let local = carried.to_local(root);
            if fs::symlink_metadata(&local).is_ok_and(|metadata| {
                metadata.is_dir() && !self.edge.entry_is_beyond(&local, &metadata)
            }) && !walks.iter().any(|(walked, _)| *walked == local)
            {
                walks.push((local, ordered[at].2));
            }
        }
        // Every old path loses its print before a new path gets one: a
        // new path can be the old path of another move.
        for (pair, ..) in &ordered {
            folders.forget(pair.from.as_str());
        }
        let mut moved = Vec::with_capacity(ordered.len());
        for (pair, from, observed_at) in ordered {
            match pair.to.to_local(root).parent().and_then(node_tag_at) {
                Some(parent) => {
                    folders.note(pair.to.as_str(), pair.node, parent, Some(&pair.first));
                }
                None => folders.forget(pair.to.as_str()),
            }
            reads.read.insert(path_key(pair.to.as_str()));
            logging::info(
                "A folder of the cloud folder got another name; it is reported as one move",
                &[
                    ("from", from.as_str().to_string()),
                    ("to", pair.to.as_str().to_string()),
                ],
            );
            ring.push(RemoteChange {
                path: pair.to.clone(),
                kind: RemoteChangeKind::Moved {
                    from,
                    entry_kind: crate::RemoteEntryKind::Directory,
                },
                observed_at,
                op_id: None,
                content_hash: None,
                size_bytes: None,
                modified_at: None,
                id: pair.id.clone(),
                changed_at: None,
            });
            moved.push(pair);
        }
        for (folder, observed_at) in walks {
            if self.to_walk.contains(&folder) {
                continue;
            }
            let mut reported = 0usize;
            self.report_directory_files(
                folders,
                reads,
                &folder,
                folder.parent().and_then(node_tag_at),
                observed_at,
                &mut |change| {
                    reported += 1;
                    ring.take(change, now);
                },
            );
            logging::debug(
                "Changes-feed directory appeared; reported its files",
                &[
                    ("path", folder.display().to_string()),
                    ("files", reported.to_string()),
                ],
            );
        }
        for pair in moved {
            self.read_moved_tree(folders, reads, pair);
        }
    }

    /// The removed folder that the folder at `folder`, the path `to`,
    /// is: the one removal that still waits whose print is the print of
    /// this folder at that path, under a chain of folders that are
    /// still in place. With none, or with more than one, or with no
    /// read left to the poll, the folder is a new one.
    fn folder_it_was(
        &self,
        ring: &FeedRing,
        folders: &FolderPrints,
        removed: &RemovedFolders,
        reads: &mut BatchReads,
        folder: &Path,
        to: RemotePath,
    ) -> Option<FolderPair> {
        // A folder back at its own path is no move: it is walked. With
        // no removal that can be a folder, no look is made.
        if removed.keys.iter().all(|key| key == to.as_str()) {
            return None;
        }
        let mut names_left = constants::provider::CHANGES_FEED_NAMES_READ_PER_LOOK;
        let FolderRead::Read {
            metadata,
            node,
            first,
            children,
        } = read_folder(
            self.edge,
            folder,
            &to,
            &mut reads.folders_left,
            &mut names_left,
        )
        else {
            return None;
        };
        #[cfg(test)]
        AFTER_THE_LOOK_AT_A_FOLDER.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
        let mut matches = removed
            .keys
            .iter()
            .filter(|key| key.as_str() != to.as_str())
            .filter_map(|key| {
                let waiting = ring.settling.get(key)?;
                (waiting.seen.is_none() && folders.was_at(key, node, &first, removed.root))
                    .then(|| waiting.remote_path.clone())
            });
        let from = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(FolderPair {
            from,
            to,
            id: FolderIds::on_the_volume_of(folder).of(&metadata),
            node,
            first,
            children,
        })
    }

    /// Reads the folders of the tree that moved, in breadth order: each
    /// gets its print under its new path and loses the one of its old
    /// path, and a file loses a print that its path held. A folder that
    /// the reads left to the poll do not cover is not read: the print
    /// of its old path is under a folder whose print is gone, so it
    /// pairs nothing, and its new path pairs again after a listing.
    fn read_moved_tree(
        &self,
        folders: &mut FolderPrints,
        reads: &mut BatchReads,
        pair: FolderPair,
    ) {
        let mut queue = VecDeque::new();
        let mut next = Some((pair.from, pair.to, node_tag(pair.node), pair.children));
        loop {
            if let Some((from, to, node, children)) = next.take() {
                for (name, is_folder) in children {
                    let (Ok(old), Ok(new)) = (from.join(&name), to.join(&name)) else {
                        continue;
                    };
                    if is_folder {
                        queue.push_back((old, new, node));
                    } else {
                        folders.forget(new.as_str());
                    }
                }
            }
            let Some((old, new, parent)) = queue.pop_front() else {
                return;
            };
            folders.forget(old.as_str());
            match read_folder(
                self.edge,
                &new.to_local(self.root),
                &new,
                &mut reads.folders_left,
                &mut reads.names_left,
            ) {
                FolderRead::Read {
                    node,
                    first,
                    children,
                    ..
                } => {
                    folders.note(new.as_str(), node, parent, Some(&first));
                    reads.read.insert(path_key(new.as_str()));
                    next = Some((old, new, node_tag(node), children));
                }
                FolderRead::NoFolder => folders.forget(new.as_str()),
                FolderRead::Unreadable { node } => {
                    folders.note(new.as_str(), node, parent, None);
                }
                FolderRead::OverBudget { .. } => {
                    logging::info(
                        "A moved folder of the cloud folder holds more folders than one poll reads; a folder in it that was not read pairs again after a listing reads it",
                        &[("first_not_read", new.as_str().to_string())],
                    );
                    for (_, new, _) in std::iter::once((old, new, parent)).chain(queue) {
                        folders.forget(new.as_str());
                    }
                    return;
                }
            }
        }
    }

    /// Reads the print of `folder` again where the feed keeps one and
    /// this batch did not read it. A folder that is gone keeps its
    /// print: it can be the first half of a rename whose second half a
    /// later batch brings. A folder that the reads left to the poll do
    /// not cover loses the evidence of its entries, which a listing
    /// gives back, and keeps its node, so the folders under it still
    /// pair. Gives the folder when the print was of another one, as
    /// [`folder_made_again`] does.
    fn read_print_again(
        &self,
        folders: &mut FolderPrints,
        reads: &mut BatchReads,
        folder: &Path,
    ) -> Option<RemotePath> {
        let remote = RemotePath::from_local(self.root, folder)?;
        if remote.is_root()
            || !folders.holds(remote.as_str())
            || reads.read.contains(&path_key(remote.as_str()))
        {
            return None;
        }
        let (node, first) = match read_folder(
            self.edge,
            folder,
            &remote,
            &mut reads.folders_left,
            &mut reads.names_left,
        ) {
            FolderRead::Read { node, first, .. } => (node, Some(first)),
            FolderRead::NoFolder => return None,
            FolderRead::OverBudget { node } | FolderRead::Unreadable { node } => (node, None),
        };
        let is_another = folders.is_of_another(remote.as_str(), node);
        match folder.parent().and_then(node_tag_at) {
            Some(parent) => folders.note(remote.as_str(), node, parent, first.as_ref()),
            None => folders.forget(remote.as_str()),
        }
        is_another.then_some(remote)
    }
}

/// The folder at the path of `event`, when another folder was there before: the event says
/// that something went from the path, or the print there is of another folder. No event names
/// what the old folder held when it left as a whole, so the engine compares the new one with
/// what this device has.
fn folder_made_again(
    root: &Path,
    folders: &FolderPrints,
    event: &WatchEvent,
) -> Option<RemotePath> {
    let path = RemotePath::from_local(root, &event.path)?;
    let went = event.kind == WatchEventKind::Removed;
    if !(went || folders.holds(path.as_str())) || !is_a_folder_of_the_root(root, &event.path) {
        return None;
    }
    let node = || node_of_metadata(&fs::symlink_metadata(&event.path).ok()?);
    (went || node().is_some_and(|node| folders.is_of_another(path.as_str(), node))).then_some(path)
}

/// A `Created`, `Renamed`, or `Other` event whose path is now a
/// directory strictly inside the root.
fn directory_appeared(root: &Path, event: &WatchEvent) -> bool {
    matches!(
        event.kind,
        WatchEventKind::Created | WatchEventKind::Renamed | WatchEventKind::Other
    ) && is_a_folder_of_the_root(root, &event.path)
}

/// Whether a directory strictly inside the root is at `path` now.
fn is_a_folder_of_the_root(root: &Path, path: &Path) -> bool {
    path != root
        // No name on the way is one of Vapor's own: a folder that
        // appears in the trash of the cloud root is not walked.
        && path.strip_prefix(root).is_ok_and(|inside| {
            inside.components().all(|name| {
                name.as_os_str()
                    .to_str()
                    .is_some_and(|name| !is_internal_file_name(name))
            })
        })
        && fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

impl Batch<'_> {
    /// Walks `directory`, which the folder with the node tag `parent`
    /// holds, and hands one `CreatedOrModified` change per regular file
    /// to `sink`, skipping symlinks, internal names, and a folder that a
    /// disk is mounted at. The print of each folder it reads goes to
    /// `folders`, and a file drops a print that its path held.
    fn report_directory_files(
        &self,
        folders: &mut FolderPrints,
        reads: &mut BatchReads,
        directory: &Path,
        parent: Option<u32>,
        observed_at: SystemTime,
        sink: &mut dyn FnMut(RemoteChange),
    ) {
        let (root, edge) = (self.root, self.edge);
        let remote = RemotePath::from_local(root, directory).filter(|remote| !remote.is_root());
        let node = fs::symlink_metadata(directory)
            .ok()
            .and_then(|metadata| node_of_metadata(&metadata));
        // The folder is noted before the folders in it, which take its
        // placement for their parent. A folder that cannot be read keeps
        // its place in the chain when it is the folder of the print, and
        // breaks it when it is another one.
        if let (Some(remote), Some(node), Some(parent)) = (&remote, node, parent) {
            folders.note(remote.as_str(), node, parent, None);
        }
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        let mut first = FirstEntries::default();
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = claim::metadata_at(&path) else {
                continue;
            };
            if metadata.file_type().is_symlink() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if is_internal_file_name(name) {
                continue;
            }
            if edge.entry_is_beyond(&path, &metadata) {
                continue;
            }
            if remote
                .as_ref()
                .is_some_and(|remote| remote.join(name).is_ok())
            {
                first.offer(name, &metadata);
            }
            if metadata.is_dir() {
                self.report_directory_files(
                    folders,
                    reads,
                    &path,
                    node.map(node_tag),
                    observed_at,
                    sink,
                );
                continue;
            }
            if !metadata.is_file() {
                // A pipe, a socket, a device: not an object.
                continue;
            }
            let Some(remote_path) = RemotePath::from_local(root, &path) else {
                continue;
            };
            folders.forget(remote_path.as_str());
            sink(RemoteChange {
                path: remote_path,
                kind: RemoteChangeKind::CreatedOrModified,
                observed_at,
                op_id: self.tags.read_op_id(&path),
                content_hash: None,
                size_bytes: Some(metadata.len()),
                modified_at: metadata.modified().ok(),
                id: None,
                changed_at: None,
            });
        }
        if let (Some(remote), Some(node), Some(parent)) = (remote, node, parent) {
            folders.note(remote.as_str(), node, parent, Some(&first));
            reads.read.insert(path_key(remote.as_str()));
        }
    }
}

/// Maps a raw watch event onto a feed change. `None` drops the event:
/// paths outside the root, the root itself, internal temp/side-files,
/// symlinks, and directory events (directories materialize through
/// their children or reconcile). `found_gone_at` is the time of the
/// poll that reads the event: when an object that is gone was found
/// gone. A link, a pipe, or a socket at the path drops the print of a
/// folder there from `folders`.
fn normalize_watch_event(
    root: &Path,
    tags: &OpIdTagStore,
    edge: &VolumeEdge,
    folders: &mut FolderPrints,
    event: WatchEvent,
    found_gone_at: SystemTime,
) -> Option<RemoteChange> {
    let name_os = event.path.file_name()?;
    let Some(name) = name_os.to_str() else {
        // Non-UTF-8 names are unrepresentable (RemotePath is UTF-8). macOS
        // enforces UTF-8 at creation, so this is near-unreachable there;
        // log it so a missing file on another filesystem is diagnosable
        // instead of silently absent.
        logging::warning(
            "Skipping watch event for a non-UTF-8 path (cannot be synced)",
            &[("path", event.path.to_string_lossy().into_owned())],
        );
        return None;
    };
    if is_internal_file_name(name) {
        return None;
    }
    let mut remote_path = RemotePath::from_local(root, &event.path)?;
    if super::has_internal_segment(&remote_path) {
        return None;
    }
    // A volume that folds names answers for every spelling of one. The
    // change is about the object the folder stores, so it carries the
    // stored spelling: after a rename that changes only the case, the
    // event for the old name must not read as a change of an object
    // that is not there.
    if let vapor_shared::paths::StoredSpelling::Other(stored) =
        vapor_shared::paths::stored_spelling(&event.path)
    {
        // A print under a spelling that the volume does not store is
        // the print of a folder that left.
        folders.forget(remote_path.as_str());
        let depth = remote_path.as_str().split('/').count();
        let stored_tail: Vec<_> = stored.components().rev().take(depth).collect();
        let respelled = stored_tail
            .into_iter()
            .rev()
            .fold(root.to_path_buf(), |path, component| path.join(component));
        remote_path = RemotePath::from_local(root, &respelled)?;
    }

    match claim::metadata_at(&event.path) {
        Ok(metadata) => {
            // Regular files only: a link, a folder, a pipe, a socket,
            // and a device are not objects of the cloud folder.
            if !metadata.file_type().is_file() {
                if !metadata.is_dir() {
                    // A print at the path is the print of a folder
                    // that left.
                    folders.forget(remote_path.as_str());
                }
                return None;
            }
            // A disk that was mounted over the path since the look at
            // the start of this poll: the file is one of the disk.
            if edge.entry_is_beyond(&event.path, &metadata) {
                return None;
            }
            let op_id = tags.read_op_id(&event.path);
            Some(RemoteChange {
                path: remote_path,
                kind: RemoteChangeKind::CreatedOrModified,
                observed_at: event.observed_at,
                op_id,
                content_hash: None,
                size_bytes: Some(metadata.len()),
                modified_at: metadata.modified().ok(),
                id: None,
                changed_at: None,
            })
        }
        // `NotADirectory` means an ancestor of the path is now a file, so
        // the object cannot exist any more than a `NotFound` one can.
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || error.kind() == io::ErrorKind::NotADirectory =>
        {
            // A disk that was mounted over the path since the look at
            // the start of this poll makes the object under it look
            // gone. That is no removal.
            if edge.path_is_beyond_now(&event.path) {
                return None;
            }
            // A removal event carries the time the removal was seen.
            // Any other event of an object that is gone now was read
            // too late: it says that the object was there at that time,
            // and the removal came after it. The engine waits with a removal
            // that is older than the last sync of its path, so the time
            // of a create or a write must not stand in for the time of
            // the removal. Such a change gets the time of this poll,
            // which found the object gone. The watcher can fold the
            // write and the removal into one event, and then no later
            // event carries the time of the removal.
            let observed_at = if event.kind == WatchEventKind::Removed {
                event.observed_at
            } else {
                found_gone_at
            };
            Some(RemoteChange {
                path: remote_path,
                kind: RemoteChangeKind::Removed,
                observed_at,
                op_id: None,
                content_hash: None,
                size_bytes: None,
                modified_at: None,
                id: None,
                changed_at: None,
            })
        }
        // A transient stat failure (EACCES during a permission change,
        // EIO on a network mount) must not silently drop the change: the
        // event is already consumed from the watch channel, so dropping it
        // loses the change until the next reconcile (which has no periodic
        // cadence). Emit optimistically; the engine re-stats before acting.
        Err(error) => {
            logging::warning(
                "Emitting a watch event optimistically after a non-fatal stat failure",
                &[
                    ("path", remote_path.as_str().to_string()),
                    ("error", error.to_string()),
                ],
            );
            Some(RemoteChange {
                path: remote_path,
                kind: RemoteChangeKind::CreatedOrModified,
                observed_at: event.observed_at,
                op_id: None,
                content_hash: None,
                size_bytes: None,
                modified_at: None,
                id: None,
                changed_at: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;
    use vapor_platform::fs_caps::InMemoryFilesystemCapabilities;

    #[test]
    fn the_count_of_files_waiting_for_their_writer_waits_for_no_poll() {
        let feed = Arc::new(ChangesFeed::new());
        // A poll holds the ring while it reads the files that wait.
        let _poll = feed.ring.lock().expect("the ring");
        let (sender, receiver) = std::sync::mpsc::channel();
        let reader = feed.clone();
        std::thread::spawn(move || {
            let _ = sender.send(reader.files_waiting_for_writer().len());
        });
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(5)),
            Ok(0),
            "the tick thread reads the count while a poll runs"
        );
    }

    fn feed_fixture() -> (
        tempfile::TempDir,
        ChangesFeed,
        ManualFeedHandle,
        OpIdTagStore,
    ) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let feed = ChangesFeed::new();
        let handle = feed.manual_handle();
        let tags = OpIdTagStore::new(Arc::new(InMemoryFilesystemCapabilities::default()));
        (dir, feed, handle, tags)
    }

    fn ts(offset_ms: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(1_750_000_000_000 + offset_ms)
    }

    /// A poll of a root that has no disk mounted inside it.
    trait PollWithNoDisk {
        fn poll(
            &self,
            root: &Path,
            tags: &OpIdTagStore,
            cursor: Option<&str>,
            max_changes: usize,
        ) -> Result<ChangesPoll, ProviderError>;
    }

    impl PollWithNoDisk for ChangesFeed {
        fn poll(
            &self,
            root: &Path,
            tags: &OpIdTagStore,
            cursor: Option<&str>,
            max_changes: usize,
        ) -> Result<ChangesPoll, ProviderError> {
            self.poll_within(
                root,
                tags,
                &VolumeEdge::with_no_mount(root),
                cursor,
                max_changes,
            )
        }
    }

    fn expect_page(poll: ChangesPoll) -> RemoteChangesPage {
        match poll {
            ChangesPoll::Page(page) => page,
            ChangesPoll::CursorExpired => panic!("expected a page, got CursorExpired"),
        }
    }

    #[test]
    fn baseline_then_incremental_polls_deliver_new_changes() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();

        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));
        assert!(baseline.changes.is_empty());

        std::fs::write(root.join("a.txt"), b"a").expect("seed a");
        handle.emit_created(root.join("a.txt"), ts(0));

        let page = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("first increment"),
        );
        assert_eq!(page.changes.len(), 1);
        assert_eq!(page.changes[0].path.as_str(), "a.txt");
        assert_eq!(page.changes[0].kind, RemoteChangeKind::CreatedOrModified);

        // Nothing new: empty page, cursor stable.
        let idle = expect_page(
            feed.poll(root, &tags, Some(&page.next_cursor), 100)
                .expect("idle poll"),
        );
        assert!(idle.changes.is_empty());
        assert_eq!(idle.next_cursor, page.next_cursor);
    }

    #[test]
    fn removed_files_surface_as_removed_changes() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));

        handle.emit_removed(root.join("gone.txt"), ts(10));
        let page = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );
        assert_eq!(page.changes.len(), 1);
        assert_eq!(page.changes[0].kind, RemoteChangeKind::Removed);
    }

    #[test]
    fn an_old_event_of_an_object_that_is_gone_is_not_an_old_removal() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));

        // The feed is read after the object went: the events of its
        // upload are still unread, and the event of its removal follows
        // them in the same batch.
        handle.emit_created(root.join("report.txt"), ts(0));
        handle.emit_modified(root.join("report.txt"), ts(5));
        handle.emit_removed(root.join("report.txt"), ts(9_000));
        // A removal that was seen at its own time keeps that time.
        handle.emit_removed(root.join("other.txt"), ts(40));
        let page = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );

        let times: Vec<(&str, RemoteChangeKind, SystemTime)> = page
            .changes
            .iter()
            .map(|change| {
                (
                    change.path.as_str(),
                    change.kind.clone(),
                    change.observed_at,
                )
            })
            .collect();
        assert_eq!(
            times,
            vec![
                ("report.txt", RemoteChangeKind::Removed, ts(9_000)),
                ("report.txt", RemoteChangeKind::Removed, ts(9_000)),
                ("report.txt", RemoteChangeKind::Removed, ts(9_000)),
                ("other.txt", RemoteChangeKind::Removed, ts(40)),
            ],
            "no removal of report.txt is older than the last time it was known to be there"
        );
    }

    #[test]
    fn an_object_found_gone_by_a_poll_was_removed_no_earlier_than_that_poll() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));

        // The watcher folded the write of an upload and the removal
        // that followed it into one event, with the time of the write.
        // The upload was recorded as synced after that time, so a
        // removal dated by the event would be dropped as older than the
        // last sync. The poll that finds the object gone dates it.
        handle.emit_modified(root.join("report.txt"), ts(5));
        handle.set_poll_time(ts(30_000));
        let page = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );
        // A removal waits one quiet window, as on this device, and keeps
        // its time.
        assert!(page.changes.is_empty());
        handle.set_poll_time(ts(31_000));
        let page = expect_page(
            feed.poll(root, &tags, Some(&page.next_cursor), 100)
                .expect("poll"),
        );
        assert_eq!(page.changes.len(), 1);
        assert_eq!(page.changes[0].kind, RemoteChangeKind::Removed);
        assert_eq!(page.changes[0].observed_at, ts(30_000));

        // A removal that the watcher reported keeps its own time, and a
        // clock that is behind the events never moves a change back.
        handle.emit_removed(root.join("seen.txt"), ts(31_000));
        handle.emit_created(root.join("late.txt"), ts(90_000));
        handle.set_poll_time(ts(32_000));
        let page = expect_page(
            feed.poll(root, &tags, Some(&page.next_cursor), 100)
                .expect("poll"),
        );
        assert!(page.changes.is_empty());
        handle.set_poll_time(ts(33_000));
        let page = expect_page(
            feed.poll(root, &tags, Some(&page.next_cursor), 100)
                .expect("poll"),
        );
        let times: Vec<(&str, SystemTime)> = page
            .changes
            .iter()
            .map(|change| (change.path.as_str(), change.observed_at))
            .collect();
        assert_eq!(
            times,
            vec![("seen.txt", ts(31_000)), ("late.txt", ts(90_000))]
        );
    }

    #[test]
    fn an_event_for_another_spelling_reports_the_name_the_folder_stores() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));

        std::fs::create_dir(root.join("Docs")).expect("folder");
        std::fs::write(root.join("Docs/Report.txt"), b"quarterly").expect("file");
        // A watcher reports the spelling the writer used, which is not
        // always the one the folder keeps.
        handle.emit_modified(root.join("docs/report.txt"), ts(10));
        let page = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );

        assert_eq!(page.changes.len(), 1);
        let folds_case = root.join("docs/report.txt").exists();
        if folds_case {
            assert_eq!(page.changes[0].path.as_str(), "Docs/Report.txt");
            assert_eq!(page.changes[0].kind, RemoteChangeKind::CreatedOrModified);
            assert_eq!(page.changes[0].size_bytes, Some(9));
        } else {
            // A volume that keeps the spellings apart holds no such file.
            assert_eq!(page.changes[0].path.as_str(), "docs/report.txt");
            assert_eq!(page.changes[0].kind, RemoteChangeKind::Removed);
        }
    }

    #[test]
    fn anything_under_a_vapor_directory_is_invisible_to_the_feed() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));

        std::fs::create_dir_all(root.join(".vapor/trash/default/1-0000")).expect("dirs");
        std::fs::write(root.join(".vapor/trash/default/1-0000/keep.txt"), b"x").expect("file");
        std::fs::write(root.join(".vaporignore"), b"build/\n").expect("ignore file");
        handle.emit_created(root.join(".vapor"), ts(1));
        handle.emit_created(root.join(".vapor/trash/default/1-0000/keep.txt"), ts(2));
        handle.emit_created(root.join(".vaporignore"), ts(3));

        let page = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );
        let paths: Vec<&str> = page
            .changes
            .iter()
            .map(|change| change.path.as_str())
            .collect();
        assert_eq!(paths, vec![".vaporignore"]);
    }

    #[test]
    fn dropped_watcher_events_expire_the_cursor_once() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));

        handle.emit(root.to_path_buf(), WatchEventKind::Other, ts(1));
        assert!(matches!(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("poll"),
            ChangesPoll::CursorExpired
        ));
        // The re-baseline clears it, and the feed is a feed again.
        let fresh = expect_page(feed.poll(root, &tags, None, 100).expect("re-baseline"));
        std::fs::write(root.join("after.txt"), b"x").expect("file");
        handle.emit_created(root.join("after.txt"), ts(2));
        let page = expect_page(
            feed.poll(root, &tags, Some(&fresh.next_cursor), 100)
                .expect("poll"),
        );
        assert_eq!(page.changes.len(), 1);
        assert_eq!(page.changes[0].path.as_str(), "after.txt");
    }

    #[test]
    fn a_directory_that_appeared_reports_its_files() {
        // The watcher said only "2026 was created": the file moved
        // into it landed before its watch existed. The feed reports
        // what is inside, nested directories included, and skips the
        // internal side-files.
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));

        std::fs::create_dir_all(root.join("2026/raw")).expect("dirs");
        std::fs::write(root.join("2026/footage-renamed.raw"), b"frames").expect("file");
        std::fs::write(root.join("2026/raw/take-2.raw"), b"more").expect("nested file");
        std::fs::write(
            root.join("2026")
                .join(format!("{}scratch", constants::provider::TEMP_FILE_PREFIX)),
            b"staging",
        )
        .expect("internal file");
        handle.emit_created(root.join("2026"), ts(5));

        let page = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );
        let mut paths: Vec<&str> = page
            .changes
            .iter()
            .map(|change| change.path.as_str())
            .collect();
        paths.sort_unstable();
        assert_eq!(
            paths,
            vec!["2026/footage-renamed.raw", "2026/raw/take-2.raw"]
        );
        assert!(
            page.changes
                .iter()
                .all(|change| change.kind == RemoteChangeKind::CreatedOrModified)
        );
    }

    #[test]
    fn a_folder_that_appeared_in_the_trash_of_the_root_reports_nothing() {
        // A deleted file went to `.vapor/cloud-trash/<day>/docs`, and
        // the watcher said that the day and `docs` were created.
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));

        let day = crate::filesystem::cloud_trash_root(root).join("2026-11-29");
        std::fs::create_dir_all(day.join("docs")).expect("dirs");
        std::fs::write(day.join("docs/report.txt"), b"deleted").expect("file");
        handle.emit_created(day.clone(), ts(5));
        handle.emit_created(day.join("docs"), ts(5));

        let page = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );
        assert_eq!(page.changes, vec![]);
    }

    #[test]
    fn a_path_under_what_became_a_file_surfaces_as_removed() {
        // `tree` was a directory and is now a file: a stale event for
        // `tree/deeper` cannot describe a live object (stat says
        // NotADirectory), so it is a removal, not an optimistic write.
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));

        std::fs::write(root.join("tree"), b"now a file").expect("file");
        handle.emit_created(root.join("tree/deeper"), ts(10));
        let page = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );
        assert_eq!(page.changes.len(), 1);
        assert_eq!(page.changes[0].path.as_str(), "tree/deeper");
        assert_eq!(page.changes[0].kind, RemoteChangeKind::Removed);
    }

    #[test]
    fn internal_files_and_directories_are_invisible() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));

        std::fs::create_dir_all(root.join("subdir")).expect("dir");
        std::fs::write(root.join(".vapor-tmp-x"), b"t").expect("tmp");
        std::fs::write(root.join("a.txt.vapor-meta.json"), b"{}").expect("side");
        handle.emit_created(root.join("subdir"), ts(0));
        handle.emit_created(root.join(".vapor-tmp-x"), ts(1));
        handle.emit_created(root.join("a.txt.vapor-meta.json"), ts(2));

        let page = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );
        assert!(page.changes.is_empty(), "only real payload files surface");
    }

    /// On NFS macOS keeps the tag of a file in a file next to it. The one of a
    /// staging file goes with it a moment later, and is no file of the user. A
    /// file of the user with such a name is one, unless a rule hides it.
    #[test]
    fn what_macos_writes_next_to_a_staging_file_is_invisible() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));
        std::fs::create_dir(root.join("sub")).expect("folder");
        for (name, at) in [("sub/._.vapor-tmp-x", 0), ("sub/._plan.txt", 1)] {
            std::fs::write(root.join(name), b"attributes").expect("file");
            handle.emit_created(root.join(name), ts(at));
        }
        // It went before the feed read the event.
        handle.emit_created(root.join("sub/._.vapor-tmp-gone"), ts(2));

        let page = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );
        let names: Vec<_> = page
            .changes
            .iter()
            .map(|change| change.path.as_str())
            .collect();
        assert_eq!(names, ["sub/._plan.txt"]);
    }

    #[test]
    fn op_id_tags_ride_along_with_changes() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));

        std::fs::write(root.join("tagged.txt"), b"x").expect("seed");
        tags.write_op_id(&root.join("tagged.txt"), "op-99")
            .expect("tag");
        handle.emit_modified(root.join("tagged.txt"), ts(0));

        let page = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );
        assert_eq!(page.changes[0].op_id, Some("op-99".to_string()));
    }

    #[test]
    fn unparseable_and_stale_cursors_expire() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let _ = feed.poll(root, &tags, None, 100).expect("baseline");

        assert_eq!(
            feed.poll(root, &tags, Some("not-a-cursor"), 100)
                .expect("poll"),
            ChangesPoll::CursorExpired
        );
        // A future cursor is equally invalid.
        assert_eq!(
            feed.poll(root, &tags, Some("999999"), 100).expect("poll"),
            ChangesPoll::CursorExpired
        );

        // Overflow the ring: the oldest events fall off, so cursor 0
        // can no longer be replayed.
        for index in 0..(constants::provider::CHANGES_FEED_RING_MAX_EVENTS + 10) {
            let path = root.join(format!("f-{index}.txt"));
            std::fs::write(&path, b"x").expect("seed");
            handle.emit_created(path, ts(index as u64));
        }
        assert_eq!(
            feed.poll(root, &tags, Some("0"), 100).expect("poll"),
            ChangesPoll::CursorExpired
        );
    }

    #[test]
    fn pagination_respects_max_changes() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));

        for index in 0..5 {
            let path = root.join(format!("f-{index}.txt"));
            std::fs::write(&path, b"x").expect("seed");
            handle.emit_created(path, ts(index));
        }

        let first = expect_page(
            feed.poll(root, &tags, Some(&baseline.next_cursor), 2)
                .expect("page 1"),
        );
        assert_eq!(first.changes.len(), 2);
        let second = expect_page(
            feed.poll(root, &tags, Some(&first.next_cursor), 2)
                .expect("page 2"),
        );
        assert_eq!(second.changes.len(), 2);
        let third = expect_page(
            feed.poll(root, &tags, Some(&second.next_cursor), 2)
                .expect("page 3"),
        );
        assert_eq!(third.changes.len(), 1);
    }

    #[test]
    fn an_event_at_or_under_a_mounted_disk_is_no_change() {
        // A disk is mounted at `docs`, over a synced file. The watcher
        // reports the mount point as a folder that appeared, and then
        // what happens on the disk.
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir_all(root.join("docs/inner")).expect("folders");
        std::fs::write(root.join("docs/of-the-disk.txt"), b"disk").expect("file");
        std::fs::write(root.join("docs/inner/more.txt"), b"disk").expect("file");
        std::fs::write(root.join("beside.txt"), b"synced").expect("file");
        let edge = VolumeEdge::with_mounts_at(root, &[root.join("docs")]);
        let baseline = expect_page(
            feed.poll_within(root, &tags, &edge, None, 100)
                .expect("baseline"),
        );

        handle.emit_created(root.join("docs"), ts(1));
        handle.emit_created(root.join("docs/of-the-disk.txt"), ts(2));
        handle.emit_modified(root.join("docs/of-the-disk.txt"), ts(3));
        handle.emit_created(root.join("docs/inner"), ts(4));
        // A file of the disk that is gone, with the name of a synced
        // file that the disk hides: no removal of that file.
        handle.emit_removed(root.join("docs/kept.txt"), ts(5));
        handle.emit_modified(root.join("beside.txt"), ts(6));

        let page = expect_page(
            feed.poll_within(root, &tags, &edge, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );
        let paths: Vec<&str> = page
            .changes
            .iter()
            .map(|change| change.path.as_str())
            .collect();
        assert_eq!(paths, ["beside.txt"]);

        // The disk leaves, and the watcher says that the mount point
        // was removed. The folder is there: nothing was removed. What
        // the disk hid is in sight again, and the folder that holds it
        // is walked.
        let no_mount = VolumeEdge::with_no_mount(root);
        handle.emit_removed(root.join("docs"), ts(7));
        let page = expect_page(
            feed.poll_within(root, &tags, &no_mount, Some(&page.next_cursor), 100)
                .expect("poll"),
        );
        let changes: Vec<_> = page
            .changes
            .iter()
            .map(|change| (change.path.as_str(), change.kind.clone()))
            .collect();
        assert_eq!(changes, [("docs", RemoteChangeKind::FolderMoved)]);
    }

    #[test]
    fn a_disk_that_left_asks_for_a_walk_of_the_folder_that_held_it() {
        let (dir, feed, _handle, tags) = feed_fixture();
        let root = dir.path();
        let docs = root.join("docs");
        let deep = root.join("project/sub/disk");
        let mut cursor = expect_page(
            feed.poll_within(
                root,
                &tags,
                &VolumeEdge::with_mounts_at(root, &[docs.clone(), deep.clone()]),
                None,
                100,
            )
            .expect("baseline"),
        )
        .next_cursor;
        let mut poll = |edge: VolumeEdge| {
            let page = expect_page(
                feed.poll_within(root, &tags, &edge, Some(&cursor), 100)
                    .expect("poll"),
            );
            cursor = page.next_cursor;
            page.changes
                .into_iter()
                .map(|change| (change.path.as_str().to_string(), change.kind))
                .collect::<Vec<_>>()
        };

        // A list of the mounts that cannot be read names no disk, which
        // says nothing about a disk that left.
        assert_eq!(poll(VolumeEdge::with_mounts_unread(root)), []);
        // The disks that stay say nothing either.
        assert_eq!(
            poll(VolumeEdge::with_mounts_at(root, &[docs.clone(), deep])),
            []
        );
        assert_eq!(
            poll(VolumeEdge::with_mounts_at(
                root,
                std::slice::from_ref(&docs)
            )),
            [(
                "project/sub/disk".to_string(),
                RemoteChangeKind::FolderMoved
            )]
        );
        assert_eq!(
            poll(VolumeEdge::with_mounts_at(
                root,
                std::slice::from_ref(&docs)
            )),
            [],
            "one change for each time a disk leaves"
        );
        // Two disks stacked at one folder that leave together.
        assert_eq!(
            poll(VolumeEdge::with_mounts_at(root, &[docs.clone(), docs])),
            []
        );
        assert_eq!(
            poll(VolumeEdge::with_mounts_at(root, &[])),
            [("docs".to_string(), RemoteChangeKind::FolderMoved)]
        );
    }

    /// The list of the mounts can spell the folders of the root in
    /// another way than the root is spelled: another case on a volume
    /// that folds names, the short spelling of the data volume of a Mac.
    #[test]
    fn a_disk_that_left_is_found_in_another_spelling_of_the_root() {
        let (dir, feed, _handle, tags) = feed_fixture();
        let root = dir.path();
        let shelf = PathBuf::from(root.to_string_lossy().to_uppercase()).join("Shelf");
        let upper = (root.to_path_buf(), shelf, "Shelf");
        #[cfg(target_os = "macos")]
        let spellings = {
            let canonical = vapor_shared::paths::canonicalize(root).expect("root");
            let long = Path::new("/System/Volumes/Data")
                .join(canonical.strip_prefix("/").expect("absolute"));
            vec![upper, (long, canonical.join("drawer"), "drawer")]
        };
        #[cfg(not(target_os = "macos"))]
        let spellings = vec![upper];
        for (edge_root, point, expected) in spellings {
            let cursor = expect_page(
                feed.poll_within(
                    root,
                    &tags,
                    &VolumeEdge::with_mounts_at(&edge_root, std::slice::from_ref(&point))
                        .folding_names(),
                    None,
                    100,
                )
                .expect("baseline"),
            )
            .next_cursor;
            let page = expect_page(
                feed.poll_within(
                    root,
                    &tags,
                    &VolumeEdge::with_mounts_at(&edge_root, &[]).folding_names(),
                    Some(&cursor),
                    100,
                )
                .expect("poll"),
            );
            let changes: Vec<_> = page
                .changes
                .into_iter()
                .map(|change| (change.path.as_str().to_string(), change.kind))
                .collect();
            assert_eq!(
                changes,
                [(expected.to_string(), RemoteChangeKind::FolderMoved)],
                "{point:?} under {edge_root:?}"
            );
        }
    }

    #[test]
    fn a_folder_that_moves_in_reports_no_file_of_a_disk_mounted_in_it() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir_all(root.join("project/disk")).expect("folders");
        std::fs::write(root.join("project/notes.txt"), b"synced").expect("file");
        std::fs::write(root.join("project/disk/of-the-disk.txt"), b"disk").expect("file");
        let edge = VolumeEdge::with_mounts_at(root, &[root.join("project/disk")]);
        let baseline = expect_page(
            feed.poll_within(root, &tags, &edge, None, 100)
                .expect("baseline"),
        );

        handle.emit_created(root.join("project"), ts(1));
        let page = expect_page(
            feed.poll_within(root, &tags, &edge, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );
        let paths: Vec<&str> = page
            .changes
            .iter()
            .map(|change| change.path.as_str())
            .collect();
        assert_eq!(paths, ["project/notes.txt"]);
    }

    #[test]
    fn an_object_that_a_disk_just_covered_is_not_reported_as_removed() {
        // The poll looked at the mounts, and then a disk was mounted at
        // `docs`. An event for a synced file under it finds no file.
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir_all(root.join("docs")).expect("folder");
        let edge = VolumeEdge::with_a_reading(root, &[], &[root.join("docs")]);
        let baseline = expect_page(
            feed.poll_within(root, &tags, &edge, None, 100)
                .expect("baseline"),
        );

        handle.emit_modified(root.join("docs/kept.txt"), ts(1));
        handle.emit_removed(root.join("docs/kept.txt"), ts(2));
        handle.emit_removed(root.join("gone.txt"), ts(3));
        let page = expect_page(
            feed.poll_within(root, &tags, &edge, Some(&baseline.next_cursor), 100)
                .expect("poll"),
        );
        let paths: Vec<&str> = page
            .changes
            .iter()
            .map(|change| change.path.as_str())
            .collect();
        // A file that is gone from a folder with no disk at it is a
        // removal, as before.
        assert_eq!(paths, ["gone.txt"]);
    }

    fn append(path: &Path, bytes: &[u8]) {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open for append")
            .write_all(bytes)
            .expect("append");
    }

    /// Polls once at `at` and gives the paths and the sizes of the
    /// changes, with the cursor to go on from.
    fn poll_at(
        feed: &ChangesFeed,
        handle: &ManualFeedHandle,
        root: &Path,
        tags: &OpIdTagStore,
        cursor: &str,
        at: SystemTime,
    ) -> (Vec<(String, RemoteChangeKind, Option<u64>)>, String) {
        handle.set_poll_time(at);
        let page = expect_page(feed.poll(root, tags, Some(cursor), 100).expect("poll"));
        let changes = page
            .changes
            .iter()
            .map(|change| {
                (
                    change.path.as_str().to_string(),
                    change.kind.clone(),
                    change.size_bytes,
                )
            })
            .collect();
        (changes, page.next_cursor)
    }

    #[test]
    fn a_file_that_a_program_still_writes_is_reported_once_it_stays_the_same() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(0));
        let mut cursor =
            expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        let file = root.join("big.bin");

        // A piece each second for three seconds: each poll finds the
        // file changed, and reports nothing.
        for second in 0..3u64 {
            append(&file, &[7_u8; 1024]);
            handle.emit_modified(&file, ts(second * 1_000));
            let (changes, next) = poll_at(&feed, &handle, root, &tags, &cursor, ts(second * 1_000));
            assert!(changes.is_empty(), "second {second}: {changes:?}");
            cursor = next;
        }
        // Writes spread over more than a second: the long window, four
        // seconds after the last change that a poll saw.
        for second in 3..6u64 {
            let (changes, next) = poll_at(&feed, &handle, root, &tags, &cursor, ts(second * 1_000));
            assert!(changes.is_empty(), "second {second}: {changes:?}");
            cursor = next;
        }
        let (changes, next) = poll_at(&feed, &handle, root, &tags, &cursor, ts(6_000));
        assert_eq!(
            changes,
            vec![(
                "big.bin".to_string(),
                RemoteChangeKind::CreatedOrModified,
                Some(3 * 1024)
            )]
        );
        let (changes, _) = poll_at(&feed, &handle, root, &tags, &next, ts(7_000));
        assert!(changes.is_empty(), "one report for the file: {changes:?}");
    }

    #[test]
    fn a_file_that_waits_a_minute_for_its_writer_gets_one_line_in_the_log() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(0));
        let mut cursor =
            expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        let file = root.join("disk.img");
        let told = |feed: &ChangesFeed| {
            feed.ring
                .lock()
                .expect("ring")
                .settling
                .get("disk.img")
                .map(|waiting| waiting.told_waiting)
        };
        // A program writes the file at every poll, for more than a
        // minute: each poll sees a change.
        for second in 0..=60u64 {
            append(&file, &[3_u8; 16]);
            handle.emit_modified(&file, ts(second * 1_000));
            let (changes, next) = poll_at(&feed, &handle, root, &tags, &cursor, ts(second * 1_000));
            assert!(changes.is_empty(), "second {second}: {changes:?}");
            cursor = next;
            assert_eq!(
                told(&feed),
                Some(second >= 60),
                "second {second}: the log line comes at a minute of waiting"
            );
        }
        // The program stops; the report comes after the long window.
        let (changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(64_000));
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(told(&feed), None, "the file no longer waits");
    }

    #[test]
    fn a_file_written_or_renamed_in_one_go_is_reported_one_second_later() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        // A file that lands under its name whole, as a save by a rename
        // does: it gets the short window, as on this device.
        std::fs::write(root.join(".saving"), b"whole").expect("temp");
        std::fs::rename(root.join(".saving"), root.join("note.txt")).expect("rename");
        handle.emit(root.join("note.txt"), WatchEventKind::Renamed, ts(100));

        let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert!(changes.is_empty(), "{changes:?}");
        let (changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(1_100));
        assert_eq!(
            changes,
            vec![(
                "note.txt".to_string(),
                RemoteChangeKind::CreatedOrModified,
                Some(5)
            )]
        );
    }

    /// The report comes a quiet window after the last write, and it keeps
    /// the time of that write next to its own.
    #[test]
    fn the_report_of_a_written_file_says_when_it_was_written() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        std::fs::write(root.join("note.txt"), b"first").expect("a file");
        handle.emit_created(root.join("note.txt"), ts(60));
        let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert!(changes.is_empty(), "{changes:?}");
        std::fs::write(root.join("note.txt"), b"and more").expect("a longer file");
        handle.emit_modified(root.join("note.txt"), ts(500));
        let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(600));
        assert!(changes.is_empty(), "{changes:?}");

        handle.set_poll_time(ts(1_700));
        let page = expect_page(feed.poll(root, &tags, Some(&cursor), 100).expect("poll"));
        let times: Vec<_> = page
            .changes
            .iter()
            .map(|change| (change.changed_at, change.observed_at))
            .collect();
        assert_eq!(times, [(Some(ts(500)), ts(1_700))]);
    }

    /// A folder goes as a whole, with no event for what it held, and one of its name is there
    /// again before the feed looks. The engine is asked to compare it. A folder that only got
    /// a file asks for nothing.
    #[test]
    fn a_folder_that_was_made_again_asks_for_a_walk() {
        #[derive(Clone, Copy, Debug)]
        enum Then {
            GoneAndThere(WatchEventKind),
            /// The removal waits already, and the new folder is seen alone or with its file.
            SeenGone {
                and_there_alone: bool,
            },
            /// A file changed right before, and its event comes a poll earlier.
            AFileIsNamedFirst,
            OnlyGotAFile,
        }
        use WatchEventKind::{Created, Modified, Removed, Renamed};
        for (then, walks) in [
            (Then::GoneAndThere(Removed), 1),
            // Without a number of the folder this says nothing, as on Windows, whose watcher
            // names the place that a folder left as removed.
            (Then::GoneAndThere(Renamed), usize::from(cfg!(unix))),
            (
                Then::SeenGone {
                    and_there_alone: true,
                },
                1,
            ),
            (
                Then::SeenGone {
                    and_there_alone: false,
                },
                1,
            ),
            (Then::AFileIsNamedFirst, usize::from(cfg!(unix))),
            (Then::OnlyGotAFile, 0),
        ] {
            let (dir, feed, handle, tags) = feed_fixture();
            let (root, docs) = (dir.path().join("root"), dir.path().join("root/docs"));
            std::fs::create_dir(&root).expect("the root");
            handle.set_poll_time(ts(0));
            let page = expect_page(feed.poll(&root, &tags, None, 100).expect("baseline"));
            std::fs::create_dir(&docs).expect("a folder");
            std::fs::write(docs.join("old.txt"), b"old").expect("a file");
            handle.emit_created(docs.clone(), ts(100));
            let (_, cursor) = poll_at(&feed, &handle, &root, &tags, &page.next_cursor, ts(200));
            let (_, mut cursor) = poll_at(&feed, &handle, &root, &tags, &cursor, ts(5_000));

            let goes = || std::fs::rename(&docs, dir.path().join("a trash")).expect("it goes");
            let comes = || std::fs::create_dir(&docs).expect("made again");
            let mut changes = Vec::new();
            match then {
                Then::GoneAndThere(kind) => {
                    goes();
                    comes();
                    handle.emit(docs.clone(), kind, ts(6_000));
                    handle.emit(docs.clone(), Created, ts(6_001));
                }
                Then::SeenGone { and_there_alone } => {
                    goes();
                    handle.emit(docs.clone(), Removed, ts(6_000));
                    let first = poll_at(&feed, &handle, &root, &tags, &cursor, ts(6_100));
                    assert!(first.0.is_empty(), "it waits: {:?}", first.0);
                    cursor = first.1;
                    // The event of the new folder comes later than the look.
                    comes();
                    if and_there_alone {
                        let next = poll_at(&feed, &handle, &root, &tags, &cursor, ts(6_150));
                        changes.extend(next.0.into_iter().map(|change| (change.0, change.1)));
                        cursor = next.1;
                    }
                }
                Then::AFileIsNamedFirst => {
                    goes();
                    comes();
                    handle.emit(docs.join("old.txt"), Modified, ts(6_000));
                    let first = poll_at(&feed, &handle, &root, &tags, &cursor, ts(6_100));
                    changes.extend(first.0.into_iter().map(|change| (change.0, change.1)));
                    cursor = first.1;
                    handle.emit(docs.clone(), Renamed, ts(6_110));
                    handle.emit(docs.clone(), Created, ts(6_111));
                }
                Then::OnlyGotAFile => handle.emit(docs.clone(), Modified, ts(6_000)),
            }
            std::fs::write(docs.join("new.txt"), b"new").expect("a file");
            handle.emit_created(docs.join("new.txt"), ts(6_200));
            for at in [7_000, 9_000, 20_000] {
                let page = poll_at(&feed, &handle, &root, &tags, &cursor, ts(at));
                cursor = page.1;
                changes.extend(page.0.into_iter().map(|change| (change.0, change.1)));
            }
            let of = |path: &str, kind: RemoteChangeKind| {
                let is_it =
                    |change: &&(String, RemoteChangeKind)| change.0 == path && change.1 == kind;
                changes.iter().filter(is_it).count()
            };
            assert_eq!(
                of("docs", RemoteChangeKind::FolderMoved),
                walks,
                "{then:?}: {changes:?}"
            );
            assert_eq!(
                of("docs", RemoteChangeKind::Removed),
                0,
                "{then:?}: {changes:?}"
            );
            assert_eq!(
                of("docs/new.txt", RemoteChangeKind::CreatedOrModified),
                1,
                "{then:?}: {changes:?}"
            );
        }
    }

    #[test]
    fn the_two_halves_of_a_rename_are_reported_in_one_page() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::write(root.join("old.txt"), b"synced").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        std::fs::rename(root.join("old.txt"), root.join("new.txt")).expect("rename");
        handle.emit(root.join("old.txt"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("new.txt"), WatchEventKind::Renamed, ts(100));

        let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert!(changes.is_empty(), "{changes:?}");
        // The engine pairs a removal with a new name that comes with it.
        let (mut changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(1_100));
        changes.sort_by(|left, right| left.0.cmp(&right.0));
        assert_eq!(
            changes,
            vec![
                (
                    "new.txt".to_string(),
                    RemoteChangeKind::CreatedOrModified,
                    Some(6)
                ),
                ("old.txt".to_string(), RemoteChangeKind::Removed, None),
            ]
        );
    }

    #[test]
    fn a_file_that_goes_while_it_waits_is_reported_removed() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        std::fs::write(root.join("draft.txt"), b"draft").expect("file");
        handle.emit_created(root.join("draft.txt"), ts(0));
        let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        assert!(changes.is_empty());

        // The watcher folded the removal into the event it already gave.
        // The poll finds the file gone, and the removal waits one quiet
        // window, as a removal on this device does.
        std::fs::remove_file(root.join("draft.txt")).expect("remove");
        let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(500));
        assert!(changes.is_empty(), "{changes:?}");
        let (changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(1_500));
        assert_eq!(
            changes,
            vec![("draft.txt".to_string(), RemoteChangeKind::Removed, None)]
        );
    }

    /// The claim of another device is no file, however long it stays. The
    /// file that takes its place is one.
    #[test]
    fn a_claim_of_a_name_is_never_reported_as_a_file() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(0));
        let mut cursor =
            expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        let file = root.join("report.txt");
        let mut polls = |text: String, from: u64| {
            std::fs::write(&file, text).expect("file");
            handle.emit_created(&file, ts(from));
            let mut files = Vec::new();
            for after in [0, 1_500, 3_000] {
                let changes;
                (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(from + after));
                files.extend(
                    changes
                        .into_iter()
                        .filter(|(_, kind, _)| *kind == RemoteChangeKind::CreatedOrModified),
                );
            }
            files.len()
        };
        assert_eq!(polls(claim::of_another_device(), 0), 0, "a claim");
        assert_eq!(polls("the file".to_string(), 10_000), 1, "a file");
    }

    #[test]
    fn after_a_refused_download_the_file_is_reported_as_soon_as_it_stays_the_same() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        let file = root.join("big.bin");
        let remote = RemotePath::new("big.bin").expect("remote path");
        let version =
            || FileVersion::of_metadata(&std::fs::symlink_metadata(&file).expect("metadata"));
        append(&file, &[1_u8; 512]);
        handle.emit_created(&file, ts(0));
        let (_, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        // A scan asks for the file while it is written: the download
        // waits.
        handle.set_poll_time(ts(400));
        assert!(feed.refuses_while_written(&remote, version()));
        // The file stays the same from here. Its quiet window ends at
        // one second, and a try at that moment is not refused, so a
        // refusal never puts off the next try.
        handle.set_poll_time(ts(1_000));
        assert!(!feed.refuses_while_written(&remote, version()));

        // The report comes with the end of the quiet window. It is the
        // event that makes the waiting download due.
        let (changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(1_000));
        assert_eq!(
            changes,
            vec![(
                "big.bin".to_string(),
                RemoteChangeKind::CreatedOrModified,
                Some(512)
            )]
        );
    }

    #[test]
    fn a_download_of_a_file_that_waits_is_refused_while_the_file_changes() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        let file = root.join("big.bin");
        let remote = RemotePath::new("big.bin").expect("remote path");
        append(&file, &[1_u8; 512]);
        handle.emit_created(&file, ts(0));
        let (_, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        // The writer goes on after the poll: the version the download
        // found is not the one the poll saw.
        append(&file, &[2_u8; 512]);
        let grown = FileVersion::of_metadata(&std::fs::symlink_metadata(&file).expect("metadata"));
        handle.set_poll_time(ts(5_000));
        assert!(feed.refuses_while_written(&remote, grown));
        // A file the feed does not hold is no business of the feed.
        let other = RemotePath::new("other.bin").expect("remote path");
        assert!(!feed.refuses_while_written(&other, grown));
    }

    /// Polls once at `at` through `edge`, and gives the paths, kinds,
    /// and sizes of the changes, with the cursor to go on from.
    fn poll_through(
        feed: &ChangesFeed,
        handle: &ManualFeedHandle,
        root: &Path,
        tags: &OpIdTagStore,
        edge: &VolumeEdge,
        cursor: &str,
        at: SystemTime,
    ) -> (Vec<(String, RemoteChangeKind, Option<u64>)>, String) {
        handle.set_poll_time(at);
        let page = expect_page(
            feed.poll_within(root, tags, edge, Some(cursor), 100)
                .expect("poll"),
        );
        let changes = page
            .changes
            .iter()
            .map(|change| {
                (
                    change.path.as_str().to_string(),
                    change.kind.clone(),
                    change.size_bytes,
                )
            })
            .collect();
        (changes, page.next_cursor)
    }

    /// Whether the volume of `dir` takes two spellings of a name for one.
    fn folds_names(dir: &Path) -> bool {
        std::fs::write(dir.join("probe-spelling"), b"").expect("probe");
        let folds = std::fs::metadata(dir.join("PROBE-SPELLING")).is_ok();
        std::fs::remove_file(dir.join("probe-spelling")).expect("remove probe");
        folds
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_read_while_it_waits_is_reported_and_waits_no_more() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        std::fs::create_dir(root.join("locked")).expect("folder");
        std::fs::write(root.join("locked/secret.txt"), b"secret").expect("file");
        handle.emit_created(root.join("locked/secret.txt"), ts(0));
        let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        assert!(changes.is_empty());

        // The folder loses its permissions, which gives no event for
        // the file.
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o000))
            .expect("lock");
        // Root reads a folder whatever its mode says.
        let readable_anyway = std::fs::read_dir(root.join("locked")).is_ok();
        let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(1_000));
        let (later, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(2_000));
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o755))
            .expect("unlock");

        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0].0, "locked/secret.txt");
        assert_eq!(changes[0].1, RemoteChangeKind::CreatedOrModified);
        if !readable_anyway {
            assert_eq!(changes[0].2, None, "a file that cannot be read has no size");
        }
        assert!(later.is_empty(), "the file waits no more: {later:?}");
    }

    /// A stale handle says that the server lost the file which the system
    /// remembers under a name. It does not say what has the name now. After a
    /// restart of the server each handle can be stale with every file there, so
    /// a server that gives no other answer never reads as a removal.
    #[cfg(unix)]
    #[test]
    fn a_stale_handle_is_no_answer_about_a_name() {
        const WRITTEN: RemoteChangeKind = RemoteChangeKind::CreatedOrModified;
        let cases: [(&str, Option<&[u8]>, usize, _); 4] = [
            ("the file went", None, 1, (RemoteChangeKind::Removed, None)),
            ("another file", Some(b"a new one"), 1, (WRITTEN, Some(9))),
            ("the same file", Some(b"draft"), 1, (WRITTEN, Some(5))),
            (
                "a server with no answer",
                Some(b"draft"),
                usize::MAX,
                (WRITTEN, None),
            ),
        ];
        for (case, there, stale_looks, (kind, size)) in cases {
            for from_memory in [false, true] {
                let (dir, feed, handle, tags) = feed_fixture();
                let root = dir.path();
                let file = root.join("draft.txt");
                handle.set_poll_time(ts(0));
                let baseline = expect_page(feed.poll(root, &tags, None, 100).expect("baseline"));
                std::fs::write(&file, b"draft").expect("file");
                handle.emit_created(&file, ts(0));
                let (changes, mut cursor) =
                    poll_at(&feed, &handle, root, &tags, &baseline.next_cursor, ts(0));
                assert!(changes.is_empty(), "{case}: {changes:?}");
                match there {
                    Some(body) if body != b"draft" => std::fs::write(&file, body).expect("a save"),
                    Some(_) => {}
                    None => std::fs::remove_file(&file).expect("remove"),
                }

                // The look before the end of the quiet window reads the memory
                // of the system, and the one after it asks the server.
                taken_root::ON_A_SHARE.set(Some(true));
                let mut found = Vec::new();
                for (at, is_first) in [(500, true), (1_600, false), (3_200, false), (5_000, false)]
                {
                    if is_first == from_memory && found.is_empty() {
                        claim::STALE_LOOKS.set(stale_looks - usize::from(from_memory));
                    }
                    if is_first && from_memory {
                        claim::NOT_THERE_BEFORE.with_borrow_mut(|paths| {
                            paths.insert(file.clone(), std::io::ErrorKind::StaleNetworkFileHandle)
                        });
                    }
                    let (changes, next) = poll_at(&feed, &handle, root, &tags, &cursor, ts(at));
                    claim::NOT_THERE_BEFORE.with_borrow_mut(|paths| paths.clear());
                    claim::STALE_LOOKS.set(0);
                    cursor = next;
                    found.extend(changes);
                }
                taken_root::ON_A_SHARE.set(None);
                let expected = vec![("draft.txt".to_string(), kind.clone(), size)];
                assert_eq!(found, expected, "{case}, from memory: {from_memory}");
            }
        }
    }

    #[test]
    fn a_clock_that_goes_back_holds_a_waiting_file_for_one_window_at_most() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(100_000));
        let mut cursor =
            expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        let file = root.join("big.bin");
        append(&file, &[1_u8; 64]);
        handle.emit_created(&file, ts(100_000));
        let (_, next) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100_000));
        cursor = next;

        // The clock steps back by 90 seconds, and the file stays the same.
        let back = ts(10_000);
        let limit = back + SHORT_WINDOW + SHORT_WINDOW;
        let mut at = back;
        let mut reported_at = None;
        while at <= limit {
            let (changes, next) = poll_at(&feed, &handle, root, &tags, &cursor, at);
            cursor = next;
            if !changes.is_empty() {
                reported_at = Some(at);
                break;
            }
            at += Duration::from_secs(1);
        }
        assert!(
            reported_at.is_some(),
            "the report comes one window after the step back, not after the length of the step"
        );
    }

    #[test]
    fn a_removal_is_not_a_write_where_the_volume_folds_names() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        if !folds_names(root) {
            return;
        }
        let edge = VolumeEdge::with_no_mount(root).folding_names();
        handle.set_poll_time(ts(0));
        let cursor = expect_page(
            feed.poll_within(root, &tags, &edge, None, 100)
                .expect("baseline"),
        )
        .next_cursor;
        // `report.txt` goes, and a poll later `Report.txt` comes.
        handle.emit_removed(root.join("report.txt"), ts(0));
        let (_, cursor) = poll_through(&feed, &handle, root, &tags, &edge, &cursor, ts(0));
        std::fs::write(root.join("Report.txt"), b"new report").expect("file");
        handle.emit_created(root.join("Report.txt"), ts(1_000));
        let (first, cursor) = poll_through(&feed, &handle, root, &tags, &edge, &cursor, ts(1_000));
        let (second, _) = poll_through(&feed, &handle, root, &tags, &edge, &cursor, ts(2_000));

        let all: Vec<_> = first.into_iter().chain(second).collect();
        assert!(
            all.iter().all(|(path, _, _)| path != "report.txt"),
            "the path that went is never reported as a write of the other spelling: {all:?}"
        );
        assert!(
            all.contains(&(
                "Report.txt".to_string(),
                RemoteChangeKind::CreatedOrModified,
                Some(10)
            )),
            "{all:?}"
        );
    }

    #[test]
    fn the_files_of_a_folder_that_appears_wait_under_the_spelling_the_folder_stores() {
        let (dir, feed, handle, tags) = feed_fixture();
        if !folds_names(dir.path()) {
            return;
        }
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical root");
        let root = root.as_path();
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        std::fs::create_dir(root.join("Docs")).expect("folder");
        let file = root.join("Docs/big.bin");
        std::fs::write(&file, [5_u8; 64]).expect("file");
        // The event names the folder in another spelling.
        handle.emit_created(root.join("docs"), ts(0));
        let (changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        assert!(changes.is_empty());

        let version = FileVersion::of_metadata(&std::fs::metadata(&file).expect("metadata"));
        assert!(
            feed.refuses_while_written(&RemotePath::new("Docs/big.bin").expect("path"), version),
            "a download that asks for the stored spelling finds the file that waits"
        );
    }

    /// Counts how often the list of mounts is read.
    struct CountedMounts {
        reads: std::sync::atomic::AtomicUsize,
    }

    impl vapor_platform::mounts::MountTable for CountedMounts {
        fn mount_points(&self) -> io::Result<Vec<std::path::PathBuf>> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Vec::new())
        }

        fn covers_every_volume(&self) -> bool {
            true
        }
    }

    #[test]
    fn many_removals_that_wait_cost_one_reading_of_the_mounts_at_each_poll() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let mounts = Arc::new(CountedMounts {
            reads: std::sync::atomic::AtomicUsize::new(0),
        });
        let edge = VolumeEdge::with_table(root, mounts.clone());
        handle.set_poll_time(ts(0));
        let cursor = expect_page(
            feed.poll_within(root, &tags, &edge, None, 100)
                .expect("baseline"),
        )
        .next_cursor;
        for index in 0..50 {
            handle.emit_removed(root.join(format!("gone-{index}.txt")), ts(0));
        }
        let (_, cursor) = poll_through(&feed, &handle, root, &tags, &edge, &cursor, ts(0));
        let before = mounts.reads.load(std::sync::atomic::Ordering::SeqCst);
        let (changes, _) = poll_through(&feed, &handle, root, &tags, &edge, &cursor, ts(1_000));
        let reads = mounts.reads.load(std::sync::atomic::Ordering::SeqCst) - before;
        assert_eq!(changes.len(), 50);
        assert!(reads <= 1, "{reads} readings of the mounts for one poll");
    }

    #[test]
    fn the_halves_of_a_rename_that_two_polls_split_are_reported_in_one_page() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::write(root.join("old.txt"), b"synced").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        std::fs::rename(root.join("old.txt"), root.join("new.txt")).expect("rename");
        // The watcher gives the first half to one poll and the second
        // half to the next.
        handle.emit(root.join("old.txt"), WatchEventKind::Renamed, ts(0));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        handle.emit(root.join("new.txt"), WatchEventKind::Renamed, ts(1_000));
        let (second, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(1_000));
        let (mut third, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(2_000));

        assert!(
            first.is_empty() && second.is_empty(),
            "{first:?} {second:?}"
        );
        third.sort_by(|left, right| left.0.cmp(&right.0));
        assert_eq!(
            third,
            vec![
                (
                    "new.txt".to_string(),
                    RemoteChangeKind::CreatedOrModified,
                    Some(6)
                ),
                ("old.txt".to_string(), RemoteChangeKind::Removed, None),
            ]
        );
    }

    /// What a listing of the folder `name` tells the feed: each entry.
    fn listed(feed: &ChangesFeed, root: &Path, name: &str) {
        let mut first = FirstEntries::default();
        for entry in std::fs::read_dir(root.join(name))
            .expect("folder")
            .flatten()
        {
            let metadata = std::fs::symlink_metadata(entry.path()).expect("entry");
            first.offer(entry.file_name().to_str().expect("name"), &metadata);
        }
        feed.note_listed_folder(
            &RemotePath::new(name).expect("path"),
            &root.join(name),
            &first,
        );
    }

    #[cfg(unix)]
    fn moved(from: &str) -> RemoteChangeKind {
        RemoteChangeKind::Moved {
            from: RemotePath::new(from).expect("path"),
            entry_kind: crate::RemoteEntryKind::Directory,
        }
    }

    /// Whether `changes` hold a move, or leave out one of `paths`.
    fn file_by_file_with(changes: &[(String, RemoteChangeKind, Option<u64>)], paths: &[&str]) {
        assert!(
            changes
                .iter()
                .all(|(_, kind, _)| !matches!(kind, RemoteChangeKind::Moved { .. })),
            "{changes:?}"
        );
        for path in paths {
            assert!(
                changes.iter().any(|(reported, _, _)| reported == path),
                "{path} is not reported: {changes:?}"
            );
        }
    }

    // A move needs the node of a folder, which Windows does not read yet.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_gets_another_name_is_one_move_in_either_order_of_its_halves() {
        for new_first in [false, true] {
            let (dir, feed, handle, tags) = feed_fixture();
            let root = dir.path();
            std::fs::create_dir_all(root.join("Photos/2026")).expect("folders");
            std::fs::write(root.join("Photos/beach.jpg"), b"sand").expect("file");
            std::fs::write(root.join("Photos/2026/snow.jpg"), b"cold").expect("file");
            let of_the_system = [".DS_Store", "._beach.jpg"];
            for name in of_the_system {
                std::fs::write(root.join("Photos").join(name), b"view").expect("file");
            }
            handle.set_poll_time(ts(0));
            let cursor =
                expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
            listed(&feed, root, "Photos");
            std::fs::rename(root.join("Photos"), root.join("Pictures")).expect("rename");
            // The OS writes its files into the folder: no entries of the
            // print.
            for name in of_the_system {
                std::fs::write(root.join("Pictures").join(name), b"another view").expect("file");
            }
            let mut halves = [root.join("Photos"), root.join("Pictures")];
            if new_first {
                halves.reverse();
            }
            for half in halves {
                handle.emit(half, WatchEventKind::Renamed, ts(100));
            }

            let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
            assert_eq!(
                changes,
                vec![("Pictures".to_string(), moved("Photos"), None)],
                "the new path first: {new_first}"
            );
            let (later, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
            assert!(later.is_empty(), "{later:?}");
        }
    }

    #[test]
    fn a_new_folder_on_the_node_of_a_removed_one_pairs_nothing_when_its_entries_differ() {
        // A volume can give the node of a removed folder to a new one.
        // The same node with other entries stands for that here.
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Old")).expect("folder");
        std::fs::write(root.join("Old/report.txt"), b"report").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Old");
        std::fs::rename(root.join("Old"), root.join("New")).expect("rename");
        std::fs::remove_file(root.join("New/report.txt")).expect("remove");
        std::fs::write(root.join("New/invoice.txt"), b"invoice").expect("file");
        handle.emit(root.join("Old"), WatchEventKind::Removed, ts(100));
        handle.emit_created(root.join("New"), ts(100));

        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        let changes = [first, second].concat();
        file_by_file_with(&changes, &["Old", "New/invoice.txt"]);
    }

    #[test]
    fn a_folder_with_a_changed_entry_among_the_first_goes_file_by_file() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Docs")).expect("folder");
        std::fs::write(root.join("Docs/a.txt"), b"first").expect("file");
        std::fs::write(root.join("Docs/b.txt"), b"second").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Docs");
        std::fs::write(root.join("Docs/a.txt"), b"first, edited").expect("edit");
        std::fs::rename(root.join("Docs"), root.join("Notes")).expect("rename");
        handle.emit(root.join("Docs"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Notes"), WatchEventKind::Renamed, ts(100));

        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        let changes = [first, second].concat();
        file_by_file_with(&changes, &["Docs", "Notes/a.txt", "Notes/b.txt"]);
    }

    // A move needs the node of a folder, which Windows does not read yet.
    #[cfg(unix)]
    #[test]
    fn a_write_that_waits_under_a_renamed_folder_is_reported_under_its_new_path() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Docs")).expect("folder");
        let files = constants::engine::SAME_FOLDER_EVIDENCE_ENTRIES + 4;
        for index in 0..files {
            std::fs::write(root.join(format!("Docs/f{index:02}.txt")), b"synced").expect("file");
        }
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Docs");
        // The last file by name, beyond the entries of the print.
        let last = format!("f{:02}.txt", files - 1);
        std::fs::write(root.join("Docs").join(&last), b"edited").expect("edit");
        handle.emit_modified(root.join("Docs").join(&last), ts(0));
        let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        assert!(changes.is_empty(), "{changes:?}");
        std::fs::rename(root.join("Docs"), root.join("Notes")).expect("rename");
        handle.emit(root.join("Docs"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Notes"), WatchEventKind::Renamed, ts(100));

        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(first, vec![("Notes".to_string(), moved("Docs"), None)]);
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        assert_eq!(
            second,
            vec![(
                format!("Notes/{last}"),
                RemoteChangeKind::CreatedOrModified,
                Some(6)
            )]
        );
    }

    // A move needs the node of a folder, which Windows does not read yet.
    #[cfg(unix)]
    #[test]
    fn a_folder_renamed_after_a_reported_change_of_an_entry_is_one_move() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Docs")).expect("folder");
        std::fs::write(root.join("Docs/a.txt"), b"first").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Docs");
        std::fs::write(root.join("Docs/a.txt"), b"first, edited").expect("edit");
        handle.emit_modified(root.join("Docs/a.txt"), ts(0));
        let (_, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        let (edit, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(2_000));
        assert_eq!(edit.len(), 1, "{edit:?}");

        std::fs::rename(root.join("Docs"), root.join("Notes")).expect("rename");
        handle.emit(root.join("Docs"), WatchEventKind::Renamed, ts(2_100));
        handle.emit(root.join("Notes"), WatchEventKind::Renamed, ts(2_100));
        let (changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(2_100));
        assert_eq!(changes, vec![("Notes".to_string(), moved("Docs"), None)]);
    }

    #[test]
    fn a_copy_of_a_folder_pairs_nothing_where_the_original_went() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Album")).expect("folder");
        std::fs::write(root.join("Album/cover.jpg"), b"cover").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Album");
        // The same entries in a new folder: a copy, with the time of
        // the file kept, and the original removed.
        std::fs::create_dir(root.join("Album copy")).expect("folder");
        std::fs::copy(
            root.join("Album/cover.jpg"),
            root.join("Album copy/cover.jpg"),
        )
        .expect("copy");
        let time = std::fs::metadata(root.join("Album/cover.jpg"))
            .and_then(|metadata| metadata.modified())
            .expect("time");
        std::fs::File::options()
            .write(true)
            .open(root.join("Album copy/cover.jpg"))
            .and_then(|file| file.set_modified(time))
            .expect("keep the time");
        std::fs::remove_dir_all(root.join("Album")).expect("remove");
        handle.emit(root.join("Album"), WatchEventKind::Removed, ts(100));
        handle.emit_created(root.join("Album copy"), ts(100));

        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        let changes = [first, second].concat();
        file_by_file_with(&changes, &["Album", "Album copy/cover.jpg"]);
    }

    #[test]
    fn the_halves_of_a_folder_rename_go_file_by_file_when_the_removal_was_reported_first() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Old")).expect("folder");
        std::fs::write(root.join("Old/a.txt"), b"first").expect("file");
        std::fs::write(root.join("Old/b.txt"), b"second").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Old");
        std::fs::rename(root.join("Old"), root.join("New")).expect("rename");
        handle.emit(root.join("Old"), WatchEventKind::Renamed, ts(0));
        let (waits, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        let (removal, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        assert_eq!(
            [waits, removal.clone()].concat(),
            vec![("Old".to_string(), RemoteChangeKind::Removed, None)]
        );

        handle.emit(root.join("New"), WatchEventKind::Renamed, ts(5_000));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[first, second].concat(), &["New/a.txt", "New/b.txt"]);
    }

    #[test]
    fn the_halves_of_a_folder_rename_go_file_by_file_when_the_new_folder_came_a_poll_first() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Old")).expect("folder");
        std::fs::write(root.join("Old/a.txt"), b"first").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Old");
        std::fs::rename(root.join("Old"), root.join("New")).expect("rename");
        handle.emit(root.join("New"), WatchEventKind::Renamed, ts(0));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        handle.emit(root.join("Old"), WatchEventKind::Renamed, ts(100));
        let (second, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        let (third, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[first, second, third].concat(), &["Old", "New/a.txt"]);
    }

    // A move needs the node of a folder, which Windows does not read yet.
    #[cfg(unix)]
    #[test]
    fn a_removal_that_still_waits_pairs_with_the_folder_of_the_next_poll() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Old")).expect("folder");
        std::fs::write(root.join("Old/a.txt"), b"first").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Old");
        std::fs::rename(root.join("Old"), root.join("New")).expect("rename");
        handle.emit(root.join("Old"), WatchEventKind::Renamed, ts(0));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        handle.emit(root.join("New"), WatchEventKind::Renamed, ts(200));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(200));
        assert_eq!(
            [first, second].concat(),
            vec![("New".to_string(), moved("Old"), None)]
        );
    }

    #[test]
    fn a_folder_moved_onto_another_disk_pairs_nothing() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir_all(root.join("disk")).expect("mount point");
        std::fs::create_dir(root.join("Album")).expect("folder");
        std::fs::write(root.join("Album/cover.jpg"), b"cover").expect("file");
        let edge = VolumeEdge::with_mounts_at(root, &[root.join("disk")]);
        handle.set_poll_time(ts(0));
        let cursor = expect_page(
            feed.poll_within(root, &tags, &edge, None, 100)
                .expect("baseline"),
        )
        .next_cursor;
        listed(&feed, root, "Album");
        std::fs::rename(root.join("Album"), root.join("disk/Album")).expect("move");
        handle.emit(root.join("Album"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("disk/Album"), WatchEventKind::Renamed, ts(100));

        let (first, cursor) = poll_through(&feed, &handle, root, &tags, &edge, &cursor, ts(100));
        let (second, _) = poll_through(&feed, &handle, root, &tags, &edge, &cursor, ts(10_000));
        assert_eq!(
            [first, second].concat(),
            vec![("Album".to_string(), RemoteChangeKind::Removed, None)]
        );
    }

    /// How many prints of folders the feed keeps, and whether it keeps
    /// one for `path`.
    #[cfg(unix)]
    fn prints(feed: &ChangesFeed) -> usize {
        feed.folders.lock().expect("prints").by_path.len()
    }

    #[cfg(unix)]
    fn holds_print(feed: &ChangesFeed, path: &str) -> bool {
        feed.folders.lock().expect("prints").holds(path)
    }

    #[cfg(unix)]
    fn may_pair(feed: &ChangesFeed, path: &str) -> bool {
        feed.folders.lock().expect("prints").may_pair(path)
    }

    /// Makes the folder `name` with as many files as the entries that
    /// tell a folder apart: a name that sorts after them is no entry of
    /// its print.
    #[cfg(unix)]
    fn folder_with_first_entries(root: &Path, name: &str) {
        std::fs::create_dir_all(root.join(name)).expect("folder");
        for index in 0..constants::engine::SAME_FOLDER_EVIDENCE_ENTRIES {
            std::fs::write(root.join(name).join(format!("f{index:02}.jpg")), b"photo")
                .expect("file");
        }
    }

    /// Lists `Photos` and `Photos/2026` after a baseline, renames
    /// `Photos` to `Pictures`, and checks the one move. Returns the
    /// cursor after it.
    #[cfg(unix)]
    fn photos_renamed_to_pictures(
        feed: &ChangesFeed,
        handle: &ManualFeedHandle,
        root: &Path,
        tags: &OpIdTagStore,
    ) -> String {
        std::fs::create_dir_all(root.join("Photos/2026")).expect("folders");
        std::fs::write(root.join("Photos/2026/snow.jpg"), b"cold").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, tags, None, 100).expect("baseline")).next_cursor;
        listed(feed, root, "Photos");
        listed(feed, root, "Photos/2026");
        std::fs::rename(root.join("Photos"), root.join("Pictures")).expect("rename");
        handle.emit(root.join("Photos"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Pictures"), WatchEventKind::Renamed, ts(100));
        let (changes, cursor) = poll_at(feed, handle, root, tags, &cursor, ts(100));
        assert_eq!(
            changes,
            vec![("Pictures".to_string(), moved("Photos"), None)]
        );
        cursor
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_inside_a_renamed_folder_pairs_under_its_new_path() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let cursor = photos_renamed_to_pictures(&feed, &handle, root, &tags);
        std::fs::rename(root.join("Pictures/2026"), root.join("Pictures/2027")).expect("rename");
        handle.emit(
            root.join("Pictures/2026"),
            WatchEventKind::Renamed,
            ts(5_000),
        );
        handle.emit(
            root.join("Pictures/2027"),
            WatchEventKind::Renamed,
            ts(5_000),
        );

        let (changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        assert_eq!(
            changes,
            vec![("Pictures/2027".to_string(), moved("Pictures/2026"), None)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_late_event_at_the_old_path_of_a_folder_of_a_moved_tree_pairs_nothing_there() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let cursor = photos_renamed_to_pictures(&feed, &handle, root, &tags);
        std::fs::rename(root.join("Pictures/2026"), root.join("Archive")).expect("move");
        // The watcher sends an event of the path that the folder had
        // before the first move, a moment late.
        handle.emit_removed(root.join("Photos/2026"), ts(5_000));
        handle.emit(
            root.join("Pictures/2026"),
            WatchEventKind::Renamed,
            ts(5_000),
        );
        handle.emit(root.join("Archive"), WatchEventKind::Renamed, ts(5_000));

        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        assert_eq!(
            first,
            vec![("Archive".to_string(), moved("Pictures/2026"), None)]
        );
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        assert_eq!(
            second,
            vec![("Photos/2026".to_string(), RemoteChangeKind::Removed, None)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_of_a_moved_tree_that_a_poll_did_not_read_pairs_nothing_at_its_old_path() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let inside = constants::provider::CHANGES_FEED_FOLDER_READS_PER_POLL + 1;
        for index in 0..inside {
            std::fs::create_dir_all(root.join(format!("Big/f{index:02}"))).expect("folder");
        }
        std::fs::create_dir(root.join("Docs")).expect("folder");
        std::fs::write(root.join("Docs/a.txt"), b"first").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Big");
        for index in 0..inside {
            listed(&feed, root, &format!("Big/f{index:02}"));
        }
        listed(&feed, root, "Docs");
        std::fs::rename(root.join("Big"), root.join("Huge")).expect("rename");
        handle.emit(root.join("Big"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Huge"), WatchEventKind::Renamed, ts(100));
        let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(changes, vec![("Huge".to_string(), moved("Big"), None)]);
        // The look at the folder and the read of its tree took every
        // read of the poll: a folder of the tree kept the print of its
        // old path.
        let unread = (0..inside)
            .map(|index| format!("f{index:02}"))
            .find(|name| may_pair(&feed, &format!("Big/{name}")))
            .expect("a folder that the poll did not read");

        // That folder leaves the tree, and the watcher sends an event of
        // its old path, late.
        std::fs::rename(root.join("Huge").join(&unread), root.join("Out")).expect("move");
        handle.emit_removed(root.join("Big").join(&unread), ts(5_000));
        handle.emit(
            root.join("Huge").join(&unread),
            WatchEventKind::Renamed,
            ts(5_000),
        );
        handle.emit(root.join("Out"), WatchEventKind::Renamed, ts(5_000));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        file_by_file_with(&first, &[]);

        // A folder outside the moved tree keeps its print, and pairs.
        std::fs::rename(root.join("Docs"), root.join("Notes")).expect("rename");
        handle.emit(root.join("Docs"), WatchEventKind::Renamed, ts(6_000));
        handle.emit(root.join("Notes"), WatchEventKind::Renamed, ts(6_000));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(6_000));
        assert!(
            second.contains(&("Notes".to_string(), moved("Docs"), None)),
            "{second:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_batch_that_touches_more_folders_than_a_poll_reads_keeps_the_evidence_it_read() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let limit = constants::provider::CHANGES_FEED_FOLDER_READS_PER_POLL;
        let names: Vec<String> = (0..limit + 8).map(|index| format!("f{index:02}")).collect();
        for name in &names {
            std::fs::create_dir(root.join(name)).expect("folder");
            std::fs::write(root.join(name).join("a.txt"), b"a").expect("file");
        }
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        for name in &names {
            listed(&feed, root, name);
        }
        for name in &names {
            std::fs::write(root.join(name).join("b.txt"), b"b").expect("file");
            handle.emit_created(root.join(name).join("b.txt"), ts(100));
        }

        poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        let read = names.iter().filter(|name| may_pair(&feed, name)).count();
        assert_eq!(read, limit);
        assert_eq!(
            prints(&feed),
            names.len(),
            "each keeps its place in the chain"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_with_more_names_than_a_poll_reads_loses_the_evidence_of_its_entries() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Scans")).expect("folder");
        for index in 0..constants::provider::CHANGES_FEED_NAMES_READ_PER_POLL {
            std::fs::write(root.join(format!("Scans/s{index:04}.txt")), b"").expect("file");
        }
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Scans");
        std::fs::write(root.join("Scans/more.txt"), b"more").expect("file");
        handle.emit_created(root.join("Scans/more.txt"), ts(100));

        poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert!(!may_pair(&feed, "Scans"));
        assert!(holds_print(&feed, "Scans"), "it holds the chain under it");
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_carried_into_a_renamed_folder_is_no_older_than_the_move() {
        // The engine renames the entries of the folder at the move, and
        // drops a removal under the new path that is older than that.
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Docs")).expect("folder");
        std::fs::write(root.join("Docs/a.txt"), b"first").expect("file");
        std::fs::write(root.join("Docs/b.txt"), b"second").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Docs");
        std::fs::remove_file(root.join("Docs/b.txt")).expect("remove");
        handle.emit_removed(root.join("Docs/b.txt"), ts(0));
        let (waits, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        assert!(waits.is_empty(), "{waits:?}");
        std::fs::rename(root.join("Docs"), root.join("Notes")).expect("rename");
        handle.emit(root.join("Docs"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Notes"), WatchEventKind::Renamed, ts(100));
        let (pair, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(pair, vec![("Notes".to_string(), moved("Docs"), None)]);

        handle.set_poll_time(ts(5_000));
        let page = expect_page(feed.poll(root, &tags, Some(&cursor), 100).expect("poll"));
        let [removal] = page.changes.as_slice() else {
            panic!("one removal: {:?}", page.changes);
        };
        assert_eq!(removal.path.as_str(), "Notes/b.txt");
        assert_eq!(removal.kind, RemoteChangeKind::Removed);
        assert!(removal.observed_at >= ts(100), "{:?}", removal.observed_at);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_with_more_than_one_event_that_got_another_name_is_one_move() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Album")).expect("folder");
        std::fs::write(root.join("Album/cover.jpg"), b"cover").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Album");
        std::fs::rename(root.join("Album"), root.join("Covers")).expect("rename");
        handle.emit(root.join("Album"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Covers"), WatchEventKind::Renamed, ts(100));
        handle.emit_created(root.join("Covers"), ts(100));

        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(first, vec![("Covers".to_string(), moved("Album"), None)]);
        let (later, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        assert!(later.is_empty(), "{later:?}");
    }

    #[test]
    fn a_folder_back_at_its_own_path_is_walked_and_no_move() {
        let (dir, feed, handle, tags) = feed_fixture();
        let away = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        std::fs::create_dir(root.join("Docs")).expect("folder");
        std::fs::write(root.join("Docs/a.txt"), b"first").expect("file");
        std::fs::create_dir(root.join("Other")).expect("folder");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Docs");
        listed(&feed, root, "Other");
        std::fs::rename(root.join("Docs"), away.path().join("Docs")).expect("away");
        handle.emit(root.join("Docs"), WatchEventKind::Renamed, ts(0));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        // Another folder goes in the same moment, so the removal of the
        // folder that comes back is not the only one that waits.
        vapor_platform::fs_ops::remove_empty_folder(&root.join("Other")).expect("remove");
        handle.emit_removed(root.join("Other"), ts(200));
        std::fs::rename(away.path().join("Docs"), root.join("Docs")).expect("back");
        handle.emit(root.join("Docs"), WatchEventKind::Renamed, ts(200));
        let (second, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(200));
        let (third, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));

        // Where it was, files can have left it with no event: the engine compares it too.
        let changes = [first, second, third].concat();
        file_by_file_with(&changes, &["Docs/a.txt", "Other"]);
        let compared = ("Docs".to_string(), RemoteChangeKind::FolderMoved, None);
        assert!(changes.contains(&compared), "{changes:?}");
        assert_eq!(changes.len(), 3, "{changes:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_at_the_path_of_a_folder_drops_the_print_of_the_folder() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Docs")).expect("folder");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Docs");
        vapor_platform::fs_ops::remove_empty_folder(&root.join("Docs")).expect("remove");
        std::fs::write(root.join("Docs"), b"a file now").expect("file");
        handle.emit_created(root.join("Docs"), ts(100));

        poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert!(!holds_print(&feed, "Docs"));
    }

    #[test]
    fn a_folder_listed_before_a_poll_with_no_cursor_pairs_nothing() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Docs")).expect("folder");
        std::fs::write(root.join("Docs/a.txt"), b"first").expect("file");
        listed(&feed, root, "Docs");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        std::fs::rename(root.join("Docs"), root.join("Notes")).expect("rename");
        handle.emit(root.join("Docs"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Notes"), WatchEventKind::Renamed, ts(100));

        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[first, second].concat(), &["Docs", "Notes/a.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_rescan_forgets_every_print() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Docs")).expect("folder");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Docs");
        handle.emit(root, WatchEventKind::Other, ts(100));
        handle.set_poll_time(ts(100));

        let poll = feed.poll(root, &tags, Some(&cursor), 100).expect("poll");
        assert!(matches!(poll, ChangesPoll::CursorExpired));
        assert_eq!(prints(&feed), 0);
    }

    #[test]
    fn a_rescan_in_a_batch_with_a_new_folder_keeps_no_print() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        std::fs::create_dir(root.join("New")).expect("folder");
        std::fs::write(root.join("New/a.txt"), b"first").expect("file");
        handle.emit(root, WatchEventKind::Other, ts(100));
        handle.emit_created(root.join("New"), ts(100));
        handle.set_poll_time(ts(100));

        let poll = feed.poll(root, &tags, Some(&cursor), 100).expect("poll");
        assert!(matches!(poll, ChangesPoll::CursorExpired));
        assert_eq!(feed.folders.lock().expect("prints").by_path.len(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_three_levels_down_is_one_move_when_each_folder_above_it_is_in_place() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir_all(root.join("Home/Photos/2026")).expect("folders");
        std::fs::write(root.join("Home/Photos/2026/snow.jpg"), b"cold").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        for name in ["Home", "Home/Photos", "Home/Photos/2026"] {
            listed(&feed, root, name);
        }
        std::fs::rename(root.join("Home/Photos/2026"), root.join("Home/Photos/2027"))
            .expect("rename");
        handle.emit(
            root.join("Home/Photos/2026"),
            WatchEventKind::Renamed,
            ts(100),
        );
        handle.emit(
            root.join("Home/Photos/2027"),
            WatchEventKind::Renamed,
            ts(100),
        );

        let (changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(
            changes,
            vec![(
                "Home/Photos/2027".to_string(),
                moved("Home/Photos/2026"),
                None
            )]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_right_under_a_cloud_root_that_another_folder_replaced_pairs_nothing() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = &dir.path().join("root");
        std::fs::create_dir_all(root.join("Docs")).expect("folders");
        std::fs::write(root.join("Docs/a.txt"), b"first").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Docs");
        // Another folder takes the place of the cloud root, and the
        // folder of the old root goes into it under another name.
        std::fs::rename(root, dir.path().join("old root")).expect("aside");
        std::fs::create_dir(root).expect("another root");
        std::fs::rename(dir.path().join("old root/Docs"), root.join("Notes")).expect("move");
        handle.emit(root.join("Docs"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Notes"), WatchEventKind::Renamed, ts(100));

        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[first, second].concat(), &["Docs", "Notes/a.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_under_a_touched_folder_that_lost_its_evidence_still_pairs() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let limit = constants::provider::CHANGES_FEED_FOLDER_READS_PER_POLL;
        let names: Vec<String> = (0..limit + 8).map(|index| format!("f{index:02}")).collect();
        for name in &names {
            std::fs::create_dir_all(root.join(name).join("sub")).expect("folders");
            std::fs::write(root.join(name).join("sub/a.txt"), b"a").expect("file");
        }
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        for name in &names {
            listed(&feed, root, name);
            listed(&feed, root, &format!("{name}/sub"));
        }
        for name in &names {
            std::fs::write(root.join(name).join("b.txt"), b"b").expect("file");
            handle.emit_created(root.join(name).join("b.txt"), ts(100));
        }
        let (_, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        let last = names.last().expect("a name");
        assert!(!may_pair(&feed, last), "the poll did not read {last}");

        std::fs::rename(root.join(last).join("sub"), root.join(last).join("moved"))
            .expect("rename");
        handle.emit(
            root.join(last).join("sub"),
            WatchEventKind::Renamed,
            ts(5_000),
        );
        handle.emit(
            root.join(last).join("moved"),
            WatchEventKind::Renamed,
            ts(5_000),
        );
        let (changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        assert!(
            changes.contains(&(format!("{last}/moved"), moved(&format!("{last}/sub")), None)),
            "{changes:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_left_a_moved_tree_before_the_poll_read_it_pairs_nothing_at_its_old_path() {
        let (dir, feed, handle, tags) = feed_fixture();
        let away = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        folder_with_first_entries(root, "Photos");
        std::fs::create_dir(root.join("Photos/zoo")).expect("folder");
        std::fs::write(root.join("Photos/zoo/lion.jpg"), b"lion").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Photos");
        listed(&feed, root, "Photos/zoo");
        // The folder gets another name, and a folder in it leaves the
        // cloud folder before the poll reads the tree.
        std::fs::rename(root.join("Photos"), root.join("Pictures")).expect("rename");
        std::fs::rename(root.join("Pictures/zoo"), away.path().join("zoo")).expect("away");
        for path in ["Photos", "Pictures", "Pictures/zoo"] {
            handle.emit(root.join(path), WatchEventKind::Renamed, ts(100));
        }
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(first, vec![("Pictures".to_string(), moved("Photos"), None)]);
        assert!(may_pair(&feed, "Photos/zoo"), "a print true of its folder");

        // The folder comes back under another name, and the watcher
        // sends an event of its first path, late.
        std::fs::rename(away.path().join("zoo"), root.join("Zoo")).expect("back");
        handle.emit_removed(root.join("Photos/zoo"), ts(5_000));
        handle.emit(root.join("Zoo"), WatchEventKind::Renamed, ts(5_000));
        let (second, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        let (third, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[second, third].concat(), &["Zoo/lion.jpg"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_waits_as_a_removal_in_a_renamed_folder_pairs_nothing_at_its_old_path() {
        let (dir, feed, handle, tags) = feed_fixture();
        let away = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        folder_with_first_entries(root, "Photos");
        std::fs::create_dir(root.join("Photos/zoo")).expect("folder");
        std::fs::write(root.join("Photos/zoo/lion.jpg"), b"lion").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Photos");
        listed(&feed, root, "Photos/zoo");
        // A folder of the folder leaves the cloud folder, and its
        // removal still waits when the folder gets another name.
        std::fs::rename(root.join("Photos/zoo"), away.path().join("zoo")).expect("away");
        handle.emit(root.join("Photos/zoo"), WatchEventKind::Renamed, ts(0));
        let (waits, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        assert!(waits.is_empty(), "{waits:?}");
        std::fs::rename(root.join("Photos"), root.join("Pictures")).expect("rename");
        handle.emit(root.join("Photos"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Pictures"), WatchEventKind::Renamed, ts(100));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(first, vec![("Pictures".to_string(), moved("Photos"), None)]);
        assert!(!holds_print(&feed, "Photos/zoo"));

        std::fs::rename(away.path().join("zoo"), root.join("Zoo")).expect("back");
        handle.emit_removed(root.join("Photos/zoo"), ts(5_000));
        handle.emit(root.join("Zoo"), WatchEventKind::Renamed, ts(5_000));
        let (second, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        let (third, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[second, third].concat(), &["Zoo/lion.jpg"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_under_one_that_the_read_of_a_moved_tree_cannot_open_pairs_nothing_at_its_old_path()
    {
        use std::os::unix::fs::PermissionsExt;
        let (dir, feed, handle, tags) = feed_fixture();
        let away = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("Photos/zoo/cage")).expect("folders");
        std::fs::write(root.join("Photos/zoo/cage/tiger.jpg"), b"tiger").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        for name in ["Photos", "Photos/zoo", "Photos/zoo/cage"] {
            listed(&feed, root, name);
        }
        // The read of the moved tree cannot open this folder.
        std::fs::set_permissions(
            root.join("Photos/zoo"),
            std::fs::Permissions::from_mode(0o000),
        )
        .expect("lock");
        std::fs::rename(root.join("Photos"), root.join("Pictures")).expect("rename");
        handle.emit(root.join("Photos"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Pictures"), WatchEventKind::Renamed, ts(100));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        std::fs::set_permissions(
            root.join("Pictures/zoo"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("unlock");
        assert_eq!(first, vec![("Pictures".to_string(), moved("Photos"), None)]);

        // The folder under it leaves and comes back under another name,
        // and the watcher sends an event of its first path, late.
        std::fs::rename(root.join("Pictures/zoo/cage"), away.path().join("cage")).expect("away");
        std::fs::rename(away.path().join("cage"), root.join("Cage")).expect("back");
        handle.emit_removed(root.join("Photos/zoo/cage"), ts(5_000));
        handle.emit(root.join("Cage"), WatchEventKind::Renamed, ts(5_000));
        let (second, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        let (third, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[second, third].concat(), &["Cage/tiger.jpg"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_under_a_folder_that_left_the_cloud_folder_pairs_nothing_at_its_old_path() {
        let (dir, feed, handle, tags) = feed_fixture();
        let away = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("Photos/zoo")).expect("folders");
        std::fs::write(root.join("Photos/zoo/lion.jpg"), b"lion").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Photos");
        listed(&feed, root, "Photos/zoo");
        std::fs::rename(root.join("Photos"), away.path().join("Photos")).expect("away");
        handle.emit(root.join("Photos"), WatchEventKind::Renamed, ts(0));
        let (waits, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        let (removal, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        assert_eq!(
            [waits, removal].concat(),
            vec![("Photos".to_string(), RemoteChangeKind::Removed, None)]
        );
        assert!(may_pair(&feed, "Photos/zoo"), "a print true of its folder");

        std::fs::rename(away.path().join("Photos/zoo"), root.join("Zoo")).expect("back");
        handle.emit_removed(root.join("Photos/zoo"), ts(6_000));
        handle.emit(root.join("Zoo"), WatchEventKind::Renamed, ts(6_000));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(6_000));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(12_000));
        file_by_file_with(&[first, second].concat(), &["Zoo/lion.jpg"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_left_while_its_folder_was_away_pairs_nothing_when_that_folder_comes_back() {
        let (dir, feed, handle, tags) = feed_fixture();
        let away = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        folder_with_first_entries(root, "Photos");
        std::fs::create_dir(root.join("Photos/zoo")).expect("folder");
        std::fs::write(root.join("Photos/zoo/lion.jpg"), b"lion").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Photos");
        listed(&feed, root, "Photos/zoo");
        // The folder gets another name, and a folder in it leaves the
        // cloud folder before the poll reads the tree.
        std::fs::rename(root.join("Photos"), root.join("Pictures")).expect("rename");
        std::fs::rename(root.join("Pictures/zoo"), away.path().join("zoo")).expect("away");
        for path in ["Photos", "Pictures", "Pictures/zoo"] {
            handle.emit(root.join(path), WatchEventKind::Renamed, ts(100));
        }
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(first, vec![("Pictures".to_string(), moved("Photos"), None)]);

        // The folder takes its first name again.
        std::fs::rename(root.join("Pictures"), root.join("Photos")).expect("rename back");
        handle.emit(root.join("Pictures"), WatchEventKind::Renamed, ts(1_000));
        handle.emit(root.join("Photos"), WatchEventKind::Renamed, ts(1_000));
        let (back, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(1_000));
        assert_eq!(back, vec![("Photos".to_string(), moved("Pictures"), None)]);

        // The folder that left comes back under another name, and the
        // watcher sends an event of its first path, late.
        std::fs::rename(away.path().join("zoo"), root.join("Zoo")).expect("back");
        handle.emit_removed(root.join("Photos/zoo"), ts(5_000));
        handle.emit(root.join("Zoo"), WatchEventKind::Renamed, ts(5_000));
        let (second, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        let (third, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[second, third].concat(), &["Zoo/lion.jpg"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_left_a_folder_two_levels_up_while_it_was_away_pairs_nothing_later() {
        // A folder leaves the cloud folder, and its removal is reported.
        // While it is away, a folder two levels under it leaves it. The
        // folder comes back, and a listing reads it and the folder under
        // it: the deeper folder is no part of it now.
        let (dir, feed, handle, tags) = feed_fixture();
        let away = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("Photos/sub/leaf")).expect("folders");
        std::fs::write(root.join("Photos/sub/leaf/file.txt"), b"a file").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        for folder in ["Photos", "Photos/sub", "Photos/sub/leaf"] {
            listed(&feed, root, folder);
        }
        std::fs::rename(root.join("Photos"), away.path().join("Photos")).expect("away");
        handle.emit(root.join("Photos"), WatchEventKind::Renamed, ts(0));
        let (_, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        let (_, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));

        std::fs::rename(
            away.path().join("Photos/sub/leaf"),
            away.path().join("leaf"),
        )
        .expect("out of the folder");
        std::fs::rename(away.path().join("Photos"), root.join("Photos")).expect("back");
        listed(&feed, root, "Photos");
        listed(&feed, root, "Photos/sub");

        // The deeper folder comes in under another name, and the watcher
        // sends an event of its old path, late.
        std::fs::rename(away.path().join("leaf"), root.join("Leaf")).expect("in");
        handle.emit_removed(root.join("Photos/sub/leaf"), ts(6_000));
        handle.emit(root.join("Leaf"), WatchEventKind::Renamed, ts(6_000));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(6_000));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(12_000));
        file_by_file_with(&[first, second].concat(), &["Leaf/file.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_of_a_tree_that_came_into_the_cloud_folder_is_one_move_at_its_next_rename() {
        // A tree comes into the cloud folder, and no listing reads it.
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        std::fs::create_dir_all(root.join("New/sub")).expect("folders");
        std::fs::write(root.join("New/sub/a.txt"), b"a file").expect("file");
        handle.emit(root.join("New"), WatchEventKind::Created, ts(100));
        let (_, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        let (_, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(2_000));

        std::fs::rename(root.join("New/sub"), root.join("New/renamed")).expect("rename");
        handle.emit(root.join("New/sub"), WatchEventKind::Renamed, ts(5_000));
        handle.emit(root.join("New/renamed"), WatchEventKind::Renamed, ts(5_000));
        let (changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        assert_eq!(
            changes,
            vec![("New/renamed".to_string(), moved("New/sub"), None)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_moved_into_a_new_folder_is_one_move_at_its_next_rename() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Old")).expect("folder");
        std::fs::write(root.join("Old/b.txt"), b"a file").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Old");
        // A new folder, and the folder moved into it, in one poll.
        std::fs::create_dir(root.join("Parent")).expect("folder");
        std::fs::rename(root.join("Old"), root.join("Parent/B")).expect("move");
        handle.emit(root.join("Parent"), WatchEventKind::Created, ts(100));
        handle.emit(root.join("Old"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Parent/B"), WatchEventKind::Renamed, ts(100));
        let (_, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        let (_, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(2_000));

        std::fs::rename(root.join("Parent/B"), root.join("Parent/B2")).expect("rename");
        handle.emit(root.join("Parent/B"), WatchEventKind::Renamed, ts(5_000));
        handle.emit(root.join("Parent/B2"), WatchEventKind::Renamed, ts(5_000));
        let (changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        assert_eq!(
            changes,
            vec![("Parent/B2".to_string(), moved("Parent/B"), None)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_read_while_another_folder_took_the_place_of_its_folder_pairs_nothing() {
        let (dir, feed, handle, tags) = feed_fixture();
        let away = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("Photos/zoo")).expect("folders");
        std::fs::write(root.join("Photos/zoo/lion.jpg"), b"lion").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Photos");
        listed(&feed, root, "Photos/zoo");
        // Another folder takes the place of the folder, and a listing
        // reads a folder in it before the feed reads the events.
        std::fs::rename(root.join("Photos"), away.path().join("Photos")).expect("away");
        std::fs::create_dir_all(root.join("Photos/zoo")).expect("another folder");
        std::fs::write(root.join("Photos/zoo/tiger.jpg"), b"tiger").expect("file");
        listed(&feed, root, "Photos/zoo");

        std::fs::rename(root.join("Photos/zoo"), root.join("Zoo")).expect("move out");
        handle.emit(root.join("Photos"), WatchEventKind::Renamed, ts(100));
        handle.emit_removed(root.join("Photos/zoo"), ts(100));
        handle.emit(root.join("Zoo"), WatchEventKind::Renamed, ts(100));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[first, second].concat(), &["Zoo/tiger.jpg"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_moved_out_of_a_folder_that_got_another_name_in_one_batch_is_two_moves() {
        for out_first in [false, true] {
            let (dir, feed, handle, tags) = feed_fixture();
            let root = dir.path();
            folder_with_first_entries(root, "Photos");
            std::fs::create_dir(root.join("Photos/zoo")).expect("folder");
            std::fs::write(root.join("Photos/zoo/lion.jpg"), b"lion").expect("file");
            handle.set_poll_time(ts(0));
            let cursor =
                expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
            listed(&feed, root, "Photos");
            listed(&feed, root, "Photos/zoo");
            std::fs::rename(root.join("Photos/zoo"), root.join("Zoo")).expect("move out");
            std::fs::rename(root.join("Photos"), root.join("Pictures")).expect("rename");
            let mut appeared = ["Pictures", "Zoo"];
            if out_first {
                appeared.reverse();
            }
            for path in ["Photos/zoo", "Photos"].into_iter().chain(appeared) {
                handle.emit(root.join(path), WatchEventKind::Renamed, ts(100));
            }

            let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
            let expected = if out_first {
                vec![
                    ("Zoo".to_string(), moved("Photos/zoo"), None),
                    ("Pictures".to_string(), moved("Photos"), None),
                ]
            } else {
                vec![
                    ("Pictures".to_string(), moved("Photos"), None),
                    ("Zoo".to_string(), moved("Pictures/zoo"), None),
                ]
            };
            assert_eq!(changes, expected, "the folder that left first: {out_first}");
            let (later, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
            assert!(later.is_empty(), "{later:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_moved_into_a_folder_that_got_another_name_in_one_batch_comes_after_the_rename() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        folder_with_first_entries(root, "Photos");
        std::fs::create_dir(root.join("Zoo")).expect("folder");
        std::fs::write(root.join("Zoo/lion.jpg"), b"lion").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Photos");
        listed(&feed, root, "Zoo");
        std::fs::rename(root.join("Photos"), root.join("Pictures")).expect("rename");
        std::fs::rename(root.join("Zoo"), root.join("Pictures/zoo")).expect("move in");
        for path in ["Zoo", "Pictures/zoo", "Photos", "Pictures"] {
            handle.emit(root.join(path), WatchEventKind::Renamed, ts(100));
        }

        let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(
            changes,
            vec![
                ("Pictures".to_string(), moved("Photos"), None),
                ("Pictures/zoo".to_string(), moved("Zoo"), None),
            ]
        );
        let (later, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        assert!(later.is_empty(), "{later:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_takes_the_place_of_another_only_after_that_folder_left_it() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        folder_with_first_entries(root, "Photos");
        std::fs::create_dir(root.join("Photos/sub")).expect("folder");
        for (name, file) in [("x", "lion.jpg"), ("y", "tiger.jpg")] {
            std::fs::create_dir(root.join("Photos").join(name)).expect("folder");
            std::fs::write(root.join("Photos").join(name).join(file), file).expect("file");
        }
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        for name in ["Photos", "Photos/x", "Photos/y"] {
            listed(&feed, root, name);
        }
        // In one batch: `x` goes down into `sub`, `y` takes the name of
        // `x`, and the folder gets another name.
        std::fs::rename(root.join("Photos/x"), root.join("Photos/sub/x")).expect("down");
        std::fs::rename(root.join("Photos/y"), root.join("Photos/x")).expect("rename");
        std::fs::rename(root.join("Photos"), root.join("Pictures")).expect("rename");
        for path in [
            "Photos/x",
            "Photos/y",
            "Photos",
            "Pictures",
            "Pictures/x",
            "Pictures/sub/x",
        ] {
            handle.emit(root.join(path), WatchEventKind::Renamed, ts(100));
        }

        let (changes, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(
            changes,
            vec![
                ("Pictures".to_string(), moved("Photos"), None),
                ("Pictures/sub/x".to_string(), moved("Pictures/x"), None),
                ("Pictures/x".to_string(), moved("Pictures/y"), None),
            ]
        );
        let (later, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        assert!(later.is_empty(), "{later:?}");
    }

    #[cfg(unix)]
    #[test]
    fn two_folders_that_took_each_other_s_names_are_reported_file_by_file() {
        let (dir, feed, handle, tags) = feed_fixture();
        let away = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        for (name, file) in [("A", "a.txt"), ("B", "b.txt")] {
            std::fs::create_dir(root.join(name)).expect("folder");
            std::fs::write(root.join(name).join(file), file).expect("file");
        }
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "A");
        listed(&feed, root, "B");
        for name in ["A", "B"] {
            std::fs::rename(root.join(name), away.path().join(name)).expect("away");
            handle.emit(root.join(name), WatchEventKind::Renamed, ts(0));
        }
        let (waits, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        assert!(waits.is_empty(), "{waits:?}");
        std::fs::rename(away.path().join("A"), root.join("B")).expect("back");
        std::fs::rename(away.path().join("B"), root.join("A")).expect("back");
        for name in ["A", "B"] {
            handle.emit(root.join(name), WatchEventKind::Renamed, ts(100));
        }

        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[first, second].concat(), &["A/b.txt", "B/a.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_in_a_folder_that_took_the_place_of_a_moved_one_stays_at_its_path() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        folder_with_first_entries(root, "Photos");
        std::fs::create_dir(root.join("Photos/zoo")).expect("folder");
        std::fs::write(root.join("Photos/zoo/lion.jpg"), b"lion").expect("file");
        std::fs::create_dir(root.join("Photos/other")).expect("folder");
        for index in 0..constants::engine::SAME_FOLDER_EVIDENCE_ENTRIES {
            std::fs::write(root.join(format!("Photos/other/a{index:02}.txt")), b"a").expect("file");
        }
        std::fs::write(root.join("Photos/other/old.txt"), b"old").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        for name in ["Photos", "Photos/zoo", "Photos/other"] {
            listed(&feed, root, name);
        }
        // In one batch: a file of `zoo` changes, the folder gets another
        // name, `zoo` leaves it, `other` takes the name of `zoo`, and a
        // file of `other` goes.
        handle.emit(
            root.join("Photos/zoo/lion.jpg"),
            WatchEventKind::Modified,
            ts(50),
        );
        std::fs::rename(root.join("Photos"), root.join("Pictures")).expect("rename");
        std::fs::rename(root.join("Pictures/zoo"), root.join("Zoo")).expect("out");
        std::fs::rename(root.join("Pictures/other"), root.join("Pictures/zoo")).expect("rename");
        std::fs::remove_file(root.join("Pictures/zoo/old.txt")).expect("remove");
        for path in [
            "Photos",
            "Photos/zoo",
            "Photos/other",
            "Pictures",
            "Zoo",
            "Pictures/zoo",
        ] {
            handle.emit(root.join(path), WatchEventKind::Renamed, ts(100));
        }
        handle.emit_removed(root.join("Pictures/zoo/old.txt"), ts(100));

        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(
            first,
            vec![
                ("Pictures".to_string(), moved("Photos"), None),
                ("Zoo".to_string(), moved("Pictures/zoo"), None),
                ("Pictures/zoo".to_string(), moved("Pictures/other"), None),
            ]
        );
        let (second, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        let (third, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(20_000));
        let later = [second, third].concat();
        assert_eq!(later.len(), 2, "{later:?}");
        assert!(
            later.contains(&(
                "Pictures/zoo/old.txt".to_string(),
                RemoteChangeKind::Removed,
                None
            )),
            "{later:?}"
        );
        assert!(
            later.contains(&(
                "Zoo/lion.jpg".to_string(),
                RemoteChangeKind::CreatedOrModified,
                Some(4)
            )),
            "{later:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_replaced_by_one_that_cannot_be_read_pairs_nothing_under_its_path() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, feed, handle, tags) = feed_fixture();
        let away = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("Docs/sub")).expect("folders");
        std::fs::write(root.join("Docs/sub/file.txt"), b"file").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Docs");
        listed(&feed, root, "Docs/sub");
        std::fs::rename(root.join("Docs"), away.path().join("Docs")).expect("away");
        std::fs::create_dir(root.join("Docs")).expect("another folder");
        std::fs::set_permissions(root.join("Docs"), std::fs::Permissions::from_mode(0o000))
            .expect("lock");
        handle.emit_removed(root.join("Docs"), ts(0));
        handle.emit_created(root.join("Docs"), ts(0));
        let (_, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        std::fs::set_permissions(root.join("Docs"), std::fs::Permissions::from_mode(0o755))
            .expect("unlock");

        std::fs::rename(away.path().join("Docs/sub"), root.join("Sub")).expect("back");
        handle.emit_removed(root.join("Docs/sub"), ts(5_000));
        handle.emit(root.join("Sub"), WatchEventKind::Renamed, ts(5_000));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[first, second].concat(), &["Sub/file.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_another_folder_replaced_while_its_removal_waited_pairs_nothing_under_it() {
        let (dir, feed, handle, tags) = feed_fixture();
        let away = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("Docs/sub")).expect("folders");
        std::fs::write(root.join("Docs/sub/file.txt"), b"file").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Docs");
        listed(&feed, root, "Docs/sub");
        std::fs::rename(root.join("Docs"), away.path().join("Docs")).expect("away");
        handle.emit_removed(root.join("Docs"), ts(0));
        let (waits, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));
        assert!(waits.is_empty(), "{waits:?}");
        // Another folder is at the path before the watcher says so.
        std::fs::create_dir(root.join("Docs")).expect("another folder");
        let (_, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(500));

        std::fs::rename(away.path().join("Docs/sub"), root.join("Sub")).expect("back");
        handle.emit_removed(root.join("Docs/sub"), ts(5_000));
        handle.emit(root.join("Sub"), WatchEventKind::Renamed, ts(5_000));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[first, second].concat(), &["Sub/file.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_replaced_under_another_spelling_pairs_nothing_under_its_old_spelling() {
        let (dir, feed, handle, tags) = feed_fixture();
        if !folds_names(dir.path()) {
            return;
        }
        let away = tempfile::TempDir::new().expect("temp dir");
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical root");
        let root = root.as_path();
        std::fs::create_dir_all(root.join("Docs/sub")).expect("folders");
        std::fs::write(root.join("Docs/sub/file.txt"), b"file").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Docs");
        listed(&feed, root, "Docs/sub");
        std::fs::rename(root.join("Docs"), away.path().join("Docs")).expect("away");
        std::fs::create_dir(root.join("docs")).expect("another folder");
        handle.emit_removed(root.join("Docs"), ts(0));
        handle.emit_created(root.join("docs"), ts(0));
        let (_, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(0));

        std::fs::rename(away.path().join("Docs/sub"), root.join("Sub")).expect("back");
        handle.emit_removed(root.join("Docs/sub"), ts(5_000));
        handle.emit(root.join("Sub"), WatchEventKind::Renamed, ts(5_000));
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(5_000));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        file_by_file_with(&[first, second].concat(), &["Sub/file.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_renamed_in_a_folder_just_before_the_folder_got_another_name_is_reported() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        folder_with_first_entries(root, "Photos");
        std::fs::create_dir(root.join("Photos/zoo")).expect("folder");
        std::fs::write(root.join("Photos/zoo/lion.jpg"), b"lion").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Photos");
        listed(&feed, root, "Photos/zoo");
        std::fs::rename(root.join("Photos/zoo"), root.join("Photos/safari")).expect("rename");
        std::fs::rename(root.join("Photos"), root.join("Pictures")).expect("rename");
        for path in ["Photos/zoo", "Photos/safari", "Photos", "Pictures"] {
            handle.emit(root.join(path), WatchEventKind::Renamed, ts(100));
        }

        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(first, vec![("Pictures".to_string(), moved("Photos"), None)]);
        // This device has the folder under its old name: the move brings
        // it there. The files of its new name come down, and its old
        // name goes.
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        assert!(
            second.contains(&("Pictures/zoo".to_string(), RemoteChangeKind::Removed, None)),
            "{second:?}"
        );
        assert!(
            second.contains(&(
                "Pictures/safari/lion.jpg".to_string(),
                RemoteChangeKind::CreatedOrModified,
                Some(4)
            )),
            "{second:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_that_waits_under_the_new_path_of_a_move_is_no_older_than_the_poll_of_the_move() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        folder_with_first_entries(root, "Docs");
        std::fs::write(root.join("Docs/z.txt"), b"last").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Docs");
        std::fs::rename(root.join("Docs"), root.join("Notes")).expect("rename");
        std::fs::remove_file(root.join("Notes/z.txt")).expect("remove");
        handle.emit(root.join("Docs"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Notes"), WatchEventKind::Renamed, ts(100));
        handle.emit_removed(root.join("Notes/z.txt"), ts(150));
        let (pair, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(200));
        assert_eq!(pair, vec![("Notes".to_string(), moved("Docs"), None)]);

        handle.set_poll_time(ts(5_000));
        let page = expect_page(feed.poll(root, &tags, Some(&cursor), 100).expect("poll"));
        let [removal] = page.changes.as_slice() else {
            panic!("one removal: {:?}", page.changes);
        };
        assert_eq!(removal.path.as_str(), "Notes/z.txt");
        assert_eq!(removal.kind, RemoteChangeKind::Removed);
        assert!(removal.observed_at >= ts(200), "{:?}", removal.observed_at);
    }

    #[cfg(unix)]
    #[test]
    fn two_spellings_of_a_folder_that_appeared_are_one_look() {
        let (dir, feed, handle, tags) = feed_fixture();
        if !folds_names(dir.path()) {
            return;
        }
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical root");
        let root = root.as_path();
        std::fs::create_dir(root.join("Photos")).expect("folder");
        std::fs::write(root.join("Photos/a.txt"), b"first").expect("file");
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Photos");
        std::fs::rename(root.join("Photos"), root.join("Pictures")).expect("rename");
        handle.emit(root.join("Photos"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Pictures"), WatchEventKind::Renamed, ts(100));
        handle.emit_created(root.join("PICTURES"), ts(100));

        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(first, vec![("Pictures".to_string(), moved("Photos"), None)]);
        let (later, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(10_000));
        assert!(later.is_empty(), "{later:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_path_of_a_folder_drops_the_print_of_the_folder() {
        for waits_first in [false, true] {
            let (dir, feed, handle, tags) = feed_fixture();
            let root = dir.path();
            std::fs::create_dir(root.join("Docs")).expect("folder");
            std::fs::create_dir(root.join("Elsewhere")).expect("folder");
            handle.set_poll_time(ts(0));
            let cursor =
                expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
            listed(&feed, root, "Docs");
            vapor_platform::fs_ops::remove_empty_folder(&root.join("Docs")).expect("remove");
            let cursor = if waits_first {
                handle.emit_removed(root.join("Docs"), ts(0));
                poll_at(&feed, &handle, root, &tags, &cursor, ts(0)).1
            } else {
                cursor
            };
            std::os::unix::fs::symlink(root.join("Elsewhere"), root.join("Docs")).expect("link");
            if !waits_first {
                handle.emit_created(root.join("Docs"), ts(200));
            }

            poll_at(&feed, &handle, root, &tags, &cursor, ts(200));
            assert!(
                !holds_print(&feed, "Docs"),
                "the removal waited: {waits_first}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_renamed_folder_with_more_names_than_a_poll_reads_is_one_move() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Scans")).expect("folder");
        for index in 0..=constants::provider::CHANGES_FEED_NAMES_READ_PER_POLL {
            std::fs::write(root.join(format!("Scans/s{index:04}.txt")), b"").expect("file");
        }
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Scans");
        std::fs::rename(root.join("Scans"), root.join("Archive")).expect("rename");
        handle.emit(root.join("Scans"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Archive"), WatchEventKind::Renamed, ts(100));

        let (changes, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(100));
        assert_eq!(changes, vec![("Archive".to_string(), moved("Scans"), None)]);
    }

    /// Another folder takes the name right after the look that paired the
    /// move. The id in the feed is the one of the folder that moved.
    #[cfg(unix)]
    #[test]
    fn a_move_has_the_id_of_the_folder_that_moved_and_not_of_the_one_there_now() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        std::fs::create_dir(root.join("Scans")).expect("folder");
        std::fs::write(root.join("Scans/s.txt"), b"scan").expect("file");
        let id_at = |path: &Path| {
            let metadata = std::fs::symlink_metadata(path).expect("folder");
            FolderIds::on_the_volume_of(path).of(&metadata)
        };
        let id = id_at(&root.join("Scans"));
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        listed(&feed, root, "Scans");
        std::fs::rename(root.join("Scans"), root.join("Archive")).expect("rename");
        handle.emit(root.join("Scans"), WatchEventKind::Renamed, ts(100));
        handle.emit(root.join("Archive"), WatchEventKind::Renamed, ts(100));
        let (archive, away) = (root.join("Archive"), root.join("Away"));
        AFTER_THE_LOOK_AT_A_FOLDER.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                std::fs::rename(&archive, &away).expect("one more move");
                std::fs::create_dir(&archive).expect("another folder");
            }));
        });

        handle.set_poll_time(ts(100));
        let page = expect_page(feed.poll(root, &tags, Some(&cursor), 100).expect("poll"));
        let ids: Vec<_> = page
            .changes
            .iter()
            .filter(|change| change.kind == moved("Scans"))
            .map(|change| change.id.clone())
            .collect();
        assert_eq!(ids, std::slice::from_ref(&id));
        assert_eq!(id_at(&root.join("Away")), id);
        if id.is_some() {
            assert_ne!(id_at(&root.join("Archive")), id);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_read_of_a_folder_stops_at_the_names_left_and_opens_none_with_no_name_left() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        std::fs::create_dir(root.join("Docs")).expect("folder");
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(root.join("Docs").join(name), b"text").expect("file");
        }
        let edge = VolumeEdge::with_no_mount(root);
        let remote = RemotePath::new("Docs").expect("path");
        let read = |folders_left: &mut usize, names_left: &mut usize| {
            read_folder(&edge, &root.join("Docs"), &remote, folders_left, names_left)
        };

        let (mut folders_left, mut names_left) = (1, 3);
        assert!(matches!(
            read(&mut folders_left, &mut names_left),
            FolderRead::Read { .. }
        ));
        let (mut folders_left, mut names_left) = (1, 2);
        assert!(matches!(
            read(&mut folders_left, &mut names_left),
            FolderRead::OverBudget { .. }
        ));
        let (mut folders_left, mut names_left) = (1, 0);
        assert!(matches!(
            read(&mut folders_left, &mut names_left),
            FolderRead::OverBudget { .. }
        ));
        assert_eq!(folders_left, 1, "no folder is opened with no name left");
    }

    #[test]
    fn a_removal_next_to_a_file_that_never_stays_the_same_waits_one_long_window_at_most() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        handle.set_poll_time(ts(0));
        let mut cursor =
            expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        let log = root.join("app.log");
        handle.emit_removed(root.join("gone.txt"), ts(0));
        let mut removed_at = None;
        for second in 0..10u64 {
            append(&log, b"one more line\n");
            handle.emit_modified(&log, ts(second * 1_000));
            let (changes, next) = poll_at(&feed, &handle, root, &tags, &cursor, ts(second * 1_000));
            cursor = next;
            if changes.iter().any(|(path, _, _)| path == "gone.txt") {
                removed_at = Some(second);
                break;
            }
        }
        let removed_at = removed_at.expect("the removal is reported while the log is written");
        assert!(removed_at <= 4, "the removal waited {removed_at} s");
    }

    #[test]
    fn a_change_from_before_a_poll_with_no_cursor_is_left_to_the_scan() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let file = root.join("big.bin");
        append(&file, &[1_u8; 64]);
        handle.emit_created(&file, ts(0));
        handle.set_poll_time(ts(0));
        let cursor = expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        let (first, cursor) = poll_at(&feed, &handle, root, &tags, &cursor, ts(1_000));
        let (second, _) = poll_at(&feed, &handle, root, &tags, &cursor, ts(2_000));
        assert!(
            first.is_empty() && second.is_empty(),
            "the scan after the baseline compares the file: {first:?} {second:?}"
        );
    }

    #[test]
    fn a_change_from_before_a_poll_with_no_cursor_is_reported_after_a_refused_download() {
        let (dir, feed, handle, tags) = feed_fixture();
        let root = dir.path();
        let file = root.join("big.bin");
        append(&file, &[1_u8; 64]);
        handle.emit_created(&file, ts(0));
        handle.set_poll_time(ts(0));
        let mut cursor =
            expect_page(feed.poll(root, &tags, None, 100).expect("baseline")).next_cursor;
        // The scan of the start asks for the file at once.
        handle.set_poll_time(ts(300));
        let version = FileVersion::of_metadata(&std::fs::metadata(&file).expect("metadata"));
        assert!(feed.refuses_while_written(&RemotePath::new("big.bin").expect("path"), version));

        let mut reported = false;
        let mut at = ts(1_000);
        while at <= ts(300) + LONG_WINDOW + SHORT_WINDOW {
            let (changes, next) = poll_at(&feed, &handle, root, &tags, &cursor, at);
            cursor = next;
            reported |= !changes.is_empty();
            at += Duration::from_secs(1);
        }
        assert!(
            reported,
            "the report is what starts the refused download again"
        );
    }
}
