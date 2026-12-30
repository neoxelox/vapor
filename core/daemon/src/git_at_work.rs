//! Whether git works in a repository on this device.
//!
//! A write into a `.git` in the middle of a git command, or while a rebase is
//! open, makes git fail, or lets it go over what was written. git says itself
//! when it works: a `*.lock` file while a command runs, and files such as
//! `MERGE_HEAD` while an operation waits for the user. Nothing but objects is
//! written there until then: nobody has an object open that is not there yet.
//!
//! The files of an open operation sync like all others. On the device that did
//! not begin it they are a copy, and nothing waits for it there.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use vapor_shared::constants::engine;
use vapor_shared::constants::provider::TEMP_FILE_PREFIX;

use crate::event_intents::PendingIntentKind;
use crate::local_version::LocalVersion;
use crate::path_filter::is_internal_name;
use crate::repository_order::{Part, Rest, Rows, is_a_ref, is_an_object, is_of_a_repository};
use crate::state_db::{DurableStateDb, StateDbError};

/// What git does.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum AtWork {
    /// A command runs. One that ended in the middle leaves its lock too. The time
    /// of the lock tells it from the one of the next command.
    Lock(PathBuf, Option<SystemTime>),
    /// An operation that the user has to end, in the git folder.
    Open(PathBuf, &'static str),
}

/// What git keeps while an operation is open.
const OPEN: [(&str, &str); 7] = [
    ("rebase-merge", "a rebase"),
    ("rebase-apply", "a rebase"),
    ("MERGE_HEAD", "a merge"),
    ("CHERRY_PICK_HEAD", "a cherry-pick"),
    ("REVERT_HEAD", "a revert"),
    ("sequencer", "a cherry-pick"),
    ("BISECT_START", "a bisect"),
];

/// The device that asks, for what only its own work says.
#[derive(Clone, Copy)]
pub(crate) struct Asker<'a> {
    pub state_db: &'a DurableStateDb,
    /// How each upload of this device begins its id.
    pub own_op_ids: &'a str,
}

impl Asker<'_> {
    /// What git does that a write at `path` would disturb. `None` for a path in
    /// no `.git`, and for an object.
    pub(crate) fn at_work(&self, path: &Path) -> Result<Option<AtWork>, StateDbError> {
        let Some(git_dir) = git_dir_of(path) else {
            return Ok(None);
        };
        if is_an_object(path) {
            return Ok(None);
        }
        if let Some(lock) = lock_against(path, &git_dir) {
            return Ok(Some(AtWork::of_the_lock(lock)));
        }
        if let Some(what) = self.is_open_in(&git_dir)? {
            return Ok(Some(AtWork::Open(git_dir, what)));
        }
        // A linked worktree has its operations in a folder of its own, and the
        // branches are in the one of the project.
        let below = path.strip_prefix(&git_dir).unwrap_or(path);
        let branch = below.strip_prefix("logs").unwrap_or(below);
        let is_a_folder = path.is_dir();
        if is_a_folder && let Some(at_work) = self.at_work_below(path)? {
            return Ok(Some(at_work));
        }
        if !is_a_folder && !branch.starts_with("refs/heads") {
            return Ok(None);
        }
        // Two names that differ in their capitals can be one file.
        let folded = |name: &[u8]| String::from_utf8_lossy(name).to_lowercase();
        let name = folded(&name_of(branch));
        let branch = |of: &[u8]| match folded(of).strip_prefix(name.as_str()) {
            Some(rest) => rest.is_empty() || is_a_folder && rest.starts_with('/'),
            None => false,
        };
        let worktrees = std::fs::read_dir(git_dir.join("worktrees"));
        for worktree in worktrees.into_iter().flatten().flatten() {
            if let Some(at_work) = self.at_work_on(&branch, &worktree.path())? {
                return Ok(Some(at_work));
            }
        }
        Ok(None)
    }

    /// The git folders below `folder`, which can go as a whole, and the locks of its refs: it
    /// is one of a linked worktree or of a submodule, or a folder of branches. There can be
    /// thousands of refs, so none is asked for itself.
    fn at_work_below(&self, folder: &Path) -> Result<Option<AtWork>, StateDbError> {
        let is_a_git_dir = is_a_git_dir(folder);
        if is_a_git_dir {
            if let Some(lock) = lock_in(folder) {
                return Ok(Some(AtWork::of_the_lock(lock)));
            }
            if let Some(what) = self.is_open_in(folder)? {
                return Ok(Some(AtWork::Open(folder.to_path_buf(), what)));
            }
        }
        for entry in entries_that_git_can_use(folder, is_a_git_dir) {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if let Some(at_work) = self.at_work_below(&path)? {
                    return Ok(Some(at_work));
                }
            } else if is_the_lock_of_a_ref(&path) && !remove_a_lock_that_stayed(&path) {
                return Ok(Some(AtWork::of_the_lock(path)));
            }
        }
        Ok(None)
    }

    /// What git does in the linked worktree `git_dir` with a branch that is one of `branch`.
    fn at_work_on(
        &self,
        branch: &dyn Fn(&[u8]) -> bool,
        git_dir: &Path,
    ) -> Result<Option<AtWork>, StateDbError> {
        let head = small_file(&git_dir.join("HEAD"), 1..=HEAD_NAME_BYTES_AT_MOST);
        let head = head.unwrap_or_default();
        let Some(is_on) = head.strip_prefix(b"ref:") else {
            // A rebase is on no branch, and keeps the name of its own.
            for rebase in ["rebase-merge", "rebase-apply"] {
                let rebase = git_dir.join(rebase);
                let of = small_file(&rebase.join("head-name"), 1..=HEAD_NAME_BYTES_AT_MOST);
                if of.is_some_and(|of| branch(of.trim_ascii_end()))
                    && self.is_of_this_device(&rebase, git_dir)?
                {
                    return Ok(Some(AtWork::Open(git_dir.to_path_buf(), "a rebase")));
                }
            }
            return Ok(None);
        };
        if !branch(is_on.trim_ascii()) {
            return Ok(None);
        }
        if let Some(lock) = lock_in(git_dir) {
            return Ok(Some(AtWork::of_the_lock(lock)));
        }
        let open = self.is_open_in(git_dir)?;
        Ok(open.map(|what| AtWork::Open(git_dir.to_path_buf(), what)))
    }

    /// The operation that is open in `git_dir`, begun or carried on by this device.
    fn is_open_in(&self, git_dir: &Path) -> Result<Option<&'static str>, StateDbError> {
        for (name, what) in OPEN {
            if self.is_of_this_device(&git_dir.join(name), git_dir)? {
                return Ok(Some(what));
            }
        }
        // `git commit` holds no lock while the user writes the message. It then ends
        // with an error when the branch is not where it was.
        let written = |name: &str| git_dir.join(name).metadata().ok()?.modified().ok();
        let message = git_dir.join("COMMIT_EDITMSG");
        let is_open = written("COMMIT_EDITMSG")
            .zip(written("logs/HEAD"))
            .is_some_and(|(message, last_step)| {
                let age = SystemTime::now().duration_since(message);
                message > last_step && age.is_ok_and(|age| age < MESSAGE_AT_MOST)
            });
        // `git commit -m` writes the message too, and leaves it when there is nothing to
        // commit. git explains itself only to somebody who writes.
        Ok(
            (is_open && is_in_an_editor(&message) && self.is_of_this_device(&message, git_dir)?)
                .then_some("a commit"),
        )
    }

    /// Whether this device made the file or the folder at `path` in `git_dir`, or changed it
    /// since it came from the cloud.
    fn is_of_this_device(&self, path: &Path, git_dir: &Path) -> Result<bool, StateDbError> {
        let Ok(metadata) = path.symlink_metadata() else {
            return Ok(false);
        };
        // A download has its payload next to the name that it will get.
        let name = path.file_name().and_then(OsStr::to_str);
        // macOS puts one next to each file on a volume that keeps no more than its bytes.
        if name.is_some_and(|name| is_internal_name(name) || name.starts_with("._")) {
            return Ok(false);
        }
        if metadata.is_dir() {
            let files = std::fs::read_dir(path).into_iter().flatten().flatten();
            for file in files {
                if self.is_of_this_device(&file.path(), git_dir)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        let Some(row) = self.state_db.sync_index(path)? else {
            return Ok(true);
        };
        if !row.has_the_size_and_the_time(metadata.len(), LocalVersion::of(&metadata)) {
            return Ok(true);
        }
        // The operation went on and ended on another device. What is left of it here goes too,
        // and must not wait for itself.
        if self.ended_elsewhere(path, git_dir)? {
            return Ok(false);
        }
        // A row with no id does not say who wrote the file.
        Ok(row.last_op_id.is_empty() || row.last_op_id.starts_with(self.own_op_ids))
    }

    /// Whether the cloud removed the file at `path` of an operation in `git_dir`, or a folder of
    /// the repository around it, and the removal here is still to come. `git worktree prune` on
    /// another device removes the data of a linked worktree that has its work tree only here:
    /// then the `HEAD` goes too, and the operation did not end.
    fn ended_elsewhere(&self, path: &Path, git_dir: &Path) -> Result<bool, StateDbError> {
        let leaves = |place: &Path| {
            let kinds = self.state_db.queued_kinds_at(place)?;
            Ok::<_, StateDbError>(kinds.contains(&PendingIntentKind::ApplyRemoteDelete))
        };
        let one_leaves = |place: &Path| {
            for place in place.ancestors().take_while(|at| is_of_a_repository(at)) {
                if leaves(place)? {
                    return Ok(true);
                }
            }
            Ok::<_, StateDbError>(false)
        };
        if !one_leaves(path)? {
            return Ok(false);
        }
        Ok(match data_of_a_worktree(git_dir) {
            Some(data) => !one_leaves(&data.join("HEAD"))?,
            None => true,
        })
    }
}

/// How long a write waits, and why.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Wait {
    pub git_dir: PathBuf,
    /// All of `git_dir` waits. Else only the file that asked does.
    pub is_of_all: bool,
    pub until: SystemTime,
    pub reason: String,
}

