//! The room of a volume of a Mac, from `statfs`.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::{VolumeSpace, VolumeSpaceReading};

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeVolumeSpace;

impl VolumeSpace for NativeVolumeSpace {
    /// `f_bavail` blocks of `f_bsize` bytes: what a write of a user gets
    /// now. Purgeable space is not in it.
    #[allow(unsafe_code)]
    fn reading(&self, path: &Path) -> io::Result<VolumeSpaceReading> {
        let path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path with a NUL byte"))?;
        let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: `path` is a NUL-terminated C string that lives for the
        // call, and `stats` has room for one `statfs`, which the call
        // fills when it returns 0.
        let result = unsafe { libc::statfs(path.as_ptr(), stats.as_mut_ptr()) };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call returned 0, so it wrote the whole struct.
        let stats = unsafe { stats.assume_init() };
        let block = u64::from(stats.f_bsize);
        Ok(VolumeSpaceReading {
            available_bytes: stats.f_bavail.saturating_mul(block),
            capacity_bytes: stats.f_blocks.saturating_mul(block),
        })
    }
}
