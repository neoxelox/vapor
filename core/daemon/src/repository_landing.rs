//! What a worker does with a file of a git repository that comes down over another version
//! here, before it lands.
//!
//! Both sides changed the file, and it goes file by file. A conflict copy helps nobody there:
//! git reads each file in `refs/` as a ref and fails over the name of a copy, and what only a
//! copy names goes with a later `git gc`. So each commit that the version here names gets a
//! ref under the name of this device first. The new lines of a reflog go after the ones of the
//! cloud, because a stash has no other name than its line.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use vapor_platform::fs_ops;
use vapor_providers::HashAlgorithm;
use vapor_providers::filesystem::hash_hex_of_bytes_with;
use vapor_shared::constants::repository;

use crate::git_at_work::RefLock;
use crate::git_objects::{Objects, is_an_id};
use crate::local_hash::{HashingOnHold, LocalFileHash, hash_in_steps, version_in};
use crate::local_version::LocalVersion;
use crate::repository_state::{
    PACKED_REFS, REFLOG_OF_THE_STASH, Refs, STASH, Side, folder_of, has_place, in_its_folder,
    name_for, name_that_keeps, packed,
};
use crate::repository_work::{Keeper, Kept, has_room_for, put};
use crate::state_db::SyncIndexEntry;

/// A file of a git repository that comes down, for the worker that reads the one here.
#[derive(Clone, Debug)]
pub(crate) struct Comes {
    pub local_root: PathBuf,
    pub git: PathBuf,
    /// Its name in the git folder, with `/`.
    pub name: String,
    pub payload: PathBuf,
    pub device_id: String,
    /// The hash of what both sides had last. With none the file never synced here.
    pub synced: Option<String>,
    /// The version of the file here, when Vapor put it there and no row says so yet.
    pub came_with_no_row: Option<Version>,
    /// The `packed-refs` here.
    pub pack: Option<Pack>,
}

/// What is known of the `packed-refs` here before the worker reads it.
#[derive(Clone, Debug)]
pub(crate) struct Pack {
    pub version: Version,
    /// Vapor put this version there.
    pub came: bool,
    /// The hash of the list that another device sent last. A report of the watcher that comes late
    /// takes the time of the file off its row, and the content still tells.
    pub sent_by_another: Option<String>,
}

/// A ref of a longer name than any system allows is no file.
const REF_BYTES_AT_MOST: u64 = 8 * 1024;

/// The size and the version of a file.
pub(crate) type Version = (u64, LocalVersion);

/// What the worker found and did.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Met {
    /// The file here, when it is as it synced last, or when each commit that it names has a
    /// name without it. It needs no copy.
    pub told: Option<LocalFileHash>,
    /// The payload has lines of this device too, so it goes up after it landed.
    pub is_joined: bool,
    /// The refs that keep commits.
    pub kept: Vec<PathBuf>,
    /// The files that this rests on, each as it was.
    rests_on: Vec<(PathBuf, Option<Version>)>,
    /// The ref here with its text. All of them have one size, and a disk with no time of the last
    /// change can give two versions of it one time.
    says: Option<(PathBuf, String)>,
    /// Somebody wrote the file at that moment, or git holds the lock of a ref.
    changes_now: bool,
    /// A commit could not get its name, so nothing may take the place of the file.
    pub failure: Option<String>,
}

impl Met {
    /// Whether nobody changed since what the worker read.
    pub(crate) fn still_holds(&self) -> bool {
        let says_it_still = |(path, text): &(PathBuf, String)| {
            let is_small = 0..=REF_BYTES_AT_MOST;
            crate::git_at_work::small_file(path, is_small)
                .is_none_or(|found| String::from_utf8_lossy(&found) == *text)
        };
        !self.changes_now
            && (self.rests_on.iter()).all(|(path, was)| version_in(None, path) == *was)
            && self.says.as_ref().is_none_or(says_it_still)
    }

    /// Notes the file at `path` as it is now, for a read right after this.
    fn reads(&mut self, path: &Path) -> Option<Version> {
        let version = version_in(None, path);
        if let (Some(_), Ok(file)) = (version, fs::File::open(path)) {
            fs_ops::wait_for_the_next_change_time(&file);
        }
        self.rests_on.push((path.to_path_buf(), version));
        version
    }
}

/// Whether the file `name` of a git folder is a reflog, also one of a remote.
pub(crate) fn is_a_reflog(name: &str) -> bool {
    in_its_folder(name).starts_with("logs/") && is_of_git(name)
}

/// Whether the file `name` of a git folder names commits that a conflict copy of it would not
/// keep: a ref, the list of the packed ones, a `HEAD`, or a reflog.
pub(crate) fn names_commits(name: &str) -> bool {
    in_its_folder(name) == "HEAD"
        || is_of_git(name) && (name == PACKED_REFS || name.starts_with("refs/"))
        || is_a_reflog(name)
}

/// The rest are files of the system or of Vapor. No ref has such a name.
fn is_of_git(name: &str) -> bool {
    let last = name.rsplit('/').next().unwrap_or_default();
    !(vapor_shared::constants::filtering::is_os_folder_file(last)
        || last.starts_with('.')
        || last.ends_with(".lock")
        || name.contains(vapor_shared::constants::conflict::COPY_MARKER))
}

/// The ref whose lock git holds while it writes the reflog at `path`.
pub(crate) fn ref_of_the_reflog(git: &Path, name: &str) -> Option<PathBuf> {
    let folder = folder_of(name);
    let of = name[folder.len()..].strip_prefix("logs/")?;
    is_a_reflog(name).then(|| git.join(folder).join(of))
}

