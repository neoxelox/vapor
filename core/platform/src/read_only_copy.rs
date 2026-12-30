//! A copy of a file for a person who looks at it. The copy can only be read,
//! and so can the folder that holds it: a program that saves cannot write into
//! the copy, nor put another file in its place, and asks for another folder.
//! The folder is for this user alone.

use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use vapor_shared::constants::filtering;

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

/// Copies the file `from` to `<folder>/<name>`. The folder is made as
/// `unfinished`, which must not be there yet, and gets the name that `finished`
/// gives it at the end: so its name says whether all of the copy is there. On a
/// volume that can share the blocks of two files, the copy takes no room.
/// Before any other copy, `has_room` can refuse it. A link, a folder, and a
/// special file are refused. A copy that fails leaves nothing. It reads the
/// whole file: run it on a worker.
pub fn make(
    from: &Path,
    unfinished: &Path,
    finished: impl FnOnce(Content) -> PathBuf,
    name: &OsStr,
    has_room: impl FnOnce() -> io::Result<()>,
) -> io::Result<PathBuf> {
    let found = fs::symlink_metadata(from)?;
    if !found.is_file() {
        return Err(refused(from, "is not a file"));
    }
    make_private_folder(unfinished)?;
    let copy = unfinished.join(name);
    let made = share_the_blocks(from, &copy)
        .or_else(|_| has_room().and_then(|()| copy_the_bytes(from, &found, &copy)))
        .and_then(|()| let_nobody_write(&copy))
        .and_then(|()| {
            // The date is the one that the volume keeps, which can be rounded.
            let folder = finished(Content::of(&fs::symlink_metadata(&copy)?));
            crate::fs_ops::rename_to_a_name_of_vapor(unfinished, &folder)?;
            Ok(folder)
        });
    match made {
        Ok(folder) => {
            let_nobody_write(&folder)?;
            Ok(folder.join(name))
        }
        Err(error) => {
            let _ = clear(unfinished);
            Err(error)
        }
    }
}

/// The finished copy `<folder>/<name>` of `from`, which held `was`, when nobody
/// changed one of the two.
pub fn made_before(from: &Path, folder: &Path, name: &OsStr, was: Content) -> Option<PathBuf> {
    const ROUNDING_MS: u64 = 2_000;
    let copy = folder.join(name);
    let original = Content::of(&fs::symlink_metadata(from).ok()?);
    let is_one = original.size == was.size
        && original.modified_ms.abs_diff(was.modified_ms) < ROUNDING_MS
        && fs::symlink_metadata(folder).ok()?.is_dir()
        && is_as_it_was(&copy, was).ok()?;
    let is_closed = is_one && let_nobody_write(&copy).is_ok() && let_nobody_write(folder).is_ok();
    is_closed.then_some(copy)
}

/// Removes the folder of a copy that held `was`, with the copy in it. A program
/// or a person can force an edit into the copy. That one stays, and so does a
/// folder with anything else in it, and the answer is `false`. With no `was` the
/// copy was never finished, and goes. A link and a disk in the place of the
/// folder are refused, and nothing behind them changes.
pub fn remove(folder: &Path, was: Option<Content>) -> io::Result<bool> {
    refuse_another_place(folder)?;
    if let Some(was) = was {
        return remove_after_a_look(folder, was, || {});
    }
    // The copy can come into the folder after the first look into it.
    match clear(folder) {
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => clear(folder)?,
        result => result?,
    }
    Ok(true)
}

