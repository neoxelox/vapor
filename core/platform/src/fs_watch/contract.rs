//! The contract every `FsWatcher` must keep, run as one body against
//! the in-memory fake on every host and the native watcher on each
//! shipping OS, so the two cannot drift on what an event looks like.
//!
//! The body performs real filesystem actions under a throwaway root
//! and reads what the watcher delivers. The fake sees no OS events, so
//! the test drives it through `reflect`, which mirrors each action as
//! the events a native watcher would report; for the native watcher
//! `reflect` does nothing and the OS is the source. Either way the
//! same assertions run.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

use super::{FsWatcher, FsWatcherError, WatchEvent, WatchEventKind};

/// What the contract does to the tree, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Create,
    Modify,
    RenameAway,
    RenameIn,
    Remove,
}

pub struct ContractHarness<'a> {
    pub start:
        &'a dyn Fn(PathBuf, Sender<WatchEvent>) -> Result<Box<dyn FsWatcher>, FsWatcherError>,
    /// Mirrors an action as the events a native watcher would report,
    /// through a clone of the watcher's own channel; a no-op for a
    /// watcher with an OS behind it.
    pub reflect: &'a dyn Fn(&Sender<WatchEvent>, &Path, Action),
    /// How long a native backend may take to deliver an event.
    pub delivery: Duration,
}

/// Drains events until one about `path` with an acceptable kind
/// arrives or the deadline passes. Every event drained on the way is
/// checked against the shape rules.
fn wait_for(
    receiver: &Receiver<WatchEvent>,
    root: &Path,
    path: &Path,
    accept: &[WatchEventKind],
    started: SystemTime,
    deadline: Duration,
) -> WatchEvent {
    let until = Instant::now() + deadline;
    let mut seen = Vec::new();
    while Instant::now() < until {
        let Ok(event) = receiver.recv_timeout(Duration::from_millis(50)) else {
            continue;
        };
        assert!(
            event.path.is_absolute(),
            "event paths are absolute: {:?}",
            event.path
        );
        assert!(
            event.path.starts_with(root),
            "event paths lie under the watch root: {:?} not under {:?}",
            event.path,
            root
        );
        assert!(
            event.observed_at + Duration::from_secs(5) >= started,
            "observed_at is not before the action that caused it"
        );
        assert!(
            event.observed_at <= SystemTime::now() + Duration::from_secs(5),
            "observed_at is not in the future"
        );
        if event.path == path && accept.contains(&event.kind) {
            return event;
        }
        seen.push(event);
    }
    panic!(
        "no {accept:?} event for {} within {deadline:?}; saw {seen:?}",
        path.display()
    );
}

/// Returns when the watcher has delivered an event. A native backend
/// arms on its own thread and does not say when it is live, so the
/// proof is an event that follows a probe file. Each attempt writes a
/// new probe.
fn wait_until_armed(
    harness: &ContractHarness<'_>,
    receiver: &Receiver<WatchEvent>,
    mirror: &Sender<WatchEvent>,
    root: &Path,
) {
    let until = Instant::now() + harness.delivery;
    for attempt in 0.. {
        let probe = root.join(format!("arming-{attempt}.probe"));
        std::fs::write(&probe, b"probe").expect("probe");
        (harness.reflect)(mirror, &probe, Action::Create);
        if receiver.recv_timeout(Duration::from_millis(100)).is_ok() {
            return;
        }
        assert!(
            Instant::now() < until,
            "the watcher delivered no event within {:?} of its start",
            harness.delivery
        );
    }
}