impl Comes {
    /// Reads the file here, unless it is the version of its `row`, and gives each commit a name
    /// that would lose its last one. `payload_hash` is of the version in the cloud.
    pub(crate) fn meets(
        &self,
        (payload_hash, algorithm): (&str, HashAlgorithm),
        row: Option<&SyncIndexEntry>,
        may_read: &dyn Fn() -> bool,
    ) -> Result<Met, HashingOnHold> {
        let here = self.git.join(&self.name);
        let mut met = Met::default();
        if crate::executor::verify_within_local_root(&self.local_root, &here).is_err() {
            met.failure = Some("a file of a git repository cannot be looked at".to_string());
            return Ok(met);
        }
        let was = met.reads(&here);
        met.told = (was.zip(row))
            .and_then(|((size, version), row)| LocalFileHash::of_a_row(row, size, version));
        if met.told.is_some() {
            return Ok(met);
        }
        crate::local_hash::note_content_read();
        let found = match was {
            Some(_) => hash_in_steps(&here, algorithm, may_read)?,
            None => None,
        };
        if was.is_some() && found.is_none() {
            // Somebody writes it now, or nobody can read it.
            met.changes_now = version_in(None, &here) != was;
            return Ok(met);
        }
        let is_known = (found.as_ref()).is_some_and(|found| {
            found.was(payload_hash)
                || self.synced.as_ref().is_some_and(|last| found.was(last))
                || was == self.came_with_no_row
        });
        if is_known {
            met.told = found;
            return Ok(met);
        }
        let done = match self.name.as_str() {
            PACKED_REFS => self.keeps_what_is_packed(&mut met, found),
            name if name.starts_with("refs/") => self.keeps_a_ref(&mut met, found, algorithm),
            _ if found.is_none() => Ok(()),
            name if is_a_reflog(name) => {
                self.joins(&mut met, found, (payload_hash, algorithm), row)
            }
            _ => self.keeps_a_head(&mut met),
        };
        match done {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => met.changes_now = true,
            Err(error) => {
                met.failure = Some(format!(
                    "cannot give the commits of a git repository a name: {:?}",
                    error.kind()
                ));
            }
        }
        Ok(met)
    }

    fn keeps_a_ref(
        &self,
        met: &mut Met,
        found: Option<LocalFileHash>,
        algorithm: HashAlgorithm,
    ) -> io::Result<()> {
        let text = match found {
            Some(_) => {
                let path = self.git.join(&self.name);
                let text = text_at(&path)?;
                met.says = Some((path, text.clone()));
                text
            }
            None => (self.packed_by_this_device(met, algorithm)?).unwrap_or_default(),
        };
        let commit = text.trim();
        if is_an_id(commit) {
            let objects = Objects::of(&self.git);
            let comes = text_at(&self.payload)?;
            let leads_there = objects.first_in_history(comes.trim(), &|of| of == commit);
            let name = name_that_keeps(&self.name_of(&self.device_id), &self.name);
            if leads_there.is_none()
                && !self.keep(met, &objects, vec![(name, commit.to_string())])?
            {
                return Ok(());
            }
        } else if !text.starts_with("ref: ") {
            return Ok(());
        }
        met.told = found;
        Ok(())
    }

    /// The commit of the ref in the `packed-refs` here, when this device wrote or sent that list.
    /// Another list can have come since somebody looked at that, and then the landing begins again.
    fn packed_by_this_device(
        &self,
        met: &mut Met,
        algorithm: HashAlgorithm,
    ) -> io::Result<Option<String>> {
        let Some(commit) = self.packed_here(met, &self.name)? else {
            return Ok(None);
        };
        let list = met.rests_on.last().and_then(|(_, version)| *version);
        let Some(pack) = (self.pack.as_ref()).filter(|pack| Some(pack.version) == list) else {
            met.changes_now = true;
            return Ok(None);
        };
        let of_another = || -> io::Result<bool> {
            let Some(sent) = &pack.sent_by_another else {
                return Ok(false);
            };
            let list = fs::read(self.git.join(PACKED_REFS))?;
            Ok(hash_hex_of_bytes_with(&list, algorithm) == *sent)
        };
        Ok((!pack.came && !of_another()?).then_some(commit))
    }

    /// A `HEAD` that is on no branch can have the only name of its commit. One on a branch has
    /// none. The file gets its copy as each other one: it says where the user was.
    fn keeps_a_head(&self, met: &mut Met) -> io::Result<()> {
        let text = text_at(&self.git.join(&self.name))?;
        let commit = text.trim();
        if !is_an_id(commit) {
            return Ok(());
        }
        let mut refs = Refs::of(&Side::here(&self.git)?)?;
        refs.detached.remove(&self.name);
        let comes = text_at(&self.payload)?;
        let comes = Some(comes.trim().to_string()).filter(|comes| is_an_id(comes));
        let objects = Objects::of(&self.git);
        let wanted = BTreeSet::from([commit.to_string()]);
        if (objects.led_to(refs.all().cloned().chain(comes), &wanted)).is_empty() {
            let name = name_that_keeps(&self.name_of(&self.device_id), &self.name);
            self.keep(met, &objects, vec![(name, commit.to_string())])?;
        }
        Ok(())
    }

    /// The refs of the list here that have no file of their own. One that the new list does not
    /// have gets its file: nothing says that somebody removed it.
    fn keeps_what_is_packed(&self, met: &mut Met, found: Option<LocalFileHash>) -> io::Result<()> {
        let own = match found {
            Some(_) => text_at(&self.git.join(PACKED_REFS))?,
            None => String::new(),
        };
        let is_understood = (own.lines()).all(|line| {
            let is_a_ref = || {
                line.split_once(' ')
                    .is_some_and(|(commit, name)| is_a_name(&(name, commit)))
            };
            line.starts_with(['#', '^']) || is_a_ref()
        });
        let comes = text_at(&self.payload)?;
        let comes: BTreeMap<&str, &str> = packed(&comes).filter(is_a_name).collect();
        let names: Vec<String> = comes.keys().map(|name| name.to_string()).collect();
        let has_no_file = |(name, _): &(&str, &str)| !self.git.join(name).is_file();
        let differs = |(name, commit): &(&str, &str)| comes.get(name) != Some(commit);
        let own = packed(&own).filter(is_a_name);
        let (moved, new): (Vec<_>, Vec<_>) = own
            .filter(|one| differs(one) && has_no_file(one))
            .partition(|(name, _)| comes.contains_key(name));
        let objects = Objects::of(&self.git);
        let device = self.name_of(&self.device_id);
        let mut wanted = Vec::new();
        let mut files = Vec::new();
        for (name, commit) in new {
            let has_room = has_room_for(&self.git, &self.git.join(name));
            match has_place(name, names.iter()) && has_room {
                true => files.push((name.to_string(), commit.to_string())),
                false => wanted.push((name_that_keeps(&device, name), commit.to_string())),
            }
        }
        let there = |name: &str| comes.get(name).copied().unwrap_or_default().to_string();
        let moved = moved
            .into_iter()
            .map(|(name, commit)| (name, commit.to_string(), there(name)));
        wanted.extend(what_goes(&objects, moved.collect(), &device));
        let are_kept = self.keep(met, &objects, wanted)?;
        // A line that is no ref says something that nobody here can read.
        if self.give_files(met, &objects, files)? && are_kept && is_understood {
            met.told = found;
        }
        Ok(())
    }

