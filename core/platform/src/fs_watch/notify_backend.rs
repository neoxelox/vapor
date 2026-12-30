//! The `notify`-backed `FsWatcher` shared by macOS (FSEvents) and Linux
//! (inotify): it owns the `RecommendedWatcher` handle and forwards
//! normalized events onto the supplied `Sender`. The runtime-thread
//! half of the discipline (per-component symlink resolution, durable
//! enqueue) lives in `core/daemon::fs_events`.
//!
//! Two backend conditions surface as events rather than silence. A
//! kernel queue overflow (inotify's `Q_OVERFLOW`, reported by `notify`
//! as a path-less `Rescan`) becomes an `Other` event on the watch root,
//! which the engine answers with a whole-scope reconcile. A watch that
//! cannot be added because the host's inotify watch limit is reached
//! fails the start with a message naming the sysctl to raise.
//!
//! inotify refuses a watch on a folder that the user may not read. That
//! folder is left out, and the rest of the tree is watched. The scans
//! of the engine read the tree on their own, and they tell the user
//! about a folder that they cannot read. When the folder can be read
//! again, the attribute event of the change gives it its watch.
//!
//! Another program can remove folders while the watches are added, as git
//! does all the time. `notify` stops its walk there, and it does not always
//! say at which folder. The watcher goes on with the folders that are left.
//! At its start it then reports the root as one where something changed.
//!
//! On Linux the watcher also waits for a disk that leaves a folder of
//! the tree (`linux.rs` says why), and it leaves out what a disk holds:
//! nothing there syncs, and a disk with many folders would use up the
//! watches of the user. `notify` takes no folder out of a recursive
//! watch, so each folder on the way to a disk gets a watch of its own
//! only, and the watcher adds the ones of the folders in it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, Weak};
use std::time::SystemTime;

use notify::event::{CreateKind, MetadataKind, ModifyKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use vapor_shared::constants;
use vapor_shared::logging::GlobalComponentLogger;

use super::{FsWatcher, FsWatcherError, WatchErrorHandler, WatchEvent, WatchEventKind};

#[cfg(target_os = "linux")]
use super::linux::disks_inside;

/// FSEvents watches a path, whatever is mounted below it.
#[cfg(not(target_os = "linux"))]
fn disks_inside(_root: &Path) -> Vec<PathBuf> {
    Vec::new()
}

static LOGGER: GlobalComponentLogger =
    GlobalComponentLogger::new("platform", constants::runtime::DAEMON_LOG_FILE_NAME);

pub struct NativeFsWatcher {
    /// `None` only while this is dropped.
    watcher: Option<Arc<Mutex<RecommendedWatcher>>>,
    watch_root: PathBuf,
    /// Ends with the watcher.
    #[cfg(target_os = "linux")]
    _mounts: super::linux::MountWatch,
    #[cfg(all(test, target_os = "linux"))]
    by_hand: Arc<Mutex<ByHand>>,
}

impl Drop for NativeFsWatcher {
    fn drop(&mut self) {
        let watcher = self.watcher.take();
        if super::keeps_watches() {
            std::mem::forget(watcher);
        }
    }
}

impl std::fmt::Debug for NativeFsWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeFsWatcher")
            .field("watch_root", &self.watch_root)
            .finish()
    }
}

impl NativeFsWatcher {
    pub fn start(watch_root: PathBuf, sender: Sender<WatchEvent>) -> Result<Self, FsWatcherError> {
        Self::start_with_error_handler(watch_root, sender, None)
    }

    pub fn start_with_error_handler(
        watch_root: PathBuf,
        sender: Sender<WatchEvent>,
        on_error: Option<WatchErrorHandler>,
    ) -> Result<Self, FsWatcherError> {
        Self::start_beside(watch_root, sender, on_error, disks_inside, Watcher::watch)
    }

