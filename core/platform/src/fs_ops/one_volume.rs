//! Work on a tree that stays on one volume, through descriptors.
//!
//! A disk can be mounted at a folder of the tree at any moment. A path
//! that is looked at and then used can name the folder of the disk at
//! the second call. Here each folder is opened once, its device is read
//! from the open descriptor, and everything in it is reached through
//! that descriptor: what is on another volume is never entered, and a
//! disk that is mounted over a folder after it was opened changes
//! nothing that is done in it.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path};

use super::{CopyRecord, Tally, TreeLook, on_another_volume};

/// [`super::remove_on_one_volume`].
pub(super) fn remove(path: &Path) -> io::Result<()> {
    let (parent, name) = parent_and_name(path)?;
    let device = device_of(&parent)?;
    remove_entry(&parent, &name, device, path)
}

/// [`super::remove_on_volume`]: [`remove`] with the device of the tree
/// given.
pub(super) fn remove_on_device(path: &Path, device: libc::dev_t) -> io::Result<()> {
    let (parent, name) = parent_and_name(path)?;
    remove_entry(&parent, &name, device, path)
}

/// [`super::copy_on_volume`].
pub(super) fn copy_on_device(
    source: &Path,
    destination: &Path,
    device: libc::dev_t,
    record: &mut CopyRecord,
) -> io::Result<()> {
    let (parent, name) = parent_and_name(source)?;
    let mut copy = TreeCopy {
        device,
        record,
        place: Vec::new(),
    };
    copy.entry(&parent, &name, destination, source)
}

/// [`super::look_at_the_tree`].
pub(super) fn look_on_device(
    path: &Path,
    device: libc::dev_t,
    look: &mut TreeLook,
) -> io::Result<()> {
    let (parent, name) = parent_and_name(path)?;
    look_at_entry(&parent, &name, device, path, look, &mut Vec::new())
}

/// Notes `name` in `folder`, and for a folder everything in it, as long as
/// each entry is on `device`.
fn look_at_entry(
    folder: &OwnedFd,
    name: &CStr,
    device: libc::dev_t,
    shown: &Path,
    look: &mut TreeLook,
    place: &mut Vec<u8>,
) -> io::Result<()> {
    let found = stat_at(folder, name)?;
    if found.st_dev != device {
        return Err(on_another_volume(shown));
    }
    if !look.record.has_room() {
        return Ok(());
    }
    let changed = |found: &libc::stat| {
        (!place.is_empty())
            .then(|| super::time_of(found.st_ctime, found.st_ctime_nsec))
            .flatten()
    };
    if found.st_mode & libc::S_IFMT != libc::S_IFDIR {
        let changed = changed(&found);
        look.note(&Seen::noted(place, &found), changed);
        return Ok(());
    }
    let inner = open_dir_at(folder, name)?;
    let opened = stat_of(&inner)?;
    if opened.st_dev != device {
        return Err(on_another_volume(shown));
    }
    let changed = changed(&opened);
    look.note(&Seen::folder(place, &opened), changed);
    for child in names_in(&inner)? {
        let shown_child = shown.join(OsStr::from_bytes(child.to_bytes()));
        let mark = enter(place, &child);
        let seen = look_at_entry(&inner, &child, device, &shown_child, look, place);
        place.truncate(mark);
        match seen {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            other => other?,
        }
    }
    Ok(())
}

/// [`super::remove_as_copied`].
pub(super) fn remove_as_copied(
    path: &Path,
    device: libc::dev_t,
    record: &CopyRecord,
    tally: &mut Tally,
) -> io::Result<()> {
    let (parent, name) = parent_and_name(path)?;
    let mut removal = TreeRemoval {
        device,
        record,
        tally,
        place: Vec::new(),
    };
    removal.entry(&parent, &name, path)
}

#[cfg(test)]
pub(super) fn device_of_path(path: &Path) -> io::Result<libc::dev_t> {
    device_of(&open_dir(path)?)
}