/// What waits for git.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum What {
    /// Everything in a git folder.
    All,
    /// One file for longer: the branch that a linked worktree with an open operation is on,
    /// or a file whose lock a killed command left.
    Alone,
    /// One ref, for the moment in which a command holds its lock.
    Ref,
}

/// One wait, by the git folder in which everything waits, or by the file that waits alone.
struct Held {
    what: What,
    until: SystemTime,
    /// When a write asked last.
    asked: SystemTime,
    rest: Rest,
}

/// What git does that writes wait for, each since when, and when a write asked
/// last. Memory only: after a start the time counts anew.
#[derive(Default)]
pub(crate) struct GitWaits {
    since: BTreeMap<AtWork, (SystemTime, SystemTime)>,
    held: BTreeMap<PathBuf, Held>,
}

impl GitWaits {
    /// The wait of a write at `path`; `None` when git does nothing there.
    /// `shown` gives the path of a file as the user knows it.
    pub(crate) fn hold(
        &mut self,
        asker: Asker<'_>,
        path: &Path,
        shown: impl Fn(&Path) -> String,
        now: SystemTime,
    ) -> Result<Option<Wait>, StateDbError> {
        let Some(git_dir) = git_dir_of(path) else {
            return Ok(None);
        };
        // One that nobody asks about any more ended.
        let shown_after = Duration::from_secs(engine::GIT_WAIT_SHOWN_AFTER_SECONDS);
        (self.since).retain(|_, (_, asked)| now <= *asked + shown_after);
        let still_asked = Duration::from_secs(2 * engine::GIT_WAIT_RETRY_SECONDS);
        (self.held).retain(|_, held| now <= held.asked + still_asked);
        let Some(at_work) = asker.at_work(path)? else {
            if !is_an_object(path) {
                self.held.remove(path);
                self.held.remove(&git_dir);
            }
            return Ok(None);
        };
        let what = match &at_work {
            AtWork::Lock(lock, _)
                if LOCKED_BY_A_COMMAND
                    .map(|name| git_dir.join(name))
                    .contains(lock) =>
            {
                What::All
            }
            AtWork::Lock(..) => What::Ref,
            AtWork::Open(folder, _) if *folder == git_dir => What::All,
            AtWork::Open(..) => What::Alone,
        };
        let is_of_all = what == What::All;
        let (since, asked) = self.since.entry(at_work.clone()).or_insert((now, now));
        *asked = now;
        let waited = now.duration_since(*since).unwrap_or_default();
        let is_short = waited < Duration::from_secs(engine::GIT_WAIT_IS_SHORT_SECONDS);
        let (what, again) = match (what, is_short) {
            (what, true) => (what, engine::GIT_WAIT_SHORT_RETRY_SECONDS),
            (What::Ref, false) => (What::Alone, engine::GIT_WAIT_RETRY_SECONDS),
            (what, false) => (what, engine::GIT_WAIT_RETRY_SECONDS),
        };
        let reason = if waited < shown_after {
            engine::GIT_WAIT_REASON.to_string()
        } else {
            let prefix = engine::GIT_WAIT_LASTS_PREFIX;
            match at_work {
                AtWork::Lock(lock, _) => format!(
                    "{prefix}a git command ended in the middle and left {}",
                    shown(&lock)
                ),
                AtWork::Open(folder, what) => {
                    let of_a_project = folder.file_name() == Some(OsStr::new(".git"));
                    let project = folder.parent().filter(|_| of_a_project);
                    let name = project.map(&shown).filter(|name| !name.is_empty());
                    let name = name.unwrap_or_else(|| shown(&folder));
                    format!("{prefix}{what} is open in {name}")
                }
            }
        };
        // One answer holds until its time, for each that asks meanwhile.
        let key = if is_of_all { &git_dir } else { path };
        let known = self.held.get(key).filter(|held| now < held.until);
        let (until, rest) = match known {
            Some(held) => (held.until, held.rest.clone()),
            None => (
                now + Duration::from_secs(again),
                is_of_all.then(|| (0, git_dir.clone())),
            ),
        };
        let held = Held {
            what,
            until,
            asked: now,
            rest,
        };
        self.held.insert(key.to_path_buf(), held);
        Ok(Some(Wait {
            git_dir,
            is_of_all,
            until,
            reason,
        }))
    }

