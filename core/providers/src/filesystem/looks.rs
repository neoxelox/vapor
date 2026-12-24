//! What other devices change in a cloud folder on a network share.
//!
//! The system tells nothing about a change that another device makes on a
//! share. So this device looks: a round of looks each half minute, in the
//! changes poll, which runs on a worker. A folder says by its time that an
//! entry came, went, or got another name, and then it is listed and compared
//! with what the engine was told last. A write into a file changes no time of
//! a folder, so each round also lists the next few folders in turn, and looks
//! at each file that changed a short time ago.
//!
//! What a round found goes to the feed as the events of a watcher do, so all
//! that follows stays as it is: a file waits until it stays the same, and the
//! two halves of a new name become one move. It goes there only when every
//! look of the round is over and the root is still the one that was taken. A
//! folder that could not be read says nothing.
//!
//! The memory holds the names, sizes, and times that a folder had when the
//! engine listed it first, and then what each round told. A later listing of
//! the engine is no word that it compared each name, so a difference to it
//! is told by the next round. What this device does itself goes into the
//! memory too. A folder that came is walked by the engine, which compares
//! all that is in it, and it gets into the memory by that walk.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use vapor_platform::fs_watch::WatchEventKind;
use vapor_shared::constants::provider as limits;

use super::FileVersion;
use crate::{RemoteEntry, RemoteEntryKind, RemotePath};

#[cfg(test)]
thread_local! {
    /// How much later than the clock says it is for the rounds.
    pub(super) static LATER: std::cell::Cell<Duration> =
        const { std::cell::Cell::new(Duration::ZERO) };
}

/// The clock of the rounds.
pub(super) fn now() -> Instant {
    #[cfg(test)]
    return Instant::now() + LATER.get();
    #[cfg(not(test))]
    Instant::now()
}

/// How long a folder or a file that changed is looked at in each round.
const BUSY: Duration = Duration::from_secs(limits::SHARE_BUSY_SECONDS);

/// An entry of a folder as the engine was told of it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Entry {
    File(FileVersion),
    Folder,
}

pub(super) type Entries = BTreeMap<Box<str>, Entry>;

/// What a look at all of a folder found.
#[derive(Clone, Debug, Default)]
pub(super) struct Listing {
    pub entries: Entries,
    /// The names that the folder lists and that a look at them does not find.
    /// Each stays as the engine knows it.
    pub in_doubt: BTreeSet<Box<str>>,
}

/// The entries of a listing that the engine gets.
pub(super) fn entries_in(listing: &[RemoteEntry]) -> Entries {
    listing
        .iter()
        .map(|entry| {
            let is = match entry.kind {
                RemoteEntryKind::Directory => Entry::Folder,
                RemoteEntryKind::File => Entry::File(FileVersion {
                    len: entry.size_bytes,
                    modified: Some(entry.modified_at),
                }),
            };
            (split(entry.path.as_str()).1.into(), is)
        })
        .collect()
}

/// The share, as the server has it at the moment of the call.
pub(super) trait Share {
    /// The time of the last change of the folder.
    fn time_of(&self, folder: &RemotePath) -> io::Result<Option<SystemTime>>;
    /// The entries of the folder that can sync.
    fn entries_of(&self, folder: &RemotePath) -> io::Result<Listing>;
    /// What is at `path`, or `None` when nothing is.
    fn entry_at(&self, path: &RemotePath) -> io::Result<Option<Entry>>;
    /// Whether what the looks read is of the root that was taken.
    fn is_still_the_root(&self) -> bool;
}

/// A change that a round found, as a watcher would report it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct News {
    pub path: RemotePath,
    pub kind: WatchEventKind,
    /// A folder is there now that was not: the engine has to walk it.
    pub came_with_content: bool,
}

#[derive(Default)]
pub(super) struct Looks {
    memory: Mutex<Memory>,
    /// Only a poll takes this lock, and it holds it while it looks.
    round: Mutex<Round>,
}

#[derive(Default)]
struct Memory {
    /// The root that the paths are under: its path and its identity.
    root: String,
    folders: BTreeMap<String, Folder>,
    /// The files that changed a short time ago, and until when each round
    /// looks at them.
    recent: BTreeMap<String, Instant>,
    slow: bool,
}

#[derive(Default)]
struct Folder {
    /// The time of the folder right before it was listed. `None` when it was
    /// never listed: the next look lists it.
    time: Option<SystemTime>,
    entries: Entries,
    /// Counts the changes that this device made in the folder.
    edition: u64,
    /// The names that this device changed, with the count of that change. A
    /// listing that began before it is out of date for the name.
    own: BTreeMap<Box<str>, u64>,
    busy_until: Option<Instant>,
    /// The time changed at the last look. A server can keep whole seconds
    /// only, and then a change right after that listing does not show.
    list_again: bool,
}

#[derive(Default)]
struct Round {
    /// The root that the round is of.
    root: String,
    steps: VecDeque<Step>,
    /// The folders that a step lists in this round.
    listed: BTreeSet<String>,
    found: Vec<Found>,
    next_at: Option<Instant>,
    /// What the listings in turn took above their share. The next ones wait
    /// until it is worked off, so one large folder does not come each time.
    /// It is never more than one folder costs.
    debt: usize,
    /// Where the last round stopped, for the looks and for the listings.
    looked_up_to: String,
    listed_up_to: String,
}

enum Step {
    Look(String),
    List(String),
    File(String),
}

