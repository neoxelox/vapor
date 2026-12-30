//! Filesystem reference provider.
//!
//! A full [`Provider`] implementation backed by a local directory that
//! plays the role of the cloud side. When `provider = "filesystem"`,
//! `cloudRoot` is reinterpreted as an absolute local path.
//! The provider is the reference implementation the engine's
//! bidirectional pipeline is validated against before any real cloud
//! backend (Google Drive) goes live, and the backend the
//! provider contract suite runs on.
//!
//! Safety properties:
//! - **Atomic writes**: uploads land in a hidden temp file in the target
//!   directory and are committed after the payload and the op-id tag are
//!   complete: renamed into place for the overwrite modes, or
//!   hard-linked (atomic no-clobber) for an `Absent` guard so a
//!   concurrent writer cannot be silently overwritten. A `HashEquals`
//!   guard re-checks the target's `(size, mtime)` just before the commit
//!   (a residual sub-stat TOCTOU on a shared network mount is a
//!   documented limitation of this reference provider).
//! - **Strict scope enforcement**: every operation resolves its
//!   [`RemotePath`] under the canonical root and refuses symlink
//!   escapes, traversal, and device crossings.
//! - **One volume**: a disk that is mounted at a folder inside the
//!   root is not part of the cloud folder. The folder is left out of
//!   listings and of the feed, named as left out, and never reported
//!   as gone; a call for a path on it fails as transient.
//! - **One root**: what the folder at the path of the root says counts
//!   only while it is the folder that the engine took. A read is
//!   followed by a look at the root marker, or goes through the open
//!   root. A step that takes an object of the user away from its name, or
//!   makes a folder for it, works through the open root, and the removal
//!   of what is in Vapor's own trash follows a look. A restore from that
//!   trash goes by the path. In another folder a call fails with
//!   `CloudRootUnavailable`.
//! - **Op-id tagging**: xattr-primary with side-file fallback via
//!   [`OpIdTagStore`]; side-files and temp files are hidden from
//!   enumeration and the changes feed.

mod claim;
mod cloud_trash;
mod comparing;
mod deletions;
mod feed;
mod folder_ids;
mod looks;
mod new_names;
mod taken_root;
mod trash_room;

#[cfg(test)]
pub(crate) use deletions::records_of_each_kind as follow_up_records_of_each_kind;

pub use cloud_trash::{CloudTrashEntry, ListedCloudTrash, UnreadCloudTrash, purge_trash_of_stored};
pub use deletions::LeftFolder;
pub use feed::ManualFeedHandle;

use std::cell::RefCell;
use std::fs;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest, Sha256};
use vapor_platform::fs_caps::{
    CaseSensitivity, FilesystemCapabilities, NativeFilesystemCapabilities,
};
use vapor_platform::fs_ops::{self, VolumeId};
use vapor_platform::mounts::{self, MountTable, NameRule, NativeMountTable};
use vapor_platform::{NativeVolumeSpace, VolumeSpace};
use vapor_shared::constants;

use crate::root_marker::DiskNames;
use crate::tags::OpIdTagStore;
use folder_ids::FolderIds;
use taken_root::{OpenRoot, TakenRoot};

use crate::{
    ChangesPoll, DeleteOutcome, DownloadRequest, FollowUpChange, HashAlgorithm, LeftOut,
    LeftOutUnder, Provider, ProviderCapabilities, ProviderError, RemoteEntry, RemoteEntryKind,
    RemotePath, RemotePrecondition, TakenName, TransferOutcome, TransferSession, TransferStep,
    TrashGift, UploadRequest,
};

/// Whether what is at `path` is no object of the cloud folder: an entry
/// that the folder stores under another spelling, a link, a pipe, a
/// socket, or a device. No call opens such an entry: a link can lead
/// out of the cloud folder, and the open of a pipe waits for a writer.
fn holds_no_object(path: &Path) -> bool {
    stored_under_another_spelling(path).is_some()
        || fs::symlink_metadata(path)
            .is_ok_and(|metadata| !metadata.is_file() && !metadata.is_dir())
}

/// Whether `error` says that nothing is at the path. `NotADirectory`: a
/// folder on the way to the path is a file now, so the object is gone
/// as surely as with `NotFound`.
fn nothing_is_there(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Hex-encoded SHA-256 of a byte slice. Shared by the provider, the
/// engine's hash stage tests, and the stub provider.
pub fn hash_hex_of_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

/// The hash of a byte slice in the given algorithm, as [`hash_hex_of_file_with`]
/// gives it for a file with these bytes.
pub fn hash_hex_of_bytes_with(bytes: &[u8], algorithm: HashAlgorithm) -> String {
    match algorithm {
        HashAlgorithm::Sha256 => hash_hex_of_bytes(bytes),
        HashAlgorithm::Md5 => hex_encode(&md5::Md5::digest(bytes)),
    }
}

/// Streaming SHA-256 of a file's current content.
pub fn hash_hex_of_file(path: &Path) -> io::Result<String> {
    hash_hex_of_file_with(path, HashAlgorithm::Sha256)
}

/// Streaming hash of a file's current content in the given algorithm.
/// The single algorithm-aware file hasher: any local hash compared
/// against a provider-produced hash (sync index, transfer outcome, echo
/// record) must go through here so SHA-256 and MD5 providers compare
/// like against like.
pub fn hash_hex_of_file_with(path: &Path, algorithm: HashAlgorithm) -> io::Result<String> {
    hash_hex_of_open_file(fs::File::open(path)?, algorithm)
}

fn hash_hex_of_open_file(mut file: fs::File, algorithm: HashAlgorithm) -> io::Result<String> {
    let mut buffer = vec![0_u8; 64 * 1024];
    match algorithm {
        HashAlgorithm::Sha256 => {
            let mut hasher = Sha256::new();
            loop {
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
            Ok(hex_encode(&hasher.finalize()))
        }
        HashAlgorithm::Md5 => {
            let mut hasher = md5::Md5::new();
            loop {
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
            Ok(hex_encode(&hasher.finalize()))
        }
    }
}

fn hex_encode(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Whether `name` is one of Vapor's hidden internal names: op-id
/// side-files, in-flight temp files, the root marker, and the `.vapor`
/// runtime directory.
pub fn is_internal_file_name(name: &str) -> bool {
    constants::filtering::INTERNAL_IGNORE_FILE_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || name.ends_with(constants::provider::OP_ID_SIDE_FILE_SUFFIX)
        || name == constants::provider::ROOT_MARKER_FILE_NAME
        || constants::filtering::INTERNAL_IGNORE_DIRECTORY_NAMES.contains(&name)
}

/// Whether any segment of `remote` is an internal name: a path under
/// a `.vapor` directory is Vapor's own state, never an object to sync.
pub fn has_internal_segment(remote: &RemotePath) -> bool {
    remote.as_str().split('/').any(is_internal_file_name)
}

/// Best-effort reap of an orphaned staging temp file. A `TEMP_FILE_PREFIX`
/// file older than the stale-age threshold is crash residue (an
/// interrupted upload/download stage): hidden from sync but never
/// otherwise removed, so it would accumulate across unclean shutdowns.
/// A young temp file (an in-flight, possibly throttle-paused transfer)
/// is left alone. Errors are ignored: this is cleanup, never
/// load-bearing.
///
/// A stale folder of that name is a restore from a trash on another
/// volume that stopped part way: it holds a copy, and the item is still
/// in the trash. Its removal walks the folder, so this leaves it and
/// answers `true`, and the caller removes it on a worker with
/// [`remove_stale_temp_folder`].
#[must_use]
pub fn reap_if_stale_temp_file(path: &Path, name: &str, now: SystemTime) -> bool {
    if !is_stale_temp_entry(path, name, now) {
        return false;
    }
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        return true;
    }
    let _ = fs::remove_file(path);
    false
}

fn is_stale_temp_entry(path: &Path, name: &str, now: SystemTime) -> bool {
    // Not what macOS wrote next to such a file. A file of the user has a name of
    // this kind while another version takes its place, and its Finder tags are
    // in the file next to it, which can be old.
    name.starts_with(constants::provider::TEMP_FILE_PREFIX)
        && fs::symlink_metadata(path).is_ok_and(|metadata| is_stale_temp(&metadata, now))
}

/// Removes a staging folder that [`reap_if_stale_temp_file`] found
/// stale. A walk of the folder: run it on a worker. A restore of the
/// same entry removes such a folder and stages again under its name,
/// at any moment, so the folder first moves to a name of its own, and
/// goes only when the folder that moved is still stale. A young one
/// moves back. A restore that copies into the folder while it is away
/// fails and keeps its item in the trash: the copy makes each folder
/// only in a folder that is there (`copy_on_volume`), so it never makes
/// the staging folder again and never ends with a part of the item.
/// Errors are ignored: this is cleanup.
pub fn remove_stale_temp_folder(path: &Path, now: SystemTime) {
    let Some(name) = path.file_name() else {
        return;
    };
    let mut aside = name.to_os_string();
    aside.push(".reap");
    let aside = path.with_file_name(aside);
    if fs_ops::atomic_noclobber_rename(path, &aside).is_err() {
        return;
    }
    let stale = fs::symlink_metadata(&aside)
        .is_ok_and(|metadata| metadata.is_dir() && is_stale_temp(&metadata, now));
    let _ = if stale {
        fs_ops::remove_on_one_volume(&aside)
    } else {
        fs_ops::atomic_noclobber_rename(&aside, path)
    };
}

fn is_stale_temp(metadata: &fs::Metadata, now: SystemTime) -> bool {
    metadata
        .modified()
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| {
            age.as_millis() as u64 >= constants::provider::STALE_TEMP_FILE_MAX_AGE_MILLIS
        })
}

#[cfg(test)]
thread_local! {
    /// Runs once in a call that writes (an upload, a move, a deletion),
    /// right after it resolved its path under the root: another call
    /// that holds another root at that moment.
    static AFTER_THE_ROOT_IS_READ: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs once in an upload or a move, after its looks at the target
    /// and before it makes the folders on the way: the cloud changes in
    /// between.
    static BEFORE_THE_FOLDERS_ARE_MADE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// The volume has no room at the last step of an upload: for the folder with this name,
    /// for `the tag`, or for `the name`.
    static NO_ROOM_FOR: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
    /// Runs once in a move, after the last look at the source and before the
    /// rename.
    static BEFORE_THE_RENAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs once in a move that took another object than the one it was asked
    /// for, before that object goes back.
    static BEFORE_THE_WAY_BACK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs once in an upload over a file on a volume with no exchange of
    /// two files, right before the last look at the file.
    static BEFORE_THE_LAST_LOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs once when a file was opened to read its content, before the
    /// look that says which file has the name.
    static AFTER_THE_FILE_IS_OPEN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FeedMode {
    Native,
    Manual,
}

/// The identity in the marker of the root that the provider holds.
#[derive(Clone, Debug, Default)]
struct HeldIdentity {
    found: Option<String>,
    /// The engine took the root with this identity
    /// ([`Provider::take_cloud_root`]). A root that was only ensured, or
    /// taken with no identity, holds whatever marker the folder at its
    /// path has, which can be the marker of another profile or device.
    given: bool,
    /// What a look at the marker file found when it was read last.
    marker: taken_root::MarkerState,
    /// How the disk of the root took names when the engine took it.
    names: DiskNames,
}

pub struct FilesystemProvider {
    caps: Arc<dyn FilesystemCapabilities>,
    tags: OpIdTagStore,
    root: Mutex<Option<PathBuf>>,
    feed: Arc<feed::ChangesFeed>,
    feed_mode: FeedMode,
    /// Entries of the cloud folder whose name cannot be a sync path and
    /// that this provider has said so about, so each is reported one
    /// time and not at every listing.
    reported_names: Mutex<std::collections::BTreeSet<PathBuf>>,
    /// How long a deleted file stays in the trash of the cloud root;
    /// `None` removes it for good. Off until the engine says how long.
    deleted_retention: Mutex<Option<std::time::Duration>>,
    /// The room of the volume of the cloud root, read before an upload.
    space: Arc<dyn VolumeSpace>,
    /// The room that the trash of the cloud root gives to uploads.
    trash_room: trash_room::TrashRoom,
    /// The mounts of the host: where a disk is mounted inside the
    /// cloud folder, with no folder read.
    mounts: Arc<dyn MountTable>,
    /// For how long one reading of the mounts says that a path is on
    /// no disk mounted inside the cloud folder. The engine asks for
    /// each intent ([`Provider::leaves_out`]).
    mounts_max_age: Duration,
    /// The last reading of the mounts.
    mounts_seen: Mutex<Option<MountsSeen>>,
    /// How the volume of the cloud root compares two spellings of a
    /// name. Read when the root is ensured, on a worker: the question
    /// goes to the volume, and the tick thread asks no volume.
    root_names: Mutex<NameRule>,
    /// The identity in the marker of the cloud root, as the provider
    /// found it when it took the root. A new spelling of the root is
    /// followed only to a folder with that identity.
    held_identity: Mutex<HeldIdentity>,
    /// The compared deletions whose comparison has not ended
    /// ([`deletions`]). A deletion adds to it, and the changes poll
    /// works it off.
    deletions: crate::deletion_checks::SharedChecks<deletions::DiskDeletion>,
    /// Where a compared deletion keeps its object until the comparison
    /// ends ([`comparing`]).
    comparing: comparing::ComparingArea,
    /// What the engine was told of a cloud folder on a network share, to
    /// find what other devices change there.
    looks: Arc<looks::Looks>,
}

/// The mount points inside the cloud root, as one reading of the
/// mounts of the host gave them.
#[derive(Clone)]
struct MountsSeen {
    read_at: Instant,
    root: PathBuf,
    /// How the volume of the root compares two spellings of a name.
    names: NameRule,
    inside: Arc<[PathBuf]>,
    /// The list of the mounts was read. A list that cannot be read
    /// names no mount, which says nothing about a disk that left.
    read: bool,
}

/// One look at where the volume of the cloud root ends: the device of
/// the root, and the mount points inside it. An entry beyond that edge
/// (a disk mounted at a folder of the cloud folder) does not sync.
pub(crate) struct VolumeEdge {
    root: PathBuf,
    /// `None` when the root cannot be read; then only the mounts say
    /// where the volume ends.
    root_volume: Option<VolumeId>,
    mounts: MountsSeen,
    /// Where the mounts come from, for a question that must not be
    /// answered from the reading above.
    table: Arc<dyn MountTable>,
}

impl VolumeEdge {
    /// The edge of a root with no disk mounted inside it, by the
    /// device of each path alone.
    #[cfg(test)]
    pub(crate) fn with_no_mount(root: &Path) -> Self {
        Self::with_mounts_at(root, &[])
    }

    /// The edge of a root that has a mount at each of `inside`.
    #[cfg(test)]
    pub(crate) fn with_mounts_at(root: &Path, inside: &[PathBuf]) -> Self {
        Self::with_a_reading(root, inside, inside)
    }

    /// The edge of a root whose reading of the mounts holds `seen`,
    /// while the host holds `now`: a disk came or left in between.
    #[cfg(test)]
    pub(crate) fn with_a_reading(root: &Path, seen: &[PathBuf], now: &[PathBuf]) -> Self {
        Self {
            root: root.to_path_buf(),
            root_volume: fs::metadata(root)
                .ok()
                .and_then(|metadata| fs_ops::volume_of_metadata(&metadata)),
            mounts: MountsSeen {
                read_at: Instant::now(),
                root: root.to_path_buf(),
                names: NameRule::Exact,
                inside: seen.to_vec().into(),
                read: true,
            },
            table: Arc::new(vapor_platform::InMemoryMountTable::new(now.to_vec())),
        }
    }

    /// The edge of a root whose list of the mounts could not be read.
    #[cfg(test)]
    pub(crate) fn with_mounts_unread(root: &Path) -> Self {
        let mut edge = Self::with_no_mount(root);
        edge.mounts.read = false;
        edge
    }

    /// The edge of a root with no disk mounted inside it, whose mounts
    /// come from `table`.
    #[cfg(test)]
    pub(crate) fn with_table(root: &Path, table: Arc<dyn MountTable>) -> Self {
        Self {
            table,
            ..Self::with_no_mount(root)
        }
    }

    /// The same edge, on a volume that takes two spellings of a name
    /// for one name.
    #[cfg(test)]
    pub(crate) fn folding_names(mut self) -> Self {
        self.mounts.names = NameRule::Folded;
        self
    }

    /// Whether the entry at `path`, whose metadata is in hand, is on
    /// another volume than the cloud root.
    pub(crate) fn entry_is_beyond(&self, path: &Path, metadata: &fs::Metadata) -> bool {
        let another_device = match (&self.root_volume, fs_ops::volume_of_metadata(metadata)) {
            (Some(root), Some(entry)) => *root != entry,
            _ => false,
        };
        another_device || self.mount_at_or_above(path).is_some()
    }

    /// Whether a disk is mounted at a folder inside `folder`, at any
    /// depth, by the reading of this edge. `None` when the list of the
    /// mounts could not be read.
    pub(crate) fn mount_under(&self, folder: &Path) -> Option<bool> {
        self.mounts
            .read
            .then(|| mounts::holds_a_mount(&self.mounts.inside, folder, self.mounts.names))
    }

    /// Whether `path` is on another volume than the cloud root. A path
    /// that does not exist is judged by its nearest folder that is
    /// left, which is where an object at that path would be.
    pub(crate) fn path_is_beyond(&self, path: &Path) -> bool {
        self.mount_at_or_above(path).is_some() || self.device_is_beyond(path)
    }

    /// The same question with the mounts of this moment, for a path
    /// that was just found gone. A disk that was mounted over the path
    /// since the reading makes the object under it look gone.
    pub(crate) fn path_is_beyond_now(&self, path: &Path) -> bool {
        let mounted_now = self.table.mount_points().is_ok_and(|points| {
            let inside = mounts::mounts_inside(&points, &self.root, self.mounts.names);
            mounts::mount_inside(&inside, &self.root, path, self.mounts.names).is_some()
        });
        mounted_now || self.path_is_beyond(path)
    }

    /// Whether the nearest folder that is left on the way to `path` is
    /// on another device than the root.
    fn device_is_beyond(&self, path: &Path) -> bool {
        let Some(root) = &self.root_volume else {
            return false;
        };
        for ancestor in path.ancestors() {
            if ancestor == self.root || !ancestor.starts_with(&self.root) {
                return false;
            }
            if let Ok(metadata) = fs::symlink_metadata(ancestor) {
                return fs_ops::volume_of_metadata(&metadata).is_some_and(|volume| volume != *root);
            }
        }
        false
    }

    /// The mount point inside the cloud root that `path` is at or
    /// under, by the reading of the mounts. No file is touched.
    pub(crate) fn mount_at_or_above(&self, path: &Path) -> Option<&Path> {
        mounts::mount_inside(&self.mounts.inside, &self.root, path, self.mounts.names)
    }

    /// The same edge with the mounts of this moment, read one time: for
    /// many paths that were found gone at once. A list that cannot be
    /// read keeps the reading before.
    pub(crate) fn read_again(&self) -> VolumeEdge {
        let (inside, read) = match self.table.mount_points() {
            Ok(points) => (
                mounts::mounts_inside(&points, &self.root, self.mounts.names).into(),
                true,
            ),
            Err(_) => (self.mounts.inside.clone(), self.mounts.read),
        };
        VolumeEdge {
            root: self.root.clone(),
            root_volume: self.root_volume.clone(),
            mounts: MountsSeen {
                read_at: Instant::now(),
                root: self.root.clone(),
                names: self.mounts.names,
                inside,
                read,
            },
            table: self.table.clone(),
        }
    }

    /// The mount points inside the cloud root by the reading of this
    /// edge; `None` when the list of the mounts could not be read.
    pub(crate) fn mount_points_read(&self) -> Option<&[PathBuf]> {
        self.mounts.read.then_some(&self.mounts.inside)
    }

    /// The cloud path of `point`, a mount point inside the cloud root.
    /// The list of the mounts can spell the root in another way than
    /// the root is spelled here.
    pub(crate) fn remote_path_of_mount(&self, point: &Path) -> Option<RemotePath> {
        let below = mounts::path_under(point, &self.root, self.mounts.names)?;
        RemotePath::from_local(&self.root, &self.root.join(below))
    }

    /// Whether the volume of the cloud root takes two spellings of a
    /// name for one name.
    pub(crate) fn folds_names(&self) -> bool {
        self.mounts.names == NameRule::Folded
    }
}

/// What the scope check of one remote path found.
enum Scope {
    /// The path is inside the cloud root, on its volume: the path, and
    /// the root that it was found under. A call that works with both
    /// keeps that root, which another call can hold under another
    /// spelling by then.
    Inside { path: PathBuf, root: PathBuf },
    /// The path is inside the cloud root and on another volume: at or
    /// under a folder that a disk is mounted at. It does not sync. The
    /// error is what a call for the path answers.
    LeftOut(ProviderError),
}

impl FilesystemProvider {
    /// A provider that resolves its root when the engine calls
    /// [`Provider::ensure_cloud_root`] and watches it natively
    /// for the changes feed.
    pub fn new() -> Self {
        Self::with_capabilities(Arc::new(NativeFilesystemCapabilities::for_current_host()))
    }

    pub fn with_capabilities(caps: Arc<dyn FilesystemCapabilities>) -> Self {
        Self {
            tags: OpIdTagStore::new(caps.clone()),
            caps,
            root: Mutex::new(None),
            feed: Arc::new(feed::ChangesFeed::new()),
            feed_mode: FeedMode::Native,
            reported_names: Mutex::new(std::collections::BTreeSet::new()),
            deleted_retention: Mutex::new(None),
            space: Arc::new(NativeVolumeSpace),
            trash_room: trash_room::TrashRoom::default(),
            mounts: Arc::new(NativeMountTable::for_current_host()),
            mounts_max_age: Duration::from_millis(constants::provider::MOUNT_TABLE_MAX_AGE_MILLIS),
            mounts_seen: Mutex::new(None),
            root_names: Mutex::new(NameRule::Exact),
            held_identity: Mutex::new(HeldIdentity::default()),
            deletions: Arc::default(),
            comparing: comparing::ComparingArea::of(constants::profile::DEFAULT_PROFILE_ID),
            looks: Arc::default(),
        }
    }

    /// The provider of the profile `profile_id`: a compared deletion
    /// keeps its object in the folder of this install and that profile
    /// until the comparison ends.
    pub fn for_profile(profile_id: &str) -> Self {
        Self {
            comparing: comparing::ComparingArea::of(profile_id),
            ..Self::new()
        }
    }

    /// The provider of the profile `profile_id` of the install whose
    /// device id is `device_id`, as another install on one cloud folder
    /// is. `stored` says whether its `vapor.json` holds the id.
    #[cfg(test)]
    pub(crate) fn of_install(self, device_id: &str, stored: bool, profile_id: &str) -> Self {
        Self {
            comparing: comparing::ComparingArea::of_install(device_id, stored, profile_id),
            ..self
        }
    }

    /// Reads the room of the volume of the cloud root from `space`, not
    /// from the host.
    pub fn with_volume_space(mut self, space: Arc<dyn VolumeSpace>) -> Self {
        self.space = space;
        self
    }

    /// Reads the mounts from `mounts`, not from the host, and lets one
    /// reading say for `max_age` that a path is on no disk. A test
    /// that mounts a disk between two questions passes zero.
    pub fn with_mounts(mut self, mounts: Arc<dyn MountTable>, max_age: Duration) -> Self {
        self.mounts = mounts;
        self.mounts_max_age = max_age;
        self
    }

    /// Test constructor: the changes feed is driven manually through the
    /// returned handle instead of a native watcher, so tests stay
    /// deterministic. The root is ensured immediately.
    pub fn with_manual_feed(
        root: &Path,
        caps: Arc<dyn FilesystemCapabilities>,
    ) -> Result<(Self, ManualFeedHandle), ProviderError> {
        let mut provider = Self::with_capabilities(caps);
        provider.feed_mode = FeedMode::Manual;
        provider.ensure_cloud_root(&root.to_string_lossy())?;
        let handle = provider.feed.manual_handle();
        Ok((provider, handle))
    }

    /// Convenience constructor for tests and the daemon bring-up path:
    /// ensures `root` immediately with native capabilities.
    pub fn with_root(root: &Path) -> Result<Self, ProviderError> {
        let provider = Self::new();
        provider.ensure_cloud_root(&root.to_string_lossy())?;
        Ok(provider)
    }

    /// Moves the object at `source` into the trash of the cloud root,
    /// under the day of `now` and `relative`, the path it had. When that
    /// place cannot take it (the file was deleted, made again, and
    /// deleted again, or a file of the day has the name of one of its
    /// folders), it keeps its path under a folder of its own in the day.
    /// Nothing in the trash is replaced. Returns where the object is
    /// now. The error is `NotFound` only when the object is gone.
    fn move_to_trash(
        &self,
        cloud: &TakenRoot,
        source: &Path,
        relative: &Path,
        now: SystemTime,
    ) -> io::Result<PathBuf> {
        let open = cloud.open()?;
        let day = cloud_trash_root(cloud.path()).join(cloud_trash_day(now));
        // A path whose first name has the form of a folder of its own
        // always gets one, so the trash never reads that name as one.
        let looks_own = relative
            .components()
            .next()
            .and_then(|first| first.as_os_str().to_str())
            .is_some_and(cloud_trash::is_own_folder);
        if !looks_own {
            let place = day.join(relative);
            match place_in_trash(&open, source, &place, OpenRoot::rename_exclusively) {
                // Something has the place. Every other error (no
                // permission, a full volume) would fail in a folder of
                // its own too, and is the answer.
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::AlreadyExists
                            | io::ErrorKind::NotADirectory
                            | io::ErrorKind::IsADirectory
                            | io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                // On a network share another device can take the place at
                // the same moment, and nothing would tell.
                Err(error) if fs_ops::volume_has_no_noclobber_rename(&error) => {
                    remove_empty_trash_folders(cloud.path(), &place);
                }
                placed => return placed.map(|()| place),
            }
        }
        open.make_folders(&day)
            .map_err(|error| no_place_in_trash(&error))?;
        let millis = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|since| since.as_millis())
            .unwrap_or(0);
        // NFS can say that it made a folder that another device made in the
        // same moment, so no two devices draw one name.
        let first: u32 = RandomState::new().build_hasher().finish() as u32;
        for attempt in 0..constants::provider::CLOUD_TRASH_PLACE_ATTEMPTS {
            let own = day.join(format!(
                "~{millis}-{}",
                u64::from(first) + u64::from(attempt)
            ));
            match open.make_folder(&own) {
                Ok(()) => {
                    let place = own.join(relative);
                    return place_in_trash(
                        &open,
                        source,
                        &place,
                        OpenRoot::rename_to_a_name_of_its_own,
                    )
                    .map(|()| place);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(no_place_in_trash(&error)),
            }
        }
        Err(io::Error::other(
            "the trash of the cloud folder has no free place for the file",
        ))
    }

    /// Ends the deletion of the object at `taken` in the comparing area,
    /// which was what the deletion saw: it goes into a day of the trash
    /// under `relative`, the path it had, or with `keep` unset (the
    /// trash is off) it is removed. Then the folders of its entry that
    /// hold nothing go. An object that is gone from the area ended before,
    /// when the folder that says so is the cloud root.
    fn end_as_seen(
        &self,
        cloud: &TakenRoot,
        taken: &Path,
        relative: &Path,
        keep: bool,
    ) -> io::Result<()> {
        let ended = if keep {
            self.move_to_trash(cloud, taken, relative, SystemTime::now())
                .map(|_| ())
        } else {
            // A disk mounted in the object since the look stays, with
            // the folders on the way to it.
            fs_ops::remove_on_one_volume(taken)
        };
        match ended {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            Err(_) => cloud
                .look()
                .map_err(|error| io::Error::other(error.message))?,
            Ok(()) => {}
        }
        self.comparing.remove_empty_folders(cloud.path(), taken);
        Ok(())
    }

    /// Removes the file at `resolved`, and only the file that the
    /// caller saw. The file leaves its name first, by one rename into
    /// an entry of its own in the comparing area of the trash, and what
    /// left is then compared with `seen`: a look at the path before the
    /// rename could be out of date by the time of the rename. A file
    /// that is not what the caller saw goes back to its name. The file
    /// that was seen goes into a day of the trash by a second rename,
    /// or with `keep` unset (the trash is off) it is removed. A compared
    /// deletion leaves a record until its comparison ends, so an end
    /// that fails is made by a later poll. With no `seen` (a mirror),
    /// the file goes into a day of the trash at once.
    fn take_out_file(
        &self,
        cloud: &TakenRoot,
        resolved: &Path,
        path: &RemotePath,
        seen: Option<&RemoteEntry>,
        keep: bool,
    ) -> io::Result<DeleteOutcome> {
        let root = cloud.path();
        let relative = resolved.strip_prefix(root).map_err(io::Error::other)?;
        let Some(seen) = seen else {
            return self
                .move_to_trash(cloud, resolved, relative, SystemTime::now())
                .map(|_| DeleteOutcome::Removed);
        };
        let mut check = self.open_deletion_check(root, path, seen, keep)?;
        let taken = match cloud
            .open()
            .and_then(|open| self.comparing.take_in(&open, resolved, relative))
        {
            Ok(taken) => taken,
            Err(error) => {
                // The rename did not happen: nothing left its name.
                check.done();
                return Err(error);
            }
        };
        Self::note_the_place(&mut check, root, &taken);
        let outcome = if holds_what_was_seen(cloud, &taken, seen) {
            self.end_as_seen(cloud, &taken, relative, keep)?;
            DeleteOutcome::Removed
        } else {
            let outcome = self.put_back(cloud, &taken, resolved, deletions::When::InTheDeletion)?;
            self.comparing.remove_empty_folders(root, &taken);
            outcome
        };
        check.done();
        Ok(outcome)
    }

    /// Where the volume of the trash of `root` ends, by the mounts of
    /// this moment.
    fn trash_edge(&self, root: &Path) -> Option<cloud_trash::TrashEdge> {
        let names = *self
            .root_names
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cloud_trash::TrashEdge::read(root, self.mounts.as_ref(), names)
    }

    fn canonical_root(&self) -> Result<PathBuf, ProviderError> {
        self.root
            .lock()
            .expect("filesystem provider root mutex poisoned")
            .clone()
            .ok_or_else(|| {
                ProviderError::permanent(
                    "filesystem provider has no ensured cloud root yet; \
                     configuration must be validated before sync work starts",
                )
            })
    }

    /// The mount points inside `root`, from a reading of the mounts of
    /// the host that is `max_age` old at most. A list that cannot be
    /// read names no mount: the device of each path is still checked
    /// by every call that touches the cloud folder.
    ///
    /// The list is read with no lock held. Each worker reads it for
    /// each call that touches the cloud folder, and the tick thread
    /// asks for each intent, so a lock held over the read kept the tick
    /// thread waiting behind the workers. A caller then gets the kept
    /// reading while a newer one is read, never a part of one: its age
    /// is the start of its read, and a reading replaces the kept one
    /// only when it started later. So a stale answer costs what it
    /// cost before: a "no disk" at most `max_age` old, and a disk that
    /// came since is found by the device check of the call that would
    /// touch the path.
    fn mounts_inside(&self, root: &Path, max_age: Duration) -> MountsSeen {
        if !max_age.is_zero() {
            let seen = self
                .mounts_seen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(last) = seen.as_ref()
                && last.root == root
                && last.read_at.elapsed() <= max_age
            {
                return last.clone();
            }
        }
        let read_at = Instant::now();
        let names = *self
            .root_names
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (inside, read) = match self.mounts.mount_points() {
            Ok(points) => (mounts::mounts_inside(&points, root, names), true),
            Err(error) => {
                crate::logging::debug(
                    "The mounts of the host could not be read; the device of each path still says where a disk is",
                    &[("error", error.to_string())],
                );
                (Vec::new(), false)
            }
        };
        let reading = MountsSeen {
            read_at,
            root: root.to_path_buf(),
            names,
            inside: inside.into(),
            read,
        };
        let mut seen = self
            .mounts_seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if seen
            .as_ref()
            .is_none_or(|last| last.root != root || last.read_at <= read_at)
        {
            *seen = Some(reading.clone());
        }
        reading
    }

    /// Whether a disk is mounted at or under `folder`, by a reading of
    /// the mounts of this moment. A reading that fails says yes: a
    /// wrong "no" would take the disk with the folder.
    fn holds_a_disk_now(&self, root: &Path, folder: &Path) -> bool {
        let seen = self.mounts_inside(root, Duration::ZERO);
        !seen.read || mounts::holds_a_mount(&seen.inside, folder, seen.names)
    }

    /// The mount point inside `root` that `path` is at or under, at
    /// this moment. "None" can come from a reading that is as old as
    /// [`Self::mounts_max_age`]: a disk that came since is found by
    /// the device check of the call that would touch it. "Some" never
    /// comes from an old reading: a disk that left since would keep
    /// its folder out of sync for no reason, so the mounts are read
    /// again before the answer is yes.
    fn mount_over(&self, root: &Path, path: &Path) -> Option<PathBuf> {
        let seen = self.mounts_inside(root, self.mounts_max_age);
        mounts::mount_inside(&seen.inside, root, path, seen.names)?;
        let now = if self.mounts_max_age.is_zero() {
            seen
        } else {
            self.mounts_inside(root, Duration::ZERO)
        };
        mounts::mount_inside(&now.inside, root, path, now.names).map(Path::to_path_buf)
    }

    /// One look at where the volume of the cloud root ends, for the
    /// entries of one listing or the events of one poll. The mounts
    /// are read for it: a listing that named a folder as left out
    /// after its disk left would hide the folder from a whole scan.
    fn volume_edge(&self, root: &Path) -> VolumeEdge {
        VolumeEdge {
            root: root.to_path_buf(),
            root_volume: fs::metadata(root)
                .ok()
                .and_then(|metadata| fs_ops::volume_of_metadata(&metadata)),
            mounts: self.mounts_inside(root, Duration::ZERO),
            table: self.mounts.clone(),
        }
    }

    /// Resolves a remote path under the canonical root and enforces
    /// scope: the deepest existing ancestor must canonicalize inside
    /// the root and live on the same device. A path on a disk that is
    /// mounted inside the root fails as transient: the disk can leave.
    /// Returns the root too. A call reads the root this one time, and
    /// gives it to every later check: a root that another call holds
    /// meanwhile does not split one call between two folders.
    fn resolve_with_root(&self, remote: &RemotePath) -> Result<(PathBuf, PathBuf), ProviderError> {
        match self.scope_of(remote)? {
            Scope::Inside { path, root } => Ok((path, root)),
            Scope::LeftOut(refusal) => Err(refusal),
        }
    }

    /// [`Self::resolve_with_root`] under `root`, the root that the call
    /// read before.
    fn resolve_under(&self, remote: &RemotePath, root: &Path) -> Result<PathBuf, ProviderError> {
        match self.scope_in(remote, root.to_path_buf(), false)? {
            Scope::Inside { path, .. } => Ok(path),
            Scope::LeftOut(refusal) => Err(refusal),
        }
    }

    /// Where `remote` is: inside the cloud root on its volume, or
    /// inside it and out of sync. A path that leaves the root (a link
    /// that leads out of it) is an error, as before.
    ///
    /// A path is on a disk when the path itself, as it is written, is
    /// at or under a mount point inside the root. That is asked first,
    /// from the mounts of this moment, and before anything on the way
    /// to the path is touched: a volume that does not answer is still
    /// a mount point. A path that reaches another device with no mount
    /// point of its own on the way (through a link, into a subvolume)
    /// is out of sync too, and a call for it is refused for good, as
    /// before.
    fn scope_of(&self, remote: &RemotePath) -> Result<Scope, ProviderError> {
        self.scope_under_root(remote, true)
    }

    /// [`Self::scope_of`]. With `may_follow`, a path that resolves
    /// outside the root because the root itself got another spelling
    /// is looked at once more, under the new spelling.
    fn scope_under_root(
        &self,
        remote: &RemotePath,
        may_follow: bool,
    ) -> Result<Scope, ProviderError> {
        self.scope_in(remote, self.canonical_root()?, may_follow)
    }

    /// [`Self::scope_under_root`] under `root`.
    fn scope_in(
        &self,
        remote: &RemotePath,
        root: PathBuf,
        may_follow: bool,
    ) -> Result<Scope, ProviderError> {
        let resolved = remote.resolve_under(&root);
        let seen = self.mounts_inside(&root, Duration::ZERO);
        if let Some(mount) = mounts::mount_inside(&seen.inside, &root, &resolved, seen.names) {
            return Ok(Scope::LeftOut(refusal_for_another_volume(
                remote,
                Some(mount),
            )));
        }

        let (written_anchor, canonical_anchor) =
            canonical_existing_ancestor(&resolved, &vapor_shared::paths::canonicalize)
                .map_err(|error| scope_lookup_failure(&root, remote, &error))?;
        if !canonical_anchor.starts_with(&root) {
            // The root can have another spelling now, held by this call
            // or by another one: the path is looked at once more, under
            // the root of now.
            if may_follow
                && (self.ensured_root().as_ref() != Some(&root)
                    || self.follow_respelled_root(&root))
            {
                return self.scope_under_root(remote, false);
            }
            return Err(outside_the_root(
                &root,
                remote,
                &written_anchor,
                &canonical_anchor,
            ));
        }
        let onto_a_mount_through_a_link =
            mounts::mount_inside(&seen.inside, &root, &canonical_anchor, seen.names).is_some();
        if onto_a_mount_through_a_link || on_another_device(&root, &canonical_anchor)? {
            // A disk that came since the reading above explains the
            // other device, when the path as written is under its
            // mount point. Nothing else does.
            let now = self.mounts_inside(&root, Duration::ZERO);
            return Ok(Scope::LeftOut(refusal_for_another_volume(
                remote,
                mounts::mount_inside(&now.inside, &root, &resolved, now.names),
            )));
        }
        Ok(Scope::Inside {
            path: resolved,
            root,
        })
    }

    /// Asked after a call found no object at `remote`, and before it
    /// says so. A disk that was mounted over the path while the call
    /// ran makes every object under it look gone, and "no such object"
    /// is what the engine applies a deletion on. So it is the answer
    /// only for a path that is on the volume of the root after the
    /// look that found nothing.
    fn still_in_scope(&self, remote: &RemotePath, root: &Path) -> Result<(), ProviderError> {
        self.resolve_under(remote, root).map(|_| ())
    }

    /// Has the provider work in the folder at `canonical`, whose marker
    /// holds `identity.found`. A root that is new to the provider gets the case
    /// rule of its volume. With `in_place_of`, the folder is held only
    /// while the provider still holds that root: a call that read the
    /// root before another call held a newer one does not undo it.
    /// Returns whether the provider holds `canonical` now.
    fn hold_root(
        &self,
        canonical: PathBuf,
        identity: HeldIdentity,
        in_place_of: Option<&Path>,
    ) -> bool {
        loop {
            let before = self.ensured_root();
            // Asked with no lock held: the question goes to the volume,
            // and the tick thread reads the root.
            let names = (before.as_ref() != Some(&canonical)).then(|| {
                match self.caps.case_sensitivity_at(&canonical) {
                    CaseSensitivity::Insensitive => NameRule::Folded,
                    CaseSensitivity::Sensitive => NameRule::Exact,
                }
            });
            let mut root = self
                .root
                .lock()
                .expect("filesystem provider root mutex poisoned");
            if let Some(expected) = in_place_of
                && root.as_deref() != Some(expected)
            {
                return root.as_ref() == Some(&canonical);
            }
            // Another call held a root while the volume answered.
            if *root != before {
                continue;
            }
            *self
                .held_identity
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = identity;
            let Some(names) = names else {
                return true;
            };
            *self
                .root_names
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = names;
            *root = Some(canonical.clone());
            drop(root);
            // The root is taken again at every check of the root; only a
            // root that is new to this provider is news.
            crate::logging::info(
                "Filesystem provider ensured cloud root",
                &[("path", canonical.display().to_string())],
            );
            return true;
        }
    }

    /// Holds the root under the spelling that it has now, when the path
    /// held for it leads there: its name changed while the provider
    /// held it (its capitals, on a volume that folds case). The identity
    /// in the folder decides, never the path. A link that stands at the
    /// path of the root and leads to a folder with another identity, or
    /// a root with no identity, is not followed here: the check of the
    /// root takes it, or asks about it.
    fn follow_respelled_root(&self, root: &Path) -> bool {
        let Ok(now) = vapor_shared::paths::canonicalize(root) else {
            return false;
        };
        if now == root || !now.is_dir() {
            return false;
        }
        let held = self
            .held_identity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(found) = held.found.as_deref() else {
            return false;
        };
        if marker_identity(&now).ok().flatten().as_deref() != Some(found) {
            return false;
        }
        if !self.hold_root(now.clone(), held, Some(root)) {
            return false;
        }
        crate::logging::info(
            "The cloud root has another spelling now",
            &[
                ("from", root.display().to_string()),
                ("to", now.display().to_string()),
            ],
        );
        true
    }

    /// Whether the folder at `root` is the root that the provider took:
    /// its marker holds the identity that the engine took it with. A
    /// root taken with no identity is never that, because nothing tells
    /// it from a folder that took its path, and neither is a root whose
    /// marker the provider found with no identity from the engine. The
    /// purge, a take, and the sweep of the comparing area act in no
    /// other folder.
    pub(super) fn holds_the_root_it_took(&self, root: &Path) -> bool {
        let taken = self.taken_root(root);
        taken.has_an_identity() && taken.look().is_ok()
    }

    /// The root at `root` with the identity that the engine took it with.
    /// A call asks for it before its first look at the folder: a take
    /// that comes in the middle does not vouch for what the call read.
    fn taken_root(&self, root: &Path) -> TakenRoot {
        let held = self
            .held_identity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        TakenRoot::new(
            root.to_path_buf(),
            held.found.filter(|_| held.given),
            held.marker,
        )
        .on_a_disk_with(held.names)
    }

    /// The answer of `call`, when the folder that gave it is the root that
    /// the engine took. The look comes after the read: a folder that takes
    /// the path before it gave the answer, or a part of it. `stands` names
    /// an answer that needs no look, because the call got it through the
    /// open root. `call` gets the root with the identity of its start: a
    /// take that comes in the middle does not vouch for it.
    fn of_the_taken_root<T>(
        &self,
        call: impl FnOnce(&TakenRoot) -> Result<T, ProviderError>,
        stands: impl FnOnce(&T) -> bool,
    ) -> Result<T, ProviderError> {
        let taken = self.taken_root(&self.canonical_root()?);
        let answer = call(&taken);
        let needs_a_look = match &answer {
            Ok(answer) => !stands(answer),
            // The call looked, and this answer stands.
            Err(error) => error.kind != vapor_shared::ProviderErrorKind::CloudRootUnavailable,
        };
        if needs_a_look {
            taken.look()?;
        }
        answer
    }

    /// Where `path` is, also when it is missing: the deepest folder on
    /// the way to it that exists, with its links resolved, and the
    /// names below that folder.
    fn place_of(path: &Path) -> Result<(PathBuf, Vec<std::ffi::OsString>), ProviderError> {
        let cannot = |error: io::Error| {
            root_failure(
                &error,
                format!("cannot resolve {}: {error}", path.display()),
            )
        };
        let unlinked = without_links(path).map_err(cannot)?;
        let existing = deepest_existing_ancestor(&unlinked);
        let anchor = vapor_shared::paths::canonicalize(&existing).map_err(cannot)?;
        let rest = unlinked
            .strip_prefix(&existing)
            .map(|rest| {
                rest.components()
                    .map(|component| component.as_os_str().to_os_string())
                    .collect()
            })
            .unwrap_or_default();
        Ok((anchor, rest))
    }

    /// The cloud root, when it is ensured. The lock is not held past
    /// the copy: a worker that ensures the root waits for the volume.
    fn ensured_root(&self) -> Option<PathBuf> {
        self.root
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The objects in the folder `resolved` (the cloud folder's
    /// `directory`) that no listing shows the engine: a name that
    /// cannot be a sync path, a link, a special file. Vapor's own files
    /// and a disk mounted in the folder are none. Each comes with its
    /// place on the disk, and says whether a disk is mounted inside
    /// it, by the mounts of this moment.
    fn unlisted_in(
        &self,
        root: &Path,
        directory: &RemotePath,
        resolved: &Path,
    ) -> Result<Vec<FoundUnlisted>, ProviderError> {
        let edge = self.volume_edge(root);
        let reader = fs::read_dir(resolved).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ProviderError::not_found(format!("remote directory {directory} does not exist"))
            } else {
                ProviderError::transient(format!(
                    "cannot enumerate remote directory {directory}: {error}"
                ))
            }
        })?;
        let mut unlisted = Vec::new();
        for dir_entry in reader {
            let dir_entry = dir_entry.map_err(|error| {
                ProviderError::transient(format!(
                    "cannot read remote directory entry under {directory}: {error}"
                ))
            })?;
            let name = dir_entry.file_name();
            let place = dir_entry.path();
            if name.to_str().is_some_and(is_internal_file_name)
                || edge.mount_at_or_above(&place).is_some()
            {
                continue;
            }
            let metadata = match fs::symlink_metadata(&place) {
                Ok(metadata) => metadata,
                // Gone since the folder was read.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                // Left out, it would read as an object that is gone.
                Err(error) => {
                    return Err(ProviderError::transient(format!(
                        "cannot look at an entry under {directory}: {error}"
                    )));
                }
            };
            if let Some(Ok(child)) = name.to_str().map(|name| directory.join(name))
                && (edge.entry_is_beyond(&place, &metadata)
                    || self
                        .entry_from_metadata(&child, &place, &metadata, &FolderIds::none())
                        .is_some())
            {
                // A listing shows it, or leaves it out as on another disk.
                continue;
            }
            // A folder whose mounts cannot be read is taken to hold a
            // disk: a wrong "no" would take the disk with the folder.
            let holds_a_disk = metadata.is_dir() && edge.mount_under(&place).unwrap_or(true);
            unlisted.push(FoundUnlisted {
                object: unlisted_object(&name, &metadata),
                place,
                holds_a_disk,
            });
        }
        Ok(unlisted)
    }

    /// Takes each of the objects `unlisted` out of the folder `resolved`
    /// into the trash of the cloud folder, removed for good when the
    /// trash is off, and then the folder: a mirror removes the folder
    /// with what it holds. The name of each object keeps its bytes in
    /// the trash.
    fn mirror_takes_unlisted(
        &self,
        cloud: &TakenRoot,
        path: &RemotePath,
        resolved: &Path,
        unlisted: &[FoundUnlisted],
        keep: bool,
    ) -> Result<DeleteOutcome, ProviderError> {
        let root = cloud.path();
        // The folder waits, whole, for a disk mounted in it to leave:
        // the disk keeps its files out of sync, and no mirror removes
        // them.
        if let Some(found) = unlisted.iter().find(|found| found.holds_a_disk) {
            return Err(ProviderError::transient(format!(
                "cannot delete remote directory {path}: a disk is mounted in {}, and the folder waits for it to leave",
                found.object.name
            )));
        }
        for FoundUnlisted { place, object, .. } in unlisted {
            // A disk can come between the look and this move.
            if object.folder && self.holds_a_disk_now(root, place) {
                return Err(ProviderError::transient(format!(
                    "cannot delete remote directory {path}: a disk is mounted in {}, and the folder waits for it to leave",
                    object.name
                )));
            }
            self.take_out_unlisted(cloud, place, keep)
                .map_err(|error| {
                    ProviderError::transient(format!(
                        "cannot take {} out of the cloud folder: {error}",
                        place.to_string_lossy()
                    ))
                })?;
        }
        cloud
            .open()
            .and_then(|open| open.remove_folder(resolved))
            .map_err(|error| {
                ProviderError::transient(format!("cannot delete remote directory {path}: {error}"))
            })?;
        crate::logging::info(
            "A mirror removed a cloud folder with objects that no listing shows",
            &[
                ("path", path.as_str().to_string()),
                ("objects", unlisted.len().to_string()),
                ("kept", keep.to_string()),
            ],
        );
        Ok(DeleteOutcome::Removed)
    }

    /// Takes `named`, the object at `place` in the folder `folder`, out
    /// of its name into an entry of its own in the comparing area of the
    /// trash. The look before the call can be out of date by the time of
    /// the rename, so what left is compared with `named` again: an object
    /// that is not the one named goes back to its name, and the one named
    /// goes into a day of the trash, or is removed when `keep` is unset.
    /// A record stays until that comparison ends, so a put-back or an end
    /// that fails after the rename is made by a later poll.
    fn take_named_out(
        &self,
        cloud: &TakenRoot,
        folder: &RemotePath,
        place: &Path,
        named: &crate::UnlistedObject,
        keep: bool,
    ) -> io::Result<Taken> {
        let root = cloud.path();
        // A disk can come between the look and this move: it stays,
        // and the folder with it.
        if named.folder && self.holds_a_disk_now(root, place) {
            return Ok(Taken::Refused(
                "a disk is mounted in it, and it stays with the disk".to_string(),
            ));
        }
        let relative = place.strip_prefix(root).map_err(io::Error::other)?;
        let mut check = self.open_unlisted_check(root, folder, named, keep)?;
        let taken = match cloud
            .open()
            .and_then(|open| self.comparing.take_in(&open, place, relative))
        {
            Ok(taken) => taken,
            Err(error) => {
                // The rename did not happen: nothing left its name.
                check.done();
                return match error.kind() {
                    io::ErrorKind::NotFound => Ok(Taken::Gone),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
                        Ok(Taken::Refused(error.to_string()))
                    }
                    _ => Err(error),
                };
            }
        };
        Self::note_the_place(&mut check, root, &taken);
        let left = fs::symlink_metadata(&taken)?;
        let now = unlisted_object(taken.file_name().unwrap_or_default(), &left);
        if now != *named {
            if let Err(error) = self.put_back(cloud, &taken, place, deletions::When::InTheDeletion)
            {
                // The record stays, and a later poll puts it back.
                crate::logging::info(
                    "Could not put back at once an object that changed after the question that named it; a later poll puts it back",
                    &[
                        ("folder", folder.as_str().to_string()),
                        ("error", error.to_string()),
                    ],
                );
                return Ok(Taken::Changed(now));
            }
            self.comparing.remove_empty_folders(root, &taken);
            check.done();
            return Ok(Taken::Changed(now));
        }
        if let Err(error) = self.end_as_seen(cloud, &taken, relative, keep) {
            // The object left its name, as the answer named it. The
            // record stays, and a later poll ends the rest.
            crate::logging::info(
                "Could not end at once the removal of an object that left its name; a later poll ends it",
                &[
                    ("folder", folder.as_str().to_string()),
                    ("error", error.to_string()),
                ],
            );
            return Ok(Taken::Removed);
        }
        check.done();
        Ok(Taken::Removed)
    }

    /// Moves the object at `place` into the trash of the cloud folder,
    /// and removes it from there when `keep` is unset. Returns where it
    /// is in the trash, or `None` when it was removed.
    fn take_out_unlisted(
        &self,
        cloud: &TakenRoot,
        place: &Path,
        keep: bool,
    ) -> io::Result<Option<PathBuf>> {
        let root = cloud.path();
        let relative = place.strip_prefix(root).map_err(io::Error::other)?;
        let taken = self.move_to_trash(cloud, place, relative, SystemTime::now())?;
        if keep {
            return Ok(Some(taken));
        }
        // The removal goes by the path. A disk mounted in the object since
        // the look stays, with the folders on the way to it.
        cloud
            .look()
            .map_err(|error| io::Error::other(error.message))?;
        match fs_ops::remove_on_one_volume(&taken) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        remove_empty_trash_folders(root, &taken);
        Ok(None)
    }

    /// Whether all that `directory` holds is on the way to a disk: a
    /// folder that a disk is mounted at, or a folder that holds
    /// nothing but such folders, at any depth. One mount point at
    /// least is under it.
    fn holds_only_mount_points(&self, root: &Path, directory: &Path) -> bool {
        holds_only_what_is_beyond(&self.volume_edge(root), directory)
    }

    /// The children of the folder at `resolved`, which is `directory`
    /// inside the cloud root: the entries, the names that cannot be a
    /// sync path, and the names that a disk is mounted at.
    fn list_children(
        &self,
        taken: &TakenRoot,
        directory: &RemotePath,
        resolved: &Path,
    ) -> Result<(crate::RemoteListing, LeftOut), ProviderError> {
        let root = taken.path();
        let mut unsyncable = Vec::new();
        // The time first: a change in the middle of the listing is found by
        // the next look.
        let time_on_a_share = taken.is_on_a_share().then(|| {
            taken
                .open()
                .and_then(|open| open.look_at_folder(resolved)?.modified())
                .ok()
        });
        let edge = self.volume_edge(root);
        let mut left_out = Vec::new();
        let reader = fs::read_dir(resolved).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ProviderError::not_found(format!("remote directory {directory} does not exist"))
            } else {
                ProviderError::transient(format!(
                    "cannot enumerate remote directory {directory}: {error}"
                ))
            }
        })?;

        let mut entries = Vec::new();
        let mut first = feed::FirstEntries::default();
        let ids = FolderIds::on_the_volume_of(resolved);
        for dir_entry in reader {
            let dir_entry = dir_entry.map_err(|error| {
                ProviderError::transient(format!(
                    "cannot read remote directory entry under {directory}: {error}"
                ))
            })?;
            let name = dir_entry.file_name();
            let Some(name) = name.to_str() else {
                // Unrepresentable in the UTF-8 RemotePath: log so a file
                // that never syncs is diagnosable rather than silently
                // absent (macOS enforces UTF-8 names, so this is rare).
                let first_report = self
                    .reported_names
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(dir_entry.path());
                if first_report {
                    crate::logging::warning(
                        "A file in the cloud folder has a name that is not valid UTF-8; it cannot be synced. Rename it",
                        &[("path", dir_entry.path().to_string_lossy().into_owned())],
                    );
                }
                unsyncable.push(crate::UnsyncableRemoteName {
                    id: hex_of(dir_entry.file_name().as_encoded_bytes()),
                    name: dir_entry.file_name().to_string_lossy().into_owned(),
                    folder: dir_entry.file_type().is_ok_and(|kind| kind.is_dir()),
                    reason: "its name is not valid UTF-8, which the sync path model cannot carry"
                        .to_string(),
                });
                continue;
            };
            if is_internal_file_name(name) {
                // Opportunistically reap orphaned staging temp files left
                // by an unclean crash so they cannot accumulate hidden in
                // the cloud folder; in-flight (young) temps are untouched.
                // A listing runs on a worker, so a stale folder goes here.
                // The look comes first: in another folder at the path they
                // are the ones of another cloud folder.
                let now = SystemTime::now();
                let path = dir_entry.path();
                if is_stale_temp_entry(&path, name, now)
                    && taken.look().is_ok()
                    && reap_if_stale_temp_file(&path, name, now)
                {
                    remove_stale_temp_folder(&path, now);
                }
                continue;
            }
            let Ok(child) = directory.join(name) else {
                // A name the path model refuses (a backslash, which is
                // a separator on Windows). It stays in the cloud folder
                // only, and the log says so one time.
                let first_report = self
                    .reported_names
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(dir_entry.path());
                if first_report {
                    crate::logging::warning(
                        "A file in the cloud folder has a name that cannot be synced. Rename it",
                        &[("path", dir_entry.path().to_string_lossy().into_owned())],
                    );
                }
                unsyncable.push(crate::UnsyncableRemoteName {
                    id: hex_of(name.as_bytes()),
                    name: name.to_string(),
                    folder: dir_entry.file_type().is_ok_and(|kind| kind.is_dir()),
                    reason:
                        "its name has a backslash in it, which the sync path model cannot carry"
                            .to_string(),
                });
                continue;
            };
            let child_path = dir_entry.path();
            // A disk is mounted at this folder. The name is there, and
            // nothing at or under it syncs: it is named apart, so that
            // it never reads as a name that is gone. The mounts are
            // asked before the entry is touched: a volume that does
            // not answer would fail the listing of the folder above.
            if edge.mount_at_or_above(&child_path).is_some() {
                left_out.push(name.to_string());
                continue;
            }
            let Some(metadata) = entry_metadata(&child, &child_path)? else {
                claim::take_out_when_over(taken, &child_path);
                continue;
            };
            if edge.entry_is_beyond(&child_path, &metadata) {
                left_out.push(name.to_string());
                continue;
            }
            if let Some(entry) = self.entry_from_metadata(&child, &child_path, &metadata, &ids) {
                first.offer(name, &metadata);
                entries.push(entry);
            }
        }
        // The feed knows a folder by the spelling that the folder
        // stores, as its events name it.
        if !edge.folds_names()
            || !matches!(
                vapor_shared::paths::stored_spelling(resolved),
                vapor_shared::paths::StoredSpelling::Other(_)
            )
        {
            self.feed.note_listed_folder(directory, resolved, &first);
        }
        if let Some(time) = time_on_a_share {
            self.looks.of_root(taken.key());
            self.looks
                .note_listed(directory, time, looks::entries_in(&entries));
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        unsyncable.sort_by(|a, b| a.name.cmp(&b.name));
        left_out.sort();
        Ok((
            crate::RemoteListing {
                entries,
                unsyncable,
                twins: Vec::new(),
            },
            LeftOut {
                folds_names: !left_out.is_empty() && edge.mounts.names == NameRule::Folded,
                names: left_out,
                directory: false,
            },
        ))
    }

    fn remote_entry_for(
        &self,
        remote: &RemotePath,
        resolved: &Path,
    ) -> Result<Option<RemoteEntry>, ProviderError> {
        Ok(entry_metadata(remote, resolved)?.and_then(|metadata| {
            let ids = FolderIds::on_the_volume_of(resolved);
            self.entry_from_metadata(remote, resolved, &metadata, &ids)
        }))
    }

    /// The entry that `metadata` describes, or `None` for what is no
    /// object of the cloud folder: a link, a pipe, a socket, a device.
    fn entry_from_metadata(
        &self,
        remote: &RemotePath,
        resolved: &Path,
        metadata: &fs::Metadata,
        ids: &FolderIds,
    ) -> Option<RemoteEntry> {
        if metadata.file_type().is_symlink() {
            // Symlinks are outside the provider's contract: following
            // them risks scope escape, so they are invisible.
            return None;
        }
        if !metadata.is_dir() && !metadata.is_file() {
            // A pipe, a socket, a device: no content to transfer, and
            // opening a pipe waits for a writer that may never come.
            return None;
        }
        let kind = if metadata.is_dir() {
            RemoteEntryKind::Directory
        } else {
            RemoteEntryKind::File
        };
        let op_id = if kind == RemoteEntryKind::File {
            self.tags.read_op_id(resolved)
        } else {
            None
        };
        Some(RemoteEntry {
            path: remote.clone(),
            kind,
            size_bytes: if kind == RemoteEntryKind::File {
                metadata.len()
            } else {
                0
            },
            modified_at: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            content_hash: None,
            op_id,
            id: ids.of(metadata),
            tag_is_of_a_move: false,
        })
    }

    /// The first name on the way to `target`, its own included, that the
    /// cloud folder stores under another spelling than `remote` asks
    /// for. The nearest entry that exists decides: under a folder that
    /// is not there, no name is taken.
    fn taken_name(root: &Path, target: &Path, remote: &RemotePath) -> Option<TakenName> {
        let mut nearest = target;
        let stored = loop {
            if nearest == root || !nearest.starts_with(root) {
                return None;
            }
            match vapor_shared::paths::stored_spelling(nearest) {
                vapor_shared::paths::StoredSpelling::Other(stored) => break stored,
                vapor_shared::paths::StoredSpelling::Exact => return None,
                vapor_shared::paths::StoredSpelling::Absent => nearest = nearest.parent()?,
            }
        };
        // Compared from the entry upward: the stored path can spell the
        // folders above the root in another way too.
        let names_to = |path: &Path, count: usize| -> Vec<String> {
            let mut names: Vec<String> = path
                .components()
                .rev()
                .take(count)
                .map(|name| name.as_os_str().to_string_lossy().into_owned())
                .collect();
            names.reverse();
            names
        };
        let depth = nearest.strip_prefix(root).ok()?.components().count();
        let asked = names_to(nearest, depth);
        let (at, stored) = names_to(&stored, depth)
            .into_iter()
            .enumerate()
            .find(|(at, name)| asked.get(*at) != Some(name))?;
        let path = remote
            .as_str()
            .split('/')
            .take(at + 1)
            .collect::<Vec<_>>()
            .join("/");
        Some(TakenName {
            path: RemotePath::new(path).ok()?,
            stored,
        })
    }

    /// Read access for the engine's local apply path and loop
    /// prevention (shared tag semantics).
    pub fn tag_store(&self) -> &OpIdTagStore {
        &self.tags
    }
}

impl Default for FilesystemProvider {
    fn default() -> Self {
        Self::new()
    }
}

/// The share as a round of looks sees it: the root stays open for the part of
/// one poll.
struct ShareNow<'a> {
    taken: &'a TakenRoot,
    open: OpenRoot,
    edge: &'a VolumeEdge,
    /// Many names can go from one folder: one question for all of them.
    asked: RefCell<fs_ops::Asked>,
}

impl ShareNow<'_> {
    fn path_of(&self, remote: &RemotePath) -> PathBuf {
        remote.to_local(self.taken.path())
    }

    /// The entry at `path`, when it is one that a listing shows the engine.
    fn entry_of(&self, path: &Path, metadata: &fs::Metadata) -> Option<looks::Entry> {
        if self.edge.entry_is_beyond(path, metadata) {
            return None;
        }
        if metadata.is_dir() {
            return Some(looks::Entry::Folder);
        }
        metadata
            .is_file()
            .then(|| looks::Entry::File(FileVersion::of_metadata(metadata)))
    }
}

impl looks::Share for ShareNow<'_> {
    fn time_of(&self, folder: &RemotePath) -> io::Result<Option<SystemTime>> {
        let folder = self.open.look_at_folder(&self.path_of(folder))?;
        Ok(folder.modified().ok())
    }

    fn entries_of(&self, folder: &RemotePath) -> io::Result<looks::Listing> {
        *self.asked.borrow_mut() = fs_ops::Asked::default();
        let mut listing = looks::Listing::default();
        for entry in fs::read_dir(self.path_of(folder))? {
            let entry = entry?;
            let (path, name) = (entry.path(), entry.file_name());
            let Some(name) = name.to_str() else {
                continue;
            };
            if is_internal_file_name(name)
                || folder.join(name).is_err()
                || self.edge.mount_at_or_above(&path).is_some()
            {
                continue;
            }
            match claim::metadata_at(&path) {
                Ok(metadata) => {
                    if let Some(entry) = self.entry_of(&path, &metadata) {
                        listing.entries.insert(name.into(), entry);
                    }
                }
                Err(error) if nothing_is_there(&error) && claim::is_at(&path) => {}
                // Listed, and not there: it went right after, or a program
                // has it open that was removed. Or nobody may look at it.
                Err(error)
                    if nothing_is_there(&error)
                        || error.kind() == io::ErrorKind::PermissionDenied =>
                {
                    listing.in_doubt.insert(name.into());
                }
                Err(error) => return Err(error),
            }
        }
        Ok(listing)
    }

    fn entry_at(&self, path: &RemotePath) -> io::Result<Option<looks::Entry>> {
        let path = self.path_of(path);
        if is_stored_otherwise(&path)? {
            return Ok(None);
        }
        match claim::metadata_now(&path, &mut self.asked.borrow_mut()) {
            Ok(metadata) => Ok(self.entry_of(&path, &metadata)),
            Err(error) if nothing_is_there(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn is_still_the_root(&self) -> bool {
        self.taken.look().is_ok()
    }
}

impl FilesystemProvider {
    /// Goes on with the looks at a cloud folder on a share, and hands what
    /// they found to the feed. A share that does not answer says nothing.
    fn look_around(&self, taken: &TakenRoot, edge: &VolumeEdge) {
        let Ok(open) = taken.open() else {
            return;
        };
        self.looks.of_root(taken.key());
        let started = Instant::now();
        let part = Duration::from_millis(constants::provider::SHARE_LOOKS_PER_POLL_MILLIS);
        let now = looks::now();
        let share = ShareNow {
            taken,
            open,
            edge,
            asked: RefCell::default(),
        };
        let news = self.looks.go_on(&share, now, || started.elapsed() >= part);
        for news in news {
            let path = news.path.to_local(taken.path());
            if news.came_with_content {
                self.feed.hand_in_a_folder(path);
            } else {
                self.feed.hand_in(path, news.kind);
            }
        }
    }

    fn looks_are_due(&self) -> bool {
        self.looks.is_due(looks::now())
    }

    /// The move of [`Provider::move_object`]. The folders on the way and the
    /// rename are made below the open root.
    fn move_in(
        &self,
        taken: &TakenRoot,
        from: &RemotePath,
        to: &RemotePath,
        op_id: &str,
        folder_known: Option<&RemotePath>,
        seen: Option<&RemoteEntry>,
    ) -> Result<(), ProviderError> {
        // An object that is out of sync is not moved, and no retry
        // changes that for this move: the caller uploads the new path.
        let source_left_out = || {
            ProviderError::permanent(format!(
                "the move source {from} is on a disk that is mounted inside the cloud folder; \
                 it is not moved"
            ))
        };
        let (resolved_from, root) = match self.scope_of(from)? {
            Scope::Inside { path, root } => (path, root),
            Scope::LeftOut(_) => return Err(source_left_out()),
        };
        #[cfg(test)]
        AFTER_THE_ROOT_IS_READ.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
        let resolved_to = self.resolve_under(to, &root)?;
        // Only an answer of the volume says that the source is gone. A
        // folder that cannot be read (a lost permission, a share that
        // went away) answers nothing, and the caller that took that for
        // "gone" would act on a deletion nobody made.
        let source_is_gone = match resolved_from.try_exists() {
            Ok(there) => !there || stored_under_another_spelling(&resolved_from).is_some(),
            // A folder on the way that is a file now holds no source.
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => true,
            Err(error) => {
                return Err(ProviderError::transient(format!(
                    "cannot read the move source {from}: {error}"
                )));
            }
        };
        if source_is_gone {
            // Gone, or covered by a disk since the look above.
            if let Scope::LeftOut(_) = self.scope_in(from, root.clone(), false)? {
                return Err(source_left_out());
            }
            return Err(ProviderError::not_found(format!(
                "move source {from} does not exist"
            )));
        }
        // No later try can put a folder into itself. An error that can pass
        // would have the daemon ask again and again.
        if resolved_to != resolved_from && resolved_to.starts_with(&resolved_from) {
            return Err(ProviderError::permanent(format!(
                "cannot move {from} to {to}: the new place is inside the folder"
            )));
        }
        // On a volume that folds names, a destination that is another
        // spelling of the source's own name resolves to the source:
        // that is the rename asked for, not an occupied name.
        let respelling_the_source = stored_under_another_spelling(&resolved_to)
            .is_some_and(|stored| stored == resolved_from);
        let cannot_move = |error: &io::Error| {
            ProviderError::transient(format!("cannot move {from} to {to}: {error}"))
        };
        if !respelling_the_source
            && !name_is_free(&resolved_to).map_err(|error| cannot_move(&error))?
        {
            return Err(ProviderError::precondition_failed(format!(
                "move destination {to} already exists"
            )));
        }
        let taken = taken.at(&root);
        let open = taken.open().map_err(|error| cannot_move(&error))?;
        if let Some(parent) = resolved_to.parent() {
            let known = folder_known.map(|known| (known, known.resolve_under(&root)));
            if let Some((_, path)) = &known
                && path
                    .ancestors()
                    .take_while(|folder| *folder != root)
                    .any(|folder| stored_under_another_spelling(folder).is_some())
            {
                // Another device gave the folder other capitals, and
                // this one takes them when the feed names them. A rename
                // to the old ones here would undo that.
                return Err(ProviderError::transient(format!(
                    "the cloud folder holds a folder on the way to {to} under another spelling; \
                     the move waits for that spelling"
                )));
            }
            // A folder gets another name by a move of its own, and never
            // on the way of what goes into it: the one in the cloud can
            // be another folder, which a rule hides on this device.
            let no_name_is_taken = || match Self::taken_name(&root, parent, to) {
                Some(taken) => Err(ProviderError::name_taken(taken, to)),
                None => Ok(()),
            };
            no_name_is_taken()?;
            #[cfg(test)]
            BEFORE_THE_FOLDERS_ARE_MADE.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
            make_folders_below(
                &open,
                known.as_ref().map(|(_, path)| path.as_path()),
                parent,
            )
            .map_err(|error| {
                if let Some((known, path)) = &known
                    && nothing_is_at(path)
                {
                    // A disk that covers the folder hides it.
                    return self
                        .still_in_scope(to, &root)
                        .err()
                        .unwrap_or_else(|| ProviderError::folder_gone(known, to));
                }
                ProviderError::transient(format!(
                    "cannot create the destination directory for {to}: {error}"
                ))
            })?;
            // A folder can have come since the look.
            no_name_is_taken()?;
        }
        // Only a volume that keeps the numbers of its files tells what a rename
        // took, and refuses a taken name on the way back. On the others (a share,
        // exFAT, FAT32) the move goes by the name.
        let seen = match seen {
            Some(seen)
                if fs_ops::volume_keeps_numbers(&resolved_from)
                    .map_err(|error| cannot_move(&error))? =>
            {
                Some(seen)
            }
            _ => None,
        };
        // The number is read first: another file that takes the name after this
        // shows by its number, also with the same size and time.
        let number = seen.and_then(|_| number_of_the_file_at(&resolved_from));
        if let Some(seen) = seen
            && is_another_than(seen, &resolved_from).map_err(|error| cannot_move(&error))?
        {
            return Err(ProviderError::move_source_is_another(from));
        }
        #[cfg(test)]
        BEFORE_THE_RENAME.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
        // An object can have come to the new name since the look. The new
        // name of a respelled source is the source itself.
        let moved = if respelling_the_source {
            open.rename(&resolved_from, &resolved_to)
        } else {
            open.rename_to_a_free_name(&resolved_from, &resolved_to)
        };
        moved.map_err(|error| match error.kind() {
            io::ErrorKind::ResourceBusy => on_its_way(to),
            io::ErrorKind::AlreadyExists => {
                ProviderError::precondition_failed(format!("move destination {to} already exists"))
            }
            _ => cannot_move(&error),
        })?;
        // A rename goes by the name, so it can take an object that came to the
        // name in that moment. That one goes back. With no answer about the
        // object the move is not known to be right: the caller looks again.
        if let Some(seen) = seen
            && (is_another_than(seen, &resolved_to).map_err(|error| cannot_move(&error))?
                || number_of_the_file_at(&resolved_to)
                    .is_some_and(|now| number.is_some_and(|before| before != now)))
        {
            #[cfg(test)]
            BEFORE_THE_WAY_BACK.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
            let went_to = if respelling_the_source {
                // The two spellings are one name there, so it is not free.
                open.rename(&resolved_to, &resolved_from)
                    .map(|()| resolved_from.clone())
            } else {
                let day = cloud_trash_day(SystemTime::now());
                comparing::put_one_back(&taken, &resolved_to, &resolved_from, &day)
            }
            .map_err(|error| cannot_move(&error))?;
            crate::logging::info(
                "Put a cloud object back: another device made it at the old name while this device moved the one from before",
                &[
                    ("path", resolved_from.display().to_string()),
                    ("put_at", went_to.display().to_string()),
                ],
            );
            return Err(ProviderError::move_source_is_another(from));
        }
        self.looks.note_own_move(from, to);
        // A tag goes by the path. In another folder it would be on a file
        // that nobody moved.
        if taken.look().is_err() {
            return Ok(());
        }
        self.tags
            .relocate_side_file(&resolved_from, &resolved_to)
            .map_err(|error| {
                ProviderError::transient(format!(
                    "moved {from} to {to} but could not relocate its tag side-file: {error}"
                ))
            })?;
        let _ = self.tags.write_op_id(&resolved_to, op_id);
        Ok(())
    }

    /// The start of [`Provider::begin_download`]. The file is opened through
    /// the open root, so its bytes are of the root that was taken, also when
    /// another folder takes the path while they are read.
    fn download_from(
        &self,
        taken: &TakenRoot,
        request: DownloadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        let (resolved, root) = self.resolve_with_root(&request.remote_path)?;
        let taken = taken.at(&root);
        let ids = FolderIds::on_the_volume_of(taken.path());
        let above = ids.above(taken.path(), &request.remote_path);
        let told = self.looks.version_of(&request.remote_path);
        let source = match open_to_read(&taken, &resolved, told) {
            Ok(source) => source,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                return Err(is_open_elsewhere(&request.remote_path));
            }
            Err(error) if nothing_is_there(&error) => {
                self.still_in_scope(&request.remote_path, &root)?;
                return Err(ProviderError::not_found(format!(
                    "remote file {} does not exist",
                    request.remote_path
                )));
            }
            Err(error) => {
                return Err(ProviderError::transient(format!(
                    "cannot open remote file {}: {error}",
                    request.remote_path
                )));
            }
        };
        let folder_ids =
            folder_ids::that_stayed(above, &ids.above(taken.path(), &request.remote_path));
        let began_with = FileVersion::of(&source).map_err(|error| {
            ProviderError::transient(format!(
                "cannot read the size of remote file {}: {error}",
                request.remote_path
            ))
        })?;
        // A program still writes the file. A copy now would be of a
        // file that is not complete, and a copy at each try would read
        // the file again and again. The feed reports the file when it
        // stays the same, and that report starts the download.
        if self
            .feed
            .refuses_while_written(&request.remote_path, began_with)
        {
            crate::logging::info(
                "A download waits: the file is still being written in the cloud folder",
                &[("path", request.remote_path.to_string())],
            );
            return Err(ProviderError::new(
                vapor_shared::ProviderErrorKind::SourceChanged,
                format!(
                    "{} is still being written in the cloud folder; it comes down when it stays the same",
                    request.remote_path
                ),
            ));
        }
        let destination = fs::File::create(&request.destination).map_err(|error| {
            ProviderError::download_write("create", &request.destination, &error)
        })?;

        Ok(Box::new(FilesystemDownloadSession {
            source,
            destination: Some(destination),
            destination_path: request.destination,
            remote_path: request.remote_path,
            hasher: Sha256::new(),
            bytes_total: 0,
            began_with,
            folder_ids,
            feed: self.feed.clone(),
            root: taken,
            finished: false,
        }))
    }

    /// The deletion of [`Provider::delete`].
    fn delete_in(
        &self,
        taken: &TakenRoot,
        path: &RemotePath,
        seen: Option<&RemoteEntry>,
    ) -> Result<DeleteOutcome, ProviderError> {
        let (resolved, root) = self.resolve_with_root(path)?;
        #[cfg(test)]
        AFTER_THE_ROOT_IS_READ.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
        if stored_under_another_spelling(&resolved).is_some() {
            // Another spelling of the name is another object; removing
            // through this one would delete it. A disk that was just
            // mounted over the folder can hold that other spelling.
            self.still_in_scope(path, &root)?;
            return Err(ProviderError::not_found(format!(
                "remote file {path} was already gone"
            )));
        }
        let retention = *self
            .deleted_retention
            .lock()
            .expect("filesystem provider retention mutex poisoned");
        let was_gone = || match self.still_in_scope(path, &root) {
            Ok(_) => ProviderError::not_found(format!("remote file {path} was already gone")),
            Err(error) => error,
        };
        // What the name has now decides what is removed. With no answer
        // nothing is: a file that comes to the name later is one that
        // nobody looked at.
        let metadata = match fs::symlink_metadata(&resolved) {
            Ok(metadata) => metadata,
            Err(error) if nothing_is_there(&error) => return Err(was_gone()),
            Err(error) => {
                return Err(ProviderError::transient(format!(
                    "cannot look at remote file {path}: {error}"
                )));
            }
        };
        if let Some(seen) = seen
            && (metadata.is_dir() != (seen.kind == RemoteEntryKind::Directory)
                || !(metadata.is_dir() || metadata.is_file()))
        {
            // A folder has the name of the file that the caller saw,
            // or a file the name of the folder. Or the name is a link
            // or a special file now: no listing shows one, so it is
            // nothing that the caller saw.
            return Ok(DeleteOutcome::NotAsSeen);
        }
        let taken = &taken.at(&root);
        if metadata.is_dir() {
            return self.delete_folder_in(taken, path, &resolved, seen, retention.is_some());
        }
        let removed = if metadata.is_file() && (retention.is_some() || seen.is_some()) {
            self.take_out_file(taken, &resolved, path, seen, retention.is_some())
        } else {
            taken
                .open()
                .and_then(|open| open.remove_file(&resolved))
                .map(|()| DeleteOutcome::Removed)
        };
        match removed {
            Ok(DeleteOutcome::Removed) => {
                // The tag goes by the path: in another folder it is the one
                // of another file.
                if taken.look().is_ok() {
                    let _ = self.tags.remove(&resolved);
                }
                Ok(DeleteOutcome::Removed)
            }
            Ok(outcome) => Ok(outcome),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(was_gone()),
            Err(error) => Err(ProviderError::transient(format!(
                "cannot delete remote file {path}: {error}"
            ))),
        }
    }

    /// The deletion of the folder at `resolved`, which never takes what a
    /// listing shows.
    fn delete_folder_in(
        &self,
        taken: &TakenRoot,
        path: &RemotePath,
        resolved: &Path,
        seen: Option<&RemoteEntry>,
        keep: bool,
    ) -> Result<DeleteOutcome, ProviderError> {
        let root = taken.path();
        // Non-recursive on purpose: `remove_dir` fails on a
        // non-empty directory. A recursive `remove_dir_all` here
        // would destroy children the engine never observed,
        // violating the never-silent-overwrite guarantee. The one
        // exception is Vapor's own bookkeeping: a staging temp an
        // aborted transfer left behind, or the op-id side-file of
        // a file that is already gone. Those are invisible to
        // listings, so the engine can never delete them itself,
        // and a directory holding nothing else is empty as far as
        // the user is concerned.
        // With the folder locked: a move into it can rely on one
        // of these files. And through the open root, so none of
        // another folder at its path goes.
        let removed = taken.open().and_then(|open| {
            fs_ops::while_no_move_goes_into(resolved, || {
                reap_internal_files(&open, resolved);
                open.remove_folder(resolved)
            })
        });
        match removed {
            Ok(()) => Ok(DeleteOutcome::Removed),
            // All that is left in the folder is a disk that is
            // mounted in it. No listing shows the disk, so the
            // engine cannot empty the folder any further: it is
            // as removed as it can be, and it stays for as long
            // as the mount point is in it.
            Err(_) if self.holds_only_mount_points(root, resolved) && taken.look().is_ok() => {
                crate::logging::info(
                    "Kept a cloud folder that holds nothing but a mounted disk",
                    &[("path", path.as_str().to_string())],
                );
                Ok(DeleteOutcome::Removed)
            }
            // The folder holds an entry that a listing shows.
            // The engine removes a folder that it saw empty, so
            // the entry came in after its look.
            Err(_)
                if !self
                    .list_children(taken, path, resolved)?
                    .0
                    .entries
                    .is_empty() =>
            {
                Ok(DeleteOutcome::NotAsSeen)
            }
            // A file is on its way into the folder.
            Err(_) if claim::is_in(resolved) => Ok(DeleteOutcome::NotAsSeen),
            Err(dir_error) => match self.unlisted_in(root, path, resolved) {
                // No listing showed these to the engine, so no
                // deletion compared them: only the user can say
                // that they go.
                Ok(unlisted) if !unlisted.is_empty() && seen.is_some() => {
                    Ok(DeleteOutcome::KeptFor(
                        unlisted.into_iter().map(|found| found.object).collect(),
                    ))
                }
                // A mirror removes the folder with what it
                // holds, as it removes a file that its source
                // does not hold.
                Ok(unlisted) if !unlisted.is_empty() => {
                    self.mirror_takes_unlisted(taken, path, resolved, &unlisted, keep)
                }
                _ => Err(ProviderError::transient(format!(
                    "cannot delete remote directory {path}: {dir_error}"
                ))),
            },
        }
    }
}

impl Provider for FilesystemProvider {
    fn name(&self) -> &'static str {
        constants::provider::FILESYSTEM
    }

    fn capabilities(&self) -> ProviderCapabilities {
        let mut capabilities = ProviderCapabilities::FILESYSTEM;
        // Capability honesty: the native changes feed rides the
        // platform fs-watcher; on hosts where that is still a stub the
        // feed is unadvertised and the engine falls back to reconcile
        // enumeration. Manual feeds (tests) are host-independent.
        if matches!(self.feed_mode, FeedMode::Native)
            && !vapor_platform::fs_watch::native_watcher_available()
        {
            capabilities.supports_remote_changes_feed = false;
            capabilities.changes_feed_is_watched = false;
        }
        capabilities
    }

    fn content_hash_algorithm(&self) -> HashAlgorithm {
        HashAlgorithm::Sha256
    }

    fn ensure_cloud_root(&self, cloud_root: &str) -> Result<(), ProviderError> {
        let expanded = expand_cloud_directory(cloud_root)?;
        if let Err(error) = fs::create_dir_all(&expanded) {
            let message = format!(
                "cannot create filesystem cloud root {}: {error}. \
                 Set `cloudRoot` to a writable absolute path when \
                 `provider` is \"filesystem\"",
                expanded.display()
            );
            // The folder is not there, so no permission of it is the cause,
            // and the text names the path already.
            let above = deepest_existing_ancestor(&expanded);
            return Err(ProviderError::permanent(
                match fs_ops::Refusal::of_a_change(&error, &above) {
                    Some(refusal @ fs_ops::Refusal::Macos) => {
                        format!("{message}; {}", refusal.words())
                    }
                    _ => message,
                },
            ));
        }
        let canonical = vapor_shared::paths::canonicalize(&expanded).map_err(|error| {
            ProviderError::permanent(format!(
                "cannot canonicalize filesystem cloud root {}: {error}",
                expanded.display()
            ))
        })?;
        let found = marker_identity(&canonical).ok().flatten();
        self.hold_root(
            canonical,
            HeldIdentity {
                found,
                ..HeldIdentity::default()
            },
            None,
        );
        Ok(())
    }

    fn take_cloud_root(
        &self,
        cloud_root: &str,
        identity: Option<&str>,
    ) -> Result<Option<String>, ProviderError> {
        self.take_cloud_root_on(cloud_root, identity, &DiskNames::default())
    }

    fn take_cloud_root_on(
        &self,
        cloud_root: &str,
        identity: Option<&str>,
        names: &DiskNames,
    ) -> Result<Option<String>, ProviderError> {
        let expanded = expand_cloud_directory(cloud_root)?;
        let canonical = match vapor_shared::paths::canonicalize(&expanded) {
            Ok(canonical) if canonical.is_dir() => canonical,
            Ok(_) => {
                return Err(ProviderError::permanent(format!(
                    "filesystem cloud root {} is not a folder",
                    expanded.display()
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(ProviderError::not_found(format!(
                    "filesystem cloud root {} does not exist",
                    expanded.display()
                )));
            }
            Err(error) => {
                return Err(root_read_failure(
                    &error,
                    format!(
                        "cannot read filesystem cloud root {}: {error}",
                        expanded.display()
                    ),
                ));
            }
        };
        // The identity of the folder that is held, read in that folder:
        // the path could lead to another one by now.
        let found = marker_identity(&canonical)?;
        if identity.is_none_or(|identity| found.as_deref() == Some(identity)) {
            let names_now = taken_root::names_of(&canonical);
            if names.differs_from(&names_now) {
                return Err(ProviderError::cloud_root_unavailable(format!(
                    "the disk of the cloud root {} changed while Vapor took it",
                    expanded.display()
                )));
            }
            self.hold_root(
                canonical,
                HeldIdentity {
                    found: found.clone(),
                    given: identity.is_some(),
                    names: names_now.or(names.clone()),
                    ..HeldIdentity::default()
                },
                None,
            );
        }
        Ok(found)
    }

    fn same_cloud_place(&self, left: &str, right: &str) -> Result<bool, ProviderError> {
        let left = expand_cloud_directory(left)?;
        let right = expand_cloud_directory(right)?;
        if left == right {
            return Ok(true);
        }
        let (left_anchor, left_rest) = Self::place_of(&left)?;
        let (right_anchor, right_rest) = Self::place_of(&right)?;
        if left_anchor != right_anchor || left_rest.len() != right_rest.len() {
            return Ok(false);
        }
        // The folders below the deepest one that exists would be made
        // on its volume, and take the case rule of that volume.
        let folds = !left_rest.is_empty()
            && self.caps.case_sensitivity_at(&left_anchor) == CaseSensitivity::Insensitive;
        Ok(left_rest.iter().zip(&right_rest).all(|(left, right)| {
            match (left.to_str(), right.to_str()) {
                (Some(left), Some(right)) if folds => {
                    vapor_shared::paths::fold_name(left) == vapor_shared::paths::fold_name(right)
                }
                _ => left == right,
            }
        }))
    }

    fn move_object(
        &self,
        from: &RemotePath,
        to: &RemotePath,
        op_id: &str,
        folder_known: Option<&RemotePath>,
        seen: Option<&RemoteEntry>,
    ) -> Result<(), ProviderError> {
        self.of_the_taken_root(
            |taken| self.move_in(taken, from, to, op_id, folder_known, seen),
            |()| true,
        )
    }

    fn root_on_this_device(&self, cloud_root: &str) -> Result<Option<PathBuf>, ProviderError> {
        expand_cloud_directory(cloud_root).map(Some)
    }

    fn root_identity(&self, cloud_root: &str) -> Result<Option<String>, ProviderError> {
        let expanded = expand_cloud_directory(cloud_root)?;
        // The cloud folder can be a link, which `take_cloud_root` follows
        // too. A link whose target is gone is a folder that is missing.
        match fs::metadata(&expanded) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(ProviderError::permanent(format!(
                    "filesystem cloud root {} is not a directory",
                    expanded.display()
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(ProviderError::not_found(format!(
                    "filesystem cloud root {} is missing",
                    expanded.display()
                )));
            }
            Err(error) => {
                return Err(root_read_failure(
                    &error,
                    format!(
                        "cannot stat filesystem cloud root {}: {error}",
                        expanded.display()
                    ),
                ));
            }
        }
        marker_identity(&expanded)
    }

    fn adopt_root(
        &self,
        cloud_root: &str,
        device_id: &str,
    ) -> Result<Option<String>, ProviderError> {
        let expanded = expand_cloud_directory(cloud_root)?;
        crate::root_marker::adopt(&expanded, device_id, SystemTime::now())
            .map(|marker| Some(marker.root_id))
            .map_err(|error| {
                let message = format!(
                    "cannot write the root marker in {}: {error}",
                    expanded.display()
                );
                root_failure(&error, with_the_refusal(&expanded, &error, message))
            })
    }

    fn enumerate(&self, directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
        Ok(self.enumerate_with_unsyncable(directory)?.entries)
    }

    fn enumerate_with_unsyncable(
        &self,
        directory: &RemotePath,
    ) -> Result<crate::RemoteListing, ProviderError> {
        Ok(self.enumerate_with_left_out(directory)?.0)
    }

    fn enumerate_with_left_out(
        &self,
        directory: &RemotePath,
    ) -> Result<(crate::RemoteListing, LeftOut), ProviderError> {
        self.of_the_taken_root(
            |taken| -> Result<(crate::RemoteListing, LeftOut), ProviderError> {
                // The folder is on another volume than the cloud root. That is
                // an answer, not a failure and not an empty folder: what a
                // disk hides is still there.
                let left_out_itself = || {
                    (
                        crate::RemoteListing::default(),
                        LeftOut {
                            names: Vec::new(),
                            directory: true,
                            folds_names: false,
                        },
                    )
                };
                let Scope::Inside {
                    path: resolved,
                    root,
                } = self.scope_of(directory)?
                else {
                    return Ok(left_out_itself());
                };
                let listed = self.list_children(&taken.at(&root), directory, &resolved);
                // A disk that was mounted at the folder, or above it, while it
                // was listed: the listing found no folder, or a part of each
                // of two folders. Whatever it found says nothing.
                if let Scope::LeftOut(_) = self.scope_in(directory, root, false)? {
                    return Ok(left_out_itself());
                }
                listed
            },
            |_| false,
        )
    }

    fn files_waiting_for_writer(&self) -> Vec<RemotePath> {
        self.feed.files_waiting_for_writer()
    }

    fn leaves_out(&self, path: &RemotePath) -> bool {
        self.ensured_root()
            .is_some_and(|root| self.mount_over(&root, &path.resolve_under(&root)).is_some())
    }

    fn leaves_out_under(&self, folder: &RemotePath) -> LeftOutUnder {
        let Some(root) = self.ensured_root() else {
            return LeftOutUnder::Nothing;
        };
        // Asked before a folder is removed as a whole: the mounts of
        // this moment, never an older reading. A wrong "nothing"
        // removes the folder with what a disk keeps out of sync in it.
        let names = *self
            .root_names
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match self.mounts.mount_points() {
            Ok(points) if mounts::holds_a_mount(&points, &folder.resolve_under(&root), names) => {
                LeftOutUnder::Something
            }
            Ok(_) => LeftOutUnder::Nothing,
            Err(_) => LeftOutUnder::NotKnown,
        }
    }

    fn stat(&self, path: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
        self.of_the_taken_root(
            |_| -> Result<Option<RemoteEntry>, ProviderError> {
                let (resolved, root) = self.resolve_with_root(path)?;
                let entry = self.remote_entry_for(path, &resolved)?;
                if entry.is_none() {
                    self.still_in_scope(path, &root)?;
                }
                Ok(entry)
            },
            |_| false,
        )
    }

    fn make_folder(&self, path: &RemotePath) -> Result<(), ProviderError> {
        self.of_the_taken_root(
            |taken| -> Result<(), ProviderError> {
                let (resolved, root) = self.resolve_with_root(path)?;
                if let Some(taken) = Self::taken_name(&root, &resolved, path) {
                    return Err(ProviderError::name_taken(taken, path));
                }
                let made = (taken.at(&root).open())
                    .and_then(|open| make_folders_below(&open, None, &resolved));
                made.map_err(|error| {
                    ProviderError::transient(format!("cannot make the folder {path}: {error}"))
                })
            },
            |_| false,
        )
    }

    fn content_hash(&self, path: &RemotePath) -> Result<String, ProviderError> {
        self.of_the_taken_root(
            |taken| -> Result<String, ProviderError> {
                let (resolved, root) = self.resolve_with_root(path)?;
                let hashed = open_to_read(&taken.at(&root), &resolved, None)
                    .and_then(|file| hash_hex_of_open_file(file, HashAlgorithm::Sha256));
                match hashed {
                    Ok(hash) => Ok(hash),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        Err(is_open_elsewhere(path))
                    }
                    Err(error) if nothing_is_there(&error) => {
                        self.still_in_scope(path, &root)?;
                        Err(ProviderError::not_found(format!(
                            "remote file {path} does not exist"
                        )))
                    }
                    Err(error) => Err(ProviderError::transient(format!(
                        "cannot hash remote file {path}: {error}"
                    ))),
                }
            },
            |_| true,
        )
    }

    fn begin_upload(
        &self,
        request: UploadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        self.of_the_taken_root(
            |taken| -> Result<Box<dyn TransferSession>, ProviderError> {
                let (target, root) = self.resolve_with_root(&request.remote_path)?;
                #[cfg(test)]
                AFTER_THE_ROOT_IS_READ.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
                if let Some(taken) = Self::taken_name(&root, &target, &request.remote_path) {
                    // The folder holds this name, or one of the folders on the
                    // way to it, under another spelling. Writing here would
                    // replace that object, or land inside a folder that then
                    // does not answer for this path.
                    return Err(ProviderError::name_taken(taken, &request.remote_path));
                }
                // Before the look at the target: without its folder the target
                // looks gone, and that is no change of the target.
                let known_folder = request.folder_known.as_ref().map(|known| KnownFolder {
                    path: known.resolve_under(&root),
                    remote: known.clone(),
                });
                if let Some(refusal) = known_folder
                    .as_ref()
                    .and_then(|known| known.refusal(&request.remote_path))
                {
                    // A disk that covers the folder hides it.
                    self.still_in_scope(&request.remote_path, &root)?;
                    return Err(refusal);
                }
                let source = fs::File::open(&request.local_source)
                    .map_err(|error| ProviderError::upload_source(&request.local_source, &error))?;

                // The folder of the target, and the same folder under the root.
                let (folder, parent) = target
                    .parent()
                    .and_then(|folder| Some((folder, folder.strip_prefix(&root).ok()?)))
                    .map(|(folder, parent)| (folder.to_path_buf(), parent.to_path_buf()))
                    .ok_or_else(|| {
                        ProviderError::permanent(format!(
                            "upload target {} has no parent directory",
                            request.remote_path
                        ))
                    })?;
                let edge = self.volume_edge(&root);

                // Resolve the precondition into a phase. `HashEquals` opens the
                // target now (cheap) and defers the actual read to budgeted
                // `step()` slices; `Absent`/`None` stream immediately (the real
                // Absent guard is the no-clobber create at finalize).
                let (require_absent, hash_guard, phase) = match request.precondition {
                    RemotePrecondition::None => (false, None, UploadPhase::Streaming),
                    RemotePrecondition::Absent => {
                        // Asked before the bytes are sent: a claim of a
                        // device that stopped can stay for a day.
                        if claim::is_on_its_way(&taken.at(&root), &target) {
                            return Err(on_its_way(&request.remote_path));
                        }
                        if target.exists() && !name_is_free(&target).unwrap_or(false) {
                            return Err(ProviderError::precondition_failed(format!(
                                "upload target {} already exists",
                                request.remote_path
                            )));
                        }
                        (true, None, UploadPhase::Streaming)
                    }
                    // A file has no id here, so the engine names none. The content
                    // tells the file.
                    RemotePrecondition::HashEquals(expected)
                    | RemotePrecondition::SameObject {
                        content_hash: expected,
                        ..
                    } => {
                        // Through the open root, so a pipe that took the name
                        // does not hold the call.
                        let opened = taken
                            .at(&root)
                            .open()
                            .and_then(|open| open.open_file(&target));
                        let target_file = opened.map_err(|error| {
                            if error.kind() == io::ErrorKind::NotFound {
                                ProviderError::precondition_failed(format!(
                                    "upload target {} vanished while guarded by a hash precondition",
                                    request.remote_path
                                ))
                            } else {
                                ProviderError::transient(format!(
                                    "cannot open upload target {} to verify precondition: {error}",
                                    request.remote_path
                                ))
                            }
                        })?;
                        if target_file.metadata().is_ok_and(|is| !is.is_file()) {
                            return Err(ProviderError::precondition_failed(format!(
                                "upload target {} is no file any more",
                                request.remote_path
                            )));
                        }
                        let target_began_with = FileVersion::of(&target_file).map_err(|error| {
                            ProviderError::transient(format!(
                                "cannot read the size of upload target {}: {error}",
                                request.remote_path
                            ))
                        })?;
                        (
                            false,
                            Some(HashGuard {
                                expected,
                                verified_size_mtime: None,
                                verified_node: target_file
                                    .metadata()
                                    .ok()
                                    .and_then(|metadata| file_node(&metadata)),
                            }),
                            UploadPhase::VerifyingHash {
                                began_with: target_began_with,
                                target: target_file,
                                hasher: Sha256::new(),
                                verified: 0,
                            },
                        )
                    }
                };

                let began_with = FileVersion::of(&source).map_err(|error| {
                    ProviderError::transient(format!(
                        "cannot read the size of upload source {}: {error}",
                        request.local_source.display()
                    ))
                })?;
                // After the checks that read no content: an upload whose source
                // is gone, or whose path must be free and is not, takes no room
                // from the trash. The hash of a target that must hold a version
                // is compared in the steps, after the take. When it differs,
                // the engine still sends this version, as a conflict copy of the
                // same size; the take is lost only when another device sent the
                // same bytes.
                let room = self.make_room_for(&root, began_with.len, &request.remote_path)?;

                // The temp file comes last: a call that fails before it leaves
                // nothing. It is made through the open folders, each on the
                // volume of the root, so a disk that is mounted on the way never
                // gets it. A full volume can refuse it before the first byte is
                // written: that is the cloud being full too.
                #[cfg(test)]
                BEFORE_THE_FOLDERS_ARE_MADE
                    .with(|hook| hook.borrow_mut().take().map(|hook| hook()));
                // The bytes go to the nearest folder that is there. The rest of
                // the way is made at the commit.
                let must_be_there = (known_folder.as_ref())
                    .map_or(root.as_path(), |known| known.path.as_path());
                let near = folder
                    .ancestors()
                    .find(|place| *place == must_be_there || !nothing_is_at(place))
                    .unwrap_or(&root);
                let missing = folder.strip_prefix(near).unwrap_or(&parent).to_path_buf();
                let near = near.strip_prefix(&root).unwrap_or(Path::new("")).to_path_buf();
                let staging = fs_ops::FolderOnOneVolume::open_or_make_below(
                    &root,
                    &near,
                    Path::new(""),
                )
                .map_err(|error| {
                    // The known folder went after the look above.
                    if error.kind() == io::ErrorKind::NotFound
                        && let Some(refusal) = known_folder
                            .as_ref()
                            .and_then(|known| known.refusal(&request.remote_path))
                    {
                        return self
                            .still_in_scope(&request.remote_path, &root)
                            .err()
                            .unwrap_or(refusal);
                    }
                    (fs_ops::is_on_another_volume(&error))
                        .then(|| self.still_in_scope(&request.remote_path, &root).err())
                        .flatten()
                        .unwrap_or_else(|| no_way_to(&request.remote_path, &error))
                })?;
                let temp_name = temp_file_name(&request.op_id);
                if !missing.as_os_str().is_empty() {
                    // A disk that refuses these folders, for a name that it does
                    // not take or a right that the user does not have, says so
                    // before the bytes are sent. No feed reports the hidden name.
                    let way = Path::new(&format!("{temp_name}{WAY_SUFFIX}")).join(&missing);
                    let mut way = fs_ops::FolderOnOneVolume::open_or_make_below(&root, &near, &way)
                        .map_err(|error| no_way_to(&request.remote_path, &error))?;
                    // One that stays is taken out with old staged files.
                    let _ = way.remove_made_folders();
                }
                let temp = match staging.create_file(temp_name.as_ref()) {
                    Ok(temp) => temp,
                    Err(error) => {
                        return Err(upload_write_error(&request.remote_path, "create", &error));
                    }
                };
                // A disk that was mounted over the folder since the look above
                // would get the upload at the commit. The temp file goes, under
                // the disk, and the upload waits for the disk to leave.
                if let Err(refusal) = self.still_in_scope(&request.remote_path, &root) {
                    drop(temp);
                    let _ = staging.remove_file(temp_name.as_ref());
                    return Err(refusal);
                }
                Ok(Box::new(FilesystemUploadSession {
                    source,
                    temp: Some(temp),
                    temp_path: root.join(&near).join(&temp_name),
                    staging,
                    near,
                    missing,
                    made: Vec::new(),
                    known_folder,
                    target,
                    remote_path: request.remote_path,
                    op_id: request.op_id,
                    require_absent,
                    hash_guard,
                    phase,
                    edge,
                    caps: self.caps.clone(),
                    tags: self.tags.clone(),
                    hasher: Sha256::new(),
                    bytes_total: 0,
                    began_with,
                    planned_hash: request.planned_hash,
                    room,
                    root: taken.at(&root),
                    looks: self.looks.clone(),
                    finished: false,
                }))
            },
            |_| false,
        )
    }

    fn begin_download(
        &self,
        request: DownloadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        self.of_the_taken_root(|taken| self.download_from(taken, request), |_| true)
    }

    fn delete(
        &self,
        path: &RemotePath,
        _op_id: &str,
        seen: Option<&RemoteEntry>,
    ) -> Result<DeleteOutcome, ProviderError> {
        let outcome = self.of_the_taken_root(
            |taken| self.delete_in(taken, path, seen),
            |outcome| *outcome == DeleteOutcome::Removed,
        )?;
        if outcome == DeleteOutcome::Removed {
            self.looks.note_own(path, None);
        }
        Ok(outcome)
    }

    fn rename_objects(
        &self,
        folder: &RemotePath,
        names: &[crate::NewName],
        go_on: &dyn Fn() -> bool,
    ) -> Result<Vec<crate::Renamed>, ProviderError> {
        self.of_the_taken_root(
            |taken| self.give_new_names(taken, folder, names, go_on),
            |_| true,
        )
    }

    fn remove_unlisted(
        &self,
        folder: &RemotePath,
        objects: &[crate::UnlistedObject],
        go_on: &dyn Fn() -> bool,
    ) -> Result<crate::UnlistedRemoval, ProviderError> {
        self.of_the_taken_root(
            |taken| -> Result<crate::UnlistedRemoval, ProviderError> {
                let (resolved, root) = self.resolve_with_root(folder)?;
                let mut removal = crate::UnlistedRemoval::default();
                let present = match self.unlisted_in(&root, folder, &resolved) {
                    Ok(present) => present,
                    Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                        // With the folder gone, each object is gone from it too.
                        removal.gone = objects.to_vec();
                        return Ok(removal);
                    }
                    Err(error) => return Err(error),
                };
                let keep = self
                    .deleted_retention
                    .lock()
                    .expect("filesystem provider retention mutex poisoned")
                    .is_some();
                for (at, named) in objects.iter().enumerate() {
                    if !go_on() {
                        removal.not_reached = objects[at..].to_vec();
                        break;
                    }
                    // The key is the bytes of the name, so an object under
                    // another name is not found here, and neither is one that
                    // a listing shows now: it syncs, or it is gone, and nothing
                    // here removes it.
                    let Some(found) = present.iter().find(|found| found.object.id == named.id)
                    else {
                        removal.gone.push(named.clone());
                        continue;
                    };
                    if found.object != *named {
                        removal.changed.push(found.object.clone());
                        continue;
                    }
                    match self.take_named_out(&taken.at(&root), folder, &found.place, named, keep) {
                        Ok(Taken::Removed) => removal.removed.push(named.clone()),
                        Ok(Taken::Changed(now)) => removal.changed.push(now),
                        Ok(Taken::Gone) => removal.gone.push(named.clone()),
                        Ok(Taken::Refused(why)) => removal.refused.push((named.clone(), why)),
                        Err(error) => {
                            return Err(ProviderError::transient(format!(
                                "cannot take {} out of the cloud folder: {error}",
                                found.place.to_string_lossy()
                            )));
                        }
                    }
                }
                Ok(removal)
            },
            |_| false,
        )
    }

    fn poll_changes(
        &self,
        cursor: Option<&str>,
        max_changes: usize,
    ) -> Result<ChangesPoll, ProviderError> {
        self.of_the_taken_root(
            |taken| -> Result<ChangesPoll, ProviderError> {
                let root = self.canonical_root()?;
                // The poll also ends the deletions that a stop left open, which
                // moves objects of the root.
                let taken = taken.at(&root);
                taken.look()?;
                self.feed
                    .watch_root(&root, self.feed_mode == FeedMode::Native)?;
                self.settle_deletion_checks(&taken);
                // It logs what stays there until the next start, and the poll goes
                // on. For a root that is away it is still due at the next poll.
                let _ =
                    self.sweep_comparing(&root, |_| false, deletions::NextSweep::AtTheNextStart);
                let edge = self.volume_edge(&root);
                if cursor.is_some() && self.looks_are_due() && taken.is_on_a_share() {
                    self.look_around(&taken, &edge);
                }
                self.feed
                    .poll_within(&root, &self.tags, &edge, cursor, max_changes)
            },
            |_| false,
        )
    }

    fn set_under_load(&self, under_load: bool) {
        self.looks.set_slow(under_load);
    }

    fn set_deleted_retention(&self, retention: Option<std::time::Duration>) {
        *self
            .deleted_retention
            .lock()
            .expect("filesystem provider retention mutex poisoned") = retention;
    }

    /// Removes the days of the trash of the cloud root that are past
    /// the retention, but not a day that holds a disk
    /// ([`cloud_trash::TrashEdge`]), and only while the provider holds
    /// the folder at the path of the root
    /// ([`Self::holds_the_root_it_took`]): a folder that took the place
    /// of the root keeps its trash, and so does a root that the
    /// provider took with no identity. One day at a time, under the
    /// lock of the takes, so a take waits for the removal of one day at
    /// most. The marker is
    /// read again under the lock before each day; a folder that takes
    /// the path between that read and the removal of the day loses that
    /// day. Best effort: a day that cannot be removed is tried again at
    /// the next purge.
    fn purge_trash(&self, now: SystemTime) -> usize {
        let Some(retention) = *self
            .deleted_retention
            .lock()
            .expect("filesystem provider retention mutex poisoned")
        else {
            return 0;
        };
        let Ok(root) = self.canonical_root() else {
            return 0;
        };
        let mut removed = 0;
        for day in days_past_the_retention(&root, retention, now) {
            let _purge = self.trash_room.one_at_a_time();
            if !self.holds_the_root_it_took(&root) {
                break;
            }
            if self
                .trash_edge(&root)
                .is_some_and(|edge| edge.remove_day(&edge.trash().join(&day)))
            {
                removed += 1;
            }
        }
        removed
    }

    fn take_trash_gifts(&self) -> Vec<TrashGift> {
        self.trash_room.take_gifts()
    }

    fn take_follow_up_changes(&self) -> Vec<FollowUpChange> {
        crate::deletion_checks::lock(&self.deletions).take_changes()
    }

    fn resume_follow_ups(&self, records: Vec<String>) -> Vec<String> {
        let mut checks = crate::deletion_checks::lock(&self.deletions);
        records
            .into_iter()
            .filter_map(|record| checks.resume(record).err())
            .collect()
    }
}

/// The trash of the cloud root at `root`: `<root>/.vapor/cloud-trash`.
/// `.vapor` is an internal name, so no listing and no feed shows it.
pub fn cloud_trash_root(root: &Path) -> PathBuf {
    root.join(constants::filtering::INTERNAL_IGNORE_DIRECTORY_NAMES[0])
        .join(constants::provider::CLOUD_TRASH_DIRECTORY)
}

/// The trash of the cloud root at `root`, when `.vapor` and the trash
/// in it are folders and no link, as they were at this look: a removal
/// in the trash never leaves the cloud folder through a link there.
fn trash_folder(root: &Path) -> Option<PathBuf> {
    look_at_trash_folder(root).ok().flatten()
}

/// [`trash_folder`], with the error of a look that the system refused.
fn look_at_trash_folder(root: &Path) -> io::Result<Option<PathBuf>> {
    let trash = cloud_trash_root(root);
    for folder in trash.parent().into_iter().chain([trash.as_path()]) {
        match fs::symlink_metadata(folder) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(Some(trash))
}

/// Puts `source` at `destination` in the trash and replaces nothing.
/// The error is `NotFound` only when `source` is gone: the caller
/// reads that as a file that was already deleted.
/// `rename` is the way that the name asks for.
fn place_in_trash(
    root: &OpenRoot,
    source: &Path,
    destination: &Path,
    rename: impl FnOnce(&OpenRoot, &Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let placed = destination
        .parent()
        .map_or(Ok(()), |folder| root.make_folders(folder))
        // A rename, and never a copy: the trash is on the volume of
        // the cloud root. A file on another volume is on a disk that
        // was mounted inside the cloud folder after the scope check,
        // and such a file is not removed.
        .and_then(|()| rename(root, source, destination));
    match placed {
        // Only an answer says that the object is gone, never a look that
        // fails.
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && !root.holds(source).is_ok_and(|holds| !holds) =>
        {
            Err(no_place_in_trash(&error))
        }
        placed => placed,
    }
}

fn no_place_in_trash(error: &io::Error) -> io::Error {
    io::Error::other(format!(
        "the trash of the cloud folder cannot take the file: {error}"
    ))
}

/// `bytes` as lowercase hex: the key of an object that only its name
/// names, whatever bytes the name has.
/// An object of a cloud folder that no listing shows, as a look at
/// the folder found it.
struct FoundUnlisted {
    place: PathBuf,
    object: crate::UnlistedObject,
    /// A disk is mounted in the object, which is a folder, or the
    /// mounts could not be read.
    holds_a_disk: bool,
}

/// What became of one object that a `remove` answer named.
enum Taken {
    /// In the trash of the cloud folder, or removed for good.
    Removed,
    /// Not the object named, back at its name, as it is now.
    Changed(crate::UnlistedObject),
    /// Gone from its name before the rename.
    Gone,
    /// Still at its name: the volume does not let it go, or a disk is
    /// mounted in it.
    Refused(String),
}

/// The object `name` whose metadata is `metadata`, as a deletion names
/// an object that no listing shows: the key is the bytes of the name.
fn unlisted_object(name: &std::ffi::OsStr, metadata: &fs::Metadata) -> crate::UnlistedObject {
    crate::UnlistedObject {
        id: hex_of(name.as_encoded_bytes()),
        name: name.to_string_lossy().into_owned(),
        modified_at_ms: modified_at_ms(metadata),
        size: metadata.is_file().then_some(metadata.len()),
        folder: metadata.is_dir(),
    }
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// When the object of `metadata` last changed, in milliseconds since
/// the epoch; 0 when the system gives no time.
fn modified_at_ms(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_millis() as u64)
}

/// Removes the folders of the trash that held `taken`, or were made to
/// hold it, and hold nothing now, up to the cloud root. A folder that
/// holds something stays. The folders nearest to `taken` can be missing:
/// a path that is too long stops before they are made.
fn remove_empty_trash_folders(root: &Path, taken: &Path) {
    let mut folder = taken
        .ancestors()
        .skip(1)
        .find(|folder| fs::symlink_metadata(folder).is_ok());
    while let Some(current) = folder.filter(|folder| *folder != root && folder.starts_with(root)) {
        if fs_ops::remove_empty_folder(current).is_err() {
            return;
        }
        folder = current.parent();
    }
}

/// Whether the object that has the name `path` now is another one than `seen`,
/// the one that the caller read before. A folder is told by its id. A file has
/// none: its size and its modification time tell it, as everywhere else. An error
/// is no answer.
fn is_another_than(seen: &RemoteEntry, path: &Path) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    if seen.kind == RemoteEntryKind::File {
        return Ok(!metadata.is_file()
            || metadata.len() != seen.size_bytes
            || metadata.modified().ok() != Some(seen.modified_at));
    }
    match (&seen.id, FolderIds::on_the_volume_of(path).of(&metadata)) {
        _ if !metadata.is_dir() => Ok(true),
        // The caller read no id, so there is nothing to compare with.
        (None, _) => Ok(false),
        (Some(seen), Some(now)) => Ok(*seen != now),
        (Some(_), None) => Err(io::Error::other(
            "the volume does not say which folder it is",
        )),
    }
}

/// The number of the file at `path`, on a volume that keeps it under another
/// name. `None` for a folder too: its id tells it.
fn number_of_the_file_at(path: &Path) -> Option<u64> {
    let metadata = fs::symlink_metadata(path).ok()?;
    (metadata.is_file() && fs_ops::volume_tells_folders_apart(path))
        .then(|| fs_ops::number_of_a_file(&metadata))?
}

/// Whether the file at `taken` in the trash of `cloud` is the file that
/// `seen` describes: the size and the modification time that the caller
/// read, which is the comparison the engine makes everywhere else.
fn holds_what_was_seen(cloud: &TakenRoot, taken: &Path, seen: &RemoteEntry) -> bool {
    is_what_was_seen(cloud, taken, seen).unwrap_or(false)
}

/// [`holds_what_was_seen`], with the error of a look that failed.
fn is_what_was_seen(cloud: &TakenRoot, taken: &Path, seen: &RemoteEntry) -> io::Result<bool> {
    let (_, metadata) = cloud.open()?.look_at_file(taken)?;
    Ok(metadata.is_file()
        && seen.kind == RemoteEntryKind::File
        && metadata.len() == seen.size_bytes
        && metadata.modified().ok() == Some(seen.modified_at))
}

/// The name of the day folder for `at`, in UTC: `2026-11-29`. The
/// names sort as the days do.
fn cloud_trash_day(at: SystemTime) -> String {
    let day = vapor_platform::time::utc_time(at);
    format!("{:04}-{:02}-{:02}", day.year, day.month, day.day)
}

/// The day folders of the trash of the cloud root at `root` whose day
/// ended more than `retention` before `now`, oldest first. A folder
/// that is no day of this trash is not one, and neither is a day after
/// `now`: a wall clock that went back says nothing about the age of
/// what is in it.
fn days_past_the_retention(
    root: &Path,
    retention: std::time::Duration,
    now: SystemTime,
) -> Vec<String> {
    // The oldest day that may still hold a file inside the retention.
    let Some(oldest_kept) = now.checked_sub(retention).map(cloud_trash_day) else {
        return Vec::new();
    };
    let Some(Ok(days)) = trash_folder(root).map(fs::read_dir) else {
        return Vec::new();
    };
    let mut days: Vec<String> = days
        .flatten()
        .filter_map(|day| day.file_name().to_str().map(str::to_string))
        .filter(|name| is_a_trash_day(name) && *name < oldest_kept)
        .collect();
    days.sort();
    days
}

/// Removes each day folder of the trash whose day ended more than
/// `retention` before `now` ([`days_past_the_retention`]), except a day
/// that holds a disk ([`cloud_trash::TrashEdge`]). Returns how many days
/// went.
fn purge_cloud_trash(
    root: &Path,
    edge: &cloud_trash::TrashEdge,
    retention: std::time::Duration,
    now: SystemTime,
) -> usize {
    days_past_the_retention(root, retention, now)
        .iter()
        .filter(|day| {
            trash_folder(root).as_deref() == Some(edge.trash())
                && edge.remove_day(&edge.trash().join(day))
        })
        .count()
}

/// Whether `name` is the name of a day folder of the trash:
/// `2026-11-29`.
fn is_a_trash_day(name: &str) -> bool {
    name.len() == 10
        && name.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// Removes Vapor's internal files (staging temps, op-id side-files)
/// directly inside `directory` and nothing else. Used before deleting
/// a directory the engine believes is empty.
/// The stored path when the cloud folder holds the entry `resolved`
/// names under another spelling. A cloud keeps `Report.txt` and
/// `report.txt` apart, and the engine relies on that: a folder on a
/// volume that folds names must not answer for a spelling it does not
/// store.
fn stored_under_another_spelling(resolved: &Path) -> Option<PathBuf> {
    match vapor_shared::paths::stored_spelling(resolved) {
        vapor_shared::paths::StoredSpelling::Other(stored) => Some(stored),
        _ => None,
    }
}

/// [`stored_under_another_spelling`] for a caller that takes the entry for
/// gone then. On a share the system can remember a spelling that another
/// device changed, so a listing of the folder decides.
fn is_stored_otherwise(resolved: &Path) -> io::Result<bool> {
    let Some(stored) = stored_under_another_spelling(resolved) else {
        return Ok(false);
    };
    let mut folder = PathBuf::new();
    for (wanted, stored) in resolved.components().zip(stored.components()) {
        if wanted != stored && claim::lists(&folder, wanted.as_os_str())? != Some(true) {
            return Ok(true);
        }
        folder.push(wanted);
    }
    Ok(false)
}

/// The walk of [`FilesystemProvider::holds_only_mount_points`]. It
/// removes nothing. A file of Vapor's own bookkeeping in a folder on
/// the way does not count: no listing shows it, and the folder stays
/// in any case.
fn holds_only_what_is_beyond(edge: &VolumeEdge, directory: &Path) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    let mut on_the_way = 0usize;
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let path = entry.path();
        // The mounts first: a mount point whose volume does not answer
        // is still a mount point.
        if edge.mount_at_or_above(&path).is_none() {
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                return false;
            };
            if !edge.entry_is_beyond(&path, &metadata) {
                if metadata.is_file()
                    && entry
                        .file_name()
                        .to_str()
                        .is_some_and(is_internal_file_name)
                {
                    continue;
                }
                if !metadata.is_dir() || !holds_only_what_is_beyond(edge, &path) {
                    return false;
                }
            }
        }
        on_the_way += 1;
    }
    on_the_way > 0
}

fn reap_internal_files(root: &OpenRoot, directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_internal_file_name(name) {
            continue;
        }
        if entry.path().is_file() {
            let _ = root.remove_file(&entry.path());
        } else if name.ends_with(WAY_SUFFIX) && entry.file_type().is_ok_and(|is| is.is_dir()) {
            remove_empty_folders(root, &entry.path());
        }
    }
}

/// Removes the folder at `path` with the folders in it, as long as they hold nothing else.
/// A link counts as something else.
fn remove_empty_folders(root: &OpenRoot, path: &Path) {
    for entry in fs::read_dir(path).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|is| is.is_dir()) {
            remove_empty_folders(root, &entry.path());
        }
    }
    let _ = root.remove_folder(path);
}

/// The end of the hidden name under which an upload asks the disk for its new folders.
const WAY_SUFFIX: &str = ".way";

pub(crate) fn temp_file_name(op_id: &str) -> String {
    let sanitized: String = op_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{}{sanitized}", constants::provider::TEMP_FILE_PREFIX)
}

/// Expands and validates the configured cloud directory for the
/// filesystem provider (reinterpretation): `~`-prefixed values
/// expand against the home directory; everything else must already be
/// absolute.
pub(crate) fn expand_cloud_directory(raw: &str) -> Result<PathBuf, ProviderError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProviderError::permanent(
            "cloudRoot is empty; the filesystem provider needs an absolute local path",
        ));
    }
    if trimmed == "~" || trimmed.starts_with("~/") {
        let home = vapor_shared::runtime_paths::home_directory().ok_or_else(|| {
            ProviderError::permanent("cannot expand ~ in cloudRoot: no home directory resolved")
        })?;
        return Ok(match trimmed.strip_prefix("~/") {
            Some(suffix) => home.join(suffix),
            None => home,
        });
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err(ProviderError::permanent(format!(
            "cloudRoot {trimmed} must be an absolute path when `provider` is \"filesystem\""
        )));
    }
    Ok(path)
}

/// Best-effort POSIX-mode carry-over from an open source handle onto a
/// staged file. The handle's metadata stays readable even after the
/// source path is renamed away mid-transfer. Mode is metadata, not
/// content: a failure here must never fail the transfer (the bytes are
/// correct), so it only logs. No-op where the platform has no POSIX
/// modes.
#[cfg(unix)]
fn copy_permissions_from_handle(source: &fs::File, staged: &Path) {
    match source.metadata() {
        Ok(metadata) => {
            if let Err(error) = fs::set_permissions(staged, metadata.permissions()) {
                let fields = [
                    ("path", staged.display().to_string()),
                    ("error", error.to_string()),
                ];
                if error.kind() == io::ErrorKind::NotFound {
                    // The staging file's directory was removed underneath
                    // the transfer (a concurrent remote delete); the
                    // commit that follows fails and the intent retries
                    // against fresh remote state. Nothing to act on here.
                    crate::logging::debug(
                        "Staged transfer payload vanished before its permissions could be set",
                        &fields,
                    );
                } else {
                    crate::logging::warning(
                        "Could not carry file permissions onto the staged transfer payload",
                        &fields,
                    );
                }
            }
        }
        Err(error) => {
            crate::logging::warning(
                "Could not read source file permissions for the staged transfer payload",
                &[
                    ("path", staged.display().to_string()),
                    ("error", error.to_string()),
                ],
            );
        }
    }
}

#[cfg(not(unix))]
fn copy_permissions_from_handle(_source: &fs::File, _staged: &Path) {}

/// A scope-resolution failure has two very different causes: a genuinely
/// out-of-scope path (permanent, never retry) and the cloud sync root
/// itself having vanished under a running daemon (deleted, unmounted).
/// In the latter case the deepest-existing ancestor of *every* legal
/// path resolves through the root's parent, so the escape check fires
/// for paths that are perfectly in scope. Report that as the
/// self-healing `CloudRootUnavailable` so the engine blocks admission
/// and re-ensures the root instead of spinning on a permanent error.
fn classify_scope_failure(root: &Path, message: String) -> ProviderError {
    if !root.is_dir() {
        return ProviderError::cloud_root_unavailable(format!(
            "cloud root {} no longer exists ({message})",
            root.display()
        ));
    }
    ProviderError::permanent(message)
}

/// What it means that `remote` resolves through `anchor`, which is not in
/// `root`. `written` is the same place as the path spells it. When that is a
/// folder above the root, nothing of the path was there a moment ago, not even
/// the root: a share did not answer, and the next look can find it. When it is in
/// the root, a link there leads out, wherever it leads to.
fn outside_the_root(
    root: &Path,
    remote: &RemotePath,
    written: &Path,
    anchor: &Path,
) -> ProviderError {
    if !written.starts_with(root) && root.is_dir() {
        return ProviderError::transient(format!(
            "the cloud sync root did not answer while {remote} was looked for"
        ));
    }
    classify_scope_failure(
        root,
        format!(
            "remote path {remote} escapes the cloud sync root (resolves through {})",
            anchor.display()
        ),
    )
}

/// The deepest ancestor of `path` that exists, as `path` spells it, and its
/// canonical form.
/// One look finds that ancestor and a second one canonicalizes it. An
/// entry that goes between the two (another writer of the cloud folder
/// removed it, or a rename that changes only its spelling is under
/// way, which a volume may carry out in two steps) is looked for
/// again, a few times.
fn canonical_existing_ancestor(
    path: &Path,
    canonicalize: &dyn Fn(&Path) -> io::Result<PathBuf>,
) -> io::Result<(PathBuf, PathBuf)> {
    const LOOKS: usize = 4;
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for _ in 0..LOOKS {
        let written = deepest_existing_ancestor(path);
        match canonicalize(&written) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => last = error,
            outcome => return outcome.map(|canonical| (written, canonical)),
        }
    }
    Err(last)
}

/// What a failed look for the anchor of `remote` means. An entry that
/// kept going away while it was looked for changed under the daemon:
/// the next attempt finds what is there then. A refused look is asked
/// again too: Windows refuses each one at an entry that is removed while a
/// program has it open. It can also last until someone acts: the tries get
/// rare then, and the file shows as blocked. Anything else cannot be placed
/// inside the root, which is permanent, unless the root itself is gone.
fn scope_lookup_failure(root: &Path, remote: &RemotePath, error: &io::Error) -> ProviderError {
    let message = format!("cannot resolve {remote} under the cloud sync root: {error}");
    if root.is_dir() {
        if error.kind() == io::ErrorKind::PermissionDenied {
            return ProviderError::transient(message).lasting();
        }
        if error.kind() == io::ErrorKind::NotFound || ends_by_itself(error) {
            return ProviderError::transient(message);
        }
    }
    classify_scope_failure(root, message)
}

/// The identity that the root marker in `folder` holds, if it holds one.
fn marker_identity(folder: &Path) -> Result<Option<String>, ProviderError> {
    crate::root_marker::read_marker(folder)
        .map(|marker| marker.map(|marker| marker.root_id))
        .map_err(|error| {
            root_read_failure(
                &error,
                format!(
                    "cannot read the root marker in {}: {error}",
                    folder.display()
                ),
            )
        })
}

/// A failed look at the cloud root. It is tried again in every case. A
/// disk or a share that does not answer for now can end by itself; any
/// other failure (a refused permission, a file where a folder of the
/// path should be, a volume that is read-only or full) stays until
/// someone acts on it.
pub(crate) fn root_failure(error: &io::Error, message: String) -> ProviderError {
    let failure = ProviderError::transient(message);
    if ends_by_itself(error) {
        failure
    } else {
        failure.lasting()
    }
}

/// `message` of a change in `folder`, with what a person can do when the system
/// does not let Vapor read the folder either. One that can be listed has
/// another cause: a lock, or no right to write in it or to enter it.
fn with_the_refusal(folder: &Path, error: &io::Error, message: String) -> String {
    let refusal = (error.kind() == io::ErrorKind::PermissionDenied)
        .then(|| fs_ops::Refusal::of_a_list(folder))
        .flatten();
    match refusal {
        Some(refusal) => format!("{message}; {}", refusal.words()),
        None => message,
    }
}

/// [`root_failure`] of a read, with what a person can do about a refusal.
pub(crate) fn root_read_failure(error: &io::Error, message: String) -> ProviderError {
    root_failure(
        error,
        match fs_ops::Refusal::of_a_read(error) {
            Some(refusal) => format!("{message}; {}", refusal.words()),
            None => message,
        },
    )
}

/// Whether `error` is one of a disk or a share that is busy or does not
/// answer for now. A disk that is mounted inside a folder has the kind of
/// a busy one too, and it can stay.
fn ends_by_itself(error: &io::Error) -> bool {
    !fs_ops::is_on_another_volume(error)
        && matches!(
            error.kind(),
            io::ErrorKind::TimedOut
                | io::ErrorKind::Interrupted
                | io::ErrorKind::WouldBlock
                | io::ErrorKind::ResourceBusy
                | io::ErrorKind::StaleNetworkFileHandle
                | io::ErrorKind::NetworkDown
                | io::ErrorKind::NetworkUnreachable
                | io::ErrorKind::HostUnreachable
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::NotConnected
        )
}

/// `path` with each link on the way replaced by what it leads to, also
/// a link whose target is missing (a disk that is not mounted), and with
/// no `.` or `..`. A `..` below the folders that exist takes the name
/// before it away, as the making of the folders would.
fn without_links(path: &Path) -> io::Result<PathBuf> {
    // A loop of links ends here, as it ends for the system.
    const MOST_LINKS: usize = 40;
    let mut unlinked = PathBuf::new();
    let mut parts: Vec<PathBuf> = path
        .components()
        .rev()
        .map(|part| PathBuf::from(part.as_os_str()))
        .collect();
    let mut links = 0;
    while let Some(part) = parts.pop() {
        match part.components().next() {
            Some(std::path::Component::CurDir) | None => {}
            Some(std::path::Component::ParentDir) => {
                unlinked.pop();
            }
            Some(_) => {
                unlinked.push(&part);
                if fs::symlink_metadata(&unlinked).is_ok_and(|metadata| metadata.is_symlink()) {
                    links += 1;
                    if links > MOST_LINKS {
                        return Err(io::Error::other("too many links on the way"));
                    }
                    let target = fs::read_link(&unlinked)?;
                    unlinked.pop();
                    parts.extend(
                        target
                            .components()
                            .rev()
                            .map(|part| PathBuf::from(part.as_os_str())),
                    );
                }
            }
        }
    }
    Ok(unlinked)
}

fn deepest_existing_ancestor(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    while !current.exists() {
        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => return current,
        }
    }
    current
}

/// What a call answers for a path inside the root that is on another
/// volume. With a mount point inside the root on the way to it
/// (`mount`), the path is on a disk that can leave: transient. With
/// none, nothing says that the other device can leave (a subvolume, a
/// list of mounts that could not be read), and the call is refused for
/// good.
fn refusal_for_another_volume(remote: &RemotePath, mount: Option<&Path>) -> ProviderError {
    match mount {
        Some(mount) => ProviderError::transient(format!(
            "remote path {remote} is on a disk that is mounted inside the cloud folder (at {}); \
             it does not sync while the disk is there",
            mount.display()
        )),
        None => ProviderError::permanent(format!(
            "remote path {remote} crosses onto a different device; \
             the filesystem provider refuses device crossings"
        )),
    }
}

/// Whether `anchor`, a path inside the root that exists, is on another
/// device than the root. A host that has no device to compare says no.
fn on_another_device(root: &Path, anchor: &Path) -> Result<bool, ProviderError> {
    let root_volume = fs::metadata(root).map_err(|error| {
        ProviderError::transient(format!("cannot stat cloud sync root: {error}"))
    })?;
    let anchor_volume = fs::metadata(anchor).map_err(|error| {
        ProviderError::transient(format!("cannot stat {}: {error}", anchor.display()))
    })?;
    Ok(
        match (
            fs_ops::volume_of_metadata(&root_volume),
            fs_ops::volume_of_metadata(&anchor_volume),
        ) {
            (Some(root), Some(anchor)) => root != anchor,
            _ => false,
        },
    )
}

/// The metadata of the entry at `resolved`, with no link followed.
/// `None` when no object answers for exactly this spelling of the
/// path: it is gone, the folder stores the name under another spelling,
/// or the name waits for a file that a device puts there ([`claim`]).
fn entry_metadata(
    remote: &RemotePath,
    resolved: &Path,
) -> Result<Option<fs::Metadata>, ProviderError> {
    let found = is_stored_otherwise(resolved).and_then(|is_stored_otherwise| {
        if is_stored_otherwise {
            return Err(io::ErrorKind::NotFound.into());
        }
        claim::metadata_at(resolved)
    });
    match found {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if nothing_is_there(&error) => Ok(None),
        Err(error) => Err(ProviderError::transient(format!(
            "cannot stat remote path {remote}: {error}"
        ))),
    }
}

/// A HashEquals guard: the expected content hash plus the (size, mtime)
/// of the target observed at the end of the budgeted verification pass,
/// so `finalize` can cheaply re-stat immediately before the rename and
/// refuse the write if the target moved under us in the interim.
struct HashGuard {
    expected: String,
    verified_size_mtime: Option<(u64, SystemTime)>,
    /// Which file the verification read. A writer that replaces the
    /// target puts another file under the name, with a size and a time
    /// that may be the same.
    verified_node: Option<FileNode>,
}

/// The identity of a file on its volume, where the host has one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileNode {
    device: u64,
    inode: u64,
}

#[cfg(unix)]
fn file_node(metadata: &fs::Metadata) -> Option<FileNode> {
    use std::os::unix::fs::MetadataExt;
    Some(FileNode {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

#[cfg(not(unix))]
fn file_node(_metadata: &fs::Metadata) -> Option<FileNode> {
    None
}

/// Upload proceeds in two phases so a `HashEquals` precondition never
/// stalls the tick loop: the old remote copy is hashed in budgeted
/// chunks across `step()` calls before any payload is streamed.
enum UploadPhase {
    /// Reading the existing target to verify a `HashEquals` precondition:
    /// the version it had when the upload began, and no more.
    VerifyingHash {
        target: fs::File,
        hasher: Sha256,
        began_with: FileVersion,
        verified: u64,
    },
    /// Streaming the source payload into the temp file.
    Streaming,
}

struct FilesystemUploadSession {
    source: fs::File,
    temp: Option<fs::File>,
    temp_path: PathBuf,
    /// The folder of the temp file, held open since the file was made.
    staging: fs_ops::FolderOnOneVolume,
    /// The same folder, from the root: the nearest one to the target that
    /// was there.
    near: PathBuf,
    /// The folders from there to the target.
    missing: PathBuf,
    /// These folders, from the top, once the commit opened or made them.
    made: Vec<fs_ops::FolderOnOneVolume>,
    /// The folder that must stay at its path while the upload runs.
    known_folder: Option<KnownFolder>,
    target: PathBuf,
    remote_path: RemotePath,
    op_id: String,
    /// `Absent` requires an atomic no-clobber create; `HashEquals` carries
    /// its guard here; `None` is absent.
    require_absent: bool,
    hash_guard: Option<HashGuard>,
    phase: UploadPhase,
    /// Where the volume of the cloud root ends, to ask again before
    /// the commit.
    edge: VolumeEdge,
    caps: Arc<dyn FilesystemCapabilities>,
    tags: OpIdTagStore,
    hasher: Sha256,
    bytes_total: u64,
    /// The source as the upload began: the version it sends.
    began_with: FileVersion,
    /// What the file held when the engine planned the upload. The
    /// upload commits only bytes with this hash.
    planned_hash: crate::PlannedHash,
    /// The room on the volume that the upload holds until it ends: the
    /// bytes that it still has to write.
    room: trash_room::RoomClaim,
    root: TakenRoot,
    looks: Arc<looks::Looks>,
    finished: bool,
}

/// The folder of [`UploadRequest::folder_known`] in a cloud folder.
struct KnownFolder {
    path: PathBuf,
    remote: RemotePath,
}

impl KnownFolder {
    /// The refusal of a write to `remote` when nothing is at the path of
    /// the folder. A folder that cannot be looked at is not gone.
    fn refusal(&self, remote: &RemotePath) -> Option<ProviderError> {
        nothing_is_at(&self.path).then(|| ProviderError::folder_gone(&self.remote, remote))
    }
}

/// Opens the file at `path` to read its content.
///
/// On SMB the open can show a file that is not at the name any more, for some
/// seconds after this device had it open. Its content would count as the one
/// of the new file, and the new one would never come down. So the version
/// that was opened needs a proof:
///
/// - It is `told`, the version that the rounds of looks hold for the file.
///   What the server has besides is news to the next round.
/// - A look says that the file has the name.
/// - Another device has the file open to write and the look is refused. An
///   office program does that for as long as a document is open. Then the
///   listing of the folder says it.
///
/// The error is [`io::ErrorKind::WouldBlock`] when the file with the name is
/// another one. That ends when the system closes the old one.
fn open_to_read(taken: &TakenRoot, path: &Path, told: Option<FileVersion>) -> io::Result<fs::File> {
    if holds_no_object(path) {
        return Err(io::ErrorKind::NotFound.into());
    }
    let open = taken.open()?;
    let file = claim::no_claim(open.open_file(path)?)?;
    #[cfg(test)]
    AFTER_THE_FILE_IS_OPEN.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
    let is = file.metadata()?;
    let version = FileVersion::of_metadata(&is);
    if !is.is_file() || told == Some(version) || !taken_root::is_on_a_share(&file) {
        return Ok(file);
    }
    let there = match open.look_at_file(path) {
        Ok((_, there)) => FileVersion::of_metadata(&there),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            open.listed(path).map_err(|_| error)?
        }
        Err(error) => return Err(error),
    };
    if there == version {
        Ok(file)
    } else {
        Err(io::ErrorKind::WouldBlock.into())
    }
}

/// The refusal of a write to `path` while another device puts a file there.
/// The write waits, with no try spent.
fn on_its_way(path: &RemotePath) -> ProviderError {
    ProviderError::new(
        vapor_shared::ProviderErrorKind::SourceChanged,
        format!("another device puts a file at {path} in the cloud folder at this moment"),
    )
}

/// The refusal of a transfer of the file at `path` while another device has
/// it open to write, or right after it put another file there. The transfer
/// waits, with no try spent.
fn is_open_elsewhere(path: &RemotePath) -> ProviderError {
    ProviderError::new(
        vapor_shared::ProviderErrorKind::SourceChanged,
        format!("another device has {path} open in the cloud folder, or changes it at this moment"),
    )
}

/// Whether nothing has the name `path`: a claim of it says nothing yet. A
/// look that fails is an error, and never a free name.
fn name_is_free(path: &Path) -> io::Result<bool> {
    match claim::metadata_at(path) {
        Ok(_) => Ok(false),
        Err(error) if nothing_is_there(&error) => Ok(true),
        Err(error) => Err(error),
    }
}

/// Whether a look at `path` says that nothing has the name. A file on
/// the way to it is another case: the path names no folder that went.
fn nothing_is_at(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// Makes the folders that are missing on the way to `directory`, and
/// with `known`, a folder above it, only the ones below that folder.
fn make_folders_below(open: &OpenRoot, known: Option<&Path>, directory: &Path) -> io::Result<()> {
    let Some((known, below)) =
        known.and_then(|known| Some((known, directory.strip_prefix(known).ok()?)))
    else {
        return open.make_folders(directory);
    };
    let mut folder = known.to_path_buf();
    if !open.is_folder(&folder) {
        return Err(io::Error::from(io::ErrorKind::NotADirectory));
    }
    for name in below.components() {
        folder.push(name);
        match open.make_folder(&folder) {
            Err(error) if !open.is_folder(&folder) => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// The size and the modification time of a file: what tells one
/// version of it from the next. A transfer moves the version it began
/// with, and lands nothing when the file is another version at its end.
/// Bytes read from a file that a program writes at the same time can
/// be old and new mixed, a version that never was on any device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FileVersion {
    pub(crate) len: u64,
    pub(crate) modified: Option<SystemTime>,
}

impl FileVersion {
    fn of(file: &fs::File) -> io::Result<Self> {
        Ok(Self::of_metadata(&file.metadata()?))
    }

    pub(crate) fn of_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
        }
    }
}

/// The failure of a transfer whose file changed while it was read. It
/// is routine: the file is sent again when it stays the same.
fn changed_while_read(path: &str, side: &str) -> ProviderError {
    crate::logging::info(
        "A transfer landed nothing: its file changed while it was read",
        &[("path", path.to_string()), ("side", side.to_string())],
    );
    ProviderError::new(
        vapor_shared::ProviderErrorKind::SourceChanged,
        format!("{path} changed {side} while it was read; it is sent again when it stays the same"),
    )
}

/// The failure of an upload whose bytes are not the bytes that the
/// engine planned to send: the file was saved again after its hash was
/// read. It is routine, as a change during the read is.
fn not_the_planned_bytes(path: &str) -> ProviderError {
    crate::logging::info(
        "An upload landed nothing: its file changed after the upload was planned",
        &[("path", path.to_string())],
    );
    ProviderError::new(
        vapor_shared::ProviderErrorKind::SourceChanged,
        format!(
            "{path} changed on this device after its upload was planned; it is sent again when it stays the same"
        ),
    )
}

/// A failed write of an upload's temp file. A volume with no room left,
/// or a quota of the user that is used up, is the cloud being full: the
/// upload waits for space, it does not burn its retries.
fn upload_write_error(remote_path: &RemotePath, action: &str, error: &io::Error) -> ProviderError {
    if crate::has_no_room(error) {
        return cloud_full(remote_path);
    }
    ProviderError::transient(format!(
        "cannot {action} temp file for {remote_path}: {error}"
    ))
}

/// A folder on the way to `remote_path` could not be opened or made.
fn no_way_to(remote_path: &RemotePath, error: &io::Error) -> ProviderError {
    if fs_ops::is_on_another_volume(error) {
        return ProviderError::transient(format!(
            "a folder on the way to {remote_path} is on another volume; the upload waits"
        ));
    }
    if crate::has_no_room(error) {
        return upload_write_error(remote_path, "create", error);
    }
    ProviderError::transient(format!(
        "cannot create remote parent directory for {remote_path}: {error}"
    ))
}

/// The staged file could not get the name `remote_path`. That can take room too: for the
/// entry in the folder, or for the claim of the name on a share.
fn no_place_at(remote_path: &RemotePath, error: &io::Error) -> ProviderError {
    if crate::has_no_room(error) {
        return cloud_full(remote_path);
    }
    ProviderError::transient(format!(
        "cannot move upload into place at {remote_path}: {error}"
    ))
}

/// The cloud folder has no room for an upload to `remote_path`.
fn cloud_full(remote_path: &RemotePath) -> ProviderError {
    ProviderError::storage_full(format!(
        "the cloud folder has no room for {remote_path}: its volume is full, or your quota there is used up; free space or empty the trash of the cloud folder, then uploads resume"
    ))
}

impl FilesystemUploadSession {
    /// Removes the temp file and the folders that were made for it, and
    /// ends the session. A folder that holds anything else stays. A
    /// second call, and a call after `finished` is set, removes nothing:
    /// after the commit the temp name can hold the file of another
    /// writer. The file goes through the folder that was opened when it
    /// was made, and the folders through the ones that were opened when
    /// they were. So a disk that was mounted on the way to it since
    /// neither hides what the upload left nor loses a file of its own,
    /// which a removal by path does.
    fn remove_staged_file(&mut self) {
        self.temp.take();
        if self.finished {
            return;
        }
        self.finished = true;
        if let Some(name) = self.temp_path.file_name() {
            let _ = self.staging.remove_file(name);
        }
        for made in self.made.iter_mut().rev() {
            let _ = made.remove_made_folders();
        }
    }

    /// Makes what is missing of the way to the target. An upload that ends before this
    /// leaves no trace. A folder that comes and goes would be one: the watcher of each
    /// device reports it, and this one would read it as a removal by another device and
    /// send its files again at once. So with no room the folders stay, and the next try
    /// goes into them.
    fn make_the_way(&mut self) -> Result<(), ProviderError> {
        if self.missing.as_os_str().is_empty() {
            return Ok(());
        }
        let root = self.root.path().to_path_buf();
        // Another device can have made the folder under another spelling. The look comes
        // before the folders are made: HFS+ stores an accent in another form than it was
        // asked for, and a folder of this upload would look like the one of another device.
        if let Some(taken) = FilesystemProvider::taken_name(&root, &self.target, &self.remote_path)
        {
            return Err(ProviderError::name_taken(taken, &self.remote_path));
        }
        // The staged file is in the folder that was found at the begin. Another folder can
        // have the path by now, also the one of the cloud root, and none is made in it.
        if nothing_is_at(&self.temp_path) {
            return Err(ProviderError::transient(format!(
                "the folder for {} left its place while the file was sent",
                self.remote_path
            )));
        }
        #[cfg(test)]
        BEFORE_THE_FOLDERS_ARE_MADE.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
        let mut at = self.near.clone();
        for name in self.missing.clone().components() {
            #[cfg(test)]
            let refused = NO_ROOM_FOR.get() == name.as_os_str().to_str();
            #[cfg(not(test))]
            let refused = false;
            let made = if refused {
                Err(io::ErrorKind::StorageFull.into())
            } else {
                fs_ops::FolderOnOneVolume::open_or_make_below(&root, &at, Path::new(&name))
            };
            self.made
                .push(made.map_err(|error| no_way_to(&self.remote_path, &error))?);
            at.push(name);
        }
        Ok(())
    }

    /// With no room the folders of the way stay ([`Self::make_the_way`]).
    fn as_no_room_asks(&mut self, error: ProviderError) -> ProviderError {
        if error.kind == vapor_shared::ProviderErrorKind::StorageFull {
            self.made.clear();
        }
        error
    }

    /// Commits the staged file, whose bytes have the hash `sent`.
    fn finalize(&mut self, sent: String) -> Result<TransferOutcome, ProviderError> {
        let temp = self.temp.take().expect("finalize called with live temp");
        vapor_platform::fs_ops::make_durable(&temp)
            .map_err(|error| upload_write_error(&self.remote_path, "sync", &error))?;
        drop(temp);

        // A disk that was mounted over the folder while the bytes were
        // sent hides the target and the temp file. The target then
        // looks gone, which is no conflict, and a commit would write
        // to the disk. Nothing on the disk is touched: the temp file
        // goes through the open folder, under the disk, and the upload
        // fails as one that can be tried again. The next plan finds its
        // path out of sync.
        if self.edge.path_is_beyond_now(&self.target) {
            self.remove_staged_file();
            return Err(ProviderError::transient(format!(
                "a disk was mounted over the folder of {} while it was sent; \
                 it does not sync while the disk is there",
                self.remote_path
            )));
        }

        // Tag the temp file first so the rename lands a fully-tagged
        // object; fall back to a target-side side-file when the
        // filesystem cannot hold an xattr.
        let needs_side_file = self
            .caps
            .write_tag(
                &self.temp_path,
                constants::provider::OP_ID_XATTR_NAME,
                &self.op_id,
            )
            .is_err();

        // Re-check the HashEquals guard immediately before committing:
        // the name must still hold the file that was verified, with the
        // size and the time it had. A full re-hash here would bring back
        // the unbounded read this session exists to avoid. A writer that
        // lands after this check is caught by the commit itself, which
        // exchanges the two files.
        if let Some(guard) = &self.hash_guard {
            let current = fs::metadata(&self.target).ok();
            let same_file = current.as_ref().is_some_and(|metadata| {
                guard.verified_node.is_none() || file_node(metadata) == guard.verified_node
            });
            let current =
                current.and_then(|metadata| Some((metadata.len(), metadata.modified().ok()?)));
            if !same_file || current != guard.verified_size_mtime {
                self.remove_staged_file();
                return Err(ProviderError::precondition_failed(format!(
                    "upload target {} changed after its hash was verified",
                    self.remote_path
                )));
            }
        }

        // Carry the source file's permissions onto the object landing
        // at the target (executable bits especially): the temp was
        // created with the process umask, and losing the mode turns a
        // 0755 script into a 0644 file on the other replica.
        copy_permissions_from_handle(&self.source, &self.temp_path);

        if let Err(refusal) = self.make_the_way() {
            let refusal = self.as_no_room_asks(refusal);
            self.remove_staged_file();
            return Err(refusal);
        }

        // Every write that can fail happens before the rename. An object
        // that lands must land tagged: a tag written after the commit
        // can fail on a full disk, and the retry then finds the bytes
        // already there, so the untagged object comes back through the
        // changes feed as another writer's edit.
        let replaced_tag = if needs_side_file {
            // Unlike the commit, this write needs nothing of the root that
            // was taken: it would go over a tag file of another folder.
            if let Err(another_root) = self.root.look() {
                self.remove_staged_file();
                return Err(another_root);
            }
            // A file that landed at the new name during the transfer has
            // its own tag file, which the write below would go over.
            let taken = self
                .require_absent
                .then(|| name_is_free(&self.target))
                .and_then(|free| match free {
                    Ok(true) => None,
                    Ok(false) => Some(self.name_is_taken()),
                    Err(error) => Some(ProviderError::transient(format!(
                        "cannot look at upload target {}: {error}",
                        self.remote_path
                    ))),
                });
            if let Some(refusal) = taken {
                self.remove_staged_file();
                return Err(refusal);
            }
            #[cfg(test)]
            let refused = NO_ROOM_FOR.get() == Some("the tag");
            #[cfg(not(test))]
            let refused = false;
            let written = if refused {
                Err(io::ErrorKind::StorageFull.into())
            } else {
                self.tags.write_side_file(&self.target, &self.op_id)
            };
            match written {
                Ok(replaced) => Some(replaced),
                Err(error) => {
                    let refusal = if crate::has_no_room(&error) {
                        cloud_full(&self.remote_path)
                    } else {
                        ProviderError::transient(format!(
                            "cannot record the op-id tag for {}: {error}",
                            self.remote_path
                        ))
                    };
                    let refusal = self.as_no_room_asks(refusal);
                    self.remove_staged_file();
                    return Err(refusal);
                }
            }
        } else {
            None
        };
        // The rename keeps the time, and the name can lead to another folder
        // after it.
        let modified_at = current_size_mtime(&self.temp_path).map(|(_, mtime)| mtime);
        let ids = FolderIds::on_the_volume_of(&self.temp_path);
        let above = ids.above(self.root.path(), &self.remote_path);
        if let Err(error) = self.commit() {
            if let Some(replaced) = replaced_tag {
                let _ = self
                    .tags
                    .undo_side_file(&self.target, &self.op_id, replaced);
            }
            return Err(self.as_no_room_asks(error));
        }

        self.finished = true;
        self.looks.note_own(
            &self.remote_path,
            Some(looks::Entry::File(FileVersion {
                len: self.bytes_total,
                modified: modified_at,
            })),
        );
        Ok(TransferOutcome {
            bytes_total: self.bytes_total,
            content_hash: sent,
            remote_modified_at: modified_at,
            remote_id: None,
            folder_ids: folder_ids::that_stayed(
                above,
                &ids.above(self.root.path(), &self.remote_path),
            ),
            left_its_name: false,
        })
    }

    /// Move the staged temp into place. `Absent` uses an atomic
    /// no-clobber *rename* so a concurrent writer that lands the target
    /// between the check and here is not silently overwritten.
    /// `HashEquals` exchanges the temp with the target, so the file it
    /// replaces is in its hands: when that is not the file the guard
    /// verified, another writer came in between, and its version stays
    /// as a copy. `None` renames unconditionally.
    /// The no-clobber commit must be a rename, never a hard-link +
    /// unlink pair: FSEvents tracks file events by node, and a link-
    /// created target stays bound to the deleted temp name: every
    /// later external edit or deletion of the uploaded file would then
    /// be invisible to the changes feed (observed live as a cloud-side
    /// `rm` that never propagated).
    fn commit(&mut self) -> Result<(), ProviderError> {
        if self.require_absent {
            #[cfg(test)]
            let refused = NO_ROOM_FOR.get() == Some("the name");
            #[cfg(not(test))]
            let refused = false;
            let moved = if refused {
                Err(io::ErrorKind::StorageFull.into())
            } else {
                (self.root.open())
                    .and_then(|open| open.rename_to_a_free_name(&self.temp_path, &self.target))
            };
            match moved {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::ResourceBusy => {
                    Err(on_its_way(&self.remote_path))
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    let _ = fs::remove_file(&self.temp_path);
                    Err(self.name_is_taken())
                }
                Err(error) => Err(no_place_at(&self.remote_path, &error)),
            }
        } else if self
            .hash_guard
            .as_ref()
            .is_some_and(|guard| guard.verified_node.is_some())
        {
            self.commit_over_verified()
        } else {
            self.rename_into_place()
        }
    }

    fn name_is_taken(&self) -> ProviderError {
        ProviderError::precondition_failed(format!(
            "upload target {} was created by another writer during the transfer",
            self.remote_path
        ))
    }

    fn rename_into_place(&self) -> Result<(), ProviderError> {
        fs::rename(&self.temp_path, &self.target)
            .map_err(|error| no_place_at(&self.remote_path, &error))
    }

    /// The commit over the file that the guard verified, on a volume with no
    /// exchange of two files. The look is the last step before the rename,
    /// and on a share it asks the server. What another writer puts there
    /// between the two is replaced: one round trip on a share.
    fn rename_over_the_verified_file(&mut self) -> Result<(), ProviderError> {
        let guard = self
            .hash_guard
            .as_ref()
            .expect("the caller checked the guard");
        #[cfg(test)]
        BEFORE_THE_LAST_LOOK.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
        let there = self
            .root
            .open()
            .and_then(|open| open.look_at_file(&self.target))
            .map(|(_, metadata)| metadata);
        match there {
            Ok(there)
                if file_node(&there) == guard.verified_node
                    && there.modified().ok().map(|at| (there.len(), at))
                        == guard.verified_size_mtime =>
            {
                self.rename_into_place()
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                Err(is_open_elsewhere(&self.remote_path))
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(ProviderError::transient(
                format!("cannot look at upload target {}: {error}", self.remote_path),
            )),
            _ => {
                let _ = fs::remove_file(&self.temp_path);
                Err(ProviderError::precondition_failed(format!(
                    "upload target {} changed at the moment of the commit; keeping both",
                    self.remote_path
                )))
            }
        }
    }

    fn commit_over_verified(&mut self) -> Result<(), ProviderError> {
        let guard = self
            .hash_guard
            .as_ref()
            .expect("the caller checked the guard");
        let swap = vapor_platform::fs_ops::atomic_swap;
        #[cfg(test)]
        let swap = |a: &Path, b: &Path| {
            if taken_root::ON_A_SHARE.get() == Some(true) {
                return Err(io::ErrorKind::Unsupported.into());
            }
            if NO_ROOM_FOR.get() == Some("the name") {
                return Err(io::ErrorKind::StorageFull.into());
            }
            swap(a, b)
        };
        match exchange_into_place(
            &self.temp_path,
            &self.target,
            guard,
            self.caps.as_ref(),
            swap,
        ) {
            Ok(None) => Ok(()),
            Ok(Some(copy)) => {
                crate::logging::warning(
                    "An upload replaced a version another writer had just put in the cloud; kept that version as a copy",
                    &[
                        ("path", self.remote_path.to_string()),
                        ("copy", copy.display().to_string()),
                    ],
                );
                Ok(())
            }
            Err(ExchangeError::NoExchange) => self.rename_over_the_verified_file(),
            Err(ExchangeError::TargetGone) => {
                let _ = fs::remove_file(&self.temp_path);
                Err(ProviderError::precondition_failed(format!(
                    "upload target {} was deleted during the transfer; keeping both",
                    self.remote_path
                )))
            }
            Err(ExchangeError::Commit(error)) => Err(no_place_at(&self.remote_path, &error)),
            Err(ExchangeError::LostTheRace) => {
                // The two files are back as they were: the other
                // writer's version under the name, this upload under
                // the temp name.
                let _ = fs::remove_file(&self.temp_path);
                Err(ProviderError::precondition_failed(format!(
                    "upload target {} changed at the moment of the commit; keeping both",
                    self.remote_path
                )))
            }
            Err(ExchangeError::Kept { error, left_at }) => {
                // The upload is in place, and the version it replaced
                // is a file that nothing may remove: the temp name is
                // not this session's to clean up any more.
                self.finished = true;
                crate::logging::error(
                    "An upload replaced a version another writer had just put in the cloud, and that version could not be given the name of a copy",
                    &[
                        ("path", self.remote_path.to_string()),
                        ("left_at", left_at.display().to_string()),
                        ("error", error.to_string()),
                    ],
                );
                Ok(())
            }
        }
    }

    /// One budgeted read of the existing target during hash verification.
    /// Returns `true` once the target reaches EOF (verification complete).
    fn verify_step(&mut self, max_bytes: u64) -> Result<(u64, bool), ProviderError> {
        let UploadPhase::VerifyingHash {
            target,
            hasher,
            began_with,
            verified,
        } = &mut self.phase
        else {
            unreachable!("verify_step called outside the verification phase");
        };
        // No more than the version the guard was planned against: a
        // target that another program writes on would otherwise keep the
        // check reading for as long as it grows.
        let mut remaining = max_bytes.max(1).min(began_with.len - *verified);
        let mut buffer = vec![0_u8; 64 * 1024];
        let mut consumed = 0_u64;
        while remaining > 0 {
            let chunk = buffer.len().min(remaining as usize);
            let read = target.read(&mut buffer[..chunk]).map_err(|error| {
                ProviderError::transient(format!(
                    "cannot read upload target {} to verify precondition: {error}",
                    self.remote_path
                ))
            })?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            *verified += read as u64;
            consumed += read as u64;
            remaining -= read as u64;
        }
        if *verified < began_with.len && remaining > 0 {
            // Shorter than when the upload began: it changed.
            return Err(ProviderError::precondition_failed(format!(
                "upload target {} changed since planning",
                self.remote_path
            )));
        }
        if *verified < began_with.len {
            return Ok((consumed, false));
        }
        let current = hex_encode(&std::mem::take(hasher).finalize());
        let guard = self
            .hash_guard
            .as_mut()
            .expect("verification phase implies a hash guard");
        if current != guard.expected || FileVersion::of(target).ok() != Some(*began_with) {
            return Err(ProviderError::precondition_failed(format!(
                "upload target {} changed since planning",
                self.remote_path
            )));
        }
        // The size and the time of the version that was read.
        guard.verified_size_mtime = began_with
            .modified
            .map(|modified| (began_with.len, modified));
        Ok((consumed, true))
    }
}

/// Why a guarded overwrite did not land as an exchange.
enum ExchangeError {
    /// The host or the volume has no exchange of two files.
    NoExchange,
    /// Nothing is under the target's name any more.
    TargetGone,
    /// The exchange itself failed; the target is untouched.
    Commit(io::Error),
    /// The file under the name was not the verified one and could not
    /// be kept as a copy, so the exchange was undone: the name holds
    /// that file again, and the temp name holds the upload.
    LostTheRace,
    /// The upload is in place. The file it replaced could not be given
    /// the name of a copy, and the exchange could not be undone: that
    /// file is at `left_at`, under a name that no cleanup removes.
    Kept { error: io::Error, left_at: PathBuf },
}

/// The commit of a guarded overwrite. The check of the guard and a
/// rename are two steps, and another writer can land between them. The
/// exchange closes that: whatever was under the name at the moment of
/// the commit is under the temp name afterwards, and it is removed only
/// when it is the file the guard verified. Any other file is a version
/// nobody compared: it stays next to the target as a conflict copy,
/// whose path is the answer.
fn exchange_into_place(
    temp_path: &Path,
    target: &Path,
    guard: &HashGuard,
    caps: &dyn FilesystemCapabilities,
    swap: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<Option<PathBuf>, ExchangeError> {
    let upload = fs::symlink_metadata(temp_path)
        .ok()
        .and_then(|metadata| file_node(&metadata));
    match swap(temp_path, target) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {
            return Err(ExchangeError::NoExchange);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(ExchangeError::TargetGone);
        }
        Err(error) => return Err(ExchangeError::Commit(error)),
    }
    if nothing_is_at(temp_path) {
        // The upload is in place. Something removed the replaced file, or
        // the volume said that it knows the call and made a plain rename.
        // Nobody can compare that file any more.
        crate::logging::warning(
            "The version that an upload replaced was gone before Vapor could compare it; when another writer had just put it there, it is lost",
            &[("path", target.display().to_string())],
        );
        return Ok(None);
    }
    let replaced = temp_path;
    let is_the_verified_file = fs::symlink_metadata(replaced).ok().is_some_and(|metadata| {
        file_node(&metadata) == guard.verified_node
            && metadata
                .modified()
                .ok()
                .map(|modified| (metadata.len(), modified))
                == guard.verified_size_mtime
    });
    if is_the_verified_file {
        let _ = fs::remove_file(replaced);
        return Ok(None);
    }
    // A volume with an exchange has the safe rename too.
    let keep = |replaced: &Path| {
        keep_replaced_version(replaced, target, caps, fs_ops::atomic_noclobber_rename)
    };
    let error = match keep(replaced) {
        Ok(copy) => return Ok(Some(copy)),
        Err(error) => error,
    };
    // The version must not stay under a temp name: the session removes
    // that name when it ends, and the sweep of stale temp files removes
    // it later. Undo the exchange, so that the version is under the
    // name again and the upload loses the race in the usual way.
    if swap(temp_path, target).is_ok() {
        let holds_the_upload = fs::symlink_metadata(temp_path)
            .ok()
            .is_some_and(|metadata| upload.is_some() && file_node(&metadata) == upload);
        if holds_the_upload {
            return Err(ExchangeError::LostTheRace);
        }
        // A third writer landed between the two exchanges, and its
        // file is under the temp name now. It is kept like the first.
        if let Ok(copy) = keep(temp_path) {
            return Ok(Some(copy));
        }
    }
    // Last resort: a name outside the temp prefix, so that no cleanup
    // takes the file and the next scan syncs it as a file.
    let left_at = target.with_file_name(format!(
        "replaced-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|age| age.as_nanos())
            .unwrap_or(0)
    ));
    match fs::rename(temp_path, &left_at) {
        Ok(()) => Err(ExchangeError::Kept { error, left_at }),
        Err(_) => Err(ExchangeError::Kept {
            error,
            left_at: temp_path.to_path_buf(),
        }),
    }
}

/// Gives the file at `replaced` the name of a conflict copy of
/// `target`, next to it. The copy is nobody's upload: it carries no
/// op-id.
fn keep_replaced_version(
    replaced: &Path,
    target: &Path,
    caps: &dyn FilesystemCapabilities,
    rename_to_a_free_name: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let _ = caps.remove_tag(replaced, constants::provider::OP_ID_XATTR_NAME);
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let replaced_at_ms = fs::symlink_metadata(replaced)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|age| age.as_millis() as u64)
        .unwrap_or(0);
    let mut sequence = None;
    loop {
        let copy = target.with_file_name(copy_name_that_fits(&name, replaced_at_ms, sequence));
        match rename_to_a_free_name(replaced, &copy) {
            Ok(()) => return Ok(copy),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                sequence = Some(sequence.map_or(2, |sequence| sequence + 1));
            }
            Err(error) => return Err(error),
        }
    }
}

/// The longest name that the volumes of the shipping systems take.
const MAX_FILE_NAME_BYTES: usize = 255;

/// The name of the copy of a replaced version of `name`. A copy name is
/// longer than the name it comes from, and a file name has a limit:
/// the stem is cut, at a character, by what the copy name has too
/// much. The copy of such a name no longer says which file it belongs
/// to, and it is still a file that syncs.
fn copy_name_that_fits(name: &str, replaced_at_ms: u64, sequence: Option<u64>) -> String {
    let build = |name: &str| {
        vapor_shared::conflict::copy_name(
            name,
            constants::conflict::REPLACED_VERSION,
            replaced_at_ms,
            sequence,
        )
    };
    let full = build(name);
    let Some(excess) = full
        .len()
        .checked_sub(MAX_FILE_NAME_BYTES)
        .filter(|n| *n > 0)
    else {
        return full;
    };
    let (stem, extension) = stem_and_extension(name);
    let mut keep = stem.len().saturating_sub(excess);
    while keep > 0 && !stem.is_char_boundary(keep) {
        keep -= 1;
    }
    build(&format!("{}{extension}", &stem[..keep]))
}

/// The two parts of `name`, the dot with the second one. What follows the
/// last dot of a sentence is no extension: a cut of the stem would make no
/// room there.
fn stem_and_extension(name: &str) -> (&str, &str) {
    const LONGEST_EXTENSION: usize = 32;
    match name.rfind('.') {
        Some(at) if at > 0 && name.len() - at <= LONGEST_EXTENSION => name.split_at(at),
        _ => (name, ""),
    }
}

/// The target's (size, mtime) if it can be stat'd, for the pre-commit
/// TOCTOU re-check. `None` (e.g. the file vanished) is itself a change.
fn current_size_mtime(path: &Path) -> Option<(u64, SystemTime)> {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

impl TransferSession for FilesystemUploadSession {
    fn remaining_bytes(&self) -> Option<u64> {
        // The check of the old remote copy reads a file of another size.
        if matches!(self.phase, UploadPhase::VerifyingHash { .. }) {
            return None;
        }
        Some(self.began_with.len.saturating_sub(self.bytes_total).max(1))
    }

    fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
        debug_assert!(!self.finished, "step called after completion");
        // A folder that got another name takes the staged file with it.
        // One look for each step ends the upload soon, and the look
        // after a failure says why the commit found no name.
        let refusal = self.refusal_without_its_folder();
        let outcome = match refusal {
            Some(refusal) => Err(refusal),
            None => self
                .send(max_bytes)
                .map_err(|error| self.refusal_without_its_folder().unwrap_or(error)),
        };
        // The staged file is in the root that was taken, so a commit in
        // another folder finds no source and lands nothing. What the
        // failure says is about that folder then: a target that is gone
        // or changed there is no conflict.
        let outcome = outcome.map_err(|error| self.root.look().err().unwrap_or(error));
        if outcome
            .as_ref()
            .is_err_and(|error| error.kind == vapor_shared::ProviderErrorKind::FolderGone)
        {
            self.abort();
        }
        outcome
    }

    fn abort(&mut self) {
        self.room.left(0);
        self.remove_staged_file();
    }
}

impl FilesystemUploadSession {
    /// The refusal of the rest of the upload when its known folder left
    /// its path. A cloud root that is away, and a disk that covers the
    /// folder, hide the folder too: the commit has the answer for them.
    fn refusal_without_its_folder(&self) -> Option<ProviderError> {
        self.known_folder
            .as_ref()
            .and_then(|known| known.refusal(&self.remote_path))
            .filter(|_| self.edge.root.is_dir() && !self.edge.path_is_beyond_now(&self.target))
    }

    /// One budgeted part of the work of the upload.
    fn send(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
        // Phase 1: verify the HashEquals precondition by reading the old
        // remote copy in budgeted slices, so overwriting a multi-GB file
        // never holds the tick thread for one unbounded hash.
        if matches!(self.phase, UploadPhase::VerifyingHash { .. }) {
            let (bytes, done) = self.verify_step(max_bytes)?;
            if done {
                self.phase = UploadPhase::Streaming;
            }
            return Ok(TransferStep::Progressed {
                bytes_transferred: bytes,
            });
        }

        // No more than the version the upload began with: a file that
        // grows faster than it is read would otherwise never end.
        let mut remaining = max_bytes.min(self.began_with.len.saturating_sub(self.bytes_total));
        let mut buffer = vec![0_u8; 64 * 1024];
        let mut transferred = 0_u64;

        while remaining > 0 {
            let chunk = buffer.len().min(remaining as usize);
            let read = self.source.read(&mut buffer[..chunk]).map_err(|error| {
                ProviderError::transient(format!(
                    "cannot read upload source for {}: {error}",
                    self.remote_path
                ))
            })?;
            if read == 0 {
                // Shorter than when the upload began.
                return Err(changed_while_read(
                    self.remote_path.as_str(),
                    "on this device",
                ));
            }
            let temp = self.temp.as_mut().expect("temp lives until finalize");
            temp.write_all(&buffer[..read])
                .map_err(|error| upload_write_error(&self.remote_path, "write", &error))?;
            self.hasher.update(&buffer[..read]);
            self.bytes_total += read as u64;
            self.room
                .left(self.began_with.len.saturating_sub(self.bytes_total));
            transferred += read as u64;
            remaining -= read as u64;
        }
        if self.bytes_total < self.began_with.len {
            return Ok(TransferStep::Progressed {
                bytes_transferred: transferred,
            });
        }
        if FileVersion::of(&self.source).ok() != Some(self.began_with) {
            return Err(changed_while_read(
                self.remote_path.as_str(),
                "on this device",
            ));
        }
        // The bytes in the staged file are the bytes that were read, one
        // time. They go into place only when they are what the engine
        // planned to send: a save between the plan and this read has
        // the size and the time that the upload began with, and only
        // its hash tells it apart.
        let sent = hex_encode(&std::mem::take(&mut self.hasher).finalize());
        if !self.planned_hash.is(&sent) {
            self.abort();
            return Err(not_the_planned_bytes(self.remote_path.as_str()));
        }
        let outcome = self.finalize(sent)?;
        Ok(TransferStep::Completed(outcome))
    }
}

impl Drop for FilesystemUploadSession {
    fn drop(&mut self) {
        self.remove_staged_file();
    }
}

struct FilesystemDownloadSession {
    source: fs::File,
    destination: Option<fs::File>,
    destination_path: PathBuf,
    remote_path: RemotePath,
    hasher: Sha256,
    bytes_total: u64,
    /// The remote file as the download began: the version it fetches.
    began_with: FileVersion,
    /// The folders that held the file when it was opened, with their ids.
    folder_ids: Vec<(RemotePath, String)>,
    /// Told when the file changed while it was read, so its report
    /// comes when the engine tries the download again.
    feed: Arc<feed::ChangesFeed>,
    root: TakenRoot,
    finished: bool,
}

impl FilesystemDownloadSession {
    fn changed_while_read(&self) -> ProviderError {
        self.feed.note_refusal(&self.remote_path);
        changed_while_read(self.remote_path.as_str(), "in the cloud folder")
    }

    /// Ends the download of a whole version: the remote file must still
    /// be that version, or the payload is no version at all.
    fn finish(&mut self) -> Result<TransferStep, ProviderError> {
        if FileVersion::of(&self.source).ok() != Some(self.began_with) {
            return Err(self.changed_while_read());
        }
        let destination = self
            .destination
            .take()
            .expect("destination lives until completion");
        vapor_platform::fs_ops::make_durable(&destination).map_err(|error| {
            ProviderError::download_write("sync", &self.destination_path, &error)
        })?;
        // Carry the remote file's permissions onto the staged payload;
        // the engine's rename into place preserves them.
        copy_permissions_from_handle(&self.source, &self.destination_path);
        self.finished = true;
        Ok(TransferStep::Completed(TransferOutcome {
            bytes_total: self.bytes_total,
            content_hash: hex_encode(&std::mem::take(&mut self.hasher).finalize()),
            remote_modified_at: self.began_with.modified,
            remote_id: None,
            folder_ids: std::mem::take(&mut self.folder_ids),
            left_its_name: false,
        }))
    }
}

impl TransferSession for FilesystemDownloadSession {
    fn remaining_bytes(&self) -> Option<u64> {
        Some(self.began_with.len.saturating_sub(self.bytes_total).max(1))
    }

    fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
        debug_assert!(!self.finished, "step called after completion");
        // No more than the version the download began with: a file that
        // grows faster than it is read would otherwise never end.
        let mut remaining = max_bytes.min(self.began_with.len.saturating_sub(self.bytes_total));
        let mut buffer = vec![0_u8; 64 * 1024];
        let mut transferred = 0_u64;

        while remaining > 0 {
            let chunk = buffer.len().min(remaining as usize);
            let read = self.source.read(&mut buffer[..chunk]).map_err(|error| {
                // A disk that left takes the open file with it.
                self.root.look().err().unwrap_or_else(|| {
                    ProviderError::transient(format!(
                        "cannot read remote file {}: {error}",
                        self.remote_path
                    ))
                })
            })?;
            if read == 0 {
                // Shorter than when the download began.
                return Err(self.changed_while_read());
            }
            let destination = self
                .destination
                .as_mut()
                .expect("destination lives until completion");
            destination.write_all(&buffer[..read]).map_err(|error| {
                ProviderError::download_write("write", &self.destination_path, &error)
            })?;
            self.hasher.update(&buffer[..read]);
            self.bytes_total += read as u64;
            transferred += read as u64;
            remaining -= read as u64;
        }
        if self.bytes_total < self.began_with.len {
            return Ok(TransferStep::Progressed {
                bytes_transferred: transferred,
            });
        }
        self.finish()
    }

    fn abort(&mut self) {
        self.destination.take();
        if !self.finished {
            let _ = fs::remove_file(&self.destination_path);
            self.finished = true;
        }
    }
}

impl Drop for FilesystemDownloadSession {
    fn drop(&mut self) {
        if !self.finished {
            self.destination.take();
            let _ = fs::remove_file(&self.destination_path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_platform::fs_caps::{CaseSensitivity, InMemoryFilesystemCapabilities};

    fn drive_to_completion(mut session: Box<dyn TransferSession>) -> TransferOutcome {
        loop {
            match session.step(8 * 1024).expect("transfer step") {
                TransferStep::Progressed { .. } => continue,
                TransferStep::Completed(outcome) => return outcome,
            }
        }
    }

    /// What the engine reads from `source` before it asks for the
    /// upload: the hash of what the file holds at this moment. A file
    /// that is not there has the hash of nothing; its upload fails
    /// before any byte is compared.
    fn planned_hash(source: &Path) -> crate::PlannedHash {
        crate::PlannedHash::new(hash_hex_of_bytes(&fs::read(source).unwrap_or_default()))
            .expect("a hash")
    }

    fn provider_at(dir: &Path) -> FilesystemProvider {
        FilesystemProvider::with_root(dir).expect("provider root")
    }

    /// macOS removes a folder with a `._` file in it as an empty one. The
    /// user can have a file with such a name.
    #[test]
    fn the_deletion_of_a_folder_leaves_a_file_that_macos_would_take_along() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let file = cloud.join("docs/._notes.txt");
        fs::create_dir(cloud.join("docs")).expect("folder");
        fs::write(&file, b"of the user").expect("file");
        let path = RemotePath::new("docs").expect("path");

        let answer = provider.delete(&path, "op", None).expect("an answer");

        assert_eq!(answer, DeleteOutcome::NotAsSeen);
        assert_eq!(fs::read(&file).expect("file"), b"of the user");
    }

    /// A folder that shows its names, and not what has them. An object that
    /// a question named is not gone from it.
    #[cfg(unix)]
    #[test]
    fn an_object_that_nobody_can_look_at_is_not_gone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let provider = provider_at(&dir.path().join("cloud"));
        let root = provider.canonical_root().expect("root");
        let (folder, path) = (root.join("docs"), RemotePath::new("docs").expect("path"));
        fs::create_dir(&folder).expect("folder");
        std::os::unix::fs::symlink("a.txt", folder.join("link")).expect("link");
        let found = provider
            .unlisted_in(&root, &path, &folder)
            .expect("a link that no listing shows");
        let named: Vec<_> = found.into_iter().map(|found| found.object).collect();
        assert_eq!(named.len(), 1);
        let mode = |mode| {
            fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).expect("mode");
        };
        mode(0o400);
        // No permission stops an administrator.
        let hidden = fs::symlink_metadata(folder.join("link")).is_err();

        let answer = provider.remove_unlisted(&path, &named, &|| true);

        mode(0o755);
        if hidden {
            let error = answer.map(drop).expect_err("nobody looked at it");
            assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Transient);
        }
    }

    #[test]
    fn an_upload_waits_for_space_on_a_full_volume_and_with_a_used_up_quota() {
        let path = RemotePath::new("a.txt").expect("remote path");
        for (kind, expected) in [
            (
                io::ErrorKind::StorageFull,
                vapor_shared::ProviderErrorKind::StorageFull,
            ),
            (
                io::ErrorKind::QuotaExceeded,
                vapor_shared::ProviderErrorKind::StorageFull,
            ),
            (
                io::ErrorKind::PermissionDenied,
                vapor_shared::ProviderErrorKind::Transient,
            ),
        ] {
            let error = upload_write_error(&path, "write", &io::Error::from(kind));
            assert_eq!(error.kind, expected, "{kind:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn transfers_preserve_posix_file_modes_in_both_directions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path().join("cloud");
        std::fs::create_dir_all(&root).expect("root");
        let provider = provider_at(&root);

        // Upload: a 0755 local script must land 0755 at the target.
        let local_script = dir.path().join("run.sh");
        std::fs::write(&local_script, b"#!/bin/sh\necho hi\n").expect("seed script");
        std::fs::set_permissions(&local_script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod source");
        let remote = RemotePath::new("run.sh").expect("remote path");
        let session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&local_script),
                local_source: local_script,
                remote_path: remote.clone(),
                op_id: "op-mode".to_string(),
                precondition: RemotePrecondition::None,
            })
            .expect("begin upload");
        drive_to_completion(session);
        let uploaded_mode = std::fs::metadata(root.join("run.sh"))
            .expect("uploaded")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(uploaded_mode, 0o755, "upload must carry the mode");

        // Download: the staged payload must carry the remote's mode so
        // the engine's rename lands an executable file.
        let staging = dir.path().join("staged-download");
        let session = provider
            .begin_download(DownloadRequest {
                remote_path: remote,
                destination: staging.clone(),
            })
            .expect("begin download");
        drive_to_completion(session);
        let staged_mode = std::fs::metadata(&staging)
            .expect("staged")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(staged_mode, 0o755, "download must carry the mode");
    }

    #[test]
    fn vanished_cloud_root_classifies_as_cloud_root_unavailable() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path().join("cloud");
        std::fs::create_dir_all(&root).expect("root");
        let provider = provider_at(&root);
        let remote = RemotePath::new("docs/file.txt").expect("remote path");

        // Root alive: an in-scope path resolves fine.
        assert!(provider.stat(&remote).expect("stat").is_none());

        // Root deleted out from under the provider: every scope
        // resolution must report the self-healing kind, not Permanent.
        std::fs::remove_dir_all(&root).expect("delete root");
        let error = provider.stat(&remote).expect_err("stat must fail");
        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::CloudRootUnavailable,
            "unexpected classification: {}",
            error.message
        );
    }

    #[test]
    fn ensure_creates_missing_cloud_root() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path().join("cloud/Vapor");
        let provider = FilesystemProvider::new();
        provider
            .ensure_cloud_root(&root.to_string_lossy())
            .expect("ensure creates root");
        assert!(root.is_dir());
    }

    #[test]
    fn ensure_rejects_relative_and_empty_paths_with_actionable_error() {
        let provider = FilesystemProvider::new();
        let error = provider
            .ensure_cloud_root("relative/cloud")
            .expect_err("relative must be rejected");
        assert!(error.message.contains("absolute path"));
        assert!(
            provider.ensure_cloud_root("  ").is_err(),
            "empty path must be rejected"
        );
    }

    #[test]
    fn upload_lands_atomically_with_op_id_tag_and_hash() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let source = dir.path().join("source.txt");
        fs::write(&source, b"hello vapor").expect("seed source");

        let session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: RemotePath::new("docs/hello.txt").expect("remote path"),
                op_id: "op-upload-1".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .expect("upload session");
        let outcome = drive_to_completion(session);

        let target = cloud.join("docs/hello.txt");
        assert_eq!(fs::read(&target).expect("uploaded payload"), b"hello vapor");
        assert_eq!(outcome.bytes_total, 11);
        assert_eq!(outcome.content_hash, hash_hex_of_bytes(b"hello vapor"));
        assert_eq!(
            provider.tag_store().read_op_id(&target),
            Some("op-upload-1".to_string())
        );
        // No temp file remains.
        let leftovers: Vec<_> = fs::read_dir(cloud.join("docs"))
            .expect("read docs")
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(constants::provider::TEMP_FILE_PREFIX)
            })
            .collect();
        assert!(leftovers.is_empty(), "temp files must not survive");
    }

    #[test]
    fn upload_side_file_tag_lands_before_the_rename_and_leaves_with_a_failed_commit() {
        // Without xattr support the op-id lives in a side-file. It is
        // written before the payload is renamed into place, so a tag
        // write that fails (a full disk) aborts the upload and no
        // object ever lands untagged; a commit that fails takes the
        // side-file with it.
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        fs::create_dir_all(&cloud).expect("cloud root");
        let caps = Arc::new(InMemoryFilesystemCapabilities::new(
            false,
            CaseSensitivity::Sensitive,
        ));
        let (provider, _feed) =
            FilesystemProvider::with_manual_feed(&cloud, caps).expect("provider");
        let source = dir.path().join("source.txt");
        fs::write(&source, b"payload").expect("seed source");
        let request = |name: &str| UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source.clone(),
            remote_path: RemotePath::new(name).expect("remote path"),
            op_id: "op-side".to_string(),
            precondition: RemotePrecondition::Absent,
        };

        let outcome = drive_to_completion(
            provider
                .begin_upload(request("landed.txt"))
                .expect("session"),
        );
        assert_eq!(outcome.bytes_total, 7);
        let landed = cloud.join("landed.txt");
        assert!(
            crate::tags::OpIdTagStore::side_file_path(&landed).exists(),
            "the tag lands with the object"
        );
        assert_eq!(
            provider.tag_store().read_op_id(&landed),
            Some("op-side".to_string())
        );

        // Another writer lands the target during the transfer: the
        // no-clobber commit refuses, and nothing of ours stays behind.
        let mut session = provider
            .begin_upload(request("taken.txt"))
            .expect("session");
        let taken = cloud.join("taken.txt");
        fs::write(&taken, b"theirs").expect("other writer");
        let error = loop {
            match session.step(8 * 1024) {
                Ok(TransferStep::Progressed { .. }) => continue,
                Ok(TransferStep::Completed(_)) => {
                    panic!("the commit must refuse an occupied target")
                }
                Err(error) => break error,
            }
        };
        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::PreconditionFailed
        );
        assert_eq!(
            fs::read(&taken).expect("the other writer's file"),
            b"theirs"
        );
        assert!(
            !crate::tags::OpIdTagStore::side_file_path(&taken).exists(),
            "a failed commit leaves no side-file"
        );
        assert!(provider.tag_store().read_op_id(&taken).is_none());
    }

    #[test]
    fn an_upload_to_a_name_that_was_taken_never_writes_the_tag_file_of_its_new_object() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        fs::create_dir_all(&cloud).expect("cloud root");
        let caps = Arc::new(InMemoryFilesystemCapabilities::new(
            false,
            CaseSensitivity::Sensitive,
        ));
        let (provider, _feed) =
            FilesystemProvider::with_manual_feed(&cloud, caps).expect("provider");
        let source = dir.path().join("source.txt");
        fs::write(&source, b"ours").expect("seed source");
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source.clone(),
                remote_path: RemotePath::new("taken.txt").expect("remote path"),
                op_id: "op-ours".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .expect("session");

        // The other device lands the same new name, with its tag.
        let taken = cloud.join("taken.txt");
        fs::write(&taken, b"theirs").expect("other device");
        provider
            .tag_store()
            .write_op_id(&taken, "op-theirs")
            .expect("tag of the other device");
        // A write that is undone later leaves the same tag, and a new
        // time.
        let tag_file = OpIdTagStore::side_file_path(&taken);
        let written_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        fs::OpenOptions::new()
            .write(true)
            .open(&tag_file)
            .and_then(|file| file.set_modified(written_at))
            .expect("time of the tag file");

        let error = loop {
            match session.step(8 * 1024) {
                Ok(TransferStep::Progressed { .. }) => continue,
                Ok(TransferStep::Completed(_)) => panic!("the name is taken"),
                Err(error) => break error,
            }
        };
        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::PreconditionFailed
        );
        assert_eq!(
            provider.tag_store().read_op_id(&taken),
            Some("op-theirs".to_string())
        );
        assert_eq!(
            fs::metadata(&tag_file)
                .and_then(|file| file.modified())
                .expect("time of the tag file"),
            written_at
        );
        assert!(!cloud.join(temp_file_name("op-ours")).exists());
    }

    /// Unix: the staged file goes while the session holds it open.
    #[cfg(unix)]
    #[test]
    fn a_commit_that_fails_puts_back_the_tag_file_that_it_wrote_over() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        fs::create_dir_all(&cloud).expect("cloud root");
        let caps = Arc::new(InMemoryFilesystemCapabilities::new(
            false,
            CaseSensitivity::Sensitive,
        ));
        let (provider, _feed) =
            FilesystemProvider::with_manual_feed(&cloud, caps).expect("provider");
        let source = dir.path().join("source.txt");
        fs::write(&source, b"ours").expect("seed source");
        let target = cloud.join("note.txt");
        provider
            .tag_store()
            .write_side_file(&target, "op-before")
            .expect("tag file from before");
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source.clone(),
                remote_path: RemotePath::new("note.txt").expect("remote path"),
                op_id: "op-ours".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .expect("session");

        fs::remove_file(cloud.join(temp_file_name("op-ours"))).expect("the staged file goes");
        loop {
            match session.step(8 * 1024) {
                Ok(TransferStep::Progressed { .. }) => continue,
                Ok(TransferStep::Completed(_)) => panic!("nothing is left to commit"),
                Err(_) => break,
            }
        }

        assert_eq!(
            provider.tag_store().read_op_id(&target),
            Some("op-before".to_string())
        );
    }

    #[test]
    fn upload_respects_absent_precondition() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::create_dir_all(cloud.join("docs")).expect("dirs");
        fs::write(cloud.join("docs/hello.txt"), b"pre-existing").expect("seed target");
        let source = dir.path().join("source.txt");
        fs::write(&source, b"new content").expect("seed source");

        // An Absent guard against an already-present target fails fast at
        // begin_upload (or, if it somehow slipped past, while stepping).
        let error = match provider.begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("docs/hello.txt").expect("remote path"),
            op_id: "op-upload-2".to_string(),
            precondition: RemotePrecondition::Absent,
        }) {
            Ok(mut session) => loop {
                match session.step(8 * 1024) {
                    Ok(TransferStep::Progressed { .. }) => continue,
                    Ok(TransferStep::Completed(_)) => panic!("must fail the precondition"),
                    Err(error) => break error,
                }
            },
            Err(error) => error,
        };
        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::PreconditionFailed
        );
        assert_eq!(
            fs::read(cloud.join("docs/hello.txt")).expect("target intact"),
            b"pre-existing",
            "failed precondition must not touch the target"
        );
    }

    #[test]
    fn absent_precondition_is_atomic_no_clobber_when_target_appears_mid_transfer() {
        // The begin-time exists() check is a fast path, not the guard: a
        // concurrent writer that lands the target between begin_upload and
        // the commit must not be silently overwritten last-write-wins.
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let source = dir.path().join("source.txt");
        fs::write(&source, b"our upload").expect("seed source");

        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: RemotePath::new("race.txt").expect("remote path"),
                op_id: "op-race".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .expect("session opens: target absent at begin");

        // Another writer lands the target after the begin-time check.
        fs::write(cloud.join("race.txt"), b"someone else won").expect("racing write");

        let error = loop {
            match session.step(8 * 1024) {
                Ok(TransferStep::Progressed { .. }) => continue,
                Ok(TransferStep::Completed(_)) => panic!("no-clobber create must refuse"),
                Err(error) => break error,
            }
        };
        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::PreconditionFailed
        );
        assert_eq!(
            fs::read(cloud.join("race.txt")).expect("racing content intact"),
            b"someone else won",
            "the concurrent writer's content must survive"
        );
    }

    #[test]
    fn upload_hash_precondition_guards_divergence() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::write(cloud.join("a.txt"), b"version-1").expect("seed");
        let source = dir.path().join("source.txt");
        fs::write(&source, b"version-2").expect("seed source");

        // Guard against the hash of a *different* version: must fail.
        let session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source.clone(),
                remote_path: RemotePath::new("a.txt").expect("remote path"),
                op_id: "op-3".to_string(),
                precondition: RemotePrecondition::HashEquals(hash_hex_of_bytes(b"other")),
            })
            .expect("session");
        let mut session = session;
        let error = loop {
            match session.step(1024) {
                Ok(TransferStep::Progressed { .. }) => continue,
                Ok(TransferStep::Completed(_)) => panic!("must fail"),
                Err(error) => break error,
            }
        };
        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::PreconditionFailed
        );

        // Guard against the actual current hash: must succeed.
        let session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: RemotePath::new("a.txt").expect("remote path"),
                op_id: "op-4".to_string(),
                precondition: RemotePrecondition::HashEquals(hash_hex_of_bytes(b"version-1")),
            })
            .expect("session");
        let outcome = drive_to_completion(session);
        assert_eq!(outcome.content_hash, hash_hex_of_bytes(b"version-2"));
    }

    #[test]
    fn hash_precondition_is_verified_in_budgeted_slices() {
        // Overwriting a large existing file must not hash the whole old copy
        // in one unbudgeted step(): the verification is sliced so throttle
        // transitions and shutdown are honored between reads.
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let old = vec![3_u8; 200_000];
        fs::write(cloud.join("big.bin"), &old).expect("seed target");
        let source = dir.path().join("source.txt");
        fs::write(&source, b"replacement").expect("seed source");

        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: RemotePath::new("big.bin").expect("remote path"),
                op_id: "op-budget".to_string(),
                precondition: RemotePrecondition::HashEquals(hash_hex_of_bytes(&old)),
            })
            .expect("session");

        let mut steps = 0_u32;
        let outcome = loop {
            steps += 1;
            match session.step(1024).expect("step") {
                TransferStep::Progressed { .. } => continue,
                TransferStep::Completed(outcome) => break outcome,
            }
        };
        // 200 KB verified 1 KB at a time cannot complete in a handful of steps.
        assert!(
            steps > 100,
            "verification must be sliced, took only {steps} steps"
        );
        assert_eq!(outcome.content_hash, hash_hex_of_bytes(b"replacement"));
        assert_eq!(
            fs::read(cloud.join("big.bin")).expect("target"),
            b"replacement"
        );
    }

    #[test]
    fn hash_precondition_rechecks_target_just_before_commit() {
        // The target passes hash verification, then a concurrent writer
        // changes it before the rename lands. The pre-commit (size, mtime)
        // re-check must refuse rather than silently overwrite.
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::write(cloud.join("c.txt"), b"planned").expect("seed target");
        let source = dir.path().join("source.txt");
        fs::write(&source, b"our new bytes").expect("seed source");

        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: RemotePath::new("c.txt").expect("remote path"),
                op_id: "op-recheck".to_string(),
                precondition: RemotePrecondition::HashEquals(hash_hex_of_bytes(b"planned")),
            })
            .expect("session");

        // First step verifies the (tiny) target's hash and transitions to
        // streaming. Mutate the target now, before the commit re-check.
        assert!(matches!(
            session.step(64 * 1024).expect("verify step"),
            TransferStep::Progressed { .. }
        ));
        fs::write(cloud.join("c.txt"), b"changed underneath us").expect("racing write");

        let error = loop {
            match session.step(64 * 1024) {
                Ok(TransferStep::Progressed { .. }) => continue,
                Ok(TransferStep::Completed(_)) => panic!("commit re-check must refuse"),
                Err(error) => break error,
            }
        };
        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::PreconditionFailed
        );
        assert_eq!(
            fs::read(cloud.join("c.txt")).expect("target intact"),
            b"changed underneath us",
            "the concurrent write must survive the refused commit"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_version_that_lands_at_the_moment_of_the_commit_stays_as_a_copy() {
        // The guard verified one file. Another writer puts its own file
        // under the name after the last check and before the commit.
        // The commit must not be the end of that file.
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let target = cloud.join("doc.txt");
        fs::write(&target, b"base").expect("seed target");
        let verified = fs::metadata(&target).expect("stat");
        let guard = HashGuard {
            expected: hash_hex_of_bytes(b"base"),
            verified_size_mtime: Some((verified.len(), verified.modified().expect("mtime"))),
            verified_node: file_node(&verified),
        };

        let theirs = cloud.join("their-upload.tmp");
        fs::write(&theirs, b"their edit").expect("stage theirs");
        fs::rename(&theirs, &target).expect("their commit");
        let ours = cloud.join("our-upload.tmp");
        fs::write(&ours, b"our edit").expect("stage ours");

        let copy = exchange_into_place(
            &ours,
            &target,
            &guard,
            provider.caps.as_ref(),
            vapor_platform::fs_ops::atomic_swap,
        )
        .ok()
        .expect("the commit lands")
        .expect("the replaced version is kept");

        assert_eq!(fs::read(&target).expect("target"), b"our edit");
        assert_eq!(fs::read(&copy).expect("copy"), b"their edit");
        let name = copy
            .file_name()
            .and_then(|name| name.to_str())
            .expect("name");
        assert!(
            name.starts_with("doc~conflict-replaced-") && name.ends_with(".txt"),
            "{name} is not the name of a copy of doc.txt"
        );
        assert!(!ours.exists(), "nothing stays under the temp name");
    }

    /// macOS 26 answers an exchange on a FAT32 card with OK and makes a
    /// plain rename: the upload is in place, and no other writer came.
    #[test]
    fn an_exchange_that_was_a_plain_rename_is_no_other_writer() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let (target, ours) = (cloud.join("doc.txt"), cloud.join("our-upload.tmp"));
        fs::write(&target, b"base").expect("seed target");
        fs::write(&ours, b"our edit").expect("stage ours");
        let verified = fs::metadata(&target).expect("stat");
        let guard = HashGuard {
            expected: hash_hex_of_bytes(b"base"),
            verified_size_mtime: Some((verified.len(), verified.modified().expect("mtime"))),
            verified_node: file_node(&verified),
        };
        let rename = |from: &Path, to: &Path| fs::rename(from, to);
        let copy = exchange_into_place(&ours, &target, &guard, provider.caps.as_ref(), rename)
            .ok()
            .expect("the commit lands");
        assert_eq!(copy, None);
        assert_eq!(fs::read(&target).expect("target"), b"our edit");
        assert_eq!(fs::read_dir(&cloud).expect("cloud").count(), 1);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_replaced_version_of_a_file_with_a_long_name_is_kept_too() {
        // A copy name is longer than the name: for a name near the
        // limit of the volume the copy would have none. The version
        // must stay a file all the same.
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let name = format!("{}.txt", "n".repeat(245));
        let target = cloud.join(&name);
        fs::write(&target, b"base").expect("seed target");
        let verified = fs::metadata(&target).expect("stat");
        let guard = HashGuard {
            expected: hash_hex_of_bytes(b"base"),
            verified_size_mtime: Some((verified.len(), verified.modified().expect("mtime"))),
            verified_node: file_node(&verified),
        };
        let theirs = cloud.join("their-upload.tmp");
        fs::write(&theirs, b"their edit").expect("stage theirs");
        fs::rename(&theirs, &target).expect("their commit");
        let ours = cloud.join("our-upload.tmp");
        fs::write(&ours, b"our edit").expect("stage ours");

        let copy = exchange_into_place(
            &ours,
            &target,
            &guard,
            provider.caps.as_ref(),
            vapor_platform::fs_ops::atomic_swap,
        )
        .ok()
        .expect("the commit lands")
        .expect("the replaced version is kept");

        assert_eq!(fs::read(&target).expect("target"), b"our edit");
        assert_eq!(fs::read(&copy).expect("copy"), b"their edit");
        let copy_name = copy.file_name().and_then(|n| n.to_str()).expect("name");
        assert!(
            copy_name.len() <= 255 && copy_name.ends_with(".txt"),
            "{copy_name}"
        );
        assert!(copy_name.contains("~conflict-replaced-"), "{copy_name}");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_file_the_guard_verified_is_replaced_with_no_copy() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let target = cloud.join("doc.txt");
        fs::write(&target, b"base").expect("seed target");
        let verified = fs::metadata(&target).expect("stat");
        let guard = HashGuard {
            expected: hash_hex_of_bytes(b"base"),
            verified_size_mtime: Some((verified.len(), verified.modified().expect("mtime"))),
            verified_node: file_node(&verified),
        };
        let ours = cloud.join("our-upload.tmp");
        fs::write(&ours, b"our edit").expect("stage ours");

        let copy = exchange_into_place(
            &ours,
            &target,
            &guard,
            provider.caps.as_ref(),
            vapor_platform::fs_ops::atomic_swap,
        )
        .ok()
        .expect("the commit lands");

        assert_eq!(copy, None);
        assert_eq!(fs::read(&target).expect("target"), b"our edit");
        assert_eq!(
            fs::read_dir(&cloud).expect("list").count(),
            1,
            "only the target is left"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn uploads_of_one_file_at_the_same_moment_lose_no_version() {
        // Every writer planned against the same base. Whatever the
        // order of their commits, each version ends under the name, as
        // a copy next to it, or with its writer, who was refused and
        // still has the file.
        const WRITERS: usize = 8;
        for _round in 0..20 {
            let dir = tempfile::TempDir::new().expect("temp dir");
            let cloud = dir.path().join("cloud");
            let provider = Arc::new(provider_at(&cloud));
            fs::write(cloud.join("doc.txt"), b"base").expect("seed target");
            let barrier = Arc::new(std::sync::Barrier::new(WRITERS));

            let writers: Vec<_> = (0..WRITERS)
                .map(|writer| {
                    let provider = provider.clone();
                    let barrier = barrier.clone();
                    let source = dir.path().join(format!("source-{writer}.txt"));
                    fs::write(&source, format!("edit of writer {writer}")).expect("seed source");
                    std::thread::spawn(move || {
                        let mut session = provider
                            .begin_upload(UploadRequest {
                                folder_known: None,
                                planned_hash: planned_hash(&source),
                                local_source: source,
                                remote_path: RemotePath::new("doc.txt").expect("remote path"),
                                op_id: format!("op-{writer}"),
                                precondition: RemotePrecondition::HashEquals(hash_hex_of_bytes(
                                    b"base",
                                )),
                            })
                            .ok()?;
                        // The first step verifies the base; the commit
                        // is in the last one.
                        session.step(64 * 1024).ok()?;
                        barrier.wait();
                        loop {
                            match session.step(64 * 1024) {
                                Ok(TransferStep::Progressed { .. }) => continue,
                                Ok(TransferStep::Completed(_)) => return Some(writer),
                                Err(error) => {
                                    assert_eq!(
                                        error.kind,
                                        vapor_shared::ProviderErrorKind::PreconditionFailed,
                                        "{}",
                                        error.message
                                    );
                                    return None;
                                }
                            }
                        }
                    })
                })
                .collect();
            let committed: Vec<usize> = writers
                .into_iter()
                .filter_map(|writer| writer.join().expect("writer thread"))
                .collect();
            assert!(!committed.is_empty(), "one writer at least commits");

            let in_the_cloud: std::collections::BTreeSet<String> = fs::read_dir(&cloud)
                .expect("list")
                .flatten()
                .map(|entry| fs::read_to_string(entry.path()).expect("read"))
                .collect();
            for writer in committed {
                assert!(
                    in_the_cloud.contains(&format!("edit of writer {writer}")),
                    "the upload of writer {writer} was reported as done and is gone: {in_the_cloud:?}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_move_whose_source_cannot_be_read_is_not_a_source_that_is_gone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::create_dir_all(cloud.join("docs")).expect("folder");
        fs::write(cloud.join("docs/report.txt"), b"quarterly").expect("seed");
        let (from, to) = (
            RemotePath::new("docs/report.txt").expect("path"),
            RemotePath::new("docs/Report.txt").expect("path"),
        );

        let readable = fs::metadata(cloud.join("docs"))
            .expect("stat")
            .permissions();
        fs::set_permissions(cloud.join("docs"), fs::Permissions::from_mode(0o000))
            .expect("lock the folder");
        // Root reads a folder whatever its mode says: then there is no
        // refusal to see.
        let readable_anyway = fs::read_dir(cloud.join("docs")).is_ok();
        let refused = provider.move_object(&from, &to, "op-move", None, None);
        fs::set_permissions(cloud.join("docs"), readable).expect("unlock");

        if !readable_anyway {
            let error = refused.expect_err("the folder cannot be read");
            assert_eq!(
                error.kind,
                vapor_shared::ProviderErrorKind::Transient,
                "{}",
                error.message
            );
        }
        // A source that is gone is still said to be gone.
        let gone = provider
            .move_object(
                &RemotePath::new("docs/none.txt").expect("path"),
                &to,
                "op-move",
                None,
                None,
            )
            .expect_err("no such file");
        assert_eq!(gone.kind, vapor_shared::ProviderErrorKind::NotFound);
    }

    /// A stop left the hidden name under which an upload asked the disk for its folders. It
    /// is no object, so it does not hold the removal of the folder around it.
    #[test]
    fn a_folder_goes_with_the_hidden_folders_that_an_upload_left() {
        let (_dir, cloud, provider, _mounts) = provider_with_mounts();
        let way = cloud.join(format!("docs/{}{WAY_SUFFIX}", temp_file_name("op-before")));
        fs::create_dir_all(way.join("new/deeper")).expect("hidden folders");
        let remove = |path: &str| provider.delete(&remote(path), "op-delete", None);
        remove("docs/kept.txt").expect("the file goes");
        remove("docs").expect("the folder goes");
        assert_eq!(tree(&cloud), ["beside.txt"]);
    }

    /// A link with such a name leads out of the cloud folder. Nothing behind it goes.
    #[cfg(unix)]
    #[test]
    fn a_link_with_the_name_of_a_hidden_folder_is_not_followed() {
        let (dir, cloud, provider, _mounts) = provider_with_mounts();
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(elsewhere.join("empty")).expect("folders of the user");
        let hidden = |name: &str| cloud.join(format!("docs/{}{name}", temp_file_name("op-")));
        std::os::unix::fs::symlink(&elsewhere, hidden(WAY_SUFFIX)).expect("a link");
        let way = hidden(&format!("2{WAY_SUFFIX}"));
        fs::create_dir(&way).expect("a hidden folder");
        std::os::unix::fs::symlink(&elsewhere, way.join("new")).expect("a link");
        let remove = |path: &str| provider.delete(&remote(path), "op-delete", None);
        remove("docs/kept.txt").expect("the file goes");
        remove("docs").expect_err("the links stay");
        assert!(elsewhere.join("empty").is_dir());
    }

    /// The exchange of an old file with the new one finds no room.
    #[cfg(unix)]
    #[test]
    fn a_new_version_that_finds_no_room_for_its_name_waits_for_room() {
        let (dir, cloud, provider, _mounts) = provider_with_mounts();
        let source = dir.path().join("edit.txt");
        fs::write(&source, b"the edit").expect("source");
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: remote("docs/kept.txt"),
                op_id: "op-upload".to_string(),
                precondition: RemotePrecondition::HashEquals(hash_hex_of_bytes(
                    b"synced before the disk came",
                )),
            })
            .expect("the upload begins");
        NO_ROOM_FOR.set(Some("the name"));
        let error = loop {
            match session.step(8 * 1024) {
                Ok(TransferStep::Progressed { .. }) => continue,
                Ok(TransferStep::Completed(_)) => panic!("it landed"),
                Err(error) => break error,
            }
        };
        NO_ROOM_FOR.set(None);
        drop(session);
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::StorageFull);
        let kept = fs::read(cloud.join("docs/kept.txt")).expect("the old version");
        assert_eq!(kept, b"synced before the disk came");
        assert_eq!(tree(&cloud), ["beside.txt", "docs", "docs/kept.txt"]);
    }

    /// The cleanup before the removal of a folder waits for a move into
    /// it, which can rely on a temp file there. Afterwards it takes the
    /// file that a stop left.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_that_a_move_goes_into_is_not_removed_in_that_moment() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let provider = provider_at(dir.path());
        let folder = dir.path().join("docs");
        fs::create_dir(&folder).expect("folder");
        let left = folder.join(format!("{}1", constants::provider::HOLD_FILE_PREFIX));
        fs::write(&left, b"").expect("temp file");
        let remove = || provider.delete(&RemotePath::new("docs").expect("path"), "op", None);

        let moves = fs::File::open(&folder).expect("open folder");
        moves.lock().expect("the lock of a move");
        let error = remove().expect_err("a move goes into the folder");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Transient);
        assert!(left.exists());

        moves.unlock().expect("the move ends");
        remove().expect("removed");
        assert!(!folder.exists());
    }

    #[test]
    fn stale_staging_temp_files_are_reaped_but_in_flight_ones_survive() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let stale = dir
            .path()
            .join(format!("{}dl-old", constants::provider::TEMP_FILE_PREFIX));
        let fresh = dir
            .path()
            .join(format!("{}dl-new", constants::provider::TEMP_FILE_PREFIX));
        let user_file = dir.path().join("keep.txt");
        std::fs::write(&stale, b"orphan").expect("seed stale");
        std::fs::write(&fresh, b"in flight").expect("seed fresh");
        std::fs::write(&user_file, b"user data").expect("seed user file");

        let now = SystemTime::now();
        let stale_age = now
            + std::time::Duration::from_millis(
                constants::provider::STALE_TEMP_FILE_MAX_AGE_MILLIS + 60_000,
            );

        // The stale temp is older than the threshold relative to `stale_age`.
        assert!(!reap_if_stale_temp_file(&stale, "dl-old", now)); // name lacks prefix here
        assert!(stale.exists(), "guard only reaps prefixed names");

        assert!(!reap_if_stale_temp_file(
            &stale,
            &format!("{}dl-old", constants::provider::TEMP_FILE_PREFIX),
            stale_age,
        ));
        assert!(!stale.exists(), "an aged staging temp must be reaped");

        assert!(!reap_if_stale_temp_file(
            &fresh,
            &format!("{}dl-new", constants::provider::TEMP_FILE_PREFIX),
            now,
        ));
        assert!(fresh.exists(), "a young in-flight temp must survive");

        // What macOS wrote next to such a file stays, however old it is.
        for name in ["._.vapor-tmp-dl-old", "._.vapor-tmp-aside-op.photo.jpg"] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"attributes").expect("seed file");
            assert!(!reap_if_stale_temp_file(&path, name, stale_age), "{name}");
            assert!(path.exists(), "{name}");
        }

        // A real user file is never a candidate (no reserved prefix).
        assert!(!reap_if_stale_temp_file(&user_file, "keep.txt", stale_age));
        assert!(user_file.exists());

        // A restore that stopped part way leaves a folder. The reap
        // names an aged one and removes nothing: the removal of a
        // folder runs on a worker.
        let restore_name = format!("{}restore-1", constants::provider::TEMP_FILE_PREFIX);
        let restore = dir.path().join(&restore_name);
        let aside = dir.path().join(format!("{restore_name}.reap"));
        std::fs::create_dir_all(restore.join("inner")).expect("seed folder");
        std::fs::write(restore.join("inner/part.txt"), b"part").expect("seed part");
        assert!(
            !reap_if_stale_temp_file(&restore, &restore_name, now),
            "a young staging folder is not named"
        );
        assert!(
            reap_if_stale_temp_file(&restore, &restore_name, stale_age),
            "an aged staging folder is named"
        );
        assert!(
            restore.join("inner/part.txt").exists(),
            "the reap itself removes no folder"
        );
        // A restore staged again under the name since: the folder is
        // young when the worker comes, and it moves back whole.
        remove_stale_temp_folder(&restore, now);
        assert!(restore.join("inner/part.txt").exists());
        assert!(!aside.exists());
        remove_stale_temp_folder(&restore, stale_age);
        assert!(!restore.exists(), "an aged staging folder must be removed");
        assert!(!aside.exists());
    }

    #[test]
    fn download_streams_payload_and_hash() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::create_dir_all(cloud.join("docs")).expect("dirs");
        fs::write(cloud.join("docs/data.bin"), vec![7_u8; 200_000]).expect("seed remote");
        let destination = dir.path().join("data.staged");

        let session = provider
            .begin_download(DownloadRequest {
                remote_path: RemotePath::new("docs/data.bin").expect("remote path"),
                destination: destination.clone(),
            })
            .expect("download session");
        let outcome = drive_to_completion(session);

        assert_eq!(outcome.bytes_total, 200_000);
        assert_eq!(
            fs::read(&destination).expect("downloaded payload"),
            vec![7_u8; 200_000]
        );
        assert_eq!(
            outcome.content_hash,
            hash_hex_of_bytes(&vec![7_u8; 200_000])
        );
    }

    /// Steps a session the way the engine does: each step asks for the
    /// session's chunk, and never for more than the session says is
    /// left. Gives the outcome and the budget of each step, or `None`
    /// for the outcome when the session took more than `max_steps`.
    fn drive_as_the_engine_does(
        session: &mut dyn TransferSession,
        max_steps: usize,
    ) -> (Option<Result<TransferOutcome, ProviderError>>, Vec<u64>) {
        let mut budgets = Vec::new();
        while budgets.len() < max_steps {
            let budget = session
                .remaining_bytes()
                .map_or(session.step_bytes(), |left| left.min(session.step_bytes()));
            budgets.push(budget);
            match session.step(budget) {
                Ok(TransferStep::Progressed { .. }) => {}
                Ok(TransferStep::Completed(outcome)) => return (Some(Ok(outcome)), budgets),
                Err(error) => return (Some(Err(error)), budgets),
            }
        }
        (None, budgets)
    }

    fn poll_time(offset_ms: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(1_750_000_000_000 + offset_ms)
    }

    /// The paths of the changes of one poll at `at`, and the next cursor.
    fn changes_at(
        provider: &FilesystemProvider,
        feed: &ManualFeedHandle,
        cursor: &str,
        at: SystemTime,
    ) -> (Vec<String>, String) {
        feed.set_poll_time(at);
        match provider.poll_changes(Some(cursor), 100).expect("poll") {
            ChangesPoll::Page(page) => (
                page.changes
                    .iter()
                    .map(|change| change.path.as_str().to_string())
                    .collect(),
                page.next_cursor,
            ),
            ChangesPoll::CursorExpired => panic!("the cursor expired"),
        }
    }

    #[test]
    fn a_cloud_file_whose_writes_never_pause_counts_as_waiting_for_its_writer() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        fs::create_dir_all(&cloud).expect("cloud root");
        let (provider, feed) = FilesystemProvider::with_manual_feed(
            &cloud,
            Arc::new(NativeFilesystemCapabilities::for_current_host()),
        )
        .expect("provider");
        let cloud = vapor_shared::paths::canonicalize(&cloud).expect("canonical cloud");
        feed.set_poll_time(poll_time(0));
        let ChangesPoll::Page(baseline) = provider.poll_changes(None, 100).expect("baseline")
        else {
            panic!("a baseline is a page");
        };
        let growing = cloud.join("growing.csv");
        let mut cursor = baseline.next_cursor;
        // A line twice a second: never a pause as long as a quiet
        // window. A removal that waits next to it counts for nothing.
        let longest = constants::engine::MAX_DEBOUNCE_WINDOW_MILLIS;
        let mut last = 0;
        for step in 0..=(longest / 500 + 2) {
            last = step * 500;
            let mut writer = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&growing)
                .expect("writer");
            writeln!(writer, "line {step}").expect("a line");
            feed.emit_modified(&growing, poll_time(last));
            if step == 0 {
                feed.emit_removed(cloud.join("gone.txt"), poll_time(last));
            }
            let (changes, next) = changes_at(&provider, &feed, &cursor, poll_time(last));
            cursor = next;
            assert!(!changes.contains(&"growing.csv".to_string()), "{changes:?}");
            let waiting: Vec<String> = provider
                .files_waiting_for_writer()
                .iter()
                .map(|path| path.as_str().to_string())
                .collect();
            let expected: &[&str] = if last > longest {
                &["growing.csv"]
            } else {
                &[]
            };
            assert_eq!(waiting, expected, "at {last} ms");
        }

        // The writes stop. The file is reported when it stays the same,
        // and nothing waits any more.
        let mut reported = Vec::new();
        for after in [1_000, 2_000, 3_000, 4_000, 5_000] {
            let (changes, next) = changes_at(&provider, &feed, &cursor, poll_time(last + after));
            cursor = next;
            reported.extend(changes);
        }
        assert!(
            reported.contains(&"growing.csv".to_string()),
            "{reported:?}"
        );
        assert!(provider.files_waiting_for_writer().is_empty());
    }

    #[test]
    fn a_page_cut_at_its_limit_says_that_more_changes_follow() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        fs::create_dir_all(&cloud).expect("cloud root");
        let (provider, feed) = FilesystemProvider::with_manual_feed(
            &cloud,
            Arc::new(NativeFilesystemCapabilities::for_current_host()),
        )
        .expect("provider");
        let cloud = vapor_shared::paths::canonicalize(&cloud).expect("canonical cloud");
        feed.set_poll_time(poll_time(0));
        let ChangesPoll::Page(baseline) = provider.poll_changes(None, 100).expect("baseline")
        else {
            panic!("a baseline is a page");
        };
        assert!(!baseline.has_more);
        for name in ["a.txt", "b.txt", "c.txt"] {
            let path = cloud.join(name);
            fs::write(&path, name).expect("a file");
            feed.emit_created(&path, poll_time(0));
        }
        let (_, cursor) = changes_at(&provider, &feed, &baseline.next_cursor, poll_time(0));
        feed.set_poll_time(poll_time(1_000));
        let page = |cursor: &str| match provider.poll_changes(Some(cursor), 2).expect("poll") {
            ChangesPoll::Page(page) => page,
            ChangesPoll::CursorExpired => panic!("the cursor expired"),
        };

        let first = page(&cursor);
        assert_eq!((first.changes.len(), first.has_more), (2, true));
        let last = page(&first.next_cursor);
        assert_eq!((last.changes.len(), last.has_more), (1, false));
    }

    #[test]
    fn a_download_that_found_its_file_changed_waits_for_the_report_of_the_file() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        fs::create_dir_all(&cloud).expect("cloud root");
        let (provider, feed) = FilesystemProvider::with_manual_feed(
            &cloud,
            Arc::new(NativeFilesystemCapabilities::for_current_host()),
        )
        .expect("provider");
        let cloud = vapor_shared::paths::canonicalize(&cloud).expect("canonical cloud");
        let source = cloud.join("big.bin");
        feed.set_poll_time(poll_time(0));
        let ChangesPoll::Page(baseline) = provider.poll_changes(None, 100).expect("baseline")
        else {
            panic!("a baseline is a page");
        };
        fs::write(&source, vec![1_u8; 64 * 1024]).expect("first piece");
        feed.emit_created(&source, poll_time(0));
        let (_, cursor) = changes_at(&provider, &feed, &baseline.next_cursor, poll_time(0));
        let (reported, cursor) = changes_at(&provider, &feed, &cursor, poll_time(1_000));
        assert_eq!(reported, ["big.bin"]);

        // The download begins on a file that stays the same, and the
        // program writes again while it is read.
        feed.set_poll_time(poll_time(1_500));
        let mut session = provider
            .begin_download(DownloadRequest {
                remote_path: RemotePath::new("big.bin").expect("path"),
                destination: dir.path().join("big.staged"),
            })
            .expect("download session");
        let mut writer = fs::OpenOptions::new()
            .append(true)
            .open(&source)
            .expect("writer");
        writer.write_all(&[2_u8; 1024]).expect("next piece");
        feed.emit_modified(&source, poll_time(1_500));
        let (outcome, _) = drive_as_the_engine_does(session.as_mut(), 8);
        let error = match outcome {
            Some(Err(error)) => error,
            other => panic!("the file changed while it was read: {other:?}"),
        };
        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::SourceChanged,
            "a wait with no try spent, which the report of the file ends"
        );

        // The report comes when the file stays the same; the engine
        // makes the waiting download due on it.
        let (changes, cursor) = changes_at(&provider, &feed, &cursor, poll_time(1_500));
        assert!(changes.is_empty(), "{changes:?}");
        let (changes, _) = changes_at(&provider, &feed, &cursor, poll_time(2_500));
        assert_eq!(changes, ["big.bin"]);
    }

    #[test]
    fn the_hash_check_of_a_cloud_file_that_another_program_writes_on_ends() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::create_dir_all(&cloud).expect("cloud root");
        let target = cloud.join("shared.bin");
        let synced = vec![3_u8; 256 * 1024];
        fs::write(&target, &synced).expect("synced version");
        let source = dir.path().join("shared.bin");
        fs::write(&source, b"the edit of this device").expect("local edit");
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: RemotePath::new("shared.bin").expect("path"),
                op_id: "op-guarded".to_string(),
                precondition: RemotePrecondition::HashEquals(hash_hex_of_bytes(&synced)),
            })
            .expect("upload session");

        // Another program writes on in the cloud faster than the check
        // reads: a small step each time, a large piece between steps.
        let mut writer = fs::OpenOptions::new()
            .append(true)
            .open(&target)
            .expect("writer");
        let mut outcome = None;
        for _ in 0..64 {
            writer.write_all(&[4_u8; 128 * 1024]).expect("piece");
            match session.step(64 * 1024) {
                Ok(TransferStep::Progressed { .. }) => {}
                Ok(TransferStep::Completed(_)) => panic!("an upload over a version that changed"),
                Err(error) => {
                    outcome = Some(error);
                    break;
                }
            }
        }
        let error = outcome.expect("the check ends in a few steps");
        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::PreconditionFailed,
            "{}",
            error.message
        );
    }

    #[test]
    fn a_download_whose_cloud_file_grows_while_it_is_read_ends_in_whole_steps() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::create_dir_all(&cloud).expect("cloud root");
        let source = cloud.join("big.bin");
        fs::write(&source, vec![1_u8; 256 * 1024]).expect("first piece");
        let destination = dir.path().join("big.staged");
        let mut session = provider
            .begin_download(DownloadRequest {
                remote_path: RemotePath::new("big.bin").expect("remote path"),
                destination: destination.clone(),
            })
            .expect("download session");
        // Another program writes on while the download runs.
        let mut writer = fs::OpenOptions::new()
            .append(true)
            .open(&source)
            .expect("writer");
        writer
            .write_all(&vec![2_u8; 4 * 1024 * 1024])
            .expect("next piece");

        let (outcome, budgets) = drive_as_the_engine_does(session.as_mut(), 64);
        let tiny = budgets.iter().filter(|budget| **budget < 64 * 1024).count();
        assert!(
            outcome.is_some() && tiny <= 1,
            "the download must end in a few steps of whole chunks; {} steps, {tiny} of them \
             under 64 KiB, the first budgets {:?}",
            budgets.len(),
            &budgets[..budgets.len().min(6)]
        );
        // What the session read is no version of the file: the file
        // changed while it was read.
        let error = match outcome.expect("an outcome") {
            Ok(done) => panic!(
                "a file that changed while it was read must not complete; it completed with {} bytes",
                done.bytes_total
            ),
            Err(error) => error,
        };
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::SourceChanged);
    }

    #[test]
    fn an_upload_whose_local_file_grows_while_it_is_read_ends_in_whole_steps_and_lands_nothing() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let source = dir.path().join("big.bin");
        fs::write(&source, vec![1_u8; 256 * 1024]).expect("first piece");
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source.clone(),
                remote_path: RemotePath::new("big.bin").expect("remote path"),
                op_id: "op-growing-1".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .expect("upload session");
        let mut writer = fs::OpenOptions::new()
            .append(true)
            .open(&source)
            .expect("writer");
        writer
            .write_all(&vec![2_u8; 4 * 1024 * 1024])
            .expect("next piece");

        let (outcome, budgets) = drive_as_the_engine_does(session.as_mut(), 64);
        let tiny = budgets.iter().filter(|budget| **budget < 64 * 1024).count();
        assert!(
            outcome.is_some() && tiny <= 1,
            "the upload must end in a few steps of whole chunks; {} steps, {tiny} of them \
             under 64 KiB, the first budgets {:?}",
            budgets.len(),
            &budgets[..budgets.len().min(6)]
        );
        let error = match outcome.expect("an outcome") {
            Ok(done) => panic!(
                "a file that changed while it was read must not land; it landed with {} bytes",
                done.bytes_total
            ),
            Err(error) => error,
        };
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::SourceChanged);
        assert!(
            !cloud.join("big.bin").exists(),
            "no version that the device never held may reach the cloud"
        );
    }

    #[test]
    fn an_upload_whose_file_is_saved_unseen_while_it_is_read_lands_nothing() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let source = dir.path().join("big.bin");
        fs::write(&source, vec![1_u8; 1024 * 1024]).expect("the planned version");
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source.clone(),
                remote_path: RemotePath::new("big.bin").expect("remote path"),
                op_id: "op-unseen-1".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .expect("upload session");
        assert!(matches!(
            session.step(64 * 1024).expect("the first bytes"),
            TransferStep::Progressed { .. }
        ));
        // A save of a part that is not read yet, with the size and the
        // time of the file as they were: only the hash can tell.
        let time = fs::metadata(&source)
            .and_then(|metadata| metadata.modified())
            .expect("the time of the file");
        let mut writer = fs::OpenOptions::new()
            .write(true)
            .open(&source)
            .expect("writer");
        std::io::Seek::seek(&mut writer, std::io::SeekFrom::Start(512 * 1024)).expect("seek");
        writer.write_all(&[2_u8; 64]).expect("the later save");
        writer.set_modified(time).expect("the time as it was");
        drop(writer);

        let error = loop {
            match session.step(256 * 1024) {
                Ok(TransferStep::Progressed { .. }) => {}
                Ok(TransferStep::Completed(done)) => panic!(
                    "bytes that were not planned must not land; {} bytes landed",
                    done.bytes_total
                ),
                Err(error) => break error,
            }
        };
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::SourceChanged);
        assert!(
            !cloud.join("big.bin").exists(),
            "no version that the engine did not plan may reach the cloud"
        );
        assert_eq!(
            provider
                .stat(&RemotePath::new("big.bin").expect("remote path"))
                .expect("stat"),
            None
        );
    }

    #[test]
    fn download_of_missing_remote_reports_not_found() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let provider = provider_at(&dir.path().join("cloud"));
        let result = provider.begin_download(DownloadRequest {
            remote_path: RemotePath::new("missing.txt").expect("remote path"),
            destination: dir.path().join("staging/missing.txt"),
        });
        let error = match result {
            Ok(_) => panic!("missing remote must fail"),
            Err(error) => error,
        };
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::NotFound);
    }

    #[test]
    fn delete_removes_payload_and_reports_not_found_when_gone() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::write(cloud.join("a.txt"), b"x").expect("seed");

        provider
            .delete(&RemotePath::new("a.txt").expect("path"), "op-5", None)
            .expect("delete succeeds");
        assert!(!cloud.join("a.txt").exists());

        let error = provider
            .delete(&RemotePath::new("a.txt").expect("path"), "op-6", None)
            .expect_err("second delete reports not found");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::NotFound);
    }

    /// What the trash of the cloud root at `cloud` holds: the content
    /// of each file, by its path under the day. A test must not name
    /// the day: a run can cross midnight.
    fn trashed_files(cloud: &Path) -> Vec<(String, Vec<u8>)> {
        fn walk(folder: &Path, day: &Path, found: &mut Vec<(String, Vec<u8>)>) {
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, day, found);
                } else {
                    let under_day = path.strip_prefix(day).expect("under the day");
                    found.push((
                        under_day.to_string_lossy().replace('\\', "/"),
                        fs::read(&path).expect("a trashed file"),
                    ));
                }
            }
        }
        let trash = cloud_trash_root(&vapor_shared::paths::canonicalize(cloud).expect("root"));
        let mut found = Vec::new();
        for day in fs::read_dir(trash).into_iter().flatten().flatten() {
            walk(&day.path(), &day.path(), &mut found);
        }
        found.sort();
        found
    }

    #[test]
    fn a_deleted_file_waits_in_the_trash_of_the_cloud_root_when_the_engine_says_how_long() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        let path = RemotePath::new("docs/report.txt").expect("path");
        let file = cloud.join("docs/report.txt");
        fs::create_dir_all(cloud.join("docs")).expect("folder");

        fs::write(&file, b"first").expect("seed");
        provider.delete(&path, "op-1", None).expect("delete");
        assert!(!file.exists(), "the file left the cloud folder");
        assert_eq!(
            trashed_files(&cloud),
            vec![("docs/report.txt".to_string(), b"first".to_vec())],
            "under the day, at the path it had"
        );
        assert!(
            provider
                .enumerate(&RemotePath::root())
                .expect("listing")
                .iter()
                .all(|entry| entry.path.as_str() == "docs"),
            "no listing shows the trash"
        );

        // The same name, deleted again on the same day: both versions
        // stay, each under the name it had.
        fs::write(&file, b"second").expect("made again");
        provider.delete(&path, "op-2", None).expect("delete again");
        let kept = trashed_files(&cloud);
        assert_eq!(kept.len(), 2);
        assert!(kept.contains(&("docs/report.txt".to_string(), b"first".to_vec())));
        assert!(
            kept.iter()
                .any(|(path, bytes)| path.ends_with("/docs/report.txt") && bytes == b"second"),
            "{kept:?}"
        );

        let gone = provider
            .delete(&path, "op-3", None)
            .expect_err("nothing to delete");
        assert_eq!(gone.kind, vapor_shared::ProviderErrorKind::NotFound);

        // The user turned the trash off: a deletion is for good.
        provider.set_deleted_retention(None);
        fs::write(&file, b"third").expect("made again");
        provider
            .delete(&path, "op-4", None)
            .expect("delete for good");
        assert!(!file.exists());
        assert_eq!(trashed_files(&cloud).len(), 2);
    }

    #[test]
    fn the_trash_of_the_cloud_root_takes_a_file_whatever_it_already_holds() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        let delete =
            |path: &str| provider.delete(&RemotePath::new(path).expect("path"), "op", None);

        // A file is deleted, a folder takes its name, and a file of
        // that folder is deleted: the trash holds a file where the
        // second one needs a folder.
        fs::write(cloud.join("notes"), b"a file").expect("seed");
        delete("notes").expect("delete the file");
        fs::create_dir(cloud.join("notes")).expect("a folder of the same name");
        fs::write(cloud.join("notes/today.txt"), b"in the folder").expect("seed");
        delete("notes/today.txt").expect("delete the file of the folder");

        // A name as long as a name can be, deleted two times.
        let long = "n".repeat(255);
        for body in [b"one", b"two"] {
            fs::write(cloud.join(&long), body).expect("seed");
            delete(&long).expect("delete the long name");
        }

        let kept = trashed_files(&cloud);
        let holds = |tail: &str, body: &[u8]| {
            kept.iter()
                .any(|(path, bytes)| path.ends_with(tail) && bytes == body)
        };
        assert_eq!(kept.len(), 4, "{kept:?}");
        assert!(holds("notes", b"a file"));
        assert!(holds("notes/today.txt", b"in the folder"));
        assert!(holds(&long, b"one") && holds(&long, b"two"));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_leave_its_folder_gets_no_folder_of_its_own_in_the_trash() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        fs::create_dir_all(cloud.join("locked")).expect("folder");
        fs::write(cloud.join("locked/a.txt"), b"kept").expect("seed");
        let path = RemotePath::new("locked/a.txt").expect("path");

        // Nothing leaves a folder that cannot be written. The place in
        // the trash is free, so a folder of its own would not help,
        // and each try would leave one.
        let writable = fs::metadata(cloud.join("locked"))
            .expect("stat")
            .permissions();
        fs::set_permissions(cloud.join("locked"), fs::Permissions::from_mode(0o555))
            .expect("lock the folder");
        // Root writes into a folder whatever its mode says: then
        // nothing is refused, and there is nothing to see.
        let probe = cloud.join("locked/probe");
        let writable_anyway = fs::write(&probe, b"").is_ok();
        let _ = fs::remove_file(&probe);
        if writable_anyway {
            fs::set_permissions(cloud.join("locked"), writable).expect("unlock");
            return;
        }
        let refused: Vec<_> = (0..3).map(|_| provider.delete(&path, "op", None)).collect();
        fs::set_permissions(cloud.join("locked"), writable).expect("unlock");

        for outcome in refused {
            let error = outcome.expect_err("the file cannot be moved");
            assert_ne!(error.kind, vapor_shared::ProviderErrorKind::NotFound);
        }
        assert_eq!(
            fs::read(cloud.join("locked/a.txt")).expect("still there"),
            b"kept"
        );
        let trash = cloud_trash_root(&vapor_shared::paths::canonicalize(&cloud).expect("root"));
        let own_folders = fs::read_dir(trash)
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|day| fs::read_dir(day.path()).into_iter().flatten().flatten())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with('~'))
            .count();
        assert_eq!(own_folders, 0);
        assert_eq!(trashed_files(&cloud), vec![]);
    }

    #[test]
    fn a_trash_that_cannot_be_made_keeps_the_file_in_the_cloud_root() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        // Something else has the place of the trash.
        fs::create_dir_all(cloud.join(".vapor")).expect("the folder of Vapor");
        fs::write(cloud.join(".vapor/cloud-trash"), b"not a folder").expect("in the way");
        fs::write(cloud.join("kept.txt"), b"kept").expect("seed");

        let error = provider
            .delete(&RemotePath::new("kept.txt").expect("path"), "op-1", None)
            .expect_err("no trash, no deletion");

        assert_ne!(
            error.kind,
            vapor_shared::ProviderErrorKind::NotFound,
            "the engine must not read this as a file that is gone"
        );
        assert_eq!(
            fs::read(cloud.join("kept.txt")).expect("still there"),
            b"kept"
        );
    }

    /// The entry that a caller holds after a look at `path`.
    fn seen_at(provider: &FilesystemProvider, path: &RemotePath) -> RemoteEntry {
        provider.stat(path).expect("stat").expect("an object")
    }

    #[test]
    fn a_delete_removes_the_file_that_the_caller_saw() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        let path = RemotePath::new("docs/report.txt").expect("path");
        fs::create_dir_all(cloud.join("docs")).expect("folder");
        fs::write(cloud.join("docs/report.txt"), b"seen").expect("seed");
        let seen = seen_at(&provider, &path);

        assert_eq!(
            provider.delete(&path, "op-1", Some(&seen)).expect("delete"),
            DeleteOutcome::Removed
        );

        assert!(!cloud.join("docs/report.txt").exists());
        assert_eq!(
            trashed_files(&cloud),
            vec![("docs/report.txt".to_string(), b"seen".to_vec())]
        );
    }

    #[test]
    fn a_delete_puts_back_a_file_that_is_not_the_one_the_caller_saw() {
        for trash_is_on in [true, false] {
            let dir = tempfile::TempDir::new().expect("temp dir");
            let cloud = dir.path().join("cloud");
            let provider = provider_at(&cloud);
            provider.set_deleted_retention(
                trash_is_on.then(|| std::time::Duration::from_secs(30 * 86_400)),
            );
            let path = RemotePath::new("docs/report.txt").expect("path");
            let file = cloud.join("docs/report.txt");
            fs::create_dir_all(cloud.join("docs")).expect("folder");
            fs::write(&file, b"seen").expect("seed");
            let seen = seen_at(&provider, &path);
            // Another device writes the file after the look.
            fs::write(&file, b"written after the look").expect("the other writer");

            assert_eq!(
                provider.delete(&path, "op-1", Some(&seen)).expect("delete"),
                DeleteOutcome::NotAsSeen,
                "trash on: {trash_is_on}"
            );

            assert_eq!(
                fs::read(&file).expect("at its name"),
                b"written after the look",
                "trash on: {trash_is_on}"
            );
            assert_eq!(trashed_files(&cloud), vec![], "trash on: {trash_is_on}");
            if !trash_is_on {
                assert!(
                    !cloud.join(".vapor").exists(),
                    "with the trash off the comparison leaves no folder"
                );
            }
        }
    }

    #[test]
    fn a_delete_compares_the_modification_time_of_a_file_of_the_same_size() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        let path = RemotePath::new("a.txt").expect("path");
        let file = cloud.join("a.txt");
        fs::write(&file, b"one").expect("seed");
        let seen = seen_at(&provider, &path);
        fs::write(&file, b"two").expect("the other writer");
        fs::File::options()
            .write(true)
            .open(&file)
            .expect("open")
            .set_modified(seen.modified_at + std::time::Duration::from_secs(5))
            .expect("a later time");

        assert_eq!(
            provider.delete(&path, "op-1", Some(&seen)).expect("delete"),
            DeleteOutcome::NotAsSeen
        );
        assert_eq!(fs::read(&file).expect("at its name"), b"two");
    }

    /// The removal of the folder saw it empty while the file was out of it.
    #[test]
    fn a_file_on_its_way_back_makes_its_folder_again() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let root = vapor_shared::paths::canonicalize(&cloud).expect("root");
        let file = root.join("box/one.txt");
        fs::create_dir(root.join("box")).expect("folder");
        fs::write(&file, b"saved in that moment").expect("seed");
        let taken_root = provider.taken_root(&root);
        let open = taken_root.open().expect("open");
        let taken = provider
            .comparing
            .take_in(&open, &file, Path::new("box/one.txt"))
            .expect("taken out");
        let folder = RemotePath::new("box").expect("path");
        let seen = provider.stat(&folder).expect("stat").expect("the folder");
        assert_eq!(
            provider
                .delete(&folder, "op-1", Some(&seen))
                .expect("delete"),
            DeleteOutcome::Removed
        );

        provider
            .put_back(&taken_root, &taken, &file, deletions::When::InTheDeletion)
            .expect("way back");

        assert_eq!(fs::read(&file).expect("back"), b"saved in that moment");
    }

    #[test]
    fn a_file_on_its_way_back_replaces_no_newer_file_and_becomes_a_copy_next_to_it() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let root = vapor_shared::paths::canonicalize(&cloud).expect("root");
        let file = root.join("a.txt");
        fs::write(&file, b"taken out").expect("seed");
        let taken = provider
            .comparing
            .take_in(
                &provider.taken_root(&root).open().expect("open"),
                &file,
                Path::new("a.txt"),
            )
            .expect("taken out");
        fs::write(&file, b"newer").expect("a write got the name first");

        assert_eq!(
            provider
                .put_back(
                    &provider.taken_root(&provider.canonical_root().expect("root")),
                    &taken,
                    &file,
                    deletions::When::InTheDeletion,
                )
                .expect("way back"),
            DeleteOutcome::NotAsSeen
        );

        assert_eq!(fs::read(&file).expect("the newer file"), b"newer");
        // The trash holds no file that no listing shows: the version
        // is a copy that syncs.
        assert_eq!(trashed_files(&cloud), Vec::new());
        let copies: Vec<_> = fs::read_dir(&root)
            .expect("listing")
            .flatten()
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.starts_with("a~conflict-replaced-") && name.ends_with(".txt")
            })
            .map(|entry| fs::read(entry.path()).expect("a copy"))
            .collect();
        assert_eq!(copies, vec![b"taken out".to_vec()]);
    }

    /// Each file in the trash of the cloud root at `cloud`, by the
    /// bytes of its name, with its content.
    #[cfg(unix)]
    fn trashed_by_name_bytes(cloud: &Path) -> Vec<(Vec<u8>, Vec<u8>)> {
        fn walk(folder: &Path, found: &mut Vec<(Vec<u8>, Vec<u8>)>) {
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else {
                    found.push((
                        entry.file_name().as_encoded_bytes().to_vec(),
                        fs::read(&path).expect("a trashed file"),
                    ));
                }
            }
        }
        let mut found = Vec::new();
        walk(
            &cloud_trash_root(&vapor_shared::paths::canonicalize(cloud).expect("root")),
            &mut found,
        );
        found.sort();
        found
    }

    #[cfg(unix)]
    fn set_modified_ms(path: &Path, ms: u64) {
        fs::File::options()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(ms))
            .expect("a time");
    }

    #[cfg(unix)]
    #[test]
    fn a_compared_delete_keeps_a_folder_with_files_that_no_listing_shows() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        let path = RemotePath::new("docs").expect("path");
        fs::create_dir_all(cloud.join("docs")).expect("folder");
        let odd = cloud.join("docs/back\\slash.txt");
        fs::write(&odd, b"no sync path").expect("seed");
        set_modified_ms(&odd, 1_700_000_000_000);
        let seen = seen_at(&provider, &path);

        assert_eq!(
            provider.delete(&path, "op-1", Some(&seen)).expect("delete"),
            DeleteOutcome::KeptFor(vec![crate::UnlistedObject {
                id: hex_of(b"back\\slash.txt"),
                name: "back\\slash.txt".to_string(),
                modified_at_ms: 1_700_000_000_000,
                size: Some(12),
                folder: false,
            }])
        );
        assert_eq!(fs::read(&odd).expect("kept"), b"no sync path");
        assert!(trashed_by_name_bytes(&cloud).is_empty(), "nothing went");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_no_listing_shows_is_named_as_one_and_goes_with_all_it_holds() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        let path = RemotePath::new("docs").expect("path");
        let odd = cloud.join("docs/back\\slash");
        fs::create_dir_all(&odd).expect("folder");
        fs::write(odd.join("inside.txt"), b"in the odd folder").expect("seed");
        let seen = seen_at(&provider, &path);

        let named = match provider.delete(&path, "op-1", Some(&seen)).expect("delete") {
            DeleteOutcome::KeptFor(named) => named,
            other => panic!("the folder stays for the odd one: {other:?}"),
        };
        assert_eq!(named.len(), 1, "{named:?}");
        assert!(named[0].folder, "named as a folder: {named:?}");
        assert_eq!(named[0].id, hex_of(b"back\\slash"));

        let removal = provider
            .remove_unlisted(&path, &named, &|| true)
            .expect("removal");
        assert_eq!(removal.removed, named);
        assert!(!odd.exists(), "the folder left the cloud folder");
        assert_eq!(
            trashed_by_name_bytes(&cloud),
            vec![(b"inside.txt".to_vec(), b"in the odd folder".to_vec())],
            "it is in the trash with what it holds"
        );
    }

    #[cfg(unix)]
    #[test]
    fn only_a_named_object_that_did_not_change_goes_to_the_trash() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        let path = RemotePath::new("docs").expect("path");
        fs::create_dir_all(cloud.join("docs")).expect("folder");
        for (name, ms) in [("a\\1", 1_000), ("a\\2", 2_000), ("a\\3", 3_000)] {
            fs::write(cloud.join("docs").join(name), name.as_bytes()).expect("seed");
            set_modified_ms(&cloud.join("docs").join(name), ms);
        }
        let seen = seen_at(&provider, &path);
        let DeleteOutcome::KeptFor(mut named) =
            provider.delete(&path, "op-1", Some(&seen)).expect("delete")
        else {
            panic!("the folder is kept for what no listing shows");
        };
        named.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(named.len(), 3);

        // After the question: one changed, one got a name that syncs.
        set_modified_ms(&cloud.join("docs/a\\2"), 2_500);
        fs::rename(cloud.join("docs/a\\3"), cloud.join("docs/three")).expect("renamed");

        let removal = provider
            .remove_unlisted(&path, &named, &|| true)
            .expect("removal");
        assert_eq!(removal.removed, vec![named[0].clone()]);
        assert_eq!(
            removal.changed,
            vec![crate::UnlistedObject {
                modified_at_ms: 2_500,
                ..named[1].clone()
            }]
        );
        assert_eq!(removal.gone, vec![named[2].clone()]);
        assert_eq!(
            trashed_by_name_bytes(&cloud),
            vec![(b"a\\1".to_vec(), b"a\\1".to_vec())],
            "the name keeps its bytes in the trash"
        );
        assert!(cloud.join("docs/a\\2").exists(), "a changed object stays");
        assert!(cloud.join("docs/three").exists());
        // Each comparison ended, and its record with it.
        let mut held = Vec::new();
        for change in provider.take_follow_up_changes() {
            match change {
                crate::FollowUpChange::Started(record) => held.push(record),
                crate::FollowUpChange::Finished(record) => held.retain(|kept| kept != &record),
            }
        }
        assert_eq!(held, Vec::<String>::new());

        // Asked again, nothing more goes: the removed one is gone.
        let again = provider
            .remove_unlisted(&path, &named[..1], &|| true)
            .expect("again");
        assert_eq!(again.gone, vec![named[0].clone()]);
        assert!(again.removed.is_empty());

        // With the folder gone, every object is gone from it.
        fs::remove_dir_all(cloud.join("docs")).expect("folder gone");
        let none = provider
            .remove_unlisted(&path, &named, &|| true)
            .expect("no folder");
        assert_eq!(none.gone, named);
    }

    #[cfg(unix)]
    #[test]
    fn a_named_file_of_another_size_is_changed_and_stays() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        let path = RemotePath::new("docs").expect("path");
        let odd = cloud.join("docs/a\\1");
        fs::create_dir_all(cloud.join("docs")).expect("folder");
        fs::write(&odd, b"short").expect("seed");
        set_modified_ms(&odd, 1_000);
        let seen = seen_at(&provider, &path);
        let DeleteOutcome::KeptFor(named) =
            provider.delete(&path, "op-1", Some(&seen)).expect("delete")
        else {
            panic!("the folder is kept for what no listing shows");
        };

        // Written again with the same modification time.
        fs::write(&odd, b"a longer version").expect("another version");
        set_modified_ms(&odd, 1_000);

        let removal = provider
            .remove_unlisted(&path, &named, &|| true)
            .expect("removal");
        assert!(removal.removed.is_empty(), "{removal:?}");
        assert_eq!(removal.changed.len(), 1, "{removal:?}");
        assert_eq!(removal.changed[0].size, Some(16));
        assert_eq!(fs::read(&odd).expect("stays"), b"a longer version");
        assert!(trashed_by_name_bytes(&cloud).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_named_object_that_a_listing_shows_now_is_gone_and_stays() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        let path = RemotePath::new("docs").expect("path");
        fs::create_dir_all(cloud.join("docs")).expect("folder");
        let target = cloud.join("docs/target.txt");
        fs::write(&target, b"synced").expect("a file that syncs");
        let link = cloud.join("docs/link");
        std::os::unix::fs::symlink(&target, &link).expect("a link");
        let named = vec![unlisted_object(
            std::ffi::OsStr::new("link"),
            &fs::symlink_metadata(&link).expect("link"),
        )];

        // A plain file with the same name, time, and size takes the
        // place of the link. A listing shows it, and normal sync owns it.
        let mtime = fs::symlink_metadata(&link)
            .expect("link")
            .modified()
            .expect("time");
        fs::remove_file(&link).expect("unlink");
        let len = named[0].size.unwrap_or(0) as usize;
        fs::write(&link, vec![b'x'; len]).expect("a file");
        fs::File::options()
            .write(true)
            .open(&link)
            .expect("open")
            .set_modified(mtime)
            .expect("time");

        let removal = provider
            .remove_unlisted(&path, &named, &|| true)
            .expect("removal");
        assert_eq!(removal.gone, named, "{removal:?}");
        assert!(removal.removed.is_empty());
        assert!(link.is_file(), "the file stays");
        assert!(trashed_by_name_bytes(&cloud).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_named_object_that_the_volume_does_not_let_go_is_refused_and_stays() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        let path = RemotePath::new("docs").expect("path");
        let odd = cloud.join("docs/a\\1");
        fs::create_dir_all(cloud.join("docs")).expect("folder");
        fs::write(&odd, b"kept").expect("seed");
        let seen = seen_at(&provider, &path);
        let DeleteOutcome::KeptFor(named) =
            provider.delete(&path, "op-1", Some(&seen)).expect("delete")
        else {
            panic!("the folder is kept for what no listing shows");
        };
        let _ = provider.take_follow_up_changes();

        let writable = fs::metadata(cloud.join("docs"))
            .expect("stat")
            .permissions();
        fs::set_permissions(cloud.join("docs"), fs::Permissions::from_mode(0o555))
            .expect("lock the folder");
        // Root writes into a folder whatever its mode says: then
        // nothing is refused, and there is nothing to see.
        let probe = cloud.join("docs/probe");
        let writable_anyway = fs::write(&probe, b"").is_ok();
        let _ = fs::remove_file(&probe);
        let removal = (!writable_anyway).then(|| provider.remove_unlisted(&path, &named, &|| true));
        fs::set_permissions(cloud.join("docs"), writable).expect("unlock");
        let Some(removal) = removal else {
            return;
        };

        // A refusal ends the answer for this object: it is no error
        // that passes, which would try the answer again for ever.
        let removal = removal.expect("an answer");
        assert_eq!(removal.refused.len(), 1, "{removal:?}");
        assert_eq!(removal.refused[0].0, named[0]);
        assert!(removal.removed.is_empty());
        assert_eq!(fs::read(&odd).expect("stays"), b"kept");
        assert!(trashed_by_name_bytes(&cloud).is_empty());
        let mut held = Vec::new();
        for change in provider.take_follow_up_changes() {
            match change {
                crate::FollowUpChange::Started(record) => held.push(record),
                crate::FollowUpChange::Finished(record) => held.retain(|kept| kept != &record),
            }
        }
        assert_eq!(
            held,
            Vec::<String>::new(),
            "nothing moved, so no record stays"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_object_that_holds_a_disk_is_named_and_never_taken() {
        let (_dir, cloud, provider, mounts) = provider_with_mounts();
        for keep in [Some(std::time::Duration::from_secs(30 * 86_400)), None] {
            provider.set_deleted_retention(keep);
            let path = remote("plans");
            let odd = cloud.join("plans/back\\slash");
            fs::create_dir_all(odd.join("disk")).expect("folders");
            fs::write(odd.join("disk/on-the-disk.txt"), b"on another disk").expect("seed");
            fs::write(odd.join("note.txt"), b"beside the disk").expect("seed");
            mounts.mount(odd.join("disk"));
            let seen = seen_at(&provider, &path);

            let named = match provider.delete(&path, "op-1", Some(&seen)).expect("delete") {
                DeleteOutcome::KeptFor(named) => named,
                other => panic!("the folder stays: {other:?}"),
            };
            assert_eq!(named.len(), 1, "{named:?}");
            assert!(named[0].folder);
            let removal = provider
                .remove_unlisted(&path, &named, &|| true)
                .expect("removal");
            assert!(removal.removed.is_empty(), "{removal:?}");
            assert_eq!(removal.refused.len(), 1, "{removal:?}");
            assert_eq!(removal.refused[0].0, named[0]);

            // A mirror waits for the disk to leave, and takes nothing.
            let error = provider
                .delete(&path, "op-2", None)
                .expect_err("the mirror waits");
            assert_eq!(
                error.kind,
                vapor_shared::ProviderErrorKind::Transient,
                "{error}"
            );
            assert_eq!(
                fs::read(odd.join("disk/on-the-disk.txt")).expect("stays"),
                b"on another disk"
            );
            assert_eq!(
                fs::read(odd.join("note.txt")).expect("stays"),
                b"beside the disk"
            );
            assert!(trashed_by_name_bytes(&cloud).is_empty(), "{keep:?}");

            mounts.unmount(&odd.join("disk"));
            fs::remove_dir_all(cloud.join("plans")).expect("clean up");
        }
    }

    /// A mirror removes a folder with an object of the name `name` in
    /// it: the object waits in the trash of the cloud root under the
    /// bytes of its name, the folder is gone, and the deletion ends.
    #[cfg(unix)]
    fn a_mirror_takes_the_object_named(name: &std::ffi::OsStr) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(Some(std::time::Duration::from_secs(30 * 86_400)));
        let path = RemotePath::new("docs").expect("path");
        fs::create_dir_all(cloud.join("docs")).expect("folder");
        fs::write(cloud.join("docs").join(name), b"never synced").expect("seed");

        assert_eq!(
            provider
                .delete(&path, "op-1", None)
                .expect("the deletion ends"),
            DeleteOutcome::Removed
        );
        assert!(!cloud.join("docs").exists(), "the folder is gone");
        assert_eq!(
            trashed_by_name_bytes(&cloud),
            vec![(name.as_encoded_bytes().to_vec(), b"never synced".to_vec())]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_mirror_takes_a_name_with_a_backslash_into_the_trash_with_its_folder() {
        a_mirror_takes_the_object_named(std::ffi::OsStr::new("back\\slash.txt"));
    }

    // macOS refuses a name that is not valid UTF-8.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_mirror_takes_a_name_that_is_not_utf8_into_the_trash_with_its_folder() {
        use std::os::unix::ffi::OsStrExt;
        a_mirror_takes_the_object_named(std::ffi::OsStr::from_bytes(b"bad\xff.txt"));
    }

    #[test]
    fn a_delete_keeps_a_folder_that_holds_something_the_caller_did_not_see() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let path = RemotePath::new("docs").expect("path");
        fs::create_dir_all(cloud.join("docs")).expect("folder");
        let seen = seen_at(&provider, &path);
        fs::write(cloud.join("docs/new.txt"), b"arrived after the look").expect("a new file");

        assert_eq!(
            provider.delete(&path, "op-1", Some(&seen)).expect("delete"),
            DeleteOutcome::NotAsSeen
        );
        assert_eq!(
            fs::read(cloud.join("docs/new.txt")).expect("kept"),
            b"arrived after the look"
        );

        fs::remove_file(cloud.join("docs/new.txt")).expect("empty again");
        assert_eq!(
            provider.delete(&path, "op-2", Some(&seen)).expect("delete"),
            DeleteOutcome::Removed
        );
        assert!(!cloud.join("docs").exists());
    }

    #[test]
    fn a_delete_keeps_an_object_of_another_kind_than_the_caller_saw() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let path = RemotePath::new("thing").expect("path");
        fs::write(cloud.join("thing"), b"a file").expect("seed");
        let seen_file = seen_at(&provider, &path);
        fs::remove_file(cloud.join("thing")).expect("gone");
        fs::create_dir_all(cloud.join("thing")).expect("a folder has the name now");

        assert_eq!(
            provider
                .delete(&path, "op-1", Some(&seen_file))
                .expect("delete"),
            DeleteOutcome::NotAsSeen
        );
        assert!(cloud.join("thing").is_dir());

        let seen_folder = seen_at(&provider, &path);
        fs_ops::remove_empty_folder(&cloud.join("thing")).expect("gone");
        fs::write(cloud.join("thing"), b"a file again").expect("a file has the name now");
        assert_eq!(
            provider
                .delete(&path, "op-2", Some(&seen_folder))
                .expect("delete"),
            DeleteOutcome::NotAsSeen
        );
        assert_eq!(
            fs::read(cloud.join("thing")).expect("kept"),
            b"a file again"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_delete_keeps_a_link_that_has_the_name_of_the_file_the_caller_saw() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        let path = RemotePath::new("thing").expect("path");
        fs::write(cloud.join("thing"), b"a file").expect("seed");
        let seen_file = seen_at(&provider, &path);
        // A link that leads out of the cloud folder is refused before
        // this point. This one leads to a file in the folder.
        let other = cloud.join("other.txt");
        fs::write(&other, b"another file of the folder").expect("target");
        fs::remove_file(cloud.join("thing")).expect("gone");
        std::os::unix::fs::symlink(&other, cloud.join("thing")).expect("a link has the name");

        assert_eq!(
            provider
                .delete(&path, "op-1", Some(&seen_file))
                .expect("delete"),
            DeleteOutcome::NotAsSeen
        );
        assert!(
            fs::symlink_metadata(cloud.join("thing")).is_ok_and(|link| link.is_symlink()),
            "a link that no deletion compared was removed"
        );
        assert!(other.is_file());
    }

    #[test]
    fn a_compared_delete_with_the_trash_off_is_for_good_and_leaves_no_folder() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        provider.set_deleted_retention(None);
        let path = RemotePath::new("docs/report.txt").expect("path");
        fs::create_dir_all(cloud.join("docs")).expect("folder");
        fs::write(cloud.join("docs/report.txt"), b"seen").expect("seed");
        let seen = seen_at(&provider, &path);

        assert_eq!(
            provider.delete(&path, "op-1", Some(&seen)).expect("delete"),
            DeleteOutcome::Removed
        );

        assert!(!cloud.join("docs/report.txt").exists());
        assert!(!cloud.join(".vapor").exists());
    }

    #[test]
    fn the_trash_of_the_cloud_root_loses_the_days_that_are_past_the_retention() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        let trash = cloud_trash_root(root);
        let day = std::time::Duration::from_secs(86_400);
        let now = SystemTime::UNIX_EPOCH + day * 20_000;
        let folder_of = |days_ago: u32| trash.join(cloud_trash_day(now - day * days_ago));
        for days_ago in [0, 6, 7, 8, 40] {
            fs::create_dir_all(folder_of(days_ago)).expect("day");
            fs::write(folder_of(days_ago).join("file.txt"), b"x").expect("file");
        }
        // A day after `now` (the clock went back), and a folder that
        // is no day of this trash.
        let tomorrow = trash.join(cloud_trash_day(now + day));
        fs::create_dir_all(&tomorrow).expect("tomorrow");
        fs::create_dir_all(trash.join("notes")).expect("another folder");

        let edge = cloud_trash::TrashEdge::read(
            root,
            &vapor_platform::InMemoryMountTable::new([PathBuf::from("/")]),
            NameRule::Exact,
        )
        .expect("the trash");
        assert_eq!(purge_cloud_trash(root, &edge, day * 7, now), 2);

        for days_ago in [0, 6, 7] {
            assert!(folder_of(days_ago).is_dir(), "{days_ago} days ago is kept");
        }
        for days_ago in [8, 40] {
            assert!(
                !folder_of(days_ago).exists(),
                "{days_ago} days ago is purged"
            );
        }
        assert!(tomorrow.is_dir());
        assert!(trash.join("notes").is_dir());
    }

    #[test]
    fn deleting_a_directory_reaps_only_vapor_internal_leftovers() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        // A crash mid-upload left a staging temp; a deleted file left its
        // side-file. Neither shows in listings, so the engine cannot
        // delete them, and neither is user content.
        fs::create_dir_all(cloud.join("gone")).expect("dirs");
        fs::write(cloud.join("gone/.vapor-tmp-orphan"), b"partial").expect("temp");
        fs::write(cloud.join("gone/old.txt.vapor-meta.json"), b"{}").expect("side");
        provider
            .delete(&RemotePath::new("gone").expect("path"), "op-1", None)
            .expect("an empty-but-for-internals directory deletes");
        assert!(!cloud.join("gone").exists());

        // User content is never reaped.
        fs::create_dir_all(cloud.join("kept")).expect("dirs");
        fs::write(cloud.join("kept/.vapor-tmp-orphan"), b"partial").expect("temp");
        fs::write(cloud.join("kept/user.txt"), b"mine").expect("user");
        assert_eq!(
            provider
                .delete(&RemotePath::new("kept").expect("path"), "op-2", None)
                .expect("a directory with user content stays"),
            DeleteOutcome::NotAsSeen
        );
        assert!(cloud.join("kept/user.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_listing_reports_the_names_that_cannot_be_a_sync_path() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::create_dir_all(cloud.join("docs")).expect("dirs");
        fs::write(cloud.join("docs/fine.txt"), b"a").expect("seed");
        fs::write(cloud.join("docs/back\\slash.txt"), b"b").expect("seed");

        let docs = RemotePath::new("docs").expect("path");
        // It says so at every listing: the engine asks while the name
        // is there and stops when it is gone.
        for _ in 0..2 {
            let listing = provider.enumerate_with_unsyncable(&docs).expect("listing");
            let names: Vec<&str> = listing.entries.iter().map(|e| e.path.as_str()).collect();
            assert_eq!(names, vec!["docs/fine.txt"], "it is no entry");
            assert_eq!(listing.unsyncable.len(), 1);
            assert_eq!(listing.unsyncable[0].name, "back\\slash.txt");
            assert!(listing.unsyncable[0].reason.contains("backslash"));
        }
        assert_eq!(provider.enumerate(&docs).expect("entries").len(), 1);

        fs::rename(
            cloud.join("docs/back\\slash.txt"),
            cloud.join("docs/slash.txt"),
        )
        .expect("rename");
        let listing = provider.enumerate_with_unsyncable(&docs).expect("listing");
        assert!(listing.unsyncable.is_empty());
        assert_eq!(listing.entries.len(), 2);
    }

    #[test]
    fn enumerate_lists_files_and_directories_but_hides_internal_files() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::create_dir_all(cloud.join("sub")).expect("dirs");
        fs::write(cloud.join("a.txt"), b"a").expect("seed");
        fs::write(cloud.join(".vapor-tmp-inflight"), b"tmp").expect("seed temp");
        fs::write(cloud.join("a.txt.vapor-meta.json"), b"{}").expect("seed side-file");

        let entries = provider.enumerate(&RemotePath::root()).expect("enumerate");
        let names: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(names, vec!["a.txt", "sub"]);
        assert_eq!(entries[0].kind, RemoteEntryKind::File);
        assert_eq!(entries[1].kind, RemoteEntryKind::Directory);
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_in_the_cloud_folder_is_not_an_object() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::write(cloud.join("a.txt"), b"a").expect("seed");
        let status = std::process::Command::new("mkfifo")
            .arg(cloud.join("pipe"))
            .status()
            .expect("mkfifo");
        assert!(status.success(), "mkfifo must succeed");

        let entries = provider.enumerate(&RemotePath::root()).expect("enumerate");
        let names: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(names, vec!["a.txt"], "the listing skips the pipe");
        // No call opens the pipe: an open would wait for a writer and
        // never return. The same for a pipe that took the name of a folder.
        for path in ["pipe", "pipe/in.txt"] {
            assert_no_object_at(&provider, path, &dir.path().join("staging"));
        }
        // It took the name of a file since the engine looked at it.
        let source = dir.path().join("source.txt");
        fs::write(&source, b"new").expect("source");
        let error = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: crate::PlannedHash::new(hash_hex_of_bytes(b"new")).expect("hash"),
                local_source: source,
                remote_path: RemotePath::new("pipe").expect("path"),
                op_id: "op-pipe".to_string(),
                precondition: RemotePrecondition::HashEquals(hash_hex_of_bytes(b"old")),
            })
            .map(drop)
            .expect_err("no file is there");
        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::PreconditionFailed
        );
    }

    // Symlink scope tests are Unix-only: creating symlinks on Windows
    // requires elevation, and the escape vector under test is a Unix
    // filesystem shape.
    #[cfg(unix)]
    #[test]
    fn scope_enforcement_rejects_symlink_escape() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).expect("outside dir");
        fs::write(outside.join("secret.txt"), b"secret").expect("seed outside");
        let provider = provider_at(&cloud);

        std::os::unix::fs::symlink(&outside, cloud.join("escape")).expect("symlink");
        // This one leads to the folder that holds the cloud folder.
        std::os::unix::fs::symlink(dir.path(), cloud.join("home")).expect("symlink");
        for path in [
            "escape/secret.txt",
            "home/outside/secret.txt",
            "home/new.txt",
        ] {
            let error = provider
                .stat(&RemotePath::new(path).expect("path"))
                .expect_err("symlink escape must be rejected");
            let kind = vapor_shared::ProviderErrorKind::Permanent;
            assert_eq!(error.kind, kind, "{path}");
            assert!(error.message.contains("escapes"), "{path}: {error}");
        }
    }

    /// That no call finds an object at `path`, and that a download of it
    /// makes no file.
    fn assert_no_object_at(provider: &FilesystemProvider, path: &str, staging: &Path) {
        let path = RemotePath::new(path).expect("path");
        assert_eq!(provider.stat(&path).expect("stat"), None);
        let hash = provider.content_hash(&path).map(|_| ());
        let download = provider
            .begin_download(DownloadRequest {
                remote_path: path,
                destination: staging.to_path_buf(),
            })
            .map(|_| ());
        for (call, outcome) in [("content_hash", hash), ("begin_download", download)] {
            assert_eq!(
                outcome.map_err(|error| error.kind),
                Err(vapor_shared::ProviderErrorKind::NotFound),
                "{call}"
            );
        }
        assert!(!staging.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_inside_the_root_is_no_object() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::write(cloud.join("real.txt"), b"real").expect("seed");
        std::os::unix::fs::symlink(cloud.join("real.txt"), cloud.join("link.txt"))
            .expect("symlink");

        assert_no_object_at(&provider, "link.txt", &dir.path().join("staging"));
    }

    #[test]
    fn a_path_under_a_file_is_no_object() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::write(cloud.join("mine"), b"a file").expect("seed");

        assert_no_object_at(&provider, "mine/a.txt", &dir.path().join("staging"));
    }

    #[test]
    fn manual_feed_provider_round_trips_operations() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        fs::create_dir_all(&cloud).expect("cloud root");
        let caps = Arc::new(InMemoryFilesystemCapabilities::new(
            true,
            CaseSensitivity::Insensitive,
        ));
        let (provider, _handle) =
            FilesystemProvider::with_manual_feed(&cloud, caps).expect("manual provider");
        assert_eq!(provider.name(), "filesystem");
        assert!(provider.capabilities().supports_remote_changes_feed);
    }

    #[test]
    fn another_spelling_of_a_name_is_another_object() {
        let dir = tempfile::TempDir::new().expect("dir");
        let provider = provider_at(dir.path());
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        fs::write(root.join("Report.txt"), b"payload").expect("seed");
        if fs::symlink_metadata(root.join("report.txt")).is_err() {
            // This volume keeps the two spellings apart by itself.
            return;
        }
        let other = RemotePath::new("report.txt").expect("path");

        assert_eq!(provider.stat(&other).expect("stat"), None);
        assert_eq!(
            provider.content_hash(&other).expect_err("hash").kind,
            vapor_shared::ProviderErrorKind::NotFound
        );
        assert_eq!(
            provider
                .delete(&other, "op", None)
                .expect_err("delete")
                .kind,
            vapor_shared::ProviderErrorKind::NotFound
        );
        assert!(root.join("Report.txt").exists(), "the stored object stays");
        let download = provider.begin_download(DownloadRequest {
            remote_path: other.clone(),
            destination: dir.path().join("out"),
        });
        assert_eq!(
            download.err().expect("download").kind,
            vapor_shared::ProviderErrorKind::NotFound
        );
    }

    /// The same for an object in a folder that the cloud folder stores under
    /// another spelling, also one that no step to lower case joins. A
    /// removal of `Strasse/a.txt` must not take `Straße/a.txt`.
    #[test]
    fn an_object_in_another_spelling_of_its_folder_is_another_object() {
        for (stored, asked) in [
            ("Photos", "photos"),
            ("Straße", "Strasse"),
            ("οδος", "ΟΔΟΣ"),
        ] {
            let dir = tempfile::TempDir::new().expect("dir");
            let provider = provider_at(dir.path());
            let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
            fs::create_dir(root.join(stored)).expect("folder");
            fs::write(root.join(stored).join("a.txt"), b"payload").expect("seed");
            if !root.join(asked).exists() {
                // This volume keeps the two names apart by itself.
                continue;
            }
            let other = RemotePath::new(format!("{asked}/a.txt")).expect("path");

            assert_eq!(provider.stat(&other).expect("stat"), None, "{asked}");
            assert_eq!(
                provider
                    .delete(&other, "op", None)
                    .expect_err("delete")
                    .kind,
                vapor_shared::ProviderErrorKind::NotFound,
                "{asked}"
            );
            assert!(root.join(stored).join("a.txt").exists(), "{stored} stays");
        }
    }

    #[test]
    fn an_entry_that_goes_while_its_path_is_resolved_is_looked_for_again() {
        let dir = tempfile::TempDir::new().expect("dir");
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        let file = root.join("a.txt");
        fs::write(&file, b"x").expect("seed");
        let remote = RemotePath::new("a.txt").expect("path");

        // The entry is gone for the first two looks, as in the middle
        // of a rename, and there for the third.
        let looks = std::cell::Cell::new(0);
        let flaky = |path: &Path| {
            looks.set(looks.get() + 1);
            if looks.get() <= 2 {
                Err(io::Error::from(io::ErrorKind::NotFound))
            } else {
                vapor_shared::paths::canonicalize(path)
            }
        };
        assert_eq!(
            canonical_existing_ancestor(&file, &flaky).expect("found"),
            (file.clone(), file.clone())
        );

        // It never comes back: that is a change under the daemon, to
        // try again later, and never a permanent failure of the path.
        let gone = |_: &Path| Err(io::Error::from(io::ErrorKind::NotFound));
        let error = canonical_existing_ancestor(&file, &gone).expect_err("gone");
        assert_eq!(
            scope_lookup_failure(&root, &remote, &error).kind,
            vapor_shared::ProviderErrorKind::Transient
        );
        // A share answers again, and a refused look is asked again, although it
        // can last. A name that is too long stays too long.
        use vapor_shared::ProviderErrorKind::{Permanent, Transient};
        for (error, kind, lasting) in [
            (io::ErrorKind::TimedOut, Transient, false),
            (io::ErrorKind::PermissionDenied, Transient, true),
            (io::ErrorKind::InvalidFilename, Permanent, false),
        ] {
            let failure = scope_lookup_failure(&root, &remote, &error.into());
            assert_eq!((failure.kind, failure.lasting), (kind, lasting), "{error}");
        }
        // Not even the root was there. With something of the path in the root, a
        // link leads out of it, also when it leads to a folder above the root.
        let above = root.parent().expect("a folder above");
        for (written, kind) in [(above, Transient), (&root.join("link"), Permanent)] {
            let failure = outside_the_root(&root, &remote, written, above);
            assert_eq!(failure.kind, kind, "{}", written.display());
        }
        // A root that is gone is its own state, whatever the error.
        assert_eq!(
            scope_lookup_failure(&root.join("no-root"), &remote, &error).kind,
            vapor_shared::ProviderErrorKind::CloudRootUnavailable
        );
    }

    #[test]
    fn an_upload_names_the_first_name_that_is_stored_under_another_spelling() {
        let dir = tempfile::TempDir::new().expect("dir");
        let provider = provider_at(dir.path());
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        fs::create_dir(root.join("Docs")).expect("dir");
        if fs::symlink_metadata(root.join("docs")).is_err() {
            // This volume keeps the two spellings apart by itself.
            return;
        }
        let source = dir.path().join("source.bin");
        fs::write(&source, b"payload").expect("source");
        let upload = |remote: &str| {
            provider.begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source.clone(),
                remote_path: RemotePath::new(remote).expect("path"),
                op_id: "op".to_string(),
                precondition: RemotePrecondition::None,
            })
        };

        // Written through, the file would land in `Docs/`, and `docs/a`
        // would then read as absent. Every file under the folder names
        // the folder, not itself.
        fs::create_dir(root.join("Docs/New")).expect("dir");
        fs::write(root.join("Docs/Report.txt"), b"stored").expect("file");
        for (remote, taken, stored) in [
            ("docs/a.txt", "docs", "Docs"),
            ("docs/deeper/still/a.txt", "docs", "Docs"),
            ("docs/new/a.txt", "docs", "Docs"),
            ("docs/Report.txt", "docs", "Docs"),
            ("Docs/new/a.txt", "Docs/new", "New"),
            ("Docs/new/deeper/a.txt", "Docs/new", "New"),
            ("Docs/report.txt", "Docs/report.txt", "Report.txt"),
        ] {
            let refused = upload(remote).err().expect("the name is taken");
            assert_eq!(
                refused.kind,
                vapor_shared::ProviderErrorKind::NameTaken,
                "{remote}"
            );
            assert_eq!(
                refused.taken.as_deref(),
                Some(&TakenName {
                    path: RemotePath::new(taken).expect("path"),
                    stored: stored.to_string(),
                }),
                "{remote}"
            );
        }
        assert_eq!(
            fs::read(root.join("Docs/Report.txt")).expect("the stored file"),
            b"stored",
            "a refused upload writes nothing"
        );
        assert!(upload("Docs/a.txt").is_ok(), "the stored spelling uploads");
        assert!(upload("Docs/other/a.txt").is_ok());
    }

    #[test]
    fn a_move_can_change_only_the_spelling_of_a_file_or_of_its_folder() {
        let dir = tempfile::TempDir::new().expect("dir");
        let provider = provider_at(dir.path());
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        fs::create_dir(root.join("photos")).expect("dir");
        fs::write(root.join("photos/report.txt"), b"payload").expect("seed");
        let look = |path: &str| provider.stat(&remote(path)).expect("stat").expect("there");
        let names = |directory: &Path| -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(directory)
                .expect("list")
                .map(|entry| {
                    entry
                        .expect("entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                // A host without xattr keeps the op-id tag in a side-file.
                .filter(|name| !name.ends_with(".vapor-meta.json"))
                .collect();
            names.sort();
            names
        };

        provider
            .move_object(
                &RemotePath::new("photos/report.txt").expect("path"),
                &RemotePath::new("photos/Report.txt").expect("path"),
                "op-1",
                None,
                Some(&look("photos/report.txt")),
            )
            .expect("a change of spelling is a move");
        assert_eq!(names(&root.join("photos")), vec!["Report.txt"]);

        provider
            .move_object(
                &remote("photos"),
                &remote("Photos"),
                "op-2",
                None,
                Some(&look("photos")),
            )
            .expect("a change of spelling of the folder is a move of the folder");
        if fs::symlink_metadata(root.join("PHOTOS")).is_ok() {
            // A volume that folds names holds one folder; it took the
            // new spelling.
            assert_eq!(names(&root), vec!["Photos"]);
        }
        assert_eq!(
            fs::read(root.join("Photos/Report.txt")).expect("moved"),
            b"payload"
        );
    }

    /// What goes into a folder says nothing about the name of the folder,
    /// which can be another one that a rule hides on the device. The
    /// names of the cloud folder stay, also for a file or a folder that
    /// comes from inside it, and no folder is made.
    #[test]
    fn a_move_into_a_folder_gives_it_no_other_capitals() {
        // The folder in the cloud, the source, the target, and the name
        // that is taken with the spelling that is stored.
        for (stored, source, target, taken, spelling) in [
            ("Docs", "a.txt", "docs/a.txt", "docs", "Docs"),
            ("Docs", "a.txt", "docs/new/a.txt", "docs", "Docs"),
            (
                "Top/Docs",
                "Top/a.txt",
                "Top/docs/a.txt",
                "Top/docs",
                "Docs",
            ),
            ("Docs", "Docs/a.txt", "docs/a.txt", "docs", "Docs"),
            ("Docs/Sub", "Docs/a.txt", "docs/sub/a.txt", "docs", "Docs"),
        ] {
            let dir = tempfile::TempDir::new().expect("dir");
            let provider = provider_at(dir.path());
            let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
            fs::create_dir_all(root.join(stored)).expect("dir");
            if fs::symlink_metadata(root.join(stored.to_uppercase())).is_err() {
                // Two spellings are two folders on this volume.
                return;
            }
            fs::write(root.join(stored).join("hidden.txt"), b"hidden").expect("seed");
            fs::write(root.join(source), b"payload").expect("seed");

            let held = || fs::read_dir(root.join(stored)).expect("list").count();
            let before = held();
            let error = provider
                .move_object(&remote(source), &remote(target), "op-1", None, None)
                .expect_err("the name is taken");

            assert_eq!(
                error.kind,
                vapor_shared::ProviderErrorKind::NameTaken,
                "{target}"
            );
            let named = error.taken.expect("the two names");
            assert_eq!(
                (named.path, named.stored.as_str()),
                (remote(taken), spelling),
                "{target}"
            );
            assert_eq!(
                vapor_shared::paths::stored_spelling(&root.join(stored)),
                vapor_shared::paths::StoredSpelling::Exact,
                "{target}: the folder keeps its name"
            );
            assert!(root.join(source).is_file(), "{target}: the file stays");
            assert_eq!(held(), before, "{target}: nothing is made in the folder");
        }
    }

    /// The user puts a folder into a new one that differs from it in
    /// spelling only. The cloud folder cannot go into itself, so the move
    /// is refused before anything gets another name.
    #[test]
    fn a_folder_that_goes_into_another_spelling_of_itself_stays_as_it_is() {
        let dir = tempfile::TempDir::new().expect("dir");
        let provider = provider_at(dir.path());
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        fs::create_dir(root.join("Docs")).expect("dir");
        fs::write(root.join("Docs/a.txt"), b"payload").expect("seed");
        if fs::symlink_metadata(root.join("DOCS")).is_err() {
            // Two spellings are two folders on this volume.
            return;
        }
        let error = provider
            .move_object(&remote("Docs"), &remote("docs/Docs"), "op-1", None, None)
            .expect_err("the name is taken");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::NameTaken);
        assert_eq!(
            vapor_shared::paths::stored_spelling(&root.join("Docs/a.txt")),
            vapor_shared::paths::StoredSpelling::Exact
        );
        assert_eq!(fs::read_dir(root.join("Docs")).expect("list").count(), 1);
    }

    /// Another device changes the cloud folder between the look of a move
    /// and its last step. The move gives a folder that came no other
    /// name, and replaces no file that came.
    #[test]
    fn a_move_changes_nothing_that_came_since_its_look() {
        for (came, kind) in [
            ("Docs/there.txt", vapor_shared::ProviderErrorKind::NameTaken),
            (
                "docs/a.txt",
                vapor_shared::ProviderErrorKind::PreconditionFailed,
            ),
        ] {
            let dir = tempfile::TempDir::new().expect("dir");
            let provider = provider_at(dir.path());
            let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
            fs::write(root.join("a.txt"), b"payload").expect("seed");
            if came.starts_with("Docs") && fs::symlink_metadata(root.join("A.TXT")).is_err() {
                // Two spellings are two folders on this volume.
                continue;
            }
            let file = root.join(came);
            let comes = file.clone();
            BEFORE_THE_FOLDERS_ARE_MADE.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    fs::create_dir(comes.parent().expect("folder")).expect("folder");
                    fs::write(comes, b"another device").expect("file");
                }));
            });

            let error = provider
                .move_object(&remote("a.txt"), &remote("docs/a.txt"), "op-1", None, None)
                .expect_err("the cloud changed");

            assert_eq!(error.kind, kind, "{came}");
            assert_eq!(fs::read(&file).expect("stays"), b"another device");
            assert_eq!(
                vapor_shared::paths::stored_spelling(&file),
                vapor_shared::paths::StoredSpelling::Exact,
                "{came}"
            );
            assert_eq!(fs::read(root.join("a.txt")).expect("source"), b"payload");
        }
    }

    /// Another device moves the object away and makes a new one of its name,
    /// before the last look of the move or after it. The new one stays at its
    /// name. When the name is taken once more by then, it lands next to it.
    #[test]
    fn a_move_takes_no_object_that_came_to_the_name() {
        fn make(path: &Path, is_folder: bool, body: &[u8]) {
            if is_folder {
                fs::create_dir(path).expect("a folder");
                fs::write(path.join("a.txt"), body).expect("a file in it");
            } else {
                fs::write(path, body).expect("a file");
            }
        }
        let body_of = |path: &Path| match path.is_dir() {
            true => fs::read(path.join("a.txt")).expect("the file in it"),
            false => fs::read(path).expect("the file"),
        };
        for (what, is_folder, looks_the_same) in [
            ("a folder", true, false),
            ("a file", false, false),
            ("a file of the same size and time", false, true),
        ] {
            for (after_the_look, taken_again) in [(false, false), (true, false), (true, true)] {
                let case = format!("{what}, after: {after_the_look}, again: {taken_again}");
                let dir = tempfile::TempDir::new().expect("dir");
                let provider = provider_at(dir.path());
                let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
                make(&root.join("in"), is_folder, b"the old one");
                let seen = provider.stat(&remote("in")).expect("stat").expect("there");
                let the_volume_tells = match is_folder {
                    true => seen.id.is_some(),
                    false => number_of_the_file_at(&root.join("in")).is_some(),
                };
                // Only its number tells such a file, and only from the last look on.
                if !the_volume_tells || looks_the_same && !after_the_look {
                    continue;
                }
                let new_one: &[u8] = match looks_the_same {
                    true => b"the new one",
                    false => b"the new one, longer",
                };
                let (cloud, time) = (root.clone(), seen.modified_at);
                let comes = move || {
                    fs::rename(cloud.join("in"), cloud.join("before")).expect("it leaves");
                    make(&cloud.join("in"), is_folder, new_one);
                    if looks_the_same {
                        let file = fs::File::options().write(true).open(cloud.join("in"));
                        file.and_then(|file| file.set_modified(time))
                            .expect("its time");
                    }
                };
                let moment = match after_the_look {
                    true => &BEFORE_THE_RENAME,
                    false => &BEFORE_THE_FOLDERS_ARE_MADE,
                };
                BEFORE_THE_RENAME.with(|hook| *hook.borrow_mut() = Some(Box::new(|| ())));
                moment.with(|hook| *hook.borrow_mut() = Some(Box::new(comes)));
                if taken_again {
                    let name = root.join("in");
                    BEFORE_THE_WAY_BACK.with(|hook| {
                        *hook.borrow_mut() =
                            Some(Box::new(move || make(&name, is_folder, b"yet another")));
                    });
                }

                let error = provider
                    .move_object(&remote("in"), &remote("out"), "op-1", None, Some(&seen))
                    .expect_err("another object is there");

                assert_eq!(
                    error.kind,
                    vapor_shared::ProviderErrorKind::NotFound,
                    "{case}: {}",
                    error.message
                );
                let renamed = BEFORE_THE_RENAME.with(|hook| hook.borrow_mut().take().is_none());
                assert_eq!(renamed, after_the_look, "{case}: whether it was renamed");
                assert!(!root.join("out").exists(), "{case}");
                assert_eq!(body_of(&root.join("before")), b"the old one", "{case}");
                let mut there: Vec<Vec<u8>> = fs::read_dir(&root)
                    .expect("list")
                    .flatten()
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with("in"))
                    .map(|entry| body_of(&entry.path()))
                    .collect();
                there.sort();
                let at_the_name = body_of(&root.join("in"));
                if taken_again {
                    assert_eq!(at_the_name, b"yet another", "{case}");
                    assert_eq!(there, [new_one, b"yet another"], "{case}: next to it");
                } else {
                    assert_eq!(at_the_name, new_one, "{case}");
                    assert_eq!(there, [new_one], "{case}");
                }
                provider
                    .move_object(&remote("before"), &remote("out"), "op-2", None, Some(&seen))
                    .expect("the object that was seen moves");
            }
        }
    }

    /// The same for a change of the capitals only, on a volume that folds names.
    /// The new one gets its own spelling back.
    #[test]
    fn a_change_of_capitals_gives_a_new_object_its_name_back() {
        for is_folder in [false, true] {
            let dir = tempfile::TempDir::new().expect("dir");
            let provider = provider_at(dir.path());
            let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
            let make = move |path: &Path, body: &[u8]| match is_folder {
                true => fs::create_dir(path).and_then(|()| fs::write(path.join("a.txt"), body)),
                false => fs::write(path, body),
            };
            make(&root.join("name"), b"the old one").expect("the old one");
            if fs::symlink_metadata(root.join("NAME")).is_err()
                || !fs_ops::volume_tells_folders_apart(&root)
            {
                // Two spellings are two entries on this volume, or nothing tells
                // two entries apart.
                return;
            }
            let seen = provider
                .stat(&remote("name"))
                .expect("stat")
                .expect("there");
            let cloud = root.clone();
            BEFORE_THE_RENAME.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    fs::rename(cloud.join("name"), cloud.join("before")).expect("it leaves");
                    make(&cloud.join("name"), b"another device").expect("the new one");
                }));
            });
            let error = provider
                .move_object(&remote("name"), &remote("Name"), "op-1", None, Some(&seen))
                .expect_err("another object is there");
            assert_eq!(error.kind, vapor_shared::ProviderErrorKind::NotFound);
            let mut names: Vec<_> = fs::read_dir(&root)
                .expect("list")
                .map(|entry| entry.expect("entry").file_name())
                .collect();
            names.sort();
            assert_eq!(names, ["before", "name"], "a folder: {is_folder}");
        }
    }

    /// The volume does not give the id of the folder at that moment. Before the
    /// rename nothing moves. After it the move is not known to be right, and the
    /// caller looks again.
    #[test]
    fn a_move_with_no_answer_about_its_folder_is_no_move_that_was_made() {
        for after_the_rename in [false, true] {
            let dir = tempfile::TempDir::new().expect("dir");
            let provider = provider_at(dir.path());
            let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
            fs::create_dir(root.join("old")).expect("seed");
            let seen = provider.stat(&remote("old")).expect("stat").expect("there");
            if seen.id.is_none() {
                // This volume does not tell its folders apart.
                return;
            }
            if after_the_rename {
                BEFORE_THE_RENAME.with(|hook| {
                    *hook.borrow_mut() = Some(Box::new(|| folder_ids::NO_ANSWER.set(true)));
                });
            } else {
                folder_ids::NO_ANSWER.set(true);
            }
            let answer =
                provider.move_object(&remote("old"), &remote("new"), "op-1", None, Some(&seen));
            folder_ids::NO_ANSWER.set(false);
            let error = answer.expect_err("nobody knows");
            assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Transient);
            assert_eq!(root.join("old").exists(), !after_the_rename);
            assert_eq!(root.join("new").exists(), after_the_rename);
        }
    }

    /// Another device that reaches this disk over the network claims the name for
    /// a new file after the last look. The claim goes back, for a move of a file
    /// and of a folder: at the name that the user gave it would hold up each
    /// upload for a day. The disk refuses a taken name, so the claim never
    /// replaces the file that the other device puts there meanwhile.
    #[test]
    fn a_claim_that_a_move_took_goes_back_and_replaces_no_file() {
        for (is_folder, its_file_comes) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let case = format!("a folder: {is_folder}, its file comes: {its_file_comes}");
            let dir = tempfile::TempDir::new().expect("dir");
            let provider = provider_at(dir.path());
            let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
            if !fs_ops::volume_tells_folders_apart(&root) {
                return;
            }
            match is_folder {
                true => fs::create_dir(root.join("old")).expect("seed"),
                false => fs::write(root.join("old"), b"payload").expect("seed"),
            }
            let seen = provider.stat(&remote("old")).expect("stat").expect("there");
            let name = root.join("old");
            BEFORE_THE_RENAME.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    fs::rename(&name, name.with_file_name("before")).expect("it leaves");
                    fs::write(&name, claim::of_another_device()).expect("a claim");
                }));
            });
            let name = root.join("old");
            BEFORE_THE_WAY_BACK.with(|hook| {
                *hook.borrow_mut() = its_file_comes.then(|| -> Box<dyn FnOnce()> {
                    Box::new(move || fs::write(&name, b"its new file").expect("its file"))
                });
            });
            let error = provider
                .move_object(&remote("old"), &remote("new"), "op-1", None, Some(&seen))
                .expect_err("a claim is there");
            assert_eq!(
                error.kind,
                vapor_shared::ProviderErrorKind::NotFound,
                "{case}"
            );
            assert!(!root.join("new").exists(), "{case}");
            assert_eq!(claim::is_at(&root.join("old")), !its_file_comes, "{case}");
            if its_file_comes {
                let there = fs::read(root.join("old")).expect("its file");
                assert_eq!(there, b"its new file", "{case}");
            }
        }
    }

    /// A link takes the name after the last look. Vapor moves no link, so it goes
    /// back.
    #[cfg(unix)]
    #[test]
    fn a_link_that_a_move_took_goes_back() {
        let dir = tempfile::TempDir::new().expect("dir");
        let provider = provider_at(dir.path());
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        if !fs_ops::volume_tells_folders_apart(&root) {
            return;
        }
        fs::write(root.join("old"), b"payload").expect("seed");
        let seen = provider.stat(&remote("old")).expect("stat").expect("there");
        let name = root.join("old");
        BEFORE_THE_RENAME.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                fs::remove_file(&name).expect("the file leaves");
                std::os::unix::fs::symlink("elsewhere", &name).expect("a link");
            }));
        });
        let error = provider
            .move_object(&remote("old"), &remote("new"), "op-1", None, Some(&seen))
            .expect_err("a link is there");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::NotFound);
        assert!(fs::symlink_metadata(root.join("old")).is_ok_and(|link| link.is_symlink()));
        assert!(fs::symlink_metadata(root.join("new")).is_err());
    }

    #[test]
    fn a_move_waits_while_the_known_folder_has_other_capitals() {
        // Another device gave the folder, or the one above it, new
        // capitals. This device moves a file under the old ones.
        for (stored, known) in [("Docs", "docs"), ("Top/docs", "top/docs")] {
            let dir = tempfile::TempDir::new().expect("dir");
            let provider = provider_at(dir.path());
            let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
            fs::create_dir_all(root.join(stored)).expect("dir");
            if fs::symlink_metadata(root.join(known)).is_err() {
                // Two spellings are two folders on this volume.
                return;
            }
            fs::write(root.join("a.txt"), b"payload").expect("seed");
            let target = remote(known).join("new").and_then(|new| new.join("a.txt"));
            let error = provider
                .move_object(
                    &remote("a.txt"),
                    &target.expect("path"),
                    "op-1",
                    Some(&remote(known)),
                    None,
                )
                .expect_err("the move waits");
            assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Transient);
            assert_eq!(
                vapor_shared::paths::stored_spelling(&root.join(stored)),
                vapor_shared::paths::StoredSpelling::Exact,
                "the capitals of the cloud stay"
            );
            assert!(root.join("a.txt").exists());
            assert!(!root.join(stored).join("new").exists());
        }
    }

    #[test]
    fn an_upload_makes_no_known_folder_that_leaves_after_the_look() {
        let dir = tempfile::TempDir::new().expect("dir");
        let provider = provider_at(&dir.path().join("cloud"));
        let cloud = vapor_shared::paths::canonicalize(&dir.path().join("cloud")).expect("cloud");
        let source = dir.path().join("source.txt");
        fs::write(&source, b"a new page").expect("source");
        for target in ["docs/a.txt", "docs/new/deeper/a.txt"] {
            fs::create_dir_all(cloud.join("docs")).expect("docs");
            let (from, to) = (cloud.join("docs"), dir.path().join("away"));
            BEFORE_THE_FOLDERS_ARE_MADE.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    fs::rename(&from, &to).expect("the folder leaves");
                }));
            });
            let error = provider
                .begin_upload(UploadRequest {
                    folder_known: Some(remote("docs")),
                    planned_hash: planned_hash(&source),
                    local_source: source.clone(),
                    remote_path: remote(target),
                    op_id: "op-upload".to_string(),
                    precondition: RemotePrecondition::Absent,
                })
                .err()
                .expect("the upload makes no folder");
            assert_eq!(
                error.kind,
                vapor_shared::ProviderErrorKind::FolderGone,
                "{error}"
            );
            assert!(!cloud.join("docs").exists(), "{target}");
            let left = fs::read_dir(dir.path().join("away")).expect("away").count();
            assert_eq!(left, 0, "{target}");
            fs_ops::remove_empty_folder(&dir.path().join("away")).expect("clean");
        }
    }

    #[test]
    fn content_hash_matches_streaming_hash() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        fs::write(cloud.join("h.txt"), b"hash me").expect("seed");
        assert_eq!(
            provider
                .content_hash(&RemotePath::new("h.txt").expect("path"))
                .expect("hash"),
            hash_hex_of_bytes(b"hash me")
        );
    }

    /// A cloud root with `docs/kept.txt` and `beside.txt` in it, and a
    /// provider that reads its mounts from the list that comes back.
    /// The list is read at each question.
    fn provider_with_mounts() -> (
        tempfile::TempDir,
        PathBuf,
        FilesystemProvider,
        Arc<vapor_platform::InMemoryMountTable>,
    ) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        fs::create_dir_all(dir.path().join("cloud/docs")).expect("docs");
        let cloud = vapor_shared::paths::canonicalize(&dir.path().join("cloud")).expect("cloud");
        fs::write(cloud.join("docs/kept.txt"), b"synced before the disk came").expect("kept");
        fs::write(cloud.join("beside.txt"), b"beside").expect("beside");
        let mounts = Arc::new(vapor_platform::InMemoryMountTable::new([PathBuf::from(
            "/",
        )]));
        let provider = provider_at(&cloud).with_mounts(mounts.clone(), Duration::ZERO);
        (dir, cloud, provider, mounts)
    }

    fn remote(path: &str) -> RemotePath {
        RemotePath::new(path).expect("remote path")
    }

    #[test]
    fn a_folder_that_a_disk_is_mounted_at_is_named_apart_and_is_no_entry() {
        let (_dir, cloud, provider, mounts) = provider_with_mounts();
        let names = |entries: &[RemoteEntry]| -> Vec<String> {
            entries
                .iter()
                .map(|entry| entry.path.as_str().to_string())
                .collect()
        };

        let (listing, left_out) = provider
            .enumerate_with_left_out(&RemotePath::root())
            .expect("listing");
        assert_eq!(names(&listing.entries), ["beside.txt", "docs"]);
        assert_eq!(left_out, LeftOut::default());

        mounts.mount(cloud.join("docs"));
        let (listing, left_out) = provider
            .enumerate_with_left_out(&RemotePath::root())
            .expect("listing");
        assert_eq!(names(&listing.entries), ["beside.txt"]);
        assert_eq!(left_out.names, ["docs"]);
        assert!(!left_out.directory);
        // The plain listings leave the name out too: it is no entry.
        assert_eq!(
            names(&provider.enumerate(&RemotePath::root()).expect("plain")),
            ["beside.txt"]
        );

        // The disk leaves: the folder that it hid is an entry again.
        mounts.unmount(&cloud.join("docs"));
        let (listing, left_out) = provider
            .enumerate_with_left_out(&RemotePath::root())
            .expect("listing");
        assert_eq!(names(&listing.entries), ["beside.txt", "docs"]);
        assert_eq!(left_out, LeftOut::default());
    }

    #[test]
    fn a_listing_of_a_folder_on_a_mounted_disk_is_an_answer_and_holds_nothing() {
        let (_dir, cloud, provider, mounts) = provider_with_mounts();
        fs::create_dir_all(cloud.join("docs/sub")).expect("sub");
        mounts.mount(cloud.join("docs"));
        // Not an error, which would fail a scan again and again, and
        // not `NotFound`, which a scan reads as an empty folder.
        for folder in ["docs", "docs/sub", "docs/no-such-folder"] {
            let (listing, left_out) = provider
                .enumerate_with_left_out(&remote(folder))
                .unwrap_or_else(|error| panic!("{folder}: {error}"));
            assert!(left_out.directory, "{folder}");
            assert_eq!(listing, crate::RemoteListing::default(), "{folder}");
        }
        assert_eq!(
            provider
                .enumerate_with_unsyncable(&remote("docs"))
                .expect("listing"),
            crate::RemoteListing::default()
        );
    }

    #[test]
    fn a_call_for_a_path_on_a_mounted_disk_fails_as_transient_and_touches_nothing() {
        let (dir, cloud, provider, mounts) = provider_with_mounts();
        mounts.mount(cloud.join("docs"));
        let source = dir.path().join("source.txt");
        fs::write(&source, b"from this device").expect("source");
        let kept = remote("docs/kept.txt");
        let new = remote("docs/new/file.txt");
        let refusals = [
            provider.stat(&kept).err(),
            provider.stat(&remote("docs")).err(),
            provider.content_hash(&kept).err(),
            provider.delete(&kept, "op-delete", None).err(),
            provider
                .move_object(
                    &remote("beside.txt"),
                    &remote("docs/beside.txt"),
                    "op-move",
                    None,
                    None,
                )
                .err(),
            provider
                .begin_download(DownloadRequest {
                    remote_path: kept.clone(),
                    destination: dir.path().join("download.tmp"),
                })
                .err(),
            provider
                .begin_upload(UploadRequest {
                    folder_known: None,
                    planned_hash: planned_hash(&source),
                    local_source: source.clone(),
                    remote_path: new.clone(),
                    op_id: "op-upload".to_string(),
                    precondition: RemotePrecondition::None,
                })
                .err(),
        ];
        for (index, refusal) in refusals.into_iter().enumerate() {
            let refusal = refusal.unwrap_or_else(|| panic!("call {index} went through"));
            assert_eq!(
                refusal.kind,
                vapor_shared::ProviderErrorKind::Transient,
                "call {index}: {refusal}"
            );
            assert!(
                refusal
                    .message
                    .contains("is on a disk that is mounted inside the cloud folder"),
                "call {index}: {refusal}"
            );
        }
        assert_eq!(
            fs::read(cloud.join("docs/kept.txt")).expect("kept"),
            b"synced before the disk came"
        );
        assert!(cloud.join("beside.txt").is_file());
        assert!(!cloud.join("docs/new").exists());
        assert!(!cloud.join("moved.txt").exists());
        assert!(!dir.path().join("download.tmp").exists());

        // The same calls go through when the disk is away.
        mounts.unmount(&cloud.join("docs"));
        assert!(provider.stat(&kept).expect("stat").is_some());
    }

    #[test]
    fn the_provider_leaves_out_a_path_at_or_under_a_mount_and_no_other() {
        let (_dir, cloud, provider, mounts) = provider_with_mounts();
        assert!(!provider.leaves_out(&remote("docs/kept.txt")));
        mounts.mount(cloud.join("docs"));
        // A mount above the root, and the mount of the root itself, are
        // not inside the cloud folder.
        mounts.mount(cloud.clone());
        mounts.mount(cloud.parent().expect("parent").to_path_buf());
        for left_out in ["docs", "docs/kept.txt", "docs/not/there/yet.txt"] {
            assert!(provider.leaves_out(&remote(left_out)), "{left_out}");
        }
        for synced in ["beside.txt", "docs-two", "doc", "other/docs/kept.txt"] {
            assert!(!provider.leaves_out(&remote(synced)), "{synced}");
        }
        assert!(!provider.leaves_out(&RemotePath::root()));
        mounts.unmount(&cloud.join("docs"));
        assert!(!provider.leaves_out(&remote("docs/kept.txt")));

        // A provider with no ensured root leaves nothing out.
        assert!(!FilesystemProvider::new().leaves_out(&remote("docs")));
    }

    #[test]
    fn a_mount_under_another_spelling_is_found_where_the_volume_folds_names() {
        // The OS holds a mount point in the spelling of the volume. A
        // path of the engine can come in another one.
        let dir = tempfile::TempDir::new().expect("temp dir");
        fs::create_dir_all(dir.path().join("cloud/Photos")).expect("folder");
        let cloud = vapor_shared::paths::canonicalize(&dir.path().join("cloud")).expect("cloud");
        for (sensitivity, found) in [
            (CaseSensitivity::Insensitive, true),
            (CaseSensitivity::Sensitive, false),
        ] {
            let mounts = Arc::new(vapor_platform::InMemoryMountTable::new([
                cloud.join("Photos")
            ]));
            let provider = FilesystemProvider::with_capabilities(Arc::new(
                InMemoryFilesystemCapabilities::new(true, sensitivity),
            ))
            .with_mounts(mounts, Duration::ZERO);
            provider
                .ensure_cloud_root(&cloud.to_string_lossy())
                .expect("root");
            assert_eq!(
                provider.leaves_out(&remote("photos/2026/a.jpg")),
                found,
                "{sensitivity:?}"
            );
            assert!(provider.leaves_out(&remote("Photos/2026/a.jpg")));
            // The listing says how its folder compares names: the
            // engine then knows whether `photos` of a device is the
            // folder that is left out.
            let (_, left_out) = provider
                .enumerate_with_left_out(&RemotePath::root())
                .expect("listing");
            assert_eq!(left_out.names, ["Photos"], "{sensitivity:?}");
            assert_eq!(left_out.folds_names, found, "{sensitivity:?}");
        }
    }

    /// Counts how often the list of mounts is read.
    struct CountedMounts {
        inner: vapor_platform::InMemoryMountTable,
        reads: std::sync::atomic::AtomicUsize,
    }

    impl MountTable for CountedMounts {
        fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.mount_points()
        }

        fn covers_every_volume(&self) -> bool {
            true
        }
    }

    #[test]
    fn one_reading_of_the_mounts_answers_every_intent_of_a_tick() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        fs::create_dir_all(dir.path().join("cloud/docs")).expect("docs");
        let cloud = vapor_shared::paths::canonicalize(&dir.path().join("cloud")).expect("cloud");
        let mounts = Arc::new(CountedMounts {
            inner: vapor_platform::InMemoryMountTable::new([PathBuf::from("/")]),
            reads: std::sync::atomic::AtomicUsize::new(0),
        });
        let reads = || mounts.reads.load(std::sync::atomic::Ordering::SeqCst);
        // An age that no test run reaches: every "no" after the first
        // comes from the one reading.
        let provider = provider_at(&cloud).with_mounts(mounts.clone(), Duration::from_secs(3_600));
        for index in 0..1_000 {
            assert!(!provider.leaves_out(&remote(&format!("docs/file-{index}.txt"))));
        }
        assert_eq!(reads(), 1);

        // With a disk in the cloud folder, a path that is not on it is
        // still answered from one reading.
        mounts.inner.mount(cloud.join("docs"));
        let provider = provider_at(&cloud).with_mounts(mounts.clone(), Duration::from_secs(3_600));
        let before = reads();
        for index in 0..1_000 {
            assert!(!provider.leaves_out(&remote(&format!("other/file-{index}.txt"))));
        }
        assert_eq!(reads(), before + 1);

        // With no age at all, each question reads the list.
        let provider = provider_at(&cloud).with_mounts(mounts.clone(), Duration::ZERO);
        let before = reads();
        assert!(provider.leaves_out(&remote("docs/a.txt")));
        assert!(!provider.leaves_out(&remote("other/b.txt")));
        assert_eq!(reads(), before + 2);
    }

    /// A list of mounts whose second read waits until the test lets it
    /// go: a worker in the middle of its read.
    struct ReadThatWaits {
        reads: std::sync::atomic::AtomicUsize,
        started: std::sync::mpsc::Sender<()>,
        go: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl MountTable for ReadThatWaits {
        fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
            if self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                self.started.send(()).ok();
                self.go.lock().expect("go").recv().ok();
            }
            Ok(Vec::new())
        }

        fn covers_every_volume(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_look_for_an_intent_does_not_wait_for_a_worker_that_reads_the_mounts() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        fs::create_dir_all(dir.path().join("cloud/docs")).expect("docs");
        let cloud = vapor_shared::paths::canonicalize(&dir.path().join("cloud")).expect("cloud");
        let (started, worker_reads) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel();
        let mounts = Arc::new(ReadThatWaits {
            reads: std::sync::atomic::AtomicUsize::new(0),
            started,
            go: Mutex::new(wait),
        });
        let provider =
            Arc::new(provider_at(&cloud).with_mounts(mounts, Duration::from_secs(3_600)));
        assert!(!provider.leaves_out(&remote("docs/a.txt")));

        // A call of a worker reads the list of this moment, and is in
        // the middle of that read.
        let worker = {
            let provider = provider.clone();
            std::thread::spawn(move || provider.stat(&remote("docs/a.txt")).map(|_| ()))
        };
        worker_reads.recv().expect("the worker reads the mounts");

        // The look of the tick thread answers from the reading it has.
        let (answer, answered) = std::sync::mpsc::channel();
        let tick = {
            let provider = provider.clone();
            std::thread::spawn(move || answer.send(provider.leaves_out(&remote("docs/b.txt"))))
        };
        let looked = answered.recv_timeout(Duration::from_secs(10));
        go.send(()).expect("let the worker go");
        worker.join().expect("worker").expect("stat");
        tick.join().expect("tick").ok();
        assert_eq!(
            looked,
            Ok(false),
            "the look waited for the read of the worker"
        );
    }

    #[test]
    fn a_disk_that_left_since_the_last_reading_leaves_nothing_out() {
        // The reading says that a disk is at `docs`. A "yes" from it
        // would end the upload of an edit with no action in the moment
        // after the disk left, and hide the folder from the scan that
        // the user asks for. So "yes" is asked again.
        let (_dir, cloud, _, mounts) = provider_with_mounts();
        let provider = provider_at(&cloud).with_mounts(mounts.clone(), Duration::from_secs(3_600));
        mounts.mount(cloud.join("docs"));
        assert!(provider.leaves_out(&remote("docs/kept.txt")));
        assert!(provider.stat(&remote("docs/kept.txt")).is_err());

        mounts.unmount(&cloud.join("docs"));
        assert!(!provider.leaves_out(&remote("docs/kept.txt")));
        assert!(
            provider
                .stat(&remote("docs/kept.txt"))
                .expect("stat")
                .is_some()
        );
        let (listing, left_out) = provider
            .enumerate_with_left_out(&RemotePath::root())
            .expect("listing");
        assert_eq!(left_out, LeftOut::default());
        assert_eq!(listing.entries.len(), 2);

        // A disk that comes inside the age of a reading is found by a
        // listing at once, which reads the mounts for itself.
        mounts.mount(cloud.join("docs"));
        let (_, left_out) = provider
            .enumerate_with_left_out(&RemotePath::root())
            .expect("listing");
        assert_eq!(left_out.names, ["docs"]);
    }

    #[test]
    fn a_list_of_mounts_that_cannot_be_read_leaves_nothing_out() {
        let (_dir, cloud, provider, mounts) = provider_with_mounts();
        mounts.mount(cloud.join("docs"));
        mounts.set_unreadable(true);
        assert!(!provider.leaves_out(&remote("docs/kept.txt")));
        // The device of the path still decides each call, and here the
        // folder is on the device of the root.
        assert!(
            provider
                .stat(&remote("docs/kept.txt"))
                .expect("stat")
                .is_some()
        );
    }

    #[test]
    fn another_device_is_a_disk_that_can_leave_only_when_a_mount_says_so() {
        let path = remote("docs/kept.txt");
        let refusal = refusal_for_another_volume(&path, Some(Path::new("/cloud/docs")));
        assert_eq!(refusal.kind, vapor_shared::ProviderErrorKind::Transient);
        // No mount point inside the root explains the other device (a
        // subvolume, a list of mounts that could not be read): the
        // refusal is what it always was.
        let refusal = refusal_for_another_volume(&path, None);
        assert_eq!(refusal.kind, vapor_shared::ProviderErrorKind::Permanent);
        assert!(refusal.message.contains("crosses onto a different device"));
    }

    /// `/dev` is another device, and a mount of the host. A link to it
    /// leads out of the cloud root, which is refused for good whatever
    /// the mounts say.
    #[cfg(unix)]
    #[test]
    fn a_link_onto_another_device_keeps_its_permanent_refusal() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let provider = provider_at(&cloud);
        std::os::unix::fs::symlink("/dev", cloud.join("devices")).expect("symlink");
        for path in ["devices/null", "devices"] {
            let error = provider
                .enumerate_with_left_out(&remote(path))
                .expect_err("a path through the link is refused");
            assert_eq!(
                error.kind,
                vapor_shared::ProviderErrorKind::Permanent,
                "{path}: {error}"
            );
            assert!(error.message.contains("escapes"), "{path}: {error}");
            assert!(!provider.leaves_out(&remote(path)), "{path}");
        }
        let error = provider
            .stat(&remote("devices/null"))
            .expect_err("stat through the link is refused");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Permanent);
        // The link itself is no entry and is not named as left out.
        let (listing, left_out) = provider
            .enumerate_with_left_out(&RemotePath::root())
            .expect("root listing");
        assert!(listing.entries.is_empty());
        assert_eq!(left_out, LeftOut::default());
    }

    /// The engine tries again after an error that can pass, and no later try can
    /// put a folder into itself. Google Drive refuses it for good too.
    #[test]
    fn a_move_of_a_folder_into_itself_is_refused_for_good() {
        let (_dir, cloud, provider, _mounts) = provider_with_mounts();
        fs::create_dir_all(cloud.join("in/pics")).expect("folders");
        fs::write(cloud.join("in/pics/a.txt"), b"a").expect("file");
        for to in ["in/in", "in/pics/in"] {
            let refusal = provider
                .move_object(&remote("in"), &remote(to), "op-move", None, None)
                .expect_err("the move is refused");
            assert_eq!(
                refusal.kind,
                vapor_shared::ProviderErrorKind::Permanent,
                "{to}: {refusal}"
            );
            assert!(!cloud.join(to).exists(), "{to}");
        }
        assert!(cloud.join("in/pics/a.txt").is_file());
    }

    #[test]
    fn a_move_of_an_object_under_a_disk_is_refused_for_good_so_the_new_path_uploads() {
        // The engine takes a new file for the new name of a synced one
        // whose old path is gone from this device. With the old cloud
        // object out of sight, that is no move. A refusal for good is
        // what makes the engine upload the new path; a transient one
        // would hold the upload for as long as the disk is there.
        let (_dir, cloud, provider, mounts) = provider_with_mounts();
        mounts.mount(cloud.join("docs"));
        let refusal = provider
            .move_object(
                &remote("docs/kept.txt"),
                &remote("moved.txt"),
                "op-move",
                None,
                None,
            )
            .expect_err("the move is refused");
        assert_eq!(refusal.kind, vapor_shared::ProviderErrorKind::Permanent);
        assert!(refusal.message.contains("it is not moved"), "{refusal}");
        assert!(!cloud.join("moved.txt").exists());
        assert!(cloud.join("docs/kept.txt").is_file());
    }

    /// A list of mounts in which a disk comes at `folder` when the list
    /// was read `reads_before` times: a disk that is mounted while one
    /// call of the provider runs.
    struct DiskThatComes {
        folder: PathBuf,
        reads_before: usize,
        reads: std::sync::atomic::AtomicUsize,
    }

    impl MountTable for DiskThatComes {
        fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
            let read = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(if read >= self.reads_before {
                vec![self.folder.clone()]
            } else {
                Vec::new()
            })
        }

        fn covers_every_volume(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_disk_that_comes_while_a_call_runs_never_makes_an_object_look_gone() {
        // Each call looks at the scope, then at the folder. A disk that
        // is mounted between the two hides every file under it, and
        // "no such object" is what a deletion is applied on.
        let dir = tempfile::TempDir::new().expect("temp dir");
        fs::create_dir_all(dir.path().join("cloud/docs/sub")).expect("folders");
        let cloud = vapor_shared::paths::canonicalize(&dir.path().join("cloud")).expect("cloud");
        // A provider whose disk comes at `docs` when the mounts were
        // read `reads_before` times.
        let disk_after = |reads_before: usize| {
            provider_at(&cloud).with_mounts(
                Arc::new(DiskThatComes {
                    folder: cloud.join("docs"),
                    reads_before,
                    reads: std::sync::atomic::AtomicUsize::new(0),
                }),
                Duration::ZERO,
            )
        };
        // A file that is not there, as each file under the mount point
        // is when the disk covers the folder.
        let hidden = remote("docs/hidden.txt");
        let transient = |error: ProviderError, call: &str| {
            assert_eq!(
                error.kind,
                vapor_shared::ProviderErrorKind::Transient,
                "{call}: {error}"
            );
        };

        // One read for the scope, then the look that finds nothing.
        transient(
            disk_after(1).stat(&hidden).expect_err("stat says nothing"),
            "stat",
        );
        transient(
            disk_after(1)
                .content_hash(&hidden)
                .expect_err("the hash says nothing"),
            "content_hash",
        );
        transient(
            disk_after(1)
                .delete(&hidden, "op-delete", None)
                .expect_err("the delete says nothing"),
            "delete",
        );
        let download = disk_after(1)
            .begin_download(DownloadRequest {
                remote_path: hidden.clone(),
                destination: dir.path().join("download.tmp"),
            })
            .err()
            .expect("the download says nothing");
        transient(download, "begin_download");
        let moved = disk_after(1)
            .move_object(&hidden, &remote("moved.txt"), "op-move", None, None)
            .expect_err("the move says nothing");
        assert_eq!(moved.kind, vapor_shared::ProviderErrorKind::Permanent);

        // A listing of the folder, and of a folder under it that the
        // disk does not hold: an answer that says nothing, not an
        // empty folder and not "no such folder". The disk comes before
        // the folder is read, or while it is read.
        for reads_before in [1, 2] {
            for folder in ["docs", "docs/no-such-folder"] {
                let (listing, left_out) = disk_after(reads_before)
                    .enumerate_with_left_out(&remote(folder))
                    .unwrap_or_else(|error| panic!("{folder}: {error}"));
                assert!(
                    left_out.directory,
                    "{folder}, a disk after {reads_before} read(s)"
                );
                assert_eq!(listing, crate::RemoteListing::default());
            }
        }

        // A disk that comes after a call ended changes nothing about
        // its answer: the file was not there.
        assert_eq!(disk_after(2).stat(&hidden).expect("stat"), None);
    }

    #[test]
    fn a_folder_that_holds_nothing_but_a_mounted_disk_is_as_removed_as_it_can_be() {
        let (_dir, cloud, provider, mounts) = provider_with_mounts();
        fs::create_dir_all(cloud.join("parent/disk")).expect("folders");
        fs::write(cloud.join("parent/disk/of-the-disk.txt"), b"disk").expect("file");
        fs::write(cloud.join("parent/synced.txt"), b"synced").expect("file");
        mounts.mount(cloud.join("parent/disk"));
        provider.set_deleted_retention(None);

        // The folder still holds an object: it is not empty, as before.
        assert_eq!(
            provider
                .delete(&remote("parent"), "op-delete", None)
                .expect("a folder with a file in it is not removed"),
            DeleteOutcome::NotAsSeen
        );
        assert!(cloud.join("parent/synced.txt").is_file());

        // The engine removed the object. What is left is the disk,
        // which no listing shows: the folder stays, and the removal is
        // done.
        provider
            .delete(&remote("parent/synced.txt"), "op-delete", None)
            .expect("the file is removed");
        provider
            .delete(&remote("parent"), "op-delete", None)
            .expect("the folder is as removed as it can be");
        assert!(cloud.join("parent/disk/of-the-disk.txt").is_file());
    }

    #[test]
    fn a_folder_on_the_way_to_a_mounted_disk_is_as_removed_as_it_can_be() {
        // The disks are two and three folders down. No listing shows
        // them, so the folders on the way never get empty: a removal
        // that failed, or that named them again, would have no end.
        let (_dir, cloud, provider, mounts) = provider_with_mounts();
        fs::create_dir_all(cloud.join("parent/sub/disk")).expect("folders");
        fs::create_dir_all(cloud.join("parent/other/deep/disk")).expect("folders");
        fs::create_dir_all(cloud.join("parent/plain")).expect("folders");
        fs::write(cloud.join("parent/sub/synced.txt"), b"synced").expect("file");
        mounts.mount(cloud.join("parent/sub/disk"));
        mounts.mount(cloud.join("parent/other/deep/disk"));
        provider.set_deleted_retention(None);
        // The temp file of an upload in flight, in a folder on the
        // way. No listing shows it, and the folder stays in any case.
        let in_flight = cloud.join(format!(
            "parent/other/{}op-in-flight",
            constants::provider::TEMP_FILE_PREFIX
        ));
        fs::write(&in_flight, b"partly sent").expect("temp file");
        let refused = |why: &str| {
            assert_eq!(
                provider
                    .delete(&remote("parent"), "op-delete", None)
                    .expect(why),
                DeleteOutcome::NotAsSeen,
                "{why}"
            );
        };

        refused("a file two folders down is an object");
        provider
            .delete(&remote("parent/sub/synced.txt"), "op-delete", None)
            .expect("the file is removed");
        refused("a folder with no disk under it is an entry of a listing");
        provider
            .delete(&remote("parent/plain"), "op-delete", None)
            .expect("the plain folder is removed");

        provider
            .delete(&remote("parent"), "op-delete", None)
            .expect("all that is left is on the way to a disk");
        assert!(cloud.join("parent/sub/disk").is_dir());
        assert!(cloud.join("parent/other/deep/disk").is_dir());
        assert!(in_flight.is_file(), "the look removes nothing");
    }

    #[test]
    fn a_list_of_mounts_that_cannot_be_read_holds_a_disk_under_every_folder() {
        // The question comes before a folder is removed as a whole. A
        // wrong "no" removes it with what a disk keeps out of sync.
        let (_dir, _cloud, provider, mounts) = provider_with_mounts();
        assert_eq!(
            provider.leaves_out_under(&remote("docs")),
            LeftOutUnder::Nothing
        );
        mounts.set_unreadable(true);
        assert_eq!(
            provider.leaves_out_under(&remote("docs")),
            LeftOutUnder::NotKnown
        );
        mounts.set_unreadable(false);
        assert_eq!(
            provider.leaves_out_under(&remote("docs")),
            LeftOutUnder::Nothing
        );
    }

    #[test]
    fn an_upload_whose_folder_a_disk_covers_meanwhile_is_no_conflict_and_writes_nothing() {
        let (dir, cloud, provider, mounts) = provider_with_mounts();
        let source = dir.path().join("edit.txt");
        fs::write(&source, b"the edit of this device").expect("source");
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: remote("docs/kept.txt"),
                op_id: "op-upload".to_string(),
                precondition: RemotePrecondition::HashEquals(hash_hex_of_bytes(
                    b"synced before the disk came",
                )),
            })
            .expect("the upload begins");

        // The disk comes while the bytes are sent. The object under it
        // is out of sight: not a version of another writer, and not a
        // place to write to.
        mounts.mount(cloud.join("docs"));
        let error = loop {
            match session.step(8 * 1024) {
                Ok(TransferStep::Progressed { .. }) => continue,
                Ok(TransferStep::Completed(_)) => panic!("the upload landed under the disk"),
                Err(error) => break error,
            }
        };
        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::Transient,
            "{error}"
        );
        assert_eq!(
            fs::read(cloud.join("docs/kept.txt")).expect("the object"),
            b"synced before the disk came"
        );
    }

    #[test]
    fn an_upload_that_begins_as_a_disk_comes_leaves_no_file_on_the_disk() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        fs::create_dir_all(dir.path().join("cloud/docs")).expect("folders");
        let cloud = vapor_shared::paths::canonicalize(&dir.path().join("cloud")).expect("cloud");
        let source = dir.path().join("new.txt");
        fs::write(&source, b"new").expect("source");
        // The disk comes after the look at the scope of the path, and
        // before the look that follows the temp file.
        let provider = provider_at(&cloud).with_mounts(
            Arc::new(DiskThatComes {
                folder: cloud.join("docs"),
                reads_before: 1,
                reads: std::sync::atomic::AtomicUsize::new(0),
            }),
            Duration::ZERO,
        );
        let refusal = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: remote("docs/new.txt"),
                op_id: "op-upload".to_string(),
                precondition: RemotePrecondition::None,
            })
            .err()
            .expect("the upload waits for the disk to leave");
        assert_eq!(refusal.kind, vapor_shared::ProviderErrorKind::Transient);
        assert_eq!(
            fs::read_dir(cloud.join("docs"))
                .expect("the folder")
                .count(),
            0,
            "the temp file is gone"
        );
    }

    #[test]
    fn an_upload_that_begins_as_a_disk_comes_leaves_no_folder_it_made() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        fs::create_dir_all(dir.path().join("cloud/docs")).expect("folders");
        let cloud = vapor_shared::paths::canonicalize(&dir.path().join("cloud")).expect("cloud");
        let source = dir.path().join("new.txt");
        fs::write(&source, b"new").expect("source");
        // The disk comes at `docs` after the look at the scope of the
        // path, while the folders on the way to the file are made.
        let provider = provider_at(&cloud).with_mounts(
            Arc::new(DiskThatComes {
                folder: cloud.join("docs"),
                reads_before: 1,
                reads: std::sync::atomic::AtomicUsize::new(0),
            }),
            Duration::ZERO,
        );
        let refusal = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: remote("docs/new/deeper/new.txt"),
                op_id: "op-upload".to_string(),
                precondition: RemotePrecondition::None,
            })
            .err()
            .expect("the upload waits for the disk to leave");
        assert_eq!(refusal.kind, vapor_shared::ProviderErrorKind::Transient);
        // When the disk leaves, the folder holds what it held: no
        // temp file, and no empty folder that no device has.
        assert_eq!(
            fs::read_dir(cloud.join("docs"))
                .expect("the folder")
                .count(),
            0,
            "the folders made for the upload are gone"
        );
    }

    #[test]
    fn an_upload_that_a_disk_stops_leaves_no_temp_file_for_when_the_disk_leaves() {
        let (dir, cloud, provider, mounts) = provider_with_mounts();
        let source = dir.path().join("new.txt");
        fs::write(&source, vec![b'x'; 64 * 1024]).expect("source");
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: remote("docs/new/deeper/new.txt"),
                op_id: "op-upload".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .expect("the upload begins");
        let staged = cloud.join(format!("docs/{}", temp_file_name("op-upload")));
        assert!(staged.is_file(), "the upload stages its file");

        // The disk comes at `docs` while the bytes are sent. The temp
        // file is under the disk; a removal by path would look for it on
        // the disk.
        mounts.mount(cloud.join("docs"));
        let error = loop {
            match session.step(8 * 1024) {
                Ok(TransferStep::Progressed { .. }) => continue,
                Ok(TransferStep::Completed(_)) => panic!("the upload landed under the disk"),
                Err(error) => break error,
            }
        };
        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::Transient,
            "{error}"
        );
        drop(session);

        // The disk leaves: the folder holds what it held before.
        mounts.unmount(&cloud.join("docs"));
        let left: Vec<_> = fs::read_dir(cloud.join("docs"))
            .expect("the folder")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(left, vec![std::ffi::OsString::from("kept.txt")]);
    }

    /// An upload that lands nothing leaves nothing: no temp file, and no
    /// folder that came and went, which the watchers would report.
    #[test]
    fn an_upload_that_ends_before_its_commit_made_no_folder() {
        let (dir, cloud, provider, _mounts) = provider_with_mounts();
        let source = dir.path().join("new.txt");
        fs::write(&source, b"new").expect("source");
        let begin = |path: &str| {
            provider
                .begin_upload(UploadRequest {
                    folder_known: None,
                    planned_hash: planned_hash(&source),
                    local_source: source.clone(),
                    remote_path: remote(path),
                    op_id: "op-upload".to_string(),
                    precondition: RemotePrecondition::Absent,
                })
                .expect("the upload begins")
        };

        let before = tree(&cloud);
        for aborts in [true, false] {
            let mut session = begin("docs/new/deeper/new.txt");
            assert!(!cloud.join("docs/new").exists(), "it runs");
            if aborts {
                session.abort();
            }
            drop(session);
            assert_eq!(tree(&cloud), before, "aborts: {aborts}");
        }

        // Another writer makes the folder while the upload runs.
        let session = begin("docs/new/deeper/new.txt");
        fs::create_dir(cloud.join("docs/new")).expect("a folder");
        fs::write(cloud.join("docs/new/other.txt"), b"other").expect("another file");
        drop(session);
        assert_eq!(
            tree(&cloud),
            [
                "beside.txt",
                "docs",
                "docs/kept.txt",
                "docs/new",
                "docs/new/other.txt"
            ]
        );
    }

    /// Everything under `root`, hidden files too.
    fn tree(root: &Path) -> Vec<String> {
        let mut found = Vec::new();
        let mut folders = vec![root.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(&folder).expect("a folder") {
                let path = entry.expect("an entry").path();
                let inside = path.strip_prefix(root).expect("inside");
                let names: Vec<_> = (inside.components())
                    .map(|name| name.as_os_str().to_string_lossy().into_owned())
                    .collect();
                found.push(names.join("/"));
                if path.is_dir() {
                    folders.push(path);
                }
            }
        }
        found.sort();
        found
    }

    /// The bytes go to the nearest folder that is there. The rest of the way comes at the
    /// last step, and the staged file itself gets the name, so it is one rename: with a tag
    /// in the file, with a tag next to it (exFAT), and on a network share.
    #[test]
    fn an_upload_makes_its_folders_right_before_the_last_rename() {
        for (tag_in_the_file, on_a_share) in
            [(true, false), (false, false), (true, true), (false, true)]
        {
            let case = format!("tag in the file: {tag_in_the_file}, on a share: {on_a_share}");
            let dir = tempfile::TempDir::new().expect("temp dir");
            fs::create_dir_all(dir.path().join("cloud/docs")).expect("docs");
            let cloud =
                vapor_shared::paths::canonicalize(&dir.path().join("cloud")).expect("cloud");
            let caps: Arc<dyn FilesystemCapabilities> = match tag_in_the_file {
                true => Arc::new(NativeFilesystemCapabilities::for_current_host()),
                false => Arc::new(InMemoryFilesystemCapabilities::new(
                    false,
                    CaseSensitivity::Sensitive,
                )),
            };
            let (provider, _feed) =
                FilesystemProvider::with_manual_feed(&cloud, caps).expect("provider");
            let source = dir.path().join("new.txt");
            fs::write(&source, b"the bytes of the file").expect("source");
            for (near, new, target) in [
                ("docs", "docs/new", "docs/new/deeper/a.txt"),
                ("", "other", "other/a.txt"),
            ] {
                taken_root::ON_A_SHARE.set(Some(on_a_share));
                let mut session = provider
                    .begin_upload(UploadRequest {
                        folder_known: None,
                        planned_hash: planned_hash(&source),
                        local_source: source.clone(),
                        remote_path: remote(target),
                        op_id: "op-upload".to_string(),
                        precondition: RemotePrecondition::Absent,
                    })
                    .expect("the upload begins");
                let staged = cloud.join(near).join(temp_file_name("op-upload"));
                let node = file_node(&fs::metadata(&staged).expect("the staged file"));
                while let TransferStep::Progressed { .. } = session.step(4).expect("a step") {
                    assert!(!cloud.join(new).exists(), "{case}: {target}");
                }
                drop(session);
                taken_root::ON_A_SHARE.set(None);

                let landed = cloud.join(target);
                assert_eq!(fs::read(&landed).expect("landed"), b"the bytes of the file");
                let landed_node = file_node(&fs::metadata(&landed).expect("landed"));
                assert_eq!(landed_node, node, "{case}: {target} is the staged file");
                let op_id = provider.tag_store().read_op_id(&landed);
                assert_eq!(op_id.as_deref(), Some("op-upload"), "{case}: {target}");
            }
            let hidden = |name: &String| name.contains(constants::provider::TEMP_FILE_PREFIX);
            assert!(
                !tree(&cloud).iter().any(hidden),
                "{case}: {:?}",
                tree(&cloud)
            );
        }
    }

    /// The way to the target changes while the upload runs. It lands nothing, leaves nothing
    /// of its own, and makes no folder at a place that left.
    #[test]
    fn an_upload_whose_way_changes_while_it_runs_leaves_nothing_of_its_own() {
        use vapor_shared::ProviderErrorKind::{
            FolderGone, NameTaken, PreconditionFailed, Transient,
        };
        type Mounts = vapor_platform::InMemoryMountTable;
        type Story = fn(&Path, &Mounts);
        let new_folder: Story = |cloud, _| fs::create_dir(cloud.join("docs/new")).expect("new");
        let stories: [(&str, Story, vapor_shared::ProviderErrorKind, &[&str]); 9] = [
            (
                "the staged file went",
                |cloud, _| {
                    let staged = cloud.join("docs").join(temp_file_name("op-upload"));
                    fs::remove_file(staged).expect("the staged file");
                },
                Transient,
                &["beside.txt", "docs", "docs/kept.txt"],
            ),
            (
                "the staged file went as the folder came, so the rename fails",
                |cloud, _| {
                    let staged = cloud.join("docs").join(temp_file_name("op-upload"));
                    BEFORE_THE_FOLDERS_ARE_MADE.with(|hook| {
                        *hook.borrow_mut() = Some(Box::new(move || {
                            fs::remove_file(staged).expect("the staged file");
                        }));
                    });
                },
                Transient,
                &["beside.txt", "docs", "docs/kept.txt"],
            ),
            (
                "another device made the file",
                |cloud, _| {
                    fs::create_dir(cloud.join("docs/new")).expect("a folder");
                    fs::write(cloud.join("docs/new/a.txt"), b"theirs").expect("a file");
                },
                PreconditionFailed,
                &[
                    "beside.txt",
                    "docs",
                    "docs/kept.txt",
                    "docs/new",
                    "docs/new/a.txt",
                ],
            ),
            (
                "a file has the name of the folder",
                |cloud, _| fs::write(cloud.join("docs/new"), b"theirs").expect("a file"),
                Transient,
                &["beside.txt", "docs", "docs/kept.txt", "docs/new"],
            ),
            (
                "the folder came under another spelling",
                |cloud, _| fs::create_dir(cloud.join("docs/New")).expect("a folder"),
                NameTaken,
                &["beside.txt", "docs", "docs/New", "docs/kept.txt"],
            ),
            (
                "a disk is mounted at the new folder",
                |cloud, mounts| {
                    fs::create_dir(cloud.join("docs/new")).expect("a folder");
                    mounts.mount(cloud.join("docs/new"));
                },
                Transient,
                &["beside.txt", "docs", "docs/kept.txt", "docs/new"],
            ),
            (
                "the nearest folder got another name",
                |cloud, _| fs::rename(cloud.join("docs"), cloud.join("papers")).expect("a name"),
                Transient,
                &["beside.txt", "papers", "papers/kept.txt"],
            ),
            (
                "the known folder got another name",
                |cloud, _| fs::rename(cloud.join("docs"), cloud.join("papers")).expect("a name"),
                FolderGone,
                &["beside.txt", "papers", "papers/kept.txt"],
            ),
            (
                "the nearest folder went with all that is in it",
                |cloud, _| fs::remove_dir_all(cloud.join("docs")).expect("gone"),
                Transient,
                &["beside.txt"],
            ),
        ];
        for (story, happens, kind, left) in stories {
            // Windows moves and removes no open file, and no folder with one in it.
            let moves_the_file = story.contains("nearest") || story.contains("known folder");
            if cfg!(windows) && (moves_the_file || story == "the staged file went") {
                continue;
            }
            let (dir, cloud, provider, mounts) = provider_with_mounts();
            let folds_names = fs::symlink_metadata(cloud.join("DOCS")).is_ok();
            if kind == NameTaken && !folds_names {
                continue;
            }
            let source = dir.path().join("a.txt");
            fs::write(&source, b"the bytes of the file").expect("source");
            let mut session = provider
                .begin_upload(UploadRequest {
                    folder_known: story.starts_with("the known").then(|| remote("docs")),
                    planned_hash: planned_hash(&source),
                    local_source: source,
                    remote_path: remote("docs/new/a.txt"),
                    op_id: "op-upload".to_string(),
                    precondition: RemotePrecondition::Absent,
                })
                .expect("the upload begins");
            session.step(4).expect("a step");
            happens(&cloud, &mounts);
            let changed = || {
                let root = fs::metadata(&cloud).expect("the cloud root");
                root.modified().expect("a time")
            };
            let at = changed();
            let error = loop {
                match session.step(4) {
                    Ok(TransferStep::Progressed { .. }) => continue,
                    Ok(TransferStep::Completed(_)) => panic!("{story}: it landed"),
                    Err(error) => break error,
                }
            };
            drop(session);
            assert_eq!(error.kind, kind, "{story}: {error}");
            assert_eq!(tree(&cloud), left, "{story}");
            assert_eq!(changed(), at, "{story}: a folder came and went");
        }

        // Another device made the folder and nothing more: the file lands in it.
        let (dir, cloud, provider, mounts) = provider_with_mounts();
        let source = dir.path().join("a.txt");
        fs::write(&source, b"the bytes of the file").expect("source");
        let session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: remote("docs/new/a.txt"),
                op_id: "op-upload".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .expect("the upload begins");
        new_folder(&cloud, &mounts);
        drive_to_completion(session);
        assert!(cloud.join("docs/new/a.txt").is_file());
    }

    /// The volume has no room at the last step: for the second folder, for the tag next to the
    /// object, or for the name. A folder that went again would be reported as removed, and that sends the
    /// file up again at once. So what was made stays, and the next try goes into it.
    #[test]
    fn a_last_step_with_no_room_leaves_its_folders_for_the_next_try() {
        for (refused, left) in [
            ("new", vec!["docs", "fresh"]),
            ("the tag", vec!["docs", "fresh", "fresh/new"]),
            ("the name", vec!["docs", "fresh", "fresh/new"]),
        ] {
            let dir = tempfile::TempDir::new().expect("temp dir");
            let cloud = dir.path().join("cloud");
            fs::create_dir_all(cloud.join("docs")).expect("docs");
            let caps = InMemoryFilesystemCapabilities::new(false, CaseSensitivity::Sensitive);
            let (provider, _feed) =
                FilesystemProvider::with_manual_feed(&cloud, Arc::new(caps)).expect("provider");
            let source = dir.path().join("a.txt");
            fs::write(&source, b"the bytes").expect("source");
            let to_the_end = || {
                let mut session = provider.begin_upload(UploadRequest {
                    folder_known: None,
                    planned_hash: planned_hash(&source),
                    local_source: source.clone(),
                    remote_path: remote("fresh/new/a.txt"),
                    op_id: "op-upload".to_string(),
                    precondition: RemotePrecondition::Absent,
                })?;
                while let TransferStep::Progressed { .. } = session.step(8 * 1024)? {}
                Ok::<_, ProviderError>(())
            };
            for _ in 0..2 {
                NO_ROOM_FOR.set(Some(refused));
                let answer = to_the_end();
                NO_ROOM_FOR.set(None);
                let kind = answer.expect_err("no room").kind;
                assert_eq!(
                    kind,
                    vapor_shared::ProviderErrorKind::StorageFull,
                    "{refused}"
                );
                assert_eq!(tree(&cloud), left, "{refused}");
            }
            to_the_end().expect("there is room again");
            assert!(cloud.join("fresh/new/a.txt").is_file(), "{refused}");
        }
    }

    /// The user may add files to the folder, and no folders. The upload ends before a byte
    /// is sent.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_new_folder_that_the_disk_refuses_costs_no_bytes() {
        let (dir, cloud, provider, _mounts) = provider_with_mounts();
        let docs = cloud.join("docs");
        let rights = |change: &[&str]| {
            let done = std::process::Command::new("/bin/chmod")
                .args(change)
                .arg(&docs)
                .status();
            assert!(done.expect("chmod").success());
        };
        let source = dir.path().join("a.txt");
        fs::write(&source, b"the bytes").expect("source");
        rights(&["+a", "everyone deny add_subdirectory"]);
        let answer = provider.begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: remote("docs/new/a.txt"),
            op_id: "op-upload".to_string(),
            precondition: RemotePrecondition::Absent,
        });
        let kind = answer.err().map(|error| error.kind);
        rights(&["-N"]);
        assert_eq!(kind, Some(vapor_shared::ProviderErrorKind::Transient));
        assert_eq!(tree(&cloud), ["beside.txt", "docs", "docs/kept.txt"]);
    }

    /// Vapor stops between the folder that an upload made and the last rename. The folder
    /// stays empty, and the staged file stays hidden next to it. The next try lands, and the
    /// first listing after a day takes the old staged file away.
    #[test]
    fn a_stop_before_the_last_rename_leaves_no_staged_file_for_long() {
        let (dir, cloud, provider, _mounts) = provider_with_mounts();
        fs::create_dir(cloud.join("docs/new")).expect("the folder that was made");
        let staged = cloud.join("docs").join(temp_file_name("op-before"));
        fs::write(&staged, b"the bytes").expect("the staged file");
        let listed = || {
            let entries = provider.enumerate(&remote("docs")).expect("a listing");
            let names = entries.iter().map(|entry| entry.path.as_str().to_string());
            names.collect::<Vec<_>>()
        };
        assert_eq!(listed(), ["docs/kept.txt", "docs/new"]);
        assert!(staged.is_file(), "an upload of now keeps its file");

        let source = dir.path().join("a.txt");
        fs::write(&source, b"the bytes").expect("source");
        let next = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: remote("docs/new/a.txt"),
                op_id: "op-next".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .expect("the upload begins");
        drive_to_completion(next);
        assert!(cloud.join("docs/new/a.txt").is_file());

        let a_day = constants::provider::STALE_TEMP_FILE_MAX_AGE_MILLIS + 60_000;
        let file = fs::File::options()
            .write(true)
            .open(&staged)
            .expect("the staged file");
        file.set_modified(SystemTime::now() - Duration::from_millis(a_day))
            .expect("an old file");
        drop(file);
        assert_eq!(listed(), ["docs/kept.txt", "docs/new"]);
        assert!(!staged.exists(), "it went with the listing");
    }

    /// The folder of the object gets another name in the cloud while the
    /// bytes are sent. The temp file goes with it, and a removal by path
    /// would look for it under the old name.
    #[cfg(unix)]
    #[test]
    fn an_upload_whose_folder_gets_another_name_leaves_no_temp_file_in_it() {
        let (dir, cloud, provider, _mounts) = provider_with_mounts();
        let source = dir.path().join("source.txt");
        fs::write(&source, vec![b'x'; 64 * 1024]).expect("source");
        let synced = hash_hex_of_bytes(b"synced before the disk came");
        let end_of_upload = |path: &str, precondition: RemotePrecondition, known: Option<&str>| {
            let mut session = provider
                .begin_upload(UploadRequest {
                    folder_known: known.map(remote),
                    planned_hash: planned_hash(&source),
                    local_source: source.clone(),
                    remote_path: remote(path),
                    op_id: "op-upload".to_string(),
                    precondition,
                })
                .expect("the upload begins");
            let staged = temp_file_name("op-upload");
            assert!(cloud.join("docs").join(&staged).is_file(), "{path}");
            fs::rename(cloud.join("docs"), cloud.join("renamed")).expect("the folder is renamed");
            let error = loop {
                match session.step(8 * 1024) {
                    Ok(TransferStep::Progressed { .. }) => continue,
                    Ok(TransferStep::Completed(_)) => panic!("{path} landed in a folder that left"),
                    Err(error) => break error,
                }
            };
            drop(session);
            assert!(
                !cloud.join("docs").exists(),
                "{path}: no folder at the old name"
            );
            let left: Vec<_> = fs::read_dir(cloud.join("renamed"))
                .expect("the renamed folder")
                .map(|entry| entry.expect("entry").file_name())
                .collect();
            let _ = fs::remove_file(cloud.join("renamed").join(&staged));
            fs::rename(cloud.join("renamed"), cloud.join("docs")).expect("the name is put back");
            (error.kind, left)
        };
        let only_the_synced_file = vec![std::ffi::OsString::from("kept.txt")];
        let over_the_synced_file = RemotePrecondition::HashEquals(synced);
        for (path, precondition, known, kind) in [
            (
                "docs/new.txt",
                RemotePrecondition::Absent,
                None,
                vapor_shared::ProviderErrorKind::Transient,
            ),
            (
                "docs/kept.txt",
                over_the_synced_file.clone(),
                None,
                vapor_shared::ProviderErrorKind::PreconditionFailed,
            ),
            (
                "docs/new.txt",
                RemotePrecondition::Absent,
                Some("docs"),
                vapor_shared::ProviderErrorKind::FolderGone,
            ),
            (
                "docs/new/deeper/new.txt",
                RemotePrecondition::Absent,
                Some("docs"),
                vapor_shared::ProviderErrorKind::FolderGone,
            ),
            (
                "docs/kept.txt",
                over_the_synced_file,
                Some("docs"),
                vapor_shared::ProviderErrorKind::FolderGone,
            ),
        ] {
            assert_eq!(
                end_of_upload(path, precondition, known),
                (kind, only_the_synced_file.clone()),
                "{path} with the known folder {known:?}"
            );
        }
    }

    #[test]
    fn the_provider_says_when_a_folder_holds_what_it_leaves_out() {
        let (_dir, cloud, provider, mounts) = provider_with_mounts();
        fs::create_dir_all(cloud.join("parent/between/disk/inner")).expect("folders");
        fs::create_dir_all(cloud.join("parent/plain")).expect("folders");
        let under = |folder: &str| provider.leaves_out_under(&remote(folder));
        assert_eq!(under("parent"), LeftOutUnder::Nothing);
        mounts.mount(cloud.join("parent/between/disk"));
        for holds in ["parent", "parent/between", "parent/between/disk"] {
            assert_eq!(under(holds), LeftOutUnder::Something, "{holds}");
        }
        for holds_none in [
            "parent/plain",
            "parent/between/disk/inner",
            "parent/betw",
            "docs",
        ] {
            assert_eq!(under(holds_none), LeftOutUnder::Nothing, "{holds_none}");
        }
        mounts.unmount(&cloud.join("parent/between/disk"));
        assert_eq!(under("parent"), LeftOutUnder::Nothing);
        assert_eq!(
            FilesystemProvider::new().leaves_out_under(&remote("parent")),
            LeftOutUnder::Nothing
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_does_not_change_which_side_of_a_mount_a_path_is_on() {
        let (_dir, cloud, provider, mounts) = provider_with_mounts();
        fs::create_dir_all(cloud.join("real")).expect("folder");
        fs::write(cloud.join("real/file.txt"), b"synced").expect("file");
        // A link on the disk that leads back into the cloud folder, and
        // a link in the cloud folder that leads onto the disk.
        std::os::unix::fs::symlink(cloud.join("real"), cloud.join("docs/back")).expect("link");
        std::os::unix::fs::symlink(cloud.join("docs"), cloud.join("onto-the-disk")).expect("link");
        mounts.mount(cloud.join("docs"));

        // The path is written under the mount point: it is on the disk,
        // wherever a link on the disk leads.
        let through_the_disk = provider
            .stat(&remote("docs/back/file.txt"))
            .expect_err("a path under the mount point is on the disk");
        assert_eq!(
            through_the_disk.kind,
            vapor_shared::ProviderErrorKind::Transient
        );
        assert!(provider.leaves_out(&remote("docs/back/file.txt")));

        // The path is written outside the mount point and reaches the
        // disk through a link: refused for good, as every path that a
        // link takes onto another device was before.
        let onto_the_disk = provider
            .stat(&remote("onto-the-disk/kept.txt"))
            .expect_err("a link onto the disk is not followed");
        assert_eq!(
            onto_the_disk.kind,
            vapor_shared::ProviderErrorKind::Permanent,
            "{onto_the_disk}"
        );
        assert!(!provider.leaves_out(&remote("onto-the-disk/kept.txt")));
        // A walk that asks for its listing gets an answer, not an
        // error that would fail the scan again and again.
        let (listing, left_out) = provider
            .enumerate_with_left_out(&remote("onto-the-disk"))
            .expect("the listing answers");
        assert!(left_out.directory);
        assert_eq!(listing, crate::RemoteListing::default());
    }

    #[test]
    fn a_take_has_the_provider_work_in_a_root_that_exists_and_never_makes_one() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let provider = FilesystemProvider::new();
        let missing = dir.path().join("missing/cloud");
        for _ in 0..2 {
            let error = provider
                .take_cloud_root(&missing.to_string_lossy(), None)
                .expect_err("no folder to take");
            assert_eq!(error.kind, vapor_shared::ProviderErrorKind::NotFound);
        }
        assert!(
            !dir.path().join("missing").exists(),
            "the take made a folder"
        );
        assert!(provider.canonical_root().is_err());

        let file = dir.path().join("a-file");
        std::fs::write(&file, b"not a folder").expect("file");
        let error = provider
            .take_cloud_root(&file.to_string_lossy(), None)
            .expect_err("a file is no root");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Permanent);

        let cloud = dir.path().join("cloud");
        std::fs::create_dir_all(&cloud).expect("cloud");
        let cloud_root = cloud.to_string_lossy();
        assert_eq!(
            provider.take_cloud_root(&cloud_root, None).expect("take"),
            None
        );
        assert_eq!(
            provider.canonical_root().expect("held"),
            vapor_shared::paths::canonicalize(&cloud).expect("canonical")
        );
        // The take answers with the identity of the folder that it took.
        let adopted = provider
            .adopt_root(&cloud_root, "device-a")
            .expect("adopt")
            .expect("an identity");
        assert_eq!(
            provider
                .take_cloud_root(&cloud_root, Some(&adopted))
                .expect("take"),
            Some(adopted)
        );
    }

    #[test]
    fn two_spellings_of_one_cloud_folder_are_one_place_also_when_it_is_missing() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let disk = dir.path().join("disk");
        std::fs::create_dir_all(&disk).expect("disk");
        let path = |relative: &str| dir.path().join(relative).to_string_lossy().into_owned();
        let same = |provider: &FilesystemProvider, left: &str, right: &str| {
            provider
                .same_cloud_place(&path(left), &path(right))
                .expect("answer")
        };
        let exact = FilesystemProvider::with_capabilities(Arc::new(
            InMemoryFilesystemCapabilities::new(true, CaseSensitivity::Sensitive),
        ));
        let folded = FilesystemProvider::with_capabilities(Arc::new(
            InMemoryFilesystemCapabilities::new(true, CaseSensitivity::Insensitive),
        ));
        for provider in [&exact, &folded] {
            assert!(same(provider, "disk/cloud", "disk/cloud/"));
            assert!(same(provider, "disk/cloud", "disk/./cloud"));
            assert!(!same(provider, "disk/cloud", "disk/other"));
            assert!(!same(provider, "disk/cloud", "disk/cloud/inner"));
            // A `..` after a folder that is missing: making the folders
            // of the path would make the folder that it names.
            assert!(same(provider, "disk/cloud", "disk/sub/../cloud"));
            assert!(!same(provider, "disk/cloud", "disk/sub/../other"));
        }
        // The folder is missing: below the deepest folder that exists,
        // the names compare by the case rule of its volume.
        assert!(same(&folded, "disk/cloud", "disk/CLOUD"));
        assert!(!same(&exact, "disk/cloud", "disk/CLOUD"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&disk, dir.path().join("disk-link")).expect("link");
            assert!(same(&exact, "disk/cloud", "disk-link/cloud"));
            std::fs::create_dir_all(disk.join("cloud")).expect("the folder is back");
            assert!(same(&exact, "disk/cloud", "disk-link/cloud"));
            std::os::unix::fs::symlink(disk.join("cloud"), dir.path().join("cloud-link"))
                .expect("link");
            assert!(same(&exact, "disk/cloud", "cloud-link"));
            // A link whose target is missing, as for a disk that is not
            // mounted, still leads there.
            std::os::unix::fs::symlink(
                dir.path().join("mounts/disk"),
                dir.path().join("unmounted"),
            )
            .expect("link");
            assert!(same(&exact, "mounts/disk/cloud", "unmounted/cloud"));
            assert!(!same(&exact, "mounts/other/cloud", "unmounted/cloud"));
        }
        let error = exact
            .same_cloud_place("relative/cloud", &path("disk/cloud"))
            .expect_err("a path that is not absolute is refused");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Permanent);
    }

    /// Gives the cloud root `root` another spelling under the provider:
    /// other capitals on a volume that folds case. Elsewhere the folder
    /// gets another name and a link keeps the name before, which
    /// resolves the same way: the path held still opens the folder,
    /// and every path under it resolves to the new spelling.
    #[cfg(unix)]
    fn respell(root: &Path) -> PathBuf {
        let parent = root.parent().expect("parent");
        let native = NativeFilesystemCapabilities::for_current_host();
        if native.case_sensitivity_at(parent) == CaseSensitivity::Insensitive {
            let respelled = parent.join("Vapor");
            std::fs::rename(root, &respelled).expect("respell");
            respelled
        } else {
            let renamed = parent.join("Vapor-renamed");
            std::fs::rename(root, &renamed).expect("rename");
            std::os::unix::fs::symlink(&renamed, root).expect("the name before");
            renamed
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_cloud_root_that_gets_another_spelling_is_followed_and_watched_again() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let root = vapor_shared::paths::canonicalize(dir.path())
            .expect("canonical")
            .join("vapor");
        std::fs::create_dir_all(&root).expect("root");
        std::fs::write(root.join("a.txt"), b"a").expect("file");
        let (provider, _feed) = FilesystemProvider::with_manual_feed(
            &root,
            Arc::new(InMemoryFilesystemCapabilities::default()),
        )
        .expect("provider");
        let root_text = root.to_string_lossy();
        let adopted = provider.adopt_root(&root_text, "device-a").expect("adopt");
        provider
            .take_cloud_root(&root_text, adopted.as_deref())
            .expect("take");
        let ChangesPoll::Page(baseline) = provider.poll_changes(None, 100).expect("baseline")
        else {
            panic!("a baseline page");
        };

        let respelled = respell(&root);
        let a = RemotePath::new("a.txt").expect("path");
        assert!(
            provider.stat(&a).expect("stat").is_some(),
            "a path under a root that got another spelling is in the root"
        );
        assert_eq!(provider.canonical_root().expect("held"), respelled);
        assert!(
            matches!(
                provider
                    .poll_changes(Some(&baseline.next_cursor), 100)
                    .expect("poll"),
                ChangesPoll::CursorExpired
            ),
            "the watch on the spelling before saw nothing after it"
        );
    }

    /// A cloud root whose permissions refuse this user stays so until
    /// someone changes them: the look at it is tried again, as before,
    /// and its cause is a lasting one.
    #[cfg(unix)]
    #[test]
    fn a_cloud_root_that_refuses_this_user_is_a_lasting_failure() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let root = vapor_shared::paths::canonicalize(dir.path())
            .expect("canonical")
            .join("cloud");
        std::fs::create_dir_all(&root).expect("root");
        let root_text = root.to_string_lossy().into_owned();
        let provider = provider_at(&root);
        provider.adopt_root(&root_text, "device-a").expect("adopt");

        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000))
            .expect("lock the root");
        let refused = std::fs::read_dir(&root).is_err();
        let identity = provider.root_identity(&root_text);
        let taken = provider.take_cloud_root(&root_text, None);
        // The first contact with a folder that is there, and with a new one.
        let adopted = provider.adopt_root(&root_text, "device-a");
        let not_made = provider.ensure_cloud_root(&format!("{root_text}/new"));
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).expect("open");
        let marker = crate::root_marker::marker_path(&root);
        let marker_folder = marker.parent().expect("a folder").to_path_buf();
        std::fs::remove_file(&marker).expect("no marker");
        std::fs::set_permissions(&marker_folder, std::fs::Permissions::from_mode(0o500))
            .expect("only the right to read");
        let not_written = provider.adopt_root(&root_text, "device-b");
        std::fs::set_permissions(&marker_folder, std::fs::Permissions::from_mode(0o700))
            .expect("open");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755))
            .expect("unlock the root");
        if !refused {
            // Permissions do not stop this user.
            return;
        }
        // It can be read, so nothing refuses that.
        // A new folder under a refused one is not there, so nothing names it.
        let not_made = not_made.expect_err("no folder can be made there");
        assert_eq!(fs_ops::Refusal::hinted_in(&not_made.message), None);
        let not_written = not_written.expect_err("a folder that takes no file");
        assert_eq!(fs_ops::Refusal::hinted_in(&not_written.message), None);
        for (call, answer) in [
            ("identity", identity),
            ("take", taken),
            ("adopt", adopted.map(|_| None)),
        ] {
            let error = answer.expect_err(call);
            assert_eq!(
                fs_ops::Refusal::hinted_in(&error.message),
                Some(fs_ops::Refusal::Permissions),
                "{call}: {error:?}"
            );
            assert_eq!(
                error.kind,
                vapor_shared::ProviderErrorKind::Transient,
                "{call}"
            );
            assert!(!error.passes(), "{call}: {error:?}");
        }
    }

    /// A cloud root whose path goes through a file stays unreachable
    /// until someone moves the file or sets another path. Each call
    /// about the root is tried again, and none reads as a cloud that is
    /// away for now.
    #[cfg(unix)]
    #[test]
    fn a_cloud_root_under_a_file_is_a_lasting_failure() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let base = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        std::fs::write(base.join("notes.txt"), "a file").expect("file");
        let root = base.join("notes.txt").join("cloud");
        let root_text = root.to_string_lossy().into_owned();
        let provider = provider_at(&base);
        for (call, answer) in [
            ("identity", provider.root_identity(&root_text)),
            ("take", provider.take_cloud_root(&root_text, None)),
            ("adopt", provider.adopt_root(&root_text, "device-a")),
        ] {
            let error = answer.expect_err(call);
            assert_eq!(
                error.kind,
                vapor_shared::ProviderErrorKind::Transient,
                "{call}: tried again as before"
            );
            assert!(!error.passes(), "{call}: {error:?}");
        }
    }

    /// The path of the cloud folder can be a link to it: every call about
    /// the root finds the folder there, and with its target gone, none
    /// finds or makes one.
    #[cfg(unix)]
    #[test]
    fn a_cloud_root_that_is_a_link_is_the_folder_that_it_leads_to() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let base = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        let (folder, link) = (base.join("folder"), base.join("link"));
        std::fs::create_dir_all(&folder).expect("folder");
        std::os::unix::fs::symlink(&folder, &link).expect("link");
        let cloud_root = link.to_string_lossy().into_owned();
        let provider = provider_at(&folder);
        assert_eq!(provider.root_identity(&cloud_root).expect("read"), None);
        let adopted = provider.adopt_root(&cloud_root, "device-a").expect("adopt");
        assert!(adopted.is_some());
        assert_eq!(provider.root_identity(&cloud_root).expect("read"), adopted);
        assert_eq!(
            provider
                .take_cloud_root(&cloud_root, adopted.as_deref())
                .expect("take"),
            adopted
        );

        std::fs::rename(&folder, base.join("away")).expect("the target goes");
        let gone = provider.root_identity(&cloud_root).expect_err("gone");
        assert_eq!(gone.kind, vapor_shared::ProviderErrorKind::NotFound);
        provider
            .ensure_cloud_root(&cloud_root)
            .expect_err("nothing is made through the link");
        assert!(!folder.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_path_of_the_root_to_another_folder_is_not_followed() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let base = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        let root = base.join("cloud");
        let other = base.join("other");
        for (folder, content) in [(&root, "the root"), (&other, "another folder")] {
            std::fs::create_dir_all(folder).expect("folder");
            std::fs::write(folder.join("a.txt"), content).expect("file");
        }
        let root_text = root.to_string_lossy().into_owned();
        let provider = provider_at(&root);
        let adopted = provider.adopt_root(&root_text, "device-a").expect("adopt");
        provider
            .take_cloud_root(&root_text, adopted.as_deref())
            .expect("take");

        // The root goes, and a link at its path leads to another folder:
        // one with no identity, then one with an identity of its own.
        std::fs::rename(&root, base.join("away")).expect("the root goes");
        std::os::unix::fs::symlink(&other, &root).expect("a link at its path");
        let a = RemotePath::new("a.txt").expect("path");
        for _ in 0..2 {
            assert!(
                provider.stat(&a).is_err(),
                "nothing is read in the other folder"
            );
            assert_eq!(provider.canonical_root().expect("held"), root);
            provider_at(&other)
                .adopt_root(&other.to_string_lossy(), "device-b")
                .expect("another identity");
        }
    }

    #[test]
    fn an_upload_keeps_the_root_that_its_target_is_under() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        std::fs::create_dir_all(&first).expect("first");
        std::fs::create_dir_all(&second).expect("second");
        let provider = Arc::new(provider_at(&first));
        let source = dir.path().join("a.txt");
        std::fs::write(&source, b"a").expect("source");

        // Another call holds another root while the upload finds the
        // folder of its target.
        let other_call = Arc::clone(&provider);
        let second_root = second.to_string_lossy().into_owned();
        AFTER_THE_ROOT_IS_READ.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                other_call
                    .take_cloud_root(&second_root, None)
                    .expect("take");
            }));
        });
        let session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: RemotePath::new("a.txt").expect("path"),
                op_id: "op-a".to_string(),
                precondition: RemotePrecondition::None,
            })
            .expect("the upload goes on under the root that it found");
        drive_to_completion(session);
        assert!(first.join("a.txt").is_file());
        assert!(!second.join("a.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_take_that_finds_another_folder_keeps_the_root_that_the_provider_works_in() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let base = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        let (adopted_folder, other) = (base.join("adopted"), base.join("other"));
        for folder in [&adopted_folder, &other] {
            std::fs::create_dir_all(folder).expect("folder");
            std::fs::write(folder.join("old.txt"), b"old").expect("file");
        }
        let link = base.join("cloud");
        std::os::unix::fs::symlink(&adopted_folder, &link).expect("the root");
        let cloud_root = link.to_string_lossy().into_owned();
        let provider = Arc::new(provider_at(&link));
        let adopted = provider
            .adopt_root(&cloud_root, "device-a")
            .expect("adopt")
            .expect("an identity");
        provider
            .take_cloud_root(&cloud_root, Some(&adopted))
            .expect("take");
        let found = provider_at(&other)
            .adopt_root(&other.to_string_lossy(), "device-b")
            .expect("adopt")
            .expect("an identity");

        // The link at the path of the root leads to the other folder,
        // and the check of the root takes it while an upload is under
        // way.
        std::fs::remove_file(&link).expect("unlink");
        std::os::unix::fs::symlink(&other, &link).expect("the other folder");
        let check = Arc::clone(&provider);
        let (root_text, expected) = (cloud_root.clone(), adopted.clone());
        AFTER_THE_ROOT_IS_READ.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                let taken = check
                    .take_cloud_root(&root_text, Some(&expected))
                    .expect("take");
                assert_eq!(taken, Some(found), "the take answers with what it found");
            }));
        });
        let upload = |name: &str| {
            let source = dir.path().join(name);
            std::fs::write(&source, name).expect("source");
            let session = provider
                .begin_upload(UploadRequest {
                    folder_known: None,
                    planned_hash: planned_hash(&source),
                    local_source: source,
                    remote_path: RemotePath::new(name).expect("path"),
                    op_id: format!("op-{name}"),
                    precondition: RemotePrecondition::None,
                })
                .expect("upload");
            drive_to_completion(session);
        };
        upload("in-flight.txt");
        // A call that starts after the take, before the profile holds.
        upload("after.txt");
        provider
            .delete(&RemotePath::new("old.txt").expect("path"), "op-old", None)
            .expect("delete");

        assert_eq!(provider.canonical_root().expect("held"), adopted_folder);
        for name in ["in-flight.txt", "after.txt"] {
            assert!(adopted_folder.join(name).is_file(), "{name}");
            assert!(!other.join(name).exists(), "{name} in the other folder");
        }
        assert!(!adopted_folder.join("old.txt").exists());
        assert!(
            other.join("old.txt").is_file(),
            "nothing is removed from the other folder"
        );
    }

    #[test]
    fn a_move_keeps_the_root_that_its_source_is_under() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let (first, second) = (dir.path().join("first"), dir.path().join("second"));
        std::fs::create_dir_all(&first).expect("first");
        std::fs::create_dir_all(&second).expect("second");
        std::fs::write(first.join("a.txt"), b"a").expect("file");
        let provider = Arc::new(provider_at(&first));
        let seen = provider
            .stat(&remote("a.txt"))
            .expect("stat")
            .expect("there");

        // Another call holds another root while the move finds its
        // source.
        let other_call = Arc::clone(&provider);
        let second_root = second.to_string_lossy().into_owned();
        AFTER_THE_ROOT_IS_READ.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                other_call
                    .take_cloud_root(&second_root, None)
                    .expect("take");
            }));
        });
        provider
            .move_object(
                &remote("a.txt"),
                &remote("b.txt"),
                "op-move",
                None,
                Some(&seen),
            )
            .expect("move");
        assert!(first.join("b.txt").is_file());
        assert!(!first.join("a.txt").exists());
        assert!(!second.join("b.txt").exists(), "moved into another root");
    }

    #[test]
    fn a_deletion_keeps_the_root_that_its_path_is_under() {
        let (dir, cloud, provider, mounts) = provider_with_mounts();
        let provider = Arc::new(provider);
        fs::create_dir_all(cloud.join("parent/disk")).expect("folders");
        fs::write(cloud.join("parent/disk/of-the-disk.txt"), b"disk").expect("file");
        mounts.mount(cloud.join("parent/disk"));
        provider.set_deleted_retention(None);
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).expect("another folder");

        // Another call holds another root while the deletion runs: the
        // disk in the folder is still found under the root of the call.
        let other_call = Arc::clone(&provider);
        let other_root = elsewhere.to_string_lossy().into_owned();
        AFTER_THE_ROOT_IS_READ.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                other_call.take_cloud_root(&other_root, None).expect("take");
            }));
        });
        assert_eq!(
            provider
                .delete(&remote("parent"), "op-delete", None)
                .expect("delete"),
            DeleteOutcome::Removed,
            "the folder holds nothing but the disk"
        );
        assert!(cloud.join("parent/disk/of-the-disk.txt").is_file());
    }

    #[test]
    fn a_change_that_waits_under_the_root_before_is_not_reported_under_the_new_one() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let base = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        let (first, second) = (base.join("first"), base.join("second"));
        std::fs::create_dir_all(&first).expect("first");
        std::fs::create_dir_all(&second).expect("second");
        std::fs::write(second.join("a.txt"), b"in the other root, longer").expect("file");
        let (provider, feed) = FilesystemProvider::with_manual_feed(
            &first,
            Arc::new(NativeFilesystemCapabilities::for_current_host()),
        )
        .expect("provider");
        feed.set_poll_time(poll_time(0));
        let ChangesPoll::Page(baseline) = provider.poll_changes(None, 100).expect("baseline")
        else {
            panic!("a baseline page");
        };
        // A change under the first root that waits for its quiet window.
        std::fs::write(first.join("a.txt"), b"first").expect("file");
        feed.emit_modified(first.join("a.txt"), poll_time(0));
        let (changes, cursor) = changes_at(&provider, &feed, &baseline.next_cursor, poll_time(0));
        assert!(changes.is_empty(), "{changes:?}");

        // The provider holds another root: the cursor expires, and after
        // the baseline nothing of the root before is reported.
        provider
            .take_cloud_root(&second.to_string_lossy(), None)
            .expect("take");
        assert!(matches!(
            provider.poll_changes(Some(&cursor), 100).expect("poll"),
            ChangesPoll::CursorExpired
        ));
        let ChangesPoll::Page(again) = provider.poll_changes(None, 100).expect("baseline") else {
            panic!("a baseline page");
        };
        let mut cursor = again.next_cursor;
        let mut reported = Vec::new();
        for after in [1_000, 2_000, 3_000, 4_000, 5_000] {
            let (changes, next) = changes_at(&provider, &feed, &cursor, poll_time(after));
            cursor = next;
            reported.extend(changes);
        }
        assert!(reported.is_empty(), "{reported:?}");
    }

    #[test]
    fn a_poll_while_the_watch_of_the_root_before_ends_finds_its_cursor_expired() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let base = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        let (first, second) = (base.join("first"), base.join("second"));
        std::fs::create_dir_all(&first).expect("first");
        std::fs::create_dir_all(&second).expect("second");
        let (provider, feed) = FilesystemProvider::with_manual_feed(
            &first,
            Arc::new(InMemoryFilesystemCapabilities::default()),
        )
        .expect("provider");
        let provider = Arc::new(provider);
        feed.set_poll_time(poll_time(0));
        let ChangesPoll::Page(baseline) = provider.poll_changes(None, 100).expect("baseline")
        else {
            panic!("a baseline page");
        };
        provider
            .take_cloud_root(&second.to_string_lossy(), None)
            .expect("take");

        // Another poll comes while the poll that starts the new watch
        // ends the old one.
        let other_poll = Arc::clone(&provider);
        let cursor = baseline.next_cursor.clone();
        let expired = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&expired);
        super::feed::WHILE_THE_OLD_WATCH_ENDS.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                let poll = other_poll.poll_changes(Some(&cursor), 100).expect("poll");
                *seen.lock().expect("lock") = Some(matches!(poll, ChangesPoll::CursorExpired));
            }));
        });
        provider
            .poll_changes(Some(&baseline.next_cursor), 100)
            .expect("poll");
        assert_eq!(*expired.lock().expect("lock"), Some(true));
    }

    #[test]
    fn the_feed_follows_the_root_that_is_held_at_each_poll() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let base = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        let (first, second) = (base.join("first"), base.join("second"));
        std::fs::create_dir_all(&first).expect("first");
        std::fs::create_dir_all(&second).expect("second");
        let (provider, _feed) = FilesystemProvider::with_manual_feed(
            &first,
            Arc::new(InMemoryFilesystemCapabilities::default()),
        )
        .expect("provider");
        let ChangesPoll::Page(baseline) = provider.poll_changes(None, 100).expect("baseline")
        else {
            panic!("a baseline page");
        };
        assert_eq!(provider.feed.watched_root(), Some(first.clone()));

        // The provider holds another root, and a call that read the root
        // before that starts its watch on the root before.
        provider
            .take_cloud_root(&second.to_string_lossy(), None)
            .expect("take");
        provider
            .feed
            .watch_root(&first, false)
            .expect("a watch on the root before");

        // The next poll watches the root that is held, and the cursor
        // from before expires once.
        assert!(matches!(
            provider
                .poll_changes(Some(&baseline.next_cursor), 100)
                .expect("poll"),
            ChangesPoll::CursorExpired
        ));
        assert_eq!(provider.feed.watched_root(), Some(second));
        let ChangesPoll::Page(again) = provider.poll_changes(None, 100).expect("baseline") else {
            panic!("a baseline page");
        };
        assert!(matches!(
            provider
                .poll_changes(Some(&again.next_cursor), 100)
                .expect("poll"),
            ChangesPoll::Page(_)
        ));
    }
}
