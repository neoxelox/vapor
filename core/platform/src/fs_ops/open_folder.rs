//! Steps in a folder that is held open.

use std::collections::BTreeSet;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// A folder that is held open, to act on what is under it. A path that is
/// looked at and then used can name another folder at the second call: a
/// disk left its mount point and another one took it, or the user put a
/// folder in the place of another. What is done here is done in the folder
/// that was opened, or it finds nothing.
///
/// Each name is a path below the folder with no `..` in it. A link on the
/// way is followed, as in every path.
///
/// A disk with an open folder cannot be ejected, so a caller holds the
/// folder for one step and no longer. On Windows the folder is reached by
/// its path, and the time between two calls stays open there.
pub struct OpenFolder(imp::Folder);

/// The folders that a row of looks in one open folder asked the server for.
/// Each is asked one time, so a row is short: what another device does after
/// the question may not show.
#[derive(Debug, Default)]
pub struct Asked(BTreeSet<PathBuf>);

impl OpenFolder {
    pub fn open(path: &Path) -> io::Result<Self> {
        imp::Folder::open(path).map(Self)
    }

    /// Opens the file `name` to read it.
    pub fn open_file(&self, name: &Path) -> io::Result<std::fs::File> {
        self.0.open_file(below(name)?)
    }

    /// Makes the file `name`, which nothing may have as its name, and
    /// opens it to read and write.
    pub fn make_file(&self, name: &Path) -> io::Result<std::fs::File> {
        self.0.make_file(below(name)?)
    }

    /// Opens what has the name `name` to read it, a file or a folder, and
    /// says what it is, or that nothing is there. A link is not followed: it
    /// is an error.
    ///
    /// On a network share the system answers a look from its memory for a
    /// while, also that a name is not there: a `stat` was up to 58.7 seconds
    /// old on NFS and up to 30 seconds on SMB. This asks the server. When a
    /// file was there and the system remembered none, it found the file 48 of
    /// 48 times on each. On SMB it can still show a file that is gone, or
    /// that another one replaced: 15 of 48 times for a file that is gone. So
    /// it says for sure that a name is free, and [`Self::look_at_file`] says
    /// which file has it.
    ///
    /// Each folder on the way is asked for too, unless it is one of `asked`:
    /// the system can remember a folder that has another name by now.
    pub fn look_at(
        &self,
        name: &Path,
        asked: &mut Asked,
    ) -> io::Result<(std::fs::File, std::fs::Metadata)> {
        let is_shared = self.ask_the_way_to(below(name)?, asked)?;
        #[cfg(any(test, feature = "copy-hook"))]
        super::a_share::the_server_is_asked_for(name);
        self.0.look_at(name, is_shared, false)
    }

    /// Opens the file that has the name `name` at this moment. A look that
    /// decides what is replaced needs this one.
    ///
    /// macOS keeps the handle of a file on SMB for a while after its close,
    /// and an open to read gets it back, also when a program on the server
    /// renamed that file and put another one at the name: it showed the old
    /// file up to 59 of 60 times. An open with a shared lock cannot use that
    /// handle. It was right 60 of 60 times in each case, also for a file that
    /// this account may only read, and it changed nothing on the server. For
    /// the time that the file is open, other devices cannot write into it, so
    /// the caller holds it for the look and no longer. The error is
    /// [`io::ErrorKind::WouldBlock`] when another device has it open to
    /// write.
    ///
    /// NFS needs no lock: the open of [`Self::look_at`] was right 60 of 60
    /// times in each case.
    pub fn look_at_file(&self, name: &Path) -> io::Result<(std::fs::File, std::fs::Metadata)> {
        let is_shared = self.ask_the_way_to(below(name)?, &mut Asked::default())?;
        #[cfg(any(test, feature = "copy-hook"))]
        super::a_share::the_server_is_asked_for(name);
        self.0.look_at(name, is_shared, true)
    }

