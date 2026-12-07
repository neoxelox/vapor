//! Filesystem operations with per-OS optimal implementations.

use std::io;
use std::path::{Path, PathBuf};

/// Atomically renames `from` onto `to`, failing with
/// [`io::ErrorKind::AlreadyExists`] when `to` already exists: an
/// atomic no-clobber commit. `from` is a file or a folder; a folder
/// goes with everything in it.
///
/// This must be a *rename*, not a hard-link + unlink pair, wherever the
/// OS allows: macOS FSEvents tracks file-level events by node, and a
/// file whose name was created via `link(2)` stays bound to the
/// original (deleted) temp name: every later external edit or
/// deletion of the visible name is then silently missing from any
/// watcher, which broke the filesystem provider's changes feed for
/// uploaded files (observed live: a cloud-side `rm` of an uploaded
/// file produced zero FSEvents deliveries). A real rename keeps the
/// node's event tracking bound to the destination path.
pub fn atomic_noclobber_rename(from: &Path, to: &Path) -> io::Result<()> {
    // A folder cannot go into itself. Refused here, before a fallback
    // that claims the new name could make a folder inside the old one.
    if to != from && to.starts_with(from) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the new path is inside the old one",
        ));
    }
    atomic_noclobber_rename_impl(from, to)
}

/// Atomically exchanges the files at `a` and `b`: after the call each
/// name holds what the other held, and no moment exists at which
/// either name is empty. A writer that replaces a file this way has
/// the file it replaced in its hands, so nothing another writer put
/// there in the meantime is lost.
///
/// Fails with [`io::ErrorKind::Unsupported`] where the host or the
/// volume has no such exchange; the caller then decides what a plain
/// rename costs.
pub fn atomic_swap(a: &Path, b: &Path) -> io::Result<()> {
    atomic_swap_impl(a, b)
}

/// `renamex_np(RENAME_SWAP)`, native on APFS and HFS+.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn atomic_swap_impl(a: &Path, b: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let a_c = CString::new(a.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    let b_c = CString::new(b.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    // SAFETY: both pointers reference NUL-terminated buffers that live
    // for the duration of the call; `renamex_np` reads them and has no
    // other memory effects.
    let rc = unsafe { libc::renamex_np(a_c.as_ptr(), b_c.as_ptr(), libc::RENAME_SWAP) };
    if rc == 0 {
        return Ok(());
    }
    Err(swap_error(io::Error::last_os_error()))
}

/// `renameat2(RENAME_EXCHANGE)`.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn atomic_swap_impl(a: &Path, b: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let a_c = CString::new(a.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    let b_c = CString::new(b.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    // SAFETY: both pointers reference NUL-terminated buffers that live
    // for the duration of the call; `renameat2` reads them and has no
    // other memory effects.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a_c.as_ptr(),
            libc::AT_FDCWD,
            b_c.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    Err(swap_error(io::Error::last_os_error()))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn atomic_swap_impl(_a: &Path, _b: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "this host has no atomic exchange of two files",
    ))
}

/// A volume or a kernel with no exchange says so in more than one
/// way; all of them are "not here".
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn swap_error(error: io::Error) -> io::Error {
    match error.raw_os_error() {
        Some(libc::ENOTSUP) | Some(libc::EINVAL) | Some(libc::ENOSYS) => {
            io::Error::new(io::ErrorKind::Unsupported, error)
        }
        _ => error,
    }
}

/// Makes the content of `file` durable: after the call it survives a
/// loss of power. Returns when it is, like [`std::fs::File::sync_all`].
///
/// On macOS that takes two steps, and the second is the costly one:
/// `fsync` moves the file to the drive, and `F_FULLFSYNC` makes the
/// drive write what it holds. The second step is for the whole drive,
/// not for one file. So callers that arrive together share it: each
/// moves its own file to the drive, and one flush of the drive that
/// starts after that covers them all. A burst of small files then pays
/// one flush for a group of files and not one flush for each file,
/// with the same guarantee for every one of them.
pub fn make_durable(file: &std::fs::File) -> io::Result<()> {
    make_durable_impl(file)
}

#[cfg(not(target_os = "macos"))]
fn make_durable_impl(file: &std::fs::File) -> io::Result<()> {
    file.sync_all()
}

#[cfg(target_os = "macos")]
fn make_durable_impl(file: &std::fs::File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    sync_to_drive(file)?;
    let device = file.metadata()?.dev();
    drive_flushes(device).flushed_after_now(|| file.sync_all())
}

/// `fsync(2)`: the file's data and attributes go to the drive. The
/// drive may still hold them in its cache.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn sync_to_drive(file: &std::fs::File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is open for the life of `file`, and
    // `fsync` has no memory effects.
    let rc = unsafe { libc::fsync(file.as_raw_fd()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The flush group of one drive, by the device number of its volume.
#[cfg(target_os = "macos")]
fn drive_flushes(device: u64) -> std::sync::Arc<FlushGroup> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    static GROUPS: OnceLock<Mutex<HashMap<u64, Arc<FlushGroup>>>> = OnceLock::new();
    GROUPS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(device)
        .or_default()
        .clone()
}

/// Callers that each need one flush that starts after they asked, and
/// that share the flushes: one caller at a time runs a flush, and every
/// caller that asked before it started is done when it ends.
#[derive(Default)]
struct FlushGroup {
    state: std::sync::Mutex<FlushState>,
    ended: std::sync::Condvar,
}

#[derive(Default)]
struct FlushState {
    /// How many flushes have started.
    started: u64,
    /// The number of the last flush that ended well.
    done: u64,
    running: bool,
    /// Callers that wait for a flush another caller runs.
    waiting: usize,
}

impl FlushGroup {
    /// Returns when a flush that started after this call has ended
    /// well. `flush` runs it when no other caller does; a flush that
    /// fails is this caller's error, and the callers that waited on it
    /// run their own.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    fn flushed_after_now(&self, flush: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A flush that runs now started before this call: the next one
        // is the first that counts.
        let needed = state.started + 1;
        loop {
            if state.done >= needed {
                return Ok(());
            }
            if !state.running {
                state.running = true;
                state.started += 1;
                let number = state.started;
                drop(state);
                let result = flush();
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.running = false;
                if result.is_ok() {
                    state.done = number;
                }
                drop(state);
                self.ended.notify_all();
                return result;
            }
            state.waiting += 1;
            state = self
                .ended
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.waiting -= 1;
        }
    }
}

