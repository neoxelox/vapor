//! The trash of a cloud folder on a disk as `vapor trash` shows it:
//! the files in it, one file put back, and the whole trash emptied.
//!
//! The provider of a running profile does each under the lock that a
//! take of the trash holds ([`crate::Provider::restore_from_trash`],
//! [`crate::Provider::empty_trash`]), so no deletion is between the
//! rename of its file and the note of its place. For a profile that the
//! daemon does not run, [`ListedCloudTrash`] lists the files first, and
//! the records that the engine stored are read after the list
//! ([`StoredCloudTrash`]): a file in the list was in the trash before
//! the records were read. Either way, the file of a deletion whose
//! comparison did not end is not in the trash for good: it can go back
//! to its name. It is not listed, not put back, and not removed.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use vapor_platform::fs_caps::{
    CaseSensitivity, FilesystemCapabilities, NativeFilesystemCapabilities,
};
use vapor_platform::fs_ops::{self, NodeId, VolumeId, node_of_metadata};
use vapor_platform::mounts::{self, MountTable, NameRule, NativeMountTable};
use vapor_shared::constants;

use super::{
    cloud_trash_root, deletions, is_a_trash_day, is_internal_file_name, marker_identity,
    purge_cloud_trash, remove_empty_trash_folders, trash_folder,
};
use crate::tags::OpIdTagStore;
use crate::{ProviderError, RemotePath};

/// One file in the trash of a cloud folder on a disk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CloudTrashEntry {
    /// The path of the file in the trash, from the trash folder, with
    /// `/` between names: `2026-12-06/docs/a.txt`.
    pub id: String,
    /// The path that the file had in the cloud folder.
    pub original_path: RemotePath,
    /// The start of its day in UTC, in milliseconds since the epoch:
    /// the trash keeps the day of a deletion, and no time.
    pub discarded_at_ms: u64,
    pub size_bytes: u64,
}

/// The files in the trash of the cloud folder of a profile at one
/// moment, before the records of its deletions are read.
#[derive(Debug)]
pub struct ListedCloudTrash {
    root: PathBuf,
    identity: String,
    /// Where the volume of the trash ends, as it was at the list.
    /// `None` when there is no trash, or its volume or the mounts of
    /// the host could not be read: nothing is listed then.
    edge: Option<TrashEdge>,
    names: NameRule,
    files: ReadFiles,
}

impl ListedCloudTrash {
    /// The files in the trash of the cloud folder `root`.
    /// `adopted_identity` is the identity that the profile recorded for
    /// the cloud root it adopted. `None` when the folder is not that
    /// root (its marker holds another identity, or none), when the
    /// profile adopted its root with no identity (empty), since nothing
    /// tells that root from a folder that took its path, and when the
    /// folder or its marker cannot be read.
    pub fn list(root: &Path, adopted_identity: &str) -> Option<Self> {
        Self::list_with_mounts(
            root,
            adopted_identity,
            &NativeMountTable::for_current_host(),
        )
    }

    fn list_with_mounts(
        root: &Path,
        adopted_identity: &str,
        mounts: &dyn MountTable,
    ) -> Option<Self> {
        let root = vapor_shared::paths::canonicalize(root).ok()?;
        let identity = marker_identity(&root).ok()??;
        if adopted_identity.is_empty() || identity != adopted_identity {
            return None;
        }
        let names =
            match NativeFilesystemCapabilities::for_current_host().case_sensitivity_at(&root) {
                CaseSensitivity::Insensitive => NameRule::Folded,
                CaseSensitivity::Sensitive => NameRule::Exact,
            };
        let edge = TrashEdge::read(&root, mounts, names);
        let files = edge
            .as_ref()
            .map(|edge| {
                days(edge.trash())
                    .iter()
                    .flat_map(|day| files_of_day(edge, day))
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            root,
            identity,
            edge,
            names,
            files,
        })
    }

    /// The trash with the follow-up records that the engine stored for
    /// the profile, read after the list: the file of each deletion whose
    /// comparison did not end leaves it. `None` when the profile adopted
    /// another folder since the list.
    pub fn with_records(
        self,
        adopted_identity: &str,
        records: &[String],
    ) -> Option<StoredCloudTrash> {
        if adopted_identity != self.identity {
            return None;
        }
        let in_use = InUse::new(
            deletions::trash_places_in_use_of_records(&self.root, Some(&self.identity), records),
            self.names,
        );
        let files = self
            .files
            .into_iter()
            .filter(|(file, node)| !in_use.holds(file, *node))
            .collect();
        Some(StoredCloudTrash {
            root: self.root,
            edge: self.edge,
            in_use,
            files,
        })
    }
}

/// The trash of the cloud folder of a profile that no runtime holds,
/// with the files of the deletions that its stored records still
/// compare.
#[derive(Debug)]
pub struct StoredCloudTrash {
    root: PathBuf,
    edge: Option<TrashEdge>,
    in_use: InUse,
    /// The files in the trash at the list, but the ones in `in_use`. A
    /// file that came later can be the file of a deletion that a daemon
    /// started since, whose record was not read: this trash never acts
    /// on it.
    files: ReadFiles,
}

/// The files that a read of the trash found, each with its node on the
/// volume where the host gives one. A file that took the path of one
/// of them since is another node, and nothing acts on it.
pub(super) type ReadFiles = BTreeMap<PathBuf, Option<NodeId>>;

/// The files in the trash whose deletion is still compared. A record
/// keeps the spelling of the path that was deleted, and the volume can
/// keep the file under another one: on a volume that folds names, a
/// folder of its day that was there first gives its spelling. So a file
/// is in use when it is at one of the places by its path, by its node,
/// or by another spelling of the same path.
#[derive(Debug)]
pub(super) struct InUse {
    places: BTreeSet<PathBuf>,
    nodes: HashSet<NodeId>,
    names: NameRule,
}

impl InUse {
    /// The files at `places`, on a volume whose names follow `names`.
    pub(super) fn new(places: BTreeSet<PathBuf>, names: NameRule) -> Self {
        let nodes = places
            .iter()
            .filter_map(|place| fs::symlink_metadata(place).ok())
            .filter_map(|metadata| node_of_metadata(&metadata))
            .collect();
        Self {
            places,
            nodes,
            names,
        }
    }

    /// Whether the file at `file`, read with `node`, is the file of one
    /// of the places. A node that the volume gave again to a new file
    /// keeps that file too.
    fn holds(&self, file: &Path, node: Option<NodeId>) -> bool {
        self.places.contains(file)
            || node.is_some_and(|node| self.nodes.contains(&node))
            || (self.names == NameRule::Folded
                && self.places.iter().any(|place| self.names.same(place, file)))
    }
}