/// Removes the files that the look saw and no other one: what a program saves
/// after it stays. `looked` runs between the two.
fn remove_after_a_look(folder: &Path, was: Content, looked: impl FnOnce()) -> io::Result<bool> {
    let files = match files_of_vapor(folder, was) {
        // Somebody took the right to look into the folder away.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            let_the_user_write(folder)?;
            files_of_vapor(folder, was)?
        }
        looked_into => looked_into?,
    };
    let Some(files) = files else {
        return Ok(false);
    };
    looked();
    let_the_user_write(folder)?;
    for file in files {
        if !file.is_of_the_os && !is_as_it_was(&file.path, was)? {
            return Ok(false);
        }
        match remove_file(&file.path) {
            // macOS takes the file with the attributes along by itself.
            Err(error) if file.is_of_the_os && error.kind() == io::ErrorKind::NotFound => {}
            gone => gone?,
        }
    }
    match crate::fs_ops::remove_empty_folder(folder) {
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(false),
        removed => removed.map(|()| true),
    }
}

/// The rights belong to the file, which can have a second name elsewhere. So
/// they change only when nothing else removes it: on Windows, and for a file that
/// somebody locked.
fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            let_the_user_write(path)?;
            fs::remove_file(path)
        }
        removed => removed,
    }
}

/// Whether the folder of a copy that held `was` has nothing of a person in it.
pub fn holds_only(folder: &Path, was: Content) -> io::Result<bool> {
    Ok(files_of_vapor(folder, was)?.is_some())
}

struct InTheFolder {
    path: PathBuf,
    is_of_the_os: bool,
}

/// What is in the folder of a copy that held `was`, or `None` when something of
/// a person is there.
fn files_of_vapor(folder: &Path, was: Content) -> io::Result<Option<Vec<InTheFolder>>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let (path, is_of_the_os) = (entry.path(), is_of_the_os(&entry));
        if !is_of_the_os && !is_as_it_was(&path, was)? {
            return Ok(None);
        }
        files.push(InTheFolder { path, is_of_the_os });
    }
    Ok(Some(files))
}

/// A file that the OS writes by itself: into a folder that a person opened, or
/// next to a file whose attributes the volume does not keep.
pub fn is_of_the_os(entry: &fs::DirEntry) -> bool {
    let name = entry.file_name();
    let name = name.to_string_lossy();
    entry.file_type().is_ok_and(|kind| kind.is_file())
        && (filtering::is_os_folder_file(&name)
            || filtering::is_apple_double(&name) && holds_attributes(&entry.path()))
}

fn holds_attributes(path: &Path) -> bool {
    let mut start = [0; filtering::APPLE_DOUBLE_MAGIC.len()];
    let read = File::open(path).and_then(|mut file| file.read_exact(&mut start));
    read.is_ok() && start == filtering::APPLE_DOUBLE_MAGIC
}

