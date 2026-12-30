//! The git repositories of which the cloud has an old copy.
//!
//! A rule of an older version of Vapor hid some parts of a `.git`, and another program can have
//! put these parts into the cloud long ago. When such a file never synced, no device of Vapor
//! sent it, and this device has another version of it, the whole state of that repository waits:
//! nothing of it goes up, and nothing of it comes down. Everything else goes on.
//!
//! This is the one place that decides, with both whole states at hand
//! ([`crate::repository_work`]). A worker makes one state the one of both, and nobody is asked.
//! Each commit that would lose its name gets a ref first.
//!
//! What another device of Vapor changed goes file by file, as every other file. So a repository
//! in which two devices worked is not for this worker.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use vapor_providers::{HashAlgorithm, Provider, RemotePath};
use vapor_shared::ProviderErrorKind;
use vapor_shared::constants::{self, repository};

use crate::event_intents::PendingIntentKind;
use crate::git_at_work::git_dir_of;
use crate::local_version::LocalVersion;
use crate::provider_jobs::{ProviderCall, ProviderCallMode};
use crate::repository_order::{each_intent, since};
use crate::repository_state::{as_a_ref, is_state, says_what_was_done};
use crate::repository_work::{
    After, Failure, Kept, Look, Names, Settled, Step, Stops, Waited, Work,
};
use crate::root_identity::AdoptedLocalRoot;
use crate::state_db::{DurableStateDb, StateDbError};
use crate::trash::LocalTrash;

/// What stays over a restart.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Held {
    git: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    names: Option<Names>,
    /// The two states say themselves what both get.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    is_clear: bool,
}

struct Repository {
    held: Held,
    /// When to look next.
    due: SystemTime,
    /// The refs that this wait wrote. After a restart the next look finds them.
    kept: Kept,
    /// Those that the decision needs in the cloud before it goes on.
    needed: Kept,
    /// The commits that the cloud names and that are not here, and since when.
    waits_for_commits: Option<(BTreeSet<String>, SystemTime)>,
    /// Since when each look says that the files go one by one. A file that is on its way in that
    /// moment can look like the work of another device.
    is_for_the_files: Option<SystemTime>,
    /// The refs in `kept` that have another commit in the cloud: they get another name.
    taken: BTreeSet<PathBuf>,
    failure: Option<String>,
    /// Since when no run comes further.
    fails_since: Option<SystemTime>,
    /// Its runs fail for so long that the user has to look at it.
    is_shown: bool,
}

enum Done {
    Looked(Result<Look, Failure>),
    Settled(Result<Step, Failure>),
}

/// The repositories whose state waits.
#[derive(Default)]
pub(crate) struct Repositories {
    by_git: BTreeMap<PathBuf, Repository>,
    /// One worker at a time.
    run: Option<(PathBuf, ProviderCall<Done>)>,
    /// The refs that wait for their commit, and since when.
    refs_with_no_commit: BTreeMap<PathBuf, SystemTime>,
    /// The refs that stayed in the cloud, because this commit of theirs did not come.
    refs_that_stayed: BTreeMap<PathBuf, String>,
    /// Those of them whose commit can be here since.
    refs_to_ask: BTreeSet<PathBuf>,
    /// The refs whose commit is nowhere, and of which this device has its own version.
    refs_that_hold_ours: BTreeSet<PathBuf>,
    /// Tells the worker that the daemon ends.
    stops: Arc<Stops>,
    /// Those whose files go one by one, and until when.
    file_by_file: BTreeMap<PathBuf, SystemTime>,
    /// Each look at a repository fails.
    #[cfg(test)]
    pub(crate) always_fails: bool,
    #[cfg(test)]
    decides_over_devices: bool,
}

/// A worker that ends with the daemon would leave its locks, and git then refuses each command
/// until the user removes them.
impl Drop for Repositories {
    fn drop(&mut self) {
        if let Some((git, _)) = &self.run {
            self.stops.come(git);
        }
    }
}

/// What a run needs of the profile.
pub(crate) struct Around<'a> {
    pub local_root: &'a Path,
    pub provider: &'a Arc<dyn Provider>,
    pub mode: &'a ProviderCallMode,
    pub algorithm: HashAlgorithm,
    pub device_id: &'a str,
    pub trash: Option<&'a Arc<LocalTrash>>,
    /// What the ignore rules say of a path. `None` while they are not known.
    pub is_ignored: &'a dyn Fn(&Path) -> Option<bool>,
    /// Both roots are there, nobody paused the profile, and the throttle lets work
    /// start.
    pub may_work: bool,
    pub now: SystemTime,
}

/// What becomes of a ref in the cloud whose commit is not here. git fails over such a ref, so it
/// does not land.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum WithNoCommit {
    WaitsUntil(SystemTime),
    /// Nothing of its repository is on its way any more. It stays in the cloud, and with its commit
    /// it is asked again.
    Stays,
    /// The same, and this device has its own version, which cannot go up under that name. The
    /// user has to know. Nobody here can say that the commit is not on its way from the device
    /// that has it, so nothing goes over it.
    HoldsOurs {
        until: SystemTime,
        is_new: bool,
    },
}

/// What the runtime has to say.
#[derive(Debug)]
pub(crate) enum Event {
    /// One state is the one of both now.
    Passed(PathBuf),
    /// The repository is not on both sides any more.
    Gone(PathBuf),
    /// Another device of Vapor changed it too, so its files go one by one.
    FileByFile(PathBuf),
}

/// The repository of the file at `path`, and the name of the file in it. A linked
/// worktree belongs to the repository of its project.
pub(crate) fn repository_of(path: &Path) -> Option<(PathBuf, String)> {
    let mut git = git_dir_of(path)?;
    let folder = git.parent()?;
    if folder.file_name()? == "worktrees" {
        git = folder.parent()?.to_path_buf();
    }
    let name = path.strip_prefix(&git).ok()?;
    let names: Option<Vec<&str>> = name.iter().map(|part| part.to_str()).collect();
    Some((git, names?.join("/")))
}

/// The `.git` of the project that `path` is in, also for a file of a submodule.
fn outermost_git(path: &Path) -> Option<&Path> {
    let is_git = |at: &&Path| {
        at.file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(".git"))
    };
    path.ancestors().filter(is_git).last()
}

/// Whether two versions of the file at `path` are two states of its repository. One
/// that keeps its refs in another form (`reftable`) syncs file by file.
pub(crate) fn is_of_a_state(path: &Path) -> bool {
    repository_of(path).is_some_and(|(git, name)| is_state(&name) && !git.join("reftable").is_dir())
}

/// Whether the file at `path` is one that git writes about this copy of the repository.
pub(crate) fn is_about_this_copy(path: &Path) -> bool {
    repository_of(path).is_some_and(|(_, name)| crate::repository_state::is_about_this_copy(&name))
}

/// Whether the next `git fetch` writes the file at `path` again. It does not know a ref that
/// Vapor made to keep a commit of the cloud or of `device`, this one. The name says which it is.
pub(crate) fn is_of_a_fetch(path: &Path, device: &str) -> bool {
    repository_of(path).is_some_and(|(_, name)| {
        let of = name.strip_prefix("logs/").unwrap_or(&name);
        let remote = of.strip_prefix("refs/remotes/");
        let remote = remote.and_then(|of| of.split('/').next());
        let made_here = |remote: &str| {
            [repository::UNKNOWN_DEVICE, &as_a_ref(device)]
                .iter()
                .any(|name| {
                    let more = remote.strip_prefix(*name);
                    more.is_some_and(|more| more.is_empty() || more.starts_with("-vapor"))
                })
        };
        crate::repository_state::is_of_a_fetch(&name) && !remote.is_some_and(made_here)
    })
}

/// Whether the repository of `path` is whole on this device. Its `HEAD` comes down last, so one
/// without it is still on its way, and nobody can have worked in it.
pub(crate) fn is_whole_here(path: &Path) -> bool {
    repository_of(path).is_some_and(|(git, _)| git.join("HEAD").is_file())
}

/// The `HEAD` of the repository of `path`.
pub(crate) fn head_of(path: &Path) -> Option<PathBuf> {
    repository_of(path).map(|(git, _)| git.join("HEAD"))
}

