//! The git repositories whose state is not the same on both sides.
//!
//! Two versions of a branch cannot both have its name, and a conflict copy in a
//! `.git` breaks git. So at the first such file the whole state of the repository
//! waits: nothing of it goes up, and nothing of it comes down, until one state is the
//! one of both devices. Everything else goes on.
//!
//! This is the one place that decides, with both whole states at hand
//! ([`crate::repository_work`]). Most of the time the two say it themselves: one
//! device did nothing, or has the commits of the other one already. When both have
//! work that the other one lacks, the user gets one question for the repository. The
//! commits of both are in the cloud then, and each device has the branches of the
//! other one under its name (`mac-studio/main`).
//!
//! The device that came second holds its state back, so it is the one that asks.
//! The question ends with an answer, or when the two states say it after all, as
//! after a `git merge`. In doubt it stays.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use vapor_providers::{HashAlgorithm, Provider, RemotePath};
use vapor_shared::constants::{self, repository};

use crate::event_intents::PendingIntentKind;
use crate::git_at_work::{Asker, git_dir_of};
use crate::local_version::LocalVersion;
use crate::provider_jobs::{ProviderCall, ProviderCallMode};
use crate::repository_order::{each_intent, since};
use crate::repository_question::{Asking, project_of};
use crate::repository_state::{PACKED_REFS, Which, is_state, says_what_was_done};
use crate::repository_work::{
    After, Failure, Kept, Limit, Look, Names, Settled, Step, Stops, Waited, Work,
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

/// What a file of a state that waits does meanwhile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Hold {
    /// The worker says in a moment which state goes to both.
    Until(SystemTime),
    /// The user has a question. Its work ends, and a scan finds the difference after
    /// the answer.
    UntilTheAnswer,
}

struct Repository {
    held: Held,
    /// When to look next.
    due: SystemTime,
    /// The refs that this question wrote. After a restart the next look finds them.
    kept: Kept,
    /// Those that the decision needs in the cloud before it goes on.
    needed: Kept,
    /// The commits that the cloud names and that are not here, and since when.
    waits_for_commits: Option<(BTreeSet<String>, SystemTime)>,
    /// What the other device sent, with its branch still to come, and since when.
    waits_for_the_rest: Option<(String, SystemTime)>,
    /// The question is open, or was before this start.
    has_a_question: bool,
    /// What the last look at an open question found here.
    open: Option<Open>,
    /// The answer of the user: the side whose work tree both get.
    answer: Option<Answer>,
    /// The refs in `kept` that have another commit in the cloud: they get another name.
    taken: BTreeSet<PathBuf>,
    failure: Option<String>,
}

enum Done {
    Looked(Result<(Look, Kept), Failure>),
    Settled(Result<Step, Failure>),
}

struct Answer {
    choice: Which,
    /// The question is still answered this way in this tick. It can open again, or go.
    holds: bool,
    /// A look found that the answer can be carried out, or a run that did it was killed.
    can_go: bool,
}