/// Runs `action` while the owner may write `path`, and puts the mode
/// back as it was. A file that is read-only for its owner refuses an
/// extended attribute; the caller that has to tag such a file does it
/// in here. A path that is not a regular file, a file the owner can
/// write already, and a host with no POSIX modes run `action` as is.
pub fn with_owner_write<T>(path: &Path, action: impl FnOnce() -> T) -> T {
    with_owner_write_impl(path, action)
}

#[cfg(unix)]
fn with_owner_write_impl<T>(path: &Path, action: impl FnOnce() -> T) -> T {
    use std::os::unix::fs::PermissionsExt;

    const OWNER_WRITE: u32 = 0o200;
    let mode = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => metadata.permissions().mode(),
        _ => return action(),
    };
    if mode & OWNER_WRITE != 0
        || std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | OWNER_WRITE))
            .is_err()
    {
        return action();
    }
    let result = action();
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    result
}

#[cfg(not(unix))]
fn with_owner_write_impl<T>(_path: &Path, action: impl FnOnce() -> T) -> T {
    action()
}

/// `renamex_np(RENAME_EXCL)`: atomic no-clobber rename, native since
/// macOS 10.12 on APFS/HFS+.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn atomic_noclobber_rename_impl(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let from_c = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    let to_c = CString::new(to.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    // SAFETY: both pointers reference NUL-terminated buffers that live
    // for the duration of the call; `renamex_np` reads them and has no
    // other memory effects.
    let rc = unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_EXCL) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// `renameat2(RENAME_NOREPLACE)`: atomic no-clobber rename on Linux.
/// Filesystems / kernels without support report `EINVAL` / `ENOSYS`,
/// where the link-based fallback still provides the no-clobber
/// guarantee (inotify does not share FSEvents' node-bound tracking, so
/// the fallback is watch-safe there).
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn atomic_noclobber_rename_impl(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let from_c = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    let to_c = CString::new(to.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    // SAFETY: both pointers reference NUL-terminated buffers that live
    // for the duration of the call; `renameat2` reads them and has no
    // other memory effects.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from_c.as_ptr(),
            libc::AT_FDCWD,
            to_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EINVAL) | Some(libc::ENOSYS) => link_based_noclobber(from, to),
        _ => Err(error),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn atomic_noclobber_rename_impl(from: &Path, to: &Path) -> io::Result<()> {
    link_based_noclobber(from, to)
}

/// Portable fallback: `link` + `unlink` is atomic no-clobber everywhere
/// hard links exist, at the cost of node-bound watcher tracking (see
/// the module docs): acceptable only where no atomic-rename API is
/// available.
#[cfg(not(target_os = "macos"))]
fn link_based_noclobber(from: &Path, to: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(from)?.is_dir() {
        return folder_noclobber(from, to);
    }
    std::fs::hard_link(from, to)?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// A folder has no hard link. The name is claimed with an empty
/// folder, which fails when the name is taken, and the rename then
/// takes the place of that empty folder. A rename that fails gives the
/// claim up.
#[cfg(not(any(target_os = "macos", windows)))]
fn folder_noclobber(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir(to)?;
    std::fs::rename(from, to).inspect_err(|_| {
        let _ = std::fs::remove_dir(to);
    })
}

/// On Windows a rename does not take the place of a folder. The claim
/// shows that the name is free and is given up just before the rename.
/// Nothing at the name is this function's after that, so a rename that
/// fails leaves the name as it is: what is there belongs to whoever
/// took the name in that instant.
#[cfg(windows)]
fn folder_noclobber(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir(to)?;
    std::fs::remove_dir(to)?;
    std::fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_renamed_with_what_it_holds_and_never_onto_a_taken_name() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let from = dir.path().join("photos");
        std::fs::create_dir_all(from.join("2026")).expect("folder");
        std::fs::write(from.join("2026/a.jpg"), b"payload").expect("file");

        // A file and a folder each hold the name: nothing is replaced.
        for taken in ["a-file", "a-folder"] {
            let to = dir.path().join(taken);
            if taken == "a-file" {
                std::fs::write(&to, b"mine").expect("taken by a file");
            } else {
                std::fs::create_dir(&to).expect("taken by a folder");
                std::fs::write(to.join("kept.txt"), b"mine").expect("content");
            }
            atomic_noclobber_rename(&from, &to).expect_err("the name is taken");
            assert!(from.join("2026/a.jpg").exists(), "the folder stays");
        }
        assert_eq!(
            std::fs::read(dir.path().join("a-file")).expect("file"),
            b"mine"
        );
        assert!(dir.path().join("a-folder/kept.txt").exists());

        let to = dir.path().join("pictures");
        atomic_noclobber_rename(&from, &to).expect("rename");
        assert_eq!(
            std::fs::read(to.join("2026/a.jpg")).expect("moved file"),
            b"payload"
        );
        assert!(!from.exists(), "the old name is gone");
    }

    #[test]
    fn a_folder_does_not_go_into_itself_and_no_folder_is_made_for_the_try() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let from = dir.path().join("photos");
        std::fs::create_dir_all(&from).expect("folder");
        std::fs::write(from.join("a.jpg"), b"payload").expect("file");

        let error = atomic_noclobber_rename(&from, &from.join("inside/photos"))
            .expect_err("a folder cannot hold itself");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            std::fs::read_dir(&from)
                .expect("list")
                .flatten()
                .map(|entry| entry.file_name())
                .collect::<Vec<_>>(),
            ["a.jpg"],
            "nothing was made under the folder"
        );
    }

    /// The path a host takes when its atomic call is not there: the
    /// volume has no `RENAME_NOREPLACE` on Linux, and every folder on
    /// Windows.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_fallback_for_a_folder_moves_it_whole_and_refuses_a_taken_name() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let from = dir.path().join("photos");
        std::fs::create_dir_all(from.join("2026")).expect("folder");
        std::fs::write(from.join("2026/a.jpg"), b"payload").expect("file");

        for taken in ["a-file", "a-folder"] {
            let to = dir.path().join(taken);
            if taken == "a-file" {
                std::fs::write(&to, b"mine").expect("taken by a file");
            } else {
                std::fs::create_dir(&to).expect("taken by a folder");
                std::fs::write(to.join("kept.txt"), b"mine").expect("content");
            }
            folder_noclobber(&from, &to).expect_err("the name is taken");
            assert!(from.join("2026/a.jpg").exists(), "the folder stays");
        }
        assert_eq!(
            std::fs::read(dir.path().join("a-file")).expect("file"),
            b"mine"
        );
        assert!(dir.path().join("a-folder/kept.txt").exists());

        let to = dir.path().join("pictures");
        folder_noclobber(&from, &to).expect("rename");
        assert_eq!(
            std::fs::read(to.join("2026/a.jpg")).expect("moved file"),
            b"payload"
        );
        assert!(!from.exists(), "the old name is gone");
    }

    #[test]
    fn renames_atomically_when_the_target_is_absent() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let from = dir.path().join("staged");
        let to = dir.path().join("final");
        std::fs::write(&from, b"payload").expect("stage");

        atomic_noclobber_rename(&from, &to).expect("rename");

        assert_eq!(std::fs::read(&to).expect("target"), b"payload");
        assert!(!from.exists(), "the staged name must be consumed");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_swap_gives_each_name_the_file_of_the_other() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let staged = dir.path().join("staged");
        let target = dir.path().join("final");
        std::fs::write(&staged, b"new").expect("stage");
        std::fs::write(&target, b"old").expect("target");

        atomic_swap(&staged, &target).expect("swap");

        assert_eq!(std::fs::read(&target).expect("target"), b"new");
        assert_eq!(std::fs::read(&staged).expect("staged"), b"old");

        // Both names must exist: there is nothing to exchange with.
        std::fs::remove_file(&staged).expect("remove");
        let error = atomic_swap(&staged, &target).expect_err("one name is gone");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(std::fs::read(&target).expect("target intact"), b"new");
    }

    #[test]
    fn callers_that_arrive_during_a_flush_share_the_next_one() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier, mpsc};

        let group = Arc::new(FlushGroup::default());
        let flushes = Arc::new(AtomicUsize::new(0));
        let (first_started_tx, first_started_rx) = mpsc::channel();
        let (release_first_tx, release_first_rx) = mpsc::channel::<()>();

        // The first caller runs a flush and stays in it.
        let first = {
            let group = group.clone();
            let flushes = flushes.clone();
            std::thread::spawn(move || {
                group.flushed_after_now(|| {
                    flushes.fetch_add(1, Ordering::SeqCst);
                    first_started_tx.send(()).expect("signal");
                    release_first_rx.recv().expect("release");
                    Ok(())
                })
            })
        };
        first_started_rx.recv().expect("the first flush runs");

        // Eight more arrive while it runs. It started before they
        // asked, so it does not count for them: they need the next.
        const LATER: usize = 8;
        let ready = Arc::new(Barrier::new(LATER + 1));
        let later: Vec<_> = (0..LATER)
            .map(|_| {
                let group = group.clone();
                let flushes = flushes.clone();
                let ready = ready.clone();
                std::thread::spawn(move || {
                    ready.wait();
                    group.flushed_after_now(|| {
                        flushes.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    })
                })
            })
            .collect();
        ready.wait();
        while group.state.lock().expect("state").waiting < LATER {
            std::thread::yield_now();
        }
        release_first_tx.send(()).expect("release the first");
        first.join().expect("first").expect("first flush");
        for caller in later {
            caller.join().expect("caller").expect("flushed");
        }

        assert_eq!(
            flushes.load(Ordering::SeqCst),
            2,
            "the flush that ran when they asked does not count for them, and one more covers all eight"
        );
    }

    #[test]
    fn a_flush_that_fails_is_the_error_of_its_caller_only() {
        let group = FlushGroup::default();
        let failed = group.flushed_after_now(|| Err(io::Error::other("the drive said no")));
        assert!(failed.is_err());
        // The failure counts for nobody: the next caller runs its own.
        let mut ran = false;
        group
            .flushed_after_now(|| {
                ran = true;
                Ok(())
            })
            .expect("flush");
        assert!(ran);
    }

    #[test]
    fn a_file_made_durable_holds_what_was_written() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("payload");
        let mut file = std::fs::File::create(&path).expect("create");
        std::io::Write::write_all(&mut file, b"payload").expect("write");
        make_durable(&file).expect("durable");
        assert_eq!(std::fs::read(&path).expect("read"), b"payload");
    }

    #[test]
    fn refuses_to_clobber_an_existing_target() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let from = dir.path().join("staged");
        let to = dir.path().join("final");
        std::fs::write(&from, b"new").expect("stage");
        std::fs::write(&to, b"existing").expect("target");

        let error = atomic_noclobber_rename(&from, &to).expect_err("must not clobber");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read(&to).expect("target intact"),
            b"existing",
            "the existing target must survive untouched"
        );
        assert!(
            from.exists(),
            "the staged file stays for the caller to clean up"
        );
    }
}

