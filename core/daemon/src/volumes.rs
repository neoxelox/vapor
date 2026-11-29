//! The volume boundary of a sync root.
//!
//! A profile syncs the files on the volume of its local root. A folder
//! inside the root that holds another volume (a disk mounted there) is
//! left out on this device, in both directions. When such a disk goes
//! away its folder is empty, the watcher reports nothing, and every
//! file the index holds under the folder would read as deleted on this
//! device. What is never synced through the folder can never be
//! mirrored as a deletion. Design: `docs/architecture/data-flow.md`
//! §Directory and symlink semantics.

use std::fs::Metadata;
use std::path::{Path, PathBuf};

use vapor_platform::fs_ops::{self, VolumeId};

/// Tells which paths under a local root are on another volume than the
/// root. Holds no state of the volumes: each answer reads the device of
/// the root and of the path at that moment, so a disk that is mounted
/// or unmounted while the daemon runs is seen at the next look.
#[derive(Clone, Debug)]
pub struct VolumeBoundary {
    root: PathBuf,
    /// Tests stand in folders that hold another volume without a
    /// second volume.
    #[cfg(test)]
    pretend_outside: Vec<PathBuf>,
}

impl VolumeBoundary {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            #[cfg(test)]
            pretend_outside: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn pretend_outside(&mut self, folder: &Path) {
        self.pretend_outside.push(folder.to_path_buf());
    }

    #[cfg(test)]
    pub(crate) fn pretend_nothing_outside(&mut self) {
        self.pretend_outside.clear();
    }

    /// Reads the volume of the root one time, for the checks of one
    /// folder or one intent. A root that cannot be read has no known
    /// volume, and then no path counts as outside: the root identity
    /// check is what answers for a root that is away.
    pub fn look(&self) -> VolumeLook<'_> {
        VolumeLook {
            boundary: self,
            // Through a symbolic link: a root that is a link to a
            // folder is that folder.
            root_volume: std::fs::metadata(&self.root)
                .ok()
                .and_then(|metadata| fs_ops::volume_of_metadata(&metadata)),
        }
    }
}

/// One reading of the root's volume ([`VolumeBoundary::look`]).
pub struct VolumeLook<'a> {
    boundary: &'a VolumeBoundary,
    root_volume: Option<VolumeId>,
}

impl VolumeLook<'_> {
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

    /// Whether `path` is on another volume than the root. A path that
    /// does not exist is judged by its nearest folder that is left:
    /// the volume a file at that path would be written to. The root
    /// itself, and a path with nothing left below the root, is on the
    /// volume of the root by definition, also when the root is a link
    /// to a folder on another volume.
    pub fn path_is_outside(&self, path: &Path) -> bool {
        if self.pretended(path) {
            return true;
        }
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

    /// Whether the folder at `directory` holds an entry on another
    /// volume, at any depth. Looks at folders only: a disk is mounted
    /// at a folder. A folder that cannot be read holds none that this
    /// look can find.
    pub fn folder_holds_another_volume(&self, directory: &Path) -> bool {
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
            .any(|folder| path.starts_with(folder))
    }

    #[cfg(not(test))]
    fn pretended(&self, _path: &Path) -> bool {
        let _ = self.boundary;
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
}
