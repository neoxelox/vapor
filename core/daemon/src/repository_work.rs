//! What a worker does for a git repository whose state is not the same on both
//! sides: it reads both states, says what both sides get
//! ([`crate::repository_merge`]), gives each commit that would lose its last name a ref
//! under the name of its device, and carries it out.
//!
//! Each step can run again after the daemon was killed in the middle:
//!
//! 1. The commits that lose their name get their refs. The run ends here until all of
//!    them are in the cloud.
//! 2. A note says whose work tree goes on, so that a run after a kill goes on with
//!    it: by then the state here is a mix of the two.
//! 3. The files of a work tree that gives way go to the trash, in one folder.
//! 4. The refs with a file of their own come, then `packed-refs`, and then the old
//!    files go. So each name is there at each moment, in the one form or in the other.
//! 5. The rest comes, the index and then `HEAD` last.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use vapor_providers::{
    DownloadRequest, HashAlgorithm, Provider, RemoteEntry, RemoteEntryKind, RemotePath,
    TransferStep,
};
use vapor_shared::constants;

use crate::git_at_work::{GitLocks, RefLock};
use crate::git_index::index_in;
use crate::git_objects::Objects;
use crate::local_version::LocalVersion;
use crate::repository_merge::{Both, Clash, History, Last, Merged, Unsaid};
use crate::repository_state::{
    Content, PACKED_REFS, Refs, Side, Which, is_state, kept_after, kept_under, names_a_commit,
    packed, remotes_in, says_what_was_done,
};
use crate::root_identity::AdoptedLocalRoot;
use crate::trash::{LocalTrash, Takes};

/// The names of the two devices as their refs have them.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Names {
    pub here: String,
    pub there: String,
}

/// Where one device stands, for the question.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Stand {
    /// The branch, or `None` when `HEAD` is on no branch.
    pub branch: Option<String>,
    pub commit: String,
    pub subject: String,
    pub at: Option<SystemTime>,
    /// Something is staged, or git has to end something, so no commit has all of it.
    pub is_staged: bool,
}

/// Why the user cannot choose each device for now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Limit {
    /// A commit of the other device can still come. git fails over a ref to one that is not
    /// here, so it can get no name, and with either answer it would lose the one it has.
    ACommitIsAway,
    /// This is open here, and nothing comes into the `.git` until the user ends it.
    IsOpen(&'static str),
}

/// What a user can merge to have the work of both.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ToMerge {
    /// The ref with the last commit of the other device, as a user writes it.
    pub name: String,
    /// The two states say it themselves after that.
    pub ends_it: bool,
}

/// Two states over which only the user can decide.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Clashing {
    pub here: Stand,
    pub there: Stand,
    /// More than the branches that are checked out.
    pub others_differ: bool,
    pub to_merge: Option<ToMerge>,
    /// What the user does so that the two states say it themselves, or a first step to that.
    pub by_hand: String,
    pub limit: Option<Limit>,
}

/// What a look at both sides found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Look {
    /// The names were not known. Nothing was written.
    Named(Names),
    /// The cloud has nothing of the state of this repository any more.
    LeftTheCloud,
    /// The cloud names these commits, whose objects are not on this device yet.
    ObjectsAreMissing(BTreeSet<String>),
    /// The other device sent a part of its state, and the rest comes next. The text is the same
    /// as long as nothing more came.
    IsInTheMiddle(String),
    /// The two states say themselves what both sides get.
    IsClear(Names),
    /// Both have work that the other one lacks.
    BothHaveCommits(Box<Clashing>),
}

/// A file of the state after an answer, against the one in the cloud.
#[derive(Clone, Debug)]
pub(crate) enum After {
    /// The same on both sides.
    Same {
        cloud: RemoteEntry,
        hash: String,
        here: LocalVersion,
    },
    /// This device has another one, which goes up over the one of the cloud.
    GoesUp { over: Option<(RemoteEntry, String)> },
    /// Only the cloud has it, and it goes.
    Leaves { cloud: RemoteEntry, hash: String },
}

/// The refs that keep the commits of a device, each with its commit.
pub(crate) type Kept = BTreeMap<PathBuf, String>;

/// The state of both sides is one again on this device.
#[derive(Clone, Debug)]
pub(crate) struct Settled {
    pub files: Vec<(PathBuf, After)>,
    /// The refs for the commits that lost their name.
    pub kept: Kept,
    /// The refs of an earlier look that went, because the state leads to their commits.
    pub dropped: Vec<PathBuf>,
    /// What stays in the cloud alone.
    pub left: Vec<PathBuf>,
    /// The side whose work tree both have now.
    pub work_tree: Which,
}

/// How far a run came.
#[derive(Clone, Debug)]
pub(crate) enum Step {
    /// These refs keep the commits that lose their name. They have to be in the cloud before a
    /// name goes away anywhere, so nothing else was written.
    Keeps(Kept),
    Settled(Settled),
}

#[derive(Debug)]
pub(crate) enum Failure {
    /// git works in the repository, or a program holds one of its locks.
    Busy,
    /// Something changed since the look that said which state goes to both.
    Changed,
    /// A commit of the other device is not here, so no ref can keep it.
    ACommitIsMissing,
    Cloud(vapor_providers::ProviderError),
    Disk(io::Error),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::AlreadyExists => Self::Busy,
            _ => Self::Disk(error),
        }
    }
}

impl From<vapor_providers::ProviderError> for Failure {
    fn from(error: vapor_providers::ProviderError) -> Self {
        Self::Cloud(error)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => write!(f, "git works in the repository"),
            Self::Changed => write!(f, "something changed since the last look"),
            Self::ACommitIsMissing => write!(f, "a commit of the other device is not here yet"),
            Self::Cloud(error) => write!(f, "the cloud did not give the state: {:?}", error.kind),
            Self::Disk(error) => write!(f, "a file could not be read or written: {error}"),
        }
    }
}

/// The state in the cloud, with each file on this device.
struct Cloud {
    side: Side,
    objects: BTreeMap<String, (RemoteEntry, String)>,
}

/// Tells a run that the daemon ends. git refuses each command while a lock of Vapor stays, so
/// none is taken after that.
#[derive(Debug, Default)]
pub(crate) struct Stops(Mutex<bool>);

impl Stops {
    fn has_not_come(&self) -> io::Result<()> {
        match *self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            true => Err(io::Error::other("the daemon ends")),
            false => Ok(()),
        }
    }

    fn take_locks(&self, git: &Path) -> io::Result<GitLocks> {
        let has_come = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match *has_come {
            true => Err(io::Error::other("the daemon ends")),
            false => GitLocks::take(git),
        }
    }

    /// The daemon ends. Gives back when no run holds a lock in `git`: each one ends before its
    /// next write.
    pub(crate) fn come(&self, git: &Path) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
        crate::git_at_work::wait_for_the_locks_of(git, LOCKS_END_WITHIN);
    }
}

/// A read of a large index under the locks takes less.
const LOCKS_END_WITHIN: Duration = Duration::from_secs(5);

/// One repository, for one run on a worker.
pub(crate) struct Work {
    /// The git folder on this device and in the cloud.
    pub git: PathBuf,
    pub there: RemotePath,
    pub local_root: PathBuf,
    pub device_id: String,
    pub names: Option<Names>,
    /// What this question wrote before: only such a ref can take another commit.
    pub kept: Kept,
    /// Those of them that the cloud has too.
    pub in_the_cloud: BTreeSet<PathBuf>,
    /// Names of such refs that have another commit in the cloud.
    pub taken: BTreeSet<PathBuf>,
    /// What git has open here, begun on this device.
    pub open_here: Option<&'static str>,
    /// The daemon ends, and nothing more is written.
    pub stops: Arc<Stops>,
    pub provider: Arc<dyn Provider>,
    pub algorithm: HashAlgorithm,
    pub root: Option<AdoptedLocalRoot>,
    /// The content of each file of the state that says what was done, when both sides
    /// were the same last. By the name in the git folder.
    pub synced: BTreeMap<String, String>,
    pub trash: Option<Arc<LocalTrash>>,
    pub now: SystemTime,
    /// A test stops the daemon at this change of a file.
    #[cfg(test)]
    pub pause: Option<Arc<tests::Pause>>,
    /// What a test does after the state of the cloud came and before the locks.
    #[cfg(test)]
    pub before_the_locks: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// A test ends the run before this change of a file, as a kill does.
    #[cfg(test)]
    pub ends_before: std::sync::atomic::AtomicIsize,
}

/// For how long nothing came that a look waits for.
#[derive(Clone, Debug, Default)]
pub(crate) struct Waited {
    /// No object is on its way, and these commits stay away.
    pub for_commits: BTreeSet<String>,
    /// The other device went off in the middle, after it sent this ([`Look::IsInTheMiddle`]).
    pub for_the_rest: Option<String>,
}

impl Work {
    /// The folder for what comes and what goes. It is in the git folder, so that
    /// each rename stays on one volume, and its name is one that nothing syncs.
    fn folder(&self) -> PathBuf {
        let prefix = constants::provider::TEMP_FILE_PREFIX;
        self.git.join(format!("{prefix}repository"))
    }

    fn root_is_there(&self) -> bool {
        self.root.as_ref().is_none_or(AdoptedLocalRoot::is_there)
    }

    /// Looks at both sides. When both have work that the other one lacks, the commits
    /// of each device get their refs.
    pub(crate) fn look(&self, waited: &Waited) -> Result<(Look, Kept), Failure> {
        self.in_a_clean_folder(|| {
            let cloud = self.cloud()?;
            if cloud.side.files.is_empty() {
                return Ok((Look::LeftTheCloud, Kept::new()));
            }
            let here = Side::here(&self.git)?;
            let objects = Objects::of(&self.git);
            let mut both = self.both(&here, &cloud, &objects)?;
            // A device sends its reflog before its branch, and `HEAD` last.
            let is_sent = match cloud.side.files.contains_key("HEAD") {
                true => self.is_news_of_a_device(&cloud, "logs/HEAD"),
                false => (cloud.objects.keys()).any(|name| self.is_news_of_a_device(&cloud, name)),
            };
            let log = cloud.objects.get("logs/HEAD");
            let sent = log.map(|(_, hash)| hash.clone()).unwrap_or_default();
            if is_sent
                && waited.for_the_rest.as_ref() != Some(&sent)
                && cloud.side.is_in_the_middle(&both.refs[1])?
            {
                return Ok((Look::IsInTheMiddle(sent), self.kept.clone()));
            }
            let missing = match commits_that_stay_away(&both, &objects, waited) {
                Ok(missing) => missing,
                Err(missing) => {
                    return Ok((Look::ObjectsAreMissing(missing), self.kept.clone()));
                }
            };
            both.unsaid.commits = self.nowhere(&both, &cloud, &missing)?;
            let known = self.names.clone();
            let names = known.unwrap_or_else(|| self.names_of(&cloud));
            let clash = match self.merged(&both, &objects, None)? {
                // A commit that loses its name needs a ref, and git fails over one to a commit
                // that it does not have.
                Ok(merged) => {
                    let needs_a_missing_one = {
                        let wanted = wanted_refs(&both, &merged, &names, &objects);
                        let wanted = wanted.iter().flat_map(|(_, refs)| refs.values());
                        let mut needed = merged.refs.all().chain(wanted);
                        needed.any(|commit| missing.contains(commit))
                    };
                    if !needs_a_missing_one {
                        return Ok((Look::IsClear(names), self.kept.clone()));
                    }
                    None
                }
                Err(clash) => Some(clash),
            };
            // A ref takes its name from them, so they are stored before the first one.
            if self.names.is_none() {
                return Ok((Look::Named(names), Kept::new()));
            }
            let refs = &both.refs;
            let of_here = kept_under(&names.here, &refs[0], &refs[1]);
            let mut of_there = kept_under(&names.there, &refs[1], &refs[0]);
            of_there.retain(|_, commit| !both.unsaid.commits.contains(commit));
            let mut written = self.keep_the_commits(&objects, &names.here, of_here)?.0;
            let of_there = self.keep_the_commits(&objects, &names.there, of_there)?.0;
            written.extend(of_there.clone());
            let remotes = self.git.join("refs/remotes");
            let known = |side: Which, commit: &String| {
                let of_the_side = remotes.join(match side {
                    Which::Here => &names.here,
                    Which::There => &names.there,
                });
                let is_it = |(path, of): &(&PathBuf, &String)| {
                    *of == commit && path.starts_with(&of_the_side)
                };
                let kept = (written.iter().find(is_it))
                    .and_then(|(path, _)| path.strip_prefix(&remotes).ok())
                    .map(|path| path.to_string_lossy().replace('\\', "/"));
                let id = || commit.get(..SHORT_ID).unwrap_or(commit).to_string();
                (!missing.contains(commit)).then(|| kept.unwrap_or_else(id))
            };
            let history =
                |from: &str, is_it: &dyn Fn(&str) -> bool| objects.first_in_history(from, is_it);
            let by_hand = what_ends(clash.as_ref(), &both, &history, known)?;
            let here = self.stand_of(&both, Which::Here)?;
            let there = self.stand_of(&both, Which::There)?;
            let comes = |commit: &String| !both.unsaid.commits.contains(commit);
            let others_differ = others_differ(&both.refs, [&here, &there]);
            let limit = match missing.iter().any(comes) {
                true => Some(Limit::ACommitIsAway),
                false => self.open_here.map(Limit::IsOpen),
            };
            // With two branches checked out a merge does not say which one both get.
            let may_merge = limit.is_none() && here.branch == there.branch;
            let to_merge = match may_merge {
                true => self.to_merge(both, &objects, [&here, &there], &of_there)?,
                false => None,
            };
            let clashing = Clashing {
                here,
                there,
                others_differ,
                to_merge,
                by_hand,
                limit,
            };
            Ok((Look::BothHaveCommits(Box::new(clashing)), written))
        })
    }