    /// The list of the stashes here gives way to the one of the cloud, and gets a copy that git
    /// does not read. Each stash that only this list names gets a ref.
    fn keeps_the_stashes(&self, met: &mut Met, here: &[u8], there: &[u8]) -> io::Result<()> {
        // A line that nobody can read says nothing about the others.
        let each = |log: &'_ [u8]| -> Vec<Vec<u8>> {
            let lines = log.split_inclusive(|byte| *byte == b'\n');
            lines
                .filter_map(Line::of)
                .map(|line| line.new.to_vec())
                .collect()
        };
        let known: HashSet<Vec<u8>> = each(there).into_iter().collect();
        let name = name_that_keeps(&self.name_of(&self.device_id), STASH);
        let mut wanted: Vec<(String, String)> = Vec::new();
        for commit in each(here)
            .into_iter()
            .rev()
            .filter(|new| !known.contains(new))
        {
            let commit = String::from_utf8_lossy(&commit).into_owned();
            if is_an_id(&commit) && !wanted.iter().any(|(_, one)| *one == commit) {
                wanted.push((name.clone(), commit));
            }
        }
        let objects = Objects::of(&self.git);
        self.keep(met, &objects, wanted).map(|_| ())
    }

    /// Puts the lines that are new on this device after the ones of the cloud, in the payload.
    /// With a last sync the new ones are those after it. When the file does not begin as it did
    /// then, the user removed a line, and nobody can say which ones are new.
    fn joins(
        &self,
        met: &mut Met,
        found: Option<LocalFileHash>,
        (payload_hash, algorithm): (&str, HashAlgorithm),
        row: Option<&SyncIndexEntry>,
    ) -> io::Result<()> {
        let path = self.git.join(&self.name);
        let is_small = |path: &Path| {
            path.metadata()
                .is_ok_and(|found| found.len() <= repository::OBJECT_BYTES_AT_MOST)
        };
        if !is_small(&path) || !is_small(&self.payload) {
            return Ok(());
        }
        let here = fs::read(&path)?;
        let hash = |bytes: &[u8]| hash_hex_of_bytes_with(bytes, algorithm);
        let there = fs::read(&self.payload)?;
        let is_the_stash = self.name == REFLOG_OF_THE_STASH;
        let new = match &self.synced {
            None => &here[..],
            Some(last) => {
                let size = row.and_then(|row| usize::try_from(row.size_bytes).ok());
                match size.and_then(|size| here.split_at_checked(size)) {
                    Some((before, new)) if hash(before) == *last => new,
                    _ if is_the_stash => return self.keeps_the_stashes(met, &here, &there),
                    _ => return Ok(()),
                }
            }
        };
        let folder = folder_of(&self.name).to_string();
        let of = (self.name[folder.len()..].strip_prefix("logs/")).unwrap_or_default();
        let at = self.commit_at(met, &folder, of)?;
        let at = (at.as_deref(), is_the_stash);
        let Some(both) = joined(new, &there, at) else {
            return match is_the_stash {
                true => self.keeps_the_stashes(met, &here, &there),
                false => Ok(()),
            };
        };
        if both != there {
            let mut file = fs::File::create(&self.payload)?;
            io::Write::write_all(&mut file, &both)?;
            fs_ops::make_durable(&file)?;
        }
        // A landing that had to wait reads the payload of the first join again.
        met.is_joined = hash(&both) != payload_hash;
        met.told = found;
        Ok(())
    }

    /// The commit that the ref `name` has here, for a work tree with its own `folder`.
    fn commit_at(&self, met: &mut Met, folder: &str, name: &str) -> io::Result<Option<String>> {
        let (mut folder, mut name) = (folder.to_string(), name.to_string());
        // git follows a ref to another ref as often.
        for _ in 0..5 {
            let path = self.git.join(&folder).join(&name);
            met.reads(&path);
            let text = text_if_there(&path)?;
            match text.trim().strip_prefix("ref: ") {
                Some(next) => (folder, name) = (String::new(), next.to_string()),
                None if is_an_id(text.trim()) => return Ok(Some(text.trim().to_string())),
                None => return self.packed_here(met, &name),
            }
        }
        Ok(None)
    }

    fn packed_here(&self, met: &mut Met, name: &str) -> io::Result<Option<String>> {
        let path = self.git.join(PACKED_REFS);
        met.reads(&path);
        let text = text_if_there(&path)?;
        let mut refs = packed(&text);
        Ok(refs.find_map(|(of, commit)| (of == name).then(|| commit.to_string())))
    }

    /// The name of `device` as its refs have it.
    fn name_of(&self, device: &str) -> String {
        let config = text_at(&self.git.join("config")).unwrap_or_default();
        name_for(device, &config)
    }

    /// git can have put it into a pack since the first look.
    fn is_here(&self, objects: &Objects, commit: &str) -> bool {
        let has = |objects: &Objects| objects.has(commit) || objects.are_at_another_place_too();
        has(objects) || has(&Objects::of(&self.git))
    }

    /// Writes the refs that keep commits. Says "no" when git here does not have one of them:
    /// it fails over a ref to such a commit.
    fn keep(
        &self,
        met: &mut Met,
        objects: &Objects,
        wanted: Vec<(String, String)>,
    ) -> io::Result<bool> {
        let (wanted, away): (Vec<_>, Vec<_>) =
            (wanted.into_iter()).partition(|(_, commit)| self.is_here(objects, commit));
        if !wanted.is_empty() {
            let keeper = Keeper {
                git: &self.git,
                staged: self.staged()?,
                kept: &Kept::new(),
                taken: &BTreeSet::new(),
                next_change: &|| Ok(()),
            };
            met.kept.extend(keeper.keep(objects, wanted)?.into_keys());
        }
        Ok(away.is_empty())
    }

    /// Gives refs that only the list here has a file of their own, under the lock of each. A
    /// file that git made meanwhile stays.
    fn give_files(
        &self,
        met: &mut Met,
        objects: &Objects,
        refs: Vec<(String, String)>,
    ) -> io::Result<bool> {
        let mut are_here = true;
        for (name, commit) in refs {
            if !self.is_here(objects, &commit) {
                are_here = false;
                continue;
            }
            let (path, staged) = (self.git.join(&name), self.staged()?);
            fs::create_dir_all(path.parent().unwrap_or(&self.git))?;
            let _lock = RefLock::take(&path)?;
            let content = format!("{commit}\n");
            let rename = fs_ops::noclobber_rename_on_this_device;
            match put(&path, content.as_bytes(), &staged, &|| Ok(()), &rename) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    fs::remove_file(&staged)?;
                }
                done => done?,
            }
            met.kept.push(path);
        }
        Ok(are_here)
    }

    /// The name of a new ref until it has its own. Several workers can be in one repository.
    fn staged(&self) -> io::Result<PathBuf> {
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        crate::executor::verify_within_local_root(&self.local_root, &self.git.join("refs/x"))
            .map_err(|_| io::Error::from(io::ErrorKind::NotFound))?;
        let prefix = vapor_shared::constants::provider::TEMP_FILE_PREFIX;
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        Ok(self.git.join(format!("{prefix}ref-{number}")))
    }
}

