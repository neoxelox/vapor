//! The two places for guests, and who gets one.
//!
//! Apple permits two macOS guests on one Mac, and Tart's store is
//! shared by every checkout of the repository on it. A guest starts in
//! one of two places, and a process that wants a place asks for it
//! here.
//!
//! Who holds a place and who waits for one is in a list in the user's
//! temporary directory, next to the lock file. A process waits for a
//! place with no lock. It takes the lock to read the list and to look
//! at the store, and it keeps it for the moment in which a guest starts
//! or stops. It does not keep the lock while a guest that started comes
//! up. Everything that runs under the lock has a limit, so a process
//! that hangs stops no other one. A run holds its place from its first
//! guest to the end of its scenarios for that place, also while no
//! guest exists. Among the processes that wait for a place, the one
//! that asked first gets it.
//!
//! A look reads the files of the store and opens no disk image. It has
//! the lock, so no guest is between its clone and its start then, and
//! only the process that is next for a place looks. The others read the
//! list.
//!
//! A prepared guest, which the others are cloned from, is made in its
//! own place like any other guest, so it waits for its turn too, and it
//! counts for Apple's limit.
//!
//! The store has the last word. A guest that runs in a place holds it,
//! whoever started it and whatever the list says, so a harness that
//! writes no list and a list that was lost are both safe.

use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use vapor_e2e::Failure;
use vapor_e2e::wait::stop_requested;

use crate::host::{self, Printed, ThisMac};
use crate::tart::{MAX_MACOS_GUESTS, Store, VM_PREFIX, Vm};

/// How long a wait lasts behind a guest that no run owns, unless the
/// caller asks for more. A run ends on its own; a manual guest, a kept
/// guest, and a VM of someone else do not.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(600);

/// The start of the failure of a wait that ended with no place.
const NO_PLACE: &str = "no place for the guest";

/// Whether `failure` is a wait for a place that ended with none, and
/// not a guest that had its place and did not start. A run that got
/// no place for one guest does not wait again for the next one.
pub fn is_no_place(failure: &Failure) -> bool {
    failure.message.starts_with(NO_PLACE)
}

/// How often a process that waits looks again behind a run, where the
/// list says that the place is free.
const LIST_INTERVAL: Duration = Duration::from_secs(1);
/// The same where only the store can say it, behind a guest that no
/// run owns. Such a guest can stay for hours.
const STORE_INTERVAL: Duration = Duration::from_secs(10);

/// A look takes the lock for a moment, and a start or a stop of a
/// guest for some seconds. A process that cannot get the lock for
/// this long says so, one time.
const LOCK_QUIET: Duration = Duration::from_secs(60);
const LOCK_RETRY: Duration = Duration::from_millis(50);

/// How long `ps` gets. It runs under the lock.
const PS_LIMIT: Duration = Duration::from_secs(30);

/// The file that every process of the tier locks. It stays empty.
const LOCK_FILE: &str = "vapor-vm.lock";
/// Who holds a place and who waits, as JSON. It names checkout paths,
/// so only the user can read it.
const LIST_FILE: &str = "vapor-vm.places.json";

/// The two places a guest can start in. A clone resumes with the
/// network address and the machine identifier of the prepared guest it
/// came from. Two VMs with one address cannot run together, and two
/// with one identifier must not, so each place has a prepared guest of
/// its own and holds one clone at a time.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    /// A guest that the scenarios of the installed app share, and
    /// the manual guest unless it asks for the other place.
    Shared,
    /// The fresh guests, one after the other, and after them a second
    /// guest that the scenarios of the installed app share.
    Fresh,
}

impl Place {
    pub const ALL: [Place; 2] = [Place::Shared, Place::Fresh];

    pub fn label(self) -> &'static str {
        match self {
            Place::Shared => "shared",
            Place::Fresh => "fresh",
        }
    }

    fn other(self) -> Place {
        match self {
            Place::Shared => Place::Fresh,
            Place::Fresh => Place::Shared,
        }
    }

    /// The start of the name of a manual guest in this place, after
    /// the tag of its checkout. The name alone has to say the place,
    /// because a run of another checkout reads it with [`Place::of`].
    pub fn manual_prefix(self) -> &'static str {
        match self {
            Place::Shared => "manual-",
            Place::Fresh => "manual2-",
        }
    }

    /// The place a VM of the tier takes, read from its name.
    pub fn of(name: &str) -> Option<Place> {
        let rest = name.strip_prefix(VM_PREFIX)?;
        if rest.starts_with("prepared-") {
            None
        } else if rest.contains("-manual-") || rest.ends_with("-shared") {
            Some(Place::Shared)
        } else {
            Some(Place::Fresh)
        }
    }
}

/// One process of the harness. A pid is given to a new process after
/// the old one ended, so the start time of the process goes with it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Owner {
    pub pid: u32,
    /// The start time of the process, as [`Processes::born`] gives it.
    pub born: String,
    /// The path of the checkout that the process works for.
    pub checkout: String,
}

/// Which processes run. The harness asks `ps`; a test says.
pub trait Processes {
    /// The start time of each process of `pids` that runs, as a text
    /// that stays the same for the life of the process. `None` when
    /// the answer is not known: the caller then drops nobody.
    fn born(&self, pids: &[u32]) -> Option<BTreeMap<u32, String>>;
}

impl<T: Processes + ?Sized> Processes for &T {
    fn born(&self, pids: &[u32]) -> Option<BTreeMap<u32, String>> {
        (**self).born(pids)
    }
}

/// The processes of this Mac, as `ps` lists them.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ps;

impl Processes for Ps {
    fn born(&self, pids: &[u32]) -> Option<BTreeMap<u32, String>> {
        let list: Vec<String> = pids.iter().map(u32::to_string).collect();
        // `ps` prints the start time in the language and the time zone
        // of its caller. Two processes of the harness must read one
        // text for one process, so both are fixed.
        let output = host::output_within(
            Command::new("ps")
                .env("LC_ALL", "C")
                .env("TZ", "UTC")
                .args(["-o", "pid=,lstart=", "-p", &list.join(",")]),
            Printed::Kept,
            PS_LIMIT,
            &ThisMac,
        )
        .ok()??;
        Some(parse_ps(&String::from_utf8_lossy(&output.stdout)))
    }
}

fn parse_ps(text: &str) -> BTreeMap<u32, String> {
    text.lines()
        .filter_map(|line| {
            let (pid, born) = line.trim().split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, born.trim().to_string()))
        })
        .collect()
}

/// Which processes of the list run, or `None` when `ps` gave no
/// answer.
struct Alive(Option<BTreeMap<u32, String>>);

impl Alive {
    fn knows(&self, owner: &Owner) -> Option<bool> {
        self.0
            .as_ref()
            .map(|born| born.get(&owner.pid) == Some(&owner.born))
    }

    /// Whether the process may still run. With no answer it may: its
    /// entry stays, and its place and its turn stay taken. A place
    /// that is taken for too long is better than a prepared guest that
    /// a run still needs and a clean deleted.
    fn maybe(&self, owner: &Owner) -> bool {
        self.knows(owner).unwrap_or(true)
    }

    /// Whether the process runs for certain. Only then does a wait
    /// behind it have no limit.
    fn surely(&self, owner: &Owner) -> bool {
        self.knows(owner).unwrap_or(false)
    }
}

/// One line of the list: a process that waits for a place or holds it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Entry {
    owner: Owner,
    place: Place,
    /// When the process asked, in milliseconds since 1970. The process
    /// that asked first is first in the queue.
    asked: u64,
    /// Whether the process has the place. It keeps it between two of
    /// its guests.
    holds: bool,
    /// The last guest that the process cloned in the place. It can
    /// outlive the process: a manual guest, or a guest that `--keep`
    /// left.
    guest: Option<String>,
}