    /// Starts the watcher beside the disks that `disks` names inside the
    /// root, each time that it adds watches. `watch` adds the first ones.
    fn start_beside(
        watch_root: PathBuf,
        sender: Sender<WatchEvent>,
        on_error: Option<WatchErrorHandler>,
        disks: fn(&Path) -> Vec<PathBuf>,
        watch: Watch,
    ) -> Result<Self, FsWatcherError> {
        let watch_root = canonical_watch_root(watch_root)?;
        let callback_sender = sender;
        let callback_root: Arc<Path> = Arc::from(watch_root.as_path());
        let by_hand: Arc<Mutex<ByHand>> = Arc::default();
        let callback_by_hand = Arc::clone(&by_hand);
        let (to_watch, to_watch_rx) = std::sync::mpsc::channel();
        let (helper_sender, helper_on_error) = (callback_sender.clone(), on_error.clone());
        let callback_sender_of_the_start = callback_sender.clone();
        #[cfg(target_os = "linux")]
        let (mounts, mount_sender, mount_on_error) = (
            super::linux::MountsInside::read(&watch_root)
                .map_err(|error| FsWatcherError::Backend(Box::new(error)))?,
            callback_sender.clone(),
            on_error.clone(),
        );

        // A link in the root is no part of the sync, so the folder that
        // it leads to gets no watch. The root itself has its links
        // resolved by now.
        let mut watcher = RecommendedWatcher::new(
            move |result| {
                note_a_folder_to_watch_by_hand(&callback_by_hand, &to_watch, &result);
                forward_event(&callback_sender, &callback_root, on_error.as_ref(), result);
            },
            notify::Config::default().with_follow_symlinks(false),
        )
        .map_err(|error| FsWatcherError::Backend(Box::new(error)))?;

        let mut added = Adding::new(&by_hand, disks(&watch_root));
        added.watch = watch;
        let mode = added.mode_of(&watch_root);
        let go_below = match watch(&mut watcher, &watch_root, mode) {
            Ok(()) => mode == RecursiveMode::NonRecursive,
            Err(error) => match what_stopped(&error, &watch_root) {
                Some(Stopped::Below { gone }) if is_a_folder(&watch_root) => {
                    added.missed |= gone;
                    true
                }
                _ => return Err(watch_failure(error, &watch_root)),
            },
        };
        if go_below {
            watch_below(&mut watcher, &watch_root, &mut added)
                .map_err(|error| watch_failure(error, &watch_root))?;
        }
        if added.missed {
            LOGGER.info(
                "Folders went away while the watcher started; it watches the ones that are left",
                &[("watch_root", watch_root.display().to_string())],
            );
            let _ = callback_sender_of_the_start.send(something_changed_in(&watch_root));
        }
        let watcher = Arc::new(Mutex::new(watcher));
        #[cfg(target_os = "linux")]
        let mounts = {
            let (watcher, by_hand) = (Arc::downgrade(&watcher), Arc::clone(&by_hand));
            let root = watch_root.clone();
            mounts
                .watch(move |folder| {
                    if let Some(watcher) = watcher.upgrade() {
                        take_back_a_folder(
                            &watcher,
                            &mut Adding::new(&by_hand, disks(&root)),
                            &mount_sender,
                            mount_on_error.as_ref(),
                            folder,
                        );
                    }
                })
                .map_err(|error| FsWatcherError::Backend(Box::new(error)))?
        };
        if let Some(first) = added.refused.first() {
            LOGGER.info(
                "The watcher leaves out the folders that it may not read",
                &[
                    ("watch_root", watch_root.display().to_string()),
                    ("folders", added.refused.len().to_string()),
                    ("first", first.display().to_string()),
                ],
            );
        }
        #[cfg(all(test, target_os = "linux"))]
        let by_hand_of_the_test = Arc::clone(&by_hand);
        // On Linux a folder can come above a disk later, when an upper
        // disk leaves and uncovers one below it.
        if go_below || cfg!(target_os = "linux") {
            let root = watch_root.clone();
            watch_folders_by_hand(
                Arc::downgrade(&watcher),
                by_hand,
                move || disks(&root),
                to_watch_rx,
                helper_sender,
                helper_on_error,
            )?;
        }

        Ok(Self {
            watcher: Some(watcher),
            watch_root,
            #[cfg(target_os = "linux")]
            _mounts: mounts,
            #[cfg(all(test, target_os = "linux"))]
            by_hand: by_hand_of_the_test,
        })
    }
}

/// [`Watcher::watch`], or what a test puts in its place.
type Watch = fn(&mut RecommendedWatcher, &Path, RecursiveMode) -> notify::Result<()>;

/// Why a `watch` call for a folder ended before it had watched the tree.
enum Stopped {
    /// The user may not read the folder of the call.
    Refused,
    /// The folder of the call is gone.
    Gone,
    /// A folder below it went away or may not be read, or `notify` does not
    /// say which one it was. The rest of the tree has no watch yet.
    Below { gone: bool },
}

/// The folders for which `notify` alone is not enough.
#[derive(Default)]
struct ByHand {
    /// inotify refused a watch: the user may not read them.
    left_out: BTreeSet<PathBuf>,
    /// A disk is mounted somewhere below. The watch is of the folder
    /// only, and `notify` adds none for a folder that is made in it.
    above_a_disk: BTreeSet<PathBuf>,
}

/// One walk that adds watches. A folder joins the sets at once, while the
/// walk goes on, so the callback sees a change of it that comes before
/// the end of the walk.
struct Adding<'a> {
    by_hand: &'a Mutex<ByHand>,
    disks: Vec<PathBuf>,
    refused: Vec<PathBuf>,
    /// A folder went away while the walk went on.
    missed: bool,
    watch: Watch,
}