    /// Puts off the next of the rows that wait for the same.
    pub(crate) fn put_off(
        &mut self,
        state_db: &mut DurableStateDb,
        wait: &Wait,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let held = self.held.get_mut(&wait.git_dir);
        let Some(held) = held.filter(|held| wait.is_of_all && held.rest.is_some()) else {
            return Ok(());
        };
        let rows = Rows {
            folder: &wait.git_dir,
            kinds: &[
                PendingIntentKind::Download,
                PendingIntentKind::ApplyRemoteDelete,
            ],
            queued: SystemTime::UNIX_EPOCH..=now,
            counts: &|_, part| part > Part::OfAPack,
            waits: &|row, kind| {
                let may = row.waits_for.as_deref().is_none_or(is_a_wait_for_git);
                may && wait.holds(&row.path, kind)
            },
        };
        held.rest = rows.put_off_some(state_db, held.rest.take(), wait.until, &wait.reason)?;
        Ok(())
    }

    /// Whether git holds the work at `other` back in a place of its own, so that a name at
    /// `path` does not wait for it. A name waits for everything of its own repository, also
    /// for what waits for git. Only these are places of their own: another repository, which is
    /// a submodule or the project around it, the folder of a linked worktree, the branch that
    /// this one is on, and a ref whose lock stays.
    pub(crate) fn holds_apart(&self, other: &Path, path: &Path) -> bool {
        !is_an_object(other)
            && (self.held.iter()).any(|(held, state)| match state.what {
                What::All => is_of_the_git_dir(other, held) && !shares_its_refs(path, held),
                What::Alone => held == other,
                What::Ref => false,
            })
    }

    /// Whether git holds only the branch at `path` back, and not all of its git folder.
    pub(crate) fn waits_alone(&self, path: &Path) -> bool {
        self.held
            .get(path)
            .is_some_and(|held| held.what == What::Alone)
    }
}

/// Whether the reason of a row says that it waits for git.
pub(crate) fn is_a_wait_for_git(reason: &str) -> bool {
    reason == engine::GIT_WAIT_REASON || reason.starts_with(engine::GIT_WAIT_LASTS_PREFIX)
}

/// Whether the file at `path` is in `git_dir`, or in a linked worktree of it. A submodule has
/// refs of its own, also one of a linked worktree.
fn shares_its_refs(path: &Path, git_dir: &Path) -> bool {
    path.strip_prefix(git_dir).is_ok_and(|below| {
        let names: Vec<&OsStr> = below.iter().take(3).collect();
        let of_a_submodule = match names.first() {
            Some(first) if *first == "worktrees" => names.get(2),
            first => first,
        };
        of_a_submodule.is_none_or(|name| *name != "modules")
    })
}

/// Whether the file at `path` belongs to `git_dir`, and not to a submodule or a linked
/// worktree in it.
fn is_of_the_git_dir(path: &Path, git_dir: &Path) -> bool {
    path.strip_prefix(git_dir).is_ok_and(|below| {
        let first = below.iter().next();
        first.is_some_and(|name| name != "modules" && name != "worktrees")
    })
}

/// Whether the message of a commit is one that somebody writes in an editor: git puts lines
/// that begin with `#` under it. A long one shows the changes too.
fn is_in_an_editor(message: &Path) -> bool {
    let is_long = || {
        let found = message.symlink_metadata();
        found.is_ok_and(|found| found.is_file() && found.len() > MESSAGE_BYTES_READ_AT_MOST)
    };
    match small_file(message, 1..=MESSAGE_BYTES_READ_AT_MOST) {
        Some(text) => text
            .split(|byte| *byte == b'\n')
            .any(|line| line.starts_with(b"#")),
        None => is_long(),
    }
}

impl Wait {
    /// Whether the work of `kind` at `path` waits for the same.
    pub(crate) fn holds(&self, path: &Path, kind: PendingIntentKind) -> bool {
        let writes_here = matches!(
            kind,
            PendingIntentKind::Download | PendingIntentKind::ApplyRemoteDelete
        );
        writes_here && !is_an_object(path) && is_of_the_git_dir(path, &self.git_dir)
    }
}

impl AtWork {
    fn of_the_lock(lock: PathBuf) -> Self {
        let made = lock
            .symlink_metadata()
            .ok()
            .and_then(|lock| lock.modified().ok());
        Self::Lock(lock, made)
    }
}

/// The lock that git takes for a ref, held while Vapor puts another version in
/// its place. A git command that comes at that moment waits or says so, and
/// neither goes over the other.
pub(crate) struct RefLock(PathBuf);

/// What Vapor writes into its lock. git writes the id of a commit there.
const OWN_LOCK: &[u8] = b"vapor\n";

/// Longer than each name that a branch can have in a file.
const HEAD_NAME_BYTES_AT_MOST: u64 = 1024;

/// The part of a message that the tick thread reads.
const MESSAGE_BYTES_READ_AT_MOST: u64 = 64 * 1024;

/// A message that is older belongs to a commit that the user gave up.
const MESSAGE_AT_MOST: Duration = Duration::from_secs(engine::GIT_MESSAGE_AT_MOST_SECONDS);

/// The content of a file of some bytes. The caller can be the tick thread, so a
/// file of another size is not opened, and nothing else than a file is.
pub(crate) fn small_file(path: &Path, sizes: std::ops::RangeInclusive<u64>) -> Option<Vec<u8>> {
    let is_one = |found: &std::fs::Metadata| found.is_file() && sizes.contains(&found.len());
    path.symlink_metadata().ok().filter(is_one)?;
    std::fs::read(path).ok()
}

/// The name of a branch as git writes it, with `/` on every system.
fn name_of(branch: &Path) -> Vec<u8> {
    let names: Vec<_> = branch.iter().map(OsStr::to_string_lossy).collect();
    names.join("/").into_bytes()
}

/// The locks that this process holds now. Each other lock of Vapor is one that a
/// killed daemon left.
static HELD_NOW: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The files whose locks each command takes that changes the state.
const LOCKED_BY_A_COMMAND: [&str; 3] = ["index.lock", "HEAD.lock", "packed-refs.lock"];

/// The locks that keep git out of a repository and of its linked worktrees while a
/// worker puts another state in its place.
pub(crate) struct GitLocks(Vec<PathBuf>);

impl GitLocks {
    /// `AlreadyExists` when a git command holds one of them.
    pub(crate) fn take(git_dir: &Path) -> std::io::Result<Self> {
        let mut held = Self(Vec::new());
        let worktrees = std::fs::read_dir(git_dir.join("worktrees"));
        let worktrees = worktrees.into_iter().flatten().flatten();
        let folders = std::iter::once(git_dir.to_path_buf()).chain(worktrees.map(|one| one.path()));
        for folder in folders.filter(|folder| folder.join("HEAD").is_file()) {
            for name in LOCKED_BY_A_COMMAND {
                let lock = folder.join(name);
                remove_a_lock_that_stayed(&lock);
                make_a_lock(git_dir, &lock)?;
                held.0.push(lock);
            }
        }
        Ok(held)
    }
}

/// The end of the process, for a test.
#[cfg(test)]
pub(crate) fn forget_what_is_held(git_dir: &Path) {
    let mut held = HELD_NOW.lock().unwrap_or_else(PoisonError::into_inner);
    held.retain(|lock| !lock.starts_with(git_dir));
}

