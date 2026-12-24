//! A new name in a cloud folder on a network share.
//!
//! A share has no rename that refuses a taken name, and another device can
//! write there at any moment. The one call that the servers answer rightly
//! is the exclusive create of a file. So a file claims its name first: an
//! exclusive create, a short fixed text in the new file, a look that the
//! text is still there, and then the rename of the real file over it.
//!
//! The text says what the file is, so a stop needs no record. Every Vapor
//! knows a claim by its bytes, takes its name for free, and never brings it
//! down. The id in it names the device and the one try. A claim of this
//! device whose try is not running goes, and so does any claim that is a day
//! old by the time of the server.
//!
//! One gap stays, as on a disk without such a rename: what another device
//! writes under the name between the look and the rename is replaced. It is
//! one round trip to the server. A stop between the create and the text
//! leaves an empty file under the name.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, Read, Seek, Write};
use std::path::Path;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use vapor_platform::fs_ops::{self, Asked, OpenFolder};
use vapor_shared::constants;

use super::taken_root::{OpenRoot, TakenRoot, is_a_folder_on_a_share};
use super::{copy_name_that_fits, nothing_is_there};

const BEFORE_THE_ID: &str = constants::provider::NAME_CLAIM_TEXT;
/// The device and the try, 16 hex digits each.
const ID_LENGTH: usize = 32;
/// The size of each claim. A file of another size is none, so only a file
/// of this size is read to find out.
const LENGTH: u64 = (BEFORE_THE_ID.len() + ID_LENGTH + 1) as u64;

/// How old a claim of another device is when that device counts as stopped.
const LONGEST_TRY: Duration =
    Duration::from_millis(constants::provider::STALE_TEMP_FILE_MAX_AGE_MILLIS);