impl ByHand {
    fn is_in_a_folder_above_a_disk(&self, path: &Path) -> bool {
        path.parent()
            .is_some_and(|folder| self.above_a_disk.contains(folder))
    }
}

impl<'a> Adding<'a> {
    fn new(by_hand: &'a Mutex<ByHand>, disks: Vec<PathBuf>) -> Self {
        Self {
            by_hand,
            disks,
            refused: Vec::new(),
            missed: false,
            watch: Watcher::watch,
        }
    }

    fn refuse(&mut self, folder: &Path) {
        lock(self.by_hand).left_out.insert(folder.to_path_buf());
        self.refused.push(folder.to_path_buf());
    }

    fn is_on_a_disk(&self, folder: &Path) -> bool {
        self.disks.iter().any(|disk| folder.starts_with(disk))
    }

    /// How `folder` is watched: a folder above a disk alone, and every
    /// other one with what is below it.
    fn mode_of(&self, folder: &Path) -> RecursiveMode {
        if !self.disks.iter().any(|disk| disk.starts_with(folder)) {
            return RecursiveMode::Recursive;
        }
        lock(self.by_hand).above_a_disk.insert(folder.to_path_buf());
        RecursiveMode::NonRecursive
    }
}

fn lock(by_hand: &Mutex<ByHand>) -> std::sync::MutexGuard<'_, ByHand> {
    by_hand.lock().expect("folders by hand mutex poisoned")
}

/// Why a `watch` call for `folder` failed, when a folder that may not be read
/// or that is gone is the reason. `notify` finds that a folder is gone at
/// two moments. Before it adds the watch, the error is `PathNotFound`, and it
/// names the folder except when it is the one of the call. Right after that,
/// it is an error of the system with no name.
fn what_stopped(error: &notify::Error, folder: &Path) -> Option<Stopped> {
    use std::io::ErrorKind::{NotADirectory, NotFound, PermissionDenied};
    let (gone, no_name_is_the_folder) = match &error.kind {
        notify::ErrorKind::PathNotFound => (true, true),
        notify::ErrorKind::Io(io) => match io.kind() {
            PermissionDenied => (false, false),
            // A file can have taken the place of a folder.
            NotFound | NotADirectory => (true, false),
            _ => return None,
        },
        _ => return None,
    };
    let is_the_folder = match error.paths.first() {
        Some(path) => path == folder,
        None => no_name_is_the_folder,
    };
    Some(match (is_the_folder, gone) {
        (true, true) => Stopped::Gone,
        (true, false) => Stopped::Refused,
        (false, gone) => Stopped::Below { gone },
    })
}

/// Watches `folder` and every folder under it that inotify accepts and
/// that is on no disk.
/// `notify` walks the tree and stops at the first folder that inotify
/// refuses; the watches that it added before stay, each one recursive,
/// so `notify` also watches the folders that are made in them later.
/// After a stop below `folder`, and in a folder above a disk, the walk goes
/// on one level down.
fn watch_tree(
    watcher: &mut RecommendedWatcher,
    folder: &Path,
    added: &mut Adding<'_>,
) -> notify::Result<()> {
    // `notify` follows a link at the path that it is given. A link can
    // have taken the place of a folder that was left out.
    // The disk comes first: a look at the mount point of a network disk
    // waits for its server.
    if added.is_on_a_disk(folder) || !is_a_folder(folder) {
        return Ok(());
    }
    let mode = added.mode_of(folder);
    let Err(error) = (added.watch)(watcher, folder, mode) else {
        return match mode {
            RecursiveMode::Recursive => Ok(()),
            RecursiveMode::NonRecursive => watch_below(watcher, folder, added),
        };
    };
    match what_stopped(&error, folder) {
        None => Err(error),
        Some(Stopped::Gone) => {
            added.missed = true;
            Ok(())
        }
        Some(Stopped::Refused) => {
            added.refuse(folder);
            Ok(())
        }
        // When this folder is the one that is gone, nothing is below it.
        Some(Stopped::Below { gone }) => {
            added.missed |= gone;
            watch_below(watcher, folder, added)
        }
    }
}

/// Whether a folder is at `path`, and no link to one.
fn is_a_folder(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Watches the subfolders of `folder`, which has its watch.
fn watch_below(
    watcher: &mut RecommendedWatcher,
    folder: &Path,
    added: &mut Adding<'_>,
) -> notify::Result<()> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        // The folder changed since its watch was added. Its watch
        // reports what happens in it next.
        return Ok(());
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            watch_tree(watcher, &entry.path(), added)?;
        }
    }
    Ok(())
}