enum Found {
    Listed {
        folder: String,
        edition: u64,
        time: Option<SystemTime>,
        listing: Listing,
    },
    File {
        path: String,
        entry: Entry,
    },
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn child_of(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_string()
    } else {
        format!("{folder}/{name}")
    }
}

/// The folder of `path`, and its name there.
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn remote(path: &str) -> io::Result<RemotePath> {
    if path.is_empty() {
        return Ok(RemotePath::root());
    }
    RemotePath::new(path).map_err(io::Error::other)
}

impl Memory {
    /// Forgets the folder `path` and each one below it.
    fn forget(&mut self, path: &str) {
        self.folders.remove(path);
        let below = format!("{path}/");
        let under: Vec<String> = self
            .folders
            .range(below.clone()..)
            .take_while(|(folder, _)| folder.starts_with(&below))
            .map(|(folder, _)| folder.clone())
            .collect();
        for folder in under {
            self.folders.remove(&folder);
        }
    }
}

impl Looks {
    /// The next rounds are for a device under load: they come less often.
    pub(super) fn set_slow(&self, slow: bool) {
        lock(&self.memory).slow = slow;
    }

    /// What follows is about `root`. The memory of another root goes, and so
    /// does the round that looks at it.
    pub(super) fn of_root(&self, root: String) {
        let mut memory = lock(&self.memory);
        if memory.root != root {
            *memory = Memory {
                root,
                slow: memory.slow,
                ..Memory::default()
            };
        }
    }

    /// The engine listed `folder`, which holds `entries`. `time` is the one
    /// of the folder right before that.
    pub(super) fn note_listed(
        &self,
        folder: &RemotePath,
        time: Option<SystemTime>,
        entries: Entries,
    ) {
        let mut memory = lock(&self.memory);
        match memory.folders.get_mut(folder.as_str()) {
            // This device made something in it before the engine listed it.
            Some(known) if known.time.is_none() => {
                for (name, entry) in entries {
                    if !known.own.contains_key(&name) {
                        known.entries.insert(name, entry);
                    }
                }
                known.time = time;
            }
            Some(known) if known.entries == entries => {}
            Some(known) => known.list_again = true,
            None => {
                let known = Folder {
                    time,
                    entries,
                    ..Folder::default()
                };
                memory.folders.insert(folder.as_str().to_string(), known);
            }
        }
    }

    /// This device put `entry` at `path`, or removed what was there. The
    /// folders on the way to it can be new.
    pub(super) fn note_own(&self, path: &RemotePath, entry: Option<Entry>) {
        let mut memory = lock(&self.memory);
        if memory.folders.is_empty() {
            // No share, or no listing yet.
            return;
        }
        let (folder, name) = split(path.as_str());
        if !memory.folders.contains_key(folder) {
            if entry.is_none() {
                return;
            }
            // Made on the way, from the top. The next round lists each.
            let mut made = Vec::new();
            let mut above = folder;
            while !above.is_empty() && !memory.folders.contains_key(above) {
                made.push(above);
                above = split(above).0;
            }
            for path in made.into_iter().rev() {
                let (parent, name) = split(path);
                if let Some(parent) = memory.folders.get_mut(parent) {
                    parent.edition += 1;
                    parent.own.insert(name.into(), parent.edition);
                    parent.entries.insert(name.into(), Entry::Folder);
                }
                memory.folders.insert(path.to_string(), Folder::default());
            }
        }
        if let Some(folder) = memory.folders.get_mut(folder) {
            folder.edition += 1;
            folder.own.insert(name.into(), folder.edition);
            match entry {
                Some(entry) => folder.entries.insert(name.into(), entry),
                None => folder.entries.remove(name),
            };
        }
        if entry != Some(Entry::Folder) {
            memory.forget(path.as_str());
        }
    }

    /// This device gave the entry at `from` the path `to`.
    pub(super) fn note_own_move(&self, from: &RemotePath, to: &RemotePath) {
        let entry = {
            let memory = lock(&self.memory);
            let (folder, name) = split(from.as_str());
            memory
                .folders
                .get(folder)
                .and_then(|folder| folder.entries.get(name).copied())
        };
        let Some(entry) = entry else {
            return;
        };
        let moved: Vec<(String, Folder)> = if entry == Entry::Folder {
            let mut memory = lock(&self.memory);
            let below = format!("{}/", from.as_str());
            let paths: Vec<String> = memory
                .folders
                .keys()
                .filter(|path| *path == from.as_str() || path.starts_with(&below))
                .cloned()
                .collect();
            paths
                .into_iter()
                .filter_map(|path| {
                    let folder = memory.folders.remove(&path)?;
                    Some((
                        format!("{}{}", to.as_str(), &path[from.as_str().len()..]),
                        folder,
                    ))
                })
                .collect()
        } else {
            Vec::new()
        };
        self.note_own(from, None);
        self.note_own(to, Some(entry));
        let mut memory = lock(&self.memory);
        for (path, folder) in moved {
            memory.folders.insert(path, folder);
        }
    }

    /// The version of the file at `path` that the next round compares with.
    pub(super) fn version_of(&self, path: &RemotePath) -> Option<FileVersion> {
        let (folder, name) = split(path.as_str());
        match lock(&self.memory).folders.get(folder)?.entries.get(name)? {
            Entry::File(version) => Some(*version),
            Entry::Folder => None,
        }
    }

    /// Whether [`Self::go_on`] has something to do at `now`.
    pub(super) fn is_due(&self, now: Instant) -> bool {
        let round = lock(&self.round);
        !round.steps.is_empty() || round.next_at.is_none_or(|at| now >= at)
    }