/// Removes the locks that a run in `git_dir` left which was killed.
pub(crate) fn remove_the_locks_that_stayed_in(git_dir: &Path) {
    let worktrees = std::fs::read_dir(git_dir.join("worktrees"));
    let worktrees = worktrees.into_iter().flatten().flatten();
    let folders = std::iter::once(git_dir.to_path_buf()).chain(worktrees.map(|one| one.path()));
    let mut of_refs = Vec::new();
    for folder in folders {
        for name in LOCKED_BY_A_COMMAND {
            remove_a_lock_that_stayed(&folder.join(name));
        }
        of_refs.push(folder.join("refs"));
    }
    while let Some(folder) = of_refs.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            match entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                true => of_refs.push(entry.path()),
                false => drop(remove_a_lock_that_stayed(&entry.path())),
            }
        }
    }
}

/// Waits until this process holds no lock in `git_dir`, for `at_most`.
pub(crate) fn wait_for_the_locks_of(git_dir: &Path, at_most: Duration) {
    let ends = std::time::Instant::now() + at_most;
    let is_held = || {
        let held = HELD_NOW.lock().unwrap_or_else(PoisonError::into_inner);
        held.iter().any(|lock| lock.starts_with(git_dir))
    };
    while is_held() && std::time::Instant::now() < ends {
        std::thread::sleep(Duration::from_millis(5));
    }
}

impl Drop for GitLocks {
    fn drop(&mut self) {
        self.0.iter().for_each(|lock| give_back(lock));
    }
}

/// Makes `lock` with the content that says whose it is. The content comes before the name.
/// A lock with no content would count as one of git after a kill, and git would refuse the
/// branch until the user removes it.
fn make_a_lock(git_dir: &Path, lock: &Path) -> std::io::Result<()> {
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let staged = git_dir.join(format!("{TEMP_FILE_PREFIX}lock-{number}"));
    std::fs::write(&staged, OWN_LOCK)?;
    // Another thread that looks at the lock has to know at once that it is held.
    let mut held = HELD_NOW.lock().unwrap_or_else(PoisonError::into_inner);
    let made = vapor_platform::fs_ops::noclobber_rename_on_this_device(&staged, lock);
    match &made {
        Ok(()) => held.push(lock.to_path_buf()),
        Err(_) => drop(std::fs::remove_file(&staged)),
    }
    made
}

fn give_back(lock: &Path) {
    let mut held = HELD_NOW.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = std::fs::remove_file(lock);
    held.retain(|one| one != lock);
}