impl StoredCloudTrash {
    /// The trash of the cloud folder `root`, listed now, with the
    /// follow-up records `records` that the engine stored for the
    /// profile. See [`ListedCloudTrash::list`].
    pub fn open(root: &Path, adopted_identity: &str, records: &[String]) -> Option<Self> {
        ListedCloudTrash::list(root, adopted_identity)?.with_records(adopted_identity, records)
    }

    /// The cloud folder, with its links resolved.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Every file in the trash at the open, oldest day first.
    pub fn entries(&self) -> Vec<CloudTrashEntry> {
        let trash = cloud_trash_root(&self.root);
        self.files
            .keys()
            .filter_map(|file| {
                let day = file.strip_prefix(&trash).ok()?.components().next()?;
                let discarded_at_ms = day_start_ms(day.as_os_str().to_str()?)?;
                entry_of(&trash, file, discarded_at_ms)
            })
            .collect()
    }

    /// Puts the file `id` back in the cloud folder, when the trash held
    /// it at the open. See [`crate::Provider::restore_from_trash`].
    pub fn restore(&self, id: &str) -> Result<RemotePath, ProviderError> {
        let edge = self.edge.as_ref().ok_or_else(|| no_edge(&self.root, id))?;
        let tags = OpIdTagStore::new(Arc::new(NativeFilesystemCapabilities::for_current_host()));
        // The direct way acts only on files that it listed while no
        // runtime of the profile ran, whose records it read: no record
        // of another provider holds them.
        restore(edge, id, &self.in_use, Some(&self.files), &|| true, &tags)
    }

    /// Removes the files that the trash held at the open, for good.
    /// Returns how many went.
    pub fn empty(&self) -> usize {
        self.edge
            .as_ref()
            .map_or(0, |edge| remove_files(edge, &self.files))
    }

    fn purge(&self, retention: Duration, now: SystemTime) -> usize {
        self.edge.as_ref().map_or(0, |edge| {
            purge_cloud_trash(
                &self.root,
                edge,
                retention,
                now,
                &deletions::days_of(&self.root, &self.in_use.places),
            )
        })
    }
}

/// Purges the trash of the cloud folder `root` of a profile that has
/// no runtime, as [`crate::Provider::purge_trash`] does, but only when
/// [`StoredCloudTrash::open`] takes the folder for the root that the
/// profile adopted. A day that holds the file of one of `records`
/// stays. Returns how many days went.
pub fn purge_trash_of_stored(
    root: &Path,
    adopted_identity: &str,
    retention: Duration,
    now: SystemTime,
    records: &[String],
) -> usize {
    StoredCloudTrash::open(root, adopted_identity, records)
        .map_or(0, |trash| trash.purge(retention, now))
}

/// The files in the day folder `day` of the trash that `edge` reads,
/// but the ones in `in_use`, each with its node. A file on a disk
/// mounted in the trash is none of them.
pub(super) fn files_of_day_but(edge: &TrashEdge, day: &str, in_use: &InUse) -> ReadFiles {
    files_of_day(edge, day)
        .filter(|(file, node)| !in_use.holds(file, *node))
        .collect()
}

fn files_of_day<'a>(
    edge: &'a TrashEdge,
    day: &str,
) -> impl Iterator<Item = (PathBuf, Option<NodeId>)> + 'a {
    edge.files_under(&edge.trash().join(day))
        .into_iter()
        .map(|file| {
            let node = fs::symlink_metadata(&file)
                .ok()
                .and_then(|metadata| node_of_metadata(&metadata));
            (file, node)
        })
}

/// Whether `file` still names the file that a read found with `node`.
/// A host that gives no node cannot tell, and takes the file at the
/// path for it.
fn is_the_file_read(file: &Path, node: Option<NodeId>) -> bool {
    fs::symlink_metadata(file).is_ok_and(|metadata| {
        metadata.is_file() && (node.is_none() || node_of_metadata(&metadata) == node)
    })
}

/// The answer for a file `id` that the trash of the cloud folder `root`
/// does not hold, or holds out of reach.
pub(super) fn no_file(root: &Path, id: &str) -> ProviderError {
    ProviderError::not_found(format!(
        "the trash of the cloud folder {} holds no file {id}",
        root.display()
    ))
}

/// The answer for the file `id` of the trash of `root` when the trash
/// has no [`TrashEdge`]: it is missing, or it is out of reach.
pub(super) fn no_edge(root: &Path, id: &str) -> ProviderError {
    if trash_folder(root).is_none() {
        return no_file(root, id);
    }
    ProviderError::permanent(format!(
        "the trash of the cloud folder {} is out of reach: a disk is mounted at it, or the \
         volume or the mounts of this device cannot be read",
        root.display()
    ))
}

/// Puts the file `id` of the trash that `edge` reads back in its cloud
/// folder, at the path it had, or next to it when that path is taken:
/// `notes.txt` comes back as `notes~restored-2026-12-06.txt`. Nothing is
/// replaced. The file comes back with no op-id: it is nobody's upload,
/// and syncs as a file that is new in the cloud. With `seen`, only a
/// file in it comes back. `still_held` comes after the read of the file
/// and before its move. Returns where it is now.
pub(super) fn restore(
    edge: &TrashEdge,
    id: &str,
    in_use: &InUse,
    seen: Option<&ReadFiles>,
    still_held: &dyn Fn() -> bool,
    tags: &OpIdTagStore,
) -> Result<RemotePath, ProviderError> {
    let root = edge.root();
    let not_there = || no_file(root, id);
    let names: Vec<&str> = id.split('/').collect();
    let valid = names.first().is_some_and(|day| is_a_trash_day(day))
        && names
            .iter()
            .all(|name| !name.is_empty() && *name != "." && *name != ".." && !name.contains('\\'));
    let original = original_names(&names)
        .filter(|_| valid)
        .ok_or_else(not_there)?;
    let trash = edge.trash().to_path_buf();
    if trash_folder(root).as_deref() != Some(trash.as_path()) {
        return Err(not_there());
    }
    let file = names
        .iter()
        .fold(trash.clone(), |path, name| path.join(name));
    let in_the_trash = file
        .parent()
        .and_then(|folder| vapor_shared::paths::canonicalize(folder).ok())
        .is_some_and(|folder| folder.starts_with(&trash));
    let metadata = fs::symlink_metadata(&file).ok();
    if !in_the_trash
        || !metadata.as_ref().is_some_and(fs::Metadata::is_file)
        || names.last().is_some_and(|name| is_internal_file_name(name))
    {
        return Err(not_there());
    }
    if in_use.holds(&file, metadata.as_ref().and_then(node_of_metadata)) {
        return Err(ProviderError::transient(format!(
            "the deletion of {id} is still being compared; try again in a minute"
        )));
    }
    if seen.is_some_and(|seen| {
        !seen
            .get(&file)
            .is_some_and(|node| is_the_file_read(&file, *node))
    }) {
        return Err(not_there());
    }
    let wanted = RemotePath::new(original.join("/")).map_err(|_| not_there())?;
    if !still_held() {
        return Err(ProviderError::transient(format!(
            "the runtime that held the cloud folder {} ended during the restore of {id}; try again",
            root.display()
        )));
    }
    let restored = place_back(edge, &file, &wanted, names[0])
        .map_err(|error| ProviderError::permanent(format!("cannot put {id} back: {error}")))?;
    // A tag in an attribute moved with the file; a tag in a side file
    // stayed at the old path, and would keep its folder in the trash.
    let _ = tags.remove(&root_path(root, &restored));
    let _ = tags.remove(&file);
    remove_empty_trash_folders(&trash, &file);
    Ok(restored)
}

