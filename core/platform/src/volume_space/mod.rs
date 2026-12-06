//! The room that a volume has for new data.
//!
//! A download writes its payload next to the file that it replaces, so
//! it needs room on the volume of that folder before its first byte.
//! The room is what a write of this process gets now: the free blocks
//! that the volume does not keep for the superuser. It is not the
//! figure of a file manager. Finder on macOS also counts purgeable
//! space (caches, local snapshots, files that iCloud can remove), which
//! macOS frees on its own schedule and not for a write that needs it
//! now: a download that counted on it could fail at its write.
//!
//! macOS asks `statfs` (`macos.rs`) and Linux `statvfs` (`linux.rs`).
//! Windows is not a shipping surface yet and answers `Unsupported`
//! (`windows.rs`).

use std::io;
use std::path::Path;
use std::sync::Mutex;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::NativeVolumeSpace;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::NativeVolumeSpace;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod windows;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub use windows::NativeVolumeSpace;

#[cfg(test)]
mod contract;

/// The room of one volume at one moment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VolumeSpaceReading {
    /// What a write of this process can take now.
    pub available_bytes: u64,
    /// The size of the whole volume.
    pub capacity_bytes: u64,
}

pub trait VolumeSpace: Send + Sync {
    /// The room of the volume that holds `path`, a file or a folder that
    /// exists. One system call that reads no file; a volume whose
    /// server is away can make it wait, so it runs on a worker. An
    /// error means that the room is not known, never that it is zero.
    fn reading(&self, path: &Path) -> io::Result<VolumeSpaceReading>;
}

/// A volume whose room a test sets. It answers for every path that
/// exists, so it keeps the rule of the native one that a missing path
/// has no volume.
#[derive(Debug)]
pub struct InMemoryVolumeSpace {
    reading: Mutex<Option<VolumeSpaceReading>>,
}

impl InMemoryVolumeSpace {
    pub fn new(reading: VolumeSpaceReading) -> Self {
        Self {
            reading: Mutex::new(Some(reading)),
        }
    }

    /// The room changes: a program wrote or removed files.
    pub fn set(&self, reading: VolumeSpaceReading) {
        *self.lock() = Some(reading);
    }

    /// From now on the room cannot be read.
    pub fn set_unreadable(&self) {
        *self.lock() = None;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<VolumeSpaceReading>> {
        self.reading
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl VolumeSpace for InMemoryVolumeSpace {
    fn reading(&self, path: &Path) -> io::Result<VolumeSpaceReading> {
        std::fs::symlink_metadata(path)?;
        (*self.lock()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "the room of the volume is not known",
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_in_memory_volume_satisfies_the_contract() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        let space = InMemoryVolumeSpace::new(VolumeSpaceReading {
            available_bytes: 40 * 1024 * 1024,
            capacity_bytes: 64 * 1024 * 1024,
        });
        contract::run_contract(&space, folder.path());

        space.set_unreadable();
        let error = space.reading(folder.path()).expect_err("no reading");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_native_volume_satisfies_the_contract() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        contract::run_contract(&NativeVolumeSpace, folder.path());
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    #[test]
    fn the_stub_does_not_know_the_room() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        let error = NativeVolumeSpace
            .reading(folder.path())
            .expect_err("the stub reads nothing");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }
}