/// The first half of the ids of this device. A process whose device id is
/// not stored has one of its own: it cannot tell its claims after a start.
static OF_THIS_DEVICE: LazyLock<String> = LazyLock::new(|| {
    vapor_shared::device_id::process_id_is_stored()
        .then(vapor_shared::device_id::for_process)
        .and_then(|id| vapor_shared::runtime_paths::volume_trash_scope(&id))
        .unwrap_or_else(random_half)
});
/// The ids of the tries that run in this process.
static RUNNING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn lock<T>(of: &'static Mutex<T>) -> MutexGuard<'static, T> {
    of.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn random_half() -> String {
    format!("{:016x}", RandomState::new().build_hasher().finish())
}

/// The id of one try to give a file its name, for as long as the try runs.
struct Claim(String);

impl Claim {
    fn new() -> Self {
        let id = format!("{}{}", *OF_THIS_DEVICE, random_half());
        lock(&RUNNING).insert(id.clone());
        Self(id)
    }

    fn text(&self) -> String {
        text_of(&self.0)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        lock(&RUNNING).remove(&self.0);
    }
}

fn text_of(id: &str) -> String {
    format!("{BEFORE_THE_ID}{id}\n")
}

/// The id in `bytes`, when they are the whole text of a claim.
fn id_in(bytes: &[u8]) -> Option<String> {
    let id = bytes
        .strip_prefix(BEFORE_THE_ID.as_bytes())?
        .strip_suffix(b"\n")?;
    let is_an_id = id.len() == ID_LENGTH
        && id
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    is_an_id
        .then(|| String::from_utf8(id.to_vec()).ok())
        .flatten()
}

/// The first bytes of `file`, one more than a claim has at most.
fn start_of(file: &mut fs::File) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(LENGTH as usize + 1);
    Read::by_ref(file)
        .take(LENGTH + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The id of the claim in the open `file`. A file that cannot be read is no
/// claim: only its bytes prove one, and a name that holds a claim reads as
/// free.
pub(super) fn id_of(file: &mut fs::File) -> Option<String> {
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() != LENGTH {
        return None;
    }
    id_in(&start_of(file).ok()?)
}

/// `file` to read it from its start. The error is `NotFound` for a claim:
/// no object is under the name yet.
pub(super) fn no_claim(mut file: fs::File) -> io::Result<fs::File> {
    if id_of(&mut file).is_some() {
        return Err(io::ErrorKind::NotFound.into());
    }
    file.rewind()?;
    Ok(file)
}

/// Whether a claim is at `path`.
pub(super) fn is_at(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| id_at(path, &metadata).is_some())
}

/// What is at `path`, with no link followed. A claim is nothing: the error
/// is `NotFound`, as for a name that is free. On a network share a name is
/// not there only when the server says so, because a removal of the file on
/// this device can follow from it.
pub(super) fn metadata_at(path: &Path) -> io::Result<fs::Metadata> {
    match from_memory(path) {
        Err(error) if nothing_is_there(&error) => match top_of_the_share(path)? {
            Some(_) => metadata_now(path, &mut Asked::default()),
            None => Err(error),
        },
        metadata => no_claim_at(path, unless_stale(path, metadata)?),
    }
}

fn from_memory(path: &Path) -> io::Result<fs::Metadata> {
    #[cfg(test)]
    if let Some(kind) = NOT_THERE_BEFORE.with_borrow(|paths| paths.get(path).copied()) {
        return Err(kind.into());
    }
    fs::symlink_metadata(path)
}

/// `found`, or what the server says of `path` when its handle is stale. The
/// server lost the file that the system remembers, and the name can have
/// another file by now, or none. After a restart of the server each handle can
/// be stale with every file still there, so the error alone is no removal: the
/// server is asked one more time, and only its answer counts.
fn unless_stale(path: &Path, found: io::Result<fs::Metadata>) -> io::Result<fs::Metadata> {
    match found {
        Err(error) if error.kind() == io::ErrorKind::StaleNetworkFileHandle => {
            look_now(path, &mut Asked::default())
        }
        found => found,
    }
}

/// [`metadata_at`] as the system remembers it, on a share too. A caller asks
/// again before it says that something went.
pub(super) fn remembered_at(path: &Path) -> io::Result<fs::Metadata> {
    no_claim_at(path, unless_stale(path, from_memory(path))?)
}

fn no_claim_at(path: &Path, metadata: fs::Metadata) -> io::Result<fs::Metadata> {
    if id_at(path, &metadata).is_some() {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(metadata)
}

/// [`metadata_at`] for a path on a share, with what is there at this moment.
/// On SMB it can still show a file that another one replaced.
pub(super) fn metadata_now(path: &Path, asked: &mut Asked) -> io::Result<fs::Metadata> {
    unless_stale(path, look_now(path, asked))
}

fn look_now(path: &Path, asked: &mut Asked) -> io::Result<fs::Metadata> {
    #[cfg(test)]
    if let Some(looks) = STALE_LOOKS.get().checked_sub(1) {
        STALE_LOOKS.set(looks);
        return Err(io::ErrorKind::StaleNetworkFileHandle.into());
    }
    if let Ok(metadata) = fs::symlink_metadata(path)
        && !metadata.is_file()
        && !metadata.is_dir()
    {
        // A link, a pipe, a device: no call opens one.
        return Ok(metadata);
    }
    match below_the_top(path).and_then(|(top, name)| top.look_at(name, asked)) {
        Ok((file, metadata)) => no_claim_in(file, metadata),
        // It is there, and this user may not open it. Or its folder says
        // this, and then the system may know nothing of it.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            fs::symlink_metadata(path).map_err(|_| error)
        }
        Err(error) => Err(error),
    }
}

fn no_claim_in(mut file: fs::File, metadata: fs::Metadata) -> io::Result<fs::Metadata> {
    if id_of(&mut file).is_some() {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(metadata)
}

/// The top folder of the share that holds `path`, and the way from there.
fn below_the_top(path: &Path) -> io::Result<(OpenFolder, &Path)> {
    let away = || io::Error::new(io::ErrorKind::NotConnected, "the network share is away");
    let top = top_of_the_share(path)?.ok_or_else(away)?;
    let name = path.strip_prefix(top).map_err(io::Error::other)?;
    Ok((OpenFolder::open(top)?, name))
}

/// The top folder on the way to `path` that is on a network share. A folder
/// that seems to be missing, or that this user may not list, says nothing.
/// Another error is no answer: with it, the memory of the system would count.
fn top_of_the_share(path: &Path) -> io::Result<Option<&Path>> {
    let mut top = None;
    for folder in path.ancestors().skip(1) {
        match is_a_folder_on_a_share(folder) {
            Ok(true) => top = Some(folder),
            Ok(false) => break,
            Err(error)
                if nothing_is_there(&error) || error.kind() == io::ErrorKind::PermissionDenied => {}
            Err(error) => return Err(error),
        }
    }
    Ok(top)
}

/// Whether `folder` holds an entry that is spelled as `name` is. `None` when
/// it is on no share: what the system says of a spelling is right there.
pub(super) fn lists(folder: &Path, name: &OsStr) -> io::Result<Option<bool>> {
    if top_of_the_share(&folder.join(name))?.is_none() {
        return Ok(None);
    }
    OpenFolder::open(folder)?.forget_what_is_in(Path::new(""))?;
    for entry in fs::read_dir(folder)? {
        if entry?.file_name() == name {
            return Ok(Some(true));
        }
    }
    Ok(Some(false))
}

/// The id of the claim at `path`, which has `metadata`.
fn id_at(path: &Path, metadata: &fs::Metadata) -> Option<String> {
    if !metadata.is_file() || metadata.len() != LENGTH {
        return None;
    }
    id_of(&mut fs::File::open(path).ok()?)
}

/// Whether the try of the claim `id` at `path` has ended without its file. Of
/// a try of another device nobody knows: it counts as ended when the claim is
/// a day old. Both times come from the server, so the clock of no device
/// counts, and neither does a restart. An age that cannot be read is none.
fn is_over(open: &OpenRoot, path: &Path, id: &str) -> bool {
    if id.starts_with(OF_THIS_DEVICE.as_str()) {
        return !lock(&RUNNING).contains(id);
    }
    let made = || open.look_at(path)?.1.modified();
    made()
        .and_then(|made| Ok(now_on_the_server(open, path)?.duration_since(made)))
        .is_ok_and(|age| age.is_ok_and(|age| age >= LONGEST_TRY))
}

/// The time that the server gives a file that is written next to `path` at
/// this moment.
fn now_on_the_server(open: &OpenRoot, path: &Path) -> io::Result<SystemTime> {
    let probe = path.with_file_name(format!(
        "{}time-{}",
        constants::provider::TEMP_FILE_PREFIX,
        random_half()
    ));
    let mut file = open.make_file(&probe)?;
    let now = file
        .write_all(b"now")
        .and_then(|()| fs_ops::make_durable(&file))
        .and_then(|()| open.look_at(&probe)?.1.modified());
    drop(file);
    let _ = open.remove_file(&probe);
    now
}

/// Takes the claim at `path` out when its try is over. A listing calls it
/// for a name that has no object. An error is left to the next listing.
pub(super) fn take_out_when_over(root: &TakenRoot, path: &Path) {
    let claim = fs::symlink_metadata(path)
        .ok()
        .and_then(|metadata| id_at(path, &metadata));
    if let Some(id) = claim
        && let Ok(open) = root.open()
        && is_over(&open, path, &id)
    {
        let _ = withdraw(&open, path, &id, Left::Whole);
    }
}

/// Whether the folder at `folder` holds a claim.
pub(super) fn is_in(folder: &Path) -> bool {
    fs::read_dir(folder).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .metadata()
                .is_ok_and(|metadata| id_at(&entry.path(), &metadata).is_some())
        })
    })
}