/// Removes `files` of the trash that `edge` reads, and then the
/// folders of their days that hold nothing. Returns how many files
/// went. A path that names another file than the read found (a new
/// deletion of the same path, after a restore moved the file away) or
/// no file keeps what is there. The look at the node and the removal
/// are two calls: a file that takes the path between them, after a
/// restore and a deletion that both ran since the look, still goes.
/// A trash that is a link now removes nothing.
pub(super) fn remove_files(edge: &TrashEdge, files: &ReadFiles) -> usize {
    if trash_folder(edge.root()).as_deref() != Some(edge.trash()) {
        return 0;
    }
    let removed = files
        .iter()
        .filter(|(file, node)| is_the_file_read(file, **node) && fs::remove_file(file).is_ok())
        .count();
    let read: BTreeSet<PathBuf> = files.keys().cloned().collect();
    for day in deletions::days_of(edge.root(), &read) {
        edge.remove_empty_folders(&edge.trash().join(day));
    }
    removed
}

/// Moves `file` to `wanted` in the cloud folder of `edge`, or to a name
/// next to it that is free. The folders of the path are made when they
/// are missing, and must be inside the cloud folder and on its volume.
fn place_back(
    edge: &TrashEdge,
    file: &Path,
    wanted: &RemotePath,
    day: &str,
) -> io::Result<RemotePath> {
    let root = edge.root();
    let target = root_path(root, wanted);
    let folder = target.parent().unwrap_or(root);
    let inside = |path: &Path| -> io::Result<()> {
        if vapor_shared::paths::canonicalize(path)?.starts_with(root) {
            Ok(())
        } else {
            Err(io::Error::other(
                "its folder leaves the cloud folder through a link",
            ))
        }
    };
    // Checked before a folder is made, so a link makes none elsewhere.
    let existing = folder
        .ancestors()
        .find(|ancestor| fs::symlink_metadata(ancestor).is_ok())
        .unwrap_or(root);
    inside(existing)?;
    // A disk mounted in the cloud folder is not Vapor's: no folder is
    // made on it. The volume of the nearest folder catches a disk that
    // came after the read of the mounts.
    if edge.disk_holds(folder) || fs_ops::volume_of(existing)? != edge.volume {
        return Err(io::Error::other(
            "its folder is on a disk mounted in the cloud folder",
        ));
    }
    fs::create_dir_all(folder)?;
    inside(folder)?;
    let names = std::iter::once(wanted.clone()).chain(
        (1..=constants::provider::CLOUD_TRASH_PLACE_ATTEMPTS)
            .filter_map(|attempt| restored_beside(wanted, day, attempt)),
    );
    for name in names {
        match vapor_platform::fs_ops::atomic_noclobber_rename(file, &root_path(root, &name)) {
            Ok(()) => return Ok(name),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("no free name is left next to its path"))
}

/// `docs/notes~restored-2026-12-06.txt` for `docs/notes.txt`, and
/// `docs/notes~restored-2026-12-06-2.txt` at the second attempt.
fn restored_beside(wanted: &RemotePath, day: &str, attempt: u8) -> Option<RemotePath> {
    let (folder, file_name) = match wanted.as_str().rsplit_once('/') {
        Some((folder, file_name)) => (Some(folder), file_name),
        None => (None, wanted.as_str()),
    };
    let (stem, extension) = match file_name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, format!(".{extension}")),
        _ => (file_name, String::new()),
    };
    let suffix = if attempt == 1 {
        day.to_string()
    } else {
        format!("{day}-{attempt}")
    };
    let name = format!("{stem}~restored-{suffix}{extension}");
    RemotePath::new(match folder {
        Some(folder) => format!("{folder}/{name}"),
        None => name,
    })
    .ok()
}

fn root_path(root: &Path, path: &RemotePath) -> PathBuf {
    path.as_str()
        .split('/')
        .fold(root.to_path_buf(), |path, name| path.join(name))
}

fn entry_of(trash: &Path, file: &Path, discarded_at_ms: u64) -> Option<CloudTrashEntry> {
    let names = file
        .strip_prefix(trash)
        .ok()?
        .components()
        .map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<&str>>>()?;
    Some(CloudTrashEntry {
        id: names.join("/"),
        original_path: RemotePath::new(original_names(&names)?.join("/")).ok()?,
        discarded_at_ms,
        size_bytes: fs::symlink_metadata(file).ok()?.len(),
    })
}

/// The names of the path that a file of the trash had in the cloud
/// folder: what follows its day, and the folder of its own that a file
/// gets when its place in the day is taken.
fn original_names<'a>(names: &'a [&'a str]) -> Option<&'a [&'a str]> {
    match names {
        [_day, own, rest @ ..] if is_own_folder(own) && !rest.is_empty() => Some(rest),
        [_day, rest @ ..] if !rest.is_empty() => Some(rest),
        _ => None,
    }
}

/// Whether `name` is the folder of its own that a deleted file gets in
/// its day when its place there is taken, or when the first name of its
/// path has this form: `~1765000000000-0`.
pub(super) fn is_own_folder(name: &str) -> bool {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    name.strip_prefix('~')
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(millis, attempt)| digits(millis) && digits(attempt))
}

/// The day folders of the trash folder `trash`, oldest first.
pub(super) fn days(trash: &Path) -> Vec<String> {
    let mut days: Vec<String> = fs::read_dir(trash)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|name| is_a_trash_day(name))
        .collect();
    days.sort();
    days
}