/// A look at both sides that ended with the question.
struct Open {
    /// What this device had then. A `git merge` or a `git reset` changes it.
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
    /// How each upload of this device begins its id.
    pub own_op_ids: &'a str,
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
    Ask(PathBuf, Asking),
    /// One state is the one of both now.
    Ended {
        git: PathBuf,
        summary: String,
    },
    /// The same, and nobody was asked.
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

/// Whether git writes the file at `path` again by itself, so that of two versions one is
/// enough.
pub(crate) fn is_made_again(path: &Path) -> bool {
    repository_of(path).is_some_and(|(_, name)| crate::repository_state::is_made_again(&name))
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
                let mut repository = Repository::new(held, now);
                // The work of a state that waited can have ended before this start.
                repository.has_a_question = true;
                found.by_git.insert(repository.held.git.clone(), repository);
            }
        }
        Ok(found)
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.by_git.is_empty() && self.run.is_none()
    }

    /// What the file at `path` waits for, when it belongs to a state that waits.
    pub(crate) fn hold(&self, path: &Path, now: SystemTime) -> Option<Hold> {
        let repository = self.that_holds(path)?;
        let soon = now + Duration::from_secs(repository::LOOKS_AFTER_A_CHANGE_SECONDS);
        Some(match repository.has_a_question {
            true => Hold::UntilTheAnswer,
            false => Hold::Until(soon),
        })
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
        let is_held = is_state(&name) || !repository.is_decided() && is_of_the_other();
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
            repository.needed.remove(path);
            repository.held.is_clear = false;
            repository.open = None;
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

    /// Before the answers of a tick come in with [`Self::answer`].
    pub(crate) fn hear_the_answers(&mut self) {
        for repository in self.by_git.values_mut() {
            if let Some(answer) = &mut repository.answer {
                answer.holds = false;
            }
        }
    }

    /// The user chose the device `choice`. `false` when the repository waits for no such answer.
    pub(crate) fn answer(&mut self, git: &Path, choice: &str, now: SystemTime) -> bool {
        let Some(repository) = self.by_git.get_mut(git) else {
            return false;
        };
        let names = repository.held.names.as_ref();
        let choice = names.and_then(|names| match choice {
            here if here == names.here => Some(Which::Here),
            there if there == names.there => Some(Which::There),
            _ => None,
        });
        let Some(choice) = choice else {
            return false;
        };
        match &mut repository.answer {
            Some(answer) if answer.choice == choice => answer.holds = true,
            _ => {
                repository.answer = Some(Answer {
                    choice,
                    holds: true,
                    can_go: Work::began(git),
                });
                repository.open = None;
                repository.due = now;
            }
        }
        true
    }

    pub(crate) fn tick(
        &mut self,
        state_db: &mut DurableStateDb,
        around: &Around<'_>,
    ) -> Result<Vec<Event>, StateDbError> {
        let mut events = Vec::new();
        for repository in self.by_git.values_mut() {
            repository.answer.take_if(|answer| !answer.holds);
        }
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
            || self.waits_for_the_user_of_git(state_db, around, &git)?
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

    /// Whether the answer needs writes here while git has something open. The user ends that
    /// first, also when it takes days.
    fn waits_for_the_user_of_git(
        &self,
        state_db: &DurableStateDb,
        around: &Around<'_>,
        git: &Path,
    ) -> Result<bool, StateDbError> {
        let answer = self.by_git.get(git).and_then(|one| one.answer.as_ref());
        let comes_here = answer.is_some_and(|answer| answer.choice == Which::There);
        Ok(comes_here && open_here(state_db, around, git)?.is_some())
    }

    /// Whether nothing changed here since the last look at an open question. A look reads the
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
        let Some(repository) = self.by_git.get(git).filter(|one| one.is_decided()) else {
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
            open_here: open_here(state_db, around, git)?,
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
            before_the_locks: std::sync::Mutex::default(),
            #[cfg(test)]
            ends_before: std::sync::atomic::AtomicIsize::new(-1),
        };
        // What the two states say themselves needs no answer.
        let answer = repository.answer.as_ref().filter(|answer| answer.can_go);
        let choice = answer.map(|answer| answer.choice);
        let choice = choice.filter(|_| !repository.held.is_clear);
        let decided = repository.held.names.clone();
        let decided = decided.filter(|_| repository.held.is_clear || choice.is_some());
        let call = ProviderCall::start(around.mode, "repository", move || match decided {
            Some(names) => Done::Settled(work.settle(choice, &names, &waited)),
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
                    if let Some(answer) = &mut repository.answer {
                        answer.can_go = false;
                    }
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
                repository.open = None;
                if matches!(look, Look::BothHaveCommits(_)) {
                    repository.sends_its_own(state_db, &kept, now)?;
                }
                repository.kept = kept;
                repository.needed.clear();
                return repository.looked(state_db, around, look);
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
        let Some(names) = repository.held.names.clone() else {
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
        let was_asked = repository.has_a_question;
        self.forget(state_db, git, now)?;
        Work::forget_the_note(git);
        if !was_asked {
            return Ok(Some(Event::Passed(git.to_path_buf())));
        }
        let (winner, other) = match settled.work_tree {
            Which::Here => (names.here, names.there),
            Which::There => (names.there, names.here),
        };
        Ok(Some(Event::Ended {
            git: git.to_path_buf(),
            summary: format!(
                "both devices are where {winner} was; a commit of {other} that lost its branch \
                 has one under its name"
            ),
        }))
    }

    /// The wait ends, and what waited goes on at once. When there was a question, a scan finds
    /// what changed in the state meanwhile.
    fn forget(
        &mut self,
        state_db: &mut DurableStateDb,
        git: &Path,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let repository = self.by_git.remove(git);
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
                    let is_of_this = row.waits_for.as_deref()
                        == Some(constants::engine::REPOSITORY_ORDER_WAIT_REASON);
                    if row.is_pending && row.available_at > now && is_of_this {
                        waiting.push(row.id);
                    }
                    false
                },
            )?;
        }
        state_db.make_due_at(&waiting, now, None)?;
        if repository.is_some_and(|repository| !repository.has_a_question) {
            return Ok(());
        }
        let is_there = |folder: &&Path| folder.symlink_metadata().is_ok_and(|found| found.is_dir());
        if let Some(folder) = git.ancestors().find(is_there) {
            let scan = [(
                folder.to_path_buf(),
                PendingIntentKind::ReconcileSubtree,
                now,
            )];
            let source = crate::safeguards::IntentSource::ReconcileBacklog;
            state_db.enqueue_intents_coalesced(&scan, source)?;
        }
        Ok(())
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

/// What git has open in the repository or in one of its linked worktrees, begun on this device.
fn open_here(
    state_db: &DurableStateDb,
    around: &Around<'_>,
    git: &Path,
) -> Result<Option<&'static str>, StateDbError> {
    let asker = Asker {
        state_db,
        own_op_ids: around.own_op_ids,
    };
    let linked = std::fs::read_dir(git.join("worktrees"));
    let linked = linked.into_iter().flatten().flatten();
    let folders = std::iter::once(git.to_path_buf()).chain(linked.map(|one| one.path()));
    for folder in folders {
        if let Some(what) = asker.is_open_in(&folder)? {
            return Ok(Some(what));
        }
    }
    Ok(None)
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
            has_a_question: false,
            open: None,
            answer: None,
            taken: BTreeSet::new(),
            failure: None,
        }
    }

    /// Whether a worker carries out what both sides get.
    fn is_decided(&self) -> bool {
        self.held.is_clear || self.answer.is_some()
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

    /// Sends the refs that keep the commits of this device. Those of the other one stay here
    /// until its state goes away in the cloud.
    fn sends_its_own(
        &self,
        state_db: &mut DurableStateDb,
        kept: &Kept,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let Some(names) = &self.held.names else {
            return Ok(());
        };
        let own = self.held.git.join("refs/remotes").join(&names.here);
        let own = kept.iter().filter(|(path, _)| path.starts_with(&own));
        let own = own.map(|(path, commit)| (path.clone(), commit.clone()));
        self.sends(state_db, &own.collect(), now)
    }

    fn looked(
        &mut self,
        state_db: &mut DurableStateDb,
        around: &Around<'_>,
        look: Look,
    ) -> Result<Option<Event>, StateDbError> {
        let now = around.now;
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
            Look::BothHaveCommits(clashing) => {
                self.waits_for_the_rest = None;
                self.has_a_question = true;
                if let Some(answer) = &mut self.answer {
                    // A commit that is not here would lose its name with either answer.
                    answer.can_go = clashing.limit != Some(Limit::ACommitIsAway);
                    if answer.can_go {
                        self.due = now;
                        return Ok(None);
                    }
                }
                self.due = now + Duration::from_secs(repository::LOOKS_AFTER_A_CHANGE_SECONDS);
                self.open = Some(Open {
                    here: versions_in(&self.held.git),
                    next_look: now + Duration::from_secs(repository::LOOKS_AT_AN_OPEN_ONE_SECONDS),
                });
                if self.answer.is_some() {
                    return Ok(None);
                }
                // A run that did not come to its end says nothing about what the user sees now.
                Work::forget_the_note(&self.held.git);
                let Some(names) = &self.held.names else {
                    return Ok(None);
                };
                let project = project_of(&self.held.git, around.local_root);
                let asking = Asking::new(&project, names, *clashing);
                return Ok(Some(Event::Ask(self.held.git.clone(), asking)));
            }
        }
        Ok(None)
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
        /// The answer that the decision has.
        answer: Option<&'static str>,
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
                answer: None,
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
                own_op_ids: "laptop-",
                trash: Some(&self.fixture.trash),
                is_ignored: &|_| self.is_ignored,
                may_work: true,
                now: self.now,
            };
            self.repositories.hear_the_answers();
            if let Some(answer) = self.answer {
                let git = self.fixture.git();
                self.repositories.answer(&git, answer, self.now);
            }
            let events = self.repositories.tick(&mut self.state_db, &around);
            let mut events = events.expect("a tick");
            assert!(events.len() <= 1);
            events.pop()
        }

        fn asks(&mut self) -> Asking {
            let conflict = self.fixture.git().join("logs/HEAD");
            (self.repositories)
                .begin(&mut self.state_db, &conflict, self.now)
                .expect("begin");
            match self.next_event() {
                Some(Event::Ask(git, asking)) => {
                    assert_eq!(git, self.fixture.git());
                    asking
                }
                other => panic!("no question: {other:?}"),
            }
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

    #[test]
    fn the_question_names_both_devices_and_the_merge_that_ends_it() {
        let mut device = Device::new();
        let asking = device.asks();
        assert_eq!(
            asking.question,
            "laptop and desktop both worked in the git repository app before they synced. All \
             commits are safe. Which device has the state that both should use? To have the \
             work of both, commit all files in the folder, then run `git merge desktop/main`, and \
             choose laptop after that."
        );
        let keys: Vec<&str> = asking
            .options
            .iter()
            .map(|option| option.key.as_str())
            .collect();
        assert_eq!(keys, ["laptop", "desktop"]);
        let devices = &asking.evidence["devices"];
        assert_eq!(devices[0]["thisDevice"], true);
        assert_eq!(devices[1]["subject"], "The c");
        assert_eq!(devices[1]["branch"], "main");
        assert_eq!(asking.evidence["merge"], "git merge desktop/main");
        // The refs of the other device stay here until the answer needs them.
        let sent = device.queued(PendingIntentKind::Upload);
        assert!(sent.contains(&"refs/remotes/laptop/main".to_string()));
        let is_own = |name: &String| name.starts_with("refs/remotes/laptop/");
        assert!(sent.iter().all(is_own), "{sent:?}");
    }

    /// The other device sent its branch and went off before its commit. With either answer the
    /// commit would lose its last name there, so nobody can choose, and an answer that is given
    /// already waits, also over a restart.
    #[test]
    fn a_commit_that_is_away_holds_each_answer_until_it_comes() {
        for is_answered in [false, true] {
            let mut device = Device::new();
            let asking = device.asks();
            assert_eq!(asking.options.len(), 2);
            let object = device.fixture.git().join("objects/cc");
            let away = device.fixture.temp.path().join("away");
            std::fs::rename(&object, &away).expect("the commit did not come");
            let head = device.fixture.git().join("HEAD");
            device.repositories.changed(&head, device.now);
            if is_answered {
                device.answer = Some("laptop");
                device.starts_again();
                assert!(device.next_event_with_its_refs().is_none());
            } else {
                let Some(Event::Ask(_, asking)) = device.next_event() else {
                    panic!("the question stays, with no answer");
                };
                assert_eq!(asking.options, []);
                let says = "A commit of desktop is not here yet";
                assert!(asking.question.contains(says), "{}", asking.question);
                assert_eq!(asking.evidence["devices"][1]["isWhole"], false);
                assert_eq!(asking.evidence["merge"], serde_json::Value::Null);
            }
            assert_eq!(device.fixture.text("refs/heads/main").trim(), id('b'));

            std::fs::rename(&away, &object).expect("it comes");
            device.repositories.changed(&head, device.now);
            match device.next_event_with_its_refs() {
                Some(Event::Ended { .. }) => assert!(is_answered),
                Some(Event::Ask(_, asking)) => {
                    assert!(!is_answered);
                    assert_eq!(asking.options.len(), 2);
                }
                other => panic!("{is_answered}: {other:?}"),
            }
            let kept = device.fixture.text("refs/remotes/desktop/main");
            assert_eq!(kept.trim(), id('c'), "{is_answered}");
        }
    }

    /// The other device removes or moves the project while Vapor is off, and the user answers.
    /// An empty place in the cloud says nothing about the branches here.
    #[test]
    fn an_answer_removes_nothing_when_the_project_left_the_cloud() {
        for answer in ["laptop", "desktop"] {
            let mut device = Device::new();
            for name in ["HEAD", "refs/heads/main", "refs/heads/own"] {
                device.synced(name);
            }
            device.asks();
            std::fs::remove_dir_all(device.fixture.cloud_git()).expect("the project goes");
            device.answer = Some(answer);
            device.starts_again();
            let gone = (0..40).find_map(|_| device.tick());
            assert!(matches!(gone, Some(Event::Gone(_))), "{answer}: {gone:?}");
            assert_eq!(device.fixture.text("refs/heads/main").trim(), id('b'));
            assert_eq!(device.fixture.text("refs/heads/own").trim(), id('5'));
        }
    }

    /// The question opens again, for example because the trash is off now. No worker goes on with
    /// the old answer, and another one counts.
    #[test]
    fn an_answer_goes_with_its_question() {
        let mut device = Device::new();
        device.asks();
        device.answer = Some("desktop");
        device.tick();
        device.answer = None;
        let asked = device.next_event_with_its_refs();
        assert!(matches!(asked, Some(Event::Ask(..))), "{asked:?}");
        assert_eq!(device.fixture.text("refs/heads/main").trim(), id('b'));
        device.answer = Some("laptop");
        let ended = device.next_event_with_its_refs();
        assert!(matches!(ended, Some(Event::Ended { .. })), "{ended:?}");
        assert_eq!(device.fixture.text("refs/heads/main").trim(), id('b'));
    }

    /// A look is under way while the user answers. What it finds is no reason to wait for the
    /// next look at an open question.
    #[test]
    fn an_answer_during_a_look_goes_on_at_once() {
        let mut device = Device::new();
        device.asks();
        let index = device.fixture.git().join("index");
        device.repositories.changed(&index, device.now);
        while device.repositories.run.is_none() {
            device.tick();
        }
        device.answer = Some("laptop");
        let start = device.now;
        assert!(matches!(
            device.next_event_with_its_refs(),
            Some(Event::Ended { .. })
        ));
        let waited = device.now.duration_since(start).expect("later").as_secs();
        assert!(waited <= 60, "{waited}");
    }

    /// A run with no question began to write what the other device has, and did not come to its
    /// end. The user sees what is here now, and their answer counts.
    #[test]
    fn a_note_of_an_earlier_run_does_not_win_over_an_answer() {
        let mut device = Device::new();
        device.asks();
        let note = device.fixture.leave_the_note_of(Which::There);
        // `begin` forgets a note, so this one is of a run after it.
        device.repositories = Repositories::load(&device.state_db, device.now).expect("load");
        assert!(matches!(device.next_event(), Some(Event::Ask(..))));
        assert!(!note.exists());
        device.answer = Some("laptop");
        assert!(matches!(
            device.next_event_with_its_refs(),
            Some(Event::Ended { .. })
        ));
        assert_eq!(device.fixture.text("refs/heads/main").trim(), id('b'));
    }

    /// What the question says about each clash is true: it goes when the user did that.
    #[test]
    fn the_question_says_what_ends_each_clash() {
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
            let asking = device.asks();
            assert_eq!(asking.evidence["byHand"], says);
            // Where a merge ends it, the question says that alone.
            let step = asking.evidence["merge"].as_str().unwrap_or(says);
            assert!(asking.question.contains(step), "{}", asking.question);
            let head = device.fixture.git().join("HEAD");
            write(&device, "local", case.then_here);
            write(&device, "cloud", case.then_there);
            device.repositories.changed(&head, device.now);
            let ended = device.next_event_with_its_refs();
            let is_over = matches!(ended, Some(Event::Ended { .. }));
            assert!(is_over, "{says}: {ended:?}");
        }
    }

    #[test]
    fn the_state_waits_and_everything_else_goes_on() {
        let mut device = Device::new();
        let git = device.fixture.git();
        assert!(!device.repositories.holds(&git.join("HEAD")));
        device.asks();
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
        assert!(
            device
                .repositories
                .holds(&git.join("refs/remotes/desktop/main"))
        );
    }

    #[test]
    fn an_answer_outlives_a_restart_and_the_refs_of_the_other_device_go_first() {
        let mut device = Device::new();
        device.asks();
        let git = device.fixture.git();
        device.answer = Some("laptop");
        device.starts_again();
        assert!(
            device.next_event().is_none(),
            "the cloud lacks the refs of desktop"
        );
        assert_eq!(
            device.queued(PendingIntentKind::Upload),
            ["refs/remotes/desktop/main", "refs/remotes/laptop/main"]
        );
        assert!(
            !device
                .repositories
                .holds(&git.join("refs/remotes/desktop/main"))
        );
        device.synced("refs/remotes/desktop/main");
        device.synced("refs/remotes/laptop/main");
        assert!(matches!(device.next_event(), Some(Event::Ended { .. })));
        assert!(!device.repositories.holds(&git.join("HEAD")));
        let uploads = device.queued(PendingIntentKind::Upload);
        for name in ["index", "refs/heads/main", "logs/HEAD", "refs/heads/own"] {
            assert!(
                uploads.iter().any(|queued| queued == name),
                "{name} in {uploads:?}"
            );
        }
        // The other `packed-refs` stays: the file of `main` hides its old commit. `main` leads to
        // the commit of this device again, so its ref goes.
        assert_eq!(
            device.queued(PendingIntentKind::Delete),
            ["ORIG_HEAD", "refs/remotes/laptop/main"]
        );
        device.starts_again();
        assert!(
            !device.repositories.holds(&git.join("HEAD")),
            "nothing is left of it"
        );
    }

    /// The refs that the question wrote are here since the look, and the cloud has none of them.
    #[test]
    fn an_answer_with_no_restart_sends_the_refs_of_the_other_device_too() {
        let mut device = Device::new();
        device.asks();
        device.answer = Some("laptop");
        assert!(device.next_event().is_none(), "the cloud lacks the refs");
        for name in device.queued(PendingIntentKind::Upload) {
            device.synced(&name);
        }
        assert!(matches!(device.next_event(), Some(Event::Ended { .. })));
        assert_eq!(device.fixture.text("refs/heads/main").trim(), id('b'));
    }

    /// git waits for the user here, as in a merge with a conflict. Until that ends the state of
    /// the other device cannot come, and an answer that is given already waits too.
    #[test]
    fn nothing_comes_into_a_merge_that_is_open_here() {
        let mut device = Device::new();
        device.asks();
        let git = device.fixture.git();
        let merge = git.join("MERGE_HEAD");
        device.fixture.state("local", &[("MERGE_HEAD", "c")]);
        let changes = |device: &mut Device| {
            device.repositories.changed(&git.join("index"), device.now);
            match device.next_event() {
                Some(Event::Ask(_, asking)) => asking,
                other => panic!("no question: {other:?}"),
            }
        };
        let asking = changes(&mut device);
        assert_eq!(asking.options.len(), 1);
        assert_eq!(asking.options[0].key, "laptop");
        assert_eq!(asking.evidence["open"], "a merge");
        assert!((asking.question).contains("git has a merge open in the folder"));
        std::fs::remove_file(&merge).expect("the user ends it");
        assert_eq!(changes(&mut device).options.len(), 2);

        device.answer = Some("desktop");
        device.fixture.state("local", &[("MERGE_HEAD", "c")]);
        assert!(device.next_event_with_its_refs().is_none());
        assert_eq!(device.fixture.text("refs/heads/main").trim(), id('b'));
        std::fs::remove_file(&merge).expect("the user ends it");
        assert!(matches!(
            device.next_event_with_its_refs(),
            Some(Event::Ended { .. })
        ));
        // git packed the branch on the other device.
        assert_eq!(device.fixture.text("refs/heads/main"), "");
        assert!(device.fixture.text("packed-refs").contains(&id('c')));
    }

    /// No branch differs then, and still nothing but the user can say where both devices are.
    #[test]
    fn with_two_branches_the_question_is_about_the_one_that_is_checked_out() {
        let mut device = Device::new();
        device
            .fixture
            .state("local", &[("HEAD", "ref: refs/heads/own\n")]);
        let asking = device.asks();
        assert_eq!(
            asking.question,
            "laptop and desktop both worked in the git repository app before they synced, laptop \
             on own and desktop on main. All commits are safe. Which device has the branch that \
             both should have checked out? Or end the difference in the repository yourself. \
             Commit what is open in it, then run `git switch main` and `git merge desktop/main`."
        );
        assert_eq!(asking.evidence["merge"], serde_json::Value::Null);
    }

    /// The files of a state whose worker is not done wait for some seconds. With a
    /// question open their work ends: that can take days.
    #[test]
    fn the_work_of_a_state_waits_for_the_worker_and_ends_with_a_question() {
        let mut device = Device::new();
        let head = device.fixture.git().join("HEAD");
        (device.repositories)
            .begin(&mut device.state_db, &head, device.now)
            .expect("begin");
        let held = device.repositories.hold(&head, device.now);
        assert!(matches!(held, Some(Hold::Until(until)) if until > device.now));
        assert!(matches!(device.next_event(), Some(Event::Ask(..))));
        let held = device.repositories.hold(&head, device.now);
        assert_eq!(held, Some(Hold::UntilTheAnswer));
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

    /// Each way in which the user ends the question with no answer, soon after they did it.
    #[test]
    fn a_question_ends_soon_after_the_user_ended_the_clash() {
        for (what, commit_here) in [("a merge", 'e'), ("a reset", 'c'), ("the same commit", 'e')] {
            let mut device = Device::new();
            for side in ["local", "cloud"] {
                device.fixture.index(side, "index", '1');
            }
            device.asks();
            // The user takes hours, and nothing happens meanwhile.
            device.now += Duration::from_secs(10_000);
            assert!(matches!(device.next_event(), Some(Event::Ask(..))));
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
            // A file of the state that waited since before the question.
            let head = device.fixture.git().join("HEAD");
            let row = (device.state_db)
                .enqueue_intent(&head, PendingIntentKind::Upload, device.now)
                .expect("enqueue");
            let reason = constants::engine::REPOSITORY_ORDER_WAIT_REASON;
            let later = device.now + Duration::from_secs(3_600);
            (device.state_db)
                .make_due_at(&[row.id], later, Some(reason))
                .expect("it waits");
            let start = device.now;
            let passed = device.next_event_with_its_refs();
            assert!(
                matches!(passed, Some(Event::Ended { .. })),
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
        let begun =
            (device.repositories).begin(&mut device.state_db, &git.join("logs/HEAD"), device.now);
        assert!(begun.expect("begin"));
        assert!(
            device.next_event().is_none(),
            "the cloud lacks the ref of `c`"
        );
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
    /// need a name, so the one of this wait gets another one.
    #[test]
    fn a_ref_that_has_another_commit_in_the_cloud_is_not_written_over() {
        let mut device = Device::new();
        let git = device.fixture.git();
        device.asks();
        let own = git.join("refs/remotes/laptop/main");
        assert!(device.repositories.keeps_a_commit_at(&own));
        // The one of the cloud came down.
        std::fs::write(&own, format!("{}\n", id('5'))).expect("write");
        device.repositories.gives_another_name(&own, device.now);
        assert!(matches!(device.next_event(), Some(Event::Ask(..))));
        assert_eq!(
            device.fixture.text("refs/remotes/laptop/main").trim(),
            id('5')
        );
        assert_eq!(
            device.fixture.text("refs/remotes/laptop/main-2").trim(),
            id('b')
        );
        let sent = device.queued(PendingIntentKind::Upload);
        assert!(sent.contains(&"refs/remotes/laptop/main-2".to_string()));
    }

    #[test]
    fn a_project_that_goes_takes_its_question_along() {
        let mut device = Device::new();
        device.asks();
        let project = device.fixture.temp.path().join("local/app");
        std::fs::remove_dir_all(&project).expect("the user removes it");
        assert!(matches!(device.next_event(), Some(Event::Gone(_))));
        let scans = (device.state_db)
            .queued_paths_of_kind(PendingIntentKind::ReconcileSubtree)
            .expect("the queue");
        assert_eq!(scans, [device.fixture.temp.path().join("local")]);
    }
}
