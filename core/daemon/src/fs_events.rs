use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::SystemTime;

use vapor_platform::fs_watch::{
    FsWatcher, FsWatcherError, WatchErrorHandler, WatchEvent, WatchEventKind, keeps_watches,
    start_native_watcher_with_error_handler,
};
use vapor_shared::constants;

use crate::event_intents::PendingIntentKind;
use crate::logging;
use crate::path_filter::{
    EventPathFilter, EventPathFilterOptions, IgnoreFileState, RulesChange, UnknownRules,
    ignore_file_state,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FsEventKind {
    Created,
    Modified,
    Removed,
    Renamed,
    /// Not the content ([`WatchEventKind::Attributes`]).
    Attributes,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsEventRecord {
    pub path: PathBuf,
    pub kind: FsEventKind,
    pub observed_at: SystemTime,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsEventErrorRecord {
    pub description: String,
}

pub trait FsEventRecording: Send + Sync + 'static {
    fn record_event(&self, event: FsEventRecord);
    fn record_error(&self, error: FsEventErrorRecord);
}

#[derive(Debug)]
pub struct LoggingFsEventRecorder;

impl FsEventRecording for LoggingFsEventRecorder {
    fn record_event(&self, event: FsEventRecord) {
        logging::debug(
            "Recorded filesystem callback metadata",
            &[
                ("event_kind", format!("{:?}", event.kind)),
                ("path", event.path.display().to_string()),
            ],
        );
    }

    fn record_error(&self, error: FsEventErrorRecord) {
        logging::warning(
            "Filesystem callback returned an error",
            &[("error", error.description)],
        );
    }
}

#[derive(Debug)]
pub enum FsEventsWatcherError {
    EmptyWatchRoot,
    WatchRootMissing(PathBuf),
    WatchRootNotDirectory(PathBuf),
    WatchRootCanonicalizeFailed(PathBuf, std::io::Error),
    /// The shared filter was built for a different root than the watcher's;
    /// its `strip_prefix` would fail for every event and silently disable
    /// all ignore rules. A hard error so misuse fails loudly on every
    /// build profile, not only under `debug_assert`.
    FilterRootMismatch {
        watch_root: PathBuf,
        filter_root: PathBuf,
    },
    Platform(FsWatcherError),
    /// The bridge thread that drains platform watch events could not be
    /// spawned.
    BridgeSpawn(std::io::Error),
}

impl Display for FsEventsWatcherError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyWatchRoot => write!(f, "watch root must not be empty"),
            Self::WatchRootMissing(path) => {
                write!(f, "watch root does not exist: {}", path.display())
            }
            Self::WatchRootNotDirectory(path) => {
                write!(f, "watch root is not a directory: {}", path.display())
            }
            Self::WatchRootCanonicalizeFailed(path, error) => {
                write!(
                    f,
                    "failed to canonicalize watch root {}: {error}",
                    path.display()
                )
            }
            Self::FilterRootMismatch {
                watch_root,
                filter_root,
            } => write!(
                f,
                "path filter root {} does not match watch root {}",
                filter_root.display(),
                watch_root.display()
            ),
            Self::Platform(error) => write!(f, "platform fs-watch error: {error}"),
            Self::BridgeSpawn(error) => {
                write!(f, "cannot spawn fs-watch bridge thread: {error}")
            }
        }
    }
}

impl Error for FsEventsWatcherError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::WatchRootCanonicalizeFailed(_, error) => Some(error),
            Self::Platform(error) => Some(error),
            Self::BridgeSpawn(error) => Some(error),
            _ => None,
        }
    }
}

impl From<FsWatcherError> for FsEventsWatcherError {
    fn from(value: FsWatcherError) -> Self {
        Self::Platform(value)
    }
}

/// Live, swappable path filter shared between the fs-watch bridge and
/// the runtime thread.
///
/// The bridge reads it (cheap `RwLock` read) and flags a reload when it
/// observes a change to an ignore file. The rebuild (a tree walk for
/// ignore files, then glob compilation) is started by the runtime
/// thread and runs on a worker ([`SharedEventPathFilter::drive_rebuild`]);
/// the rules in force stay in force until the new ones are in. Ignore
/// rule edits take effect without a daemon restart and without heavy
/// work on the bridge or the tick thread.
pub struct SharedEventPathFilter {
    watch_root: PathBuf,
    options: RwLock<EventPathFilterOptions>,
    filter: RwLock<EventPathFilter>,
    reload_requested: AtomicBool,
    /// The rebuild in flight, if any, with its number.
    rebuild: std::sync::Mutex<Option<(u64, crate::provider_jobs::ProviderCall<EventPathFilter>)>>,
    /// How many rebuilds started, and the number of the last one that
    /// landed.
    rebuilds_started: std::sync::atomic::AtomicU64,
    rebuilds_landed: std::sync::atomic::AtomicU64,
    /// The ignore files a reload was asked for, each with the state it
    /// had and the number of the first rebuild that can hold it.
    awaited_ignore_files:
        std::sync::Mutex<std::collections::BTreeMap<PathBuf, (IgnoreFileState, u64)>>,
    /// Counts the rebuilds that changed what the rules decide. A
    /// runtime that sees a new value queues a whole-scope reconcile:
    /// a file the old rules hid is in scope now, and nothing else
    /// would notice it until it changes.
    rules_generation: std::sync::atomic::AtomicU64,
    /// The rules that others replaced, each with its number, until every
    /// profile on this folder marked the rows that they hide. A profile takes
    /// in one pass all that came until then, and one that is suspended has
    /// left, so they do not add up.
    replaced_rules: std::sync::Mutex<Vec<(u64, EventPathFilter)>>,
    /// Where each set of rules differs from the one before it, with the number
    /// of the new set, until every profile on this folder marked for it.
    changes: std::sync::Mutex<Vec<(u64, RulesChange)>>,
    /// The number of the last rules that each of these profiles marked for.
    rules_marked: std::sync::Mutex<Vec<std::sync::Weak<std::sync::atomic::AtomicU64>>>,
    /// Whether the ignore files of the tree were read one time. Until
    /// then the rules in force are the ones `vapor.json` gives, and
    /// nothing is released on their word alone.
    first_rules_landed: AtomicBool,
    /// When a rebuild that failed is tried again. While it is set the
    /// rules in force are out of date, like while a rebuild runs.
    retry_at: std::sync::Mutex<Option<std::time::Instant>>,
    /// The reason of the last rebuild that failed, until one lands: a
    /// failure with the same reason writes no new ERROR line.
    last_failure: std::sync::Mutex<Option<String>>,
    /// The look at what stopped a read of the rules of a folder.
    unknown_rules_look: std::sync::Mutex<UnknownRulesLook>,
    /// Whether the daemon renamed a folder while a read of the ignore
    /// files runs. That read can find the folder at neither name, so its
    /// answer is not put in force.
    renamed_during_a_read: AtomicBool,
    /// The answers of [`Self::holds_the_rules_above`] for folders, until
    /// [`Self::forget_folder_answers`], a reload that is asked for, or a
    /// rebuild that lands.
    folder_answers: std::sync::Mutex<FolderAnswers>,
    /// Makes the next rebuild fail, to test what a failure does.
    #[cfg(test)]
    fail_next_rebuild: AtomicBool,
    /// Set by [`Self::keep_spellings_apart`].
    #[cfg(test)]
    keeps_spellings_apart: AtomicBool,
}

/// The tries, on a worker, to read what keeps the rules of a folder
/// unknown. A repair of it gives an event in most cases, and the event
/// asks for a reload; permissions of a folder above, or a disk that
/// answers again, give none.
#[derive(Default)]
struct UnknownRulesLook {
    /// The look in flight: whether something can be read now.
    call: Option<crate::provider_jobs::ProviderCall<bool>>,
    /// When the next one starts.
    due: Option<std::time::Instant>,
}

/// The answers kept for folders, and how many times they were
/// forgotten: an answer looked up while they were forgotten is out of
/// date, and is not kept.
#[derive(Default)]
struct FolderAnswers {
    clears: u64,
    by_folder: std::collections::HashMap<PathBuf, FolderAnswer>,
}

/// What [`SharedEventPathFilter::holds_the_rules_above`] found for a
/// folder.
#[derive(Clone, Copy, Debug)]
struct FolderAnswer {
    /// The rules in force were read from each ignore file of the folder
    /// and of the folders above it.
    held: bool,
    /// A rebuild reads the ignore files of the folder: no folder on the
    /// way to it is hidden, left out of the read, or a link.
    read: bool,
}

impl std::fmt::Debug for SharedEventPathFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedEventPathFilter")
            .field("watch_root", &self.watch_root)
            .field("rules_generation", &self.rules_generation())
            .finish_non_exhaustive()
    }
}

impl SharedEventPathFilter {
    /// The rules `vapor.json` gives are in force at once. The ignore
    /// files of the tree are read by the first [`Self::drive_rebuild`],
    /// which the daemon runs on a worker: the walk for them can take
    /// long in a large tree, and a profile is composed on the tick
    /// thread. [`Self::rules_ready`] says when they are in.
    pub fn new(watch_root: &Path, options: EventPathFilterOptions) -> Self {
        let filter = EventPathFilter::without_ignore_files(watch_root, &options);
        Self {
            watch_root: watch_root.to_path_buf(),
            options: RwLock::new(options),
            filter: RwLock::new(filter),
            reload_requested: AtomicBool::new(true),
            rebuild: std::sync::Mutex::new(None),
            rebuilds_started: std::sync::atomic::AtomicU64::new(0),
            rebuilds_landed: std::sync::atomic::AtomicU64::new(0),
            awaited_ignore_files: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            rules_generation: std::sync::atomic::AtomicU64::new(0),
            replaced_rules: std::sync::Mutex::default(),
            changes: std::sync::Mutex::default(),
            rules_marked: std::sync::Mutex::default(),
            first_rules_landed: AtomicBool::new(false),
            retry_at: std::sync::Mutex::new(None),
            last_failure: std::sync::Mutex::new(None),
            unknown_rules_look: std::sync::Mutex::new(UnknownRulesLook::default()),
            renamed_during_a_read: AtomicBool::new(false),
            folder_answers: std::sync::Mutex::new(FolderAnswers::default()),
            #[cfg(test)]
            fail_next_rebuild: AtomicBool::new(false),
            #[cfg(test)]
            keeps_spellings_apart: AtomicBool::new(false),
        }
    }