impl Entry {
    /// The turn of the entry. No two entries have the same one: a
    /// process has one entry for each place.
    fn order(&self) -> (u64, u32, Place) {
        (self.asked, self.owner.pid, self.place)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
struct List {
    entries: Vec<Entry>,
}

/// Where the lock file and the list are.
#[derive(Clone, Debug)]
pub struct Files {
    pub(crate) lock: PathBuf,
    list: PathBuf,
}

impl Files {
    /// The user's temporary directory: one place for every checkout
    /// on the machine, and outside every repository.
    pub fn of_this_user() -> Self {
        Self::in_directory(&user_temp_dir())
    }

    pub fn in_directory(directory: &Path) -> Self {
        Self {
            lock: directory.join(LOCK_FILE),
            list: directory.join(LIST_FILE),
        }
    }
}

/// The temporary directory that macOS gives the user. Every process
/// of the user gets the same one, whatever its `TMPDIR` says: a shell
/// with another `TMPDIR` would else have a lock and a list of its own,
/// and its guests would start next to those of every other process.
fn user_temp_dir() -> PathBuf {
    Command::new("getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|directory| !directory.is_empty())
        .map_or_else(std::env::temp_dir, PathBuf::from)
}

/// The lock, and the list as it was read under it.
struct Locked<'a> {
    lock: File,
    files: &'a Files,
    list: List,
    /// The list as the file had it, or `None` when the file was
    /// damaged and must be written again.
    read: Option<List>,
}

impl Drop for Locked<'_> {
    /// Gives the lock back in so many words. A program that another
    /// thread starts in this moment has a copy of every open file until
    /// it runs, so the close of this one alone can come too early.
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

impl Locked<'_> {
    /// Writes the list when it changed. A new file takes the place of
    /// the old one in one step, so no reader sees half a list.
    fn save(&mut self) -> Result<(), Failure> {
        if self.read.as_ref() == Some(&self.list) {
            return Ok(());
        }
        let text = serde_json::to_string_pretty(&self.list)?;
        let fresh = self.files.list.with_extension("json.new");
        let mut options = File::options();
        options.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&fresh)
            .map_err(|error| Failure::new(format!("cannot write {}: {error}", fresh.display())))?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&fresh, &self.files.list).map_err(|error| {
            Failure::new(format!(
                "cannot write {}: {error}",
                self.files.list.display()
            ))
        })?;
        self.read = Some(self.list.clone());
        Ok(())
    }
}

fn read_list(path: &Path) -> Option<List> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some(List::default());
        }
        Err(error) => {
            println!(
                "[vm] cannot read {}: {error}. Tart's store alone says who holds a place",
                path.display()
            );
            return None;
        }
    };
    match serde_json::from_str(&text) {
        Ok(list) => Some(list),
        Err(error) => {
            println!(
                "[vm] {} does not parse ({error}). It counts as empty, and Tart's store alone says who holds a place",
                path.display()
            );
            None
        }
    }
}

/// How a blocker goes away.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ends {
    /// By itself: a run of another process ends, so a wait behind it
    /// needs no limit.
    Alone,
    /// Only when someone acts: a guest that no run owns, a VM of
    /// someone else, a store that does not answer. The wait has a
    /// limit.
    WithHelp,
    /// Not while this process waits: its own guest still runs in the
    /// place.
    Never,
}

/// What keeps a process from a place now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Blocker {
    /// Who holds the place, for the person who waits.
    pub text: String,
    pub ends: Ends,
}

/// What a clean did.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Cleaned {
    pub deleted: usize,
    /// What still needs the prepared guests. Empty when the clean
    /// deleted them.
    pub prepared_kept_for: Vec<String>,
}

/// The places, for one process.
pub struct Places<S, P> {
    store: S,
    processes: P,
    files: Files,
    me: Owner,
    wait: Duration,
    /// Whether this process already said that the lock is slow.
    said_lock_is_slow: AtomicBool,
}

impl<S: Store, P: Processes> Places<S, P> {
    /// The places as the process `pid` of the checkout at `checkout`
    /// sees them. `wait` is how long it waits behind a guest that no
    /// run owns.
    pub fn new(
        store: S,
        processes: P,
        files: Files,
        checkout: &Path,
        pid: u32,
        wait: Duration,
    ) -> Result<Self, Failure> {
        let born = processes
            .born(&[pid])
            .and_then(|born| born.get(&pid).cloned())
            .ok_or_else(|| {
                Failure::new(format!(
                    "cannot read the start time of this process ({pid}) from `ps`"
                ))
            })?;
        Ok(Self {
            store,
            processes,
            files,
            me: Owner {
                pid,
                born,
                checkout: checkout.display().to_string(),
            },
            wait,
            said_lock_is_slow: AtomicBool::new(false),
        })
    }

    /// The store that the places are in.
    pub fn store(&self) -> &S {
        &self.store
    }

    fn lock(&self) -> Result<Locked<'_>, Failure> {
        let path = &self.files.lock;
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(|error| Failure::new(format!("cannot open {}: {error}", path.display())))?;
        self.take(&file)
            .map_err(|error| Failure::new(format!("cannot lock {}: {error}", path.display())))?;
        let read = read_list(&self.files.list);
        Ok(Locked {
            lock: file,
            files: &self.files,
            list: read.clone().unwrap_or_default(),
            read,
        })
    }

    /// Takes the lock, and says so when that is slow. This harness
    /// holds the lock for seconds, in another process or in the other
    /// thread of this one, and no longer than its limits when Tart
    /// hangs. A person who looks at a silent run needs to know what
    /// else there is.
    fn take(&self, lock: &File) -> std::io::Result<()> {
        let started = Instant::now();
        while started.elapsed() < LOCK_QUIET {
            match lock.try_lock() {
                Ok(()) => return Ok(()),
                Err(TryLockError::WouldBlock) => thread::sleep(LOCK_RETRY),
                Err(TryLockError::Error(error)) => return Err(error),
            }
        }
        if !self.said_lock_is_slow.swap(true, Ordering::Relaxed) {
            println!(
                "[vm] the lock of Tart's store is taken for more than {}s. A start or a stop of a guest takes seconds. Longer is a call of Tart that hangs, which has a limit, or the harness of a checkout that is not up to date, which keeps the lock while it waits for a place. The wait goes on until the lock is free",
                LOCK_QUIET.as_secs()
            );
        }
        lock.lock()
    }

    /// Runs `work` while no other process of the tier looks at the
    /// store, or starts or stops a guest. Every other process waits
    /// for it, so `work` does only what has a limit, and it does not
    /// wait for a guest to come up. It must not ask this type for
    /// anything: a second lock by the same process never comes.
    pub fn locked<T>(&self, work: impl FnOnce() -> Result<T, Failure>) -> Result<T, Failure> {
        let _locked = self.lock()?;
        work()
    }

    /// Which processes of the list run. An answer from `ps` that does
    /// not show this process is no answer.
    fn alive(&self, list: &List) -> Alive {
        let mut pids: Vec<u32> = list.entries.iter().map(|entry| entry.owner.pid).collect();
        pids.push(self.me.pid);
        pids.sort_unstable();
        pids.dedup();
        Alive(
            self.processes
                .born(&pids)
                .filter(|born| born.get(&self.me.pid) == Some(&self.me.born)),
        )
    }

    /// Puts this process in the queue for `place`. The claim keeps the
    /// turn, and later the place, until it is dropped.
    pub fn ask(&self, place: Place) -> Result<Claim<'_, S, P>, Failure> {
        let asked = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or_default();
        self.ask_at(place, asked)
    }

    fn ask_at(&self, place: Place, asked: u64) -> Result<Claim<'_, S, P>, Failure> {
        let mut locked = self.lock()?;
        self.entry(&mut locked.list, place, asked);
        locked.save()?;
        Ok(Claim {
            places: self,
            place,
            asked,
            stays: false,
            wanted: None,
        })
    }

    /// The entry of this process for `place`. A list that was lost
    /// no longer has it, so it is made again with the time of the
    /// first ask.
    fn entry<'l>(&self, list: &'l mut List, place: Place, asked: u64) -> &'l mut Entry {
        let found = list
            .entries
            .iter()
            .position(|entry| entry.owner == self.me && entry.place == place);
        let index = found.unwrap_or_else(|| {
            list.entries.push(Entry {
                owner: self.me.clone(),
                place,
                asked,
                holds: false,
                guest: None,
            });
            list.entries.len() - 1
        });
        &mut list.entries[index]
    }

    /// One look: takes the lock and gives it to the caller when `place`
    /// is free for this process, or says what is in the way. It looks
    /// at the store only when the list has nobody before this process.
    fn look(&self, place: Place, asked: u64) -> Result<Result<Locked<'_>, Blocker>, Failure> {
        let mut locked = self.lock()?;
        let alive = self.alive(&locked.list);
        self.entry(&mut locked.list, place, asked);
        if let Some(blocker) = blocked_in_list(&locked.list, &alive, &self.me, place) {
            locked.save()?;
            return Ok(Err(blocker));
        }
        let vms = match self.store.list() {
            Ok(vms) => vms,
            // With no view of the store nothing is known to be free.
            // The next look can see it again.
            Err(failure) => {
                return Ok(Err(Blocker {
                    text: format!("Tart's store does not list its VMs ({failure})"),
                    ends: Ends::WithHelp,
                }));
            }
        };
        drop_the_gone(&mut locked.list, &vms, &alive);
        let macos = |name: &str| self.store.is_macos(name);
        let blocker = blocked_in_store(&locked.list, &vms, &alive, &macos, &self.me, place);
        locked.save()?;
        Ok(match blocker {
            Some(blocker) => Err(blocker),
            None => Ok(locked),
        })
    }

    /// Clones `name` from `source` in `place`, which a look found free.
    /// The list has the guest before it starts.
    fn clone_in(
        &self,
        locked: &mut Locked<'_>,
        place: Place,
        asked: u64,
        source: &str,
        name: &str,
    ) -> Result<(), Failure> {
        let cloned = self.store.clone_vm(source, name).and_then(|()| {
            let entry = self.entry(&mut locked.list, place, asked);
            entry.holds = true;
            entry.guest = Some(name.to_string());
            locked.save()
        });
        if cloned.is_err() {
            // A clone that Tart did not finish, or that the list does
            // not know, must not stay.
            let _ = self.store.delete(name);
        }
        cloned
    }

    fn give_back(&self, place: Place) -> Result<(), Failure> {
        let mut locked = self.lock()?;
        locked
            .list
            .entries
            .retain(|entry| !(entry.owner == self.me && entry.place == place));
        locked.save()
    }

    /// Stops and deletes the guests whose names start with `own`, the
    /// guests of this checkout. Then it deletes the prepared guests,
    /// whose names start with `prepared`, unless another checkout
    /// still needs them: every checkout clones the same ones.
    pub fn clean(&self, own: &str, prepared: &str) -> Result<Cleaned, Failure> {
        // Under the lock no run is between its look and its clone.
        let mut locked = self.lock()?;
        let mut deleted = delete_guests(&self.store, own)?;
        let vms = self.store.list()?;
        let alive = self.alive(&locked.list);
        drop_the_gone(&mut locked.list, &vms, &alive);
        let prepared_kept_for =
            needed_by_others(&locked.list, &vms, &alive, &self.me, own, prepared);
        if prepared_kept_for.is_empty() {
            deleted += delete_guests(&self.store, prepared)?;
        }
        locked.save()?;
        Ok(Cleaned {
            deleted,
            prepared_kept_for,
        })
    }
}

