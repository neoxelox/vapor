//! The root of the cloud folder as the provider took it, and the question
//! whether the folder at its path is still that one.
//!
//! A cloud folder on a disk is known by its path, and another folder can
//! take the path at any moment: a disk leaves and another one mounts there,
//! or the user puts a folder in the place of the first. So an answer that
//! was read there counts only after a look at the root that follows the
//! read, and a step that takes something away works through the open root.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use vapor_platform::fs_ops::{self, FileStamp, OpenFolder};
use vapor_shared::ProviderErrorKind;
use vapor_shared::constants::provider::{ROOT_MARKER_FILE_NAME, ROOT_MARKER_IN_CAPITALS};

use crate::ProviderError;
use crate::root_marker::{self, DiskNames};

use super::{FileVersion, claim};

#[cfg(test)]
thread_local! {
    /// Runs one time when a root was opened for a step, before the step.
    pub(super) static AFTER_THE_ROOT_IS_OPEN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Whether every volume is a network share, or none is. With nothing set
    /// the host says it, and Windows says yes for each volume.
    pub(super) static ON_A_SHARE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// Another device has each file open to write while this is set.
    pub(super) static OPEN_ELSEWHERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A read of a marker fails with this, after as many good ones as the
    /// number says.
    pub(super) static READ_FAILS: std::cell::Cell<Option<(usize, io::ErrorKind)>> =
        const { std::cell::Cell::new(None) };
    /// How often a marker was read.
    static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How often a look opened a file by a path under the root.
    static OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How the disk of each root takes names while this is set.
    pub(super) static DISK_NAMES: std::cell::RefCell<Option<DiskNames>> =
        const { std::cell::RefCell::new(None) };
}

/// How the disk of `root` takes names.
pub(super) fn names_of(root: &Path) -> DiskNames {
    #[cfg(test)]
    if let Some(names) = DISK_NAMES.with(|names| names.borrow().clone()) {
        return names;
    }
    DiskNames::of(root)
}

fn volume_of(open: &fs::File) -> fs_ops::OpenVolume {
    let volume = fs_ops::open_volume(open);
    #[cfg(test)]
    if let Some(is_shared) = ON_A_SHARE.get() {
        return fs_ops::OpenVolume {
            is_shared,
            ..volume
        };
    }
    volume
}

pub(super) fn is_on_a_share(open: &fs::File) -> bool {
    volume_of(open).is_shared
}

/// Whether the folder at `path` is on a network share. The error says that
/// no folder is there, or that the system did not say. A pipe at the path
/// does not hold the call.
pub(super) fn is_a_folder_on_a_share(path: &Path) -> io::Result<bool> {
    let folder = OpenFolder::open(path)?;
    #[cfg(test)]
    if ON_A_SHARE.get() == Some(true) {
        return Ok(cfg!(unix));
    }
    Ok(folder.is_on_a_shared_volume())
}

/// The state of the marker file when its content was read last and held the
/// identity of the root. While the file has that state, a look reads no
/// content. The calls that work in one root share it. On a network share it
/// stays empty: a `stat` there can be seconds old and tell of the root that
/// went, so each look opens the marker and reads it.
pub(super) type MarkerState = Arc<Mutex<Option<FileStamp>>>;

#[derive(Clone)]
pub(super) struct TakenRoot {
    path: PathBuf,
    /// The identity that the engine took the root with. With none, nothing
    /// tells the root from another folder, and every look passes.
    identity: Option<String>,
    marker: MarkerState,
    /// How the disk of the root took names when it was taken. A copy of the
    /// root carries the marker along to another disk.
    names: DiskNames,
}

impl TakenRoot {
    pub(super) fn new(path: PathBuf, identity: Option<String>, marker: MarkerState) -> Self {
        Self {
            path,
            identity: identity.filter(|identity| !identity.is_empty()),
            marker,
            names: DiskNames::default(),
        }
    }

    pub(super) fn on_a_disk_with(self, names: DiskNames) -> Self {
        Self { names, ..self }
    }

    /// The same root, which the call found at `path`: a root that got other
    /// capitals is followed.
    pub(super) fn at(&self, path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            ..self.clone()
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// The path and the identity of the root, which tell it from another one.
    pub(super) fn key(&self) -> String {
        format!(
            "{}\0{}",
            self.path.display(),
            self.identity.as_deref().unwrap_or_default()
        )
    }

    /// Whether other devices can write there with no word to this one.
    pub(super) fn is_on_a_share(&self) -> bool {
        is_a_folder_on_a_share(&self.path).unwrap_or(false)
    }

    pub(super) fn has_an_identity(&self) -> bool {
        self.identity.is_some()
    }

    /// Refuses with `CloudRootUnavailable` when the folder at the path is
    /// not the root that was taken, when its disk takes names in another way
    /// than the one of the root, or when its marker cannot be read for a
    /// cause that stays. The probe of the root then says which of the two it
    /// is. A share that does not answer for a moment is a transient failure
    /// of the call: it says nothing about the root, and to take the root for
    /// lost would start a scan of everything. A call can ask
    /// at any step. On a disk of this device it is one `stat`, unless the
    /// marker file changed, as it does with each other disk. On a network
    /// share it is an open and a read, and one more open where the share
    /// keeps capitals apart.
    pub(super) fn look(&self) -> Result<(), ProviderError> {
        let Some(identity) = &self.identity else {
            return Ok(());
        };
        let marker = root_marker::marker_path(&self.path);
        if self.was_read_before(fs::metadata(&marker)) {
            return Ok(());
        }
        let open = |name: &str| open_the_marker(|| fs::File::open(self.path.join(name)));
        self.read(identity, self.find_the_marker(open), open)
    }

    /// Opens the marker. A disk that joins capitals finds it by its name in
    /// capitals too, so one open says there whose marker it is, and that the
    /// disk still joins them. When nothing has that name, the marker is opened
    /// by its own one, and the disk says what that means.
    fn find_the_marker(&self, open: impl Fn(&str) -> io::Result<fs::File>) -> FoundMarker {
        if self.names.joins_capitals == Some(true) {
            match open(ROOT_MARKER_IN_CAPITALS) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return FoundMarker {
                        file: open(ROOT_MARKER_FILE_NAME),
                        only_by_its_own_name: true,
                    };
                }
                file => return file.into(),
            }
        }
        open(ROOT_MARKER_FILE_NAME).into()
    }

    /// Opens the root for one step. The look goes through the open folder,
    /// so the step acts in the root that was taken, or not at all. The error
    /// is never `NotFound`: a root that is away says nothing about what it
    /// holds, and a caller would take the object of its step for gone. A
    /// cause that ends by itself keeps its kind.
    pub(super) fn open(&self) -> io::Result<OpenRoot> {
        let folder = OpenFolder::open(&self.path).map_err(|error| {
            let kind = if super::ends_by_itself(&error) {
                error.kind()
            } else {
                io::ErrorKind::Other
            };
            io::Error::new(
                kind,
                format!(
                    "cannot open the cloud root {}: {error}",
                    self.path.display()
                ),
            )
        })?;
        if let Some(identity) = &self.identity {
            let open = |name: &str| open_the_marker(|| folder.open_file(Path::new(name)));
            let marker = self.find_the_marker(open);
            let state = match &marker.file {
                Ok(marker) => marker.metadata(),
                Err(error) => Err(error.kind().into()),
            };
            if !self.was_read_before(state) {
                self.read(identity, marker, open).map_err(as_io_error)?;
            }
        }
        #[cfg(test)]
        AFTER_THE_ROOT_IS_OPEN.with(|hook| hook.borrow_mut().take().map(|run| run()));
        Ok(OpenRoot {
            folder,
            taken: self.clone(),
        })
    }

    fn was_read_before(&self, state: io::Result<fs::Metadata>) -> bool {
        let state = state.ok().and_then(|metadata| FileStamp::of(&metadata));
        state.is_some()
            && state
                == *self
                    .marker
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// How the disk of the open `marker` takes names, as far as the root has
    /// an answer to compare it with. A disk that does not say it is an error:
    /// nothing says then that this is the root. `only_by_its_own_name` is the
    /// word of [`FoundMarker`].
    fn names_now(
        &self,
        marker: &fs::File,
        only_by_its_own_name: bool,
        volume: fs_ops::OpenVolume,
        open: impl FnOnce(&str) -> io::Result<fs::File>,
    ) -> io::Result<DiskNames> {
        #[cfg(test)]
        if let Some(names) = DISK_NAMES.with(|names| names.borrow().clone()) {
            return Ok(names);
        }
        let joins_capitals = match self.names.joins_capitals {
            Some(false) => match open(ROOT_MARKER_IN_CAPITALS) {
                Ok(found) => Some(root_marker::is_one_file(
                    &found.metadata()?,
                    &marker.metadata()?,
                )),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Some(false),
                Err(error) => return Err(error),
            },
            Some(true) => Some(!only_by_its_own_name),
            None => None,
        };
        Ok(DiskNames {
            joins_capitals,
            file_system: match self.names.file_system {
                Some(_) => volume.kind?,
                None => None,
            },
            can_miss_a_name: volume.is_shared,
        })
    }

    /// Reads the marker, and notes the state of its file when it holds
    /// `identity` on a disk that takes names as the one of the root. A file
    /// that somebody writes meanwhile has no one state. `open` opens another
    /// name in the folder of the marker.
    fn read(
        &self,
        identity: &str,
        marker: FoundMarker,
        open: impl FnOnce(&str) -> io::Result<fs::File>,
    ) -> Result<(), ProviderError> {
        let FoundMarker {
            file: marker,
            only_by_its_own_name,
        } = marker;
        #[cfg(test)]
        READS.set(READS.get() + 1);
        #[cfg(test)]
        let marker = match READ_FAILS.take() {
            Some((0, kind)) => Err(kind.into()),
            Some((reads, kind)) => {
                READ_FAILS.set(Some((reads - 1, kind)));
                marker
            }
            None => marker,
        };
        let content = marker.and_then(|mut marker| {
            let before = FileStamp::of(&marker.metadata()?);
            let mut bytes = Vec::new();
            marker.read_to_end(&mut bytes)?;
            let after = FileStamp::of(&marker.metadata()?);
            let volume = volume_of(&marker);
            let counts = before.is_some() && before == after && !volume.is_shared;
            let names = self.names_now(&marker, only_by_its_own_name, volume, open)?;
            Ok((bytes, after.filter(|_| counts), names))
        });
        match content {
            Ok((bytes, _, names))
                if root_marker::marker_in(&bytes)
                    .is_some_and(|marker| marker.root_id == identity)
                    && self.names.differs_from(&names) =>
            {
                Err(ProviderError::cloud_root_unavailable(format!(
                    "the cloud root at {} is on a disk that takes names in another way than the one that the profile took",
                    self.path.display()
                )))
            }
            Ok((bytes, state, _))
                if root_marker::marker_in(&bytes)
                    .is_some_and(|marker| marker.root_id == identity) =>
            {
                *self
                    .marker
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = state;
                Ok(())
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                let message = format!(
                    "cannot read the root marker in {}: {error}",
                    self.path.display()
                );
                let failure = super::root_read_failure(&error, message);
                Err(if failure.lasting {
                    ProviderError::cloud_root_unavailable(failure.message)
                } else {
                    failure
                })
            }
            _ => Err(ProviderError::cloud_root_unavailable(format!(
                "the folder at {} does not carry the marker of the cloud root that the profile took",
                self.path.display()
            ))),
        }
    }
}