    /// Goes on with the round, or starts the next one when its time has
    /// come, and gives the news when the round is over. `is_time_over` ends
    /// the part of this call; the next call goes on from there.
    pub(super) fn go_on(
        &self,
        share: &dyn Share,
        now: Instant,
        is_time_over: impl Fn() -> bool,
    ) -> Vec<News> {
        let mut round = lock(&self.round);
        let root = lock(&self.memory).root.clone();
        if round.root != root {
            *round = Round {
                root,
                ..Round::default()
            };
        }
        if round.steps.is_empty() {
            if round.next_at.is_some_and(|at| now < at) {
                return Vec::new();
            }
            self.start(&mut round, now);
        }
        while let Some(step) = round.steps.pop_front() {
            let folder = match &step {
                Step::Look(folder) | Step::List(folder) => folder.clone(),
                Step::File(path) => split(path).0.to_string(),
            };
            // A look that fails says nothing, and the next round comes by.
            if self.take(share, &mut round, step).is_err()
                && let Some(folder) = lock(&self.memory).folders.get_mut(&folder)
            {
                folder.list_again = true;
            }
            if is_time_over() && !round.steps.is_empty() {
                return Vec::new();
            }
        }
        let found = std::mem::take(&mut round.found);
        if found.is_empty() || !share.is_still_the_root() {
            return Vec::new();
        }
        let mut news = Vec::new();
        let mut memory = lock(&self.memory);
        for found in found {
            tell(&mut memory, found, now, &mut news);
        }
        news
    }

    /// Plans the steps of the next round.
    fn start(&self, round: &mut Round, now: Instant) {
        let mut memory = lock(&self.memory);
        let pace = if memory.slow {
            limits::SHARE_LOOKS_SLOW_SECONDS
        } else {
            limits::SHARE_LOOKS_SECONDS
        };
        round.next_at = Some(now + Duration::from_secs(pace));
        round.listed.clear();
        memory.recent.retain(|_, until| now < *until);
        let files = memory.recent.keys().take(limits::SHARE_BUSY_MAX);
        round.steps.extend(files.cloned().map(Step::File));
        if memory.folders.is_empty() {
            return;
        }
        let mut looks: BTreeSet<String> = memory
            .folders
            .iter()
            .filter(|(_, folder)| {
                folder.list_again || folder.busy_until.is_some_and(|until| now < until)
            })
            .map(|(path, _)| path.clone())
            .take(limits::SHARE_BUSY_MAX)
            .collect();
        // From where the last round stopped, and around to there again.
        let in_turn = |after: &str| {
            let after = after.to_string();
            memory
                .folders
                .range((
                    std::ops::Bound::Excluded(after.clone()),
                    std::ops::Bound::Unbounded,
                ))
                .chain(memory.folders.range(..=after))
        };
        for (path, _) in in_turn(&round.looked_up_to) {
            if looks.len() >= limits::SHARE_LOOKS_PER_ROUND {
                break;
            }
            looks.insert(path.clone());
            round.looked_up_to.clone_from(path);
        }
        let mut weight = round.debt;
        for (path, folder) in in_turn(&round.listed_up_to) {
            if weight >= limits::SHARE_LISTED_PER_ROUND || round.listed.contains(path) {
                break;
            }
            weight += weight_of(&folder.entries);
            round.listed.insert(path.clone());
            round.listed_up_to.clone_from(path);
        }
        round.debt = weight.saturating_sub(limits::SHARE_LISTED_PER_ROUND);
        let lists: Vec<Step> = round.listed.iter().cloned().map(Step::List).collect();
        let looks = looks
            .into_iter()
            .filter(|path| !round.listed.contains(path));
        round.steps.extend(looks.map(Step::Look));
        round.steps.extend(lists);
    }

    fn take(&self, share: &dyn Share, round: &mut Round, step: Step) -> io::Result<()> {
        match step {
            Step::File(path) => {
                if let Some(entry) = share.entry_at(&remote(&path)?)? {
                    round.found.push(Found::File { path, entry });
                }
            }
            // This round lists it, or did.
            Step::Look(folder) if round.listed.contains(&folder) => {}
            Step::Look(folder) => {
                let known = lock(&self.memory)
                    .folders
                    .get(&folder)
                    .map(|known| (known.time, known.list_again));
                let Some((known, list_again)) = known else {
                    return Ok(());
                };
                match share.time_of(&remote(&folder)?) {
                    Ok(time) if time == known && time.is_some() && !list_again => {}
                    Ok(_) => self.list(share, round, folder)?,
                    // The folder above says what became of it.
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        let above = split(&folder).0.to_string();
                        if !folder.is_empty() && round.listed.insert(above.clone()) {
                            round.steps.push_back(Step::List(above));
                        }
                    }
                    Err(error) => return Err(error),
                }
            }
            Step::List(folder) => self.list(share, round, folder)?,
        }
        Ok(())
    }

    fn list(&self, share: &dyn Share, round: &mut Round, folder: String) -> io::Result<()> {
        let path = remote(&folder)?;
        round.listed.insert(folder.clone());
        let known = lock(&self.memory)
            .folders
            .get(&folder)
            .map(|known| (known.edition, known.entries.clone()));
        let Some((edition, known)) = known else {
            return Ok(());
        };
        // The time first: a change in between is found again.
        let time = share.time_of(&path)?;
        let mut listing = share.entries_of(&path)?;
        for (name, entry) in &known {
            if listing.entries.contains_key(name) {
                continue;
            }
            // A name is gone when the listing and a look at it agree. A
            // client can have an old answer for one of the two.
            let is_there = listing.in_doubt.contains(name) || {
                let path = remote(&child_of(&folder, name))?;
                match share.entry_at(&path) {
                    Err(error) if error.kind() == io::ErrorKind::PermissionDenied => true,
                    entry => entry?.is_some(),
                }
            };
            if is_there {
                listing.entries.insert(name.clone(), *entry);
            }
        }
        round.found.push(Found::Listed {
            folder,
            edition,
            time,
            listing,
        });
        Ok(())
    }
}