/// The `packed-refs` of the repository of `path`.
pub(crate) fn pack_of_refs_of(path: &Path) -> Option<PathBuf> {
    repository_of(path).map(|(git, _)| git.join(crate::repository_state::PACKED_REFS))
}

/// Whether the file at `path` says something of names that can be elsewhere on this device: the
/// list of the packed refs does, and a reflog, whose ref can be packed or gone.
pub(crate) fn says_more_than_its_name(path: &Path) -> bool {
    repository_of(path).is_some_and(|(_, name)| {
        name == crate::repository_state::PACKED_REFS || crate::repository_state::is_a_reflog(&name)
    })
}

/// The ref, or the `HEAD`, whose reflog is at `path`.
pub(crate) fn ref_of_the_reflog(path: &Path) -> Option<PathBuf> {
    let (git, name) = repository_of(path)?;
    crate::repository_landing::ref_of_the_reflog(&git, &name)
}

/// The git folder of the ref at `path`, and the name of the ref.
pub(crate) fn ref_at(path: &Path) -> Option<(PathBuf, String)> {
    repository_of(path).filter(|(_, name)| name.starts_with("refs/"))
}

fn state_key(git: &Path) -> String {
    constants::state::repository_key(&git.to_string_lossy())
}

impl Repositories {
    pub(crate) fn load(state_db: &DurableStateDb, now: SystemTime) -> Result<Self, StateDbError> {
        let mut found = Self::default();
        for entry in state_db.states_with_prefix(constants::state::REPOSITORY_KEY_PREFIX)? {
            if let Ok(held) = serde_json::from_str::<Held>(&entry.value) {
                // Of a run that was killed. git waits for them, also with no network.
                crate::git_at_work::remove_the_locks_that_stayed_in(&held.git);
                let repository = Repository::new(held, now);
                found.by_git.insert(repository.held.git.clone(), repository);
            }
        }
        Ok(found)
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.by_git.is_empty() && self.run.is_none() && self.refs_to_ask.is_empty()
    }

    /// Until when the file at `path` waits, when it belongs to a state that waits, and the
    /// repository, when the user has to look at it. The refs that keep the commits of the other
    /// side stay on this device until they are needed.
    pub(crate) fn hold(
        &self,
        path: &Path,
        now: SystemTime,
    ) -> Option<(SystemTime, Option<PathBuf>)> {
        if self.by_git.is_empty() {
            return None;
        }
        let (git, name) = repository_of(path)?;
        let repository = self.by_git.get(&git)?;
        let is_of_the_other = || {
            let names = repository.held.names.as_ref();
            names.is_some_and(|names| name.starts_with(&format!("refs/remotes/{}/", names.there)))
        };
        let is_held = is_state(&name) || !repository.held.is_clear && is_of_the_other();
        let soon = Duration::from_secs(repository::LOOKS_AFTER_A_CHANGE_SECONDS);
        is_held.then(|| (now + soon, repository.is_shown.then_some(git)))
    }

    #[cfg(test)]
    pub(crate) fn holds(&self, path: &Path) -> bool {
        self.hold(path, SystemTime::UNIX_EPOCH).is_some()
    }

    /// The cloud has an old copy of the file at `path`, and this device another version. Says
    /// whether it waits with its repository.
    pub(crate) fn begin(
        &mut self,
        state_db: &mut DurableStateDb,
        path: &Path,
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        let Some((git, _)) = repository_of(path).filter(|_| is_whole_here(path)) else {
            return Ok(false);
        };
        if self.by_git.contains_key(&git) {
            self.changed(path, now);
            return Ok(true);
        }
        self.file_by_file.retain(|_, until| now < *until);
        if self.file_by_file.contains_key(&git) {
            return Ok(false);
        }
        let held = Held {
            git: git.clone(),
            names: None,
            is_clear: false,
        };
        // One of an earlier wait says nothing about this one.
        Work::forget_the_note(&git);
        held.store(state_db, now)?;
        self.by_git.insert(git, Repository::new(held, now));
        Ok(true)
    }

    /// Whether the files of the repository `git` go one by one, because the decision over its two
    /// states had no answer.
    pub(crate) fn goes_file_by_file(&self, git: &Path) -> bool {
        self.file_by_file.contains_key(git)
    }

    /// Whether the ref at `path` keeps a commit that loses its name. The repository waits for
    /// its upload.
    pub(crate) fn keeps_a_commit_at(&self, path: &Path) -> bool {
        let repository = ref_at(path).and_then(|(git, _)| self.by_git.get(&git));
        repository.is_some_and(|repository| repository.kept.contains_key(path))
    }

    /// The cloud has another commit at `path`, a ref that keeps one here. Both are needed, so
    /// the one of this wait gets another name at the next look.
    pub(crate) fn gives_another_name(&mut self, path: &Path, now: SystemTime) {
        if !self.keeps_a_commit_at(path) {
            return;
        }
        let repository = ref_at(path).and_then(|(git, _)| self.by_git.get_mut(&git));
        if let Some(repository) = repository {
            repository.taken.insert(path.to_path_buf());
            // Nobody waits for the old name.
            repository.needed.remove(path);
            repository.held.is_clear = false;
            repository.due = now;
        }
    }

    /// The cloud has another version of the file at `path`. When that is a ref that keeps a commit
    /// here, this wait wrote it a moment ago, for a commit that has its old name until the
    /// decision. It makes room, and its commit gets another name. Says "no" when the file has
    /// another commit by now: then it is of somebody else, and stays.
    pub(crate) fn makes_room_at(&mut self, path: &Path, now: SystemTime) -> bool {
        let repository = ref_at(path).and_then(|(git, _)| self.by_git.get(&git));
        let Some(own) = repository.and_then(|repository| repository.kept.get(path).cloned()) else {
            return true;
        };
        self.gives_another_name(path, now);
        // When git has the lock, the landing waits for it.
        let Ok(_lock) = crate::git_at_work::RefLock::take(path) else {
            return true;
        };
        match std::fs::read_to_string(path) {
            Ok(found) if found.trim() == own => std::fs::remove_file(path).is_ok(),
            Ok(_) => false,
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        }
    }

    /// The ref at `path` came down and `commit`, the one that it names, is not here.
    pub(crate) fn waits_for_its_commit(
        &mut self,
        state_db: &DurableStateDb,
        path: &Path,
        (commit, has_its_own): (&str, bool),
        now: SystemTime,
    ) -> Result<WithNoCommit, StateDbError> {
        let since = (self.refs_with_no_commit)
            .entry(path.to_path_buf())
            .or_insert(now);
        // The clock can go back.
        *since = now.min(*since);
        let since = *since;
        let waited = now.duration_since(since).unwrap_or_default();
        let next = now + next_look(since, now);
        let is_over = waited >= Duration::from_secs(repository::OBJECTS_COME_WITHIN_SECONDS);
        let Some((git, _)) = ref_at(path).filter(|_| is_over) else {
            return Ok(WithNoCommit::WaitsUntil(next));
        };
        if objects_are_on_their_way(state_db, &git)? {
            return Ok(WithNoCommit::WaitsUntil(next));
        }
        if has_its_own {
            return Ok(WithNoCommit::HoldsOurs {
                until: next,
                is_new: self.refs_that_hold_ours.insert(path.to_path_buf()),
            });
        }
        self.refs_with_no_commit.remove(path);
        (self.refs_that_stayed).insert(path.to_path_buf(), commit.to_string());
        Ok(WithNoCommit::Stays)
    }

    /// Whether the version of this device waits at `path`, a ref whose commit in the cloud is
    /// nowhere. Nothing else of its repository waits for it.
    pub(crate) fn holds_ours(&self, path: &Path) -> bool {
        self.refs_that_hold_ours.contains(path)
    }

    /// The ref at `path` waits for no commit any more.
    pub(crate) fn has_its_commit(&mut self, path: &Path) {
        self.refs_with_no_commit.remove(path);
        self.refs_that_hold_ours.remove(path);
        self.refs_that_stayed.remove(path);
    }