#[cfg(unix)]
mod one_volume;

/// What an operation answers when it stopped at an entry on another
/// volume than the one it works on: a disk mounted inside the folder.
#[derive(Debug)]
pub struct OnAnotherVolume {
    pub path: PathBuf,
}

impl std::fmt::Display for OnAnotherVolume {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} is on another volume: a disk is mounted there",
            self.path.display()
        )
    }
}

impl std::error::Error for OnAnotherVolume {}

/// The error of [`OnAnotherVolume`] at `path`.
pub fn on_another_volume(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::ResourceBusy,
        OnAnotherVolume {
            path: path.to_path_buf(),
        },
    )
}

/// Whether `error` says that an operation stopped at another volume.
pub fn is_on_another_volume(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<OnAnotherVolume>())
}

/// Removes `path`, a file or a folder with everything in it, and
/// nothing that is on another volume than the folder that holds
/// `path`. A disk mounted at a folder of the tree, also one mounted
/// while the removal runs, is never entered: the removal stops there
/// with [`OnAnotherVolume`], and the disk, the folders on the way to
/// it, and the entries not reached yet stay. A link is removed as a
/// link. A walk of the tree: run it on a worker.
pub fn remove_on_one_volume(path: &Path) -> io::Result<()> {
    remove_on_one_volume_impl(path)
}

#[cfg(unix)]
fn remove_on_one_volume_impl(path: &Path) -> io::Result<()> {
    one_volume::remove(path)
}