    /// The size and the modification time that the folder of the file `name`
    /// lists for it. It opens no file, so it says which version the server
    /// has while another device keeps the file open to write: right 30 of 30
    /// times on SMB, for an edit and for another file at the name. It reads
    /// the whole folder. The error is [`io::ErrorKind::NotFound`] when the
    /// folder lists no file with the name.
    pub fn listed(&self, name: &Path) -> io::Result<(u64, SystemTime)> {
        self.0.listed(below(name)?)
    }

    /// Asks for each folder on the way to `name`, the top one first, and says
    /// whether they are on a share.
    fn ask_the_way_to(&self, name: &Path, asked: &mut Asked) -> io::Result<bool> {
        let mut on_the_way: Vec<&Path> = name.ancestors().skip(1).collect();
        on_the_way.reverse();
        for folder in on_the_way {
            if asked.0.contains(folder) {
                continue;
            }
            match self.forget_what_is_in(folder) {
                Ok(true) => {
                    asked.0.insert(folder.to_path_buf());
                }
                Ok(false) => return Ok(false),
                // This user may not list it. The open of the name asks.
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {}
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }

    /// Whether another device can change the folder with no word to this
    /// one, and then the memory of the system for the names in it is out of
    /// date from here on. An empty name is the open folder itself.
    pub fn forget_what_is_in(&self, name: &Path) -> io::Result<bool> {
        #[cfg(any(test, feature = "copy-hook"))]
        super::a_share::a_folder_is_asked_for()?;
        self.0.forget_what_is_in(folder_name(name)?)
    }

    /// What the folder `name` is at this moment, or the open folder itself
    /// for an empty name, as the server has it.
    pub fn look_at_folder(&self, name: &Path) -> io::Result<std::fs::Metadata> {
        let name = folder_name(name)?;
        self.0.forget_what_is_in(name)?;
        self.0.look_at_folder(name)
    }

    /// [`super::is_on_a_shared_volume`] for the folder.
    pub fn is_on_a_shared_volume(&self) -> bool {
        self.0.is_on_a_shared_volume()
    }

    /// Whether anything has the name `name`, a link included.
    pub fn holds(&self, name: &Path) -> io::Result<bool> {
        self.0.holds(below(name)?)
    }

    pub fn is_folder(&self, name: &Path) -> bool {
        self.0.is_folder(name)
    }

    /// Makes the folder `name`, which nothing may have as its name.
    pub fn make_folder(&self, name: &Path) -> io::Result<()> {
        self.0.make_folder(below(name)?)
    }

    /// Makes the folder `name` and each one that is missing on the way to
    /// it, and never the open folder itself.
    pub fn make_folders(&self, name: &Path) -> io::Result<()> {
        if name.as_os_str().is_empty() {
            return Ok(());
        }
        let made = match self.make_folder(name) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.make_folders(name.parent().unwrap_or(Path::new("")))?;
                self.make_folder(name)
            }
            made => made,
        };
        match made {
            Err(_) if self.is_folder(name) => Ok(()),
            made => made,
        }
    }

    /// Gives `from` the name `to`, and replaces a file that has it.
    pub fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.0.rename(below(from)?, below(to)?)
    }

    /// Gives what is at the path `from`, in any folder, the name `to` in this
    /// one, and replaces a file that has it.
    pub fn take_in(&self, from: &Path, to: &Path) -> io::Result<()> {
        // An absolute path does not start from the open folder.
        self.0.rename(&std::path::absolute(from)?, below(to)?)
    }

    /// [`super::atomic_noclobber_rename_on_a_worker`] of two names in the
    /// folder.
    pub fn rename_to_a_free_name(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (below(from)?, below(to)?);
        super::goes_not_into_itself(from, to)?;
        self.0.rename_to_a_free_name(from, to)
    }

    pub fn remove_file(&self, name: &Path) -> io::Result<()> {
        self.0.remove_file(below(name)?)
    }

    /// Removes the folder `name`, which must be empty.
    pub fn remove_folder(&self, name: &Path) -> io::Result<()> {
        self.0.remove_folder(below(name)?)
    }
}

/// How long a rename on a card waits for another one into the same folder.
/// The steps in an open folder run on workers.
const LONGEST_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// `name`, or the open folder itself for an empty one.
fn folder_name(name: &Path) -> io::Result<&Path> {
    if name.as_os_str().is_empty() {
        return Ok(Path::new("."));
    }
    below(name)
}