    /// The file at `path` came down. With an object a ref that stayed in the cloud can have its
    /// commit now: the scan offers an object late when a removal of its folder still waits.
    pub(crate) fn came_down(&mut self, path: &Path) {
        if self.refs_that_stayed.is_empty() || !crate::repository_order::is_an_object(path) {
            return;
        }
        let name = |at: Option<&Path>| Some(at?.file_name()?.to_str()?.to_string());
        let id = name(path.parent()).zip(name(Some(path)));
        let id = id.map(|(folder, name)| folder + &name).unwrap_or_default();
        // A pack does not say what is in it.
        let is_loose = crate::git_objects::is_an_id(&id);
        let refs = &mut self.refs_that_stayed;
        let asked = refs.extract_if(.., |at, commit| match is_loose {
            true => *commit == id,
            false => outermost_git(at) == outermost_git(path),
        });
        self.refs_to_ask.extend(asked.map(|(at, _)| at));
    }

    /// The download of the file at `path` ended, whatever its end. Whether it held a version of
    /// this device back, which can go up now: the ref can have left the cloud.
    pub(crate) fn holds_ours_no_more(&mut self, path: &Path) -> bool {
        let did_hold = self.refs_that_hold_ours.remove(path);
        if did_hold {
            self.refs_with_no_commit.remove(path);
        }
        did_hold
    }

    /// Somebody changed the file at `path` on one side. With a file of a state that waits, the
    /// two can say now which one goes on.
    pub(crate) fn changed(&mut self, path: &Path, now: SystemTime) {
        if self.by_git.is_empty() {
            return;
        }
        let git = repository_of(path).filter(|(_, name)| is_state(name));
        let repository = git.and_then(|(git, _)| self.by_git.get_mut(&git));
        if let Some(repository) = repository {
            let soon = now + Duration::from_secs(repository::LOOKS_AFTER_A_CHANGE_SECONDS);
            repository.due = repository.due.min(soon);
        }
    }

    pub(crate) fn tick(
        &mut self,
        state_db: &mut DurableStateDb,
        around: &Around<'_>,
    ) -> Result<Vec<Event>, StateDbError> {
        let mut events = Vec::new();
        let asks = std::mem::take(&mut self.refs_to_ask).into_iter();
        let asks: Vec<_> = asks
            .map(|path| (path, PendingIntentKind::Download, around.now))
            .collect();
        state_db.enqueue_intents_coalesced(&asks, crate::safeguards::IntentSource::Fresh)?;
        if let Some((git, mut call)) = self.run.take() {
            match call.take() {
                None => self.run = Some((git, call)),
                Some(done) => events.extend(self.harvest(state_db, around, &git, done)?),
            }
        }
        if self.run.is_some() || !around.may_work {
            return Ok(events);
        }
        // The clock of a device can go back, and no look is further away than this.
        let last = around.now + Duration::from_secs(repository::LOOKS_AGAIN_SECONDS);
        let is_due =
            |repository: &&Repository| repository.due <= around.now || repository.due > last;
        let next = self
            .by_git
            .values()
            .filter(is_due)
            .min_by_key(|next| next.due);
        let Some(git) = next.map(|next| next.held.git.clone()) else {
            return Ok(events);
        };
        // The profile can have another local folder since, and the user can leave the
        // repository out.
        let head = git.join("HEAD");
        let is_ignored = (around.is_ignored)(&head);
        if !head.is_file() || !git.starts_with(around.local_root) || is_ignored == Some(true) {
            self.forget(state_db, &git, around.now)?;
            events.push(Event::Gone(git));
            return Ok(events);
        }
        let waits = is_ignored.is_none() || self.waits_for_its_own_refs(state_db, around, &git)?;
        match self.by_git.get_mut(&git) {
            Some(repository) if waits => {
                let soon = Duration::from_secs(repository::LOOKS_AFTER_A_CHANGE_SECONDS);
                repository.due = around.now + soon;
            }
            _ => self.start(state_db, around, &git)?,
        }
        Ok(events)
    }

    /// Whether the refs that keep a commit have still to go up. The decision goes on after that,
    /// and until then a run would only read the same again. One that nobody sends any more, as
    /// when the cloud has a folder of its name, gets another name.
    fn waits_for_its_own_refs(
        &mut self,
        state_db: &DurableStateDb,
        around: &Around<'_>,
        git: &Path,
    ) -> Result<bool, StateDbError> {
        let Some(repository) = self.by_git.get(git).filter(|one| one.held.is_clear) else {
            return Ok(false);
        };
        let mut waits = false;
        let mut stuck: Vec<PathBuf> = Vec::new();
        for path in repository.needed.keys() {
            // Nobody sends one that the user leaves out.
            if (around.is_ignored)(path) == Some(true) || is_synced(state_db, path)? {
                continue;
            }
            match state_db.queued_kinds_at(path)?.is_empty() {
                true => stuck.push(path.clone()),
                false => waits = true,
            }
        }
        if repository.has_no_name_left() {
            return Ok(waits);
        }
        for path in &stuck {
            self.gives_another_name(path, around.now);
        }
        Ok(waits || !stuck.is_empty())
    }

    fn start(
        &mut self,
        state_db: &mut DurableStateDb,
        around: &Around<'_>,
        git: &Path,
    ) -> Result<(), StateDbError> {
        let Some(there) = RemotePath::from_local(around.local_root, git) else {
            return self.forget(state_db, git, around.now);
        };
        let Some(repository) = self.by_git.get_mut(git) else {
            return Ok(());
        };
        repository.due = around.now + Duration::from_secs(repository::LOOKS_AGAIN_SECONDS);
        let has_waited = |since: SystemTime, seconds| {
            let waited = around.now.duration_since(since).unwrap_or_default();
            waited >= Duration::from_secs(seconds)
        };
        let mut waited = Waited::default();
        if let Some((commits, since)) = &repository.waits_for_commits
            && has_waited(*since, repository::OBJECTS_COME_WITHIN_SECONDS)
            && !objects_are_on_their_way(state_db, git)?
        {
            waited.for_commits.clone_from(commits);
        }
        let mut in_the_cloud = Kept::new();
        for (path, commit) in &repository.kept {
            let is_left_out = (around.is_ignored)(path) == Some(true);
            let is_refused =
                repository.has_no_name_left() && state_db.queued_kinds_at(path)?.is_empty();
            if path.is_file() && (is_left_out || is_refused || is_synced(state_db, path)?) {
                in_the_cloud.insert(path.clone(), commit.clone());
            }
        }
        let work = Work {
            git: git.to_path_buf(),
            there,
            local_root: around.local_root.to_path_buf(),
            device_id: around.device_id.to_string(),
            names: repository.held.names.clone(),
            kept: repository.kept.clone(),
            in_the_cloud,
            taken: repository.taken.clone(),
            stops: Arc::clone(&self.stops),
            provider: Arc::clone(around.provider),
            algorithm: around.algorithm,
            root: AdoptedLocalRoot::recorded(state_db, around.local_root)?,
            synced: synced(state_db, git)?,
            trash: around.trash.cloned(),
            now: around.now,
            #[cfg(not(test))]
            decides_over_devices: false,
            #[cfg(test)]
            decides_over_devices: self.decides_over_devices,
            #[cfg(test)]
            pause: None,
            #[cfg(test)]
            ends_before: std::sync::atomic::AtomicIsize::new(-1),
        };
        let decided = repository.held.names.clone();
        let decided = decided.filter(|_| repository.held.is_clear);
        #[cfg(test)]
        let always_fails = self.always_fails;
        let call = ProviderCall::start(around.mode, "repository", move || match decided {
            #[cfg(test)]
            _ if always_fails => Done::Looked(Err(Failure::Disk(std::io::ErrorKind::Other.into()))),
            Some(names) => Done::Settled(work.settle(None, &names, &waited)),
            None => Done::Looked(work.look(&waited)),
        });
        self.run = Some((git.to_path_buf(), call));
        Ok(())
    }