/// Sends the thread that adds watches a left-out folder whose permissions
/// changed, and what is made in a folder above a disk. The folder that
/// holds it reports both.
fn note_a_folder_to_watch_by_hand(
    by_hand: &Mutex<ByHand>,
    to_watch: &Sender<PathBuf>,
    result: &Result<Event, notify::Error>,
) {
    let Ok(event) = result else {
        return;
    };
    let is_new = match event.kind {
        EventKind::Modify(ModifyKind::Metadata(
            MetadataKind::Any | MetadataKind::Permissions | MetadataKind::Ownership,
        )) => false,
        EventKind::Create(CreateKind::Folder)
        | EventKind::Modify(ModifyKind::Name(RenameMode::To)) => true,
        _ => return,
    };
    let by_hand = lock(by_hand);
    for path in &event.paths {
        if (is_new && by_hand.is_in_a_folder_above_a_disk(path))
            || (!is_new && by_hand.left_out.contains(path))
        {
            let _ = to_watch.send(path.clone());
        }
    }
}

/// Starts the thread that adds the watches of a left-out folder that can
/// be read again, and of a folder that is made above a disk. The second
/// one is reported again once it has its watch: a file that was made in
/// it before that gave no event. A `watch` call waits for the thread of `notify` that runs the callback, so the
/// callback cannot make it. The thread ends when the watcher is dropped:
/// the callback, which holds the other end of the channel, goes with it. A
/// watch that is kept ends with the process, and this thread too.
fn watch_folders_by_hand(
    watcher: Weak<Mutex<RecommendedWatcher>>,
    by_hand: Arc<Mutex<ByHand>>,
    disks: impl Fn() -> Vec<PathBuf> + Send + 'static,
    to_watch: std::sync::mpsc::Receiver<PathBuf>,
    sender: Sender<WatchEvent>,
    on_error: Option<WatchErrorHandler>,
) -> Result<(), FsWatcherError> {
    std::thread::Builder::new()
        .name("vapor-fswatch-by-hand".to_string())
        .spawn(move || {
            while let Ok(folder) = to_watch.recv() {
                // Two changes in a row send a left-out folder two times.
                let was_left_out = {
                    let by_hand = lock(&by_hand);
                    if !by_hand.left_out.contains(&folder)
                        && !by_hand.is_in_a_folder_above_a_disk(&folder)
                    {
                        continue;
                    }
                    by_hand.left_out.contains(&folder)
                };
                let mut added = Adding::new(&by_hand, disks());
                let Some(watcher) = watcher.upgrade() else {
                    return;
                };
                let result = watch_tree(
                    &mut watcher.lock().expect("watcher mutex poisoned"),
                    &folder,
                    &mut added,
                );
                if let Err(error) = result {
                    if let Some(handler) = &on_error {
                        handler(&error.to_string());
                    }
                    continue;
                }
                if !was_left_out {
                    if is_a_folder(&folder) && !added.is_on_a_disk(&folder) {
                        report_a_folder(&sender, &folder);
                    }
                    continue;
                }
                if added.refused.contains(&folder) {
                    continue;
                }
                lock(&by_hand).left_out.remove(&folder);
                if folder.is_dir() {
                    LOGGER.info(
                        "A folder that the watcher left out can be read; it is watched",
                        &[("folder", folder.display().to_string())],
                    );
                }
            }
        })
        .map(|_| ())
        .map_err(|error| FsWatcherError::Backend(Box::new(error)))
}

/// Watches `folder`, whose disk left, and every folder under it, and
/// then reports it as a folder that appeared. The watches come first, so
/// no change falls between the report and them.
#[cfg(target_os = "linux")]
fn take_back_a_folder(
    watcher: &Mutex<RecommendedWatcher>,
    added: &mut Adding<'_>,
    sender: &Sender<WatchEvent>,
    on_error: Option<&WatchErrorHandler>,
    folder: &Path,
) {
    // The mount point can be gone with its disk.
    if !is_a_folder(folder) {
        return;
    }
    let watched = watch_tree(
        &mut watcher.lock().expect("watcher mutex poisoned"),
        folder,
        added,
    );
    if let (Err(error), Some(handler)) = (watched, on_error) {
        handler(&error.to_string());
    }
    report_a_folder(sender, folder);
}

/// Reports `folder` as one that appeared: the engine looks at what is in
/// it.
fn report_a_folder(sender: &Sender<WatchEvent>, folder: &Path) {
    let _ = sender.send(WatchEvent {
        path: folder.to_path_buf(),
        kind: WatchEventKind::Created,
        observed_at: SystemTime::now(),
    });
}

/// The report that something under `root` changed, and nobody knows what: the
/// engine answers it with a scan of everything.
fn something_changed_in(root: &Path) -> WatchEvent {
    WatchEvent {
        path: root.to_path_buf(),
        kind: WatchEventKind::Other,
        observed_at: SystemTime::now(),
    }
}

impl FsWatcher for NativeFsWatcher {
    fn watch_root(&self) -> &Path {
        &self.watch_root
    }
}