/// Whether `packed-refs` names a ref that can have a file.
fn is_a_name((name, commit): &(&str, &str)) -> bool {
    let mut parts = Path::new(name).components();
    name.starts_with("refs/")
        && is_an_id(commit)
        && parts.all(|part| matches!(part, Component::Normal(_)))
}

/// Of the refs `moved`, each with its commit and with the one that takes the name, those whose
/// commit no new one leads to, under the name that keeps them for `device`.
fn what_goes(
    objects: &Objects,
    moved: Vec<(&str, String, String)>,
    device: &str,
) -> Vec<(String, String)> {
    let commits = moved.iter().map(|(_, commit, _)| commit.clone()).collect();
    let named = objects.led_to(moved.iter().map(|(_, _, new)| new.clone()), &commits);
    let goes = moved
        .into_iter()
        .filter(|(_, commit, _)| !named.contains(commit));
    goes.map(|(name, commit, _)| (name_that_keeps(device, name), commit))
        .collect()
}

/// Empty with no file there. One that cannot be read is an error: nobody knows what it says.
fn text_if_there(path: &Path) -> io::Result<String> {
    match text_at(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        text => text,
    }
}

fn text_at(path: &Path) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned())
}

/// A line of a reflog: one move of a ref.
#[derive(Clone, Copy, Debug)]
struct Line<'a> {
    old: &'a [u8],
    new: &'a [u8],
    /// Who did it, when, and what it was.
    rest: &'a [u8],
}

impl<'a> Line<'a> {
    /// `None` for what is no whole line as git writes it.
    fn of(line: &'a [u8]) -> Option<Self> {
        let line = line.strip_suffix(b"\n")?;
        let mut parts = line.splitn(3, |byte| *byte == b' ');
        let (old, new, rest) = (parts.next()?, parts.next()?, parts.next()?);
        let is_an_id = |id: &[u8]| {
            matches!(id.len(), 40 | 64) && id.iter().all(|byte| byte.is_ascii_hexdigit())
        };
        let who = who(rest);
        let after = who.windows(2).rposition(|pair| pair == b"> ")? + 2;
        let (time, zone) = std::str::from_utf8(&who[after..]).ok()?.split_once(' ')?;
        let is_a_time = time.parse::<u64>().is_ok()
            && zone.starts_with(['+', '-'])
            && zone[1..].parse::<u16>().is_ok();
        (is_an_id(old) && is_an_id(new) && old.len() == new.len() && is_a_time).then_some(Self {
            old,
            new,
            rest,
        })
    }

    /// The line without the commit before it, which git writes anew when a line in the middle
    /// goes.
    fn what(&self) -> (&'a [u8], &'a [u8]) {
        (self.new, self.rest)
    }
}

/// The part of a line before the message: who and when.
fn who(rest: &[u8]) -> &[u8] {
    rest.split(|byte| *byte == b'\t').next().unwrap_or_default()
}

/// `None` when one of the lines is none of a reflog.
fn lines(log: &[u8]) -> Option<Vec<Line<'_>>> {
    let lines = log.split_inclusive(|byte| *byte == b'\n');
    lines.map(Line::of).collect()
}

/// The reflog `there` with the lines of `new` after it that it does not have. No line goes, also none
/// of a commit that nobody finds here: a pack can be one that nobody can open now. The last line is the one of the commit `at`, which
/// the ref has: git gives the stash of the ref back and then drops the last line. So the stash
/// gets a line when none names it. `None` when one of the two is no reflog.
fn joined(new: &[u8], there: &[u8], (at, is_the_stash): (Option<&str>, bool)) -> Option<Vec<u8>> {
    let (new, mut both) = (lines(new)?, lines(there)?);
    let known: HashSet<_> = both.iter().map(Line::what).collect();
    let mut first = both.len();
    both.extend((new.into_iter()).filter(|line| !known.contains(&line.what())));
    let last = (both.iter()).rposition(|line| at.is_some_and(|at| at.as_bytes() == line.new));
    if let Some(last) = last.filter(|last| last + 1 < both.len()) {
        let line = both.remove(last);
        both.push(line);
        first = first.min(last);
    }
    name_the_one_before(&mut both, first);
    let mut text = Vec::with_capacity(there.len());
    for line in &both {
        for part in [line.old, b" ", line.new, b" ", line.rest, b"\n"] {
            text.extend_from_slice(part);
        }
    }
    if let (Some(at), None, Some(line)) = (at, last, both.last().filter(|_| is_the_stash)) {
        let (before, message) = (line.new, &b"\tthe stash of another device\n"[..]);
        for part in [before, b" ", at.as_bytes(), b" ", who(line.rest), message] {
            text.extend_from_slice(part);
        }
    }
    Some(text)
}