fn parent_and_name(path: &Path) -> io::Result<(OwnedFd, CString)> {
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} names no entry of a folder", path.display()),
        )
    })?;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    Ok((open_dir(parent)?, c_name(name)?))
}

/// Removes `name` in `folder`, and for a folder everything in it, as
/// long as each entry is on `device`. Stops at the first entry on
/// another device and leaves it, and the folders on the way to it.
fn remove_entry(
    folder: &OwnedFd,
    name: &CStr,
    device: libc::dev_t,
    shown: &Path,
) -> io::Result<()> {
    let found = stat_at(folder, name)?;
    if found.st_dev != device {
        return Err(on_another_volume(shown));
    }
    if found.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return unlink_at(folder, name, 0);
    }
    let inner = open_dir_at(folder, name)?;
    // The folder that is open, not the one that was looked at: a disk
    // mounted at the name between the two calls is caught here.
    if device_of(&inner)? != device {
        return Err(on_another_volume(shown));
    }
    for child in names_in(&inner)? {
        let shown_child = shown.join(OsStr::from_bytes(child.to_bytes()));
        match remove_entry(&inner, &child, device, &shown_child) {
            // Gone in the meantime: nothing is left to remove.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            result => result?,
        }
    }
    remove_empty_at(folder, name, &inner)
}

/// A copy of a tree on one device, and the record of what it read.
struct TreeCopy<'a> {
    device: libc::dev_t,
    record: &'a mut CopyRecord,
    /// The place in the tree of the entry that the copy reads.
    place: Vec<u8>,
}

impl TreeCopy<'_> {
    /// Copies `name` in `folder` to `destination`, and for a folder
    /// everything in it, as long as each entry is on the device. Each
    /// entry is read through the folder that was opened for it, so a
    /// disk mounted at a folder of the tree while the copy runs is never
    /// read: a folder opened before it came is the folder of the tree,
    /// and one opened after is on another device and stops the copy.
    /// The state of a file is read from the open file before its
    /// content, so a write during the copy changes it.
    fn entry(
        &mut self,
        folder: &OwnedFd,
        name: &CStr,
        destination: &Path,
        shown: &Path,
    ) -> io::Result<()> {
        #[cfg(any(test, feature = "copy-hook"))]
        super::copy_hook::run(destination);
        let found = stat_at(folder, name)?;
        if found.st_dev != self.device {
            return Err(on_another_volume(shown));
        }
        if !self.record.has_room() {
            return Ok(());
        }
        let is_the_item = self.place.is_empty();
        match found.st_mode & libc::S_IFMT {
            libc::S_IFDIR => {
                let inner = open_dir_at(folder, name)?;
                let opened = stat_of(&inner)?;
                if opened.st_dev != self.device {
                    return Err(on_another_volume(shown));
                }
                // Not `create_dir_all`: a folder of the destination that
                // went away stops the copy, and is never made again.
                let made = std::fs::create_dir(destination);
                if self.record.place(made, destination, is_the_item)?.is_none() {
                    return Ok(());
                }
                self.record.note(&Seen::folder(&self.place, &opened));
                for child in names_in(&inner)? {
                    let child_name = OsStr::from_bytes(child.to_bytes());
                    let mark = enter(&mut self.place, &child);
                    let copied = self.entry(
                        &inner,
                        &child,
                        &destination.join(child_name),
                        &shown.join(child_name),
                    );
                    self.place.truncate(mark);
                    copied?;
                }
                Ok(())
            }
            libc::S_IFREG => {
                let mut source = std::fs::File::from(open_file_at(folder, name)?);
                let opened = stat_of(&source)?;
                if opened.st_dev != self.device {
                    return Err(on_another_volume(shown));
                }
                if opened.st_mode & libc::S_IFMT != libc::S_IFREG {
                    // Replaced by something with no content since the
                    // look. Not in the record: the removal leaves it.
                    return Ok(());
                }
                // Not `File::create`: it writes over the file of a name
                // that folds to this one, and through a link.
                let made = std::fs::File::create_new(destination);
                let Some(mut target) = self.record.place(made, destination, is_the_item)? else {
                    return Ok(());
                };
                self.record.note(&Seen::noted(&self.place, &opened));
                let copied = io::copy(&mut source, &mut target)?;
                self.record.add_bytes(copied);
                #[cfg(target_os = "macos")]
                copy_extended_attributes(&source, &target)?;
                let metadata = source.metadata()?;
                target.set_permissions(metadata.permissions())?;
                if let Ok(modified) = metadata.modified() {
                    target.set_modified(modified)?;
                }
                Ok(())
            }
            // A link goes as a link with the same target, and is never
            // followed. It is in the record only once its copy exists,
            // so the removal takes it only then, and only while it
            // stays as it is.
            libc::S_IFLNK => {
                let made = read_link_at(folder, name).and_then(|target| {
                    std::os::unix::fs::symlink(OsStr::from_bytes(&target), destination)
                });
                match made {
                    Ok(()) => self.record.note(&Seen::noted(&self.place, &found)),
                    Err(error) => self.record.keep(destination, &error),
                }
                Ok(())
            }
            // A special file carries no content. The record holds it,
            // so the removal takes it while it stays as it is.
            _ => {
                self.record.note(&Seen::noted(&self.place, &found));
                Ok(())
            }
        }
    }
}