/// Stops and deletes the guests of the tier whose names start with
/// `prefix`. Returns how many it deleted.
pub fn delete_guests(store: &impl Store, prefix: &str) -> Result<usize, Failure> {
    let mut deleted = 0;
    for vm in store
        .list()?
        .iter()
        .filter(|vm| vm.is_ours() && vm.name.starts_with(prefix))
    {
        let _ = store.stop(&vm.name);
        store.delete(&vm.name)?;
        deleted += 1;
    }
    Ok(deleted)
}

/// Drops the entries of processes that ended. The entry of a guest
/// that is still in the store stays, because it says which checkout
/// the guest belongs to.
fn drop_the_gone(list: &mut List, vms: &[Vm], alive: &Alive) {
    list.entries.retain(|entry| {
        alive.maybe(&entry.owner)
            || entry
                .guest
                .as_ref()
                .is_some_and(|guest| vms.iter().any(|vm| vm.name == *guest))
    });
}

/// The checkout of a guest, for a person: its path when the list has
/// it, or the tag in its name.
fn checkout_of(list: &List, guest: &str) -> String {
    if let Some(entry) = list
        .entries
        .iter()
        .find(|entry| entry.guest.as_deref() == Some(guest))
    {
        return format!("the checkout `{}`", entry.owner.checkout);
    }
    let tag = guest
        .strip_prefix(VM_PREFIX)
        .and_then(|rest| rest.split('-').next())
        .unwrap_or_default();
    format!("a checkout with the tag `{tag}`, whose harness does not list its path")
}

/// How `me` gets past an entry of the list. A run ends on its own, so a
/// wait behind one needs no limit. That holds only for a process that
/// is known to run.
fn ends(entry: &Entry, alive: &Alive, me: &Owner) -> Ends {
    if entry.owner == *me {
        Ends::Never
    } else if alive.surely(&entry.owner) {
        Ends::Alone
    } else {
        Ends::WithHelp
    }
}

/// A guest that runs in `place` after the process that started it
/// ended, or that no list ever had.
fn left_guest(list: &List, guest: &str, place: Place) -> Blocker {
    Blocker {
        text: format!(
            "the guest `{guest}` of {} runs in the place of the {} guests, and no run owns it. A manual guest or a kept guest stays until `./scripts/vm.sh --guest-stop` in that checkout",
            checkout_of(list, guest),
            place.label()
        ),
        ends: Ends::WithHelp,
    }
}

/// Who is before `me` in `place` by the list alone: a process that
/// holds the place, or one that asked for it first. `None` says that
/// `me` is next, and then the store decides.
fn blocked_in_list(list: &List, alive: &Alive, me: &Owner, place: Place) -> Option<Blocker> {
    let in_place = || list.entries.iter().filter(|entry| entry.place == place);
    let others = || in_place().filter(|entry| entry.owner != *me && alive.maybe(&entry.owner));
    let label = place.label();
    if let Some(entry) = others().find(|entry| entry.holds) {
        return Some(Blocker {
            text: format!(
                "a run of the checkout `{}` holds the place of the {label} guests",
                entry.owner.checkout
            ),
            ends: ends(entry, alive, me),
        });
    }

    let mine = in_place().find(|entry| entry.owner == *me);
    if mine.is_some_and(|entry| entry.holds) {
        return None;
    }
    let my_turn = mine.map_or((u64::MAX, me.pid, place), Entry::order);
    let ahead = || others().filter(|entry| entry.order() < my_turn);
    let first = ahead().min_by_key(|entry| entry.order())?;
    // Both wait behind a guest that outlived its process. The one that
    // is next drops the entry of that guest when the guest is gone.
    if let Some(guest) = in_place()
        .filter(|entry| !alive.maybe(&entry.owner))
        .find_map(|entry| entry.guest.as_deref())
    {
        return Some(left_guest(list, guest, place));
    }
    let more = match ahead().count() - 1 {
        0 => String::new(),
        more => format!(", and {more} more"),
    };
    Some(Blocker {
        text: format!(
            "the checkout `{}` asked for the place of the {label} guests first{more}",
            first.owner.checkout
        ),
        ends: ends(first, alive, me),
    })
}

