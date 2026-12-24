//! Files of the tests, made with the access that each system needs.

use std::io;
use std::path::Path;
use std::time::SystemTime;

/// Sets the modification time of a file or a folder.
pub(crate) fn set_modified(path: &Path, time: SystemTime) -> io::Result<()> {
    open_to_set_times(path)?.set_modified(time)
}

/// Waits until a file that is written now gets a later time of its last change than
/// `than`. A Linux kernel gives two writes within some milliseconds one time.
pub(crate) fn wait_for_another_change_time(folder: &Path, than: Option<SystemTime>) {
    let probe = folder.join(".vapor-tmp-a-probe-of-the-clock");
    loop {
        std::fs::write(&probe, b"").expect("a probe");
        let metadata = std::fs::metadata(&probe).expect("the probe");
        if vapor_platform::fs_ops::change_time(&metadata) > than {
            break;
        }
    }
    std::fs::remove_file(&probe).expect("the probe goes");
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