/// Whether `path` holds the claim of a try that another device, or another
/// thread of this one, makes at this moment.
pub(super) fn is_on_its_way(root: &TakenRoot, path: &Path) -> bool {
    fs::symlink_metadata(path)
        .ok()
        .and_then(|metadata| id_at(path, &metadata))
        .is_some_and(|id| !root.open().is_ok_and(|open| is_over(&open, path, &id)))
}

/// Gives the file at `from` the name `to` on a share, and replaces nothing
/// but its own claim. The error is [`io::ErrorKind::AlreadyExists`] when the
/// name is taken, and [`io::ErrorKind::ResourceBusy`] when another try has
/// it at this moment.
pub(super) fn rename(root: &TakenRoot, open: &OpenRoot, from: &Path, to: &Path) -> io::Result<()> {
    let claim = Claim::new();
    put(open, to, &claim)?;
    let renamed = root
        .look()
        .map_err(super::taken_root::as_io_error)
        .and_then(|()| {
            #[cfg(test)]
            BEFORE_THE_LOOK.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
            match holds(open, to, &claim.0, Left::Whole) {
                Ok(true) => open.rename(from, to),
                // Another device wrote into the claim, or put a file in its
                // place.
                Ok(false) => Err(io::ErrorKind::AlreadyExists.into()),
                // It went, or somebody writes into it.
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::WouldBlock
                    ) =>
                {
                    Err(busy())
                }
                Err(error) => Err(error),
            }
        });
    if renamed.is_err() {
        let _ = withdraw(open, to, &claim.0, Left::Whole);
    }
    renamed
}

