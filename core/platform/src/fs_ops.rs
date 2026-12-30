//! Filesystem operations with per-OS optimal implementations.

use std::io;
use std::path::{Path, PathBuf};

use vapor_shared::constants;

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
///
/// One gap stays, on a disk of a Mac whose filesystem has no such call
/// (exFAT, FAT32). The system says there that the name is free, and a
/// plain rename follows. A file that another program makes under the
/// name in that instant is replaced. A folder that holds something
/// never is, and neither is what another thread or process of Vapor
/// moves there with this function, unless another program replaces the
/// folder in that instant. No call of macOS closes the gap on
/// these filesystems.
///
/// On such a disk a rename waits for another one of Vapor into the same
/// folder, for a second at most, because the tick thread renames too.
/// [`atomic_noclobber_rename_on_a_worker`] waits longer.
pub fn atomic_noclobber_rename(from: &Path, to: &Path) -> io::Result<()> {
    rename_within(from, to, std::time::Duration::from_secs(1))
}

/// [`atomic_noclobber_rename`] for a worker with many others next to it:
/// uploads of small files into one folder of a slow card, or deletions
/// that go to one folder of the trash, reach their renames together.
pub fn atomic_noclobber_rename_on_a_worker(from: &Path, to: &Path) -> io::Result<()> {
    rename_within(from, to, std::time::Duration::from_secs(30))
}

/// Runs `action`, which removes temp files in `folder` and then the
/// folder, while no move of [`atomic_noclobber_rename`] goes into it. A
/// move on a disk that needs it relies on a temp file in the folder: the
/// staged file of an upload, or an empty one that holds the folder. The
/// error is [`io::ErrorKind::WouldBlock`] when a move runs there for
/// longer than a second.
pub fn while_no_move_goes_into<T>(
    folder: &Path,
    action: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    while_no_move_goes_into_impl(folder, action)
}

/// Both systems have each call for a path that starts from an open folder,
/// so a rename by path is the one that starts from the working folder.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn atomic_noclobber_rename_impl(
    from: &Path,
    to: &Path,
    longest_wait: std::time::Duration,
) -> io::Result<()> {
    rename_to_a_free_name_at(at::WORKING_FOLDER, from, to, longest_wait)
}

#[cfg(target_os = "macos")]
fn while_no_move_goes_into_impl<T>(
    folder: &Path,
    action: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    // On a share, and in a folder that this process may not open, no move
    // relies on a file in the folder.
    let is_refused = std::fs::File::open(folder)
        .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied);
    if is_refused || !is_on_a_disk_of_this_device(at::WORKING_FOLDER, folder)? {
        return action();
    }
    let mut action = Some(action);
    let answer = alone_in(
        at::WORKING_FOLDER,
        folder,
        std::time::Duration::from_secs(1),
        || {
            action
                .take()
                .map_or(Err(io::ErrorKind::Other.into()), |action| action())
        },
    );
    match (answer, action) {
        // The volume takes no lock, so no move there relies on a file in
        // the folder either.
        (Err(error), Some(action)) if volume_has_no_noclobber_rename(&error) => action(),
        (answer, _) => answer,
    }
}

#[cfg(not(target_os = "macos"))]
fn while_no_move_goes_into_impl<T>(
    _folder: &Path,
    action: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    action()
}

fn rename_within(from: &Path, to: &Path, longest_wait: std::time::Duration) -> io::Result<()> {
    // A folder cannot go into itself. Refused here, before a fallback
    // that claims the new name could make a folder inside the old one.
    goes_not_into_itself(from, to)?;
    #[cfg(all(target_os = "macos", any(test, feature = "copy-hook")))]
    if a_share::is_pretended(to) && to.symlink_metadata().is_err() {
        return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
    }
    atomic_noclobber_rename_impl(from, to, longest_wait)
}

fn goes_not_into_itself(from: &Path, to: &Path) -> io::Result<()> {
    if to != from && to.starts_with(from) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the new path is inside the old one",
        ));
    }
    Ok(())
}

/// Whether `error` of [`atomic_noclobber_rename`] says that the volume has
/// no such rename. macOS gives that for a network share (SMB, NFS), and
/// only when the name is free: a taken one gives
/// [`io::ErrorKind::AlreadyExists`] there too. The other systems give a
/// file its new name as a hard link then, and a volume with no hard links
/// either refuses the rename.
#[cfg(target_os = "macos")]
pub fn volume_has_no_noclobber_rename(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ENOTSUP)
}

#[cfg(not(target_os = "macos"))]
pub fn volume_has_no_noclobber_rename(_error: &io::Error) -> bool {
    false
}

/// [`atomic_noclobber_rename`] for a file or a folder of the local side. A
/// network share of a Mac has no such call and answers with an error for each
/// name that is free. There a question to the server and a plain rename take
/// its place. What another device saves under the name between the two is
/// replaced: they are one round trip apart.
pub fn noclobber_rename_on_this_device(from: &Path, to: &Path) -> io::Result<()> {
    match atomic_noclobber_rename(from, to) {
        Err(error) if volume_has_no_noclobber_rename(&error) => rename_when_free_now(from, to),
        done => done,
    }
}

/// Asks the server for the name `to`, and renames when it is free. Both go
/// through one open folder: another device can put a new folder at the path
/// between the two, and the answer says nothing of that one.
fn rename_when_free_now(from: &Path, to: &Path) -> io::Result<()> {
    let name = Path::new(to.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    let folder = OpenFolder::open(folder_of(to))?;
    if !is_free_now(&folder, name)? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    folder.take_in(from, name)
}

/// Whether `error` of a question to the server ([`OpenFolder::look_at`]) says
/// that the volume does not know a call of it. SMB and NFS know each one.
/// Another volume says only what it says to a plain look, and that counts.
pub fn volume_knows_no_question(error: &io::Error) -> bool {
    volume_has_no_noclobber_rename(error)
        || matches!(
            error.kind(),
            io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
        )
}

/// Whether nothing has the name `name` in `folder` at this moment. The
/// system can remember for up to a minute that a name on a share is free, so
/// this asks the server ([`OpenFolder::look_at`]).
fn is_free_now(folder: &OpenFolder, name: &Path) -> io::Result<bool> {
    match folder.look_at(name, &mut Asked::default()) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => match folder.holds(name) {
            // A link, or a file that this user may not read.
            Ok(true) => Ok(false),
            Ok(false) if volume_knows_no_question(&error) => Ok(true),
            _ => Err(error),
        },
    }
}

/// [`noclobber_rename_on_this_device`] for a temporary name of Vapor, which
/// nobody else takes.
pub fn rename_to_a_name_of_vapor(from: &Path, to: &Path) -> io::Result<()> {
    match atomic_noclobber_rename(from, to) {
        Err(error) if volume_has_no_noclobber_rename(&error) => std::fs::rename(from, to),
        done => done,
    }
}

/// The file that has the name `path` at this moment. On a network share of a
/// Mac the system can still know the file that another one replaced, so this
/// asks the server there, and it is an error when another device has the file
/// open to write ([`OpenFolder::look_at_file`]).
pub fn node_now_at(path: &Path) -> io::Result<Option<NodeId>> {
    let metadata = if a_look_can_be_old_in(folder_of(path)) {
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let folder = OpenFolder::open(folder_of(path))?;
        folder.look_at_file(Path::new(name))?.1
    } else {
        path.symlink_metadata()?
    };
    Ok(node_of_metadata(&metadata))
}

/// Whether what the system knows of `folder` can be up to a minute old,
/// because another device can change it: a network share of a Mac. `true`
/// when nobody can say.
fn a_look_can_be_old_in(folder: &Path) -> bool {
    #[cfg(any(test, feature = "copy-hook"))]
    if a_share::is_pretended(folder) {
        return true;
    }
    cfg!(target_os = "macos")
        && std::fs::File::open(folder).map_or(true, |folder| is_on_a_shared_volume(&folder))
}

/// Makes the folders of a test behave as ones on a network share: a Mac
/// has no rename there that refuses a taken name, and nobody can say what
/// the change time of an entry means.
#[cfg(any(test, feature = "copy-hook"))]
pub mod a_share {
    use std::cell::{Cell, RefCell};
    use std::ffi::OsString;
    use std::io;
    use std::path::{Path, PathBuf};

    /// What another device did, and the name whose question shows it.
    type Deed = (OsString, Box<dyn FnOnce()>);

    thread_local! {
        static PRETENDED: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
        static AT_A_QUESTION: RefCell<Vec<Deed>> = const { RefCell::new(Vec::new()) };
        static KNOWS_NO_QUESTION: Cell<bool> = const { Cell::new(false) };
    }

    /// Each folder is on a share from now on, on this thread.
    pub fn pretend() {
        pretend_under(Path::new(""));
    }

    /// Only `folder` is on one. The cloud folder of a test is on a disk.
    pub fn pretend_under(folder: &Path) {
        PRETENDED.set(Some(folder.to_path_buf()));
    }

    /// Another device saves a new file as `path`, also over one that is
    /// there. This one finds it when it asks the server for that name, from
    /// this thread.
    pub fn another_device_saves(path: &Path, body: &[u8]) {
        let (path, body) = (path.to_path_buf(), body.to_vec());
        at_the_question_for(&path.clone(), move || {
            let new = path.with_file_name("saved-on-another-device");
            std::fs::write(&new, body).expect("the file of the other device");
            std::fs::rename(&new, &path).expect("its name");
        });
    }

    /// Runs `deed` when this thread asks the server for the name of `path`.
    pub fn at_the_question_for(path: &Path, deed: impl FnOnce() + 'static) {
        let name = path.file_name().expect("a name").to_os_string();
        AT_A_QUESTION.with_borrow_mut(|deeds| deeds.push((name, Box::new(deed))));
    }

    /// The question to the server for the name `name`.
    pub(super) fn the_server_is_asked_for(name: &Path) {
        for (asked, deed) in AT_A_QUESTION.take() {
            if name.file_name() == Some(asked.as_os_str()) {
                deed();
            } else {
                AT_A_QUESTION.with_borrow_mut(|deeds| deeds.push((asked, deed)));
            }
        }
    }

    /// The volume does not know a call of the question from now on, on this
    /// thread.
    pub fn knows_no_question() {
        KNOWS_NO_QUESTION.set(true);
    }

    /// The question to the server for a folder.
    pub(super) fn a_folder_is_asked_for() -> io::Result<()> {
        match KNOWS_NO_QUESTION.get() {
            true => Err(io::ErrorKind::Unsupported.into()),
            false => Ok(()),
        }
    }

    pub(super) fn is_pretended(path: &Path) -> bool {
        PRETENDED.with_borrow(|under| under.as_ref().is_some_and(|under| path.starts_with(under)))
    }

    #[cfg(all(test, target_os = "macos"))]
    type Answer = Box<dyn FnOnce() -> std::io::Result<()>>;

    #[cfg(all(test, target_os = "macos"))]
    thread_local! {
        static ANSWER: RefCell<Option<Answer>> = const { RefCell::new(None) };
    }

    /// The next folder that the server is asked for is on a share, and
    /// `answer` runs at that moment: it makes what another device put there
    /// and this one did not know yet, or says why the question fails.
    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn answer_with(answer: impl FnOnce() -> std::io::Result<()> + 'static) {
        ANSWER.set(Some(Box::new(answer)));
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn the_server_answers() -> Option<std::io::Result<()>> {
        ANSWER.take().map(|answer| answer())
    }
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
    #[cfg(all(target_os = "macos", any(test, feature = "copy-hook")))]
    if a_share::is_pretended(b) {
        return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
    }
    atomic_swap_impl(a, b)
}

/// `renamex_np(RENAME_SWAP)`, which APFS knows.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn atomic_swap_impl(a: &Path, b: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if !volume_knows(
        at::WORKING_FOLDER,
        folder_of(b),
        libc::VOL_CAP_INT_RENAME_SWAP,
    )? {
        return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
    }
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

/// [`make_durable`] for a copy at `path` that the caller does not hold
/// open: a file, or a folder with all that it holds. Each file and, on
/// Unix, each folder goes to the drive, and then one flush of the drive
/// covers them all, so a copy of many files pays one flush. A link
/// holds nothing of its own. On Windows a folder does not open as a
/// file, so there the content of each file is durable, and the names in
/// a folder are not.
pub fn make_tree_durable(path: &Path) -> io::Result<()> {
    sync_tree(path)?;
    // The folder that holds the copy is on its drive, also when the copy
    // is a link that leads nowhere.
    flush_the_drive_of(folder_of(path))
}

/// Makes the name `path` durable in its folder after a rename put it
/// there: the folder goes to the drive, then one flush of the drive. On
/// Windows it does nothing, for the reason that [`make_tree_durable`]
/// gives.
pub fn make_name_durable(path: &Path) -> io::Result<()> {
    let folder = folder_of(path);
    sync_folder(folder)?;
    flush_the_drive_of(folder)
}

fn folder_of(path: &Path) -> &Path {
    path.parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn sync_tree(path: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_file() {
        return sync_file(path);
    }
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? {
            sync_tree(&entry?.path())?;
        }
        return sync_folder(path);
    }
    Ok(())
}

/// `fsync` needs no right to write.
#[cfg(unix)]
fn sync_file(path: &Path) -> io::Result<()> {
    sync_to_drive(&std::fs::File::open(path)?)
}

/// `FlushFileBuffers` needs a handle that can write, and a file with the
/// read-only attribute gives none: the attribute is off for the flush
/// only.
#[cfg(windows)]
// Here `set_readonly(false)` clears that attribute; the lint is about
// the mode bits of Unix.
#[allow(clippy::permissions_set_readonly_false)]
fn sync_file(path: &Path) -> io::Result<()> {
    let flush = || sync_to_drive(&std::fs::OpenOptions::new().write(true).open(path)?);
    let mut permissions = std::fs::symlink_metadata(path)?.permissions();
    if !permissions.readonly() {
        return flush();
    }
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions.clone())?;
    let flushed = flush();
    permissions.set_readonly(true);
    flushed.and(std::fs::set_permissions(path, permissions))
}

#[cfg(unix)]
fn sync_folder(path: &Path) -> io::Result<()> {
    sync_to_drive(&std::fs::File::open(path)?)
}

#[cfg(windows)]
fn sync_folder(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(target_os = "macos")]
fn flush_the_drive_of(path: &Path) -> io::Result<()> {
    flush_the_drive(&std::fs::File::open(path)?)
}