/// A removal of what a copy read, on one device.
struct TreeRemoval<'a> {
    device: libc::dev_t,
    record: &'a CopyRecord,
    tally: &'a mut Tally,
    /// The place in the tree of the entry that the removal looks at.
    place: Vec<u8>,
}

impl TreeRemoval<'_> {
    /// Removes `name` in `folder` while the record holds it as it is
    /// now, and for a folder first what the record holds in it. Stops
    /// at the first entry on another device and leaves it, and the
    /// folders on the way to it.
    fn entry(&mut self, folder: &OwnedFd, name: &CStr, shown: &Path) -> io::Result<()> {
        let found = stat_at(folder, name)?;
        if found.st_dev != self.device {
            return Err(on_another_volume(shown));
        }
        if found.st_mode & libc::S_IFMT != libc::S_IFDIR {
            if !holds(self.record, &self.place, &found) {
                self.tally.left = true;
                return Ok(());
            }
            unlink_at(folder, name, 0).map_err(|error| super::cannot_remove(shown, error))?;
            self.tally.took = true;
            return Ok(());
        }
        let inner = open_dir_at(folder, name)?;
        // The folder that is open, not the one that was looked at: a
        // disk mounted at the name between the two calls is caught here.
        let opened = stat_of(&inner)?;
        if opened.st_dev != self.device {
            return Err(on_another_volume(shown));
        }
        if !self.record.holds(&Seen::folder(&self.place, &opened)) {
            self.tally.left = true;
            return Ok(());
        }
        for child in names_in(&inner)? {
            let mark = enter(&mut self.place, &child);
            let removed = self.entry(
                &inner,
                &child,
                &shown.join(OsStr::from_bytes(child.to_bytes())),
            );
            self.place.truncate(mark);
            match removed {
                // Gone in the meantime: nothing is left to remove.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                result => result?,
            }
        }
        match remove_empty_at(folder, name, &inner) {
            Ok(()) => self.tally.took = true,
            // An entry stays in it, or another item took its name.
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::ENOTEMPTY | libc::EEXIST | libc::ENOTDIR)
                ) =>
            {
                self.tally.left = true;
            }
            Err(error) => return Err(super::cannot_remove(shown, error)),
        }
        Ok(())
    }
}

/// Whether `record` holds the entry `found` of the place `place`, which is
/// no folder.
fn holds(record: &CopyRecord, place: &[u8], found: &libc::stat) -> bool {
    record.holds(&Seen::entry(place, found)) || record.holds(&Seen::with_names(place, found))
}

/// [`super::is_as_copied`].
pub(super) fn is_as_copied(path: &Path, record: &CopyRecord) -> io::Result<bool> {
    let (parent, name) = parent_and_name(path)?;
    Ok(holds(record, &[], &stat_at(&parent, &name)?))
}