fn canonical_watch_root(watch_root: PathBuf) -> Result<PathBuf, FsWatcherError> {
    if watch_root.as_os_str().is_empty() {
        return Err(FsWatcherError::InvalidWatchRoot {
            path: watch_root,
            reason: "empty watch root".to_string(),
        });
    }

    if !watch_root.exists() {
        return Err(FsWatcherError::InvalidWatchRoot {
            path: watch_root.clone(),
            reason: "does not exist".to_string(),
        });
    }

    if !watch_root.is_dir() {
        return Err(FsWatcherError::InvalidWatchRoot {
            path: watch_root.clone(),
            reason: "not a directory".to_string(),
        });
    }

    vapor_shared::paths::canonicalize(&watch_root).map_err(|error| {
        FsWatcherError::InvalidWatchRoot {
            path: watch_root,
            reason: format!("canonicalize failed: {error}"),
        }
    })
}

/// A failed `watch` call, with the one Linux-specific cause spelled
/// out: inotify refuses new watches with `ENOSPC` once the user's
/// `fs.inotify.max_user_watches` budget is spent, and nothing about
/// disk space is wrong.
fn watch_failure(error: notify::Error, watch_root: &Path) -> FsWatcherError {
    let out_of_watches = matches!(
        &error.kind,
        notify::ErrorKind::Io(io) if io.raw_os_error() == Some(libc::ENOSPC)
    ) || matches!(&error.kind, notify::ErrorKind::MaxFilesWatch);
    if out_of_watches {
        return FsWatcherError::InvalidWatchRoot {
            path: watch_root.to_path_buf(),
            reason: "the host is out of inotify watches for this user; raise \
                     fs.inotify.max_user_watches (for example \
                     `sudo sysctl fs.inotify.max_user_watches=524288`) and restart"
                .to_string(),
        };
    }
    FsWatcherError::Backend(Box::new(error))
}

fn forward_event(
    sender: &Sender<WatchEvent>,
    watch_root: &Path,
    on_error: Option<&WatchErrorHandler>,
    result: Result<Event, notify::Error>,
) {
    let event = match result {
        Ok(event) => event,
        Err(error) => {
            if let Some(handler) = on_error {
                handler(&error.to_string());
            }
            return;
        }
    };
    if event.need_rescan() || (event.paths.is_empty() && matches!(event.kind, EventKind::Other)) {
        // The backend dropped events (a full kernel queue): the only
        // honest report is "something under the root changed".
        let _ = sender.send(something_changed_in(watch_root));
        return;
    }

    // Opens and closes change nothing. inotify reports them for every
    // directory the reconcile walk reads, root included; forwarding
    // them as "something happened on the root" would make each walk
    // schedule the next one.
    if matches!(event.kind, EventKind::Access(_)) {
        return;
    }

    // A paired rename carries `[from, to]` paths; splitting it into a
    // Removed(from) + Created(to) pair keeps both sides independently
    // actionable: a bare "Renamed" for a path that no longer exists
    // cannot be acted on.
    let is_paired_rename = matches!(
        event.kind,
        EventKind::Modify(ModifyKind::Name(RenameMode::Both))
    ) && event.paths.len() == 2;
    let uniform_kind = map_event_kind(&event.kind);
    let observed_at = SystemTime::now();
    for (index, path) in event.paths.into_iter().enumerate() {
        let mut kind = if is_paired_rename {
            if index == 0 {
                WatchEventKind::Removed
            } else {
                WatchEventKind::Created
            }
        } else {
            uniform_kind
        };
        // The root itself being removed, renamed, or (re)mounted is
        // never a file operation to mirror (FSEvents reports a root
        // change as a rename-away, a mount as a create); it is a
        // reason to look at the whole scope again, and the root
        // identity check decides what became of the root.
        if path == watch_root
            && matches!(
                kind,
                WatchEventKind::Removed | WatchEventKind::Renamed | WatchEventKind::Created
            )
        {
            kind = WatchEventKind::Other;
        }
        let _ = sender.send(WatchEvent {
            path,
            kind,
            observed_at,
        });
    }
}