/// `fsync` on Linux and `FlushFileBuffers` on Windows flush the drive
/// too.
#[cfg(not(target_os = "macos"))]
fn flush_the_drive_of(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn make_durable_impl(file: &std::fs::File) -> io::Result<()> {
    file.sync_all()?;
    // The flush of a disk in memory takes no time. A save by a program right after this
    // file lands has to get a later time than the last write here.
    wait_for_the_next_change_time(file);
    Ok(())
}

#[cfg(target_os = "macos")]
fn make_durable_impl(file: &std::fs::File) -> io::Result<()> {
    sync_to_drive(file)?;
    flush_the_drive(file)
}

/// One flush of the drive that holds `file`. It covers every file that
/// [`sync_to_drive`] moved to that drive before the call.
#[cfg(target_os = "macos")]
fn flush_the_drive(file: &std::fs::File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let device = file.metadata()?.dev();
    drive_flushes(device).flushed_after_now(|| file.sync_all())
}

/// `fsync` on Linux and `FlushFileBuffers` on Windows: the content goes
/// to the drive, and the drive writes it.
#[cfg(not(target_os = "macos"))]
fn sync_to_drive(file: &std::fs::File) -> io::Result<()> {
    file.sync_all()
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

/// `renamex_np(RENAME_EXCL)` on APFS and HFS+. On a disk of this device
/// that does not know the call: a look at the name and a plain rename.
#[cfg(target_os = "macos")]
fn rename_to_a_free_name_at(
    base: at::Base<'_>,
    from: &Path,
    to: &Path,
    longest_wait: std::time::Duration,
) -> io::Result<()> {
    noclobber_or_plain(
        base,
        from,
        to,
        longest_wait,
        || rename_exclusively(base, from, to),
        || is_on_a_disk_of_this_device(base, folder_of(to)),
        || at::rename(base, from, to),
    )
}

/// What `RENAME_EXCL` answers on macOS 27 where the volume does not know
/// it: `EEXIST` for a taken name, and `ENOTSUP` for a free one, or when
/// only the capitals of the name change. macOS 26 is not trusted to
/// answer so ([`volume_knows`]), so the look is made here.
#[cfg(target_os = "macos")]
fn look_at_the_new_name(base: at::Base<'_>, from: &Path, to: &Path) -> io::Result<()> {
    let source = at::stat(base, from)?;
    match at::stat(base, to) {
        Ok(there) if !is_one_entry(from, &source, to, &there) => {
            Err(io::Error::from_raw_os_error(libc::EEXIST))
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Err(io::Error::from_raw_os_error(libc::ENOTSUP)),
    }
}

/// Whether `from` and `to` are two spellings of one entry. The number of
/// an empty file on exFAT and FAT32 is made up, so the names and the times
/// count too: `straße` and `strasse` have one key here and are two files
/// there.
#[cfg(target_os = "macos")]
fn is_one_entry(from: &Path, source: &libc::stat, to: &Path, there: &libc::stat) -> bool {
    let name = |path: &Path| {
        path.file_name()
            .map(|name| vapor_shared::paths::fold_name_fully(&name.to_string_lossy()))
    };
    let state = |entry: &libc::stat| {
        (
            (entry.st_dev, entry.st_ino),
            (entry.st_birthtime, entry.st_birthtime_nsec),
            (entry.st_mtime, entry.st_mtime_nsec),
        )
    };
    folder_of(from) == folder_of(to) && name(from) == name(to) && state(source) == state(there)
}

/// `exclusive`, and `plain` when the volume does not know that call.
///
/// `ENOTSUP` says that the name is free, or that it is the same entry in
/// other capitals: a taken one gives `EEXIST` on every volume. A source on
/// another volume is refused by the rename itself. A name
/// claimed with an empty file would close no more of the gap, because
/// the claim and the rename over it are two steps too, and a stop
/// between them leaves an empty file under a name of the user.
///
/// Two renames of Vapor to one free name would both get that answer, and
/// the second plain rename would replace the file of the first. So the
/// folder is locked, and `exclusive` looks at the name again under the
/// lock.
///
/// A file of Vapor holds the folder meanwhile. When a folder is removed
/// in the moment of a rename into it, exFAT answers that the rename
/// worked, and the file is gone. The same holds for a rename with the open
/// folder that gets the file, so both names are paths from `base`, and the
/// system looks the folder up at the rename. When `base` gets the file
/// itself, the source is under it, so nobody can have removed it.
///
/// A network share keeps the error. Another device can write there at
/// the same moment, and what the client knows about a name can be old.
#[cfg(target_os = "macos")]
fn noclobber_or_plain(
    base: at::Base<'_>,
    from: &Path,
    to: &Path,
    longest_wait: std::time::Duration,
    exclusive: impl Fn() -> io::Result<()>,
    is_on_a_disk_of_this_device: impl FnOnce() -> io::Result<bool>,
    plain: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let lacks_the_call = |error: &io::Error| error.raw_os_error() == Some(libc::ENOTSUP);
    match exclusive() {
        Err(error) if lacks_the_call(&error) => {
            if !is_on_a_disk_of_this_device()? {
                return Err(error);
            }
            let folder = folder_of(to);
            alone_in(base, folder, longest_wait, || {
                // The file itself holds the folder when it is there.
                let _hold = if folder_of(from) == folder {
                    None
                } else {
                    Some(Hold::on(base, folder)?)
                };
                match exclusive() {
                    Err(error) if lacks_the_call(&error) => plain(),
                    answer => answer,
                }
            })
        }
        answer => answer,
    }
}

/// An empty file that keeps a folder in place: no call removes a folder
/// that holds something. It goes when this is dropped. One that a stop
/// leaves is a temp file like the others.
#[cfg(target_os = "macos")]
struct Hold<'a> {
    base: at::Base<'a>,
    path: PathBuf,
}

#[cfg(target_os = "macos")]
impl<'a> Hold<'a> {
    fn on(base: at::Base<'a>, folder: &Path) -> io::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let hold = loop {
            let path = folder.join(format!(
                "{}{}-{}",
                vapor_shared::constants::provider::HOLD_FILE_PREFIX,
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            let new = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
            match at::open(base, &path, new) {
                Ok(_) => break Self { base, path },
                // Left by a process that had this number before.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        };
        // A file that is made in the moment in which its folder goes is
        // lost in the same way, and the answer is no error either.
        at::open(base, &hold.path, libc::O_RDONLY)?;
        Ok(hold)
    }
}

#[cfg(target_os = "macos")]
impl Drop for Hold<'_> {
    fn drop(&mut self) {
        let _ = one_volume::c_name(self.path.as_os_str())
            .and_then(|path| one_volume::unlink_at(&self.base, &path, 0));
    }
}

/// Runs `action` while no other thread and no other process of Vapor
/// runs one in the folder at `folder`. When it stays locked for longer
/// than `longest_wait`, by another program for example, `action` does
/// not run and the error is [`io::ErrorKind::WouldBlock`].
///
/// The lock is on an open folder, and another one can take its path
/// before the lock is there. That one has a lock of its own, so the
/// folder is opened again.
#[cfg(target_os = "macos")]
fn alone_in<T>(
    base: at::Base<'_>,
    folder: &Path,
    longest_wait: std::time::Duration,
    action: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let start = std::time::Instant::now();
    let open_the_folder = || {
        let open = at::open(base, folder, libc::O_RDONLY);
        #[cfg(test)]
        tell_the_test(Moment::Opened);
        open
    };
    let mut open = open_the_folder()?;
    let mut waits = 0;
    loop {
        let lock = open.try_lock();
        #[cfg(test)]
        let lock = if TAKES_NO_LOCK.get() {
            Err(std::fs::TryLockError::Error(
                io::ErrorKind::Unsupported.into(),
            ))
        } else {
            lock
        };
        match lock {
            Ok(()) => match is_at(&open, base, folder) {
                Ok(true) => break,
                Ok(false) => {
                    let _ = open.unlock();
                    open = open_the_folder()?;
                }
                Err(error) => {
                    let _ = open.unlock();
                    return Err(error);
                }
            },
            // The folder that another program locks can be moved away
            // meanwhile, and the one at the path is free.
            Err(std::fs::TryLockError::WouldBlock) => {
                if waits % 20 == 19 && !is_at(&open, base, folder)? {
                    open = open_the_folder()?;
                }
            }
            // Without a lock there is no such rename: the caller takes the
            // way for a network share.
            Err(std::fs::TryLockError::Error(error)) if takes_no_lock(&error) => {
                return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
        if start.elapsed() >= longest_wait {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        #[cfg(test)]
        tell_the_test(Moment::Waits);
        // A move holds the folder for some milliseconds. Many that wait
        // together ask less often.
        std::thread::sleep(std::time::Duration::from_millis(if waits < 20 {
            1
        } else {
            5
        }));
        waits += 1;
    }
    let answer = action();
    // A child that this process starts holds a copy of the open folder
    // until its exec, so only an explicit unlock frees the lock at once.
    let _ = open.unlock();
    answer
}

/// Whether `open` is the folder at `path`. FAT32 can give a folder the
/// number of one that was removed, so the times of their making count
/// too.
#[cfg(target_os = "macos")]
fn is_at(open: &std::fs::File, base: at::Base<'_>, path: &Path) -> io::Result<bool> {
    let there = at::open(base, path, libc::O_RDONLY)?.metadata()?;
    let open = open.metadata()?;
    Ok(node_of_metadata(&open) == node_of_metadata(&there)
        && open.created().ok() == there.created().ok())
}

/// A moment in [`alone_in`] at which a test acts as another program.
#[cfg(all(test, target_os = "macos"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Moment {
    Opened,
    Waits,
}

#[cfg(all(test, target_os = "macos"))]
type AtAMoment = Box<dyn FnMut(Moment)>;

#[cfg(all(test, target_os = "macos"))]
thread_local! {
    static AT_A_MOMENT: std::cell::RefCell<Option<AtAMoment>> =
        const { std::cell::RefCell::new(None) };
    /// No folder takes a lock while this is set.
    static TAKES_NO_LOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(all(test, target_os = "macos"))]
fn tell_the_test(moment: Moment) {
    AT_A_MOMENT.with(|hook| {
        if let Some(hook) = &mut *hook.borrow_mut() {
            hook(moment);
        }
    });
}

/// Whether the volume of `folder` says that it knows `call`, one of the
/// `VOL_CAP_INT_RENAME_*` flags. The answer of the call itself is no
/// proof: on macOS 26, FAT32 answers an exchange of two files with OK and
/// makes a plain rename, and one of the two files is gone. A question
/// that fails is no answer: the error comes back, and nothing is renamed.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn volume_knows(base: at::Base<'_>, folder: &Path, call: libc::attrgroup_t) -> io::Result<bool> {
    use std::os::fd::AsRawFd;

    #[repr(C)]
    struct Reply {
        length: u32,
        abilities: libc::vol_capabilities_attr_t,
    }
    let path = one_volume::c_name(folder.as_os_str())?;
    let mut asked = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_CAPABILITIES,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut reply = std::mem::MaybeUninit::<Reply>::zeroed();
    // SAFETY: `path` is NUL-terminated, `asked` is a whole attribute list,
    // and `reply` has room for the bytes that the call may write. These
    // three and `base` live for the duration of the call.
    let rc = unsafe {
        libc::getattrlistat(
            base.as_raw_fd(),
            path.as_ptr(),
            std::ptr::from_mut(&mut asked).cast(),
            reply.as_mut_ptr().cast(),
            size_of::<Reply>(),
            0,
        )
    };
    if rc != 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            // The filesystem does not know the question.
            Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL) => Ok(false),
            _ => Err(error),
        };
    }
    // SAFETY: the buffer began as zeroes, which is a valid `Reply`, a
    // struct of integers.
    let reply = unsafe { reply.assume_init() };
    let (said, valid) = (reply.abilities.capabilities, reply.abilities.valid);
    let calls = libc::VOL_CAPABILITIES_INTERFACES;
    Ok(reply.length as usize >= size_of::<Reply>() && said[calls] & valid[calls] & call != 0)
}

/// Whether the volume of `folder` is local, as the system says.
#[cfg(target_os = "macos")]
fn is_on_a_disk_of_this_device(base: at::Base<'_>, folder: &Path) -> io::Result<bool> {
    at::open(base, folder, libc::O_RDONLY).map(|open| !is_on_a_shared_volume(&open))
}

/// The rename that fails when `to` has a file or a folder, and only on a
/// volume that says that it knows the call. On another one nothing is
/// renamed, and the answer is the one of [`look_at_the_new_name`].
#[cfg(target_os = "macos")]
fn rename_exclusively(base: at::Base<'_>, from: &Path, to: &Path) -> io::Result<()> {
    if !volume_knows(base, folder_of(to), libc::VOL_CAP_INT_RENAME_EXCL)? {
        return look_at_the_new_name(base, from, to);
    }
    or_look(base, from, to, || {
        at::call_rename_exclusively(base, from, to)
    })
}

/// `call`, and a look at the name when it answers that the volume does
/// not know it. The volume said that it does, so `ENOTSUP` is no word
/// about the name.
#[cfg(target_os = "macos")]
fn or_look(
    base: at::Base<'_>,
    from: &Path,
    to: &Path,
    call: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    match call() {
        Err(error) if error.raw_os_error() == Some(libc::ENOTSUP) => {
            look_at_the_new_name(base, from, to)
        }
        answer => answer,
    }
}

/// `renameat2(RENAME_NOREPLACE)`: atomic no-clobber rename on Linux.
/// Filesystems / kernels without support report `EINVAL` / `ENOSYS`,
/// where the link-based fallback still provides the no-clobber
/// guarantee (inotify does not share FSEvents' node-bound tracking, so
/// the fallback is watch-safe there).
#[cfg(target_os = "linux")]
fn rename_to_a_free_name_at(
    base: at::Base<'_>,
    from: &Path,
    to: &Path,
    _longest_wait: std::time::Duration,
) -> io::Result<()> {
    match at::call_rename_exclusively(base, from, to) {
        Err(error) if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) => {
            claim_and_rename(base, from, to)
        }
        answer => answer,
    }
}

/// A file gets its new name as a hard link. A folder has none: the name is
/// claimed with an empty folder, and the rename takes the place of that
/// one. Both fail when the name is taken, and a rename that fails gives
/// the claim up.
#[cfg(target_os = "linux")]
fn claim_and_rename(base: at::Base<'_>, from: &Path, to: &Path) -> io::Result<()> {
    let (from_name, to_name) = (
        one_volume::c_name(from.as_os_str())?,
        one_volume::c_name(to.as_os_str())?,
    );
    let mode = one_volume::stat_at(&base, &from_name)?.st_mode;
    if mode & libc::S_IFMT == libc::S_IFDIR {
        one_volume::mkdir_at(&base, &to_name)?;
        return at::rename(base, from, to).inspect_err(|_| {
            let _ = one_volume::unlink_at(&base, &to_name, libc::AT_REMOVEDIR);
        });
    }
    at::link(base, from, to)?;
    let _ = one_volume::unlink_at(&base, &from_name, 0);
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn atomic_noclobber_rename_impl(
    from: &Path,
    to: &Path,
    _longest_wait: std::time::Duration,
) -> io::Result<()> {
    link_based_noclobber(from, to)
}

/// `link` + `unlink` is atomic no-clobber everywhere hard links exist, at
/// the cost of node-bound watcher tracking (see the module docs):
/// acceptable only where no atomic-rename API is available.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn link_based_noclobber(from: &Path, to: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(from)?.is_dir() {
        return folder_noclobber(from, to);
    }
    std::fs::hard_link(from, to)?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// On Windows a rename does not take the place of a folder. The claim
/// shows that the name is free and is given up just before the rename.
/// Nothing at the name is this function's after that, so a rename that
/// fails leaves the name as it is: what is there belongs to whoever
/// took the name in that instant.
#[cfg(windows)]
fn folder_noclobber(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir(to)?;
    crate::fs_ops::remove_empty_folder(to)?;
    std::fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_that_a_privacy_rule_refuses_is_told_from_permissions() {
        #[cfg(unix)]
        for (number, expected) in [
            (
                libc::EPERM,
                if cfg!(target_os = "macos") {
                    Refusal::Macos
                } else {
                    Refusal::Permissions
                },
            ),
            (libc::EACCES, Refusal::Permissions),
        ] {
            let error = io::Error::from_raw_os_error(number);
            assert_eq!(Refusal::of_a_read(&error), Some(expected), "{error}");
        }
        let refused = io::Error::from(io::ErrorKind::PermissionDenied);
        assert_eq!(Refusal::of_a_read(&refused), Some(Refusal::Permissions));
        assert_eq!(Refusal::of_a_read(&io::ErrorKind::NotFound.into()), None);
        for refusal in [Refusal::Macos, Refusal::Permissions] {
            assert_eq!(Refusal::named(refusal.cause()), Some(refusal));
            assert_eq!(Refusal::hinted_in(&refusal.words()), Some(refusal));
        }
    }

    /// A locked folder refuses a new entry, a rename, and a removal with the
    /// number of a privacy rule. System Settings has nothing to allow there.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_change_that_a_locked_folder_refuses_is_no_privacy_rule() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let folder = dir.path().join("Docs");
        std::fs::create_dir(&folder).expect("folder");
        std::fs::write(folder.join("a.txt"), b"a").expect("file");
        let flag = |flag: &str| {
            let set = std::process::Command::new("/usr/bin/chflags")
                .arg(flag)
                .arg(&folder)
                .status();
            assert!(set.expect("chflags").success(), "{flag}");
        };
        flag("uchg");
        let refused = [
            std::fs::create_dir(folder.join("new")),
            std::fs::rename(folder.join("a.txt"), folder.join("b.txt")),
            std::fs::remove_file(folder.join("a.txt")),
        ];
        let listed = std::fs::read_dir(&folder).is_ok();
        flag("nouchg");
        assert!(listed, "a locked folder can be read");
        for error in refused.map(|done| done.expect_err("the folder is locked")) {
            assert_eq!(error.raw_os_error(), Some(libc::EPERM), "{error}");
            assert_eq!(Refusal::of_a_change(&error, &folder), None, "{error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_change_that_permissions_refuse_names_them() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let folder = dir.path().join("Docs");
        std::fs::create_dir(&folder).expect("folder");
        let mode = |mode| {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).expect("mode");
        };
        mode(0o500);
        let made = std::fs::create_dir(folder.join("new"));
        mode(0o700);
        // Nothing refuses the root user.
        if let Err(error) = made {
            assert_eq!(
                Refusal::of_a_change(&error, &folder),
                Some(Refusal::Permissions)
            );
        }
    }

    /// Any name keeps a folder, also one that macOS takes for its own.
    #[test]
    fn only_an_empty_folder_is_removed_as_one() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let folder = dir.path().join("Docs");
        for name in ["._notes.txt", ".DS_Store", "a.txt"] {
            std::fs::create_dir(&folder).expect("folder");
            std::fs::write(folder.join(name), b"mine").expect("file");
            let error = remove_empty_folder(&folder).expect_err("the folder holds a file");
            assert_eq!(error.kind(), io::ErrorKind::DirectoryNotEmpty, "{name}");
            let kept = std::fs::read(folder.join(name)).expect("the file stays");
            assert_eq!(kept, b"mine", "{name}");
            std::fs::remove_file(folder.join(name)).expect("clean up");
            remove_empty_folder(&folder).expect("nothing is in it");
            assert!(!folder.exists(), "{name}");
        }
        let error = remove_empty_folder(&folder).expect_err("no folder is there");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn an_entry_may_be_made_only_in_a_folder_that_lets_this_process_write() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let mode = |mode| {
            let permissions = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(dir.path(), permissions).expect("mode");
        };
        // A folder can take an entry and show none.
        for writable in [0o700, 0o300] {
            mode(writable);
            let answer = may_make_an_entry_in(dir.path());
            assert!(answer.is_ok(), "{writable:o}: {answer:?}");
        }
        mode(0o500);
        let refused = may_make_an_entry_in(dir.path());
        mode(0o700);
        assert_eq!(
            refused.expect_err("read only").kind(),
            io::ErrorKind::PermissionDenied
        );
        let gone = may_make_an_entry_in(&dir.path().join("gone"));
        assert_eq!(gone.expect_err("gone").kind(), io::ErrorKind::NotFound);
        assert_eq!(std::fs::read_dir(dir.path()).expect("list").count(), 0);
    }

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
        #[cfg(target_os = "linux")]
        let folder_noclobber =
            |from: &Path, to: &Path| claim_and_rename(at::WORKING_FOLDER, from, to);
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
    fn a_tree_and_its_name_made_durable_keep_what_they_hold_and_a_read_only_file_stays_so() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let copy = dir.path().join("copy");
        std::fs::create_dir_all(copy.join("inner")).expect("folders");
        std::fs::write(copy.join("a.txt"), b"a").expect("a");
        let locked = copy.join("inner").join("locked.txt");
        std::fs::write(&locked, b"locked").expect("locked");
        let mut permissions = std::fs::metadata(&locked).expect("metadata").permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&locked, permissions).expect("read-only");

        #[cfg(unix)]
        {
            let link = copy.join("link");
            std::os::unix::fs::symlink("nowhere", &link).expect("a link that leads nowhere");
            make_tree_durable(&link).expect("a link alone");
        }
        make_tree_durable(&copy).expect("the folder");
        make_tree_durable(&copy.join("a.txt")).expect("one file");
        make_name_durable(&copy).expect("the name");

        assert_eq!(std::fs::read(copy.join("a.txt")).expect("a"), b"a");
        assert_eq!(std::fs::read(&locked).expect("locked"), b"locked");
        assert!(
            std::fs::metadata(&locked)
                .expect("metadata")
                .permissions()
                .readonly(),
            "the flush must leave a read-only file read-only"
        );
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

    /// The plain rename can replace a file, so it follows only when the
    /// system said that the name is free and that the volume lacks the
    /// other call, and only where no other device writes.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_plain_rename_follows_only_on_a_disk_of_this_device_that_lacks_the_call() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let run = |exclusive: Option<i32>, local: bool, plain: Option<i32>| {
            let answer = |error: Option<i32>| {
                error.map_or(Ok(()), |code| Err(io::Error::from_raw_os_error(code)))
            };
            let renamed = std::cell::Cell::new(false);
            let answer = noclobber_or_plain(
                at::WORKING_FOLDER,
                &dir.path().join("staged"),
                &dir.path().join("report.txt"),
                std::time::Duration::ZERO,
                || answer(exclusive),
                || Ok(local),
                || {
                    renamed.set(true);
                    answer(plain)
                },
            );
            (
                answer.err().and_then(|error| error.raw_os_error()),
                renamed.get(),
            )
        };
        assert_eq!(run(None, true, None), (None, false));
        assert_eq!(run(Some(libc::ENOTSUP), true, None), (None, true));
        assert_eq!(
            run(Some(libc::ENOTSUP), true, Some(libc::EIO)),
            (Some(libc::EIO), true)
        );
        assert_eq!(
            run(Some(libc::ENOTSUP), false, None),
            (Some(libc::ENOTSUP), false),
            "another device can write to a share"
        );
        for refused in [
            libc::EEXIST,
            libc::ENOENT,
            libc::EXDEV,
            libc::EINVAL,
            libc::EIO,
        ] {
            assert_eq!(run(Some(refused), true, None), (Some(refused), false));
        }
    }

    /// A wait that only a hang outlasts.
    #[cfg(target_os = "macos")]
    const PATIENCE: std::time::Duration = std::time::Duration::from_secs(60);

    /// `RENAME_EXCL` as exFAT and FAT32 answer it.
    #[cfg(target_os = "macos")]
    fn as_a_card_answers(to: &Path) -> io::Result<()> {
        Err(io::Error::from_raw_os_error(if to.exists() {
            libc::EEXIST
        } else {
            libc::ENOTSUP
        }))
    }

    /// Two renames of Vapor hear at the same moment that one name is
    /// free: one gets it, and the file of the other stays at its place.
    #[cfg(target_os = "macos")]
    #[test]
    fn of_two_renames_to_one_free_name_on_a_card_the_second_is_refused() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let to = dir.path().join("report.txt");
        let sources = ["one", "two"].map(|name| {
            let from = dir.path().join(name);
            std::fs::write(&from, name).expect("source");
            (name, from)
        });
        let both_heard = std::sync::Barrier::new(2);
        let answers = std::thread::scope(|scope| {
            sources
                .map(|(name, from)| {
                    let (to, both_heard) = (&to, &both_heard);
                    scope.spawn(move || {
                        let heard = std::cell::Cell::new(false);
                        let answer = noclobber_or_plain(
                            at::WORKING_FOLDER,
                            &from,
                            to,
                            PATIENCE,
                            || {
                                let answer = as_a_card_answers(to);
                                if !heard.replace(true) {
                                    both_heard.wait();
                                }
                                answer
                            },
                            || Ok(true),
                            || std::fs::rename(&from, to),
                        );
                        (name, from, answer.map_err(|error| error.kind()))
                    })
                })
                .map(|rename| rename.join().expect("rename"))
        });
        let ([
            (won, _, Ok(())),
            (lost, kept, Err(io::ErrorKind::AlreadyExists)),
        ]
        | [
            (lost, kept, Err(io::ErrorKind::AlreadyExists)),
            (won, _, Ok(())),
        ]) = &answers
        else {
            panic!("one rename gets the name and the other is refused: {answers:?}");
        };
        assert_eq!(std::fs::read_to_string(&to).expect("winner"), *won);
        assert_eq!(std::fs::read_to_string(kept).expect("loser"), *lost);
    }

    /// The lock is on the folder itself, so a second process of Vapor
    /// meets it too.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_plain_rename_holds_the_folder_and_does_not_wait_for_it_without_end() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let to = dir.path().join("report.txt");
        let is_locked = || {
            let folder = std::fs::File::open(dir.path()).expect("folder");
            let is_locked = folder.try_lock().is_err();
            let _ = folder.unlock();
            is_locked
        };
        let held = std::cell::Cell::new(None);
        let rename = |longest_wait| {
            noclobber_or_plain(
                at::WORKING_FOLDER,
                &dir.path().join("staged"),
                &to,
                longest_wait,
                || as_a_card_answers(&to),
                || Ok(true),
                || {
                    held.set(Some(is_locked()));
                    Ok(())
                },
            )
        };
        rename(std::time::Duration::ZERO).expect("rename");
        assert_eq!(held.take(), Some(true));
        assert!(!is_locked(), "the folder is free after the rename");

        let other = std::fs::File::open(dir.path()).expect("folder");
        other.lock().expect("lock of another program");
        let error = rename(std::time::Duration::ZERO).expect_err("the folder is locked");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(held.take(), None, "no rename without the lock");

        AT_A_MOMENT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |moment| {
                if moment == Moment::Waits {
                    other.unlock().expect("unlock");
                }
            }));
        });
        rename(PATIENCE).expect("rename after the wait");
        assert_eq!(held.take(), Some(true));
    }

    /// The answers on a volume that does not know `RENAME_EXCL`.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_look_at_the_new_name_tells_a_taken_one_from_a_free_one() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let at = |name: &str| dir.path().join(name);
        for name in ["one", "two"] {
            std::fs::write(at(name), "").expect("an empty file");
        }
        std::os::unix::fs::symlink(at("nowhere"), at("link")).expect("link");
        let look = |from: &str, to: &str| {
            look_at_the_new_name(at::WORKING_FOLDER, &at(from), &at(to))
                .expect_err("a look renames nothing")
                .raw_os_error()
        };
        assert_eq!(look("one", "free"), Some(libc::ENOTSUP));
        assert_eq!(look("one", "two"), Some(libc::EEXIST));
        assert_eq!(look("one", "link"), Some(libc::EEXIST));
        assert_eq!(look("gone", "two"), Some(libc::ENOENT));
        // The one entry on a volume that folds case, and a free name on
        // another one.
        assert_eq!(look("one", "ONE"), Some(libc::ENOTSUP));
    }

    /// A question that fails is not the answer "no": the caller could take
    /// a way that replaces a file.
    #[test]
    fn nothing_goes_into_a_folder_that_is_missing() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let (from, to) = (
            dir.path().join("staged"),
            dir.path().join("gone/report.txt"),
        );
        std::fs::write(&from, "the file").expect("source");
        for error in [
            atomic_noclobber_rename(&from, &to).expect_err("no folder"),
            atomic_swap(&from, &to).expect_err("no folder"),
            OpenFolder::open(dir.path())
                .expect("open")
                .rename_to_a_free_name(Path::new("staged"), Path::new("gone/report.txt"))
                .expect_err("no folder"),
        ] {
            #[cfg(windows)]
            if error.kind() == io::ErrorKind::Unsupported {
                continue;
            }
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
        }
        assert!(from.exists());
    }

    /// A volume that says that it knows the call, and then answers that
    /// it does not, says nothing about the name.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_name_is_looked_at_when_a_volume_takes_its_word_back() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let (from, to) = (dir.path().join("staged"), dir.path().join("report.txt"));
        std::fs::write(&from, "new").expect("source");
        let answer = || {
            or_look(at::WORKING_FOLDER, &from, &to, || {
                Err(io::Error::from_raw_os_error(libc::ENOTSUP))
            })
            .expect_err("no such call")
            .raw_os_error()
        };
        assert_eq!(answer(), Some(libc::ENOTSUP));
        std::fs::write(&to, "of another program").expect("taken");
        assert_eq!(answer(), Some(libc::EEXIST));
    }

    /// The rename says that the volume has none, and a removal, which no
    /// move there can meet, runs without the lock.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_disk_that_takes_no_lock_has_no_safe_rename() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let to = dir.path().join("report.txt");
        TAKES_NO_LOCK.set(true);
        let error = noclobber_or_plain(
            at::WORKING_FOLDER,
            &dir.path().join("staged"),
            &to,
            PATIENCE,
            || as_a_card_answers(&to),
            || Ok(true),
            || panic!("a plain rename without the lock"),
        )
        .expect_err("no such rename");
        let removed = while_no_move_goes_into(dir.path(), || Ok("removed"));
        TAKES_NO_LOCK.set(false);
        assert!(volume_has_no_noclobber_rename(&error), "{error}");
        assert_eq!(removed.expect("no lock is needed"), "removed");
    }

    /// Nothing is removed without the lock when nobody can say if the
    /// folder needs it.
    #[cfg(target_os = "macos")]
    #[test]
    fn nothing_is_removed_from_a_folder_that_cannot_be_asked() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let mut is_removed = false;
        let error = while_no_move_goes_into(&dir.path().join("gone"), || {
            is_removed = true;
            Ok(())
        })
        .expect_err("no answer");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(!is_removed);
    }

    /// macOS makes up the number of an empty file on exFAT and FAT32, so
    /// two of them can have one number.
    #[cfg(target_os = "macos")]
    #[test]
    fn two_files_with_one_number_are_one_entry_only_under_one_name() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("Report.txt");
        let file = std::fs::File::create(&path).expect("file");
        let look = || at::stat(at::WORKING_FOLDER, &path).expect("stat");
        let first = look();
        // An earlier time would take the creation time back with it.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        file.set_modified(later).expect("another time");
        let second = look();
        assert_eq!(first.st_birthtime, second.st_birthtime);
        let one_entry = |from: &str, to: &str, there: &libc::stat| {
            is_one_entry(&dir.path().join(from), &first, &dir.path().join(to), there)
        };
        assert!(one_entry("Report.txt", "report.TXT", &first));
        assert!(!one_entry("one.txt", "two.txt", &first));
        assert!(!one_entry("docs/one.txt", "one.txt", &first));
        assert!(!one_entry("straße.txt", "strasse.txt", &second));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_volume_says_which_of_the_two_calls_it_knows() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        for call in [libc::VOL_CAP_INT_RENAME_SWAP, libc::VOL_CAP_INT_RENAME_EXCL] {
            assert!(volume_knows(at::WORKING_FOLDER, dir.path(), call).expect("an answer"));
            // The folder of the devices is no disk, and says so.
            assert!(!volume_knows(at::WORKING_FOLDER, Path::new("/dev"), call).expect("an answer"));
        }
    }

    /// Another folder takes the path before the lock is there: the
    /// rename locks that one, as each other rename to the path does.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_plain_rename_locks_the_folder_that_is_at_the_path() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let (folder, moved) = (dir.path().join("docs"), dir.path().join("moved"));
        std::fs::create_dir(&folder).expect("folder");
        let is_locked = |path: &Path| {
            let folder = std::fs::File::open(path).expect("folder");
            folder.try_lock().is_err()
        };
        let opened = std::rc::Rc::new(std::cell::Cell::new(0));
        AT_A_MOMENT.with(|hook| {
            let (folder, moved, opened) = (folder.clone(), moved.clone(), opened.clone());
            *hook.borrow_mut() = Some(Box::new(move |moment| {
                if moment == Moment::Opened && opened.replace(opened.get() + 1) == 0 {
                    std::fs::rename(&folder, &moved).expect("the folder moves");
                    std::fs::create_dir(&folder).expect("another folder");
                }
            }));
        });
        let held = std::cell::Cell::new(None);
        noclobber_or_plain(
            at::WORKING_FOLDER,
            &folder.join("staged"),
            &folder.join("report.txt"),
            PATIENCE,
            || Err(io::Error::from_raw_os_error(libc::ENOTSUP)),
            || Ok(true),
            || {
                held.set(Some((is_locked(&folder), is_locked(&moved))));
                Ok(())
            },
        )
        .expect("rename");
        assert_eq!(held.take(), Some((true, false)));
        assert_eq!(opened.get(), 2);
    }

    /// The folder goes before the lock is there: the rename says so, and
    /// it does not run.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_plain_rename_into_a_folder_that_was_removed_does_not_run() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let folder = dir.path().join("docs");
        std::fs::create_dir(&folder).expect("folder");
        AT_A_MOMENT.with(|hook| {
            let folder = folder.clone();
            *hook.borrow_mut() = Some(Box::new(move |_| {
                let _ = crate::fs_ops::remove_empty_folder(&folder);
            }));
        });
        let error = noclobber_or_plain(
            at::WORKING_FOLDER,
            &folder.join("staged"),
            &folder.join("report.txt"),
            PATIENCE,
            || Err(io::Error::from_raw_os_error(libc::ENOTSUP)),
            || Ok(true),
            || panic!("a rename into a folder that is gone"),
        )
        .expect_err("no folder");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    /// Nothing removes the folder while a file goes into it, and the file
    /// that sees to it is gone after the move, also after one that fails.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_folder_of_a_plain_rename_cannot_go_while_a_file_goes_into_it() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let folder = dir.path().join("docs");
        std::fs::create_dir(&folder).expect("folder");
        for answer in [None, Some(libc::EIO)] {
            let removal = std::cell::Cell::new(None);
            let renamed = noclobber_or_plain(
                at::WORKING_FOLDER,
                &dir.path().join("staged"),
                &folder.join("report.txt"),
                PATIENCE,
                || Err(io::Error::from_raw_os_error(libc::ENOTSUP)),
                || Ok(true),
                || {
                    removal.set(Some(
                        crate::fs_ops::remove_empty_folder(&folder).map_err(|e| e.kind()),
                    ));
                    answer.map_or(Ok(()), |code| Err(io::Error::from_raw_os_error(code)))
                },
            );
            assert_eq!(renamed.err().and_then(|e| e.raw_os_error()), answer);
            assert_eq!(
                removal.take(),
                Some(Err(io::ErrorKind::DirectoryNotEmpty)),
                "the folder went during the rename"
            );
            assert_eq!(std::fs::read_dir(&folder).expect("folder").count(), 0);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_disk_of_a_temp_folder_is_one_of_this_device() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        assert!(is_on_a_disk_of_this_device(at::WORKING_FOLDER, dir.path()).expect("an answer"));
        is_on_a_disk_of_this_device(at::WORKING_FOLDER, &dir.path().join("gone"))
            .expect_err("no answer");
    }
}

