//! The mounts of a Mac, from `getfsstat`.

use std::ffi::{CStr, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt;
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
        mount_points()
    }

    /// A volume of a Mac is where it is mounted, and nowhere else.
    fn covers_every_volume(&self) -> bool {
        true
    }
}

/// Room for mounts that appear between the count and the read.
const SPARE_ENTRIES: usize = 8;

/// How often the list is read again when more mounts appeared between
/// the count and the read than there was room for.
const READS: usize = 8;

#[allow(unsafe_code)]
fn mount_points() -> io::Result<Vec<PathBuf>> {
    // `MNT_NOWAIT` gives what the kernel holds in memory. `MNT_WAIT`
    // would ask each filesystem, and a network volume whose server is
    // away does not answer.
    for _ in 0..READS {
        // SAFETY: a null buffer of size 0 asks for the number of
        // mounts only; nothing is written.
        let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        let capacity = count as usize + SPARE_ENTRIES;
        let mut entries: Vec<libc::statfs> = Vec::with_capacity(capacity);
        let bytes = capacity * std::mem::size_of::<libc::statfs>();
        let Ok(bytes) = libc::c_int::try_from(bytes) else {
            return Err(io::Error::other("the host has too many mounts to list"));
        };
        // SAFETY: the buffer has room for `capacity` entries, which is
        // the `bytes` the call may write, and `statfs` is plain data.
        let filled = unsafe { libc::getfsstat(entries.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
        if filled < 0 {
            return Err(io::Error::last_os_error());
        }
        let filled = filled as usize;
        if filled >= capacity {
            // More mounts than the buffer holds: count again.
            continue;
        }
        // SAFETY: the kernel wrote `filled` entries, and `filled` is
        // below the capacity.
        unsafe { entries.set_len(filled) };
        return Ok(entries
            .iter()
            .map(|entry| {
                // SAFETY: `f_mntonname` is a NUL-terminated C string
                // inside the entry, which lives for this call.
                let name = unsafe { CStr::from_ptr(entry.f_mntonname.as_ptr()) };
                PathBuf::from(OsStr::from_bytes(name.to_bytes()))
            })
            .collect());
    }
    Err(io::Error::other(
        "the mounts of the host changed at each read of their list",
    ))
}