/// What keeps `me`, which is next for `place`, from a guest in it now,
/// or `None` when the place is free.
fn blocked_in_store(
    list: &List,
    vms: &[Vm],
    alive: &Alive,
    macos: &impl Fn(&str) -> bool,
    me: &Owner,
    place: Place,
) -> Option<Blocker> {
    let owner_of = |guest: &str| {
        list.entries
            .iter()
            .find(|entry| entry.guest.as_deref() == Some(guest))
    };
    // A guest that runs in the place holds it.
    if let Some(vm) = vms
        .iter()
        .find(|vm| vm.is_ours() && vm.is_running() && Place::of(&vm.name) == Some(place))
    {
        if owner_of(&vm.name).is_none_or(|entry| entry.owner != *me) {
            return Some(left_guest(list, &vm.name, place));
        }
        return Some(Blocker {
            text: format!(
                "the guest `{}` of this run still runs in the place of the {} guests",
                vm.name,
                place.label()
            ),
            ends: Ends::Never,
        });
    }

    // Apple's limit counts every macOS guest, also one that is not of
    // the tier. A guest of the tier runs macOS; for another VM its files
    // say it.
    let running: Vec<&Vm> = vms
        .iter()
        .filter(|vm| vm.is_running() && (vm.is_ours() || macos(&vm.name)))
        .collect();
    let mine = list
        .entries
        .iter()
        .find(|entry| entry.owner == *me && entry.place == place);
    let holds = mine.is_some_and(|entry| entry.holds);
    let my_turn = mine.map_or((u64::MAX, me.pid, place), Entry::order);
    let other = place.other();
    let other_runs = running
        .iter()
        .any(|vm| vm.is_ours() && Place::of(&vm.name) == Some(other));
    // A process that holds the other place starts its guest there in a
    // moment, and so does one that waits for it and asked earlier. Two
    // processes that each hold a place must not keep the last room for
    // each other: there the one that asked first goes first.
    let starts_soon = (!other_runs)
        .then(|| {
            list.entries.iter().find(|entry| {
                let goes_first = if entry.holds {
                    !holds || entry.order() < my_turn
                } else {
                    !holds && entry.owner != *me && entry.order() < my_turn
                };
                entry.place == other && alive.maybe(&entry.owner) && goes_first
            })
        })
        .flatten();
    if running.len() + usize::from(starts_soon.is_some()) < MAX_MACOS_GUESTS {
        return None;
    }
    let mut names: Vec<String> = running
        .iter()
        .map(|vm| {
            if vm.is_ours() && Place::of(&vm.name).is_some() {
                format!("`{}` of {}", vm.name, checkout_of(list, &vm.name))
            } else if vm.is_ours() {
                format!("`{}`, a guest that a setup prepares", vm.name)
            } else {
                format!("`{}`, which is not a guest of the tier", vm.name)
            }
        })
        .collect();
    if let Some(entry) = starts_soon {
        names.push(format!(
            "a guest that a run of the checkout `{}` starts now",
            entry.owner.checkout
        ));
    }
    Some(Blocker {
        text: format!(
            "Apple permits {MAX_MACOS_GUESTS} macOS guests on one Mac, and these have the places: {}",
            names.join("; ")
        ),
        // One guest that no run owns gives the whole wait its limit.
        ends: if running
            .iter()
            .all(|vm| owner_of(&vm.name).is_some_and(|entry| ends(entry, alive, me) == Ends::Alone))
        {
            Ends::Alone
        } else {
            Ends::WithHelp
        },
    })
}

/// What still needs the prepared guests when the checkout of `me`
/// cleans: a guest of another checkout that exists, in any state, and
/// a process of another checkout that waits for a place or holds one.
/// Such a process clones a prepared guest next, also when it has no
/// guest now.
fn needed_by_others(
    list: &List,
    vms: &[Vm],
    alive: &Alive,
    me: &Owner,
    own: &str,
    prepared: &str,
) -> Vec<String> {
    let mut needs: Vec<String> = vms
        .iter()
        .filter(|vm| vm.is_ours() && !vm.name.starts_with(own) && !vm.name.starts_with(prepared))
        .map(|vm| format!("the guest `{}` of {}", vm.name, checkout_of(list, &vm.name)))
        .collect();
    let mut checkouts: Vec<&str> = list
        .entries
        .iter()
        .filter(|entry| entry.owner.checkout != me.checkout && alive.maybe(&entry.owner))
        .map(|entry| entry.owner.checkout.as_str())
        .collect();
    checkouts.sort_unstable();
    checkouts.dedup();
    needs.extend(
        checkouts
            .iter()
            .map(|checkout| format!("a run of the checkout `{checkout}`")),
    );
    needs
}

/// How long a wait has lasted behind a blocker that does not end on
/// its own. Time behind a run does not count: a run ends.
#[derive(Clone, Copy, Debug)]
struct Patience {
    limit: Duration,
    since: Option<Instant>,
}

impl Patience {
    fn new(limit: Duration) -> Self {
        Self { limit, since: None }
    }

    /// Takes one look at `now` and says whether the wait is over.
    fn is_over(&mut self, ends_alone: bool, now: Instant) -> bool {
        if ends_alone {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(now);
        now.saturating_duration_since(since) >= self.limit
    }
}

/// The turn of one process for one place, and then the place itself.
/// Dropping it gives the place back and leaves the queue.
pub struct Claim<'a, S: Store, P: Processes> {
    places: &'a Places<S, P>,
    place: Place,
    asked: u64,
    stays: bool,
    wanted: Option<&'a (dyn Fn() -> bool + Sync)>,
}

impl<'a, S: Store, P: Processes> Claim<'a, S, P> {
    pub fn place(&self) -> Place {
        self.place
    }

    /// Ends a wait for the place as soon as `wanted` says no. The other
    /// place of this process can do the work that the wait is for, and a
    /// wait behind a run of another process has no limit.
    pub fn while_wanted(mut self, wanted: &'a (dyn Fn() -> bool + Sync)) -> Self {
        self.wanted = Some(wanted);
        self
    }

    /// Whether a guest in the place still has something to do.
    pub fn is_wanted(&self) -> bool {
        self.wanted.is_none_or(|wanted| wanted())
    }

    pub fn places(&self) -> &Places<S, P> {
        self.places
    }

    /// Waits until the place is free and it is the turn of this
    /// process, and takes the lock then. `name` is the guest that the
    /// place is for.
    ///
    /// The wait takes no lock. Behind a run of another process it has
    /// no limit; behind a guest that no run owns it ends as a failure
    /// that names the guest and its checkout. A guest of this process
    /// that still runs in the place fails the call at once.
    fn wait_for_place(&self, name: &str) -> Result<Locked<'_>, Failure> {
        let mut patience = Patience::new(self.places.wait);
        let mut said: Option<String> = None;
        loop {
            if stop_requested() {
                return Err(Failure::new(format!(
                    "{NO_PLACE} `{name}`: the run was stopped while it waited"
                )));
            }
            if !self.is_wanted() {
                return Err(Failure::new(format!(
                    "{NO_PLACE} `{name}`: nothing is left for it to do"
                )));
            }
            let blocker = match self.places.look(self.place, self.asked)? {
                Ok(locked) => return Ok(locked),
                Err(blocker) => blocker,
            };
            if blocker.ends == Ends::Never {
                return Err(Failure::new(format!(
                    "{NO_PLACE} `{name}`: {}",
                    blocker.text
                )));
            }
            if patience.is_over(blocker.ends == Ends::Alone, Instant::now()) {
                return Err(Failure::new(format!(
                    "{NO_PLACE} `{name}` after {}s: {}. `--wait <seconds>` waits longer",
                    self.places.wait.as_secs(),
                    blocker.text
                )));
            }
            if said.as_ref() != Some(&blocker.text) {
                let limit = if blocker.ends == Ends::Alone {
                    "The wait ends when that run ends".to_string()
                } else {
                    format!("The wait ends after {}s", self.places.wait.as_secs())
                };
                println!("[vm] `{name}` waits: {}. {limit}", blocker.text);
                said = Some(blocker.text);
            }
            thread::sleep(if blocker.ends == Ends::Alone {
                LIST_INTERVAL
            } else {
                STORE_INTERVAL.min(self.places.wait)
            });
        }
    }

    /// Whether a look finds the place free for this process.
    #[cfg(all(test, unix))]
    pub(crate) fn is_free(&self) -> Result<bool, Failure> {
        Ok(self.places.look(self.place, self.asked)?.is_ok())
    }

    /// Takes the place for the guest `name`, after a wait for it, and
    /// starts nothing. The claim then has the place until it is
    /// dropped.
    pub fn hold(&self, name: &str) -> Result<(), Failure> {
        let mut locked = self.wait_for_place(name)?;
        self.places
            .entry(&mut locked.list, self.place, self.asked)
            .holds = true;
        locked.save()
    }

    /// Clones `name` from `source` in the place of the claim, after a
    /// wait for the place, and runs `start`, which starts the clone.
    ///
    /// The clone and `start` run under the lock, so one guest of the
    /// tier starts at a time. `start` deletes the clone when it fails,
    /// and it returns when the moment of the start is over: the caller
    /// waits for the guest to come up after this call, with no lock.
    pub fn start<T>(
        &self,
        source: &str,
        name: &str,
        start: impl FnOnce() -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let mut locked = self.wait_for_place(name)?;
        self.places
            .clone_in(&mut locked, self.place, self.asked, source, name)?;
        start()
    }

    /// Ends the claim and leaves its entry in the list, for a guest
    /// that outlives this process: a manual guest, or one that
    /// `--keep` left. The guest holds the place for as long as it
    /// runs, and the entry says which checkout it belongs to.
    pub fn leave_guest(mut self) {
        self.stays = true;
    }
}