    fn harvest(
        &mut self,
        state_db: &mut DurableStateDb,
        around: &Around<'_>,
        git: &Path,
        done: Result<Done, String>,
    ) -> Result<Option<Event>, StateDbError> {
        let now = around.now;
        let soon = now + Duration::from_secs(repository::LOOKS_AFTER_A_CHANGE_SECONDS);
        let Some(repository) = self.by_git.get_mut(git) else {
            return Ok(None);
        };
        let mut is_away = false;
        let failure = match done {
            Err(panic) => panic,
            Ok(Done::Looked(Err(failure)) | Done::Settled(Err(failure))) => {
                is_away = matches!(&failure, Failure::Cloud(error) if gives_no_answer(&error.kind));
                let passes_soon = match &failure {
                    Failure::Busy | Failure::Changed => true,
                    // A file of the state is still being written in the cloud.
                    Failure::Cloud(error) => error.kind == ProviderErrorKind::SourceChanged,
                    Failure::ACommitIsMissing | Failure::Disk(_) => false,
                };
                if passes_soon {
                    repository.due = repository.due.min(soon);
                }
                if matches!(failure, Failure::Changed | Failure::ACommitIsMissing) {
                    // The next look says it anew.
                    repository.held.is_clear = false;
                    repository.held.store(state_db, now)?;
                }
                failure.to_string()
            }
            Ok(Done::Looked(Ok(Look::LeftTheCloud))) => {
                self.forget(state_db, git, now)?;
                return Ok(Some(Event::Gone(git.to_path_buf())));
            }
            Ok(Done::Looked(Ok(Look::GoesFileByFile))) => {
                repository.comes_further();
                let since = *repository.is_for_the_files.get_or_insert(now);
                let waited = now.duration_since(since).unwrap_or_default();
                if waited < Duration::from_secs(repository::LOOKS_AGAIN_SECONDS) {
                    return Ok(None);
                }
                self.forget(state_db, git, now)?;
                let until = now + Duration::from_secs(repository::GOES_FILE_BY_FILE_SECONDS);
                self.file_by_file.insert(git.to_path_buf(), until);
                return Ok(Some(Event::FileByFile(git.to_path_buf())));
            }
            Ok(Done::Looked(Ok(look))) => {
                repository.failure = None;
                // After a clear look the next run can still fail each time.
                if !matches!(look, Look::IsClear(_)) {
                    repository.comes_further();
                }
                repository.is_for_the_files = None;
                repository.looked(state_db, look, now)?;
                return Ok(None);
            }
            Ok(Done::Settled(Ok(Step::Keeps(kept)))) => {
                repository.failure = None;
                repository.comes_further();
                repository.due = repository.due.min(soon);
                repository.sends(state_db, &kept, now)?;
                repository.needed.clone_from(&kept);
                repository.kept.extend(kept);
                return Ok(None);
            }
            Ok(Done::Settled(Ok(Step::Settled(settled)))) => {
                repository.failure = None;
                return self.settled(state_db, around, git, settled);
            }
        };
        if repository.failure.as_ref() != Some(&failure) {
            crate::logging::info(
                "A git repository with an old copy in the cloud waits for its next look",
                &[
                    ("path", git.display().to_string()),
                    ("reason", failure.clone()),
                ],
            );
        }
        repository.failure = Some(failure);
        if is_away {
            // It passes by itself, and no file of the profile syncs then.
            repository.comes_further();
            return Ok(None);
        }
        let since = *repository.fails_since.get_or_insert(now);
        let failed = now.duration_since(since).unwrap_or_default();
        repository.is_shown = failed >= Duration::from_secs(repository::SHOWN_AFTER_SECONDS);
        Ok(None)
    }

    /// Writes what the answer left to do, and ends the wait.
    fn settled(
        &mut self,
        state_db: &mut DurableStateDb,
        around: &Around<'_>,
        git: &Path,
        settled: Settled,
    ) -> Result<Option<Event>, StateDbError> {
        let now = around.now;
        let Some(repository) = self.by_git.get_mut(git) else {
            return Ok(None);
        };
        let fresh = crate::safeguards::IntentSource::Fresh;
        repository.sends(state_db, &settled.kept, now)?;
        let mut intents = Vec::new();
        for (path, after) in settled.files {
            match after {
                After::Same { cloud, hash, here } => {
                    let tag = cloud.op_id.as_deref().unwrap_or_default();
                    let (size, at) = (cloud.size_bytes, Some(cloud.modified_at));
                    state_db.record_synced_version(&path, &hash, size, Some(here), at, tag, now)?;
                    crate::executor::record_remote_id(state_db, &path, cloud.id.as_deref());
                }
                After::GoesUp { over } => {
                    if let Some((cloud, hash)) = over {
                        let tag = cloud.op_id.as_deref().unwrap_or_default();
                        let (size, at) = (cloud.size_bytes, Some(cloud.modified_at));
                        state_db.record_synced_version(&path, &hash, size, None, at, tag, now)?;
                        crate::executor::record_remote_id(state_db, &path, cloud.id.as_deref());
                    } else {
                        state_db.remove_sync_index(&path)?;
                    }
                    intents.push((path, PendingIntentKind::Upload, now));
                }
                After::Leaves { cloud, hash } => {
                    state_db.set_sync_index_from_a_look(
                        &path,
                        cloud.size_bytes,
                        cloud.modified_at,
                        Some(&hash),
                        cloud.op_id.as_deref(),
                        cloud.id.as_deref(),
                        now,
                    )?;
                    // One that waited would bring back what the decision took out.
                    state_db.discard_queued_of_kind_at(&path, PendingIntentKind::Download)?;
                    intents.push((path, PendingIntentKind::Delete, now));
                }
            }
        }
        for path in settled.dropped {
            if state_db.sync_index(&path)?.is_some() {
                intents.push((path, PendingIntentKind::Delete, now));
            }
        }
        state_db.enqueue_intents_coalesced(&intents, fresh)?;
        // Each of them would be one more reason to look at the whole state.
        for path in settled.left {
            state_db.discard_queued_of_kind_at(&path, PendingIntentKind::Download)?;
        }
        self.forget(state_db, git, now)?;
        Ok(Some(Event::Passed(git.to_path_buf())))
    }

    /// The wait ends, and what waited goes on at once.
    fn forget(
        &mut self,
        state_db: &mut DurableStateDb,
        git: &Path,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        self.by_git.remove(git);
        Work::forget_the_note(git);
        state_db.delete_state(&state_key(git))?;
        let mut waiting = Vec::new();
        for kind in crate::repository_order::KINDS {
            each_intent(
                state_db,
                (git, git),
                kind,
                &since(SystemTime::UNIX_EPOCH),
                &|part| part > crate::repository_order::Part::OfAPack,
                &mut |row, _| {
                    let reason = constants::engine::REPOSITORY_ORDER_WAIT_REASON;
                    let blocked = constants::engine::REPOSITORY_BLOCKED_PREFIX;
                    let is_of_this = (row.waits_for.as_deref())
                        .is_some_and(|why| why == reason || why.starts_with(blocked));
                    if row.is_pending && row.available_at > now && is_of_this {
                        waiting.push(row.id);
                    }
                    false
                },
            )?;
        }
        state_db.make_due_at(&waiting, now, None)
    }
}

/// The content of each file of the state of `git` that says what was done, as both sides
/// had it last.
fn synced(state_db: &DurableStateDb, git: &Path) -> Result<BTreeMap<String, String>, StateDbError> {
    let mut synced = BTreeMap::new();
    let mut add = |(path, hash): (PathBuf, String)| {
        if let Ok(name) = path.strip_prefix(git) {
            let names: Vec<_> = name.iter().map(|name| name.to_string_lossy()).collect();
            let name = names.join("/");
            if says_what_was_done(&name) {
                synced.insert(name, hash);
            }
        }
    };
    for name in ["HEAD", "index", "packed-refs"] {
        state_db
            .synced_content(&git.join(name))?
            .into_iter()
            .for_each(&mut add);
    }
    for folder in ["refs", "logs", "worktrees"] {
        let found = state_db.synced_contents_under(&git.join(folder))?;
        found.into_iter().for_each(&mut add);
    }
    Ok(synced)
}