fn is_as_it_was(copy: &Path, was: Content) -> io::Result<bool> {
    let found = fs::symlink_metadata(copy)?;
    Ok(found.is_file() && Content::of(&found) == was)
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

/// Gives the rights of the user on their own folder `path` back. A link is
/// refused.
pub fn let_the_user_in(path: &Path) -> io::Result<()> {
    let_the_user_write(path)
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
    file.set_modified(found.modified()?)?;
    // The name of the folder says next that all of it is there.
    file.sync_all()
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

    /// A copy in `<folder>`, made as `<folder>-part`, and what it held.
    fn copy_of(from: &Path, folder: &Path, name: &str) -> io::Result<(PathBuf, Content)> {
        let mut was = None;
        let finished = |content| {
            was = Some(content);
            folder.to_path_buf()
        };
        let part = folder.with_extension("part");
        let copy = make(from, &part, finished, OsStr::new(name), || Ok(()))?;
        assert!(!part.exists());
        Ok((copy, was.expect("the content")))
    }

    fn content(path: &Path) -> Content {
        Content::of(&fs::symlink_metadata(path).expect("metadata"))
    }

    struct Fixture {
        _temp: tempfile::TempDir,
        original: PathBuf,
        folder: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::TempDir::new().expect("temp");
            let original = temp.path().join("plan.txt");
            fs::write(&original, b"the text").expect("write");
            let folder = temp.path().join("copy");
            Self {
                _temp: temp,
                original,
                folder,
            }
        }

        fn copy(&self) -> (PathBuf, Content) {
            copy_of(&self.original, &self.folder, "plan.txt").expect("a copy")
        }

        fn made_before(&self, was: Content) -> Option<PathBuf> {
            made_before(&self.original, &self.folder, OsStr::new("plan.txt"), was)
        }
    }

    #[test]
    fn a_program_can_read_the_copy_and_cannot_save_into_it() {
        let fixture = Fixture::new();
        let (original, folder) = (&fixture.original, &fixture.folder);
        let before = fs::metadata(original).expect("metadata");
        let (copy, was) = fixture.copy();
        assert_eq!(was, content(original));
        assert_eq!(fs::read(&copy).expect("read"), b"the text");

        // Into the file, and as most programs save: a new file that takes its
        // place.
        assert!(fs::write(&copy, b"an edit").is_err());
        let saved = folder.with_file_name("saved.txt");
        fs::write(&saved, b"an edit").expect("write");
        #[cfg(unix)]
        assert!(fs::rename(&saved, &copy).is_err());
        #[cfg(unix)]
        assert!(fs::write(folder.join("other.txt"), b"x").is_err());
        assert_eq!(fs::read(&copy).expect("read"), b"the text");

        assert!(remove(folder, Some(was)).expect("remove"));
        assert!(!folder.exists());
        let after = fs::metadata(original).expect("metadata");
        assert_eq!(fs::read(original).expect("read"), b"the text");
        assert_eq!(after.modified().ok(), before.modified().ok());
        assert_eq!(after.permissions(), before.permissions());
    }

    #[test]
    fn a_folder_and_a_taken_place_are_refused_and_nothing_is_left() {
        let fixture = Fixture::new();
        let photos = fixture.folder.with_file_name("photos");
        fs::create_dir(&photos).expect("folder");
        let refused = copy_of(&photos, &fixture.folder, "a").expect_err("a folder");
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
        assert!(!fixture.folder.exists());

        let taken = copy_of(&fixture.original, &photos, "a").expect_err("the place is taken");
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        assert!(photos.exists() && !photos.with_extension("part").exists());
    }

    /// As from another disk, where no blocks can be shared.
    #[test]
    fn a_copy_of_the_bytes_has_their_date_and_asks_for_room_first() {
        let fixture = Fixture::new();
        let found = fs::symlink_metadata(&fixture.original).expect("metadata");
        let copy = fixture.folder.with_file_name("bytes.txt");
        copy_the_bytes(&fixture.original, &found, &copy).expect("copy");
        assert_eq!(fs::read(&copy).expect("read"), b"the text");
        assert_eq!(content(&copy), content(&fixture.original));

        #[cfg(not(target_os = "macos"))]
        {
            let part = fixture.folder.with_extension("part");
            let full = || Err(io::ErrorKind::StorageFull.into());
            let finished = |_| fixture.folder.clone();
            let name = OsStr::new("a");
            let refused = make(&fixture.original, &part, finished, name, full);
            assert_eq!(
                refused.expect_err("full").kind(),
                io::ErrorKind::StorageFull
            );
            assert!(!fixture.folder.exists() && !part.exists());
        }
    }

    #[test]
    fn a_copy_is_known_again_until_the_original_changes() {
        let fixture = Fixture::new();
        let date = |path: &Path, millis: u64| {
            let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(millis);
            let file = fs::OpenOptions::new().write(true).open(path);
            file.expect("open").set_modified(at).expect("a date");
        };
        date(&fixture.original, 1_600_000_001_500);
        let (copy, was) = fixture.copy();
        assert_eq!(fixture.made_before(was).as_ref(), Some(&copy));
        // The copies are on a volume that keeps every second second.
        #[cfg(unix)]
        {
            set_mode(&copy, 0o600).expect("mode");
            date(&copy, 1_600_000_000_000);
            assert_eq!(fixture.made_before(was), None, "somebody changed the copy");
            assert_eq!(fixture.made_before(content(&copy)), Some(copy));
        }
        fs::write(&fixture.original, b"another text").expect("write");
        assert_eq!(fixture.made_before(was), None);
    }

    /// Some editors save with force, and a person can open the folder.
    #[cfg(unix)]
    #[test]
    fn a_copy_with_an_edit_and_a_folder_with_another_file_stay() {
        for (opens_the_folder, adds_a_file) in [(false, false), (true, false), (true, true)] {
            let fixture = Fixture::new();
            let (copy, was) = fixture.copy();
            if opens_the_folder {
                set_mode(&fixture.folder, 0o700).expect("mode");
            }
            let edited = if adds_a_file {
                fixture.folder.join("mine.txt")
            } else {
                set_mode(&copy, 0o600).expect("mode");
                copy
            };
            // As long as the text before: the date alone tells.
            fs::write(&edited, b"my words").expect("write");
            let later = SystemTime::now() + std::time::Duration::from_secs(5);
            let file = fs::OpenOptions::new().write(true).open(&edited);
            file.expect("open").set_modified(later).expect("a date");
            assert_eq!(fixture.made_before(was).is_some(), adds_a_file);
            assert!(!remove(&fixture.folder, Some(was)).expect("the look"));
            assert_eq!(fs::read(&edited).expect("read"), b"my words");
            clear(&fixture.folder).expect("clear");
        }
    }

    #[test]
    fn a_copy_that_was_stopped_goes_and_so_does_one_that_the_finder_showed() {
        let fixture = Fixture::new();
        make_private_folder(&fixture.folder).expect("folder");
        fs::write(fixture.folder.join("plan.txt"), b"the").expect("write");
        assert!(remove(&fixture.folder, None).expect("remove"));
        assert!(!fixture.folder.exists());

        let (_, was) = fixture.copy();
        #[cfg(unix)]
        set_mode(&fixture.folder, 0o700).expect("mode");
        fs::write(fixture.folder.join(".DS_Store"), b"f").expect("write");
        assert!(remove(&fixture.folder, Some(was)).expect("remove"));
        assert!(!fixture.folder.exists());
    }

    /// On a volume that keeps no attributes, macOS writes them into a file next
    /// to the copy. A person can have a file with such a name too.
    #[cfg(unix)]
    #[test]
    fn a_file_with_attributes_goes_with_its_copy_and_one_of_a_person_stays() {
        for (text, goes) in [
            (&b"\x00\x05\x16\x07 and more"[..], true),
            (&b"words of a person"[..], false),
        ] {
            let fixture = Fixture::new();
            let (_, was) = fixture.copy();
            set_mode(&fixture.folder, 0o700).expect("mode");
            let next_to_it = fixture.folder.join("._plan.txt");
            fs::write(&next_to_it, text).expect("write");
            assert_eq!(remove(&fixture.folder, Some(was)).expect("remove"), goes);
            assert_eq!(next_to_it.exists(), !goes);
        }
    }

    #[cfg(unix)]
    #[test]
    fn what_is_saved_after_the_look_stays() {
        for is_in_the_copy in [false, true] {
            let fixture = Fixture::new();
            let (copy, was) = fixture.copy();
            let saved = if is_in_the_copy {
                copy
            } else {
                fixture.folder.join("mine.txt")
            };
            let save = || {
                set_mode(&fixture.folder, 0o700).expect("mode");
                if is_in_the_copy {
                    set_mode(&saved, 0o600).expect("mode");
                }
                fs::write(&saved, b"words of a person").expect("write");
            };
            assert!(!remove_after_a_look(&fixture.folder, was, save).expect("remove"));
            assert_eq!(fs::read(&saved).expect("read"), b"words of a person");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_second_name_of_the_copy_keeps_its_rights() {
        let fixture = Fixture::new();
        let (copy, was) = fixture.copy();
        let elsewhere = fixture.folder.with_file_name("elsewhere.txt");
        fs::hard_link(&copy, &elsewhere).expect("a second name");
        assert!(remove(&fixture.folder, Some(was)).expect("remove"));
        assert_eq!(mode(&elsewhere), 0o400);
        assert_eq!(fs::read(&elsewhere).expect("read"), b"the text");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_nobody_may_look_into_goes_all_the_same() {
        let fixture = Fixture::new();
        let (_, was) = fixture.copy();
        set_mode(&fixture.folder, 0o600).expect("mode");
        assert!(remove(&fixture.folder, Some(was)).expect("remove"));
        assert!(!fixture.folder.exists());
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_not_followed_and_the_folder_is_for_the_user_alone() {
        let fixture = Fixture::new();
        // The copy of a program cannot be started.
        set_mode(&fixture.original, 0o755).expect("mode");
        let link = fixture.folder.with_file_name("link");
        std::os::unix::fs::symlink(&fixture.original, &link).expect("link");
        assert!(copy_of(&link, &fixture.folder, "link").is_err());

        let (copy, was) = fixture.copy();
        assert_eq!((mode(&fixture.folder), mode(&copy)), (0o500, 0o400));
        assert!(remove(&fixture.folder, Some(was)).expect("remove"));
        assert_eq!(mode(&fixture.original), 0o755);
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_changes_nothing_behind_a_link() {
        let fixture = Fixture::new();
        let mine = fixture.folder.with_file_name("mine");
        fs::create_dir(&mine).expect("folder");
        let file = mine.join("plan.txt");
        fs::write(&file, b"the text").expect("write");
        set_mode(&file, 0o444).expect("mode");
        let was = content(&file);
        std::os::unix::fs::symlink(&mine, &fixture.folder).expect("link");
        assert!(remove(&fixture.folder, Some(was)).is_err());
        assert!(remove(&fixture.folder, None).is_err());
        assert_eq!(fixture.made_before(was), None);
        fs::remove_file(&fixture.folder).expect("the link");

        // A link in the folder of a copy that was stopped goes alone.
        fs::create_dir(&fixture.folder).expect("folder");
        let link = fixture.folder.join("plan.txt");
        std::os::unix::fs::symlink(&file, &link).expect("link");
        assert!(set_mode(&link, 0o700).is_err());
        assert!(remove(&fixture.folder, None).expect("remove"));
        assert_eq!(mode(&file), 0o444);
        assert_eq!(fs::read(&file).expect("read"), b"the text");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_that_the_finder_locked_gives_a_copy_that_can_go() {
        use std::os::macos::fs::MetadataExt;
        let fixture = Fixture::new();
        // A flag that is no lock stays on the copy.
        let file = open_no_link(&fixture.original).expect("open");
        change_flags(&file, |_| libc::UF_IMMUTABLE | libc::UF_HIDDEN).expect("lock");
        assert!(fs::write(&fixture.original, b"y").is_err());
        let (copy, was) = fixture.copy();
        let flags = |path: &Path| fs::metadata(path).expect("metadata").st_flags();
        assert_eq!(flags(&copy), libc::UF_HIDDEN);
        assert!(remove(&fixture.folder, Some(was)).expect("remove"));
        assert_eq!(
            flags(&fixture.original),
            libc::UF_IMMUTABLE | libc::UF_HIDDEN
        );
        change_flags(&file, |_| 0).expect("unlock");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_alias_of_the_finder_is_known_by_its_mark() {
        let file = &Fixture::new().original;
        assert!(!is_an_alias(file));
        let mut info = [0_u8; 32];
        info[..8].copy_from_slice(b"alisMACS");
        xattr::set(file, "com.apple.FinderInfo", &info).expect("a type");
        assert!(!is_an_alias(file));
        info[8] = 0x80;
        xattr::set(file, "com.apple.FinderInfo", &info).expect("the mark");
        assert!(is_an_alias(file));
    }
}
