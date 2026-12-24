//! System calls on paths that start from a folder.

#![allow(unsafe_code)]

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::path::Path;

#[cfg(target_os = "macos")]
use super::one_volume::stat_at;
use super::one_volume::{c_name, owned};

/// The folder that the paths of a call start from. An absolute path does
/// not use it.
pub(super) type Base<'a> = BorrowedFd<'a>;

/// The working folder of the process, from which a path starts by itself.
// SAFETY: `AT_FDCWD` is no descriptor but a value that the calls here know.
// Nothing closes a borrowed one, and none of these calls keeps it.
pub(super) const WORKING_FOLDER: Base<'static> = unsafe { BorrowedFd::borrow_raw(libc::AT_FDCWD) };

/// Opens `path` with `flags`. A file that the call makes gets the mode that
/// the process gives a new file.
pub(super) fn open(base: Base<'_>, path: &Path, flags: libc::c_int) -> io::Result<std::fs::File> {
    let path = c_name(path.as_os_str())?;
    // SAFETY: `base` lives for the call, and `path` is a NUL-terminated
    // buffer that does too; `openat` returns a new descriptor or -1.
    let fd = unsafe {
        libc::openat(
            base.as_raw_fd(),
            path.as_ptr(),
            flags | libc::O_CLOEXEC,
            0o666 as libc::c_uint,
        )
    };
    owned(fd).map(std::fs::File::from)
}

/// What is at `path`. A link counts as itself.
#[cfg(target_os = "macos")]
pub(super) fn stat(base: Base<'_>, path: &Path) -> io::Result<libc::stat> {
    stat_at(&base, &c_name(path.as_os_str())?)
}

pub(super) fn rename(base: Base<'_>, from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (c_name(from.as_os_str())?, c_name(to.as_os_str())?);
    // SAFETY: `base` lives for the call, and both paths are NUL-terminated
    // buffers that do too.
    answer(unsafe {
        libc::renameat(
            base.as_raw_fd(),
            from.as_ptr(),
            base.as_raw_fd(),
            to.as_ptr(),
        )
    })
}

/// The bare call for a rename that fails when `to` has a file or a folder.
/// On macOS its word is no proof ([`super::rename_exclusively`]). On Linux a
/// volume that does not know it answers `EINVAL` or `ENOSYS`.
pub(super) fn call_rename_exclusively(base: Base<'_>, from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (c_name(from.as_os_str())?, c_name(to.as_os_str())?);
    #[cfg(target_os = "macos")]
    // SAFETY: as in `rename`.
    let rc = unsafe {
        libc::renameatx_np(
            base.as_raw_fd(),
            from.as_ptr(),
            base.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    #[cfg(target_os = "linux")]
    // SAFETY: as in `rename`.
    let rc = unsafe {
        libc::renameat2(
            base.as_raw_fd(),
            from.as_ptr(),
            base.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    answer(rc)
}

/// Gives the file `from` the second name `to`, which must be free.
#[cfg(target_os = "linux")]
pub(super) fn link(base: Base<'_>, from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (c_name(from.as_os_str())?, c_name(to.as_os_str())?);
    // SAFETY: as in `rename`.
    answer(unsafe {
        libc::linkat(
            base.as_raw_fd(),
            from.as_ptr(),
            base.as_raw_fd(),
            to.as_ptr(),
            0,
        )
    })
}

/// A plain `fsync`. `File::sync_all` flushes the drive too on a Mac, which
/// costs more.
pub(super) fn flush(file: &std::fs::File) -> io::Result<()> {
    // SAFETY: the descriptor belongs to `file`, which is open for the call.
    answer(unsafe { libc::fsync(file.as_raw_fd()) })
}

fn answer(rc: libc::c_int) -> io::Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