/// Windows reports no mount yet (`mounts::NativeMountTable`), and its
/// removal of a tree takes a folder that is a link to another volume
/// away as a link.
#[cfg(windows)]
fn remove_on_one_volume_impl(path: &Path) -> io::Result<()> {
    use std::os::windows::fs::FileTypeExt;
    let kind = std::fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        std::fs::remove_dir_all(path)
    } else if kind.is_symlink_dir() {
        // A link to a folder, or a junction, is removed as a folder.
        std::fs::remove_dir(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// [`remove_on_one_volume`] for an item that was looked at before, on
/// `volume`: the removal takes only what is on that volume. A disk
/// mounted since then at `path`, or at a folder above it, puts an item
/// of the disk at the path, and the removal stops at it with
/// [`OnAnotherVolume`] and takes nothing.
pub fn remove_on_volume(path: &Path, volume: &VolumeId) -> io::Result<()> {
    remove_on_volume_impl(path, volume)
}

#[cfg(unix)]
fn remove_on_volume_impl(path: &Path, volume: &VolumeId) -> io::Result<()> {
    let VolumeIdInner::Device(device) = volume.0;
    one_volume::remove_on_device(path, device as libc::dev_t)
}

#[cfg(windows)]
fn remove_on_volume_impl(path: &Path, volume: &VolumeId) -> io::Result<()> {
    if volume_of_existing(path)? != *volume {
        return Err(on_another_volume(path));
    }
    remove_on_one_volume_impl(path)
}

/// Copies `source`, a file or a folder with everything in it, to
/// `destination`, and nothing that is not on `volume`: an entry on
/// another volume stops the copy with [`OnAnotherVolume`]. Each folder
/// is read through the folder that holds it, so a disk mounted at a
/// folder of the tree while the copy runs is never read. A file keeps
/// its content, its mode, its modification time, and on macOS its
/// extended attributes. A link and a special file carry no content and
/// are passed over. A walk of the tree: run it on a worker.
///
/// Each folder of the copy is made new, in a folder that is there: a
/// copy never merges into a folder that is there, and a folder of the
/// destination that goes away while the copy runs stops it with an
/// error. The copy never makes such a folder again, so it never ends
/// with a part of `source` at `destination`.
pub fn copy_on_volume(source: &Path, destination: &Path, volume: &VolumeId) -> io::Result<()> {
    copy_on_volume_impl(source, destination, volume)
}

/// A hook that runs before the copy of each entry on this thread, with
/// the path that the entry is copied to: a test changes the destination
/// between two entries of a copy.
#[cfg(feature = "copy-hook")]
pub mod copy_hook {
    use std::cell::RefCell;
    use std::path::Path;

    type Hook = Box<dyn FnMut(&Path)>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Runs `hook` before each entry that a copy on this thread makes,
    /// until the guard drops.
    #[must_use]
    pub fn set(hook: impl FnMut(&Path) + 'static) -> Guard {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        Guard
    }

    /// Removes the hook when it drops.
    pub struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            HOOK.with(|slot| slot.borrow_mut().take());
        }
    }

    /// A copy that the hook itself starts runs with no hook.
    pub(super) fn run(destination: &Path) {
        HOOK.with(|slot| {
            if let Ok(mut hook) = slot.try_borrow_mut()
                && let Some(hook) = hook.as_mut()
            {
                hook(destination);
            }
        });
    }
}

#[cfg(unix)]
fn copy_on_volume_impl(source: &Path, destination: &Path, volume: &VolumeId) -> io::Result<()> {
    let VolumeIdInner::Device(device) = volume.0;
    one_volume::copy_on_device(source, destination, device as libc::dev_t)
}

/// Windows reports no mount yet (`mounts::NativeMountTable`): the tree
/// is copied by its paths.
#[cfg(windows)]
fn copy_on_volume_impl(source: &Path, destination: &Path, volume: &VolumeId) -> io::Result<()> {
    fn copy_by_path(source: &Path, destination: &Path) -> io::Result<()> {
        #[cfg(feature = "copy-hook")]
        copy_hook::run(destination);
        let metadata = std::fs::symlink_metadata(source)?;
        if metadata.is_dir() {
            // Not `create_dir_all`: a folder of the destination that
            // went away stops the copy, and is never made again.
            std::fs::create_dir(destination)?;
            for entry in std::fs::read_dir(source)? {
                let entry = entry?;
                copy_by_path(&entry.path(), &destination.join(entry.file_name()))?;
            }
            Ok(())
        } else if metadata.is_file() {
            std::fs::copy(source, destination).map(|_| ())
        } else {
            Ok(())
        }
    }
    if volume_of_existing(source)? != *volume {
        return Err(on_another_volume(source));
    }
    copy_by_path(source, destination)
}

/// A folder under a root, made where it is missing and then held open.
/// Each folder on the way is on the volume of the root: a folder on
/// another volume stops the call with [`OnAnotherVolume`], and the
/// folders that the call made go again. What is done in the folder
/// later is done in that folder, also when a disk was mounted on the
/// way to it since: a file made or removed here is never on a disk. A
/// walk of the path: run it on a worker.
pub struct FolderOnOneVolume(FolderImpl);

#[cfg(windows)]
use by_path::Folder as FolderImpl;
#[cfg(unix)]
use one_volume::Folder as FolderImpl;

impl FolderOnOneVolume {
    /// Opens `root/relative`, and makes each folder that is missing.
    pub fn open_or_make(root: &Path, relative: &Path) -> io::Result<Self> {
        FolderImpl::open_or_make(root, relative).map(Self)
    }

    /// Creates the file `name` in the folder, or empties the one there.
    /// `name` is the name of one entry, and a link at it is not
    /// followed.
    pub fn create_file(&self, name: &std::ffi::OsStr) -> io::Result<std::fs::File> {
        self.0.create_file(name)
    }

    /// Removes the file `name` of the folder.
    pub fn remove_file(&self, name: &std::ffi::OsStr) -> io::Result<()> {
        self.0.remove_file(name)
    }

    /// Removes the folders that [`Self::open_or_make`] made, the deepest
    /// first, while each is empty. Stops at the first one that stays; a
    /// later call goes on from there.
    pub fn remove_made_folders(&mut self) -> io::Result<()> {
        self.0.remove_made()
    }
}

/// Windows reports no mount yet (`mounts::NativeMountTable`): the
/// folders are reached by their paths.
#[cfg(windows)]
mod by_path {
    use std::io;
    use std::path::{Component, Path, PathBuf};

    pub(super) struct Folder {
        path: PathBuf,
        made: Vec<PathBuf>,
    }

