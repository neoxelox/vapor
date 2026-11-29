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
}