#[cfg(unix)]
mod at;
#[cfg(unix)]
mod one_volume;
mod open_folder;

pub use open_folder::{Asked, OpenFolder};

/// What an operation answers when it stopped at an entry on another
/// volume than the one it works on: a disk mounted inside the folder.
#[derive(Debug)]
pub struct OnAnotherVolume {
    pub path: PathBuf,
    /// The operation looked before it moved anything, so the item was at
    /// its path the whole time.
    pub never_left: bool,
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
            never_left: false,
        },
    )
}

/// The same error of an operation that looked first and moved nothing.
pub fn holds_another_volume(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::ResourceBusy,
        OnAnotherVolume {
            path: path.to_path_buf(),
            never_left: true,
        },
    )
}

/// Whether `error` is the one of [`holds_another_volume`].
pub fn never_left_its_path(error: &io::Error) -> bool {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<OnAnotherVolume>())
        .is_some_and(|stopped| stopped.never_left)
}

/// Whether `error` says that an operation stopped at another volume.
pub fn is_on_another_volume(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<OnAnotherVolume>())
}

/// Why the system refused Vapor a path of the user.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// A privacy rule of macOS, which a person changes in System Settings.
    Macos,
    /// The permissions of the path, or of a folder above it.
    Permissions,
}

impl Refusal {
    /// The refusal of a read of a file, or of a list of a folder; `None` for
    /// an error that is none. macOS answers `EPERM` for a privacy rule and
    /// `EACCES` for permissions, and both have one [`io::ErrorKind`].
    pub fn of_a_read(error: &io::Error) -> Option<Self> {
        if error.kind() != io::ErrorKind::PermissionDenied {
            None
        } else if is_not_permitted(error) {
            Some(Self::Macos)
        } else {
            Some(Self::Permissions)
        }
    }

    /// The refusal of a change in `folder`. `EPERM` says less here, because a
    /// locked file or folder gives it too: a privacy rule is the cause only
    /// when it also refuses the list of the folder.
    pub fn of_a_change(error: &io::Error, folder: &Path) -> Option<Self> {
        if error.kind() == io::ErrorKind::PermissionDenied && is_not_permitted(error) {
            return Self::of_a_list(folder);
        }
        Self::of_a_read(error)
    }

    /// The refusal of a list of `folder`, which this asks for.
    pub fn of_a_list(folder: &Path) -> Option<Self> {
        std::fs::read_dir(folder)
            .err()
            .and_then(|error| Self::of_a_read(&error))
    }

    /// The one that `cause` names ([`Self::cause`]).
    pub fn named(cause: &str) -> Option<Self> {
        [Self::Macos, Self::Permissions]
            .into_iter()
            .find(|refusal| refusal.cause() == cause)
    }

    pub fn cause(self) -> &'static str {
        match self {
            Self::Macos => constants::refusal::MACOS,
            Self::Permissions => constants::refusal::PERMISSIONS,
        }
    }

    /// What a person can do.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Macos => constants::refusal::MACOS_HINT,
            Self::Permissions => constants::refusal::PERMISSIONS_HINT,
        }
    }

    pub fn words(self) -> String {
        format!("{}; {}", self.cause(), self.hint())
    }

    /// The one that a reason with [`Self::hint`] in it is about.
    pub fn hinted_in(reason: &str) -> Option<Self> {
        [Self::Macos, Self::Permissions]
            .into_iter()
            .find(|refusal| reason.contains(refusal.hint()))
    }

    /// Who refuses, as `vapor status --json` names it.
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Macos => constants::refusal::BY_MACOS,
            Self::Permissions => constants::refusal::BY_PERMISSIONS,
        }
    }
}

fn is_not_permitted(error: &io::Error) -> bool {
    #[cfg(target_os = "macos")]
    return error.raw_os_error() == Some(libc::EPERM);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = error;
        false
    }
}

/// Removes the folder at `path` when nothing is in it. One that holds
/// anything stays, and the error is [`io::ErrorKind::DirectoryNotEmpty`].
///
/// `remove_dir` alone does not do that on macOS, on any volume. It takes a
/// file or a link with a name `._*` for a leftover of its own, whatever is
/// in it, and removes a folder that holds nothing else, with those entries.
/// So the folder is listed right before, on a network share by what the
/// server has. An entry with such a name that comes in between the two
/// calls can still be lost: no call of macOS closes that gap. This is the
/// one caller of `remove_dir` for a folder.
#[allow(clippy::disallowed_methods)]
pub fn remove_empty_folder(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        // A pipe at the path would hold a plain open for ever.
        before_the_list_of(&one_volume::open_dir(path)?.into())?;
        if let Some(entry) = std::fs::read_dir(path)?.next() {
            entry?;
            return Err(io::Error::from(io::ErrorKind::DirectoryNotEmpty));
        }
    }
    std::fs::remove_dir(path)
}

/// Removes the link to a folder, or the junction, at `path`. Windows
/// removes one as a folder, and what it leads to stays.
#[cfg(windows)]
#[allow(clippy::disallowed_methods)]
fn remove_link_to_a_folder(path: &Path) -> io::Result<()> {
    std::fs::remove_dir(path)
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
        remove_link_to_a_folder(path)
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
/// extended attributes. A special file carries no content, and the copy
/// makes nothing for it. A walk of the tree: run it on a worker.
///
/// Each folder of the copy is made new, in a folder that is there: a
/// copy never merges into a folder that is there, and a folder of the
/// destination that goes away while the copy runs stops it with an
/// error. The copy never makes such a folder again, so it never ends
/// with a part of `source` at `destination`.
///
/// A link is copied as a link with the same target, and is never
/// followed. An entry is in the record only once the copy made its
/// place, and nothing that is there is ever written over. An entry that
/// gets no place stays at its path, and [`CopyRecord::kept_an_entry`]
/// says why: a link that the destination cannot make (Windows with no
/// right to make links), and a name that folds to one the copy already
/// made (`Notes` and `notes`, from a volume that tells case apart to one
/// that does not).
///
/// Returns the record of what it read, for [`remove_as_copied`]. A tree
/// of more entries than [`CopyRecord::MOST_ENTRIES`] is copied in part:
/// the copy passes over each entry after the record is full.
pub fn copy_on_volume(
    source: &Path,
    destination: &Path,
    volume: &VolumeId,
) -> io::Result<CopyRecord> {
    copy_with_room(source, destination, volume, CopyRecord::MOST_ENTRIES)
}

/// [`copy_on_volume`] with a record of `room` entries at most, for the
/// tests of another crate that copy a tree in parts.
#[cfg(any(test, feature = "copy-hook"))]
pub fn copy_on_volume_with_room(
    source: &Path,
    destination: &Path,
    volume: &VolumeId,
    room: usize,
) -> io::Result<CopyRecord> {
    copy_with_room(source, destination, volume, room)
}

/// [`copy_on_volume`] with a record of `room` entries at most.
fn copy_with_room(
    source: &Path,
    destination: &Path,
    volume: &VolumeId,
    room: usize,
) -> io::Result<CopyRecord> {
    let mut record = CopyRecord::new(room);
    copy_on_volume_impl(source, destination, volume, &mut record)?;
    record.seen.sort_unstable();
    Ok(record)
}

/// Removes what [`copy_on_volume`] copied from `path`, on `volume` only,
/// as [`remove_on_volume`] does, and nothing else. A file, a link, or a
/// special file goes while it is as the copy read it: the same node,
/// size, modification time, and change time. The change time does not
/// count for a file with several names, because the removal of one sets
/// it. On Windows, where a file has no node and no change time to read,
/// it is the same size, time of the last write, time of creation, and
/// attributes. A folder goes while it is the folder that the copy read,
/// once it is empty. What stays is new, changed since the copy read it,
/// or more than the record held. The check of an entry and its removal
/// are two calls: a file that takes the name between the two goes with
/// it. The error for an entry that cannot be removed names it. A walk of
/// the tree: run it on a worker.
pub fn remove_as_copied(
    path: &Path,
    volume: &VolumeId,
    record: &CopyRecord,
) -> io::Result<Removal> {
    let mut tally = Tally::default();
    remove_as_copied_impl(path, volume, record, &mut tally)?;
    Ok(tally.removal())
}

/// Whether the file at `path` is as the copy that made `record` of it read
/// it. For a copy of one file; a folder is never.
pub fn is_as_copied(path: &Path, record: &CopyRecord) -> io::Result<bool> {
    is_as_copied_impl(path, record)
}

/// `error` of the removal of the entry at `shown`, with its path.
fn cannot_remove(shown: &Path, error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::NotFound {
        return error;
    }
    io::Error::new(
        error.kind(),
        format!("cannot remove {}: {error}", shown.display()),
    )
}

/// Reads the state of the item at `path`, on `volume` only, and of
/// everything in it: the record that [`remove_as_copied`] takes, with no
/// copy. An entry that goes in the meantime is no error. A walk of the
/// tree: run it on a worker.
pub fn look_at_the_tree(path: &Path, volume: &VolumeId) -> io::Result<TreeLook> {
    let mut look = TreeLook {
        record: CopyRecord::new(CopyRecord::MOST_ENTRIES),
        newest_change: None,
    };
    look_at_the_tree_impl(path, volume, &mut look)?;
    look.record.seen.sort_unstable();
    Ok(look)
}

/// What [`look_at_the_tree`] found.
pub struct TreeLook {
    pub record: CopyRecord,
    /// The latest change time of an entry in the item. The item itself
    /// does not count, because a rename of it sets its own. `None` with
    /// nothing in it.
    pub newest_change: Option<std::time::SystemTime>,
}

impl TreeLook {
    fn note(&mut self, seen: &impl std::hash::Hash, changed: Option<std::time::SystemTime>) {
        self.record.note(seen);
        self.newest_change = self.newest_change.max(changed);
    }
}

/// What [`copy_on_volume`] read: one digest of 16 bytes for each entry,
/// of its place in the tree and its state when the copy read it. The
/// digests use keys that are random for each record, and an entry
/// matches one that it is not with a chance of at most 2^-108.
pub struct CopyRecord {
    seen: Vec<u128>,
    keys: [std::hash::RandomState; 2],
    room: usize,
    whole: bool,
    copied_bytes: u64,
    /// Why the copy could not make the first entry that stays.
    kept_entry: Option<String>,
}

impl CopyRecord {
    /// The most entries that one record holds: 16 MiB of digests, and
    /// 24 MiB for the moment that the list grows to its last size.
    pub const MOST_ENTRIES: usize = 1 << 20;

    fn new(room: usize) -> Self {
        Self {
            seen: Vec::new(),
            keys: [std::hash::RandomState::new(), std::hash::RandomState::new()],
            room,
            whole: true,
            copied_bytes: 0,
            kept_entry: None,
        }
    }

    /// Whether the copy read every entry of the tree: `false` when the
    /// record was full before the copy ended.
    pub fn is_whole(&self) -> bool {
        self.whole
    }

    /// The bytes of file content that the copy wrote.
    pub fn copied_bytes(&self) -> u64 {
        self.copied_bytes
    }

    /// Why the copy could not make an entry that it read (a link, or a
    /// name that is taken), when it could not make one: that entry is
    /// not in the record, and stays at its path.
    pub fn kept_an_entry(&self) -> Option<&str> {
        self.kept_entry.as_deref()
    }

    /// Whether one more entry fits. When none does, the record is no
    /// longer whole.
    fn has_room(&mut self) -> bool {
        if self.seen.len() >= self.room {
            self.whole = false;
            return false;
        }
        true
    }

    fn add_bytes(&mut self, bytes: u64) {
        self.copied_bytes = self.copied_bytes.saturating_add(bytes);
    }

    /// Keeps why the entry that goes to `destination` stays at its
    /// path. The first reason is the one that the record gives.
    fn keep(&mut self, destination: &Path, error: &io::Error) {
        self.kept_entry.get_or_insert_with(|| {
            let name = destination.file_name().unwrap_or_default();
            format!("{}: {error}", name.to_string_lossy())
        });
    }

    /// What `made`, the place of an entry of the tree at `destination`,
    /// gives the copy. `None` when the name is taken: the entry stays at
    /// its path. A name that is taken for the whole item (`is_the_item`)
    /// is an error, as any other one.
    fn place<T>(
        &mut self,
        made: io::Result<T>,
        destination: &Path,
        is_the_item: bool,
    ) -> io::Result<Option<T>> {
        match made {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && !is_the_item => {
                self.keep(destination, &error);
                Ok(None)
            }
            made => made.map(Some),
        }
    }

    /// Notes an entry that the copy reads, after [`Self::has_room`].
    fn note(&mut self, entry: &impl std::hash::Hash) {
        let digest = self.digest(entry);
        self.seen.push(digest);
    }

    fn holds(&self, entry: &impl std::hash::Hash) -> bool {
        self.seen.binary_search(&self.digest(entry)).is_ok()
    }

    fn digest(&self, entry: &impl std::hash::Hash) -> u128 {
        use std::hash::BuildHasher;
        (u128::from(self.keys[0].hash_one(entry)) << 64) | u128::from(self.keys[1].hash_one(entry))
    }
}

impl std::fmt::Debug for CopyRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CopyRecord")
            .field("entries", &self.seen.len())
            .field("whole", &self.whole)
            .field("copied_bytes", &self.copied_bytes)
            .field("kept_entry", &self.kept_entry)
            .finish()
    }
}