/// The start of the day `2026-12-06`, in UTC, in milliseconds.
fn day_start_ms(day: &str) -> Option<u64> {
    let midnight = vapor_platform::time::utc_midnight(
        day.get(0..4)?.parse().ok()?,
        day.get(5..7)?.parse().ok()?,
        day.get(8..10)?.parse().ok()?,
    )?;
    u64::try_from(midnight.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

/// Where the volume of the trash of a cloud folder ends. A disk can be
/// mounted at a folder of the trash, and what is on it is not Vapor's.
/// A day folder that holds a disk stays whole: it gives no room to an
/// upload, the purge passes over it, and a walk of the trash never
/// enters the disk. The files of such a day that are on the volume of
/// the trash are listed, put back, and emptied as the others are.
#[derive(Debug)]
pub(super) struct TrashEdge {
    root: PathBuf,
    trash: PathBuf,
    volume: VolumeId,
    /// The mount points at or under the trash, by one reading of the
    /// mounts of the host.
    disks: Vec<PathBuf>,
    /// The mount points inside the root, by the same reading.
    root_disks: Vec<PathBuf>,
    names: NameRule,
}

impl TrashEdge {
    /// The edge of the trash of the cloud folder `root`, a folder with
    /// its links resolved whose names follow `names`. `None` when the
    /// trash is missing or a link ([`trash_folder`]), when its volume or
    /// the mounts of the host cannot be read, and when the trash is not
    /// on the volume of the root: a disk mounted at the trash, or at the
    /// folder that holds it, puts the trash on that disk, and what is
    /// there is not Vapor's. Then nothing in the trash is counted,
    /// listed, or removed.
    pub(super) fn read(root: &Path, table: &dyn MountTable, names: NameRule) -> Option<Self> {
        let trash = trash_folder(root)?;
        let volume = fs_ops::volume_of(&trash).ok()?;
        if fs_ops::volume_of(root).ok()? != volume {
            return None;
        }
        let points = table.mount_points().ok()?;
        let root_disks = mounts::mounts_inside(&points, root, names);
        if root_disks
            .iter()
            .any(|point| names.starts_with(&trash, point))
        {
            return None;
        }
        let disks = points
            .into_iter()
            .filter(|point| names.starts_with(point, &trash))
            .collect();
        Some(Self {
            root: root.to_path_buf(),
            trash,
            volume,
            disks,
            root_disks,
            names,
        })
    }

    /// Whether `path` is at or under a disk mounted inside the root.
    fn disk_holds(&self, path: &Path) -> bool {
        self.root_disks
            .iter()
            .any(|point| self.names.starts_with(path, point))
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn trash(&self) -> &Path {
        &self.trash
    }

    pub(super) fn names(&self) -> NameRule {
        self.names
    }

    /// Whether the folder at `path`, with `metadata`, is on a disk
    /// mounted in the trash: by the reading of the mounts, or by its
    /// volume for a disk that the reading missed. Where the metadata
    /// gives no volume (Windows), the reading alone tells.
    fn is_a_disk(&self, path: &Path, metadata: &fs::Metadata) -> bool {
        fs_ops::volume_of_metadata(metadata).is_some_and(|volume| volume != self.volume)
            || self
                .disks
                .iter()
                .any(|disk| self.names.starts_with(path, disk))
    }

    /// The bytes of the files in the day folder `day`, when no disk is
    /// mounted in it. A link is not followed, and counts its own size.
    pub(super) fn bytes_of_day(&self, day: &Path) -> Option<u64> {
        if mounts::holds_a_mount(&self.disks, day, self.names) {
            return None;
        }
        let metadata = fs::symlink_metadata(day).ok()?;
        if !metadata.is_dir() || self.is_a_disk(day, &metadata) {
            return None;
        }
        let mut bytes = 0u64;
        let mut folders = vec![day.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
                let path = entry.path();
                match fs::symlink_metadata(&path) {
                    Ok(metadata) if metadata.is_dir() => {
                        if self.is_a_disk(&path, &metadata) {
                            return None;
                        }
                        folders.push(path);
                    }
                    Ok(metadata) => bytes = bytes.saturating_add(metadata.len()),
                    Err(_) => {}
                }
            }
        }
        Some(bytes)
    }

    /// Removes the day folder `day` with everything in it, when no disk
    /// is mounted in it. Returns whether the day went.
    pub(super) fn remove_day(&self, day: &Path) -> bool {
        self.bytes_of_day(day).is_some() && self.remove_counted_day(day)
    }

    /// Removes the day folder `day` that [`Self::bytes_of_day`] counted.
    /// A disk mounted in it since is never entered: the removal stops
    /// there, and the disk and what was not reached stay.
    pub(super) fn remove_counted_day(&self, day: &Path) -> bool {
        fs_ops::remove_on_volume(day, &self.volume).is_ok()
    }

    /// The regular files under `folder`, at any depth, but Vapor's own
    /// and the ones on a disk. A link is no file and no folder here,
    /// and is not followed.
    fn files_under(&self, folder: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let mut folders: Vec<PathBuf> = self.folders_to_walk(folder).into_iter().collect();
        while let Some(current) = folders.pop() {
            for child in fs::read_dir(&current).into_iter().flatten().flatten() {
                let Ok(kind) = child.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    folders.extend(self.folders_to_walk(&child.path()));
                } else if kind.is_file()
                    && !is_internal_file_name(&child.file_name().to_string_lossy())
                {
                    files.push(child.path());
                }
            }
        }
        files.sort();
        files
    }

    /// `folder`, when it is a folder that is on no disk.
    fn folders_to_walk(&self, folder: &Path) -> Option<PathBuf> {
        let metadata = fs::symlink_metadata(folder).ok()?;
        (metadata.is_dir() && !self.is_a_disk(folder, &metadata)).then(|| folder.to_path_buf())
    }

    /// Removes `folder` and each folder under it that holds nothing, the
    /// deepest first. A folder that holds something stays, and a disk is
    /// not entered.
    fn remove_empty_folders(&self, folder: &Path) {
        let mut folders: Vec<PathBuf> = self.folders_to_walk(folder).into_iter().collect();
        let mut index = 0;
        while let Some(current) = folders.get(index).cloned() {
            for child in fs::read_dir(&current).into_iter().flatten().flatten() {
                if child.file_type().is_ok_and(|kind| kind.is_dir()) {
                    folders.extend(self.folders_to_walk(&child.path()));
                }
            }
            index += 1;
        }
        for folder in folders.iter().rev() {
            let _ = fs::remove_dir(folder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::{BEFORE_A_DAY_IS_EMPTIED, FilesystemProvider};
    use crate::{Provider, ProviderErrorKind};

    struct Cloud {
        dir: tempfile::TempDir,
        provider: FilesystemProvider,
        root: PathBuf,
        /// The identity of the adopted root, which the provider took.
        identity: String,
    }

    impl Cloud {
        fn new() -> Self {
            let dir = tempfile::TempDir::new().expect("temp dir");
            let cloud = dir.path().join("cloud");
            fs::create_dir_all(&cloud).expect("cloud");
            let provider = FilesystemProvider::with_root(&cloud).expect("root");
            let root = provider.canonical_root().expect("canonical root");
            let identity = crate::root_marker::adopt(&root, "device-test", SystemTime::now())
                .expect("adopt")
                .root_id;
            provider
                .take_cloud_root(&root.to_string_lossy(), Some(&identity))
                .expect("taken");
            Self {
                dir,
                provider,
                root,
                identity,
            }
        }

        fn trash(&self) -> PathBuf {
            cloud_trash_root(&self.root)
        }

        /// Puts a file of `bytes` at `id` in the trash.
        fn discarded(&self, id: &str, bytes: &[u8]) -> PathBuf {
            let file = self.trash().join(id);
            fs::create_dir_all(file.parent().expect("a folder")).expect("folder");
            fs::write(&file, bytes).expect("file");
            file
        }

        /// The record of a deletion whose comparison did not end, with
        /// its file at `id` in the trash.
        fn open_record(&self, id: &str) -> String {
            serde_json::json!({
                "deletionCheck": {
                    "root": self.root.to_string_lossy(),
                    "path": "docs/compared.txt",
                    "place": format!(".vapor/cloud-trash/{id}"),
                    "size": 1,
                    "modifiedS": 0,
                    "modifiedNs": 0,
                    "keep": true,
                    "notedAtMs": SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .expect("after the epoch")
                        .as_millis() as u64,
                }
            })
            .to_string()
        }

        fn stored(&self, records: &[String]) -> StoredCloudTrash {
            StoredCloudTrash::open(&self.root, &self.identity, records)
                .expect("the trash of the folder")
        }
    }

    fn day_ms(day: &str) -> u64 {
        day_start_ms(day).expect("a day")
    }

    #[test]
    fn the_list_names_each_file_with_its_path_in_the_cloud_folder_and_its_day() {
        let cloud = Cloud::new();
        cloud.discarded("2026-12-06/docs/a.txt", b"first");
        // Deleted again the same day: a folder of its own.
        cloud.discarded("2026-12-06/~1765000000000-0/docs/a.txt", b"second");
        cloud.discarded("2026-12-05/b.txt", b"b");
        cloud.discarded("2026-12-05/compared.txt", b"c");
        // Vapor's own files, and a folder that is no day.
        cloud.discarded(
            &format!("2026-12-05/{}stage", constants::provider::TEMP_FILE_PREFIX),
            b"t",
        );
        cloud.discarded("notes/x.txt", b"x");

        let entries = cloud
            .stored(&[cloud.open_record("2026-12-05/compared.txt")])
            .entries();

        let listed: Vec<(&str, &str, u64, u64)> = entries
            .iter()
            .map(|entry| {
                (
                    entry.id.as_str(),
                    entry.original_path.as_str(),
                    entry.discarded_at_ms,
                    entry.size_bytes,
                )
            })
            .collect();
        assert_eq!(
            listed,
            vec![
                ("2026-12-05/b.txt", "b.txt", day_ms("2026-12-05"), 1),
                (
                    "2026-12-06/docs/a.txt",
                    "docs/a.txt",
                    day_ms("2026-12-06"),
                    5
                ),
                (
                    "2026-12-06/~1765000000000-0/docs/a.txt",
                    "docs/a.txt",
                    day_ms("2026-12-06"),
                    6
                ),
            ]
        );
        assert_eq!(day_ms("2026-12-06"), 1_796_515_200_000);
    }

    #[test]
    fn a_restored_file_goes_back_to_its_path_or_next_to_it_and_carries_no_op_id() {
        let cloud = Cloud::new();
        let first = cloud.discarded("2026-12-06/docs/a.txt", b"first");
        cloud
            .provider
            .tag_store()
            .write_op_id(&first, "op-of-the-last-upload")
            .expect("tag");
        cloud.discarded("2026-12-06/~1765000000000-0/docs/a.txt", b"second");
        cloud.discarded("2026-12-06/~1765000000000-1/docs/a.txt", b"third");
        let trash = cloud.stored(&[]);

        let restored = trash.restore("2026-12-06/docs/a.txt").expect("restore");
        assert_eq!(restored.as_str(), "docs/a.txt");
        assert_eq!(
            fs::read(cloud.root.join("docs/a.txt")).expect("back"),
            b"first"
        );
        assert_eq!(
            cloud
                .provider
                .tag_store()
                .read_op_id(&cloud.root.join("docs/a.txt")),
            None,
            "a restored file is nobody's upload"
        );

        // The path is taken now: the next ones come back next to it.
        let beside = trash
            .restore("2026-12-06/~1765000000000-0/docs/a.txt")
            .expect("restore");
        assert_eq!(beside.as_str(), "docs/a~restored-2026-12-06.txt");
        let again = trash
            .restore("2026-12-06/~1765000000000-1/docs/a.txt")
            .expect("restore");
        assert_eq!(again.as_str(), "docs/a~restored-2026-12-06-2.txt");
        assert_eq!(
            fs::read(cloud.root.join("docs/a~restored-2026-12-06-2.txt")).expect("beside"),
            b"third"
        );
        assert!(
            !cloud.trash().join("2026-12-06").exists(),
            "the empty folders of the trash stay"
        );
        assert!(cloud.trash().is_dir(), "the trash folder itself stays");
    }

    #[test]
    fn a_restored_file_leaves_no_tag_in_the_trash_where_the_tag_is_a_side_file() {
        let cloud = Cloud::new();
        let tags = OpIdTagStore::new(Arc::new(
            vapor_platform::InMemoryFilesystemCapabilities::new(
                false,
                vapor_platform::CaseSensitivity::Sensitive,
            ),
        ));
        let file = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        tags.write_op_id(&file, "op-of-the-last-upload")
            .expect("tag");

        let mounts = vapor_platform::InMemoryMountTable::new([PathBuf::from("/")]);
        let edge = TrashEdge::read(&cloud.root, &mounts, NameRule::Exact).expect("the edge");
        let restored = restore(
            &edge,
            "2026-12-06/docs/a.txt",
            &InUse::new(BTreeSet::new(), NameRule::Exact),
            None,
            &|| true,
            &tags,
        )
        .expect("restore");

        assert_eq!(restored.as_str(), "docs/a.txt");
        assert_eq!(tags.read_op_id(&cloud.root.join("docs/a.txt")), None);
        assert!(
            !cloud.trash().join("2026-12-06").exists(),
            "the side file of the tag kept its folder in the trash"
        );
    }

    #[test]
    fn a_restore_finds_only_a_file_of_the_trash_that_is_not_compared() {
        let cloud = Cloud::new();
        cloud.discarded("2026-12-06/docs/a.txt", b"a");
        cloud.discarded("2026-12-06/docs/compared.txt", b"c");
        fs::write(cloud.root.join("outside.txt"), b"o").expect("a file of the cloud folder");
        let trash = cloud.stored(&[cloud.open_record("2026-12-06/docs/compared.txt")]);

        for id in [
            "2026-12-06",
            "2026-12-06/docs",
            "2026-12-06/docs/missing.txt",
            "2026-12-06/../../outside.txt",
            "2026-12-06/./docs/a.txt",
            "2026-12-06//docs/a.txt",
            "/2026-12-06/docs/a.txt",
            "docs/a.txt",
            "notaday/docs/a.txt",
        ] {
            let error = trash.restore(id).expect_err(id);
            assert_eq!(error.kind, ProviderErrorKind::NotFound, "{id}: {error}");
        }
        let error = trash
            .restore("2026-12-06/docs/compared.txt")
            .expect_err("compared");
        assert_eq!(error.kind, ProviderErrorKind::Transient);
        assert!(cloud.trash().join("2026-12-06/docs/compared.txt").is_file());
        assert!(cloud.root.join("outside.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_restore_never_leaves_the_cloud_folder_through_a_link() {
        let cloud = Cloud::new();
        let file = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        let nested = cloud.discarded("2026-12-06/docs/sub/b.txt", b"b");
        let elsewhere = cloud.dir.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).expect("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, cloud.root.join("docs")).expect("link");

        for (id, file) in [
            ("2026-12-06/docs/a.txt", &file),
            ("2026-12-06/docs/sub/b.txt", &nested),
        ] {
            let error = cloud.stored(&[]).restore(id).expect_err("a link");
            assert_eq!(error.kind, ProviderErrorKind::Permanent, "{error}");
            assert!(file.is_file(), "the file left the trash");
        }
        let made: Vec<_> = fs::read_dir(&elsewhere)
            .expect("elsewhere")
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert!(
            made.is_empty(),
            "a restore wrote through the link: {made:?}"
        );
    }

    #[test]
    fn an_empty_removes_every_file_but_the_ones_still_compared() {
        let cloud = Cloud::new();
        cloud.discarded("2026-12-05/b.txt", b"b");
        cloud.discarded("2026-12-06/docs/a.txt", b"a");
        cloud.discarded("2026-12-06/~1765000000000-0/docs/a.txt", b"a");
        cloud.discarded("2026-12-06/docs/compared.txt", b"c");
        let other = cloud.discarded("notes/x.txt", b"x");

        let removed = cloud
            .stored(&[cloud.open_record("2026-12-06/docs/compared.txt")])
            .empty();

        assert_eq!(removed, 3);
        assert!(!cloud.trash().join("2026-12-05").exists());
        assert!(!cloud.trash().join("2026-12-06/~1765000000000-0").exists());
        assert!(cloud.trash().join("2026-12-06/docs/compared.txt").is_file());
        assert!(other.is_file(), "a folder that is no day is left alone");
        assert!(cloud.stored(&[]).entries().len() == 1);
    }

    #[test]
    fn a_stored_trash_acts_only_on_the_files_that_it_read() {
        let cloud = Cloud::new();
        let read = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        let trash = cloud.stored(&[]);
        // A daemon that runs the profile since the read takes a file out
        // in a deletion whose record the trash did not read.
        let late = cloud.discarded("2026-12-06/docs/late.txt", b"late");

        assert_eq!(trash.entries().len(), 1);
        let error = trash
            .restore("2026-12-06/docs/late.txt")
            .expect_err("a file that came after the read");
        assert_eq!(error.kind, ProviderErrorKind::NotFound);
        assert_eq!(trash.empty(), 1);
        assert!(!read.exists());
        assert!(late.is_file(), "a file that came after the read went");
    }

    // Only a host that gives a node can tell two files at one path apart.
    #[cfg(unix)]
    #[test]
    fn a_stored_trash_leaves_a_file_that_took_the_path_of_one_it_read() {
        let cloud = Cloud::new();
        let read = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        let trash = cloud.stored(&[]);
        // A restore moved the file that the trash read away, and a new
        // deletion of the same path put another file there. Both files
        // are there at once, so the new one is another node.
        let new = cloud.discarded("2026-12-06/docs/new.txt", b"new");
        fs::rename(&new, &read).expect("another file at the path");

        let error = trash
            .restore("2026-12-06/docs/a.txt")
            .expect_err("another file than the read found");
        assert_eq!(error.kind, ProviderErrorKind::NotFound);
        assert_eq!(trash.empty(), 0);
        assert_eq!(fs::read(&read).expect("the new file stays"), b"new");
    }

    #[test]
    fn a_file_whose_first_name_looks_like_a_folder_of_the_trash_keeps_its_path() {
        let cloud = Cloud::new();
        let folder = cloud.root.join("~1765000000000-0");
        fs::create_dir_all(&folder).expect("folder");
        fs::write(folder.join("a.txt"), b"a").expect("file");
        cloud
            .provider
            .move_to_trash(&cloud.root, &folder.join("a.txt"), SystemTime::now())
            .expect("taken out");

        let entries = cloud.stored(&[]).entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].original_path.as_str(), "~1765000000000-0/a.txt");
        let restored = cloud.stored(&[]).restore(&entries[0].id).expect("restored");
        assert_eq!(restored.as_str(), "~1765000000000-0/a.txt");
        assert_eq!(fs::read(folder.join("a.txt")).expect("back"), b"a");
    }

    #[test]
    fn the_provider_keeps_the_files_of_its_open_records_and_waits_for_a_deletion() {
        let cloud = Cloud::new();
        cloud.discarded("2026-12-06/docs/a.txt", b"a");
        cloud.discarded("2026-12-06/docs/compared.txt", b"c");
        assert!(
            cloud
                .provider
                .resume_follow_ups(vec![cloud.open_record("2026-12-06/docs/compared.txt")])
                .is_empty()
        );
        let error = cloud
            .provider
            .restore_from_trash("2026-12-06/docs/compared.txt", &|| true)
            .expect_err("compared");
        assert_eq!(error.kind, ProviderErrorKind::Transient);

        // A deletion runs: a restore and an empty wait for its end.
        let deletion = cloud.provider.trash_room.deletion_runs();
        std::thread::scope(|scope| {
            let (ended, restore_ended) = std::sync::mpsc::channel();
            let provider = &cloud.provider;
            let restore = scope.spawn(move || {
                let outcome = provider.restore_from_trash("2026-12-06/docs/a.txt", &|| true);
                let _ = ended.send(());
                outcome
            });
            // This wait does not decide the result: the restore cannot
            // end while the deletion runs, however long it is given.
            assert!(
                restore_ended
                    .recv_timeout(Duration::from_millis(200))
                    .is_err(),
                "a restore ran while a deletion ran"
            );
            drop(deletion);
            let restored = restore.join().expect("the restore").expect("restored");
            assert_eq!(restored.as_str(), "docs/a.txt");
        });

        assert_eq!(cloud.provider.empty_trash(&|| true).expect("empty"), 0);
        assert!(cloud.trash().join("2026-12-06/docs/compared.txt").is_file());
    }

    /// A record keeps the spelling of the deleted path, and a volume
    /// that folds names keeps the file under the spelling of a folder of
    /// its day that was there first. Where the host gives no node, the
    /// name rule of the volume tells that the two are one path.
    #[test]
    fn a_compared_file_under_another_spelling_of_its_place_is_in_use() {
        let place = PathBuf::from("/cloud/.vapor/cloud-trash/2026-12-06/docs/b.txt");
        let file = PathBuf::from("/cloud/.vapor/cloud-trash/2026-12-06/Docs/b.txt");
        let places = BTreeSet::from([place.clone()]);

        assert!(InUse::new(places.clone(), NameRule::Folded).holds(&file, None));
        assert!(!InUse::new(places.clone(), NameRule::Exact).holds(&file, None));
        assert!(InUse::new(places, NameRule::Exact).holds(&place, None));
    }

    /// Where the host gives a node, a place that leads to the file by
    /// another path keeps it, through the provider and with no daemon.
    #[cfg(unix)]
    #[test]
    fn a_compared_file_that_its_place_reaches_by_another_path_stays() {
        let cloud = Cloud::new();
        let compared = cloud.discarded("2026-12-06/docs/b.txt", b"b");
        let other = cloud.discarded("2026-12-06/old/a.txt", b"a");
        // The place of the record leads to the same node by another
        // name, as another spelling does on a volume that folds names.
        let place = cloud.trash().join("2026-12-06/link/b.txt");
        fs::create_dir_all(place.parent().expect("a folder")).expect("folder");
        fs::hard_link(&compared, &place).expect("another name of the file");
        let record = cloud.open_record("2026-12-06/link/b.txt");

        let stored = cloud.stored(std::slice::from_ref(&record));
        let ids: Vec<String> = stored.entries().into_iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec!["2026-12-06/old/a.txt"]);
        assert_eq!(
            stored
                .restore("2026-12-06/docs/b.txt")
                .expect_err("compared")
                .kind,
            ProviderErrorKind::Transient
        );
        assert_eq!(stored.empty(), 1);
        assert!(compared.is_file(), "the file of a compared deletion went");
        assert!(!other.exists());

        assert!(cloud.provider.resume_follow_ups(vec![record]).is_empty());
        assert_eq!(
            cloud
                .provider
                .restore_from_trash("2026-12-06/docs/b.txt", &|| true)
                .expect_err("compared")
                .kind,
            ProviderErrorKind::Transient
        );
        assert_eq!(cloud.provider.empty_trash(&|| true).expect("empty"), 0);
        assert!(
            compared.is_file(),
            "the provider removed the file of a compared deletion"
        );
    }

    /// A runtime that ends during an empty stops it before the next
    /// removal: a runtime that holds the folder after it can have its
    /// own records, which this provider does not see.
    #[test]
    fn an_empty_stops_at_the_day_after_its_runtime_ended() {
        let cloud = Cloud::new();
        let early = cloud.discarded("2026-12-05/a.txt", b"a");
        let late = cloud.discarded("2026-12-06/b.txt", b"b");
        let asked = std::cell::Cell::new(0);
        let still_held = || {
            asked.set(asked.get() + 1);
            asked.get() == 1
        };

        let error = cloud.provider.empty_trash(&still_held).expect_err("ended");

        assert_eq!(error.kind, ProviderErrorKind::Transient);
        assert!(error.message.contains("after 1 file(s) went"), "{error:?}");
        assert!(!early.exists());
        assert!(late.is_file(), "a file went after its runtime ended");
    }

    #[test]
    fn a_restore_moves_nothing_once_its_runtime_ended() {
        let cloud = Cloud::new();
        let file = cloud.discarded("2026-12-06/docs/a.txt", b"a");

        let error = cloud
            .provider
            .restore_from_trash("2026-12-06/docs/a.txt", &|| false)
            .expect_err("ended");

        assert_eq!(error.kind, ProviderErrorKind::Transient);
        assert!(file.is_file());
        assert!(!cloud.root.join("docs").exists(), "a folder was made");
    }

    /// What is on a disk mounted in the cloud folder is not Vapor's: a
    /// restore makes no folder there and leaves the file in the trash.
    #[test]
    fn a_restore_makes_no_folder_on_a_disk_mounted_in_the_cloud_folder() {
        let cloud = Cloud::new();
        let disk = cloud.root.join("docs");
        fs::create_dir_all(&disk).expect("the mount point");
        let file = cloud.discarded("2026-12-06/docs/sub/a.txt", b"a");
        let mounts = vapor_platform::InMemoryMountTable::new([PathBuf::from("/"), disk.clone()]);
        let edge = TrashEdge::read(&cloud.root, &mounts, NameRule::Exact).expect("the edge");
        let tags = OpIdTagStore::new(Arc::new(
            vapor_platform::InMemoryFilesystemCapabilities::new(
                false,
                vapor_platform::CaseSensitivity::Sensitive,
            ),
        ));

        let error = restore(
            &edge,
            "2026-12-06/docs/sub/a.txt",
            &InUse::new(BTreeSet::new(), NameRule::Exact),
            None,
            &|| true,
            &tags,
        )
        .expect_err("on a disk");

        assert_eq!(error.kind, ProviderErrorKind::Permanent);
        assert!(!disk.join("sub").exists(), "a folder was made on the disk");
        assert!(file.is_file());
    }

    /// An empty takes the lock of the deletions for one day at a time.
    /// A deletion that runs between two days gets the lock, and the
    /// place that it notes keeps its file in the later day.
    #[test]
    fn an_empty_lets_a_deletion_run_between_two_days_and_keeps_its_file() {
        let cloud = Cloud::new();
        let early = cloud.discarded("2026-12-05/a.txt", b"a");
        let compared = cloud.discarded("2026-12-06/docs/compared.txt", b"c");
        let late = cloud.discarded("2026-12-06/b.txt", b"b");
        let record = cloud.open_record("2026-12-06/docs/compared.txt");
        let provider = Arc::new(cloud.provider);
        let deletion = provider.clone();
        BEFORE_A_DAY_IS_EMPTIED.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |day: &str| {
                if day != "2026-12-06" {
                    return;
                }
                let (taken, lock_taken) = std::sync::mpsc::channel();
                let runs = deletion.clone();
                std::thread::spawn(move || {
                    let _deletion = runs.trash_room.deletion_runs();
                    let _ = taken.send(());
                });
                // This wait only ends a run that would hang: the lock is
                // free between two days.
                assert!(
                    lock_taken.recv_timeout(Duration::from_secs(30)).is_ok(),
                    "the empty held its lock between two days"
                );
                assert!(deletion.resume_follow_ups(vec![record.clone()]).is_empty());
            }));
        });

        let removed = provider.empty_trash(&|| true);
        BEFORE_A_DAY_IS_EMPTIED.with(|hook| hook.borrow_mut().take());

        assert_eq!(removed.expect("empty"), 2);
        assert!(!early.exists());
        assert!(!late.exists());
        assert!(compared.is_file(), "the file of the deletion went");
    }

    /// A disk mounted at the folder that holds the trash puts the trash
    /// on that disk: what is there is not Vapor's.
    #[test]
    fn a_trash_under_a_disk_mounted_above_it_is_out_of_reach() {
        let cloud = Cloud::new();
        let on_the_disk = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        let mounts = vapor_platform::InMemoryMountTable::new([
            PathBuf::from("/"),
            cloud.root.join(".vapor"),
        ]);
        let trash = ListedCloudTrash::list_with_mounts(&cloud.root, &cloud.identity, &mounts)
            .and_then(|listed| listed.with_records(&cloud.identity, &[]))
            .expect("the trash of the folder");

        assert!(trash.entries().is_empty());
        assert_eq!(trash.empty(), 0);
        assert!(TrashEdge::read(&cloud.root, &mounts, NameRule::Exact).is_none());
        assert!(on_the_disk.is_file());
    }

    /// The direct way lists first and reads the records after: a record
    /// that a runtime stored between the two keeps its file.
    #[test]
    fn a_record_stored_after_the_list_keeps_its_file() {
        let cloud = Cloud::new();
        let compared = cloud.discarded("2026-12-06/docs/compared.txt", b"c");
        let other = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        let listed = ListedCloudTrash::list(&cloud.root, &cloud.identity).expect("listed");

        let trash = listed
            .with_records(
                &cloud.identity,
                &[cloud.open_record("2026-12-06/docs/compared.txt")],
            )
            .expect("the same folder");
        assert_eq!(trash.empty(), 1);
        assert!(compared.is_file());
        assert!(!other.exists());

        let listed = ListedCloudTrash::list(&cloud.root, &cloud.identity).expect("listed");
        assert!(
            listed.with_records("another-folder", &[]).is_none(),
            "the profile adopted another folder since the list"
        );
    }

    #[test]
    fn a_disk_mounted_in_the_trash_is_neither_listed_nor_entered() {
        let cloud = Cloud::new();
        let beside = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        let disk = cloud.trash().join("2026-12-06/disk");
        let on_the_disk = cloud.discarded("2026-12-06/disk/b.txt", b"b");
        let empty_on_the_disk = disk.join("empty");
        fs::create_dir_all(&empty_on_the_disk).expect("folder");
        let mounts =
            vapor_platform::InMemoryMountTable::new([PathBuf::from("/"), disk.to_path_buf()]);
        let trash = ListedCloudTrash::list_with_mounts(&cloud.root, &cloud.identity, &mounts)
            .and_then(|listed| listed.with_records(&cloud.identity, &[]))
            .expect("the trash of the folder");

        let ids: Vec<String> = trash.entries().into_iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec!["2026-12-06/docs/a.txt"]);
        assert_eq!(
            trash
                .restore("2026-12-06/disk/b.txt")
                .expect_err("a file of the disk")
                .kind,
            ProviderErrorKind::NotFound
        );
        assert_eq!(trash.empty(), 1);
        assert!(!beside.exists());
        assert!(on_the_disk.is_file());
        assert!(empty_on_the_disk.is_dir(), "no folder of the disk goes");
    }

    #[test]
    fn the_trash_of_a_folder_that_the_profile_did_not_adopt_is_out_of_reach() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let root = vapor_shared::paths::canonicalize(dir.path())
            .expect("temp")
            .join("cloud");
        let file = cloud_trash_root(&root).join("2026-12-06/docs/a.txt");
        fs::create_dir_all(file.parent().expect("a folder")).expect("folder");
        fs::write(&file, b"a").expect("file");

        // A folder with no marker.
        assert!(StoredCloudTrash::open(&root, "the-adopted-folder", &[]).is_none());
        let identity = crate::root_marker::adopt(&root, "device-test", SystemTime::now())
            .expect("adopt")
            .root_id;
        // A folder whose marker holds another identity.
        assert!(StoredCloudTrash::open(&root, "the-adopted-folder", &[]).is_none());
        // A root that the profile adopted with no identity: nothing tells
        // it from a folder that took its path.
        assert!(StoredCloudTrash::open(&root, "", &[]).is_none());
        let trash = StoredCloudTrash::open(&root, &identity, &[]).expect("adopted");
        assert_eq!(trash.entries().len(), 1);
    }

    #[test]
    fn the_provider_neither_restores_nor_empties_in_a_folder_that_took_the_place_of_the_root() {
        for stranger_has_a_marker in [false, true] {
            let cloud = Cloud::new();
            fs::rename(&cloud.root, cloud.dir.path().join("away")).expect("the root went away");
            let file = cloud.discarded("2026-12-06/docs/a.txt", b"a");
            if stranger_has_a_marker {
                crate::root_marker::adopt(&cloud.root, "device-test", SystemTime::now())
                    .expect("adopt");
            }

            let error = cloud
                .provider
                .restore_from_trash("2026-12-06/docs/a.txt", &|| true)
                .expect_err("not the root");
            assert_eq!(error.kind, ProviderErrorKind::CloudRootUnavailable);
            let error = cloud
                .provider
                .empty_trash(&|| true)
                .expect_err("not the root");
            assert_eq!(error.kind, ProviderErrorKind::CloudRootUnavailable);
            assert!(file.is_file(), "{stranger_has_a_marker}");
        }
    }
}