/// The state of an entry as a copy reads it, at its place in the tree.
#[derive(Hash)]
struct Seen<'a> {
    place: &'a [u8],
    kind: libc::mode_t,
    node: u64,
    size: i64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl<'a> Seen<'a> {
    /// A file, a link, or a special file: a write, a change of its
    /// metadata, and a replacement by another node each change it.
    fn entry(place: &'a [u8], found: &libc::stat) -> Self {
        Self {
            place,
            kind: found.st_mode & libc::S_IFMT,
            node: found.st_ino,
            size: found.st_size,
            modified: (found.st_mtime, found.st_mtime_nsec),
            changed: (found.st_ctime, found.st_ctime_nsec),
        }
    }

    /// What a record notes of an entry that is no folder.
    fn noted(place: &'a [u8], found: &libc::stat) -> Self {
        if found.st_nlink > 1 {
            Self::with_names(place, found)
        } else {
            Self::entry(place, found)
        }
    }

    /// A file with more names than this one, with no change time: the
    /// removal of one name sets it for all of them.
    fn with_names(place: &'a [u8], found: &libc::stat) -> Self {
        Self {
            changed: (0, 0),
            ..Self::entry(place, found)
        }
    }

    /// A folder, by its node only: its size and its times change when
    /// an entry comes or goes, also by the removal itself.
    fn folder(place: &'a [u8], opened: &libc::stat) -> Self {
        Self {
            place,
            kind: opened.st_mode & libc::S_IFMT,
            node: opened.st_ino,
            size: 0,
            modified: (0, 0),
            changed: (0, 0),
        }
    }
}

/// Adds `name` to the place `place`, and returns the length to cut it
/// back to. A name holds no NUL, so the NUL between two names keeps
/// two places apart.
fn enter(place: &mut Vec<u8>, name: &CStr) -> usize {
    let mark = place.len();
    place.push(0);
    place.extend_from_slice(name.to_bytes());
    mark
}

/// The target of the link `name` in `folder`, as the bytes of its text.
fn read_link_at(folder: &OwnedFd, name: &CStr) -> io::Result<Vec<u8>> {
    // One byte more than the longest path: a target that fills the
    // buffer was cut.
    let mut target = vec![0u8; libc::PATH_MAX as usize + 1];
    // SAFETY: `folder` is an open descriptor, `name` ends with a NUL,
    // and `target` holds `target.len()` bytes that the call may write.
    let read = unsafe {
        libc::readlinkat(
            folder.as_raw_fd(),
            name.as_ptr(),
            target.as_mut_ptr().cast(),
            target.len(),
        )
    };
    let Ok(read) = usize::try_from(read) else {
        return Err(io::Error::last_os_error());
    };
    if read >= target.len() {
        return Err(io::Error::other("the target of the link is too long"));
    }
    target.truncate(read);
    Ok(target)
}