/// What [`remove_as_copied`] took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    /// The whole item: its path names nothing now.
    All,
    /// A part of the item. The rest stays at its path.
    Part,
    /// Nothing: the item at the path is not as the copy read it.
    Nothing,
}

/// What a removal of [`remove_as_copied`] did so far.
#[derive(Default)]
struct Tally {
    took: bool,
    left: bool,
}

impl Tally {
    fn removal(&self) -> Removal {
        match (self.took, self.left) {
            (_, false) => Removal::All,
            (true, true) => Removal::Part,
            (false, true) => Removal::Nothing,
        }
    }
}

/// A hook that runs before the copy of each entry on this thread, with
/// the path that the entry is copied to: a test changes the source or
/// the destination between two entries of a copy.
#[cfg(any(test, feature = "copy-hook"))]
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
fn copy_on_volume_impl(
    source: &Path,
    destination: &Path,
    volume: &VolumeId,
    record: &mut CopyRecord,
) -> io::Result<()> {
    let VolumeIdInner::Device(device) = volume.0;
    one_volume::copy_on_device(source, destination, device as libc::dev_t, record)
}

#[cfg(unix)]
fn look_at_the_tree_impl(path: &Path, volume: &VolumeId, look: &mut TreeLook) -> io::Result<()> {
    let VolumeIdInner::Device(device) = volume.0;
    one_volume::look_on_device(path, device as libc::dev_t, look)
}

#[cfg(unix)]
fn is_as_copied_impl(path: &Path, record: &CopyRecord) -> io::Result<bool> {
    one_volume::is_as_copied(path, record)
}

#[cfg(windows)]
fn is_as_copied_impl(path: &Path, record: &CopyRecord) -> io::Result<bool> {
    by_path::is_as_copied(path, record)
}

#[cfg(unix)]
fn remove_as_copied_impl(
    path: &Path,
    volume: &VolumeId,
    record: &CopyRecord,
    tally: &mut Tally,
) -> io::Result<()> {
    let VolumeIdInner::Device(device) = volume.0;
    one_volume::remove_as_copied(path, device as libc::dev_t, record, tally)
}

/// Windows reports no mount yet (`mounts::NativeMountTable`): the tree
/// is copied and removed by its paths.
#[cfg(windows)]
fn copy_on_volume_impl(
    source: &Path,
    destination: &Path,
    volume: &VolumeId,
    record: &mut CopyRecord,
) -> io::Result<()> {
    if volume_of_existing(source)? != *volume {
        return Err(on_another_volume(source));
    }
    by_path::copy(source, destination, record, &mut Vec::new())
}

#[cfg(windows)]
fn look_at_the_tree_impl(path: &Path, volume: &VolumeId, look: &mut TreeLook) -> io::Result<()> {
    if volume_of_existing(path)? != *volume {
        return Err(on_another_volume(path));
    }
    by_path::look(path, look, &mut Vec::new())
}

#[cfg(windows)]
fn remove_as_copied_impl(
    path: &Path,
    volume: &VolumeId,
    record: &CopyRecord,
    tally: &mut Tally,
) -> io::Result<()> {
    if volume_of_existing(path)? != *volume {
        return Err(on_another_volume(path));
    }
    by_path::remove_as_copied(path, record, &mut Vec::new(), tally)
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
        Self::open_or_make_below(root, Path::new(""), relative)
    }

    /// [`Self::open_or_make`] for `root/known/relative`, where `known` is
    /// a folder that must be there: neither it nor a folder above it is
    /// made. `NotFound` when it is missing, and nothing is made then.
    pub fn open_or_make_below(root: &Path, known: &Path, relative: &Path) -> io::Result<Self> {
        FolderImpl::open_or_make(root, known, relative).map(Self)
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
        pub(super) fn open_or_make(root: &Path, known: &Path, relative: &Path) -> io::Result<Self> {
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
            let must_be_there = known.components().map(|component| (component, true));
            let may_be_made = relative.components().map(|component| (component, false));
            for (component, must_be_there) in must_be_there.chain(may_be_made) {
                let name = match component {
                    Component::Normal(name) => name,
                    Component::CurDir => continue,
                    _ => {
                        let _ = folder.remove_made();
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "{} is no path inside a folder",
                                known.join(relative).display()
                            ),
                        ));
                    }
                };
                folder.path.push(name);
                if must_be_there {
                    if !std::fs::metadata(&folder.path)?.is_dir() {
                        return Err(io::Error::from(io::ErrorKind::NotADirectory));
                    }
                    continue;
                }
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
                match crate::fs_ops::remove_empty_folder(made) {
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

    /// [`super::copy_on_volume`] by paths. The state of an entry is
    /// read before its content, so a write during the copy changes it.
    pub(super) fn copy(
        source: &Path,
        destination: &Path,
        record: &mut super::CopyRecord,
        place: &mut Vec<u8>,
    ) -> io::Result<()> {
        #[cfg(any(test, feature = "copy-hook"))]
        super::copy_hook::run(destination);
        let metadata = std::fs::symlink_metadata(source)?;
        if !record.has_room() {
            return Ok(());
        }
        let is_the_item = place.is_empty();
        if metadata.file_type().is_symlink() {
            match copy_link(source, destination, &metadata) {
                Ok(()) => record.note(&Seen::of(place, &metadata)),
                Err(error) => record.keep(destination, &error),
            }
            return Ok(());
        }
        if metadata.is_dir() {
            // Not `create_dir_all`: a folder of the destination that
            // went away stops the copy, and is never made again.
            let made = std::fs::create_dir(destination);
            if record.place(made, destination, is_the_item)?.is_none() {
                return Ok(());
            }
            record.note(&Seen::of(place, &metadata));
            for entry in std::fs::read_dir(source)? {
                let name = entry?.file_name();
                let mark = enter(place, &name);
                let copied = copy(&source.join(&name), &destination.join(&name), record, place);
                place.truncate(mark);
                copied?;
            }
            Ok(())
        } else if metadata.is_file() {
            // The copy of the OS writes over a name that is taken, so
            // the name is made first.
            let made = std::fs::File::create_new(destination);
            if record.place(made, destination, is_the_item)?.is_none() {
                return Ok(());
            }
            record.note(&Seen::of(place, &metadata));
            std::fs::copy(source, destination).map(|bytes| record.add_bytes(bytes))
        } else {
            // A special file carries no content.
            record.note(&Seen::of(place, &metadata));
            Ok(())
        }
    }

    /// Makes at `destination` a link with the target of the link
    /// `source`, of the same kind: a link to a folder (a junction
    /// becomes one too) or to a file.
    fn copy_link(
        source: &Path,
        destination: &Path,
        metadata: &std::fs::Metadata,
    ) -> io::Result<()> {
        use std::os::windows::fs::FileTypeExt;
        let target = std::fs::read_link(source)?;
        if metadata.file_type().is_symlink_dir() {
            std::os::windows::fs::symlink_dir(&target, destination)
        } else {
            std::os::windows::fs::symlink_file(&target, destination)
        }
    }

    /// [`super::look_at_the_tree`] by paths.
    pub(super) fn look(
        path: &Path,
        look: &mut super::TreeLook,
        place: &mut Vec<u8>,
    ) -> io::Result<()> {
        let metadata = std::fs::symlink_metadata(path)?;
        if !look.record.has_room() {
            return Ok(());
        }
        let changed = match place.is_empty() {
            true => None,
            false => super::change_time(&metadata),
        };
        look.note(&Seen::of(place, &metadata), changed);
        if !metadata.is_dir() {
            return Ok(());
        }
        for entry in std::fs::read_dir(path)? {
            let name = entry?.file_name();
            let mark = enter(place, &name);
            let seen = self::look(&path.join(&name), look, place);
            place.truncate(mark);
            match seen {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                other => other?,
            }
        }
        Ok(())
    }

    /// [`super::remove_as_copied`] by paths.
    pub(super) fn remove_as_copied(
        path: &Path,
        record: &super::CopyRecord,
        place: &mut Vec<u8>,
        tally: &mut super::Tally,
    ) -> io::Result<()> {
        use std::os::windows::fs::FileTypeExt;
        let metadata = std::fs::symlink_metadata(path)?;
        if !record.holds(&Seen::of(place, &metadata)) {
            tally.left = true;
            return Ok(());
        }
        let kind = metadata.file_type();
        if !kind.is_dir() {
            if kind.is_symlink_dir() {
                super::remove_link_to_a_folder(path)
            } else {
                std::fs::remove_file(path)
            }
            .map_err(|error| super::cannot_remove(path, error))?;
            tally.took = true;
            return Ok(());
        }
        // The names first: a folder that loses entries while it is
        // read can skip some.
        let names = std::fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        for name in names {
            let mark = enter(place, &name);
            let removed = remove_as_copied(&path.join(&name), record, place, tally);
            place.truncate(mark);
            match removed {
                // Gone in the meantime: nothing is left to remove.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                other => other?,
            }
        }
        match crate::fs_ops::remove_empty_folder(path) {
            Ok(()) => tally.took = true,
            Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => tally.left = true,
            Err(error) => return Err(super::cannot_remove(path, error)),
        }
        Ok(())
    }

    pub(super) fn is_as_copied(path: &Path, record: &super::CopyRecord) -> io::Result<bool> {
        let metadata = std::fs::symlink_metadata(path)?;
        Ok(!metadata.is_dir() && record.holds(&Seen::of(&[], &metadata)))
    }

    /// The state of an entry as a copy reads it, at its place in the
    /// tree. Windows gives no node and no change time here.
    #[derive(Hash)]
    struct Seen<'a> {
        place: &'a [u8],
        folder: bool,
        size: u64,
        written: u64,
        created: u64,
        attributes: u32,
    }

    impl<'a> Seen<'a> {
        fn of(place: &'a [u8], metadata: &std::fs::Metadata) -> Self {
            use std::os::windows::fs::MetadataExt;
            let folder = metadata.is_dir();
            // A folder changes its size and its time of write when an
            // entry comes or goes, also by the removal itself.
            Self {
                place,
                folder,
                size: if folder { 0 } else { metadata.file_size() },
                written: if folder {
                    0
                } else {
                    metadata.last_write_time()
                },
                created: metadata.creation_time(),
                attributes: if folder {
                    0
                } else {
                    metadata.file_attributes()
                },
            }
        }
    }

    /// Adds `name` to the place `place`, and returns the length to cut
    /// it back to. A name holds no NUL, so the NUL between two names
    /// keeps two places apart.
    fn enter(place: &mut Vec<u8>, name: &std::ffi::OsStr) -> usize {
        use std::os::windows::ffi::OsStrExt;
        let mark = place.len();
        place.extend_from_slice(&[0, 0]);
        for unit in name.encode_wide() {
            place.extend_from_slice(&unit.to_le_bytes());
        }
        mark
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

/// Whether this process may make an entry in `folder`, with nothing
/// made. `Err` is what the making would get. It is the answer for this
/// process at this moment: another program can get another one.
pub fn may_make_an_entry_in(folder: &Path) -> io::Result<()> {
    may_make_an_entry_impl(folder)
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn may_make_an_entry_impl(folder: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes())?;
    // SAFETY: `path` is a live C string, and `access` only reads it.
    if unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // The privacy rules of macOS are no permission of the folder: they
    // refuse an open of it with an error of their own.
    #[cfg(target_os = "macos")]
    if let Err(error) = std::fs::read_dir(folder)
        && error.raw_os_error() == Some(libc::EPERM)
    {
        return Err(error);
    }
    Ok(())
}

/// Windows answers this only when the entry is made.
#[cfg(not(unix))]
fn may_make_an_entry_impl(folder: &Path) -> io::Result<()> {
    std::fs::metadata(folder).map(|_| ())
}

/// The volume `path` lives on, as an identity two paths can be compared
/// by: the device number on Unix, the drive or share prefix on Windows.
/// A path that does not exist yet is judged by its nearest existing
/// ancestor, which is the volume it would be created on.
pub fn volume_of(path: &Path) -> io::Result<VolumeId> {
    volume_of_existing(nearest_existing(path)?)
}

/// `path`, or the nearest folder above it that exists. A look that fails
/// says nothing about what is there: with a share that does not answer for
/// a moment, the folder above it is on another volume.
fn nearest_existing(path: &Path) -> io::Result<&Path> {
    for ancestor in path.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Ok(_) => return Ok(ancestor),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("no ancestor of {} exists", path.display()),
    ))
}

/// Whether `a` and `b` are on the same volume, so a rename between them
/// is a metadata operation rather than a copy.
pub fn same_volume(a: &Path, b: &Path) -> io::Result<bool> {
    Ok(volume_of(a)? == volume_of(b)?)
}

/// The top of the volume `path` lives on: the mount point on Unix, the
/// drive or share root on Windows.
pub fn volume_root_of(path: &Path) -> io::Result<PathBuf> {
    let mut current = nearest_existing(path)?.to_path_buf();
    let volume = volume_of_existing(&current)?;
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

/// Whether the volume of `path` keeps the change time of an entry
/// ([`change_time`]), and a rename and each write set it. On a Mac that is
/// APFS. exFAT and FAT32 have none and give the modification time in its
/// place, which a program can set back. HFS+ counts whole seconds, and a
/// rename does not set it. A share gives what its server has. `false` when
/// nobody can say.
pub fn volume_keeps_change_times(path: &Path) -> bool {
    #[cfg(any(test, feature = "copy-hook"))]
    if a_share::is_pretended(path) {
        return false;
    }
    volume_keeps_change_times_impl(path)
}

#[cfg(target_os = "macos")]
fn volume_keeps_change_times_impl(path: &Path) -> bool {
    file_system_of(path).is_ok_and(|stats| {
        let kind = stats.f_fstypename.map(|byte| byte as u8);
        kind.starts_with(b"apfs\0")
    })
}

/// FAT32 and exFAT, and a file system in a program, which can be either.
#[cfg(target_os = "linux")]
fn volume_keeps_change_times_impl(path: &Path) -> bool {
    file_system_of(path)
        .is_ok_and(|stats| ![0x4d44, 0x2011_bab0, 0x6573_5546].contains(&(stats.f_type as u32)))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn volume_keeps_change_times_impl(_path: &Path) -> bool {
    true
}

/// Whether the number of a folder on the volume of `path` can tell the folder
/// from another one that takes its path. A file system of this device keeps
/// it. FAT32 and exFAT have no such number and make one up at each mount, and
/// on a share it belongs to the server. `false` when nobody can say.
pub fn volume_tells_folders_apart(path: &Path) -> bool {
    volume_keeps_numbers(path).unwrap_or(false)
}

/// The question of [`volume_tells_folders_apart`]. An error is no answer: the
/// disk of `path` can have left.
pub fn volume_keeps_numbers(path: &Path) -> io::Result<bool> {
    #[cfg(any(test, feature = "copy-hook"))]
    if a_share::is_pretended(path) {
        return Ok(false);
    }
    volume_keeps_numbers_impl(path)
}

/// The mark of the volume that holds `path` ([`volume_mark`]).
pub fn mark_of_the_volume_of(path: &Path) -> io::Result<Option<String>> {
    volume_mark(&top_of_the_volume(path)?)
}

/// macOS shows folders of its data volume at `/Users`, so the way up from
/// `path` does not lead to the top of the volume. The system names it.
#[cfg(target_os = "macos")]
fn top_of_the_volume(path: &Path) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let name = file_system_of(path)?.f_mntonname.map(|byte| byte as u8);
    let name = std::ffi::CStr::from_bytes_until_nul(&name).map_err(io::Error::other)?;
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(name.to_bytes())))
}

#[cfg(not(target_os = "macos"))]
fn top_of_the_volume(path: &Path) -> io::Result<PathBuf> {
    volume_root_of(path)
}

/// What tells the folder at `path` from another one that takes its path. It
/// stays when the folder gets another name or another place on the volume.
/// `None` where the volume does not say it ([`volume_tells_folders_apart`]),
/// for a link, and for a folder that cannot be looked at.
pub fn what_tells_a_folder(path: &Path) -> Option<String> {
    if !volume_tells_folders_apart(path) {
        return None;
    }
    let metadata = std::fs::symlink_metadata(path).ok()?;
    let number = node_of_metadata(&metadata)?.number_on_the_volume();
    metadata
        .is_dir()
        .then(|| what_tells_a_folder_impl(number, &metadata))?
}

