//! The ids of the folders in a cloud folder on a disk ([`RemoteEntry::id`]).
//!
//! The number that a folder has on its volume stays with it under another
//! name and in another place, and a folder that is made again gets another
//! one. So the engine knows a folder that another device moved, and one that
//! only took the name of another. A file has no id: programs save a file as a
//! new one under the old name, and the number would change with each save.
//!
//! The volume is a part of the id. The engine looks for an id at every path,
//! and on another disk the same number can be the one of any folder
//! ([`FolderMarks`]). A disk that is a copy of the whole volume has the same
//! ids, which is right: it holds the same folders.
//!
//! exFAT, FAT32, a network share, and Windows do not tell their folders apart.
//! No folder has an id there.
//!
//! [`RemoteEntry::id`]: crate::RemoteEntry::id

use std::fs;
use std::path::Path;

use vapor_platform::fs_ops::FolderMarks;

use super::hash_hex_of_bytes;
use crate::RemotePath;

#[cfg(test)]
thread_local! {
    /// No volume says which one it is while this is set.
    pub(super) static NO_ANSWER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Half of a SHA-256, as hex.
const LENGTH: usize = 32;

/// Gives the ids of the folders on one volume.
pub(super) struct FolderIds(Option<FolderMarks>);

impl FolderIds {
    /// For the volume that `path` is on.
    pub(super) fn on_the_volume_of(path: &Path) -> Self {
        #[cfg(test)]
        if NO_ANSWER.get() {
            return Self(None);
        }
        Self(FolderMarks::on_the_volume_of(path))
    }

    /// For a look that asks for no id.
    pub(super) fn none() -> Self {
        Self(None)
    }

    /// The id of the folder that `metadata` describes, and none for a file.
    pub(super) fn of(&self, metadata: &fs::Metadata) -> Option<String> {
        let mut id = hash_hex_of_bytes(self.0.as_ref()?.of(metadata)?.as_bytes());
        id.truncate(LENGTH);
        Some(id)
    }

    /// The folders above the object `remote` in the cloud folder at `root`,
    /// from the top down, each with the id that it has now.
    pub(super) fn above(&self, root: &Path, remote: &RemotePath) -> Vec<(RemotePath, String)> {
        let mut folders = Vec::new();
        let mut above = remote.parent().filter(|_| self.0.is_some());
        while let Some(folder) = above.filter(|folder| !folder.is_root()) {
            if let Some(id) = fs::symlink_metadata(folder.to_local(root))
                .ok()
                .and_then(|metadata| self.of(&metadata))
            {
                folders.push((folder.clone(), id));
            }
            above = folder.parent();
        }
        folders.reverse();
        folders
    }
}

/// The folders of `before` that are still the same ones in `now`. A transfer
/// names only these: another folder can take the path while it runs, and the
/// object is in the one that left then.
pub(super) fn that_stayed(
    before: Vec<(RemotePath, String)>,
    now: &[(RemotePath, String)],
) -> Vec<(RemotePath, String)> {
    before
        .into_iter()
        .filter(|folder| now.contains(folder))
        .collect()
}
