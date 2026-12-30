//! The git repositories whose state is not the same on both sides.
//!
//! At the first file of a state that both sides changed, the whole state of that
//! repository waits: nothing of it goes up, and nothing of it comes down. Everything
//! else goes on.
//!
//! This is the one place that decides, with both whole states at hand
//! ([`crate::repository_work`]). Most of the time the two say it themselves: one
//! device did nothing, or has the commits of the other one already. Then a worker makes
//! one state the one of both, and nobody is asked.
//!
//! When both have work that the other one lacks, each commit gets a ref under the name of
//! its device (`mac-studio/main`), and the state waits until the user made one of the two.
//! The status says what does that.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use vapor_providers::{HashAlgorithm, Provider, RemotePath};
use vapor_shared::constants::{self, repository};

use crate::event_intents::PendingIntentKind;
use crate::git_at_work::git_dir_of;
use crate::local_version::LocalVersion;
use crate::provider_jobs::{ProviderCall, ProviderCallMode};
use crate::repository_order::{each_intent, since};
use crate::repository_state::{PACKED_REFS, is_state, says_what_was_done};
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
    /// What the other device sent, with its branch still to come, and since when.
    waits_for_the_rest: Option<(String, SystemTime)>,
    /// Both sides have work that the other one lacks. The state waits until the two say it, and
    /// this tells the user how to end that.
    open: Option<Open>,
    /// The refs in `kept` that have another commit in the cloud: they get another name.
    taken: BTreeSet<PathBuf>,
    failure: Option<String>,
}

enum Done {
    Looked(Result<(Look, Kept), Failure>),
    Settled(Result<Step, Failure>),
}

/// A state over which two devices clash.
struct Open {
    reason: String,
    /// What this device had at the last look. A `git merge` or a `git reset` changes it.
    here: Vec<Option<LocalVersion>>,
    next_look: SystemTime,
}

/// The repositories whose state waits.
#[derive(Default)]
pub(crate) struct Repositories {
    by_git: BTreeMap<PathBuf, Repository>,
    /// One worker at a time.
    run: Option<(PathBuf, ProviderCall<Done>)>,
    /// The refs that wait for their commit, and since when.
    refs_with_no_commit: BTreeMap<PathBuf, SystemTime>,
    /// Tells the worker that the daemon ends.
    stops: Arc<Stops>,
    /// How often a worker read the state in the cloud.
    #[cfg(test)]
    pub(crate) runs: usize,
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

/// What the runtime has to say.
#[derive(Debug)]
pub(crate) enum Event {
    /// One state is the one of both now.
    Passed(PathBuf),
    /// The repository is not on both sides any more.
    Gone(PathBuf),
}

/// The repository of the file at `path`, and the name of the file in it. A linked
/// worktree belongs to the repository of its project.
fn repository_of(path: &Path) -> Option<(PathBuf, String)> {
    let mut git = git_dir_of(path)?;
    let folder = git.parent()?;
    if folder.file_name()? == "worktrees" {
        git = folder.parent()?.to_path_buf();
    }
    let name = path.strip_prefix(&git).ok()?;
    let names: Option<Vec<&str>> = name.iter().map(|part| part.to_str()).collect();
    Some((git, names?.join("/")))
}

/// Whether two versions of the file at `path` are two states of its repository. One
/// that keeps its refs in another form (`reftable`) syncs file by file.
pub(crate) fn is_of_a_state(path: &Path) -> bool {
    repository_of(path).is_some_and(|(git, name)| is_state(&name) && !git.join("reftable").is_dir())
}

/// Whether the repository of `path` is whole on this device. Its `HEAD` comes down last, so one
/// without it is still on its way, and nobody can have worked in it.
pub(crate) fn is_whole_here(path: &Path) -> bool {
    repository_of(path).is_some_and(|(git, _)| git.join("HEAD").is_file())
}

/// Whether the next `git fetch` writes the file at `path` again, so that of two
/// versions one is enough.
pub(crate) fn is_of_a_fetch(path: &Path) -> bool {
    repository_of(path).is_some_and(|(_, name)| crate::repository_state::is_of_a_fetch(&name))
}

/// The git folder of the ref at `path`, and the name of the ref.
pub(crate) fn ref_at(path: &Path) -> Option<(PathBuf, String)> {
    repository_of(path).filter(|(_, name)| name.starts_with("refs/"))
}

/// Whether this device has work in the state of the repository of `path` that has
/// still to go up, besides that file. A state may not become a mix of two.
pub(crate) fn has_work_to_send(
    state_db: &DurableStateDb,
    path: &Path,
) -> Result<bool, StateDbError> {
    let Some((git, _)) = repository_of(path) else {
        return Ok(false);
    };
    let mut found = false;
    for kind in [
        PendingIntentKind::Upload,
        PendingIntentKind::Rename,
        PendingIntentKind::CompareContent,
        PendingIntentKind::Delete,
    ] {
        each_intent(
            state_db,
            (&git, &git),
            kind,
            &since(SystemTime::UNIX_EPOCH),
            &|part| part > crate::repository_order::Part::OfAPack,
            &mut |row, _| {
                let is_another = row.path != path;
                found |= is_another
                    && repository_of(&row.path)
                        .is_some_and(|(of, name)| of == git && is_state(&name));
                found
            },
        )?;
    }
    Ok(found)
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
        self.by_git.is_empty() && self.run.is_none()
    }

