//! Steps in a folder that is held open.

use std::io;
use std::path::{Component, Path};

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

    /// Opens the file `name` to read it, with what it is at this moment.
    ///
    /// On a network share the system answers a look from its memory for a
    /// while: on NFS a file that did not change for a year read as
    /// unchanged for 58.7 seconds after another device had changed it, by
    /// `stat`, by an open, and by a read. A look that decides what is
    /// replaced has to ask the server. A flush of an open file or folder
    /// asks it, also with nothing written, and changes nothing there. The
    /// folder comes first: another file can have the name by now, and the
    /// old one can still be there under another name. That was right 24 of
    /// 24 times on NFS, and 12 of 24 times without the folder. On SMB each
    /// open asks the server.
    ///
    /// A link is not followed: it is an error.
    pub fn look_at_file(&self, name: &Path) -> io::Result<(std::fs::File, std::fs::Metadata)> {
        self.0.look_at_file(below(name)?)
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

#[cfg(unix)]
mod imp {
    use std::io;
    use std::os::fd::{AsFd, OwnedFd};
    use std::path::Path;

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

        pub(super) fn look_at_file(
            &self,
            name: &Path,
        ) -> io::Result<(std::fs::File, std::fs::Metadata)> {
            let open = || {
                let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
                at::open(self.base(), name, flags)
            };
            let mut file = open()?;
            if super::super::is_on_a_shared_volume(&file) {
                let folder = match name.parent() {
                    Some(folder) if !folder.as_os_str().is_empty() => folder,
                    _ => Path::new("."),
                };
                let folder = at::open(self.base(), folder, libc::O_RDONLY | libc::O_DIRECTORY)?;
                at::flush(&folder)?;
                folder.metadata()?;
                file = open()?;
                at::flush(&file)?;
            }
            let metadata = file.metadata()?;
            Ok((file, metadata))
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

        pub(super) fn look_at_file(
            &self,
            name: &Path,
        ) -> io::Result<(std::fs::File, std::fs::Metadata)> {
            let path = self.0.join(name);
            if std::fs::symlink_metadata(&path)?.is_symlink() {
                return Err(io::Error::other("the name is a link"));
            }
            let file = std::fs::File::open(path)?;
            let metadata = file.metadata()?;
            Ok((file, metadata))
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

        let (_temp, root) = folder_with(&[("a.txt", "a text"), ("only-read", "locked")]);
        let locked = fs::Permissions::from_mode(0o444);
        fs::set_permissions(root.join("only-read"), locked).expect("mode");
        std::os::unix::fs::symlink("a.txt", root.join("link")).expect("link");
        let open = OpenFolder::open(&root).expect("open");
        for (name, content) in [("a.txt", "a text"), ("only-read", "locked")] {
            let (file, metadata) = open.look_at_file(Path::new(name)).expect(name);
            assert_eq!(io::read_to_string(file).expect("read"), content);
            assert_eq!(metadata.len(), content.len() as u64);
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