pub fn run(harness: ContractHarness<'_>) {
    let temp = tempfile::TempDir::new().expect("temp dir");
    let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical root");
    let (sender, receiver) = std::sync::mpsc::channel();
    let mirror = sender.clone();
    let watcher = (harness.start)(root.clone(), sender).expect("watcher starts");
    assert_eq!(
        watcher.watch_root(),
        root.as_path(),
        "the watch root reads back canonical"
    );
    wait_until_armed(&harness, &receiver, &mirror, &root);

    let file = root.join("contract.txt");
    let started = SystemTime::now();
    std::fs::write(&file, b"first").expect("create");
    (harness.reflect)(&mirror, &file, Action::Create);
    wait_for(
        &receiver,
        &root,
        &file,
        &[WatchEventKind::Created, WatchEventKind::Modified],
        started,
        harness.delivery,
    );

    let started = SystemTime::now();
    std::fs::write(&file, b"second, longer").expect("modify");
    (harness.reflect)(&mirror, &file, Action::Modify);
    wait_for(
        &receiver,
        &root,
        &file,
        &[WatchEventKind::Modified, WatchEventKind::Created],
        started,
        harness.delivery,
    );

    // A tool writes as many bytes and gives the file its old time. Only the
    // report of the write says that the file changed.
    let started = SystemTime::now();
    let time = std::fs::metadata(&file).and_then(|metadata| metadata.modified());
    std::fs::write(&file, b"third!, longer").expect("modify");
    let written = std::fs::File::options().write(true).open(&file);
    written
        .and_then(|written| written.set_modified(time?))
        .expect("the old time");
    (harness.reflect)(&mirror, &file, Action::Modify);
    wait_for(
        &receiver,
        &root,
        &file,
        &[WatchEventKind::Modified, WatchEventKind::Created],
        started,
        harness.delivery,
    );

    let renamed = root.join("renamed.txt");
    let started = SystemTime::now();
    std::fs::rename(&file, &renamed).expect("rename");
    (harness.reflect)(&mirror, &file, Action::RenameAway);
    (harness.reflect)(&mirror, &renamed, Action::RenameIn);
    // A rename reaches the engine as a removal of the old name and a
    // creation of the new one, or as `Renamed` halves it re-stats.
    wait_for(
        &receiver,
        &root,
        &file,
        &[WatchEventKind::Removed, WatchEventKind::Renamed],
        started,
        harness.delivery,
    );
    wait_for(
        &receiver,
        &root,
        &renamed,
        &[WatchEventKind::Created, WatchEventKind::Renamed],
        started,
        harness.delivery,
    );

    let started = SystemTime::now();
    std::fs::remove_file(&renamed).expect("remove");
    (harness.reflect)(&mirror, &renamed, Action::Remove);
    wait_for(
        &receiver,
        &root,
        &renamed,
        &[WatchEventKind::Removed, WatchEventKind::Renamed],
        started,
        harness.delivery,
    );

    drop(mirror);
    drop(watcher);
    assert_disconnects(&receiver, harness.delivery);
}

/// Dropping the watcher closes the channel: a consumer blocked on it
/// wakes with a disconnect instead of hanging.
fn assert_disconnects(receiver: &Receiver<WatchEvent>, delivery: Duration) {
    let until = Instant::now() + delivery;
    loop {
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if Instant::now() < until => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                panic!("the channel stayed open after the watcher was dropped")
            }
            Ok(_) => {}
        }
    }
}

/// Every permission taken off a folder, until the guard goes, so the
/// temporary tree can be removed.
#[cfg(unix)]
struct LockedFolders(Vec<PathBuf>);

#[cfg(unix)]
impl LockedFolders {
    /// `None` when the test runs as a user that permissions do not stop.
    fn lock(folders: &[PathBuf]) -> Option<Self> {
        use std::os::unix::fs::PermissionsExt;
        let locked = Self(folders.to_vec());
        for folder in folders {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o000)).expect("lock");
        }
        folders
            .iter()
            .all(|folder| std::fs::read_dir(folder).is_err())
            .then_some(locked)
    }

    fn unlock(folder: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755));
    }
}

#[cfg(unix)]
impl Drop for LockedFolders {
    fn drop(&mut self) {
        for folder in &self.0 {
            Self::unlock(folder);
        }
    }
}