    /// The rules and switches of `vapor.json` that are in force.
    pub(crate) fn options(&self) -> EventPathFilterOptions {
        self.options
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// [`Self::new`] with the ignore files read before it returns, for
    /// a caller with no tick loop to drive the first rebuild.
    pub fn with_ignore_files_read(watch_root: &Path, options: EventPathFilterOptions) -> Self {
        let filter = Self::new(watch_root, options);
        filter.rebuild_if_requested();
        filter
    }

    /// Whether the ignore files of the tree were read one time.
    pub fn rules_ready(&self) -> bool {
        self.first_rules_landed.load(Ordering::Acquire)
    }

    /// The number of the rules in force: 0 until the ignore files were read
    /// one time, and one more with each change of what the rules decide.
    pub(crate) fn rules_number(&self) -> u64 {
        match self.rules_ready() {
            true => 1 + self.rules_generation(),
            false => 0,
        }
    }

    /// Takes in a profile that marks the rows of its index for each set of
    /// rules ([`crate::rule_marks`]), from the one in force on. The answer
    /// holds the number of the last set that it marked for, and the profile
    /// leaves when it drops the answer.
    pub(crate) fn marks_rows(&self) -> Arc<std::sync::atomic::AtomicU64> {
        let last = std::sync::atomic::AtomicU64::new(self.rules_number().saturating_sub(1));
        let last = Arc::new(last);
        self.rules_marked
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Arc::downgrade(&last));
        last
    }

    /// Asks the rules that came into force after the ones with the number
    /// `last`, up to the number `upto`, the oldest first: the replaced ones,
    /// and the ones in force when that is their number.
    pub(crate) fn with_rules_between<T>(
        &self,
        last: u64,
        upto: u64,
        ask: impl FnOnce(&[&EventPathFilter]) -> T,
    ) -> T {
        let in_force = self.rules();
        let replaced = self
            .replaced_rules
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut rules: Vec<&EventPathFilter> = replaced
            .iter()
            .filter(|(number, _)| (last + 1..=upto).contains(number))
            .map(|(_, rules)| rules)
            .collect();
        if self.rules_number() == upto {
            rules.push(&in_force);
        }
        ask(&rules)
    }

    /// Where the rules with the number `upto` can decide a path in another way
    /// than the ones with the number `last`, or a set between them.
    pub(crate) fn change_between(&self, last: u64, upto: u64) -> RulesChange {
        let changes = self
            .changes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut change = None;
        for number in last + 1..=upto {
            // A profile that came later finds no word about a set before it.
            let Some((_, next)) = changes.iter().find(|(new, _)| *new == number) else {
                return RulesChange::Everywhere;
            };
            change = Some(match change {
                None => next.clone(),
                Some(before) => next.clone().and(before, &self.watch_root),
            });
        }
        change.unwrap_or(RulesChange::Everywhere)
    }

    #[cfg(test)]
    pub(crate) fn replaced_rules_kept(&self) -> usize {
        self.replaced_rules.lock().expect("rules").len()
    }

