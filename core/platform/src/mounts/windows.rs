//! A host whose mounts Vapor does not read yet: Windows, which is not
//! a shipping surface. It reports no mount, so no folder counts as
//! holding one.

use std::io;
use std::path::PathBuf;

use super::MountTable;

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeMountTable;

impl NativeMountTable {
    pub fn for_current_host() -> Self {
        Self
    }
}

impl MountTable for NativeMountTable {
    fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
        Ok(Vec::new())
    }

    /// The metadata of a folder names no volume on this host yet
    /// (`fs_ops::volume_of_metadata`), so a look at each folder would
    /// find no more than this list does.
    fn covers_every_volume(&self) -> bool {
        true
    }
}
