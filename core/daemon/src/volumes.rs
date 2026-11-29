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
    /// does not exist is judged by its nearest existing ancestor: the
    /// volume a file at that path would be written to.
    pub fn path_is_outside(&self, path: &Path) -> bool {
        if self.pretended(path) {
            return true;
        }
        let Some(root) = &self.root_volume else {
            return false;
        };
        fs_ops::volume_of(path).is_ok_and(|volume| volume != *root)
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

    #[test]
    fn a_root_that_is_away_puts_no_path_outside() {
        let temp = tempfile::TempDir::new().expect("temp");
        let boundary = VolumeBoundary::new(&temp.path().join("no-such-root"));
        assert!(!boundary.look().path_is_outside(temp.path()));
    }
}
