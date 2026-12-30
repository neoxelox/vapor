//! The trash of a cloud folder on a disk as `vapor trash` shows it:
//! the files in it, one file put back, and the whole trash emptied.
//!
//! A file is in a day of the trash only once the comparison of its
//! deletion ended: until then it is in the comparing area
//! ([`super::comparing`]), which no reader here lists. So each file in
//! a day is in the trash for good, and nothing but a restore, an empty,
//! the purge, and a take of room acts on it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use vapor_platform::fs_caps::{
    CaseSensitivity, FilesystemCapabilities, NativeFilesystemCapabilities,
};
use vapor_platform::fs_ops::{self, FirstFailure, NodeId, VolumeId, node_of_metadata};
use vapor_platform::mounts::{self, MountTable, NameRule, NativeMountTable};
use vapor_shared::constants;

use super::taken_root::{MarkerState, TakenRoot};
use super::{
    MAX_FILE_NAME_BYTES, cloud_trash_root, is_a_trash_day, is_internal_file_name,
    look_at_trash_folder, marker_identity, purge_cloud_trash, remove_empty_trash_folders,
    stem_and_extension, trash_folder,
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
    /// Where the file is.
    pub stored_at: PathBuf,
}

/// Why the trash of a cloud folder could not be read. Each holds the
/// cause in words.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnreadCloudTrash {
    /// The cloud folder is not there, or the folder at its path has no
    /// marker: on Linux, a disk that is not connected can leave the
    /// empty folder that it is mounted at.
    Away(String),
    /// The folder is there, and the system refused a read.
    Unreadable(String),
}

/// The files in the trash of the cloud folder of a profile at one
/// moment. A restore and an empty act on these files only: a file that
/// came after the list is the file of a deletion that the user did not
/// see listed.
#[derive(Debug)]
pub struct ListedCloudTrash {
    root: PathBuf,
    /// Where the volume of the trash ends, as it was at the list.
    /// `None` when there is no trash, or its volume or the mounts of
    /// the host could not be read: nothing is listed then.
    edge: Option<TrashEdge>,
    files: ReadFiles,
    /// Why a part of the trash, or all of it, is not in `files`.
    unread: Option<String>,
}

/// The files that a read of the trash found, each with what the read
/// saw of it. A file that took the path of one of them since is another
/// file, and nothing acts on it.
type ReadFiles = BTreeMap<PathBuf, SeenFile>;

/// What a read of the trash saw of a file. The node alone does not name
/// a file: ext4 gives the node of a removed file to the next one made.
/// A new file at the path with the same node, size, and modification
/// time is not told apart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SeenFile {
    /// `None` on a host that gives none (Windows): the size and the time
    /// alone tell there.
    node: Option<NodeId>,
    size_bytes: u64,
    modified: Option<SystemTime>,
}