    /// Lets go of the replaced rules that every profile marked for.
    pub(crate) fn forget_marked_rules(&self) {
        let last = {
            let mut marked = self
                .rules_marked
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            marked.retain(|last| last.strong_count() > 0);
            marked
                .iter()
                .filter_map(|last| last.upgrade())
                .map(|last| last.load(Ordering::Acquire))
                .min()
        };
        let is_needed = |number: u64| last.is_some_and(|last| number > last);
        self.replaced_rules
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(number, _)| is_needed(*number));
        self.changes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(number, _)| is_needed(*number));
    }

    /// Whether a rebuild was asked for, runs, or failed and waits for
    /// its next try: the rules in force may not be the rules of the
    /// ignore files as they are now.
    pub fn rebuild_pending(&self) -> bool {
        self.reload_requested.load(Ordering::Acquire)
            || self
                .rebuild
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_some()
            || self
                .retry_at
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_some()
    }

    /// The number of the last rebuild that put its rules in force. Each
    /// runtime that reads this filter compares it with the number it
    /// saw last: profiles with one local root share the filter, and
    /// each one has its own folders that wait for a rebuild.
    pub(crate) fn rebuilds_landed(&self) -> u64 {
        self.rebuilds_landed.load(Ordering::Acquire)
    }

    /// Whether the rules in force were read from the ignore file at
    /// `path` in the state it has now.
    pub(crate) fn covers(&self, path: &Path, state: IgnoreFileState) -> bool {
        self.filter
            .read()
            .expect("SharedEventPathFilter lock poisoned")
            .has_loaded(path, state)
    }

    /// [`Self::covers`], and a reload when the answer is no. A caller
    /// that gets `false` waits with what the rules of that file decide:
    /// the files next to it, the folders under it. The wait ends when a
    /// rebuild that started after the request lands. If the rules still
    /// do not hold the file then (a folder that the rebuild does not
    /// enter), the answer is `true`: the rules in force are the rules
    /// there are. A folder whose file cannot be read, or that cannot be
    /// listed, waits by another answer ([`Self::unknown_rules_above`]).
    pub(crate) fn covers_or_requests(&self, path: &Path, state: IgnoreFileState) -> bool {
        if self.covers(path, state) {
            return true;
        }
        let path = &self.rules().ignore_file_as_named(path);
        let mut awaited = self
            .awaited_ignore_files
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((awaited_state, needed)) = awaited.get(path)
            && *awaited_state == state
        {
            return self.rebuilds_landed.load(Ordering::Acquire) >= *needed;
        }
        // A rebuild that runs now may have passed this folder already;
        // the next one to start is the first that can hold the file.
        let needed = self.rebuilds_started.load(Ordering::Acquire) + 1;
        awaited.insert(path.to_path_buf(), (state, needed));
        self.request_reload();
        false
    }

    /// The folder above `path` whose ignore rules are not known. Nothing
    /// at `path` syncs until they are. The disk is asked only for a path
    /// that names such a folder by other capitals.
    pub(crate) fn unknown_rules_above(&self, path: &Path) -> Option<UnknownRules> {
        self.rules().unknown_rules_above(path).cloned()
    }

    /// [`Self::unknown_rules_above`], with `folder` itself.
    pub(crate) fn unknown_rules_at_or_above(&self, folder: &Path) -> Option<UnknownRules> {
        self.rules().unknown_rules_at_or_above(folder).cloned()
    }

    /// The first folder at `path` or under it whose ignore rules are
    /// not known. A removal of `path` would take it along. One that is
    /// gone from this device holds nothing back: the watcher reports the
    /// folder that left and not what it held, so the reload is asked for
    /// here.
    pub(crate) fn unknown_rules_at_or_under(&self, path: &Path) -> Option<UnknownRules> {
        let found: Vec<UnknownRules> = self
            .rules()
            .unknown_rules_at_or_under(path)
            .into_iter()
            .cloned()
            .collect();
        found.into_iter().find(|unknown| {
            let gone = fs::symlink_metadata(&unknown.folder)
                .is_err_and(|error| crate::path_filter::nothing_is_there(&error));
            if gone {
                self.request_reload();
            }
            !gone
        })
    }

    /// The daemon gave the folder at `old_path` the path `new_path`, and
    /// the watcher reports that as an echo. A folder whose ignore rules
    /// are not known went along: it waits under its new path from now on,
    /// for the next change of the same page of the feed too. The ignore
    /// files are read again, because the rules name the old path.
    pub(crate) fn note_own_rename(&self, old_path: &Path, new_path: &Path) {
        let a_read_runs = self
            .rebuild
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some();
        if a_read_runs {
            self.renamed_during_a_read.store(true, Ordering::Release);
        }
        if !self.rules().has_unknown_rules() {
            return;
        }
        let moved = self
            .filter
            .write()
            .expect("SharedEventPathFilter lock poisoned")
            .move_unknown_rules(old_path, new_path);
        if moved {
            self.request_reload();
        }
    }

    /// The folder with unknown ignore rules that holds work of `kind` at
    /// `path` back: one above the path; for a walk, the folder at the
    /// path too; and for work that removes or replaces what is at the
    /// path, one under it too.
    pub(crate) fn unknown_rules_for(
        &self,
        path: &Path,
        kind: PendingIntentKind,
    ) -> Option<UnknownRules> {
        match kind {
            PendingIntentKind::ReconcileSubtree => self.unknown_rules_at_or_above(path),
            PendingIntentKind::Upload
            | PendingIntentKind::Rename
            | PendingIntentKind::CompareContent => self.unknown_rules_above(path),
            PendingIntentKind::Delete
            | PendingIntentKind::Download
            | PendingIntentKind::ApplyRemoteDelete => self
                .unknown_rules_above(path)
                .or_else(|| self.unknown_rules_at_or_under(path)),
        }
    }

    /// Whether work of `kind` may start its change at `path` now. Each
    /// step that changes something asks this right before it, whatever
    /// asked earlier: the plan of the work can be from before the rules
    /// that are in force now, and those can be from before the ignore
    /// files that are there now. No, when [`Self::may_touch`] says no, or
    /// when a rule hides the path: the planner ends such work.
    pub(crate) fn may_start(&self, path: &Path, kind: PendingIntentKind) -> bool {
        self.may_touch(path, kind) && !(kind.ends_at_a_hidden_path() && self.should_ignore(path))
    }

    /// [`Self::may_start`] for a path that the work takes something from
    /// or puts something at, and for a folder that gets another place: a
    /// rule that hides one name of a move is judged with the move. No,
    /// while the ignore files are read again, or when a folder with
    /// unknown rules holds the work back.
    pub(crate) fn may_touch(&self, path: &Path, kind: PendingIntentKind) -> bool {
        !self.rebuild_pending() && self.unknown_rules_for(path, kind).is_none()
    }

    /// The folders whose ignore rules are not known. One in another is
    /// left out.
    pub(crate) fn folders_with_unknown_rules(&self) -> Vec<UnknownRules> {
        self.rules()
            .folders_with_unknown_rules()
            .into_iter()
            .cloned()
            .collect()
    }

    fn rules(&self) -> std::sync::RwLockReadGuard<'_, EventPathFilter> {
        self.filter
            .read()
            .expect("SharedEventPathFilter lock poisoned")
    }

    /// Tries again to read what keeps the rules of a folder unknown, on
    /// a worker, one time each `IGNORE_RULES_RETRY_SECONDS`, and asks
    /// for a reload when something of it can be read or is gone. The
    /// reload reads the whole tree and holds the work of the profile
    /// while it runs, so it is not the try itself. `now` is the clock of
    /// the runtime.
    pub(crate) fn look_at_unknown_rules(
        &self,
        mode: &crate::provider_jobs::ProviderCallMode,
        now: std::time::Instant,
    ) {
        let mut look = self
            .unknown_rules_look
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.rebuild_pending() {
            return;
        }
        let wait = std::time::Duration::from_secs(constants::engine::IGNORE_RULES_RETRY_SECONDS);
        if look.call.is_none() {
            let unknown: Vec<UnknownRules> = self.rules().unknown_rules().cloned().collect();
            if unknown.is_empty() {
                look.due = None;
                return;
            }
            if now < *look.due.get_or_insert(now + wait) {
                return;
            }
            // Set at the start, so a request that comes while the look runs
            // gets a look of its own.
            look.due = Some(now + wait);
            look.call = Some(crate::provider_jobs::ProviderCall::start(
                mode,
                "unknown-ignore-rules",
                move || unknown.iter().any(UnknownRules::can_be_known_now),
            ));
        }
        let Some(outcome) = look.call.as_mut().and_then(|call| call.take()) else {
            return;
        };
        look.call = None;
        if outcome.unwrap_or(false) {
            self.request_reload();
        }
    }

    /// Makes the next look due at once: the user asked for a sync, and
    /// may have repaired what stopped the read.
    pub(crate) fn look_at_unknown_rules_now(&self, now: std::time::Instant) {
        self.unknown_rules_look
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .due = Some(now);
    }

    /// Whether the rules in force were read from each ignore file that
    /// decides for `path`: the ones in its folder and in each folder
    /// above it, up to the watch root. When one is not, a reload is
    /// asked for ([`Self::covers_or_requests`]) and the answer is no:
    /// the caller waits with `path` until the rules hold the file, as a
    /// folder that appears with an ignore file waits. A folder that the
    /// rules hide, a link, or a folder that the rebuild does not enter
    /// has no ignore file that is read, so nothing waits for one there,
    /// and nothing behind a link is looked at. The answer for each
    /// folder is kept until [`Self::forget_folder_answers`], a reload
    /// that is asked for, or a rebuild that lands, so many paths in one
    /// folder stat its chain one time.
    pub(crate) fn holds_the_rules_above(&self, path: &Path) -> bool {
        match path.parent() {
            Some(folder) if folder.starts_with(&self.watch_root) => self.folder_answer(folder).held,
            _ => true,
        }
    }

    /// Forgets the answers kept for folders. A runtime calls it at the
    /// start of each tick: an ignore file can appear in a folder at any
    /// time.
    pub(crate) fn forget_folder_answers(&self) {
        let mut answers = self
            .folder_answers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        answers.clears += 1;
        answers.by_folder.clear();
    }

    fn folder_answer(&self, folder: &Path) -> FolderAnswer {
        let clears = {
            let answers = self
                .folder_answers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(answer) = answers.by_folder.get(folder) {
                return *answer;
            }
            answers.clears
        };
        let answer = match folder.parent() {
            Some(parent) if folder != self.watch_root => {
                let above = self.folder_answer(parent);
                let read = above.read
                    && !self.is_git_folder(folder)
                    && !self.should_ignore_kind(folder, true)
                    && !fs::symlink_metadata(folder)
                        .is_ok_and(|metadata| metadata.file_type().is_symlink());
                FolderAnswer {
                    held: above.held && (!read || self.holds_the_rules_of(folder)),
                    read,
                }
            }
            _ => FolderAnswer {
                held: self.holds_the_rules_of(folder),
                read: true,
            },
        };
        self.keep_folder_answer(folder, answer, clears);
        answer
    }

    /// Keeps `answer` for `folder`, unless the answers were forgotten
    /// since `clears` was read: the watcher bridge can ask for a reload
    /// while the answer is looked up.
    fn keep_folder_answer(&self, folder: &Path, answer: FolderAnswer, clears: u64) {
        let mut answers = self
            .folder_answers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if answers.clears == clears {
            answers.by_folder.insert(folder.to_path_buf(), answer);
        }
    }

    /// Whether the rules in force were read from the ignore files that
    /// `folder` itself holds.
    fn holds_the_rules_of(&self, folder: &Path) -> bool {
        let names: Vec<&str> = {
            let options = self
                .options
                .read()
                .expect("SharedEventPathFilter options lock poisoned");
            [
                (
                    options.use_gitignore,
                    constants::filtering::GIT_IGNORE_FILE_NAME,
                ),
                (
                    options.use_vaporignore,
                    constants::filtering::VAPOR_IGNORE_FILE_NAME,
                ),
            ]
            .into_iter()
            .filter_map(|(used, name)| used.then_some(name))
            .collect()
        };
        names.into_iter().all(|name| {
            let path = folder.join(name);
            // No ignore file: nothing to read. One that cannot be looked
            // at cannot be read by a rebuild either.
            ignore_file_state(&path).is_none_or(|state| self.covers_or_requests(&path, state))
        })
    }

    /// Takes the toggles and user rules of a live `vapor.json` change.
    /// The filter is rebuilt by the next [`Self::drive_rebuild`], so
    /// every holder of this shared instance, the watcher bridge
    /// included, sees the new rules together.
    pub fn replace_options(&self, options: EventPathFilterOptions) {
        *self
            .options
            .write()
            .expect("SharedEventPathFilter options lock poisoned") = options;
        self.request_reload();
    }

    pub fn should_ignore(&self, path: &Path) -> bool {
        self.filter
            .read()
            .expect("SharedEventPathFilter lock poisoned")
            .should_ignore(path)
    }

    /// [`Self::should_ignore`] for a path whose kind the caller knows.
    pub fn should_ignore_kind(&self, path: &Path, is_folder: bool) -> bool {
        self.filter
            .read()
            .expect("SharedEventPathFilter lock poisoned")
            .should_ignore_kind(path, is_folder)
    }

    fn is_git_folder(&self, path: &Path) -> bool {
        self.rules().is_git_folder(path)
    }

    /// [`EventPathFilter::may_hide_another_spelling_of`].
    pub fn may_hide_another_spelling_of(&self, path: &Path) -> bool {
        self.rules().may_hide_another_spelling_of(path)
    }

    /// Whether a rule keeps `path` out of sync
    /// ([`EventPathFilter::ignored_by_rule`]).
    pub fn is_ignored_by_rule(&self, path: &Path, is_folder: bool) -> bool {
        self.filter
            .read()
            .expect("SharedEventPathFilter lock poisoned")
            .ignored_by_rule(path, is_folder)
            .is_some()
    }

    /// Canonical root the filter's relative-path matching is anchored
    /// to. The multi-profile runtime keys shared filter instances by
    /// this root so profiles watching the same directory reload
    /// together.
    pub fn watch_root(&self) -> &Path {
        &self.watch_root
    }

    /// Called from the fs-watch bridge when an ignore file changed. The
    /// answers kept for folders can be out of date from now on.
    pub fn request_reload(&self) {
        self.reload_requested.store(true, Ordering::Release);
        self.forget_folder_answers();
    }

    /// Marks an observed path: when it names an *enabled* ignore-file
    /// kind, a reload is requested.
    fn note_observed_path(&self, path: &Path) {
        if self.is_ignore_file(path) {
            self.request_reload();
        }
    }

    /// Whether `path` names an ignore file of a kind that is turned on.
    pub(crate) fn is_ignore_file(&self, path: &Path) -> bool {
        let (use_gitignore, use_vaporignore) = {
            let options = self
                .options
                .read()
                .expect("SharedEventPathFilter options lock poisoned");
            (options.use_gitignore, options.use_vaporignore)
        };
        let rules = self.rules();
        (use_gitignore && rules.is_named(path, constants::filtering::GIT_IGNORE_FILE_NAME))
            || (use_vaporignore
                && rules.is_named(path, constants::filtering::VAPOR_IGNORE_FILE_NAME))
    }

    /// How many rebuilds changed what the rules decide.
    pub fn rules_generation(&self) -> u64 {
        self.rules_generation.load(Ordering::Acquire)
    }

    /// Moves a requested rebuild forward, from the runtime thread: puts
    /// a finished one in force, and starts one when a reload was
    /// requested and none runs. With a threaded `mode` the walk and the
    /// compilation run on a worker and land on a later call; inline,
    /// they finish in this call. A rebuild that fails lands nothing
    /// and is tried again later: [`Self::rebuild_pending`] stays true,
    /// so nothing is released on the word of rules that may be out of
    /// date.
    pub(crate) fn drive_rebuild(&self, mode: &crate::provider_jobs::ProviderCallMode) {
        let mut rebuild = self
            .rebuild
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let retry_due = {
            let mut retry_at = self
                .retry_at
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let due = retry_at.is_some_and(|at| std::time::Instant::now() >= at);
            if due {
                *retry_at = None;
            }
            due
        };
        let requested = self.reload_requested.load(Ordering::Acquire);
        if rebuild.is_none() && (requested || retry_due) {
            self.reload_requested.store(false, Ordering::Release);
            let watch_root = self.watch_root.clone();
            let options = self
                .options
                .read()
                .expect("SharedEventPathFilter options lock poisoned")
                .clone();
            let number = self.rebuilds_started.fetch_add(1, Ordering::AcqRel) + 1;
            #[cfg(test)]
            let fail = self.fail_next_rebuild.swap(false, Ordering::AcqRel);
            #[cfg(test)]
            let apart = self.keeps_spellings_apart.load(Ordering::Acquire);
            *rebuild = Some((
                number,
                crate::provider_jobs::ProviderCall::start(mode, "ignore-rules", move || {
                    #[cfg(test)]
                    assert!(!fail, "a rebuild that a test made fail");
                    #[cfg(test)]
                    if apart {
                        let fold = crate::name_collision::NameFold::Nothing;
                        return EventPathFilter::on_a_volume(&watch_root, &options, fold);
                    }
                    EventPathFilter::for_watch_root(&watch_root, &options)
                }),
            ));
        }
        let Some((number, outcome)) = rebuild
            .as_mut()
            .and_then(|(number, call)| call.take().map(|outcome| (*number, outcome)))
        else {
            return;
        };
        *rebuild = None;
        let renamed_meanwhile = self.renamed_during_a_read.swap(false, Ordering::AcqRel);
        let rebuilt = match outcome {
            Ok(_) if renamed_meanwhile => {
                self.request_reload();
                return;
            }
            Ok(rebuilt) => rebuilt,
            Err(panic) => {
                let metadata = [
                    ("watch_root", self.watch_root.display().to_string()),
                    (
                        "retry_in_seconds",
                        constants::engine::IGNORE_RULES_RETRY_SECONDS.to_string(),
                    ),
                    ("error", panic.clone()),
                ];
                if self.note_failure(&panic) {
                    logging::error(
                        "Could not read the ignore rules; no local change and no transfer is released until they are read",
                        &metadata,
                    );
                } else {
                    logging::debug("The ignore rules still cannot be read", &metadata);
                }
                *self
                    .retry_at
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(
                    std::time::Instant::now()
                        + std::time::Duration::from_secs(
                            constants::engine::IGNORE_RULES_RETRY_SECONDS,
                        ),
                );
                return;
            }
        };
        let change = {
            let before = self.rules();
            (before.digest() != rebuilt.digest()).then(|| rebuilt.change_from(&before))
        };
        let unknown_before = {
            let mut filter = self
                .filter
                .write()
                .expect("SharedEventPathFilter lock poisoned");
            std::mem::replace(&mut *filter, rebuilt)
        };
        self.log_the_change_of_unknown_rules(&unknown_before);
        {
            // An ignore file that these rules hold is waited for no
            // more. One that this rebuild did not find (it left the
            // tree, or changed) is waited for again when it is there,
            // and not let through on the word of this rebuild. One that
            // is there as it was, and that this rebuild could not hold
            // (a folder that it cannot list), keeps its entry, so it is
            // not waited for again.
            let filter = self
                .filter
                .read()
                .expect("SharedEventPathFilter lock poisoned");
            self.awaited_ignore_files
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|path, (state, _)| {
                    !filter.has_loaded(path, *state) && ignore_file_state(path) == Some(*state)
                });
        }
        // Counted only now: a check on another thread that sees this
        // number finds these rules in force and the entries above.
        self.rebuilds_landed.store(number, Ordering::Release);
        let first = !self.first_rules_landed.swap(true, Ordering::AcqRel);
        // The rules in force are the rules there are: a retry of a
        // rebuild that failed before is waited for no more.
        *self
            .retry_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .last_failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.forget_folder_answers();
        let changed = change.is_some();
        // The first rules replace nothing that was acted on, so they
        // free nothing a reconcile would have to find.
        if let Some(change) = change
            && !first
        {
            // A profile can still have to mark the rows that these hide. The
            // change is here before its number is: a profile that sees the
            // number asks for it.
            let number = 1 + self.rules_generation.load(Ordering::Acquire);
            self.changes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((number + 1, change));
            self.rules_generation.fetch_add(1, Ordering::AcqRel);
            self.replaced_rules
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((number, unknown_before));
            self.forget_marked_rules();
        }
        logging::info(
            "Reloaded the ignore rules",
            &[
                ("watch_root", self.watch_root.display().to_string()),
                ("first", first.to_string()),
                ("rules_changed", changed.to_string()),
            ],
        );
    }

    /// Writes one line when the rules of a folder become unknown, and
    /// one when they are known again. A read that finds the same says
    /// nothing.
    fn log_the_change_of_unknown_rules(&self, before: &EventPathFilter) {
        let now = self.rules();
        let had: Vec<&UnknownRules> = before.unknown_rules().collect();
        let has: Vec<&UnknownRules> = now.unknown_rules().collect();
        for why in has.iter().filter(|why| !had.contains(why)) {
            logging::warning(
                "The ignore rules of a folder are not known; nothing in it syncs until they are",
                &[
                    ("folder", why.folder.display().to_string()),
                    ("reason", why.reason()),
                ],
            );
        }
        for why in had
            .iter()
            .filter(|why| !has.iter().any(|still| still.path() == why.path()))
        {
            logging::info(
                "What kept the ignore rules of a folder unknown is over",
                &[("path", why.path().display().to_string())],
            );
        }
    }

    /// Rebuilds the filter in this call when a reload was requested;
    /// returns whether a rebuild put its rules in force.
    pub fn rebuild_if_requested(&self) -> bool {
        let before = self.rebuilds_landed();
        self.drive_rebuild(&crate::provider_jobs::ProviderCallMode::Inline);
        self.rebuilds_landed() != before
    }

    /// Records the reason of a rebuild that failed. True when it differs
    /// from the reason of the failure before, since the last rebuild that
    /// landed: only such a failure writes an ERROR line, so a fault that
    /// stays does not write one each retry.
    fn note_failure(&self, reason: &str) -> bool {
        let mut last = self
            .last_failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if last.as_deref() == Some(reason) {
            return false;
        }
        *last = Some(reason.to_string());
        true
    }

    /// From the next rebuild on, the rules take each spelling for a name of
    /// its own, as on a volume that keeps capitals apart.
    #[cfg(test)]
    pub(crate) fn keep_spellings_apart(&self) {
        self.keeps_spellings_apart.store(true, Ordering::Release);
        self.request_reload();
    }

    /// Makes the next rebuild fail, as a fault in the code would.
    #[cfg(test)]
    pub(crate) fn fail_the_next_rebuild(&self) {
        self.fail_next_rebuild.store(true, Ordering::Release);
    }

    /// Whether a rebuild failed and waits for its retry.
    #[cfg(test)]
    pub(crate) fn waits_for_a_retry(&self) -> bool {
        self.retry_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }
}