    /// Until when the file at `path` waits, and why, when it belongs to a state that waits.
    pub(crate) fn hold(&self, path: &Path, now: SystemTime) -> Option<(SystemTime, &str)> {
        let (seconds, reason) = match &self.that_holds(path)?.open {
            Some(open) => (repository::LOOKS_AGAIN_SECONDS, open.reason.as_str()),
            None => (
                repository::LOOKS_AFTER_A_CHANGE_SECONDS,
                constants::engine::REPOSITORY_ORDER_WAIT_REASON,
            ),
        };
        Some((now + Duration::from_secs(seconds), reason))
    }

    pub(crate) fn holds(&self, path: &Path) -> bool {
        self.that_holds(path).is_some()
    }

    /// The repository that holds the file at `path`. The refs that keep the commits of the
    /// other device stay on this one until they are needed.
    fn that_holds(&self, path: &Path) -> Option<&Repository> {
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
        is_held.then_some(repository)
    }

    /// Whether the file at `other` waits with its repository, and the work of `kind` at `path`
    /// goes on without it: the user can take days. A submodule and its project are two
    /// repositories, and what a `git fetch` wrote belongs to no state.
    pub(crate) fn holds_apart(&self, other: &Path, path: &Path, kind: PendingIntentKind) -> bool {
        let is_a_removal = matches!(
            kind,
            PendingIntentKind::Delete | PendingIntentKind::ApplyRemoteDelete
        );
        if !self.holds(other) {
            return false;
        }
        let [Some((of_the_other, _)), Some((git, name))] = [other, path].map(repository_of) else {
            return false;
        };
        // A submodule that is still on its way has no `HEAD` yet.
        let is_of_a_submodule = of_the_other != git || name.starts_with("modules/");
        is_of_a_submodule || !is_a_removal && crate::repository_state::is_of_a_fetch(&name)
    }

