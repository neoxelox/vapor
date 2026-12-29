//! A copy of a file for a person who looks at it. The copy can only be read,
//! and so can the folder that holds it: a program that saves cannot write into
//! the copy, nor put another file in its place, and asks for another folder.
//! The folder is for this user alone.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

/// Copies the file `from` to `<folder>/<name>` and makes `folder`, which must
/// not be there yet, in a folder that is. On a volume that can share the blocks
/// of two files, the copy takes no room. A link, a folder, and a special file
/// are refused. A copy that fails leaves nothing. It reads the whole file: run
/// it on a worker.
pub fn make(from: &Path, folder: &Path, name: &OsStr) -> io::Result<PathBuf> {
    if !std::fs::symlink_metadata(from)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a file", from.display()),
        ));
    }
    make_private_folder(folder)?;
    let copy = folder.join(name);
    let made = std::fs::copy(from, &copy)
        .and_then(|_| let_nobody_write(&copy))
        .and_then(|()| let_nobody_write(folder));
    match made {
        Ok(()) => Ok(copy),
        Err(error) => {
            let _ = remove(folder);
            Err(error)
        }
    }
}

/// Removes the folder of a copy with the copy in it, also a part of a copy that
/// was stopped.
pub fn remove(folder: &Path) -> io::Result<()> {
    let _ = let_the_user_write(folder);
    for entry in std::fs::read_dir(folder)?.flatten() {
        let _ = let_the_user_write(&entry.path());
    }
    crate::fs_ops::remove_on_one_volume(folder)
}

/// Makes the folder `path` for this user alone. One that is there is an error.
#[cfg(unix)]
pub fn make_private_folder(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

/// The folders of a user on Windows are for that user already.
#[cfg(not(unix))]
pub fn make_private_folder(path: &Path) -> io::Result<()> {
    std::fs::create_dir(path)
}

#[cfg(unix)]
fn let_nobody_write(path: &Path) -> io::Result<()> {
    let is_folder = std::fs::symlink_metadata(path)?.is_dir();
    // A lock of the Finder comes along with a copy on APFS, and would hold the
    // rights as they are.
    unlock(path);
    set_mode(path, if is_folder { 0o500 } else { 0o400 })
}

#[cfg(unix)]
fn let_the_user_write(path: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_symlink() {
        return Ok(());
    }
    unlock(path);
    set_mode(path, 0o700)
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(target_os = "macos")]
fn unlock(path: &Path) {
    let _ = set_flags(path, 0);
}

/// The flags of a file or a folder. A link is refused.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn set_flags(path: &Path, flags: libc::c_uint) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    // SAFETY: the descriptor belongs to `file`, which lives for the call.
    match unsafe { libc::fchflags(file.as_raw_fd(), flags) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn unlock(_path: &Path) {}

/// Windows has no such right for a folder, and it needs none: a program there
/// saves into the file itself or replaces it, and both fail for a file that is
/// read-only.
#[cfg(not(unix))]
fn let_nobody_write(path: &Path) -> io::Result<()> {
    set_read_only(path, true)
}

#[cfg(not(unix))]
fn let_the_user_write(path: &Path) -> io::Result<()> {
    set_read_only(path, false)
}

#[cfg(not(unix))]
fn set_read_only(path: &Path, is_read_only: bool) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Ok(());
    }
    let mut permissions = metadata.permissions();
    permissions.set_readonly(is_read_only);
    std::fs::set_permissions(path, permissions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_can_read_the_copy_and_cannot_save_into_it() {
        let temp = tempfile::TempDir::new().expect("temp");
        let original = temp.path().join("plan.txt");
        std::fs::write(&original, b"the text").expect("write");
        let folder = temp.path().join("copy");
        let copy = make(&original, &folder, OsStr::new("plan.txt")).expect("a copy");
        assert_eq!(std::fs::read(&copy).expect("read"), b"the text");

        // Into the file, and as most programs save: a new file that takes its
        // place.
        assert!(std::fs::write(&copy, b"an edit").is_err());
        let saved = temp.path().join("saved.txt");
        std::fs::write(&saved, b"an edit").expect("write");
        #[cfg(unix)]
        assert!(std::fs::rename(&saved, &copy).is_err());
        #[cfg(unix)]
        assert!(std::fs::write(folder.join("other.txt"), b"x").is_err());
        assert_eq!(std::fs::read(&copy).expect("read"), b"the text");
        assert_eq!(std::fs::read(&original).expect("read"), b"the text");

        remove(&folder).expect("remove");
        assert!(!folder.exists());
        std::fs::write(&original, b"still mine").expect("the original is as it was");
    }

    #[test]
    fn a_folder_and_a_taken_place_are_refused_and_nothing_is_left() {
        let temp = tempfile::TempDir::new().expect("temp");
        let name = OsStr::new("a");
        let photos = temp.path().join("photos");
        std::fs::create_dir(&photos).expect("folder");
        let place = temp.path().join("copy");
        let refused = make(&photos, &place, name).expect_err("a folder");
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
        assert!(!place.exists());

        let file = temp.path().join("file");
        std::fs::write(&file, b"x").expect("write");
        let taken = make(&file, &photos, name).expect_err("the place is taken");
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        assert!(photos.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_not_followed_and_the_folder_is_for_the_user_alone() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::TempDir::new().expect("temp");
        let secret = temp.path().join("secret");
        std::fs::write(&secret, b"x").expect("write");
        // The copy of a program cannot be started.
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&secret, &link).expect("link");
        let folder = temp.path().join("copy");
        assert!(make(&link, &folder, OsStr::new("link")).is_err());

        let copy = make(&secret, &folder, OsStr::new("secret")).expect("a copy");
        let mode = |path: &Path| std::fs::metadata(path).expect("mode").permissions().mode();
        assert_eq!((mode(&folder) & 0o777, mode(&copy) & 0o777), (0o500, 0o400));
        remove(&folder).expect("remove");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_that_the_finder_locked_gives_a_copy_that_can_go() {
        let temp = tempfile::TempDir::new().expect("temp");
        let locked = temp.path().join("locked");
        std::fs::write(&locked, b"x").expect("write");
        set_flags(&locked, libc::UF_IMMUTABLE).expect("lock");
        assert!(std::fs::write(&locked, b"y").is_err());
        let folder = temp.path().join("copy");
        make(&locked, &folder, OsStr::new("locked")).expect("a copy");
        remove(&folder).expect("remove");
        // The one in the trash keeps its lock.
        assert!(std::fs::write(&locked, b"y").is_err());
        unlock(&locked);
    }
}
