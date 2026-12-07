//! Files of the tests, made with the access that each system needs.

use std::io;
use std::path::Path;
use std::time::SystemTime;

/// Sets the modification time of a file or a folder.
pub(crate) fn set_modified(path: &Path, time: SystemTime) -> io::Result<()> {
    open_to_set_times(path)?.set_modified(time)
}

#[cfg(unix)]
fn open_to_set_times(path: &Path) -> io::Result<std::fs::File> {
    std::fs::File::open(path)
}

/// Windows sets a time only through a handle that may write the
/// attributes, and opens a folder only with backup semantics.
#[cfg(windows)]
fn open_to_set_times(path: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    std::fs::File::options()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}