/// What a listing costs, counted in files. A folder costs as much as some.
fn weight_of(entries: &Entries) -> usize {
    limits::SHARE_FOLDER_WEIGHT + entries.len()
}

/// Puts what a look found into the memory, and what is new in it to `news`.
fn tell(memory: &mut Memory, found: Found, now: Instant, news: &mut Vec<News>) {
    let mut say = |path: &str, kind: WatchEventKind, came_with_content: bool| {
        if let Ok(path) = remote(path) {
            news.push(News {
                path,
                kind,
                came_with_content,
            });
        }
    };
    let (folder, edition, time, listed) = match found {
        Found::File { path, entry } => {
            let (folder, name) = split(&path);
            // One that went is found by the folder, with what came for it.
            if let Some(known) = memory
                .folders
                .get_mut(folder)
                .and_then(|folder| folder.entries.get_mut(name))
                && *known != entry
            {
                *known = entry;
                memory.recent.insert(path.clone(), now + BUSY);
                say(&path, WatchEventKind::Modified, false);
            }
            return;
        }
        Found::Listed {
            folder,
            edition,
            time,
            listing,
        } => (folder, edition, time, listing),
    };
    let Some(known) = memory.folders.get_mut(&folder) else {
        return;
    };
    let time_changed = known.time != time;
    if time_changed {
        known.busy_until = Some(now + BUSY);
    }
    known.time = time;
    // A change of this device after the listing began stands, and the next
    // round lists the folder again.
    known.own.retain(|_, changed| *changed > edition);
    let is_busy = known.busy_until.is_some_and(|until| now < until);
    known.list_again = time_changed
        || !known.own.is_empty()
        // Not for as long as a program holds a file that was removed.
        || (is_busy && !listed.in_doubt.is_empty());
    let listed = listed.entries;
    let mut changed = Vec::new();
    let mut gone = Vec::new();
    for (name, entry) in &listed {
        let before = known.entries.get(name).copied();
        if known.own.contains_key(name) || before == Some(*entry) {
            continue;
        }
        let path = child_of(&folder, name);
        match (before, entry) {
            (Some(Entry::File(_)), Entry::File(_)) => {
                say(&path, WatchEventKind::Modified, false);
                changed.push(path);
            }
            (_, Entry::File(_)) => {
                say(&path, WatchEventKind::Created, false);
                changed.push(path.clone());
                gone.push(path);
            }
            (_, Entry::Folder) => say(&path, WatchEventKind::Created, true),
        }
        known.entries.insert(name.clone(), *entry);
    }
    let left: Vec<Box<str>> = known
        .entries
        .keys()
        .filter(|name| !listed.contains_key(*name) && !known.own.contains_key(*name))
        .cloned()
        .collect();
    for name in left {
        known.entries.remove(&name);
        let path = child_of(&folder, &name);
        say(&path, WatchEventKind::Removed, false);
        gone.push(path);
    }
    for path in gone {
        memory.forget(&path);
    }
    for path in changed {
        memory.recent.insert(path, now + BUSY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// A share whose clock is the count of its changes.
    #[derive(Default)]
    struct Disk {
        folders: RefCell<BTreeMap<String, (u64, Entries)>>,
        changes: Cell<u64>,
        /// Folders that give an error.
        locked: RefCell<BTreeSet<String>>,
        /// Paths that a look still sees after they went.
        old_answers: RefCell<BTreeSet<String>>,
        /// Paths that their folder lists and that no look finds.
        in_doubt: RefCell<BTreeSet<String>>,
        is_another_root: Cell<bool>,
        listings: Cell<usize>,
        questions: Cell<usize>,
        looks: Cell<usize>,
    }

    fn at(count: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(count)
    }

    fn file(len: u64) -> Entry {
        Entry::File(FileVersion {
            len,
            modified: Some(at(len)),
        })
    }

    impl Disk {
        fn with(folders: &[&str]) -> Self {
            let disk = Self::default();
            disk.folders
                .borrow_mut()
                .insert(String::new(), (0, Entries::new()));
            for folder in folders {
                disk.make(folder);
            }
            disk
        }

        fn change(&self, path: &str, entry: Option<Entry>) {
            let (folder, name) = split(path);
            self.changes.set(self.changes.get() + 1);
            let mut folders = self.folders.borrow_mut();
            let (time, entries) = folders.get_mut(folder).expect("the folder");
            *time = self.changes.get();
            match entry {
                Some(entry) => entries.insert(name.into(), entry),
                None => entries.remove(name),
            };
        }

        fn make(&self, folder: &str) {
            self.change(folder, Some(Entry::Folder));
            let made = (self.changes.get(), Entries::new());
            self.folders.borrow_mut().insert(folder.to_string(), made);
        }

        fn write(&self, path: &str, len: u64) {
            self.change(path, Some(file(len)));
        }

        /// A write into the file, which leaves the time of its folder.
        fn write_into(&self, path: &str, len: u64) {
            let (folder, name) = split(path);
            let mut folders = self.folders.borrow_mut();
            let (_, entries) = folders.get_mut(folder).expect("the folder");
            entries.insert(name.into(), file(len));
        }

        fn remove_folder(&self, folder: &str) {
            self.change(folder, None);
            let below = format!("{folder}/");
            self.folders
                .borrow_mut()
                .retain(|path, _| path != folder && !path.starts_with(&below));
        }

        /// The engine lists the folder `top` and each one below it.
        fn list_under(&self, looks: &Looks, top: &str) {
            let below = format!("{top}/");
            for (path, (time, entries)) in &*self.folders.borrow() {
                if top.is_empty() || path == top || path.starts_with(&below) {
                    let folder = remote(path).expect("path");
                    looks.note_listed(&folder, Some(at(*time)), entries.clone());
                }
            }
        }
    }

    impl Share for Disk {
        fn time_of(&self, folder: &RemotePath) -> io::Result<Option<SystemTime>> {
            self.looks.set(self.looks.get() + 1);
            let folders = self.folders.borrow();
            let (time, _) = folders
                .get(folder.as_str())
                .ok_or(io::ErrorKind::NotFound)?;
            Ok(Some(at(*time)))
        }

        fn entries_of(&self, folder: &RemotePath) -> io::Result<Listing> {
            self.listings.set(self.listings.get() + 1);
            if self.locked.borrow().contains(folder.as_str()) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let folders = self.folders.borrow();
            let (_, entries) = folders
                .get(folder.as_str())
                .ok_or(io::ErrorKind::NotFound)?;
            let mut listing = Listing {
                entries: entries.clone(),
                ..Listing::default()
            };
            for path in &*self.in_doubt.borrow() {
                let (of, name) = split(path);
                if of == folder.as_str() {
                    listing.entries.remove(name);
                    listing.in_doubt.insert(name.into());
                }
            }
            Ok(listing)
        }

        fn entry_at(&self, path: &RemotePath) -> io::Result<Option<Entry>> {
            self.questions.set(self.questions.get() + 1);
            if self.old_answers.borrow().contains(path.as_str()) {
                return Ok(Some(file(1)));
            }
            if self.in_doubt.borrow().contains(path.as_str()) {
                return Ok(None);
            }
            let (folder, name) = split(path.as_str());
            let folders = self.folders.borrow();
            Ok(folders
                .get(folder)
                .and_then(|(_, entries)| entries.get(name).copied()))
        }

        fn is_still_the_root(&self) -> bool {
            !self.is_another_root.get()
        }
    }

    /// Rounds at the pace of the looks, on a clock of their own.
    struct Rounds {
        looks: Looks,
        now: Cell<Instant>,
    }

    impl Rounds {
        fn of(disk: &Disk) -> Self {
            let looks = Looks::default();
            disk.list_under(&looks, "");
            Self {
                looks,
                now: Cell::new(Instant::now()),
            }
        }

        fn later(&self, seconds: u64) {
            self.now.set(self.now.get() + Duration::from_secs(seconds));
        }

        fn next(&self, disk: &Disk) -> Vec<(String, WatchEventKind)> {
            self.later(limits::SHARE_LOOKS_SECONDS);
            self.look(disk)
        }

        /// The engine walks each folder that came, as the news asks it to.
        fn look(&self, disk: &Disk) -> Vec<(String, WatchEventKind)> {
            let news = self.looks.go_on(disk, self.now.get(), || false);
            for came in news.iter().filter(|news| news.came_with_content) {
                disk.list_under(&self.looks, came.path.as_str());
            }
            news.into_iter()
                .map(|news| (news.path.as_str().to_string(), news.kind))
                .collect()
        }
    }

    fn news(all: &[(&str, WatchEventKind)]) -> Vec<(String, WatchEventKind)> {
        all.iter()
            .map(|(path, kind)| (path.to_string(), *kind))
            .collect()
    }

    use WatchEventKind::{Created, Modified, Removed};

    #[test]
    fn a_round_finds_what_another_device_did_and_says_it_one_time() {
        let disk = Disk::with(&["docs", "docs/deep", "old"]);
        disk.write("docs/a.txt", 1);
        disk.write("docs/b.txt", 1);
        disk.write("old/in.txt", 1);
        let rounds = Rounds::of(&disk);
        assert_eq!(rounds.next(&disk), []);

        disk.write("docs/a.txt", 2);
        disk.change("docs/b.txt", None);
        disk.write("docs/c.txt", 1);
        disk.make("new");
        disk.write("new/x.txt", 1);
        disk.remove_folder("old");
        let mut found = rounds.next(&disk);
        found.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            found,
            news(&[
                ("docs/a.txt", Modified),
                ("docs/b.txt", Removed),
                ("docs/c.txt", Created),
                // The engine walks a folder that came.
                ("new", Created),
                ("old", Removed),
            ])
        );
        assert_eq!(rounds.next(&disk), []);

        disk.write("new/x.txt", 2);
        assert_eq!(rounds.next(&disk), news(&[("new/x.txt", Modified)]));
    }

    /// The folder says nothing about a write into a file. The listings in
    /// turn find it, and from then on each round looks at the file.
    #[test]
    fn a_write_into_a_file_is_found_in_turn_and_then_in_each_round() {
        let folders: Vec<String> = (0..300).map(|n| format!("f{n:03}")).collect();
        let disk = Disk::with(&folders.iter().map(String::as_str).collect::<Vec<_>>());
        disk.write("f250/a.txt", 1);
        let rounds = Rounds::of(&disk);
        disk.write_into("f250/a.txt", 2);
        let per_round = limits::SHARE_LISTED_PER_ROUND / limits::SHARE_FOLDER_WEIGHT;
        let most = 301_usize.div_ceil(per_round);
        let taken = (1..=most).find(|_| !rounds.next(&disk).is_empty());
        assert!(
            taken.is_some_and(|rounds| rounds > 1),
            "{taken:?} of {most}"
        );
        disk.write_into("f250/a.txt", 3);
        assert_eq!(rounds.next(&disk), news(&[("f250/a.txt", Modified)]));
    }

    #[test]
    fn what_this_device_does_is_no_news() {
        let disk = Disk::with(&["docs", "docs/deep"]);
        disk.write("docs/deep/gone.txt", 1);
        let rounds = Rounds::of(&disk);
        let path = |path: &str| remote(path).expect("path");
        for n in 1..=10 {
            let name = format!("docs/{n}.txt");
            disk.write(&name, n);
            rounds.looks.note_own(&path(&name), Some(file(n)));
        }
        disk.make("made");
        disk.make("made/here");
        disk.write("made/here/a.txt", 4);
        rounds
            .looks
            .note_own(&path("made/here/a.txt"), Some(file(4)));
        disk.change("docs/deep/gone.txt", None);
        rounds.looks.note_own(&path("docs/deep/gone.txt"), None);
        assert_eq!(rounds.next(&disk), []);

        // A folder with all that is in it gets another name.
        disk.change("docs", None);
        disk.change("papers", Some(Entry::Folder));
        for (from, to) in [("docs", "papers"), ("docs/deep", "papers/deep")] {
            let moved = disk.folders.borrow_mut().remove(from).expect("folder");
            disk.folders.borrow_mut().insert(to.to_string(), moved);
        }
        rounds.looks.note_own_move(&path("docs"), &path("papers"));
        assert_eq!(rounds.next(&disk), []);
        disk.write("papers/deep/theirs.txt", 1);
        assert_eq!(
            rounds.next(&disk),
            news(&[("papers/deep/theirs.txt", Created)])
        );
    }

    #[test]
    fn a_round_comes_at_its_time_and_later_under_load() {
        let disk = Disk::with(&["docs"]);
        let rounds = Rounds::of(&disk);
        rounds.next(&disk);
        disk.write("docs/a.txt", 1);
        rounds.later(limits::SHARE_LOOKS_SECONDS - 1);
        assert_eq!(rounds.look(&disk), []);
        rounds.looks.set_slow(true);
        rounds.later(1);
        assert_eq!(rounds.look(&disk).len(), 1, "its time was set before");
        disk.write("docs/b.txt", 1);
        assert_eq!(rounds.next(&disk), []);
        rounds.later(limits::SHARE_LOOKS_SLOW_SECONDS - limits::SHARE_LOOKS_SECONDS);
        assert_eq!(rounds.look(&disk), news(&[("docs/b.txt", Created)]));
    }

    /// Nothing is said to be gone, and the change is found by a later round.
    #[test]
    fn a_share_in_doubt_says_nothing() {
        for doubt in ["an error", "another root", "an old answer"] {
            let disk = Disk::with(&["docs"]);
            disk.write("docs/a.txt", 1);
            let rounds = Rounds::of(&disk);
            disk.change("docs/a.txt", None);
            match doubt {
                "an error" => drop(disk.locked.borrow_mut().insert("docs".to_string())),
                "another root" => disk.is_another_root.set(true),
                _ => drop(
                    disk.old_answers
                        .borrow_mut()
                        .insert("docs/a.txt".to_string()),
                ),
            }
            assert_eq!(rounds.next(&disk), [], "{doubt}");
            if doubt == "an error" {
                // Not in its turn, but in the next round.
                assert!(lock(&rounds.looks.memory).folders["docs"].list_again);
            }
            disk.locked.borrow_mut().clear();
            disk.is_another_root.set(false);
            disk.old_answers.borrow_mut().clear();
            assert_eq!(
                rounds.next(&disk),
                news(&[("docs/a.txt", Removed)]),
                "{doubt}"
            );
        }
    }

    /// Another device renames a folder and changes what is in it before the
    /// next round. The feed can take the two names for one move, which says
    /// nothing of the content, so the engine is asked for a walk.
    #[test]
    fn a_folder_that_came_is_walked_and_told_only_by_that_walk() {
        let disk = Disk::with(&["trip", "trip/sub"]);
        disk.write("trip/sub/b.txt", 1);
        let rounds = Rounds::of(&disk);
        disk.remove_folder("trip");
        disk.make("journey");
        disk.make("journey/sub");
        disk.write("journey/sub/b.txt", 2);
        rounds.later(limits::SHARE_LOOKS_SECONDS);
        let news = rounds.looks.go_on(&disk, rounds.now.get(), || false);
        let came: Vec<_> = news.iter().filter(|news| news.came_with_content).collect();
        assert_eq!(came.len(), 1, "{news:?}");
        assert_eq!(came[0].path.as_str(), "journey");
        // The walk did not come yet, and nothing counts as told.
        assert!(!lock(&rounds.looks.memory).folders.contains_key("journey"));
        disk.list_under(&rounds.looks, "journey");
        disk.write("journey/sub/c.txt", 1);
        let found = rounds.next(&disk);
        assert_eq!(found, [("journey/sub/c.txt".to_string(), Created)]);
    }

    /// The engine lists a folder to look for one name in it. It does not
    /// compare the others, so the next round tells of them.
    #[test]
    fn a_listing_of_the_engine_does_not_count_as_told() {
        let disk = Disk::with(&["docs"]);
        let rounds = Rounds::of(&disk);
        rounds.next(&disk);
        disk.write("docs/new.txt", 1);
        disk.list_under(&rounds.looks, "docs");
        assert_eq!(rounds.next(&disk), news(&[("docs/new.txt", Created)]));
        assert_eq!(rounds.next(&disk), []);
    }

    /// This device writes into the folder all the time. The changes of
    /// another device there are told all the same.
    #[test]
    fn uploads_into_a_folder_hold_up_no_news_of_it() {
        let disk = Disk::with(&["docs", "zoo"]);
        let rounds = Rounds::of(&disk);
        disk.write("docs/theirs.txt", 1);
        rounds.later(limits::SHARE_LOOKS_SECONDS);
        let mut own = 0;
        let found = loop {
            let found = rounds.looks.go_on(&disk, rounds.now.get(), || true);
            own += 1;
            let name = format!("docs/own-{own}.txt");
            disk.write(&name, own);
            let path = remote(&name).expect("path");
            rounds.looks.note_own(&path, Some(file(own)));
            if lock(&rounds.looks.round).steps.is_empty() {
                break found;
            }
        };
        assert!(own > 1, "the round takes more than one poll");
        let paths: Vec<_> = found.iter().map(|news| news.path.as_str()).collect();
        assert_eq!(paths, ["docs/theirs.txt"]);
        assert_eq!(rounds.next(&disk), []);
    }

    /// One folder with many files does not come in each round.
    #[test]
    fn a_large_folder_pays_for_its_listing() {
        let disk = Disk::with(&["large", "small"]);
        for n in 0..6_000 {
            disk.write_into(&format!("large/{n}.txt"), 1);
        }
        let rounds = Rounds::of(&disk);
        disk.listings.set(0);
        for _ in 0..10 {
            assert_eq!(rounds.next(&disk), []);
        }
        // Three folders are listed one time, and ten rounds pay for that.
        assert!(disk.listings.get() <= 4, "{} listings", disk.listings.get());
    }

    /// The time of a large folder changes all day. That is listed each time,
    /// and the other folders keep their turn.
    #[test]
    fn a_large_folder_that_changes_all_day_stops_no_turn() {
        let folders: Vec<String> = (0..300).map(|n| format!("f{n:03}")).collect();
        let disk = Disk::with(&folders.iter().map(String::as_str).collect::<Vec<_>>());
        for n in 0..3_000 {
            disk.write_into(&format!("f000/{n}.txt"), 1);
        }
        disk.write_into("f299/a.txt", 1);
        let rounds = Rounds::of(&disk);
        for n in 0..100 {
            disk.write(&format!("f000/{n}.txt"), 2 + n);
            assert_eq!(rounds.next(&disk).len(), 1);
        }
        disk.write_into("f299/a.txt", 2);
        let taken = (0..20).find(|n| {
            disk.write(&format!("f000/{n}.txt"), 200 + n);
            let found = rounds.next(&disk);
            found.contains(&("f299/a.txt".to_string(), Modified))
        });
        assert!(taken.is_some(), "the turn of the folder does not come");
    }

    /// A program holds a file that was removed, and the server lists it for
    /// as long. Its folder is heard all the same, and it is not listed in
    /// each round for ever.
    #[test]
    fn a_name_in_doubt_silences_no_folder() {
        let folders: Vec<String> = (0..200).map(|n| format!("f{n:03}")).collect();
        let disk = Disk::with(&folders.iter().map(String::as_str).collect::<Vec<_>>());
        disk.write("f000/held.txt", 1);
        let rounds = Rounds::of(&disk);
        rounds.next(&disk);
        disk.in_doubt
            .borrow_mut()
            .insert("f000/held.txt".to_string());
        disk.write("f000/new.txt", 1);
        assert_eq!(rounds.next(&disk), news(&[("f000/new.txt", Created)]));
        rounds.later(limits::SHARE_BUSY_SECONDS);
        assert_eq!(rounds.next(&disk), []);
        assert!(!lock(&rounds.looks.memory).folders["f000"].list_again);
        // It is closed, and then it is gone.
        disk.in_doubt.borrow_mut().clear();
        disk.change("f000/held.txt", None);
        let found = (0..10).find_map(|_| Some(rounds.next(&disk)).filter(|news| !news.is_empty()));
        assert_eq!(found, Some(news(&[("f000/held.txt", Removed)])));
    }

    /// Another device removes many folders of one folder. One listing of that
    /// folder says so, with one question for each name.
    #[test]
    fn many_folders_that_went_are_one_listing() {
        let folders: Vec<String> = (0..100).map(|n| format!("p/f{n:03}")).collect();
        let mut all = vec!["p"];
        all.extend(folders.iter().map(String::as_str));
        let disk = Disk::with(&all);
        let rounds = Rounds::of(&disk);
        for folder in &folders {
            disk.remove_folder(folder);
        }
        // The turn of the looks and of the listings is after `p`.
        lock(&rounds.looks.round).listed_up_to = "p/f099".to_string();
        let first = Step::Look("p/f000".to_string());
        let looks = folders[1..].iter().cloned().map(Step::Look);
        lock(&rounds.looks.round).steps.extend([first]);
        lock(&rounds.looks.round).steps.extend(looks);
        disk.listings.set(0);
        disk.questions.set(0);
        assert_eq!(rounds.look(&disk).len(), 100);
        assert_eq!(disk.listings.get(), 1);
        assert_eq!(disk.questions.get(), 100);
    }

    /// The queue uploads a file before the engine listed the folder. What the
    /// folder holds besides is no news.
    #[test]
    fn an_upload_before_the_first_listing_makes_no_news() {
        let disk = Disk::with(&["docs", "docs/sub"]);
        disk.write("docs/a.txt", 1);
        let looks = Looks::default();
        let rounds = Rounds {
            looks,
            now: Cell::new(Instant::now()),
        };
        let root = disk.folders.borrow()[""].clone();
        rounds
            .looks
            .note_listed(&RemotePath::root(), Some(at(root.0)), root.1);
        let own = remote("docs/own.txt").expect("path");
        rounds.looks.note_own(&own, Some(file(1)));
        disk.list_under(&rounds.looks, "docs");
        disk.write("docs/own.txt", 1);
        assert_eq!(rounds.next(&disk), []);
        disk.write("docs/b.txt", 1);
        assert_eq!(rounds.next(&disk), news(&[("docs/b.txt", Created)]));
    }

    /// The profile takes another root in the middle of a round.
    #[test]
    fn a_round_of_the_root_before_goes_with_it() {
        let (disk, other) = (Disk::with(&["docs", "zoo"]), Disk::with(&["docs", "zoo"]));
        let rounds = Rounds::of(&disk);
        disk.write("docs/a.txt", 1);
        rounds.later(limits::SHARE_LOOKS_SECONDS);
        // The root and `docs` are listed by then.
        for _ in 0..2 {
            let news = rounds.looks.go_on(&disk, rounds.now.get(), || true);
            assert!(news.is_empty(), "{news:?}");
        }
        rounds.looks.of_root("another".to_string());
        other.list_under(&rounds.looks, "");
        assert_eq!(rounds.look(&other), []);
    }

    /// This device writes into a folder while a round is on its way: what the
    /// round read of that name before is old.
    #[test]
    fn a_word_that_comes_in_the_middle_of_a_round_counts() {
        // The round goes on after the folder in question.
        let disk = Disk::with(&["docs", "zoo"]);
        disk.write("docs/a.txt", 1);
        let rounds = Rounds::of(&disk);
        disk.write("docs/theirs.txt", 1);
        rounds.later(limits::SHARE_LOOKS_SECONDS);
        // One step for each poll.
        let mut polls = 0;
        let found = loop {
            polls += 1;
            let found = rounds.looks.go_on(&disk, rounds.now.get(), || true);
            if disk.listings.get() == 2 && polls < 5 {
                let own = remote("docs/own.txt").expect("path");
                disk.write("docs/own.txt", 1);
                rounds.looks.note_own(&own, Some(file(1)));
                let gone = remote("docs/a.txt").expect("path");
                disk.change("docs/a.txt", None);
                rounds.looks.note_own(&gone, None);
                disk.listings.set(3);
            }
            if lock(&rounds.looks.round).steps.is_empty() {
                break found;
            }
        };
        assert!(polls > 1, "a round goes on in the next poll");
        let paths: Vec<_> = found.iter().map(|news| news.path.as_str()).collect();
        assert_eq!(paths, ["docs/theirs.txt"], "both own changes stand");
        assert_eq!(rounds.next(&disk), []);
    }

    /// A server that keeps whole seconds: the time of the folder is the same
    /// after the second change.
    #[test]
    fn a_folder_that_changed_is_listed_again_at_the_next_look() {
        let folders: Vec<String> = (0..200).map(|n| format!("f{n:03}")).collect();
        let disk = Disk::with(&folders.iter().map(String::as_str).collect::<Vec<_>>());
        let rounds = Rounds::of(&disk);
        // The turn of the listings is at the other end of the folders.
        disk.write("f199/a.txt", 1);
        assert_eq!(rounds.next(&disk), news(&[("f199/a.txt", Created)]));
        disk.write_into("f199/b.txt", 1);
        lock(&rounds.looks.round).listed_up_to = "f199".to_string();
        assert_eq!(rounds.next(&disk), news(&[("f199/b.txt", Created)]));
    }

    /// A round has a size. A folder where somebody works is in each one.
    #[test]
    fn a_large_tree_takes_its_turns_and_a_busy_folder_waits_for_none() {
        let folders: Vec<String> = (0..2_000).map(|n| format!("f{n:04}")).collect();
        let disk = Disk::with(&folders.iter().map(String::as_str).collect::<Vec<_>>());
        let rounds = Rounds::of(&disk);
        disk.write("f1999/a.txt", 1);
        let turns = 2_001_usize.div_ceil(limits::SHARE_LOOKS_PER_ROUND);
        let taken = (1..=turns).find(|_| !rounds.next(&disk).is_empty());
        assert!(
            taken.is_some_and(|rounds| rounds > 1),
            "{taken:?} of {turns}"
        );
        disk.write("f1999/b.txt", 1);
        disk.looks.set(0);
        assert_eq!(rounds.next(&disk), news(&[("f1999/b.txt", Created)]));
        let most = limits::SHARE_LOOKS_PER_ROUND + 2 * limits::SHARE_LISTED_PER_ROUND;
        assert!(disk.looks.get() <= most, "{} looks", disk.looks.get());
        // Also after a round in which nothing changed there.
        assert_eq!(rounds.next(&disk), []);
        disk.write("f1999/c.txt", 1);
        assert_eq!(rounds.next(&disk), news(&[("f1999/c.txt", Created)]));
    }
}
