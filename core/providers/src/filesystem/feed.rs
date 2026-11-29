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

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use vapor_platform::fs_watch::{
    FsWatcher, WatchEvent, WatchEventKind, start_native_watcher_with_error_handler,
};
use vapor_shared::constants;

use super::{VolumeEdge, is_internal_file_name};
use crate::logging;
use crate::tags::OpIdTagStore;
use crate::{
    ChangesPoll, ProviderError, RemoteChange, RemoteChangeKind, RemoteChangesPage, RemotePath,
};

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
    watcher: Mutex<Option<Box<dyn FsWatcher>>>,
    ring: Mutex<FeedRing>,
    /// The time of a poll, when a test drives the feed by hand.
    poll_time: Arc<Mutex<Option<SystemTime>>>,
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
}

impl ChangesFeed {
    pub(crate) fn new() -> Self {
        let (sender, receiver) = channel();
        Self {
            sender,
            receiver: Mutex::new(receiver),
            watcher: Mutex::new(None),
            ring: Mutex::new(FeedRing {
                entries: VecDeque::new(),
                next_sequence: 1,
                lost_events: false,
            }),
            poll_time: Arc::new(Mutex::new(None)),
        }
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
            self.watcher
                .lock()
                .expect("changes feed watcher mutex poisoned")
                .is_some()
                .then(SystemTime::now)
        })
    }

    pub(crate) fn ensure_native_watcher(&self, root: &Path) -> Result<(), ProviderError> {
        let mut watcher = self
            .watcher
            .lock()
            .expect("changes feed watcher mutex poisoned");
        if watcher.is_some() {
            return Ok(());
        }
        // The feed re-derives change kinds by stat, so a lost event only
        // delays convergence until the next reconcile, but a watcher
        // backend error should still be visible in the logs.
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
        *watcher = Some(started);
        Ok(())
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
            return Ok(ChangesPoll::Page(RemoteChangesPage {
                changes: Vec::new(),
                next_cursor: ring.head_cursor().to_string(),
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
        }))
    }

    fn drain_watch_events(&self, root: &Path, tags: &OpIdTagStore, edge: &VolumeEdge) {
        let receiver = self
            .receiver
            .lock()
            .expect("changes feed receiver mutex poisoned");
        let mut ring = self.ring.lock().expect("changes feed ring mutex poisoned");
        let events: Vec<WatchEvent> = receiver.try_iter().collect();
        // When an object that is gone now was found gone: at this poll.
        // The newest thing the watcher said in this batch is the least
        // that time can be, for a feed with no clock.
        let Some(newest) = events.iter().map(|event| event.observed_at).max() else {
            return;
        };
        let found_gone_at = self.time_of_poll().map_or(newest, |now| now.max(newest));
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
            if edge.path_is_beyond(&event.path) {
                // A disk mounted at a folder of the cloud folder: the
                // mount point itself, or a path of the disk. Nothing
                // there is an object of the cloud folder. A path that
                // is not on the disk says nothing either about the
                // object that the disk hides under the same name.
                continue;
            }
            if directory_appeared(root, &event) {
                // A directory that appeared (created, renamed in) may
                // already hold files the watcher never reported: on
                // inotify anything that lands before the new watch is
                // attached, on every backend the contents of a moved
                // tree. Report them as the changes the watcher would
                // have delivered one by one. A tree larger than the
                // ring rolls the cursor over, which the engine answers
                // with a reconcile.
                let mut reported = 0usize;
                report_directory_files(
                    root,
                    tags,
                    edge,
                    &event.path,
                    event.observed_at,
                    &mut |change| {
                        reported += 1;
                        ring.push(change);
                    },
                );
                logging::debug(
                    "Changes-feed directory appeared; reported its files",
                    &[
                        ("path", event.path.display().to_string()),
                        ("files", reported.to_string()),
                    ],
                );
                continue;
            }
            if let Some(change) = normalize_watch_event(root, tags, edge, event, found_gone_at) {
                ring.push(change);
            }
        }
    }
}

/// A `Created`, `Renamed`, or `Other` event whose path is now a
/// directory strictly inside the root.
fn directory_appeared(root: &Path, event: &WatchEvent) -> bool {
    matches!(
        event.kind,
        WatchEventKind::Created | WatchEventKind::Renamed | WatchEventKind::Other
    ) && event.path != root
        // No name on the way is one of Vapor's own: a folder that
        // appears in the trash of the cloud root is not walked.
        && event.path.strip_prefix(root).is_ok_and(|inside| {
            inside.components().all(|name| {
                name.as_os_str()
                    .to_str()
                    .is_some_and(|name| !is_internal_file_name(name))
            })
        })
        && fs::symlink_metadata(&event.path).is_ok_and(|metadata| metadata.is_dir())
}

/// Walks `directory` and hands one `CreatedOrModified` change per
/// regular file to `sink`, skipping symlinks, internal names, and a
/// folder that a disk is mounted at.
fn report_directory_files(
    root: &Path,
    tags: &OpIdTagStore,
    edge: &VolumeEdge,
    directory: &Path,
    observed_at: SystemTime,
    sink: &mut dyn FnMut(RemoteChange),
) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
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
        if metadata.is_dir() {
            report_directory_files(root, tags, edge, &path, observed_at, sink);
            continue;
        }
        if !metadata.is_file() {
            // A pipe, a socket, a device: not an object.
            continue;
        }
        let Some(remote_path) = RemotePath::from_local(root, &path) else {
            continue;
        };
        sink(RemoteChange {
            path: remote_path,
            kind: RemoteChangeKind::CreatedOrModified,
            observed_at,
            op_id: tags.read_op_id(&path),
            content_hash: None,
            size_bytes: Some(metadata.len()),
            modified_at: metadata.modified().ok(),
            id: None,
        });
    }
}

/// Maps a raw watch event onto a feed change. `None` drops the event:
/// paths outside the root, the root itself, internal temp/side-files,
/// symlinks, and directory events (directories materialize through
/// their children or reconcile). `found_gone_at` is the time of the
/// poll that reads the event: when an object that is gone was found
/// gone.
fn normalize_watch_event(
    root: &Path,
    tags: &OpIdTagStore,
    edge: &VolumeEdge,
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
        let depth = remote_path.as_str().split('/').count();
        let stored_tail: Vec<_> = stored.components().rev().take(depth).collect();
        let respelled = stored_tail
            .into_iter()
            .rev()
            .fold(root.to_path_buf(), |path, component| path.join(component));
        remote_path = RemotePath::from_local(root, &respelled)?;
    }

    match fs::symlink_metadata(&event.path) {
        Ok(metadata) => {
            // Regular files only: a link, a folder, a pipe, a socket,
            // and a device are not objects of the cloud folder.
            if !metadata.file_type().is_file() {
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
            // and the removal came after it. The engine drops a removal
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
        // was removed. The folder is there: nothing was removed.
        let no_mount = VolumeEdge::with_no_mount(root);
        handle.emit_removed(root.join("docs"), ts(7));
        let page = expect_page(
            feed.poll_within(root, &tags, &no_mount, Some(&page.next_cursor), 100)
                .expect("poll"),
        );
        assert_eq!(page.changes, vec![]);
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
}