    /// Where the device with this state stands: its branch, and its last commit with
    /// the words and the time that the reflog has.
    fn stand_of(&self, both: &Both<'_>, of: Which) -> io::Result<Stand> {
        let (side, refs) = (both.sides[of as usize], &both.refs[of as usize]);
        let read = |name: &str| -> io::Result<String> {
            let Some(path) = side.files.get(name) else {
                return Ok(String::new());
            };
            Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned())
        };
        let head = read("HEAD")?;
        let head = head.trim();
        let full = head.strip_prefix("ref: ");
        let commit = full.map_or(Some(head), |name| {
            refs.commits.get(name).map(String::as_str)
        });
        let commit = commit.unwrap_or_default().to_string();
        let reflog = read("logs/HEAD")?;
        let line = reflog.lines().rfind(|line| {
            let is_of_it = line.split(' ').nth(1) == Some(commit.as_str());
            is_of_it && line.contains("\tcommit")
        });
        let (subject, at) = line.and_then(subject_and_time).unwrap_or_default();
        Ok(Stand {
            branch: full.map(|name| name.strip_prefix("refs/heads/").unwrap_or(name).to_string()),
            commit,
            subject,
            at,
            is_staged: !side
                .folders()
                .all(|folder| both.quiet[of as usize].contains(folder)),
        })
    }

    /// The last commit of the other device, when git can merge it into the branch that is
    /// checked out here. `kept` has the refs of its commits.
    fn to_merge(
        &self,
        mut both: Both<'_>,
        objects: &Objects,
        [here, there]: [&Stand; 2],
        kept: &Kept,
    ) -> Result<Option<ToMerge>, Failure> {
        const MERGE: &str = "the merge";
        let remotes = self.git.join("refs/remotes");
        let path = kept.iter().find(|(_, commit)| **commit == there.commit);
        let name = path.and_then(|(path, _)| path.strip_prefix(&remotes).ok());
        let (Some(name), Some(branch)) = (name, &here.branch) else {
            return Ok(None);
        };
        let is_there = |commit: &str| commit == there.commit;
        if objects.first_in_history(&here.commit, &is_there).is_some() {
            return Ok(None);
        }
        // git joins no two histories that begin apart.
        let of_there = RefCell::new(BTreeSet::new());
        objects.first_in_history(&there.commit, &|commit| {
            of_there.borrow_mut().insert(commit.to_string());
            false
        });
        let is_shared = |commit: &str| of_there.borrow().contains(commit);
        if objects.first_in_history(&here.commit, &is_shared).is_none() {
            return Ok(None);
        }
        // This device as it is then: all is committed, and its branch has both commits.
        let branch = format!("refs/heads/{branch}");
        both.refs[0].commits.insert(branch, MERGE.to_string());
        both.quiet[0].insert(String::new());
        both.same_index.remove("");
        both.hashes[0].insert("index".to_string(), MERGE.to_string());
        let history = |from: &str, is_it: &dyn Fn(&str) -> bool| match from == MERGE {
            true if is_it(MERGE) => Some(MERGE.to_string()),
            true => [here, there]
                .iter()
                .find_map(|stand| objects.first_in_history(&stand.commit, is_it)),
            false => objects.first_in_history(from, is_it),
        };
        let ends_it = self.merged_with(&both, &history, None)?.is_ok();
        let name = name.to_string_lossy().replace('\\', "/");
        Ok(Some(ToMerge { name, ends_it }))
    }

    fn both<'a>(
        &self,
        here: &'a Side,
        cloud: &'a Cloud,
        objects: &Objects,
    ) -> Result<Both<'a>, Failure> {
        let own = self.hashes_here(here)?;
        let of_the_cloud = cloud.objects.iter();
        let of_the_cloud = of_the_cloud.filter(|(name, _)| says_what_was_done(name));
        let of_the_cloud = of_the_cloud.map(|(name, (_, hash))| (name.clone(), hash.clone()));
        let sides = [here, &cloud.side];
        let hashes = [own, of_the_cloud.collect()];
        let unsaid = cloud.objects.keys().filter(|name| {
            says_what_was_done(name)
                && !self.synced.contains_key(*name)
                && self.sender_of(cloud, name).is_none()
        });
        let unsaid = Unsaid {
            files: unsaid.cloned().collect(),
            commits: BTreeSet::new(),
        };
        let refs = [Refs::of(here)?, unsaid.refs_of(&cloud.side)?];
        Ok(Both {
            answer: None,
            remotes: remotes_in(&self.config()),
            same_index: self.same_index(sides, &refs)?,
            unsaid,
            quiet: [
                self.quiet_folders(here, &refs[0], &hashes[0], objects)?,
                self.quiet_folders(&cloud.side, &refs[1], &hashes[1], objects)?,
            ],
            sides,
            refs,
            hashes,
        })
    }

    fn config(&self) -> String {
        let config = fs::read(self.git.join("config")).unwrap_or_default();
        String::from_utf8_lossy(&config).into_owned()
    }

    fn hashes_here(&self, here: &Side) -> io::Result<BTreeMap<String, String>> {
        let files = here
            .files
            .iter()
            .filter(|(name, _)| says_what_was_done(name));
        files
            .map(|(name, path)| Ok((name.clone(), self.hash_of(path)?)))
            .collect()
    }

    /// The other device of Vapor that wrote the file `name` in the cloud. `None` for one of
    /// this device, and for one that another program put there.
    fn sender_of<'a>(&self, cloud: &'a Cloud, name: &str) -> Option<&'a str> {
        let (entry, _) = cloud.objects.get(name)?;
        let device = crate::executor::device_of_an_op_id(entry.op_id.as_deref()?)?;
        (device != self.device_id).then_some(device)
    }

    /// Whether another device of Vapor wrote the file `name` in the cloud since the last sync.
    fn is_news_of_a_device(&self, cloud: &Cloud, name: &str) -> bool {
        let hash = cloud.objects.get(name).map(|(_, hash)| hash);
        self.sender_of(cloud, name).is_some() && self.synced.get(name) != hash
    }

    /// The commits of `missing` that nobody will send: no file that somebody wrote since the
    /// last sync, or that another device of Vapor sent, names them. What synced had its objects here, and git threw
    /// them away.
    fn nowhere(
        &self,
        both: &Both<'_>,
        cloud: &Cloud,
        missing: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>, Failure> {
        let mut nowhere = missing.clone();
        for name in cloud.side.files.keys().filter(|name| names_a_commit(name)) {
            if nowhere.is_empty() {
                break;
            }
            let hash = cloud.objects.get(name).map(|(_, hash)| hash);
            let is_new = self.synced.get(name) != hash
                && (self.synced.contains_key(name) || self.sender_of(cloud, name).is_some());
            if is_new {
                let text = cloud.side.text(name)?.unwrap_or_default();
                nowhere.retain(|commit| !text.contains(commit.as_str()));
            }
        }
        nowhere.retain(|commit| !both.refs[0].all().any(|own| own == commit));
        Ok(nowhere)
    }

    /// The work trees whose index has the same entries on both sides. A `git status` writes the
    /// file again, and changes only what it notes about the files.
    fn same_index(&self, sides: [&Side; 2], refs: &[Refs; 2]) -> io::Result<BTreeSet<String>> {
        let id_bytes = refs[0].all().next().map_or(20, |id| id.len() / 2);
        let entries = |side: &Side, name: &str| {
            let path = side.files.get(name)?;
            let most = constants::repository::INDEX_BYTES_AT_MOST;
            path.metadata().ok().filter(|found| found.len() <= most)?;
            let index = index_in(&fs::read(path).ok()?, id_bytes)?;
            (!index.is_unfinished && index.is_whole).then_some(index.entries)
        };
        let folders = sides[0].folders().filter(|folder| {
            let is_open = sides.iter().any(|side| side.has_an_open_operation(folder));
            let name = format!("{folder}index");
            let of_both = sides.map(|side| entries(side, &name));
            !is_open && of_both[0].is_some() && of_both[0] == of_both[1]
        });
        Ok(folders.map(str::to_string).collect())
    }

    /// The work trees of a side in which no operation is open and nothing is staged. An
    /// index that is as it synced last is the work of nobody.
    fn quiet_folders(
        &self,
        side: &Side,
        refs: &Refs,
        hashes: &BTreeMap<String, String>,
        objects: &Objects,
    ) -> Result<BTreeSet<String>, Failure> {
        let mut quiet = BTreeSet::new();
        for folder in side.folders() {
            if side.has_an_open_operation(folder) {
                continue;
            }
            let name = format!("{folder}index");
            let hash = hashes.get(&name);
            let is_as_last = hash.is_some() && hash == self.synced.get(&name);
            let is_quiet = match side.files.get(&name) {
                Some(_) if is_as_last => true,
                Some(path) => {
                    let head = refs.head_of(side, folder)?;
                    self.is_of_its_commit(path, head.as_deref(), objects)
                }
                None => true,
            };
            if is_quiet {
                quiet.insert(folder.to_string());
            }
        }
        Ok(quiet)
    }

    /// Whether the index at `path` has the files of the commit `head`, and nothing more.
    /// What cannot be read can be work.
    fn is_of_its_commit(&self, path: &Path, head: Option<&str>, objects: &Objects) -> bool {
        let most = constants::repository::INDEX_BYTES_AT_MOST;
        let answer = || {
            let content = fs::metadata(path).ok().filter(|found| found.len() <= most);
            let content = content.and_then(|_| fs::read(path).ok())?;
            let tree = match head {
                Some(commit) => Some(objects.commit(commit)?.0),
                None => None,
            };
            let id_bytes = tree.as_ref().map_or(20, |tree| tree.len() / 2);
            index_in(&content, id_bytes)?.is_of(tree.as_deref(), &|tree| objects.tree(tree))
        };
        answer() == Some(true)
    }

    /// The side whose work tree goes on by what the two states say now.
    #[cfg(test)]
    fn says(&self) -> Option<Which> {
        let said = self.in_a_clean_folder(|| {
            let (cloud, objects) = (self.cloud()?, Objects::of(&self.git));
            let here = Side::here(&self.git)?;
            self.merged(&self.both(&here, &cloud, &objects)?, &objects, None)
        });
        said.expect("a look").ok().map(|merged| merged.work_tree)
    }

    fn merged(
        &self,
        both: &Both<'_>,
        objects: &Objects,
        choice: Option<Which>,
    ) -> Result<Result<Merged, Clash>, Failure> {
        let history =
            |from: &str, is_it: &dyn Fn(&str) -> bool| objects.first_in_history(from, is_it);
        self.merged_with(both, &history, choice)
    }

    fn merged_with(
        &self,
        both: &Both<'_>,
        history: History<'_>,
        choice: Option<Which>,
    ) -> Result<Result<Merged, Clash>, Failure> {
        let algorithm = self.algorithm;
        let last = Last {
            files: &self.synced,
            hash_of: &|bytes| vapor_providers::filesystem::hash_hex_of_bytes_with(bytes, algorithm),
        };
        Ok(both.merged(&last, history, choice)?)
    }

    /// Gives this device what both sides get, and says what is left to do in the cloud. With
    /// no `choice` of the user, the two states have to say it themselves, also now.
    /// `waited` is of the look before.
    pub(crate) fn settle(
        &self,
        choice: Option<Which>,
        names: &Names,
        waited: &Waited,
    ) -> Result<Step, Failure> {
        self.in_a_clean_folder(|| {
            let open_before = open_in(&Side::here(&self.git)?);
            let cloud = self.cloud()?;
            // The project left the cloud since the look. That says nothing about its branches.
            if cloud.side.files.is_empty() {
                return Err(Failure::Changed);
            }
            if let Some(step) = self.keep_what_is_here(&cloud, choice, names, waited)? {
                return Ok(step);
            }
            // Everything after this sees the last commit of the user, and none
            // comes until the end.
            #[cfg(test)]
            if let Some(act) = self.before_the_locks.lock().expect("the hook").take() {
                act();
            }
            let _locks = self.stops.take_locks(&self.git)?;
            // A stop waits for the locks from here on.
            self.next_change()?;
            let here = Side::here(&self.git)?;
            if choice == Some(Which::There) && !open_in(&here).is_subset(&open_before) {
                return Err(Failure::Busy);
            }
            let objects = Objects::of(&self.git);
            let (both, merged) = self.decide(&here, &cloud, &objects, choice, waited)?;
            let is_a_choice = self.began_with().or(choice).is_some();
            let (kept, are_there_too) = self.keep_lost_commits(&both, &merged, names, &objects)?;
            if !are_there_too {
                return Ok(Step::Keeps(kept));
            }
            self.note_the_beginning(merged.work_tree)?;
            if merged.other_had_work || is_a_choice {
                let (gives_way, device) = match merged.work_tree {
                    Which::Here => (&cloud.side, &names.there),
                    Which::There => (&here, &names.here),
                };
                self.to_the_trash(gives_way, &merged, device)?;
            }
            self.write(&here, &merged)?;
            Ok(Step::Settled(Settled {
                left: self.left(&cloud, &merged),
                files: self.after(&cloud, &merged)?,
                dropped: self.drop_what_is_named(&kept, &merged, &objects)?,
                kept,
                work_tree: merged.work_tree,
            }))
        })
    }

    fn decide<'a>(
        &self,
        here: &'a Side,
        cloud: &'a Cloud,
        objects: &Objects,
        answer: Option<Which>,
        waited: &Waited,
    ) -> Result<(Both<'a>, Merged), Failure> {
        let mut both = self.both(here, cloud, objects)?;
        both.answer = answer;
        let missing = commits_that_stay_away(&both, objects, waited);
        let missing = missing.map_err(|_| Failure::ACommitIsMissing)?;
        both.unsaid.commits = self.nowhere(&both, cloud, &missing)?;
        // It would lose its name on the device that has it.
        let comes = |commit: &String| !both.unsaid.commits.contains(commit);
        if answer.is_some() && missing.iter().any(comes) {
            return Err(Failure::ACommitIsMissing);
        }
        // A run after a kill goes on with the side of the one before.
        let choice = self.began_with().or(answer);
        let merged = self.merged(&both, objects, choice)?;
        let merged = merged.map_err(|_| Failure::Changed)?;
        if merged.refs.all().any(|commit| missing.contains(commit)) {
            return Err(Failure::ACommitIsMissing);
        }
        Ok((both, merged))
    }

    /// The end of a run in which this device keeps each of its files. Somebody can work here, and
    /// a lock of Vapor would fail their command, so this takes none and writes nothing here.
    /// `None` when something changes on this device.
    fn keep_what_is_here(
        &self,
        cloud: &Cloud,
        choice: Option<Which>,
        names: &Names,
        waited: &Waited,
    ) -> Result<Option<Step>, Failure> {
        if self.began_with().is_some() {
            return Ok(None);
        }
        let here = Side::here(&self.git)?;
        let objects = Objects::of(&self.git);
        let (both, merged) = self.decide(&here, cloud, &objects, choice, waited)?;
        let stays = |(name, path): (&String, &PathBuf)| match merged.files.get(name) {
            Some(content) => holds(content, path),
            None => !merged.removes(name),
        };
        let is_all_here = merged
            .files
            .keys()
            .all(|name| here.files.contains_key(name))
            && here.files.iter().all(stays);
        if !is_all_here {
            return Ok(None);
        }
        let (kept, are_there_too) = self.keep_lost_commits(&both, &merged, names, &objects)?;
        if !are_there_too {
            return Ok(Some(Step::Keeps(kept)));
        }
        let files = self.after(cloud, &merged)?;
        let is_at_work = ["refs", "worktrees"]
            .iter()
            .any(|name| crate::git_at_work::is_locked(&self.git.join(name)));
        if is_at_work {
            return Err(Failure::Busy);
        }
        let is_as_before =
            Side::here(&self.git)? == here && self.hashes_here(&here)? == both.hashes[0];
        if !is_as_before {
            return Err(Failure::Changed);
        }
        if merged.other_had_work || choice.is_some() {
            self.to_the_trash(&cloud.side, &merged, &names.there)?;
        }
        Ok(Some(Step::Settled(Settled {
            files,
            left: self.left(cloud, &merged),
            dropped: self.drop_what_is_named(&kept, &merged, &objects)?,
            kept,
            work_tree: merged.work_tree,
        })))
    }

    /// Gives each commit that loses its name a ref. The second value says whether they are in
    /// the cloud too: there can be another one of the same name, and then it gets another name.
    fn keep_lost_commits(
        &self,
        both: &Both<'_>,
        merged: &Merged,
        names: &Names,
        objects: &Objects,
    ) -> Result<(Kept, bool), Failure> {
        let mut kept = Kept::new();
        for (device, wanted) in wanted_refs(both, merged, names, objects) {
            let (written, all_are_here) = self.keep_the_commits(objects, device, wanted)?;
            if !all_are_here {
                return Err(Failure::ACommitIsMissing);
            }
            kept.extend(written);
        }
        let are_there_too = kept.keys().all(|path| self.in_the_cloud.contains(path));
        Ok((kept, are_there_too))
    }

    fn left(&self, cloud: &Cloud, merged: &Merged) -> Vec<PathBuf> {
        let left = cloud.objects.keys();
        let left = left.filter(|name| merged.leaves_alone(name));
        left.map(|name| self.git.join(name)).collect()
    }

    /// The note of a run that began to write, for a run after a kill.
    fn note(&self) -> PathBuf {
        note_in(&self.git)
    }

    fn began_with(&self) -> Option<Which> {
        serde_json::from_slice(&fs::read(self.note()).ok()?).ok()
    }

    /// Whether a run of `git` began to write and did not come to its end.
    pub(crate) fn began(git: &Path) -> bool {
        note_in(git).symlink_metadata().is_ok()
    }

    fn note_the_beginning(&self, work_tree: Which) -> Result<(), Failure> {
        if self.began_with().is_none() {
            let text = serde_json::to_vec(&work_tree).map_err(io::Error::other)?;
            self.put(&self.note(), &text)?;
        }
        Ok(())
    }

    /// The state of both is recorded, and the note has no more use.
    pub(crate) fn forget_the_note(git: &Path) {
        let _ = fs::remove_file(note_in(git));
    }

    fn in_a_clean_folder<T>(&self, act: impl FnOnce() -> Result<T, Failure>) -> Result<T, Failure> {
        if !self.root_is_there() {
            return Err(Failure::Disk(crate::root_identity::not_the_adopted_root()));
        }
        let folder = self.folder();
        crate::executor::verify_within_local_root(&self.local_root, &folder)
            .map_err(|_| Failure::Disk(io::ErrorKind::NotFound.into()))?;
        // One that a killed run left. It holds copies alone.
        let clean = || match fs::remove_dir_all(&folder) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
        clean()?;
        fs::create_dir(&folder)?;
        let done = act();
        #[cfg(test)]
        if self.ends_before.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            return done;
        }
        let _ = clean();
        done
    }

    /// Before each change of a file outside the folder of the run.
    fn next_change(&self) -> io::Result<()> {
        #[cfg(test)]
        if let Some(pause) = &self.pause {
            pause.wait_for_the_stop(&self.stops);
        }
        self.stops.has_not_come()?;
        #[cfg(test)]
        {
            match self.ends_before.load(Relaxed) {
                0 => return Err(io::Error::other("the daemon was killed")),
                left => self.ends_before.store(left - 1, Relaxed),
            }
            if self.ends_before.load(Relaxed) == 0 {
                return Err(io::Error::other("the daemon was killed"));
            }
        }
        Ok(())
    }

    /// The device that wrote the state in the cloud, and the names for the refs of
    /// both.
    fn names_of(&self, cloud: &Cloud) -> Names {
        let config = self.config();
        let written_by = |name: &str| self.sender_of(cloud, name).map(str::to_string);
        let mut writers = ["logs/HEAD", "HEAD", "index"]
            .into_iter()
            .filter_map(written_by);
        let there = writers
            .next()
            .or_else(|| cloud.objects.keys().find_map(|name| written_by(name)));
        let here = crate::repository_state::name_for(&self.device_id, &config);
        let there = there.unwrap_or_else(|| constants::repository::UNKNOWN_DEVICE.to_string());
        let mut there = crate::repository_state::name_for(&there, &config);
        if there.eq_ignore_ascii_case(&here) {
            there.push_str("-2");
        }
        Names { here, there }
    }

    /// Reads the state in the cloud into the folder of this run. A file that is the
    /// same as the one here is not fetched.
    fn cloud(&self) -> Result<Cloud, Failure> {
        let mut cloud = Cloud {
            side: Side::default(),
            objects: BTreeMap::new(),
        };
        let mut folders = vec![(self.there.clone(), String::new())];
        // Its device sends it before it removes the files of the refs in it. So it is read last:
        // a ref is in the one or in the other.
        let mut packed_refs = None;
        while let Some((at, prefix)) = folders.pop() {
            let entries = match self.provider.enumerate(&at) {
                Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => continue,
                entries => entries?,
            };
            for entry in entries {
                let Some(name) = entry.path.file_name().map(|name| format!("{prefix}{name}"))
                else {
                    continue;
                };
                match entry.kind {
                    RemoteEntryKind::Directory => {
                        if is_state(&format!("{name}/x")) {
                            folders.push((entry.path.clone(), format!("{name}/")));
                        }
                    }
                    RemoteEntryKind::File if name == PACKED_REFS => {
                        packed_refs = Some(entry.path.clone());
                    }
                    RemoteEntryKind::File if is_state(&name) && !name.ends_with(".lock") => {
                        self.add(&mut cloud, name, entry)?;
                    }
                    _ => {}
                }
            }
        }
        if let Some(path) = packed_refs
            && let Some(entry) = self.provider.stat(&path)?
        {
            self.add(&mut cloud, PACKED_REFS.to_string(), entry)?;
        }
        Ok(cloud)
    }

    fn add(&self, cloud: &mut Cloud, name: String, entry: RemoteEntry) -> Result<(), Failure> {
        let to = self.folder().join("cloud").join(&name);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        let hash = self.fetch(&entry, &self.git.join(&name), &to)?;
        cloud.side.files.insert(name.clone(), to);
        cloud.objects.insert(name, (entry, hash));
        Ok(())
    }

    fn fetch(&self, entry: &RemoteEntry, here: &Path, to: &Path) -> Result<String, Failure> {
        if let Some(hash) = &entry.content_hash
            && fs::symlink_metadata(here).is_ok_and(|found| found.len() == entry.size_bytes)
            && self.hash_of(here)? == *hash
        {
            fs::copy(here, to)?;
            // It can have changed right after the first read.
            if self.hash_of(to)? == *hash {
                return Ok(hash.clone());
            }
            fs::remove_file(to)?;
        }
        let mut session = self.provider.begin_download(DownloadRequest {
            remote_path: entry.path.clone(),
            destination: to.to_path_buf(),
        })?;
        loop {
            let bytes = session.step_bytes().max(1);
            if let TransferStep::Completed(outcome) = session.step(bytes)? {
                return Ok(outcome.content_hash);
            }
        }
    }

    fn hash_of(&self, path: &Path) -> io::Result<String> {
        vapor_providers::filesystem::hash_hex_of_file_with(path, self.algorithm)
    }

    /// Writes the refs `wanted`, which keep commits of `device`. A ref that is there takes
    /// another commit when this question wrote it, or when the new commit has the old one in its
    /// history. Any other one can be the only name of its commit, so a ref with a number comes
    /// next to it. The second value says whether each commit is here: git fails over a ref to
    /// one that it does not have.
    fn keep_the_commits(
        &self,
        objects: &Objects,
        device: &str,
        wanted: BTreeMap<String, String>,
    ) -> Result<(Kept, bool), Failure> {
        let mut written = Kept::new();
        let mut all_are_here = true;
        // The refs of this device say that git has the commit.
        let is_own = (self.names.as_ref()).is_some_and(|names| names.here == device);
        let packed_here = fs::read_to_string(self.git.join("packed-refs")).unwrap_or_default();
        let packed_here: BTreeMap<&str, &str> = packed(&packed_here).collect();
        for (name, commit) in wanted {
            if !is_own && !objects.has(&commit) && !objects.are_at_another_place_too() {
                all_are_here = false;
                continue;
            }
            for name in names_like(&name) {
                let path = self.git.join(&name);
                if !self.has_room_for(&path) || self.taken.contains(&path) {
                    continue;
                }
                let found = fs::read_to_string(&path).unwrap_or_default();
                let found = match found.trim() {
                    "" => packed_here.get(name.as_str()).copied().unwrap_or_default(),
                    found => found,
                };
                let gives_way = found.is_empty()
                    || self.kept.get(&path).is_some_and(|own| own == found)
                    || objects
                        .first_in_history(&commit, &|commit| commit == found)
                        .is_some();
                if gives_way {
                    // One that git packed has no file, and only a file goes to the cloud.
                    if found != commit || !path.is_file() {
                        self.put(&path, format!("{commit}\n").as_bytes())?;
                    }
                    written.insert(path, commit);
                    break;
                }
            }
        }
        Ok((written, all_are_here))
    }

    /// Removes the refs that an earlier look wrote and that keep nothing any more: the state
    /// of both names their commit, or leads to it.
    fn drop_what_is_named(
        &self,
        kept: &Kept,
        merged: &Merged,
        objects: &Objects,
    ) -> Result<Vec<PathBuf>, Failure> {
        let old = self
            .kept
            .iter()
            .filter(|(path, _)| !kept.contains_key(*path));
        let old: Kept = old
            .map(|(path, commit)| (path.clone(), commit.clone()))
            .collect();
        if old.is_empty() {
            return Ok(Vec::new());
        }
        let commits: BTreeSet<String> = old.values().cloned().collect();
        let named = objects.led_to(merged.refs.all().cloned(), &commits);
        let mut dropped = Vec::new();
        for (path, commit) in old {
            let is_as_written = fs::read_to_string(&path).is_ok_and(|found| found.trim() == commit);
            if named.contains(&commit) && is_as_written {
                self.next_change()?;
                fs::remove_file(&path)?;
                dropped.push(path);
            }
        }
        Ok(dropped)
    }

    /// Puts `content` at `path` in one step, and durably.
    fn put(&self, path: &Path, content: &[u8]) -> io::Result<()> {
        let staged = self.folder().join("next");
        let mut file = fs::File::create(&staged)?;
        io::Write::write_all(&mut file, content)?;
        vapor_platform::fs_ops::make_durable(&file)?;
        drop(file);
        self.next_change()?;
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        fs::rename(&staged, path)?;
        // The name is on the disk too before anything goes.
        #[cfg(unix)]
        if let Some(folder) = path.parent() {
            vapor_platform::fs_ops::make_durable(&fs::File::open(folder)?)?;
        }
        Ok(())
    }

    /// Whether a file can be at `path`: no folder has the name, and no file has the
    /// name of a folder above it. A ref of an earlier question can.
    fn has_room_for(&self, path: &Path) -> bool {
        let above = path
            .ancestors()
            .skip(1)
            .take_while(|above| *above != self.git);
        let is_a_file = |path: &Path| fs::symlink_metadata(path).is_ok_and(|found| !found.is_dir());
        !path.is_dir() && !above.into_iter().any(is_a_file)
    }

    /// Gives a copy of each file that goes to the trash, all in one folder.
    fn to_the_trash(&self, gives_way: &Side, merged: &Merged, device: &str) -> Result<(), Failure> {
        let Some(trash) = self.trash.as_ref().filter(|trash| trash.settings().enabled) else {
            return Ok(());
        };
        let folder = self.folder().join(format!("git-state-of-{device}"));
        let mut has_one = false;
        for (name, path) in &gives_way.files {
            let stays = match merged.files.get(name) {
                Some(content) => holds(content, path),
                None => !merged.removes(name),
            };
            if !stays {
                let to = folder.join(name);
                fs::create_dir_all(to.parent().unwrap_or(&folder))?;
                fs::copy(path, to)?;
                has_one = true;
            }
        }
        if has_one && let (Some(project), Some(name)) = (self.git.parent(), folder.file_name()) {
            self.next_change()?;
            trash.discard_recorded_as(
                &folder,
                &project.join(name),
                Takes::WhatIsThere,
                constants::trash::REASON_REPLACED,
                self.now,
                &|| self.root_is_there(),
            )?;
        }
        Ok(())
    }

    /// Makes the state on this device the merged one.
    fn write(&self, here: &Side, merged: &Merged) -> Result<(), Failure> {
        let mut refs = Vec::new();
        let mut packed = None;
        let mut rest = Vec::new();
        for (name, content) in &merged.files {
            let is_there = here
                .files
                .get(name)
                .is_some_and(|path| holds(content, path));
            match name.as_str() {
                _ if is_there => {}
                "packed-refs" => packed = Some((name, content)),
                name if name.starts_with("refs/") => refs.push((name, content)),
                name => rest.push((name, content)),
            }
        }
        // A ref whose place an old one has is new here, so its commit has no name to lose.
        let has_room = |(name, _): &(&str, &Content)| self.has_room_for(&self.git.join(name));
        let (first, later): (Vec<_>, Vec<_>) = refs.into_iter().partition(has_room);
        for (name, content) in first {
            self.replace(name, content)?;
        }
        if let Some((name, content)) = packed {
            self.replace(name, content)?;
        }
        for (name, path) in &here.files {
            if !merged.files.contains_key(name) && merged.removes(name) {
                let _lock = RefLock::take(path)?;
                self.next_change()?;
                fs::remove_file(path)?;
                self.remove_the_empty_folders_above(path);
            }
        }
        rest.sort_by_key(|(name, _)| match *name {
            "HEAD" => 2,
            "index" => 1,
            _ => 0,
        });
        for (name, content) in later.into_iter().chain(rest) {
            self.replace(name, content)?;
        }
        Ok(())
    }

    fn replace(&self, name: &str, content: &Content) -> Result<(), Failure> {
        let path = self.git.join(name);
        let content = match content {
            Content::Of(from) => fs::read(from)?,
            Content::Commit(commit) => format!("{commit}\n").into_bytes(),
            Content::Text(text) => text.clone().into_bytes(),
        };
        let _lock = RefLock::take(&path)?;
        self.put(&path, &content)?;
        Ok(())
    }

    fn remove_the_empty_folders_above(&self, path: &Path) {
        let refs = ["refs/heads", "refs/tags", "logs/refs"].map(|name| self.git.join(name));
        for folder in path.ancestors().skip(1) {
            let is_a_part_of_a_name = refs
                .iter()
                .any(|top| folder != top && folder.starts_with(top));
            if !is_a_part_of_a_name || vapor_platform::fs_ops::remove_empty_folder(folder).is_err()
            {
                return;
            }
        }
    }

    /// Compares each file with the one of the cloud.
    fn after(&self, cloud: &Cloud, merged: &Merged) -> Result<Vec<(PathBuf, After)>, Failure> {
        let mut files = Vec::new();
        for name in merged.files.keys() {
            let path = self.git.join(name);
            let found = fs::symlink_metadata(&path)?;
            let hash = self.hash_of(&path)?;
            let over = cloud.objects.get(name).cloned();
            let after = match (over, LocalVersion::of(&found)) {
                (Some((cloud, there)), Some(here)) if there == hash => {
                    After::Same { cloud, hash, here }
                }
                (over, _) => After::GoesUp { over },
            };
            files.push((path, after));
        }
        for (name, (entry, hash)) in &cloud.objects {
            if !merged.files.contains_key(name) && merged.removes(name) {
                let after = After::Leaves {
                    cloud: entry.clone(),
                    hash: hash.clone(),
                };
                files.push((self.git.join(name), after));
            }
        }
        Ok(files)
    }
}