/// Copies the extended attributes of a file (Finder tags, where a
/// download came from) from one open file to the other, as the copy of
/// a file by macOS does.
#[cfg(target_os = "macos")]
fn copy_extended_attributes(source: &std::fs::File, target: &std::fs::File) -> io::Result<()> {
    // SAFETY: both descriptors stay open for the call, and `fcopyfile`
    // takes a null state.
    let copied = unsafe {
        libc::fcopyfile(
            source.as_raw_fd(),
            target.as_raw_fd(),
            std::ptr::null_mut(),
            libc::COPYFILE_XATTR,
        )
    };
    if copied == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// [`super::FolderOnOneVolume`]: the folders from the one that holds
/// the first folder made, or from the folder itself when none was made,
/// down to the folder. Each is open, with its name in the one before
/// it.
pub(super) struct Folder {
    levels: Vec<Level>,
}

struct Level {
    fd: OwnedFd,
    name: CString,
    state: LevelState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LevelState {
    /// The folder was there.
    Found,
    /// The folder was made, and is still at its name.
    Made,
    /// The folder was made and is gone again.
    Gone,
}

/// [`open_or_make`] with the device that counts as the volume of the
/// root given, for a test that has no second volume.
#[cfg(test)]
pub(super) fn open_or_make_on_device(
    root: &Path,
    relative: &Path,
    device: libc::dev_t,
) -> io::Result<Folder> {
    open_or_make_on(root, open_dir(root)?, Path::new(""), relative, device)
}

fn open_or_make_on(
    root: &Path,
    root_fd: OwnedFd,
    known: &Path,
    relative: &Path,
    device: libc::dev_t,
) -> io::Result<Folder> {
    let mut folder = Folder {
        levels: vec![Level {
            fd: root_fd,
            name: CString::default(),
            state: LevelState::Found,
        }],
    };
    let mut shown = root.to_path_buf();
    let must_be_there = known.components().map(|component| (component, false));
    let can_be_made = relative.components().map(|component| (component, true));
    for (component, may_make) in must_be_there.chain(can_be_made) {
        let step = match component {
            Component::Normal(name) => {
                shown.push(name);
                c_name(name)
                    .and_then(|name| folder.open_or_make_one(name, may_make, device, &shown))
            }
            Component::CurDir => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is no path inside a folder",
                    known.join(relative).display()
                ),
            )),
        };
        if let Err(error) = step {
            let _ = folder.remove_made();
            return Err(error);
        }
    }
    // The folders above the first one made are of no more use.
    let keep_from = folder
        .levels
        .iter()
        .position(|level| level.state == LevelState::Made)
        .map_or(folder.levels.len() - 1, |first| first - 1);
    folder.levels.drain(..keep_from);
    Ok(folder)
}

impl Folder {
    pub(super) fn open_or_make(root: &Path, known: &Path, relative: &Path) -> io::Result<Self> {
        let root_fd = open_dir(root)?;
        let device = device_of(&root_fd)?;
        open_or_make_on(root, root_fd, known, relative, device)
    }

    fn deepest(&self) -> &OwnedFd {
        &self
            .levels
            .last()
            .expect("a folder has one level at least")
            .fd
    }

    /// Opens the folder `name` in the deepest folder, or makes it when
    /// `may_make` says so, and checks that it is on `device`. A link is
    /// followed, as a path is: the scope of the path is the caller's to
    /// check.
    fn open_or_make_one(
        &mut self,
        name: CString,
        may_make: bool,
        device: libc::dev_t,
        shown: &Path,
    ) -> io::Result<()> {
        let parent = self.deepest();
        let (fd, made) = match open_dir_following(parent, &name) {
            Ok(fd) => (fd, false),
            Err(error) if may_make && error.kind() == io::ErrorKind::NotFound => {
                match mkdir_at(parent, &name) {
                    Ok(()) => match open_dir_at(parent, &name) {
                        Ok(fd) => (fd, true),
                        Err(error) => {
                            let _ = unlink_at(parent, &name, libc::AT_REMOVEDIR);
                            return Err(error);
                        }
                    },
                    // Made by another writer in the meantime.
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        (open_dir_following(parent, &name)?, false)
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        };
        // The folder that is open, not the one that was looked at: a
        // disk mounted at the name in between is caught here.
        if device_of(&fd)? != device {
            if made {
                // A disk mounted at the folder just made: it cannot
                // go while the disk is there.
                let _ = remove_empty_at(parent, &name, &fd);
            }
            return Err(on_another_volume(shown));
        }
        let state = if made {
            LevelState::Made
        } else {
            LevelState::Found
        };
        self.levels.push(Level { fd, name, state });
        Ok(())
    }

    /// Creates the file `name` in the folder, or empties the one
    /// there. A link at the name is not followed.
    pub(super) fn create_file(&self, name: &OsStr) -> io::Result<std::fs::File> {
        let name = entry_name(name)?;
        // SAFETY: the folder is an open descriptor and `name` a
        // NUL-terminated buffer, both alive for the call; `openat`
        // returns a new descriptor or -1.
        let fd = unsafe {
            libc::openat(
                self.deepest().as_raw_fd(),
                name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o666 as libc::c_uint,
            )
        };
        owned(fd).map(std::fs::File::from)
    }

    pub(super) fn remove_file(&self, name: &OsStr) -> io::Result<()> {
        unlink_at(self.deepest(), &entry_name(name)?, 0)
    }

    /// Removes the folders that were made, the deepest first, each
    /// while it is the folder that was made and is empty. A folder made
    /// that another writer removed counts as removed. The open
    /// descriptors stay: a folder that is gone takes no new file.
    pub(super) fn remove_made(&mut self) -> io::Result<()> {
        for index in (1..self.levels.len()).rev() {
            match self.levels[index].state {
                LevelState::Gone => continue,
                LevelState::Found => break,
                LevelState::Made => {}
            }
            let (above, level) = self.levels.split_at(index);
            let parent = &above[index - 1].fd;
            let at_the_name = match stat_at(parent, &level[0].name) {
                Ok(found) => found,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    self.levels[index].state = LevelState::Gone;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let made = stat_of(&level[0].fd)?;
            if (at_the_name.st_dev, at_the_name.st_ino) != (made.st_dev, made.st_ino) {
                // Another folder has the name now, or a disk is
                // mounted at it.
                return Err(io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    "the folder that was made is not at its name any more",
                ));
            }
            remove_empty_at(parent, &level[0].name, &level[0].fd)?;
            self.levels[index].state = LevelState::Gone;
        }
        Ok(())
    }
}

pub(super) fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a name holds a NUL byte"))
}

/// `name` as the name of one entry of a folder: no `/`, and not `.` or
/// `..`, which name no entry of it.
fn entry_name(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} names no entry of a folder", name.to_string_lossy()),
        ));
    }
    c_name(name)
}