    impl Folder {
        pub(super) fn open_or_make(root: &Path, relative: &Path) -> io::Result<Self> {
            if !std::fs::metadata(root)?.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    format!("{} is no folder", root.display()),
                ));
            }
            let mut folder = Self {
                path: root.to_path_buf(),
                made: Vec::new(),
            };
            for component in relative.components() {
                let name = match component {
                    Component::Normal(name) => name,
                    Component::CurDir => continue,
                    _ => {
                        let _ = folder.remove_made();
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("{} is no path inside a folder", relative.display()),
                        ));
                    }
                };
                folder.path.push(name);
                match std::fs::create_dir(&folder.path) {
                    Ok(()) => folder.made.push(folder.path.clone()),
                    Err(error)
                        if error.kind() == io::ErrorKind::AlreadyExists && folder.path.is_dir() => {
                    }
                    Err(error) => {
                        let _ = folder.remove_made();
                        return Err(error);
                    }
                }
            }
            Ok(folder)
        }

        pub(super) fn create_file(&self, name: &std::ffi::OsStr) -> io::Result<std::fs::File> {
            std::fs::File::create(self.path.join(entry_name(name)?))
        }

        pub(super) fn remove_file(&self, name: &std::ffi::OsStr) -> io::Result<()> {
            std::fs::remove_file(self.path.join(entry_name(name)?))
        }

        pub(super) fn remove_made(&mut self) -> io::Result<()> {
            while let Some(made) = self.made.last() {
                match std::fs::remove_dir(made) {
                    // Removed by another writer: the folder above may be
                    // empty now.
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                self.made.pop();
            }
            Ok(())
        }
    }

    /// `name` as the name of one entry of a folder.
    fn entry_name(name: &std::ffi::OsStr) -> io::Result<&std::ffi::OsStr> {
        let mut components = Path::new(name).components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(one)), None) if one == name => Ok(name),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} names no entry of a folder", name.to_string_lossy()),
            )),
        }
    }
}

/// Whether `error`, from the lock of a file, says that the volume of the
/// file takes no lock: a volume with no support for locks, or a network
/// volume whose lock manager does not answer (`ENOLCK` on Unix).
pub fn takes_no_lock(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Unsupported || has_no_lock_manager(error)
}

#[cfg(unix)]
fn has_no_lock_manager(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ENOLCK)
}

#[cfg(not(unix))]
fn has_no_lock_manager(_: &io::Error) -> bool {
    false
}

/// The volume `path` lives on, as an identity two paths can be compared
/// by: the device number on Unix, the drive or share prefix on Windows.
/// A path that does not exist yet is judged by its nearest existing
/// ancestor, which is the volume it would be created on.
pub fn volume_of(path: &Path) -> io::Result<VolumeId> {
    let existing = path
        .ancestors()
        .find(|ancestor| std::fs::symlink_metadata(ancestor).is_ok())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("no ancestor of {} exists", path.display()),
            )
        })?;
    volume_of_existing(existing)
}

/// Whether `a` and `b` are on the same volume, so a rename between them
/// is a metadata operation rather than a copy.
pub fn same_volume(a: &Path, b: &Path) -> io::Result<bool> {
    Ok(volume_of(a)? == volume_of(b)?)
}

/// The top of the volume `path` lives on: the mount point on Unix, the
/// drive or share root on Windows.
pub fn volume_root_of(path: &Path) -> io::Result<PathBuf> {
    let volume = volume_of(path)?;
    let mut current = path
        .ancestors()
        .find(|ancestor| std::fs::symlink_metadata(ancestor).is_ok())
        .map(Path::to_path_buf)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "path has no existing ancestor"))?;
    loop {
        let Some(parent) = current.parent() else {
            return Ok(current);
        };
        if volume_of_existing(parent)? != volume {
            return Ok(current);
        }
        current = parent.to_path_buf();
    }
}

/// The volume of an entry whose metadata is in hand, with no further
/// call to the OS. `None` where the metadata does not say (Windows):
/// the caller then asks [`volume_of`] or takes the volume for unknown.
pub fn volume_of_metadata(metadata: &std::fs::Metadata) -> Option<VolumeId> {
    volume_in_metadata(metadata)
}

#[cfg(unix)]
fn volume_in_metadata(metadata: &std::fs::Metadata) -> Option<VolumeId> {
    use std::os::unix::fs::MetadataExt;
    Some(VolumeId(VolumeIdInner::Device(metadata.dev())))
}

#[cfg(windows)]
fn volume_in_metadata(_metadata: &std::fs::Metadata) -> Option<VolumeId> {
    None
}

/// The identity of an entry on its volume: the device number and the
/// inode on Unix. It stays with a folder that gets another name on the
/// same volume. `None` where the metadata does not carry one (Windows).
pub fn node_of_metadata(metadata: &std::fs::Metadata) -> Option<NodeId> {
    node_in_metadata(metadata)
}

/// See [`node_of_metadata`]. A volume can give the number of a removed
/// entry to a new one, so a caller never takes it alone for "the same
/// entry".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId {
    device: u64,
    inode: u64,
}

