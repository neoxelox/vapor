//! A copy of a file for a person who looks at it. The copy can only be read,
//! and so can the folder that holds it: a program that saves cannot write into
//! the copy, nor put another file in its place, and asks for another folder.
//! The folder is for this user alone.

use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What a file holds, as far as its size and its date tell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Content {
    pub size: u64,
    pub modified_ms: u64,
}

impl Content {
    pub fn of(found: &Metadata) -> Self {
        let modified = found.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let since = modified.duration_since(SystemTime::UNIX_EPOCH);
        Self {
            size: found.len(),
            modified_ms: since.unwrap_or_default().as_millis() as u64,
        }
    }
}

/// Copies the file `from` to `<folder>/<name>` and makes `folder`, which must
/// not be there yet, in a folder that is. On a volume that can share the blocks
/// of two files, the copy takes no room. Before any other copy, `has_room` can
/// refuse it. A link, a folder, and a special file are refused. A copy that
/// fails leaves nothing. It reads the whole file: run it on a worker.
pub fn make(
    from: &Path,
    folder: &Path,
    name: &OsStr,
    has_room: impl FnOnce() -> io::Result<()>,
) -> io::Result<PathBuf> {
    let found = fs::symlink_metadata(from)?;
    if !found.is_file() {
        return Err(refused(from, "is not a file"));
    }
    make_private_folder(folder)?;
    let copy = folder.join(name);
    let made = share_the_blocks(from, &copy)
        .or_else(|_| has_room().and_then(|()| copy_the_bytes(from, &found, &copy)))
        .and_then(|()| finish(folder, &copy));
    match made {
        Ok(()) => Ok(copy),
        Err(error) => {
            let _ = clear(folder);
            Err(error)
        }
    }
}

/// The copy `<folder>/<name>` of `from` that [`make`] made before, when it is
/// whole.
pub fn made_before(from: &Path, folder: &Path, name: &OsStr) -> Option<PathBuf> {
    let copy = folder.join(name);
    let (original, found) = (
        fs::symlink_metadata(from).ok()?,
        fs::symlink_metadata(&copy).ok()?,
    );
    // Nobody can write into it only once all of it is there.
    let is_whole = fs::symlink_metadata(folder).ok()?.is_dir()
        && found.is_file()
        && found.permissions().readonly()
        && Content::of(&found) == Content::of(&original);
    (is_whole && finish(folder, &copy).is_ok()).then_some(copy)
}

/// Removes the folder of a copy of `was` with the copy in it, also a part of a
/// copy that was stopped. A program can force an edit into the copy. That one
/// stays, and so does a folder with anything else in it, and the answer is
/// `false`. A link and a disk in the place of the folder are refused, and
/// nothing behind them changes.
pub fn remove(folder: &Path, was: Content) -> io::Result<bool> {
    refuse_another_place(folder)?;
    if is_finished(folder)? && !holds_only(folder, was)? {
        return Ok(false);
    }
    // The copy can come into the folder after the first look into it.
    match clear(folder) {
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => clear(folder)?,
        result => result?,
    }
    Ok(true)
}

fn refuse_another_place(folder: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(folder)?.is_dir() {
        return Err(refused(folder, "is not the folder of a copy"));
    }
    match folder.parent() {
        Some(parent) if !crate::fs_ops::same_volume(folder, parent)? => {
            Err(refused(folder, "is on another volume"))
        }
        _ => Ok(()),
    }
}

/// Whether the folder has nothing but one file that is as it was copied.
fn holds_only(folder: &Path, was: Content) -> io::Result<bool> {
    let mut entries = fs::read_dir(folder)?;
    let Some(first) = entries.next().transpose()? else {
        return Ok(true);
    };
    let found = fs::symlink_metadata(first.path())?;
    Ok(entries.next().is_none() && found.is_file() && Content::of(&found) == was)
}

fn clear(folder: &Path) -> io::Result<()> {
    refuse_another_place(folder)?;
    let_the_user_write(folder)?;
    for entry in fs::read_dir(folder)?.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = let_the_user_write(&entry.path());
        }
    }
    crate::fs_ops::remove_on_one_volume(folder)
}