/// What tells the folders of one volume apart, and each of them from the
/// folders of another volume. It is read one time for many folders.
///
/// The number of a folder alone is not enough for that. The numbers of a
/// volume count up from a small one, so after a copy onto another disk a
/// folder can have the number that another one had before. A copy of the whole
/// volume, with its mark and its numbers, tells the same: it holds the same
/// folders.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderMarks {
    volume: String,
}

impl FolderMarks {
    /// For the volume of `path`. `None` where it does not tell its folders
    /// apart ([`volume_tells_folders_apart`]), and where nobody can say which
    /// volume it is.
    pub fn on_the_volume_of(path: &Path) -> Option<Self> {
        volume_tells_folders_apart(path)
            .then(|| what_tells_a_volume(path))?
            .map(|volume| Self { volume })
    }

    /// The mark of the folder that `metadata` describes: the one of
    /// [`what_tells_a_folder`], with the one of the volume. It can name a
    /// device of the user, so a caller keeps a digest of it, never the value.
    pub fn of(&self, metadata: &std::fs::Metadata) -> Option<String> {
        let number = node_of_metadata(metadata)?.number_on_the_volume();
        let told = metadata
            .is_dir()
            .then(|| what_tells_a_folder_impl(number, metadata))??;
        Some(format!("{}/{told}", self.volume))
    }
}

#[cfg(target_os = "macos")]
fn what_tells_a_volume(path: &Path) -> Option<String> {
    let path = one_volume::c_name(path.as_os_str()).ok()?;
    uuid_of_the_volume(&path).ok().flatten()
}

/// The time when a folder was made is a part of its mark, to the nanosecond.
/// It tells the folder from one of another volume too.
#[cfg(not(target_os = "macos"))]
fn what_tells_a_volume(_path: &Path) -> Option<String> {
    Some(String::new())
}

/// APFS and HFS+ give no number a second time. The time when the folder was
/// made says less: a tool that gives a folder an older modification time
/// (`touch -t`, `rsync -a`) moves that time too.
#[cfg(target_os = "macos")]
fn what_tells_a_folder_impl(number: u64, _metadata: &std::fs::Metadata) -> Option<String> {
    Some(number.to_string())
}

/// A file system can give the number of a removed folder to the next one, so
/// the time when it was made counts too. No tool sets that time.
#[cfg(not(target_os = "macos"))]
fn what_tells_a_folder_impl(number: u64, metadata: &std::fs::Metadata) -> Option<String> {
    let made = metadata.created().ok()?;
    let made = made.duration_since(std::time::UNIX_EPOCH).ok()?;
    (!made.is_zero()).then(|| format!("{number}-{}", made.as_nanos()))
}

/// The number of a file, which tells it from another one that takes its path
/// with the same size and time. It stays when the file gets another name on
/// the volume, and each new file has another one. It counts only on a volume
/// that keeps the numbers ([`volume_tells_folders_apart`]). `None` where the
/// system gives none (Windows).
pub fn number_of_a_file(metadata: &std::fs::Metadata) -> Option<u64> {
    number_of_a_file_impl(node_of_metadata(metadata)?.number_on_the_volume(), metadata)
}

/// See [`what_tells_a_folder_impl`]: APFS and HFS+ give no number a second
/// time.
#[cfg(target_os = "macos")]
fn number_of_a_file_impl(number: u64, _metadata: &std::fs::Metadata) -> Option<u64> {
    Some(number)
}

