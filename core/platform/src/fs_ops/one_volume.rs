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

use super::on_another_volume;

/// [`super::remove_on_one_volume`].
pub(super) fn remove(path: &Path) -> io::Result<()> {
    let (parent, name) = parent_and_name(path)?;
    let device = device_of(&parent)?;
    remove_entry(&parent, &name, device, path)
}

/// [`remove`] with the device that counts as the volume of the tree
/// given, for a test that has no second volume.
#[cfg(test)]
pub(super) fn remove_on_device(path: &Path, device: libc::dev_t) -> io::Result<()> {
    let (parent, name) = parent_and_name(path)?;
    remove_entry(&parent, &name, device, path)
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
    unlink_at(folder, name, libc::AT_REMOVEDIR)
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
    made: bool,
}

/// [`open_or_make`] with the device that counts as the volume of the
/// root given, for a test that has no second volume.
#[cfg(test)]
pub(super) fn open_or_make_on_device(
    root: &Path,
    relative: &Path,
    device: libc::dev_t,
) -> io::Result<Folder> {
    open_or_make_on(root, open_dir(root)?, relative, device)
}

fn open_or_make_on(
    root: &Path,
    root_fd: OwnedFd,
    relative: &Path,
    device: libc::dev_t,
) -> io::Result<Folder> {
    let mut folder = Folder {
        levels: vec![Level {
            fd: root_fd,
            name: CString::default(),
            made: false,
        }],
    };
    let mut shown = root.to_path_buf();
    for component in relative.components() {
        let step = match component {
            Component::Normal(name) => {
                shown.push(name);
                c_name(name).and_then(|name| folder.open_or_make_one(name, device, &shown))
            }
            Component::CurDir => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is no path inside a folder", relative.display()),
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
        .position(|level| level.made)
        .map_or(folder.levels.len() - 1, |first| first - 1);
    folder.levels.drain(..keep_from);
    Ok(folder)
}

impl Folder {
    pub(super) fn open_or_make(root: &Path, relative: &Path) -> io::Result<Self> {
        let root_fd = open_dir(root)?;
        let device = device_of(&root_fd)?;
        open_or_make_on(root, root_fd, relative, device)
    }

    fn deepest(&self) -> &OwnedFd {
        &self
            .levels
            .last()
            .expect("a folder has one level at least")
            .fd
    }

    /// Opens the folder `name` in the deepest folder, or makes it, and
    /// checks that it is on `device`. A link is followed, as a path
    /// is: the scope of the path is the caller's to check.
    fn open_or_make_one(
        &mut self,
        name: CString,
        device: libc::dev_t,
        shown: &Path,
    ) -> io::Result<()> {
        let parent = self.deepest();
        let (fd, made) = match open_dir_following(parent, &name) {
            Ok(fd) => (fd, false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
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
                let _ = unlink_at(parent, &name, libc::AT_REMOVEDIR);
            }
            return Err(on_another_volume(shown));
        }
        self.levels.push(Level { fd, name, made });
        Ok(())
    }

    pub(super) fn create_file(&self, name: &OsStr) -> io::Result<std::fs::File> {
        let name = c_name(name)?;
        // SAFETY: the folder is an open descriptor and `name` a
        // NUL-terminated buffer, both alive for the call; `openat`
        // returns a new descriptor or -1.
        let fd = unsafe {
            libc::openat(
                self.deepest().as_raw_fd(),
                name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
                0o666 as libc::c_uint,
            )
        };
        owned(fd).map(std::fs::File::from)
    }

    pub(super) fn remove_file(&self, name: &OsStr) -> io::Result<()> {
        unlink_at(self.deepest(), &c_name(name)?, 0)
    }

    /// Removes the folders that were made, the deepest first, each
    /// while it is the folder that was made and is empty. The open
    /// descriptors stay: a folder that is gone takes no new file.
    pub(super) fn remove_made(&mut self) -> io::Result<()> {
        for index in (1..self.levels.len()).rev() {
            if !self.levels[index].made {
                break;
            }
            let (above, level) = self.levels.split_at(index);
            let parent = &above[index - 1].fd;
            let at_the_name = stat_at(parent, &level[0].name)?;
            let made = stat_of(&level[0].fd)?;
            if (at_the_name.st_dev, at_the_name.st_ino) != (made.st_dev, made.st_ino) {
                // Another folder has the name now, or a disk is
                // mounted at it.
                return Err(io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    "the folder that was made is not at its name any more",
                ));
            }
            unlink_at(parent, &level[0].name, libc::AT_REMOVEDIR)?;
            self.levels[index].made = false;
        }
        Ok(())
    }
}

pub(super) fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a name holds a NUL byte"))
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

fn mkdir_at(folder: &OwnedFd, name: &CStr) -> io::Result<()> {
    // SAFETY: `folder` is an open descriptor and `name` a NUL-terminated
    // buffer, both alive for the call.
    let rc = unsafe { libc::mkdirat(folder.as_raw_fd(), name.as_ptr(), 0o777) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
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

fn stat_of(open: &OwnedFd) -> io::Result<libc::stat> {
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

fn stat_at(folder: &OwnedFd, name: &CStr) -> io::Result<libc::stat> {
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

pub(super) fn unlink_at(folder: &OwnedFd, name: &CStr, flags: libc::c_int) -> io::Result<()> {
    // SAFETY: `folder` is an open descriptor and `name` a NUL-terminated
    // buffer, both alive for the call.
    let rc = unsafe { libc::unlinkat(folder.as_raw_fd(), name.as_ptr(), flags) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The names in `folder`, without `.` and `..`.
fn names_in(folder: &OwnedFd) -> io::Result<Vec<CString>> {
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
        // NUL-terminated string that lives until the next call.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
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