/// The daemon's local watch: the platform [`FsWatcher`] owns the OS
/// notifier (one OS-event→kind mapping for every surface, contract-
/// tested in `core/platform`), and a bridge thread drains its channel
/// through the daemon-side discipline: path normalization, ignore
/// filtering, ignore-file reload notes, recorder push. The OS callback
/// itself only normalizes the kind and sends; everything heavier runs
/// on the bridge.
pub struct FsEventsWatcher {
    /// Dropped before the bridge joins so the event channel disconnects
    /// and the bridge exits. With a watch that is kept, both go on until the
    /// process ends.
    watcher: Option<Box<dyn FsWatcher>>,
    bridge: Option<std::thread::JoinHandle<()>>,
    watch_root: PathBuf,
    path_filter: Arc<SharedEventPathFilter>,
}

impl FsEventsWatcher {
    pub fn start(
        watch_root: impl Into<PathBuf>,
        recorder: Arc<dyn FsEventRecording>,
        filter_options: EventPathFilterOptions,
    ) -> Result<Self, FsEventsWatcherError> {
        let watch_root = normalize_watch_root(watch_root.into())?;
        let path_filter = Arc::new(SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            filter_options,
        ));
        Self::start_with_shared_filter(watch_root, recorder, path_filter)
    }

    /// Starts the watcher around a caller-owned filter so the runtime's
    /// non-callback consumers (reconcile walk, remote-change mapping)
    /// observe the exact same rules, including ignore-file reloads,
    /// as the callback path. The filter must be anchored to the same
    /// canonical root.
    pub fn start_with_shared_filter(
        watch_root: impl Into<PathBuf>,
        recorder: Arc<dyn FsEventRecording>,
        path_filter: Arc<SharedEventPathFilter>,
    ) -> Result<Self, FsEventsWatcherError> {
        let watch_root = normalize_watch_root(watch_root.into())?;
        if path_filter.watch_root() != watch_root.as_path() {
            return Err(FsEventsWatcherError::FilterRootMismatch {
                watch_root: watch_root.clone(),
                filter_root: path_filter.watch_root().to_path_buf(),
            });
        }
        let (event_sender, event_receiver) = std::sync::mpsc::channel();
        let error_recorder = Arc::clone(&recorder);
        let on_error: WatchErrorHandler = Arc::new(move |description: &str| {
            error_recorder.record_error(FsEventErrorRecord {
                description: description.to_string(),
            });
        });
        let watcher = start_native_watcher_with_error_handler(
            watch_root.clone(),
            event_sender,
            Some(on_error),
        )?;

        let bridge_watch_root = watch_root.clone();
        let bridge_recorder = Arc::clone(&recorder);
        let bridge_path_filter = Arc::clone(&path_filter);
        let bridge = std::thread::Builder::new()
            .name("vapor-fswatch-bridge".to_string())
            .spawn(move || {
                bridge_watch_events(
                    event_receiver,
                    &bridge_watch_root,
                    bridge_path_filter.as_ref(),
                    bridge_recorder.as_ref(),
                );
            })
            .map_err(FsEventsWatcherError::BridgeSpawn)?;

        logging::info(
            "Started recursive filesystem watcher",
            &[("watch_root", watch_root.display().to_string())],
        );

        Ok(Self {
            watcher: Some(watcher),
            bridge: Some(bridge),
            watch_root,
            path_filter,
        })
    }

    pub fn watch_root(&self) -> &Path {
        &self.watch_root
    }

    pub fn path_filter(&self) -> &Arc<SharedEventPathFilter> {
        &self.path_filter
    }
}

impl Drop for FsEventsWatcher {
    fn drop(&mut self) {
        // Drop the platform watcher first: its callback sender closes,
        // the bridge's recv() disconnects, and the thread exits.
        self.watcher = None;
        // A watcher that keeps its watch keeps the sender too, so this
        // thread ends with the process.
        if let Some(bridge) = self.bridge.take()
            && !keeps_watches()
        {
            let _ = bridge.join();
        }
    }
}

/// Drains platform watch events until the watcher (the only sender) ends
/// its watch.
fn bridge_watch_events(
    events: Receiver<WatchEvent>,
    watch_root: &Path,
    path_filter: &SharedEventPathFilter,
    recorder: &dyn FsEventRecording,
) {
    while let Ok(event) = events.recv() {
        record_watch_event(watch_root, path_filter, event, recorder);
    }
}

pub(crate) fn normalize_watch_root(watch_root: PathBuf) -> Result<PathBuf, FsEventsWatcherError> {
    if watch_root.as_os_str().is_empty() {
        return Err(FsEventsWatcherError::EmptyWatchRoot);
    }

    if !watch_root.exists() {
        return Err(FsEventsWatcherError::WatchRootMissing(watch_root));
    }

    if !watch_root.is_dir() {
        return Err(FsEventsWatcherError::WatchRootNotDirectory(watch_root));
    }

    vapor_shared::paths::canonicalize(&watch_root)
        .map_err(|error| FsEventsWatcherError::WatchRootCanonicalizeFailed(watch_root, error))
}

fn record_watch_event(
    watch_root: &Path,
    path_filter: &SharedEventPathFilter,
    event: WatchEvent,
    recorder: &dyn FsEventRecording,
) {
    let kind = fs_event_kind(event.kind);
    if let Some(path) = normalize_event_path(watch_root, &event.path) {
        if path_filter.should_ignore(&path) {
            return;
        }
        // Note the observed path (ignore-file reload trigger)
        // only for non-ignored paths: an ignore file inside an
        // excluded directory is never read during a rebuild, so
        // requesting one would be pure waste (and a package
        // install writing many such files would rebuild the
        // whole filter on nearly every tick).
        path_filter.note_observed_path(&path);

        recorder.record_event(FsEventRecord {
            path,
            kind,
            observed_at: event.observed_at,
        });
    }
}

/// 1:1 vocabulary mapping. Rename directionality is already resolved by
/// the platform layer (rename-away → `Removed`, rename-in → `Created`,
/// paired renames split); only the ambiguous `Renamed` survives here and
/// resolves via reconcile.
fn fs_event_kind(kind: WatchEventKind) -> FsEventKind {
    match kind {
        WatchEventKind::Created => FsEventKind::Created,
        WatchEventKind::Modified => FsEventKind::Modified,
        WatchEventKind::Removed => FsEventKind::Removed,
        WatchEventKind::Renamed => FsEventKind::Renamed,
        WatchEventKind::Attributes => FsEventKind::Attributes,
        WatchEventKind::Other => FsEventKind::Other,
    }
}