#[cfg(unix)]
fn node_in_metadata(metadata: &std::fs::Metadata) -> Option<NodeId> {
    use std::os::unix::fs::MetadataExt;
    Some(NodeId {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

#[cfg(windows)]
fn node_in_metadata(_metadata: &std::fs::Metadata) -> Option<NodeId> {
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeId(VolumeIdInner);

#[derive(Clone, Debug, PartialEq, Eq)]
enum VolumeIdInner {
    #[cfg(unix)]
    Device(u64),
    #[cfg(windows)]
    Prefix(std::ffi::OsString),
}

#[cfg(unix)]
fn volume_of_existing(path: &Path) -> io::Result<VolumeId> {
    use std::os::unix::fs::MetadataExt;
    Ok(VolumeId(VolumeIdInner::Device(
        std::fs::symlink_metadata(path)?.dev(),
    )))
}

#[cfg(windows)]
fn volume_of_existing(path: &Path) -> io::Result<VolumeId> {
    use std::path::Component;
    let canonical = vapor_shared::paths::canonicalize(path)?;
    let prefix = match canonical.components().next() {
        Some(Component::Prefix(prefix)) => prefix.as_os_str().to_os_string(),
        _ => std::ffi::OsString::new(),
    };
    Ok(VolumeId(VolumeIdInner::Prefix(prefix)))
}

#[cfg(test)]
mod volume_tests {
    use super::*;

    #[test]
    fn a_lock_that_the_volume_cannot_take_is_told_from_a_lock_that_fails() {
        assert!(takes_no_lock(&io::Error::from(io::ErrorKind::Unsupported)));
        #[cfg(unix)]
        assert!(takes_no_lock(&io::Error::from_raw_os_error(libc::ENOLCK)));
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::StorageFull,
            io::ErrorKind::NotFound,
        ] {
            assert!(!takes_no_lock(&io::Error::from(kind)), "{kind:?}");
        }
        #[cfg(unix)]
        assert!(!takes_no_lock(&io::Error::from_raw_os_error(libc::EMFILE)));
    }

    #[test]
    fn a_path_and_its_parent_share_a_volume_and_a_missing_child_follows_its_parent() {
        let temp = tempfile::TempDir::new().expect("temp");
        let file = temp.path().join("a.txt");
        std::fs::write(&file, b"a").expect("write");
        assert!(same_volume(&file, temp.path()).expect("same"));
        let missing = temp.path().join("not/yet/here");
        assert_eq!(
            volume_of(&missing).expect("judged by the ancestor"),
            volume_of(temp.path()).expect("volume")
        );
        let root = volume_root_of(&file).expect("root");
        assert!(temp.path().starts_with(&root), "{root:?}");
        assert_eq!(volume_root_of(&root).expect("idempotent"), root);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_keeps_its_node_under_another_name_and_a_second_folder_has_its_own() {
        let temp = tempfile::TempDir::new().expect("temp");
        let node = |path: &Path| {
            node_of_metadata(&std::fs::symlink_metadata(path).expect("metadata")).expect("node")
        };
        std::fs::create_dir(temp.path().join("before")).expect("folder");
        std::fs::create_dir(temp.path().join("other")).expect("folder");
        let before = node(&temp.path().join("before"));
        std::fs::rename(temp.path().join("before"), temp.path().join("after")).expect("rename");
        assert_eq!(node(&temp.path().join("after")), before);
        assert_ne!(node(&temp.path().join("other")), before);
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_on_one_volume_takes_the_tree_and_a_link_as_a_link() {
        let temp = tempfile::TempDir::new().expect("temp");
        let tree = temp.path().join("tree");
        std::fs::create_dir_all(tree.join("a/b/c")).expect("folders");
        std::fs::write(tree.join("top.txt"), b"top").expect("file");
        std::fs::write(tree.join("a/b/c/deep.txt"), b"deep").expect("file");
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).expect("outside");
        std::fs::write(outside.join("kept.txt"), b"kept").expect("file");
        std::os::unix::fs::symlink(&outside, tree.join("a/link")).expect("link");

        remove_on_one_volume(&tree).expect("removed");
        assert!(!tree.exists());
        assert!(outside.join("kept.txt").is_file(), "a link is not entered");

        let file = temp.path().join("alone.txt");
        std::fs::write(&file, b"alone").expect("file");
        remove_on_one_volume(&file).expect("a file is removed");
        assert!(!file.exists());
        assert_eq!(
            remove_on_one_volume(&file)
                .expect_err("nothing to remove")
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    /// The device of `/dev` stands for the volume of the tree, so the
    /// tree itself is on "another" volume.
    #[cfg(unix)]
    #[test]
    fn a_removal_on_one_volume_enters_nothing_on_another_device() {
        let temp = tempfile::TempDir::new().expect("temp");
        let tree = temp.path().join("tree");
        std::fs::create_dir_all(tree.join("sub")).expect("folders");
        std::fs::write(tree.join("sub/kept.txt"), b"kept").expect("file");
        let other = one_volume::device_of_path(Path::new("/dev")).expect("/dev");
        assert_ne!(
            other,
            one_volume::device_of_path(temp.path()).expect("temp"),
            "the test needs /dev on a device of its own"
        );

        let error = one_volume::remove_on_device(&tree, other).expect_err("another device");
        assert!(is_on_another_volume(&error), "{error}");
        assert_eq!(error.kind(), io::ErrorKind::ResourceBusy);
        assert!(tree.join("sub/kept.txt").is_file(), "nothing is removed");
    }

    /// The device of `/dev` stands for another volume than the one of
    /// the tree.
    #[cfg(unix)]
    #[test]
    fn a_removal_on_a_volume_takes_nothing_of_another_one() {
        let temp = tempfile::TempDir::new().expect("temp");
        let tree = temp.path().join("tree");
        std::fs::create_dir_all(tree.join("sub")).expect("folders");
        std::fs::write(tree.join("sub/kept.txt"), b"kept").expect("file");
        let other = volume_of(Path::new("/dev")).expect("/dev");
        assert_ne!(other, volume_of(&tree).expect("tree"));

        let error = remove_on_volume(&tree, &other).expect_err("another volume");
        assert!(is_on_another_volume(&error), "{error}");
        assert!(tree.join("sub/kept.txt").is_file(), "nothing is removed");

        remove_on_volume(&tree, &volume_of(&tree).expect("tree")).expect("its own volume");
        assert!(!tree.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_on_a_volume_takes_the_content_and_passes_a_link_over() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::TempDir::new().expect("temp");
        let tree = temp.path().join("tree");
        std::fs::create_dir_all(tree.join("a/b")).expect("folders");
        std::fs::write(tree.join("top.txt"), b"top").expect("file");
        std::fs::write(tree.join("a/b/deep.sh"), b"deep").expect("file");
        std::fs::set_permissions(
            tree.join("a/b/deep.sh"),
            std::fs::Permissions::from_mode(0o750),
        )
        .expect("mode");
        let written = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        std::fs::File::options()
            .write(true)
            .open(tree.join("top.txt"))
            .and_then(|file| file.set_modified(written))
            .expect("time");
        std::os::unix::fs::symlink(temp.path(), tree.join("a/link")).expect("link");
        let volume = volume_of(&tree).expect("tree");

        let copy = temp.path().join("copy");
        copy_on_volume(&tree, &copy, &volume).expect("copied");
        assert_eq!(std::fs::read(copy.join("top.txt")).expect("top"), b"top");
        assert_eq!(
            std::fs::read(copy.join("a/b/deep.sh")).expect("deep"),
            b"deep"
        );
        assert_eq!(
            std::fs::metadata(copy.join("a/b/deep.sh"))
                .expect("deep")
                .permissions()
                .mode()
                & 0o777,
            0o750
        );
        assert_eq!(
            std::fs::metadata(copy.join("top.txt"))
                .and_then(|metadata| metadata.modified())
                .expect("time"),
            written
        );
        assert!(
            std::fs::symlink_metadata(copy.join("a/link")).is_err(),
            "a link carries no content"
        );

        let other = volume_of(Path::new("/dev")).expect("/dev");
        let error = copy_on_volume(&tree, &temp.path().join("refused"), &other)
            .expect_err("another volume");
        assert!(is_on_another_volume(&error), "{error}");
        assert!(!temp.path().join("refused").exists(), "nothing is copied");
    }

    /// A restore stages its copy in a folder that the reap of stale
    /// staging folders can move away for a moment. The copy then stops,
    /// and never goes on in a folder that it made again.
    #[test]
    fn a_copy_on_a_volume_makes_no_folder_on_the_way_and_merges_into_none() {
        let temp = tempfile::TempDir::new().expect("temp");
        let tree = temp.path().join("tree");
        std::fs::create_dir_all(tree.join("sub")).expect("folders");
        std::fs::write(tree.join("sub/file.txt"), b"file").expect("file");
        let volume = volume_of(&tree).expect("tree");

        let error = copy_on_volume(&tree, &temp.path().join("gone/copy"), &volume)
            .expect_err("the folder of the destination is not there");
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        assert!(!temp.path().join("gone").exists(), "nothing is made");

        let there = temp.path().join("there");
        std::fs::create_dir(&there).expect("there");
        let error = copy_on_volume(&tree, &there, &volume).expect_err("a folder that is there");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{error}");
        assert!(
            std::fs::read_dir(&there).expect("there").next().is_none(),
            "nothing is merged"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_copy_on_a_volume_keeps_the_extended_attributes_of_a_file() {
        let temp = tempfile::TempDir::new().expect("temp");
        let source = temp.path().join("tagged.txt");
        std::fs::write(&source, b"tagged").expect("file");
        let xattr = |args: &[&std::ffi::OsStr]| {
            let output = std::process::Command::new("xattr")
                .args(args)
                .output()
                .expect("xattr");
            assert!(
                output.status.success(),
                "xattr: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        xattr(&[
            "-w".as_ref(),
            "sh.arn.vapor.test".as_ref(),
            "kept".as_ref(),
            source.as_os_str(),
        ]);

        let copy = temp.path().join("copy.txt");
        copy_on_volume(&source, &copy, &volume_of(&source).expect("volume")).expect("copied");
        assert_eq!(
            xattr(&[
                "-p".as_ref(),
                "sh.arn.vapor.test".as_ref(),
                copy.as_os_str()
            ]),
            b"kept\n"
        );
    }

    #[test]
    fn a_folder_on_one_volume_takes_the_name_of_one_entry_only() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path();
        let folder = FolderOnOneVolume::open_or_make(root, Path::new("inner")).expect("opened");
        for name in ["", ".", "..", "../escaped", "a/b"] {
            let error = folder
                .create_file(std::ffi::OsStr::new(name))
                .err()
                .unwrap_or_else(|| panic!("{name:?} is refused"));
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{name:?}");
            assert_eq!(
                folder
                    .remove_file(std::ffi::OsStr::new(name))
                    .expect_err("refused")
                    .kind(),
                io::ErrorKind::InvalidInput,
                "{name:?}"
            );
        }
        assert!(!root.join("escaped").exists());
        assert!(
            FolderOnOneVolume::open_or_make(root, Path::new("../outside")).is_err(),
            "a path that leaves the root is refused"
        );
        assert!(!root.with_file_name("outside").exists());
    }

    /// A link at the name of the file to create is not followed: the
    /// file it points to stays as it is.
    #[cfg(unix)]
    #[test]
    fn a_folder_on_one_volume_creates_no_file_through_a_link() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("root");
        std::fs::create_dir(&root).expect("root");
        let outside = temp.path().join("outside.txt");
        std::fs::write(&outside, b"outside").expect("file");
        std::os::unix::fs::symlink(&outside, root.join("staged")).expect("link");
        let folder = FolderOnOneVolume::open_or_make(&root, Path::new("")).expect("opened");
        folder
            .create_file(std::ffi::OsStr::new("staged"))
            .expect_err("a link at the name");
        assert_eq!(std::fs::read(&outside).expect("outside"), b"outside");
    }

    #[test]
    fn a_folder_on_one_volume_takes_back_what_is_left_of_its_folders() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path();

        // Another writer removed the deepest folder made: the ones above
        // it go all the same.
        let mut folder =
            FolderOnOneVolume::open_or_make(root, Path::new("a/b/c")).expect("the folders");
        std::fs::remove_dir(root.join("a/b/c")).expect("removed by another writer");
        folder.remove_made_folders().expect("the rest goes");
        assert!(!root.join("a").exists());

        // A first call stops at a folder that holds a file; a second
        // call takes it once the file is gone.
        let mut folder =
            FolderOnOneVolume::open_or_make(root, Path::new("a/b")).expect("the folders");
        std::fs::write(root.join("a/other.txt"), b"other").expect("another file");
        folder
            .remove_made_folders()
            .expect_err("the folder is not empty");
        assert!(!root.join("a/b").exists());
        std::fs::remove_file(root.join("a/other.txt")).expect("the file goes");
        folder.remove_made_folders().expect("the second call");
        assert!(!root.join("a").exists());
    }

    /// A link to a folder is removed as a link, and what it points to
    /// stays. Making a link needs a privilege that a Windows account may
    /// not hold; then there is nothing to test.
    #[cfg(windows)]
    #[test]
    fn a_removal_on_one_volume_takes_a_link_to_a_folder_as_a_link() {
        let temp = tempfile::TempDir::new().expect("temp");
        let target = temp.path().join("target");
        std::fs::create_dir(&target).expect("target");
        std::fs::write(target.join("kept.txt"), b"kept").expect("file");
        let link = temp.path().join("link");
        if let Err(error) = std::os::windows::fs::symlink_dir(&target, &link) {
            // ERROR_PRIVILEGE_NOT_HELD
            assert_eq!(error.raw_os_error(), Some(1314), "{error}");
            return;
        }
        remove_on_one_volume(&link).expect("the link goes");
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert!(target.join("kept.txt").is_file());
    }

    #[test]
    fn a_folder_on_one_volume_takes_back_the_folders_it_made_and_no_other() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path();
        std::fs::create_dir(root.join("there")).expect("folder");

        let mut folder = FolderOnOneVolume::open_or_make(root, Path::new("there/new/deeper"))
            .expect("the folders are made");
        assert!(root.join("there/new/deeper").is_dir());
        let name = std::ffi::OsStr::new("staged");
        std::io::Write::write_all(&mut folder.create_file(name).expect("file"), b"bytes")
            .expect("write");
        assert_eq!(
            std::fs::read(root.join("there/new/deeper/staged")).expect("the file"),
            b"bytes"
        );
        folder.remove_file(name).expect("the file goes");
        folder.remove_made_folders().expect("the folders go");
        assert!(!root.join("there/new").exists());
        assert!(
            root.join("there").is_dir(),
            "a folder it did not make stays"
        );

        // A folder that holds what another writer put there stays, and
        // so does every folder above it.
        let mut folder = FolderOnOneVolume::open_or_make(root, Path::new("there/new/deeper"))
            .expect("the folders are made");
        std::fs::write(root.join("there/new/other.txt"), b"other").expect("another file");
        folder
            .remove_made_folders()
            .expect_err("the folder is not empty");
        assert!(!root.join("there/new/deeper").exists());
        assert!(root.join("there/new/other.txt").is_file());

        // Nothing to make: nothing to take back.
        let mut folder =
            FolderOnOneVolume::open_or_make(root, Path::new("there/new")).expect("opened");
        folder.remove_made_folders().expect("nothing made");
        assert!(root.join("there/new/other.txt").is_file());
    }

    /// `/dev` is on a device of its own: a link to it is a folder on
    /// another volume, as a mounted disk is.
    #[cfg(unix)]
    #[test]
    fn a_folder_on_one_volume_stops_at_another_device_and_makes_nothing_there() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path();
        std::os::unix::fs::symlink("/dev", root.join("devices")).expect("link");
        let error = FolderOnOneVolume::open_or_make(root, Path::new("devices/vapor-test"))
            .err()
            .expect("another device");
        assert!(is_on_another_volume(&error), "{error}");
        assert!(!Path::new("/dev/vapor-test").exists());

        // The device of `/dev` stands for the volume of the root: the
        // first folder made is on "another" volume, and goes again.
        let other = one_volume::device_of_path(Path::new("/dev")).expect("/dev");
        let error = one_volume::open_or_make_on_device(root, Path::new("new/deeper"), other)
            .err()
            .expect("another device");
        assert!(is_on_another_volume(&error), "{error}");
        assert!(!root.join("new").exists(), "the folder made goes again");
    }

    /// Tests with real disk images. They make, attach, and detach
    /// images, which a contributor's Mac must not do: they run in a Tier
    /// VM guest (`tools/vm/workloads/disks.sh`), and refuse to run where
    /// the read-only share of a guest is missing.
    #[cfg(target_os = "macos")]
    mod in_a_guest {
        use super::*;
        use std::process::Command;

        /// A disk image of 16 MB attached over a folder, with a file on
        /// it, detached and removed on drop.
        struct RealDisk {
            image: PathBuf,
            device: Option<String>,
        }

        impl RealDisk {
            fn attached_at(image: &Path, at: &Path) -> Self {
                assert!(
                    Path::new("/Volumes/My Shared Files/stage").is_dir(),
                    "attaches disk images: runs in a Tier VM guest only"
                );
                let made = Command::new("hdiutil")
                    .args(["create", "-quiet", "-size", "16m", "-fs", "APFS"])
                    .args(["-volname", "vapor-test"])
                    .arg(image)
                    .status()
                    .expect("hdiutil");
                assert!(made.success(), "hdiutil create");
                let attached = Command::new("hdiutil")
                    .args(["attach", "-nobrowse", "-noautoopen", "-mountpoint"])
                    .arg(at)
                    .arg(image)
                    .output()
                    .expect("hdiutil");
                assert!(attached.status.success(), "hdiutil attach");
                std::fs::write(at.join("of-the-disk.txt"), b"disk").expect("a file of the disk");
                Self {
                    image: image.to_path_buf(),
                    device: String::from_utf8_lossy(&attached.stdout)
                        .lines()
                        .filter_map(|line| line.split_whitespace().next())
                        .find(|word| word.starts_with("/dev/disk"))
                        .map(str::to_owned),
                }
            }

            fn detach(&mut self) {
                let Some(device) = self.device.take() else {
                    return;
                };
                let detached = Command::new("hdiutil")
                    .args(["detach", "-quiet"])
                    .arg(&device)
                    .status()
                    .is_ok_and(|status| status.success());
                if !detached {
                    let _ = Command::new("hdiutil")
                        .args(["detach", "-quiet", "-force"])
                        .arg(&device)
                        .status();
                }
            }
        }

        impl Drop for RealDisk {
            fn drop(&mut self) {
                self.detach();
                let _ = std::fs::remove_file(&self.image);
            }
        }

        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn a_removal_on_one_volume_stops_at_a_mounted_disk() {
            let temp = tempfile::TempDir::new().expect("temp");
            let tree = temp.path().join("tree");
            std::fs::create_dir_all(tree.join("disk")).expect("folders");
            std::fs::write(tree.join("disk/hidden.txt"), b"hidden").expect("file");
            let mut disk = RealDisk::attached_at(&temp.path().join("disk.dmg"), &tree.join("disk"));

            let error = remove_on_one_volume(&tree).expect_err("a disk is in the tree");
            assert!(is_on_another_volume(&error), "{error}");
            assert!(tree.join("disk/of-the-disk.txt").is_file());

            disk.detach();
            assert!(
                tree.join("disk/hidden.txt").is_file(),
                "nothing under the disk is touched"
            );
            remove_on_one_volume(&tree).expect("the disk left");
            assert!(!tree.exists());
        }

        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn a_folder_on_one_volume_makes_nothing_on_a_disk_and_stays_under_one() {
            let temp = tempfile::TempDir::new().expect("temp");
            let root = temp.path().join("root");
            std::fs::create_dir_all(root.join("docs")).expect("folders");

            // A disk over a folder on the way: nothing is made on it.
            let mut disk = RealDisk::attached_at(&temp.path().join("disk.dmg"), &root.join("docs"));
            let error = FolderOnOneVolume::open_or_make(&root, Path::new("docs/new/deeper"))
                .err()
                .expect("a disk on the way");
            assert!(is_on_another_volume(&error), "{error}");
            assert!(!root.join("docs/new").exists(), "no folder on the disk");
            disk.detach();

            // A disk that comes over the folder after it was opened: the
            // file is made and removed under the disk, and never on it.
            let mut folder = FolderOnOneVolume::open_or_make(&root, Path::new("docs/new"))
                .expect("the folders are made");
            let mut disk =
                RealDisk::attached_at(&temp.path().join("later.dmg"), &root.join("docs"));
            let name = std::ffi::OsStr::new("staged");
            drop(folder.create_file(name).expect("the file"));
            assert!(!root.join("docs/new").exists(), "nothing on the disk");
            folder.remove_file(name).expect("the file goes");
            folder.remove_made_folders().expect("the folder goes");
            disk.detach();
            assert_eq!(
                std::fs::read_dir(root.join("docs")).expect("docs").count(),
                0,
                "under the disk, nothing is left"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_volume_in_the_metadata_of_a_file_is_the_volume_of_its_path() {
        let temp = tempfile::TempDir::new().expect("temp");
        let file = temp.path().join("a.txt");
        std::fs::write(&file, b"a").expect("write");
        let metadata = std::fs::symlink_metadata(&file).expect("metadata");
        assert_eq!(
            volume_of_metadata(&metadata),
            Some(volume_of(&file).expect("volume"))
        );
    }
}