    /// Both sides have a version of their own of the file at `path`. Says whether it waits
    /// with its repository.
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
            repository.held.is_clear = false;
            repository.due = now;
        }
    }

    /// The ref at `path` came down and its commit is not here. Says until when it waits, and
    /// `None` when the commit stays away: git fails over such a ref, so it does not land.
    pub(crate) fn waits_for_its_commit(
        &mut self,
        state_db: &DurableStateDb,
        path: &Path,
        now: SystemTime,
    ) -> Result<Option<SystemTime>, StateDbError> {
        let since = *(self.refs_with_no_commit)
            .entry(path.to_path_buf())
            .or_insert(now);
        let waited = now.duration_since(since).unwrap_or_default();
        let next = now + next_look(since, now);
        let is_over = waited >= Duration::from_secs(repository::OBJECTS_COME_WITHIN_SECONDS);
        let is_over = is_over
            && match ref_at(path) {
                Some((git, _)) => !objects_are_on_their_way(state_db, &git)?,
                None => true,
            };
        if is_over {
            self.refs_with_no_commit.remove(path);
            return Ok(None);
        }
        Ok(Some(next))
    }

    /// The ref at `path` waits for no commit any more.
    pub(crate) fn has_its_commit(&mut self, path: &Path) {
        self.refs_with_no_commit.remove(path);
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
            if let Some(open) = &mut repository.open {
                open.next_look = open.next_look.min(soon);
            }
        }
    }

    pub(crate) fn tick(
        &mut self,
        state_db: &mut DurableStateDb,
        around: &Around<'_>,
    ) -> Result<Vec<Event>, StateDbError> {
        let mut events = Vec::new();
        if let Some((git, mut call)) = self.run.take() {
            match call.take() {
                None => self.run = Some((git, call)),
                Some(done) => events.extend(self.harvest(state_db, around, &git, done)?),
            }
        }
        if self.run.is_some() || !around.may_work {
            return Ok(events);
        }
        let is_due = |repository: &&Repository| repository.due <= around.now;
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
        let waits = is_ignored.is_none()
            || self.waits_for_its_own_refs(state_db, around, &git)?
            || self.is_open_as_before(&git, around.now);
        match self.by_git.get_mut(&git) {
            Some(repository) if waits => {
                let soon = Duration::from_secs(repository::LOOKS_AFTER_A_CHANGE_SECONDS);
                repository.due = around.now + soon;
            }
            _ => self.start(state_db, around, &git)?,
        }
        Ok(events)
    }

    /// Whether two devices still clash over the repository as at the last look. A look reads the
    /// state in the cloud, and the user can take days.
    fn is_open_as_before(&self, git: &Path, now: SystemTime) -> bool {
        let open = self
            .by_git
            .get(git)
            .and_then(|repository| repository.open.as_ref());
        open.is_some_and(|open| now < open.next_look && open.here == versions_in(git))
    }

    /// Whether the refs that keep a commit have still to go up. The decision goes on after that,
    /// and until then a run would only read the same again.
    fn waits_for_its_own_refs(
        &self,
        state_db: &DurableStateDb,
        around: &Around<'_>,
        git: &Path,
    ) -> Result<bool, StateDbError> {
        let Some(repository) = self.by_git.get(git).filter(|one| one.held.is_clear) else {
            return Ok(false);
        };
        for path in repository.needed.keys() {
            // Nobody sends one that the user leaves out.
            if (around.is_ignored)(path) != Some(true) && !is_synced(state_db, path)? {
                return Ok(true);
            }
        }
        Ok(false)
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
        let has_waited = |since: Option<SystemTime>, seconds| {
            let waited = since.and_then(|since| around.now.duration_since(since).ok());
            waited.is_some_and(|waited| waited >= Duration::from_secs(seconds))
        };
        let rest = repository.waits_for_the_rest.as_ref();
        let rest = rest.filter(|(_, since)| {
            has_waited(Some(*since), repository::THE_REST_COMES_WITHIN_SECONDS)
        });
        let mut waited = Waited {
            for_commits: BTreeSet::new(),
            for_the_rest: rest.map(|(sent, _)| sent.clone()),
        };
        if let Some((commits, since)) = &repository.waits_for_commits
            && has_waited(Some(*since), repository::OBJECTS_COME_WITHIN_SECONDS)
            && !objects_are_on_their_way(state_db, git)?
        {
            waited.for_commits.clone_from(commits);
        }
        let mut in_the_cloud = BTreeSet::new();
        for path in repository.kept.keys() {
            let is_left_out = (around.is_ignored)(path) == Some(true);
            if path.is_file() && (is_left_out || is_synced(state_db, path)?) {
                in_the_cloud.insert(path.clone());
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
            #[cfg(test)]
            pause: None,
            #[cfg(test)]
            ends_before: std::sync::atomic::AtomicIsize::new(-1),
        };
        let decided = repository.held.names.clone();
        let decided = decided.filter(|_| repository.held.is_clear);
        let call = ProviderCall::start(around.mode, "repository", move || match decided {
            Some(names) => Done::Settled(work.settle(None, &names, &waited)),
            None => Done::Looked(work.look(&waited)),
        });
        self.run = Some((git.to_path_buf(), call));
        #[cfg(test)]
        {
            self.runs += 1;
        }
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
        let failure = match done {
            Err(panic) => panic,
            Ok(Done::Looked(Err(failure)) | Done::Settled(Err(failure))) => {
                if matches!(failure, Failure::Busy | Failure::Changed) {
                    repository.due = repository.due.min(soon);
                }
                if matches!(failure, Failure::Changed | Failure::ACommitIsMissing) {
                    // The next look says it anew.
                    repository.held.is_clear = false;
                    repository.held.store(state_db, now)?;
                }
                failure.to_string()
            }
            Ok(Done::Looked(Ok((Look::LeftTheCloud, _)))) => {
                self.forget(state_db, git, now)?;
                return Ok(Some(Event::Gone(git.to_path_buf())));
            }
            Ok(Done::Looked(Ok((look, kept)))) => {
                repository.failure = None;
                if let Look::BothHaveCommits(does) = &look {
                    // The other device can read the commits of this one meanwhile.
                    let names = repository.held.names.as_ref();
                    let own = names.map(|names| git.join("refs/remotes").join(&names.here));
                    let mut of_here = kept.clone();
                    of_here.retain(|path, _| own.as_ref().is_some_and(|own| path.starts_with(own)));
                    repository.sends(state_db, &of_here, now)?;
                    repository.opens(around.local_root, does, now);
                } else {
                    repository.open = None;
                }
                repository.kept = kept;
                repository.needed.clear();
                repository.looked(state_db, look, now)?;
                return Ok(None);
            }
            Ok(Done::Settled(Ok(Step::Keeps(kept)))) => {
                repository.failure = None;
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
                "A git repository that two devices worked in waits for its next look",
                &[
                    ("path", git.display().to_string()),
                    ("reason", failure.clone()),
                ],
            );
        }
        repository.failure = Some(failure);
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
        Work::forget_the_note(git);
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
                    let is_of_this = row.waits_for.as_deref().is_some_and(is_a_wait_for_a_state);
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

/// Whether the reason of a row can be the one of a state that waits.
pub(crate) fn is_a_wait_for_a_state(reason: &str) -> bool {
    reason == constants::engine::REPOSITORY_ORDER_WAIT_REASON
        || reason.starts_with(constants::engine::REPOSITORY_OPEN_PREFIX)
}

/// The project of the git folder `git` as the user knows it. git keeps a submodule under
/// `modules`, by the path that it has in its project.
fn project_of(local_root: &Path, git: &Path) -> String {
    let below = git.strip_prefix(local_root).unwrap_or(git);
    let mut names: Vec<_> = below.iter().map(|name| name.to_string_lossy()).collect();
    if let Some(at) = names.iter().position(|name| name == ".git") {
        let is_a_submodule = names.get(at + 1).is_some_and(|name| name == "modules");
        names.drain(at..=at + usize::from(is_a_submodule));
    }
    match names.is_empty() {
        true => "The git repository".to_string(),
        false => names.join("/"),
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

/// The versions of the files that each `git merge`, `git reset`, and commit writes.
fn versions_in(git: &Path) -> Vec<Option<LocalVersion>> {
    let version = |name: &str| {
        let found = git.join(name).symlink_metadata().ok()?;
        LocalVersion::of(&found)
    };
    ["HEAD", "logs/HEAD", "index", PACKED_REFS]
        .map(version)
        .to_vec()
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
            waits_for_the_rest: None,
            open: None,
            taken: BTreeSet::new(),
            failure: None,
        }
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

    /// The two states do not say which one goes on. Tells the user how to end that.
    fn opens(&mut self, local_root: &Path, does: &str, now: SystemTime) {
        let git = &self.held.git;
        let name = project_of(local_root, git);
        let prefix = constants::engine::REPOSITORY_OPEN_PREFIX;
        let reason = format!("{prefix}{name} was changed on two devices. {does}");
        if self.open.is_none() {
            crate::logging::info(
                "Two devices worked in one git repository before they synced; it waits until one state has the work of both",
                &[
                    ("path", git.display().to_string()),
                    ("reason", reason.clone()),
                ],
            );
        }
        self.open = Some(Open {
            reason,
            here: versions_in(git),
            next_look: now + Duration::from_secs(repository::LOOKS_AT_AN_OPEN_ONE_SECONDS),
        });
    }

    fn looked(
        &mut self,
        state_db: &mut DurableStateDb,
        look: Look,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        match look {
            Look::Named(names) => {
                self.held.names = Some(names);
                self.held.store(state_db, now)?;
                self.due = now;
            }
            Look::LeftTheCloud => {}
            Look::ObjectsAreMissing(commits) => {
                let waits = self.waits_for_commits.as_ref();
                if !waits.is_some_and(|(waited, _)| commits.is_subset(waited)) {
                    self.waits_for_commits = Some((commits, now));
                }
                // Each look reads the state in the cloud, and objects can take hours.
                let since = self.waits_for_commits.as_ref().map(|(_, since)| *since);
                self.due = now + next_look(since.unwrap_or(now), now);
            }
            Look::IsInTheMiddle(sent) => {
                // The next look comes with the next file of the state, or in a minute.
                let waits = self.waits_for_the_rest.as_ref();
                if waits.is_none_or(|(before, _)| *before != sent) {
                    self.waits_for_the_rest = Some((sent, now));
                }
            }
            Look::IsClear(names) => {
                self.held.names = Some(names);
                self.held.is_clear = true;
                self.held.store(state_db, now)?;
                self.due = now;
            }
            // The user ends it, and each change here or there is a reason for a look.
            Look::BothHaveCommits(_) => {
                self.due = now + Duration::from_secs(repository::LOOKS_AFTER_A_CHANGE_SECONDS);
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
            Self {
                fixture,
                state_db,
                repositories: Repositories::default(),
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

    /// Two devices with a commit of their own on one branch.
    fn clash() -> Device {
        let mut device = Device::new();
        for side in ["local", "cloud"] {
            device.fixture.index(side, "index", '1');
        }
        assert!(device.waits().is_none());
        assert!(
            device
                .repositories
                .holds(&device.fixture.git().join("HEAD"))
        );
        device
    }

    /// Nobody can say which one goes on, so nothing is written over, and each commit has a ref.
    /// The user reads what to do.
    #[test]
    fn two_states_with_work_wait_and_say_what_ends_that() {
        let mut device = clash();
        for (name, commit) in [("laptop/main", 'b'), ("desktop/main", 'c')] {
            let kept = device.fixture.text(&format!("refs/remotes/{name}"));
            assert_eq!(kept.trim(), id(commit));
        }
        assert_eq!(device.fixture.text("refs/heads/main").trim(), id('b'));
        let head = device.fixture.git().join("HEAD");
        let reason = |device: &Device| {
            let held = device
                .repositories
                .hold(&head, device.now)
                .expect("it waits");
            held.1.to_string()
        };
        let wanted = "waits for you: app was changed on two devices. Commit what is open in it, then run `git merge desktop/main`";
        assert_eq!(reason(&device), wanted);
        // It stays so, also over a restart.
        assert!(device.next_event().is_none());
        device.starts_again();
        assert!(device.repositories.holds(&head));
        assert!(device.next_event().is_none());
        assert_eq!(reason(&device), wanted);
    }

    /// Each way in which the wait ends, soon after the user did it.
    #[test]
    fn a_clash_ends_when_the_user_ends_it() {
        for (what, commit_here) in [("a merge", 'e'), ("a reset", 'c'), ("the same commit", 'e')] {
            let mut device = clash();
            device.fixture.commit("e", "bc");
            let log = format!("ab{commit_here}");
            device.fixture.state(
                "local",
                &[
                    ("refs/heads/main", &commit_here.to_string()),
                    ("logs/HEAD", &crate::repository_work::tests::reflog(&log)),
                ],
            );
            if what == "the same commit" {
                let log = crate::repository_work::tests::reflog("ace");
                device
                    .fixture
                    .state("cloud", &[("refs/heads/main", "e"), ("logs/HEAD", &log)]);
            }
            // A file of the state waits for a minute at a time.
            let head = device.fixture.git().join("HEAD");
            let row = (device.state_db)
                .enqueue_intent(&head, PendingIntentKind::Upload, device.now)
                .expect("enqueue");
            let (_, reason) = device.repositories.hold(&head, device.now).expect("held");
            let later = device.now + Duration::from_secs(3_600);
            (device.state_db)
                .make_due_at(&[row.id], later, Some(reason))
                .expect("it waits");
            let start = device.now;
            let passed = device.next_event_with_its_refs();
            assert!(
                matches!(passed, Some(Event::Passed(_))),
                "{what}: {passed:?}"
            );
            let waited = device.now.duration_since(start).expect("later").as_secs();
            assert!(waited <= 60, "{what}: {waited}");
            let row = device.state_db.intent_record(row.id).expect("read");
            let due = row.expect("the row").available_at;
            assert!(due <= device.now, "{what}: it goes on at once");
            assert!(!device.repositories.holds(&head), "{what}");
            let main = device.fixture.text("refs/heads/main");
            assert_eq!(main.trim(), id(commit_here), "{what}");
        }
        let mut device = clash();
        let project = device.fixture.temp.path().join("local/app");
        std::fs::remove_dir_all(&project).expect("the user removes it");
        assert!(matches!(device.next_event(), Some(Event::Gone(_))));
        assert!(device.repositories.is_idle());
    }

    /// What the status says about each clash is true: the wait ends when the user did it.
    #[test]
    fn the_status_says_what_ends_each_clash() {
        use crate::repository_work::tests::reflog;
        type Files<'a> = &'a [(&'a str, &'a str)];
        struct Case<'a> {
            /// The refs that both sides had last, with the commit.
            last: Files<'a>,
            here: Files<'a>,
            there: Files<'a>,
            says: &'a str,
            /// What the user does. An empty text removes the file.
            then_here: Files<'a>,
            then_there: Files<'a>,
        }
        let index = |content| {
            let files = [(0o100_644, "a.txt", content, 0)];
            crate::git_index::for_tests::index_with(2, &files, None)
        };
        let (own, topic) = ("ref: refs/heads/own", "ref: refs/heads/topic/x");
        let merged = [
            ("HEAD", "ref: refs/heads/main"),
            ("refs/heads/main", "e"),
            ("logs/HEAD", &reflog("abe")),
        ];
        let (first, second, a, b) = (&reflog("7"), &reflog("8"), &reflog("a"), &reflog("ab"));
        let on_main = |commit, log| [("refs/heads/main", commit), ("logs/HEAD", log)];
        let of_the_other = &reflog("ac");
        let cases = [
            Case {
                last: &[],
                here: &[("HEAD", own), ("refs/heads/main", "b"), ("logs/HEAD", b)],
                there: &[],
                says: "Commit what is open in it, then run `git switch main` and `git merge desktop/main`",
                then_here: &merged,
                then_there: &[],
            },
            Case {
                last: &on_main("b", b),
                here: &[("refs/heads/main", "d"), ("logs/HEAD", &reflog("abd"))],
                there: &[
                    ("packed-refs", ""),
                    ("refs/heads/main", "a"),
                    ("logs/HEAD", &reflog("aba")),
                ],
                says: "The branch `main` went back on the other device. Run `git reset --keep desktop/main` to do the same, or `git merge laptop/main` there",
                then_here: &[("refs/heads/main", "a"), ("logs/HEAD", &reflog("abda"))],
                then_there: &[],
            },
            Case {
                last: &[("refs/heads/topic/x", "8")],
                here: &[("refs/heads/topic/x", "f")],
                there: &[("refs/heads/topic/x", "a")],
                says: "The branch `topic/x` went back on the other device. Run `git branch -f topic/x desktop/topic/x` to do the same, or `git merge laptop/topic/x` there",
                then_here: &[],
                then_there: &[("refs/heads/topic/x", "f")],
            },
            Case {
                last: &[],
                here: &[("refs/tags/v1", "7")],
                there: &[("refs/tags/v1", "8")],
                says: "The tag `v1` is another one on the other device. Run `git tag -f v1 desktop/tags/v1` to take that one",
                then_here: &[("refs/tags/v1", "8")],
                then_there: &[],
            },
            Case {
                last: &[("refs/heads/topic/x", "a")],
                here: &[],
                there: &[],
                says: "The branch `topic/x` was deleted here and changed on the other device. Run `git branch topic/x 6666666666`, or delete it there too",
                then_here: &[("refs/heads/topic/x", "6")],
                then_there: &[],
            },
            Case {
                last: &[("refs/heads/own", "a")],
                here: &[],
                there: &[],
                says: "The branch `own` was changed here and deleted on the other device. Delete it here too, or make it there again",
                then_here: &[("refs/heads/own", "")],
                then_there: &[],
            },
            Case {
                last: &on_main("a", a),
                here: &on_main("b", b),
                there: &[
                    ("packed-refs", ""),
                    ("refs/heads/main", "a"),
                    ("logs/HEAD", a),
                    ("index", "2"),
                ],
                says: "Commit or reset what is open in it on the other device",
                then_here: &[],
                then_there: &[("index", "1")],
            },
            Case {
                last: &on_main("a", a),
                here: &[("refs/heads/main", "a"), ("logs/HEAD", a), ("index", "2")],
                there: &[],
                says: "Commit or reset what is open in it here",
                then_here: &[("index", "1")],
                then_there: &[],
            },
            Case {
                last: &[
                    ("HEAD", "ref: refs/heads/main"),
                    ("refs/heads/main", "c"),
                    ("logs/HEAD", of_the_other),
                ],
                here: &[("HEAD", own), ("logs/HEAD", &reflog("ac5"))],
                there: &[("HEAD", topic), ("logs/HEAD", &reflog("ac6"))],
                says: "Check out the same branch in it on both",
                then_here: &[
                    ("HEAD", topic),
                    ("refs/heads/topic/x", "6"),
                    ("logs/HEAD", &reflog("ac56")),
                ],
                then_there: &[],
            },
            Case {
                last: &[],
                here: &[("refs/heads/topic", "7")],
                there: &[],
                says: "Git cannot keep `topic/x` next to `topic`. Rename one of them",
                then_here: &[("refs/heads/topic", ""), ("refs/heads/mine", "7")],
                then_there: &[],
            },
            Case {
                last: &[],
                here: &[("refs/stash", "7"), ("logs/refs/stash", first)],
                there: &[("refs/stash", "8"), ("logs/refs/stash", second)],
                says: "Both have a new stash. Pop or drop the one here",
                then_here: &[("refs/stash", ""), ("logs/refs/stash", "")],
                then_there: &[],
            },
        ];
        for case in cases {
            let mut device = Device::new();
            let says = case.says;
            for (commit, parents) in [("7", "a"), ("8", "a"), ("e", "bc"), ("d", "b"), ("f", "8")] {
                device.fixture.commit(commit, parents);
            }
            let write = |device: &Device, side: &str, files: Files<'_>| {
                let git = device.fixture.temp.path().join(side).join("app/.git");
                for (name, text) in files {
                    match (*name, *text) {
                        (_, "") => std::fs::remove_file(git.join(name)).expect("it was there"),
                        ("index", content) => {
                            let content = content.chars().next().expect("a content");
                            std::fs::write(git.join(name), index(content)).expect("write");
                        }
                        _ => device.fixture.state(side, &[(name, text)]),
                    }
                }
            };
            for side in ["local", "cloud"] {
                write(&device, side, &[("index", "1")]);
            }
            for (name, text) in case.last {
                let last = device.fixture.temp.path().join("last");
                let text = if text.len() == 1 && *name != "logs/HEAD" {
                    format!("{}\n", id(text.chars().next().expect("a letter")))
                } else {
                    text.to_string()
                };
                std::fs::write(&last, text).expect("write");
                device.synced_as(name, &last, None);
            }
            // Where a case says nothing else, both are at the commit of `desktop`.
            write(&device, "local", &on_main("c", of_the_other));
            write(&device, "local", case.here);
            write(&device, "cloud", case.there);
            assert!(device.waits().is_none(), "{says}");
            let head = device.fixture.git().join("HEAD");
            let (_, reason) = device.repositories.hold(&head, device.now).expect("held");
            let wanted = format!("waits for you: app was changed on two devices. {says}");
            assert_eq!(reason, wanted);
            write(&device, "local", case.then_here);
            write(&device, "cloud", case.then_there);
            device.repositories.changed(&head, device.now);
            let ended = device.next_event_with_its_refs();
            assert!(matches!(ended, Some(Event::Passed(_))), "{says}: {ended:?}");
        }
    }

    /// A project, one in a folder, one of the whole sync folder, and a submodule.
    #[test]
    fn the_status_names_the_project_as_the_user_knows_it() {
        let root = Path::new("/sync");
        for (git, name) in [
            ("app/.git", "app"),
            ("work/app/.git", "work/app"),
            (".git", "The git repository"),
            ("app/.git/modules/libs/one", "app/libs/one"),
        ] {
            assert_eq!(project_of(root, &root.join(git)), name);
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
        // The first look names the devices.
        device.tick();
        device.tick();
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
        // The order of the files in one `.git` counts a submodule in.
        let (upload, removal) = (PendingIntentKind::Upload, PendingIntentKind::Delete);
        for (waits, asks, kind, goes_on) in [
            ("index", "refs/remotes/origin/main", upload, true),
            ("packed-refs", "refs/remotes/origin/main", removal, false),
            ("logs/HEAD", "shallow", upload, false),
            ("index", "modules/lib/refs/heads/main", upload, true),
            ("packed-refs", "modules/lib/refs/heads/old", removal, true),
            (
                "modules/lib/index",
                "refs/remotes/origin/main",
                upload,
                false,
            ),
            (
                "objects/ab/cdef",
                "modules/lib/refs/heads/main",
                upload,
                false,
            ),
        ] {
            let found = (device.repositories).holds_apart(&git.join(waits), &git.join(asks), kind);
            assert_eq!(found, goes_on, "{asks} behind {waits}");
        }
        device.starts_again();
        assert!(device.repositories.holds(&git.join("HEAD")));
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
    /// way. With none it ends, and does not land.
    #[test]
    fn a_ref_waits_for_its_commit_and_not_for_ever() {
        let mut device = Device::new();
        let git = device.fixture.git();
        let (at, object) = (git.join("refs/heads/new"), git.join("objects/ab/cdef"));
        let download = [(object.clone(), PendingIntentKind::Download, device.now)];
        (device.state_db)
            .enqueue_intents_coalesced(&download, crate::safeguards::IntentSource::Fresh)
            .expect("enqueue");
        let waits = |device: &mut Device, seconds: u64| {
            let now = device.now + Duration::from_secs(seconds);
            let until = (device.repositories).waits_for_its_commit(&device.state_db, &at, now);
            until.expect("the queue").map(|until| until > now)
        };
        let least = repository::OBJECTS_COME_WITHIN_SECONDS;
        for seconds in [0, least - 1, 10 * least] {
            assert_eq!(waits(&mut device, seconds), Some(true), "{seconds}");
        }
        let row = (device.state_db).lease_next_ready(device.now);
        let row = row.expect("the queue").expect("the object");
        assert!((device.state_db).complete_leased(row.id).expect("it came"));
        assert_eq!(waits(&mut device, 10 * least), None);
        // The next try waits anew.
        assert_eq!(waits(&mut device, 11 * least), Some(true));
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

    /// A stop of the daemon, and a start after a kill, leave git no lock.
    #[test]
    fn no_lock_of_vapor_stays_after_the_daemon() {
        let mut device = Device::new();
        let git = device.fixture.git();
        let begun =
            (device.repositories).begin(&mut device.state_db, &git.join("index"), device.now);
        assert!(begun.expect("begin"));
        std::mem::forget(crate::git_at_work::GitLocks::take(&git).expect("the locks"));
        crate::git_at_work::forget_what_is_held(&git);
        assert!(git.join("index.lock").exists());
        device.starts_again();
        assert!(!git.join("index.lock").exists());
        assert!(!git.join("worktrees/one/HEAD.lock").exists());
    }

    /// Another device wrote a ref for this one meanwhile, with another commit. Both commits
    /// need a name, so the one of this wait gets another one before the branch moves.
    #[test]
    fn a_ref_that_has_another_commit_in_the_cloud_is_not_written_over() {
        let mut device = clash();
        let own = device.fixture.git().join("refs/remotes/laptop/main");
        // The one of the cloud came down.
        std::fs::write(&own, format!("{}\n", id('5'))).expect("write");
        device.repositories.gives_another_name(&own, device.now);
        assert!(device.next_event().is_none());
        assert_eq!(
            device.fixture.text("refs/remotes/laptop/main").trim(),
            id('5')
        );
        assert_eq!(
            device.fixture.text("refs/remotes/laptop/main-2").trim(),
            id('b')
        );
        assert_eq!(device.fixture.text("refs/heads/main").trim(), id('b'));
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