/// A folder that the user may not read does not stop the watcher: what
/// happens in the folders next to it, and under them, is reported. When
/// the folder can be read again, what happens in it is reported too.
#[cfg(unix)]
pub fn run_with_folders_that_may_not_be_read(harness: ContractHarness<'_>) {
    let temp = tempfile::TempDir::new().expect("temp dir");
    let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical root");
    // Folders on both sides of the locked one, made before it and after
    // it, so the order in which the directory lists them does not
    // matter; and a locked folder one level down.
    let watched: Vec<PathBuf> = (0..8)
        .map(|index| root.join(format!("folder-{index}")))
        .chain([root.join("folder-0").join("inner")])
        .collect();
    let locked = root.join("locked");
    let locked_below = root.join("folder-0").join("locked");
    let (before, after) = watched.split_at(4);
    for folder in before.iter().chain([&locked, &locked_below]).chain(after) {
        std::fs::create_dir_all(folder).expect("folder");
    }
    let Some(guard) = LockedFolders::lock(&[locked.clone(), locked_below.clone()]) else {
        return;
    };

    let (sender, receiver) = std::sync::mpsc::channel();
    let mirror = sender.clone();
    let watcher = (harness.start)(root.clone(), sender)
        .expect("a folder that may not be read does not stop the watcher");
    wait_until_armed(&harness, &receiver, &mirror, &root);

    for folder in &watched {
        let file = folder.join("next-to-a-locked-folder.txt");
        let started = SystemTime::now();
        std::fs::write(&file, b"seen").expect("write");
        (harness.reflect)(&mirror, &file, Action::Create);
        wait_for(
            &receiver,
            &root,
            &file,
            &[WatchEventKind::Created, WatchEventKind::Modified],
            started,
            harness.delivery,
        );
    }

    // The watch of the folder follows the change of its permissions on
    // a thread of its own, so a new file is written until one of them,
    // whichever, is reported.
    LockedFolders::unlock(&locked);
    let until = Instant::now() + harness.delivery;
    'tries: for attempt in 0.. {
        let file = locked.join(format!("readable-again-{attempt}.txt"));
        std::fs::write(&file, b"seen").expect("write");
        (harness.reflect)(&mirror, &file, Action::Create);
        let next_try = (Instant::now() + Duration::from_millis(200)).min(until);
        while let Some(left) = next_try.checked_duration_since(Instant::now()) {
            let Ok(event) = receiver.recv_timeout(left) else {
                break;
            };
            if event.path.parent() == Some(locked.as_path())
                && matches!(
                    event.kind,
                    WatchEventKind::Created | WatchEventKind::Modified
                )
            {
                break 'tries;
            }
        }
        assert!(
            Instant::now() < until,
            "no event from a folder that can be read again within {:?}",
            harness.delivery
        );
    }

    drop(mirror);
    drop(watcher);
    assert_disconnects(&receiver, harness.delivery);
    drop(guard);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_watch::InMemoryFsWatcher;

    fn start_fake(
        root: PathBuf,
        sender: Sender<WatchEvent>,
    ) -> Result<Box<dyn FsWatcher>, FsWatcherError> {
        InMemoryFsWatcher::start(root, sender).map(|w| Box::new(w) as Box<dyn FsWatcher>)
    }

    fn reflect_for_the_fake(mirror: &Sender<WatchEvent>, path: &Path, action: Action) {
        let kind = match action {
            Action::Create | Action::RenameIn => WatchEventKind::Created,
            Action::Modify => WatchEventKind::Modified,
            Action::RenameAway | Action::Remove => WatchEventKind::Removed,
        };
        let _ = mirror.send(WatchEvent {
            path: path.to_path_buf(),
            kind,
            observed_at: SystemTime::now(),
        });
    }

    #[test]
    fn the_fake_watcher_keeps_the_contract() {
        run(ContractHarness {
            start: &start_fake,
            reflect: &reflect_for_the_fake,
            delivery: Duration::from_millis(500),
        });
    }

    #[cfg(unix)]
    #[test]
    fn the_fake_watcher_reports_the_folders_next_to_one_that_may_not_be_read() {
        run_with_folders_that_may_not_be_read(ContractHarness {
            start: &start_fake,
            reflect: &reflect_for_the_fake,
            delivery: Duration::from_millis(500),
        });
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_native_watcher_keeps_the_contract() {
        let start = |root: PathBuf, sender: Sender<WatchEvent>| {
            crate::fs_watch::start_native_watcher(root, sender)
        };
        let reflect = |_: &Sender<WatchEvent>, _: &Path, _: Action| {};
        run(ContractHarness {
            start: &start,
            reflect: &reflect,
            delivery: Duration::from_secs(10),
        });
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_native_watcher_reports_the_folders_next_to_one_that_may_not_be_read() {
        let start = |root: PathBuf, sender: Sender<WatchEvent>| {
            crate::fs_watch::start_native_watcher(root, sender)
        };
        let reflect = |_: &Sender<WatchEvent>, _: &Path, _: Action| {};
        run_with_folders_that_may_not_be_read(ContractHarness {
            start: &start,
            reflect: &reflect,
            delivery: Duration::from_secs(10),
        });
    }
}