pub(super) fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    let path = c_name(path.as_os_str())?;
    // SAFETY: `path` is a NUL-terminated buffer that lives for the
    // call; `open` reads it and returns a new descriptor or -1.
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    owned(fd)
}

/// Opens the folder `name` in `folder`. A link is not followed: a link
/// at the name is no folder of the tree.
pub(super) fn open_dir_at(folder: &OwnedFd, name: &CStr) -> io::Result<OwnedFd> {
    // SAFETY: `folder` is an open descriptor and `name` a NUL-terminated
    // buffer, both alive for the call; `openat` returns a new
    // descriptor or -1.
    let fd = unsafe {
        libc::openat(
            folder.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    owned(fd)
}

/// Opens the folder `name` in `folder`, through a link at the name.
fn open_dir_following(folder: &OwnedFd, name: &CStr) -> io::Result<OwnedFd> {
    // SAFETY: `folder` is an open descriptor and `name` a NUL-terminated
    // buffer, both alive for the call; `openat` returns a new
    // descriptor or -1.
    let fd = unsafe {
        libc::openat(
            folder.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    owned(fd)
}

/// Opens the file `name` in `folder` to read it. A link is not
/// followed, and a pipe that took the name does not hold the call.
fn open_file_at(folder: &OwnedFd, name: &CStr) -> io::Result<OwnedFd> {
    // SAFETY: `folder` is an open descriptor and `name` a NUL-terminated
    // buffer, both alive for the call; `openat` returns a new
    // descriptor or -1.
    let fd = unsafe {
        libc::openat(
            folder.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    owned(fd)
}

pub(super) fn mkdir_at(folder: &impl AsRawFd, name: &CStr) -> io::Result<()> {
    // SAFETY: `folder` is an open descriptor and `name` a NUL-terminated
    // buffer, both alive for the call.
    let rc = unsafe { libc::mkdirat(folder.as_raw_fd(), name.as_ptr(), 0o777) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a descriptor that the call just opened and that
    // nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(super) fn device_of(folder: &OwnedFd) -> io::Result<libc::dev_t> {
    stat_of(folder).map(|found| found.st_dev)
}

fn stat_of(open: &impl AsRawFd) -> io::Result<libc::stat> {
    let mut found = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `open` is an open descriptor, and `found` has room for
    // the `stat` that the call writes.
    let rc = unsafe { libc::fstat(open.as_raw_fd(), found.as_mut_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstat` returned 0, so it wrote the whole structure.
    Ok(unsafe { found.assume_init() })
}

pub(super) fn stat_at(folder: &impl AsRawFd, name: &CStr) -> io::Result<libc::stat> {
    let mut found = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `folder` is an open descriptor, `name` a NUL-terminated
    // buffer, and `found` has room for the `stat` that the call writes.
    let rc = unsafe {
        libc::fstatat(
            folder.as_raw_fd(),
            name.as_ptr(),
            found.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstatat` returned 0, so it wrote the whole structure.
    Ok(unsafe { found.assume_init() })
}

pub(super) fn unlink_at(folder: &impl AsRawFd, name: &CStr, flags: libc::c_int) -> io::Result<()> {
    // SAFETY: `folder` is an open descriptor and `name` a NUL-terminated
    // buffer, both alive for the call.
    let rc = unsafe { libc::unlinkat(folder.as_raw_fd(), name.as_ptr(), flags) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// [`super::remove_empty_folder`] for the folder `name` in `parent`, which
/// is open as `folder`. Only a folder that this process made right before
/// and cannot open goes with [`unlink_at`] alone.
pub(super) fn remove_empty_at(
    parent: &impl AsRawFd,
    name: &CStr,
    folder: &OwnedFd,
) -> io::Result<()> {
    if cfg!(target_os = "macos") && !names_in(folder)?.is_empty() {
        return Err(io::Error::from_raw_os_error(libc::ENOTEMPTY));
    }
    unlink_at(parent, name, libc::AT_REMOVEDIR)
}

/// The names in `folder`, without `.` and `..`.
pub(super) fn names_in(folder: &OwnedFd) -> io::Result<Vec<CString>> {
    // `fdopendir` owns the descriptor that it gets, and `closedir`
    // closes it: it gets a copy.
    // SAFETY: `folder` is an open descriptor; `fcntl` returns a new
    // one or -1.
    let copy = owned(unsafe { libc::fcntl(folder.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) })?;
    // SAFETY: `copy` is an open descriptor of a folder. On success the
    // stream owns it, so it is released from `OwnedFd` first.
    let raw = std::os::fd::IntoRawFd::into_raw_fd(copy);
    let stream = unsafe { libc::fdopendir(raw) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: the stream was not made, so `raw` is still ours.
        unsafe { libc::close(raw) };
        return Err(error);
    }
    // The copy shares its place in the listing with `folder`, which an
    // earlier listing left at the end.
    // SAFETY: `stream` is an open directory stream.
    unsafe { libc::rewinddir(stream) };
    let mut names = Vec::new();
    let result = loop {
        // SAFETY: `errno` of this thread; `readdir` sets it only on an
        // error, so it is cleared first to tell the end from an error.
        unsafe { *errno() = 0 };
        // SAFETY: `stream` is an open directory stream.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            // SAFETY: `errno` of this thread.
            let code = unsafe { *errno() };
            break if code == 0 {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(code))
            };
        }
        // SAFETY: `readdir` returned an entry whose name is a
        // NUL-terminated string that lives until the next call. The
        // entry can be shorter than `dirent`, so the name is reached by
        // its address and never through a reference to the whole array.
        let name = unsafe { CStr::from_ptr(std::ptr::addr_of!((*entry).d_name).cast()) };
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            names.push(name.to_owned());
        }
    };
    // SAFETY: `stream` is open, and it is closed here once.
    unsafe { libc::closedir(stream) };
    result.map(|()| names)
}

#[cfg(target_os = "macos")]
fn errno() -> *mut libc::c_int {
    // SAFETY: returns the address of the `errno` of this thread.
    unsafe { libc::__error() }
}

#[cfg(target_os = "linux")]
fn errno() -> *mut libc::c_int {
    // SAFETY: returns the address of the `errno` of this thread.
    unsafe { libc::__errno_location() }
}