/// Gives each line from the `first` one on the commit of the one before it, as git does when it
/// drops one. A commit that only this part of a line names stays.
fn name_the_one_before(lines: &mut [Line<'_>], first: usize) {
    let named: HashSet<&[u8]> = lines.iter().map(|line| line.new).collect();
    let is_none = |id: &[u8]| id.iter().all(|byte| *byte == b'0');
    for at in first.max(1)..lines.len() {
        if named.contains(lines[at].old) || is_none(lines[at].old) {
            lines[at].old = lines[at - 1].new;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_objects::for_tests::write_commit;
    use crate::repository_state::tests::id;

    /// A line for each move, `C5` for the one to the commit `c` at the time 5.
    fn log(moves: &str) -> String {
        log_after('0', moves)
    }

    fn log_after(mut before: char, moves: &str) -> String {
        let mut text = String::new();
        for one in moves.split_whitespace() {
            let new = one.chars().next().expect("a commit").to_ascii_lowercase();
            let time = &one[1..];
            text += &format!(
                "{} {} A <a@example.com> {time} +0100\tto {new}\n",
                id(before),
                id(new)
            );
            before = new;
        }
        text
    }

    fn moves(log: &[u8]) -> String {
        let lines = lines(log).expect("a reflog");
        let moves = lines.iter().map(|line| {
            let who = String::from_utf8_lossy(who(line.rest)).into_owned();
            let time = who.split(' ').nth(2).expect("a time").to_string();
            format!("{}{time}", char::from(line.new[0]).to_ascii_uppercase())
        });
        moves.collect::<Vec<_>>().join(" ")
    }

    fn join(new: &str, there: &str, at: Option<char>, is_the_stash: bool) -> Option<Vec<u8>> {
        let at = at.map(id);
        joined(
            new.as_bytes(),
            there.as_bytes(),
            (at.as_deref(), is_the_stash),
        )
    }

    /// git gives back the stash of the ref and drops the last line, so the two are one.
    #[test]
    fn a_joined_reflog_ends_with_the_commit_of_its_ref() {
        for (new, there, at, wanted) in [
            ("B2 C3", "A1", 'c', "A1 B2 C3"),
            // The clock of the other device is ahead.
            ("B2 C3", "A9", 'c', "A9 B2 C3"),
            // The ref is the one of the other device.
            ("B2 C3", "A1 D4", 'd', "A1 B2 C3 D4"),
            ("B2 C3", "", 'c', "B2 C3"),
            ("", "A1", 'a', "A1"),
            ("A1 B2 C3", "A1", 'c', "A1 B2 C3"),
            ("A1", "A1 B2", 'b', "A1 B2"),
            // Nobody finds the commit of the first one here. Its line stays.
            ("72 C3", "A1", 'c', "A1 72 C3"),
            // No line is of the ref: a device that sends no reflogs made that stash.
            ("B2", "A1", 'e', "A1 B2 E2"),
        ] {
            let both = join(&log(new), &log(there), Some(at), true).expect("two reflogs");
            assert_eq!(moves(&both), wanted);
            let lines = lines(&both).expect("a reflog");
            for pair in lines.windows(2) {
                assert_eq!(pair[1].old, pair[0].new, "{wanted}: git warns about a gap");
            }
        }
        let both = join(&log("B2"), &log("A1"), Some('e'), false).expect("two reflogs");
        assert_eq!(moves(&both), "A1 B2", "only the stash needs its line");
    }

    /// A commit that only the first part of a line names has no other name in the log.
    #[test]
    fn a_joined_reflog_keeps_the_commit_before_the_first_line() {
        let own = log("E2").replace(&id('0'), &id('d'));
        let both = join(&own, &log("A1"), None, false).expect("two reflogs");
        assert!(String::from_utf8_lossy(&both).contains(&id('d')));
    }

    #[test]
    fn what_is_no_reflog_is_not_joined() {
        let whole = log("A1");
        for other in [
            whole.trim_end(),
            "Bud1\n",
            "\n",
            &whole.replace("+0100", "soon"),
            &whole.replace(" 1 ", " one "),
            &whole.replace('>', ""),
            &whole[1..],
        ] {
            for (new, there) in [(other, &*whole), (&*whole, other)] {
                assert!(join(new, there, None, true).is_none(), "{other:?}");
            }
        }
        for name in [
            "logs/HEAD",
            "logs/refs/stash",
            "worktrees/w/logs/HEAD",
            "logs/refs/remotes/o/x",
        ] {
            assert!(is_a_reflog(name), "{name}");
        }
        for name in [
            "logs/.DS_Store",
            "logs/refs/x.lock",
            "refs/logs/x",
            "logs/HEAD~conflict-a-1.x",
        ] {
            assert!(!is_a_reflog(name), "{name}");
        }
    }

    proptest::proptest! {
        /// No line of the two is lost, none is there twice, and one more join of the same changes
        /// nothing. The lines of the cloud stay as they are, unless the last one has to move, so
        /// what this device adds later is what comes after them.
        #[test]
        fn two_reflogs_give_one_with_each_line(
            new in proptest::collection::vec((0..6_u8, 0..5_u64), 0..7),
            there in proptest::collection::vec((0..6_u8, 0..5_u64), 0..7),
            at in 0..6_u8,
        ) {
            let text = |moves: &[(u8, u64)]| {
                let mut seen = HashSet::new();
                let moves = moves.iter().filter(|one| seen.insert(**one));
                let moves = moves.map(|(new, time)| format!("{}{time}", char::from(b'A' + new)));
                log(&moves.collect::<Vec<_>>().join(" "))
            };
            let (new, there) = (text(&new), text(&there));
            let at = char::from(b'a' + at);
            let both = join(&new, &there, Some(at), false).expect("two reflogs");
            let set = |log: &[u8]| -> BTreeSet<Vec<u8>> {
                let lines = lines(log).expect("a reflog");
                lines.iter().map(|line| [line.new, b" ", line.rest].concat()).collect()
            };
            let wanted: BTreeSet<Vec<u8>> = &set(new.as_bytes()) | &set(there.as_bytes());
            let all = lines(&both).expect("a reflog");
            proptest::prop_assert_eq!(set(&both), wanted);
            proptest::prop_assert_eq!(all.len(), set(&both).len());
            let last = all.last().map(|line| line.new.to_vec());
            if all.iter().any(|line| line.new == id(at).as_bytes()) {
                proptest::prop_assert_eq!(last, Some(id(at).into_bytes()));
            }
            let of_the_cloud = lines(there.as_bytes()).expect("a reflog");
            let moved = of_the_cloud.iter().any(|line| line.new == id(at).as_bytes());
            proptest::prop_assert!(moved || both.starts_with(there.as_bytes()));
            let again = String::from_utf8(both.clone()).expect("text");
            for one in [&again, &there] {
                let more = join(&again, one, Some(at), false).expect("two reflogs");
                proptest::prop_assert_eq!(&more, &both);
            }
        }
    }

    /// A repository here with the commits `a` to `d` in one line, `e` and `f` next to them, and
    /// `x`, which nobody has.
    struct Here {
        temp: tempfile::TempDir,
    }

    impl Here {
        fn new(files: &[(&str, &str)]) -> Self {
            let here = Self {
                temp: tempfile::TempDir::new().expect("temp dir"),
            };
            std::fs::create_dir_all(here.git().join("objects")).expect("folder");
            let line = ['a', 'b', 'c', 'd'];
            write_commit(&here.git(), &id('a'), &[]);
            for pair in line.windows(2) {
                write_commit(&here.git(), &id(pair[1]), &[id(pair[0])]);
            }
            write_commit(&here.git(), &id('e'), &[id('a')]);
            write_commit(&here.git(), &id('f'), &[id('a')]);
            files.iter().for_each(|(name, text)| here.write(name, text));
            here
        }

        fn git(&self) -> PathBuf {
            self.temp.path().join("app/.git")
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.git().join(name);
            std::fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
            std::fs::write(path, as_git_writes(text)).expect("write");
        }

        fn comes(&self, name: &str, payload: PathBuf) -> Comes {
            Comes {
                local_root: self.temp.path().to_path_buf(),
                git: self.git(),
                name: name.to_string(),
                payload,
                device_id: "laptop".to_string(),
                synced: None,
                came_with_no_row: None,
                pack: version_in(None, &self.git().join(PACKED_REFS)).map(|version| Pack {
                    version,
                    came: false,
                    sent_by_another: None,
                }),
            }
        }

        fn meets(&self, name: &str, payload: &str, synced: Option<&str>) -> Met {
            let of_the_cloud = self.temp.path().join("payload");
            std::fs::write(&of_the_cloud, as_git_writes(payload)).expect("write");
            let algorithm = HashAlgorithm::Sha256;
            let hash = |text: &str| {
                vapor_providers::filesystem::hash_hex_of_bytes_with(
                    as_git_writes(text).as_bytes(),
                    algorithm,
                )
            };
            let comes = Comes {
                synced: synced.map(hash),
                ..self.comes(name, of_the_cloud)
            };
            let met = comes.meets((&hash(payload), algorithm), None, &|| true);
            let met = met.expect("a read");
            assert_eq!(met.failure, None);
            met
        }

        /// The refs here with a file, each with its commit.
        fn refs(&self) -> String {
            let side = Side::here(&self.git()).expect("the state");
            let mut names: Vec<PathBuf> = side.files.into_values().collect();
            let mut folders = vec![self.git().join("refs/remotes")];
            while let Some(folder) = folders.pop() {
                for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                    match entry.path().is_dir() {
                        true => folders.push(entry.path()),
                        false => names.push(entry.path()),
                    }
                }
            }
            let mut refs: Vec<String> = (names.iter())
                .filter_map(|path| {
                    let name = path.strip_prefix(self.git()).ok()?.to_str()?;
                    let commit = std::fs::read_to_string(path).ok()?;
                    let name = name.replace('\\', "/");
                    (name.starts_with("refs/")).then(|| format!("{name}={}", &commit[..1]))
                })
                .collect();
            refs.sort();
            refs.join(" ").replace("refs/remotes/laptop/", "~")
        }
    }

    /// A letter alone is a commit, and `packed:main=a` a list of refs.
    fn as_git_writes(text: &str) -> String {
        if let Some(refs) = text.strip_prefix("packed:") {
            let line = |one: &str| {
                let (name, commit) = one.split_once('=').expect("a ref");
                if commit.len() > 1 {
                    return format!("{commit} {name}\n");
                }
                format!(
                    "{} refs/{name}\n",
                    id(commit.chars().next().expect("a commit"))
                )
            };
            return refs.split_whitespace().map(line).collect();
        }
        match text.len() {
            1 => format!("{}\n", id(text.chars().next().expect("a commit"))),
            _ => text.to_string(),
        }
    }

    /// The files here, what comes, whether both sides had something else last, the refs after
    /// it, and whether the file here needs no copy.
    #[test]
    fn each_commit_has_a_name_before_its_ref_takes_another_one() {
        let main = "refs/heads/main";
        type Text = &'static str;
        type Case = (
            &'static [(Text, Text)],
            Text,
            Text,
            Option<Text>,
            Text,
            bool,
        );
        let cases: [Case; 28] = [
            (
                &[("refs/heads/main", "e")],
                main,
                "d",
                None,
                "refs/heads/main=e ~main=e",
                true,
            ),
            (
                &[("refs/heads/main", "e")],
                main,
                "d",
                Some("a"),
                "refs/heads/main=e ~main=e",
                true,
            ),
            // The other device moved it, and nobody did here.
            (
                &[("refs/heads/main", "e")],
                main,
                "d",
                Some("e"),
                "refs/heads/main=e",
                true,
            ),
            (
                &[("refs/heads/main", "e")],
                main,
                "e",
                None,
                "refs/heads/main=e",
                true,
            ),
            // The commit that comes leads to the one here.
            (
                &[("refs/heads/main", "b")],
                main,
                "d",
                None,
                "refs/heads/main=b",
                true,
            ),
            // And not the other way around.
            (
                &[("refs/heads/main", "d")],
                main,
                "b",
                None,
                "refs/heads/main=d ~main=d",
                true,
            ),
            // The commit that comes is not here yet.
            (
                &[("refs/heads/main", "b")],
                main,
                "7",
                None,
                "refs/heads/main=b ~main=b",
                true,
            ),
            // git here has no such commit, so no ref can keep it.
            (
                &[("refs/heads/main", "7")],
                main,
                "d",
                None,
                "refs/heads/main=7",
                false,
            ),
            (
                &[("refs/heads/main", "ref: refs/heads/x\n")],
                main,
                "d",
                None,
                "refs/heads/main=r",
                true,
            ),
            (
                &[("refs/heads/main", "no ref")],
                main,
                "d",
                None,
                "refs/heads/main=n",
                false,
            ),
            // Its name is taken, by a commit that leads there and by one that does not.
            (
                &[("refs/heads/main", "d"), ("refs/remotes/laptop/main", "b")],
                main,
                "e",
                None,
                "refs/heads/main=d ~main=d",
                true,
            ),
            (
                &[("refs/heads/main", "e"), ("refs/remotes/laptop/main", "f")],
                main,
                "d",
                None,
                "refs/heads/main=e ~main=f ~main-2=e",
                true,
            ),
            // A folder has the name, and a file has the one of the folder.
            (
                &[("refs/heads/x", "e"), ("refs/remotes/laptop/x/y", "f")],
                "refs/heads/x",
                "d",
                None,
                "refs/heads/x=e ~x-2=e ~x/y=f",
                true,
            ),
            (
                &[("refs/heads/x/y", "e"), ("refs/remotes/laptop/x", "f")],
                "refs/heads/x/y",
                "d",
                None,
                "refs/heads/x/y=e ~x=f ~x-y=e",
                true,
            ),
            (
                &[("refs/tags/v1", "e")],
                "refs/tags/v1",
                "d",
                None,
                "refs/tags/v1=e ~tags/v1=e",
                true,
            ),
            (
                &[("refs/remotes/origin/main", "e")],
                "refs/remotes/origin/main",
                "d",
                None,
                "refs/remotes/origin/main=e ~remotes/origin/main=e",
                true,
            ),
            // The reflog names it too, but a `git stash pop` can drop that line.
            (
                &[("refs/stash", "e"), ("logs/refs/stash", "LOG E")],
                "refs/stash",
                "f",
                None,
                "refs/stash=e ~stash=e",
                true,
            ),
            // Two names of this device want one ref.
            (
                &[("packed-refs", "packed:heads/stash=e stash=f")],
                PACKED_REFS,
                "packed:heads/stash=d stash=d",
                None,
                "~stash=e ~stash-2=f",
                true,
            ),
            (
                &[("packed-refs", "packed:heads/main=e remotes/laptop/main=f")],
                PACKED_REFS,
                "packed:heads/main=d",
                None,
                "~main=f ~main-2=e",
                true,
            ),
            // A line that git did not write. The ref next to it has its name all the same.
            (
                &[("packed-refs", "packed:heads/main=e note=no-commit")],
                PACKED_REFS,
                "packed:heads/main=d",
                None,
                "~main=e",
                false,
            ),
            // A file here has the name of a folder that the ref needs.
            (
                &[
                    ("packed-refs", "packed:heads/feature/login=e"),
                    ("refs/heads/feature", "d"),
                ],
                PACKED_REFS,
                "packed:heads/x=a",
                None,
                "refs/heads/feature=d ~feature/login=e",
                true,
            ),
            // git has a ref in two places after a `git gc`, and the file is the newer one.
            (
                &[("refs/heads/main", "c")],
                PACKED_REFS,
                "packed:heads/main=e",
                None,
                "refs/heads/main=c",
                false,
            ),
            // git packed the one here.
            (
                &[("packed-refs", "packed:heads/main=e")],
                main,
                "d",
                None,
                "~main=e",
                false,
            ),
            // The list: one that moved, one that both have, one that only this device has, one
            // that comes with a later commit, and one with a file of its own.
            (
                &[
                    (
                        "packed-refs",
                        "packed:heads/m=e tags/v=a heads/own=f heads/on=b heads/file=e",
                    ),
                    ("refs/heads/file", "d"),
                ],
                PACKED_REFS,
                "packed:heads/m=d tags/v=a heads/on=c heads/file=a",
                None,
                "refs/heads/file=d refs/heads/own=f ~m=e",
                true,
            ),
            // The new list has a branch where this one needs a folder.
            (
                &[("packed-refs", "packed:heads/a/b=e")],
                PACKED_REFS,
                "packed:heads/a=d",
                None,
                "~a/b=e",
                true,
            ),
            (
                &[("HEAD", "e")],
                "HEAD",
                "ref: refs/heads/main\n",
                None,
                "~detached=e",
                false,
            ),
            // A branch here leads to it.
            (
                &[("HEAD", "b"), ("refs/heads/main", "d")],
                "HEAD",
                "ref: refs/heads/main\n",
                None,
                "refs/heads/main=d",
                false,
            ),
            (
                &[
                    ("HEAD", "ref: refs/heads/main\n"),
                    ("worktrees/w/HEAD", "e"),
                ],
                "worktrees/w/HEAD",
                "f",
                None,
                "~detached-w=e",
                false,
            ),
        ];
        for (files, name, payload, synced, wanted, is_told) in cases {
            let here = Here::new(&[]);
            for (name, text) in files {
                match *text {
                    "LOG E" => here.write(name, &log("E1")),
                    text => here.write(name, text),
                }
            }
            for _ in 0..2 {
                let met = here.meets(name, payload, synced);
                let sorted = |refs: &str| {
                    let mut refs: Vec<String> = refs.split(' ').map(str::to_string).collect();
                    refs.sort();
                    refs
                };
                assert_eq!(sorted(&here.refs()), sorted(wanted), "{files:?} {payload}");
                assert_eq!(met.told.is_some(), is_told, "{files:?} {payload}");
                assert!(met.still_holds());
                let kept = met.kept.iter().all(|path| path.is_file());
                assert!(kept && !met.is_joined);
            }
            assert_eq!(leftovers(&here.git()), 0, "{files:?}");
        }
    }

    fn leftovers(git: &Path) -> usize {
        let prefix = vapor_shared::constants::provider::TEMP_FILE_PREFIX;
        let names = std::fs::read_dir(git).expect("the folder").flatten();
        let is_one = |name: String| name.starts_with(prefix);
        (names.filter(|entry| is_one(entry.file_name().to_string_lossy().into_owned()))).count()
    }

    /// The stash of this device is last also when its ref is packed. What the worker read has to
    /// be as it was at the landing: the reflog, the ref, and the list of the packed ones.
    #[test]
    fn a_reflog_is_joined_at_the_commit_that_the_ref_has_now() {
        let stash = "logs/refs/stash";
        for packed in [false, true] {
            let here = Here::new(&[(stash, &log("B2 C3"))]);
            match packed {
                true => here.write("packed-refs", "packed:stash=c"),
                false => here.write("refs/stash", "c"),
            }
            let there = log("A9");
            let met = here.meets(stash, &there, None);
            assert!(met.is_joined && met.told.is_some() && met.still_holds());
            let payload = std::fs::read(here.temp.path().join("payload")).expect("the payload");
            assert_eq!(moves(&payload), "A9 B2 C3");

            std::thread::sleep(std::time::Duration::from_millis(2));
            for name in [stash, "refs/stash", "packed-refs"] {
                let met = here.meets(stash, &there, None);
                assert!(met.still_holds());
                match name {
                    "refs/stash" => here.write(name, "b"),
                    "packed-refs" => here.write(name, "packed:stash=b heads/x=a"),
                    _ => here.write(name, &log("B2 C3 D4")),
                }
                let rests_on_it = packed || name != "packed-refs";
                assert_eq!(met.still_holds(), !rests_on_it, "{name}, packed: {packed}");
                here.write(stash, &log("B2 C3"));
                match packed {
                    true => {
                        let _ = std::fs::remove_file(here.git().join("refs/stash"));
                        here.write("packed-refs", "packed:stash=c");
                    }
                    false => here.write("refs/stash", "c"),
                }
            }
        }
    }

    /// The list of the packed refs is as another device sent it. Its row lost the time to a late
    /// report, and the content tells. Another list came since the question: the landing begins again.
    #[test]
    fn the_list_of_another_device_gives_no_name() {
        let here = Here::new(&[("packed-refs", "packed:heads/main=e")]);
        let list = here.git().join(PACKED_REFS);
        let algorithm = HashAlgorithm::Sha256;
        let hash = hash_hex_of_bytes_with(&std::fs::read(&list).expect("the list"), algorithm);
        let version = version_in(None, &list).expect("its version");
        let payload = here.temp.path().join("payload");
        std::fs::write(&payload, as_git_writes("d")).expect("write");
        for (came, sent_by_another, is_ours) in [
            (false, None, true),
            (true, None, false),
            (false, Some(hash), false),
            (false, Some("of an older list".to_string()), true),
        ] {
            let comes = Comes {
                pack: Some(Pack {
                    version,
                    came,
                    sent_by_another,
                }),
                ..here.comes("refs/heads/main", payload.clone())
            };
            let met = comes
                .meets(("hash", algorithm), None, &|| true)
                .expect("a read");
            assert!(met.still_holds());
            assert_eq!(!met.kept.is_empty(), is_ours);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        let old = here.comes("refs/heads/main", payload.clone());
        here.write("packed-refs", "packed:heads/main=f heads/x=a");
        let met = old
            .meets(("hash", algorithm), None, &|| true)
            .expect("a read");
        assert!(!met.still_holds());
    }

    /// Two refs have one size, and a disk can give both one time. What the ref says is asked again
    /// at the landing.
    #[test]
    fn a_ref_with_the_same_look_and_another_commit_is_another_one() {
        let main = "refs/heads/main";
        let here = Here::new(&[(main, "e")]);
        let mut met = here.meets(main, "d", None);
        assert!(met.still_holds());
        here.write(main, "f");
        met.rests_on = vec![(
            here.git().join(main),
            version_in(None, &here.git().join(main)),
        )];
        assert!(!met.still_holds());
    }

    /// The list of the stashes here has a line that nobody can read, or the one of the cloud has.
    /// It goes the way of each other file, and each stash that it names has a ref before that.
    #[test]
    fn each_stash_of_a_damaged_list_has_a_ref() {
        let name = "logs/refs/stash";
        for (own, there) in [
            (log("E1 F2"), "Bud1\n".to_string()),
            (log("E1") + "\0\0\0\n" + &log("F2"), log("A1")),
        ] {
            let here = Here::new(&[(name, &own), ("refs/stash", "f")]);
            let met = here.meets(name, &there, None);
            assert!(met.told.is_none() && !met.is_joined);
            assert_eq!(here.refs(), "~stash-2=e ~stash=f refs/stash=f");
        }
    }

    /// A ref that cannot be read can be the only name of a commit, so it stays, and the next name is
    /// taken.
    #[cfg(unix)]
    #[test]
    fn a_name_that_cannot_be_read_is_no_free_one() {
        use std::os::unix::fs::PermissionsExt;
        let (main, kept) = ("refs/heads/main", "refs/remotes/laptop/main");
        let here = Here::new(&[(main, "e"), (kept, "f")]);
        let path = here.git().join(kept);
        let mode = |bits| std::fs::Permissions::from_mode(bits);
        std::fs::set_permissions(&path, mode(0o000)).expect("the mode");
        let met = here.meets(main, "d", None);
        std::fs::set_permissions(&path, mode(0o644)).expect("the mode");
        assert!(met.told.is_some());
        let mut refs: Vec<String> = here.refs().split(' ').map(str::to_string).collect();
        refs.sort();
        assert_eq!(refs, ["refs/heads/main=e", "~main-2=e", "~main=f"]);
    }

    /// Nobody knows what a list says that cannot be read. So nothing takes a place, and the next
    /// try asks again.
    #[cfg(unix)]
    #[test]
    fn a_list_that_cannot_be_read_is_no_empty_one() {
        use std::os::unix::fs::PermissionsExt;
        let stash = "logs/refs/stash";
        let here = Here::new(&[
            ("packed-refs", "packed:heads/main=e stash=c"),
            (stash, &log("C1")),
        ]);
        let list = here.git().join(PACKED_REFS);
        std::fs::set_permissions(&list, std::fs::Permissions::from_mode(0o000)).expect("the mode");
        for (name, payload) in [("refs/heads/main", "d".to_string()), (stash, log("A1"))] {
            let of_the_cloud = here.temp.path().join("payload");
            std::fs::write(&of_the_cloud, as_git_writes(&payload)).expect("write");
            let comes = here.comes(name, of_the_cloud);
            let met = comes.meets(("hash", HashAlgorithm::Sha256), None, &|| true);
            let met = met.expect("a look");
            assert!(met.failure.is_some() && met.kept.is_empty(), "{name}");
        }
    }

    /// The commits of a file that nobody can read have no name to give. It goes the way of
    /// each other file, and no landing waits for it.
    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_read_holds_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let here = Here::new(&[("refs/heads/main", "e")]);
        let path = here.git().join("refs/heads/main");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("the mode");
        let met = here.meets("refs/heads/main", "d", None);
        assert!(met.still_holds() && met.told.is_none() && met.kept.is_empty());
    }

    /// With a last sync only the lines after it are new here. When the user removed one, the file
    /// does not begin as it did, and it goes as each file that both sides changed.
    #[test]
    fn a_line_that_was_removed_does_not_come_back_with_a_join() {
        let name = "logs/refs/stash";
        let last = log("A1 B2");
        for (own, wanted, refs) in [
            (
                last.clone() + &log_after('b', "C3"),
                Some("B2 E4 C3"),
                "refs/stash=c",
            ),
            // That list gets a copy, so each stash that only it names gets a ref.
            (log("A1 C3"), None, "~stash-2=a ~stash=c refs/stash=c"),
            (log("F3 C3"), None, "~stash-2=f ~stash=c refs/stash=c"),
        ] {
            let here = Here::new(&[(name, &own), ("refs/stash", "c")]);
            let there = here.temp.path().join("payload");
            // The other device dropped one, and has a new one.
            std::fs::write(&there, log("B2 E4")).expect("write");
            let algorithm = HashAlgorithm::Sha256;
            let hash = |text: &str| hash_hex_of_bytes_with(text.as_bytes(), algorithm);
            let comes = Comes {
                synced: Some(hash(&last)),
                ..here.comes(name, there.clone())
            };
            let row = SyncIndexEntry {
                path: here.git().join(name),
                content_hash: hash(&last),
                size_bytes: last.len() as u64,
                local_modified_at: None,
                local_number: None,
                local_changed_at: None,
                was_compared: false,
                remote_modified_at: None,
                last_op_id: String::new(),
                updated_at: std::time::SystemTime::UNIX_EPOCH,
                remote_id: None,
            };
            let of_the_cloud = hash(&log("B2 E4"));
            let met = comes.meets((&of_the_cloud, algorithm), Some(&row), &|| true);
            let met = met.expect("a read");
            assert_eq!(here.refs(), refs, "{own}");
            assert_eq!(met.is_joined, wanted.is_some(), "{own}");
            assert_eq!(met.told.is_some(), wanted.is_some(), "{own}");
            let payload = std::fs::read(&there).expect("the payload");
            assert_eq!(moves(&payload), wanted.unwrap_or("B2 E4"));
        }
    }

    /// A reflog that both have, or that the cloud has more of, lands as it is.
    #[test]
    fn a_reflog_with_nothing_of_its_own_goes_nowhere() {
        for there in ["A1 B2", "A1 B2 C3"] {
            let here = Here::new(&[("logs/HEAD", &log("A1 B2"))]);
            let met = here.meets("logs/HEAD", &log(there), None);
            assert!(!met.is_joined, "{there}");
        }
    }
}