/// `name`, when it is a path below a folder. An absolute path would leave
/// the open folder, and so can one with a `..` in it.
fn below(name: &Path) -> io::Result<&Path> {
    let mut parts = name.components().peekable();
    if parts.peek().is_some() && parts.all(|part| matches!(part, Component::Normal(_))) {
        return Ok(name);
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{} is no path below a folder", name.display()),
    ))
}

/// A listing that carries the size and the time of each entry.
#[cfg(target_os = "macos")]
mod listing {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::time::{Duration, SystemTime};

    /// The part of `buffer` that begins at `at`, as an array.
    fn part<const N: usize>(buffer: &[u8], at: usize) -> io::Result<[u8; N]> {
        buffer
            .get(at..)
            .and_then(|rest| rest.first_chunk::<N>())
            .copied()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "a listing that is cut"))
    }

    #[allow(unsafe_code)]
    pub(super) fn version_in(folder: &File, name: &OsStr) -> io::Result<(u64, SystemTime)> {
        const COMMON: libc::attrgroup_t =
            libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_NAME | libc::ATTR_CMN_MODTIME;
        let mut asked = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: COMMON,
            volattr: 0,
            dirattr: 0,
            fileattr: libc::ATTR_FILE_DATALENGTH,
            forkattr: 0,
        };
        let mut buffer = vec![0_u8; 64 * 1024];
        loop {
            // SAFETY: `folder` is an open folder, `asked` is a whole
            // attribute list, and the call writes at most `buffer.len()`
            // bytes into `buffer`. All three live for the duration of the
            // call.
            let count = unsafe {
                libc::getattrlistbulk(
                    folder.as_raw_fd(),
                    std::ptr::from_mut(&mut asked).cast(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    0,
                )
            };
            if count < 0 {
                return Err(io::Error::last_os_error());
            }
            if count == 0 {
                return Err(io::ErrorKind::NotFound.into());
            }
            // Each entry is its length, the attributes that it has, and then
            // these: where the name is, the time, and for a file the size.
            let mut entry = 0;
            for _ in 0..count {
                const RETURNED: usize = 4;
                const NAME: usize = RETURNED + size_of::<libc::attribute_set_t>();
                const TIME: usize = NAME + size_of::<libc::attrreference_t>();
                const SIZE: usize = TIME + size_of::<libc::timespec>();
                let length = u32::from_ne_bytes(part(&buffer, entry)?) as usize;
                let has = |group: usize| -> io::Result<u32> {
                    part(&buffer, entry + RETURNED + 4 * group).map(u32::from_ne_bytes)
                };
                let name_at = i32::from_ne_bytes(part(&buffer, entry + NAME)?);
                // With the NUL byte.
                let name_length = u32::from_ne_bytes(part(&buffer, entry + NAME + 4)?) as usize;
                let there = (entry + NAME)
                    .checked_add_signed(name_at as isize)
                    .and_then(|from| buffer.get(from..from + name_length.saturating_sub(1)));
                if there == Some(name.as_bytes())
                    && has(0)? & COMMON == COMMON
                    && has(3)? & libc::ATTR_FILE_DATALENGTH != 0
                {
                    let seconds = i64::from_ne_bytes(part(&buffer, entry + TIME)?);
                    let nanos = i64::from_ne_bytes(part(&buffer, entry + TIME + 8)?);
                    let size = i64::from_ne_bytes(part(&buffer, entry + SIZE)?);
                    let since = Duration::from_secs(seconds.unsigned_abs());
                    let at = if seconds < 0 {
                        SystemTime::UNIX_EPOCH - since
                    } else {
                        SystemTime::UNIX_EPOCH + since
                    };
                    let nanos = Duration::from_nanos(nanos.unsigned_abs());
                    return Ok((size.unsigned_abs(), at + nanos));
                }
                entry += length.max(1);
            }
        }
    }
}