impl RefLock {
    /// `Ok(None)` for a path that is no ref, or whose folder is not here yet.
    /// `AlreadyExists` when git holds the lock.
    pub(crate) fn take(path: &Path) -> std::io::Result<Option<Self>> {
        if !is_a_ref(path) {
            return Ok(None);
        }
        let Some(git_dir) = git_dir_of(path) else {
            return Ok(None);
        };
        let lock = lock_of(path);
        remove_a_lock_that_stayed(&lock);
        match make_a_lock(&git_dir, &lock) {
            Ok(()) => Ok(Some(Self(lock))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl Drop for RefLock {
    fn drop(&mut self) {
        give_back(&self.0);
    }
}

fn lock_of(path: &Path) -> PathBuf {
    let mut lock = path.as_os_str().to_owned();
    lock.push(".lock");
    PathBuf::from(lock)
}

/// Whether a git command holds a lock that a write at `path` would go past, or
/// one below the folder at `path`. It needs no index, so a worker can ask it at
/// its last step.
pub(crate) fn is_locked(path: &Path) -> bool {
    let is_held = |git_dir: PathBuf| {
        lock_against(path, &git_dir).is_some() || path.is_dir() && a_lock_is_below(path)
    };
    !is_an_object(path) && git_dir_of(path).is_some_and(is_held)
}

fn lock_against(path: &Path, git_dir: &Path) -> Option<PathBuf> {
    let own = lock_of(path);
    remove_a_lock_that_stayed(&own);
    let is_held = own.symlink_metadata().is_ok();
    is_held.then_some(own).or_else(|| lock_in(git_dir))
}

/// Removes a lock of Vapor that a daemon left which ended while it held it.
pub(crate) fn remove_a_lock_that_stayed(lock: &Path) -> bool {
    let size = OWN_LOCK.len() as u64;
    let is_own = || small_file(lock, size..=size).is_some_and(|content| content == OWN_LOCK);
    if !is_a_lock(lock) || !is_own() {
        return false;
    }
    let held = HELD_NOW.lock().unwrap_or_else(PoisonError::into_inner);
    !held.iter().any(|one| one == lock) && is_own() && std::fs::remove_file(lock).is_ok()
}

/// The lock of a command that works on the whole of `git_dir`.
fn lock_in(git_dir: &Path) -> Option<PathBuf> {
    LOCKED_BY_A_COMMAND
        .map(|name| git_dir.join(name))
        .into_iter()
        .filter(|lock| !remove_a_lock_that_stayed(lock))
        .find(|lock| lock.symlink_metadata().is_ok())
}

/// Whether the file at `path` is a lock of git, or the one that Vapor takes. It
/// says that a command runs on this device, and is nothing for another one. The
/// user can have ignore rules that do not name it.
pub(crate) fn is_a_lock(path: &Path) -> bool {
    path.extension() == Some(OsStr::new("lock")) && git_dir_of(path).is_some()
}

/// The folder in which git keeps the `HEAD` and the index for the file at
/// `path`: a `.git`, or the folder of a submodule or a linked worktree in it.
pub(crate) fn git_dir_of(path: &Path) -> Option<PathBuf> {
    let is_git = |name: Option<&OsStr>| name.is_some_and(|name| name.eq_ignore_ascii_case(".git"));
    let above: Vec<&Path> = path.ancestors().skip(1).collect();
    let git = above
        .iter()
        .rposition(|folder| is_git(folder.file_name()))?;
    let found = above[..git].iter().find(|folder| is_a_git_dir(folder));
    Some(found.unwrap_or(&above[git]).to_path_buf())
}

fn is_a_git_dir(folder: &Path) -> bool {
    folder.join("HEAD").exists()
        && (folder.join("objects").is_dir() || folder.join("commondir").exists())
}

/// The folder with the data of the linked worktree that `git_dir` is of, also as one of its
/// submodules.
pub(crate) fn data_of_a_worktree(git_dir: &Path) -> Option<&Path> {
    let in_the_repository = git_dir.ancestors().take_while(|at| is_of_a_repository(at));
    in_the_repository
        .into_iter()
        .find(|at| at.join("gitdir").is_file())
}

fn a_lock_is_below(folder: &Path) -> bool {
    let is_a_git_dir = is_a_git_dir(folder);
    (is_a_git_dir && lock_in(folder).is_some())
        || entries_that_git_can_use(folder, is_a_git_dir).any(|entry| {
            let path = entry.path();
            match entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                true => a_lock_is_below(&path),
                false => is_the_lock_of_a_ref(&path) && !remove_a_lock_that_stayed(&path),
            }
        })
}

/// What is in `folder`, but for the objects of a git folder: git uses none of them alone, and
/// there can be ten thousands.
fn entries_that_git_can_use(
    folder: &Path,
    is_a_git_dir: bool,
) -> impl Iterator<Item = std::fs::DirEntry> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries.filter(move |entry| {
        !is_a_git_dir
            || !["objects", "lfs"]
                .iter()
                .any(|name| entry.file_name() == *name)
    })
}

fn is_the_lock_of_a_ref(path: &Path) -> bool {
    path.extension() == Some(OsStr::new("lock")) && is_a_ref(&path.with_extension(""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const NOW: SystemTime = SystemTime::UNIX_EPOCH;
    const OWN: &str = "laptop-p1-op";

    struct Device {
        temp: tempfile::TempDir,
        state_db: DurableStateDb,
        waits: GitWaits,
    }

    impl Device {
        fn new() -> Self {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let state_db = DurableStateDb::open(temp.path().join("vapor.sqlite")).expect("open");
            let device = Self {
                temp,
                state_db,
                waits: GitWaits::default(),
            };
            for folder in ["", "modules/lib/", "worktrees/wt/"] {
                device.write(&format!("{folder}HEAD"));
                device.write(&format!("{folder}refs/heads/main"));
            }
            for folder in ["objects", "modules/lib/objects"] {
                fs::create_dir_all(device.at(folder)).expect("folder");
            }
            device.write("worktrees/wt/commondir");
            device
        }

        fn at(&self, name: &str) -> PathBuf {
            self.temp.path().join("app/.git").join(name)
        }

        fn write(&self, name: &str) -> PathBuf {
            let path = self.at(name);
            fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
            fs::write(&path, name).expect("write");
            path
        }

        /// The file at `name` is as the upload or the download `op_id` left it.
        fn synced(&mut self, name: &str, op_id: &str) {
            let path = self.at(name);
            let metadata = path.symlink_metadata().expect("the file");
            let modified = metadata.modified().ok();
            self.state_db
                .set_sync_index(&path, "hash", metadata.len(), modified, None, op_id, NOW)
                .expect("row");
        }

        fn at_work(&self, name: &str) -> Option<AtWork> {
            let asker = Asker {
                state_db: &self.state_db,
                own_op_ids: OWN,
            };
            asker.at_work(&self.at(name)).expect("the index")
        }

        fn hold(&mut self, name: &str, now: SystemTime) -> Option<Wait> {
            let path = self.at(name);
            let asker = Asker {
                state_db: &self.state_db,
                own_op_ids: OWN,
            };
            let shown = |path: &Path| {
                let below = path.strip_prefix(self.temp.path()).expect("in the folder");
                below.to_string_lossy().replace('\\', "/")
            };
            (self.waits.hold(asker, &path, shown, now)).expect("the index")
        }
    }

    #[test]
    fn each_open_operation_holds_what_points_and_no_object() {
        for (name, file, what) in [
            ("rebase-merge", "rebase-merge/done", "a rebase"),
            ("rebase-apply", "rebase-apply/next", "a rebase"),
            ("MERGE_HEAD", "MERGE_HEAD", "a merge"),
            ("CHERRY_PICK_HEAD", "CHERRY_PICK_HEAD", "a cherry-pick"),
            ("REVERT_HEAD", "REVERT_HEAD", "a revert"),
            ("sequencer", "sequencer/todo", "a cherry-pick"),
            ("BISECT_START", "BISECT_START", "a bisect"),
        ] {
            let device = Device::new();
            assert_eq!(device.at_work("index"), None);
            device.write(file);
            let open = Some(AtWork::Open(device.at(""), what));
            let open = open.map(|open| match open {
                AtWork::Open(folder, what) => AtWork::Open(folder.components().collect(), what),
                lock => lock,
            });
            for path in ["index", "HEAD", "refs/heads/main", "logs/HEAD"] {
                assert_eq!(device.at_work(path), open, "{name}: {path}");
            }
            for path in ["objects/ab/cdef", "modules/lib/HEAD", "worktrees/wt/HEAD"] {
                assert_eq!(device.at_work(path), None, "{name}: {path}");
            }
        }
        let device = Device::new();
        device.write("MERGE_HEAD");
        let beside = device.temp.path().join("app/main.c");
        assert_eq!(git_dir_of(&beside), None, "the files of the project go on");
    }

    /// The files of an operation sync. Without this the end of a rebase on one
    /// device could never come to another one.
    #[test]
    fn an_operation_that_came_from_another_device_holds_nothing_until_it_goes_on_here() {
        let mut device = Device::new();
        for name in ["rebase-merge/done", "rebase-merge/msgnum"] {
            device.write(name);
            device.synced(name, "desktop-p1-op7-a0-t1");
        }
        // The payload of a download that is about to land.
        let prefix = vapor_shared::constants::provider::TEMP_FILE_PREFIX;
        device.write(&format!("rebase-merge/{prefix}laptop-p1-op8-a0-t1"));
        assert_eq!(device.at_work("index"), None);
        // `git rebase --continue` on this device.
        fs::write(device.at("rebase-merge/msgnum"), "a longer text").expect("write");
        assert!(device.at_work("index").is_some());
        // Its upload makes it an operation of this device.
        device.synced("rebase-merge/msgnum", "laptop-p1-op9-a0-t1");
        assert!(device.at_work("index").is_some());
    }

    #[test]
    fn a_command_that_runs_holds_what_its_lock_is_for() {
        for (lock, held, free) in [
            ("index.lock", "refs/heads/main", "worktrees/wt/HEAD"),
            ("HEAD.lock", "index", "modules/lib/index"),
            ("refs/heads/main.lock", "refs/heads/main", "refs/heads/two"),
            ("worktrees/wt/index.lock", "worktrees/wt/HEAD", "index"),
        ] {
            let device = Device::new();
            device.write(lock);
            let at_work = Some(AtWork::of_the_lock(device.at(lock)));
            assert_eq!(device.at_work(held), at_work, "{lock}");
            assert_eq!(device.at_work(free), None, "{lock}");
            assert!(is_locked(&device.at(held)) && !is_locked(&device.at(free)));
        }
    }

    #[test]
    fn a_rebase_in_a_linked_worktree_holds_its_branch() {
        let device = Device::new();
        device.write("worktrees/wt/rebase-merge/head-name");
        let head_name = device.at("worktrees/wt/rebase-merge/head-name");
        fs::write(head_name, "refs/heads/topic\n").expect("write");
        let open = Some(AtWork::Open(device.at("worktrees/wt"), "a rebase"));
        assert_eq!(device.at_work("refs/heads/topic"), open);
        assert_eq!(device.at_work("worktrees/wt/index"), open);
        assert_eq!(device.at_work("refs/heads/main"), None);
    }

    #[test]
    fn work_in_a_linked_worktree_holds_the_branch_that_it_is_on() {
        for (sign, what) in [
            ("MERGE_HEAD", Some("a merge")),
            ("CHERRY_PICK_HEAD", Some("a cherry-pick")),
            ("REVERT_HEAD", Some("a revert")),
            ("index.lock", None),
        ] {
            let device = Device::new();
            let head = device.at("worktrees/wt/HEAD");
            fs::write(head, "ref: refs/heads/topic\n").expect("write");
            assert_eq!(device.at_work("refs/heads/topic"), None);
            let lock = device.write(&format!("worktrees/wt/{sign}"));
            let held = match what {
                Some(what) => AtWork::Open(device.at("worktrees/wt"), what),
                None => AtWork::of_the_lock(lock),
            };
            for path in ["refs/heads/topic", "logs/refs/heads/topic"] {
                assert_eq!(device.at_work(path).as_ref(), Some(&held), "{sign}: {path}");
            }
            for path in ["refs/heads/main", "refs/tags/topic", "index"] {
                assert_eq!(device.at_work(path), None, "{sign}: {path}");
            }
        }
    }

    /// The user writes the message in an editor, or a hook runs after it. A branch that
    /// came then would end the commit with an error.
    #[test]
    fn a_commit_whose_message_is_open_holds_its_branch_for_some_minutes() {
        let mut device = Device::new();
        let message = device.write("COMMIT_EDITMSG");
        fs::write(
            &message,
            "\n# Please enter the commit message for your changes.\n",
        )
        .expect("write");
        let log = device.write("logs/HEAD");
        let set = |path: &Path, seconds_ago: u64| {
            let file = fs::File::options().write(true).open(path).expect("open");
            let time = SystemTime::now() - Duration::from_secs(seconds_ago);
            file.set_modified(time).expect("its time");
        };
        for (written, last_step, is_open) in [
            (5, 90, true),
            (599, 9_000, true),
            (660, 9_000, false),
            (90, 5, false),
        ] {
            set(&message, written);
            set(&log, last_step);
            let open =
                is_open.then(|| AtWork::Open(device.at("").components().collect(), "a commit"));
            assert_eq!(
                device.at_work("refs/heads/main"),
                open,
                "{written} {last_step}"
            );
        }
        // `git commit -m` in a script had nothing to commit. Nobody writes there.
        set(&log, 90);
        for (text, is_open) in [
            ("auto\n".to_string(), false),
            ("auto\n\n# Changes to be committed:\n".to_string(), true),
            ("a line of the changes\n".repeat(9_000), true),
        ] {
            fs::write(&message, &text).expect("write");
            set(&message, 5);
            let found = device.at_work("refs/heads/main").is_some();
            assert_eq!(found, is_open, "{}", &text[..5]);
        }
        // The clock went back: the message is of a time that is to come.
        fs::write(
            &message,
            "\n# Please enter the commit message for your changes.\n",
        )
        .expect("write");
        let ahead = SystemTime::now() + Duration::from_secs(9_000);
        let file = fs::File::options()
            .write(true)
            .open(&message)
            .expect("open");
        file.set_modified(ahead).expect("its time");
        assert_eq!(device.at_work("refs/heads/main"), None);
        // The message of a commit on another device came here.
        set(&message, 5);
        set(&log, 90);
        device.synced("COMMIT_EDITMSG", "desktop-p1-op7-a0-t1");
        assert_eq!(device.at_work("refs/heads/main"), None);
        // A row that does not say whose it is.
        device.synced("COMMIT_EDITMSG", "");
        assert!(device.at_work("refs/heads/main").is_some());
    }

    /// The owner of a repository with many worktrees gets a branch: the plan asks
    /// each worktree, and opens no file but the name of a rebase.
    #[test]
    fn many_linked_worktrees_cost_a_plan_little() {
        let device = Device::new();
        for worktree in 0..200 {
            for name in ["HEAD", "index", "commondir", "gitdir", "logs/HEAD"] {
                device.write(&format!("worktrees/w{worktree}/{name}"));
            }
            let head = device.at(&format!("worktrees/w{worktree}/HEAD"));
            let is_on = match worktree {
                150 => "3f3c943a586866ec97152cee049cf6cc53d0f84a\n".to_string(),
                _ => format!("ref: refs/heads/w{worktree}\n"),
            };
            fs::write(head, is_on).expect("write");
        }
        let head_name = device.write("worktrees/w150/rebase-apply/head-name");
        fs::write(&head_name, "refs/heads/topic\n").expect("write");
        let held = device.at_work("refs/heads/topic");
        let open = AtWork::Open(device.at("worktrees/w150"), "a rebase");
        assert_eq!(held, Some(open));
        let began = std::time::Instant::now();
        for _ in 0..20 {
            assert_eq!(device.at_work("refs/heads/main"), None);
        }
        // Some 2 ms on a Mac. The bound catches a read of each worktree's files.
        let took = began.elapsed() / 20;
        println!("one plan with 200 worktrees: {took:?}");
        assert!(took < Duration::from_millis(100), "{took:?}");

        // What is no name of a branch is not read.
        fs::write(&head_name, "refs/heads/topic\n".repeat(100)).expect("write");
        assert_eq!(device.at_work("refs/heads/topic"), None);
    }

    #[test]
    fn a_lock_is_each_one_in_a_git_folder() {
        let device = Device::new();
        for (name, is_one) in [
            ("index.lock", true),
            ("packed-refs.lock", true),
            ("refs/heads/main.lock", true),
            ("refs/remotes/origin/one.lock", true),
            ("modules/lib/index.lock", true),
            ("worktrees/wt/HEAD.lock", true),
            ("logs/refs/heads/main.lock", true),
            ("objects/info/commit-graph.lock", true),
            ("objects/maintenance.lock", true),
            ("info/sparse-checkout.lock", true),
            ("index", false),
            ("refs/heads/lock", false),
        ] {
            assert_eq!(is_a_lock(&device.at(name)), is_one, "{name}");
        }
        let beside = device.temp.path().join("app/yarn.lock");
        assert!(!is_a_lock(&beside), "a file of the project");
    }

    #[test]
    fn a_wait_that_lasts_says_what_the_user_has_to_end() {
        let mut device = Device::new();
        device.write("MERGE_HEAD");
        let first = device.hold("index", NOW).expect("a wait");
        assert_eq!(first.reason, engine::GIT_WAIT_REASON);
        assert!(first.holds(&device.at("HEAD"), PendingIntentKind::Download));
        for (name, kind) in [
            ("HEAD", PendingIntentKind::Upload),
            ("objects/ab/cdef", PendingIntentKind::Download),
            ("worktrees/wt/HEAD", PendingIntentKind::Download),
        ] {
            assert!(!first.holds(&device.at(name), kind), "{name}");
        }
        let later = NOW + Duration::from_secs(engine::GIT_WAIT_SHOWN_AFTER_SECONDS);
        let lasts = device.hold("HEAD", later).expect("a wait").reason;
        assert_eq!(lasts, "waits for git: a merge is open in app");
        assert!(lasts.starts_with(engine::GIT_WAIT_LASTS_PREFIX));

        // The end of the merge ends the wait, and the next one counts anew.
        fs::remove_file(device.at("MERGE_HEAD")).expect("the merge ends");
        assert_eq!(device.hold("index", later), None);
        device.write("index.lock");
        let next = device.hold("index", later).expect("a wait");
        assert_eq!(next.reason, engine::GIT_WAIT_REASON);
        let last = later + Duration::from_secs(engine::GIT_WAIT_SHOWN_AFTER_SECONDS);
        assert_eq!(
            device.hold("index", last).expect("a wait").reason,
            "waits for git: a git command ended in the middle and left app/.git/index.lock"
        );
    }

    /// A rebase in a linked worktree holds one branch for an hour. The other files that
    /// come down meanwhile do not begin its time anew.
    #[test]
    fn a_wait_that_lasts_is_told_also_while_other_files_go_on() {
        let mut device = Device::new();
        device.write("worktrees/wt/rebase-merge/head-name");
        let head_name = device.at("worktrees/wt/rebase-merge/head-name");
        fs::write(head_name, "refs/heads/topic\n").expect("write");
        let mut now = NOW;
        let end = NOW + Duration::from_secs(engine::GIT_WAIT_SHOWN_AFTER_SECONDS);
        while now < end {
            assert!(device.hold("refs/heads/topic", now).is_some());
            assert_eq!(device.hold("index", now), None);
            now += Duration::from_secs(engine::GIT_WAIT_RETRY_SECONDS);
        }
        let lasts = device.hold("refs/heads/topic", now).expect("a wait");
        assert!(lasts.reason.starts_with(engine::GIT_WAIT_LASTS_PREFIX));
        // Each command has a lock of its own. Many short ones are no one that stays.
        let mut device = Device::new();
        let lock = device.write("index.lock");
        assert!(device.hold("index", NOW).is_some());
        let file = fs::File::options().write(true).open(lock).expect("open");
        file.set_modified(SystemTime::now() + Duration::from_secs(9))
            .expect("its time");
        let next = device.hold("index", end).expect("a wait");
        assert_eq!(next.reason, engine::GIT_WAIT_REASON);
    }

    /// A merge begins here, and the user ends it on another device. Its files leave the cloud,
    /// one by one or as a folder, and the removal of the last one ends the operation here.
    #[test]
    fn an_operation_that_ended_on_another_device_holds_nothing_here() {
        for (sign, removed) in [
            ("MERGE_HEAD", "MERGE_HEAD"),
            ("rebase-merge/done", "rebase-merge/done"),
            ("rebase-merge/done", "rebase-merge"),
        ] {
            let mut device = Device::new();
            device.write(sign);
            device.synced(sign, "laptop-p1-op7-a0-t1");
            assert!(device.at_work("index").is_some(), "{sign}");
            let removal = PendingIntentKind::ApplyRemoteDelete;
            (device
                .state_db
                .enqueue_intent(&device.at(removed), removal, NOW))
            .expect("enqueue");
            for path in ["index", "refs/heads/main", sign] {
                assert_eq!(device.at_work(path), None, "{sign}: {path}");
            }
            // The whole repository left the cloud, and nobody did anything here since.
            (device.state_db)
                .enqueue_intent(&device.at("HEAD"), removal, NOW)
                .expect("enqueue");
            assert_eq!(device.at_work("index"), None, "{sign}");
            // The user went on here too.
            fs::write(device.at(sign), "another merge, begun here").expect("write");
            assert!(device.at_work("index").is_some(), "{sign}");
        }
    }

    /// The cloud can report the removal of a folder and nothing of what it holds.
    #[test]
    fn a_folder_with_something_that_git_uses_is_in_use() {
        let device = Device::new();
        for branch in ["feature/one", "feature/two", "other/one"] {
            device.write(&format!("refs/heads/{branch}"));
        }
        for folder in [
            "worktrees/wt",
            "worktrees",
            "modules/lib",
            "refs/heads/feature",
        ] {
            assert_eq!(device.at_work(folder), None, "{folder}");
        }
        device.write("worktrees/wt/rebase-merge/head-name");
        let open = AtWork::Open(device.at("worktrees/wt"), "a rebase");
        for folder in ["worktrees/wt", "worktrees"] {
            assert_eq!(device.at_work(folder), Some(open.clone()), "{folder}");
        }
        assert_eq!(device.at_work("modules/lib"), None);
        device.write("modules/lib/index.lock");
        device.write("refs/heads/feature/two.lock");
        for folder in ["modules/lib", "refs/heads/feature"] {
            assert!(device.at_work(folder).is_some(), "{folder}");
        }
        assert_eq!(device.at_work("refs/heads/other"), None);

        // A worker asks for the locks alone.
        for (folder, is_held) in [
            ("modules", true),
            ("refs/heads/feature", true),
            ("refs/heads/other", false),
            ("worktrees/wt", false),
        ] {
            assert_eq!(is_locked(&device.at(folder)), is_held, "{folder}");
        }
        // The branch of the rebase, one folder above.
        let device = Device::new();
        device.write("refs/heads/agents/one/work");
        device.write("worktrees/wt/HEAD");
        fs::create_dir_all(device.at("worktrees/wt/rebase-merge")).expect("folder");
        let head = "refs/heads/agents/one/work\n";
        fs::write(device.at("worktrees/wt/rebase-merge/head-name"), head).expect("write");
        for (folder, is_held) in [
            ("agents", true),
            ("Agents", true),
            ("agents/one", true),
            ("agent", false),
        ] {
            fs::create_dir_all(device.at("refs/heads").join(folder)).expect("folder");
            let at_work = device.at_work(&format!("refs/heads/{folder}"));
            assert_eq!(at_work.is_some(), is_held, "{folder}");
        }
    }

    /// Another device prunes its linked worktrees, which have their work trees only here. An
    /// open rebase stays, also in a submodule, until git here ends it. Vapor does not ask
    /// whether the work tree is there: somebody can have moved it, or its disk is away.
    #[test]
    fn a_rebase_in_a_linked_worktree_stays_until_git_ends_it() {
        for of in ["worktrees/wt", "worktrees/wt/modules/lib"] {
            for removed in ["worktrees/wt", "worktrees/wt/HEAD"] {
                let mut device = Device::new();
                for name in ["commondir", "HEAD", "gitdir"] {
                    device.write(&format!("worktrees/wt/{name}"));
                }
                device.write(&format!("{of}/HEAD"));
                fs::create_dir_all(device.at(of).join("objects")).expect("folder");
                let done = format!("{of}/rebase-merge/done");
                device.write(&done);
                device.synced(&done, "laptop-p1-op7-a0-t1");
                let removal = PendingIntentKind::ApplyRemoteDelete;
                for name in [removed, done.as_str()] {
                    (device.state_db)
                        .enqueue_intent(&device.at(name), removal, NOW)
                        .expect("enqueue");
                }
                for name in ["worktrees/wt", &format!("{of}/HEAD")] {
                    assert!(device.at_work(name).is_some(), "{name}: {of}, {removed}");
                }
                fs::remove_dir_all(device.at(of).join("rebase-merge")).expect("git ends it");
                for name in ["worktrees/wt", &format!("{of}/HEAD")] {
                    assert_eq!(device.at_work(name), None, "{name}: {of}, {removed}");
                }
            }
        }
    }

    /// A killed command leaves its lock in a linked worktree. Only the branch of that one
    /// waits until the user removes it.
    #[test]
    fn a_lock_that_stays_holds_no_name_outside_of_its_place() {
        let mut device = Device::new();
        fs::write(device.at("worktrees/wt/HEAD"), "ref: refs/heads/topic\n").expect("write");
        device.write("worktrees/wt/index.lock");
        let (topic, head) = (device.at("refs/heads/topic"), device.at("HEAD"));
        device.hold("refs/heads/topic", NOW).expect("a wait");
        assert!(!device.waits.holds_apart(&topic, &head), "a moment");
        let later = NOW + Duration::from_secs(engine::GIT_WAIT_IS_SHORT_SECONDS);
        device.hold("refs/heads/topic", later).expect("a wait");
        assert!(device.waits.holds_apart(&topic, &head), "it stays");
    }

    /// A linked worktree rebases `topic`. The other files of the project do not wait for
    /// it, and neither does the `HEAD` of the project.
    #[test]
    fn a_branch_that_a_worktree_works_on_waits_alone() {
        let mut device = Device::new();
        device.write("worktrees/wt/rebase-merge/head-name");
        let head_name = device.at("worktrees/wt/rebase-merge/head-name");
        fs::write(head_name, "refs/heads/topic\n").expect("write");
        let queued: Vec<_> = ["refs/heads/topic", "refs/heads/main", "index"]
            .map(|name| (device.at(name), PendingIntentKind::Download, NOW))
            .into();
        (device.state_db)
            .enqueue_intents_coalesced(&queued, crate::safeguards::IntentSource::Fresh)
            .expect("enqueue");
        let wait = device.hold("refs/heads/topic", NOW).expect("a wait");
        assert!(!wait.is_of_all);
        device
            .waits
            .put_off(&mut device.state_db, &wait, NOW)
            .expect("the queue");
        let due = |device: &mut Device| {
            let due = device
                .state_db
                .lease_ready_batch(NOW, 9, NOW)
                .expect("lease");
            due.len()
        };
        assert_eq!(
            due(&mut device),
            3,
            "the row that asked goes back by itself"
        );
        let [topic, main, head] =
            ["refs/heads/topic", "refs/heads/main", "HEAD"].map(|name| device.at(name));
        assert!(device.waits.holds_apart(&topic, &head));
        assert!(!device.waits.holds_apart(&main, &head));
        // git works in the project itself: everything there waits for the same.
        device.write("index.lock");
        let wait = device.hold("refs/heads/main", NOW).expect("a wait");
        assert!(wait.is_of_all);
        assert!(!device.waits.holds_apart(&main, &head));
        let submodule = device.at("modules/lib/index");
        assert!(device.waits.holds_apart(&main, &submodule));
        fs::remove_file(device.at("index.lock")).expect("git is done");
        assert_eq!(device.hold("index", NOW), None);
        assert!(!device.waits.holds_apart(&main, &submodule));
    }

    /// What waits for git is still on its way for each name that needs it.
    #[test]
    fn a_name_waits_for_all_of_its_own_repository_also_while_git_works_there() {
        for sign in ["index.lock", "MERGE_HEAD"] {
            let mut device = Device::new();
            device.write(sign);
            // A `git status` for a moment, or a merge that is open for days. The index itself
            // asks first.
            let wait = device.hold("index", NOW).expect("a wait");
            assert!(wait.is_of_all, "{sign}");
            let index = device.at("index");
            assert!(!device.waits.waits_alone(&index), "{sign}");
            for (other, path, is_apart) in [
                ("index", "refs/heads/main", false),
                ("index", "HEAD", false),
                // Its branches are the ones of the project.
                ("refs/heads/feature", "worktrees/wt/HEAD", false),
                ("objects/ab/cdef", "worktrees/wt/index", false),
                ("objects/ab/cdef", "modules/lib/HEAD", false),
                ("index", "modules/lib/HEAD", true),
                ("index", "worktrees/wt/modules/lib/HEAD", true),
            ] {
                let apart = (device.waits).holds_apart(&device.at(other), &device.at(path));
                assert_eq!(apart, is_apart, "{sign}: {path} and {other}");
            }
        }
        // git works in a linked worktree, or in a submodule.
        for (held, other, path, is_apart) in [
            ("worktrees/wt", "worktrees/wt/logs/HEAD", "index", true),
            (
                "worktrees/wt",
                "worktrees/wt/index",
                "worktrees/wt/HEAD",
                false,
            ),
            ("modules/lib", "modules/lib/index", "HEAD", true),
            (
                "modules/lib",
                "modules/lib/index",
                "modules/lib/HEAD",
                false,
            ),
        ] {
            let mut device = Device::new();
            device.write(&format!("{held}/HEAD"));
            device.write(&format!("{held}/commondir"));
            device.write(&format!("{held}/MERGE_HEAD"));
            let wait = device.hold(&format!("{held}/index"), NOW).expect("a wait");
            assert!(wait.is_of_all, "{held}");
            let apart = (device.waits).holds_apart(&device.at(other), &device.at(path));
            assert_eq!(apart, is_apart, "{path} and {other}");
        }
    }

    /// The other format of git keeps its refs in one list, with a lock of its own.
    #[test]
    fn the_lock_of_a_list_of_refs_that_a_killed_daemon_left_goes() {
        let device = Device::new();
        for name in ["reftable/tables.list", "refs/heads/main"] {
            device.write(name);
            let lock = lock_of(&device.at(name));
            std::mem::forget(RefLock::take(&device.at(name)).expect("take"));
            assert!(lock.is_file(), "{name}");
            let mut held = HELD_NOW.lock().expect("the list");
            held.retain(|one| *one != lock);
            drop(held);
            assert!(remove_a_lock_that_stayed(&lock), "{name}");
        }
    }

    /// Thousands of refs come down while a rebase is open. One look puts off a part of
    /// them, and each row is seen one time until the next look is due.
    #[test]
    fn thousands_of_rows_are_put_off_in_steps() {
        let mut device = Device::new();
        device.write("MERGE_HEAD");
        let count = 2 * engine::REPOSITORY_PUT_OFF_AT_ONCE + 100;
        let queued: Vec<_> = (0..count)
            .map(|at| {
                (
                    device.at(&format!("refs/t3/{at}")),
                    PendingIntentKind::Download,
                    NOW,
                )
            })
            .collect();
        (device.state_db)
            .enqueue_intents_coalesced(&queued, crate::safeguards::IntentSource::Fresh)
            .expect("enqueue");
        let mut asked = 0;
        while let Some(intent) = device.state_db.lease_next_ready(NOW).expect("lease") {
            let name = intent
                .path
                .strip_prefix(device.at(""))
                .expect("in it")
                .to_path_buf();
            let wait = device.hold(&name.to_string_lossy(), NOW).expect("a wait");
            (device.state_db)
                .requeue_leased(intent.id, wait.until, Some(&wait.reason))
                .expect("requeue");
            device
                .waits
                .put_off(&mut device.state_db, &wait, NOW)
                .expect("the queue");
            asked += 1;
        }
        assert!(asked < 10, "{asked}");
        fs::remove_file(device.at("MERGE_HEAD")).expect("the merge ends");
        let later = NOW + Duration::from_secs(engine::GIT_WAIT_SHORT_RETRY_SECONDS);
        let due = device
            .state_db
            .lease_ready_batch(later, count, NOW)
            .expect("lease");
        assert_eq!(due.len(), count);
    }

    #[test]
    fn the_lock_of_a_ref_keeps_git_out_and_never_stays() {
        let device = Device::new();
        let main = device.at("refs/heads/main");
        let lock = device.at("refs/heads/main.lock");
        let held = RefLock::take(&main).expect("take").expect("a ref");
        assert!(lock.exists());
        let error = RefLock::take(&main).err().expect("it is held");
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        drop(held);
        assert!(!lock.exists());
        for (name, why) in [("index", "no ref"), ("refs/tags/new/one", "no folder yet")] {
            let taken = RefLock::take(&device.at(name)).expect("take");
            assert!(taken.is_none(), "{why}");
        }

        // The daemon was killed while it held one, and git has one.
        std::mem::forget(RefLock::take(&main).expect("take"));
        HELD_NOW
            .lock()
            .expect("the list")
            .retain(|held| *held != lock);
        assert_eq!(device.at_work("refs/heads/main"), None);
        assert!(!lock.exists());
        fs::write(&lock, "3f3c943a586866ec97152cee049cf6cc").expect("git takes it");
        assert!(device.at_work("refs/heads/main").is_some() && lock.exists());
        let names = fs::read_dir(device.at("")).expect("the folder").flatten();
        let left = names.filter(|name| {
            name.file_name()
                .to_string_lossy()
                .starts_with(TEMP_FILE_PREFIX)
        });
        assert_eq!(left.count(), 0, "the content had another name for a moment");
    }
}