fn map_event_kind(kind: &EventKind) -> WatchEventKind {
    match kind {
        EventKind::Create(CreateKind::Any)
        | EventKind::Create(CreateKind::File)
        | EventKind::Create(CreateKind::Folder)
        | EventKind::Create(CreateKind::Other) => WatchEventKind::Created,
        // Unpaired rename halves are directional and map to the
        // actionable kind directly. The paired `Both` case is split in
        // `forward_event`; `Any`/`Other` keep the ambiguous `Renamed`
        // kind (the source vs destination side is unknown).
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => WatchEventKind::Removed,
        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => WatchEventKind::Created,
        EventKind::Modify(ModifyKind::Name(_)) => WatchEventKind::Renamed,
        EventKind::Modify(ModifyKind::Metadata(_)) => WatchEventKind::Attributes,
        EventKind::Modify(_) => WatchEventKind::Modified,
        EventKind::Remove(_) => WatchEventKind::Removed,
        _ => WatchEventKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::mpsc;
    use tempfile::TempDir;

    #[test]
    fn native_watcher_canonicalizes_existing_directory_at_start() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        let (tx, _rx) = mpsc::channel();
        let watcher = NativeFsWatcher::start(watch_root.clone(), tx).expect("start watcher");
        assert_eq!(
            watcher.watch_root(),
            vapor_shared::paths::canonicalize(&watch_root)
                .expect("canonical")
                .as_path()
        );
    }

    /// inotify has one watch for each folder, so a link to a large
    /// folder would use up the watches of the user for files that never
    /// sync. A root that is a link is watched where it leads.
    #[cfg(target_os = "linux")]
    #[test]
    fn no_folder_behind_a_link_is_watched() {
        use std::os::unix::fs::symlink;
        let temp_dir = TempDir::new().expect("temp dir");
        let base = vapor_shared::paths::canonicalize(temp_dir.path()).expect("canonical");
        let (root, outside) = (base.join("root"), base.join("outside"));
        for folder in [&root, &outside.join("sub")] {
            std::fs::create_dir_all(folder).expect("folder");
        }
        let link = root.join("link");
        symlink(&outside, &link).expect("a link in the root");
        symlink(&root, base.join("alias")).expect("a link to the root");

        let (tx, rx) = mpsc::channel();
        let watcher = NativeFsWatcher::start(base.join("alias"), tx).expect("start watcher");
        let by_hand = Mutex::default();
        watch_tree(
            &mut watcher
                .watcher
                .as_ref()
                .expect("it runs")
                .lock()
                .expect("watcher"),
            &link,
            &mut Adding::new(&by_hand, Vec::new()),
        )
        .expect("a link in the place of a folder that was left out");
        std::fs::write(outside.join("a.txt"), b"x").expect("a file outside");
        std::fs::write(outside.join("sub/b.txt"), b"x").expect("a file outside");
        let last = root.join("last.txt");
        std::fs::write(&last, b"x").expect("a file in the root");

        // One queue holds the events of every watch, in their order.
        let event = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("an event");
        assert_eq!(event.path, last);
    }

    /// The folder `a/disk` stands in for a disk. Its folders get no
    /// watch, and the folders on the way to it, which `notify` does not
    /// watch with what is below them, still report a folder that is made
    /// in them and what happens in that folder.
    #[cfg(target_os = "linux")]
    #[test]
    fn no_folder_of_a_disk_is_watched_and_the_folders_next_to_it_are() {
        use std::time::{Duration, Instant};
        let temp_dir = TempDir::new().expect("temp dir");
        let root = vapor_shared::paths::canonicalize(temp_dir.path()).expect("canonical");
        let disk = root.join("a/disk");
        for folder in [disk.join("deep"), root.join("a/next"), root.join("b/deep")] {
            std::fs::create_dir_all(folder).expect("folder");
        }
        let (tx, rx) = mpsc::channel();
        let _watcher = NativeFsWatcher::start_beside(
            root.clone(),
            tx,
            None,
            |root| vec![root.join("a/disk")],
            Watcher::watch,
        )
        .expect("start watcher");

        std::fs::write(disk.join("x.txt"), b"x").expect("a file of the disk");
        std::fs::write(disk.join("deep/y.txt"), b"x").expect("a file of the disk");
        // One queue holds the events of every watch, in their order.
        for file in ["a/z.txt", "a/next/z.txt", "b/deep/z.txt"] {
            let file = root.join(file);
            std::fs::write(&file, b"x").expect("a file next to the disk");
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let event = rx.recv_timeout(left).expect("an event of the file");
                assert!(!event.path.starts_with(&disk), "{:?}", event.path);
                if event.path == file {
                    break;
                }
            }
        }

        a_new_folder_gets_its_watch(&root.join("a/made"), &rx);
    }

    /// Makes `folder` with one in it, and waits until a file in the inner
    /// one is reported. The watch of a new folder comes from a thread, so
    /// a file that is made before it is not reported here. A later one is.
    #[cfg(target_os = "linux")]
    fn a_new_folder_gets_its_watch(folder: &Path, events: &mpsc::Receiver<WatchEvent>) {
        use std::time::{Duration, Instant};
        let inner = folder.join("deep");
        std::fs::create_dir_all(&inner).expect("a new folder");
        let deadline = Instant::now() + Duration::from_secs(10);
        for number in 0.. {
            assert!(Instant::now() < deadline, "the new folder has no watch");
            std::fs::write(inner.join(format!("{number}.txt")), b"x").expect("a file");
            let next = events.recv_timeout(Duration::from_millis(100));
            if next.is_ok_and(|event| event.path.parent() == Some(inner.as_path())) {
                break;
            }
        }
    }

    /// The watcher starts with no disk. Later one is at `a/disk`, one over
    /// `a` hides it, and the upper one leaves: `a` is above a disk now, so
    /// `notify` watches no folder that is made in it any more.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_that_comes_above_a_disk_later_still_reports_a_new_folder() {
        let temp_dir = TempDir::new().expect("temp dir");
        let base = vapor_shared::paths::canonicalize(temp_dir.path()).expect("canonical");
        let root = base.join("root");
        std::fs::create_dir_all(root.join("a/disk")).expect("folder");
        let (tx, rx) = mpsc::channel();
        let disks = |root: &Path| {
            let mounted = root.with_file_name("mounted").exists();
            mounted.then(|| root.join("a/disk")).into_iter().collect()
        };
        let watcher =
            NativeFsWatcher::start_beside(root.clone(), tx.clone(), None, disks, Watcher::watch)
                .expect("start watcher");

        std::fs::write(base.join("mounted"), b"").expect("the disk comes");
        take_back_a_folder(
            watcher.watcher.as_ref().expect("it runs"),
            &mut Adding::new(&watcher.by_hand, vec![root.join("a/disk")]),
            &tx,
            None,
            &root.join("a"),
        );
        a_new_folder_gets_its_watch(&root.join("a/made"), &rx);
    }

    /// Another program removes folders while the watcher starts. `notify` stops in each
    /// folder that holds a `busy` one, with the watch of that folder only, and names no
    /// folder. Each other folder still has to report its changes, and the root is
    /// reported, so that a scan follows.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_that_goes_while_the_watcher_starts_costs_no_other_folder_its_watch() {
        use std::time::{Duration, Instant};
        fn stops_where_folders_go(
            watcher: &mut RecommendedWatcher,
            folder: &Path,
            mode: RecursiveMode,
        ) -> notify::Result<()> {
            if !folder.join("busy").is_dir() {
                return watcher.watch(folder, mode);
            }
            watcher.watch(folder, RecursiveMode::NonRecursive)?;
            Err(notify::Error::io(std::io::ErrorKind::NotFound.into()))
        }
        let temp_dir = TempDir::new().expect("temp dir");
        let root = vapor_shared::paths::canonicalize(temp_dir.path()).expect("canonical");
        for folder in ["busy", "a/busy", "a/next/deep", "b/deep"] {
            std::fs::create_dir_all(root.join(folder)).expect("folder");
        }
        let (tx, rx) = mpsc::channel();
        let _watcher = NativeFsWatcher::start_beside(
            root.clone(),
            tx,
            None,
            |_| Vec::new(),
            stops_where_folders_go,
        )
        .expect("the watcher starts");
        let first = rx.recv_timeout(Duration::from_secs(10)).expect("a report");
        assert_eq!(
            (first.path, first.kind),
            (root.clone(), WatchEventKind::Other)
        );

        for file in ["z.txt", "a/z.txt", "a/next/deep/z.txt", "b/deep/z.txt"] {
            let file = root.join(file);
            std::fs::write(&file, b"x").expect("a file");
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let event = rx.recv_timeout(left).expect("an event of the file");
                if event.path == file {
                    break;
                }
            }
        }
    }

    #[test]
    fn a_stop_of_the_walk_is_of_the_folder_or_of_one_below() {
        use std::io::ErrorKind::{NotADirectory, NotFound, Other, PermissionDenied};
        let folder = Path::new("/w/a");
        let below = Path::new("/w/a/b");
        let io = |kind: std::io::ErrorKind| notify::Error::io(kind.into());
        let named = |error: notify::Error, path: &Path| error.add_path(path.to_path_buf());
        for (error, stopped) in [
            (notify::Error::path_not_found(), "gone"),
            (named(notify::Error::path_not_found(), folder), "gone"),
            (named(notify::Error::path_not_found(), below), "below: gone"),
            // The one that names no folder can be of each folder of the tree.
            (io(NotFound), "below: gone"),
            (io(NotADirectory), "below: gone"),
            (named(io(NotADirectory), below), "below: gone"),
            (named(io(PermissionDenied), folder), "refused"),
            (named(io(PermissionDenied), below), "below: refused"),
            (io(PermissionDenied), "below: refused"),
            (io(Other), "another reason"),
            (
                notify::Error::new(notify::ErrorKind::MaxFilesWatch),
                "another reason",
            ),
        ] {
            let found = match what_stopped(&error, folder) {
                Some(Stopped::Gone) => "gone",
                Some(Stopped::Refused) => "refused",
                Some(Stopped::Below { gone: true }) => "below: gone",
                Some(Stopped::Below { gone: false }) => "below: refused",
                None => "another reason",
            };
            assert_eq!(found, stopped, "{error:?}");
        }
    }

    #[test]
    fn native_watcher_rejects_missing_root() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("missing");
        let (tx, _rx) = mpsc::channel();
        let error = NativeFsWatcher::start(watch_root, tx).expect_err("missing root");
        assert!(matches!(
            error,
            FsWatcherError::InvalidWatchRoot { reason, .. } if reason.contains("does not exist")
        ));
    }

    #[test]
    fn event_mapping_splits_paired_renames_and_maps_directional_halves() {
        let (tx, rx) = mpsc::channel();
        forward_event(
            &tx,
            Path::new("/w"),
            None,
            Ok(Event {
                kind: EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
                paths: vec![PathBuf::from("/w/old.txt"), PathBuf::from("/w/new.txt")],
                attrs: Default::default(),
            }),
        );
        let first = rx.try_recv().expect("from half");
        let second = rx.try_recv().expect("to half");
        assert_eq!(
            (first.path.as_path(), first.kind),
            (Path::new("/w/old.txt"), WatchEventKind::Removed)
        );
        assert_eq!(
            (second.path.as_path(), second.kind),
            (Path::new("/w/new.txt"), WatchEventKind::Created)
        );

        assert_eq!(
            map_event_kind(&EventKind::Modify(ModifyKind::Name(RenameMode::From))),
            WatchEventKind::Removed
        );
        assert_eq!(
            map_event_kind(&EventKind::Modify(ModifyKind::Name(RenameMode::To))),
            WatchEventKind::Created
        );
        assert_eq!(
            map_event_kind(&EventKind::Modify(ModifyKind::Name(RenameMode::Any))),
            WatchEventKind::Renamed
        );
    }

    #[test]
    fn a_queue_overflow_becomes_an_other_event_on_the_watch_root() {
        let (tx, rx) = mpsc::channel();
        forward_event(
            &tx,
            Path::new("/w"),
            None,
            Ok(Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan)),
        );
        let event = rx.try_recv().expect("an event for the root");
        assert_eq!(event.path, Path::new("/w"));
        assert_eq!(event.kind, WatchEventKind::Other);
    }

    #[test]
    fn a_removal_or_rename_of_the_root_itself_is_a_rescan_not_a_delete() {
        let (tx, rx) = mpsc::channel();
        for kind in [
            EventKind::Modify(ModifyKind::Name(RenameMode::From)),
            EventKind::Remove(notify::event::RemoveKind::Other),
            EventKind::Create(CreateKind::Other),
        ] {
            forward_event(
                &tx,
                Path::new("/w"),
                None,
                Ok(Event {
                    kind,
                    paths: vec![PathBuf::from("/w")],
                    attrs: Default::default(),
                }),
            );
            let event = rx.try_recv().expect("an event for the root");
            assert_eq!(event.path, Path::new("/w"));
            assert_eq!(event.kind, WatchEventKind::Other);
        }
    }

    #[test]
    fn opens_and_closes_are_not_forwarded() {
        use notify::event::AccessKind;
        let (tx, rx) = mpsc::channel();
        for kind in [
            EventKind::Access(AccessKind::Open(notify::event::AccessMode::Any)),
            EventKind::Access(AccessKind::Close(notify::event::AccessMode::Write)),
            EventKind::Access(AccessKind::Any),
        ] {
            forward_event(
                &tx,
                Path::new("/w"),
                None,
                Ok(Event {
                    kind,
                    paths: vec![PathBuf::from("/w")],
                    attrs: Default::default(),
                }),
            );
        }
        assert!(
            rx.try_recv().is_err(),
            "an open or close on the root is not a dropped-events signal"
        );
    }

    #[test]
    fn backend_errors_reach_the_error_handler() {
        use std::sync::Mutex;
        let (tx, _rx) = mpsc::channel();
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let handler: WatchErrorHandler = Arc::new(move |description: &str| {
            sink.lock().expect("sink").push(description.to_string());
        });
        forward_event(
            &tx,
            Path::new("/w"),
            Some(&handler),
            Err(notify::Error::generic("backend exploded")),
        );
        assert_eq!(seen.lock().expect("seen").len(), 1);
    }

    #[test]
    fn native_watcher_rejects_file_path() {
        let temp_dir = TempDir::new().expect("temp dir");
        let file_path = temp_dir.path().join("file.txt");
        std::fs::write(&file_path, b"x").expect("write file");
        let (tx, _rx) = mpsc::channel();
        let error = NativeFsWatcher::start(file_path, tx).expect_err("file path");
        assert!(matches!(
            error,
            FsWatcherError::InvalidWatchRoot { reason, .. } if reason.contains("not a directory")
        ));
    }
}