/// The marker as a look opened it.
struct FoundMarker {
    file: io::Result<fs::File>,
    /// The disk joined capitals, and nothing has the name in capitals now.
    only_by_its_own_name: bool,
}

impl From<io::Result<fs::File>> for FoundMarker {
    fn from(file: io::Result<fs::File>) -> Self {
        Self {
            file,
            only_by_its_own_name: false,
        }
    }
}

fn open_the_marker(open: impl FnOnce() -> io::Result<fs::File>) -> io::Result<fs::File> {
    #[cfg(test)]
    OPENS.set(OPENS.get() + 1);
    open()
}

/// The error of a look for a caller of the file system. One that ends by
/// itself keeps saying so.
pub(super) fn as_io_error(error: ProviderError) -> io::Error {
    let kind = match error.kind {
        ProviderErrorKind::Transient => io::ErrorKind::TimedOut,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error.message)
}

/// The root, held open for one step that takes something away from its name.
/// The paths of a step are under the path of the root.
pub(super) struct OpenRoot {
    folder: OpenFolder,
    taken: TakenRoot,
}

impl OpenRoot {
    pub(super) fn path(&self) -> &Path {
        self.taken.path()
    }

    pub(super) fn make_file(&self, path: &Path) -> io::Result<fs::File> {
        self.folder.make_file(self.below(path)?)
    }

    /// The file at `path` as the server of a share has it now.
    pub(super) fn look_at_file(&self, path: &Path) -> io::Result<(fs::File, fs::Metadata)> {
        #[cfg(test)]
        if OPEN_ELSEWHERE.get() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.folder.look_at_file(self.below(path)?)
    }

    /// The version of the file at `path`, as its folder lists it.
    pub(super) fn listed(&self, path: &Path) -> io::Result<FileVersion> {
        let (len, modified) = self.folder.listed(self.below(path)?)?;
        Ok(FileVersion {
            len,
            modified: Some(modified),
        })
    }

    /// What is at `path`, or that nothing is, as the server of a share says.
    pub(super) fn look_at(&self, path: &Path) -> io::Result<(fs::File, fs::Metadata)> {
        self.folder
            .look_at(self.below(path)?, &mut fs_ops::Asked::default())
    }

    /// The folder at `path` as the server of a share has it now.
    pub(super) fn look_at_folder(&self, path: &Path) -> io::Result<fs::Metadata> {
        self.folder.look_at_folder(self.below(path)?)
    }

    pub(super) fn open_file(&self, path: &Path) -> io::Result<fs::File> {
        self.folder.open_file(self.below(path)?)
    }

    pub(super) fn is_folder(&self, path: &Path) -> bool {
        self.below(path)
            .is_ok_and(|below| self.folder.is_folder(below))
    }

    pub(super) fn make_folder(&self, path: &Path) -> io::Result<()> {
        self.folder.make_folder(self.below(path)?)
    }

    /// Makes `path` and the folders that are missing on the way to it, and
    /// never the root.
    pub(super) fn make_folders(&self, path: &Path) -> io::Result<()> {
        self.folder.make_folders(self.below(path)?)
    }

    pub(super) fn holds(&self, path: &Path) -> io::Result<bool> {
        self.folder.holds(self.below(path)?)
    }