/// Makes the folder `path` for this user alone. One that is there is an error.
#[cfg(unix)]
pub fn make_private_folder(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

/// The folders of a user on Windows are for that user already.
#[cfg(not(unix))]
pub fn make_private_folder(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Whether a click opens something else than this file: an alias of the
/// Finder is a regular file with a mark, and leads to its target.
#[cfg(target_os = "macos")]
pub fn is_an_alias(path: &Path) -> bool {
    const IS_ALIAS: u16 = 0x8000;
    xattr::get(path, "com.apple.FinderInfo")
        .ok()
        .flatten()
        .and_then(|info| Some(u16::from_be_bytes(info.get(8..10)?.try_into().ok()?)))
        .is_some_and(|flags| flags & IS_ALIAS != 0)
}

/// Another system knows a file that leads elsewhere by its name.
#[cfg(not(target_os = "macos"))]
pub fn is_an_alias(_path: &Path) -> bool {
    false
}

/// Whether the rights of a file say that it can be started.
#[cfg(unix)]
pub fn has_the_right_to_run(found: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    found.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
pub fn has_the_right_to_run(_found: &Metadata) -> bool {
    false
}

fn refused(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{} {why}", path.display()),
    )
}

/// A second file on the same blocks. It has the attributes of the first one,
/// but no access list.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn share_the_blocks(from: &Path, copy: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    const CLONE_NOFOLLOW: u32 = 1;
    let text = |path: &Path| std::ffi::CString::new(path.as_os_str().as_bytes());
    let (from, copy) = (text(from)?, text(copy)?);
    // SAFETY: both are C strings that live for the call.
    match unsafe { libc::clonefile(from.as_ptr(), copy.as_ptr(), CLONE_NOFOLLOW) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(target_os = "macos"))]
fn share_the_blocks(_from: &Path, _copy: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Copies the content, the date, and, on a Mac, the attributes, which say that
/// a file came from the Internet. An access list stays behind: it could let a
/// program write.
fn copy_the_bytes(from: &Path, found: &Metadata, copy: &Path) -> io::Result<()> {
    const AT_ONCE: usize = 1024 * 1024;
    let mut bytes = io::BufReader::with_capacity(AT_ONCE, File::open(from)?);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(copy)?;
    io::copy(&mut bytes, &mut file)?;
    #[cfg(target_os = "macos")]
    for name in xattr::list(from)? {
        if let Some(value) = xattr::get(from, &name)? {
            let _ = xattr::set(copy, &name, &value);
        }
    }
    file.set_modified(found.modified()?)
}

fn finish(folder: &Path, copy: &Path) -> io::Result<()> {
    let_nobody_write(copy)?;
    let_nobody_write(folder)
}

/// Whether [`make`] came to its end: the folder of the copy is closed last.
#[cfg(unix)]
fn is_finished(folder: &Path) -> io::Result<bool> {
    Ok(fs::symlink_metadata(folder)?.permissions().readonly())
}

#[cfg(unix)]
fn let_nobody_write(path: &Path) -> io::Result<()> {
    let is_folder = fs::symlink_metadata(path)?.is_dir();
    set_mode(path, if is_folder { 0o500 } else { 0o400 })
}

#[cfg(unix)]
fn let_the_user_write(path: &Path) -> io::Result<()> {
    set_mode(path, 0o700)
}

/// Sets the rights of a file or a folder, and takes a lock of the Finder away,
/// which comes along with a copy on the same blocks and would hold them. A link
/// is refused.
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let file = open_no_link(path)?;
    #[cfg(target_os = "macos")]
    let _ = change_flags(&file, |flags| {
        flags & !(libc::UF_IMMUTABLE | libc::UF_APPEND)
    });
    file.set_permissions(fs::Permissions::from_mode(mode))
}

#[cfg(unix)]
fn open_no_link(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// Every flag that `change` does not name has to stay: the one of a file that
/// macOS keeps compressed says how to read it.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn change_flags(file: &File, change: impl Fn(u32) -> u32) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::macos::fs::MetadataExt;
    let before = file.metadata()?.st_flags();
    let after = change(before);
    if after == before {
        return Ok(());
    }
    // SAFETY: the descriptor belongs to `file`, which outlives the call.
    match unsafe { libc::fchflags(file.as_raw_fd(), after) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// There the file is closed last.
#[cfg(not(unix))]
fn is_finished(folder: &Path) -> io::Result<bool> {
    let first = fs::read_dir(folder)?.flatten().next();
    let found = first.and_then(|entry| entry.metadata().ok());
    Ok(found.is_some_and(|found| found.permissions().readonly()))
}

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
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Ok(());
    }
    let mut permissions = metadata.permissions();
    permissions.set_readonly(is_read_only);
    fs::set_permissions(path, permissions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy_of(from: &Path, folder: &Path, name: &str) -> io::Result<PathBuf> {
        make(from, folder, OsStr::new(name), || Ok(()))
    }

    fn content(path: &Path) -> Content {
        Content::of(&fs::symlink_metadata(path).expect("metadata"))
    }

    /// Removes a copy that is as it was made.
    fn remove_the_copy(folder: &Path, copy: &Path) {
        assert!(remove(folder, content(copy)).expect("remove"));
        assert!(!folder.exists());
    }

    #[test]
    fn a_program_can_read_the_copy_and_cannot_save_into_it() {
        let temp = tempfile::TempDir::new().expect("temp");
        let original = temp.path().join("plan.txt");
        fs::write(&original, b"the text").expect("write");
        let before = fs::metadata(&original).expect("metadata");
        let folder = temp.path().join("copy");
        let copy = copy_of(&original, &folder, "plan.txt").expect("a copy");
        assert_eq!(fs::read(&copy).expect("read"), b"the text");

        // Into the file, and as most programs save: a new file that takes its
        // place.
        assert!(fs::write(&copy, b"an edit").is_err());
        let saved = temp.path().join("saved.txt");
        fs::write(&saved, b"an edit").expect("write");
        #[cfg(unix)]
        assert!(fs::rename(&saved, &copy).is_err());
        #[cfg(unix)]
        assert!(fs::write(folder.join("other.txt"), b"x").is_err());
        assert_eq!(fs::read(&copy).expect("read"), b"the text");

        remove_the_copy(&folder, &copy);
        let after = fs::metadata(&original).expect("metadata");
        assert_eq!(fs::read(&original).expect("read"), b"the text");
        assert_eq!(after.modified().ok(), before.modified().ok());
        assert_eq!(after.permissions(), before.permissions());
    }

    #[test]
    fn a_folder_and_a_taken_place_are_refused_and_nothing_is_left() {
        let temp = tempfile::TempDir::new().expect("temp");
        let photos = temp.path().join("photos");
        fs::create_dir(&photos).expect("folder");
        let place = temp.path().join("copy");
        let refused = copy_of(&photos, &place, "a").expect_err("a folder");
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
        assert!(!place.exists());

        let file = temp.path().join("file");
        fs::write(&file, b"x").expect("write");
        let taken = copy_of(&file, &photos, "a").expect_err("the place is taken");
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        assert!(photos.exists());
    }

    /// As from another disk, where no blocks can be shared.
    #[test]
    fn a_copy_of_the_bytes_asks_for_room_first_and_a_whole_one_is_known_again() {
        let temp = tempfile::TempDir::new().expect("temp");
        let original = temp.path().join("plan.txt");
        fs::write(&original, b"the text").expect("write");
        let found = fs::symlink_metadata(&original).expect("metadata");
        let folder = temp.path().join("copy");
        let name = OsStr::new("plan.txt");
        make_private_folder(&folder).expect("folder");
        let copy = folder.join(name);
        copy_the_bytes(&original, &found, &copy).expect("copy");
        assert_eq!(made_before(&original, &folder, name), None, "not finished");
        finish(&folder, &copy).expect("finish");
        assert_eq!(made_before(&original, &folder, name), Some(copy.clone()));
        assert_eq!(fs::read(&copy).expect("read"), b"the text");
        fs::write(&original, b"another").expect("write");
        assert_eq!(made_before(&original, &folder, name), None);
        remove_the_copy(&folder, &copy);

        #[cfg(not(target_os = "macos"))]
        {
            let full = || Err(io::ErrorKind::StorageFull.into());
            let refused = make(&original, &folder, name, full).expect_err("no room");
            assert_eq!(refused.kind(), io::ErrorKind::StorageFull);
            assert!(!folder.exists());
        }
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_not_followed_and_the_folder_is_for_the_user_alone() {
        let temp = tempfile::TempDir::new().expect("temp");
        let secret = temp.path().join("secret");
        fs::write(&secret, b"x").expect("write");
        // The copy of a program cannot be started.
        set_mode(&secret, 0o755).expect("mode");
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&secret, &link).expect("link");
        let folder = temp.path().join("copy");
        assert!(copy_of(&link, &folder, "link").is_err());

        let copy = copy_of(&secret, &folder, "secret").expect("a copy");
        assert_eq!((mode(&folder), mode(&copy)), (0o500, 0o400));
        remove_the_copy(&folder, &copy);
        assert_eq!(mode(&secret), 0o755);
    }

    /// Some editors save with force: they give themselves the right to write.
    #[cfg(unix)]
    #[test]
    fn a_copy_with_an_edit_and_a_folder_with_another_file_stay() {
        let temp = tempfile::TempDir::new().expect("temp");
        let original = temp.path().join("plan.txt");
        fs::write(&original, b"the text").expect("write");
        let was = content(&original);
        for adds_a_file in [false, true] {
            let folder = temp.path().join("copy");
            let copy = copy_of(&original, &folder, "plan.txt").expect("a copy");
            let changed = if adds_a_file {
                set_mode(&folder, 0o700).expect("mode");
                let mine = folder.join("mine.txt");
                fs::write(&mine, b"an edit").expect("write");
                set_mode(&folder, 0o500).expect("mode");
                mine
            } else {
                set_mode(&copy, 0o600).expect("mode");
                fs::write(&copy, b"an edit").expect("write");
                set_mode(&copy, 0o400).expect("mode");
                copy
            };
            assert!(!remove(&folder, was).expect("the look"));
            assert_eq!(fs::read(&changed).expect("read"), b"an edit");
            clear(&folder).expect("clear");
        }

        // A copy that was stopped is no edit.
        let folder = temp.path().join("copy");
        make_private_folder(&folder).expect("folder");
        fs::write(folder.join("plan.txt"), b"the").expect("write");
        assert!(remove(&folder, was).expect("remove"));
        assert!(!folder.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_changes_nothing_behind_a_link() {
        let temp = tempfile::TempDir::new().expect("temp");
        let mine = temp.path().join("mine");
        fs::create_dir(&mine).expect("folder");
        let file = mine.join("a.txt");
        fs::write(&file, b"x").expect("write");
        set_mode(&file, 0o444).expect("mode");
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&mine, &link).expect("link");
        assert!(remove(&link, content(&file)).is_err());
        assert_eq!(made_before(&file, &link, OsStr::new("a.txt")), None);
        assert_eq!(mode(&file), 0o444);

        // A link in the folder of a copy goes alone.
        let folder = temp.path().join("copy");
        fs::create_dir(&folder).expect("folder");
        std::os::unix::fs::symlink(&file, folder.join("a.txt")).expect("link");
        assert!(set_mode(&folder.join("a.txt"), 0o700).is_err());
        assert!(remove(&folder, content(&file)).expect("remove"));
        assert_eq!(mode(&file), 0o444);
        assert_eq!(fs::read(&file).expect("read"), b"x");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_that_the_finder_locked_gives_a_copy_that_can_go() {
        use std::os::macos::fs::MetadataExt;
        let temp = tempfile::TempDir::new().expect("temp");
        let locked = temp.path().join("locked");
        fs::write(&locked, b"x").expect("write");
        // A flag that is no lock stays on the copy.
        let file = open_no_link(&locked).expect("open");
        change_flags(&file, |_| libc::UF_IMMUTABLE | libc::UF_HIDDEN).expect("lock");
        assert!(fs::write(&locked, b"y").is_err());
        let folder = temp.path().join("copy");
        let copy = copy_of(&locked, &folder, "locked").expect("a copy");
        let flags = |path: &Path| fs::metadata(path).expect("metadata").st_flags();
        assert_eq!(flags(&copy), libc::UF_HIDDEN);
        remove_the_copy(&folder, &copy);
        assert_eq!(flags(&locked), libc::UF_IMMUTABLE | libc::UF_HIDDEN);
        change_flags(&file, |_| 0).expect("unlock");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_alias_of_the_finder_is_known_by_its_mark() {
        let temp = tempfile::TempDir::new().expect("temp");
        let file = temp.path().join("Backup");
        fs::write(&file, b"book").expect("write");
        assert!(!is_an_alias(&file));
        let mut info = [0_u8; 32];
        info[..8].copy_from_slice(b"alisMACS");
        xattr::set(&file, "com.apple.FinderInfo", &info).expect("a type");
        assert!(!is_an_alias(&file));
        info[8] = 0x80;
        xattr::set(&file, "com.apple.FinderInfo", &info).expect("the mark");
        assert!(is_an_alias(&file));
    }
}