/// Whether a failed call is one of a cloud that is away for now.
fn gives_no_answer(kind: &ProviderErrorKind) -> bool {
    matches!(
        kind,
        ProviderErrorKind::Transient
            | ProviderErrorKind::RateLimited { .. }
            | ProviderErrorKind::Authentication
            | ProviderErrorKind::StoreUnavailable
            | ProviderErrorKind::CloudRootUnavailable
    )
}

/// How long to wait before the next look for something that is away since `since`.
fn next_look(since: SystemTime, now: SystemTime) -> Duration {
    let waited = now.duration_since(since).unwrap_or_default();
    let soon = Duration::from_secs(repository::LOOKS_AFTER_A_CHANGE_SECONDS);
    (waited / 2).clamp(soon, Duration::from_secs(repository::LOOKS_AGAIN_SECONDS))
}

/// Whether an object of the repository `git` has still to come down.
fn objects_are_on_their_way(state_db: &DurableStateDb, git: &Path) -> Result<bool, StateDbError> {
    let objects = git.join("objects");
    let kind = PendingIntentKind::Download;
    let from = since(SystemTime::UNIX_EPOCH);
    let first = state_db.next_in_a_repository(&objects, &objects, kind, &from)?;
    Ok(first.is_some())
}

/// Whether the file at `path` is in the cloud as it is here.
fn is_synced(state_db: &DurableStateDb, path: &Path) -> Result<bool, StateDbError> {
    let Ok(found) = path.symlink_metadata() else {
        return Ok(true);
    };
    let row = state_db.sync_index(path)?;
    Ok(row.is_some_and(|row| {
        row.remote_modified_at.is_some()
            && row.is_the_version(found.len(), LocalVersion::of(&found))
    }))
}

impl Held {
    fn store(&self, state_db: &mut DurableStateDb, now: SystemTime) -> Result<(), StateDbError> {
        let value = serde_json::to_string(self)
            .map_err(|error| StateDbError::InvalidStateValue(error.to_string()))?;
        state_db.set_state(&state_key(&self.git), &value, now)?;
        Ok(())
    }
}

impl Repository {
    fn new(held: Held, now: SystemTime) -> Self {
        Self {
            held,
            due: now,
            kept: Kept::new(),
            needed: Kept::new(),
            waits_for_commits: None,
            is_for_the_files: None,
            taken: BTreeSet::new(),
            failure: None,
            fails_since: None,
            is_shown: false,
        }
    }

    fn comes_further(&mut self) {
        self.fails_since = None;
        self.is_shown = false;
    }

    /// Whether the cloud took the refs that keep commits under none of their names. Then the
    /// decision goes on without them there: the commits have their names on this device.
    fn has_no_name_left(&self) -> bool {
        self.taken.len() >= repository::NAMES_FOR_A_REF_AT_MOST
    }

    /// Sends the refs that the cloud does not have yet.
    fn sends(
        &self,
        state_db: &mut DurableStateDb,
        kept: &Kept,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let mut missing = Vec::new();
        for path in kept.keys() {
            if !is_synced(state_db, path)? {
                missing.push((path.clone(), PendingIntentKind::Upload, now));
            }
        }
        let source = crate::safeguards::IntentSource::Fresh;
        state_db.enqueue_intents_coalesced(&missing, source)?;
        Ok(())
    }