impl SeenFile {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            node: node_of_metadata(metadata),
            size_bytes: metadata.len(),
            modified: metadata.modified().ok(),
        }
    }

    /// The same text for the same file at each read, also after its
    /// disk was connected again. An empty file has no node in it: macOS
    /// makes one up for it on exFAT and FAT32, another at each time.
    fn key(&self) -> String {
        let node = self.node.filter(|_| self.size_bytes > 0);
        let modified = self.modified.map(|modified| {
            modified.duration_since(UNIX_EPOCH).map_or_else(
                |before| format!("-{}", before.duration().as_nanos()),
                |since| since.as_nanos().to_string(),
            )
        });
        format!(
            "{:?} {} {modified:?}",
            node.map(NodeId::number_on_the_volume),
            self.size_bytes
        )
    }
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
        Self::look(root, adopted_identity).ok().flatten()
    }

    /// [`Self::list`], with the reason when the folder cannot be read or
    /// has no marker. `Ok(None)` is a folder that is not the root that
    /// the profile adopted.
    pub fn look(root: &Path, adopted_identity: &str) -> Result<Option<Self>, UnreadCloudTrash> {
        Self::look_with_mounts(
            root,
            adopted_identity,
            &NativeMountTable::for_current_host(),
        )
    }

    fn look_with_mounts(
        root: &Path,
        adopted_identity: &str,
        mounts: &dyn MountTable,
    ) -> Result<Option<Self>, UnreadCloudTrash> {
        if adopted_identity.is_empty() {
            return Ok(None);
        }
        let root = vapor_shared::paths::canonicalize(root).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                UnreadCloudTrash::Away(
                    "the cloud folder is not there; its disk may not be connected".to_string(),
                )
            } else {
                UnreadCloudTrash::Unreadable(format!("cannot read {}: {error}", root.display()))
            }
        })?;
        let identity = marker_identity(&root)
            .map_err(|error| UnreadCloudTrash::Unreadable(error.message))?
            .ok_or_else(|| {
                UnreadCloudTrash::Away(
                    "the folder at this path does not have the marker of this profile; its disk \
                     may not be connected"
                        .to_string(),
                )
            })?;
        if identity != adopted_identity {
            return Ok(None);
        }
        let names =
            match NativeFilesystemCapabilities::for_current_host().case_sensitivity_at(&root) {
                CaseSensitivity::Insensitive => NameRule::Folded,
                CaseSensitivity::Sensitive => NameRule::Exact,
            };
        let mut failure = FirstFailure::default();
        let edge = failure
            .note(
                &cloud_trash_root(&root),
                TrashEdge::look(&root, mounts, names),
            )
            .flatten();
        let files = edge
            .as_ref()
            .map(|edge| read_files(edge, &mut failure))
            .unwrap_or_default();
        Ok(Some(Self {
            root,
            edge,
            files,
            unread: failure.into_text(),
        }))
    }

    /// Why a part of the trash, or all of it, is not in the list. `None`
    /// for a trash that was read in full, and for a folder that has none.
    pub fn unread(&self) -> Option<&str> {
        self.unread.as_deref()
    }

    /// One key for each file that the trash held at the list. A file
    /// has the same key at each list, and a file that took its path has
    /// another one, as far as [`SeenFile`] tells them apart.
    pub fn file_keys(&self) -> Vec<Vec<u8>> {
        let trash = cloud_trash_root(&self.root);
        self.files
            .iter()
            .map(|(file, seen)| {
                let path = file.strip_prefix(&trash).unwrap_or(file);
                let mut key = path.as_os_str().as_encoded_bytes().to_vec();
                key.push(0);
                key.extend_from_slice(seen.key().as_bytes());
                key
            })
            .collect()
    }

    /// The cloud folder, with its links resolved.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Every file in the trash at the list, oldest day first.
    pub fn entries(&self) -> Vec<CloudTrashEntry> {
        let trash = cloud_trash_root(&self.root);
        self.files
            .iter()
            .filter_map(|(file, seen)| entry_of(&trash, file, *seen))
            .collect()
    }

    /// Puts the file `id` back in the cloud folder, when the trash held
    /// it at the list: at the path it had, or next to it when that path
    /// is taken. Returns where it is now.
    pub fn restore(&self, id: &str) -> Result<RemotePath, ProviderError> {
        let edge = self.edge.as_ref().ok_or_else(|| no_edge(&self.root, id))?;
        let tags = native_tags();
        restore(edge, id, &self.files, &tags)
    }

    /// Takes the file `id` out of the trash, when the trash held it at
    /// the list, for a place that is not in the cloud folder. `bring`
    /// gets the path of the file, copies it, and returns where the copy
    /// is; it fails when the file left the trash before the copy was
    /// whole. The file leaves the trash only once `bring` made the copy.
    /// A file that leaves the trash after that, by an empty, a purge, or
    /// another restore, leaves the copy as it is: it can be the last
    /// one. A file that stays in the trash takes its copy away again, so
    /// that no second restore makes a second copy.
    pub fn take_out(
        &self,
        id: &str,
        bring: impl FnOnce(&Path) -> io::Result<PathBuf>,
    ) -> Result<PathBuf, ProviderError> {
        self.take_out_with(id, bring, |file| fs::remove_file(file))
    }

    /// [`Self::take_out`], which removes the file from the trash with
    /// `remove`.
    fn take_out_with(
        &self,
        id: &str,
        bring: impl FnOnce(&Path) -> io::Result<PathBuf>,
        remove: impl FnOnce(&Path) -> io::Result<()>,
    ) -> Result<PathBuf, ProviderError> {
        let edge = self.edge.as_ref().ok_or_else(|| no_edge(&self.root, id))?;
        let (file, _) = file_to_restore(edge, id, &self.files)?;
        let copy = bring(&file).map_err(|error| {
            if fs::symlink_metadata(&file).is_err() {
                no_file(&self.root, id)
            } else {
                not_put_back(id, &error)
            }
        })?;
        let copied = fs::symlink_metadata(&copy)
            .ok()
            .filter(fs::Metadata::is_file)
            .map(|metadata| SeenFile::of(&metadata));
        let seen = self.files.get(&file).copied();
        let still_held = || seen.is_some_and(|seen| is_the_file_read(&file, seen));
        if still_held()
            && let Err(error) = remove(&file)
            // A removal can fail after it took the file, as on a mount
            // that lost the answer: the copy is the last one then.
            && still_held()
        {
            return Err(copy_taken_back(id, &copy, copied, &error));
        }
        let tags = native_tags();
        tidy_after(edge, &file, &copy, &tags);
        Ok(copy)
    }

    /// Removes the files that the trash held at the list, for good.
    /// Returns how many went.
    pub fn empty(&self) -> usize {
        self.edge
            .as_ref()
            .map_or(0, |edge| remove_files(edge, &self.files))
    }

    fn purge(&self, retention: Duration, now: SystemTime) -> usize {
        self.edge.as_ref().map_or(0, |edge| {
            purge_cloud_trash(&self.root, edge, retention, now)
        })
    }
}

/// Purges the trash of the cloud folder `root` of a profile that has
/// no runtime, as [`crate::Provider::purge_trash`] does, but only when
/// [`ListedCloudTrash::list`] takes the folder for the root that the
/// profile adopted. Returns how many days went.
pub fn purge_trash_of_stored(
    root: &Path,
    adopted_identity: &str,
    retention: Duration,
    now: SystemTime,
) -> usize {
    ListedCloudTrash::list(root, adopted_identity).map_or(0, |trash| trash.purge(retention, now))
}

/// The files in the days of the trash that `edge` reads, each as it is
/// now. A file on a disk mounted in the trash is none of them, and
/// neither is one that no entry can name (a name that is not text, or
/// that has a `\`): nobody saw it in a list, so an empty leaves it.
fn read_files(edge: &TrashEdge, failure: &mut FirstFailure) -> ReadFiles {
    let mut files = ReadFiles::new();
    for day in days(edge.trash(), failure) {
        for file in edge.files_under(&edge.trash().join(day), failure) {
            let Some(metadata) = failure.note(&file, fs::symlink_metadata(&file)) else {
                continue;
            };
            let seen = SeenFile::of(&metadata);
            let named = entry_of(edge.trash(), &file, seen)
                .ok_or_else(|| io::Error::other("Vapor cannot show a file with such a name"));
            if failure.note(&file, named).is_some() {
                files.insert(file, seen);
            }
        }
    }
    files
}

fn native_tags() -> OpIdTagStore {
    OpIdTagStore::new(Arc::new(NativeFilesystemCapabilities::for_current_host()))
}

