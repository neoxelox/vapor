//! The volume boundary of a sync root.
//!
//! A profile syncs the files on the volume of its local root. A folder
//! inside the root that holds another volume (a disk mounted there) is
//! left out on this device, in both directions. When such a disk goes
//! away its folder is empty, the watcher reports nothing, and every
//! file the index holds under the folder would read as deleted on this
//! device. What is never synced through the folder can never be
//! mirrored as a deletion.
//!
//! The cloud side has the same boundary where the cloud folder is a
//! folder on a disk: the provider says which paths it leaves out, and
//! a path whose place in the cloud is left out counts as outside here.
//! Design: `docs/architecture/data-flow.md` §Directory and symlink
//! semantics.

use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use vapor_platform::fs_ops::{self, VolumeId};
use vapor_platform::mounts::{self, MountTable, NameRule, NativeMountTable};
use vapor_providers::{LeftOutUnder, Provider, RemotePath};

/// Tells which paths under a local root are on another volume than the
/// root, and which have their place in the cloud on a disk that the
/// provider leaves out. Holds no state of the volumes: each answer
/// reads the device of the root and of the path at that moment, so a
/// disk that is mounted or unmounted while the daemon runs is seen at
/// the next look.
#[derive(Clone)]
pub struct VolumeBoundary {
    root: PathBuf,
    /// The mounts of the host: where a disk is, with no folder read.
    mounts: Arc<dyn MountTable>,
    /// The provider of the profile, which says what it leaves out of
    /// sync in the cloud. `None` in a fixture with no cloud side.
    provider: Option<Arc<dyn Provider>>,
    /// Tests stand in folders that hold another volume without a
    /// second volume.
    #[cfg(test)]
    pretend_outside: Vec<PathBuf>,
    /// Tests stand in folders with a device of their own that no list
    /// of mounts holds (a subvolume).
    #[cfg(test)]
    pretend_other_device: Vec<PathBuf>,
}

impl std::fmt::Debug for VolumeBoundary {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VolumeBoundary")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl VolumeBoundary {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            mounts: Arc::new(NativeMountTable::for_current_host()),
            provider: None,
            #[cfg(test)]
            pretend_outside: Vec::new(),
            #[cfg(test)]
            pretend_other_device: Vec::new(),
        }
    }

    /// The provider that syncs this root. A path whose place in the
    /// cloud it leaves out (`Provider::leaves_out`) counts as outside:
    /// it syncs in no direction, as a path on a disk on this side.
    pub fn with_provider(mut self, provider: Arc<dyn Provider>) -> Self {
        self.provider = Some(provider);
        self
    }

    /// Another list of mounts than the one of the host.
    #[cfg(test)]
    pub(crate) fn with_mounts(mut self, mounts: Arc<dyn MountTable>) -> Self {
        self.mounts = mounts;
        self
    }

    #[cfg(test)]
    pub(crate) fn pretend_outside(&mut self, folder: &Path) {
        self.pretend_outside.push(folder.to_path_buf());
    }

    /// A folder that is a volume of its own with no mount point: only
    /// its device tells it apart.
    #[cfg(test)]
    pub(crate) fn pretend_volume_with_no_mount_point(&mut self, folder: &Path) {
        self.pretend_other_device.push(folder.to_path_buf());
    }

    #[cfg(test)]
    pub(crate) fn pretend_nothing_outside(&mut self) {
        self.pretend_outside.clear();
    }

    /// The folders inside the root that a volume is mounted at, spelled
    /// under the root, by the list of the mounts of the host: no folder
    /// is read. `None` when the list or the root cannot be read. A
    /// volume with no mount point of its own is not in it, and neither
    /// is a mount point at or under a folder of `known`, in any
    /// spelling that the volume of the root takes for it: the list can
    /// spell a folder in another case than the walk that found it.
    pub fn mount_points_inside(&self, known: &[PathBuf]) -> Option<Vec<PathBuf>> {
        let stored = vapor_shared::paths::canonicalize(&self.root).ok()?;
        let points = self.mounts.mount_points().ok()?;
        let names = if crate::name_collision::folds_case_at(&self.root) {
            NameRule::Folded
        } else {
            NameRule::Exact
        };
        Some(
            points
                .iter()
                .filter_map(|point| mounts::path_under(point, &stored, names))
                .map(|below| self.root.join(below))
                .filter(|point| !known.iter().any(|folder| names.starts_with(point, folder)))
                .collect(),
        )
    }

    /// Reads the volume of the root one time, for the checks of one
    /// folder or one intent. A root that cannot be read has no known
    /// volume, and then no path counts as outside: the root identity
    /// check is what answers for a root that is away.
    pub fn look(&self) -> VolumeLook<'_> {
        #[cfg(test)]
        LOOKS.with(|looks| looks.set(looks.get() + 1));
        // Through a symbolic link: a root that is a link to a folder is
        // that folder.
        let root = std::fs::metadata(&self.root).ok();
        VolumeLook {
            boundary: self,
            root_read: root.is_some(),
            root_volume: root.and_then(|metadata| fs_ops::volume_of_metadata(&metadata)),
        }
    }
}