    pub(super) fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.folder.rename(self.below(from)?, self.below(to)?)
    }

    /// Gives the object at `from` the name `to`, and replaces nothing. A
    /// volume with no rename that refuses a taken name, which is what a
    /// network share is on macOS, gets a claim of the name first
    /// ([`claim`]). A folder needs none: a rename of a folder replaces no
    /// file and no folder that holds something.
    pub(super) fn rename_to_a_free_name(&self, from: &Path, to: &Path) -> io::Result<()> {
        let mut moved = self.rename_exclusively(from, to);
        if matches!(&moved, Err(error) if error.kind() == io::ErrorKind::AlreadyExists)
            && claim::is_at(to)
        {
            // The name is free once a claim is gone whose try is over.
            claim::take_out_when_over(&self.taken, to);
            if claim::is_at(to) {
                return Err(claim::busy());
            }
            moved = self.rename_exclusively(from, to);
        }
        match moved {
            Err(error) if fs_ops::volume_has_no_noclobber_rename(&error) => {}
            moved => return moved,
        }
        if fs::symlink_metadata(from)?.is_dir() {
            return if self.holds(to)? {
                Err(io::ErrorKind::AlreadyExists.into())
            } else {
                self.rename(from, to)
            };
        }
        claim::rename(&self.taken, self, from, to)
    }

    /// [`Self::rename_to_a_free_name`] for a name that Vapor drew by chance
    /// in its own folder: no other device draws it, so it needs no claim.
    pub(super) fn rename_to_a_name_of_its_own(&self, from: &Path, to: &Path) -> io::Result<()> {
        match self.rename_exclusively(from, to) {
            Err(error) if fs_ops::volume_has_no_noclobber_rename(&error) => self.rename(from, to),
            moved => moved,
        }
    }

    /// The error of a volume that has no such rename is the one of
    /// [`fs_ops::volume_has_no_noclobber_rename`].
    pub(super) fn rename_exclusively(&self, from: &Path, to: &Path) -> io::Result<()> {
        #[cfg(all(test, target_os = "macos"))]
        if ON_A_SHARE.get() == Some(true) {
            return Err(if self.holds(to)? {
                io::ErrorKind::AlreadyExists.into()
            } else {
                io::Error::from_raw_os_error(45)
            });
        }
        self.folder
            .rename_to_a_free_name(self.below(from)?, self.below(to)?)
    }

    pub(super) fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.folder.remove_file(self.below(path)?)
    }

    pub(super) fn remove_folder(&self, path: &Path) -> io::Result<()> {
        self.folder.remove_folder(self.below(path)?)
    }

    fn below<'a>(&self, path: &'a Path) -> io::Result<&'a Path> {
        path.strip_prefix(self.path()).map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{FilesystemProvider, hash_hex_of_bytes};
    use super::*;
    use crate::{
        DeleteOutcome, DownloadRequest, PlannedHash, Provider, RemoteEntry, RemotePath,
        RemotePrecondition, TransferSession, TransferStep, UnlistedObject, UploadRequest,
    };
    use std::collections::BTreeMap;
    use std::time::{Duration, SystemTime};
    use vapor_platform::fs_caps::{FilesystemCapabilities, NativeFilesystemCapabilities};

    /// A cloud folder that a provider took, and another folder with the
    /// same names, sizes, and times that waits to take its path.
    struct Cloud {
        _dir: tempfile::TempDir,
        root: PathBuf,
        provider: FilesystemProvider,
    }

    fn native() -> Arc<dyn FilesystemCapabilities> {
        Arc::new(NativeFilesystemCapabilities::for_current_host())
    }

    fn cloud_with(caps: Arc<dyn FilesystemCapabilities>, other_has_a_marker: bool) -> Cloud {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let base = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        let (root, other) = (base.join("cloud"), base.join("other"));
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for (folder, content) in [(&root, "adopted"), (&other, "another")] {
            fs::create_dir_all(folder.join("sub")).expect("folder");
            fs::create_dir_all(folder.join("empty")).expect("folder");
            for name in ["a.txt", "sub/b.txt"] {
                let path = folder.join(name);
                fs::write(&path, format!("{content} {name}")).expect("file");
                let file = fs::File::options().append(true).open(&path).expect("open");
                file.set_modified(at).expect("time");
            }
            // The upload of another device is on its way there.
            fs::create_dir(folder.join("left")).expect("folder");
            fs::write(folder.join("left/.vapor-tmp-1"), content).expect("temp file");
            // And one that nobody ended.
            let stale = folder.join("sub/.vapor-tmp-2");
            fs::write(&stale, content).expect("temp file");
            let file = fs::File::options().append(true).open(&stale).expect("open");
            file.set_modified(at).expect("time");
        }
        if other_has_a_marker {
            root_marker::adopt(&other, "device-b", SystemTime::now()).expect("marker");
        }
        let marker = root_marker::adopt(&root, "device-a", SystemTime::now()).expect("marker");
        let (provider, _feed) =
            FilesystemProvider::with_manual_feed(&root, caps).expect("provider");
        provider.set_deleted_retention(Some(Duration::from_secs(86_400)));
        provider
            .take_cloud_root(&root.to_string_lossy(), Some(&marker.root_id))
            .expect("take the root");
        fs::write(base.join("source.txt"), "from this device").expect("source");
        Cloud {
            _dir: dir,
            root,
            provider,
        }
    }

    fn swap(root: &Path) {
        fs::rename(root, root.with_file_name("away")).expect("the root leaves");
        fs::rename(root.with_file_name("other"), root).expect("another folder takes its path");
    }

    fn swap_back(root: &Path) {
        fs::rename(root, root.with_file_name("other")).expect("the other folder leaves");
        fs::rename(root.with_file_name("away"), root).expect("the root is back");
    }

    /// Each entry under `root` with the content of a file.
    fn tree(root: &Path) -> BTreeMap<PathBuf, String> {
        let mut found = BTreeMap::new();
        let mut folders = vec![root.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(&folder).expect("list") {
                let path = entry.expect("entry").path();
                let name = path.strip_prefix(root).expect("below").to_path_buf();
                let kind = fs::symlink_metadata(&path).expect("look").file_type();
                if kind.is_dir() {
                    found.insert(name, "a folder".to_string());
                    folders.push(path);
                } else if kind.is_symlink() {
                    found.insert(name, "a link".to_string());
                } else {
                    let bytes = fs::read(&path).expect("read");
                    found.insert(name, String::from_utf8_lossy(&bytes).into_owned());
                }
            }
        }
        found
    }

    fn remote(path: &str) -> RemotePath {
        RemotePath::new(path).expect("path")
    }

    impl Cloud {
        fn entry(&self, path: &str) -> RemoteEntry {
            self.provider
                .stat(&remote(path))
                .expect("stat")
                .expect("an entry")
        }

        fn begin_upload(
            &self,
            to: &str,
            precondition: RemotePrecondition,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            let source = self.root.with_file_name("source.txt");
            self.provider.begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: PlannedHash::new(hash_hex_of_bytes(b"from this device"))
                    .expect("hash"),
                local_source: source,
                remote_path: remote(to),
                op_id: "op-1".to_string(),
                precondition,
            })
        }

        fn upload(&self, to: &str, precondition: RemotePrecondition) -> Result<(), ProviderError> {
            to_the_end(self.begin_upload(to, precondition)?)
        }

        fn download(&self, from: &str) -> Result<(), ProviderError> {
            to_the_end(self.provider.begin_download(DownloadRequest {
                remote_path: remote(from),
                destination: self.payload(),
            })?)
        }

        fn payload(&self) -> PathBuf {
            self.root.with_file_name("payload")
        }
    }

    fn to_the_end(mut session: Box<dyn TransferSession>) -> Result<(), ProviderError> {
        while !matches!(session.step(1 << 20)?, TransferStep::Completed(_)) {}
        Ok(())
    }

    type Request = Box<dyn Fn(&Cloud) -> Result<(), ProviderError>>;

    fn requests(cloud: &Cloud) -> Vec<(&'static str, Request)> {
        let of_a = || RemotePrecondition::HashEquals(hash_hex_of_bytes(b"adopted a.txt"));
        let seen = cloud.entry("a.txt");
        let seen_to_move = cloud.entry("sub/b.txt");
        let unlisted = UnlistedObject {
            id: "00".to_string(),
            name: "gone".to_string(),
            modified_at_ms: 0,
            size: Some(1),
            folder: false,
        };
        vec![
            (
                "a listing",
                Box::new(|cloud| cloud.provider.enumerate(&RemotePath::root()).map(drop)),
            ),
            (
                "a listing of a folder",
                Box::new(|cloud| cloud.provider.enumerate(&remote("sub")).map(drop)),
            ),
            (
                "a stat",
                Box::new(|cloud| cloud.provider.stat(&remote("a.txt")).map(drop)),
            ),
            (
                "a stat of nothing",
                Box::new(|cloud| cloud.provider.stat(&remote("no.txt")).map(drop)),
            ),
            (
                "a hash",
                Box::new(|cloud| cloud.provider.content_hash(&remote("a.txt")).map(drop)),
            ),
            ("a download", Box::new(|cloud| cloud.download("sub/b.txt"))),
            (
                "a poll",
                Box::new(|cloud| cloud.provider.poll_changes(None, 10).map(drop)),
            ),
            (
                "an upload to a free name",
                Box::new(|cloud| cloud.upload("new/c.txt", RemotePrecondition::Absent)),
            ),
            (
                "an upload over a file",
                Box::new(|cloud| cloud.upload("sub/b.txt", RemotePrecondition::None)),
            ),
            (
                "an upload over a version",
                Box::new(move |cloud| cloud.upload("a.txt", of_a())),
            ),
            (
                "a move",
                Box::new(move |cloud| {
                    let (from, to) = (remote("sub/b.txt"), remote("new/b.txt"));
                    let seen = Some(&seen_to_move);
                    cloud.provider.move_object(&from, &to, "op-2", None, seen)
                }),
            ),
            (
                "a deletion",
                Box::new(move |cloud| {
                    let seen = Some(&seen);
                    cloud
                        .provider
                        .delete(&remote("a.txt"), "op-3", seen)
                        .map(drop)
                }),
            ),
            (
                "a deletion of a mirror",
                Box::new(|cloud| {
                    cloud
                        .provider
                        .delete(&remote("sub/b.txt"), "", None)
                        .map(drop)
                }),
            ),
            (
                "a deletion of a folder",
                Box::new(|cloud| cloud.provider.delete(&remote("empty"), "", None).map(drop)),
            ),
            (
                "a deletion of a folder with a temporary file",
                Box::new(|cloud| cloud.provider.delete(&remote("left"), "", None).map(drop)),
            ),
            (
                "a removal of what no listing shows",
                Box::new(move |cloud| {
                    cloud
                        .provider
                        .remove_unlisted(&remote("sub"), std::slice::from_ref(&unlisted), &|| true)
                        .map(drop)
                }),
            ),
        ]
    }

    #[test]
    fn a_request_reads_and_changes_nothing_in_another_folder_at_the_path_of_the_root() {
        for other_has_a_marker in [false, true] {
            let count = requests(&cloud_with(native(), other_has_a_marker)).len();
            for at in 0..count {
                let cloud = cloud_with(native(), other_has_a_marker);
                let (what, request) = requests(&cloud).swap_remove(at);
                let case = format!("{what}, the other folder has a marker: {other_has_a_marker}");
                swap(&cloud.root);
                let before = tree(&cloud.root);

                let error = request(&cloud).expect_err(&case);

                assert_eq!(
                    error.kind,
                    ProviderErrorKind::CloudRootUnavailable,
                    "{case}: {error:?}"
                );
                assert_eq!(tree(&cloud.root), before, "{case}");
                assert!(!cloud.payload().exists(), "{case}: no payload is left");

                swap_back(&cloud.root);
                request(&cloud)
                    .unwrap_or_else(|error| panic!("{case}, with the root back: {error:?}"));
            }
        }
    }

    fn names(joins_capitals: bool, file_system: &str) -> DiskNames {
        DiskNames {
            joins_capitals: Some(joins_capitals),
            file_system: Some(file_system.to_string()),
            can_miss_a_name: false,
        }
    }

    /// The other folder is a copy of the root on another disk, with the
    /// marker of the root. Where that disk takes names in another way, no
    /// request reads or changes anything there. On a disk of the same kind
    /// the copy is the root.
    #[test]
    fn a_copy_of_the_root_on_a_disk_that_takes_names_in_another_way_is_not_the_root() {
        let before = names(false, "apfs");
        for (now, is_the_root) in [
            (names(false, "apfs"), true),
            (names(true, "apfs"), false),
            (names(false, "exfat"), false),
        ] {
            DISK_NAMES.set(Some(before.clone()));
            let count = requests(&cloud_with(native(), false)).len();
            for at in 0..count {
                DISK_NAMES.set(Some(before.clone()));
                let cloud = cloud_with(native(), false);
                let (what, request) = requests(&cloud).swap_remove(at);
                let case = format!("{what}, now {now:?}");
                let copy = cloud.root.with_file_name("other");
                fs::copy(
                    root_marker::marker_path(&cloud.root),
                    root_marker::marker_path(&copy),
                )
                .expect("the copy of the marker");
                swap(&cloud.root);
                DISK_NAMES.set(Some(now.clone()));
                let held = tree(&cloud.root);

                let refused = matches!(
                    request(&cloud),
                    Err(error) if error.kind == ProviderErrorKind::CloudRootUnavailable
                );

                assert_eq!(refused, !is_the_root, "{case}");
                if refused {
                    assert_eq!(tree(&cloud.root), held, "{case}");
                    assert!(!cloud.payload().exists(), "{case}: no payload is left");
                }
            }
        }
        DISK_NAMES.set(None);
    }

    /// The engine says how the disk took names. A take that finds another
    /// disk by then takes nothing, and the provider keeps its root.
    #[test]
    fn a_take_refuses_a_disk_that_takes_names_in_another_way() {
        let cloud = cloud_with(native(), false);
        let root = cloud.root.to_string_lossy().into_owned();
        let identity = cloud.provider.root_identity(&root).expect("identity");
        // The look after a take opens the marker by its own name then, which
        // the disk of each host has.
        DISK_NAMES.set(Some(names(false, "apfs")));
        for (expected, is_taken) in [
            (names(false, "apfs"), true),
            (DiskNames::default(), true),
            (names(true, "apfs"), false),
        ] {
            let taken = cloud
                .provider
                .take_cloud_root_on(&root, identity.as_deref(), &expected);
            assert_eq!(taken.is_ok(), is_taken, "{expected:?}: {taken:?}");
        }
        cloud.provider.stat(&remote("a.txt")).expect("the root");
        DISK_NAMES.set(None);
    }

    /// A look at a root on a disk that joined capitals opens the marker by its
    /// name in capitals. A disk that keeps them apart has no such file, or
    /// another one, so a copy of the root there is not the root. A mount that
    /// gives the marker another number under that name joins capitals.
    #[test]
    fn a_look_tells_a_disk_that_joins_capitals_from_one_that_keeps_them_apart() {
        let cloud = cloud_with(native(), false);
        let marker = root_marker::marker_path(&cloud.root);
        let in_capitals = cloud.root.with_file_name("in capitals");
        let taken = cloud.provider.taken_root(&cloud.root);
        let identity = taken.identity.clone().expect("an identity");
        ON_A_SHARE.set(Some(false));
        for (there, joins_now) in [
            (None, false),
            (Some(&b"another file"[..]), false),
            (Some(&fs::read(&marker).expect("read")[..]), true),
        ] {
            if let Some(content) = there {
                fs::write(&in_capitals, content).expect("write");
                let time = fs::metadata(&marker).and_then(|marker| marker.modified());
                fs::File::options()
                    .write(true)
                    .open(&in_capitals)
                    .and_then(|file| file.set_modified(time?))
                    .expect("time");
            }
            let open = |name: &str| match name {
                ROOT_MARKER_FILE_NAME => fs::File::open(&marker),
                _ => fs::File::open(&in_capitals),
            };
            for joined_before in [false, true] {
                let taken = taken.clone().on_a_disk_with(DiskNames {
                    joins_capitals: Some(joined_before),
                    ..DiskNames::default()
                });
                let look = taken.read(&identity, taken.find_the_marker(open), open);
                let refused = look.err().map(|error| error.kind);
                let expected =
                    (joined_before != joins_now).then_some(ProviderErrorKind::CloudRootUnavailable);
                let case = format!("joined before: {joined_before}, now: {joins_now}");
                assert_eq!(refused, expected, "{case}");
            }
        }
        ON_A_SHARE.set(None);
    }

    /// Each look on a share opens the marker. One open answers for the names
    /// too where the disk joins capitals. Where it keeps them apart, a second
    /// one finds nothing. A disk that does not answer is no other disk.
    #[test]
    fn a_look_on_a_share_asks_for_the_names_with_one_open_more_at_most() {
        let cloud = cloud_with(native(), false);
        let taken = cloud.provider.taken_root(&cloud.root);
        let joins_capitals = cloud.root.join("A.TXT").exists();
        assert_eq!(taken.names.joins_capitals, Some(joins_capitals));
        ON_A_SHARE.set(Some(true));
        for _ in 0..3 {
            let before = OPENS.get();
            taken.look().expect("the root");
            let opens = OPENS.get() - before;
            assert_eq!(opens, if joins_capitals { 1 } else { 2 });
        }
        ON_A_SHARE.set(None);

        let marker = fs::File::open(root_marker::marker_path(&cloud.root)).expect("marker");
        let silent = || io::Error::from(io::ErrorKind::TimedOut);
        let apart = taken.on_a_disk_with(names(false, "smbfs"));
        let share = |kind| fs_ops::OpenVolume {
            is_shared: true,
            kind,
        };
        apart
            .names_now(&marker, false, share(Ok(None)), |_| Err(silent()))
            .expect_err("no word about capitals");
        apart
            .names_now(&marker, false, share(Err(silent())), |_| {
                Err(io::ErrorKind::NotFound.into())
            })
            .expect_err("no word about the type");
    }

    /// A Mac says from its memory that nothing has the name in capitals, on a
    /// share that found the marker by it before. On a disk of this device the
    /// same word is true.
    #[test]
    fn a_share_that_misses_the_name_in_capitals_is_still_the_root() {
        let cloud = cloud_with(native(), false);
        let marker = root_marker::marker_path(&cloud.root);
        let taken = cloud.provider.taken_root(&cloud.root);
        let identity = taken.identity.clone().expect("an identity");
        for (is_shared, joined_before, finds_it, is_the_root) in [
            (true, true, false, true),
            (true, true, true, true),
            (true, false, false, true),
            // The step that can cost a file of two.
            (true, false, true, false),
            (false, true, false, false),
        ] {
            ON_A_SHARE.set(Some(is_shared));
            let open = |name: &str| match name {
                ROOT_MARKER_IN_CAPITALS if !finds_it => Err(io::ErrorKind::NotFound.into()),
                _ => fs::File::open(&marker),
            };
            let taken = taken.clone().on_a_disk_with(DiskNames {
                joins_capitals: Some(joined_before),
                ..DiskNames::default()
            });
            let look = |identity| taken.read(identity, taken.find_the_marker(open), open);
            let case = format!(
                "shared: {is_shared}, joined before: {joined_before}, finds it: {finds_it}"
            );
            assert_eq!(look(&identity).is_ok(), is_the_root, "{case}");
            // The marker of another folder, by whatever name it was opened.
            assert!(look("another identity").is_err(), "{case}");
        }
        ON_A_SHARE.set(None);
    }

    /// Another folder takes the path between the look and the step. It has
    /// a file with the same name, size, and time.
    #[cfg(unix)]
    #[test]
    fn a_step_that_takes_something_away_never_acts_in_another_folder() {
        type Step = fn(&Cloud) -> Result<(), ProviderError>;
        let steps: [(&str, bool, Step); 8] = [
            ("a move", true, |cloud| {
                let (from, to) = (remote("sub/b.txt"), remote("c.txt"));
                let seen = cloud.entry("sub/b.txt");
                swap_when_the_root_is_open(&cloud.root);
                cloud
                    .provider
                    .move_object(&from, &to, "op", None, Some(&seen))
            }),
            ("a move into a new folder", true, |cloud| {
                let (from, to) = (remote("sub/b.txt"), remote("new/c.txt"));
                let seen = cloud.entry("sub/b.txt");
                swap_when_the_root_is_open(&cloud.root);
                cloud
                    .provider
                    .move_object(&from, &to, "op", None, Some(&seen))
            }),
            ("a deletion", true, |cloud| {
                let seen = cloud.entry("a.txt");
                swap_when_the_root_is_open(&cloud.root);
                let path = remote("a.txt");
                cloud.provider.delete(&path, "op", Some(&seen)).map(drop)
            }),
            ("a deletion of a mirror", true, |cloud| {
                cloud.provider.delete(&remote("a.txt"), "", None).map(drop)
            }),
            ("a deletion of a mirror with no trash", false, |cloud| {
                cloud.provider.set_deleted_retention(None);
                cloud.provider.delete(&remote("a.txt"), "", None).map(drop)
            }),
            ("a deletion of a link", true, |cloud| {
                cloud.provider.delete(&remote("link"), "", None).map(drop)
            }),
            (
                "a deletion of a folder with a temporary file",
                true,
                |cloud| cloud.provider.delete(&remote("left"), "", None).map(drop),
            ),
            ("a deletion of a folder", true, |cloud| {
                cloud.provider.delete(&remote("empty"), "", None).map(drop)
            }),
        ];
        let cases = [false, true]
            .into_iter()
            .flat_map(|tags_are_files| steps.map(|step| (tags_are_files, step)));
        for (tags_are_files, (what, keeps_each_file, step)) in cases {
            let what = format!("{what}, tags are files: {tags_are_files}");
            let caps = if tags_are_files {
                with_no_tags()
            } else {
                native()
            };
            let cloud = cloud_with(caps, true);
            for folder in [&cloud.root, &cloud.root.with_file_name("other")] {
                std::os::unix::fs::symlink("a.txt", folder.join("link")).expect("link");
                for name in ["a.txt", "sub/b.txt"] {
                    let tags = cloud.provider.tag_store();
                    tags.write_side_file(&folder.join(name), "op-of-a-device")
                        .expect("a tag file");
                }
            }
            let other = tree(&cloud.root.with_file_name("other"));
            swap_when_the_root_is_open(&cloud.root);

            let answer = step(&cloud);

            assert!(
                AFTER_THE_ROOT_IS_OPEN.with(|hook| hook.borrow().is_none()),
                "{what}: the folders were swapped"
            );
            assert_eq!(tree(&cloud.root), other, "{what}: {answer:?}");
            if let Err(error) = &answer {
                assert_eq!(
                    error.kind,
                    ProviderErrorKind::CloudRootUnavailable,
                    "{what}"
                );
            }
            let adopted = tree(&cloud.root.with_file_name("away"));
            for content in ["adopted a.txt", "adopted sub/b.txt"] {
                let kept = adopted.values().any(|found| found == content);
                assert!(
                    kept || !keeps_each_file,
                    "{what}: {content} is in {adopted:?}"
                );
            }
        }
    }

    fn when_the_root_is_open(run: impl FnOnce() + 'static) {
        AFTER_THE_ROOT_IS_OPEN.with(|hook| *hook.borrow_mut() = Some(Box::new(run)));
    }

    #[cfg(unix)]
    fn swap_when_the_root_is_open(root: &Path) {
        let root = root.to_path_buf();
        when_the_root_is_open(move || swap(&root));
    }

    #[cfg(unix)]
    fn with_no_tags() -> Arc<dyn FilesystemCapabilities> {
        use vapor_platform::fs_caps::{CaseSensitivity, InMemoryFilesystemCapabilities};
        Arc::new(InMemoryFilesystemCapabilities::new(
            false,
            CaseSensitivity::Sensitive,
        ))
    }

    /// The bytes of a read are of the folder that was at the path when the
    /// file was opened, and that one has to be the root.
    #[cfg(unix)]
    #[test]
    fn a_download_has_no_byte_of_another_folder() {
        let cloud = cloud_with(native(), true);
        let begin = || {
            cloud.provider.begin_download(DownloadRequest {
                remote_path: remote("a.txt"),
                destination: cloud.payload(),
            })
        };
        swap(&cloud.root);
        let begun = begin();
        swap_back(&cloud.root);
        let error = begun.map(drop).expect_err("a file of another folder");
        assert_eq!(error.kind, ProviderErrorKind::CloudRootUnavailable);

        let session = begin().expect("a file of the root");
        swap(&cloud.root);
        to_the_end(session).expect("the file is still open");
        let payload = fs::read_to_string(cloud.payload()).expect("payload");
        assert_eq!(payload, "adopted a.txt");
    }

    /// The disk leaves in the middle of a deletion, and nothing takes its
    /// place. Vapor makes no folder there, and the deletion ends when the
    /// disk is back.
    #[cfg(unix)]
    #[test]
    fn a_deletion_whose_root_leaves_ends_when_it_is_back() {
        let cloud = cloud_with(native(), true);
        let seen = cloud.entry("a.txt");
        let (root, away) = (cloud.root.clone(), cloud.root.with_file_name("away"));
        let leaves = {
            let (root, away) = (root.clone(), away.clone());
            move || fs::rename(&root, &away).expect("the root leaves")
        };
        when_the_root_is_open(leaves);

        let error = cloud
            .provider
            .delete(&remote("a.txt"), "op", Some(&seen))
            .expect_err("no root");

        assert_eq!(error.kind, ProviderErrorKind::CloudRootUnavailable);
        assert!(!root.exists(), "Vapor made the root again");
        let taken = cloud.provider.taken_root(&root);
        let kind = taken.open().map(drop).expect_err("no root").kind();
        assert_ne!(kind, io::ErrorKind::NotFound, "an object that is gone");

        fs::rename(&away, &root).expect("the root is back");
        cloud.provider.poll_changes(None, 10).expect("poll");
        let left = tree(&root);
        let places: Vec<_> = left
            .iter()
            .filter(|(_, content)| *content == "adopted a.txt")
            .map(|(place, _)| place.clone())
            .collect();
        use vapor_shared::constants::provider::CLOUD_TRASH_COMPARING_DIRECTORY;
        let trash = super::super::cloud_trash_root(Path::new(""));
        assert!(
            matches!(&places[..], [place] if place.starts_with(&trash)
            && !place.to_string_lossy().contains(
                CLOUD_TRASH_COMPARING_DIRECTORY
            )),
            "in a day of the trash: {places:?}"
        );
    }

    /// Nothing has the name when the deletion looks. A program puts a file
    /// there a moment later, and nobody compared that one.
    #[test]
    fn a_deletion_leaves_a_file_that_comes_after_its_look() {
        let cloud = cloud_with(native(), true);
        let seen = cloud.entry("a.txt");
        let file = cloud.root.join("a.txt");
        fs::remove_file(&file).expect("the first half of a save");
        let saved = file.clone();
        when_the_root_is_open(move || fs::write(&saved, "a new version").expect("save"));

        for seen in [Some(&seen), None] {
            let error = cloud
                .provider
                .delete(&remote("a.txt"), "op", seen)
                .expect_err("nothing is there");
            assert_eq!(error.kind, ProviderErrorKind::NotFound);
        }

        let taken = cloud.provider.taken_root(&cloud.root);
        taken.open().expect("the save");
        assert_eq!(fs::read_to_string(&file).expect("file"), "a new version");
    }

    /// A share that does not answer for a moment fails the call as any
    /// request does. A cause that stays is for the check of the root.
    #[test]
    fn a_look_that_fails_for_a_moment_does_not_lose_the_root() {
        let cloud = cloud_with(native(), false);
        for (kind, answer) in [
            (io::ErrorKind::TimedOut, ProviderErrorKind::Transient),
            (
                io::ErrorKind::PermissionDenied,
                ProviderErrorKind::CloudRootUnavailable,
            ),
        ] {
            READ_FAILS.set(Some((0, kind)));
            let marker = root_marker::marker_path(&cloud.root);
            let content = fs::read(&marker).expect("marker");
            fs::write(&marker, content).expect("a new state, which is read");
            let error = cloud.provider.stat(&remote("a.txt")).expect_err("a look");
            assert_eq!(error.kind, answer, "{kind}");
        }
        // The open root says it in the same way, for a step that is tried
        // again.
        ON_A_SHARE.set(Some(true));
        READ_FAILS.set(Some((0, io::ErrorKind::TimedOut)));
        let open = cloud.provider.taken_root(&cloud.root).open();
        ON_A_SHARE.set(None);
        let error = open.map(drop).expect_err("a look");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    /// The staged file is in the root that was taken, so each form of the
    /// commit finds no source in another folder. The answer is that the
    /// root is not there, and not a conflict. Windows renames no folder with
    /// an open file in it, so nothing takes the path there before the commit.
    #[cfg(unix)]
    #[test]
    fn a_commit_lands_nothing_in_another_folder() {
        let of_a = || RemotePrecondition::HashEquals(hash_hex_of_bytes(b"adopted a.txt"));
        let commits: [(&str, &str, RemotePrecondition); 3] = [
            ("to a free name", "sub/c.txt", RemotePrecondition::Absent),
            ("over a file", "a.txt", RemotePrecondition::None),
            ("over a version", "a.txt", of_a()),
        ];
        for tags_are_files in [false, true] {
            for (what, to, precondition) in commits.clone() {
                let case = format!("{what}, tags are files: {tags_are_files}");
                let caps = if tags_are_files {
                    with_no_tags()
                } else {
                    native()
                };
                let cloud = cloud_with(caps, true);
                let other = cloud.root.with_file_name("other");
                // Vapor writes over a tag of Vapor only.
                let tags = cloud.provider.tag_store();
                tags.write_side_file(&other.join(to), "op-of-another-device")
                    .expect("a tag file of the other folder");
                let (before, theirs) = (tree(&cloud.root), tree(&other));
                // A tag file that is written and put back has a new state.
                let tag_file = |folder: &Path| {
                    let path = crate::tags::OpIdTagStore::side_file_path(&folder.join(to));
                    FileStamp::of(&fs::metadata(path).expect("their tag file"))
                };
                let their_tag_file = tag_file(&other);
                let session = cloud.begin_upload(to, precondition).expect("begin");
                swap(&cloud.root);

                let error = to_the_end(session).expect_err(&case);

                assert_eq!(
                    error.kind,
                    ProviderErrorKind::CloudRootUnavailable,
                    "{case}: {error:?}"
                );
                assert_eq!(tree(&cloud.root), theirs, "{case}");
                assert_eq!(tag_file(&cloud.root), their_tag_file, "{case}");
                assert_eq!(
                    tree(&cloud.root.with_file_name("away")),
                    before,
                    "{case}: no staged file is left"
                );
            }
        }
    }

    /// The folder of the file is new. No folder comes and goes in the other root.
    #[cfg(unix)]
    #[test]
    fn an_upload_into_a_new_folder_makes_none_in_another_root() {
        for tags_are_files in [false, true] {
            let caps = if tags_are_files {
                with_no_tags()
            } else {
                native()
            };
            let cloud = cloud_with(caps, true);
            let before = tree(&cloud.root);
            let session = cloud
                .begin_upload("fresh/deeper/c.txt", RemotePrecondition::Absent)
                .expect("begin");
            swap(&cloud.root);
            let changed = || {
                let root = fs::metadata(&cloud.root).expect("the other root");
                root.modified().expect("a time")
            };
            let (theirs, at) = (tree(&cloud.root), changed());

            let error = to_the_end(session).expect_err("another root");

            assert_eq!(error.kind, ProviderErrorKind::CloudRootUnavailable);
            assert_eq!(tree(&cloud.root), theirs);
            assert_eq!(changed(), at, "tags are files: {tags_are_files}");
            assert_eq!(tree(&cloud.root.with_file_name("away")), before);
        }
    }

    /// On a disk of this device the marker is read one time while its file
    /// stays as it is, and on a share at each look.
    #[cfg(unix)]
    #[test]
    fn a_look_trusts_no_stat_on_a_network_share() {
        for (on_a_share, reads) in [(false, 1), (true, 4)] {
            let cloud = cloud_with(native(), true);
            ON_A_SHARE.set(Some(on_a_share));
            READS.set(0);
            for _ in 0..3 {
                cloud.provider.stat(&remote("a.txt")).expect("stat");
            }
            let taken = cloud.provider.taken_root(&cloud.root);
            taken.open().expect("the open root");
            assert_eq!(READS.get(), reads, "on a share: {on_a_share}");
            swap(&cloud.root);
            taken.look().expect_err("another folder");
            ON_A_SHARE.set(None);
        }
    }

    /// A share has no rename that refuses a taken name, and each request
    /// ends all the same, with no claim left.
    #[cfg(target_os = "macos")]
    #[test]
    fn each_request_ends_on_a_network_share() {
        let count = requests(&cloud_with(native(), true)).len();
        for at in 0..count {
            let cloud = cloud_with(native(), true);
            let (what, request) = requests(&cloud).swap_remove(at);
            let expected = {
                let disk = cloud_with(native(), true);
                requests(&disk).swap_remove(at).1(&disk).expect(what);
                contents(&disk.root)
            };
            ON_A_SHARE.set(Some(true));
            let answer = request(&cloud);
            ON_A_SHARE.set(None);
            answer.unwrap_or_else(|error| panic!("{what}: {error:?}"));
            assert_eq!(contents(&cloud.root), expected, "{what}");
        }
    }

    /// The paths of the synced files, and the content of each file, also of
    /// the ones in the trash, which has places of its own on a share.
    #[cfg(target_os = "macos")]
    fn contents(root: &Path) -> (Vec<PathBuf>, Vec<String>) {
        let trash = super::super::cloud_trash_root(Path::new(""));
        let all = tree(root);
        let synced = all.keys().filter(|path| !path.starts_with(&trash));
        let mut contents: Vec<String> = all
            .values()
            .filter(|content| *content != "a folder" && !content.contains("rootId"))
            .cloned()
            .collect();
        contents.sort();
        (synced.cloned().collect(), contents)
    }

    /// Another device puts its file at the name after the look of the move.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_move_and_an_upload_on_a_share_replace_no_file_of_another_device() {
        for act in ["a move", "an upload"] {
            let cloud = cloud_with(native(), true);
            let taken = cloud.root.join("empty/report.txt");
            let theirs = taken.clone();
            claim::BEFORE_THE_LOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    fs::write(&theirs, "theirs").expect("their file");
                }));
            });
            let (from, to) = (remote("a.txt"), remote("empty/report.txt"));
            let seen = cloud.entry("a.txt");
            ON_A_SHARE.set(Some(true));
            let answer = if act == "a move" {
                cloud
                    .provider
                    .move_object(&from, &to, "op", None, Some(&seen))
            } else {
                cloud.upload("empty/report.txt", RemotePrecondition::Absent)
            };
            ON_A_SHARE.set(None);
            let error = answer.expect_err(act);
            assert_eq!(error.kind, ProviderErrorKind::PreconditionFailed, "{act}");
            assert_eq!(fs::read_to_string(&taken).expect(act), "theirs");
            let left = tree(&cloud.root);
            assert_eq!(left[Path::new("a.txt")], "adopted a.txt", "{act}");
            let names = fs::read_dir(cloud.root.join("empty")).expect("list");
            assert_eq!(names.count(), 1, "{act}: no claim and no temp file is left");
        }
    }

    /// The file is not the one that the deletion compared: it gets its name
    /// back from the trash.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_deletion_on_a_share_puts_a_changed_file_back() {
        let cloud = cloud_with(native(), true);
        let seen = cloud.entry("a.txt");
        fs::write(cloud.root.join("a.txt"), "a newer version").expect("a save");
        ON_A_SHARE.set(Some(true));
        let answer = cloud.provider.delete(&remote("a.txt"), "op", Some(&seen));
        ON_A_SHARE.set(None);
        assert_eq!(answer.expect("an answer"), DeleteOutcome::NotAsSeen);
        let there = fs::read_to_string(cloud.root.join("a.txt")).expect("file");
        assert_eq!(there, "a newer version");
    }

    /// No watcher tells of what another device does on a share. The next round
    /// of looks does, and the poll reports it as any change.
    #[cfg(unix)]
    #[test]
    fn a_poll_on_a_share_reports_what_another_device_did() {
        use super::super::looks;
        use crate::{ChangesPoll, RemoteChangeKind};
        let cloud = cloud_with(native(), true);
        ON_A_SHARE.set(Some(true));
        let mut cursor = None;
        let mut poll = |seconds: u64| {
            looks::LATER.set(Duration::from_secs(seconds));
            let answer = cloud.provider.poll_changes(cursor.as_deref(), 100);
            let ChangesPoll::Page(page) = answer.expect("poll") else {
                panic!("the cursor expired");
            };
            cursor = Some(page.next_cursor);
            let mut changes: Vec<(String, RemoteChangeKind)> = page
                .changes
                .into_iter()
                .map(|change| (change.path.as_str().to_string(), change.kind))
                .collect();
            changes.sort_by(|a, b| a.0.cmp(&b.0));
            changes
        };
        for folder in ["", "sub", "empty", "left"] {
            let folder = RemotePath::new(folder).unwrap_or_else(|_| RemotePath::root());
            cloud.provider.enumerate(&folder).expect("the scan");
        }
        assert_eq!(poll(0), [], "the baseline");
        assert_eq!(poll(40), [], "nothing changed");

        // This device and another one.
        cloud
            .upload("empty/ours.txt", RemotePrecondition::Absent)
            .expect("upload");
        fs::write(cloud.root.join("sub/theirs.txt"), "theirs").expect("a new file");
        fs::write(cloud.root.join("a.txt"), "a longer save").expect("a save");
        fs::remove_file(cloud.root.join("sub/b.txt")).expect("a removal");
        fs::create_dir(cloud.root.join("new")).expect("a new folder");
        fs::write(cloud.root.join("new/in.txt"), "in it").expect("a file in it");
        assert_eq!(poll(60), [], "the next round is not due");
        let found = poll(80);
        looks::LATER.set(Duration::ZERO);
        ON_A_SHARE.set(None);
        // The engine walks the new folder.
        assert_eq!(
            found,
            [
                ("a.txt", RemoteChangeKind::CreatedOrModified),
                ("new", RemoteChangeKind::FolderMoved),
                ("sub/b.txt", RemoteChangeKind::Removed),
                ("sub/theirs.txt", RemoteChangeKind::CreatedOrModified),
            ]
            .map(|(path, kind)| (path.to_string(), kind))
        );
    }

    /// Another device saves with a backup, and this one asked for the name in
    /// the moment in which it was empty. The system remembers that nothing is
    /// there. No scan, no poll, and no look takes the file for removed. The
    /// same when it remembers a file at the name of a folder on the way, or a
    /// file that the server lost since.
    #[cfg(unix)]
    #[test]
    fn an_old_answer_that_a_name_is_free_removes_nothing() {
        for remembered in [
            io::ErrorKind::NotFound,
            io::ErrorKind::NotADirectory,
            io::ErrorKind::StaleNetworkFileHandle,
        ] {
            an_old_answer_removes_nothing(remembered);
        }
    }

    /// The engine asks for a stat before it removes a file here. A server that
    /// answers each question with a stale handle did not say that it is gone.
    #[cfg(unix)]
    #[test]
    fn a_stat_fails_while_the_server_answers_with_stale_handles_only() {
        let cloud = cloud_with(native(), true);
        ON_A_SHARE.set(Some(true));
        claim::NOT_THERE_BEFORE.with_borrow_mut(|paths| {
            let stale = io::ErrorKind::StaleNetworkFileHandle;
            paths.insert(cloud.root.join("a.txt"), stale)
        });
        claim::STALE_LOOKS.set(usize::MAX);
        let no_answer = cloud.provider.stat(&remote("a.txt"));
        claim::STALE_LOOKS.set(0);
        let answer = cloud.provider.stat(&remote("a.txt"));
        claim::NOT_THERE_BEFORE.with_borrow_mut(|paths| paths.clear());
        ON_A_SHARE.set(None);
        no_answer.expect_err("no word about the file");
        assert!(answer.expect("an answer").is_some());
    }

    #[cfg(unix)]
    fn an_old_answer_removes_nothing(remembered: io::ErrorKind) {
        use super::super::looks;
        use crate::ChangesPoll;
        let cloud = cloud_with(native(), true);
        let listed = |folder: &RemotePath| -> Vec<String> {
            let entries = cloud.provider.enumerate(folder).expect("list");
            let names = entries.iter().map(|entry| entry.path.as_str());
            names.map(str::to_string).collect()
        };
        ON_A_SHARE.set(Some(true));
        for folder in [RemotePath::root(), remote("sub")] {
            listed(&folder);
        }
        let poll = |cursor: Option<&str>, seconds: u64| {
            looks::LATER.set(Duration::from_secs(seconds));
            match cloud.provider.poll_changes(cursor, 100).expect("poll") {
                ChangesPoll::Page(page) => page,
                ChangesPoll::CursorExpired => panic!("the cursor expired"),
            }
        };
        let start = poll(None, 0);
        let first = poll(Some(&start.next_cursor), 40);
        for path in ["sub", "sub/b.txt", "a.txt"] {
            let path = cloud.root.join(path);
            claim::NOT_THERE_BEFORE.with_borrow_mut(|paths| paths.insert(path, remembered));
        }
        // The folder changed, so the round lists it.
        fs::write(cloud.root.join("sub/new.txt"), "new").expect("a new file");
        fs::write(cloud.root.join("one-more.txt"), "new").expect("a new file");
        let second = poll(Some(&first.next_cursor), 80);
        let found = (listed(&RemotePath::root()), listed(&remote("sub")));
        let stat = cloud.provider.stat(&remote("sub/b.txt"));
        claim::NOT_THERE_BEFORE.with_borrow_mut(|paths| paths.clear());
        looks::LATER.set(Duration::ZERO);
        ON_A_SHARE.set(None);

        let mut changed: Vec<_> = second
            .changes
            .iter()
            .map(|change| (change.path.as_str(), change.kind.clone()))
            .collect();
        changed.sort_by(|a, b| a.0.cmp(b.0));
        assert_eq!(
            changed,
            [
                ("one-more.txt", crate::RemoteChangeKind::CreatedOrModified),
                ("sub/new.txt", crate::RemoteChangeKind::CreatedOrModified),
            ]
        );
        assert!(stat.expect("stat").is_some());
        assert!(found.0.contains(&"a.txt".to_string()), "{found:?}");
        assert!(found.0.contains(&"sub".to_string()), "{found:?}");
        assert!(found.1.contains(&"sub/b.txt".to_string()), "{found:?}");
    }

    /// A share has no exchange of two files either. A save of another device
    /// that comes before the last look stays.
    #[cfg(unix)]
    #[test]
    fn an_upload_on_a_share_replaces_no_save_that_came_before_its_last_look() {
        for saves in [false, true] {
            let cloud = cloud_with(native(), true);
            let file = cloud.root.join("a.txt");
            let saved = file.clone();
            super::super::BEFORE_THE_LAST_LOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    if saves {
                        fs::write(&saved, "their save").expect("save");
                    }
                }));
            });
            let of_a = RemotePrecondition::HashEquals(hash_hex_of_bytes(b"adopted a.txt"));
            ON_A_SHARE.set(Some(true));
            let answer = cloud.upload("a.txt", of_a);
            ON_A_SHARE.set(None);
            let there = fs::read_to_string(&file).expect("file");
            if saves {
                let error = answer.expect_err("the file changed");
                assert_eq!(error.kind, ProviderErrorKind::PreconditionFailed);
                assert_eq!(there, "their save");
            } else {
                answer.expect("the upload lands");
                assert_eq!(there, "from this device");
            }
        }
    }

    /// The rounds hold the version that the system opened, so nothing asks
    /// the server for more. The file that another device put there meanwhile
    /// is news to the next round.
    #[cfg(unix)]
    #[test]
    fn a_download_of_the_version_before_does_not_hide_the_new_one() {
        use super::super::looks;
        use crate::ChangesPoll;
        let cloud = cloud_with(native(), true);
        let file = cloud.root.join("a.txt");
        ON_A_SHARE.set(Some(true));
        cloud.provider.enumerate(&RemotePath::root()).expect("list");
        let poll = |cursor: Option<&str>, seconds: u64| {
            looks::LATER.set(Duration::from_secs(seconds));
            match cloud.provider.poll_changes(cursor, 100).expect("poll") {
                ChangesPoll::Page(page) => page,
                ChangesPoll::CursorExpired => panic!("the cursor expired"),
            }
        };
        let start = poll(None, 0);
        let first = poll(Some(&start.next_cursor), 40);
        super::super::AFTER_THE_FILE_IS_OPEN.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                fs::remove_file(&file).expect("removed");
                fs::write(&file, "a new file").expect("a new file");
            }));
        });
        let download = cloud.download("a.txt");
        let second = poll(Some(&first.next_cursor), 80);
        looks::LATER.set(Duration::ZERO);
        ON_A_SHARE.set(None);
        download.expect("the version before is whole");
        let changed: Vec<_> = second.changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(changed, ["a.txt"]);
    }

    /// Another device has the file open to write, as an office program does
    /// for as long as a document is open. An upload over it waits with that
    /// reason until it is closed. A download has no reason to wait.
    #[cfg(unix)]
    #[test]
    fn an_upload_waits_for_a_file_that_is_open_elsewhere_and_a_download_does_not() {
        let cloud = cloud_with(native(), true);
        let there = || fs::read_to_string(cloud.root.join("a.txt")).expect("file");
        let upload = || {
            let of_a = RemotePrecondition::HashEquals(hash_hex_of_bytes(b"adopted a.txt"));
            cloud.upload("a.txt", of_a)
        };
        ON_A_SHARE.set(Some(true));
        OPEN_ELSEWHERE.set(true);
        let read = (
            cloud.download("a.txt"),
            cloud.provider.content_hash(&remote("a.txt")),
        );
        let waits = upload();
        OPEN_ELSEWHERE.set(false);
        let while_open = there();
        let ends = upload();
        ON_A_SHARE.set(None);
        read.0.expect("a download");
        assert_eq!(read.1.expect("a hash"), hash_hex_of_bytes(b"adopted a.txt"));
        let error = waits.expect_err("the file is open");
        assert_eq!(error.kind, ProviderErrorKind::SourceChanged);
        assert!(error.message.contains("open"), "{}", error.message);
        assert_eq!(while_open, "adopted a.txt");
        ends.expect("the upload lands");
        assert_eq!(there(), "from this device");
    }

    /// The system gives an open the file that had the name before. Neither
    /// its content nor its hash counts as the one of the new file.
    #[cfg(unix)]
    #[test]
    fn an_open_that_shows_the_file_before_reads_nothing() {
        type Step = fn(&Cloud) -> Result<(), ProviderError>;
        let steps: [(&str, Step); 2] = [
            ("a download", |cloud| cloud.download("a.txt")),
            ("a hash", |cloud| {
                cloud.provider.content_hash(&remote("a.txt")).map(drop)
            }),
        ];
        for (what, step) in steps {
            let cloud = cloud_with(native(), true);
            let (file, aside) = (cloud.root.join("a.txt"), cloud.root.join("before.txt"));
            super::super::AFTER_THE_FILE_IS_OPEN.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    fs::rename(&file, aside).expect("a backup");
                    fs::write(&file, "a new file").expect("a new file");
                }));
            });
            ON_A_SHARE.set(Some(true));
            let (first, second) = (step(&cloud), step(&cloud));
            ON_A_SHARE.set(None);
            let error = first.expect_err("it is another file");
            assert_eq!(error.kind, ProviderErrorKind::SourceChanged, "{what}");
            second.unwrap_or_else(|error| panic!("{what}: {error:?}"));
        }
    }

    /// A device stopped a day ago and left its claim. The name is free for
    /// each step that wants it, and the claim is no version of the file.
    #[test]
    fn a_name_with_the_claim_of_a_device_that_stopped_is_taken() {
        type Step = fn(&Cloud) -> Result<(), ProviderError>;
        let steps: [(&str, &str, &str, Step); 3] = [
            ("an upload", "empty/x", "from this device", |cloud| {
                cloud.upload("empty/x", RemotePrecondition::Absent)
            }),
            ("a move", "empty/x", "adopted a.txt", |cloud| {
                let (from, to) = (remote("a.txt"), remote("empty/x"));
                let seen = cloud.entry("a.txt");
                cloud
                    .provider
                    .move_object(&from, &to, "op", None, Some(&seen))
            }),
            (
                "a move of a folder",
                "empty/x/b.txt",
                "adopted sub/b.txt",
                |cloud| {
                    let (from, to) = (remote("sub"), remote("empty/x"));
                    let seen = cloud.entry("sub");
                    cloud
                        .provider
                        .move_object(&from, &to, "op", None, Some(&seen))
                },
            ),
        ];
        for on_a_share in [false, true] {
            for (what, file, text, step) in steps {
                let what = format!("{what}, on a share: {on_a_share}");
                let cloud = cloud_with(native(), true);
                let claimed = cloud.root.join("empty/x");
                fs::write(&claimed, claim::of_another_device()).expect("claim");
                let error = cloud
                    .provider
                    .content_hash(&remote("empty/x"))
                    .expect_err("a claim has no content");
                assert_eq!(error.kind, ProviderErrorKind::NotFound, "{what}");
                ON_A_SHARE.set(Some(on_a_share));
                let error = step(&cloud).expect_err("the other device is there");
                assert_eq!(error.kind, ProviderErrorKind::SourceChanged, "{what}");
                let day_old = SystemTime::now() - Duration::from_secs(25 * 60 * 60);
                fs::File::options()
                    .append(true)
                    .open(&claimed)
                    .and_then(|claim| claim.set_modified(day_old))
                    .expect("the time of the server");
                // A disk of this device has the rename that refuses a taken
                // name, so no claim is made there.
                if !on_a_share {
                    claim::BEFORE_THE_LOOK.with(|hook| {
                        *hook.borrow_mut() = Some(Box::new(|| panic!("a claim on a disk")));
                    });
                }
                let answer = step(&cloud);
                claim::BEFORE_THE_LOOK.with(|hook| hook.borrow_mut().take());
                ON_A_SHARE.set(None);
                answer.unwrap_or_else(|error| panic!("{what}: {error:?}"));
                let there = fs::read_to_string(cloud.root.join(file)).expect("file");
                assert_eq!(there, text, "{what}");
            }
        }
    }

    /// A stop left a file in the comparing area, and another device claims
    /// its name when this one comes back. The file does not wait there.
    #[test]
    fn a_file_whose_name_is_claimed_comes_back_next_to_it() {
        let cloud = cloud_with(native(), true);
        let (root, area) = (&cloud.root, cloud.root.with_file_name("area"));
        fs::create_dir(&area).expect("area");
        fs::write(area.join("notes.txt"), "of the user").expect("file");
        let claim = claim::of_another_device();
        fs::write(root.join("notes.txt"), &claim).expect("claim");
        // On one volume, below the root, as the area of the trash is.
        let entry = root.join("entry");
        fs::rename(&area, &entry).expect("move");
        let taken = cloud.provider.taken_root(root);
        let mut moved = Vec::new();
        super::super::comparing::put_back_into(&taken, &entry, root, "2026-12-24", &mut moved)
            .expect("the file is back");
        assert_eq!(moved.len(), 1);
        let back = fs::read_to_string(&moved[0]).expect("file");
        assert_eq!(back, "of the user");
        // A long name too, and the first name next to it is claimed as well.
        let long = format!("{}.txt", "n".repeat(245));
        fs::write(entry.join("notes.txt"), "again").expect("file");
        fs::write(entry.join(&long), "long").expect("file");
        fs::write(root.join(&long), &claim).expect("claim");
        fs::rename(&moved[0], root.join("back.txt")).expect("the user moves it");
        fs::write(&moved[0], &claim).expect("one more claim");
        moved.clear();
        super::super::comparing::put_back_into(&taken, &entry, root, "2026-12-24", &mut moved)
            .expect("both files are back");
        let mut back: Vec<_> = moved
            .iter()
            .map(|path| fs::read_to_string(path).expect("file"))
            .collect();
        back.sort();
        assert_eq!(back, ["again", "long"]);
        let there = fs::read_to_string(root.join("notes.txt")).expect("claim");
        assert_eq!(there, claim);
    }

    /// The claim of another device is under the name: nothing is there yet.
    #[test]
    fn a_name_that_another_device_claims_is_free_and_waits() {
        let cloud = cloud_with(native(), true);
        let claimed = cloud.root.join("empty/report.txt");
        let claim = claim::of_another_device();
        fs::write(&claimed, &claim).expect("claim");
        let to = "empty/report.txt";

        let there = cloud.provider.stat(&remote(to)).expect("stat");
        assert!(there.is_none(), "{there:?}");
        let listed = cloud.provider.enumerate(&remote("empty")).expect("list");
        assert!(listed.is_empty(), "{listed:?}");
        let error = cloud.download(to).expect_err("no file is there");
        assert_eq!(error.kind, ProviderErrorKind::NotFound);
        let error = cloud
            .begin_upload(to, RemotePrecondition::Absent)
            .map(drop)
            .expect_err("the other device has the name, before a byte is sent");
        assert_eq!(error.kind, ProviderErrorKind::SourceChanged);
        let removed = cloud.provider.delete(&remote("empty"), "", None);
        assert_eq!(removed.expect("answer"), DeleteOutcome::NotAsSeen);
        assert_eq!(fs::read_to_string(&claimed).expect("claim"), claim);
    }

    #[test]
    fn a_look_passes_with_no_identity_and_refuses_with_no_marker() {
        let cloud = cloud_with(native(), false);
        let stat = || cloud.provider.stat(&remote("a.txt")).map(drop);
        let marker = root_marker::marker_path(&cloud.root);
        let content = fs::read(&marker).expect("marker");
        stat().expect("the root that was taken");

        fs::write(&marker, &content).expect("a program writes the marker again");
        stat().expect("the same identity in a new state of the file");

        fs::remove_file(&marker).expect("the user removes the marker");
        let error = stat().expect_err("nothing tells the folder from another one");
        assert_eq!(error.kind, ProviderErrorKind::CloudRootUnavailable);

        // Nothing to compare with: the folder is known by its place alone.
        cloud
            .provider
            .take_cloud_root(&cloud.root.to_string_lossy(), None)
            .expect("take with no identity");
        stat().expect("a root with no identity");
        cloud
            .provider
            .delete(&remote("a.txt"), "", None)
            .expect("a step in a root with no identity");
        assert!(!cloud.provider.holds_the_root_it_took(&cloud.root));
    }

    #[cfg(unix)]
    #[test]
    fn a_marker_that_cannot_be_read_is_no_word_about_another_folder() {
        use std::os::unix::fs::PermissionsExt;
        let cloud = cloud_with(native(), false);
        let marker = root_marker::marker_path(&cloud.root);
        let mode = |mode| {
            fs::set_permissions(&marker, fs::Permissions::from_mode(mode)).expect("mode");
        };
        mode(0o000);
        if fs::read(&marker).is_ok() {
            // No permission stops this user.
            return;
        }
        for (what, request) in requests(&cloud_with(native(), false)) {
            let error = request(&cloud).expect_err(what);
            assert_eq!(error.kind, ProviderErrorKind::CloudRootUnavailable);
            assert!(
                error.message.contains("cannot read the root marker"),
                "{what}: {}",
                error.message
            );
        }
        mode(0o644);
        cloud
            .provider
            .stat(&remote("a.txt"))
            .expect("the marker can be read again");
    }
}