/// The refs that each device needs for the commits that lose their name.
fn wanted_refs<'a>(
    both: &Both<'_>,
    merged: &Merged,
    names: &'a Names,
    objects: &Objects,
) -> [(&'a String, BTreeMap<String, String>); 2] {
    let wanted = |device: &str, refs: &Refs| {
        let led_to = |from: Vec<String>, lost: &BTreeSet<String>| objects.led_to(from, lost);
        kept_after(device, refs, &merged.refs, led_to)
    };
    let [here, there] = &both.refs;
    let mut of_there = wanted(&names.there, there);
    of_there.retain(|_, commit| !merged.need_no_ref.contains(commit));
    [
        (&names.here, wanted(&names.here, here)),
        (&names.there, of_there),
    ]
}

/// Whether a name that both sides have differs, besides the branches that are checked out.
fn others_differ([here, there]: &[Refs; 2], stands: [&Stand; 2]) -> bool {
    let checked_out = stands.map(|stand| stand.branch.as_ref());
    let is_another = |name: &str| {
        let branch = name.strip_prefix("refs/heads/");
        branch.is_none_or(|branch| !checked_out.iter().flatten().any(|name| *name == branch))
    };
    let mut names = here.commits.iter();
    let has_two_stashes = !here.stash.is_empty() && !there.stash.is_empty();
    has_two_stashes && here.stash != there.stash
        || names.any(|(name, commit)| {
            is_another(name) && there.commits.get(name).is_some_and(|other| other != commit)
        })
}

/// The folders of a side in which git has to end something.
fn open_in(side: &Side) -> BTreeSet<String> {
    let folders = side.folders();
    let open = folders.filter(|folder| side.has_an_open_operation(folder));
    open.map(str::to_string).collect()
}

/// The commits that the state in the cloud names, and that git here does not have, once nobody
/// waits for them any more. Those that this device names too are for git here to find. `Err`
/// when one of them can still come.
fn commits_that_stay_away(
    both: &Both<'_>,
    objects: &Objects,
    waited: &Waited,
) -> Result<BTreeSet<String>, BTreeSet<String>> {
    let own: BTreeSet<&String> = both.refs[0].all().collect();
    let missing = both.refs[1].all().filter(|commit| !own.contains(commit));
    let missing: BTreeSet<String> = missing
        .filter(|commit| !objects.has(commit))
        .cloned()
        .collect();
    if !missing.is_subset(&waited.for_commits) {
        return Err(missing);
    }
    // git reads objects at another place too, and nobody looks for them there.
    Ok(match objects.are_at_another_place_too() {
        true => BTreeSet::new(),
        false => missing,
    })
}

/// The word `text` for a shell. git allows `&`, `;`, and `$` in the name of a branch.
pub(crate) fn for_a_shell(text: &str) -> String {
    let is_plain = |c: char| c.is_alphanumeric() || "._/-+@%:=,".contains(c);
    match text.chars().all(is_plain) {
        true => text.to_string(),
        false => format!("'{}'", text.replace('\'', r"'\''")),
    }
}

/// How many letters of an id a user reads.
const SHORT_ID: usize = 10;

/// What the user can do about a clash. `known` gives the name of a commit of
/// a side, and `None` when it is not here. With no clash, such a commit is what the two
/// states need.
fn what_ends(
    clash: Option<&Clash>,
    both: &Both<'_>,
    history: History<'_>,
    known: impl Fn(Which, &String) -> Option<String>,
) -> io::Result<String> {
    let has_not_come = "A commit of the other device did not come yet".to_string();
    let name = match clash {
        None => return Ok(has_not_come),
        Some(Clash::Unclear) => {
            let does = "Vapor cannot compare one of its refs. Give it the same commit on both";
            return Ok(does.to_string());
        }
        Some(Clash::NoRoom(one, other)) => {
            let [one, other] = [one, other].map(|name| {
                let names = ["refs/heads/", "refs/"];
                let short = names.iter().find_map(|folder| name.strip_prefix(folder));
                short.unwrap_or(name)
            });
            return Ok(format!(
                "Git cannot keep `{one}` next to `{other}`. Rename one of them"
            ));
        }
        Some(Clash::WorkTree(folder)) => {
            let place = match folder.trim_end_matches('/').rsplit_once('/') {
                Some((_, name)) => format!("its linked worktree `{name}`"),
                None => "it".to_string(),
            };
            let head = format!("{folder}HEAD");
            let heads = [both.sides[0].text(&head)?, both.sides[1].text(&head)?];
            let is_open = [0, 1].map(|at| heads[at].is_some() && !both.quiet[at].contains(folder));
            let first = format!("Commit or reset what is open in {place}");
            return Ok(match (&heads, is_open) {
                // A linked worktree of one side alone, whose branch the other one moved.
                ([Some(_), None], _) => {
                    format!("Remove {place}, or reset it to the last commit of its branch")
                }
                ([None, _], _) => format!(
                    "Remove {place} on the other device, or reset it to the last commit of its branch"
                ),
                (_, [true, false]) => format!("{first} here"),
                (_, [false, true]) => format!("{first} on the other device"),
                (_, [true, true]) => format!("{first} on both"),
                ([here, there], [false, false]) if here != there => {
                    format!("Check out the same branch in {place} on both")
                }
                (_, [false, false]) => {
                    format!("Commit in {place}, or reset it to the commit of the other device")
                }
            });
        }
        Some(Clash::Name(name)) if name == "refs/stash" => {
            return Ok("Both have a new stash. Pop or drop the one here".to_string());
        }
        Some(Clash::Name(name)) => name,
    };
    let [here, there] = both.refs.each_ref().map(|refs| refs.commits.get(name));
    let branch = name.strip_prefix("refs/heads/");
    let (what, takes) = match (branch, name.strip_prefix("refs/tags/")) {
        (Some(branch), _) => (
            format!("The branch `{branch}`"),
            format!("git branch {}", for_a_shell(branch)),
        ),
        (_, Some(tag)) => (
            format!("The tag `{tag}`"),
            format!("git tag -f {}", for_a_shell(tag)),
        ),
        _ => (
            format!("The ref `{name}`"),
            format!("git update-ref {}", for_a_shell(name)),
        ),
    };
    let Some(there) = there else {
        return Ok(format!(
            "{what} was changed here and deleted on the other device. Delete it here too, or make it there again"
        ));
    };
    // After a `git reset` there, the commit there is an older one, and to merge it does nothing.
    let went_back = here.is_some_and(|here| history(here, &|commit| commit == there).is_some());
    let known = |side, commit| known(side, commit).map(|name| for_a_shell(&name));
    let own = here.and_then(|here| known(Which::Here, here));
    let Some(there) = known(Which::There, there) else {
        return Ok(has_not_come);
    };
    let branch = branch.map(for_a_shell);
    let head = both.sides[0].text("HEAD")?.unwrap_or_default();
    let is_checked_out = head.trim().strip_prefix("ref: ") == Some(name.as_str());
    // The files of the other device are here already, and git merges over no open file.
    let first = "Commit what is open in it, then run";
    Ok(match (here, branch) {
        (None, _) => format!(
            "{what} was deleted here and changed on the other device. Run `{takes} {there}`, or delete it there too"
        ),
        (Some(_), Some(branch)) if went_back => {
            let own = own.unwrap_or_default();
            let goes_back = match is_checked_out {
                true => format!("git reset --keep {there}"),
                false => format!("git branch -f {branch} {there}"),
            };
            format!(
                "{what} went back on the other device. Run `{goes_back}` to do the same, or `git merge {own}` there"
            )
        }
        (Some(_), Some(_)) if is_checked_out => format!("{first} `git merge {there}`"),
        (Some(_), Some(branch)) => {
            format!("{first} `git switch {branch}` and `git merge {there}`")
        }
        (Some(_), None) => {
            format!(
                "{what} is another one on the other device. Run `{takes} {there}` to take that one"
            )
        }
    })
}

/// The place of the note of a run that began to write.
fn note_in(git: &Path) -> PathBuf {
    let prefix = constants::provider::TEMP_FILE_PREFIX;
    git.join(format!("{prefix}repository-note"))
}

/// The names for the ref `refs/remotes/<device>/a/b`, the first choice first: that
/// one, `a-b`, `a-b-2`, and so on.
fn names_like(name: &str) -> impl Iterator<Item = String> {
    let of_the_device = name.splitn(4, '/').take(3).collect::<Vec<_>>().join("/");
    let short = name
        .splitn(4, '/')
        .nth(3)
        .unwrap_or_default()
        .replace('/', "-");
    let flat = format!("{of_the_device}/{short}");
    let numbered = {
        let flat = flat.clone();
        (2..).map(move |number| format!("{flat}-{number}"))
    };
    [name.to_string(), flat].into_iter().chain(numbered)
}

/// Whether the file at `path` has this content.
fn holds(content: &Content, path: &Path) -> bool {
    let Ok(found) = fs::read(path) else {
        return false;
    };
    match content {
        Content::Of(other) => fs::read(other).is_ok_and(|other| other == found),
        Content::Commit(commit) => found.trim_ascii_end() == commit.as_bytes(),
        Content::Text(text) => found == text.as_bytes(),
    }
}

/// `<old> <new> <name> <mail> <seconds> <zone>\tcommit: <subject>`
fn subject_and_time(line: &str) -> Option<(String, Option<SystemTime>)> {
    let (who, what) = line.split_once('\t')?;
    let subject = what.split_once(": ")?.1.trim().to_string();
    let seconds = who.rsplit(' ').nth(1)?.parse::<u64>().ok();
    let at = seconds
        .and_then(|seconds| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds)));
    Some((subject, at))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::git_index::for_tests::index_with;
    use crate::git_objects::for_tests::{write_commit, write_tree};
    use crate::trash::TrashSettings;
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use vapor_providers::FilesystemProvider;
    use vapor_providers::tags::OpIdTagStore;

    /// Holds a run before one of its changes until the daemon ends.
    #[derive(Debug, Default)]
    pub(crate) struct Pause {
        left: AtomicIsize,
        is_there: AtomicBool,
    }

    impl Pause {
        pub(super) fn wait_for_the_stop(&self, stops: &Stops) {
            if self.left.fetch_sub(1, Ordering::SeqCst) == 0 {
                self.is_there.store(true, Ordering::SeqCst);
                while stops.has_not_come().is_ok() {
                    std::thread::yield_now();
                }
            }
        }
    }

    pub(crate) fn id(letter: char) -> String {
        letter.to_string().repeat(40)
    }

    /// Two devices with the commit `a` on `main`. This one, `laptop`, committed `b`
    /// after it, and `desktop` committed `c`, which is in the cloud. Each has more
    /// that only its state names.
    pub(crate) struct Fixture {
        pub(crate) temp: tempfile::TempDir,
        pub(crate) provider: Arc<dyn Provider>,
        pub(crate) trash: Arc<LocalTrash>,
        kept: Kept,
        sent: BTreeSet<PathBuf>,
        /// The state that both sides had last.
        synced: BTreeMap<String, String>,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            let temp = tempfile::TempDir::new().expect("temp dir");
            for folder in ["local/app/.git", "cloud/app/.git"] {
                fs::create_dir_all(temp.path().join(folder)).expect("folder");
            }
            let provider = FilesystemProvider::new();
            let cloud_root = temp.path().join("cloud");
            (provider.ensure_cloud_root(&cloud_root.to_string_lossy())).expect("the cloud root");
            let trash = LocalTrash::new(
                "default",
                temp.path().join("trash"),
                TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            );
            let fixture = Self {
                temp,
                provider: Arc::new(provider),
                trash: Arc::new(trash),
                kept: Kept::new(),
                sent: BTreeSet::new(),
                synced: BTreeMap::new(),
            };
            for (commit, parents) in [("a", ""), ("b", "a"), ("c", "a"), ("5", "a"), ("6", "a")] {
                fixture.commit(commit, parents);
            }
            let content = id('1');
            write_tree(&fixture.git(), &id('9'), &[(0o100_644, "a.txt", &content)]);
            assert!(Objects::of(&fixture.git()).has(&id('b')));
            fixture.state(
                "local",
                &[
                    ("HEAD", "ref: refs/heads/main\n"),
                    ("index", "of the laptop, with a staged file"),
                    ("refs/heads/main", "b"),
                    ("logs/HEAD", &reflog("ab")),
                    ("logs/refs/heads/main", &reflog("ab")),
                    ("refs/heads/own", "5"),
                    ("worktrees/one/HEAD", "5"),
                    ("worktrees/one/index", "of the worktree"),
                ],
            );
            fixture.state(
                "cloud",
                &[
                    ("HEAD", "ref: refs/heads/main\n"),
                    ("index", "of the desktop"),
                    ("packed-refs", &format!("{} refs/heads/main\n", id('c'))),
                    ("logs/HEAD", &reflog("ac")),
                    ("logs/refs/heads/main", &reflog("ac")),
                    ("refs/heads/topic/x", "6"),
                    ("ORIG_HEAD", "a"),
                ],
            );
            fixture
        }

        pub(crate) fn git(&self) -> PathBuf {
            self.temp.path().join("local/app/.git")
        }

        pub(crate) fn cloud_git(&self) -> PathBuf {
            self.temp.path().join("cloud/app/.git")
        }

        pub(crate) fn commit(&self, commit: &str, parents: &str) {
            let ids: Vec<String> = parents.chars().map(id).collect();
            let commit = id(commit.chars().next().expect("a letter"));
            write_commit(&self.git(), &commit, &ids);
        }

        /// Writes an index with this one file. The tree of each commit has `a.txt` with
        /// the content `1`.
        pub(crate) fn index(&self, side: &str, name: &str, content: char) {
            let index = index_with(2, &[(0o100_644, "a.txt", content, 0)], None);
            self.bytes(side, name, &index);
        }

        /// The state here is the one that both sides had last.
        pub(crate) fn both_are_in_step(&mut self) {
            let here = Side::here(&self.git()).expect("the state");
            let algorithm = self.provider.content_hash_algorithm();
            let hash = |path| vapor_providers::filesystem::hash_hex_of_file_with(path, algorithm);
            let files = here
                .files
                .iter()
                .filter(|(name, _)| says_what_was_done(name));
            self.synced = files
                .map(|(name, path)| (name.clone(), hash(path).expect("a hash")))
                .collect();
        }

        /// The side whose work tree goes on, or `None` for a question.
        fn says(&mut self) -> Option<Which> {
            let said = self.work(-1).says();
            let is_clear = match self.look() {
                Look::IsClear(_) => true,
                Look::BothHaveCommits(_) => false,
                other => panic!("{other:?}"),
            };
            assert_eq!(said.is_some(), is_clear);
            said
        }

        /// Another program puts files of a state into the cloud: no device sent them.
        pub(crate) fn another_program_writes(&self, files: &[(&str, &str)]) {
            let caps = vapor_platform::NativeFilesystemCapabilities::for_current_host();
            let tags = OpIdTagStore::new(Arc::new(caps));
            for (name, text) in files {
                let path = self.write("cloud", name, text_of(text).as_bytes());
                tags.remove(&path).expect("no tag");
            }
        }

        fn write(&self, side: &str, name: &str, content: &[u8]) -> PathBuf {
            let path = self.temp.path().join(side).join("app/.git").join(name);
            fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
            fs::write(&path, content).expect("write");
            path
        }

        /// Writes files of the state. A letter alone stands for the id of a commit.
        pub(crate) fn state(&self, side: &str, files: &[(&str, &str)]) {
            for (name, text) in files {
                self.bytes(side, name, text_of(text).as_bytes());
            }
        }

        fn bytes(&self, side: &str, name: &str, content: &[u8]) {
            let path = self.write(side, name, content);
            if side == "cloud" {
                let caps = vapor_platform::NativeFilesystemCapabilities::for_current_host();
                let tags = OpIdTagStore::new(Arc::new(caps));
                tags.write_op_id(&path, "desktop-p01020304-op7-a0-t1")
                    .expect("tag");
            }
        }

        /// A run that began to write the work tree of `side` was stopped.
        pub(crate) fn leave_the_note_of(&self, side: Which) -> PathBuf {
            let note = note_in(&self.git());
            let text = serde_json::to_vec(&side).expect("the side");
            fs::write(&note, text).expect("the note");
            note
        }

        fn work(&self, ends_before: isize) -> Work {
            Work {
                git: self.git(),
                there: RemotePath::new("app/.git").expect("a path"),
                local_root: self.temp.path().join("local"),
                device_id: "laptop".to_string(),
                names: Some(names()),
                kept: self.kept.clone(),
                in_the_cloud: self.sent.clone(),
                taken: BTreeSet::new(),
                open_here: None,
                stops: Arc::default(),
                pause: None,
                before_the_locks: Mutex::default(),
                provider: Arc::clone(&self.provider),
                algorithm: self.provider.content_hash_algorithm(),
                root: None,
                synced: self.synced.clone(),
                trash: Some(Arc::clone(&self.trash)),
                now: SystemTime::now(),
                ends_before: AtomicIsize::new(ends_before),
            }
        }

        /// The whole of an answer, or of what the two states say, as the tick thread asks for
        /// it: what one step keeps is in the cloud at the next one. `ends_before` counts the
        /// changes of all steps.
        fn settle(
            &mut self,
            ends_before: isize,
            choice: Option<Which>,
        ) -> Result<Settled, Failure> {
            self.settle_after(ends_before, choice, &Waited::default())
        }

        fn settle_after(
            &mut self,
            ends_before: isize,
            choice: Option<Which>,
            waited: &Waited,
        ) -> Result<Settled, Failure> {
            let mut left = ends_before;
            loop {
                let work = self.work(left);
                match work.settle(choice, &names(), waited)? {
                    Step::Settled(settled) => return Ok(settled),
                    Step::Keeps(kept) => {
                        assert!(kept.keys().any(|path| !self.sent.contains(path)));
                        self.sent.extend(kept.keys().cloned());
                        self.kept.extend(kept);
                    }
                }
                left = work.ends_before.load(Ordering::Relaxed);
            }
        }

        fn look(&mut self) -> Look {
            let (look, kept) = self.work(-1).look(&Waited::default()).expect("a look");
            self.kept = kept;
            look
        }

        fn refs(&self) -> Refs {
            Refs::of(&Side::here(&self.git()).expect("the state")).expect("refs")
        }

        /// Every commit that a ref of this device leads to, those of remotes too.
        fn named(&self) -> BTreeSet<String> {
            let mut named: BTreeSet<String> = self.refs().all().cloned().collect();
            let mut folders = vec![self.git().join("refs/remotes")];
            while let Some(folder) = folders.pop() {
                for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                    if entry.path().is_dir() {
                        folders.push(entry.path());
                    } else {
                        let commit = fs::read_to_string(entry.path()).expect("a ref");
                        named.insert(commit.trim().to_string());
                    }
                }
            }
            named
        }

        pub(crate) fn text(&self, name: &str) -> String {
            fs::read_to_string(self.git().join(name)).unwrap_or_default()
        }
    }

    fn text_of(text: &str) -> String {
        match text.len() {
            1 => format!("{}\n", id(text.chars().next().expect("a letter"))),
            _ => text.to_string(),
        }
    }

    fn names() -> Names {
        Names {
            here: "laptop".to_string(),
            there: "desktop".to_string(),
        }
    }

    pub(crate) fn reflog(commits: &str) -> String {
        let mut old = '0';
        let mut lines = String::new();
        for new in commits.chars() {
            let ids = format!("{} {}", id(old), id(new));
            lines += &format!("{ids} A B <a@example.com> 1767000000 +0100\tcommit: The {new}\n");
            old = new;
        }
        lines
    }

    #[test]
    fn the_first_look_finds_the_other_device_and_the_next_one_shows_both() {
        let mut fixture = Fixture::new();
        let mut work = fixture.work(-1);
        work.names = None;
        assert_eq!(
            work.look(&Waited::default()).expect("a look").0,
            Look::Named(names())
        );
        assert!(!fixture.git().join("refs/remotes").exists());

        let stand = |commit: char| Stand {
            branch: Some("main".to_string()),
            commit: id(commit),
            subject: format!("The {commit}"),
            at: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_000_000)),
            is_staged: true,
        };
        let both = Clashing {
            here: stand('b'),
            there: stand('c'),
            others_differ: false,
            to_merge: to_merge("desktop/main", false),
            by_hand: "Commit what is open in it, then run `git merge desktop/main`".to_string(),
            limit: None,
        };
        assert_eq!(fixture.look(), Look::BothHaveCommits(Box::new(both)));
        for (name, commit) in [("laptop/main", 'b'), ("desktop/main", 'c')] {
            let name = format!("refs/remotes/{name}");
            assert_eq!(fixture.text(&name), format!("{}\n", id(commit)), "{name}");
        }
        let staging = fs::read_dir(fixture.git()).expect("the folder").flatten();
        let prefix = constants::provider::TEMP_FILE_PREFIX;
        let left = staging.filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix));
        assert_eq!(left.count(), 0, "nothing of the run stays");

        // The user commits on: the ref follows. A merge of the other one ends it.
        fixture.commit("d", "b");
        fixture.state(
            "local",
            &[("refs/heads/main", "d"), ("logs/HEAD", &reflog("abd"))],
        );
        assert!(matches!(fixture.look(), Look::BothHaveCommits(_)));
        assert_eq!(fixture.text("refs/remotes/laptop/main").trim(), id('d'));
        fixture.commit("e", "dc");
        fixture.state("local", &[("refs/heads/main", "e")]);
        // `desktop` has the branch `topic/x` too. It stays a branch, so nothing of
        // it is missing.
        // What is staged there would be missing, and what cannot be read can be work.
        assert!(matches!(fixture.look(), Look::BothHaveCommits(_)));
        fixture.index("cloud", "index", '2');
        assert!(matches!(fixture.look(), Look::BothHaveCommits(_)));
        fixture.index("cloud", "index", '1');
        assert_eq!(fixture.says(), Some(Which::Here));
        // Work on a branch that only `desktop` has is work that is missing here.
        let on_topic = [
            ("HEAD", "ref: refs/heads/topic/x\n"),
            ("logs/HEAD", &reflog("ac6")),
        ];
        fixture.state("cloud", &on_topic);
        assert!(matches!(fixture.look(), Look::BothHaveCommits(_)));
    }

    #[test]
    fn a_shell_takes_the_name_of_a_branch_as_one_word() {
        for (name, word) in [
            ("desktop/feature/login-2", "desktop/feature/login-2"),
            ("desktop/größer", "desktop/größer"),
            ("desktop/a&b", "'desktop/a&b'"),
            ("desktop/$(rm)", "'desktop/$(rm)'"),
            ("desktop/it's", r"'desktop/it'\''s'"),
        ] {
            assert_eq!(for_a_shell(name), word);
        }
    }

    fn to_merge(name: &str, ends_it: bool) -> Option<ToMerge> {
        Some(ToMerge {
            name: name.to_string(),
            ends_it,
        })
    }

    /// The user gets the command that joins the work, and no promise that it does not keep.
    #[test]
    fn the_merge_is_of_the_last_commit_and_says_whether_it_ends_the_question() {
        // What each case changes, the refs that the state has then, and what to merge.
        type Files<'a> = &'a [(&'a str, &'a str)];
        let tag = [("refs/tags/v1", "b")];
        let cases: [(&str, Files<'_>, Files<'_>, char, Option<ToMerge>); 7] = [
            ("one branch", &[], &[], '1', to_merge("desktop/main", true)),
            (
                "staged there",
                &[],
                &[],
                '2',
                to_merge("desktop/main", false),
            ),
            (
                "a tag too",
                &tag,
                &[("refs/tags/v1", "c")],
                '1',
                to_merge("desktop/main", false),
            ),
            (
                "an older ref",
                &[("refs/remotes/desktop/main", "5")],
                &[],
                '1',
                to_merge("desktop/main-2", true),
            ),
            (
                "it is here",
                &[("refs/heads/main", "e"), ("logs/HEAD", "")],
                &tag,
                '1',
                None,
            ),
            (
                "nothing in common",
                &[("refs/heads/main", "f")],
                &[],
                '1',
                None,
            ),
            (
                "two branches",
                &[("HEAD", "ref: refs/heads/own\n")],
                &[],
                '1',
                None,
            ),
        ];
        for (what, here, there, staged_there, wanted) in cases {
            let mut fixture = Fixture::new();
            fixture.commit("e", "bc");
            fixture.commit("f", "");
            fixture.index("local", "index", '2');
            fixture.index("cloud", "index", staged_there);
            fixture.state("local", here);
            fixture.state("cloud", there);
            if what == "it is here" {
                fixture.state("local", &[("refs/tags/v1", "5")]);
            }
            let Look::BothHaveCommits(clashing) = fixture.look() else {
                panic!("no question: {what}");
            };
            assert_eq!(clashing.to_merge, wanted, "{what}");
            let has_two_tags = ["a tag too", "it is here"].contains(&what);
            assert_eq!(clashing.others_differ, has_two_tags, "{what}");
        }
    }

    /// The user began a merge between the answer and its first write.
    #[test]
    fn an_answer_writes_nothing_into_a_merge_that_just_began() {
        let mut fixture = Fixture::new();
        fixture.look();
        let work = fixture.work(-1);
        let merge = fixture.git().join("MERGE_HEAD");
        *work.before_the_locks.lock().expect("the hook") = Some(Box::new(move || {
            fs::write(&merge, id('c')).expect("a merge begins");
        }));
        let answer = work.settle(Some(Which::There), &names(), &Waited::default());
        assert!(matches!(answer, Err(Failure::Busy)), "{answer:?}");
        assert_eq!(fixture.text("refs/heads/main").trim(), id('b'));
    }

    #[test]
    fn a_commit_that_is_not_here_gets_no_ref_and_stops_the_answer_that_needs_one() {
        let mut fixture = Fixture::new();
        let object = fixture
            .git()
            .join("objects")
            .join("cc")
            .join("c".repeat(38));
        fs::remove_file(object).expect("the object did not come yet");
        let c = BTreeSet::from([id('c')]);
        assert_eq!(fixture.look(), Look::ObjectsAreMissing(c.clone()));
        let waited = Waited {
            for_commits: c,
            ..Waited::default()
        };
        let (look, _) = fixture.work(-1).look(&waited).expect("a look");
        assert!(matches!(look, Look::BothHaveCommits(_)));
        assert!(!fixture.git().join("refs/remotes/desktop/main").exists());
        let waits = [
            (Which::Here, &Waited::default()),
            (Which::There, &Waited::default()),
            (Which::There, &waited),
        ];
        for (answer, waited) in waits {
            let answer = fixture.settle_after(-1, Some(answer), waited);
            assert!(matches!(answer, Err(Failure::ACommitIsMissing)));
        }
        // `HEAD` goes last, so the other device can be in the middle of its first sync.
        let cloud = fixture.temp.path().join("cloud/app/.git");
        fs::remove_file(cloud.join("HEAD")).expect("it is not there yet");
        assert!(matches!(fixture.look(), Look::IsInTheMiddle(_)));
        fixture
            .settle(-1, Some(Which::There))
            .expect_err("no commit `c`");
        assert!(fixture.git().join("HEAD").is_file());
        fs::remove_dir_all(cloud).expect("it leaves");
        assert_eq!(fixture.look(), Look::LeftTheCloud);
    }

    /// An ignore rule hid the reflogs and a branch from the version before, and the cloud has a
    /// copy of them from long ago. git here packed the branch and threw its old commit away.
    /// The state of this device stays, wherever the daemon is killed, and the cloud gets it.
    #[test]
    fn a_part_that_was_hidden_does_not_go_back_to_an_old_copy() {
        let branch = "refs/heads/build/first";
        let hidden = [
            (branch, "e"),
            ("logs/refs/heads/build/first", &reflog("ae")),
            ("logs/HEAD", &reflog("ae")),
        ];
        let packed = format!("{} {branch}\n", id('b'));
        let own_log = reflog("5b");
        let after_the_update = || {
            let mut fixture = Fixture::new();
            for git in [fixture.git(), fixture.cloud_git()] {
                for name in [
                    "logs",
                    "refs/heads",
                    "worktrees",
                    "ORIG_HEAD",
                    "packed-refs",
                ] {
                    let path = git.join(name);
                    let _ = fs::remove_dir_all(&path).or_else(|_| fs::remove_file(&path));
                }
            }
            for side in ["local", "cloud"] {
                fixture.index(side, "index", '1');
                fixture.state(side, &[("refs/heads/main", "a"), ("packed-refs", &packed)]);
            }
            fixture.both_are_in_step();
            fixture.state("local", &[("logs/HEAD", &own_log)]);
            fixture.another_program_writes(&hidden);
            fixture
        };
        let waited = Waited {
            for_commits: BTreeSet::from([id('e')]),
            ..Waited::default()
        };
        let mut fixture = after_the_update();
        assert_eq!(
            fixture.look(),
            Look::ObjectsAreMissing(waited.for_commits.clone())
        );
        let (look, _) = fixture.work(-1).look(&waited).expect("a look");
        assert!(matches!(look, Look::IsClear(_)), "{look:?}");
        for kill in 0.. {
            let mut fixture = after_the_update();
            let first = fixture.settle_after(kill, None, &waited);
            let is_done = first.is_ok();
            let settled = match first {
                Ok(settled) => settled,
                Err(_) => (fixture.settle_after(-1, None, &waited)).expect("after the kill"),
            };
            let refs = fixture.refs();
            assert_eq!(refs.commits[branch], id('b'), "{kill}");
            assert!(
                !fixture.git().join(branch).exists(),
                "{kill}: git packed it"
            );
            assert_eq!(fixture.text("logs/HEAD"), own_log, "{kill}");
            let old_log = fixture.git().join("logs").join(branch);
            assert!(!old_log.exists(), "{kill}: it names commits of long ago");
            assert!(!fixture.git().join("refs/remotes").exists(), "{kill}");
            let after = |name: &str| {
                let path = fixture.git().join(name);
                settled.files.iter().find(|(at, _)| *at == path)
            };
            let leaves = after(branch);
            assert!(
                matches!(leaves, Some((_, After::Leaves { .. }))),
                "{kill}: {leaves:?}"
            );
            let goes_up = after("logs/HEAD");
            assert!(
                matches!(goes_up, Some((_, After::GoesUp { over: Some(_) }))),
                "{kill}: {goes_up:?}"
            );
            if is_done {
                break;
            }
        }
    }

    /// The user amended a branch some months ago, and git dropped the reflog of that. The cloud
    /// has the branch from before, which no device sent. It stays where it is here, and the old
    /// commit gets a ref on both sides before its file in the cloud goes.
    #[test]
    fn a_branch_from_before_an_amend_does_not_come_back() {
        for has_staged_work in [false, true] {
            let mut fixture = only_the_other_one_works();
            for side in ["local", "cloud"] {
                fixture.state(
                    side,
                    &[("refs/heads/main", "b"), ("logs/HEAD", &reflog("b"))],
                );
            }
            fixture.both_are_in_step();
            fixture.synced.remove("refs/heads/main");
            fixture.another_program_writes(&[("refs/heads/main", "c")]);
            if has_staged_work {
                fixture.index("local", "index", '2');
            }
            let index = fs::read(fixture.git().join("index")).expect("the index");
            let settled = fixture.settle(-1, None).expect("nobody is asked");
            assert_eq!(fixture.text("refs/heads/main").trim(), id('b'));
            assert_eq!(fixture.text("refs/remotes/desktop/main").trim(), id('c'));
            assert_eq!(
                fs::read(fixture.git().join("index")).expect("the index"),
                index
            );
            let main = fixture.git().join("refs/heads/main");
            let goes_up = settled.files.iter().find(|(at, _)| *at == main);
            assert!(
                matches!(goes_up, Some((_, After::GoesUp { over: Some(_) }))),
                "{goes_up:?}"
            );
        }
    }

    /// git packs the refs that keep a commit too. No fetch brings them back, so they are in what
    /// both sides get, whichever `packed-refs` goes on.
    #[test]
    fn a_packed_ref_that_keeps_a_commit_stays_with_the_pack_of_the_other_side() {
        let mut fixture = only_the_other_one_works();
        let line = |commit, name: &str| format!("{} {name}\n", id(commit));
        let (kept, of_the_user) = ("refs/remotes/laptop/old", "refs/remotes/origin/main");
        fs::write(fixture.git().join("config"), "[remote \"origin\"]\n").expect("write");
        let own = line('5', kept) + &line('6', of_the_user);
        fixture.state("local", &[("packed-refs", &own)]);
        let (first, last) = (line('c', "refs/heads/main"), line('6', "refs/tags/v1"));
        let head = "# pack-refs with: peeled fully-peeled sorted \n";
        let there = format!("{head}{first}{last}^{}\n", id('a'));
        fixture.state("cloud", &[("packed-refs", &there)]);
        assert_eq!(fixture.says(), Some(Which::There));
        fixture.settle(-1, None).expect("the state");
        let wanted = format!("{head}{first}{}{last}^{}\n", line('5', kept), id('a'));
        assert_eq!(fixture.text("packed-refs"), wanted);
    }

    /// The daemon ends at each change that a run makes. When the stop is over, git finds no lock
    /// of Vapor.
    #[test]
    fn a_stop_at_each_step_leaves_no_lock() {
        fn locks_in(folder: &Path) -> Vec<PathBuf> {
            let mut found = Vec::new();
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                let path = entry.path();
                match path.is_dir() {
                    true => found.extend(locks_in(&path)),
                    false if path.extension().is_some_and(|end| end == "lock") => found.push(path),
                    false => {}
                }
            }
            found
        }
        for step in 0.. {
            let fixture = only_the_other_one_works();
            let pause = Arc::new(Pause {
                left: AtomicIsize::new(step),
                is_there: AtomicBool::new(false),
            });
            let mut work = fixture.work(-1);
            work.pause = Some(Arc::clone(&pause));
            let stops = Arc::clone(&work.stops);
            let run = std::thread::spawn(move || {
                let done = work.settle(None, &names(), &Waited::default());
                done.is_ok()
            });
            while !run.is_finished() && !pause.is_there.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            stops.come(&fixture.git());
            assert_eq!(locks_in(&fixture.git()), Vec::<PathBuf>::new(), "{step}");
            let is_done = run.join().expect("no panic");
            assert_eq!(is_done, !pause.is_there.load(Ordering::SeqCst), "{step}");
            if is_done {
                assert!(step >= 5, "{step}");
                break;
            }
        }
    }

    /// Another program changed a `packed-refs` that synced before, and the pack with the commit of
    /// its new branch is still on the way. That is no copy of long ago, so the branch does not go.
    #[test]
    fn a_new_name_whose_commit_is_on_its_way_does_not_leave_the_cloud() {
        let mut fixture = only_the_other_one_works();
        let packed = |name: &str, commit| format!("{} refs/heads/{name}\n", id(commit));
        for side in ["local", "cloud"] {
            fixture.state(side, &[("packed-refs", &packed("own", '5'))]);
        }
        fixture.both_are_in_step();
        let more = packed("feature", 'e') + &packed("own", '5');
        fixture.another_program_writes(&[("packed-refs", &more)]);
        let waited = Waited {
            for_commits: BTreeSet::from([id('e')]),
            ..Waited::default()
        };
        let (look, _) = fixture.work(-1).look(&waited).expect("a look");
        assert!(matches!(look, Look::BothHaveCommits(_)), "{look:?}");
    }

    /// Both answers, with a kill before each change of a file and the same run
    /// again after it.
    #[test]
    fn an_answer_loses_no_commit_wherever_it_is_killed() {
        for winner in [Which::Here, Which::There] {
            let mut changes = 0;
            for kill in 1.. {
                let mut fixture = Fixture::new();
                fixture.look();
                let case = format!("{winner:?}, killed before change {kill}");
                let all: BTreeSet<String> = ['5', '6', 'b', 'c'].map(id).into();
                let first = fixture.settle(kill, Some(winner));
                let was_killed = first.is_err();
                if was_killed {
                    // The cloud has its state as it was until the end.
                    let mut named = fixture.named();
                    let cloud = fixture.temp.path().join("cloud/app/.git");
                    let there = Refs::of(&Side::here(&cloud).expect("the state")).expect("refs");
                    named.extend(there.all().cloned());
                    assert!(named.is_superset(&all), "{case}: in the middle {named:?}");
                    // The locks of a killed daemon stay.
                    for lock in ["index.lock", "HEAD.lock", "refs/heads/main.lock"] {
                        fs::write(fixture.git().join(lock), "vapor\n").expect("a lock");
                    }
                    // It knows nothing of the refs that it wrote.
                    fixture.kept = Kept::new();
                    fixture.sent.clear();
                    let next = fixture.settle(-1, Some(winner));
                    next.unwrap_or_else(|error| panic!("{case}: {error}"));
                }
                assert!(
                    fixture.named().is_superset(&all),
                    "{case}: {:?}",
                    fixture.named()
                );
                let refs = fixture.refs();
                let (main, index, other) = match winner {
                    Which::Here => ('b', "of the laptop, with a staged file", "desktop"),
                    Which::There => ('c', "of the desktop", "laptop"),
                };
                assert_eq!(refs.commits["refs/heads/main"], id(main), "{case}");
                assert_eq!(refs.commits["refs/heads/own"], id('5'), "{case}");
                assert_eq!(refs.commits["refs/heads/topic/x"], id('6'), "{case}");
                assert_eq!(fixture.text("index"), index, "{case}");
                assert_eq!(
                    fixture.text("worktrees/one/index"),
                    "of the worktree",
                    "{case}"
                );
                let kept = fixture.text(&format!("refs/remotes/{other}/main"));
                let of_the_other = if main == 'b' { 'c' } else { 'b' };
                assert_eq!(kept.trim(), id(of_the_other), "{case}");
                for lock in ["index.lock", "HEAD.lock", "packed-refs.lock"] {
                    assert!(!fixture.git().join(lock).exists(), "{case}: {lock}");
                }
                let entries = fixture.trash.list();
                assert!(
                    !entries.is_empty(),
                    "{case}: the other state is in the trash"
                );
                assert!(
                    entries
                        .iter()
                        .all(|entry| { entry.file_name == format!("git-state-of-{other}") })
                );
                if !was_killed {
                    changes = kill;
                    break;
                }
            }
            assert!(changes > 3, "{winner:?} changed only {changes} files");
        }
    }

    #[test]
    fn a_commit_between_the_answer_and_its_first_step_has_a_name() {
        let mut fixture = Fixture::new();
        fixture.look();
        fixture.commit("d", "b");
        fixture.state("local", &[("refs/heads/main", "d")]);
        fixture.settle(-1, Some(Which::There)).expect("the answer");
        assert_eq!(fixture.text("refs/remotes/laptop/main").trim(), id('d'));
        assert_eq!(fixture.refs().commits["refs/heads/main"], id('c'));
    }

    /// The trash has the whole state that gave way, and what the cloud still has to
    /// get is said.
    #[test]
    fn after_the_answer_the_cloud_gets_what_differs() {
        for winner in [Which::Here, Which::There] {
            let mut fixture = Fixture::new();
            fixture.look();
            let settled = fixture.settle(-1, Some(winner)).expect("the answer");
            let named = |wanted: fn(&After) -> bool| -> Vec<String> {
                let files = settled.files.iter().filter(|(_, after)| wanted(after));
                let git = fixture.git();
                let name = |path: &Path| path.strip_prefix(&git).expect("in it").to_path_buf();
                let names = files.map(|(path, _)| name(path).to_string_lossy().replace('\\', "/"));
                names.collect()
            };
            let goes_over = named(|after| matches!(after, After::GoesUp { over: Some(_) }));
            let is_new = named(|after| matches!(after, After::GoesUp { over: None }));
            let leaves = named(|after| matches!(after, After::Leaves { .. }));
            match winner {
                Which::Here => {
                    assert_eq!(goes_over, ["index", "logs/HEAD", "logs/refs/heads/main"]);
                    assert_eq!(is_new, ["refs/heads/main", "refs/heads/own"]);
                    assert_eq!(leaves, ["ORIG_HEAD"]);
                }
                Which::There => {
                    assert_eq!(goes_over, Vec::<String>::new());
                    assert_eq!(is_new, ["refs/heads/own"]);
                    assert_eq!(leaves, Vec::<String>::new());
                    assert!(
                        !fixture.git().join("refs/heads/main").exists(),
                        "it is packed"
                    );
                }
            }
            let own = match winner {
                Which::Here => "laptop",
                Which::There => "desktop",
            };
            let dropped = fixture.git().join(format!("refs/remotes/{own}/main"));
            assert_eq!(settled.dropped, std::slice::from_ref(&dropped));
            assert!(!dropped.exists());
        }
    }

    /// A question from some weeks ago left a ref that is the only name of a commit.
    #[test]
    fn a_ref_of_an_earlier_question_stays() {
        for (old, new) in [("main", "main-2"), ("main/x", "main-2")] {
            let mut fixture = Fixture::new();
            fixture.commit("e", "a");
            let old = format!("refs/remotes/laptop/{old}");
            fixture.state("local", &[(&old, "e")]);
            fixture.look();
            assert_eq!(fixture.text(&old).trim(), id('e'));
            let new = fixture.text(&format!("refs/remotes/laptop/{new}"));
            assert_eq!(new.trim(), id('b'), "{old}");
        }
        let names: Vec<String> = names_like("refs/remotes/laptop/a/b").take(3).collect();
        assert_eq!(
            names,
            ["a/b", "a-b", "a-b-2"].map(|name| format!("refs/remotes/laptop/{name}"))
        );
    }

    const PACKED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb refs/heads/packed\n";

    /// Both devices had the commit `a`, `desktop` works, and `laptop` has the same
    /// state with an index that an editor wrote again.
    fn only_the_other_one_works() -> Fixture {
        let mut fixture = Fixture::new();
        for side in ["local/app/.git", "cloud/app/.git"] {
            for name in ["refs", "logs", "worktrees", "packed-refs", "ORIG_HEAD"] {
                let path = fixture.temp.path().join(side).join(name);
                let _ = fs::remove_dir_all(&path);
                let _ = fs::remove_file(&path);
            }
        }
        for side in ["local", "cloud"] {
            fixture.state(
                side,
                &[
                    ("HEAD", "ref: refs/heads/main\n"),
                    ("refs/heads/main", "a"),
                    ("refs/heads/own", "5"),
                    ("logs/HEAD", &reflog("a")),
                    ("worktrees/one/HEAD", "ref: refs/heads/own\n"),
                ],
            );
            fixture.index(side, "index", '1');
            fixture.index(side, "worktrees/one/index", '1');
        }
        fixture.both_are_in_step();
        fixture.state(
            "cloud",
            &[("refs/heads/main", "c"), ("logs/HEAD", &reflog("ac"))],
        );
        // The same entries with another note about them.
        let again = index_with(4, &[(0o100_644, "a.txt", '1', 0)], None);
        fixture.bytes("local", "index", &again);
        fixture
    }

    /// What counts as work in a work tree, besides a commit: a `HEAD` on no branch, what is
    /// staged, what git has to end, and what cannot be read.
    #[test]
    fn a_device_that_did_nothing_takes_the_state_of_the_other_one() {
        assert_eq!(only_the_other_one_works().says(), Some(Which::There));
        type Act = fn(&Fixture);
        let work: [(&str, Act); 9] = [
            ("a commit", |of| {
                of.state("local", &[("refs/heads/main", "b")])
            }),
            ("a detached head", |of| of.state("local", &[("HEAD", "b")])),
            ("a staged file", |of| of.index("local", "index", '2')),
            ("an open conflict", |of| {
                let index = index_with(2, &[(0o100_644, "a.txt", '1', 2)], None);
                of.bytes("local", "index", &index);
            }),
            ("an index of another kind", |of| {
                of.state("local", &[("index", "what is this")])
            }),
            ("a ref of another kind", |of| {
                of.state("local", &[("refs/heads/x", "what is this")])
            }),
            ("a merge", |of| of.state("local", &[("MERGE_HEAD", "b")])),
            ("a rebase", |of| {
                of.state("local", &[("rebase-merge/done", "pick")])
            }),
            ("a bisect", |of| {
                of.state("local", &[("BISECT_LOG", "good")])
            }),
        ];
        for (what, act) in work {
            let mut fixture = only_the_other_one_works();
            act(&fixture);
            assert_eq!(fixture.says(), None, "{what}");
        }
        // Each name and each work tree is a thing of its own. Work that only this device
        // did in one of them goes on next to the commit of the other one.
        let log = reflog("b");
        let next_to_it: [(&str, &[(&str, &str)]); 8] = [
            ("a new branch", &[("refs/heads/new", "b")]),
            ("a new tag", &[("refs/tags/v1", "b")]),
            ("a ref of a tool", &[("refs/t3/one", "b")]),
            ("a packed branch", &[("packed-refs", PACKED)]),
            ("a stash", &[("refs/stash", "b"), ("logs/refs/stash", &log)]),
            (
                "a detached head of a worktree",
                &[("worktrees/one/HEAD", "b")],
            ),
            (
                "a revert in a worktree",
                &[("worktrees/one/REVERT_HEAD", "b"), ("refs/tags/b", "b")],
            ),
            (
                "a rebase in a worktree",
                &[
                    ("worktrees/one/rebase-apply/next", "02"),
                    ("refs/tags/b", "b"),
                ],
            ),
        ];
        for (what, files) in next_to_it {
            let mut fixture = only_the_other_one_works();
            fixture.state("local", files);
            let before: Vec<String> = files.iter().map(|(name, _)| fixture.text(name)).collect();
            assert_eq!(fixture.says(), Some(Which::There), "{what}");
            let settled = fixture.settle(-1, None);
            settled.unwrap_or_else(|error| panic!("{what}: {error}"));
            let refs = fixture.refs();
            assert_eq!(refs.commits["refs/heads/main"], id('c'), "{what}");
            assert!(refs.all().any(|commit| *commit == id('b')), "{what}");
            let after: Vec<String> = files.iter().map(|(name, _)| fixture.text(name)).collect();
            assert_eq!(after, before, "{what}");
            assert!(
                !fixture.git().join("refs/remotes").exists(),
                "{what}: it has its name"
            );
            assert!(fixture.trash.list().is_empty(), "{what}");
        }
        // A commit that only the reflog names is no work that anybody waits for. The
        // reflog goes to the trash.
        let mut fixture = only_the_other_one_works();
        fixture.state("local", &[("logs/HEAD", &reflog("aba"))]);
        assert_eq!(fixture.says(), Some(Which::There));
        fixture.settle(-1, None).expect("the state");
        assert_eq!(fixture.trash.list().len(), 1);
        // The same from the side of the device that worked: its index and the one of
        // the other device are both new, and the other one did nothing more.
        let mut fixture = only_the_other_one_works();
        fixture.state(
            "local",
            &[("refs/heads/main", "b"), ("logs/HEAD", &reflog("ab"))],
        );
        fixture.state(
            "cloud",
            &[("refs/heads/main", "a"), ("logs/HEAD", &reflog("a"))],
        );
        assert_eq!(fixture.says(), Some(Which::Here));
    }

    /// Somebody works on this device, and the cloud has the older state. A lock of Vapor would
    /// fail their next command, so none is taken.
    #[cfg(unix)]
    #[test]
    fn git_goes_on_while_this_device_keeps_its_state() {
        use std::os::unix::fs::PermissionsExt;
        let mut fixture = only_the_other_one_works();
        fixture.state(
            "local",
            &[("refs/heads/main", "b"), ("logs/HEAD", &reflog("ab"))],
        );
        fixture.state(
            "cloud",
            &[("refs/heads/main", "a"), ("logs/HEAD", &reflog("a"))],
        );
        let worktree = fixture.git().join("worktrees/one");
        let may_write = |mode| {
            let permissions = fs::Permissions::from_mode(mode);
            fs::set_permissions(&worktree, permissions).expect("the permissions");
        };
        may_write(0o555);
        let settled = fixture.settle(-1, None);
        may_write(0o755);
        let settled = settled.expect("no lock in the folder");
        assert!(settled.kept.is_empty() && settled.dropped.is_empty());
        let goes_up = (settled.files.iter())
            .filter(|(_, after)| matches!(after, After::GoesUp { .. }))
            .count();
        assert!(goes_up >= 2, "{:?}", settled.files);
        // A command that runs right now goes first.
        fs::write(fixture.git().join("refs/heads/main.lock"), "").expect("git takes it");
        let answer = fixture.settle(-1, None);
        assert!(matches!(answer, Err(Failure::Busy)), "{answer:?}");
    }

    /// `git reset` on the other device, which this one had synced: the dropped commit
    /// has a name before the branch moves, wherever the daemon is killed.
    #[test]
    fn a_reset_of_the_other_device_comes_here_and_its_commit_stays() {
        let before = || {
            let mut fixture = only_the_other_one_works();
            fixture.state(
                "local",
                &[("refs/heads/main", "b"), ("logs/HEAD", &reflog("ab"))],
            );
            fixture.both_are_in_step();
            let reset = format!(
                "{}{} {} x 1 +0100\treset: x\n",
                reflog("ab"),
                id('b'),
                id('a')
            );
            fixture.state("cloud", &[("refs/heads/main", "a"), ("logs/HEAD", &reset)]);
            fs::remove_file(fixture.temp.path().join("cloud/app/.git/refs/heads/own"))
                .expect("gone");
            fixture.state("cloud", &[("worktrees/one/HEAD", "ref: refs/heads/main\n")]);
            fixture
        };
        for kill in 1.. {
            let mut fixture = before();
            assert_eq!(fixture.says(), Some(Which::There));
            assert!(
                !fixture.git().join("refs/remotes").exists(),
                "nothing is written yet"
            );
            let first = fixture.settle(kill, None);
            let was_killed = first.is_err();
            assert!(
                fixture.named().is_superset(&['5', 'b'].map(id).into()),
                "killed at {kill}"
            );
            if was_killed {
                let next = fixture.settle(-1, None);
                next.unwrap_or_else(|error| panic!("killed at {kill}: {error}"));
            }
            assert_eq!(
                fixture.text("refs/heads/main").trim(),
                id('a'),
                "killed at {kill}"
            );
            assert!(
                !fixture.git().join("refs/heads/own").exists(),
                "it was removed there"
            );
            for (name, commit) in [("main", 'b'), ("own", '5')] {
                let kept = fixture.text(&format!("refs/remotes/laptop/{name}"));
                assert_eq!(kept.trim(), id(commit), "killed at {kill}: {name}");
            }
            if !was_killed {
                assert!(kill > 3, "it changed only {kill} files");
                assert!(
                    fixture.trash.list().is_empty(),
                    "nobody had anything in the old index"
                );
                break;
            }
        }
    }

    /// The user commits between the look and the first write.
    #[test]
    fn work_that_comes_after_the_look_stops_the_run() {
        type Act = fn(&Fixture);
        let work: [Act; 3] = [
            |of| {
                of.state(
                    "local",
                    &[("refs/heads/main", "b"), ("logs/HEAD", &reflog("ab"))],
                )
            },
            |of| of.index("local", "index", '2'),
            |of| of.state("local", &[("HEAD", "b")]),
        ];
        for act in work {
            let mut fixture = only_the_other_one_works();
            assert_eq!(fixture.says(), Some(Which::There));
            act(&fixture);
            let main = fixture.text("refs/heads/main");
            let done = fixture.settle(-1, None);
            assert!(matches!(done, Err(Failure::Changed)));
            assert_eq!(fixture.text("refs/heads/main"), main);
            assert!(!fixture.git().join("refs/remotes").exists());
            assert_eq!(fixture.says(), None);
        }
    }

    /// `desktop` sent the reflog and the index of its commit, and its branch comes next.
    /// The two states say nothing before that. The device can go off for days there.
    #[test]
    fn a_look_waits_while_the_other_device_is_in_the_middle() {
        let mut fixture = only_the_other_one_works();
        fixture.state("cloud", &[("refs/heads/main", "a")]);
        let look = fixture.look();
        let Look::IsInTheMiddle(sent) = look else {
            panic!("{look:?}");
        };
        let gone = Waited {
            for_the_rest: Some(sent),
            ..Waited::default()
        };
        let (look, _) = fixture.work(-1).look(&gone).expect("a look");
        assert!(matches!(look, Look::IsClear(_)));
        // It is there again, and begins to send its next commit.
        fixture.commit("e", "c");
        fixture.state("cloud", &[("logs/HEAD", &reflog("ace"))]);
        let (look, _) = fixture.work(-1).look(&gone).expect("a look");
        assert!(matches!(look, Look::IsInTheMiddle(_)), "{look:?}");
        fixture.state("cloud", &[("logs/HEAD", &reflog("ac"))]);
        fixture.state("cloud", &[("refs/heads/main", "c")]);
        assert_eq!(fixture.says(), Some(Which::There));
    }

    /// git here reads the objects of another repository too (`git clone --shared`). A commit that
    /// is not in this one can be there, and it can be on its way.
    #[test]
    fn a_commit_that_can_be_in_another_repository_is_waited_for_too() {
        let mut fixture = only_the_other_one_works();
        let alternates = [("objects/info/alternates", "/elsewhere/objects\n")];
        fixture.state("local", &alternates);
        let object = format!("objects/cc/{}", "c".repeat(38));
        fs::remove_file(fixture.git().join(object)).expect("the object");
        let c = BTreeSet::from([id('c')]);
        assert_eq!(fixture.look(), Look::ObjectsAreMissing(c.clone()));
        let waited = Waited {
            for_commits: c,
            ..Waited::default()
        };
        let (look, _) = fixture.work(-1).look(&waited).expect("a look");
        assert!(matches!(look, Look::IsClear(_)), "{look:?}");
    }

    #[test]
    fn an_answer_waits_for_a_git_command() {
        let mut fixture = Fixture::new();
        fs::write(fixture.git().join("index.lock"), "").expect("git takes it");
        let answer = fixture.settle(-1, Some(Which::There));
        assert!(matches!(answer, Err(Failure::Busy)));
        assert!(fixture.git().join("index.lock").exists());
        assert!(!fixture.git().join("HEAD.lock").exists());
        assert_eq!(fixture.refs().commits["refs/heads/main"], id('b'));
        assert_eq!(fixture.work(-1).ends_before.load(Ordering::Relaxed), -1);
    }
}