    fn looked(
        &mut self,
        state_db: &mut DurableStateDb,
        look: Look,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        match look {
            Look::LeftTheCloud | Look::GoesFileByFile => {}
            Look::ObjectsAreMissing(commits) => {
                let waits = self.waits_for_commits.as_ref();
                if !waits.is_some_and(|(waited, _)| commits.is_subset(waited)) {
                    self.waits_for_commits = Some((commits, now));
                }
                // Each look reads the state in the cloud, and objects can take hours.
                let since = self.waits_for_commits.as_ref().map(|(_, since)| *since);
                self.due = now + next_look(since.unwrap_or(now), now);
            }
            Look::IsClear(names) => {
                self.held.names = Some(names);
                self.held.is_clear = true;
                self.held.store(state_db, now)?;
                self.due = now;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository_work::tests::{Fixture, id};

    /// A device of the fixture with its state database and its clock.
    struct Device {
        fixture: Fixture,
        state_db: DurableStateDb,
        repositories: Repositories,
        now: SystemTime,
        is_ignored: Option<bool>,
    }

    impl Device {
        fn new() -> Self {
            let fixture = Fixture::new();
            let state_db =
                DurableStateDb::open(fixture.temp.path().join("vapor.sqlite")).expect("open");
            let mut repositories = Repositories::default();
            repositories.decides_over_devices = true;
            Self {
                fixture,
                state_db,
                repositories,
                now: SystemTime::now(),
                is_ignored: Some(false),
            }
        }

        fn starts_again(&mut self) {
            self.repositories = Repositories::load(&self.state_db, self.now).expect("load");
        }

        /// Ticks until something is to say, for some minutes at most.
        fn next_event(&mut self) -> Option<Event> {
            (0..40).find_map(|_| self.tick())
        }

        /// The same, and each ref that keeps a commit lands in the cloud meanwhile.
        fn next_event_with_its_refs(&mut self) -> Option<Event> {
            (0..40).find_map(|_| {
                for name in self.queued(PendingIntentKind::Upload) {
                    // One that nothing needs any more went again.
                    let is_there = self.fixture.git().join(&name).is_file();
                    if name.starts_with("refs/remotes/") && is_there {
                        self.synced(&name);
                    }
                }
                self.tick()
            })
        }

        fn tick(&mut self) -> Option<Event> {
            self.now += Duration::from_secs(5);
            let around = Around {
                local_root: &self.fixture.temp.path().join("local"),
                provider: &self.fixture.provider,
                mode: &ProviderCallMode::Inline,
                algorithm: self.fixture.provider.content_hash_algorithm(),
                device_id: "laptop",
                trash: Some(&self.fixture.trash),
                is_ignored: &|_| self.is_ignored,
                may_work: true,
                now: self.now,
            };
            let events = self.repositories.tick(&mut self.state_db, &around);
            let mut events = events.expect("a tick");
            assert!(events.len() <= 1);
            events.pop()
        }

        /// Begins the wait with the reflog of `HEAD`, and gives the event that ends it.
        fn waits(&mut self) -> Option<Event> {
            let conflict = self.fixture.git().join("logs/HEAD");
            let begun = (self.repositories).begin(&mut self.state_db, &conflict, self.now);
            assert!(begun.expect("begin"));
            self.next_event()
        }

        fn queued(&self, kind: PendingIntentKind) -> Vec<String> {
            let git = self.fixture.git();
            let queued = self.state_db.queued_paths_of_kind(kind).expect("the queue");
            let name = |path: &PathBuf| Some(path.strip_prefix(&git).ok()?.to_path_buf());
            let mut names: Vec<String> = (queued.iter().filter_map(name))
                .map(|name| name.to_string_lossy().replace('\\', "/"))
                .collect();
            names.sort();
            names
        }

        /// The upload of the file landed.
        fn synced(&mut self, name: &str) {
            let path = self.fixture.git().join(name);
            let here = path.symlink_metadata().expect("the file");
            self.synced_as(name, &path, LocalVersion::of(&here));
        }

        /// Both sides had the content of `file` last under this name.
        fn synced_as(&mut self, name: &str, file: &Path, here: Option<LocalVersion>) {
            let algorithm = self.fixture.provider.content_hash_algorithm();
            let hash = vapor_providers::filesystem::hash_hex_of_file_with(file, algorithm);
            (self.state_db)
                .record_synced_version(
                    &self.fixture.git().join(name),
                    &hash.expect("a hash"),
                    file.metadata().expect("the file").len(),
                    here,
                    Some(self.now),
                    "op",
                    self.now,
                )
                .expect("a row");
        }
    }

    /// A submodule is a repository of its own, also the one of a linked worktree, and has each
    /// name of a state. A linked worktree is of the repository of its project.
    #[test]
    fn a_submodule_has_each_name_of_a_state() {
        use crate::repository_state::tests::NAMES;
        let temp = tempfile::TempDir::new().expect("temp dir");
        let git = temp.path().join("app/.git");
        let submodule = git.join("modules/libs/one");
        let in_a_worktree = git.join("worktrees/wt/modules/one");
        for folder in [&git, &submodule, &in_a_worktree] {
            std::fs::create_dir_all(folder.join("objects")).expect("folder");
            std::fs::write(folder.join("HEAD"), "x").expect("write");
        }
        for folder in [&git, &submodule, &in_a_worktree] {
            for (name, is_in_a_worktree) in NAMES {
                let path = folder.join(name);
                assert_eq!(
                    repository_of(&path),
                    Some((folder.clone(), name.to_string()))
                );
                assert!(is_of_a_state(&path), "{}", path.display());
                if is_in_a_worktree {
                    let name = format!("worktrees/two/{name}");
                    let path = folder.join(&name);
                    assert_eq!(repository_of(&path), Some((folder.clone(), name)));
                    assert!(is_of_a_state(&path), "{}", path.display());
                }
            }
        }
    }

    #[test]
    fn the_state_waits_and_everything_else_goes_on() {
        let mut device = Device::new();
        let git = device.fixture.git();
        assert!(!device.repositories.holds(&git.join("HEAD")));
        let index = git.join("index");
        let begun = (device.repositories).begin(&mut device.state_db, &index, device.now);
        assert!(begun.expect("begin"));
        device
            .repositories
            .by_git
            .get_mut(&git)
            .expect("it waits")
            .held
            .names = Some(Names {
            here: "laptop".to_string(),
            there: "desktop".to_string(),
        });
        for (name, waits) in [
            ("HEAD", true),
            ("refs/heads/main", true),
            ("refs/remotes/desktop/main", true),
            ("refs/remotes/laptop/main", false),
            ("refs/remotes/origin/main", false),
            ("worktrees/one/index", true),
            ("objects/ab/cdef", false),
            ("config", false),
            ("modules/lib/HEAD", false),
            ("../src/main.c", false),
        ] {
            assert_eq!(device.repositories.holds(&git.join(name)), waits, "{name}");
        }
        device.starts_again();
        assert!(device.repositories.holds(&git.join("HEAD")));
    }

    /// A file of the state that is still being written in the cloud is there some moments later.
    #[test]
    fn what_passes_soon_costs_no_minute() {
        let cloud = |kind| Failure::Cloud(vapor_providers::ProviderError::new(kind, "no"));
        for (failure, seconds) in [
            (Failure::Busy, repository::LOOKS_AFTER_A_CHANGE_SECONDS),
            (
                cloud(ProviderErrorKind::SourceChanged),
                repository::LOOKS_AFTER_A_CHANGE_SECONDS,
            ),
            (
                cloud(ProviderErrorKind::Transient),
                repository::LOOKS_AGAIN_SECONDS,
            ),
        ] {
            let mut device = Device::new();
            let git = device.fixture.git();
            let begun =
                (device.repositories).begin(&mut device.state_db, &git.join("index"), device.now);
            assert!(begun.expect("begin"));
            let around = Around {
                local_root: &device.fixture.temp.path().join("local"),
                provider: &device.fixture.provider,
                mode: &ProviderCallMode::Inline,
                algorithm: device.fixture.provider.content_hash_algorithm(),
                device_id: "laptop",
                trash: Some(&device.fixture.trash),
                is_ignored: &|_| Some(false),
                may_work: true,
                now: device.now,
            };
            (device.repositories)
                .start(&mut device.state_db, &around, &git)
                .expect("a look");
            let what = failure.to_string();
            let done = Ok(Done::Looked(Err(failure)));
            let event = (device.repositories).harvest(&mut device.state_db, &around, &git, done);
            assert!(event.expect("the answer").is_none());
            let due = device.repositories.by_git[&git].due;
            assert_eq!(due, device.now + Duration::from_secs(seconds), "{what}");
        }
    }

    /// Each run of the worker fails. The repository stays as it is, and after some minutes the
    /// user hears where to look. When the cause goes, the wait ends as ever.
    #[test]
    fn a_worker_that_fails_for_long_says_where() {
        let mut device = Device::new();
        let git = device.fixture.git();
        let path = git.join("logs/HEAD");
        device.repositories.always_fails = true;
        let start = device.now;
        let begun = (device.repositories).begin(&mut device.state_db, &path, start);
        assert!(begun.expect("begin"));
        let limit = Duration::from_secs(repository::SHOWN_AFTER_SECONDS);
        for _ in 0..400 {
            assert!(device.tick().is_none());
            let (_, place) = device
                .repositories
                .hold(&path, device.now)
                .expect("it waits");
            let waited = device.now.duration_since(start).expect("later");
            // The runs are a minute apart.
            if waited < limit || waited > limit + Duration::from_secs(65) {
                let shown = (waited > limit).then_some(&git);
                assert_eq!(place.as_ref(), shown, "{waited:?}");
            }
        }
        device.repositories.always_fails = false;
        assert!(device.next_event_with_its_refs().is_some(), "it ends");
        assert!(device.repositories.hold(&path, device.now).is_none());
    }

    #[test]
    fn a_cloud_with_no_answer_is_nothing_that_the_user_repairs() {
        for (kind, is_shown) in [
            (ProviderErrorKind::Transient, false),
            (ProviderErrorKind::Authentication, false),
            (ProviderErrorKind::Permanent, true),
        ] {
            let mut device = Device::new();
            let git = device.fixture.git();
            let path = git.join("logs/HEAD");
            let begun = (device.repositories).begin(&mut device.state_db, &path, device.now);
            assert!(begun.expect("begin"));
            // It can wait for a large pack for hours, and one failure says nothing then.
            for (run, is_shown) in [(1, false), (2, is_shown)] {
                device.now += Duration::from_secs(repository::SHOWN_AFTER_SECONDS);
                let error = vapor_providers::ProviderError::new(kind, "no");
                let around = Around {
                    local_root: &device.fixture.temp.path().join("local"),
                    provider: &device.fixture.provider,
                    mode: &ProviderCallMode::Inline,
                    algorithm: device.fixture.provider.content_hash_algorithm(),
                    device_id: "laptop",
                    trash: None,
                    is_ignored: &|_| Some(false),
                    may_work: true,
                    now: device.now,
                };
                let done = Ok(Done::Looked(Err(Failure::Cloud(error))));
                let event =
                    (device.repositories).harvest(&mut device.state_db, &around, &git, done);
                assert!(event.expect("the answer").is_none());
                let (_, place) = device
                    .repositories
                    .hold(&path, device.now)
                    .expect("it waits");
                assert_eq!(place.is_some(), is_shown, "{kind:?}, run {run}");
            }
        }
    }

    /// Another device changed the repository too. Its files go one by one, after a minute in which
    /// a file on its way could have looked like that, and for some minutes nobody looks again.
    #[test]
    fn a_repository_of_two_devices_goes_file_by_file() {
        let mut device = Device::new();
        device.repositories.decides_over_devices = false;
        let index = device.fixture.git().join("index");
        let start = device.now;
        assert!(matches!(device.waits(), Some(Event::FileByFile(_))));
        let waited = device.now.duration_since(start).expect("later").as_secs();
        let least = repository::LOOKS_AGAIN_SECONDS;
        assert!((least..2 * least).contains(&waited), "{waited}");
        assert!(device.repositories.is_idle() && !device.repositories.holds(&index));
        assert!(!device.fixture.git().join("refs/remotes").exists());
        for (seconds, begins) in [
            (0, false),
            (repository::GOES_FILE_BY_FILE_SECONDS - 1, false),
            (repository::GOES_FILE_BY_FILE_SECONDS, true),
        ] {
            let now = device.now + Duration::from_secs(seconds);
            let begun = (device.repositories).begin(&mut device.state_db, &index, now);
            assert_eq!(begun.expect("begin"), begins, "{seconds}");
        }
    }

    #[test]
    fn a_state_that_nobody_worked_on_gives_way_with_no_question() {
        let mut device = Device::new();
        let git = device.fixture.git();
        // This device has the state of both, and only the index is new.
        device.fixture.index("cloud", "index", '1');
        for name in [
            "HEAD",
            "refs/heads/main",
            "refs/heads/own",
            "logs/HEAD",
            "logs/refs/heads/main",
            "worktrees/one/HEAD",
        ] {
            device.synced(name);
        }
        device.fixture.index("local", "index", '1');
        device.fixture.index("local", "worktrees/one/index", '1');
        (device.repositories)
            .begin(&mut device.state_db, &git.join("index"), device.now)
            .expect("begin");
        assert!(device.next_event().is_none(), "`b` has no ref in the cloud");
        assert_eq!(
            device.queued(PendingIntentKind::Upload),
            ["refs/remotes/laptop/main"]
        );
        assert_eq!(device.fixture.text("refs/heads/main").trim(), id('b'));
        let passed = device.next_event_with_its_refs();
        assert!(matches!(passed, Some(Event::Passed(of)) if of == git));
        assert!(!device.repositories.holds(&git.join("HEAD")));
        assert_eq!(device.fixture.text("packed-refs").len(), 57);
        assert_eq!(device.fixture.text("refs/heads/topic/x").trim(), id('6'));
        let kept = device.fixture.text("refs/remotes/laptop/main");
        assert_eq!(kept.trim(), id('b'), "nothing else names it");
        let own = git.join("refs/heads/own");
        assert!(!own.exists(), "it synced, and the other device removed it");
        let scans = device
            .state_db
            .queued_paths_of_kind(PendingIntentKind::ReconcileSubtree);
        assert_eq!(scans.expect("the queue"), Vec::<PathBuf>::new());
    }

    /// The commit of the other device has to be in the cloud under its name before the state
    /// there gives way.
    #[test]
    fn the_refs_of_the_other_device_go_up_before_its_state_goes() {
        let mut device = Device::new();
        let git = device.fixture.git();
        // `desktop` did nothing since the last sync, and `laptop` went back with a reset.
        let cloud = device.fixture.cloud_git();
        std::fs::remove_dir_all(cloud.join("refs/heads/topic")).expect("one branch less");
        device.fixture.index("cloud", "index", '1');
        let last = crate::repository_state::Side::here(&cloud).expect("the state");
        for (name, path) in last.files {
            device.synced_as(&name, &path, None);
        }
        device.fixture.index("local", "index", '1');
        assert!(device.waits().is_none(), "the cloud lacks the ref of `c`");
        let of_the_other = "refs/remotes/desktop/main";
        assert_eq!(device.queued(PendingIntentKind::Upload), [of_the_other]);
        assert!(!device.repositories.holds(&git.join(of_the_other)));
        assert!(device.repositories.holds(&git.join("HEAD")));
        device.synced(of_the_other);
        assert!(matches!(device.next_event(), Some(Event::Passed(_))));
        assert!(!device.repositories.holds(&git.join("HEAD")));
        let uploads = device.queued(PendingIntentKind::Upload);
        assert!(
            uploads.iter().any(|name| name == "refs/heads/main"),
            "{uploads:?}"
        );
    }

    /// The cloud names a commit that nobody has, in a file that no device of Vapor sent. The
    /// wait for its objects ends, and this device keeps what it has.
    #[test]
    fn a_commit_that_nobody_has_ends_the_wait() {
        let mut device = Device::new();
        let git = device.fixture.git();
        let cloud = device.fixture.cloud_git();
        std::fs::remove_file(cloud.join("packed-refs")).expect("no pack");
        std::fs::remove_dir_all(cloud.join("refs/heads/topic")).expect("one branch less");
        device.fixture.index("cloud", "index", '1');
        let last = crate::repository_state::Side::here(&cloud).expect("the state");
        for (name, path) in last.files {
            device.synced_as(&name, &path, None);
        }
        device.fixture.index("local", "index", '1');
        (device.fixture).another_program_writes(&[("refs/heads/main", "e")]);
        let start = device.now;
        let begun = (device.repositories).begin(&mut device.state_db, &git.join("index"), start);
        assert!(begun.expect("begin"));
        let passed = (0..200).find_map(|_| device.tick());
        assert!(matches!(passed, Some(Event::Passed(_))), "{passed:?}");
        let waited = device.now.duration_since(start).expect("later").as_secs();
        let least = repository::OBJECTS_COME_WITHIN_SECONDS;
        assert!((least..2 * least).contains(&waited), "{waited}");
        assert_eq!(device.fixture.text("refs/heads/main").trim(), id('b'));
    }

    /// A ref that comes down before its commit waits, also behind an object that is on its
    /// way. With none it ends, and does not land. It is asked again when its commit comes, or a
    /// pack of its repository.
    #[test]
    fn a_ref_waits_for_its_commit_and_not_for_ever() {
        let mut device = Device::new();
        let git = device.fixture.git();
        let object = git.join("objects/aa").join(&id('a')[2..]);
        let at = git.join("refs/heads/new");
        let download = [(object.clone(), PendingIntentKind::Download, device.now)];
        (device.state_db)
            .enqueue_intents_coalesced(&download, crate::safeguards::IntentSource::Fresh)
            .expect("enqueue");
        let waits = |device: &mut Device, seconds: u64| {
            let now = device.now + Duration::from_secs(seconds);
            let commit = id('e');
            let ends = (device.repositories).waits_for_its_commit(
                &device.state_db,
                &at,
                (&commit, false),
                now,
            );
            match ends.expect("the queue") {
                WithNoCommit::WaitsUntil(until) => Some(until > now),
                ends => {
                    assert_eq!(ends, WithNoCommit::Stays);
                    None
                }
            }
        };
        let least = repository::OBJECTS_COME_WITHIN_SECONDS;
        for seconds in [0, least - 1, 10 * least] {
            assert_eq!(waits(&mut device, seconds), Some(true), "{seconds}");
        }
        let row = (device.state_db).lease_next_ready(device.now);
        let row = row.expect("the queue").expect("the object");
        assert!((device.state_db).complete_leased(row.id).expect("it came"));
        assert_eq!(waits(&mut device, 10 * least), None);
        // The clock was an hour ahead when the wait began.
        assert_eq!(waits(&mut device, 3_600), Some(true));
        assert_eq!(waits(&mut device, 0), Some(true));
        assert_eq!(waits(&mut device, least), None);
        let (e, others) = (id('e'), "../../lib/.git/objects/pack/pack-1.idx");
        let its_own = format!("objects/ee/{}", &e[2..]);
        for (came, asks) in [
            (object.clone(), false),
            (git.join(others), false),
            (git.join("refs/heads/other"), false),
            (git.join(its_own), true),
            (git.join("modules/lib/objects/pack/pack-1.idx"), true),
        ] {
            device.repositories.came_down(&came);
            assert_eq!(device.repositories.is_idle(), !asks, "{came:?}");
            device.tick();
            let queued = device.queued(PendingIntentKind::Download);
            assert_eq!(queued.contains(&"refs/heads/new".to_string()), asks);
            if asks {
                (device.state_db)
                    .discard_queued_of_kind_at(&at, PendingIntentKind::Download)
                    .expect("the queue");
                // The next try waits anew.
                assert_eq!(waits(&mut device, 11 * least), Some(true));
                assert_eq!(waits(&mut device, 13 * least), None);
            }
        }
    }

    /// The user leaves the repository out while it waits, or its rules cannot be read.
    #[test]
    fn a_repository_that_an_ignore_rule_hides_is_not_touched() {
        for is_ignored in [Some(true), None] {
            let mut device = Device::new();
            let index = device.fixture.git().join("index");
            device.is_ignored = is_ignored;
            let begun = (device.repositories).begin(&mut device.state_db, &index, device.now);
            assert!(begun.expect("begin"));
            let ended = device.next_event();
            assert_eq!(ended.is_some(), is_ignored == Some(true), "{ended:?}");
            assert_eq!(device.repositories.is_idle(), is_ignored == Some(true));
            assert!(!device.fixture.git().join("refs/remotes").exists());
        }
    }

    /// The profile got another local folder while a repository of the old one waited.
    #[test]
    fn a_record_of_another_folder_holds_no_other_repository() {
        let mut device = Device::new();
        let old = Held {
            git: device.fixture.temp.path().join("before/app/.git"),
            names: None,
            is_clear: false,
        };
        std::fs::create_dir_all(&old.git).expect("folder");
        std::fs::write(old.git.join("HEAD"), "ref: refs/heads/main\n").expect("write");
        old.store(&mut device.state_db, device.now).expect("store");
        device.starts_again();
        assert!(matches!(device.tick(), Some(Event::Gone(git)) if git == old.git));
        assert!(device.repositories.is_idle());
    }

    /// git packed a branch here, and the cloud has an old file for it. The download of that file
    /// waited with the repository. It leaves the cloud, and the download does not bring it back.
    #[test]
    fn a_download_that_waited_brings_no_old_branch_back() {
        let mut device = Device::new();
        device.repositories.decides_over_devices = false;
        let (git, cloud) = (device.fixture.git(), device.fixture.cloud_git());
        std::fs::remove_dir_all(&cloud).expect("another cloud");
        device.fixture.index("local", "index", '1');
        std::fs::remove_dir_all(git.join("worktrees")).expect("no other work tree");
        let packed = format!("{} refs/heads/build/first\n", id('b'));
        device.fixture.state("local", &[("packed-refs", &packed)]);
        for name in [
            "HEAD",
            "index",
            "packed-refs",
            "refs/heads/main",
            "refs/heads/own",
        ] {
            let to = cloud.join(name);
            std::fs::create_dir_all(to.parent().expect("a folder")).expect("folder");
            std::fs::copy(git.join(name), to).expect("as it synced");
            device.synced(name);
        }
        (device.fixture).another_program_writes(&[("refs/heads/build/first", "a")]);
        let old = git.join("refs/heads/build/first");
        let download = [(old.clone(), PendingIntentKind::Download, device.now)];
        (device.state_db)
            .enqueue_intents_coalesced(&download, crate::safeguards::IntentSource::Fresh)
            .expect("enqueue");
        let begun = (device.repositories).begin(&mut device.state_db, &old, device.now);
        assert!(begun.expect("begin"));
        let passed = device.next_event_with_its_refs();
        assert!(matches!(passed, Some(Event::Passed(_))), "{passed:?}");
        let name = "refs/heads/build/first".to_string();
        assert!(device.queued(PendingIntentKind::Delete).contains(&name));
        assert!(!device.queued(PendingIntentKind::Download).contains(&name));
        assert!(!old.exists());
    }

    /// The cloud takes the ref that keeps a commit under no name: a folder has it, and then nobody
    /// sends it any more. It gets another name some times, and no more.
    #[test]
    fn a_ref_that_nobody_sends_gets_another_name() {
        let mut device = Device::new();
        let git = device.fixture.git();
        for side in ["local", "cloud"] {
            device.fixture.index(side, "index", '1');
        }
        for name in ["HEAD", "refs/heads/main", "refs/heads/own", "logs/HEAD"] {
            device.synced(name);
        }
        let index = git.join("index");
        let begun = (device.repositories).begin(&mut device.state_db, &index, device.now);
        assert!(begun.expect("begin"));
        let mut names = BTreeSet::new();
        let mut passed = false;
        for _ in 0..200 {
            passed |= matches!(device.tick(), Some(Event::Passed(_)));
            let mut queued = device.queued(PendingIntentKind::Upload);
            queued.retain(|name| name.starts_with("refs/remotes/"));
            for name in queued {
                (device.state_db)
                    .discard_queued_of_kind_at(&git.join(&name), PendingIntentKind::Upload)
                    .expect("the queue");
                names.insert(name);
            }
        }
        let wanted = ["", "-2", "-3", "-4"].map(|end| format!("refs/remotes/laptop/main{end}"));
        assert_eq!(names, BTreeSet::from(wanted));
        assert!(passed, "it goes on");
        let last = device.fixture.text("refs/remotes/laptop/main-4");
        assert_eq!(last.trim(), id('b'), "and the commit has its name here");
    }

    /// A ref that keeps a commit gives its name to the one of the cloud only while it is as this
    /// wait wrote it. Somebody can have given it another commit by hand.
    #[test]
    fn only_the_own_ref_makes_room_for_the_one_of_the_cloud() {
        for (commit, makes_room) in [(Some('b'), true), (None, true), (Some('5'), false)] {
            let mut device = Device::new();
            let git = device.fixture.git();
            let index = git.join("index");
            let begun = (device.repositories).begin(&mut device.state_db, &index, device.now);
            assert!(begun.expect("begin"));
            let kept = git.join("refs/remotes/cloud/main");
            if let Some(commit) = commit {
                let text = commit.to_string();
                (device.fixture).state("local", &[("refs/remotes/cloud/main", &text)]);
            }
            let repository = device.repositories.by_git.get_mut(&git);
            (repository.expect("it waits").kept).insert(kept.clone(), id('b'));
            assert_eq!(
                device.repositories.makes_room_at(&kept, device.now),
                makes_room,
                "{commit:?}"
            );
            assert_eq!(kept.exists(), !makes_room, "{commit:?}");
            assert!(!git.join("refs/remotes/cloud/main.lock").exists());
            let repository = &device.repositories.by_git[&git];
            assert!(repository.taken.contains(&kept), "its commit gets another");
            // Every other file has no such ref in its way.
            let other = git.join("refs/heads/main");
            assert!(device.repositories.makes_room_at(&other, device.now));
            assert!(other.exists());
        }
    }

    #[test]
    fn a_list_and_a_reflog_say_more_than_their_name() {
        let git = Device::new().fixture.git();
        for (name, does) in [
            ("packed-refs", true),
            ("logs/HEAD", true),
            ("logs/refs/stash", true),
            ("logs/refs/heads/build/first", true),
            ("worktrees/one/logs/HEAD", true),
            ("worktrees/one/HEAD", false),
            ("refs/heads/logs/x", false),
            ("HEAD", false),
        ] {
            assert_eq!(says_more_than_its_name(&git.join(name)), does, "{name}");
        }
    }

    /// The clock of the device goes back by some days.
    #[test]
    fn a_clock_that_goes_back_stops_no_look() {
        let mut device = Device::new();
        let index = device.fixture.git().join("index");
        let begun = (device.repositories).begin(&mut device.state_db, &index, device.now);
        assert!(begun.expect("begin"));
        device.now -= Duration::from_secs(3 * 24 * 3_600);
        let project = device.fixture.temp.path().join("local/app");
        std::fs::remove_dir_all(&project).expect("the user removes it");
        assert!(matches!(device.tick(), Some(Event::Gone(_))));
    }

    /// A stop of the daemon, and a start after a kill, leave git no lock.
    #[test]
    fn no_lock_of_vapor_stays_after_the_daemon() {
        let mut device = Device::new();
        let git = device.fixture.git();
        let begun =
            (device.repositories).begin(&mut device.state_db, &git.join("index"), device.now);
        assert!(begun.expect("begin"));
        std::mem::forget(crate::git_at_work::GitLocks::take(&git).expect("the locks"));
        let of_a_ref = crate::git_at_work::RefLock::take(&git.join("refs/heads/own"));
        std::mem::forget(of_a_ref.expect("a lock"));
        let bisect = git.join("worktrees/one/refs/bisect");
        std::fs::create_dir_all(&bisect).expect("folder");
        std::fs::write(bisect.join("bad.lock"), "vapor\n").expect("a lock of a killed run");
        std::fs::write(bisect.join("good.lock"), id('a')).expect("a lock of git");
        crate::git_at_work::forget_what_is_held(&git);
        assert!(git.join("index.lock").exists());
        device.starts_again();
        assert!(!git.join("index.lock").exists());
        assert!(!git.join("worktrees/one/HEAD.lock").exists());
        assert!(!git.join("refs/heads/own.lock").exists());
        assert!(!bisect.join("bad.lock").exists());
        assert!(bisect.join("good.lock").exists(), "git has it");
    }

    #[test]
    fn a_project_that_goes_ends_its_wait() {
        let mut device = Device::new();
        let index = device.fixture.git().join("index");
        let begun = (device.repositories).begin(&mut device.state_db, &index, device.now);
        assert!(begun.expect("begin"));
        let project = device.fixture.temp.path().join("local/app");
        std::fs::remove_dir_all(&project).expect("the user removes it");
        assert!(matches!(device.next_event(), Some(Event::Gone(_))));
        assert!(device.repositories.is_idle());
    }
}