/// The path of an event as the daemon records it: absolute, with no `.`
/// or `..` step, UTF-8, and inside `watch_root`. `None` for an event the
/// daemon drops.
pub fn normalize_event_path(watch_root: &Path, event_path: &Path) -> Option<PathBuf> {
    let candidate = if event_path.is_absolute() {
        event_path.to_path_buf()
    } else {
        watch_root.join(event_path)
    };

    let candidate = normalize_absolute_path(candidate)?;

    // A name that is not UTF-8 cannot be a sync path (the durable
    // queue and the remote path model are UTF-8), so its events are
    // dropped here; the reconcile walk asks the user about the file.
    candidate.to_str()?;

    if candidate.starts_with(watch_root) {
        Some(candidate)
    } else {
        None
    }
}

/// Whether an event at `candidate` is about an entry of the watch root.
/// A link on the way to it leads to another folder, so an event behind
/// one is not. The entry itself can be a link that leads into the root.
pub fn resolve_event_path_within_watch_root(watch_root: &Path, candidate: &Path) -> bool {
    path_resolves_within_watch_root(watch_root, candidate)
}

pub(crate) fn normalize_absolute_path(path: PathBuf) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }

    // On Windows we keep the drive-letter or UNC `Component::Prefix` so paths
    // like `C:\Users\alex\Vapor` survive normalization. `Component::Prefix`
    // is never produced on Unix, so the runtime branches are mutually
    // exclusive. The push order intentionally preserves prefix-then-root so
    // the reconstructed path stays absolute on every host.
    let mut normalized = PathBuf::new();
    let mut has_root = false;
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                normalized.push(prefix.as_os_str());
            }
            Component::RootDir => {
                normalized.push(component.as_os_str());
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return None;
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }

    if !has_root && !cfg!(windows) {
        return None;
    }

    Some(normalized)
}

fn path_resolves_within_watch_root(watch_root: &Path, candidate: &Path) -> bool {
    let Ok(relative_path) = candidate.strip_prefix(watch_root) else {
        return false;
    };

    let mut resolved_path = watch_root.to_path_buf();
    let mut components = relative_path.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(part) = component else {
            return false;
        };

        let Some((next_path, holds_nothing)) =
            resolve_path_step(&resolved_path.join(part), watch_root)
        else {
            return false;
        };
        // A path under a file names nothing: the event of the file
        // carries the change. Unix says so with `NotADirectory` at the
        // next step, while Windows calls such a path "not found". A path
        // under a link names an entry of another folder, also when the
        // link leads into the root: that entry has a path of its own.
        let through_a_link = next_path != resolved_path.join(part);
        if (holds_nothing || through_a_link) && components.peek().is_some() {
            return false;
        }
        resolved_path = next_path;

        if !resolved_path.starts_with(watch_root) {
            return false;
        }
    }

    true
}