/// A file system can give the number of a removed file to the next one, so the
/// time when the file was made is a part of it.
#[cfg(not(target_os = "macos"))]
fn number_of_a_file_impl(number: u64, metadata: &std::fs::Metadata) -> Option<u64> {
    let made = metadata.created().ok()?;
    let made = made.duration_since(std::time::UNIX_EPOCH).ok()?;
    let made = u64::try_from(made.as_nanos())
        .ok()
        .filter(|made| *made != 0)?;
    // Each bit of the two counts in the product (the constant of FxHash).
    let mixed =
        |sum: u64, word: u64| (sum.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    Some(mixed(mixed(0, number), made))
}

#[cfg(target_os = "macos")]
fn volume_keeps_numbers_impl(path: &Path) -> io::Result<bool> {
    let stats = file_system_of(path)?;
    let kind = stats.f_fstypename.map(|byte| byte as u8);
    Ok(stats.f_flags & libc::MNT_LOCAL as u32 != 0
        && (kind.starts_with(b"apfs\0") || kind.starts_with(b"hfs\0")))
}

#[cfg(target_os = "linux")]
fn volume_keeps_numbers_impl(path: &Path) -> io::Result<bool> {
    const KEEP_BOTH: [u32; 7] = [
        0x0000_EF53, // ext2, ext3, ext4
        0x5846_5342, // XFS
        0x9123_683E, // Btrfs
        0xCA45_1A4E, // bcachefs
        0x2FC1_2FC1, // ZFS
        0xF2F5_2010, // F2FS
        0x0102_1994, // tmpfs
    ];
    Ok(KEEP_BOTH.contains(&(file_system_of(path)?.f_type as u32)))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn volume_keeps_numbers_impl(_path: &Path) -> io::Result<bool> {
    Ok(false)
}

#[cfg(target_os = "macos")]
fn kind_in(volume: &libc::statfs) -> Option<String> {
    let name = volume.f_fstypename.map(|byte| byte as u8);
    let name = std::ffi::CStr::from_bytes_until_nul(&name).ok()?;
    Some(name.to_str().ok()?.to_string()).filter(|name| !name.is_empty())
}

#[cfg(target_os = "linux")]
fn kind_in(volume: &libc::statfs) -> Option<String> {
    // No file system has the number 0.
    Some(volume.f_type as u32)
        .filter(|kind| *kind != 0)
        .map(|kind| format!("{kind:x}"))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(unsafe_code)]
fn file_system_of(path: &Path) -> io::Result<libc::statfs> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `path` is a NUL-terminated C string that lives for the call,
    // and `stats` has room for one `statfs`, which the call fills when it
    // returns 0.
    if unsafe { libc::statfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call returned 0, so it wrote the whole struct.
    Ok(unsafe { stats.assume_init() })
}

/// When anything of an entry changed last: its content, its name, its
/// mode, or an attribute. The system sets this time, and no program can
/// set it back, as one can with the modification time. A host that does
/// not give it (Windows) answers with the later one of the two times that
/// it has, which misses a time that a program set back.
pub fn change_time(metadata: &std::fs::Metadata) -> Option<std::time::SystemTime> {
    change_time_impl(metadata)
}

/// Waits until a write to `file` gives it another [`change_time`] than it has now. For a
/// reader that notes the times of a file and then reads it: Linux moves that time in
/// steps of some milliseconds (from 6.13 on not on each file system), and a write right
/// after the read would leave the file as it was noted. Call it between the two. It
/// returns at once for a file that did not change in this step, and on every other
/// system. Not for the tick thread.
pub fn wait_for_the_next_change_time(file: &std::fs::File) {
    #[cfg(any(test, feature = "copy-hook"))]
    step_of_the_change_time::goes_on();
    #[cfg(target_os = "linux")]
    if let Some(changed_at) = (file.metadata().ok()).and_then(|metadata| change_time(&metadata)) {
        let pause = || std::thread::sleep(std::time::Duration::from_millis(1));
        wait_until_after(changed_at, time_of_a_write_now, pause);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = file;
}

/// What a test does while a reader waits for the end of a step.
#[cfg(any(test, feature = "copy-hook"))]
pub mod step_of_the_change_time {
    use std::cell::RefCell;

    thread_local! {
        static IN_THE_STEP: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    /// `act` runs when a reader of this thread waits the next time.
    pub fn at_the_next_wait(act: impl FnOnce() + 'static) {
        IN_THE_STEP.set(Some(Box::new(act)));
    }

    pub(super) fn goes_on() {
        if let Some(act) = IN_THE_STEP.take() {
            act();
        }
    }
}

/// Waits until the clock of the writes is past `changed_at`. A time that is further ahead
/// than a step is from before the clock was set back, and no write gets it again.
#[cfg(any(test, target_os = "linux"))]
fn wait_until_after(
    changed_at: std::time::SystemTime,
    mut time_of_a_write: impl FnMut() -> Option<std::time::SystemTime>,
    mut pause: impl FnMut(),
) {
    const LONGER_THAN_A_STEP: std::time::Duration = std::time::Duration::from_millis(100);
    while time_of_a_write().is_some_and(|now| {
        let ahead = changed_at.duration_since(now);
        ahead.is_ok_and(|ahead| ahead < LONGER_THAN_A_STEP)
    }) {
        pause();
    }
}

/// The time that a write gives a file right now.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn time_of_a_write_now() -> Option<std::time::SystemTime> {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: `time` has room for one `timespec`, which the call fills when it
    // returns 0.
    if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME_COARSE, time.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: the call returned 0, so it wrote the whole struct.
    let time = unsafe { time.assume_init() };
    time_of(time.tv_sec, time.tv_nsec)
}

#[cfg(test)]
mod change_time_tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn a_reader_waits_for_the_end_of_the_step_and_no_longer() {
        let changed_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let ms = Duration::from_millis;
        // The clock of the writes at each look, and how often the reader waits.
        for (clock, waits) in [
            (vec![changed_at; 3], 3),
            (vec![changed_at - ms(4), changed_at], 2),
            (vec![], 0),
            (vec![changed_at - ms(100); 9], 0),
        ] {
            let mut looks = clock
                .into_iter()
                .chain(std::iter::repeat(changed_at + ms(4)));
            let mut waited = 0;
            wait_until_after(changed_at, || looks.next(), || waited += 1);
            assert_eq!(waited, waits);
        }
        let mut waited = 0;
        wait_until_after(changed_at, || None, || waited += 1);
        assert_eq!(waited, 0, "a clock that does not answer");
    }

    #[cfg(unix)]
    #[test]
    fn a_write_after_the_wait_shows() {
        let folder = tempfile::TempDir::new().expect("a folder");
        let path = folder.path().join("a.txt");
        std::fs::write(&path, "a file").expect("a save");
        let metadata = std::fs::metadata(&path).expect("the file");
        // A disk that counts whole seconds gives a file no number.
        if !volume_keeps_change_times(folder.path()) || number_of_a_file(&metadata).is_none() {
            return;
        }
        let changed_at = || change_time(&std::fs::metadata(&path).expect("the file"));
        for round in 0..20 {
            std::fs::write(&path, format!("one {round:04}")).expect("a save");
            let noted = changed_at();
            wait_for_the_next_change_time(&std::fs::File::open(&path).expect("the file"));
            std::fs::write(&path, format!("two {round:04}")).expect("the next save");
            assert_ne!(changed_at(), noted, "round {round}");
        }
    }
}

#[cfg(unix)]
fn change_time_impl(metadata: &std::fs::Metadata) -> Option<std::time::SystemTime> {
    use std::os::unix::fs::MetadataExt;
    time_of(metadata.ctime(), metadata.ctime_nsec())
}

#[cfg(unix)]
fn time_of(seconds: i64, nanos: i64) -> Option<std::time::SystemTime> {
    let since = std::time::Duration::new(seconds.try_into().ok()?, nanos.try_into().ok()?);
    std::time::SystemTime::UNIX_EPOCH.checked_add(since)
}

#[cfg(windows)]
fn change_time_impl(metadata: &std::fs::Metadata) -> Option<std::time::SystemTime> {
    metadata.modified().ok().max(metadata.created().ok())
}

/// Whether the content of a file is not on this disk. iCloud Drive takes it off
/// to save room, and so does each other program that keeps files with the File
/// Provider of macOS. The file keeps its name, its size, and its date, and a read
/// brings the content back. `false` where the system has no such state.
pub fn content_is_away(metadata: &std::fs::Metadata) -> bool {
    content_is_away_impl(metadata)
}

#[cfg(target_os = "macos")]
fn content_is_away_impl(metadata: &std::fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    /// `SF_DATALESS` of `sys/stat.h`.
    const DATALESS: u32 = 0x4000_0000;
    metadata.st_flags() & DATALESS != 0
}

#[cfg(not(target_os = "macos"))]
fn content_is_away_impl(_metadata: &std::fs::Metadata) -> bool {
    false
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

impl NodeId {
    /// The number of the entry on its volume. The number of the volume
    /// is no part of it: a disk can get another one each time that it
    /// is connected.
    pub fn number_on_the_volume(self) -> u64 {
        self.inode
    }
}

/// What a look at a file says of its state, with no read of its content.
/// Two looks with one stamp saw one file that nobody wrote, renamed, or
/// linked in between. FAT keeps the time of a write in steps of two
/// seconds: a write of the same size within them is not seen there. The number of the volume is in it: a disk that takes
/// the mount point of another one can have a file with the same number, the
/// same size, and the same times. `None` where the metadata does not say
/// enough (Windows).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    node: NodeId,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FileStamp {
    #[cfg(unix)]
    pub fn of(metadata: &std::fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            node: node_of_metadata(metadata)?,
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    #[cfg(windows)]
    pub fn of(_metadata: &std::fs::Metadata) -> Option<Self> {
        None
    }
}

/// Whether another device can change the volume of the open file or folder
/// `open`: a network share. What the client knows of a file there can be
/// seconds old, so a `stat` does not say how the file is now. An open asks
/// the server. A volume that does not say what it is counts as shared.
pub fn is_on_a_shared_volume(open: &std::fs::File) -> bool {
    open_volume(open).is_shared
}

/// The volume of an open file or of a path, from one question to the system.
pub struct OpenVolume {
    /// See [`is_on_a_shared_volume`].
    pub is_shared: bool,
    /// The type of its file system, as the host names it: `apfs` or `exfat`
    /// on macOS, the number of the type on Linux. `None` when the host does
    /// not say it (Windows), an error when it did not answer. Two answers can
    /// be compared on one host only.
    pub kind: io::Result<Option<String>>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn open_volume(open: &std::fs::File) -> OpenVolume {
    what_the_volume_says(volume_of_open(open))
}

/// [`open_volume`] for the volume that holds `path`, with no open. A path
/// that is not there counts as shared.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn volume_at(path: &Path) -> OpenVolume {
    what_the_volume_says(file_system_of(path))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn what_the_volume_says(volume: io::Result<libc::statfs>) -> OpenVolume {
    OpenVolume {
        is_shared: volume.as_ref().map_or(true, is_shared),
        kind: volume.map(|volume| kind_in(&volume)),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn open_volume(_open: &std::fs::File) -> OpenVolume {
    OpenVolume {
        is_shared: true,
        kind: Ok(None),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn volume_at(_path: &Path) -> OpenVolume {
    OpenVolume {
        is_shared: true,
        kind: Ok(None),
    }
}

#[cfg(target_os = "macos")]
fn is_shared(volume: &libc::statfs) -> bool {
    volume.f_flags & libc::MNT_LOCAL as u32 == 0
}

/// Whether the open file or folder is on a share that macOS mounted over
/// SMB.
#[cfg(target_os = "macos")]
fn is_on_smb(open: &std::fs::File) -> bool {
    const SMB: &[u8] = b"smbfs\0";
    volume_of_open(open).is_ok_and(|volume| {
        let name = volume.f_fstypename.map(|byte| byte as u8);
        name.starts_with(SMB)
    })
}

/// Linux has no mark for a local volume, so the types that keep their data
/// on a disk or in the memory of this device are named, by the number that
/// `statfs(2)` gives. FUSE is not one of them: `sshfs` is FUSE too.
#[cfg(target_os = "linux")]
fn is_shared(volume: &libc::statfs) -> bool {
    const ON_THIS_DEVICE: [u32; 16] = [
        0x0000_EF53, // ext2, ext3, ext4
        0x5846_5342, // XFS
        0x9123_683E, // Btrfs
        0xCA45_1A4E, // bcachefs
        0x2FC1_2FC1, // ZFS
        0xF2F5_2010, // F2FS
        0x0102_1994, // tmpfs
        0x8584_58F6, // ramfs
        0x794C_7630, // overlayfs
        0x0000_4D44, // FAT
        0x2011_BAB0, // exFAT
        0x7366_746E, // NTFS
        0x0000_482B, // HFS+
        0x0000_9660, // ISO 9660
        0x1501_3346, // UDF
        0x7371_7368, // SquashFS
    ];
    !ON_THIS_DEVICE.contains(&(volume.f_type as u32))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(unsafe_code)]
fn volume_of_open(open: &std::fs::File) -> io::Result<libc::statfs> {
    use std::os::fd::AsRawFd;
    let mut volume = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `open` is an open descriptor for the call, and `volume` has
    // room for the one `statfs` that the call writes when it returns 0.
    if unsafe { libc::fstatfs(open.as_raw_fd(), volume.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call returned 0, so it wrote the whole structure.
    Ok(unsafe { volume.assume_init() })
}

/// [`OpenFolder::forget_what_is_in`] for the open `folder`.
///
/// The question for a name that nothing has makes the client ask for the
/// folder again, and with it for each name in it. The flush asks for the
/// time of the folder.
#[cfg(unix)]
fn forget_the_names_in(folder: &std::fs::File) -> io::Result<bool> {
    use std::hash::{BuildHasher, Hasher, RandomState};
    #[cfg(all(test, target_os = "macos"))]
    if let Some(answer) = a_share::the_server_answers() {
        return answer.map(|()| true);
    }
    if !is_on_a_shared_volume(folder) {
        return Ok(false);
    }
    let nothing = format!(
        "{}none-{:016x}",
        vapor_shared::constants::provider::TEMP_FILE_PREFIX,
        RandomState::new().build_hasher().finish()
    );
    match one_volume::stat_at(folder, &one_volume::c_name(nothing.as_ref())?) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => at::flush(folder)?,
    }
    Ok(true)
}

/// Asks the server for the names in `folder`, which goes when the list
/// after this shows none. A volume that does not know the question, and a
/// folder that this user may list and not search, say only what they say to a
/// plain list. A refusal there would keep each such folder.
#[cfg(unix)]
fn before_the_list_of(folder: &std::fs::File) -> io::Result<()> {
    match forget_the_names_in(folder) {
        Err(error)
            if volume_knows_no_question(&error)
                || error.kind() == io::ErrorKind::PermissionDenied =>
        {
            Ok(())
        }
        asked => asked.map(drop),
    }
}

/// The first failure of a read of many folders that goes on past it. An
/// entry that went between two looks is none: what was there is gone.
#[derive(Debug, Default)]
pub struct FirstFailure(Option<String>);

impl FirstFailure {
    /// The value of `read`, a read of `path`, or `None` when it failed.
    pub fn note<T>(&mut self, path: &Path, read: io::Result<T>) -> Option<T> {
        match read {
            Ok(value) => Some(value),
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound && self.0.is_none() {
                    self.0 = Some(format!("cannot read {}: {error}", path.display()));
                }
                None
            }
        }
    }

    /// The entries of `folder`. A folder that cannot be listed has none.
    pub fn entries(&mut self, folder: &Path) -> Vec<std::fs::DirEntry> {
        let Some(entries) = self.note(folder, std::fs::read_dir(folder)) else {
            return Vec::new();
        };
        entries
            .filter_map(|entry| self.note(folder, entry))
            .collect()
    }

    /// The text of the failure, with the path.
    pub fn into_text(self) -> Option<String> {
        self.0
    }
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

/// The mark of the volume whose top folder is `folder`: the UUID that
/// the volume got when it was formatted. It stays with the volume when
/// the disk is connected again, at any path, and another volume has
/// another one. A card (FAT, exFAT) keeps no creation time for its top
/// folder, and this mark tells one card from another at the same path.
/// `None` for a folder that is not the top of its volume, for a volume
/// with no mark, and where the system or the volume cannot say: each of
/// these stays so from one read to the next. A mark that the system made
/// up for this mount is `None` too: it is not on the disk, and the next
/// mount has another one or none. A folder that is gone is an error. A
/// mark can name a device of the user: a caller keeps a digest
/// of it, never the value.
pub fn volume_mark(folder: &Path) -> io::Result<Option<String>> {
    volume_mark_impl(folder)
}

/// Whether `uuid`, which macOS gives for a volume of the file system
/// `kind`, is a mark that is on the disk. macOS makes the one of a FAT or
/// exFAT volume from its serial number, and such a UUID has the version 3.
/// Of two volumes with the same number, or with none, that are mounted at
/// one time, the second can get a random one, of the version 4, for that
/// mount only. An APFS volume keeps a random one on the disk.
#[cfg(target_os = "macos")]
fn is_on_the_disk(uuid: &[u8; 16], kind: &str) -> bool {
    const RANDOM: u8 = 4;
    uuid[6] >> 4 != RANDOM || !matches!(kind, "msdos" | "exfat")
}

/// `getattrlist` for the attributes of one volume, or of one folder: the
/// system gives the two in separate calls only. `Ok(false)` where the volume
/// does not answer the question.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn volume_or_folder_attributes<T>(
    path: &std::ffi::CStr,
    volume: u32,
    folder: u32,
    reply: &mut T,
) -> io::Result<bool> {
    let mut asked = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
        volattr: volume,
        dirattr: folder,
        fileattr: 0,
        forkattr: 0,
    };
    // SAFETY: `path` is NUL-terminated, `asked` is a whole attribute
    // list, and `reply` is a buffer of `size_of::<T>()` bytes, which
    // the call writes at most. All three live for the duration of the
    // call.
    let rc = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            std::ptr::from_mut(&mut asked).cast(),
            std::ptr::from_mut(reply).cast(),
            size_of::<T>(),
            0,
        )
    };
    if rc == 0 {
        return Ok(true);
    }
    // A volume whose file system does not answer the question:
    // `getattrlist(2)` gives `ENOTSUP` for that, a network or a
    // third-party file system gives `EOPNOTSUPP`, and one that does
    // not know an attribute of this fixed request gives `EINVAL`.
    // Each lasts. Any other error stays an error.
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL) => Ok(false),
        _ => Err(error),
    }
}

/// Whether a reply is as long as `size` and says which attributes it holds.
/// One that does not holds none.
#[cfg(target_os = "macos")]
fn is_whole(length: u32, returned: &libc::attribute_set_t, size: usize) -> bool {
    length as usize >= size && returned.commonattr & libc::ATTR_CMN_RETURNED_ATTRS != 0
}

#[cfg(target_os = "macos")]
const NO_ATTRIBUTES: libc::attribute_set_t = libc::attribute_set_t {
    commonattr: 0,
    volattr: 0,
    dirattr: 0,
    fileattr: 0,
    forkattr: 0,
};

#[cfg(target_os = "macos")]
fn volume_mark_impl(folder: &Path) -> io::Result<Option<String>> {
    #[repr(C)]
    struct MountStatus {
        length: u32,
        returned: libc::attribute_set_t,
        status: u32,
    }

    let path = one_volume::c_name(folder.as_os_str())?;
    let mut mount = MountStatus {
        length: 0,
        returned: NO_ATTRIBUTES,
        status: 0,
    };
    // A file, or a folder that is not the top of a volume: a folder of
    // the volume of the system that a firmlink shows at `/Users` is not.
    if !volume_or_folder_attributes(&path, 0, libc::ATTR_DIR_MOUNTSTATUS, &mut mount)?
        || !is_whole(mount.length, &mount.returned, size_of::<MountStatus>())
        || mount.returned.dirattr & libc::ATTR_DIR_MOUNTSTATUS == 0
        || mount.status & libc::DIR_MNTSTATUS_MNTPOINT == 0
    {
        return Ok(None);
    }
    uuid_of_the_volume(&path)
}

/// The UUID that is on the volume of the file or the folder at `path`.
#[cfg(target_os = "macos")]
fn uuid_of_the_volume(path: &std::ffi::CStr) -> io::Result<Option<String>> {
    /// `sys/attr.h`; the `libc` crate does not name it.
    const ATTR_VOL_FSTYPENAME: libc::attrgroup_t = 0x0010_0000;
    /// `MFSTYPENAMELEN` in `sys/mount.h`, with the NUL byte.
    const KIND_LENGTH: usize = 16;
    #[repr(C)]
    struct Volume {
        length: u32,
        returned: libc::attribute_set_t,
        uuid: libc::uuid_t,
        /// Where the name of the file system is, from this field on.
        kind_at: libc::attrreference_t,
        kind: [u8; KIND_LENGTH],
    }
    let mut volume = Volume {
        length: 0,
        returned: NO_ATTRIBUTES,
        uuid: [0; 16],
        kind_at: libc::attrreference_t {
            attr_dataoffset: 0,
            attr_length: 0,
        },
        kind: [0; KIND_LENGTH],
    };
    // The name is as long as it is, so a whole reply can end before the
    // end of its field.
    if !volume_or_folder_attributes(
        path,
        libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID | ATTR_VOL_FSTYPENAME,
        0,
        &mut volume,
    )? || !is_whole(
        volume.length,
        &volume.returned,
        std::mem::offset_of!(Volume, kind),
    ) || volume.returned.volattr & libc::ATTR_VOL_UUID == 0
        || volume.uuid == [0; 16]
    {
        return Ok(None);
    }
    // A name at another place, or none, is a kind that is not known.
    let is_there = volume.returned.volattr & ATTR_VOL_FSTYPENAME != 0
        && volume.kind_at.attr_dataoffset as usize == size_of::<libc::attrreference_t>();
    let kind = is_there
        .then(|| std::ffi::CStr::from_bytes_until_nul(&volume.kind).ok())
        .flatten()
        .and_then(|kind| kind.to_str().ok());
    if !kind.is_some_and(|kind| is_on_the_disk(&volume.uuid, kind)) {
        return Ok(None);
    }
    Ok(Some(
        volume
            .uuid
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    ))
}

/// `statx` tells whether the folder is the top of a mount (Linux 5.8 and
/// later), `/proc/self/mountinfo` whether that mount holds the whole
/// volume, and the links that udev keeps in `/dev/disk/by-uuid` name each
/// volume by its mark.
///
/// The tick thread can come here through the guard of a removal and each
/// check of the local root. That is within `AGENTS.md` §3: the reads are
/// metadata, the mount table that the kernel makes in memory, and the
/// links of `/dev`, never a file of the user.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn volume_mark_impl(folder: &Path) -> io::Result<Option<String>> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let path = CString::new(folder.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    // `Ok(None)` where the system gives no `statx`: a kernel before 4.11
    // has none (`ENOSYS`), and the filter of an older container runtime
    // refuses it (`EPERM`). Both last. Any other error stays an error.
    let read = || -> io::Result<Option<libc::statx>> {
        // SAFETY: a `statx` of zeroes is a valid value of that plain
        // struct of integers. `path` is NUL-terminated, and `found` is a
        // `statx` buffer that the call fills; both live for the duration
        // of the call.
        let (rc, found) = unsafe {
            let mut found: libc::statx = std::mem::zeroed();
            let rc = libc::statx(
                libc::AT_FDCWD,
                path.as_ptr(),
                libc::AT_STATX_SYNC_AS_STAT,
                libc::STATX_TYPE | libc::STATX_MNT_ID,
                &mut found,
            );
            (rc, found)
        };
        if rc == 0 {
            return Ok(Some(found));
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ENOSYS | libc::EPERM) => Ok(None),
            _ => Err(error),
        }
    };
    let Some(found) = read()? else {
        return Ok(None);
    };
    let mount_root = libc::STATX_ATTR_MOUNT_ROOT as u64;
    let is_a_folder = found.stx_mask & libc::STATX_TYPE != 0
        && (u32::from(found.stx_mode) & libc::S_IFMT) == libc::S_IFDIR;
    // A kernel before 5.8 does not say: no mark, as for any other folder.
    if !is_a_folder
        || found.stx_attributes_mask & mount_root == 0
        || found.stx_attributes & mount_root == 0
        || found.stx_mask & libc::STATX_MNT_ID == 0
    {
        return Ok(None);
    }
    // A bind mount of a folder inside a volume is the top of a mount on
    // the device of the volume too: only a mount of the whole volume has
    // the mark of the volume.
    let mounts = match std::fs::read("/proc/self/mountinfo") {
        Ok(mounts) => mounts,
        Err(error) if cannot_say(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    if !mounts_the_whole_volume(&mounts, found.stx_mnt_id) {
        return Ok(None);
    }
    let device = libc::makedev(found.stx_dev_major, found.stx_dev_minor);
    let mark = mark_in_links(Path::new("/dev/disk/by-uuid"), device, |link| {
        std::fs::metadata(link)
            .ok()
            .filter(|metadata| metadata.file_type().is_block_device())
            .map(|metadata| metadata.rdev())
    })?;
    // A second read: the mount that the table and the links were read for
    // is still the one at the path, so its mark never goes to a volume
    // that took its place. The kernel can give the id of a mount that left
    // to the next mount, also on the same device, but a card cannot be
    // taken out and another one mounted within one read.
    let same = |again: &libc::statx| {
        again.stx_mnt_id == found.stx_mnt_id
            && (again.stx_dev_major, again.stx_dev_minor)
                == (found.stx_dev_major, found.stx_dev_minor)
    };
    if mark.is_some() && !read()?.is_some_and(|again| same(&again)) {
        return Err(io::Error::other(
            "another volume took the path while Vapor read its mark",
        ));
    }
    Ok(mark)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn volume_mark_impl(_folder: &Path) -> io::Result<Option<String>> {
    Ok(None)
}

/// Whether a file of the system that tells the volumes apart cannot be
/// read for a cause that lasts, so that no volume has a mark: it is not
/// there (a container, a system with no udev), it is not a folder, or a
/// sandbox keeps it from this user. Any other error stays an error.
#[cfg(any(target_os = "linux", test))]
fn cannot_say(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::PermissionDenied
    )
}

/// Whether the mount with the id `id` holds the top folder of its
/// volume, as `mountinfo`, the text of `/proc/self/mountinfo`, says: the
/// fourth field of its line, the folder of the volume at the mount
/// point, is `/`.
#[cfg(any(target_os = "linux", test))]
fn mounts_the_whole_volume(mountinfo: &[u8], id: u64) -> bool {
    let id = id.to_string();
    mountinfo.split(|byte| *byte == b'\n').any(|line| {
        let mut fields = line.split(|byte| *byte == b' ');
        fields.next() == Some(id.as_bytes()) && fields.nth(2) == Some(b"/".as_slice())
    })
}

/// The name of the link in the folder `links` whose target is the
/// device `device`, as `device_of` reads the target of a link. A link
/// that leads nowhere is none. A system with no such folder, as a
/// container, has no mark for any volume.
#[cfg(any(target_os = "linux", test))]
fn mark_in_links(
    links: &Path,
    device: u64,
    device_of: impl Fn(&Path) -> Option<u64>,
) -> io::Result<Option<String>> {
    let entries = match std::fs::read_dir(links) {
        Ok(entries) => entries,
        Err(error) if cannot_say(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if device_of(&entry.path()) == Some(device) {
            return Ok(Some(entry.file_name().to_string_lossy().into_owned()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod volume_tests {
    /// The temporary folder of a test is on a disk of this device. Windows
    /// does not say so yet, and the safe answer is a share.
    #[test]
    fn a_disk_of_this_device_is_no_share() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("file");
        let file = std::fs::File::create(&path).expect("file");
        assert_eq!(super::is_on_a_shared_volume(&file), cfg!(windows));
    }

    use super::*;

    #[test]
    fn a_volume_mark_is_the_name_of_the_link_to_the_device_of_the_volume() {
        let temp = tempfile::TempDir::new().expect("temp");
        let links = temp.path().join("by-uuid");
        std::fs::create_dir(&links).expect("links");
        for name in ["AAAA-1111", "bbbb-2222", "leads-nowhere"] {
            std::fs::write(links.join(name), b"").expect("link");
        }
        let device_of = |link: &Path| match link.file_name()?.to_str()? {
            "AAAA-1111" => Some(8),
            "bbbb-2222" => Some(17),
            _ => None,
        };
        assert_eq!(
            mark_in_links(&links, 17, device_of).expect("read"),
            Some("bbbb-2222".to_string())
        );
        assert_eq!(mark_in_links(&links, 3, device_of).expect("read"), None);
        assert_eq!(
            mark_in_links(&temp.path().join("none"), 17, device_of).expect("no folder of links"),
            None
        );
        assert_eq!(
            mark_in_links(&links.join("AAAA-1111"), 8, device_of).expect("a file, no folder"),
            None
        );
        // A folder that this user may not read. A test that runs as root
        // reads it, and finds no link to the device either.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&links, std::fs::Permissions::from_mode(0o000)).expect("lock");
            let locked = mark_in_links(&links, 3, device_of);
            std::fs::set_permissions(&links, std::fs::Permissions::from_mode(0o755))
                .expect("unlock");
            assert_eq!(locked.expect("a folder that this user may not read"), None);
            // Another error stays an error: a name that is too long.
            let too_long = temp.path().join("x".repeat(10_000));
            assert!(mark_in_links(&too_long, 3, device_of).is_err());
        }
    }

    #[test]
    fn only_a_mount_of_the_top_folder_of_a_volume_has_the_mark_of_the_volume() {
        let mountinfo = b"22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n\
            97 22 8:17 / /media/CARD rw,relatime - vfat /dev/sdb1 rw\n\
            98 22 8:1 /home/photos /srv/sync ro,relatime - ext4 /dev/sda1 rw\n";
        assert!(mounts_the_whole_volume(mountinfo, 22));
        assert!(mounts_the_whole_volume(mountinfo, 97));
        assert!(
            !mounts_the_whole_volume(mountinfo, 98),
            "a bind mount of a folder inside the volume"
        );
        assert!(
            !mounts_the_whole_volume(mountinfo, 2),
            "the id is the whole field"
        );
        assert!(!mounts_the_whole_volume(mountinfo, 5), "an id with no line");
    }

    /// The marks are of the form that macOS gave in a guest: with a serial
    /// number, made up for the second one of two cards with none, and of an
    /// APFS volume.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mark_that_the_system_made_up_for_a_mount_is_none() {
        let with_version = |version: u8| {
            let mut uuid = [0xa7; 16];
            uuid[6] = version << 4 | 0x0b;
            uuid
        };
        for (kind, version, is_true) in [
            ("msdos", 3, true),
            ("exfat", 3, true),
            ("msdos", 4, false),
            ("exfat", 4, false),
            ("apfs", 4, true),
            ("hfs", 3, true),
        ] {
            assert_eq!(
                is_on_the_disk(&with_version(version), kind),
                is_true,
                "{kind}, version {version}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_the_top_folder_of_a_volume_has_a_volume_mark() {
        let temp = tempfile::TempDir::new().expect("temp");
        let folder = temp.path().join("folder");
        std::fs::create_dir(&folder).expect("folder");
        let file = temp.path().join("file.txt");
        std::fs::write(&file, b"file").expect("file");
        assert_eq!(volume_mark(&folder).expect("read"), None);
        assert_eq!(volume_mark(&file).expect("read"), None);
        // A folder that is gone is an error, never a folder with no mark.
        assert_eq!(
            volume_mark(&temp.path().join("gone"))
                .expect_err("gone")
                .kind(),
            io::ErrorKind::NotFound
        );
        let top = volume_mark(Path::new("/")).expect("the top folder of the system reads");
        assert_eq!(volume_mark(Path::new("/")).expect("read"), top);
        #[cfg(target_os = "macos")]
        assert!(
            top.is_some(),
            "the volume of the system of a Mac has a mark"
        );
    }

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

    /// A share that does not answer for a moment is not on the volume of the
    /// folder above it.
    #[cfg(unix)]
    #[test]
    fn a_look_that_fails_names_no_volume() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::TempDir::new().expect("temp");
        let closed = temp.path().join("closed");
        std::fs::create_dir_all(closed.join("in")).expect("folders");
        let mode = |mode| std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(mode));
        mode(0o000).expect("close");
        let is_refused = closed.join("in").symlink_metadata().is_err();

        let looks = [
            volume_of(&closed.join("in")).map(drop),
            volume_root_of(&closed.join("in")).map(drop),
        ];

        mode(0o700).expect("open");
        // A user that permissions do not stop sees the folder.
        for look in looks {
            assert_eq!(look.is_err(), is_refused, "{look:?}");
        }
        assert!(volume_of(&closed.join("not/there/yet")).is_ok());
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
    fn a_copy_on_a_volume_takes_the_content_and_a_link_as_a_link() {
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
        let record = copy_on_volume(&tree, &copy, &volume).expect("copied");
        assert_eq!(record.copied_bytes(), 7, "the bytes of the two files");
        assert_eq!(record.kept_an_entry(), None);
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
            std::fs::symlink_metadata(copy.join("a/link"))
                .expect("the link")
                .file_type()
                .is_symlink(),
            "a link is never followed"
        );
        assert_eq!(
            std::fs::read_link(copy.join("a/link")).expect("its target"),
            temp.path(),
            "the copy of a link has the same target text"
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

    /// A volume that tells case apart holds `Notes` and `notes`, and the
    /// destination has one name for both. The hook gives the destination
    /// what the copy of the first one left at the name: the second one
    /// writes over nothing, through no link, and stays at its path.
    #[cfg(unix)]
    #[test]
    fn a_copy_never_writes_to_a_name_that_is_taken_and_leaves_that_entry() {
        type Make = fn(&Path, &Path);
        let makes: [(&str, Make); 3] = [
            ("a file", |_, taken| {
                std::fs::write(taken, b"the first one").expect("file");
            }),
            ("a link to a file outside", |outside, taken| {
                std::os::unix::fs::symlink(outside, taken).expect("link");
            }),
            ("a folder", |_, taken| {
                std::fs::create_dir(taken).expect("folder");
            }),
        ];
        for (case, make) in makes {
            for second in ["a file", "a folder", "a link"] {
                let temp = tempfile::TempDir::new().expect("temp");
                let outside = temp.path().join("outside.txt");
                std::fs::write(&outside, b"outside").expect("file");
                let tree = temp.path().join("tree");
                std::fs::create_dir(&tree).expect("folder");
                std::fs::write(tree.join("other.txt"), b"other").expect("file");
                let entry = tree.join("notes");
                match second {
                    "a file" => std::fs::write(&entry, b"the second one").expect("file"),
                    "a folder" => {
                        std::fs::create_dir(&entry).expect("folder");
                        std::fs::write(entry.join("inner.txt"), b"inner").expect("file");
                    }
                    _ => std::os::unix::fs::symlink("other.txt", &entry).expect("link"),
                }
                let copy = temp.path().join("copy");
                let taken = copy.join("notes");
                let hook = {
                    let (taken, outside) = (taken.clone(), outside.clone());
                    copy_hook::set(move |destination| {
                        if destination == taken {
                            make(&outside, &taken);
                        }
                    })
                };
                let volume = volume_of(&tree).expect("volume");

                let record = copy_on_volume(&tree, &copy, &volume).expect("copied");
                drop(hook);
                let shown = format!("{second} after {case}");
                assert!(
                    record
                        .kept_an_entry()
                        .is_some_and(|why| why.contains("notes")),
                    "{shown}: {record:?}"
                );
                assert_eq!(
                    std::fs::read(&outside).expect("file"),
                    b"outside",
                    "{shown}"
                );
                match case {
                    "a file" => assert_eq!(
                        std::fs::read(&taken).expect("the first one"),
                        b"the first one",
                        "{shown}"
                    ),
                    "a folder" => assert!(
                        std::fs::read_dir(&taken).expect("folder").next().is_none(),
                        "{shown}: merged"
                    ),
                    _ => assert_eq!(
                        std::fs::read_link(&taken).expect("link"),
                        outside,
                        "{shown}"
                    ),
                }

                assert_eq!(
                    remove_as_copied(&tree, &volume, &record).expect("removed"),
                    Removal::Part,
                    "{shown}"
                );
                assert!(!tree.join("other.txt").exists(), "{shown}");
                assert!(
                    std::fs::symlink_metadata(&entry).is_ok(),
                    "{shown}: the second one went, and the copy holds nothing of it"
                );
            }
        }
    }

    /// The names of the files of `folder` whose copy is in `copy`.
    fn copied_files(folder: &Path, copy: &Path) -> Vec<std::ffi::OsString> {
        let mut copied: Vec<_> = std::fs::read_dir(folder)
            .expect("folder")
            .flatten()
            .filter(|entry| entry.path().is_file() && copy.join(entry.file_name()).is_file())
            .map(|entry| entry.file_name())
            .collect();
        copied.sort();
        copied
    }

    /// While a folder is copied, a program saves one file of it by a
    /// rename over it (another node, another size), appends to another,
    /// and makes a new file in it. The removal leaves those three and
    /// the folder that holds them, and takes the rest, also a folder in
    /// it that the copy read whole.
    #[test]
    fn a_removal_after_a_copy_takes_only_what_the_copy_read() {
        let temp = tempfile::TempDir::new().expect("temp");
        let tree = temp.path().join("tree");
        std::fs::create_dir_all(tree.join("sub")).expect("folders");
        for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"] {
            std::fs::write(tree.join(name), name).expect("file");
        }
        std::fs::write(tree.join("sub/f.txt"), b"f").expect("file");
        let copy = temp.path().join("copy");
        let changed = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _hook = {
            let (tree, copy, changed) = (tree.clone(), copy.clone(), changed.clone());
            let saved = temp.path().join("saved.tmp");
            copy_hook::set(move |_| {
                let copied = copied_files(&tree, &copy);
                if !changed.borrow().is_empty() || copied.len() < 2 {
                    return;
                }
                let (replaced, grown) = (tree.join(&copied[0]), tree.join(&copied[1]));
                std::fs::write(&saved, b"the version saved during the copy").expect("save");
                std::fs::rename(&saved, &replaced).expect("an atomic save");
                let mut appended = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&grown)
                    .expect("open to append");
                io::Write::write_all(&mut appended, b" and more").expect("grow");
                std::fs::write(tree.join("new.txt"), b"new").expect("a new file");
                changed.borrow_mut().extend(copied[..2].iter().cloned());
            })
        };
        let volume = volume_of(&tree).expect("volume");

        let record = copy_on_volume(&tree, &copy, &volume).expect("copied");
        let changed = changed.borrow().clone();
        assert_eq!(changed.len(), 2, "the hook ran during the copy");
        assert!(record.is_whole());
        assert_eq!(
            remove_as_copied(&tree, &volume, &record).expect("removed"),
            Removal::Part
        );

        let mut left: Vec<_> = std::fs::read_dir(&tree)
            .expect("the folder stays")
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        left.sort();
        let mut expected = changed.clone();
        expected.push("new.txt".into());
        expected.sort();
        assert_eq!(
            left, expected,
            "what came or changed stays, and nothing else"
        );
        assert_eq!(
            std::fs::read(tree.join(&changed[0])).expect("saved"),
            b"the version saved during the copy"
        );
        assert!(
            std::fs::read(tree.join(&changed[1]))
                .expect("grown")
                .ends_with(b" and more")
        );
        for name in &changed {
            assert_eq!(
                std::fs::read(copy.join(name)).expect("the copy"),
                name.as_encoded_bytes(),
                "the copy holds what it read"
            );
        }
        assert_eq!(std::fs::read(copy.join("sub/f.txt")).expect("f"), b"f");
        assert!(!copy.join("new.txt").exists());
    }

    /// A tree that nothing changed goes whole, and so does a file.
    #[test]
    fn a_removal_after_a_copy_takes_a_tree_that_did_not_change_whole() {
        let temp = tempfile::TempDir::new().expect("temp");
        let tree = temp.path().join("tree");
        std::fs::create_dir_all(tree.join("sub/empty")).expect("folders");
        std::fs::write(tree.join("sub/a.txt"), b"a").expect("file");
        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.path(), tree.join("link")).expect("link");
        let file = temp.path().join("file.txt");
        std::fs::write(&file, b"file").expect("file");
        let volume = volume_of(&tree).expect("volume");

        let record = copy_on_volume(&tree, &temp.path().join("copy"), &volume).expect("copied");
        assert_eq!(
            remove_as_copied(&tree, &volume, &record).expect("removed"),
            Removal::All
        );
        assert!(!tree.exists(), "a link that the copy made goes too");
        let record =
            copy_on_volume(&file, &temp.path().join("file-copy.txt"), &volume).expect("copied");
        assert_eq!(
            remove_as_copied(&file, &volume, &record).expect("removed"),
            Removal::All
        );
        assert!(!file.exists());
    }

    /// A file that another node took the place of after the copy, with
    /// the same size and the same modification time, is another file:
    /// it stays, and so does a folder that another folder replaced.
    #[cfg(unix)]
    #[test]
    fn an_entry_that_another_node_replaced_stays_with_the_same_size_and_time() {
        let temp = tempfile::TempDir::new().expect("temp");
        let file = temp.path().join("file.txt");
        std::fs::write(&file, b"same").expect("file");
        let folder = temp.path().join("folder");
        std::fs::create_dir(&folder).expect("folder");
        let volume = volume_of(&file).expect("volume");
        let file_record =
            copy_on_volume(&file, &temp.path().join("file-copy.txt"), &volume).expect("copied");
        let folder_record =
            copy_on_volume(&folder, &temp.path().join("folder-copy"), &volume).expect("copied");

        let time = std::fs::metadata(&file)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        let saved = temp.path().join("saved.tmp");
        std::fs::write(&saved, b"SAME").expect("save");
        std::fs::File::open(&saved)
            .and_then(|saved| saved.set_modified(time))
            .expect("the same time");
        std::fs::rename(&saved, &file).expect("an atomic save");
        // The folder goes aside and is not removed: a file system that
        // gives a freed inode number again at once (ext4) would give it
        // to the new folder.
        std::fs::rename(&folder, temp.path().join("aside")).expect("the folder goes");
        std::fs::create_dir(&folder).expect("another folder");

        assert_eq!(
            remove_as_copied(&file, &volume, &file_record).expect("removal"),
            Removal::Nothing
        );
        assert_eq!(std::fs::read(&file).expect("stays"), b"SAME");
        assert_eq!(
            remove_as_copied(&folder, &volume, &folder_record).expect("removal"),
            Removal::Nothing
        );
        assert!(folder.is_dir());
    }

    /// A record that is full makes the copy pass over the entries that
    /// come after: the copy holds a part, the removal takes that part,
    /// and the rest stays for a next copy.
    #[test]
    fn a_copy_whose_record_is_full_moves_a_part_and_leaves_the_rest() {
        let temp = tempfile::TempDir::new().expect("temp");
        let tree = temp.path().join("tree");
        std::fs::create_dir(&tree).expect("folder");
        for name in ["a", "b", "c", "d", "e"] {
            std::fs::write(tree.join(name), name).expect("file");
        }
        let volume = volume_of(&tree).expect("volume");
        let copy = temp.path().join("copy");

        // The folder and two files.
        let record = copy_with_room(&tree, &copy, &volume, 3).expect("copied");
        assert!(!record.is_whole());
        assert_eq!(
            std::fs::read_dir(&copy).expect("copy").count(),
            2,
            "the copy holds two files"
        );
        assert_eq!(
            remove_as_copied(&tree, &volume, &record).expect("removed"),
            Removal::Part
        );
        for name in ["a", "b", "c", "d", "e"] {
            assert_ne!(
                tree.join(name).exists(),
                copy.join(name).exists(),
                "{name} is in one place"
            );
        }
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
        crate::fs_ops::remove_empty_folder(&root.join("a/b/c")).expect("removed by another writer");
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

    /// macOS takes a folder that holds only files with a name `._*` for
    /// an empty one, and removes it with them.
    #[test]
    fn a_folder_that_was_made_stays_with_a_file_named_like_one_of_macos() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path();
        let mut folder = FolderOnOneVolume::open_or_make(root, Path::new("new/deeper"))
            .expect("the folders are made");
        let theirs = root.join("new/deeper/._notes.txt");
        std::fs::write(&theirs, b"of the user").expect("a file of another writer");
        let error = folder
            .remove_made_folders()
            .expect_err("the folder is not empty");
        assert_eq!(error.kind(), io::ErrorKind::DirectoryNotEmpty, "{error}");
        assert_eq!(std::fs::read(&theirs).expect("the file"), b"of the user");
    }

    /// The removal of a large tree takes long. Another folder can have the
    /// name when the last step comes, and a list of the open folder says
    /// nothing about that one.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_took_the_name_of_an_open_one_stays() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path();
        std::fs::create_dir(root.join("docs")).expect("the folder");
        let parent = one_volume::open_dir(root).expect("the folder above");
        let name = one_volume::c_name(std::ffi::OsStr::new("docs")).expect("a name");
        let open = one_volume::open_dir_at(&parent, &name).expect("the folder is open");
        std::fs::rename(root.join("docs"), root.join("moved")).expect("the user moves it");
        std::fs::create_dir(root.join("docs")).expect("another folder");
        let theirs = root.join("docs/._notes.txt");
        std::fs::write(&theirs, b"of the user").expect("a file in it");

        let error = one_volume::remove_empty_at(&parent, &name, &open).expect_err("another folder");
        assert_eq!(error.kind(), io::ErrorKind::DirectoryNotEmpty, "{error}");
        assert_eq!(std::fs::read(&theirs).expect("the file"), b"of the user");

        std::fs::remove_dir_all(root.join("docs")).expect("the other folder goes");
        std::fs::rename(root.join("moved"), root.join("docs")).expect("it is back");
        one_volume::remove_empty_at(&parent, &name, &open).expect("the open folder goes");
        assert!(!root.join("docs").exists());
    }

    /// Removes the folder `docs` in `root`, held open or by its path.
    #[cfg(target_os = "macos")]
    fn remove_docs(root: &Path, held_open: bool) -> io::Result<()> {
        if !held_open {
            return remove_empty_folder(&root.join("docs"));
        }
        let parent = one_volume::open_dir(root)?;
        let name = one_volume::c_name(std::ffi::OsStr::new("docs"))?;
        let open = one_volume::open_dir_at(&parent, &name)?;
        one_volume::remove_empty_at(&parent, &name, &open)
    }

    /// What this device knows of a folder on a share can be a minute old.
    #[cfg(target_os = "macos")]
    #[test]
    fn on_a_share_a_folder_goes_only_by_what_the_server_has() {
        for held_open in [true, false] {
            let temp = tempfile::TempDir::new().expect("temp");
            std::fs::create_dir(temp.path().join("docs")).expect("the folder");
            let theirs = temp.path().join("docs/._notes.txt");
            let of_another_device = theirs.clone();
            a_share::answer_with(move || std::fs::write(of_another_device, b"another device"));
            let error = remove_docs(temp.path(), held_open).expect_err("a file is in it");
            assert_eq!(error.kind(), io::ErrorKind::DirectoryNotEmpty, "{error}");
            let kept = std::fs::read(&theirs).expect("the file");
            assert_eq!(kept, b"another device", "held open: {held_open}");
        }
    }

    /// A volume that another program serves can refuse a call of the
    /// question, and so can a folder that this user may not search. No such
    /// folder would go. A server that does not answer
    /// says nothing about what is in the folder, so that one stays.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_volume_that_knows_no_question_gets_a_plain_list() {
        let refusals = [
            (libc::ENOTSUP, true),
            (libc::ENOSYS, true),
            (libc::EINVAL, true),
            (libc::EACCES, true),
            (libc::ETIMEDOUT, false),
        ];
        for ((code, goes), held_open) in refusals
            .into_iter()
            .flat_map(|refusal| [(refusal, true), (refusal, false)])
        {
            let refuses = || a_share::answer_with(move || Err(io::Error::from_raw_os_error(code)));
            let temp = tempfile::TempDir::new().expect("temp");
            let docs = temp.path().join("docs");
            std::fs::create_dir(&docs).expect("the folder");
            std::fs::write(docs.join("._notes.txt"), b"of the user").expect("a file");
            refuses();
            remove_docs(temp.path(), held_open).expect_err("the list shows the file");
            assert!(docs.join("._notes.txt").is_file(), "{code}, {held_open}");

            std::fs::remove_file(docs.join("._notes.txt")).expect("the file goes");
            refuses();
            let removed = remove_docs(temp.path(), held_open);
            assert_eq!(removed.is_ok(), goes, "{code}, {held_open}: {removed:?}");
            assert_eq!(docs.exists(), !goes, "{code}, {held_open}");
        }
    }

    /// A plain open of a pipe waits for a program that writes into it.
    #[cfg(unix)]
    #[test]
    fn a_pipe_at_the_path_holds_no_removal() {
        let temp = tempfile::TempDir::new().expect("temp");
        let pipe = temp.path().join("docs");
        let made = std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .expect("mkfifo");
        assert!(made.success(), "mkfifo must succeed");
        let (tell, told) = std::sync::mpsc::channel();
        let path = pipe.clone();
        std::thread::spawn(move || tell.send(remove_empty_folder(&path)));
        told.recv_timeout(std::time::Duration::from_secs(20))
            .expect("the removal ends")
            .expect_err("a pipe is no folder");
        assert!(pipe.symlink_metadata().is_ok(), "it stays");
    }

    #[test]
    fn a_folder_on_one_volume_makes_no_folder_at_or_above_a_known_one() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path();
        std::fs::create_dir(root.join("there")).expect("folder");
        let known = Path::new("there").join("known");
        for below in [Path::new(""), &Path::new("new").join("deeper")] {
            let error = FolderOnOneVolume::open_or_make_below(root, &known, below)
                .err()
                .expect("the known folder is missing");
            assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
            assert!(!root.join("there").join("known").exists());
        }

        std::fs::create_dir(root.join(&known)).expect("the known folder");
        let below = Path::new("new").join("deeper");
        let mut folder =
            FolderOnOneVolume::open_or_make_below(root, &known, &below).expect("opened");
        assert!(root.join(&known).join(&below).is_dir());
        folder.remove_made_folders().expect("the folders go");
        assert!(!root.join(&known).join("new").exists());
        assert!(root.join(&known).is_dir(), "it did not make this one");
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

    /// Gives a folder a modification time long before it was made, as
    /// `touch -t` and `rsync -a` do.
    #[cfg(unix)]
    fn make_it_look_old(folder: &Path) {
        let long_ago = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        std::fs::File::open(folder)
            .and_then(|open| open.set_modified(long_ago))
            .expect("an older time");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_with_another_name_and_an_older_time_is_still_that_folder() {
        let temp = tempfile::TempDir::new().expect("temp");
        let [folder, moved] = ["folder", "moved"].map(|name| temp.path().join(name));
        std::fs::create_dir(&folder).expect("folder");
        let Some(before) = what_tells_a_folder(&folder) else {
            return;
        };
        std::fs::rename(&folder, &moved).expect("rename");
        make_it_look_old(&moved);
        std::fs::create_dir(&folder).expect("another folder");
        assert_eq!(what_tells_a_folder(&moved).as_ref(), Some(&before));
        assert_ne!(what_tells_a_folder(&folder).as_ref(), Some(&before));

        // The same with the volume, and nothing but a folder has a mark.
        let marks = FolderMarks::on_the_volume_of(&folder).expect("this volume");
        assert_eq!(
            FolderMarks::on_the_volume_of(temp.path()).as_ref(),
            Some(&marks)
        );
        let mark = |path: &Path| marks.of(&std::fs::symlink_metadata(path).expect("metadata"));
        let of_moved = mark(&moved).expect("a mark");
        assert!(of_moved.ends_with(&before), "{of_moved} and {before}");
        assert_ne!(mark(&folder), Some(of_moved));
        let file = temp.path().join("file.txt");
        std::fs::write(&file, b"file").expect("file");
        assert_eq!(mark(&file), None);
    }

    /// No mark comes back with another folder, also with one that is made in
    /// the moment in which the first one goes. A Mac gives no number again.
    #[cfg(target_os = "macos")]
    #[test]
    fn thousands_of_folders_never_have_one_mark_twice() {
        let temp = tempfile::TempDir::new().expect("temp");
        let folder = temp.path().join("folder");
        let marks = FolderMarks::on_the_volume_of(temp.path()).expect("APFS or HFS+");
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..5_000 {
            std::fs::create_dir(&folder).expect("folder");
            let metadata = std::fs::symlink_metadata(&folder).expect("metadata");
            assert!(seen.insert(marks.of(&metadata).expect("a mark")));
            remove_empty_folder(&folder).expect("removal");
        }
    }

    /// Linux gives the number of a removed folder to the next one at once.
    /// The time when a folder was made tells the two apart, as soon as the
    /// clock of the file system went on by one tick, a few milliseconds. So a
    /// mark can come back only from a folder that lived for less than that.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_that_takes_the_number_of_another_one_has_another_mark() {
        let temp = tempfile::TempDir::new().expect("temp");
        let [folder, clock] = ["folder", "clock"].map(|name| temp.path().join(name));
        let Some(marks) = FolderMarks::on_the_volume_of(temp.path()) else {
            return;
        };
        let look = || std::fs::symlink_metadata(&folder).expect("metadata");
        let mut seen = std::collections::BTreeSet::new();
        std::fs::create_dir(&folder).expect("folder");
        for _ in 0..500 {
            let before = look();
            assert!(seen.insert(marks.of(&before).expect("a mark")));
            loop {
                std::fs::create_dir(&clock).expect("a folder of this tick");
                let now = std::fs::symlink_metadata(&clock).expect("metadata");
                remove_empty_folder(&clock).expect("removal");
                if now.created().expect("time") > before.created().expect("time") {
                    break;
                }
            }
            remove_empty_folder(&folder).expect("removal");
            std::fs::create_dir(&folder).expect("another folder in the same moment");
        }
    }

    /// Two files of one size and one time, as a package tool writes them.
    #[test]
    fn a_new_file_with_the_size_and_the_time_of_the_old_one_has_another_number() {
        let temp = tempfile::TempDir::new().expect("temp");
        let [file, moved] = ["file", "moved"].map(|name| temp.path().join(name));
        let one_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(499_162_500);
        let write = |content: &[u8]| {
            std::fs::write(&file, content).expect("file");
            std::fs::File::options()
                .append(true)
                .open(&file)
                .and_then(|open| open.set_modified(one_time))
                .expect("the time");
        };
        let number =
            |path: &Path| number_of_a_file(&std::fs::symlink_metadata(path).expect("a file"));
        write(b"version 1");
        let before = number(&file);
        assert_eq!(before.is_some(), cfg!(unix));
        std::fs::rename(&file, &moved).expect("rename");
        write(b"version 2");
        assert_eq!(number(&moved), before);
        std::fs::remove_file(&moved).expect("the old one goes");
        std::fs::remove_file(&file).expect("the new one goes");
        write(b"version 3");
        if cfg!(unix) {
            assert_ne!(number(&file), before);
        }
    }

    /// A folder deep in a volume knows the mark of it, also behind the folders
    /// of the data volume that macOS shows at `/`.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_knows_the_mark_of_its_volume() {
        let temp = tempfile::TempDir::new().expect("temp");
        let mark = mark_of_the_volume_of(temp.path()).expect("the mark");
        assert_eq!(mark.expect("APFS has one").len(), 32);
        let gone = temp.path().join("gone");
        assert!(mark_of_the_volume_of(&gone).is_err());
        assert!(volume_keeps_numbers(&gone).is_err(), "no answer");
        assert!(!volume_tells_folders_apart(&gone));
    }

    #[test]
    fn a_share_never_tells_folders_apart() {
        let temp = tempfile::TempDir::new().expect("temp");
        if cfg!(target_os = "macos") {
            assert!(volume_tells_folders_apart(temp.path()));
            assert!(FolderMarks::on_the_volume_of(temp.path()).is_some());
        }
        a_share::pretend();
        assert!(!volume_tells_folders_apart(temp.path()));
    }

    #[test]
    fn on_a_share_a_rename_in_a_folder_takes_a_free_name_and_no_other() {
        let temp = tempfile::TempDir::new().expect("temp");
        let [from, to] = ["from.txt", "to.txt"].map(|name| temp.path().join(name));
        std::fs::write(&from, b"from").expect("a file");
        std::fs::write(&to, b"to").expect("a file");
        a_share::pretend();

        let taken = noclobber_rename_on_this_device(&from, &to).expect_err("a taken name");
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&to).expect("it stays"), b"to");

        std::fs::remove_file(&to).expect("the name is free");
        noclobber_rename_on_this_device(&from, &to).expect("a free name");
        assert_eq!(std::fs::read(&to).expect("renamed"), b"from");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn on_a_share_a_rename_replaces_no_file_that_the_system_does_not_know_of() {
        let temp = tempfile::TempDir::new().expect("temp");
        let [from, to] = ["from.txt", "to.txt"].map(|name| temp.path().join(name));
        std::fs::write(&from, b"from").expect("a file");
        a_share::pretend();
        a_share::another_device_saves(&to, b"saved on another device");

        let taken = noclobber_rename_on_this_device(&from, &to).expect_err("a taken name");

        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&from).expect("it stays"), b"from");
        assert_eq!(
            std::fs::read(&to).expect("it stays"),
            b"saved on another device"
        );
    }

    /// The answer is about the folder that was there at the question.
    #[cfg(target_os = "macos")]
    #[test]
    fn on_a_share_a_rename_goes_into_the_folder_of_the_question() {
        let temp = tempfile::TempDir::new().expect("temp");
        let [from, folder, away] = ["from.txt", "docs", "away"].map(|name| temp.path().join(name));
        std::fs::write(&from, b"from").expect("a file");
        std::fs::create_dir(&folder).expect("a folder");
        let to = folder.join("to.txt");
        a_share::pretend();
        let (there, gone) = (folder.clone(), away.clone());
        a_share::at_the_question_for(&to, move || {
            std::fs::rename(&there, gone).expect("the folder leaves");
            std::fs::create_dir(&there).expect("another folder");
            std::fs::write(there.join("to.txt"), b"another").expect("another file");
        });

        noclobber_rename_on_this_device(&from, &to).expect("the name was free");

        assert_eq!(std::fs::read(&to).expect("it stays"), b"another");
        assert_eq!(std::fs::read(away.join("to.txt")).expect("moved"), b"from");
    }

    /// The look opens what has the name, and these cannot be opened.
    #[cfg(target_os = "macos")]
    #[test]
    fn on_a_share_a_link_and_a_file_that_nobody_may_read_have_their_names() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::TempDir::new().expect("temp");
        let [link, closed, free] = ["link", "closed", "free"].map(|name| temp.path().join(name));
        std::os::unix::fs::symlink("nowhere", &link).expect("a link");
        std::fs::write(&closed, b"closed").expect("a file");
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).expect("closed");

        let folder = OpenFolder::open(temp.path()).expect("the folder");
        for (path, is_free) in [(&link, false), (&closed, false), (&free, true)] {
            let name = Path::new(path.file_name().expect("a name"));
            assert_eq!(
                is_free_now(&folder, name).expect("an answer"),
                is_free,
                "{name:?}"
            );
        }
    }

    /// A volume that another program serves can refuse a call of the question.
    /// Nothing would come down there, and each file would be tried again.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_volume_that_knows_no_question_gets_a_plain_look() {
        let temp = tempfile::TempDir::new().expect("temp");
        let [from, to] = ["from.txt", "to.txt"].map(|name| temp.path().join(name));
        std::fs::write(&from, b"from").expect("a file");
        std::fs::write(&to, b"to").expect("a file");
        a_share::pretend();
        a_share::knows_no_question();

        let folder = OpenFolder::open(temp.path()).expect("the folder");
        assert!(!is_free_now(&folder, Path::new("to.txt")).expect("an answer"));
        std::fs::remove_file(&to).expect("the name is free");
        noclobber_rename_on_this_device(&from, &to).expect("a free name");
        assert_eq!(std::fs::read(&to).expect("renamed"), b"from");
    }

    #[test]
    fn a_removal_by_a_look_takes_what_the_look_read_and_nothing_else() {
        let temp = tempfile::TempDir::new().expect("temp");
        let folder = temp.path().join("folder");
        std::fs::create_dir_all(folder.join("sub")).expect("folders");
        for name in ["a.txt", "sub/b.txt", "sub/c.txt"] {
            std::fs::write(folder.join(name), name).expect("a file");
        }
        let volume = volume_of(&folder).expect("volume");
        let look = look_at_the_tree(&folder, &volume).expect("a look");
        let newest = ["a.txt", "sub", "sub/b.txt", "sub/c.txt"]
            .iter()
            .filter_map(|name| change_time(&folder.join(name).symlink_metadata().ok()?))
            .max();
        assert_eq!(look.newest_change, newest);

        std::fs::write(folder.join("sub/new.txt"), b"new").expect("a new file");
        std::fs::write(folder.join("sub/c.txt"), b"another size").expect("a changed file");
        let removal = remove_as_copied(&folder, &volume, &look.record).expect("a removal");

        assert_eq!(removal, Removal::Part);
        assert!(!folder.join("a.txt").exists() && !folder.join("sub/b.txt").exists());
        assert_eq!(
            std::fs::read(folder.join("sub/new.txt")).expect("it stays"),
            b"new"
        );
        assert_eq!(
            std::fs::read(folder.join("sub/c.txt")).expect("it stays"),
            b"another size"
        );
    }

    /// macOS takes such a file for its own when it removes the folder.
    #[test]
    fn a_removal_by_a_look_keeps_a_new_file_whose_name_starts_with_a_dot_and_an_underscore() {
        let temp = tempfile::TempDir::new().expect("temp");
        let folder = temp.path().join("folder");
        std::fs::create_dir(&folder).expect("folder");
        std::fs::write(folder.join("a.txt"), b"a").expect("a file");
        let volume = volume_of(&folder).expect("volume");
        let look = look_at_the_tree(&folder, &volume).expect("a look");
        std::fs::write(folder.join("._mine.txt"), b"mine").expect("a new file");

        let removal = remove_as_copied(&folder, &volume, &look.record).expect("a removal");

        assert_eq!(removal, Removal::Part);
        assert_eq!(
            std::fs::read(folder.join("._mine.txt")).expect("it stays"),
            b"mine"
        );
    }

    /// Tests with real disk images. They make, attach, and detach
    /// images, which a contributor's Mac must not do: they run in a Tier
    /// VM guest (`tools/vm/workloads/disks.sh`), and refuse to run on a
    /// Mac that is not a virtual machine.
    #[cfg(target_os = "macos")]
    mod in_a_guest {
        use super::*;
        use std::process::Command;

        /// A disk image attached over a folder, with a file on it,
        /// detached and removed on drop.
        struct RealDisk {
            image: PathBuf,
            device: Option<String>,
        }

        impl RealDisk {
            fn attached_at(image: &Path, at: &Path) -> Self {
                Self::with(image, at, "APFS", "16m")
            }

            fn with(image: &Path, at: &Path, filesystem: &str, size: &str) -> Self {
                assert_eq!(
                    vapor_virtual_mac::refusal(),
                    None,
                    "attaches disk images: runs in a virtual machine only"
                );
                let made = Command::new("hdiutil")
                    .args(["create", "-quiet", "-size", size, "-fs", filesystem])
                    .args(["-volname", "VAPORTEST"])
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

        /// The call itself, with no question to the volume before it.
        #[allow(unsafe_code)]
        fn raw_rename(from: &Path, to: &Path, flags: libc::c_uint) -> Option<io::Error> {
            let c = |path: &Path| {
                use std::os::unix::ffi::OsStrExt;
                std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path")
            };
            let (from, to) = (c(from), c(to));
            // SAFETY: both pointers reference NUL-terminated buffers that
            // live for the duration of the call.
            let rc = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), flags) };
            (rc != 0).then(io::Error::last_os_error)
        }

        /// What a card says that it can do, and what the calls do there:
        /// a macOS can answer OK to a call that the card does not know.
        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn no_taken_name_and_no_exchange_loses_a_file_on_a_card() {
            for filesystem in ["ExFAT", "MS-DOS FAT32"] {
                let temp = tempfile::TempDir::new().expect("temp");
                let at = temp.path().join("card");
                std::fs::create_dir(&at).expect("mount point");
                let _disk = RealDisk::with(&temp.path().join("card.dmg"), &at, filesystem, "64m");
                let (one, two) = (at.join("one"), at.join("two"));
                let write = || {
                    std::fs::write(&one, "one").expect("file");
                    std::fs::write(&two, "two").expect("file");
                };
                let texts =
                    || [&one, &two].map(|path| std::fs::read_to_string(path).unwrap_or("-".into()));
                for (what, flag, call) in [
                    ("exchange", libc::RENAME_SWAP, libc::VOL_CAP_INT_RENAME_SWAP),
                    (
                        "refuse a taken name",
                        libc::RENAME_EXCL,
                        libc::VOL_CAP_INT_RENAME_EXCL,
                    ),
                ] {
                    write();
                    println!(
                        "{filesystem}, {what}: the volume says {:?}, the call says {:?}, then {:?}",
                        volume_knows(at::WORKING_FOLDER, &at, call),
                        raw_rename(&one, &two, flag),
                        texts()
                    );
                }

                write();
                match atomic_swap(&one, &two) {
                    Ok(()) => assert_eq!(texts(), ["two", "one"], "{filesystem}"),
                    Err(error) => {
                        assert_eq!(error.kind(), io::ErrorKind::Unsupported, "{filesystem}");
                        assert_eq!(texts(), ["one", "two"], "{filesystem}");
                    }
                }

                let by_path =
                    |from: &str, to: &str| atomic_noclobber_rename(&at.join(from), &at.join(to));
                let below = |from: &str, to: &str| {
                    OpenFolder::open(&at)?.rename_to_a_free_name(Path::new(from), Path::new(to))
                };
                type Rename<'a> = &'a dyn Fn(&str, &str) -> io::Result<()>;
                let forms: [(&str, Rename<'_>); 2] =
                    [("by path", &by_path), ("below an open folder", &below)];
                for (form, rename) in forms {
                    let case = format!("{filesystem}, {form}");
                    write();
                    let error = rename("one", "two").expect_err("a taken name");
                    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{case}");
                    assert_eq!(texts(), ["one", "two"], "{case}");
                    std::fs::remove_file(&two).expect("a free name");
                    rename("one", "two").expect("renamed");
                    assert_eq!(texts(), ["-", "one"], "{case}");
                    rename("two", "TWO").expect("other capitals");
                    let names: Vec<_> = std::fs::read_dir(&at)
                        .expect("card")
                        .map(|entry| entry.expect("entry").file_name())
                        .collect();
                    assert!(names.contains(&"TWO".into()), "{case}: {names:?}");
                    std::fs::remove_file(at.join("TWO")).expect("clean");
                }
            }
        }

        /// The number and the time of a folder count only on a file system
        /// that keeps both. There they stay with the folder under another
        /// name, and a new folder at the old name has others.
        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn a_disk_tells_folders_apart_by_its_file_system() {
            let kinds = [
                ("ExFAT", false),
                ("MS-DOS FAT32", false),
                ("HFS+", true),
                ("APFS", true),
                ("APFS", true),
            ];
            let mut volumes = Vec::new();
            for (filesystem, tells) in kinds {
                let temp = tempfile::TempDir::new().expect("temp");
                let at = temp.path().join("disk");
                std::fs::create_dir(&at).expect("mount point");
                let _disk = RealDisk::with(&temp.path().join("disk.dmg"), &at, filesystem, "64m");
                let (folder, moved) = (at.join("folder"), at.join("moved"));
                std::fs::create_dir(&folder).expect("folder");
                assert_eq!(volume_tells_folders_apart(&folder), tells, "{filesystem}");
                let marks = FolderMarks::on_the_volume_of(&folder);
                assert_eq!(marks.is_some(), tells, "{filesystem}");
                if !tells {
                    continue;
                }
                // Another disk can give the same number, never the same mark.
                assert!(!volumes.contains(&marks), "{filesystem}: {marks:?}");
                volumes.push(marks);
                let mark = |path: &Path| what_tells_a_folder(path).expect("a mark");
                let before = mark(&folder);
                std::fs::rename(&folder, &moved).expect("rename");
                std::fs::write(moved.join("file.txt"), b"file").expect("file");
                make_it_look_old(&moved);
                std::fs::create_dir(&folder).expect("another folder");
                assert_eq!(mark(&moved), before, "{filesystem}");
                assert_ne!(mark(&folder), before, "{filesystem}");
            }
        }

        /// Another thread makes and removes the folder all the time. Each
        /// move into it either lands or leaves its file where it was.
        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn a_move_into_a_folder_that_goes_loses_no_file_on_a_card() {
            use std::sync::atomic::{AtomicBool, Ordering};

            for filesystem in ["ExFAT", "MS-DOS FAT32"] {
                let temp = tempfile::TempDir::new().expect("temp");
                let at = temp.path().join("card");
                std::fs::create_dir(&at).expect("mount point");
                let _disk = RealDisk::with(&temp.path().join("card.dmg"), &at, filesystem, "64m");
                let folder = at.join("docs");
                let stop = AtomicBool::new(false);
                let (mut landed, mut stayed) = (0, 0);
                std::thread::scope(|scope| {
                    scope.spawn(|| {
                        while !stop.load(Ordering::Relaxed) {
                            let _ = std::fs::create_dir(&folder);
                            // Time for a move to find the folder.
                            std::thread::sleep(std::time::Duration::from_millis(5));
                            let _ = crate::fs_ops::remove_empty_folder(&folder);
                        }
                    });
                    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
                    let mut lost = None;
                    while lost.is_none() && std::time::Instant::now() < end {
                        let (from, to) = (at.join("staged"), folder.join("report.txt"));
                        std::fs::write(&from, "the file").expect("source");
                        let answer = atomic_noclobber_rename(&from, &to);
                        match (&answer, to.exists(), from.exists()) {
                            (Ok(()), true, false) => landed += 1,
                            (Err(_), false, true) => stayed += 1,
                            found => lost = Some(format!("{found:?}")),
                        }
                        let _ = std::fs::remove_file(&to);
                    }
                    stop.store(true, Ordering::Relaxed);
                    assert_eq!(lost, None, "{filesystem}: a file is gone");
                });
                println!("{filesystem}: {landed} moves landed, {stayed} stayed");
                assert!(landed > 0, "{filesystem}: no move found the folder");
            }
        }

        /// exFAT answers "done" to a rename into a folder that is open and
        /// was removed, and the file is gone. An `OpenFolder` names both
        /// ends by a path below the open one, so the system looks the
        /// folder up at the rename, and the file is at one of the two
        /// places after it on each kind of disk.
        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn a_rename_below_an_open_folder_loses_no_file_on_a_card() {
            type Rename = fn(&OpenFolder, &Path, &Path) -> std::io::Result<()>;
            let renames: [(&str, Rename); 2] = [
                ("to a free name", |open, from, to| {
                    match open.rename_to_a_free_name(from, to) {
                        Err(error) if volume_has_no_noclobber_rename(&error) => {
                            open.rename(from, to)
                        }
                        renamed => renamed,
                    }
                }),
                ("plain", |open, from, to| open.rename(from, to)),
            ];
            for format in ["ExFAT", "MS-DOS FAT32", "APFS"] {
                let temp = tempfile::TempDir::new().expect("temp");
                let card = temp.path().join("card");
                std::fs::create_dir(&card).expect("mount point");
                let _disk = RealDisk::with(&temp.path().join("card.dmg"), &card, format, "64m");
                for (how, rename) in renames {
                    let case = format!("{format}, {how}");
                    let (root, away) = (card.join("root"), card.join("away"));
                    let (from, to) = (Path::new("a.txt"), Path::new("sub/a.txt"));
                    std::fs::create_dir_all(root.join("sub")).expect("folders");
                    std::fs::write(root.join(from), b"adopted").expect("file");
                    let open = OpenFolder::open(&root).expect("open");

                    crate::fs_ops::remove_empty_folder(&root.join("sub")).expect("the folder goes");
                    let error = rename(&open, from, to).expect_err(&case);
                    assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "{case}");
                    let kept = std::fs::read(root.join(from)).expect(&case);
                    assert_eq!(kept, b"adopted", "{case}");

                    std::fs::create_dir(root.join("sub")).expect("the folder is back");
                    std::fs::rename(&root, &away).expect("the root leaves");
                    std::fs::create_dir_all(root.join("sub")).expect("another root");
                    std::fs::write(root.join(from), b"another").expect("its file");
                    rename(&open, from, to).expect(&case);
                    let moved = std::fs::read(away.join(to)).expect(&case);
                    assert_eq!(moved, b"adopted", "{case}");
                    assert!(!away.join(from).exists(), "{case}");
                    let other = std::fs::read(root.join(from)).expect(&case);
                    assert_eq!(other, b"another", "{case}");
                    assert!(!root.join(to).exists(), "{case}");

                    drop(open);
                    for folder in [&root, &away] {
                        std::fs::remove_dir_all(folder).expect("clean");
                    }
                }
            }
        }

        /// Another thread makes and removes the folder that gets the file,
        /// while moves below an open folder go into it for `seconds` on each
        /// filesystem.
        fn moves_below_an_open_folder_race(filesystems: &[&str], seconds: u64) {
            use std::sync::atomic::{AtomicBool, Ordering};

            for filesystem in filesystems {
                let temp = tempfile::TempDir::new().expect("temp");
                let at = temp.path().join("card");
                std::fs::create_dir(&at).expect("mount point");
                let _disk = RealDisk::with(&temp.path().join("card.dmg"), &at, filesystem, "64m");
                let folder = at.join("docs");
                let stop = AtomicBool::new(false);
                let (mut landed, mut stayed, mut lost) = (0, 0, 0);
                std::thread::scope(|scope| {
                    scope.spawn(|| {
                        while !stop.load(Ordering::Relaxed) {
                            let _ = std::fs::create_dir(&folder);
                            // Time for a move to find the folder.
                            std::thread::sleep(std::time::Duration::from_millis(5));
                            let _ = crate::fs_ops::remove_empty_folder(&folder);
                        }
                    });
                    let end = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
                    while std::time::Instant::now() < end {
                        let (from, to) = (at.join("staged"), folder.join("report.txt"));
                        std::fs::write(&from, "the file").expect("source");
                        let _ = OpenFolder::open(&at).expect("open").rename_to_a_free_name(
                            Path::new("staged"),
                            Path::new("docs/report.txt"),
                        );
                        match (from.exists(), to.exists()) {
                            (true, _) => stayed += 1,
                            (false, true) => landed += 1,
                            (false, false) => lost += 1,
                        }
                        let _ = std::fs::remove_file(&to);
                    }
                    stop.store(true, Ordering::Relaxed);
                });
                println!("{filesystem}: {landed} landed, {stayed} stayed, {lost} lost");
                assert_eq!(lost, 0, "{filesystem}: {landed} landed, {stayed} stayed");
                assert!(landed > 0 && stayed > 0, "{filesystem}: no race");
            }
        }

        /// Short, because the jobs of CI on a Mac run it too.
        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn a_move_below_an_open_folder_into_one_that_goes_loses_no_file_on_a_card() {
            moves_below_an_open_folder_race(&["ExFAT", "MS-DOS FAT32"], 10);
        }

        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn a_long_race_of_moves_below_an_open_folder_loses_no_file() {
            moves_below_an_open_folder_race(&["ExFAT", "MS-DOS FAT32", "APFS"], 30);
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