impl<S: Store, P: Processes> Drop for Claim<'_, S, P> {
    fn drop(&mut self) {
        if !self.stays
            && let Err(failure) = self.places.give_back(self.place)
        {
            // The entry goes with the process at the latest.
            println!("[vm] {failure}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    /// Tart's store, in memory.
    #[derive(Default)]
    struct Store0 {
        vms: RefCell<Vec<Vm>>,
        linux: RefCell<Vec<String>>,
        /// Whether a look at the store fails now.
        blind: RefCell<bool>,
        /// How often someone looked at the store.
        looks: Cell<usize>,
    }

    impl Store0 {
        fn add(&self, name: &str, state: &str) {
            self.vms.borrow_mut().push(Vm {
                name: name.to_string(),
                source: "local".to_string(),
                state: state.to_string(),
            });
        }

        fn set(&self, name: &str, state: &str) {
            let mut vms = self.vms.borrow_mut();
            let vm = vms
                .iter_mut()
                .find(|vm| vm.name == name)
                .expect("the VM is in the store");
            vm.state = state.to_string();
        }

        fn names(&self) -> Vec<String> {
            self.vms.borrow().iter().map(|vm| vm.name.clone()).collect()
        }
    }

    impl Store for Store0 {
        fn list(&self) -> Result<Vec<Vm>, Failure> {
            self.looks.set(self.looks.get() + 1);
            if *self.blind.borrow() {
                return Err(Failure::new("tart could not list its VMs"));
            }
            Ok(self.vms.borrow().clone())
        }

        fn is_macos(&self, name: &str) -> bool {
            !self.linux.borrow().iter().any(|linux| linux == name)
        }

        fn clone_vm(&self, _source: &str, name: &str) -> Result<(), Failure> {
            self.add(name, "stopped");
            Ok(())
        }

        fn stop(&self, name: &str) -> Result<(), Failure> {
            self.set(name, "stopped");
            Ok(())
        }

        fn delete(&self, name: &str) -> Result<(), Failure> {
            self.vms.borrow_mut().retain(|vm| vm.name != name);
            Ok(())
        }
    }

    /// The processes that run, by pid, with their start times.
    #[derive(Default)]
    struct Running {
        born: RefCell<BTreeMap<u32, String>>,
        /// A process that ends when it was looked for this often.
        last_looks: Cell<Option<(u32, usize)>>,
    }

    impl Processes for Running {
        fn born(&self, pids: &[u32]) -> Option<BTreeMap<u32, String>> {
            if let Some((pid, left)) = self.last_looks.get() {
                self.last_looks.set(Some((pid, left.saturating_sub(1))));
                if left == 0 {
                    self.born.borrow_mut().remove(&pid);
                }
            }
            Some(
                self.born
                    .borrow()
                    .iter()
                    .filter(|(pid, _)| pids.contains(pid))
                    .map(|(pid, born)| (*pid, born.clone()))
                    .collect(),
            )
        }
    }

    /// One Mac: a store, its processes, and the directory of the lock
    /// file and the list.
    struct Mac {
        store: Store0,
        running: Running,
        directory: tempfile::TempDir,
    }

    type TestPlaces<'m> = Places<&'m Store0, &'m Running>;

    const SOURCE: &str = "vapor-vm-prepared-000000000000-any";

    impl Mac {
        fn new() -> Self {
            Self {
                store: Store0::default(),
                running: Running::default(),
                directory: tempfile::tempdir().expect("a temporary directory"),
            }
        }

        fn files(&self) -> Files {
            Files::in_directory(self.directory.path())
        }

        /// A process of the harness that works for `checkout`.
        fn process(&self, pid: u32, checkout: &str) -> TestPlaces<'_> {
            self.process_that_waits(pid, checkout, DEFAULT_WAIT)
        }

        /// The same, with its own limit for a wait.
        fn process_that_waits(&self, pid: u32, checkout: &str, wait: Duration) -> TestPlaces<'_> {
            self.running
                .born
                .borrow_mut()
                .insert(pid, format!("start of {pid}"));
            Places::new(
                &self.store,
                &self.running,
                self.files(),
                Path::new(checkout),
                pid,
                wait,
            )
            .expect("the process is listed")
        }

        fn ends(&self, pid: u32) {
            self.running.born.borrow_mut().remove(&pid);
        }
    }

    /// What one look gave.
    #[derive(Debug, Eq, PartialEq)]
    enum Look {
        /// The place was free, and the guest is cloned in it.
        Cloned,
        Wait(Blocker),
    }

    /// One look of a process, which gives the lock back at once.
    fn look(claim: &Claim<'_, &Store0, &Running>, name: &str) -> Look {
        match claim.places.look(claim.place, claim.asked).expect("a look") {
            Ok(mut locked) => {
                claim
                    .places
                    .clone_in(&mut locked, claim.place, claim.asked, SOURCE, name)
                    .expect("the clone");
                Look::Cloned
            }
            Err(blocker) => Look::Wait(blocker),
        }
    }

    fn waits(look: &Look) -> &Blocker {
        match look {
            Look::Wait(blocker) => blocker,
            Look::Cloned => panic!("the guest was cloned, and a wait was expected"),
        }
    }

    #[test]
    fn a_guest_name_tells_its_place() {
        assert_eq!(
            Place::of("vapor-vm-1a2b3c4d-run-17-99-shared"),
            Some(Place::Shared)
        );
        assert_eq!(
            Place::of("vapor-vm-1a2b3c4d-manual-17-99"),
            Some(Place::Shared)
        );
        assert_eq!(
            Place::of("vapor-vm-1a2b3c4d-run-17-99-v03"),
            Some(Place::Fresh)
        );
        // A manual guest says its place in its name.
        for place in Place::ALL {
            let name = format!("vapor-vm-1a2b3c4d-{}17-99", place.manual_prefix());
            assert_eq!(Place::of(&name), Some(place));
        }
        // A prepared guest takes no place, and neither does a VM of
        // someone else.
        assert_eq!(Place::of("vapor-vm-prepared-4859ea9483a1-shared"), None);
        assert_eq!(Place::of("my-own-vm"), None);
    }

    #[test]
    fn three_ask_for_two_and_the_one_that_asked_first_goes_first() {
        let mac = Mac::new();
        let (a, b, c, d) = (
            mac.process(1, "/work/a"),
            mac.process(2, "/work/b"),
            mac.process(3, "/work/c"),
            mac.process(4, "/work/d"),
        );
        // The first two get the two places at once.
        let shared = a.ask_at(Place::Shared, 10).expect("a asks");
        let fresh = b.ask_at(Place::Fresh, 20).expect("b asks");
        assert_eq!(
            look(&shared, "vapor-vm-aaaaaaaa-run-1-1-shared"),
            Look::Cloned
        );
        assert_eq!(look(&fresh, "vapor-vm-bbbbbbbb-run-1-2-v01"), Look::Cloned);
        mac.store.set("vapor-vm-aaaaaaaa-run-1-1-shared", "running");
        mac.store.set("vapor-vm-bbbbbbbb-run-1-2-v01", "running");

        // Two more ask for the place of the fresh guests, c before d.
        let third = c.ask_at(Place::Fresh, 30).expect("c asks");
        let fourth = d.ask_at(Place::Fresh, 40).expect("d asks");
        let waiting = look(&fourth, "vapor-vm-dddddddd-manual2-1-4");
        assert!(waits(&waiting).text.contains("`/work/b` holds"));

        // b ends. d looks first, and the place still goes to c.
        mac.store
            .delete("vapor-vm-bbbbbbbb-run-1-2-v01")
            .expect("deleted");
        drop(fresh);
        let waiting = look(&fourth, "vapor-vm-dddddddd-manual2-1-4");
        assert!(waits(&waiting).text.contains("`/work/c` asked"));
        assert_eq!(waits(&waiting).ends, Ends::Alone);
        assert_eq!(look(&third, "vapor-vm-cccccccc-run-1-3-v01"), Look::Cloned);
        // c has the place now, also before its guest runs.
        let waiting = look(&fourth, "vapor-vm-dddddddd-manual2-1-4");
        assert!(waits(&waiting).text.contains("`/work/c` holds"));
        assert_eq!(
            mac.store.names(),
            [
                "vapor-vm-aaaaaaaa-run-1-1-shared",
                "vapor-vm-cccccccc-run-1-3-v01"
            ]
        );
    }

    #[test]
    fn only_the_process_that_is_next_looks_at_the_store() {
        let mac = Mac::new();
        let (a, b, c) = (
            mac.process(1, "/work/a"),
            mac.process(2, "/work/b"),
            mac.process(3, "/work/c"),
        );
        let held = a.ask_at(Place::Fresh, 10).expect("a asks");
        let next = b.ask_at(Place::Fresh, 20).expect("b asks");
        let last = c.ask_at(Place::Fresh, 30).expect("c asks");
        let (of_b, of_c) = (
            "vapor-vm-bbbbbbbb-run-1-2-v01",
            "vapor-vm-cccccccc-run-1-3-v01",
        );
        assert_eq!(look(&held, "vapor-vm-aaaaaaaa-manual2-1-1"), Look::Cloned);
        mac.store.set("vapor-vm-aaaaaaaa-manual2-1-1", "running");

        // Behind a process that runs, the list is enough for both.
        let before = mac.store.looks.get();
        assert_eq!(waits(&look(&next, of_b)).ends, Ends::Alone);
        assert_eq!(waits(&look(&last, of_c)).ends, Ends::Alone);
        assert_eq!(mac.store.looks.get(), before);

        // The process ends and its guest stays. The wait has its limit
        // for both, and one of them looks at the store for the end of
        // the guest.
        held.leave_guest();
        mac.ends(1);
        for (claim, name, looks) in [(&last, of_c, before), (&next, of_b, before + 1)] {
            let waiting = look(claim, name);
            assert_eq!(waits(&waiting).ends, Ends::WithHelp);
            assert!(
                waits(&waiting)
                    .text
                    .contains("vapor-vm-aaaaaaaa-manual2-1-1")
            );
            assert_eq!(mac.store.looks.get(), looks);
        }
        mac.store
            .delete("vapor-vm-aaaaaaaa-manual2-1-1")
            .expect("deleted");
        assert_eq!(look(&next, of_b), Look::Cloned);
        let waiting = look(&last, of_c);
        assert!(waits(&waiting).text.contains("`/work/b` holds"));
    }

    #[test]
    fn a_run_keeps_its_place_between_two_of_its_guests() {
        let mac = Mac::new();
        let (run, manual) = (mac.process(1, "/work/a"), mac.process(2, "/work/b"));
        let held = run.ask_at(Place::Fresh, 10).expect("the run asks");
        assert_eq!(look(&held, "vapor-vm-aaaaaaaa-run-1-1-v01"), Look::Cloned);
        // The first scenario ended and its guest is deleted: no guest
        // of the run exists.
        mac.store
            .delete("vapor-vm-aaaaaaaa-run-1-1-v01")
            .expect("deleted");

        let other = manual
            .ask_at(Place::Fresh, 20)
            .expect("the manual guest asks");
        let waiting = look(&other, "vapor-vm-bbbbbbbb-manual2-1-2");
        assert_eq!(waits(&waiting).ends, Ends::Alone);
        assert!(waits(&waiting).text.contains("`/work/a` holds"));
        // The run clones its next guest, although another process waits.
        assert_eq!(look(&held, "vapor-vm-aaaaaaaa-run-1-1-v02"), Look::Cloned);

        // The run ends, and the place goes to the one that waited.
        mac.store
            .delete("vapor-vm-aaaaaaaa-run-1-1-v02")
            .expect("deleted");
        drop(held);
        assert_eq!(look(&other, "vapor-vm-bbbbbbbb-manual2-1-2"), Look::Cloned);
    }

    #[test]
    fn a_guest_of_this_run_that_still_runs_fails_the_next_start_at_once() {
        let mac = Mac::new();
        let run = mac.process(1, "/work/a");
        let claim = run.ask_at(Place::Fresh, 10).expect("asks");
        assert_eq!(look(&claim, "vapor-vm-aaaaaaaa-run-1-1-v01"), Look::Cloned);
        mac.store.set("vapor-vm-aaaaaaaa-run-1-1-v01", "running");

        // The run could not stop its guest. No wait ends that, so the
        // start of its next guest fails with no wait.
        let waiting = look(&claim, "vapor-vm-aaaaaaaa-run-1-1-v02");
        assert_eq!(waits(&waiting).ends, Ends::Never);
        let failure = claim
            .start(SOURCE, "vapor-vm-aaaaaaaa-run-1-1-v02", || Ok(()))
            .expect_err("no place");
        assert!(failure.message.contains("of this run still runs"));
        assert_eq!(mac.store.names(), ["vapor-vm-aaaaaaaa-run-1-1-v01"]);
    }

    #[test]
    fn a_process_that_died_gives_its_place_back() {
        let mac = Mac::new();
        let (dead, next) = (mac.process(1, "/work/a"), mac.process(2, "/work/b"));
        let held = dead.ask_at(Place::Shared, 10).expect("asks");
        assert_eq!(
            look(&held, "vapor-vm-aaaaaaaa-run-1-1-shared"),
            Look::Cloned
        );
        mac.store
            .delete("vapor-vm-aaaaaaaa-run-1-1-shared")
            .expect("deleted");
        let claim = next.ask_at(Place::Shared, 20).expect("asks");
        assert!(matches!(
            look(&claim, "vapor-vm-bbbbbbbb-run-1-2-shared"),
            Look::Wait(_)
        ));

        // The process ends with no time to give the place back.
        std::mem::forget(held);
        mac.ends(1);
        assert_eq!(
            look(&claim, "vapor-vm-bbbbbbbb-run-1-2-shared"),
            Look::Cloned
        );

        // A new process with the pid of an old one is not the old one.
        let list = read_list(&mac.files().list).expect("the list parses");
        assert!(list.entries.iter().all(|entry| entry.owner.pid == 2));
        mac.running
            .born
            .borrow_mut()
            .insert(1, "a later start".to_string());
        let list = List {
            entries: vec![Entry {
                owner: Owner {
                    pid: 1,
                    born: "start of 1".to_string(),
                    checkout: "/work/a".to_string(),
                },
                place: Place::Fresh,
                asked: 5,
                holds: true,
                guest: None,
            }],
        };
        let mut gone = list.clone();
        drop_the_gone(&mut gone, &[], &next.alive(&list));
        assert!(gone.entries.is_empty());
    }

    #[test]
    fn a_guest_that_outlives_its_harness_holds_its_place_until_it_stops() {
        let mac = Mac::new();
        let (manual, run) = (mac.process(1, "/work/a"), mac.process(2, "/work/b"));
        let claim = manual.ask_at(Place::Fresh, 10).expect("asks");
        assert_eq!(look(&claim, "vapor-vm-aaaaaaaa-manual2-1-1"), Look::Cloned);
        mac.store.set("vapor-vm-aaaaaaaa-manual2-1-1", "running");

        // While the harness of the manual guest installs the build, a
        // wait behind it has no limit. Then the harness ends and the
        // guest stays.
        let wants = run.ask_at(Place::Fresh, 20).expect("asks");
        assert_eq!(
            waits(&look(&wants, "vapor-vm-bbbbbbbb-run-1-2-v01")).ends,
            Ends::Alone
        );
        claim.leave_guest();
        mac.ends(1);

        let waiting = look(&wants, "vapor-vm-bbbbbbbb-run-1-2-v01");
        let blocker = waits(&waiting);
        assert_eq!(blocker.ends, Ends::WithHelp, "nobody ends a manual guest");
        assert!(blocker.text.contains("vapor-vm-aaaaaaaa-manual2-1-1"));
        assert!(blocker.text.contains("the checkout `/work/a`"));
        assert!(blocker.text.contains("--guest-stop"));

        // A person closes its window: the guest stops and holds nothing.
        mac.store.set("vapor-vm-aaaaaaaa-manual2-1-1", "stopped");
        assert_eq!(look(&wants, "vapor-vm-bbbbbbbb-run-1-2-v01"), Look::Cloned);
    }

    #[test]
    fn a_guest_of_a_harness_that_writes_no_list_holds_its_place() {
        let mac = Mac::new();
        // An older harness in another checkout started this guest. It
        // is in Tart's store and in no list.
        mac.store.add("vapor-vm-01d01d00-run-1-9-shared", "running");
        let run = mac.process(2, "/work/b");

        let shared = run.ask_at(Place::Shared, 10).expect("asks");
        let waiting = look(&shared, "vapor-vm-bbbbbbbb-run-1-2-shared");
        let blocker = waits(&waiting);
        assert_eq!(blocker.ends, Ends::WithHelp);
        assert!(blocker.text.contains("vapor-vm-01d01d00-run-1-9-shared"));
        assert!(blocker.text.contains("the tag `01d01d00`"));

        // The other place is free, and the wait for the first one does
        // not keep this process from it.
        let fresh = run.ask_at(Place::Fresh, 10).expect("asks");
        assert_eq!(look(&fresh, "vapor-vm-bbbbbbbb-run-1-2-v01"), Look::Cloned);
    }

    #[test]
    fn a_process_that_waits_holds_no_lock() {
        let mac = Mac::new();
        mac.store.add("vapor-vm-aaaaaaaa-manual-1-1", "running");
        let run = mac.process(2, "/work/b");
        let claim = run.ask_at(Place::Shared, 10).expect("asks");
        assert!(matches!(
            look(&claim, "vapor-vm-bbbbbbbb-run-1-2-shared"),
            Look::Wait(_)
        ));

        // Another process gets the lock at once, while the first waits.
        let lock = File::options()
            .write(true)
            .open(mac.files().lock)
            .expect("the lock file exists");
        lock.try_lock().expect("the lock is free during a wait");
        drop(lock);
        assert_eq!(
            fs::read(mac.files().lock).expect("the lock file reads"),
            b"",
            "the lock file stays empty"
        );
    }

    #[test]
    fn a_wait_behind_a_run_ends_when_nothing_is_left_to_do() {
        let mac = Mac::new();
        let (a, b) = (mac.process(1, "/work/a"), mac.process(2, "/work/b"));
        let holder = a.ask_at(Place::Shared, 10).expect("asks");
        holder
            .hold("vapor-vm-aaaaaaaa-run-1-1-shared")
            .expect("the place is free");

        // A run ends on its own, so nothing else ends this wait.
        let claim = b.ask_at(Place::Shared, 20).expect("asks");
        let waiting = look(&claim, "vapor-vm-bbbbbbbb-run-1-2-shared");
        assert_eq!(waits(&waiting).ends, Ends::Alone);
        assert!(claim.is_wanted());

        // A wait that does not ask goes on until the other run ends, and then
        // it gets the place: a red test, and none that hangs.
        mac.running.last_looks.set(Some((1, 3)));
        let claim = claim.while_wanted(&|| false);
        assert!(!claim.is_wanted());
        let failure = claim
            .hold("vapor-vm-bbbbbbbb-run-1-2-shared")
            .expect_err("nothing is left");
        assert!(is_no_place(&failure), "{failure}");
        assert!(failure.message.contains("nothing is left"), "{failure}");
    }

    #[test]
    fn the_lock_is_free_at_once_also_when_a_copy_of_its_file_is_open() {
        let mac = Mac::new();
        let run = mac.process(1, "/work/a");
        let locked = run.lock().expect("takes the lock");
        // As a program has it that another thread starts now.
        let copy = locked.lock.try_clone().expect("the file has a copy");
        drop(locked);
        File::options()
            .write(true)
            .open(mac.files().lock)
            .expect("the lock file exists")
            .try_lock()
            .expect("the lock is free");
        drop(copy);
    }

    #[test]
    fn a_guest_starts_under_the_lock_so_one_starts_at_a_time() {
        let mac = Mac::new();
        let run = mac.process(1, "/work/a");
        let claim = run.ask_at(Place::Shared, 10).expect("asks");
        let another = || {
            File::options()
                .write(true)
                .open(mac.files().lock)
                .expect("the lock file exists")
        };

        let started = claim.start(SOURCE, "vapor-vm-aaaaaaaa-run-1-1-shared", || {
            // The clone is there, and no other process can look or
            // start a guest of its own until this one is up.
            assert_eq!(mac.store.names(), ["vapor-vm-aaaaaaaa-run-1-1-shared"]);
            assert!(matches!(
                another().try_lock(),
                Err(TryLockError::WouldBlock)
            ));
            Ok("up")
        });
        assert_eq!(started.expect("the guest starts"), "up");
        another()
            .try_lock()
            .expect("the lock is free after the start");
    }

    #[test]
    fn the_limit_of_two_macos_guests_counts_a_vm_of_someone_else() {
        let mac = Mac::new();
        // A person runs a macOS VM of their own.
        mac.store.add("my-own-vm", "running");
        let run = mac.process(1, "/work/a");
        let shared = run.ask_at(Place::Shared, 10).expect("asks");
        let fresh = run.ask_at(Place::Fresh, 10).expect("asks");

        // One place is left. The first guest of the run takes it, and
        // the second waits, although its own place is free and the
        // first guest does not run yet.
        assert_eq!(
            look(&shared, "vapor-vm-aaaaaaaa-run-1-1-shared"),
            Look::Cloned
        );
        let waiting = look(&fresh, "vapor-vm-aaaaaaaa-run-1-1-v01");
        let blocker = waits(&waiting);
        assert!(
            blocker
                .text
                .contains("`my-own-vm`, which is not a guest of the tier")
        );
        assert_eq!(blocker.ends, Ends::WithHelp);

        // A Linux VM does not count.
        mac.store.linux.borrow_mut().push("my-own-vm".to_string());
        assert_eq!(look(&fresh, "vapor-vm-aaaaaaaa-run-1-1-v01"), Look::Cloned);
    }

    #[test]
    fn two_runs_that_each_hold_a_place_do_not_keep_the_last_room_for_each_other() {
        let mac = Mac::new();
        // A macOS VM of someone else runs, so one more guest can start.
        mac.store.add("my-own-vm", "running");
        let (first, second) = (mac.process(1, "/work/a"), mac.process(2, "/work/b"));
        // Each run holds its place and has no guest at this moment: one
        // is between two fresh guests, the other starts its guest again.
        let fresh = first.ask_at(Place::Fresh, 10).expect("asks");
        mac.store.linux.borrow_mut().push("my-own-vm".to_string());
        assert_eq!(look(&fresh, "vapor-vm-aaaaaaaa-run-1-1-v01"), Look::Cloned);
        let shared = second.ask_at(Place::Shared, 20).expect("asks");
        assert_eq!(
            look(&shared, "vapor-vm-bbbbbbbb-run-1-2-shared"),
            Look::Cloned
        );
        for guest in mac.store.names() {
            if guest != "my-own-vm" {
                mac.store.delete(&guest).expect("deleted");
            }
        }
        mac.store.linux.borrow_mut().clear();

        // The run that asked later waits for the one that asked first,
        // and that one goes: the room is not lost to both.
        let waiting = look(&shared, "vapor-vm-bbbbbbbb-run-1-2-shared");
        assert!(waits(&waiting).text.contains("starts now"));
        assert_eq!(look(&fresh, "vapor-vm-aaaaaaaa-run-1-1-v02"), Look::Cloned);
    }

    #[test]
    fn a_wait_that_ended_with_no_place_is_told_from_a_start_that_failed() {
        let mac = Mac::new();
        mac.store.add("vapor-vm-aaaaaaaa-manual2-1-1", "running");
        // This run does not wait behind a guest that no run owns.
        let run = mac.process_that_waits(2, "/work/b", Duration::ZERO);

        let fresh = run.ask_at(Place::Fresh, 10).expect("asks");
        let failure = fresh
            .start(SOURCE, "vapor-vm-bbbbbbbb-run-1-2-v01", || Ok(()))
            .expect_err("no place");
        assert!(is_no_place(&failure), "{failure}");
        assert!(failure.message.contains("vapor-vm-aaaaaaaa-manual2-1-1"));

        // A guest that had its place and did not come up is another
        // failure: the next guest of the run gets its try.
        let shared = run.ask_at(Place::Shared, 10).expect("asks");
        let failure = shared
            .start(
                SOURCE,
                "vapor-vm-bbbbbbbb-run-1-2-shared",
                || -> Result<(), Failure> {
                    Err(Failure::new("tart stopped before the guest came up"))
                },
            )
            .expect_err("the start fails");
        assert!(!is_no_place(&failure));
    }

    #[test]
    fn a_damaged_list_counts_as_empty_and_the_store_decides() {
        let mac = Mac::new();
        mac.store.add("vapor-vm-aaaaaaaa-manual-1-1", "running");
        fs::write(mac.files().list, "{ half a li").expect("the damage is written");
        let run = mac.process(2, "/work/b");

        let shared = run.ask_at(Place::Shared, 10).expect("asks");
        assert!(matches!(
            look(&shared, "vapor-vm-bbbbbbbb-run-1-2-shared"),
            Look::Wait(_)
        ));
        let fresh = run.ask_at(Place::Fresh, 10).expect("asks");
        assert_eq!(look(&fresh, "vapor-vm-bbbbbbbb-run-1-2-v01"), Look::Cloned);

        // The list is whole again, and it has the process that looked.
        let list = read_list(&mac.files().list).expect("the list parses");
        assert_eq!(list.entries.len(), 2);
    }

    #[test]
    fn a_store_that_does_not_list_gives_no_place_and_no_failure() {
        let mac = Mac::new();
        let run = mac.process(1, "/work/a");
        let claim = run.ask_at(Place::Shared, 10).expect("asks");

        // One look fails. Nothing is cloned, and the wait has
        // its limit.
        *mac.store.blind.borrow_mut() = true;
        let waiting = look(&claim, "vapor-vm-aaaaaaaa-run-1-1-shared");
        assert_eq!(waits(&waiting).ends, Ends::WithHelp);
        *mac.store.blind.borrow_mut() = false;
        assert!(mac.store.names().is_empty());

        // The next look sees the store again.
        assert_eq!(
            look(&claim, "vapor-vm-aaaaaaaa-run-1-1-shared"),
            Look::Cloned
        );
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_reads_the_list() {
        use std::os::unix::fs::PermissionsExt;

        let mac = Mac::new();
        let run = mac.process(1, "/work/a");
        let _claim = run.ask_at(Place::Shared, 10).expect("asks");
        let mode = fs::metadata(mac.files().list)
            .expect("the list exists")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    const OWN: &str = "vapor-vm-aaaaaaaa-";
    const PREPARED: &str = "vapor-vm-prepared-";

    fn prepared(mac: &Mac) {
        mac.store
            .add("vapor-vm-prepared-000000000000-shared", "suspended");
        mac.store
            .add("vapor-vm-prepared-000000000000-fresh", "suspended");
    }

    #[test]
    fn a_clean_keeps_the_prepared_guests_for_a_guest_of_another_checkout_that_does_not_run() {
        let mac = Mac::new();
        prepared(&mac);
        mac.store.add("vapor-vm-aaaaaaaa-manual-1-1", "running");
        mac.store.add("vapor-vm-bbbbbbbb-run-1-2-v02", "stopped");
        mac.store.add("my-own-vm", "running");
        let cleaner = mac.process(1, "/work/a");

        let cleaned = cleaner.clean(OWN, PREPARED).expect("the clean");
        assert_eq!(cleaned.deleted, 1, "only the guest of this checkout");
        assert_eq!(cleaned.prepared_kept_for.len(), 1);
        assert!(cleaned.prepared_kept_for[0].contains("vapor-vm-bbbbbbbb-run-1-2-v02"));
        assert_eq!(
            mac.store.names(),
            [
                "vapor-vm-prepared-000000000000-shared",
                "vapor-vm-prepared-000000000000-fresh",
                "vapor-vm-bbbbbbbb-run-1-2-v02",
                "my-own-vm"
            ]
        );
    }

    #[test]
    fn a_clean_keeps_the_prepared_guests_for_a_run_that_has_no_guest_now() {
        let mac = Mac::new();
        prepared(&mac);
        let (run, cleaner) = (mac.process(2, "/work/b"), mac.process(1, "/work/a"));
        // The run of another checkout is between two scenarios: its
        // last guest is deleted, and it clones the next one in a moment.
        let held = run.ask_at(Place::Fresh, 10).expect("asks");
        assert_eq!(look(&held, "vapor-vm-bbbbbbbb-run-1-2-v01"), Look::Cloned);
        mac.store
            .delete("vapor-vm-bbbbbbbb-run-1-2-v01")
            .expect("deleted");

        let cleaned = cleaner.clean(OWN, PREPARED).expect("the clean");
        assert_eq!(cleaned.deleted, 0);
        assert_eq!(
            cleaned.prepared_kept_for,
            ["a run of the checkout `/work/b`"]
        );
        assert_eq!(look(&held, "vapor-vm-bbbbbbbb-run-1-2-v02"), Look::Cloned);

        // The same holds for a run that only waits for a place.
        mac.store
            .delete("vapor-vm-bbbbbbbb-run-1-2-v02")
            .expect("deleted");
        drop(held);
        let _waits = run.ask_at(Place::Shared, 20).expect("asks");
        let cleaned = cleaner.clean(OWN, PREPARED).expect("the clean");
        assert_eq!(
            cleaned.prepared_kept_for,
            ["a run of the checkout `/work/b`"]
        );
    }

    #[test]
    fn a_clean_deletes_the_prepared_guests_when_no_other_checkout_needs_them() {
        let mac = Mac::new();
        prepared(&mac);
        mac.store.add("vapor-vm-aaaaaaaa-run-1-1-shared", "running");
        let (gone, cleaner) = (mac.process(2, "/work/b"), mac.process(1, "/work/a"));
        // A run of another checkout was killed while it waited. It is
        // in the list, and it no longer runs.
        std::mem::forget(gone.ask_at(Place::Fresh, 10).expect("asks"));
        mac.ends(2);
        // A second process of this checkout waits. A clean is for the
        // whole checkout, so it keeps nothing for it.
        let same = mac.process(3, "/work/a");
        let _waits = same.ask_at(Place::Shared, 20).expect("asks");

        let cleaned = cleaner.clean(OWN, PREPARED).expect("the clean");
        assert_eq!(cleaned.deleted, 3);
        assert!(cleaned.prepared_kept_for.is_empty());
        assert!(mac.store.names().is_empty());
    }

    #[test]
    fn a_wait_behind_a_run_has_no_limit_and_a_wait_behind_a_lone_guest_ends() {
        let start = Instant::now();
        let after = |seconds: u64| start + Duration::from_secs(seconds);
        let mut patience = Patience::new(Duration::from_secs(600));

        // Behind a run: an hour, and the wait goes on.
        assert!(!patience.is_over(true, after(0)));
        assert!(!patience.is_over(true, after(3600)));
        // The run ends, and a manual guest has the place. The limit
        // counts from here.
        assert!(!patience.is_over(false, after(3600)));
        assert!(!patience.is_over(false, after(4199)));
        assert!(patience.is_over(false, after(4200)));

        // A run in between starts the count again.
        let mut patience = Patience::new(Duration::from_secs(600));
        assert!(!patience.is_over(false, after(0)));
        assert!(!patience.is_over(true, after(500)));
        assert!(!patience.is_over(false, after(900)));
        assert!(!patience.is_over(false, after(1499)));
        assert!(patience.is_over(false, after(1500)));
    }

    #[test]
    fn ps_output_gives_one_start_time_for_each_process() {
        let born = parse_ps("  412 Sun Nov 29 10:12:13 2026\n51234 Sat Nov 28 08:00:01 2026\n\n");
        assert_eq!(born.len(), 2);
        assert_eq!(born[&412], "Sun Nov 29 10:12:13 2026");
        assert_eq!(born[&51234], "Sat Nov 28 08:00:01 2026");
    }

    #[test]
    fn without_an_answer_about_processes_nobody_is_dropped() {
        struct Unknown;
        impl Processes for Unknown {
            fn born(&self, pids: &[u32]) -> Option<BTreeMap<u32, String>> {
                // The first call is the one that names this process.
                (pids == [7]).then(|| BTreeMap::from([(7, "start of 7".to_string())]))
            }
        }
        let mac = Mac::new();
        let other = mac.process(1, "/work/a");
        std::mem::forget(other.ask_at(Place::Shared, 10).expect("asks"));
        mac.ends(1);

        let blind = Places::new(
            &mac.store,
            Unknown,
            mac.files(),
            Path::new("/work/b"),
            7,
            DEFAULT_WAIT,
        )
        .expect("the process is listed");
        let claim = blind.ask_at(Place::Shared, 20).expect("asks");
        let blocker = blind
            .look(claim.place, claim.asked)
            .expect("a look")
            .err()
            .expect("a wait");
        assert!(blocker.text.contains("`/work/a` asked"));
        // Nobody knows that the other process runs, so the wait behind
        // it has a limit.
        assert_eq!(blocker.ends, Ends::WithHelp);
    }
}