/// Whether the Finder wrote `file`, with the name `name`, into a folder of
/// the trash that a person looked into. Nobody deleted it, so it is no item,
/// and it goes with its day. One with the tag of an upload was synced, by a
/// rule of the user, and is an item like each other file.
fn is_from_the_finder(file: &Path, name: &str) -> bool {
    name == constants::filtering::FINDER_FOLDER_FILE && native_tags().read_op_id(file).is_none()
}

/// Whether `file` still names the file that a read found as `seen`.
fn is_the_file_read(file: &Path, seen: SeenFile) -> bool {
    fs::symlink_metadata(file)
        .is_ok_and(|metadata| metadata.is_file() && SeenFile::of(&metadata) == seen)
}

/// The answer for a file `id` that the trash of the cloud folder `root`
/// does not hold, or holds out of reach.
fn no_file(root: &Path, id: &str) -> ProviderError {
    ProviderError::not_found(format!(
        "the trash of the cloud folder {} holds no file {id}",
        root.display()
    ))
}

/// The answer for the file `id` of the trash of `root` when the trash
/// has no [`TrashEdge`]: it is missing, or it is out of reach.
fn no_edge(root: &Path, id: &str) -> ProviderError {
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
/// and syncs as a file that is new in the cloud. Only a file in `seen`
/// comes back. Returns where it is now.
fn restore(
    edge: &TrashEdge,
    id: &str,
    seen: &ReadFiles,
    tags: &OpIdTagStore,
) -> Result<RemotePath, ProviderError> {
    let (file, wanted) = file_to_restore(edge, id, seen)?;
    let day = id.split('/').next().unwrap_or(id);
    let restored =
        place_back(edge, &file, &wanted, day).map_err(|error| not_put_back(id, &error))?;
    tidy_after(edge, &file, &root_path(edge.root(), &restored), tags);
    Ok(restored)
}

fn not_put_back(id: &str, error: &io::Error) -> ProviderError {
    ProviderError::permanent(format!("cannot put {id} back: {error}"))
}

/// The answer when the file `id` stays in the trash after its copy at
/// `copy` was made: the copy goes again, when `copy` is still the file
/// `copied` that the restore made, and the answer says so.
fn copy_taken_back(
    id: &str,
    copy: &Path,
    copied: Option<SeenFile>,
    error: &io::Error,
) -> ProviderError {
    let stays = format!("cannot take {id} out of the trash: {error}; it stays there");
    if !copied.is_some_and(|copied| is_the_file_read(copy, copied)) {
        return ProviderError::permanent(format!(
            "{stays}, and {} is not the copy that the restore made, so it stays as it is",
            copy.display()
        ));
    }
    match fs::remove_file(copy) {
        Ok(()) => ProviderError::permanent(stays),
        Err(left) => ProviderError::permanent(format!(
            "{stays}, and a copy of it stays at {} ({left})",
            copy.display()
        )),
    }
}

/// Ends a restore of `file`, which left the trash and is at `restored`
/// now. A tag in an attribute went with the file; a tag in a side file
/// stayed at the old path, and would keep its folder in the trash.
fn tidy_after(edge: &TrashEdge, file: &Path, restored: &Path, tags: &OpIdTagStore) {
    let _ = tags.remove(restored);
    let _ = tags.remove(file);
    remove_empty_trash_folders(edge.trash(), file);
}

/// The file `id` of the trash that `edge` reads, and the path that it
/// had in the cloud folder. Only a file in `seen` is one.
fn file_to_restore(
    edge: &TrashEdge,
    id: &str,
    seen: &ReadFiles,
) -> Result<(PathBuf, RemotePath), ProviderError> {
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
    if !seen
        .get(&file)
        .is_some_and(|seen| is_the_file_read(&file, *seen))
    {
        return Err(not_there());
    }
    let wanted = RemotePath::new(original.join("/")).map_err(|_| not_there())?;
    Ok((file, wanted))
}

/// Removes `files` of the trash that `edge` reads, and then the
/// folders of their days that hold nothing. Returns how many files
/// went. A path that names another file than the read found (a new
/// deletion of the same path, after a restore moved the file away) or
/// no file keeps what is there. The look at the file and the removal
/// are two calls: a file that takes the path between them, after a
/// restore and a deletion that both ran since the look, still goes.
/// A trash that is a link now removes nothing.
fn remove_files(edge: &TrashEdge, files: &ReadFiles) -> usize {
    if trash_folder(edge.root()).as_deref() != Some(edge.trash()) {
        return 0;
    }
    let removed = files
        .iter()
        .filter(|(file, seen)| is_the_file_read(file, **seen) && fs::remove_file(file).is_ok())
        .count();
    for day in days_of(edge.trash(), files.keys()) {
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
    // Nobody says which folder this one has to be.
    let cloud = TakenRoot::new(root.to_path_buf(), None, MarkerState::default());
    for name in names {
        match cloud
            .open()?
            .rename_to_a_free_name(file, &root_path(root, &name))
        {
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
    let name = restored_name(OsStr::new(file_name), day, attempt)
        .into_string()
        .ok()?;
    RemotePath::new(match folder {
        Some(folder) => format!("{folder}/{name}"),
        None => name,
    })
    .ok()
}

/// The name next to `name` that a restore gives a file whose path is
/// taken: `notes~restored-2026-12-06.txt` for `notes.txt`, and
/// `notes~restored-2026-12-06-2.txt` at the second attempt. A name that
/// would be too long for a volume loses the end of its stem. A name that
/// is not text keeps its bytes, and the mark goes at its end.
pub(super) fn restored_name(name: &OsStr, day: &str, attempt: u8) -> OsString {
    let suffix = if attempt == 1 {
        day.to_string()
    } else {
        format!("{day}-{attempt}")
    };
    let Some(text) = name.to_str() else {
        let mut marked = name.to_os_string();
        marked.push(format!("~restored-{suffix}"));
        return marked;
    };
    let (stem, extension) = stem_and_extension(text);
    let mark = format!("~restored-{suffix}{extension}");
    let mut keep = stem
        .len()
        .min(MAX_FILE_NAME_BYTES.saturating_sub(mark.len()));
    while !stem.is_char_boundary(keep) {
        keep -= 1;
    }
    format!("{}{mark}", &stem[..keep]).into()
}

/// The day folders of the trash folder `trash` that hold one of
/// `files`.
fn days_of<'a>(trash: &Path, files: impl Iterator<Item = &'a PathBuf>) -> BTreeSet<String> {
    files
        .filter_map(
            |file| match file.strip_prefix(trash).ok()?.components().next()? {
                Component::Normal(day) => Some(day.to_string_lossy().into_owned()),
                _ => None,
            },
        )
        .collect()
}

fn root_path(root: &Path, path: &RemotePath) -> PathBuf {
    path.as_str()
        .split('/')
        .fold(root.to_path_buf(), |path, name| path.join(name))
}

/// The entry of `file`, a file of the trash folder `trash` that a read
/// found as `seen`. `None` when its path has no name that an id and a
/// path of the cloud can hold.
fn entry_of(trash: &Path, file: &Path, seen: SeenFile) -> Option<CloudTrashEntry> {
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
        discarded_at_ms: day_start_ms(names.first()?)?,
        size_bytes: seen.size_bytes,
        stored_at: file.to_path_buf(),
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

/// When the folder of its own with the name `name` was made, in
/// milliseconds since the Unix epoch.
pub(super) fn own_folder_ms(name: &str) -> Option<u64> {
    if !is_own_folder(name) {
        return None;
    }
    let (millis, _) = name.strip_prefix('~')?.split_once('-')?;
    millis.parse().ok()
}

/// The day folders of the trash folder `trash`, oldest first.
pub(super) fn days(trash: &Path, failure: &mut FirstFailure) -> Vec<String> {
    let mut days: Vec<String> = failure
        .entries(trash)
        .into_iter()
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
        Self::look(root, table, names).ok().flatten()
    }

    /// [`Self::read`], with the cause when the trash is there and is out
    /// of reach. `Ok(None)` is a trash that is missing or a link.
    fn look(root: &Path, table: &dyn MountTable, names: NameRule) -> io::Result<Option<Self>> {
        let a_disk = || io::Error::other("a disk is mounted at it");
        let Some(trash) = look_at_trash_folder(root)? else {
            return Ok(None);
        };
        let volume = fs_ops::volume_of(&trash)?;
        if fs_ops::volume_of(root)? != volume {
            return Err(a_disk());
        }
        let points = table.mount_points()?;
        let root_disks = mounts::mounts_inside(&points, root, names);
        if root_disks
            .iter()
            .any(|point| names.starts_with(&trash, point))
        {
            return Err(a_disk());
        }
        let disks = points
            .into_iter()
            .filter(|point| names.starts_with(point, &trash))
            .collect();
        Ok(Some(Self {
            root: root.to_path_buf(),
            trash,
            volume,
            disks,
            root_disks,
            names,
        }))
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

    /// The regular files under `folder`, at any depth, but Vapor's own,
    /// the ones on a disk, and the ones that the Finder wrote here. A link
    /// is no file and no folder here, and is not followed.
    fn files_under(&self, folder: &Path, failure: &mut FirstFailure) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let mut folders: Vec<PathBuf> = self.folders_to_walk(folder, failure).into_iter().collect();
        while let Some(current) = folders.pop() {
            for child in failure.entries(&current) {
                let Some(kind) = failure.note(&child.path(), child.file_type()) else {
                    continue;
                };
                if kind.is_dir() {
                    folders.extend(self.folders_to_walk(&child.path(), failure));
                } else if kind.is_file() {
                    let name = child.file_name();
                    let name = name.to_string_lossy();
                    if !is_internal_file_name(&name) && !is_from_the_finder(&child.path(), &name) {
                        files.push(child.path());
                    }
                }
            }
        }
        files.sort();
        files
    }

    /// `folder`, when it is a folder that is on no disk.
    fn folders_to_walk(&self, folder: &Path, failure: &mut FirstFailure) -> Option<PathBuf> {
        let metadata = failure.note(folder, fs::symlink_metadata(folder))?;
        (metadata.is_dir() && !self.is_a_disk(folder, &metadata)).then(|| folder.to_path_buf())
    }

    /// Removes `folder` and each folder under it that holds nothing, the
    /// deepest first. A folder that holds something stays, and a disk is
    /// not entered.
    fn remove_empty_folders(&self, folder: &Path) {
        // A folder that cannot be read stays.
        let mut failure = FirstFailure::default();
        let mut folders: Vec<PathBuf> = self
            .folders_to_walk(folder, &mut failure)
            .into_iter()
            .collect();
        let mut index = 0;
        while let Some(current) = folders.get(index).cloned() {
            for child in failure.entries(&current) {
                if child.file_type().is_ok_and(|kind| kind.is_dir()) {
                    folders.extend(self.folders_to_walk(&child.path(), &mut failure));
                }
            }
            index += 1;
        }
        for folder in folders.iter().rev() {
            let _ = fs_ops::remove_empty_folder(folder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::FilesystemProvider;
    use crate::{Provider, ProviderErrorKind};

    struct Cloud {
        _dir: tempfile::TempDir,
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
                _dir: dir,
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

        /// Puts a file of `bytes` at `path` in the comparing area, where
        /// a deletion whose comparison did not end keeps it.
        fn compared(&self, path: &str, bytes: &[u8]) -> PathBuf {
            self.discarded(
                &format!(
                    "{}/0123456789abcdef/default/0123456789abcdef-0/{path}",
                    constants::provider::CLOUD_TRASH_COMPARING_DIRECTORY
                ),
                bytes,
            )
        }

        fn listed(&self) -> ListedCloudTrash {
            ListedCloudTrash::list(&self.root, &self.identity).expect("the trash of the folder")
        }

        fn listed_with(&self, mounts: &dyn MountTable) -> ListedCloudTrash {
            ListedCloudTrash::look_with_mounts(&self.root, &self.identity, mounts)
                .expect("read")
                .expect("the trash of the folder")
        }
    }

    fn day_ms(day: &str) -> u64 {
        day_start_ms(day).expect("a day")
    }

    /// The files of the trash that `edge` reads, as a list reads them.
    fn read_files(edge: &TrashEdge) -> ReadFiles {
        super::read_files(edge, &mut FirstFailure::default())
    }

    fn side_file_tags() -> OpIdTagStore {
        OpIdTagStore::new(Arc::new(
            vapor_platform::InMemoryFilesystemCapabilities::new(
                false,
                vapor_platform::CaseSensitivity::Sensitive,
            ),
        ))
    }

    /// macOS takes a file named `._*` for one of its own, and removes a
    /// folder that holds nothing else with that file in it.
    #[test]
    fn a_file_with_a_name_of_macos_stays_when_the_one_next_to_it_leaves_the_trash() {
        for emptied in [false, true] {
            let cloud = Cloud::new();
            cloud.discarded("2026-12-06/docs/a.txt", b"first");
            let trash = cloud.listed();
            // Deleted after the list was read.
            let notes = cloud.discarded("2026-12-06/docs/._notes.txt", b"of the user");
            if emptied {
                assert_eq!(trash.empty(), 1);
            } else {
                trash.restore("2026-12-06/docs/a.txt").expect("restore");
            }
            let kept = fs::read(&notes).expect("it stays in the trash");
            assert_eq!(kept, b"of the user", "emptied: {emptied}");
        }
    }

    #[test]
    fn the_list_names_each_file_with_its_path_in_the_cloud_folder_and_its_day() {
        let cloud = Cloud::new();
        cloud.discarded("2026-12-06/docs/a.txt", b"first");
        // Deleted again the same day: a folder of its own.
        cloud.discarded("2026-12-06/~1765000000000-0/docs/a.txt", b"second");
        cloud.discarded("2026-12-05/b.txt", b"b");
        cloud.compared("docs/compared.txt", b"c");
        // Vapor's own files, and a folder that is no day.
        cloud.discarded(
            &format!("2026-12-05/{}stage", constants::provider::TEMP_FILE_PREFIX),
            b"t",
        );
        cloud.discarded("notes/x.txt", b"x");

        let entries = cloud.listed().entries();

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
        let stored: Vec<Vec<u8>> = entries
            .iter()
            .map(|entry| fs::read(&entry.stored_at).expect("where it is"))
            .collect();
        assert_eq!(stored, [&b"b"[..], b"first", b"second"]);
    }

    #[test]
    fn the_file_that_the_finder_writes_is_no_item_and_a_synced_one_is() {
        let cloud = Cloud::new();
        cloud.discarded("2026-12-06/docs/.DS_Store", b"the look of a person");
        cloud.discarded("2026-12-06/docs/desktop.ini", b"a rule can sync it");
        let synced = cloud.discarded("2026-12-06/plans/.DS_Store", b"this too");
        cloud
            .provider
            .tag_store()
            .write_op_id(&synced, "op-of-the-last-upload")
            .expect("tag");

        let trash = cloud.listed();

        let listed: Vec<String> = trash.entries().into_iter().map(|entry| entry.id).collect();
        assert_eq!(
            listed,
            ["2026-12-06/docs/desktop.ini", "2026-12-06/plans/.DS_Store"]
        );
        assert_eq!(trash.empty(), 2);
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
        let trash = cloud.listed();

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
    fn a_file_leaves_the_trash_for_another_folder_only_once_its_copy_is_there() {
        let cloud = Cloud::new();
        let file = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        let tags = cloud.provider.tag_store();
        tags.write_op_id(&file, "op-of-the-last-upload")
            .expect("tag");
        let copy = cloud._dir.path().join("copy.txt");
        let trash = cloud.listed();
        let id = "2026-12-06/docs/a.txt";

        let error = trash
            .take_out(id, |_| Err(io::Error::other("the disk is full")))
            .expect_err("no copy");
        assert!(error.message.contains("the disk is full"), "{error:?}");
        assert_eq!(fs::read(&file).expect("kept"), b"a");

        let taken = trash.take_out(id, |from| {
            assert_eq!(from, file);
            fs::copy(from, &copy).map(|_| copy.clone())
        });
        assert_eq!(taken.expect("taken out"), copy);
        assert_eq!(tags.read_op_id(&copy), None, "it is nobody's upload");
        assert!(!cloud.trash().join("2026-12-06").exists(), "it stays");

        // A file that took the path during the copy is another deletion.
        cloud.discarded(id, b"a");
        let trash = cloud.listed();
        trash
            .take_out(id, |from| {
                fs::remove_file(from)?;
                fs::write(from, b"another").map(|()| copy.clone())
            })
            .expect("taken out");
        assert_eq!(fs::read(&file).expect("kept"), b"another");
        let gone = cloud.listed().take_out("2026-12-06/b.txt", |_| {
            panic!("no file to copy");
        });
        assert_eq!(gone.expect_err("no item").kind, ProviderErrorKind::NotFound);
    }

    #[test]
    fn a_file_that_leaves_the_trash_after_its_copy_keeps_the_copy_and_one_before_gives_none() {
        let cloud = Cloud::new();
        let id = "2026-12-06/docs/a.txt";
        let file = cloud.discarded(id, b"a");
        let copy = cloud._dir.path().join("copy.txt");

        // An empty or a purge took it once the copy was whole: the copy
        // is the last one.
        let taken = cloud.listed().take_out(id, |from| {
            fs::copy(from, &copy)?;
            fs::remove_file(from).map(|()| copy.clone())
        });
        assert_eq!(taken.expect("the copy stays"), copy);
        assert_eq!(fs::read(&copy).expect("copy"), b"a");
        assert!(!file.exists());

        // A removal that took the file and then failed, as on a mount
        // that lost the answer.
        fs::remove_file(&copy).expect("a new start");
        cloud.discarded(id, b"a");
        let taken = cloud.listed().take_out_with(
            id,
            |from| fs::copy(from, &copy).map(|_| copy.clone()),
            |file| {
                fs::remove_file(file)?;
                Err(io::Error::other("the answer was lost"))
            },
        );
        assert_eq!(taken.expect("the copy stays"), copy);
        assert_eq!(fs::read(&copy).expect("copy"), b"a");
        assert!(!file.exists());

        cloud.discarded(id, b"a");
        let gone = cloud.listed().take_out(id, |from| {
            fs::remove_file(from)?;
            Err(io::Error::new(io::ErrorKind::NotFound, "it went"))
        });
        assert_eq!(gone.expect_err("no copy").kind, ProviderErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_leave_the_trash_takes_its_copy_away_again() {
        use std::os::unix::fs::PermissionsExt;
        let cloud = Cloud::new();
        let id = "2026-12-06/docs/a.txt";
        let file = cloud.discarded(id, b"a");
        let folder = file.parent().expect("folder").to_path_buf();
        let copy = cloud._dir.path().join("copy.txt");
        let trash = cloud.listed();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).expect("read only");

        let refused = trash.take_out(id, |from| fs::copy(from, &copy).map(|_| copy.clone()));
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).expect("writable");
        let error = refused.expect_err("it stays in the trash");
        assert!(error.message.contains("it stays there"), "{error:?}");
        assert!(!copy.exists(), "a second restore makes no second copy");
        assert_eq!(fs::read(&file).expect("kept"), b"a");
        assert_eq!(cloud.listed().entries().len(), 1);
    }

    #[test]
    fn a_file_that_took_the_path_of_the_copy_stays_when_the_restore_takes_the_copy_back() {
        let cloud = Cloud::new();
        let id = "2026-12-06/docs/a.txt";
        let file = cloud.discarded(id, b"a");
        let copy = cloud._dir.path().join("copy.txt");
        let other = cloud._dir.path().join("other.txt");

        let refused = cloud.listed().take_out_with(
            id,
            |from| fs::copy(from, &copy).map(|_| copy.clone()),
            |_| {
                fs::write(&other, b"the user's")?;
                fs::rename(&other, &copy)?;
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "refused"))
            },
        );
        let error = refused.expect_err("it stays in the trash");
        assert!(error.message.contains("not the copy"), "{error:?}");
        assert_eq!(fs::read(&copy).expect("kept"), b"the user's");
        assert_eq!(fs::read(&file).expect("kept"), b"a");
    }

    #[test]
    fn a_restored_name_keeps_the_extension_and_marks_a_name_that_is_not_text() {
        let name = |name: &str, attempt| restored_name(OsStr::new(name), "2026-12-06", attempt);
        assert_eq!(name("notes.txt", 1), "notes~restored-2026-12-06.txt");
        assert_eq!(name("notes.txt", 2), "notes~restored-2026-12-06-2.txt");
        assert_eq!(name(".profile", 1), ".profile~restored-2026-12-06");
        assert_eq!(name("docs", 1), "docs~restored-2026-12-06");
        // Also one whose last dot ends a sentence.
        for long in [
            format!("{}.txt", "n".repeat(251)),
            format!("1. {}", "ü".repeat(120)),
        ] {
            for (what, name) in [
                ("restored", name(&long, 8).into_string().expect("text")),
                (
                    "copy",
                    super::super::copy_name_that_fits(&long, 1, Some(u64::MAX)),
                ),
            ] {
                assert!(name.len() <= MAX_FILE_NAME_BYTES, "{what}: {name}");
                assert!(name.starts_with(&long[..1]), "{what}: {name}");
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::{OsStrExt, OsStringExt};
            let bytes = restored_name(OsStr::from_bytes(b"a\xff.txt"), "2026-12-06", 1);
            assert_eq!(bytes.into_vec(), b"a\xff.txt~restored-2026-12-06".to_vec());
        }
    }

    #[test]
    fn a_restored_file_leaves_no_tag_in_the_trash_where_the_tag_is_a_side_file() {
        let cloud = Cloud::new();
        let tags = side_file_tags();
        let file = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        tags.write_op_id(&file, "op-of-the-last-upload")
            .expect("tag");

        let mounts = vapor_platform::InMemoryMountTable::new([PathBuf::from("/")]);
        let edge = TrashEdge::read(&cloud.root, &mounts, NameRule::Exact).expect("the edge");
        let restored =
            restore(&edge, "2026-12-06/docs/a.txt", &read_files(&edge), &tags).expect("restore");

        assert_eq!(restored.as_str(), "docs/a.txt");
        assert_eq!(tags.read_op_id(&cloud.root.join("docs/a.txt")), None);
        assert!(
            !cloud.trash().join("2026-12-06").exists(),
            "the side file of the tag kept its folder in the trash"
        );
    }

    #[test]
    fn a_restore_finds_only_a_file_in_a_day_of_the_trash() {
        let cloud = Cloud::new();
        cloud.discarded("2026-12-06/docs/a.txt", b"a");
        let compared = cloud.compared("docs/compared.txt", b"c");
        fs::write(cloud.root.join("outside.txt"), b"o").expect("a file of the cloud folder");
        let trash = cloud.listed();
        let comparing = format!(
            "{}/0123456789abcdef/default/0123456789abcdef-0/docs/compared.txt",
            constants::provider::CLOUD_TRASH_COMPARING_DIRECTORY
        );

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
            comparing.as_str(),
        ] {
            let error = trash.restore(id).expect_err(id);
            assert_eq!(error.kind, ProviderErrorKind::NotFound, "{id}: {error}");
        }
        assert!(compared.is_file());
        assert!(!cloud.root.join("docs/compared.txt").exists());
        assert!(cloud.root.join("outside.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_restore_never_leaves_the_cloud_folder_through_a_link() {
        let cloud = Cloud::new();
        let file = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        let nested = cloud.discarded("2026-12-06/docs/sub/b.txt", b"b");
        let elsewhere = cloud.root.with_file_name("elsewhere");
        fs::create_dir_all(&elsewhere).expect("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, cloud.root.join("docs")).expect("link");

        for (id, file) in [
            ("2026-12-06/docs/a.txt", &file),
            ("2026-12-06/docs/sub/b.txt", &nested),
        ] {
            let error = cloud.listed().restore(id).expect_err("a link");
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
    fn an_empty_removes_every_file_in_a_day_and_nothing_in_the_comparing_area() {
        let cloud = Cloud::new();
        cloud.discarded("2026-12-05/b.txt", b"b");
        cloud.discarded("2026-12-06/docs/a.txt", b"a");
        cloud.discarded("2026-12-06/~1765000000000-0/docs/a.txt", b"a");
        let compared = cloud.compared("docs/compared.txt", b"c");
        let other = cloud.discarded("notes/x.txt", b"x");

        let removed = cloud.listed().empty();

        assert_eq!(removed, 3);
        assert!(!cloud.trash().join("2026-12-05").exists());
        assert!(!cloud.trash().join("2026-12-06").exists());
        assert!(compared.is_file(), "the file of a compared deletion went");
        assert!(other.is_file(), "a folder that is no day is left alone");
        assert!(cloud.listed().entries().is_empty());
    }

    #[test]
    fn a_listed_trash_acts_only_on_the_files_that_it_read() {
        let cloud = Cloud::new();
        let read = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        let trash = cloud.listed();
        // A daemon that runs the profile ends a deletion after the list,
        // and its file comes into a day.
        let late = cloud.discarded("2026-12-06/docs/late.txt", b"late");

        assert_eq!(trash.entries().len(), 1);
        let error = trash
            .restore("2026-12-06/docs/late.txt")
            .expect_err("a file that came after the list");
        assert_eq!(error.kind, ProviderErrorKind::NotFound);
        assert_eq!(trash.empty(), 1);
        assert!(!read.exists());
        assert!(late.is_file(), "a file that came after the list went");
    }

    /// A restore moved the file that the list read away, and a new
    /// deletion of the same path put another file there.
    #[test]
    fn a_listed_trash_leaves_a_file_that_took_the_path_of_one_it_read() {
        type Replace = fn(&Cloud, &Path);
        let another_file: &[(&str, Replace)] = &[
            // Windows gives no node, and cannot tell these two apart.
            #[cfg(unix)]
            ("a file of the same size and time", |cloud, read| {
                let new = cloud.discarded("2026-12-06/docs/new.txt", b"new");
                let time = fs::metadata(read).and_then(|metadata| metadata.modified());
                fs::File::options()
                    .write(true)
                    .open(&new)
                    .and_then(|file| file.set_modified(time?))
                    .expect("the same time");
                fs::rename(new, read).expect("another file at the path");
            }),
            // ext4 gives the new file the node of the removed one.
            ("a file made after the listed one went", |_, read| {
                fs::remove_file(read).expect("the listed file goes");
                fs::write(read, b"another").expect("a new file at the path");
            }),
            // The node stays on every host that gives one.
            ("a file of another size with the node", |_, read| {
                fs::write(read, b"another").expect("the same node");
            }),
            ("a file of another time with the node", |_, read| {
                fs::File::options()
                    .write(true)
                    .open(read)
                    .and_then(|file| {
                        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000))
                    })
                    .expect("another time");
            }),
        ];
        for (case, replace) in another_file {
            let cloud = Cloud::new();
            let read = cloud.discarded("2026-12-06/docs/a.txt", b"old");
            let trash = cloud.listed();
            replace(&cloud, &read);
            let new = fs::read(&read).expect("the new file");

            let error = trash
                .restore("2026-12-06/docs/a.txt")
                .expect_err("another file than the list read");
            assert_eq!(error.kind, ProviderErrorKind::NotFound, "{case}");
            assert_eq!(trash.empty(), 0, "{case}");
            assert_eq!(fs::read(&read).expect("the new file stays"), new, "{case}");
        }
    }

    #[test]
    fn a_file_whose_first_name_looks_like_a_folder_of_the_trash_keeps_its_path() {
        let cloud = Cloud::new();
        let folder = cloud.root.join("~1765000000000-0");
        fs::create_dir_all(&folder).expect("folder");
        fs::write(folder.join("a.txt"), b"a").expect("file");
        cloud
            .provider
            .move_to_trash(
                &cloud.provider.taken_root(&cloud.root),
                &folder.join("a.txt"),
                Path::new("~1765000000000-0/a.txt"),
                SystemTime::now(),
            )
            .expect("taken out");

        let entries = cloud.listed().entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].original_path.as_str(), "~1765000000000-0/a.txt");
        let restored = cloud.listed().restore(&entries[0].id).expect("restored");
        assert_eq!(restored.as_str(), "~1765000000000-0/a.txt");
        assert_eq!(fs::read(folder.join("a.txt")).expect("back"), b"a");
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

        let error = restore(
            &edge,
            "2026-12-06/docs/sub/a.txt",
            &read_files(&edge),
            &side_file_tags(),
        )
        .expect_err("on a disk");

        assert_eq!(error.kind, ProviderErrorKind::Permanent);
        assert!(!disk.join("sub").exists(), "a folder was made on the disk");
        assert!(file.is_file());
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
        let trash = cloud.listed_with(&mounts);

        assert!(trash.entries().is_empty());
        assert_eq!(trash.empty(), 0);
        assert!(TrashEdge::read(&cloud.root, &mounts, NameRule::Exact).is_none());
        assert!(on_the_disk.is_file());
        let unread = trash.unread().expect("a trash out of reach is named");
        assert!(unread.contains("a disk is mounted at it"), "{unread}");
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
        let trash = cloud.listed_with(&mounts);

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

        // A folder with no marker, as an empty folder is that a disk
        // was mounted at.
        let Err(UnreadCloudTrash::Away(reason)) =
            ListedCloudTrash::look(&root, "the-adopted-folder")
        else {
            panic!("away");
        };
        assert!(
            reason.contains("does not have the marker of this profile"),
            "{reason}"
        );
        let identity = crate::root_marker::adopt(&root, "device-test", SystemTime::now())
            .expect("adopt")
            .root_id;
        // A folder whose marker holds another identity.
        let look = |root: &Path, identity: &str| {
            ListedCloudTrash::look(root, identity).map(|trash| trash.is_some())
        };
        assert_eq!(look(&root, "the-adopted-folder"), Ok(false));
        // A root that the profile adopted with no identity: nothing tells
        // it from a folder that took its path.
        assert_eq!(look(&root, ""), Ok(false));
        let trash = ListedCloudTrash::list(&root, &identity).expect("adopted");
        assert_eq!(trash.entries().len(), 1);

        // A folder that is not there.
        fs::remove_dir_all(&root).expect("away");
        let Err(UnreadCloudTrash::Away(reason)) = ListedCloudTrash::look(&root, &identity) else {
            panic!("away");
        };
        assert!(reason.contains("is not there"), "{reason}");
    }

    /// A folder of the trash that the system does not let Vapor read is
    /// named, and the rest of the trash is listed. A trash that holds
    /// nothing, or is not there, is read in full.
    #[cfg(unix)]
    #[test]
    fn a_folder_of_the_trash_that_cannot_be_read_is_named() {
        use std::os::unix::fs::PermissionsExt;
        let cloud = Cloud::new();
        assert_eq!(cloud.listed().unread(), None, "no trash folder");
        cloud.discarded("2026-12-05/b.txt", b"b");
        let locked = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        let folder = locked.parent().expect("docs");
        let allow = |mode: u32| {
            fs::set_permissions(folder, fs::Permissions::from_mode(mode)).expect("mode");
        };

        allow(0o000);
        let trash = cloud.listed();
        allow(0o700);

        let ids: Vec<String> = trash.entries().into_iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec!["2026-12-05/b.txt"]);
        let unread = trash.unread().expect("named");
        assert!(
            unread.contains(&folder.display().to_string()) && unread.contains("Permission denied"),
            "{unread}"
        );
        assert_eq!(cloud.listed().unread(), None);
    }

    /// A file whose name no entry can hold is named as not read. It is in
    /// no key and in no removal, because no list showed it.
    #[cfg(unix)]
    #[test]
    fn a_file_that_the_list_cannot_name_is_in_no_mark_and_no_empty() {
        let cloud = Cloud::new();
        let shown = cloud.discarded("2026-12-06/docs/a.txt", b"a");
        let keys = cloud.listed().file_keys();
        let hidden = cloud.discarded("2026-12-06/docs/b\\c.txt", b"hidden");

        let trash = cloud.listed();
        assert_eq!(trash.entries().len(), 1);
        assert_eq!(trash.file_keys(), keys);
        let unread = trash.unread().expect("named");
        assert!(unread.contains(&hidden.display().to_string()), "{unread}");
        assert_eq!(trash.empty(), 1);
        assert!(!shown.exists());
        assert_eq!(fs::read(&hidden).expect("the file stays"), b"hidden");

        // The purge takes it with its day, and not before.
        let purge_at = |day: &str| {
            let now = UNIX_EPOCH + Duration::from_millis(day_ms(day));
            let week = Duration::from_secs(7 * 86_400);
            purge_trash_of_stored(&cloud.root, &cloud.identity, week, now)
        };
        assert_eq!(purge_at("2026-12-07"), 0);
        assert!(hidden.is_file(), "it went before its day");
        assert_eq!(purge_at("2026-12-31"), 1);
        assert!(!hidden.exists());
        assert_eq!(cloud.listed().unread(), None);
    }

    /// Each thing that a read saw of a file is in its key: a file of the
    /// same name and size that came later, or that is another node, is
    /// another file. An empty file has no node of its own on each volume.
    #[test]
    fn the_key_of_a_file_tells_a_later_file_of_the_same_size_apart() {
        let cloud = Cloud::new();
        let at = |seconds| UNIX_EPOCH + Duration::from_secs(seconds);
        let seen = |name: &str, bytes: &[u8], modified: SystemTime| {
            let file = cloud.discarded(&format!("2026-12-06/{name}"), bytes);
            let open = fs::File::options().write(true).open(&file).expect("open");
            open.set_modified(modified).expect("time");
            SeenFile::of(&fs::metadata(&file).expect("metadata"))
        };
        let first = seen("a.txt", b"1", at(1_700_000_000));
        assert_eq!(first.key(), seen("a.txt", b"1", at(1_700_000_000)).key());
        assert_ne!(first.key(), seen("a.txt", b"2", at(1_700_000_010)).key());
        let other_node = seen("b.txt", b"1", at(1_700_000_000));
        assert_eq!(first.key() != other_node.key(), other_node.node.is_some());
        let empty = seen("c.txt", b"", at(1_700_000_000));
        assert_eq!(
            empty.key(),
            seen("d.txt", b"", at(1_700_000_000)).key(),
            "the number of an empty file can be made up"
        );
    }
}