/// The path that `path` resolves to, and whether it is something
/// other than a folder.
fn resolve_path_step(path: &Path, watch_root: &Path) -> Option<(PathBuf, bool)> {
    let mut resolved = path.to_path_buf();
    for _ in 0..32 {
        match fs::symlink_metadata(&resolved) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target = fs::read_link(&resolved).ok()?;
                let target = if target.is_absolute() {
                    target
                } else {
                    resolved.parent().unwrap_or(watch_root).join(target)
                };
                resolved = normalize_absolute_path(target)?;
                if !resolved.starts_with(watch_root) {
                    return None;
                }
            }
            Ok(metadata) => return Some((resolved, !metadata.is_dir())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Some((resolved, false));
            }
            Err(_) => return None,
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;
    use vapor_platform::fs_watch::native_watcher_available;

    #[cfg(windows)]
    #[test]
    fn normalize_preserves_drive_letter_prefix_on_windows() {
        let normalized = normalize_absolute_path(PathBuf::from("C:\\Users\\alex\\Vapor\\file.txt"))
            .expect("normalized drive-letter path");
        assert_eq!(
            normalized,
            PathBuf::from("C:\\Users\\alex\\Vapor\\file.txt")
        );
    }

    #[cfg(windows)]
    #[test]
    fn normalize_resolves_parent_traversal_on_windows() {
        let normalized = normalize_absolute_path(PathBuf::from("C:\\a\\b\\..\\c"))
            .expect("normalized prefix path with parent");
        assert_eq!(normalized, PathBuf::from("C:\\a\\c"));
    }

    #[cfg(unix)]
    #[test]
    fn normalize_keeps_unix_root_when_no_prefix_present() {
        let normalized = normalize_absolute_path(PathBuf::from("/tmp/vapor-root/file.txt"))
            .expect("normalized unix path");
        assert_eq!(normalized, PathBuf::from("/tmp/vapor-root/file.txt"));
    }

    #[test]
    fn callback_normalizes_relative_paths_and_records_metadata() {
        let watch_root = synthetic_watch_root();
        let path_filter = test_path_filter(&watch_root);
        let recorder = TestRecorder::default();

        let event = WatchEvent {
            path: PathBuf::from("src/main.rs"),
            kind: WatchEventKind::Created,
            observed_at: SystemTime::now(),
        };

        record_watch_event(&watch_root, &path_filter, event, &recorder);

        let events = recorder.events.lock().expect("events mutex poisoned");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, FsEventKind::Created);
        assert_eq!(events[0].path, watch_root.join("src/main.rs"));
    }

    #[cfg(unix)]
    #[test]
    fn callback_drops_a_path_that_is_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let watch_root = synthetic_watch_root();
        let path_filter = test_path_filter(&watch_root);
        let recorder = TestRecorder::default();
        let event = WatchEvent {
            path: watch_root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt")),
            kind: WatchEventKind::Created,
            observed_at: SystemTime::now(),
        };
        record_watch_event(&watch_root, &path_filter, event, &recorder);
        assert!(
            recorder.events.lock().expect("events").is_empty(),
            "a name the queue cannot store never becomes an event"
        );
    }

    #[test]
    fn callback_filters_paths_outside_watch_root() {
        let watch_root = synthetic_watch_root();
        let path_filter = test_path_filter(&watch_root);
        let recorder = TestRecorder::default();

        let event = WatchEvent {
            path: watch_root
                .parent()
                .expect("synthetic watch root has a parent")
                .join("other-root/file.txt"),
            kind: WatchEventKind::Modified,
            observed_at: SystemTime::now(),
        };

        record_watch_event(&watch_root, &path_filter, event, &recorder);

        let events = recorder.events.lock().expect("events mutex poisoned");
        assert!(events.is_empty());
    }

    #[test]
    fn callback_rejects_relative_traversal_outside_watch_root() {
        let watch_root = synthetic_watch_root();
        let path_filter = test_path_filter(&watch_root);
        let recorder = TestRecorder::default();

        let event = WatchEvent {
            path: PathBuf::from("../escape.txt"),
            kind: WatchEventKind::Modified,
            observed_at: SystemTime::now(),
        };

        record_watch_event(&watch_root, &path_filter, event, &recorder);

        let events = recorder.events.lock().expect("events mutex poisoned");
        assert!(events.is_empty());
    }

    #[test]
    fn an_event_under_a_file_names_nothing_on_every_host() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(watch_root.join("folder")).expect("create folder");
        // A folder that the user replaced with a file.
        fs::write(watch_root.join("Top"), b"a file now").expect("create file");
        let at = |relative: &str| {
            relative
                .split('/')
                .fold(watch_root.clone(), |path, name| path.join(name))
        };
        for inside in ["Top", "folder/new.txt", "gone/inner/c.txt"] {
            assert!(
                resolve_event_path_within_watch_root(&watch_root, &at(inside)),
                "{inside}"
            );
        }
        // Unix finds a folder that is not one on the way, and Windows
        // finds no such path: the answer is the same.
        for under_a_file in ["Top/c.txt", "Top/f0/a.txt"] {
            assert!(
                !resolve_event_path_within_watch_root(&watch_root, &at(under_a_file)),
                "{under_a_file}"
            );
        }
        #[cfg(unix)]
        {
            symlink(watch_root.join("Top"), watch_root.join("to-a-file")).expect("link to a file");
            symlink(watch_root.join("folder"), watch_root.join("to-a-folder"))
                .expect("link to a folder");
            assert!(!resolve_event_path_within_watch_root(
                &watch_root,
                &at("to-a-file/c.txt")
            ));
            assert!(!resolve_event_path_within_watch_root(
                &watch_root,
                &at("to-a-folder/new.txt")
            ));
            assert!(resolve_event_path_within_watch_root(
                &watch_root,
                &at("to-a-folder")
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_rejected_by_resolve_helper() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        let outside_root = temp_dir.path().join("outside");
        fs::create_dir_all(&watch_root).expect("create watch root");
        fs::create_dir_all(&outside_root).expect("create outside root");
        symlink(&outside_root, watch_root.join("escape")).expect("create escape symlink");

        let candidate = watch_root.join("escape/file.txt");
        assert!(!resolve_event_path_within_watch_root(
            &watch_root,
            &candidate
        ));
    }

    #[cfg(unix)]
    #[test]
    fn nested_symlink_escape_is_rejected_by_resolve_helper() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        let outside_root = temp_dir.path().join("outside");
        fs::create_dir_all(&watch_root).expect("create watch root");
        fs::create_dir_all(&outside_root).expect("create outside root");
        symlink(watch_root.join("second-hop"), watch_root.join("first-hop"))
            .expect("create first hop symlink");
        symlink(&outside_root, watch_root.join("second-hop")).expect("create second hop symlink");

        let candidate = watch_root.join("first-hop/file.txt");
        assert!(!resolve_event_path_within_watch_root(
            &watch_root,
            &candidate
        ));
    }

    #[cfg(unix)]
    #[test]
    fn an_event_behind_a_link_into_the_watch_root_is_dropped() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        let target_root = watch_root.join("nested/target");
        fs::create_dir_all(&target_root).expect("create nested target root");
        symlink(watch_root.join("nested"), watch_root.join("alias"))
            .expect("create inside symlink");

        assert!(!resolve_event_path_within_watch_root(
            &watch_root,
            &watch_root.join("alias/target")
        ));
        assert!(resolve_event_path_within_watch_root(
            &watch_root,
            &target_root
        ));
    }

    #[cfg(unix)]
    #[test]
    fn callback_records_lexically_inside_paths_without_blocking_on_filesystem_resolution() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        let outside_root = temp_dir.path().join("outside");
        fs::create_dir_all(&watch_root).expect("create watch root");
        fs::create_dir_all(&outside_root).expect("create outside root");
        symlink(&outside_root, watch_root.join("escape")).expect("create escape symlink");

        let path_filter = test_path_filter(&watch_root);
        let recorder = TestRecorder::default();
        let event = WatchEvent {
            path: PathBuf::from("escape/file.txt"),
            kind: WatchEventKind::Modified,
            observed_at: SystemTime::now(),
        };

        record_watch_event(&watch_root, &path_filter, event, &recorder);

        let events = recorder.events.lock().expect("events mutex poisoned");
        assert_eq!(
            events.len(),
            1,
            "callback should record the lexical path; runtime-thread resolver is responsible for dropping symlink-escape events",
        );
    }

    #[cfg(unix)]
    #[test]
    fn watch_root_is_canonicalized_before_use() {
        let temp_dir = TempDir::new().expect("temp dir");
        let real_root = temp_dir.path().join("real-root");
        let symlink_root = temp_dir.path().join("watch-root-link");
        fs::create_dir_all(&real_root).expect("create real root");
        symlink(&real_root, &symlink_root).expect("create root symlink");

        let normalized = normalize_watch_root(symlink_root).expect("normalize watch root");

        assert_eq!(
            normalized,
            vapor_shared::paths::canonicalize(&real_root).expect("canonical real root")
        );
    }

    #[test]
    fn callback_maps_ambiguous_rename_events_to_renamed() {
        let watch_root = synthetic_watch_root();
        let path_filter = test_path_filter(&watch_root);
        let recorder = TestRecorder::default();

        let event = WatchEvent {
            path: watch_root.join("renamed.txt"),
            kind: WatchEventKind::Renamed,
            observed_at: SystemTime::now(),
        };

        record_watch_event(&watch_root, &path_filter, event, &recorder);

        let events = recorder.events.lock().expect("events mutex poisoned");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, FsEventKind::Renamed);
    }

    /// Two changes in a row name the folders of both. A profile that asks for a change
    /// that no set of rules is left of gets the answer "everywhere".
    #[test]
    fn a_change_of_rules_is_known_until_every_profile_marked_for_it() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("root");
        let write = |folder: &str, rules: &str| {
            std::fs::create_dir_all(root.join(folder)).expect("folder");
            std::fs::write(root.join(folder).join(".gitignore"), rules).expect("rules");
        };
        let under = |folders: &[&str]| {
            RulesChange::Under(folders.iter().map(|folder| root.join(folder)).collect())
        };
        let filter =
            SharedEventPathFilter::with_ignore_files_read(&root, EventPathFilterOptions::default());
        let marked = filter.marks_rows();
        marked.store(1, Ordering::Release);
        for (folder, rules) in [("a", "*.log\n"), ("b", "*.log\n")] {
            write(folder, rules);
            filter.request_reload();
            assert!(filter.rebuild_if_requested());
        }
        assert_eq!(filter.rules_number(), 3);
        assert_eq!(filter.change_between(1, 2), under(&["a"]));
        assert_eq!(filter.change_between(2, 3), under(&["b"]));
        assert_eq!(filter.change_between(1, 3), under(&["a", "b"]));
        for (last, upto) in [(0, 1), (0, 3), (3, 3), (3, 4)] {
            assert_eq!(filter.change_between(last, upto), RulesChange::Everywhere);
        }
        marked.store(2, Ordering::Release);
        filter.forget_marked_rules();
        assert_eq!(filter.change_between(1, 3), RulesChange::Everywhere);
        assert_eq!(filter.change_between(2, 3), under(&["b"]));
    }

    #[test]
    fn the_ignore_files_are_read_by_the_first_rebuild_not_by_the_constructor() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(&watch_root).expect("create watch root");
        fs::write(watch_root.join(".gitignore"), "generated/\n").expect("write .gitignore");
        let options = EventPathFilterOptions {
            pre_user_rules: vec!["*.tmp".to_string()],
            post_user_rules: Vec::new(),
            ..EventPathFilterOptions::default()
        };

        let path_filter = SharedEventPathFilter::new(&watch_root, options);
        // The rules of the settings hold at once; the ignore files wait
        // for the rebuild, and the filter says so.
        assert!(path_filter.should_ignore(&watch_root.join("scratch.tmp")));
        assert!(!path_filter.should_ignore(&watch_root.join("generated/app.js")));
        assert!(!path_filter.rules_ready());
        assert!(path_filter.rebuild_pending());

        assert!(path_filter.rebuild_if_requested());
        assert!(path_filter.rules_ready());
        assert!(!path_filter.rebuild_pending());
        assert!(path_filter.should_ignore(&watch_root.join("generated/app.js")));
        assert_eq!(
            path_filter.rules_generation(),
            0,
            "the first rules replace nothing that was acted on"
        );
    }

    /// Runs the rebuild that is due on a worker thread, where a panic
    /// is caught as it is in the daemon, and waits for its end.
    fn drive_rebuild_on_a_worker(path_filter: &SharedEventPathFilter) {
        let mode = crate::provider_jobs::ProviderCallMode::Threaded { waker: None };
        crate::test_wait::until("the rebuild", || {
            path_filter.drive_rebuild(&mode);
            let in_flight = path_filter.rebuild.lock().expect("rebuild").is_some();
            !in_flight && !path_filter.reload_requested.load(Ordering::Acquire)
        });
    }

    #[test]
    fn only_an_ignore_file_that_a_rebuild_reads_is_waited_for() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(&watch_root).expect("create watch root");
        fs::write(watch_root.join(".gitignore"), "hidden/\n").expect("write .gitignore");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions::default(),
        );
        // A folder that came with its own ignore file.
        fs::create_dir_all(watch_root.join("fresh")).expect("create folder");
        fs::write(watch_root.join("fresh/.gitignore"), "*.log\n").expect("write .gitignore");

        assert!(!path_filter.holds_the_rules_above(&watch_root.join("fresh/deep/file.txt")));
        assert!(path_filter.rebuild_pending(), "the check asks for the read");
        assert!(path_filter.rebuild_if_requested());
        assert!(path_filter.holds_the_rules_above(&watch_root.join("fresh/deep/file.txt")));
        assert!(path_filter.should_ignore(&watch_root.join("fresh/deep/file.log")));

        // After that read: a folder that the rules hide, and one in the
        // folder of a repository, which no rule hides. No rebuild reads
        // their ignore files, so nothing waits for them.
        for folder in ["hidden", ".git/pkg"] {
            fs::create_dir_all(watch_root.join(folder)).expect("create folder");
            fs::write(watch_root.join(folder).join(".gitignore"), "*.txt\n")
                .expect("write .gitignore");
        }
        assert!(!path_filter.should_ignore_kind(&watch_root.join(".git"), true));
        assert!(path_filter.holds_the_rules_above(&watch_root.join("hidden/file.txt")));
        assert!(path_filter.holds_the_rules_above(&watch_root.join(".git/pkg/file.txt")));
        assert!(!path_filter.rebuild_pending());
    }

    /// An ignore file with capitals in its name is read one time, as git
    /// reads it on such a volume, and nothing waits for it after that.
    #[test]
    fn an_ignore_file_with_capitals_in_its_name_is_not_waited_for_again() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(&watch_root).expect("create watch root");
        if !crate::name_collision::folds_case_at(&watch_root) {
            // It is a file like each other one on this volume.
            return;
        }
        let file = watch_root.join(".GitIgnore");
        fs::write(&file, "secret.env\n").expect("write the ignore file");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions::default(),
        );
        assert!(path_filter.should_ignore(&watch_root.join("secret.env")));
        assert!(path_filter.is_ignore_file(&file));
        let state = ignore_file_state(&file).expect("a state");
        assert!(path_filter.covers_or_requests(&file, state));
        assert!(path_filter.holds_the_rules_above(&watch_root.join("notes.txt")));
        assert!(!path_filter.rebuild_pending());

        fs::write(&file, "notes.txt\n").expect("write other rules");
        path_filter.note_observed_path(&file);
        assert!(path_filter.rebuild_if_requested());
        assert!(path_filter.should_ignore(&watch_root.join("notes.txt")));
    }

    /// A rule that shows a folder which is hidden by default brings the
    /// rules of the ignore file in it into force, and they go with it.
    #[test]
    fn the_rules_in_a_folder_come_and_go_with_the_rule_that_shows_it() {
        for shown_by_a_file in [true, false] {
            let temp_dir = TempDir::new().expect("temp dir");
            let watch_root = temp_dir.path().join("watch");
            let folder = watch_root.join("build");
            fs::create_dir_all(&folder).expect("create folder");
            fs::write(folder.join(".gitignore"), "secret.env\n").expect("write .gitignore");
            let path_filter = SharedEventPathFilter::with_ignore_files_read(
                &watch_root,
                EventPathFilterOptions::default(),
            );
            let show = |shown: bool| {
                let rules = if shown { "!build/" } else { "" };
                if shown_by_a_file {
                    let file = watch_root.join(".vaporignore");
                    fs::write(&file, rules).expect("write .vaporignore");
                    path_filter.note_observed_path(&file);
                } else {
                    path_filter.replace_options(EventPathFilterOptions {
                        post_user_rules: vec![rules.to_string()],
                        ..EventPathFilterOptions::default()
                    });
                }
                assert!(path_filter.rebuild_if_requested());
            };
            let hides = |name: &str| path_filter.should_ignore(&folder.join(name));
            let state = || ignore_file_state(&folder.join(".gitignore")).expect("a state");
            assert!(hides("app.js") && hides("secret.env"));
            assert!(!path_filter.covers(&folder.join(".gitignore"), state()));

            show(true);
            assert!(!hides("app.js") && hides("secret.env"));
            assert!(path_filter.holds_the_rules_above(&folder.join("app.js")));

            // The file is waited for like each other one when it changes.
            fs::write(folder.join(".gitignore"), "app.js\n").expect("write .gitignore");
            path_filter.forget_folder_answers();
            assert!(!path_filter.holds_the_rules_above(&folder.join("app.js")));
            assert!(path_filter.rebuild_if_requested());
            assert!(hides("app.js") && !hides("secret.env"));

            show(false);
            assert!(hides("app.js") && hides("secret.env"));
            assert!(!path_filter.covers(&folder.join(".gitignore"), state()));
            assert!(path_filter.holds_the_rules_above(&folder.join("app.js")));
            assert!(!path_filter.rebuild_pending());
        }
    }

    /// An ignore file whose folder leaves the tree, and comes back after
    /// a rebuild that did not hold it: a rename keeps the time and the
    /// size of the file, and its rules are not in force any more.
    #[test]
    fn an_ignore_file_that_comes_back_after_a_rebuild_left_it_out_is_waited_for_again() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(&watch_root).expect("create watch root");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions::default(),
        );
        let project = watch_root.join("project");
        fs::create_dir_all(&project).expect("create folder");
        fs::write(project.join(".gitignore"), "secret.env\n").expect("write .gitignore");
        let secret = project.join("secret.env");
        assert!(!path_filter.holds_the_rules_above(&secret));
        assert!(path_filter.rebuild_if_requested());
        assert!(path_filter.should_ignore(&secret));

        let away = temp_dir.path().join("away");
        fs::rename(&project, &away).expect("move out");
        path_filter.request_reload();
        assert!(path_filter.rebuild_if_requested());
        fs::rename(&away, &project).expect("move back");

        assert!(
            !path_filter.holds_the_rules_above(&secret),
            "the rules of the file are not in force"
        );
        assert!(path_filter.rebuild_if_requested());
        assert!(path_filter.holds_the_rules_above(&secret));
        assert!(path_filter.should_ignore(&secret));
    }

    /// The answer for a folder is kept for a tick. An ignore file that
    /// the watcher reports in that tick asks for a reload, and the answer
    /// is looked up again.
    #[test]
    fn a_reload_that_is_asked_for_forgets_the_answers_kept_for_folders() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(watch_root.join("project")).expect("create folders");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions::default(),
        );
        let file = watch_root.join("project/file.txt");
        assert!(path_filter.holds_the_rules_above(&file));

        fs::write(watch_root.join("project/.gitignore"), "file.txt\n").expect("write .gitignore");
        path_filter.request_reload();

        assert!(!path_filter.holds_the_rules_above(&file));
        assert!(path_filter.rebuild_if_requested());
        assert!(path_filter.holds_the_rules_above(&file));
        assert!(path_filter.should_ignore(&file));
    }

    /// A rebuild enters no link, and the check looks at nothing behind
    /// one.
    #[cfg(unix)]
    #[test]
    fn nothing_behind_a_link_is_waited_for() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(&watch_root).expect("create watch root");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions::default(),
        );
        let elsewhere = temp_dir.path().join("elsewhere");
        fs::create_dir_all(elsewhere.join("deep")).expect("create folders");
        fs::write(elsewhere.join(".gitignore"), "*.log\n").expect("write .gitignore");
        fs::write(elsewhere.join("deep/.gitignore"), "*.log\n").expect("write .gitignore");
        std::os::unix::fs::symlink(&elsewhere, watch_root.join("link")).expect("link");

        assert!(path_filter.holds_the_rules_above(&watch_root.join("link/file.txt")));
        assert!(path_filter.holds_the_rules_above(&watch_root.join("link/deep/file.txt")));
        assert!(!path_filter.rebuild_pending());
    }

    #[test]
    fn a_failure_writes_an_error_line_for_each_new_reason_until_a_rebuild_lands() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(&watch_root).expect("create watch root");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions::default(),
        );

        assert!(path_filter.note_failure("first reason"));
        assert!(!path_filter.note_failure("first reason"), "the same fault");
        assert!(path_filter.note_failure("second reason"));
        path_filter.request_reload();
        assert!(path_filter.rebuild_if_requested());
        assert!(
            path_filter.note_failure("second reason"),
            "a rebuild that landed ended the fault before"
        );
    }

    /// A rebuild that a reload asks for lands before the retry of one
    /// that failed is due. Its rules are the rules there are, so nothing
    /// waits for the retry.
    #[test]
    fn a_rebuild_that_lands_before_the_retry_is_due_ends_the_wait() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(&watch_root).expect("create watch root");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions::default(),
        );
        path_filter.fail_next_rebuild.store(true, Ordering::Release);
        path_filter.request_reload();
        drive_rebuild_on_a_worker(&path_filter);
        assert!(
            path_filter.rebuild_pending(),
            "the failure waits for its retry"
        );

        path_filter.request_reload();
        drive_rebuild_on_a_worker(&path_filter);
        assert!(!path_filter.rebuild_pending());
    }

    /// While the rules of a folder are not known, one look at what
    /// stopped the read runs each minute, and at once when it is asked
    /// for. It asks for a reload only when there is something to read.
    #[cfg(unix)]
    #[test]
    fn unknown_rules_are_looked_at_each_minute_and_reloaded_when_they_can_be_read() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(watch_root.join("project")).expect("create folders");
        let target = temp_dir.path().join("rules");
        symlink(&target, watch_root.join("project/.gitignore")).expect("a link to nothing");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions::default(),
        );
        let secret = watch_root.join("project/secret.env");
        assert!(path_filter.unknown_rules_above(&secret).is_some());
        assert!(
            path_filter.holds_the_rules_above(&secret),
            "a read again would find the same"
        );
        let inline = crate::provider_jobs::ProviderCallMode::Inline;
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        path_filter.look_at_unknown_rules(&inline, at(0));
        path_filter.look_at_unknown_rules(&inline, at(61));
        assert!(!path_filter.rebuild_pending(), "nothing to read yet");

        fs::write(&target, "secret.env\n").expect("rules");
        path_filter.look_at_unknown_rules(&inline, at(100));
        assert!(!path_filter.rebuild_pending(), "a minute has not passed");
        path_filter.look_at_unknown_rules_now(at(100));
        path_filter.look_at_unknown_rules(&inline, at(100));
        assert!(path_filter.rebuild_if_requested());
        assert!(path_filter.unknown_rules_above(&secret).is_none());
        assert!(path_filter.should_ignore(&secret));
    }

    /// The watcher reports a folder that left, and not the ignore file
    /// that it held: the first work that asks finds the folder gone.
    #[cfg(unix)]
    #[test]
    fn a_folder_with_unknown_rules_that_left_holds_no_removal_back() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        let project = watch_root.join("project");
        fs::create_dir_all(&project).expect("create folders");
        symlink("gone", project.join(".gitignore")).expect("a link to nothing");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions::default(),
        );
        let held = |path: &Path, kind| path_filter.unknown_rules_for(path, kind).is_some();
        assert!(held(&project, PendingIntentKind::Delete));
        assert!(held(&project, PendingIntentKind::ReconcileSubtree));
        assert!(held(&watch_root, PendingIntentKind::ApplyRemoteDelete));
        assert!(!held(&project, PendingIntentKind::Upload));
        assert!(!held(&watch_root, PendingIntentKind::ReconcileSubtree));
        assert!(!path_filter.rebuild_pending());

        fs::remove_dir_all(&project).expect("the folder leaves");
        assert!(!held(&project, PendingIntentKind::Delete));
        assert!(path_filter.rebuild_pending(), "the rules are read again");
    }

    /// An ignore file that is waited for, and whose folder leaves the
    /// tree before a rebuild reads it: the rebuild did not leave the
    /// file out, it found none. When the folder comes back, the file is
    /// waited for again.
    #[test]
    fn an_ignore_file_that_left_before_the_rebuild_that_it_waited_for_is_waited_for_again() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(&watch_root).expect("create watch root");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions::default(),
        );
        let project = watch_root.join("project");
        fs::create_dir_all(&project).expect("create folder");
        fs::write(project.join(".gitignore"), "secret.env\n").expect("write .gitignore");
        let secret = project.join("secret.env");
        assert!(!path_filter.holds_the_rules_above(&secret));

        let away = temp_dir.path().join("away");
        fs::rename(&project, &away).expect("move out");
        assert!(path_filter.rebuild_if_requested());
        fs::rename(&away, &project).expect("move back");

        assert!(
            !path_filter.holds_the_rules_above(&secret),
            "the rules of the file are not in force"
        );
        assert!(path_filter.rebuild_if_requested());
        assert!(path_filter.holds_the_rules_above(&secret));
        assert!(path_filter.should_ignore(&secret));
    }

    /// An ignore file in a folder that a rebuild cannot list can be
    /// looked at and not found. It is waited for one time, and then the
    /// folder waits as one with unknown rules.
    #[cfg(unix)]
    #[test]
    fn an_ignore_file_in_a_folder_that_a_rebuild_cannot_list_is_waited_for_one_time() {
        use std::os::unix::fs::PermissionsExt;
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        let locked = watch_root.join("locked");
        fs::create_dir_all(&locked).expect("create folders");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions::default(),
        );
        fs::write(locked.join(".gitignore"), "secret.env\n").expect("write .gitignore");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o311)).expect("lock");
        let listed = fs::read_dir(&locked).is_ok();
        let secret = locked.join("secret.env");
        // As root every folder can be listed.
        let outcome = (!listed).then(|| {
            let waited = !path_filter.holds_the_rules_above(&secret);
            let landed = path_filter.rebuild_if_requested();
            let unknown = path_filter.unknown_rules_above(&secret).is_some();
            let ends = path_filter.holds_the_rules_above(&secret);
            (waited, landed, ends, unknown)
        });
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("unlock");

        if let Some(outcome) = outcome {
            assert_eq!(outcome, (true, true, true, true));
            assert!(!path_filter.rebuild_pending());
        }
    }

    /// The watcher bridge can ask for a reload while the tick thread
    /// looks up the answer for a folder. An answer looked up before the
    /// request is not kept after it.
    #[test]
    fn an_answer_looked_up_before_a_reload_request_is_not_kept() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        let project = watch_root.join("project");
        fs::create_dir_all(&project).expect("create folders");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions::default(),
        );
        let clears = path_filter.folder_answers.lock().expect("answers").clears;
        fs::write(project.join(".gitignore"), "file.txt\n").expect("write .gitignore");
        path_filter.request_reload();
        path_filter.keep_folder_answer(
            &project,
            FolderAnswer {
                held: true,
                read: true,
            },
            clears,
        );

        assert!(!path_filter.holds_the_rules_above(&project.join("file.txt")));
    }

    /// The daemon renames a folder for the cloud while a read of the
    /// ignore files runs, and the read finds the folder at neither name:
    /// it listed the folder above before the rename, and asked for the
    /// old name after it. The files are read again before any rule
    /// changes, and a folder that waits goes on waiting in between.
    #[cfg(unix)]
    #[test]
    fn a_read_that_a_rename_of_the_daemon_crossed_is_made_again() {
        use std::os::unix::fs::PermissionsExt;
        for waits_before in [true, false] {
            let temp_dir = TempDir::new().expect("temp dir");
            let watch_root = temp_dir.path().join("watch");
            let rules = watch_root.join("work/project/.gitignore");
            fs::create_dir_all(rules.parent().expect("folder")).expect("create folders");
            fs::write(&rules, "secret.env\n").expect("write .gitignore");
            let no_permission = || {
                fs::set_permissions(&rules, fs::Permissions::from_mode(0o000)).expect("lock");
            };
            if waits_before {
                no_permission();
            }
            let options = EventPathFilterOptions::default();
            let path_filter =
                SharedEventPathFilter::with_ignore_files_read(&watch_root, options.clone());
            no_permission();
            if fs::read(&rules).is_ok() {
                return;
            }
            let mode = crate::provider_jobs::ProviderCallMode::Threaded { waker: None };
            let (open, gate) = std::sync::mpsc::channel::<()>();
            let root = watch_root.clone();
            let number = path_filter.rebuilds_started.fetch_add(1, Ordering::AcqRel) + 1;
            *path_filter.rebuild.lock().expect("rebuild") = Some((
                number,
                crate::provider_jobs::ProviderCall::start(&mode, "ignore-rules", move || {
                    let _ = gate.recv();
                    EventPathFilter::without_ignore_files(&root, &options)
                }),
            ));

            let (work, office) = (watch_root.join("work"), watch_root.join("office"));
            fs::rename(&work, &office).expect("rename");
            path_filter.note_own_rename(&work, &office);
            open.send(()).expect("the read ends");
            crate::test_wait::until("the read that the rename crossed", || {
                path_filter.drive_rebuild(&mode);
                path_filter.rebuild.lock().expect("rebuild").is_none()
            });

            let secret = office.join("project/secret.env");
            assert!(path_filter.rebuild_pending(), "the files are read again");
            assert_eq!(
                path_filter.unknown_rules_above(&secret).is_some(),
                waits_before
            );
            drive_rebuild_on_a_worker(&path_filter);
            assert!(path_filter.unknown_rules_above(&secret).is_some());
            assert!(!path_filter.rebuild_pending());
        }
    }

    #[test]
    fn a_rebuild_that_fails_keeps_the_wait_and_is_tried_again() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(&watch_root).expect("create watch root");
        fs::write(watch_root.join(".gitignore"), "secret.txt\n").expect("write .gitignore");
        let path_filter =
            SharedEventPathFilter::new(&watch_root, EventPathFilterOptions::default());
        let secret = watch_root.join("secret.txt");

        // The first read of the ignore files fails. Nothing may be
        // released on the rules of the settings alone: the name that
        // the ignore file hides is not hidden yet.
        path_filter.fail_next_rebuild.store(true, Ordering::Release);
        drive_rebuild_on_a_worker(&path_filter);
        assert!(!path_filter.should_ignore(&secret));
        assert!(!path_filter.rules_ready(), "the first rules are not in");
        assert!(path_filter.rebuild_pending(), "the wait goes on");
        assert_eq!(path_filter.rebuilds_landed(), 0);

        // Before the retry is due nothing starts.
        drive_rebuild_on_a_worker(&path_filter);
        assert!(!path_filter.rules_ready());

        // The retry is due, and this time the read works.
        *path_filter.retry_at.lock().expect("retry") = Some(std::time::Instant::now());
        drive_rebuild_on_a_worker(&path_filter);
        assert!(path_filter.rules_ready());
        assert!(!path_filter.rebuild_pending());
        assert!(path_filter.should_ignore(&secret));

        // A reload that fails keeps the wait too, and the rules in
        // force stay until the retry lands.
        fs::write(watch_root.join(".gitignore"), "secret.txt\nother.txt\n")
            .expect("rewrite .gitignore");
        path_filter.request_reload();
        path_filter.fail_next_rebuild.store(true, Ordering::Release);
        let landed_before = path_filter.rebuilds_landed();
        drive_rebuild_on_a_worker(&path_filter);
        assert!(path_filter.rebuild_pending());
        assert!(path_filter.should_ignore(&secret));
        assert!(!path_filter.should_ignore(&watch_root.join("other.txt")));
        assert_eq!(path_filter.rebuilds_landed(), landed_before);
        *path_filter.retry_at.lock().expect("retry") = Some(std::time::Instant::now());
        drive_rebuild_on_a_worker(&path_filter);
        assert!(path_filter.should_ignore(&watch_root.join("other.txt")));
        assert!(
            path_filter.rebuilds_landed() > landed_before,
            "every reader of the filter sees that a rebuild landed"
        );
    }

    #[test]
    fn observing_an_ignore_file_change_requests_a_filter_reload() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(&watch_root).expect("create watch root");
        let path_filter = SharedEventPathFilter::with_ignore_files_read(
            &watch_root,
            EventPathFilterOptions {
                pre_user_rules: Vec::new(),
                post_user_rules: Vec::new(),
                ..EventPathFilterOptions::default()
            },
        );
        let recorder = TestRecorder::default();

        // Before the .gitignore lands, generated/ files flow through.
        assert!(!path_filter.should_ignore(&watch_root.join("generated/app.js")));
        assert!(
            !path_filter.rebuild_if_requested(),
            "no reload requested yet"
        );

        // The .gitignore is written and its own fs event arrives.
        fs::write(watch_root.join(".gitignore"), "generated/\n").expect("write .gitignore");
        let event = WatchEvent {
            path: watch_root.join(".gitignore"),
            kind: WatchEventKind::Created,
            observed_at: SystemTime::now(),
        };
        record_watch_event(&watch_root, &path_filter, event, &recorder);

        assert!(
            path_filter.rebuild_if_requested(),
            "ignore-file event must request a reload"
        );
        assert!(
            path_filter.should_ignore(&watch_root.join("generated/app.js")),
            "reloaded filter must apply the new rules"
        );
    }

    #[test]
    fn callback_skips_paths_matching_default_ignore_rules() {
        let watch_root = synthetic_watch_root();
        let path_filter = test_path_filter(&watch_root);
        let recorder = TestRecorder::default();

        for path in ["node_modules/pkg/index.js", "Photos/._plan.txt"] {
            let event = WatchEvent {
                path: PathBuf::from(path),
                kind: WatchEventKind::Modified,
                observed_at: SystemTime::now(),
            };
            record_watch_event(&watch_root, &path_filter, event, &recorder);
        }

        let events = recorder.events.lock().expect("events mutex poisoned");
        assert!(events.is_empty());
    }

    /// A timing guard-rail (`testing-strategy.md`): a flake here means a
    /// saturated host, not a logic failure, and is triaged as such.
    #[test]
    fn timing_guardrail_callback_burst_stays_under_budget() {
        let watch_root = synthetic_watch_root();
        let path_filter = test_path_filter(&watch_root);
        let recorder = TestRecorder::default();

        let start = Instant::now();
        for index in 0..5_000 {
            let event = WatchEvent {
                path: PathBuf::from(format!("src/file-{index}.rs")),
                kind: WatchEventKind::Modified,
                observed_at: SystemTime::now(),
            };
            record_watch_event(&watch_root, &path_filter, event, &recorder);
        }
        let elapsed = start.elapsed();

        let events = recorder.events.lock().expect("events mutex poisoned");
        assert_eq!(events.len(), 5_000);
        assert!(
            elapsed < Duration::from_secs(2),
            "callback burst took {:?}, expected < 2s",
            elapsed
        );
    }

    /// A timing guard-rail (`testing-strategy.md`): a flake here means a
    /// saturated host, not a logic failure, and is triaged as such.
    #[test]
    fn timing_guardrail_callback_deep_path_stays_under_budget() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        let mut deepest_directory = watch_root.clone();
        for index in 0..12 {
            deepest_directory = deepest_directory.join(format!("level-{index}"));
        }
        fs::create_dir_all(&deepest_directory).expect("create deep watch tree");

        let path_filter = test_path_filter(&watch_root);
        let recorder = TestRecorder::default();
        let relative_path = PathBuf::from(
            "level-0/level-1/level-2/level-3/level-4/level-5/level-6/level-7/level-8/level-9/level-10/level-11/file.txt",
        );

        let start = Instant::now();
        for _ in 0..2_000 {
            let event = WatchEvent {
                path: relative_path.clone(),
                kind: WatchEventKind::Modified,
                observed_at: SystemTime::now(),
            };
            record_watch_event(&watch_root, &path_filter, event, &recorder);
        }
        let elapsed = start.elapsed();

        let events = recorder.events.lock().expect("events mutex poisoned");
        assert_eq!(events.len(), 2_000);
        assert!(
            elapsed < Duration::from_secs(2),
            "deep callback burst took {:?}, expected < 2s",
            elapsed
        );
    }

    #[test]
    fn watcher_bridge_delivers_real_fs_events_to_the_recorder() {
        struct ChannelRecorder(std::sync::mpsc::Sender<FsEventRecord>);
        impl FsEventRecording for ChannelRecorder {
            fn record_event(&self, event: FsEventRecord) {
                let _ = self.0.send(event);
            }
            fn record_error(&self, _error: FsEventErrorRecord) {}
        }

        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        fs::create_dir_all(&watch_root).expect("create watch root");
        let (tx, rx) = std::sync::mpsc::channel();
        if !native_watcher_available() {
            // Stub hosts must refuse loudly rather than pretend to watch.
            let error = FsEventsWatcher::start(
                watch_root,
                Arc::new(ChannelRecorder(tx)),
                EventPathFilterOptions::default(),
            )
            .err()
            .expect("stub native watcher must refuse to start");
            assert!(
                matches!(
                    error,
                    FsEventsWatcherError::Platform(FsWatcherError::Backend(_))
                ),
                "{error:?}"
            );
            return;
        }
        let watcher = FsEventsWatcher::start(
            watch_root,
            Arc::new(ChannelRecorder(tx)),
            EventPathFilterOptions::default(),
        )
        .expect("start watcher");

        // A new file each second, until the event of one of them comes. This
        // test proves the way from the platform watcher over the bridge to the
        // recorder. While the event service of a Mac is overloaded, it loses the
        // events of single writes, so one silent write proves no fault here.
        let mut wrote = Vec::new();
        let is_heard = (0..60).any(|number| {
            let file = watcher.watch_root().join(format!("hello-{number}.txt"));
            fs::write(&file, b"payload").expect("write file");
            wrote.push(file);
            let next = Instant::now() + Duration::from_secs(1);
            let left = || next.saturating_duration_since(Instant::now());
            std::iter::from_fn(|| rx.recv_timeout(left()).ok())
                .any(|event| wrote.contains(&event.path))
        });
        assert!(is_heard, "no write of 60 reached the recorder");
    }

    #[derive(Default)]
    struct TestRecorder {
        events: Mutex<Vec<FsEventRecord>>,
        errors: Mutex<Vec<FsEventErrorRecord>>,
    }

    impl FsEventRecording for TestRecorder {
        fn record_event(&self, event: FsEventRecord) {
            self.events
                .lock()
                .expect("events mutex poisoned")
                .push(event);
        }

        fn record_error(&self, error: FsEventErrorRecord) {
            self.errors
                .lock()
                .expect("errors mutex poisoned")
                .push(error);
        }
    }

    fn test_path_filter(watch_root: &Path) -> SharedEventPathFilter {
        let options = EventPathFilterOptions {
            use_gitignore: false,
            use_vaporignore: false,
            ..EventPathFilterOptions::default()
        };
        SharedEventPathFilter::new(watch_root, options)
    }

    /// A host-absolute synthetic watch root for the callback tests, which
    /// inject events without touching the real filesystem. The root must be
    /// absolute on the current OS: a Unix-style `/tmp/...` literal is not an
    /// absolute path on Windows, so the watch-root prefix check would drop
    /// every event and the tests would observe zero recordings.
    fn synthetic_watch_root() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from("C:\\vapor-root")
        } else {
            PathBuf::from("/tmp/vapor-root")
        }
    }
}