pub(super) fn busy() -> io::Error {
    io::Error::new(
        io::ErrorKind::ResourceBusy,
        "another device puts a file under this name at this moment",
    )
}

/// Makes the claim at `path`. One whose try is over makes room first.
fn put(open: &OpenRoot, path: &Path, claim: &Claim) -> io::Result<()> {
    for _ in 0..2 {
        match open.make_file(path) {
            Ok(mut file) => {
                let written = file
                    .write_all(claim.text().as_bytes())
                    .and_then(|()| fs_ops::make_durable(&file));
                drop(file);
                if written.is_err() {
                    let _ = withdraw(open, path, &claim.0, Left::Start);
                }
                return written;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let there = open
                    .look_at_file(path)
                    .map(|(mut file, _)| id_of(&mut file));
                match there {
                    Ok(Some(id)) if is_over(open, path, &id) => {
                        withdraw(open, path, &id, Left::Whole)?;
                    }
                    Ok(Some(_)) => return Err(busy()),
                    // It went since the create.
                    Err(gone) if gone.kind() == io::ErrorKind::NotFound => {}
                    // Its device writes it at this moment.
                    Err(open) if open.kind() == io::ErrorKind::WouldBlock => return Err(busy()),
                    _ => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(busy())
}

/// How much of the text of a claim a file must hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Left {
    Whole,
    /// A write of the text can stop part way.
    Start,
}

/// Whether the file at `path` holds the text of the claim `id`, as the
/// server has it now.
fn holds(open: &OpenRoot, path: &Path, id: &str, left: Left) -> io::Result<bool> {
    let (mut file, metadata) = open.look_at_file(path)?;
    if !metadata.is_file() || metadata.len() > LENGTH {
        return Ok(false);
    }
    let (bytes, text) = (start_of(&mut file)?, text_of(id));
    Ok(match left {
        Left::Whole => bytes == text.as_bytes(),
        Left::Start => text.as_bytes().starts_with(&bytes),
    })
}

/// Takes the claim `id` back from `path`, when it is there. It leaves the
/// name by one rename and is looked at once more: another device can have
/// put a file there since the first look. The place it goes to is the name
/// of a copy, which no cleanup takes and which syncs, so nothing is lost
/// when a file came along and the way back fails.
fn withdraw(open: &OpenRoot, path: &Path, id: &str, left: Left) -> io::Result<()> {
    if !holds(open, path, id, left)? {
        return Ok(());
    }
    #[cfg(test)]
    BEFORE_THE_WITHDRAWAL.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
    let aside = path.with_file_name(copy_name_that_fits(
        &path.file_name().unwrap_or_default().to_string_lossy(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64),
        // No other file has this name.
        Some(RandomState::new().build_hasher().finish()),
    ));
    open.rename(path, &aside)?;
    if holds(open, &aside, id, left)? {
        return open.remove_file(&aside);
    }
    // On a disk of this device by the rename that refuses a taken name.
    open.rename_to_a_free_name(&aside, path)
}

/// The text of the claim of another device.
#[cfg(test)]
pub(super) fn of_another_device() -> String {
    text_of(&(random_half() + &random_half()))
}

#[cfg(test)]
thread_local! {
    /// What the system answers from its memory for these paths: that nothing
    /// is there, or that the server lost the file.
    pub(super) static NOT_THERE_BEFORE: std::cell::RefCell<
        std::collections::BTreeMap<std::path::PathBuf, io::ErrorKind>,
    > = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
    /// How many of the next questions to the server get a stale handle.
    pub(super) static STALE_LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Runs one time between the claim and the look at it.
    pub(super) static BEFORE_THE_LOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs one time between the look at a claim and the rename that takes
    /// it back.
    static BEFORE_THE_WITHDRAWAL: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::super::taken_root::{MarkerState, OPEN_ELSEWHERE};
    use super::*;
    use std::path::PathBuf;

    /// A cloud folder with a file that waits to get the name `report.txt`.
    struct Share {
        dir: tempfile::TempDir,
        root: TakenRoot,
    }

    const THEIRS: &str = "0123456789abcdef0123456789abcdef";

    impl Share {
        fn new() -> Self {
            let dir = tempfile::TempDir::new().expect("temp dir");
            fs::write(dir.path().join("staged"), "the file").expect("staged");
            let root = TakenRoot::new(dir.path().to_path_buf(), None, MarkerState::default());
            Self { dir, root }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn text(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.path(name)).ok()
        }

        fn write(&self, name: &str, text: &str) {
            fs::write(self.path(name), text).expect("file");
        }

        fn rename(&self) -> Result<(), io::ErrorKind> {
            let open = self.root.open().expect("root");
            let (from, to) = (self.path("staged"), self.path("report.txt"));
            rename(&self.root, &open, &from, &to).map_err(|error| error.kind())
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(self.dir.path())
                .expect("folder")
                .map(|entry| entry.expect("entry").file_name())
                .map(|name| name.into_string().expect("name"))
                .collect();
            names.sort();
            names
        }
    }

    fn after_the_claim(run: impl FnOnce() + 'static) {
        BEFORE_THE_LOOK.with(|hook| *hook.borrow_mut() = Some(Box::new(run)));
    }

    #[test]
    fn a_free_name_gets_the_file_and_no_claim_stays() {
        let share = Share::new();
        let report = share.path("report.txt");
        after_the_claim(move || {
            assert!(metadata_at(&report).is_err(), "the claim is under the name");
        });
        share.rename().expect("renamed");
        assert_eq!(share.names(), ["report.txt"]);
        assert_eq!(share.text("report.txt").as_deref(), Some("the file"));
    }

    #[test]
    fn a_taken_name_keeps_what_has_it() {
        let share = Share::new();
        share.write("report.txt", "theirs");
        assert_eq!(share.rename(), Err(io::ErrorKind::AlreadyExists));
        assert_eq!(share.text("report.txt").as_deref(), Some("theirs"));
        fs::remove_file(share.path("report.txt")).expect("gone");
        fs::create_dir(share.path("report.txt")).expect("a folder");
        assert_eq!(share.rename(), Err(io::ErrorKind::AlreadyExists));
        assert_eq!(share.text("staged").as_deref(), Some("the file"));
    }

    /// Its device writes the claim at this moment, so nobody can read it.
    #[test]
    fn a_name_that_another_device_writes_into_is_waited_for() {
        let share = Share::new();
        share.write("report.txt", &of_another_device());
        OPEN_ELSEWHERE.set(true);
        let answer = share.rename();
        OPEN_ELSEWHERE.set(false);
        assert_eq!(answer, Err(io::ErrorKind::ResourceBusy));
        assert_eq!(share.text("staged").as_deref(), Some("the file"));
        assert_eq!(share.names(), ["report.txt", "staged"]);
    }

    /// Another device wrote into the claim, saved over it, or took it away
    /// before the look.
    #[test]
    fn what_another_device_does_to_the_claim_stands() {
        for (act, answer, there) in [
            ("writes", io::ErrorKind::AlreadyExists, Some("theirs")),
            ("saves", io::ErrorKind::AlreadyExists, Some("theirs")),
            ("removes", io::ErrorKind::ResourceBusy, None),
        ] {
            let share = Share::new();
            let (report, theirs) = (share.path("report.txt"), share.path("theirs"));
            after_the_claim(move || match act {
                "writes" => fs::write(&report, "theirs").expect("write"),
                "saves" => {
                    fs::write(&theirs, "theirs").expect("their file");
                    fs::rename(&theirs, &report).expect("their save");
                }
                _ => fs::remove_file(&report).expect("remove"),
            });
            // The taking back of the claim leaves it alone, for no moment.
            BEFORE_THE_WITHDRAWAL.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(|| panic!("their file left its name")));
            });
            assert_eq!(share.rename(), Err(answer), "{act}");
            BEFORE_THE_WITHDRAWAL.with(|hook| hook.borrow_mut().take());
            assert_eq!(share.text("report.txt").as_deref(), there, "{act}");
            assert_eq!(share.text("staged").as_deref(), Some("the file"), "{act}");
        }
    }

    /// A stop of this device left one, another thread of it is in the
    /// middle of one, or another device is.
    #[test]
    fn only_a_claim_whose_try_is_over_gives_its_name_away() {
        let share = Share::new();
        let ours = Claim::new();
        share.write("report.txt", &ours.text());
        assert_eq!(share.rename(), Err(io::ErrorKind::ResourceBusy), "it runs");
        assert!(is_on_its_way(&share.root, &share.path("report.txt")));
        drop(ours);
        share.rename().expect("a stop left it");
        assert_eq!(share.names(), ["report.txt"]);

        let share = Share::new();
        share.write("report.txt", &text_of(THEIRS));
        let is_old = |hours: u64| {
            let made = SystemTime::now() - Duration::from_secs(hours * 60 * 60);
            fs::File::options()
                .append(true)
                .open(share.path("report.txt"))
                .and_then(|file| file.set_modified(made))
                .expect("the time of the server");
        };
        for hours in [0, 23] {
            is_old(hours);
            assert_eq!(share.rename(), Err(io::ErrorKind::ResourceBusy), "{hours}");
            take_out_when_over(&share.root, &share.path("report.txt"));
            assert_eq!(share.text("report.txt"), Some(text_of(THEIRS)));
        }
        is_old(25);
        take_out_when_over(&share.root, &share.path("report.txt"));
        assert_eq!(share.names(), ["staged"], "the device has stopped");
    }

    /// Another folder took the path of the cloud folder after the claim.
    #[test]
    fn a_cloud_folder_in_doubt_takes_the_claim_back() {
        let mut share = Share::new();
        let marker =
            crate::root_marker::adopt(share.dir.path(), "device-a", SystemTime::UNIX_EPOCH)
                .expect("marker");
        share.root = TakenRoot::new(
            share.dir.path().to_path_buf(),
            Some(marker.root_id),
            MarkerState::default(),
        );
        let open = share.root.open().expect("root");
        crate::root_marker::write_marker(share.dir.path(), "device-b", SystemTime::UNIX_EPOCH)
            .expect("another root");
        let (from, to) = (share.path("staged"), share.path("report.txt"));
        rename(&share.root, &open, &from, &to).expect_err("in doubt");
        assert_eq!(
            share.names(),
            [constants::provider::ROOT_MARKER_FILE_NAME, "staged"]
        );
    }

    /// A file of another device comes in the moment in which the claim is
    /// taken back: it is under its name afterwards.
    #[test]
    fn a_file_that_comes_while_a_claim_goes_keeps_its_name() {
        let share = Share::new();
        let claim = Claim::new();
        share.write("report.txt", &claim.text());
        let report = share.path("report.txt");
        BEFORE_THE_WITHDRAWAL.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                fs::write(&report, "theirs").expect("their file");
            }));
        });
        let open = share.root.open().expect("root");
        // This is a disk, which has a rename that refuses a taken name.
        after_the_claim(|| panic!("a claim on a disk of this device"));
        withdraw(&open, &share.path("report.txt"), &claim.0, Left::Whole)
            .expect("the file is back");
        BEFORE_THE_LOOK.with(|hook| hook.borrow_mut().take());
        assert_eq!(share.names(), ["report.txt", "staged"]);
        assert_eq!(share.text("report.txt").as_deref(), Some("theirs"));
    }

    #[test]
    fn only_the_whole_text_is_a_claim() {
        let share = Share::new();
        let path = share.path("report.txt");
        let claim = text_of(THEIRS);
        assert_eq!(claim.len() as u64, LENGTH);
        for (text, is_one) in [
            (claim.clone(), true),
            (String::new(), false),
            (claim[..claim.len() - 1].to_string(), false),
            (format!("{claim}x"), false),
            (claim.replace("Vapor", "Rapid"), false),
            (claim.to_uppercase(), false),
        ] {
            fs::write(&path, &text).expect("file");
            let there = metadata_at(&path).map_err(|error| error.kind());
            assert_eq!(there.is_err(), is_one, "{text:?}");
            assert_eq!(is_on_its_way(&share.root, &path), is_one, "{text:?}");
        }
    }
}