#[cfg(test)]
thread_local! {
    static LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many looks at the volume of a root this thread took so far.
#[cfg(test)]
pub(crate) fn looks_of_this_thread() -> usize {
    LOOKS.with(std::cell::Cell::get)
}

/// One reading of the root's volume ([`VolumeBoundary::look`]).
pub struct VolumeLook<'a> {
    boundary: &'a VolumeBoundary,
    root_read: bool,
    /// `None` also on a host that gives no volume of a file.
    root_volume: Option<VolumeId>,
}

/// The side on which a disk keeps a path out of sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskSide {
    /// A disk mounted inside the local root.
    ThisDevice,
    /// A disk mounted inside the cloud folder, at the place of the
    /// path there: the provider leaves that place out.
    Cloud,
}

impl VolumeLook<'_> {
    /// Whether the root could be read. A root that cannot be read has
    /// no known volume, and then no path counts as outside.
    pub fn read_the_root(&self) -> bool {
        self.root_read
    }

    /// Whether the entry at `path`, whose metadata is in hand, is on
    /// another volume than the root. Costs no call to the OS.
    pub fn entry_is_outside(&self, path: &Path, metadata: &Metadata) -> bool {
        if self.pretended(path) {
            return true;
        }
        match (&self.root_volume, fs_ops::volume_of_metadata(metadata)) {
            (Some(root), Some(entry)) => *root != entry,
            _ => false,
        }
    }

    /// Whether `path` syncs in no direction because of a disk: it is
    /// on another volume than the root, or the provider leaves its
    /// place in the cloud out. A path that does not exist is judged by
    /// its nearest folder that is left: the volume a file at that path
    /// would be written to. The root itself, and a path with nothing
    /// left below the root, is on the volume of the root by
    /// definition, also when the root is a link to a folder on another
    /// volume.
    pub fn path_is_outside(&self, path: &Path) -> bool {
        self.side_of_the_disk(path).is_some()
    }

    /// The side whose disk keeps `path` out of sync, as
    /// [`Self::path_is_outside`] judges it: this device first.
    pub fn side_of_the_disk(&self, path: &Path) -> Option<DiskSide> {
        if self.pretended(path) || self.is_on_another_volume(path) {
            Some(DiskSide::ThisDevice)
        } else if self.place_in_the_cloud_is_left_out(path) {
            Some(DiskSide::Cloud)
        } else {
            None
        }
    }

    fn is_on_another_volume(&self, path: &Path) -> bool {
        let Some(root) = &self.root_volume else {
            return false;
        };
        for ancestor in path.ancestors() {
            if ancestor == self.boundary.root || !ancestor.starts_with(&self.boundary.root) {
                return false;
            }
            if let Ok(metadata) = std::fs::symlink_metadata(ancestor) {
                return fs_ops::volume_of_metadata(&metadata).is_some_and(|volume| volume != *root);
            }
        }
        false
    }

    /// Whether the provider leaves the place of `path` in the cloud
    /// out of sync. The provider answers from memory, so the question
    /// is safe for each intent on the tick thread.
    pub fn place_in_the_cloud_is_left_out(&self, path: &Path) -> bool {
        let Some(provider) = &self.boundary.provider else {
            return false;
        };
        RemotePath::from_local(&self.boundary.root, path)
            .is_some_and(|remote| provider.leaves_out(&remote))
    }

    /// What the provider leaves out at or under the place of
    /// `directory` in the cloud: a disk mounted inside that folder of
    /// the cloud folder. Such a folder cannot leave the cloud: what is
    /// left out stays in it.
    pub fn cloud_folder_holds_what_is_left_out(&self, directory: &Path) -> LeftOutUnder {
        let Some(provider) = &self.boundary.provider else {
            return LeftOutUnder::Nothing;
        };
        RemotePath::from_local(&self.boundary.root, directory)
            .map_or(LeftOutUnder::Nothing, |remote| {
                provider.leaves_out_under(&remote)
            })
    }

    /// Whether a volume is mounted at `directory` or at a folder inside
    /// it, at any depth, on this device or at the place of the folder
    /// in the cloud. The list of the mounts of the host answers in one
    /// call, and no folder is read, on a host where each volume has a
    /// mount point. When the list or the folder cannot be read, the
    /// answer is yes: the caller removes the folder with
    /// everything in it, and a wrong "no" would take with it a disk,
    /// or the files of this device that a disk in the cloud folder
    /// keeps out of sync.
    pub fn folder_holds_another_volume(&self, directory: &Path) -> bool {
        if self.pretends_a_disk_inside(directory)
            || self.cloud_folder_holds_what_is_left_out(directory) != LeftOutUnder::Nothing
        {
            return true;
        }
        // A mount point is a path with no link on the way, in the
        // spelling the volume stores. The folder is asked for in the
        // same form, or a link above it (`/tmp`) would hide the disk.
        let Ok(stored) = vapor_shared::paths::canonicalize(directory) else {
            return true;
        };
        let Ok(mount_points) = self.boundary.mounts.mount_points() else {
            return true;
        };
        // The rule of the volume of the root. The folder itself can be
        // a mount point, and its own volume has another rule.
        let names = if crate::name_collision::folds_case_at(&self.boundary.root) {
            NameRule::Folded
        } else {
            NameRule::Exact
        };
        mounts::holds_a_mount(&mount_points, &stored, names)
            || (!self.boundary.mounts.covers_every_volume()
                && self.folder_holds_another_device(directory))
    }

    /// Whether a folder under `directory`, at any depth, is on another
    /// device than the root: one `readdir` for each folder and one
    /// `stat` for each subfolder. Only for a host whose list of mounts
    /// does not hold every volume. A subfolder that cannot be read is
    /// passed over: a mirror that waited for it would wait for good,
    /// and the user that cannot read the folder cannot empty it from
    /// the trash either.
    fn folder_holds_another_device(&self, directory: &Path) -> bool {
        let mut pending = vec![directory.to_path_buf()];
        while let Some(current) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&current) else {
                continue;
            };
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    continue;
                }
                let path = entry.path();
                let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if self.entry_is_outside(&path, &metadata) {
                    return true;
                }
                pending.push(path);
            }
        }
        false
    }

    #[cfg(test)]
    fn pretended(&self, path: &Path) -> bool {
        self.boundary
            .pretend_outside
            .iter()
            .chain(&self.boundary.pretend_other_device)
            .any(|folder| path.starts_with(folder))
    }

    #[cfg(not(test))]
    fn pretended(&self, _path: &Path) -> bool {
        false
    }

    #[cfg(test)]
    fn pretends_a_disk_inside(&self, directory: &Path) -> bool {
        self.boundary
            .pretend_outside
            .iter()
            .any(|folder| folder.starts_with(directory))
    }

    #[cfg(not(test))]
    fn pretends_a_disk_inside(&self, _directory: &Path) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_path_under_a_root_on_one_volume_is_inside() {
        let temp = tempfile::TempDir::new().expect("temp");
        let folder = temp.path().join("folder");
        std::fs::create_dir(&folder).expect("folder");
        let file = folder.join("a.txt");
        std::fs::write(&file, b"a").expect("file");

        let boundary = VolumeBoundary::new(temp.path());
        let look = boundary.look();
        let metadata = std::fs::symlink_metadata(&folder).expect("metadata");
        assert!(!look.entry_is_outside(&folder, &metadata));
        assert!(!look.path_is_outside(&file));
        assert!(
            !look.path_is_outside(&folder.join("gone/too.txt")),
            "a path that is gone is judged by the folder that is left"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_root_that_is_a_link_to_a_folder_holds_its_own_paths() {
        // The runtime holds the root by its real path, but a root can
        // become a link while the daemon runs. The root is then the
        // folder that the link names, and nothing in it is outside.
        let temp = tempfile::TempDir::new().expect("temp");
        let real = temp.path().join("real");
        std::fs::create_dir(&real).expect("real");
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("link");
        let boundary = VolumeBoundary::new(&link);
        let look = boundary.look();
        assert!(!look.path_is_outside(&link));
        assert!(!look.path_is_outside(&link.join("missing.txt")));
        assert!(!look.path_is_outside(&link.join("gone/too.txt")));
    }

    #[test]
    fn a_folder_that_holds_a_disk_at_any_depth_is_found() {
        let temp = tempfile::TempDir::new().expect("temp");
        let deep = temp.path().join("parent/between/disk");
        std::fs::create_dir_all(&deep).expect("folders");
        std::fs::create_dir_all(temp.path().join("plain/sub")).expect("folders");
        let mut boundary = VolumeBoundary::new(temp.path());
        assert!(
            !boundary
                .look()
                .folder_holds_another_volume(&temp.path().join("parent"))
        );
        boundary.pretend_outside(&deep);
        let look = boundary.look();
        assert!(look.folder_holds_another_volume(&temp.path().join("parent")));
        assert!(!look.folder_holds_another_volume(&temp.path().join("plain")));
    }

    #[test]
    fn a_root_that_is_away_puts_no_path_outside() {
        let temp = tempfile::TempDir::new().expect("temp");
        let boundary = VolumeBoundary::new(&temp.path().join("no-such-root"));
        assert!(!boundary.look().path_is_outside(temp.path()));
    }

    /// A root with the folders of the test in it, in the spelling the
    /// OS holds, and a boundary that reads its mounts from the list
    /// that comes back.
    fn root_with_mounts(
        folders: &[&str],
    ) -> (
        tempfile::TempDir,
        PathBuf,
        VolumeBoundary,
        Arc<vapor_platform::InMemoryMountTable>,
    ) {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("root");
        for folder in folders {
            std::fs::create_dir_all(root.join(folder)).expect("folder");
        }
        // The mount of the root itself, and one above it: neither is
        // a disk inside a folder of the root.
        let mounts = Arc::new(vapor_platform::InMemoryMountTable::new([
            PathBuf::from("/"),
            root.clone(),
        ]));
        let boundary = VolumeBoundary::new(&root).with_mounts(mounts.clone());
        (temp, root, boundary, mounts)
    }

    #[test]
    fn a_mount_at_a_folder_or_below_it_holds_it_and_one_above_or_beside_it_does_not() {
        let (_temp, root, boundary, mounts) = root_with_mounts(&[
            "parent/between/disk/inner",
            "parent/between/disk-two",
            "parent/betw",
            "plain/sub",
        ]);
        let holds = |folder: &str| {
            boundary
                .look()
                .folder_holds_another_volume(&root.join(folder))
        };
        for folder in ["parent", "parent/between/disk", "plain", "parent/betw"] {
            assert!(!holds(folder), "{folder}: no disk is mounted yet");
        }

        mounts.mount(root.join("parent/between/disk"));
        // At the folder, and below it at any depth.
        assert!(holds("parent/between/disk"));
        assert!(holds("parent/between"));
        assert!(holds("parent"));
        // Above the folder: the folder is on the disk, and holds none.
        assert!(!holds("parent/between/disk/inner"));
        // Beside it, also under a name that starts like the mount point
        // or like a folder on the way to it.
        assert!(!holds("plain"));
        assert!(!holds("parent/between/disk-two"));
        assert!(!holds("parent/betw"));

        mounts.unmount(&root.join("parent/between/disk"));
        assert!(!holds("parent"));
    }

    #[test]
    fn a_mount_point_in_another_spelling_than_the_folder_is_found() {
        // The root is configured as `Sync`. The OS holds the mount
        // point as `sync/DISK`. On a volume that folds names that is a
        // disk inside the root; on one that keeps them apart it is a
        // disk in another folder.
        let (_temp, root, boundary, mounts) = root_with_mounts(&["Sync/Disk"]);
        let folds = crate::name_collision::folds_case_at(&root);
        mounts.mount(root.join("sync/DISK"));
        let look = boundary.look();
        assert_eq!(look.folder_holds_another_volume(&root.join("Sync")), folds);
        assert_eq!(
            look.folder_holds_another_volume(&root.join("Sync/Disk")),
            folds
        );
        if folds {
            // The folder is asked for under a third spelling.
            assert!(look.folder_holds_another_volume(&root.join("SYNC")));
        }
    }

    #[test]
    fn a_mount_point_that_a_known_folder_names_in_another_spelling_is_that_folder() {
        // A walk found the disk at `Disk`, as the folder that holds it
        // spells it. The list spells the mount point `DISK`.
        let (_temp, root, _, mounts) = root_with_mounts(&["Sync/Disk", "Sync/Other"]);
        let sync = root.join("Sync");
        let boundary = VolumeBoundary::new(&sync).with_mounts(mounts.clone());
        let folds = crate::name_collision::folds_case_at(&sync);
        mounts.mount(sync.join("DISK"));
        mounts.mount(sync.join("Other"));
        let known = [sync.join("Disk")];
        let mut expected = vec![sync.join("Other")];
        if !folds {
            expected.insert(0, sync.join("DISK"));
        }
        assert_eq!(boundary.mount_points_inside(&known), Some(expected));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_below_a_link_holds_the_disk_that_its_real_path_holds() {
        // `/tmp` is such a link on macOS: the OS holds the mount point
        // under `/private/tmp`.
        let (_temp, root, _, mounts) = root_with_mounts(&["real/sync/disk"]);
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).expect("link");
        mounts.mount(root.join("real/sync/disk"));
        let boundary = VolumeBoundary::new(&root.join("link/sync")).with_mounts(mounts.clone());
        let look = boundary.look();
        assert!(look.folder_holds_another_volume(&root.join("link/sync")));
        assert!(look.folder_holds_another_volume(&root.join("link")));
        assert!(look.folder_holds_another_volume(&root.join("link/sync/disk")));
        mounts.unmount(&root.join("real/sync/disk"));
        assert!(!look.folder_holds_another_volume(&root.join("link/sync")));
    }

    #[test]
    fn a_host_whose_mounts_miss_volumes_still_looks_at_each_folder() {
        // A btrfs subvolume has a device of its own and no mount point.
        // Where the list of mounts can miss a volume, a folder with no
        // mount point in it is looked at folder by folder, as before
        // the list.
        let (_temp, root, mut boundary, mounts) =
            root_with_mounts(&["parent/between/volume", "plain/sub"]);
        boundary.pretend_volume_with_no_mount_point(&root.join("parent/between/volume"));
        let holds = |folder: &str| {
            boundary
                .look()
                .folder_holds_another_volume(&root.join(folder))
        };
        assert!(
            !holds("parent"),
            "a host whose mounts hold every volume reads no folder"
        );

        mounts.set_misses_volumes(true);
        assert!(holds("parent"));
        assert!(holds("parent/between"));
        assert!(!holds("plain"));
    }

    #[test]
    fn a_folder_that_cannot_be_asked_about_is_kept() {
        // The caller removes the folder with everything in it. With no
        // answer, the folder stays.
        let (_temp, root, boundary, mounts) = root_with_mounts(&["folder/sub"]);
        let look = boundary.look();
        assert!(!look.folder_holds_another_volume(&root.join("folder")));
        mounts.set_unreadable(true);
        assert!(look.folder_holds_another_volume(&root.join("folder")));
        mounts.set_unreadable(false);
        assert!(!look.folder_holds_another_volume(&root.join("folder")));
        assert!(
            look.folder_holds_another_volume(&root.join("no-such-folder")),
            "a folder that cannot be resolved has no path to compare"
        );
    }

    /// The mounts of the host, read for real: a temporary folder holds
    /// no mount, and the root of the filesystem holds one.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_mounts_of_the_host_answer_for_a_real_folder() {
        let temp = tempfile::TempDir::new().expect("temp");
        std::fs::create_dir_all(temp.path().join("folder/sub")).expect("folders");
        let boundary = VolumeBoundary::new(temp.path());
        let look = boundary.look();
        assert!(!look.folder_holds_another_volume(&temp.path().join("folder")));
        assert!(look.folder_holds_another_volume(Path::new("/")));
        assert!(look.folder_holds_another_volume(Path::new("/dev")));
    }

    #[test]
    fn a_path_whose_place_in_the_cloud_is_on_a_disk_is_outside() {
        let (_temp, root, _, mounts) = root_with_mounts(&["local/docs", "cloud/docs"]);
        let local = root.join("local");
        let cloud = root.join("cloud");
        std::fs::write(local.join("docs/kept.txt"), b"kept").expect("file");
        let provider = vapor_providers::FilesystemProvider::with_root(&cloud)
            .expect("provider")
            .with_mounts(mounts.clone(), std::time::Duration::ZERO);
        let boundary = VolumeBoundary::new(&local).with_provider(Arc::new(provider));
        let outside = |path: &str| boundary.look().path_is_outside(&local.join(path));
        assert!(!outside("docs/kept.txt"));

        // A disk is mounted at `docs` of the cloud folder. The files of
        // this device under `docs` are on the volume of the root, and
        // still sync in no direction.
        mounts.mount(cloud.join("docs"));
        assert!(outside("docs/kept.txt"));
        assert!(outside("docs"));
        assert!(outside("docs/new/not-there-yet.txt"));
        assert!(!outside("other.txt"));
        assert!(!outside("docs-two/file.txt"));
        assert!(!boundary.look().path_is_outside(&local));
        // A path that is not under the root has no place in the cloud.
        assert!(
            !boundary
                .look()
                .path_is_outside(&root.join("elsewhere/docs"))
        );

        mounts.unmount(&cloud.join("docs"));
        assert!(!outside("docs/kept.txt"));
    }

    #[test]
    fn a_folder_whose_cloud_folder_holds_a_disk_is_not_removed_as_a_whole() {
        // A mirror removes a folder of this device with everything in
        // it. The files under `parent/disk` never synced, or have a
        // cloud copy that the disk covers: they are not the mirror's to
        // remove while the disk is there.
        let (_temp, root, _, mounts) =
            root_with_mounts(&["local/parent/disk", "local/plain", "cloud/parent/disk"]);
        let local = root.join("local");
        let cloud = root.join("cloud");
        let provider = vapor_providers::FilesystemProvider::with_root(&cloud)
            .expect("provider")
            .with_mounts(mounts.clone(), std::time::Duration::ZERO);
        // The mounts of this device hold no disk under the local root.
        let local_mounts = Arc::new(vapor_platform::InMemoryMountTable::new([PathBuf::from(
            "/",
        )]));
        let boundary = VolumeBoundary::new(&local)
            .with_provider(Arc::new(provider))
            .with_mounts(local_mounts);
        let holds = |folder: &str| {
            boundary
                .look()
                .folder_holds_another_volume(&local.join(folder))
        };
        assert!(!holds("parent"));

        mounts.mount(cloud.join("parent/disk"));
        assert!(holds("parent"));
        assert!(holds("parent/disk"));
        assert!(!holds("plain"));

        mounts.unmount(&cloud.join("parent/disk"));
        assert!(!holds("parent"));
    }
}