#[cfg(unix)]
mod imp {
    use std::hash::{BuildHasher, Hasher, RandomState};
    use std::io;
    use std::os::fd::{AsFd, OwnedFd};
    use std::path::Path;
    use std::time::SystemTime;

    use super::super::one_volume::{c_name, mkdir_at, open_dir, stat_at, unlink_at};
    use super::super::{at, rename_to_a_free_name_at};

    pub(super) struct Folder(OwnedFd);

    impl Folder {
        pub(super) fn open(path: &Path) -> io::Result<Self> {
            open_dir(path).map(Self)
        }

        pub(super) fn base(&self) -> at::Base<'_> {
            self.0.as_fd()
        }

        /// A pipe under the name does not hold the call.
        pub(super) fn open_file(&self, name: &Path) -> io::Result<std::fs::File> {
            at::open(self.base(), name, libc::O_RDONLY | libc::O_NONBLOCK)
        }

        pub(super) fn make_file(&self, name: &Path) -> io::Result<std::fs::File> {
            at::open(
                self.base(),
                name,
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
            )
        }

        /// The question for a name that nothing has makes the client ask for
        /// the folder again, and with it for each name in it. The flush asks
        /// for the time of the folder.
        pub(super) fn forget_what_is_in(&self, name: &Path) -> io::Result<bool> {
            let flags = libc::O_RDONLY | libc::O_DIRECTORY;
            let folder = at::open(self.base(), name, flags)?;
            if !super::super::is_on_a_shared_volume(&folder) {
                return Ok(false);
            }
            let nothing = format!(
                "{}none-{:016x}",
                vapor_shared::constants::provider::TEMP_FILE_PREFIX,
                RandomState::new().build_hasher().finish()
            );
            match stat_at(&folder, &c_name(nothing.as_ref())?) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => at::flush(&folder)?,
            }
            Ok(true)
        }

        pub(super) fn look_at(
            &self,
            name: &Path,
            is_shared: bool,
            which_file: bool,
        ) -> io::Result<(std::fs::File, std::fs::Metadata)> {
            #[cfg(target_os = "macos")]
            let lock = if is_shared && which_file && self.is_on_smb(name)? {
                libc::O_SHLOCK
            } else {
                0
            };
            #[cfg(not(target_os = "macos"))]
            let lock = {
                let _ = which_file;
                0
            };
            let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
            let mut has_no_lock = false;
            let file = match at::open(self.base(), name, flags | lock) {
                Err(error)
                    if lock != 0
                        && [libc::ENOTSUP, libc::EOPNOTSUPP, libc::EISDIR]
                            .map(Some)
                            .contains(&error.raw_os_error()) =>
                {
                    has_no_lock = true;
                    at::open(self.base(), name, flags)?
                }
                file => file?,
            };
            if is_shared {
                at::flush(&file)?;
            }
            let metadata = file.metadata()?;
            // A folder takes no lock. A server that knows none gives no
            // proof, so the listing has to show the same version.
            if has_no_lock
                && metadata.is_file()
                && (metadata.len(), metadata.modified()?) != self.listed(name)?
            {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            Ok((file, metadata))
        }

        pub(super) fn is_on_a_shared_volume(&self) -> bool {
            self.0.try_clone().map_or(true, |folder| {
                super::super::is_on_a_shared_volume(&folder.into())
            })
        }

        /// Whether the folder that holds `name` is on SMB.
        #[cfg(target_os = "macos")]
        fn is_on_smb(&self, name: &Path) -> io::Result<bool> {
            let folder = super::folder_name(name.parent().unwrap_or(Path::new("")))?;
            at::open(self.base(), folder, libc::O_RDONLY | libc::O_DIRECTORY)
                .map(|folder| super::super::is_on_smb(&folder))
        }

        pub(super) fn look_at_folder(&self, name: &Path) -> io::Result<std::fs::Metadata> {
            at::open(self.base(), name, libc::O_RDONLY | libc::O_DIRECTORY)?.metadata()
        }

        #[cfg(target_os = "macos")]
        pub(super) fn listed(&self, name: &Path) -> io::Result<(u64, SystemTime)> {
            let folder = super::folder_name(name.parent().unwrap_or(Path::new("")))?;
            let folder = at::open(self.base(), folder, libc::O_RDONLY | libc::O_DIRECTORY)?;
            super::listing::version_in(&folder, name.file_name().unwrap_or_default())
        }

        /// Only a look on macOS can be refused, so nothing asks for this.
        #[cfg(not(target_os = "macos"))]
        pub(super) fn listed(&self, name: &Path) -> io::Result<(u64, SystemTime)> {
            let metadata = at::open(self.base(), name, libc::O_RDONLY)?.metadata()?;
            Ok((metadata.len(), metadata.modified()?))
        }

        pub(super) fn holds(&self, name: &Path) -> io::Result<bool> {
            match stat_at(&self.0, &c_name(name.as_os_str())?) {
                Ok(_) => Ok(true),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error),
            }
        }

        /// A link to a folder counts, as it does on the way of each path.
        pub(super) fn is_folder(&self, name: &Path) -> bool {
            at::open(self.base(), name, libc::O_RDONLY | libc::O_DIRECTORY).is_ok()
        }

        pub(super) fn make_folder(&self, name: &Path) -> io::Result<()> {
            mkdir_at(&self.0, &c_name(name.as_os_str())?)
        }

        pub(super) fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            at::rename(self.base(), from, to)
        }

        pub(super) fn rename_to_a_free_name(&self, from: &Path, to: &Path) -> io::Result<()> {
            rename_to_a_free_name_at(self.base(), from, to, super::LONGEST_WAIT)
        }

        pub(super) fn remove_file(&self, name: &Path) -> io::Result<()> {
            unlink_at(&self.0, &c_name(name.as_os_str())?, 0)
        }

        /// macOS takes a folder that holds nothing but `._` files for an
        /// empty one, and removes it with these files, whatever is in them.
        /// So the folder is listed right before.
        pub(super) fn remove_folder(&self, name: &Path) -> io::Result<()> {
            #[cfg(target_os = "macos")]
            {
                let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
                let folder = OwnedFd::from(at::open(self.base(), name, flags)?);
                if !super::super::one_volume::names_in(&folder)?.is_empty() {
                    return Err(io::Error::from_raw_os_error(libc::ENOTEMPTY));
                }
            }
            unlink_at(&self.0, &c_name(name.as_os_str())?, libc::AT_REMOVEDIR)
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::io;
    use std::path::{Path, PathBuf};

    pub(super) struct Folder(PathBuf);

    impl Folder {
        pub(super) fn open(path: &Path) -> io::Result<Self> {
            if !std::fs::metadata(path)?.is_dir() {
                return Err(io::Error::from(io::ErrorKind::NotADirectory));
            }
            Ok(Self(path.to_path_buf()))
        }

        pub(super) fn open_file(&self, name: &Path) -> io::Result<std::fs::File> {
            std::fs::File::open(self.0.join(name))
        }

        pub(super) fn make_file(&self, name: &Path) -> io::Result<std::fs::File> {
            let path = self.0.join(name);
            std::fs::File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|error| {
                    // What Windows says when a folder has the name.
                    let is_taken = error.kind() == io::ErrorKind::PermissionDenied
                        && std::fs::symlink_metadata(&path).is_ok();
                    if is_taken {
                        io::ErrorKind::AlreadyExists.into()
                    } else {
                        error
                    }
                })
        }

        pub(super) fn look_at(
            &self,
            name: &Path,
            _is_shared: bool,
            _which_file: bool,
        ) -> io::Result<(std::fs::File, std::fs::Metadata)> {
            let path = self.0.join(name);
            if std::fs::symlink_metadata(&path)?.is_symlink() {
                return Err(io::Error::other("the name is a link"));
            }
            let file = std::fs::File::open(path)?;
            let metadata = file.metadata()?;
            Ok((file, metadata))
        }

        /// No Vapor runs there yet, so no look asks a share on Windows.
        pub(super) fn is_on_a_shared_volume(&self) -> bool {
            false
        }

        /// A share answers a Windows device from its memory too. No Vapor
        /// runs there yet.
        pub(super) fn forget_what_is_in(&self, name: &Path) -> io::Result<bool> {
            std::fs::metadata(self.0.join(name)).map(|_| false)
        }

        pub(super) fn look_at_folder(&self, name: &Path) -> io::Result<std::fs::Metadata> {
            std::fs::metadata(self.0.join(name))
        }

        /// Only a look on macOS can be refused, so nothing asks for this.
        pub(super) fn listed(&self, name: &Path) -> io::Result<(u64, std::time::SystemTime)> {
            let metadata = std::fs::metadata(self.0.join(name))?;
            Ok((metadata.len(), metadata.modified()?))
        }

        pub(super) fn holds(&self, name: &Path) -> io::Result<bool> {
            match std::fs::symlink_metadata(self.0.join(name)) {
                Ok(_) => Ok(true),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error),
            }
        }

        pub(super) fn is_folder(&self, name: &Path) -> bool {
            self.0.join(name).is_dir()
        }

        pub(super) fn make_folder(&self, name: &Path) -> io::Result<()> {
            std::fs::create_dir(self.0.join(name))
        }

        pub(super) fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            std::fs::rename(self.0.join(from), self.0.join(to))
        }

        pub(super) fn rename_to_a_free_name(&self, from: &Path, to: &Path) -> io::Result<()> {
            super::super::rename_within(&self.0.join(from), &self.0.join(to), super::LONGEST_WAIT)
        }

        pub(super) fn remove_file(&self, name: &Path) -> io::Result<()> {
            std::fs::remove_file(self.0.join(name))
        }

        pub(super) fn remove_folder(&self, name: &Path) -> io::Result<()> {
            std::fs::remove_dir(self.0.join(name))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn folder_with(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let folder = temp.path().join("root");
        fs::create_dir(&folder).expect("folder");
        for (name, content) in files {
            let path = folder.join(name);
            fs::create_dir_all(path.parent().expect("a parent")).expect("folder");
            fs::write(path, content).expect("file");
        }
        (temp, folder)
    }

    #[test]
    fn a_folder_goes_only_when_it_is_empty() {
        let (_temp, root) = folder_with(&[("sub/._notes.txt", "of the user")]);
        let open = OpenFolder::open(&root).expect("open");
        let error = open
            .remove_folder(Path::new("sub"))
            .expect_err("a file is in it");
        assert_eq!(error.kind(), io::ErrorKind::DirectoryNotEmpty);
        let file = root.join("sub/._notes.txt");
        assert_eq!(fs::read_to_string(&file).expect("file"), "of the user");

        fs::remove_file(&file).expect("the file goes");
        open.remove_folder(Path::new("sub")).expect("empty");
        assert!(!root.join("sub").exists());
    }

    #[cfg(unix)]
    type Step = fn(&OpenFolder) -> io::Result<()>;

    /// Another folder takes the path after the open. Each step acts in the
    /// folder that was opened, and the other one keeps each file.
    #[cfg(unix)]
    #[test]
    fn a_step_acts_in_the_folder_that_was_opened() {
        let cases: [(&str, Step, &[&str]); 6] = [
            (
                "new folders",
                |open| {
                    open.make_folders(Path::new("new/deep"))?;
                    // One that is there is no error, and a file is one.
                    open.make_folders(Path::new("new/deep"))?;
                    let error = open
                        .make_folders(Path::new("sub/a.txt"))
                        .expect_err("a file");
                    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
                    Ok(())
                },
                &["empty", "new/deep", "sub", "sub/a.txt"],
            ),
            (
                "a rename to a free name",
                |open| open.rename_to_a_free_name(Path::new("sub/a.txt"), Path::new("b.txt")),
                &["b.txt", "empty", "sub"],
            ),
            (
                "a rename",
                |open| open.rename(Path::new("sub/a.txt"), Path::new("b.txt")),
                &["b.txt", "empty", "sub"],
            ),
            (
                "a removal",
                |open| open.remove_file(Path::new("sub/a.txt")),
                &["empty", "sub"],
            ),
            (
                "the removal of a folder",
                |open| open.remove_folder(Path::new("empty")),
                &["sub", "sub/a.txt"],
            ),
            (
                "a read",
                |open| {
                    let text = io::read_to_string(open.open_file(Path::new("sub/a.txt"))?)?;
                    assert_eq!(text, "opened");
                    Ok(())
                },
                &["empty", "sub", "sub/a.txt"],
            ),
        ];
        let names_in = |folder: &Path| {
            let mut names = Vec::new();
            for name in ["b.txt", "empty", "new/deep", "sub", "sub/a.txt"] {
                if fs::symlink_metadata(folder.join(name)).is_ok() {
                    names.push(name);
                }
            }
            names
        };
        for (case, step, left) in cases {
            let (temp, root) = folder_with(&[("sub/a.txt", "opened")]);
            fs::create_dir(root.join("empty")).expect("folder");
            let open = OpenFolder::open(&root).expect("open");
            let away = temp.path().join("away");
            fs::rename(&root, &away).expect("the folder leaves");
            fs::create_dir_all(root.join("sub")).expect("another folder");
            fs::create_dir(root.join("empty")).expect("another folder");
            fs::write(root.join("sub/a.txt"), "another").expect("another file");

            step(&open).unwrap_or_else(|error| panic!("{case}: {error}"));

            assert_eq!(names_in(&away), left, "{case}");
            assert_eq!(names_in(&root), ["empty", "sub", "sub/a.txt"], "{case}");
            assert_eq!(
                fs::read_to_string(root.join("sub/a.txt")).expect("the other file"),
                "another",
                "{case}"
            );
        }
    }

    /// Another folder takes the path after the open, and a file in it has the
    /// name.
    #[cfg(unix)]
    #[test]
    fn an_item_of_another_folder_goes_into_the_folder_that_was_opened() {
        let (temp, root) = folder_with(&[]);
        let from = temp.path().join("restored.txt");
        fs::write(&from, "restored").expect("a file");
        let open = OpenFolder::open(&root).expect("open");
        let away = temp.path().join("away");
        fs::rename(&root, &away).expect("the folder leaves");
        fs::create_dir(&root).expect("another folder");
        fs::write(root.join("a.txt"), "another").expect("another file");

        open.take_in(&from, Path::new("a.txt")).expect("a rename");

        let text = |file: PathBuf| fs::read_to_string(file).expect("a file");
        assert_eq!(text(away.join("a.txt")), "restored");
        assert_eq!(text(root.join("a.txt")), "another");
        assert!(!from.exists());
    }

    #[test]
    fn a_rename_to_a_free_name_replaces_nothing() {
        let (_temp, root) = folder_with(&[("a.txt", "a"), ("b.txt", "b"), ("one/x", "x")]);
        fs::create_dir(root.join("two")).expect("folder");
        let open = OpenFolder::open(&root).expect("open");
        for (from, to) in [("a.txt", "b.txt"), ("one", "two"), ("a.txt", "two")] {
            let error = open
                .rename_to_a_free_name(Path::new(from), Path::new(to))
                .expect_err("the name is taken");
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{from} to {to}");
        }
        assert_eq!(
            open.rename_to_a_free_name(Path::new("one"), Path::new("one/x/y"))
                .expect_err("a folder goes not into itself")
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(fs::read_to_string(root.join("a.txt")).expect("a"), "a");
        assert_eq!(fs::read_to_string(root.join("b.txt")).expect("b"), "b");
        open.rename_to_a_free_name(Path::new("one"), Path::new("three"))
            .expect("a free name");
        assert!(open.holds(Path::new("three/x")).expect("look"));
        assert!(!open.holds(Path::new("one")).expect("look"));
    }

    #[test]
    fn a_file_is_made_under_a_free_name_only() {
        let (_temp, root) = folder_with(&[("a.txt", "a")]);
        fs::create_dir(root.join("sub")).expect("folder");
        let open = OpenFolder::open(&root).expect("open");
        for name in ["a.txt", "sub"] {
            let error = open.make_file(Path::new(name)).expect_err("a taken name");
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{name}");
        }
        let mut made = open.make_file(Path::new("sub/new")).expect("a free name");
        io::Write::write_all(&mut made, b"new").expect("write");
        assert_eq!(fs::read_to_string(root.join("a.txt")).expect("a"), "a");
        assert_eq!(
            fs::read_to_string(root.join("sub/new")).expect("new"),
            "new"
        );
    }

    /// Also at a file that this process may only read, and never through a
    /// link.
    #[cfg(unix)]
    #[test]
    fn a_look_at_a_file_gives_the_file_itself() {
        use std::os::unix::fs::PermissionsExt;

        let (_temp, root) = folder_with(&[
            ("a.txt", "a text"),
            ("only-read", "locked"),
            ("sub/in.txt", "in a folder"),
        ]);
        // More than one reply of the system holds them.
        for n in 0..1_500 {
            let name = format!("{n:04}-{}", "x".repeat(100));
            fs::write(root.join("sub").join(name), "x").expect("file");
        }
        let locked = fs::Permissions::from_mode(0o444);
        fs::set_permissions(root.join("only-read"), locked).expect("mode");
        std::os::unix::fs::symlink("a.txt", root.join("link")).expect("link");
        let open = OpenFolder::open(&root).expect("open");
        for (name, content) in [("a.txt", "a text"), ("only-read", "locked")] {
            let (file, metadata) = open.look_at_file(Path::new(name)).expect(name);
            assert_eq!(io::read_to_string(file).expect("read"), content);
            assert_eq!(metadata.len(), content.len() as u64);
        }
        for name in ["a.txt", "only-read", "sub/in.txt"] {
            let metadata = fs::metadata(root.join(name)).expect("metadata");
            let version = (metadata.len(), metadata.modified().expect("time"));
            assert_eq!(open.listed(Path::new(name)).expect(name), version);
        }
        for name in ["gone", "sub"] {
            let gone = open.listed(Path::new(name)).err().map(|error| error.kind());
            if cfg!(target_os = "macos") || name == "gone" {
                assert_eq!(gone, Some(io::ErrorKind::NotFound), "{name}");
            }
        }
        open.look_at_file(Path::new("link")).expect_err("a link");
        let gone = open.look_at_file(Path::new("gone")).expect_err("no file");
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    }

    /// What follows on a volume of Linux that does not know the call.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_way_with_no_exclusive_rename_replaces_nothing_and_leaves_no_claim() {
        let (_temp, root) = folder_with(&[("a.txt", "a"), ("b.txt", "b"), ("one/x", "x")]);
        fs::create_dir(root.join("two")).expect("folder");
        let open = OpenFolder::open(&root).expect("open");
        let rename = |from: &str, to: &str| {
            super::super::claim_and_rename(open.0.base(), Path::new(from), Path::new(to))
                .map_err(|error| error.kind())
        };
        for (from, to) in [("a.txt", "b.txt"), ("one", "two")] {
            assert_eq!(rename(from, to), Err(io::ErrorKind::AlreadyExists));
        }
        assert_eq!(rename("gone", "free"), Err(io::ErrorKind::NotFound));
        assert!(!root.join("free").exists(), "no claim is left");
        assert_eq!(rename("a.txt", "c.txt"), Ok(()));
        assert_eq!(rename("one", "three"), Ok(()));
        assert_eq!(fs::read_to_string(root.join("c.txt")).expect("c"), "a");
        assert_eq!(fs::read_to_string(root.join("three/x")).expect("x"), "x");
        assert!(!root.join("a.txt").exists() && !root.join("one").exists());
    }

    #[test]
    fn a_name_that_leaves_the_folder_is_refused() {
        let (temp, root) = folder_with(&[("a.txt", "a")]);
        let outside = temp.path().join("outside.txt");
        fs::write(&outside, "outside").expect("file");
        let open = OpenFolder::open(&root).expect("open");
        for name in [
            outside.as_path(),
            Path::new("../outside.txt"),
            Path::new(""),
        ] {
            let error = open.remove_file(name).expect_err("no name of the folder");
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{name:?}");
        }
        assert!(outside.exists());
    }
}
