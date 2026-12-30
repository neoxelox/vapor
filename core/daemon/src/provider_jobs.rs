//! Off-thread execution of blocking provider I/O.
//!
//! Every provider call the staged executor makes: remote stats and
//! content hashes during planning, `begin_upload`/`begin_download`,
//! transfer-session steps, and remote deletes: is a blocking network
//! round trip on a real cloud provider. Running those inline on the
//! runtime tick thread would time-slice "concurrent" transfers on one
//! thread and stall fs-event draining, debounce, and IPC status behind
//! provider RTT. This pool runs them on worker threads instead: the
//! executor dispatches a job, keeps ticking, and harvests the outcome
//! on a later tick. Workgate permits stay on the tick thread, so the
//! throttle ladder still bounds concurrency; the pool only bounds
//! parallelism of already-permitted work.
//!
//! Transfer jobs loop provider steps continuously on the worker,
//! consulting the shared [`TransferGates`] and the bandwidth shaper
//! between steps. When a gate closes (throttle Suspended) or the
//! shaper runs dry, the session is handed back to the executor at its
//! checkpoint ([`ProviderJobOutcome::TransferHeld`]) and re-dispatched
//! once the gate reopens: the same hold-at-checkpoint discipline the
//! tick-inline executor enforced, minus the tick-thread stalls.
//!
//! The pool has two modes:
//! - **Inline** (default): `dispatch` runs the job synchronously on the
//!   calling thread and the outcome is harvestable immediately. Used by
//!   tests, where deterministic single-threaded ticks are required.
//! - **Threaded** (production): jobs run on lazily-spawned worker
//!   threads, capped at [`constants::engine::PROVIDER_JOB_WORKERS_MAX`].

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use vapor_providers::{
    DownloadRequest, Provider, ProviderError, RemoteEntry, RemotePath, TransferOutcome,
    TransferSession, TransferStep, UploadRequest,
};
use vapor_shared::waits;

use crate::clock::Clock;
use crate::runtime::TickWaker;

/// Shared flags the workers consult between transfer steps. Mirrors of
/// the tick-side workgate caps that must stop in-flight work mid-flight
/// (throttle discipline: under Suspended, transfers hold at their slice
/// checkpoint). Updated by the executor at the start of every advance.
pub(crate) struct TransferGates {
    allow_uploads: AtomicBool,
    allow_downloads: AtomicBool,
    allow_hashing: AtomicBool,
    /// Bumped on abort/shutdown; jobs dispatched under an older
    /// generation abort their session and report `Cancelled`.
    generation: AtomicU64,
    /// The compared deletions that workers run, and whether the stop
    /// of the runtime lets no new one start
    /// ([`ProviderJobPool::stop_compared_deletions`]).
    compared_deletions: Mutex<ComparedDeletions>,
    compared_deletion_ended: Condvar,
    /// The jobs that workers run now, of every kind. A job that waits
    /// in the queue is not one of them.
    running_jobs: Mutex<usize>,
    job_ended: Condvar,
    pub meter: TransferMeter,
}

/// What the transfers of a profile moved, and what the ones that began have
/// left. The workers write it at each step.
#[derive(Debug, Default)]
pub(crate) struct TransferMeter {
    moved: AtomicU64,
    /// The bytes that are left of each transfer that began and did not end,
    /// by its intent.
    left: Mutex<HashMap<i64, u64>>,
}

impl TransferMeter {
    /// A step moved `bytes`, and `left` are still to move.
    fn stepped(&self, intent_id: i64, bytes: u64, left: Option<u64>) {
        self.moved.fetch_add(bytes, Ordering::Relaxed);
        if let Some(left) = left {
            self.running().insert(intent_id, left);
        }
    }

    /// The transfer is given up. The next one begins with all of the file.
    fn ended(&self, intent_id: i64) {
        self.running().remove(&intent_id);
    }

    /// No transfer runs any more, and none is held.
    pub fn nothing_runs(&self) {
        self.running().clear();
    }

    /// Every byte that moved since the start.
    pub fn moved(&self) -> u64 {
        self.moved.load(Ordering::Relaxed)
    }

    /// The intents of the transfers that began, each with the bytes that are
    /// left of it. One that was given up between two steps goes with
    /// `is_queued`.
    pub fn left(&self, is_queued: impl Fn(i64) -> bool) -> Vec<(i64, u64)> {
        let mut running = self.running();
        running.retain(|id, _| is_queued(*id));
        running.iter().map(|(id, left)| (*id, *left)).collect()
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<i64, u64>> {
        self.left
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Default)]
struct ComparedDeletions {
    running: usize,
    stopped: bool,
}

impl TransferGates {
    fn new() -> Self {
        Self {
            allow_uploads: AtomicBool::new(true),
            allow_downloads: AtomicBool::new(true),
            allow_hashing: AtomicBool::new(true),
            generation: AtomicU64::new(0),
            compared_deletions: Mutex::new(ComparedDeletions::default()),
            compared_deletion_ended: Condvar::new(),
            running_jobs: Mutex::new(0),
            job_ended: Condvar::new(),
            meter: TransferMeter::default(),
        }
    }

    /// Counts a job that a worker runs, until the guard drops.
    fn job_starts(&self) -> JobRuns<'_> {
        *self
            .running_jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) += 1;
        JobRuns(self)
    }

    /// Counts a compared deletion that a worker starts, until the
    /// guard drops. `None` once the stop of the runtime began: the
    /// deletion does not start.
    fn compared_deletion_starts(&self) -> Option<ComparedDeletionRuns<'_>> {
        let mut deletions = self
            .compared_deletions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if deletions.stopped {
            return None;
        }
        deletions.running += 1;
        Some(ComparedDeletionRuns(self))
    }
}

/// The compared deletions and the other jobs that the workers of one
/// pool run. It reads nothing of the runtime that owns the pool, so it
/// serves a runtime that failed.
pub(crate) struct WorkInFlight(Arc<TransferGates>);

impl WorkInFlight {
    /// Lets no compared deletion start from now on.
    pub fn stop(&self) {
        self.0
            .compared_deletions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .stopped = true;
    }

    /// Waits until `deadline` at most for the compared deletions.
    /// Returns how many still run at the end of the wait.
    pub fn wait(&self, deadline: Instant) -> usize {
        let deletions = self
            .0
            .compared_deletions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (deletions, _) = self
            .0
            .compared_deletion_ended
            .wait_timeout_while(
                deletions,
                deadline.saturating_duration_since(Instant::now()),
                |deletions| deletions.running > 0,
            )
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        deletions.running
    }

    /// Waits with no deadline until one of the compared deletions that
    /// run ends. Returns how many still run. After [`Self::stop`] the
    /// count only falls.
    pub fn wait_for_an_end(&self) -> usize {
        let deletions = self
            .0
            .compared_deletions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let running = deletions.running;
        if running == 0 {
            return 0;
        }
        self.0
            .compared_deletion_ended
            .wait_while(deletions, |deletions| deletions.running >= running)
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .running
    }

    /// How many jobs of every kind the workers run now.
    pub fn jobs(&self) -> usize {
        *self
            .0
            .running_jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Waits with no deadline until one of the jobs that run ends.
    /// Returns how many still run. After an abort of the pool a job
    /// that leaves the queue runs no step: it ends at once, or aborts
    /// the session that it holds, so the count reaches zero.
    pub fn wait_for_a_job_end(&self) -> usize {
        let jobs = self
            .0
            .running_jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let running = *jobs;
        if running == 0 {
            return 0;
        }
        *self
            .0
            .job_ended
            .wait_while(jobs, |jobs| *jobs >= running)
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct JobRuns<'a>(&'a TransferGates);

impl Drop for JobRuns<'_> {
    fn drop(&mut self) {
        let mut jobs = self
            .0
            .running_jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *jobs = jobs.saturating_sub(1);
        self.0.job_ended.notify_all();
    }
}

struct ComparedDeletionRuns<'a>(&'a TransferGates);

impl Drop for ComparedDeletionRuns<'_> {
    fn drop(&mut self) {
        let mut deletions = self
            .0
            .compared_deletions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        deletions.running = deletions.running.saturating_sub(1);
        self.0.compared_deletion_ended.notify_all();
    }
}

/// Everything a job needs from the dispatching tick, captured by value
/// so the worker never touches tick-thread state. The provider is the
/// app's `Arc` (swappable in tests); the bandwidth state is the
/// daemon-wide shared instance, so a rate change reaches an in-flight
/// transfer on its next step and every step feeds one estimate.
pub(crate) struct JobContext {
    /// The intent that the job works for. The pool sets it.
    pub intent_id: i64,
    pub provider: Arc<dyn Provider>,
    pub bandwidth: Arc<crate::bandwidth::TransferBandwidth>,
    pub clock: Arc<dyn Clock>,
    pub root_identity: Arc<RootIdentityReads>,
    /// Room on this device, which a download claims before it writes.
    /// `None` checks nothing: a write that finds no room is the guard.
    pub device_room: Option<Arc<crate::device_room::DeviceRoom>>,
    /// The profile of the jobs, which the room that the trash gives is
    /// told for.
    pub profile_id: String,
    /// Whether the ignore rules became unknown of a folder that the job
    /// would change something in. The worker asks right before a transfer,
    /// a move, or a removal starts, whatever was asked before it was
    /// sent. `None` for a job that starts none of them.
    pub rules_are_unknown: Option<Box<dyn Fn() -> bool + Send>>,
    /// For an upload into a folder that the provider does not know.
    pub folder_on_its_way: Option<FolderOnItsWay>,
}

/// How long the uploads into one folder wait for the one that looks for it. A request
/// whose connection is dead can take two minutes, so a second upload looks too after
/// this time. After a look that found the folder, all of them go for as long: on a slow
/// link the provider can have forgotten the folder by the end of the look, and they
/// would stand in a line.
const WAIT_FOR_THE_FOLDER_OF_AN_UPLOAD: Duration = Duration::from_secs(5);

/// How many uploads look for one folder at one time. When the request that hangs makes
/// the folder, the second one waits for it in the provider, and a third one would only
/// take one more lane from the files of other folders.
const LOOKS_FOR_ONE_FOLDER: usize = 2;

/// The cloud folders that uploads look for, or make, at this moment, and the ones that
/// they found a moment ago.
#[derive(Clone, Default)]
struct FoldersOnTheirWay(Arc<Mutex<FolderLooks>>);

#[derive(Default)]
struct FolderLooks {
    of: HashMap<RemotePath, FolderLook>,
    next: u64,
}

struct FolderLook {
    /// The numbers of the uploads that look for the folder.
    under_way: Vec<u64>,
    /// The start of the newest look, or the moment when one had the folder.
    since: Instant,
    has_the_folder: bool,
}

impl FolderLook {
    fn is_of_this_moment(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) < WAIT_FOR_THE_FOLDER_OF_AN_UPLOAD
    }

    fn holds_the_others(&self, now: Instant) -> bool {
        !self.has_the_folder
            && (self.is_of_this_moment(now) || self.under_way.len() >= LOOKS_FOR_ONE_FOLDER)
    }
}

impl FoldersOnTheirWay {
    fn looks(&self) -> std::sync::MutexGuard<'_, FolderLooks> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The word of an upload that it looks for its folder. The job says when it has the
/// folder. In every other case the word goes with the job: a request that fails, a
/// panic, a job that never runs.
pub(crate) struct FolderOnItsWay {
    folder: RemotePath,
    number: u64,
    all: FoldersOnTheirWay,
    waker: Option<Arc<TickWaker>>,
}

impl FolderOnItsWay {
    fn has_the_folder(self, now: Instant) {
        let look = FolderLook {
            under_way: Vec::new(),
            since: now,
            has_the_folder: true,
        };
        self.all.looks().of.insert(self.folder.clone(), look);
    }
}

impl Drop for FolderOnItsWay {
    fn drop(&mut self) {
        let mut looks = self.all.looks();
        if let Some(look) = looks.of.get_mut(&self.folder) {
            look.under_way.retain(|number| *number != self.number);
            if look.under_way.is_empty() && !look.has_the_folder {
                looks.of.remove(&self.folder);
            }
        }
        drop(looks);
        if let Some(waker) = &self.waker {
            waker.notify();
        }
    }
}

/// The reads of the cloud root's identity that the workers of one pool
/// make, shared. Each deletion from the cloud needs the identity read
/// after the call that found its object gone. A burst of a thousand
/// deletions does not need a thousand reads for that: one read that
/// started after a worker's own call returned says the same thing to
/// that worker. On Google Drive a read is one request for each part of
/// the cloud root's path.
#[derive(Default)]
pub(crate) struct RootIdentityReads {
    last: Mutex<Option<SharedIdentityRead>>,
}

struct SharedIdentityRead {
    cloud_root: String,
    started: std::time::Instant,
    answer: CloudRootIdentity,
}

impl RootIdentityReads {
    /// The identity of `cloud_root`, read no earlier than `not_before`
    /// (the moment the caller learned that its object is gone). A read
    /// that another worker started after that moment is reused; else
    /// this worker reads, while the others that need one wait for it.
    /// A read that failed is never reused.
    pub fn read_after(
        &self,
        provider: &dyn Provider,
        cloud_root: &str,
        not_before: std::time::Instant,
    ) -> CloudRootIdentity {
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(read) = last.as_ref()
            && read.cloud_root == cloud_root
            && read.started >= not_before
            && read.answer.is_ok()
        {
            return read.answer.clone();
        }
        let started = std::time::Instant::now();
        let answer = provider.root_identity(cloud_root);
        *last = Some(SharedIdentityRead {
            cloud_root: cloud_root.to_string(),
            started,
            answer: answer.clone(),
        });
        answer
    }
}

pub(crate) use crate::bandwidth::TransferDirection;
use crate::bandwidth::{Probe, StepReading};
use vapor_shared::constants::engine::LINK_CAPACITY_SAMPLE_MIN_BYTES;

/// Which phase of a transfer job an error came from. The executor's
/// failure handling differs: a failed `begin_download` on an absent
/// remote triggers the pull-only strict-mirror path, while a mid-step
/// NotFound merely completes as convergence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TransferPhase {
    /// The folder of a download could not be made on this device, with
    /// the folder above it there.
    Folder,
    Begin,
    Step,
}

/// When a probe should also fetch the remote content hash (a full
/// remote read on filesystem-backed providers, only fetched when the
/// planner's decision actually needs it).
pub(crate) enum ProbeHash {
    Never,
    /// The hash of whatever file the stat found: the one that the stat carries, or a fetch.
    Always,
    /// Fetch only when the stat found an entry whose op-id differs from
    /// the sync index's and which carries no hash of its own: the
    /// divergence check would otherwise have nothing to compare.
    IfDivergedFrom {
        index_op_id: String,
    },
    /// The same for the comparison of a mirror, where an object with no
    /// tag has the tag of a row that recorded none: a file that the
    /// cloud held before the mirror reached it keeps no tag of this
    /// device, and its hash is read once, not at every look.
    IfMirrorDivergedFrom {
        index_op_id: String,
    },
}

/// What the stat of a probe does with an object that the cloud hides
/// with no removal behind it
/// ([`vapor_providers::RemovalLook::Hidden`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HiddenObject {
    /// A plain stat: such an object reads as no object.
    Unasked,
    /// The stat reports the object, and the cloud keeps hiding it: the
    /// profile does not write the cloud.
    Report,
    /// The provider brings the object back, and the stat reports it:
    /// the profile writes the cloud.
    Restore,
}

pub(crate) struct ProbeRequest {
    pub remote_path: RemotePath,
    pub want_stat: bool,
    /// For a caller that acts on "no object": a removal on this device,
    /// or an upload that would make a new object where the sync index
    /// has one. Such a caller must not take a hidden object for gone.
    pub hidden: HiddenObject,
    /// The id of the object that the file here synced with. While that object is alive and
    /// its path stands for another one, "no object" is no removal, and another file at the
    /// path is no new version of it ([`ProbeResult::is_shadowed`]).
    pub known: Option<String>,
    pub hash: ProbeHash,
    /// When the stat reports a directory, list what is under it, so a
    /// directory delete can be expanded into per-entry intents without
    /// provider I/O on the tick thread.
    pub subtree: Option<SubtreeLook>,
    /// Local files to read when the stat finds no object: a cloud
    /// deletion applies to a local file only while the file holds the
    /// bytes last synced, and the tick thread reads no file.
    pub local_hashes_if_absent: Option<crate::local_hash::TouchedFileCheck>,
    /// Local files to read when the stat finds a file: a mirror fetches
    /// nothing for a file here that holds the bytes the cloud holds, and
    /// the tick thread reads no file.
    pub local_hashes_if_a_file: Option<crate::local_hash::TouchedFileCheck>,
    /// A second object to stat. For a download: the name a cloud-side
    /// move would have left. A new object that has a synced twin is a
    /// move only when the twin's own object is gone; with both there, it
    /// is a copy. For a removal on this device: the file that holds the
    /// same save as the one that goes.
    pub stat_also: Option<RemotePath>,
    /// The cloud root to read the identity of, after the stat and only
    /// when the stat found no object (or none was asked for): "no
    /// object" is a deletion only in the folder the profile adopted. A
    /// root that was swapped holds none of the files.
    pub cloud_root_identity_of: Option<String>,
    /// A folder above the object that the sync index knows, to stat
    /// when the first stat found no object: with the folder gone too,
    /// the object can be under another name of the folder, and "no
    /// object" is no removal of it.
    pub folder_if_absent: Option<RemotePath>,
    /// For an upload of a file with a row: whether the object of the row is still there,
    /// asked only when another one is at the path and looks like it.
    pub own_object: Option<OwnObject>,
    /// Makes these folders before the stat.
    pub makes_folders: Vec<RemotePath>,
}

/// The object that the row of a file names. Another one at the path of the file looks like
/// it when it holds one of `texts`, as hashes: the text that synced last, or the save.
pub(crate) struct OwnObject {
    /// `None` when another file of this device has that object now.
    pub id: Option<String>,
    pub texts: Vec<String>,
}

/// Which entries under a cloud folder a list names.
pub(crate) enum SubtreeLook {
    /// Each one.
    All,
    /// Each one that is not hidden, and the hidden folders with no file in
    /// them.
    NotHidden(HiddenFrom),
}

/// The ignore rules that a look at a cloud folder goes by.
pub(crate) struct HiddenFrom {
    pub filter: Arc<crate::fs_events::SharedEventPathFilter>,
    /// The path on this device of the folder that is looked at.
    pub folder: PathBuf,
}

impl HiddenFrom {
    fn hides(&self, root: &RemotePath, path: &RemotePath, is_folder: bool) -> bool {
        let here = crate::executor::path_here_under(&self.folder, root, path);
        self.filter
            .should_ignore_kind(here.as_deref().unwrap_or(&self.folder), is_folder)
    }
}

/// What a provider answered for the identity of the cloud root.
pub(crate) type CloudRootIdentity = Result<Option<String>, ProviderError>;

pub(crate) struct ProbeResult {
    /// `None` when the probe did not request a stat.
    pub stat: Option<Result<Option<RemoteEntry>, ProviderError>>,
    /// The stat found an object that the cloud hid with no removal
    /// behind it. With [`HiddenObject::Restore`] it is back.
    pub found_hidden: bool,
    /// The object that the file here synced with is alive, and its path stands for another
    /// object ([`vapor_providers::RemovalLook::Shadowed`]). With nothing at the path, the stat
    /// is an error then, so no caller takes the object for gone.
    pub is_shadowed: bool,
    /// The object that the file here synced with has this other path now, and nothing is at
    /// the one that was asked for.
    pub moved_to: Option<RemotePath>,
    /// `Some` only when the stat found an object and the request wanted its hash.
    pub content_hash: Option<Result<String, ProviderError>>,
    /// The stat of `stat_also`, when the request named one.
    pub also_stat: Option<Result<Option<RemoteEntry>, ProviderError>>,
    /// `Some` only when a subtree listing was requested and the stat
    /// reported a directory.
    pub subtree: Option<Result<SubtreeListing, ProviderError>>,
    /// What `local_hashes_if_absent` asked for; empty otherwise.
    pub local_hashes: crate::local_hash::LocalHashes,
    /// `Some` when `cloud_root_identity_of` asked and the identity was
    /// read.
    pub cloud_root_identity: Option<CloudRootIdentity>,
    /// The cloud has no folder at `folder_if_absent`, and no object.
    pub folder_gone: bool,
    /// Whether the object of the row is still there. `None` when nothing was asked
    /// ([`ProbeRequest::own_object`]).
    pub own_object: Option<Result<bool, ProviderError>>,
}

/// What the walk over a cloud folder found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SubtreeListing {
    Settled {
        /// The entries under the folder, capped at [`SUBTREE_LISTING_CAP`].
        /// A folder comes after all that is in it, and only when all of
        /// that is named too: a folder that the walk did not see whole is
        /// not in the list, and neither is one that cannot leave the
        /// cloud. The provider leaves something at or under it out of sync
        /// (a disk is mounted there), or a hidden file is in it. No removal
        /// empties such a folder.
        entries: Vec<RemoteEntry>,
        /// The list names all that the folder holds and that no rule hides:
        /// it was not capped, and nothing in the folder is out of sync.
        /// Only then a name that is not in it, and that no rule hides, is
        /// not in the cloud.
        whole: bool,
        /// The folder holds a file that a rule hides, and that the list
        /// leaves out.
        holds_hidden: bool,
        /// The number of the rules that the walk went by, when it left out
        /// what they hide.
        rules: Option<u64>,
    },
    /// The folder changed under every pass of the walk, or the rules did, so
    /// what the walk saw says nothing sure about what the folder holds.
    Unsettled,
}

/// How many times a subtree probe walks a folder that changes while
/// it is walked, before it says [`SubtreeListing::Unsettled`].
const SUBTREE_LISTING_PASSES: usize = 3;

/// Upper bound on entries one subtree probe collects. A directory
/// delete larger than this is expanded in slices: each expansion
/// re-plans once the first slice has drained. Each slice names an entry
/// that can leave, so the slices come to an end.
pub(crate) const SUBTREE_LISTING_CAP: usize = 10_000;

#[cfg(test)]
thread_local! {
    /// The cap of the listings that this thread makes.
    pub(crate) static LISTING_CAP: std::cell::Cell<usize> =
        const { std::cell::Cell::new(SUBTREE_LISTING_CAP) };
}

fn listing_cap() -> usize {
    #[cfg(test)]
    let cap = LISTING_CAP.get();
    #[cfg(not(test))]
    let cap = SUBTREE_LISTING_CAP;
    cap
}

impl ProbeResult {
    /// The fetched hash, folded to `None` on fetch failure: matching
    /// the planner's best-effort `.ok()` semantics.
    pub fn content_hash_ok(&self) -> Option<String> {
        self.content_hash
            .as_ref()
            .and_then(|result| result.as_ref().ok().cloned())
    }

    /// What the look at the path found: the object, or `None` when it is not there. An
    /// error says that a request of the look failed, and nobody knows then what the
    /// object holds. An object whose hash the backend can never give comes without one.
    pub fn look(&self) -> Result<Option<&RemoteEntry>, &ProviderError> {
        let is_gone =
            |error: &ProviderError| error.kind == vapor_shared::ProviderErrorKind::NotFound;
        let entry = match self.stat.as_ref() {
            Some(Ok(Some(entry))) => entry,
            Some(Err(error)) if !is_gone(error) => return Err(error),
            _ => return Ok(None),
        };
        match &self.content_hash {
            Some(Err(error)) if entry.content_hash.is_none() => {
                match error.kind.retry_classification() {
                    _ if is_gone(error) => Ok(None),
                    vapor_shared::RetryFailureKind::Permanent => Ok(Some(entry)),
                    _ => Err(error),
                }
            }
            _ => Ok(Some(entry)),
        }
    }
}

/// What tells that a cloud file is the one that the index holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FileMark {
    Id(String),
    /// On a backend that gives its files no id: the size and the time that
    /// the file had at the last sync.
    AsSynced {
        size_bytes: u64,
        modified_at: std::time::SystemTime,
    },
}

impl FileMark {
    pub(crate) fn of(row: &crate::state_db::SyncIndexEntry) -> Option<Self> {
        match (&row.remote_id, row.remote_modified_at) {
            (Some(id), _) => Some(Self::Id(id.clone())),
            (None, Some(modified_at)) => Some(Self::AsSynced {
                size_bytes: row.size_bytes,
                modified_at,
            }),
            (None, None) => None,
        }
    }

    fn is_of(&self, found: &vapor_providers::RemoteEntry) -> bool {
        match self {
            Self::Id(id) => found.id.as_deref() == Some(id.as_str()),
            // An id that the index does not hold compares with nothing.
            Self::AsSynced {
                size_bytes,
                modified_at,
            } => {
                found.id.is_none()
                    && found.kind == vapor_providers::RemoteEntryKind::File
                    && crate::state_db::is_the_same_version(
                        Some(*modified_at),
                        *size_bytes,
                        found.size_bytes,
                        Some(found.modified_at),
                    )
            }
        }
    }
}

/// What the sync index holds for the cloud object that a move takes.
/// The cloud can have put another object at the old path since the
/// index saw it, and a move of that one would carry the name of this
/// device to an object that it never synced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MoveSource {
    /// The id of the object.
    Id(String),
    /// A folder whose id the index does not hold.
    Files {
        /// Each first file under it that something tells, at its cloud path. Never
        /// empty.
        files: Vec<(RemotePath, FileMark)>,
        /// In `two-way` a move goes on record by the id of its object before the request
        /// leaves. So where the cloud can make a move late, the worker moves nothing and
        /// answers with the id of the folder.
        id_first: bool,
    },
    /// A file on a backend that gives its files no id. It moves only as the
    /// last sync left it: with any other content it can be another file that
    /// has the name now. With `None` the index says too little about it, and
    /// nothing moves.
    File(Option<FileMark>),
    /// No id. Only an object that has no id moves: on a backend with
    /// ids, nothing could be compared.
    NoId,
}

pub(crate) enum ProviderJobKind {
    Probe(ProbeRequest),
    RemoteDelete {
        remote_path: RemotePath,
        op_id: String,
        /// The object as the probe of this deletion read it. `None`
        /// for a mirror, which removes whatever the path holds.
        seen: Option<Box<vapor_providers::RemoteEntry>>,
    },
    /// A server-side move: the detected rename of a synced file.
    Move {
        from: RemotePath,
        to: RemotePath,
        op_id: String,
        /// `Some` when the caller acts on a source that is not there:
        /// the worker then reads the identity of this cloud root, so
        /// that "no such object" from a root that was swapped or
        /// unmounted is not taken for the word of the adopted one.
        cloud_root_if_missing: Option<String>,
        /// What the index holds for the object at `from`. The worker
        /// compares the object with it first.
        source: MoveSource,
        /// The folder above `to` that the sync index knows: the move
        /// makes no folder in its place when it is gone.
        folder_known: Option<RemotePath>,
        /// The files here that the pair of the two names rests on, by
        /// size and time only. The worker compares their content first,
        /// and with no such file left it makes no move. `None` for a pair
        /// that rests on more.
        rests_on: Option<Vec<crate::local_hash::FileOfAPair>>,
    },
    /// `begin_upload` + step loop.
    Upload(UploadRequest),
    /// `begin_download` + step loop. When the download completes, the
    /// worker also reads the local file it displaces, if `displaced`
    /// asks for that.
    Download {
        request: DownloadRequest,
        /// The folder that syncs: the worker writes nothing behind a
        /// link in it.
        local_root: Option<PathBuf>,
        /// The highest folder on the way to the destination that is
        /// not there and that the worker makes first, with those under
        /// it. Any other folder that is gone by now fails the download:
        /// it can have another name on this device.
        make_folder: Option<PathBuf>,
        /// The size of the cloud object, when the plan knows it: the
        /// room that the download claims before it writes.
        size: Option<u64>,
        displaced: Option<crate::local_hash::DisplacedFileCheck>,
        /// The cloud root to read the identity of when the object is
        /// not there. A mirror removes the local file then, and "not
        /// there" must be said by the folder the profile adopted.
        cloud_root_if_missing: Option<String>,
    },
    /// Re-dispatched held session.
    ResumeTransfer {
        session: Box<dyn TransferSession>,
        direction: TransferDirection,
        displaced: Option<crate::local_hash::DisplacedFileCheck>,
    },
    /// The read of the local file that a finished download displaces,
    /// which waited for the throttle to allow hashing.
    DisplacedRead {
        outcome: TransferOutcome,
        check: crate::local_hash::DisplacedFileCheck,
    },
    /// A transfer that the provider owes after a write
    /// (`Provider::take_owed_transfer`), new or held. Its bytes come
    /// down and go up again, so it runs under both gates and both
    /// bandwidth buckets.
    OwedTransfer(Box<dyn TransferSession>),
    /// The content hash of a local file before its upload: disk reads
    /// and digest work that must not run on the tick thread.
    Hash(crate::executor::StreamingFileHash),
    /// Local disk work that reads file content and belongs on no tick:
    /// the copy of a discarded file to a trash on another volume.
    LocalWork(Box<dyn FnOnce() -> Result<(), LocalWorkError> + Send>),
}

impl ProviderJobKind {
    /// What the log calls the work of a worker that holds the end of the
    /// daemon.
    fn name(&self) -> &'static str {
        match self {
            Self::Probe(_) => "a look at a cloud file",
            Self::RemoteDelete { .. } => "a deletion in the cloud",
            Self::Move { .. } => "a move in the cloud",
            Self::Upload(_) => "an upload",
            Self::Download { .. } => "a download",
            Self::ResumeTransfer { .. } => "the rest of a transfer",
            Self::DisplacedRead { .. } => "a read of the file that a download replaces",
            Self::OwedTransfer(_) => "a transfer that a write left to do",
            Self::Hash(_) => "a read of a local file",
            Self::LocalWork(_) => "a copy or a move of local files",
        }
    }
}

/// Why a [`ProviderJobKind::LocalWork`] job did not finish.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LocalWorkError {
    /// What it removes is a disk mounted inside the sync folder, or
    /// holds one: it waits for the disk to leave. `never_left` says that
    /// the item was at its path the whole time, and not in the trash for
    /// a moment.
    OnAnotherVolume { never_left: bool },
    /// The folder at the local root is not the one that the profile
    /// adopted: nothing moved, and the work waits for the root.
    NotTheAdoptedRoot,
    /// The ignore rules of a folder that it would remove, or that holds
    /// what it would remove, became unknown before the worker got to it:
    /// the work waits until they are known.
    RulesNotKnown,
    /// What it removes changed since the planner judged it, or a part
    /// of what it moves by a copy (all of it, or a link or a name that
    /// the trash cannot make) came, changed, or stays at its path: the
    /// work waits with no attempt spent for it to stay the same, and is
    /// then planned again.
    ChangedWhileCopied(String),
    /// A folder that by its names held only files of an OS holds a file
    /// of the user. The folder stays, and the work is over: planned again,
    /// it would find the same names.
    HoldsAFileOfTheUser(String),
    /// A program saved the file two times while its removal took place.
    /// The first one is a conflict copy now, the second one is at the
    /// path, and the work goes on as after [`Self::ChangedWhileCopied`].
    KeptAsACopy {
        copy: std::path::PathBuf,
        message: String,
    },
    /// What it moves by a copy holds more entries than one copy reads:
    /// a part moved, and the rest goes when the work is planned again.
    MovedInPart,
    /// Any other failure.
    Failed(String),
}

pub(crate) enum ProviderJobOutcome {
    /// Boxed: by far the largest outcome.
    Probe(Box<ProbeResult>),
    RemoteDelete(Result<vapor_providers::DeleteOutcome, ProviderError>),
    Move(Result<(), ProviderError>),
    /// Session held at its checkpoint: a gate closed or the bandwidth
    /// bucket ran dry. The executor re-dispatches on a later tick (its
    /// stage already knows the direction). A dry bucket says how long
    /// until a grant is worth a step, and the executor waits that long;
    /// dispatching sooner would spin the tick on a few bytes a pass.
    TransferHeld {
        session: Box<dyn TransferSession>,
        resume_after: Option<Duration>,
    },
    TransferCompleted {
        outcome: TransferOutcome,
        /// The hash of the local file a download displaces, when its
        /// job asked for it and only the content could say whether the
        /// file equals the payload or the bytes last synced.
        displaced: crate::local_hash::DisplacedRead,
    },
    /// A download finished, and only the content of the local file
    /// that it displaces can say how it lands, while the throttle
    /// allows no hashing: nothing was read, or a part of a large file.
    /// The payload stays staged until a [`ProviderJobKind::DisplacedRead`]
    /// job reads the file from its beginning.
    LandingHeld {
        outcome: TransferOutcome,
        check: crate::local_hash::DisplacedFileCheck,
    },
    /// The local file is hashed (or could not be read).
    Hashed(std::io::Result<String>),
    /// What a [`ProviderJobKind::LocalWork`] job answered.
    LocalWork(Result<(), LocalWorkError>),
    /// Hashing stopped at a step boundary because the throttle no
    /// longer allows it; the executor dispatches it again when it does.
    HashHeld(crate::executor::StreamingFileHash),
    /// A download did not start: this device has no room for it beside
    /// the downloads that run.
    NoRoom(crate::device_room::NoRoom),
    /// A download found no object to fetch, and its job asked for the
    /// identity of the cloud root in that case.
    DownloadSourceMissing {
        cloud_root_identity: CloudRootIdentity,
    },
    /// A move found its folder under the new name with the id that
    /// the index holds, and nothing under the old name: the cloud had
    /// made it before. `op_id` is the tag that the folder holds.
    MoveMadeEarlier {
        op_id: Option<String>,
    },
    /// The cloud holds the object of the index under the old name, and
    /// something under the new one too.
    MoveNameIsThere {
        error: ProviderError,
    },
    /// Nothing moved. The folder that the engine named by its files has this id
    /// ([`MoveSource::Files`]).
    MoveSourceHasId {
        id: String,
    },
    /// A move found no object under its old name, and its job asked
    /// for the identity of the cloud root in that case.
    MoveSourceMissing {
        error: ProviderError,
        cloud_root_identity: CloudRootIdentity,
    },
    /// The session (or its begin call) failed; any session was already
    /// aborted worker-side.
    TransferFailed {
        error: ProviderError,
        phase: TransferPhase,
    },
    /// The job started nothing: the ignore rules of a folder that it would
    /// change something in are not known
    /// ([`JobContext::rules_are_unknown`]).
    RulesNotKnown,
    /// The job's generation was invalidated by `abort_in_flight`; any
    /// session was aborted worker-side. Harvest drops these.
    Cancelled,
    /// The provider call panicked on the worker. The worker survives and
    /// the executor fails the intent with the panic message; without
    /// this the permit and the in-flight slot would leak for the rest of
    /// the process.
    Panicked(String),
}

/// How one-off provider calls outside the executor (changes poll,
/// reconcile enumerate, cloud-root retry) run: inline for deterministic
/// tests, on a thread in production so a network round trip never holds
/// the tick loop.
#[derive(Clone, Default)]
pub(crate) enum ProviderCallMode {
    #[default]
    Inline,
    Threaded {
        waker: Option<Arc<TickWaker>>,
    },
}

/// A number from one counter of the process. Of two tickets, the
/// higher was taken later, on whatever thread: a listing asked for
/// after a page of the changes feed landed reads the cloud after the
/// read that gave the page.
pub(crate) fn order_ticket() -> u64 {
    static ORDER: AtomicU64 = AtomicU64::new(0);
    ORDER.fetch_add(1, Ordering::SeqCst) + 1
}

/// One provider call polled by the tick loop until its result is in.
pub(crate) struct ProviderCall<T> {
    state: ProviderCallState<T>,
}

enum ProviderCallState<T> {
    Ready(Option<Result<T, String>>),
    Pending(Receiver<Result<T, String>>),
}

impl<T: Send + 'static> ProviderCall<T> {
    pub fn start(
        mode: &ProviderCallMode,
        name: &'static str,
        call: impl FnOnce() -> T + Send + 'static,
    ) -> Self {
        match mode {
            ProviderCallMode::Inline => Self {
                state: ProviderCallState::Ready(Some(Ok(call()))),
            },
            ProviderCallMode::Threaded { waker } => {
                let (tx, rx) = mpsc::channel();
                let waker = waker.clone();
                #[cfg(test)]
                let ahead = vapor_providers::time::ahead();
                #[cfg(test)]
                let at_work = waker.as_ref().map(crate::runtime::WorkerAtWork::begins);
                let spawned = std::thread::Builder::new()
                    .name(format!("vapor-provider-{name}"))
                    .spawn(move || {
                        #[cfg(test)]
                        vapor_providers::time::run_ahead_by(ahead);
                        #[cfg(test)]
                        if let Some(waker) = &waker {
                            waker.is_told_by_this_thread();
                        }
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call))
                            .map_err(|payload| panic_message(payload.as_ref()));
                        let _ = tx.send(result);
                        if let Some(waker) = waker {
                            waker.notify();
                        }
                        #[cfg(test)]
                        drop(at_work);
                    });
                match spawned {
                    Ok(_) => Self {
                        state: ProviderCallState::Pending(rx),
                    },
                    Err(error) => Self {
                        state: ProviderCallState::Ready(Some(Err(format!(
                            "cannot spawn the {name} thread: {error}"
                        )))),
                    },
                }
            }
        }
    }

    /// Waits until `deadline` at most for the call to finish. True when
    /// it has; its result stays for [`Self::take`].
    pub fn wait_until(&mut self, deadline: Instant) -> bool {
        let ProviderCallState::Pending(rx) = &self.state else {
            return true;
        };
        let result = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => return false,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("provider call thread exited without a result".to_string())
            }
        };
        self.state = ProviderCallState::Ready(Some(result));
        true
    }

    /// Waits until the call finished; its result stays for
    /// [`Self::take`].
    pub fn wait(&mut self) {
        let ProviderCallState::Pending(rx) = &self.state else {
            return;
        };
        let result = rx
            .recv()
            .unwrap_or_else(|_| Err("provider call thread exited without a result".to_string()));
        self.state = ProviderCallState::Ready(Some(result));
    }

    /// `Some` once the call has finished (`Err` carries a panic
    /// message). Returns the result exactly once.
    pub fn take(&mut self) -> Option<Result<T, String>> {
        match &mut self.state {
            ProviderCallState::Ready(slot) => slot.take(),
            ProviderCallState::Pending(rx) => match rx.try_recv() {
                Ok(result) => {
                    self.state = ProviderCallState::Ready(None);
                    Some(result)
                }
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.state = ProviderCallState::Ready(None);
                    Some(Err(
                        "provider call thread exited without a result".to_string()
                    ))
                }
            },
        }
    }
}

pub(crate) struct CompletedJob {
    pub intent_id: i64,
    pub outcome: ProviderJobOutcome,
    /// The folders that this job made for a download that then did not
    /// start, the highest one first.
    pub folders_made_for_nothing: Vec<PathBuf>,
    /// Generation the job was dispatched under; harvest drops outcomes
    /// from before the last `abort_in_flight` so a re-leased intent
    /// (durable ids survive an abort) can never receive a stale result.
    generation: u64,
}

struct QueuedJob {
    intent_id: i64,
    generation: u64,
    context: JobContext,
    kind: ProviderJobKind,
    /// The time of the thread that dispatched the job.
    #[cfg(test)]
    ahead: vapor_providers::time::Ahead,
    #[cfg(test)]
    at_work: Option<crate::runtime::WorkerAtWork>,
    /// The request of the job, when the state database has it on record.
    on_record: Option<RequestOut>,
}

/// A request on record: the cloud object that it is for, and its op-id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RequestOut {
    pub object: String,
    pub op_id: String,
}

enum PoolMode {
    Inline {
        pending: VecDeque<CompletedJob>,
    },
    Threaded {
        job_tx: Sender<QueuedJob>,
        job_rx: Arc<Mutex<Receiver<QueuedJob>>>,
        results_tx: Sender<CompletedJob>,
        results_rx: Receiver<CompletedJob>,
        workers: Vec<std::thread::JoinHandle<()>>,
        max_workers: usize,
        waker: Option<Arc<TickWaker>>,
        in_flight: usize,
    },
}

pub(crate) struct ProviderJobPool {
    gates: Arc<TransferGates>,
    mode: PoolMode,
    folders_on_their_way: FoldersOnTheirWay,
    /// Uploads, and moves with a record, dispatched while a hold is on, in
    /// their order. They go to the workers at [`Self::release_held`].
    held: Option<Vec<QueuedJob>>,
    /// The requests on record whose jobs did not end yet, by the intent and the
    /// generation of the job.
    out: HashMap<(i64, u64), RequestOut>,
    /// The requests on record whose jobs ended with no word of the outcome.
    with_no_outcome: Vec<RequestOut>,
    /// How many jobs that make a change were dispatched: those that ask
    /// for the ignore rules first ([`JobContext::rules_are_unknown`]).
    #[cfg(test)]
    pub changes_sent: usize,
    /// Where a test wants hashes that last longer than a tick: the ones that
    /// are under way, and the ones that ended and that no harvest took yet.
    #[cfg(test)]
    slow_hashes: Option<(Vec<CompletedJob>, Vec<CompletedJob>)>,
    /// Where a test wants transfers that last longer than a tick: the ones under way.
    #[cfg(test)]
    slow_transfers: Option<Vec<CompletedJob>>,
}

impl ProviderJobPool {
    pub fn meter(&self) -> &TransferMeter {
        &self.gates.meter
    }

    /// Whether another upload looks for the folder of `path`, or makes it, and an upload
    /// to `path` waits for it.
    pub fn is_the_folder_on_its_way(&self, path: &RemotePath, now: Instant) -> bool {
        let looks = self.folders_on_their_way.looks();
        let look = path.parent().and_then(|folder| looks.of.get(&folder));
        look.is_some_and(|look| look.holds_the_others(now))
    }

    /// Notes that an upload to `path` looks for its folder. `None` when another one
    /// does, or found it a moment ago.
    pub fn looks_for_the_folder_of(
        &self,
        path: &RemotePath,
        now: Instant,
    ) -> Option<FolderOnItsWay> {
        let folder = path.parent()?;
        let mut looks = self.folders_on_their_way.looks();
        (looks.of).retain(|_, look| !look.has_the_folder || look.is_of_this_moment(now));
        looks.next += 1;
        let number = looks.next;
        let look = looks.of.entry(folder.clone()).or_insert(FolderLook {
            under_way: Vec::new(),
            since: now,
            has_the_folder: false,
        });
        let is_held = !look.under_way.is_empty() && look.holds_the_others(now);
        if look.has_the_folder || is_held {
            return None;
        }
        look.under_way.push(number);
        look.since = now;
        Some(FolderOnItsWay {
            folder,
            number,
            all: self.folders_on_their_way.clone(),
            waker: match &self.mode {
                PoolMode::Threaded { waker, .. } => waker.clone(),
                PoolMode::Inline { .. } => None,
            },
        })
    }

    /// Deterministic pool: jobs run synchronously on the calling
    /// thread, at dispatch, or at the release of a held upload.
    pub fn inline() -> Self {
        Self {
            gates: Arc::new(TransferGates::new()),
            mode: PoolMode::Inline {
                pending: VecDeque::new(),
            },
            folders_on_their_way: FoldersOnTheirWay::default(),
            held: None,
            out: HashMap::new(),
            with_no_outcome: Vec::new(),
            #[cfg(test)]
            changes_sent: 0,
            #[cfg(test)]
            slow_hashes: None,
            #[cfg(test)]
            slow_transfers: None,
        }
    }

    /// Production pool: jobs run on up to `max_workers` lazily-spawned
    /// threads. `waker` (when given) is notified after every completed
    /// job so the tick loop harvests promptly instead of sleeping out
    /// its idle interval.
    pub fn threaded(max_workers: usize, waker: Option<Arc<TickWaker>>) -> Self {
        let (job_tx, job_rx) = channel();
        let (results_tx, results_rx) = channel();
        Self {
            gates: Arc::new(TransferGates::new()),
            mode: PoolMode::Threaded {
                job_tx,
                job_rx: Arc::new(Mutex::new(job_rx)),
                results_tx,
                results_rx,
                workers: Vec::new(),
                max_workers: max_workers.max(1),
                waker,
                in_flight: 0,
            },
            folders_on_their_way: FoldersOnTheirWay::default(),
            held: None,
            out: HashMap::new(),
            with_no_outcome: Vec::new(),
            #[cfg(test)]
            changes_sent: 0,
            #[cfg(test)]
            slow_hashes: None,
            #[cfg(test)]
            slow_transfers: None,
        }
    }

    /// Pushes the current workgate caps to the shared gates so in-flight
    /// transfer and hash loops observe throttle transitions between
    /// steps.
    pub fn update_gates(&self, allow_uploads: bool, allow_downloads: bool, allow_hashing: bool) {
        self.gates
            .allow_uploads
            .store(allow_uploads, Ordering::Relaxed);
        self.gates
            .allow_downloads
            .store(allow_downloads, Ordering::Relaxed);
        self.gates
            .allow_hashing
            .store(allow_hashing, Ordering::Relaxed);
    }

    /// Invalidates every dispatched-but-unharvested job: their sessions
    /// abort worker-side and their outcomes harvest as `Cancelled`.
    pub fn abort_in_flight(&self) {
        self.gates.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// For the stop of the runtime: lets no compared deletion start
    /// from now on. A deletion reports the work that its provider owes
    /// after it while it runs, and the last save of the runtime must
    /// hold that ([`Self::wait_for_compared_deletions`]).
    pub fn stop_compared_deletions(&self) {
        self.work_in_flight().stop();
    }

    /// Waits until `deadline` at most for the compared deletions that
    /// workers run. Returns how many still run at the end of the wait.
    pub fn wait_for_compared_deletions(&self, deadline: Instant) -> usize {
        self.work_in_flight().wait(deadline)
    }

    /// The compared deletions and the jobs of this pool, for a wait
    /// that outlasts the runtime that owns the pool.
    pub fn work_in_flight(&self) -> WorkInFlight {
        WorkInFlight(self.gates.clone())
    }

    /// From now on, each hash lasts until the next call.
    #[cfg(test)]
    pub fn finish_the_hashes(&mut self) {
        let (under_way, finished) = self.slow_hashes.get_or_insert_default();
        finished.append(under_way);
    }

    /// Whether each transfer lasts from now on. With `false` the ones under way end at the
    /// next harvest. What a transfer reads is what it found at its begin.
    #[cfg(test)]
    pub fn transfers_last(&mut self, they_do: bool) {
        let under_way = self.slow_transfers.take().unwrap_or_default();
        if they_do {
            self.slow_transfers = Some(under_way);
        } else if let PoolMode::Inline { pending } = &mut self.mode {
            pending.extend(under_way);
        }
    }

    /// Jobs dispatched and not yet harvested.
    #[cfg(test)]
    pub fn in_flight(&self) -> usize {
        match &self.mode {
            PoolMode::Inline { pending } => pending.len(),
            PoolMode::Threaded { in_flight, .. } => *in_flight,
        }
    }

    /// Keeps each upload, and each move and removal with a record, dispatched from
    /// now on until [`Self::release_held`]. The runtime holds them while
    /// the writes of its tick are not saved, so each leaves only once
    /// the record written before it is on disk.
    pub fn hold_recorded(&mut self) {
        self.held.get_or_insert_with(Vec::new);
    }

    /// Ends the hold and starts the jobs it kept, in their order.
    pub fn release_held(&mut self) {
        for job in self.held.take().unwrap_or_default() {
            self.start(job);
        }
    }

    /// Ends the hold and drops the jobs it kept: the writes of the
    /// tick that dispatched them were not saved, so their records are
    /// not on disk.
    pub fn discard_held(&mut self) {
        self.held = None;
    }

    pub fn dispatch(&mut self, intent_id: i64, context: JobContext, kind: ProviderJobKind) {
        let has_a_record = matches!(kind, ProviderJobKind::Upload(_));
        self.send(intent_id, context, kind, has_a_record, None);
    }

    /// [`Self::dispatch`] for a job of a request that is on record as `request`: a
    /// move, a removal, an upload, or the next part of an upload that waited.
    pub fn dispatch_recorded(
        &mut self,
        intent_id: i64,
        context: JobContext,
        kind: ProviderJobKind,
        request: RequestOut,
    ) {
        // The next part of an upload goes on under the record of its first one.
        let is_new = !matches!(kind, ProviderJobKind::ResumeTransfer { .. });
        self.send(intent_id, context, kind, is_new, Some(request));
    }

    /// An upload that waits between two parts is given up, so no job of `request`
    /// ends any more.
    pub fn give_up_between_two_parts(&mut self, request: RequestOut) {
        self.with_no_outcome.push(request);
    }

    /// The requests on record whose jobs ended since the last call, and that nobody
    /// heard the outcome of: the answer did not say it, the job ended in a panic, or
    /// the daemon had given the job up. Asked for after each [`Self::harvest`].
    pub fn take_requests_with_no_outcome(&mut self) -> Vec<RequestOut> {
        std::mem::take(&mut self.with_no_outcome)
    }

    fn send(
        &mut self,
        intent_id: i64,
        mut context: JobContext,
        kind: ProviderJobKind,
        has_a_record: bool,
        on_record: Option<RequestOut>,
    ) {
        context.intent_id = intent_id;
        #[cfg(test)]
        {
            self.changes_sent += usize::from(context.rules_are_unknown.is_some());
        }
        let generation = self.gates.generation.load(Ordering::SeqCst);
        let job = QueuedJob {
            intent_id,
            generation,
            context,
            kind,
            #[cfg(test)]
            ahead: vapor_providers::time::ahead(),
            #[cfg(test)]
            at_work: None,
            on_record,
        };
        if has_a_record && let Some(held) = &mut self.held {
            held.push(job);
            return;
        }
        self.start(job);
    }

    fn start(&mut self, mut job: QueuedJob) {
        if let Some(request) = job.on_record.take() {
            self.out.insert((job.intent_id, job.generation), request);
        }
        match &mut self.mode {
            PoolMode::Inline { pending } => {
                let outcome = run_job(job, &self.gates);
                pending.push_back(outcome);
            }
            PoolMode::Threaded {
                job_tx,
                job_rx,
                results_tx,
                workers,
                max_workers,
                waker,
                in_flight,
                ..
            } => {
                *in_flight += 1;
                #[cfg(test)]
                {
                    let waker = waker.as_ref();
                    job.at_work = waker.map(crate::runtime::WorkerAtWork::begins);
                }
                if job_tx.send(job).is_err() {
                    // Worker channel torn down (only on drop); nothing to do.
                    *in_flight -= 1;
                    return;
                }
                if *in_flight > workers.len() && workers.len() < *max_workers {
                    let job_rx = job_rx.clone();
                    let results_tx = results_tx.clone();
                    let gates = self.gates.clone();
                    let waker = waker.clone();
                    workers.push(std::thread::spawn(move || {
                        worker_main(job_rx, results_tx, gates, waker);
                    }));
                }
            }
        }
    }

    /// Drains every outcome that is ready right now (never blocks).
    /// Outcomes dispatched before the last `abort_in_flight` are
    /// dropped here (their sessions aborted) instead of surfacing.
    pub fn harvest(&mut self) -> Vec<CompletedJob> {
        let current = self.gates.generation.load(Ordering::SeqCst);
        let drained: Vec<CompletedJob> = match &mut self.mode {
            PoolMode::Inline { pending } => pending.drain(..).collect(),
            PoolMode::Threaded {
                results_rx,
                in_flight,
                ..
            } => {
                let mut completed = Vec::new();
                while let Ok(result) = results_rx.try_recv() {
                    *in_flight = in_flight.saturating_sub(1);
                    completed.push(result);
                }
                completed
            }
        };
        #[cfg(test)]
        let drained = match &mut self.slow_hashes {
            None => drained,
            Some((under_way, finished)) => {
                let (hashes, mut others): (Vec<_>, Vec<_>) = drained
                    .into_iter()
                    .partition(|job| matches!(job.outcome, ProviderJobOutcome::Hashed(_)));
                under_way.extend(hashes);
                others.append(finished);
                others
            }
        };
        #[cfg(test)]
        let drained = match &mut self.slow_transfers {
            None => drained,
            Some(under_way) => {
                let (transfers, others): (Vec<_>, Vec<_>) = drained.into_iter().partition(|job| {
                    matches!(
                        job.outcome,
                        ProviderJobOutcome::TransferCompleted { .. }
                            | ProviderJobOutcome::TransferFailed { .. }
                    )
                });
                under_way.extend(transfers);
                others
            }
        };
        let mut live = Vec::with_capacity(drained.len());
        for job in drained {
            let is_live = job.generation == current;
            if let Some(request) = self.out.remove(&(job.intent_id, job.generation))
                && !(is_live && job.outcome.tells_what_a_request_did())
            {
                self.with_no_outcome.push(request);
            }
            if is_live {
                live.push(job);
            } else if let ProviderJobOutcome::TransferHeld { mut session, .. } = job.outcome {
                session.abort();
            }
        }
        live
    }
}

impl Drop for ProviderJobPool {
    fn drop(&mut self) {
        self.abort_in_flight();
        if let PoolMode::Threaded {
            job_tx, workers, ..
        } = &mut self.mode
        {
            // Replace the sender so the channel disconnects and idle
            // workers exit their recv loop.
            let (dead_tx, _) = channel();
            *job_tx = dead_tx;
            let _waits = waits::begin("the workers of a profile");
            for worker in workers.drain(..) {
                let _ = worker.join();
            }
        }
    }
}

fn worker_main(
    job_rx: Arc<Mutex<Receiver<QueuedJob>>>,
    results_tx: Sender<CompletedJob>,
    gates: Arc<TransferGates>,
    waker: Option<Arc<TickWaker>>,
) {
    #[cfg(test)]
    if let Some(waker) = &waker {
        waker.is_told_by_this_thread();
    }
    loop {
        let job = {
            let receiver = job_rx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            receiver.recv()
        };
        let Ok(job) = job else {
            return;
        };
        #[cfg(test)]
        let (at_work, job) = {
            let mut job = job;
            (job.at_work.take(), job)
        };
        let (intent_id, generation) = (job.intent_id, job.generation);
        let runs = gates.job_starts();
        let works = waits::begin(job.kind.name());
        let completed =
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_job(job, &gates))) {
                Ok(completed) => completed,
                Err(payload) => CompletedJob {
                    intent_id,
                    outcome: ProviderJobOutcome::Panicked(panic_message(payload.as_ref())),
                    folders_made_for_nothing: Vec::new(),
                    generation,
                },
            };
        drop(works);
        drop(runs);
        if results_tx.send(completed).is_err() {
            return;
        }
        if let Some(waker) = &waker {
            waker.notify();
        }
        #[cfg(test)]
        drop(at_work);
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

fn run_job(job: QueuedJob, gates: &TransferGates) -> CompletedJob {
    let QueuedJob {
        intent_id,
        generation,
        mut context,
        kind,
        #[cfg(test)]
        ahead,
        #[cfg(test)]
            at_work: _,
        on_record: _,
    } = job;
    #[cfg(test)]
    vapor_providers::time::run_ahead_by(ahead);
    context.provider.a_job_begins();
    // Counted before the look at the generation, so a stop that saw
    // none running knows that none starts after it.
    let compared_deletion = match &kind {
        ProviderJobKind::RemoteDelete { seen: Some(_), .. } => {
            match gates.compared_deletion_starts() {
                Some(runs) => Some(runs),
                None => {
                    return CompletedJob {
                        intent_id,
                        outcome: ProviderJobOutcome::RemoteDelete(Err(ProviderError::transient(
                            "the daemon stops: the deletion waits for the next start",
                        ))),
                        folders_made_for_nothing: Vec::new(),
                        generation,
                    };
                }
            }
        }
        _ => None,
    };
    if gates.generation.load(Ordering::SeqCst) != generation {
        // The dispatching execution was aborted while this job waited in
        // the queue: abort any session and report a droppable outcome.
        match kind {
            ProviderJobKind::ResumeTransfer { mut session, .. }
            | ProviderJobKind::OwedTransfer(mut session) => session.abort(),
            _ => {}
        }
        return CompletedJob {
            intent_id,
            outcome: ProviderJobOutcome::Cancelled,
            folders_made_for_nothing: Vec::new(),
            generation,
        };
    }
    let rules_are_unknown = || context.rules_are_unknown.as_ref().is_some_and(|ask| ask());
    // An upload that waited at a checkpoint, and that the rules of now do
    // not let go on. Nothing of it is a file in the cloud yet.
    let kind = match kind {
        ProviderJobKind::ResumeTransfer { mut session, .. } if rules_are_unknown() => {
            session.abort();
            return CompletedJob {
                intent_id,
                outcome: ProviderJobOutcome::RulesNotKnown,
                folders_made_for_nothing: Vec::new(),
                generation,
            };
        }
        kind => kind,
    };
    // The last step before a change. Work that did not ask for the ignore
    // rules in time ends here and is put back.
    if matches!(
        kind,
        ProviderJobKind::Upload(_)
            | ProviderJobKind::Download { .. }
            | ProviderJobKind::Move { .. }
            | ProviderJobKind::RemoteDelete { .. }
    ) {
        debug_assert!(
            context.rules_are_unknown.is_some(),
            "a job that changes something names the paths that it changes"
        );
        if rules_are_unknown() {
            return CompletedJob {
                intent_id,
                outcome: ProviderJobOutcome::RulesNotKnown,
                folders_made_for_nothing: Vec::new(),
                generation,
            };
        }
    }
    // A job of an older generation is dropped at the harvest, so it
    // reads nothing either.
    let is_wanted = || gates.generation.load(Ordering::SeqCst) == generation;
    let may_hash = || is_wanted() && gates.allow_hashing.load(Ordering::Relaxed);
    let mut folders_made_for_nothing = Vec::new();
    let outcome = match kind {
        ProviderJobKind::Probe(request) => ProviderJobOutcome::Probe(Box::new(run_probe(
            &context, request, &may_hash, &is_wanted,
        ))),
        ProviderJobKind::RemoteDelete {
            remote_path,
            op_id,
            seen,
        } => ProviderJobOutcome::RemoteDelete(context.provider.delete(
            &remote_path,
            &op_id,
            seen.as_deref(),
        )),
        ProviderJobKind::Move {
            from,
            to,
            op_id,
            cloud_root_if_missing,
            source,
            folder_known,
            rests_on,
        } => match (
            id_that_goes_on_record_first(context.provider.as_ref(), &from, &source).and_then(
                |id| {
                    if let Some(id) = id {
                        return Ok(MoveDone::NotYet { id });
                    }
                    the_files_of_the_pair_are_the_synced_ones(
                        &context,
                        &from,
                        rests_on.as_deref(),
                        &may_hash,
                    )?;
                    move_unless_made(
                        context.provider.as_ref(),
                        &from,
                        &to,
                        &op_id,
                        &source,
                        folder_known.as_ref(),
                    )
                },
            ),
            cloud_root_if_missing,
        ) {
            (Ok(MoveDone::Earlier { op_id }), _) => ProviderJobOutcome::MoveMadeEarlier { op_id },
            (Ok(MoveDone::NameIsThere(error)), _) => ProviderJobOutcome::MoveNameIsThere { error },
            (Ok(MoveDone::NotYet { id }), _) => ProviderJobOutcome::MoveSourceHasId { id },
            (Err(error), Some(cloud_root))
                if error.kind == vapor_shared::ProviderErrorKind::NotFound =>
            {
                ProviderJobOutcome::MoveSourceMissing {
                    error,
                    cloud_root_identity: context.root_identity.read_after(
                        context.provider.as_ref(),
                        &cloud_root,
                        std::time::Instant::now(),
                    ),
                }
            }
            (result, _) => ProviderJobOutcome::Move(result.map(|_| ())),
        },
        ProviderJobKind::Hash(mut hasher) => loop {
            if gates.generation.load(Ordering::SeqCst) != generation {
                break ProviderJobOutcome::Cancelled;
            }
            if !gates.allow_hashing.load(Ordering::Relaxed) {
                break ProviderJobOutcome::HashHeld(hasher);
            }
            match hasher.step(vapor_shared::constants::engine::HASH_STAGE_STEP_BYTES) {
                Ok(Some(content_hash)) => break ProviderJobOutcome::Hashed(Ok(content_hash)),
                Ok(None) => {}
                Err(error) => break ProviderJobOutcome::Hashed(Err(error)),
            }
        },
        ProviderJobKind::LocalWork(work) => ProviderJobOutcome::LocalWork(work()),
        ProviderJobKind::Upload(request) => {
            let begun = context.provider.begin_upload(request);
            // The other uploads into the folder wait for this no longer.
            match context.folder_on_its_way.take() {
                Some(look) if begun.is_ok() => look.has_the_folder(context.clock.now()),
                look => drop(look),
            }
            match begun {
                Ok(session) => run_transfer(
                    &context,
                    gates,
                    generation,
                    session,
                    TransferDirection::Upload,
                    None,
                ),
                Err(error) => ProviderJobOutcome::TransferFailed {
                    error,
                    phase: TransferPhase::Begin,
                },
            }
        }
        ProviderJobKind::Download {
            request,
            local_root,
            make_folder,
            size,
            displaced,
            cloud_root_if_missing,
        } => {
            let claim = match &context.device_room {
                Some(room) => room
                    .claim_with_the_trash(&context.profile_id, &request.destination, size)
                    .map(Some),
                None => Ok(None),
            };
            match claim {
                Err(no_room) => ProviderJobOutcome::NoRoom(no_room),
                // To make room can take long: it empties days of the trash.
                Ok(_) if rules_are_unknown() => ProviderJobOutcome::RulesNotKnown,
                Ok(claim) => match no_link_above(local_root.as_deref(), &request.destination)
                    .and_then(|()| {
                        make_folder.map_or(Ok(()), |top| {
                            make_folder_of(
                                &request.destination,
                                &top,
                                &mut folders_made_for_nothing,
                            )
                        })
                    })
                    .and_then(|()| {
                        context
                            .provider
                            .begin_download(request)
                            .map_err(|error| (error, TransferPhase::Begin))
                    }) {
                    Ok(session) => {
                        folders_made_for_nothing.clear();
                        let session: Box<dyn TransferSession> = match claim {
                            Some(claim) => {
                                Box::new(crate::device_room::ClaimedSession::new(session, claim))
                            }
                            None => session,
                        };
                        with_displaced_hash(
                            run_transfer(
                                &context,
                                gates,
                                generation,
                                session,
                                TransferDirection::Download,
                                None,
                            ),
                            displaced,
                            &may_hash,
                        )
                    }
                    Err((error, phase)) => match cloud_root_if_missing {
                        Some(cloud_root)
                            if error.kind == vapor_shared::ProviderErrorKind::NotFound =>
                        {
                            ProviderJobOutcome::DownloadSourceMissing {
                                cloud_root_identity: context.root_identity.read_after(
                                    context.provider.as_ref(),
                                    &cloud_root,
                                    std::time::Instant::now(),
                                ),
                            }
                        }
                        _ => ProviderJobOutcome::TransferFailed { error, phase },
                    },
                },
            }
        }
        ProviderJobKind::ResumeTransfer {
            session,
            direction,
            displaced,
        } => with_displaced_hash(
            run_transfer(&context, gates, generation, session, direction, None),
            displaced,
            &may_hash,
        ),
        ProviderJobKind::DisplacedRead { outcome, check } => with_displaced_hash(
            ProviderJobOutcome::TransferCompleted {
                outcome,
                displaced: Default::default(),
            },
            Some(check),
            &may_hash,
        ),
        ProviderJobKind::OwedTransfer(session) => run_transfer(
            &context,
            gates,
            generation,
            session,
            TransferDirection::Upload,
            Some(TransferDirection::Download),
        ),
    };
    drop(compared_deletion);
    CompletedJob {
        intent_id,
        outcome,
        folders_made_for_nothing,
        generation,
    }
}

/// Refuses a download whose folder is behind a link. The download was
/// checked before it came to this worker, and the claim of its room can
/// take long: a link made since then would take the folders and the
/// staged file out of the sync root. The refusal is a failure to begin,
/// as for a folder that left.
fn no_link_above(
    local_root: Option<&Path>,
    destination: &Path,
) -> Result<(), (ProviderError, TransferPhase)> {
    let Some(local_root) = local_root else {
        return Ok(());
    };
    let refused = match vapor_shared::paths::link_above(local_root, destination) {
        Ok(None) => return Ok(()),
        Ok(Some(link)) => format!("a link took the name {} on this device", link.display()),
        Err(error) => format!(
            "cannot tell whether a link is on the way to {}: {error}",
            destination.display()
        ),
    };
    Err((ProviderError::transient(refused), TransferPhase::Begin))
}

/// Makes the folder of `destination`, from `top` down, and none above
/// `top`: that one was there a moment ago, and can have another name on
/// this device by now. A failure says so with [`TransferPhase::Begin`].
/// Each folder that was not there goes to `made`, also when one below
/// it cannot be made.
fn make_folder_of(
    destination: &Path,
    top: &Path,
    made: &mut Vec<PathBuf>,
) -> Result<(), (ProviderError, TransferPhase)> {
    let mut folders: Vec<&Path> = destination
        .ancestors()
        .skip(1)
        .take_while(|folder| folder.starts_with(top))
        .collect();
    folders.reverse();
    for folder in folders {
        match std::fs::create_dir(folder) {
            Ok(()) => made.push(folder.to_path_buf()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                let phase = match error.kind() {
                    std::io::ErrorKind::NotFound => TransferPhase::Begin,
                    _ => TransferPhase::Folder,
                };
                return Err((
                    ProviderError::download_write("make the folder of", destination, &error),
                    phase,
                ));
            }
        }
    }
    Ok(())
}

/// Reads the local file a completed download displaces, so the apply
/// on the tick thread compares bytes it never reads. A read that the
/// throttle does not allow holds the landing instead: an apply with no
/// read would keep both copies of a file that was only touched, or
/// count a mirror revert for it.
fn with_displaced_hash(
    outcome: ProviderJobOutcome,
    check: Option<crate::local_hash::DisplacedFileCheck>,
    may_hash: &dyn Fn() -> bool,
) -> ProviderJobOutcome {
    match (outcome, check) {
        (ProviderJobOutcome::TransferCompleted { outcome, .. }, Some(check)) => {
            let read = check.run(outcome.bytes_total, may_hash);
            let read = read.and_then(|hash| {
                Ok(crate::local_hash::DisplacedRead {
                    hash,
                    copy: check.copy_of(&outcome, may_hash)?,
                    is_packed_here: check.is_packed_here(),
                    lacks_its_commit: check.lacks_its_commit(),
                    met: check.meets(&outcome.content_hash, may_hash)?,
                })
            });
            match read {
                Ok(displaced) => ProviderJobOutcome::TransferCompleted { outcome, displaced },
                Err(crate::local_hash::HashingOnHold) => {
                    ProviderJobOutcome::LandingHeld { outcome, check }
                }
            }
        }
        (outcome, _) => outcome,
    }
}

impl ProviderJobOutcome {
    /// Whether the outcome of a request is known: the cloud made it, refused it, or
    /// took it back, or the ignore rules stopped it before it went out. After any
    /// other answer the cloud can have made it before the step that failed, or make it
    /// later. An answer of a job that sent nothing can be among them. An upload that
    /// waits between two parts is out still, and its next job brings the outcome.
    pub(crate) fn tells_what_a_request_did(&self) -> bool {
        use vapor_shared::ProviderErrorKind::{
            FolderGone, NameTaken, NotFound, Permanent, PreconditionFailed,
        };
        match self {
            Self::Move(Ok(()))
            | Self::RemoteDelete(Ok(_))
            | Self::TransferCompleted { .. }
            | Self::TransferHeld { .. }
            | Self::RulesNotKnown => true,
            Self::Move(Err(error)) => matches!(
                error.kind,
                FolderGone | NameTaken | NotFound | PreconditionFailed | Permanent
            ),
            _ => false,
        }
    }

    /// The outcome for a caller that does the same after each refusal of a
    /// move.
    pub(crate) fn with_each_refusal_of_a_move_alike(self) -> Self {
        match self {
            Self::MoveNameIsThere { error } => Self::Move(Err(error)),
            other => other,
        }
    }
}

/// What a move job did.
enum MoveDone {
    /// The cloud made the move now.
    Now,
    /// The cloud had made it before.
    Earlier { op_id: Option<String> },
    /// The object is at the old name, and the new name is taken.
    NameIsThere(ProviderError),
    /// Nothing moved: the engine puts this id on record first.
    NotYet { id: String },
}

/// Whether the move of the folder that `source` names by its files waits for a record of
/// its id. A cloud folder on a disk of this device makes no move late.
fn waits_for_a_record(provider: &dyn Provider, source: &MoveSource) -> bool {
    matches!(source, MoveSource::Files { id_first: true, .. })
        && !provider.capabilities().cloud_on_device
}

/// The id of the folder at `from`, when its move waits for a record of it.
fn id_that_goes_on_record_first(
    provider: &dyn Provider,
    from: &RemotePath,
    source: &MoveSource,
) -> Result<Option<String>, ProviderError> {
    if !waits_for_a_record(provider, source) {
        return Ok(None);
    }
    Ok(source_at(provider, from, source)?.and_then(|folder| folder.id))
}

/// Refuses a move whose pair rests on a file that has the size and the time of
/// its row and another content. The object at the old name is the one of
/// another file then, and an upload to the new name would replace it. The same
/// holds when each file changed since: nothing is left that shows the pair.
/// The cloud is asked first, so a try with no network reads no file.
fn the_files_of_the_pair_are_the_synced_ones(
    context: &JobContext,
    from: &RemotePath,
    rests_on: Option<&[crate::local_hash::FileOfAPair]>,
    may_hash: &dyn Fn() -> bool,
) -> Result<(), ProviderError> {
    let Some(files) = rests_on else {
        return Ok(());
    };
    let refused = |why: &str| Err(ProviderError::precondition_failed(why.to_string()));
    if files.is_empty() {
        return refused("the files under the new name are not as the index has them");
    }
    context.provider.stat(from)?;
    let algorithm = context.provider.content_hash_algorithm();
    for file in files {
        match file.is_the_synced_one(algorithm, may_hash) {
            None => return Err(ProviderError::transient("hashing is on hold")),
            Some(true) => {}
            Some(false) => {
                return refused(
                    "a file under the new name has the size and the time of the synced one and another content",
                );
            }
        }
    }
    Ok(())
}

/// Moves the object at `from` to `to`. A folder that is not at `from`
/// any more, and that the cloud holds at `to` with the id that the
/// index holds, was moved before: by a daemon that stopped before it
/// stored the answer, or by another device. Nothing is moved then.
/// Only an id says so: a file at `to` can hold other content, and a
/// folder with no id can be another folder.
///
/// The look and the move are two requests, and another device can put a new
/// object at `from` between them. So the request names the object that the look
/// found. A look that found nothing ends the move: nobody compared what
/// is at `from` after it.
fn move_unless_made(
    provider: &dyn Provider,
    from: &RemotePath,
    to: &RemotePath,
    op_id: &str,
    source: &MoveSource,
    folder_known: Option<&RemotePath>,
) -> Result<MoveDone, ProviderError> {
    let Some(found) = source_at(provider, from, source)? else {
        if let MoveSource::Id(id) = source
            && let Some(found) = provider.stat(to)?
            && found.kind == vapor_providers::RemoteEntryKind::Directory
            && found.id.as_deref() == Some(id.as_str())
        {
            return Ok(MoveDone::Earlier { op_id: found.op_id });
        }
        return Err(ProviderError::not_found(format!(
            "move source {from} does not exist"
        )));
    };
    // The folder can be back since a first look that did not find it.
    if waits_for_a_record(provider, source)
        && let Some(id) = &found.id
    {
        return Ok(MoveDone::NotYet { id: id.clone() });
    }
    match provider.move_object(from, to, op_id, folder_known, Some(&found)) {
        Ok(()) => Ok(MoveDone::Now),
        Err(error) if error.kind == vapor_shared::ProviderErrorKind::PreconditionFailed => {
            Ok(MoveDone::NameIsThere(error))
        }
        Err(error) => Err(error),
    }
}

/// The object at `from`, with a refusal for a move when it is not the one
/// that the index holds.
fn source_at(
    provider: &dyn Provider,
    from: &RemotePath,
    source: &MoveSource,
) -> Result<Option<vapor_providers::RemoteEntry>, ProviderError> {
    let Some(found) = provider.stat(from)? else {
        return Ok(None);
    };
    let refused = |why: &str| Err(ProviderError::precondition_failed(why.to_string()));
    match source {
        MoveSource::Id(id) if found.id.as_deref() == Some(id.as_str()) => Ok(Some(found)),
        MoveSource::Id(_) => {
            refused("the cloud object at the old path is another one than the index holds")
        }
        MoveSource::NoId if found.id.is_none() => Ok(Some(found)),
        MoveSource::NoId => refused("the index holds no id to compare the cloud object with"),
        MoveSource::Files { files, .. } => {
            for (path, mark) in files {
                let file = provider.stat(path)?;
                if !file.is_some_and(|file| mark.is_of(&file)) {
                    return refused(
                        "the cloud folder at the old path does not hold the files that the index holds",
                    );
                }
            }
            Ok(Some(found))
        }
        MoveSource::File(Some(mark)) if mark.is_of(&found) => Ok(Some(found)),
        MoveSource::File(_) => {
            refused("the cloud file at the old path can be another one than the index holds")
        }
    }
}

fn run_probe(
    context: &JobContext,
    request: ProbeRequest,
    may_hash: &dyn Fn() -> bool,
    is_wanted: &dyn Fn() -> bool,
) -> ProbeResult {
    let mut found_hidden = false;
    let mut is_shadowed = false;
    let mut moved_to = None;
    let mut stat = request.want_stat.then(|| {
        for folder in &request.makes_folders {
            context.provider.make_folder(folder)?;
        }
        if request.hidden == HiddenObject::Unasked {
            return context.provider.stat(&request.remote_path);
        }
        let known = request.known.as_deref();
        match (context.provider).look_for_removal(&request.remote_path, known)? {
            vapor_providers::RemovalLook::Present(entry) => Ok(Some(entry)),
            vapor_providers::RemovalLook::Absent => Ok(None),
            vapor_providers::RemovalLook::Moved(to) => {
                moved_to = Some(to);
                Ok(None)
            }
            vapor_providers::RemovalLook::Shadowed => {
                is_shadowed = true;
                Err(ProviderError::transient(
                    "another object has the path of this one",
                ))
            }
            vapor_providers::RemovalLook::Hidden(entry) => {
                found_hidden = true;
                if request.hidden == HiddenObject::Report {
                    crate::logging::debug(
                        "The cloud hides an object that no one removed; this profile does not \
                         write the cloud, so the object stays hidden and counts as there",
                        &[("remote_path", request.remote_path.as_str().to_string())],
                    );
                    return Ok(Some(entry));
                }
                let entry = context.provider.restore_hidden(&request.remote_path)?;
                crate::logging::info(
                    "Brought back a cloud object that no one removed: the cloud hid it, and \
                     every folder above it is there",
                    &[("remote_path", request.remote_path.as_str().to_string())],
                );
                Ok(Some(entry))
            }
        }
    });
    // Another object has the path. The one that had it can be alive with no path of its own.
    // For a download that is another file. For a removal of a file it is a folder.
    let of_a_download = request.hidden == HiddenObject::Unasked;
    if let (Some(known), Some(Ok(Some(entry)))) = (&request.known, &stat)
        && of_a_download == (entry.kind == vapor_providers::RemoteEntryKind::File)
        && entry.id.as_ref().is_some_and(|id| id != known)
    {
        match context.provider.is_shadowed(known) {
            Ok(shadowed) => is_shadowed = shadowed,
            Err(error) => stat = Some(Err(error)),
        }
    }
    let mut folder_gone = false;
    if let (Some(folder), Some(Ok(None))) = (&request.folder_if_absent, &stat) {
        // The same kind of look as the one at the object: what a stat
        // answers about a folder can be older than that look.
        let found = if request.hidden == HiddenObject::Unasked {
            context.provider.stat(folder).map(|found| found.is_some())
        } else {
            context
                .provider
                .look_for_removal(folder, None)
                .map(|look| matches!(look, vapor_providers::RemovalLook::Present(_)))
        };
        match found {
            Ok(there) => folder_gone = !there,
            // With no word about the folder, "no object" is not known
            // to be a removal.
            Err(error) => stat = Some(Err(error)),
        }
    }
    let stat_done = std::time::Instant::now();
    // The hash belongs to the object that the stat found. Read after a stat that failed, or
    // that found nothing, it would be the word of another look, about any object.
    let found = match &stat {
        Some(Ok(Some(entry))) => Some(entry),
        _ => None,
    };
    let content_hash = found.and_then(|entry| {
        let is_wanted = match &request.hash {
            ProbeHash::Never => false,
            ProbeHash::Always => match &entry.content_hash {
                Some(hash) => return Some(Ok(hash.clone())),
                // A folder has none, and the kind says enough of it.
                None => entry.kind == vapor_providers::RemoteEntryKind::File,
            },
            ProbeHash::IfDivergedFrom { index_op_id } => {
                entry.op_id.as_deref() != Some(index_op_id.as_str()) && entry.content_hash.is_none()
            }
            ProbeHash::IfMirrorDivergedFrom { index_op_id } => {
                entry.op_id.as_deref().unwrap_or("") != index_op_id && entry.content_hash.is_none()
            }
        };
        is_wanted.then(|| context.provider.content_hash(&request.remote_path))
    });
    let own_object = request.own_object.as_ref().and_then(|own| {
        let there = stat.as_ref()?.as_ref().ok()?.as_ref()?;
        let hash = (there.content_hash.as_ref())
            .or_else(|| content_hash.as_ref().and_then(|read| read.as_ref().ok()))?;
        let looks_like_it = there.id.is_some() && there.id != own.id && own.texts.contains(hash);
        looks_like_it.then(|| match own.id.as_deref() {
            Some(id) => context.provider.has_object(id),
            None => Ok(true),
        })
    });
    let also_stat = request
        .stat_also
        .as_ref()
        .map(|path| context.provider.stat(path));
    let subtree = match (&stat, &request.subtree) {
        (Some(Ok(Some(entry))), Some(look))
            if entry.kind == vapor_providers::RemoteEntryKind::Directory =>
        {
            Some(list_subtree(
                context.provider.as_ref(),
                &request.remote_path,
                look,
                is_wanted,
            ))
        }
        _ => None,
    };
    // A folder under the name is "no object" too for a caller that
    // asks about a file it synced: the file is gone, and a folder has
    // its name.
    let file_is_gone = matches!(&stat, Some(Ok(None)))
        || (request.local_hashes_if_absent.is_some()
            && matches!(&stat, Some(Ok(Some(entry)))
                if entry.kind == vapor_providers::RemoteEntryKind::Directory));
    // A file at the path is asked about too: a mirror removes a folder
    // of this device that a file of the cloud took the name of.
    let found_a_file = matches!(&stat, Some(Ok(Some(entry)))
        if entry.kind == vapor_providers::RemoteEntryKind::File);
    let local_hashes = match (
        &request.local_hashes_if_absent,
        &request.local_hashes_if_a_file,
    ) {
        (Some(check), _) if file_is_gone => check.run(may_hash),
        (_, Some(check)) if found_a_file => check.run(may_hash),
        _ => crate::local_hash::LocalHashes::default(),
    };
    // After the stat: a root swapped between the two calls is caught,
    // which the other order would miss.
    let cloud_root_identity = match &request.cloud_root_identity_of {
        Some(cloud_root) if stat.is_none() || file_is_gone || found_a_file => Some(
            context
                .root_identity
                .read_after(context.provider.as_ref(), cloud_root, stat_done),
        ),
        _ => None,
    };
    ProbeResult {
        stat,
        found_hidden,
        is_shadowed,
        moved_to,
        content_hash,
        also_stat,
        subtree,
        local_hashes,
        cloud_root_identity,
        folder_gone,
        own_object,
    }
}

/// Lists what is under `root` ([`SubtreeListing`]), stopping at
/// [`SUBTREE_LISTING_CAP`] entries. A walk that is not wanted any more
/// ends before the next folder with an error, which nobody reads.
pub(crate) fn list_subtree(
    provider: &dyn vapor_providers::Provider,
    root: &RemotePath,
    look: &SubtreeLook,
    is_wanted: &dyn Fn() -> bool,
) -> Result<SubtreeListing, ProviderError> {
    let waits_left = std::cell::Cell::new(LONGEST_WAITS_OF_A_LOOK);
    let wait = |delay| wait_in_a_look(delay, is_wanted);
    list_subtree_with(root, look, |directory| {
        list_one_folder(is_wanted, &wait, &waits_left, || {
            let (listing, left_out) = provider.enumerate_with_left_out(directory)?;
            Ok(FolderListed {
                entries: listing.entries,
                holds_what_is_left_out: left_out.directory || !left_out.names.is_empty(),
            })
        })
    })
}

/// How many times a look asks for one folder, while the cloud answers with
/// an error that goes away by itself. A look can be thousands of requests,
/// and one failed request would throw all of them away.
const TRIES_FOR_A_FOLDER: u32 = 4;
/// The wait before the second of these tries. Each further one is two times
/// as long, and as long as the cloud asks for at least.
const FIRST_WAIT_FOR_A_FOLDER: Duration = Duration::from_secs(1);
/// The longest wait inside a look, which keeps a worker. When the cloud asks
/// for more, the look fails, and the queue waits.
const LONGEST_WAIT_FOR_A_FOLDER: Duration = Duration::from_secs(30);
/// The longest time that one look waits in all, without the time of its
/// requests. The look keeps a place of the planner, which other work waits
/// for.
const LONGEST_WAITS_OF_A_LOOK: Duration = Duration::from_secs(120);

fn list_one_folder(
    is_wanted: &dyn Fn() -> bool,
    wait: &dyn Fn(Duration),
    waits_left: &std::cell::Cell<Duration>,
    mut enumerate: impl FnMut() -> Result<FolderListed, ProviderError>,
) -> Result<FolderListed, ProviderError> {
    let mut tries = 0;
    let mut delay = FIRST_WAIT_FOR_A_FOLDER;
    loop {
        if !is_wanted() {
            return Err(ProviderError::transient(
                "the look at the folder was stopped",
            ));
        }
        let error = match enumerate() {
            Ok(listed) => return Ok(listed),
            Err(error) => error,
        };
        tries += 1;
        let asked_for = match error.kind {
            vapor_shared::ProviderErrorKind::RateLimited { retry_after } => retry_after,
            _ => None,
        };
        let next = delay.max(asked_for.unwrap_or_default());
        let longest = LONGEST_WAIT_FOR_A_FOLDER.min(waits_left.get());
        if tries == TRIES_FOR_A_FOLDER || !error.passes() || next > longest {
            return Err(error);
        }
        wait(next);
        waits_left.set(waits_left.get() - next);
        delay *= 2;
    }
}

/// Waits for `delay` on a worker, and no longer than the look is wanted. A
/// test does not wait.
fn wait_in_a_look(delay: Duration, is_wanted: &dyn Fn() -> bool) {
    if cfg!(test) {
        return;
    }
    let end = std::time::Instant::now() + delay;
    loop {
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() || !is_wanted() {
            return;
        }
        std::thread::sleep(left.min(Duration::from_millis(250)));
    }
}

/// What the cloud answered for one folder of the walk.
struct FolderListed {
    entries: Vec<RemoteEntry>,
    /// The provider leaves the folder, or a name in it, out of sync.
    holds_what_is_left_out: bool,
}

/// The walk of [`list_subtree`] over any listing of one directory.
///
/// The walk is one call for each folder, and other work renames and
/// removes entries between the calls. A folder below `root` that is
/// gone at its turn means the walk saw a tree that no longer is: the
/// folder may have left, or it may be under another name with its
/// files in it. Nothing follows from such a pass, least of all that
/// `root` is empty, so the walk starts again. Only a `root` that is
/// gone itself is `NotFound`, which the caller reads as "the folder
/// is absent".
fn list_subtree_with(
    root: &RemotePath,
    look: &SubtreeLook,
    mut enumerate: impl FnMut(&RemotePath) -> Result<FolderListed, ProviderError>,
) -> Result<SubtreeListing, ProviderError> {
    let rules = match look {
        SubtreeLook::All => None,
        SubtreeLook::NotHidden(rules) => Some(rules),
    };
    // Read before the first question to the rules: new ones are in force
    // before their number is, so a walk that met them has an old number.
    let number = rules.map(|rules| rules.filter.rules_generation());
    for _ in 0..SUBTREE_LISTING_PASSES {
        if rules.map(|rules| rules.filter.rules_generation()) != number {
            break;
        }
        if let Some((entries, whole, holds_hidden)) =
            list_subtree_pass(root, rules, number, &mut enumerate)?
        {
            return Ok(SubtreeListing::Settled {
                entries,
                whole,
                holds_hidden,
                rules: number,
            });
        }
    }
    Ok(SubtreeListing::Unsettled)
}

/// A folder on the way from the top of a walk to the folder that is read.
struct OpenFolder {
    /// `None` for the folder at the top.
    entry: Option<RemoteEntry>,
    /// The folders in it that the walk did not open yet, the next one last.
    unopened: Vec<RemoteEntry>,
    /// Something in it stays in the cloud.
    stays: bool,
    /// For a folder that a rule hides, and each folder in it: how many
    /// entries the list had before the walk opened the highest one.
    hidden_since: Option<usize>,
}

/// One pass of the walk: the entries, whether they are all, and whether a
/// hidden file is in the folder. `None` when a folder below `root` was gone
/// at its turn, or when other rules than the ones with `number` came.
///
/// The walk goes into the depth and names a folder when it saw all that is
/// in it. A folder that a cap cut off is not named: nobody knows what is in
/// it, and a removal that finds only what stays would come back without
/// end. What a rule hides takes no place in the list. The first file in a
/// hidden folder ends the look at that folder: the file stays, so the folder
/// does, and nothing else in it counts. Only when more empty folders than
/// the cap come before that file are these named: they go, and the next
/// round goes on behind them.
///
/// It holds the list, the answer for one folder, and the names of the
/// folders beside the way that it did not open yet.
fn list_subtree_pass(
    root: &RemotePath,
    rules: Option<&HiddenFrom>,
    number: Option<u64>,
    enumerate: &mut impl FnMut(&RemotePath) -> Result<FolderListed, ProviderError>,
) -> Result<Option<(Vec<RemoteEntry>, bool, bool)>, ProviderError> {
    let hides = |path: &RemotePath, is_folder: bool| {
        rules.is_some_and(|rules| rules.hides(root, path, is_folder))
    };
    let mut listed = Vec::new();
    let (mut whole, mut holds_hidden) = (true, false);
    let mut way: Vec<OpenFolder> = Vec::new();
    let mut next = Some(None);
    while let Some(entry) = next.take() {
        let entry: Option<RemoteEntry> = entry;
        if rules.map(|rules| rules.filter.rules_generation()) != number {
            // Nobody uses a list by these rules.
            return Ok(None);
        }
        let path = entry.as_ref().map_or(root, |entry| &entry.path);
        let answer = match enumerate(path) {
            Ok(answer) => answer,
            Err(error)
                if error.kind == vapor_shared::ProviderErrorKind::NotFound && entry.is_some() =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let hidden_since = match way.last() {
            Some(above) if above.hidden_since.is_some() => above.hidden_since,
            _ => hides(path, true).then_some(listed.len()),
        };
        whole &= !answer.holds_what_is_left_out;
        let mut folder = OpenFolder {
            entry,
            unopened: Vec::new(),
            stays: answer.holds_what_is_left_out,
            hidden_since,
        };
        let mut holds_a_hidden_file = false;
        for entry in answer.entries {
            if entry.kind == vapor_providers::RemoteEntryKind::Directory {
                folder.unopened.push(entry);
            } else if hidden_since.is_some() || hides(&entry.path, false) {
                holds_a_hidden_file = true;
            } else {
                listed.push(entry);
                if listed.len() >= listing_cap() {
                    return Ok(Some((listed, false, holds_hidden || holds_a_hidden_file)));
                }
            }
        }
        folder.unopened.reverse();
        folder.stays |= holds_a_hidden_file;
        holds_hidden |= holds_a_hidden_file;
        way.push(folder);
        if let (Some(since), true) = (hidden_since, holds_a_hidden_file) {
            listed.truncate(since);
            let highest = way.iter().position(|folder| folder.hidden_since.is_some());
            way.truncate(highest.unwrap_or_default());
            if let Some(above) = way.last_mut() {
                above.stays = true;
            }
        }
        // Each folder with nothing left to open is over.
        while let Some(mut folder) = way.pop() {
            if let Some(entry) = folder.unopened.pop() {
                way.push(folder);
                next = Some(Some(entry));
                break;
            }
            if folder.stays {
                if let Some(above) = way.last_mut() {
                    above.stays = true;
                }
            } else if let Some(entry) = folder.entry {
                listed.push(entry);
                if listed.len() >= listing_cap() {
                    return Ok(Some((listed, false, holds_hidden)));
                }
            }
        }
    }
    Ok(Some((listed, whole, holds_hidden)))
}

/// A transfer that waits for bandwidth resumes when the bucket holds
/// this share of one second of rate: four resumes a second at most.
const USEFUL_GRANTS_PER_SECOND: u64 = 4;

/// A step that moved far more than its grant leaves a debt, and at a low
/// rate its bucket is dry for minutes. The transfers ask again after this
/// time: the rate can be another one by then, or a probe is due.
const LONGEST_HOLD: Duration = Duration::from_secs(5);

/// Steps a transfer session until it completes, fails, is cancelled, or
/// must hold (gate closed / bandwidth dry). The byte budget of a step
/// is the session's own chunk size capped by the shared shaper, so one
/// step is always bounded and interruptible.
///
/// `also` is a second direction that the same bytes take, for a copy
/// inside the cloud: its gate must be open too, and its bucket grants
/// each step and pays for what the step moved.
fn run_transfer(
    context: &JobContext,
    gates: &TransferGates,
    generation: u64,
    session: Box<dyn TransferSession>,
    direction: TransferDirection,
    also: Option<TransferDirection>,
) -> ProviderJobOutcome {
    let outcome = step_transfer(context, gates, generation, session, direction, also);
    match outcome {
        ProviderJobOutcome::TransferHeld { .. } => {}
        // Its row stays until the outcome is stored, and has nothing left.
        ProviderJobOutcome::TransferCompleted { .. } => {
            gates.meter.stepped(context.intent_id, 0, Some(0));
        }
        _ => gates.meter.ended(context.intent_id),
    }
    outcome
}

fn step_transfer(
    context: &JobContext,
    gates: &TransferGates,
    generation: u64,
    mut session: Box<dyn TransferSession>,
    direction: TransferDirection,
    also: Option<TransferDirection>,
) -> ProviderJobOutcome {
    let mut zero_progress_steps: u32 = 0;
    // What the session said it had left when this job took it. A session
    // that moves more read a source that grew under it: its steps are
    // then sized for a payload that no longer is, and it may never end.
    let promised = session.remaining_bytes();
    let mut moved_in_job: u64 = 0;
    loop {
        if gates.generation.load(Ordering::SeqCst) != generation {
            session.abort();
            return ProviderJobOutcome::Cancelled;
        }
        let allowed = |direction: TransferDirection| match direction {
            TransferDirection::Upload => gates.allow_uploads.load(Ordering::Relaxed),
            TransferDirection::Download => gates.allow_downloads.load(Ordering::Relaxed),
        };
        if !allowed(direction) || also.is_some_and(|also| !allowed(also)) {
            return ProviderJobOutcome::TransferHeld {
                session,
                resume_after: None,
            };
        }
        // No more than the session can still move: a small file must
        // not empty the bucket for the others.
        let step_bytes = session.step_bytes();
        let step_bytes = session
            .remaining_bytes()
            .map_or(step_bytes, |left| left.min(step_bytes));
        let now = context.clock.now();
        // From time to time a step runs without the limiter: a short
        // probe, so the ceiling follows the link. A step of a copy also
        // uses the other half of the link, so its time reads neither
        // half: it probes nothing.
        let probe = match also {
            Some(_) => None,
            None => context.bandwidth.take_probe(direction, step_bytes, now),
        };
        let probing = probe.is_some();
        // A step with no limiter on it reads the link.
        let mut unlimited = probing;
        let grant = if let Some((_, may_move)) = probe {
            Ok(may_move)
        } else {
            let mut shaper = context.bandwidth.shaper(direction);
            unlimited = shaper.rate().is_none();
            let useful = shaper
                .rate()
                .map(|rate| rate / USEFUL_GRANTS_PER_SECOND)
                .unwrap_or(step_bytes);
            shaper.grant_or_wait(step_bytes, useful, now)
        };
        let grant = match grant {
            Ok(grant) => grant,
            // Bucket dry: hold at the checkpoint until a useful grant
            // has refilled.
            Err(wait) => {
                let wait = wait.min(LONGEST_HOLD);
                context.bandwidth.record_wait(direction, wait, now);
                return ProviderJobOutcome::TransferHeld {
                    session,
                    resume_after: Some(wait),
                };
            }
        };
        // The bucket of the second direction grants the step too, and
        // the copy waits for it as for the first.
        let also = match also {
            Some(also) => {
                let mut shaper = context.bandwidth.shaper(also);
                let useful = shaper
                    .rate()
                    .map(|rate| rate / USEFUL_GRANTS_PER_SECOND)
                    .unwrap_or(grant);
                match shaper.grant_or_wait(grant, useful, now) {
                    Ok(also_grant) => Some((also, also_grant)),
                    Err(wait) => {
                        drop(shaper);
                        let wait = wait.min(LONGEST_HOLD);
                        if !probing {
                            refund(context, direction, grant);
                        }
                        context.bandwidth.record_wait(also, wait, now);
                        return ProviderJobOutcome::TransferHeld {
                            session,
                            resume_after: Some(wait),
                        };
                    }
                }
            }
            None => None,
        };
        // A step of a copy also reads the other half of the link: its
        // time says no more than a lower bound of this one.
        if also.is_some() {
            unlimited = false;
        }
        // A step asks for no more than both buckets granted.
        let step_grant = also.map_or(grant, |(_, also_grant)| also_grant.min(grant));
        // What a step that ends the transfer moved: the session knows
        // only before the step. One that cannot say what is left does not
        // move the file yet: it reads the copy in the cloud that the file
        // replaces.
        let left_before = session.remaining_bytes();
        let counts_together = |bytes: u64, done: Instant| {
            if let Some((Probe::Together, _)) = probe {
                context
                    .bandwidth
                    .record_together(direction, bytes, now, done);
            }
        };
        // What the bucket still pays for. A probe that moved too little to
        // measure the link, or read something else, was none: it pays for
        // all, and the next step can have it.
        let owed = |bytes: u64| {
            let was_none = matches!(probe, Some((Probe::Alone, _)))
                && (left_before.is_none() || bytes < LINK_CAPACITY_SAMPLE_MIN_BYTES);
            if was_none {
                let of_an_old_copy = left_before.map_or(bytes, |_| 0);
                context.bandwidth.give_back_probe(direction, of_an_old_copy);
                return bytes;
            }
            bytes.saturating_sub(grant)
        };
        match session.step(step_grant) {
            Ok(TransferStep::Progressed { bytes_transferred }) => {
                let done = context.clock.now();
                counts_together(bytes_transferred, done);
                context.bandwidth.record_step(
                    direction,
                    bytes_transferred,
                    done.saturating_duration_since(now),
                    done,
                    match probe {
                        _ if left_before.is_none() => StepReading::Nothing,
                        Some((Probe::Alone, _)) => StepReading::Probe,
                        _ if unlimited => StepReading::Link,
                        _ => StepReading::AtLeast,
                    },
                );
                // Return the slack: a step routinely spends less than its
                // grant (chunk alignment / short final chunk), and keeping
                // it would undershoot the configured rate. A probe took
                // nothing from the bucket.
                if !probing {
                    refund(context, direction, grant.saturating_sub(bytes_transferred));
                }
                // A session that cannot send less than a whole chunk moved
                // more than its grant: the bucket pays for those bytes too.
                charge(context, direction, owed(bytes_transferred));
                if let Some((also, also_grant)) = also {
                    refund(context, also, also_grant.saturating_sub(bytes_transferred));
                    charge(context, also, bytes_transferred.saturating_sub(also_grant));
                }
                moved_in_job = moved_in_job.saturating_add(bytes_transferred);
                let left = session.remaining_bytes();
                gates
                    .meter
                    .stepped(context.intent_id, bytes_transferred, left);
                if promised.is_some_and(|left| moved_in_job > left) {
                    session.abort();
                    return ProviderJobOutcome::TransferFailed {
                        error: ProviderError::new(
                            vapor_shared::ProviderErrorKind::SourceChanged,
                            format!(
                                "the transfer moved {moved_in_job} bytes of the {} it had left; \
                                 its source changed while it was read",
                                promised.unwrap_or(0)
                            ),
                        ),
                        phase: TransferPhase::Step,
                    };
                }
                if bytes_transferred == 0 {
                    zero_progress_steps += 1;
                    if zero_progress_steps
                        >= vapor_shared::constants::engine::MAX_ZERO_PROGRESS_TRANSFER_STEPS
                    {
                        session.abort();
                        return ProviderJobOutcome::TransferFailed {
                            error: ProviderError::transient(format!(
                                "transfer made no progress for {zero_progress_steps} consecutive steps"
                            )),
                            phase: TransferPhase::Step,
                        };
                    }
                } else {
                    zero_progress_steps = 0;
                }
            }
            Ok(TransferStep::Completed(outcome)) => {
                let done = context.clock.now();
                // What was left is what this step moved, at most the whole
                // object: a source that shrank during the transfer moved
                // less than was left.
                let moved = left_before.unwrap_or(0).min(outcome.bytes_total);
                charge(context, direction, owed(moved));
                if let Some((also, also_grant)) = also {
                    refund(context, also, also_grant.saturating_sub(moved));
                    charge(context, also, moved.saturating_sub(also_grant));
                }
                // The step that ends a transfer also finishes it at
                // the provider, and a provider that sends a small file
                // in one request sends it here: the time covers more
                // than these bytes.
                gates
                    .meter
                    .stepped(context.intent_id, left_before.unwrap_or(0), None);
                context.bandwidth.record_step(
                    direction,
                    moved,
                    done.saturating_duration_since(now),
                    done,
                    match probe {
                        Some((Probe::Alone, _)) => StepReading::ProbeAtLeast,
                        _ => StepReading::AtLeast,
                    },
                );
                counts_together(moved, done);
                return ProviderJobOutcome::TransferCompleted {
                    outcome,
                    displaced: Default::default(),
                };
            }
            Err(error) => {
                // A failed step moved zero bytes: refund the whole grant
                // so a retry storm cannot burn the shared bucket.
                if !probing {
                    refund(context, direction, grant);
                }
                if let Some((also, also_grant)) = also {
                    refund(context, also, also_grant);
                }
                session.abort();
                return ProviderJobOutcome::TransferFailed {
                    error,
                    phase: TransferPhase::Step,
                };
            }
        }
    }
}

fn refund(context: &JobContext, direction: TransferDirection, unused: u64) {
    if unused == 0 {
        return;
    }
    context.bandwidth.shaper(direction).refund(unused);
}

fn charge(context: &JobContext, direction: TransferDirection, extra: u64) {
    if extra == 0 {
        return;
    }
    context.bandwidth.shaper(direction).charge(extra);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock, ManualClock, SystemClock};
    use std::sync::atomic::AtomicUsize;

    /// "Not there" is an answer, also of the read of the hash: the object left between the
    /// two requests. So is "no hash, now or later".
    #[test]
    fn a_look_says_what_is_there_or_that_a_request_failed() {
        use vapor_shared::ProviderErrorKind::{self, NotFound, Permanent, Transient};
        #[derive(Debug, PartialEq)]
        enum Look {
            There,
            NotThere,
            Failed,
        }
        let error = |kind: ProviderErrorKind| ProviderError::new(kind, "an error");
        let object = |content_hash: Option<&str>| {
            Ok(Some(RemoteEntry {
                path: RemotePath::new("a.txt").expect("path"),
                kind: vapor_providers::RemoteEntryKind::File,
                size_bytes: 1,
                modified_at: std::time::SystemTime::UNIX_EPOCH,
                content_hash: content_hash.map(str::to_string),
                op_id: None,
                tag_is_of_a_move: false,
                id: None,
            }))
        };
        let fails = |kind| Some(Err(error(kind)));
        for (stat, content_hash, expected) in [
            (object(None), Some(Ok("hash".to_string())), Look::There),
            (object(None), None, Look::There),
            (Ok(None), fails(Transient), Look::NotThere),
            (Err(error(NotFound)), None, Look::NotThere),
            (Err(error(Transient)), None, Look::Failed),
            (Err(error(Permanent)), None, Look::Failed),
            (object(None), fails(Transient), Look::Failed),
            (object(None), fails(NotFound), Look::NotThere),
            (object(None), fails(Permanent), Look::There),
            (object(Some("hash")), fails(Transient), Look::There),
        ] {
            let case = format!("{stat:?}, {content_hash:?}");
            let probe = ProbeResult {
                stat: Some(stat),
                found_hidden: false,
                is_shadowed: false,
                moved_to: None,
                content_hash,
                also_stat: None,
                subtree: None,
                local_hashes: crate::local_hash::LocalHashes::default(),
                cloud_root_identity: None,
                folder_gone: false,
                own_object: None,
            };
            let look = match probe.look() {
                Ok(Some(_)) => Look::There,
                Ok(None) => Look::NotThere,
                Err(_) => Look::Failed,
            };
            assert_eq!(look, expected, "{case}");
        }
    }

    struct StubProvider {
        jobs_begun: AtomicUsize,
        delete_calls: AtomicUsize,
        upload_calls: AtomicUsize,
        panic_on_delete: bool,
        delete_gate: Option<DeleteGate>,
        is_away: bool,
    }

    /// A deletion that says when it runs, and that reports its record
    /// only when the test lets it go on.
    struct DeleteGate {
        runs: Mutex<Sender<()>>,
        goes_on: Mutex<Receiver<()>>,
        reported: AtomicBool,
    }

    impl StubProvider {
        fn new() -> Self {
            Self {
                jobs_begun: AtomicUsize::new(0),
                delete_calls: AtomicUsize::new(0),
                upload_calls: AtomicUsize::new(0),
                panic_on_delete: false,
                delete_gate: None,
                is_away: false,
            }
        }

        fn panicking() -> Self {
            Self {
                panic_on_delete: true,
                ..Self::new()
            }
        }
    }

    impl Provider for StubProvider {
        fn name(&self) -> &'static str {
            "stub"
        }
        fn a_job_begins(&self) {
            self.jobs_begun.fetch_add(1, Ordering::SeqCst);
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            vapor_providers::ProviderCapabilities::FILESYSTEM
        }
        fn ensure_cloud_root(&self, _dir: &str) -> Result<(), ProviderError> {
            Ok(())
        }
        fn take_cloud_root(
            &self,
            _dir: &str,
            _identity: Option<&str>,
        ) -> Result<Option<String>, ProviderError> {
            Ok(None)
        }
        fn enumerate(&self, _dir: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
            Ok(Vec::new())
        }
        fn stat(&self, _path: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
            match self.is_away {
                true => Err(ProviderError::transient("the cloud did not answer")),
                false => Ok(None),
            }
        }
        fn content_hash(&self, _path: &RemotePath) -> Result<String, ProviderError> {
            Ok("hash".to_string())
        }
        fn begin_upload(
            &self,
            _request: UploadRequest,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            self.upload_calls.fetch_add(1, Ordering::SeqCst);
            Err(ProviderError::permanent("stub cannot upload"))
        }
        fn begin_download(
            &self,
            _request: DownloadRequest,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            Err(ProviderError::permanent("stub cannot download"))
        }
        fn delete(
            &self,
            _path: &RemotePath,
            _op_id: &str,
            _seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
            self.delete_calls.fetch_add(1, Ordering::SeqCst);
            assert!(!self.panic_on_delete, "simulated provider bug");
            if let Some(gate) = &self.delete_gate {
                let _ = gate.runs.lock().expect("runs").send(());
                let _ = gate.goes_on.lock().expect("goes on").recv();
                gate.reported.store(true, Ordering::SeqCst);
            }
            Ok(vapor_providers::DeleteOutcome::Removed)
        }
        fn poll_changes(
            &self,
            _cursor: Option<&str>,
            _max: usize,
        ) -> Result<vapor_providers::ChangesPoll, ProviderError> {
            Ok(vapor_providers::ChangesPoll::Page(
                vapor_providers::RemoteChangesPage {
                    changes: Vec::new(),
                    next_cursor: String::new(),
                    root_changed: false,
                    has_more: false,
                },
            ))
        }
    }

    /// Counts the identity reads a provider serves.
    struct CountingIdentity {
        reads: std::sync::atomic::AtomicUsize,
    }

    #[test]
    fn a_download_makes_its_folder_from_the_top_one_down_and_none_above_it() {
        let dir = tempfile::TempDir::new().expect("dir");
        let top = dir.path().join("docs/sub");
        let destination = top.join("deep/payload.tmp");

        // The folder above the top one left a moment ago: it can have
        // another name by now, and is not made again.
        let mut made = Vec::new();
        let (error, phase) =
            make_folder_of(&destination, &top, &mut made).expect_err("no folder above");
        assert!(made.is_empty());
        assert_eq!(phase, TransferPhase::Begin, "{error}");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Transient);
        assert!(!dir.path().join("docs").exists());

        // With it there, the folders are made, also when another
        // download made one of them.
        std::fs::create_dir_all(&top).expect("folders");
        make_folder_of(&destination, &top, &mut made).expect("made");
        make_folder_of(&destination, &top, &mut made).expect("there already");
        assert!(top.join("deep").is_dir());
        assert_eq!(made, [top.join("deep")], "only what was not there");

        // A file in the way is a failure of this device.
        std::fs::write(top.join("file"), b"x").expect("file");
        let below = top.join("file/deep/payload.tmp");
        let (error, _) =
            make_folder_of(&below, &top.join("file"), &mut made).expect_err("a file above");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Transient);
    }

    /// The folder of a download became a link after the last look of the
    /// tick thread: the worker makes no folder there and writes nothing.
    #[cfg(unix)]
    #[test]
    fn a_download_behind_a_link_makes_no_folder_and_writes_nothing() {
        for link_comes in [false, true] {
            let dir = tempfile::TempDir::new().expect("dir");
            let [root, outside, cloud] =
                ["root", "outside", "cloud"].map(|name| dir.path().join(name));
            for folder in [&root, &outside, &cloud.join("Docs/new")] {
                std::fs::create_dir_all(folder).expect("folder");
            }
            std::fs::write(cloud.join("Docs/new/a.txt"), b"from the cloud").expect("cloud file");
            let docs = root.join("Docs");
            if link_comes {
                std::os::unix::fs::symlink(&outside, &docs).expect("a link");
            } else {
                std::fs::create_dir(&docs).expect("the folder");
            }
            let provider: Arc<dyn Provider> =
                Arc::new(vapor_providers::FilesystemProvider::with_root(&cloud).expect("provider"));
            let mut pool = ProviderJobPool::inline();
            pool.dispatch(
                7,
                context(provider),
                ProviderJobKind::Download {
                    request: DownloadRequest {
                        remote_path: ["Docs", "new", "a.txt"]
                            .iter()
                            .fold(RemotePath::root(), |path, name| {
                                path.join(name).expect("path")
                            }),
                        destination: docs.join("new").join("staged"),
                    },
                    local_root: Some(root.clone()),
                    make_folder: Some(docs.join("new")),
                    size: None,
                    displaced: None,
                    cloud_root_if_missing: None,
                },
            );

            let completed = pool.harvest();
            assert_eq!(completed.len(), 1);
            if link_comes {
                assert!(matches!(
                    &completed[0].outcome,
                    ProviderJobOutcome::TransferFailed { error, phase: TransferPhase::Begin }
                        if error.kind == vapor_shared::ProviderErrorKind::Transient
                ));
                assert!(completed[0].folders_made_for_nothing.is_empty());
                let mut behind = std::fs::read_dir(&outside).expect("the folder outside");
                assert!(behind.next().is_none(), "nothing was made behind the link");
            } else {
                assert!(matches!(
                    completed[0].outcome,
                    ProviderJobOutcome::TransferCompleted { .. }
                ));
                assert!(docs.join("new").join("staged").is_file());
            }
        }
    }

    #[test]
    fn one_identity_read_serves_every_worker_whose_call_returned_before_it_started() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let root = temp.path().join("cloud");
        std::fs::create_dir_all(&root).expect("root");
        let provider = vapor_providers::FilesystemProvider::with_root(&root).expect("provider");
        let text = root.to_string_lossy().into_owned();
        provider.adopt_root(&text, "testdev").expect("adopt");
        let counted = CountingIdentity {
            reads: std::sync::atomic::AtomicUsize::new(0),
        };
        let reads = RootIdentityReads::default();
        let read = |not_before: std::time::Instant| {
            let before = reads
                .last
                .lock()
                .expect("lock")
                .as_ref()
                .map(|last| last.started);
            let answer = reads.read_after(&provider, &text, not_before);
            let after = reads
                .last
                .lock()
                .expect("lock")
                .as_ref()
                .map(|last| last.started);
            if before != after {
                counted.reads.fetch_add(1, Ordering::SeqCst);
            }
            answer
        };

        // Two workers learned "gone" before any read started: one read.
        let learned = std::time::Instant::now();
        let first = read(learned).expect("identity");
        let second = read(learned).expect("identity");
        assert_eq!(first, second);
        assert_eq!(counted.reads.load(Ordering::SeqCst), 1);

        // A worker that learned it after that read needs a newer one: a
        // root swapped in between must not be vouched for by the old
        // answer.
        read(std::time::Instant::now()).expect("identity");
        assert_eq!(counted.reads.load(Ordering::SeqCst), 2);
    }

    fn context(provider: Arc<dyn Provider>) -> JobContext {
        JobContext {
            intent_id: 0,
            provider,
            bandwidth: Arc::default(),
            clock: Arc::new(SystemClock),
            root_identity: Arc::default(),
            device_room: None,
            profile_id: String::new(),
            rules_are_unknown: Some(Box::new(|| false)),
            folder_on_its_way: None,
        }
    }

    #[test]
    fn uploads_wait_for_the_one_that_looks_for_their_folder() {
        let pool = ProviderJobPool::inline();
        let path = |path: &str| RemotePath::new(path).expect("path");
        let (one, other) = (path("docs/a.txt"), path("docs/b.txt"));
        let began = Instant::now();
        let at = |seconds: u64| began + Duration::from_secs(seconds);
        let waits = |seconds| pool.is_the_folder_on_its_way(&other, at(seconds));
        assert!(!waits(0));

        let hangs = pool.looks_for_the_folder_of(&one, at(0)).expect("a look");
        assert!(waits(0) && waits(4));
        assert!(pool.looks_for_the_folder_of(&other, at(4)).is_none());
        let elsewhere = path("docs/deep/c.txt");
        assert!(!pool.is_the_folder_on_its_way(&elsewhere, at(0)));

        // The look takes too long. One more upload looks, and the others wait for the two.
        assert!(!waits(5));
        let second = pool.looks_for_the_folder_of(&other, at(5)).expect("a look");
        assert!(waits(5) && waits(60));
        assert!(pool.looks_for_the_folder_of(&other, at(60)).is_none());
        drop(hangs);
        assert!(waits(6), "the end of the first look ends no other one");

        // A look that failed: the next upload looks.
        drop(second);
        assert!(!waits(6));
        let third = pool.looks_for_the_folder_of(&one, at(6)).expect("a look");
        assert!(waits(6));

        // A look that had the folder: nobody waits, also when the provider forgot it.
        third.has_the_folder(at(7));
        assert!(!waits(7));
        assert!(pool.looks_for_the_folder_of(&other, at(11)).is_none());
        assert!(!waits(11));
        assert!(pool.looks_for_the_folder_of(&other, at(12)).is_some());
    }

    /// Each try of a move whose pair rests on files reads them. With the cloud
    /// away a try reads none, or a large folder is read again and again.
    #[test]
    fn a_move_reads_no_file_of_its_pair_while_the_cloud_is_away() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("a.txt");
        std::fs::write(&path, b"synced").expect("file");
        let files = [crate::local_hash::FileOfAPair {
            path,
            content_hash: vapor_providers::filesystem::hash_hex_of_bytes(b"synced"),
        }];
        let from = RemotePath::root().join("a.txt").expect("path");
        for is_away in [false, true] {
            let context = context(Arc::new(StubProvider {
                is_away,
                ..StubProvider::new()
            }));
            let read = std::cell::Cell::new(false);
            let may_read = || {
                read.set(true);
                true
            };
            let compared =
                the_files_of_the_pair_are_the_synced_ones(&context, &from, Some(&files), &may_read);
            assert_eq!(compared.is_err(), is_away, "{compared:?}");
            assert_eq!(read.get(), !is_away);
        }
    }

    /// The worker is the last step before a change in the cloud, and
    /// before a download starts. With the ignore rules of the folder not
    /// known, none of them starts, whatever was asked before.
    #[test]
    fn no_job_starts_a_change_while_the_ignore_rules_are_not_known() {
        let temp = tempfile::TempDir::new().expect("temp");
        let (local, cloud) = (temp.path().join("local"), temp.path().join("cloud"));
        for root in [&local, &cloud] {
            std::fs::create_dir(root).expect("folder");
            std::fs::write(root.join("a.txt"), b"synced").expect("file");
        }
        std::fs::write(local.join("new.txt"), b"new here").expect("file");
        let names = |root: &Path| {
            let mut names: Vec<_> = std::fs::read_dir(root)
                .expect("list")
                .flatten()
                .map(|entry| entry.file_name())
                .collect();
            names.sort();
            names
        };
        let provider: Arc<dyn Provider> =
            Arc::new(vapor_providers::FilesystemProvider::with_root(&cloud).expect("provider"));
        let before = (names(&local), names(&cloud));
        let at = |name: &str| RemotePath::root().join(name).expect("path");
        let changes = [
            ProviderJobKind::Upload(UploadRequest {
                folder_known: None,
                local_source: local.join("new.txt"),
                planned_hash: vapor_providers::PlannedHash::new(
                    vapor_providers::filesystem::hash_hex_of_bytes(b"new here"),
                )
                .expect("a hash"),
                remote_path: at("new.txt"),
                op_id: "op-up".to_string(),
                precondition: vapor_providers::RemotePrecondition::None,
            }),
            ProviderJobKind::RemoteDelete {
                remote_path: at("a.txt"),
                op_id: "op-delete".to_string(),
                seen: None,
            },
            ProviderJobKind::Move {
                from: at("a.txt"),
                to: at("b.txt"),
                op_id: "op-move".to_string(),
                cloud_root_if_missing: None,
                source: MoveSource::NoId,
                folder_known: None,
                rests_on: None,
            },
            ProviderJobKind::Download {
                request: DownloadRequest {
                    remote_path: at("a.txt"),
                    destination: local.join("staged"),
                },
                local_root: Some(local.clone()),
                make_folder: None,
                size: None,
                displaced: None,
                cloud_root_if_missing: None,
            },
        ];
        for (number, change) in changes.into_iter().enumerate() {
            let mut pool = ProviderJobPool::inline();
            let context = JobContext {
                rules_are_unknown: Some(Box::new(|| true)),
                ..context(provider.clone())
            };
            pool.dispatch(7, context, change);
            let completed = pool.harvest();
            assert!(
                matches!(completed[0].outcome, ProviderJobOutcome::RulesNotKnown),
                "change {number}"
            );
            assert_eq!((names(&local), names(&cloud)), before, "change {number}");
        }
    }

    /// The rules become unknown while a download makes room on this
    /// device. It makes no folder and starts nothing.
    #[test]
    fn a_download_asks_for_the_ignore_rules_again_when_it_has_its_room() {
        let temp = tempfile::TempDir::new().expect("temp");
        let (local, cloud) = (temp.path().join("local"), temp.path().join("cloud"));
        for root in [&local, &cloud] {
            std::fs::create_dir(root).expect("folder");
        }
        std::fs::write(cloud.join("a.txt"), b"in the cloud").expect("file");
        let provider: Arc<dyn Provider> =
            Arc::new(vapor_providers::FilesystemProvider::with_root(&cloud).expect("provider"));
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let context = JobContext {
            rules_are_unknown: Some(Box::new(move || asked.fetch_add(1, Ordering::SeqCst) > 0)),
            ..context(provider)
        };
        let mut pool = ProviderJobPool::inline();
        pool.dispatch(
            7,
            context,
            ProviderJobKind::Download {
                request: DownloadRequest {
                    remote_path: RemotePath::root().join("a.txt").expect("path"),
                    destination: local.join("project/staged"),
                },
                local_root: Some(local.clone()),
                make_folder: Some(local.join("project")),
                size: None,
                displaced: None,
                cloud_root_if_missing: None,
            },
        );
        let completed = pool.harvest();
        assert!(matches!(
            completed[0].outcome,
            ProviderJobOutcome::RulesNotKnown
        ));
        assert!(!local.join("project").exists());
    }

    #[test]
    fn inline_pool_completes_jobs_at_dispatch() {
        let provider = Arc::new(StubProvider::new());
        let mut pool = ProviderJobPool::inline();
        pool.dispatch(
            7,
            context(provider.clone()),
            ProviderJobKind::RemoteDelete {
                remote_path: RemotePath::root().join("a.txt").expect("path"),
                op_id: "op".to_string(),
                seen: None,
            },
        );
        let completed = pool.harvest();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].intent_id, 7);
        assert!(matches!(
            completed[0].outcome,
            ProviderJobOutcome::RemoteDelete(Ok(vapor_providers::DeleteOutcome::Removed))
        ));
        assert_eq!(provider.jobs_begun.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_finished_download_reads_no_byte_of_the_file_it_replaces_while_hashing_is_on_hold() {
        let temp = tempfile::TempDir::new().expect("temp");
        let local = temp.path().join("doc.txt");
        std::fs::write(&local, b"touched").expect("local");
        let provider: Arc<dyn Provider> = Arc::new(StubProvider::new());
        // The inline pool runs a job on this thread, so the reads of the
        // worker are the reads counted here.
        let mut pool = ProviderJobPool::inline();
        let read_the_displaced_file = |pool: &mut ProviderJobPool, outcome, check| {
            let reads_before = crate::local_hash::content_reads_on_this_thread();
            pool.dispatch(
                7,
                context(provider.clone()),
                ProviderJobKind::DisplacedRead { outcome, check },
            );
            let mut completed = pool.harvest();
            assert_eq!(completed.len(), 1);
            let reads = crate::local_hash::content_reads_on_this_thread() - reads_before;
            (completed.remove(0).outcome, reads)
        };
        // The payload has the size of the local file: only its content
        // can say whether the download replaces other bytes.
        let finished = TransferOutcome {
            bytes_total: 7,
            content_hash: "the payload".to_string(),
            remote_modified_at: None,
            remote_id: None,
            folder_ids: Vec::new(),
            left_its_name: false,
        };
        let check = crate::local_hash::DisplacedFileCheck {
            local_root: None,
            local_path: local,
            index: None,
            algorithm: vapor_providers::HashAlgorithm::Sha256,
            git_ref: None,
            comes: None,
        };

        // The throttle stops hashing: the worker reads nothing and the
        // landing waits with what it needs.
        pool.update_gates(true, true, false);
        let (held, reads) = read_the_displaced_file(&mut pool, finished, check);
        assert_eq!(reads, 0, "no byte is read while hashing is on hold");
        let ProviderJobOutcome::LandingHeld { outcome, check } = held else {
            panic!("the landing waits for the read");
        };

        // Hashing is allowed again: one read, and the landing goes on.
        pool.update_gates(true, true, true);
        let (read, reads) = read_the_displaced_file(&mut pool, outcome, check);
        assert_eq!(reads, 1);
        let ProviderJobOutcome::TransferCompleted { displaced, .. } = read else {
            panic!("the landing goes on");
        };
        assert!(displaced.hash.is_some(), "the worker read the file");
    }

    #[test]
    fn the_stop_waits_for_a_compared_deletion_and_starts_no_new_one() {
        let (runs, deletion_runs) = channel();
        let (go_on, goes_on) = channel();
        let provider = Arc::new(StubProvider {
            delete_gate: Some(DeleteGate {
                runs: Mutex::new(runs),
                goes_on: Mutex::new(goes_on),
                reported: AtomicBool::new(false),
            }),
            ..StubProvider::new()
        });
        let waker = Arc::new(TickWaker::default());
        let mut pool = ProviderJobPool::threaded(2, Some(waker.clone()));
        let compared = || ProviderJobKind::RemoteDelete {
            remote_path: RemotePath::root().join("a.txt").expect("path"),
            op_id: "op".to_string(),
            seen: Some(Box::new(RemoteEntry {
                path: RemotePath::root().join("a.txt").expect("path"),
                kind: vapor_providers::RemoteEntryKind::File,
                size_bytes: 4,
                modified_at: std::time::SystemTime::UNIX_EPOCH,
                content_hash: Some("hash".to_string()),
                op_id: None,
                id: Some("id".to_string()),
                tag_is_of_a_move: false,
            })),
        };
        pool.dispatch(1, context(provider.clone()), compared());
        deletion_runs.recv().expect("the deletion runs");

        // The deletion reports its record after the stop began: the
        // stop waits for it, and a wait that ends first counts it.
        pool.stop_compared_deletions();
        assert_eq!(
            pool.wait_for_compared_deletions(Instant::now() + Duration::from_millis(50)),
            1
        );
        assert!(
            !provider
                .delete_gate
                .as_ref()
                .expect("gate")
                .reported
                .load(Ordering::SeqCst)
        );
        go_on.send(()).expect("the deletion waits");
        let still_running =
            pool.wait_for_compared_deletions(Instant::now() + Duration::from_secs(600));
        assert_eq!(still_running, 0);
        assert!(
            provider
                .delete_gate
                .as_ref()
                .expect("gate")
                .reported
                .load(Ordering::SeqCst),
            "the stop ended after the deletion"
        );

        // A compared deletion after the stop asks the provider nothing,
        // and waits for the next start.
        pool.dispatch(2, context(provider.clone()), compared());
        let mut harvested = Vec::new();
        for _ in 0..1_000 {
            harvested.extend(pool.harvest());
            if harvested.iter().any(|job| job.intent_id == 2) {
                break;
            }
            waker.wait_timeout(Duration::from_millis(50));
        }
        let stopped = harvested
            .iter()
            .find(|job| job.intent_id == 2)
            .expect("the second deletion ended");
        assert!(matches!(
            &stopped.outcome,
            ProviderJobOutcome::RemoteDelete(Err(error))
                if error.kind == vapor_shared::ProviderErrorKind::Transient
        ));
        assert_eq!(provider.delete_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn threaded_pool_runs_jobs_and_notifies_waker() {
        let provider = Arc::new(StubProvider::new());
        let waker = Arc::new(TickWaker::default());
        let mut pool = ProviderJobPool::threaded(2, Some(waker.clone()));
        pool.dispatch(
            1,
            context(provider.clone()),
            ProviderJobKind::RemoteDelete {
                remote_path: RemotePath::root().join("a.txt").expect("path"),
                op_id: "op".to_string(),
                seen: None,
            },
        );
        // The waker unblocks as soon as the worker finishes; harvest then
        // returns the outcome without any sleep-based polling.
        let mut harvested = Vec::new();
        for _ in 0..1_000 {
            waker.wait_timeout(Duration::from_millis(50));
            harvested = pool.harvest();
            if !harvested.is_empty() {
                break;
            }
        }
        assert_eq!(harvested.len(), 1);
        assert_eq!(provider.delete_calls.load(Ordering::SeqCst), 1);
        assert_eq!(pool.in_flight(), 0);
    }

    #[test]
    fn a_held_upload_reaches_a_worker_only_when_the_hold_ends() {
        let provider = Arc::new(StubProvider::new());
        let waker = Arc::new(TickWaker::default());
        let mut pool = ProviderJobPool::threaded(1, Some(waker.clone()));
        let harvest_one = |pool: &mut ProviderJobPool| {
            for _ in 0..1_000 {
                waker.wait_timeout(Duration::from_millis(50));
                let harvested = pool.harvest();
                if !harvested.is_empty() {
                    return harvested;
                }
            }
            Vec::new()
        };
        let path = RemotePath::root().join("a.txt").expect("path");
        pool.hold_recorded();
        pool.dispatch(
            1,
            context(provider.clone()),
            ProviderJobKind::Upload(UploadRequest {
                folder_known: None,
                local_source: std::path::PathBuf::from("a.txt"),
                planned_hash: vapor_providers::PlannedHash::new("00").expect("a hash"),
                remote_path: path.clone(),
                op_id: "op-up".to_string(),
                precondition: vapor_providers::RemotePrecondition::None,
            }),
        );
        // Only the upload waits: a deletion in the same hold runs, on
        // the one worker, and the upload has not reached it before.
        pool.dispatch(
            2,
            context(provider.clone()),
            ProviderJobKind::RemoteDelete {
                remote_path: path,
                op_id: "op-delete".to_string(),
                seen: None,
            },
        );
        let harvested = harvest_one(&mut pool);
        assert_eq!(
            harvested
                .iter()
                .map(|job| job.intent_id)
                .collect::<Vec<_>>(),
            vec![2]
        );
        assert_eq!(provider.upload_calls.load(Ordering::SeqCst), 0);

        pool.release_held();
        let harvested = harvest_one(&mut pool);
        assert_eq!(
            harvested
                .iter()
                .map(|job| job.intent_id)
                .collect::<Vec<_>>(),
            vec![1]
        );
        assert_eq!(provider.upload_calls.load(Ordering::SeqCst), 1);
        assert_eq!(pool.in_flight(), 0);
    }

    #[test]
    fn a_dropped_hold_sends_none_of_its_jobs() {
        let provider = Arc::new(StubProvider::new());
        let mut pool = ProviderJobPool::inline();
        pool.hold_recorded();
        pool.dispatch(
            1,
            context(provider.clone()),
            ProviderJobKind::Upload(UploadRequest {
                folder_known: None,
                local_source: std::path::PathBuf::from("a.txt"),
                planned_hash: vapor_providers::PlannedHash::new("00").expect("a hash"),
                remote_path: RemotePath::root().join("a.txt").expect("path"),
                op_id: "op-up".to_string(),
                precondition: vapor_providers::RemotePrecondition::None,
            }),
        );
        pool.dispatch_recorded(
            2,
            context(provider.clone()),
            ProviderJobKind::Move {
                from: RemotePath::root().join("old.txt").expect("path"),
                to: RemotePath::root().join("new.txt").expect("path"),
                op_id: "op-move".to_string(),
                cloud_root_if_missing: None,
                source: MoveSource::File(None),
                folder_known: None,
                rests_on: None,
            },
            request_out("op-move"),
        );
        assert!(pool.harvest().is_empty(), "both wait");
        pool.discard_held();
        // The hold of the next tick starts empty.
        pool.hold_recorded();
        pool.release_held();
        assert!(pool.harvest().is_empty());
        assert_eq!(pool.take_requests_with_no_outcome(), []);
        assert_eq!(provider.upload_calls.load(Ordering::SeqCst), 0);
    }

    fn request_out(op_id: &str) -> RequestOut {
        RequestOut {
            object: "id-1".to_string(),
            op_id: op_id.to_string(),
        }
    }

    /// Each request on record comes back one time when its job ended and nobody heard
    /// the outcome. An answer that says the outcome gives nothing back, unless the
    /// daemon gave the job up.
    #[test]
    fn a_request_comes_back_when_nobody_heard_its_outcome() {
        use vapor_shared::ProviderErrorKind::{Permanent, Transient};
        let temp = tempfile::TempDir::new().expect("temp");
        let there: Arc<dyn Provider> = Arc::new(
            vapor_providers::FilesystemProvider::with_root(temp.path()).expect("provider"),
        );
        for (what, gives_up, comes_back) in [
            ("removed", false, false),
            ("removed", true, true),
            ("panic", false, true),
            ("panic", true, true),
        ] {
            std::fs::write(temp.path().join("a.txt"), b"a").expect("file");
            let provider = match what {
                "panic" => Arc::new(StubProvider::panicking()) as Arc<dyn Provider>,
                _ => there.clone(),
            };
            let waker = Arc::new(TickWaker::default());
            let mut pool = ProviderJobPool::threaded(1, Some(waker.clone()));
            let removal = ProviderJobKind::RemoteDelete {
                remote_path: RemotePath::root().join("a.txt").expect("path"),
                op_id: "op".to_string(),
                seen: None,
            };
            // The job runs already when the daemon gives it up, right before it asks
            // the cloud.
            let (runs, goes_on) = (channel(), channel::<()>());
            let gate = Mutex::new(goes_on.1);
            let context = JobContext {
                rules_are_unknown: Some(Box::new(move || {
                    runs.0.send(()).expect("the test waits");
                    let _ = gate.lock().expect("gate").recv();
                    false
                })),
                ..context(provider)
            };
            pool.dispatch_recorded(7, context, removal, request_out("op"));
            runs.1.recv().expect("it runs");
            if gives_up {
                pool.abort_in_flight();
            }
            drop(goes_on.0);
            let mut ended = 0;
            for _ in 0..1_000 {
                ended += pool.harvest().len();
                if pool.in_flight() == 0 {
                    break;
                }
                waker.wait_timeout(Duration::from_millis(50));
            }
            assert_eq!(ended, usize::from(!gives_up), "{what}");
            assert_eq!(temp.path().join("a.txt").exists(), what == "panic");
            let back = pool.take_requests_with_no_outcome();
            let wanted = comes_back.then(|| request_out("op"));
            assert_eq!(back, Vec::from_iter(wanted), "{what}, given up: {gives_up}");
            assert_eq!(pool.take_requests_with_no_outcome(), []);
        }
        for (answer, is_known) in [
            (ProviderJobOutcome::Move(Ok(())), true),
            (ProviderJobOutcome::RulesNotKnown, true),
            (ProviderJobOutcome::Cancelled, false),
            (move_failed(Permanent), true),
            (move_failed(Transient), false),
            // The step after a removal can fail with each kind of error.
            (removal_failed(Permanent), false),
        ] {
            assert_eq!(answer.tells_what_a_request_did(), is_known);
        }
    }

    fn move_failed(kind: vapor_shared::ProviderErrorKind) -> ProviderJobOutcome {
        ProviderJobOutcome::Move(Err(ProviderError::new(kind, "no")))
    }

    fn removal_failed(kind: vapor_shared::ProviderErrorKind) -> ProviderJobOutcome {
        ProviderJobOutcome::RemoteDelete(Err(ProviderError::new(kind, "no")))
    }

    /// The end of the pool waits for the worker, so the worker looks at what
    /// the log would say then.
    #[test]
    fn the_end_of_the_pool_names_the_worker_that_it_waits_for() {
        let (says, said) = channel();
        let (begins, begun) = channel();
        let mut pool = ProviderJobPool::threaded(1, None);
        pool.dispatch(
            1,
            context(Arc::new(StubProvider::new())),
            ProviderJobKind::LocalWork(Box::new(move || {
                begins.send(()).expect("the test listens");
                let limit = Instant::now() + Duration::from_secs(20);
                let mut text = waits::text();
                while !text.contains("the workers of a profile (") && Instant::now() < limit {
                    std::thread::yield_now();
                    text = waits::text();
                }
                says.send(text).expect("the test listens");
                Ok(())
            })),
        );
        begun.recv().expect("the worker begins");
        drop(pool);
        let text = said.recv().expect("the worker ran");
        assert!(text.contains("a copy or a move of local files ("), "{text}");
        assert!(text.contains("the workers of a profile ("), "{text}");
    }

    #[test]
    fn threaded_worker_survives_a_panicking_provider_call() {
        let waker = Arc::new(TickWaker::default());
        let mut pool = ProviderJobPool::threaded(1, Some(waker.clone()));
        let harvest_one = |pool: &mut ProviderJobPool| {
            for _ in 0..1_000 {
                waker.wait_timeout(Duration::from_millis(50));
                let harvested = pool.harvest();
                if !harvested.is_empty() {
                    return harvested;
                }
            }
            Vec::new()
        };
        pool.dispatch(
            11,
            context(Arc::new(StubProvider::panicking())),
            ProviderJobKind::RemoteDelete {
                remote_path: RemotePath::root().join("a.txt").expect("path"),
                op_id: "op".to_string(),
                seen: None,
            },
        );
        let harvested = harvest_one(&mut pool);
        assert_eq!(harvested.len(), 1);
        assert_eq!(harvested[0].intent_id, 11);
        assert!(matches!(
            &harvested[0].outcome,
            ProviderJobOutcome::Panicked(message) if message.contains("simulated provider bug")
        ));
        assert_eq!(pool.in_flight(), 0);

        // The single worker is still alive: a healthy job completes.
        let provider = Arc::new(StubProvider::new());
        pool.dispatch(
            12,
            context(provider.clone()),
            ProviderJobKind::RemoteDelete {
                remote_path: RemotePath::root().join("b.txt").expect("path"),
                op_id: "op".to_string(),
                seen: None,
            },
        );
        let harvested = harvest_one(&mut pool);
        assert_eq!(harvested.len(), 1);
        assert!(matches!(
            harvested[0].outcome,
            ProviderJobOutcome::RemoteDelete(Ok(vapor_providers::DeleteOutcome::Removed))
        ));
        assert_eq!(provider.delete_calls.load(Ordering::SeqCst), 1);
    }

    struct StalledSession;

    impl TransferSession for StalledSession {
        fn step(&mut self, _max_bytes: u64) -> Result<TransferStep, ProviderError> {
            Ok(TransferStep::Progressed {
                bytes_transferred: 0,
            })
        }
        fn abort(&mut self) {}
    }

    #[test]
    fn a_session_that_never_moves_a_byte_fails_instead_of_spinning() {
        let provider: Arc<dyn Provider> = Arc::new(StubProvider::new());
        let gates = TransferGates::new();
        let outcome = run_transfer(
            &context(provider),
            &gates,
            gates.generation.load(Ordering::SeqCst),
            Box::new(StalledSession),
            TransferDirection::Download,
            None,
        );
        assert!(matches!(
            outcome,
            ProviderJobOutcome::TransferFailed { error, phase: TransferPhase::Step }
                if error.kind == vapor_shared::ProviderErrorKind::Transient
                    && error.message.contains("no progress")
        ));
    }

    /// A session that reads a source a program still writes, and sizes
    /// its steps by the length the source had when it began: past that
    /// length it says one byte is left, and there is always one more.
    /// It ends at its 64th step, so a job with no guard ends too.
    struct SourceThatGrows {
        began_with: u64,
        moved: u64,
        steps: Arc<AtomicUsize>,
        aborted: Arc<AtomicBool>,
    }

    impl TransferSession for SourceThatGrows {
        fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
            if self.steps.fetch_add(1, Ordering::SeqCst) == 63 {
                return Ok(TransferStep::Completed(TransferOutcome {
                    bytes_total: self.moved,
                    content_hash: String::new(),
                    remote_modified_at: None,
                    remote_id: None,
                    folder_ids: Vec::new(),
                    left_its_name: false,
                }));
            }
            self.moved += max_bytes;
            Ok(TransferStep::Progressed {
                bytes_transferred: max_bytes,
            })
        }
        fn step_bytes(&self) -> u64 {
            64 * 1024
        }
        fn remaining_bytes(&self) -> Option<u64> {
            Some(self.began_with.saturating_sub(self.moved).max(1))
        }
        fn abort(&mut self) {
            self.aborted.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_session_that_moves_more_than_it_had_left_fails_instead_of_running_on() {
        let provider: Arc<dyn Provider> = Arc::new(StubProvider::new());
        let gates = TransferGates::new();
        let steps = Arc::new(AtomicUsize::new(0));
        let aborted = Arc::new(AtomicBool::new(false));
        let outcome = run_transfer(
            &context(provider),
            &gates,
            gates.generation.load(Ordering::SeqCst),
            Box::new(SourceThatGrows {
                began_with: 256 * 1024,
                moved: 0,
                steps: steps.clone(),
                aborted: aborted.clone(),
            }),
            TransferDirection::Download,
            None,
        );
        assert!(
            matches!(
                &outcome,
                ProviderJobOutcome::TransferFailed { error, phase: TransferPhase::Step }
                    if error.kind == vapor_shared::ProviderErrorKind::SourceChanged
            ),
            "the job ends as a failure that is tried again"
        );
        // Four whole steps, then the first byte past what was left.
        assert_eq!(steps.load(Ordering::SeqCst), 5);
        assert!(
            aborted.load(Ordering::SeqCst),
            "the session's partial payload goes"
        );
    }

    /// A session that sends a whole chunk whatever the grant was, as a
    /// resumable upload to Google Drive does.
    struct WholeChunkSession {
        left: u64,
    }

    const CHUNK_BYTES: u64 = 256 * 1024;

    impl TransferSession for WholeChunkSession {
        fn step(&mut self, _max_bytes: u64) -> Result<TransferStep, ProviderError> {
            let moved = CHUNK_BYTES.min(self.left);
            self.left -= moved;
            Ok(TransferStep::Progressed {
                bytes_transferred: moved,
            })
        }
        fn step_bytes(&self) -> u64 {
            CHUNK_BYTES
        }
        fn remaining_bytes(&self) -> Option<u64> {
            Some(self.left.max(1))
        }
        fn abort(&mut self) {}
    }

    #[test]
    fn a_step_that_moves_more_than_its_grant_is_paid_for_before_the_next_step() {
        let provider: Arc<dyn Provider> = Arc::new(StubProvider::new());
        let context = context(provider);
        // 64 000 bytes a second: a quarter of one chunk.
        context.bandwidth.pin_capacity_kbps(512);
        context.bandwidth.apply_ceiling(100, context.clock.now());
        let gates = TransferGates::new();

        let outcome = run_transfer(
            &context,
            &gates,
            gates.generation.load(Ordering::SeqCst),
            Box::new(WholeChunkSession {
                left: 4 * CHUNK_BYTES,
            }),
            TransferDirection::Upload,
            None,
        );

        // The first grant is one second of rate at most, and the step
        // sent a whole chunk on it. The session holds until the refill
        // has paid for the three quarters that no grant covered.
        let ProviderJobOutcome::TransferHeld {
            resume_after: Some(wait),
            ..
        } = outcome
        else {
            panic!("the transfer holds for the bucket");
        };
        assert!(
            wait >= Duration::from_secs(3),
            "about 198 KiB of debt at 64 000 bytes a second, got {wait:?}"
        );
    }

    /// A copy whose steps each ask for what they may move, and whose
    /// grants a test reads.
    struct CountedCopy {
        grants: Arc<std::sync::Mutex<Vec<u64>>>,
    }

    impl TransferSession for CountedCopy {
        fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
            self.grants.lock().expect("grants").push(max_bytes);
            Ok(TransferStep::Progressed {
                bytes_transferred: max_bytes,
            })
        }
        fn step_bytes(&self) -> u64 {
            CHUNK_BYTES
        }
        fn remaining_bytes(&self) -> Option<u64> {
            Some(64 * CHUNK_BYTES)
        }
        fn abort(&mut self) {}
    }

    #[test]
    fn a_copy_holds_while_downloads_are_not_allowed_and_uploads_are() {
        let provider: Arc<dyn Provider> = Arc::new(StubProvider::new());
        let gates = TransferGates::new();
        gates.allow_downloads.store(false, Ordering::SeqCst);
        let grants = Arc::new(std::sync::Mutex::new(Vec::new()));

        let outcome = run_transfer(
            &context(provider),
            &gates,
            gates.generation.load(Ordering::SeqCst),
            Box::new(CountedCopy {
                grants: grants.clone(),
            }),
            TransferDirection::Upload,
            Some(TransferDirection::Download),
        );

        assert!(matches!(
            outcome,
            ProviderJobOutcome::TransferHeld {
                resume_after: None,
                ..
            }
        ));
        assert!(grants.lock().expect("grants").is_empty(), "no byte moved");
    }

    #[test]
    fn a_copy_moves_no_more_than_the_download_bucket_grants() {
        let provider: Arc<dyn Provider> = Arc::new(StubProvider::new());
        let context = context(provider);
        // No probe of the link: the buckets alone decide.
        context.bandwidth.pin_capacity_kbps(1_000_000);
        *context.bandwidth.shaper(TransferDirection::Upload) =
            vapor_providers::BandwidthShaper::unlimited();
        *context.bandwidth.shaper(TransferDirection::Download) =
            vapor_providers::BandwidthShaper::with_rate(4_000);
        let gates = TransferGates::new();
        let grants = Arc::new(std::sync::Mutex::new(Vec::new()));

        let outcome = run_transfer(
            &context,
            &gates,
            gates.generation.load(Ordering::SeqCst),
            Box::new(CountedCopy {
                grants: grants.clone(),
            }),
            TransferDirection::Upload,
            Some(TransferDirection::Download),
        );

        assert!(
            matches!(
                outcome,
                ProviderJobOutcome::TransferHeld {
                    resume_after: Some(_),
                    ..
                }
            ),
            "the copy waits for the download bucket to fill again"
        );
        assert_eq!(
            *grants.lock().expect("grants"),
            vec![4_000],
            "one step, of the one second of rate that the download bucket held"
        );
    }

    /// How a cloud takes a file.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Takes {
        /// A folder on a disk: what the grant says. The step with the last
        /// byte also ends the file.
        Folder,
        /// Google Drive: a small file in one request. Else a request that
        /// opens the upload, and then whole chunks. Each one waits for its
        /// answer.
        Drive,
    }

    const IN_ONE_REQUEST: u64 = 5 * 1024 * 1024;
    const ANSWER: Duration = Duration::from_millis(400);

    /// The first step of this file does not end it, so it measures the link.
    const FIRST_FILE: u64 = 8 * 1024 * 1024 + 1_000;

    /// Files that go up one after another over a link of `rate` bytes a
    /// second, under a ceiling of a quarter of the link.
    struct OverALink {
        context: JobContext,
        clock: Arc<ManualClock>,
        cloud: Takes,
        rate: Arc<AtomicU64>,
        moved: Arc<AtomicU64>,
        began: Instant,
        /// Each file replaces one of its size in the cloud, and the upload
        /// reads that one first, at so many bytes a second.
        old_copies: Option<u64>,
    }

    struct SessionOverALink {
        clock: Arc<ManualClock>,
        cloud: Takes,
        rate: Arc<AtomicU64>,
        moved: Arc<AtomicU64>,
        size: u64,
        left: u64,
        is_open: bool,
        old_copies: Option<u64>,
        old_copy: u64,
    }

    impl TransferSession for SessionOverALink {
        fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
            let link = self.rate.load(Ordering::SeqCst);
            if let (Some(rate), 1..) = (self.old_copies, self.old_copy) {
                let bytes = self.old_copy.min(max_bytes);
                self.old_copy -= bytes;
                self.clock
                    .advance(Duration::from_secs_f64(bytes as f64 / rate as f64));
                if rate <= link {
                    self.moved.fetch_add(bytes, Ordering::SeqCst);
                }
                return Ok(TransferStep::Progressed {
                    bytes_transferred: bytes,
                });
            }
            let bytes = match self.cloud {
                Takes::Folder => self.left.min(max_bytes),
                Takes::Drive if self.size <= IN_ONE_REQUEST => self.left,
                Takes::Drive if !self.is_open => 0,
                Takes::Drive => (max_bytes / CHUNK_BYTES).max(1) * CHUNK_BYTES,
            }
            .min(self.left);
            let ends = bytes == self.left;
            self.is_open = true;
            if self.cloud == Takes::Drive {
                self.clock.advance(ANSWER);
            }
            self.clock
                .advance(Duration::from_secs_f64(bytes as f64 / link as f64));
            self.left -= bytes;
            self.moved.fetch_add(bytes, Ordering::SeqCst);
            Ok(if ends {
                TransferStep::Completed(TransferOutcome {
                    bytes_total: self.size,
                    content_hash: String::new(),
                    remote_modified_at: None,
                    remote_id: None,
                    folder_ids: Vec::new(),
                    left_its_name: false,
                })
            } else {
                TransferStep::Progressed {
                    bytes_transferred: bytes,
                }
            })
        }
        fn step_bytes(&self) -> u64 {
            8 * 1024 * 1024
        }
        fn remaining_bytes(&self) -> Option<u64> {
            (self.old_copy == 0).then_some(self.left.max(1))
        }
        fn abort(&mut self) {}
    }

    impl OverALink {
        fn of(bytes_per_second: u64, cloud: Takes, os_reported_kbps: Option<u32>) -> Self {
            let clock = Arc::new(ManualClock::at_now());
            let mut context = context(Arc::new(StubProvider::new()));
            context.clock = clock.clone();
            context.bandwidth.set_os_reported_kbps(os_reported_kbps);
            Self {
                context,
                began: clock.now(),
                clock,
                cloud,
                rate: Arc::new(AtomicU64::new(bytes_per_second)),
                moved: Arc::default(),
                old_copies: None,
            }
        }

        fn seconds(&self) -> f64 {
            (self.clock.now() - self.began).as_secs_f64()
        }

        fn number(&self) -> Option<u64> {
            self.context
                .bandwidth
                .capacity_bytes_per_second(TransferDirection::Upload, self.clock.now())
        }

        /// Sends files of `bytes` until `seconds` passed, and gives the share
        /// of the link that they took.
        fn sends_for(&self, seconds: f64, bytes: u64) -> f64 {
            let (began, before) = (self.seconds(), self.moved.load(Ordering::SeqCst));
            while self.seconds() < began + seconds {
                self.sends(bytes);
            }
            let moved = self.moved.load(Ordering::SeqCst) - before;
            let rate = self.rate.load(Ordering::SeqCst);
            moved as f64 / (self.seconds() - began) / rate as f64
        }

        fn session(&self, bytes: u64) -> Box<dyn TransferSession> {
            Box::new(SessionOverALink {
                clock: self.clock.clone(),
                cloud: self.cloud,
                rate: self.rate.clone(),
                moved: self.moved.clone(),
                size: bytes,
                left: bytes,
                is_open: false,
                old_copies: self.old_copies,
                old_copy: self.old_copies.map_or(0, |_| bytes),
            })
        }

        fn sends(&self, bytes: u64) {
            let gates = TransferGates::new();
            let mut session = self.session(bytes);
            loop {
                self.context.bandwidth.apply_ceiling(25, self.clock.now());
                match run_transfer(
                    &self.context,
                    &gates,
                    gates.generation.load(Ordering::SeqCst),
                    session,
                    TransferDirection::Upload,
                    None,
                ) {
                    ProviderJobOutcome::TransferHeld {
                        session: held,
                        resume_after: Some(wait),
                    } => {
                        // A wait can round to nothing, and only this test moves
                        // the clock.
                        self.clock.advance(wait + Duration::from_millis(1));
                        session = held;
                    }
                    ProviderJobOutcome::TransferCompleted { .. } => return,
                    _ => panic!("the file goes up"),
                }
            }
        }
    }

    const OS_FIGURES: [Option<u32>; 2] = [None, Some(1_000_000)];

    #[test]
    fn a_link_that_was_slow_for_one_moment_is_fast_again_within_a_minute() {
        for os_reported in OS_FIGURES {
            for (cloud, bytes, then) in [
                (Takes::Folder, 7_000, 10_000_000),
                (Takes::Folder, 700_000, 10_000_000),
                (Takes::Folder, 700_000, 30_000_000),
                (Takes::Folder, 20_000_000, 1_000_000_000),
                (Takes::Drive, 700_000, 2_500_000),
                (Takes::Drive, 3_000_000, 2_500_000),
                (Takes::Drive, 20_000_000, 2_500_000),
            ] {
                // The link stands almost still for the first step that says
                // something about it.
                let link = OverALink::of(10_000, cloud, os_reported);
                link.sends(FIRST_FILE);
                assert!(link.number().expect("a number") <= 10_000);
                link.rate.store(then, Ordering::SeqCst);
                link.sends_for(60.0, bytes);
                // A disk that is too fast to measure is as fast as the OS says.
                let most = os_reported.map_or(then, |_| then.min(125_000_000));
                let number = link.number().expect("a number") as f64 / most as f64;
                assert!(
                    (0.35..1.1).contains(&number),
                    "{cloud:?}, files of {bytes}, {then} bytes a second: the number is \
                     {number:.4} of the link after a minute"
                );
                let share = link.sends_for(300.0, bytes);
                assert!(
                    share < 0.33,
                    "{cloud:?}, files of {bytes}, {then} bytes a second: {share:.3} of the link"
                );
            }
        }
    }

    /// The read of the copy that an edit replaces is no transfer over the link.
    /// Often the copy is still in memory.
    #[test]
    fn an_edit_that_reads_the_old_copy_first_keeps_the_ceiling() {
        const LINK: u64 = 2_000_000;
        for os_reported in OS_FIGURES {
            for old_copies in [LINK, 100_000_000, 2_500_000_000] {
                for bytes in [7_000, 100_000, 700_000, 3_000_000] {
                    let mut link = OverALink::of(LINK, Takes::Folder, os_reported);
                    link.sends(FIRST_FILE);
                    link.old_copies = Some(old_copies);
                    let share = link.sends_for(300.0, bytes);
                    let number = link.number().expect("a number") as f64 / LINK as f64;
                    assert!(
                        share < 0.33 && (0.9..1.1).contains(&number),
                        "files of {bytes} over copies that read at {old_copies} bytes a \
                         second: {share:.3} of the link, and the number is {number:.2} of it"
                    );
                }
            }
        }
    }

    /// Read to its end, it would leave a debt that stops every other transfer.
    #[test]
    fn a_large_old_copy_waits_for_the_bucket_after_some_megabytes() {
        let mut link = OverALink::of(2_000_000, Takes::Folder, None);
        link.sends(FIRST_FILE);
        link.old_copies = Some(2_000_000);
        // A probe is due.
        link.clock.advance(Duration::from_secs(600));
        link.context.bandwidth.apply_ceiling(25, link.clock.now());
        let before = link.moved.load(Ordering::SeqCst);
        let gates = TransferGates::new();
        let outcome = run_transfer(
            &link.context,
            &gates,
            gates.generation.load(Ordering::SeqCst),
            link.session(100_000_000),
            TransferDirection::Upload,
            None,
        );
        assert!(matches!(outcome, ProviderJobOutcome::TransferHeld { .. }));
        let read = link.moved.load(Ordering::SeqCst) - before;
        assert!((8_000_000..11_000_000).contains(&read), "{read} bytes");
    }

    #[test]
    fn files_that_go_in_one_request_do_not_lower_the_number() {
        let link = OverALink::of(2_500_000, Takes::Drive, None);
        link.sends(20_000_000);
        // One such file takes 0.48 s, and 0.4 s of it is the answer: it goes
        // at 0.4 MB a second. The readings of the large file are too old soon.
        link.sends_for(1_200.0, 200_000);
        assert!(link.number().expect("a number") > 1_500_000);
    }

    #[test]
    fn a_bucket_in_debt_is_asked_again_after_five_seconds() {
        for also in [None, Some(TransferDirection::Download)] {
            let context = context(Arc::new(StubProvider::new()));
            context.bandwidth.pin_capacity_kbps(1_000_000);
            let dry = also.unwrap_or(TransferDirection::Upload);
            *context.bandwidth.shaper(dry) = vapor_providers::BandwidthShaper::with_rate(2_500);
            let gates = TransferGates::new();
            let outcome = run_transfer(
                &context,
                &gates,
                gates.generation.load(Ordering::SeqCst),
                Box::new(WholeChunkSession {
                    left: 4 * CHUNK_BYTES,
                }),
                TransferDirection::Upload,
                also,
            );
            let ProviderJobOutcome::TransferHeld { resume_after, .. } = outcome else {
                panic!("the transfer holds for the bucket");
            };
            assert_eq!(resume_after, Some(Duration::from_secs(5)));
        }
    }

    #[test]
    fn a_link_that_is_slow_for_good_keeps_its_ceiling() {
        for cloud in [Takes::Folder, Takes::Drive] {
            for bytes in [7_000, 700_000, 20_000_000] {
                let link = OverALink::of(20_000, cloud, None);
                link.sends(200_000);
                let share = link.sends_for(1_800.0, bytes);
                assert!(
                    share < 0.33,
                    "a quarter of the link and little more for files of {bytes} to {cloud:?}, \
                     got {share:.3}"
                );
            }
        }
    }

    #[test]
    fn a_copy_takes_no_probe_of_the_link() {
        let provider: Arc<dyn Provider> = Arc::new(StubProvider::new());
        let context = context(provider);
        // The estimate of the link is old: an upload would probe it.
        *context.bandwidth.shaper(TransferDirection::Upload) =
            vapor_providers::BandwidthShaper::with_rate(4_000);
        *context.bandwidth.shaper(TransferDirection::Download) =
            vapor_providers::BandwidthShaper::with_rate(4_000);
        let gates = TransferGates::new();
        let grants = Arc::new(std::sync::Mutex::new(Vec::new()));

        run_transfer(
            &context,
            &gates,
            gates.generation.load(Ordering::SeqCst),
            Box::new(CountedCopy {
                grants: grants.clone(),
            }),
            TransferDirection::Upload,
            Some(TransferDirection::Download),
        );

        assert_eq!(
            *grants.lock().expect("grants"),
            vec![4_000],
            "the upload bucket grants the step too"
        );
        assert!(
            context
                .bandwidth
                .take_probe(TransferDirection::Upload, CHUNK_BYTES, context.clock.now())
                .is_some(),
            "the probe is left for an upload"
        );
    }

    #[test]
    fn threaded_provider_call_delivers_its_result_and_reports_panics() {
        let waker = Arc::new(TickWaker::default());
        let mode = ProviderCallMode::Threaded {
            waker: Some(waker.clone()),
        };
        let mut call = ProviderCall::start(&mode, "test", || 41 + 1);
        let mut result = None;
        for _ in 0..1_000 {
            waker.wait_timeout(Duration::from_millis(50));
            result = call.take();
            if result.is_some() {
                break;
            }
        }
        assert_eq!(result, Some(Ok(42)));
        assert!(call.take().is_none(), "a result is handed out once");

        let mut call = ProviderCall::start(&mode, "test", || -> u8 { panic!("boom") });
        let mut result = None;
        for _ in 0..1_000 {
            waker.wait_timeout(Duration::from_millis(50));
            result = call.take();
            if result.is_some() {
                break;
            }
        }
        assert!(matches!(result, Some(Err(message)) if message.contains("boom")));

        let mut inline = ProviderCall::start(&ProviderCallMode::Inline, "test", || "now");
        assert_eq!(inline.take(), Some(Ok("now")));
    }

    #[test]
    fn aborted_generation_cancels_undispatched_work() {
        let provider: Arc<dyn Provider> = Arc::new(StubProvider::new());
        let mut pool = ProviderJobPool::inline();
        pool.abort_in_flight();
        // Jobs dispatched after the bump run under the new generation.
        pool.dispatch(
            2,
            context(provider),
            ProviderJobKind::Probe(ProbeRequest {
                remote_path: RemotePath::root().join("b.txt").expect("path"),
                want_stat: true,
                hidden: HiddenObject::Unasked,
                known: None,
                hash: ProbeHash::Never,
                subtree: None,
                stat_also: None,
                local_hashes_if_absent: None,
                local_hashes_if_a_file: None,
                cloud_root_identity_of: None,
                folder_if_absent: None,
                own_object: None,
                makes_folders: Vec::new(),
            }),
        );
        let completed = pool.harvest();
        assert!(matches!(completed[0].outcome, ProviderJobOutcome::Probe(_)));
    }

    /// A hash next to a look that failed, or that found nothing, would be of any object.
    #[test]
    fn a_look_asks_for_the_hash_of_what_it_found_only() {
        for is_away in [true, false] {
            let provider = Arc::new(StubProvider {
                is_away,
                ..StubProvider::new()
            });
            let mut pool = ProviderJobPool::inline();
            let request = ProbeRequest {
                remote_path: RemotePath::root().join("b.txt").expect("path"),
                want_stat: true,
                hidden: HiddenObject::Unasked,
                known: None,
                hash: ProbeHash::Always,
                subtree: None,
                stat_also: None,
                local_hashes_if_absent: None,
                local_hashes_if_a_file: None,
                cloud_root_identity_of: None,
                folder_if_absent: None,
                own_object: None,
                makes_folders: Vec::new(),
            };
            pool.dispatch(3, context(provider), ProviderJobKind::Probe(request));
            let completed = pool.harvest();
            let ProviderJobOutcome::Probe(probe) = &completed[0].outcome else {
                panic!("a look");
            };
            assert_eq!(probe.look().is_err(), is_away);
            assert_eq!(probe.content_hash, None, "away: {is_away}");
        }
    }

    fn listed(path: &str, kind: vapor_providers::RemoteEntryKind) -> RemoteEntry {
        RemoteEntry {
            path: RemotePath::new(path).expect("remote path"),
            kind,
            size_bytes: 0,
            modified_at: std::time::SystemTime::UNIX_EPOCH,
            content_hash: None,
            op_id: None,
            id: None,
            tag_is_of_a_move: false,
        }
    }

    fn gone(path: &RemotePath) -> ProviderError {
        ProviderError::new(
            vapor_shared::ProviderErrorKind::NotFound,
            format!("{} is gone", path.as_str()),
        )
    }

    /// What the cloud answers for one folder: its path, then the path
    /// and the kind of each entry in it.
    type FolderAnswer<'a> = (&'a str, &'a [(&'a str, vapor_providers::RemoteEntryKind)]);

    /// Walks `tree` over a cloud that changes: `passes[n]` is what the
    /// cloud answers during the walk number `n`, by folder. A folder
    /// with no answer is gone. A walk starts at each listing of `tree`.
    fn walk_changing_tree(
        passes: &[&[FolderAnswer<'_>]],
    ) -> (Result<SubtreeListing, ProviderError>, usize) {
        let root = RemotePath::new("tree").expect("root");
        let mut pass = 0usize;
        let mut started = false;
        let result = list_subtree_with(&root, &SubtreeLook::All, |directory| {
            if directory.as_str() == "tree" {
                if started {
                    pass += 1;
                }
                started = true;
            }
            let answers = passes.get(pass).copied().unwrap_or(&[]);
            answers
                .iter()
                .find(|(folder, _)| *folder == directory.as_str())
                .map(|(_, entries)| FolderListed {
                    entries: entries
                        .iter()
                        .map(|(path, kind)| listed(path, *kind))
                        .collect(),
                    holds_what_is_left_out: false,
                })
                .ok_or_else(|| gone(directory))
        });
        (result, pass + usize::from(started))
    }

    fn paths(listing: &SubtreeListing) -> Vec<&str> {
        match listing {
            SubtreeListing::Settled { entries, .. } => {
                entries.iter().map(|entry| entry.path.as_str()).collect()
            }
            SubtreeListing::Unsettled => panic!("the walk did not settle"),
        }
    }

    #[test]
    fn a_folder_whose_only_subfolder_got_another_name_is_not_listed_as_empty() {
        use vapor_providers::RemoteEntryKind::{Directory, File};
        // `tree/sub` is renamed to `tree/renamed` between the listing
        // of `tree` and the listing of `tree/sub`. The file in it is
        // still in the cloud, so `tree` must not look empty.
        let (listing, walks) = walk_changing_tree(&[
            &[("tree", &[("tree/sub", Directory)])],
            &[
                ("tree", &[("tree/renamed", Directory)]),
                ("tree/renamed", &[("tree/renamed/doc.txt", File)]),
            ],
        ]);
        let listing = listing.expect("the folder is there");
        assert_eq!(
            paths(&listing),
            vec!["tree/renamed/doc.txt", "tree/renamed"]
        );
        assert_eq!(walks, 2);
    }

    #[test]
    fn a_subfolder_that_left_during_the_walk_does_not_make_the_folder_gone() {
        use vapor_providers::RemoteEntryKind::{Directory, File};
        // Another delete removes `tree/deeper` during the walk. The
        // second walk lists what is left.
        let (listing, _) = walk_changing_tree(&[
            &[(
                "tree",
                &[("tree/deeper", Directory), ("tree/one.txt", File)],
            )],
            &[("tree", &[("tree/one.txt", File)])],
        ]);
        assert_eq!(
            paths(&listing.expect("the folder is there")),
            vec!["tree/one.txt"]
        );
    }

    #[test]
    fn a_folder_on_the_way_to_what_is_left_out_is_not_listed_for_a_removal() {
        use vapor_providers::RemoteEntryKind::{Directory, File};
        // A disk is mounted at a folder inside `tree/sub/deep`. No
        // removal empties `deep` or `sub`, so neither is named: named,
        // each look would remove them again. Their files are named.
        let root = RemotePath::new("tree").expect("root");
        let listing = list_subtree_with(&root, &SubtreeLook::All, |directory| {
            let (entries, holds_what_is_left_out): (&[(&str, _)], bool) = match directory.as_str() {
                "tree" => (
                    &[
                        ("tree/sub", Directory),
                        ("tree/one.txt", File),
                        ("tree/other", Directory),
                    ],
                    false,
                ),
                "tree/sub" => (
                    &[("tree/sub/deep", Directory), ("tree/sub/two.txt", File)],
                    false,
                ),
                "tree/sub/deep" => (&[("tree/sub/deep/three.txt", File)], true),
                "tree/other" => (&[], false),
                _ => return Err(gone(directory)),
            };
            Ok(FolderListed {
                entries: entries
                    .iter()
                    .map(|(path, kind)| listed(path, *kind))
                    .collect(),
                holds_what_is_left_out,
            })
        })
        .expect("the folder is there");
        assert_eq!(
            paths(&listing),
            vec![
                "tree/one.txt",
                "tree/sub/two.txt",
                "tree/sub/deep/three.txt",
                "tree/other"
            ]
        );
        assert!(matches!(
            listing,
            SubtreeListing::Settled { whole: false, .. }
        ));
    }

    /// A name that a capped list does not hold can be in the cloud.
    #[test]
    fn a_listing_that_reached_its_cap_is_not_whole() {
        use vapor_providers::RemoteEntryKind::File;
        let tree: &[FolderAnswer<'_>] = &[("tree", &[("tree/a", File), ("tree/b", File)])];
        for (cap, whole) in [(1, false), (3, true)] {
            LISTING_CAP.set(cap);
            let (listing, _) = walk_changing_tree(&[tree]);
            LISTING_CAP.set(SUBTREE_LISTING_CAP);
            let listing = listing.expect("the folder is there");
            assert!(
                matches!(listing, SubtreeListing::Settled { whole: found, .. } if found == whole),
                "cap {cap}: {listing:?}"
            );
        }
    }

    /// A look at `tree` that leaves out what `rules` hide.
    fn look_under(folder: &tempfile::TempDir, rules: &[&str]) -> SubtreeLook {
        let filter = crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
            folder.path(),
            crate::path_filter::EventPathFilterOptions {
                post_user_rules: rules.iter().map(|rule| rule.to_string()).collect(),
                ..Default::default()
            },
        );
        SubtreeLook::NotHidden(HiddenFrom {
            filter: Arc::new(filter),
            folder: folder.path().join("tree"),
        })
    }

    /// Walks `tree` once. With the listing: the folders that were opened. A
    /// folder with no answer cannot be read.
    fn walk_tree(
        look: &SubtreeLook,
        tree: &[FolderAnswer<'_>],
    ) -> (Result<SubtreeListing, ProviderError>, Vec<String>) {
        let mut opened = Vec::new();
        let root = RemotePath::new("tree").expect("root");
        let listing = list_subtree_with(&root, look, |directory| {
            opened.push(directory.to_string());
            let answer = tree
                .iter()
                .find(|(folder, _)| *folder == directory.as_str());
            let Some((_, entries)) = answer else {
                return Err(ProviderError::transient("the folder cannot be read"));
            };
            Ok(FolderListed {
                entries: entries
                    .iter()
                    .map(|(path, kind)| listed(path, *kind))
                    .collect(),
                holds_what_is_left_out: false,
            })
        });
        (listing, opened)
    }

    /// The list leaves out each hidden file, and names no folder on the way to
    /// one. A hidden folder is opened up to its first file: the rest of it
    /// stays with it. One with no file at all is named, as any empty folder.
    #[test]
    fn a_hidden_folder_is_opened_up_to_its_first_file() {
        use vapor_providers::RemoteEntryKind::{Directory, File};
        let home = tempfile::TempDir::new().expect("temp dir");
        let look = look_under(&home, &["build/", "*.log"]);
        let (listing, opened) = walk_tree(
            &look,
            &[
                (
                    "tree",
                    &[
                        ("tree/a.txt", File),
                        ("tree/build", Directory),
                        ("tree/logs", Directory),
                        ("tree/src", Directory),
                    ],
                ),
                (
                    "tree/build",
                    &[
                        ("tree/build/cache", Directory),
                        ("tree/build/out", Directory),
                        ("tree/build/tmp", Directory),
                    ],
                ),
                ("tree/build/cache", &[]),
                (
                    "tree/build/out",
                    &[
                        ("tree/build/out/deep", Directory),
                        ("tree/build/out/x.o", File),
                    ],
                ),
                (
                    "tree/logs",
                    &[("tree/logs/b.txt", File), ("tree/logs/today.log", File)],
                ),
                ("tree/src", &[("tree/src/build", Directory)]),
                ("tree/src/build", &[("tree/src/build/none", Directory)]),
                ("tree/src/build/none", &[]),
            ],
        );
        assert_eq!(
            opened,
            [
                "tree",
                "tree/build",
                "tree/build/cache",
                "tree/build/out",
                "tree/logs",
                "tree/src",
                "tree/src/build",
                "tree/src/build/none",
            ]
        );
        let listing = listing.expect("the folder is there");
        assert_eq!(
            paths(&listing),
            [
                "tree/a.txt",
                "tree/logs/b.txt",
                "tree/src/build/none",
                "tree/src/build",
                "tree/src",
            ]
        );
        assert!(matches!(
            listing,
            SubtreeListing::Settled {
                whole: true,
                holds_hidden: true,
                rules: Some(0),
                ..
            }
        ));
    }

    /// The folder that the user removed is hidden itself.
    #[test]
    fn a_hidden_folder_at_the_top_of_the_walk_names_nothing_once_it_has_a_file() {
        use vapor_providers::RemoteEntryKind::{Directory, File};
        let home = tempfile::TempDir::new().expect("temp dir");
        let look = look_under(&home, &["tree/"]);
        for (file, names) in [(None, vec!["tree/a"]), (Some(("tree/x", File)), vec![])] {
            let top: Vec<_> = [("tree/a", Directory)].into_iter().chain(file).collect();
            let (listing, _) = walk_tree(&look, &[("tree", &top[..]), ("tree/a", &[])]);
            let listing = listing.expect("the folder is there");
            assert_eq!(paths(&listing), names, "{file:?}");
            let SubtreeListing::Settled { holds_hidden, .. } = listing else {
                panic!("the walk did not settle");
            };
            assert_eq!(holds_hidden, file.is_some());
        }
    }

    /// Whatever the cap, a folder is in the list only with all that it holds,
    /// and the list is empty only when nothing can leave. So each round of a
    /// removal takes something, and a folder that it did not see whole gets no
    /// deletion.
    #[test]
    fn a_capped_list_names_no_folder_that_the_walk_did_not_see_whole() {
        use vapor_providers::RemoteEntryKind::{Directory, File};
        let home = tempfile::TempDir::new().expect("temp dir");
        let tree: &[FolderAnswer<'_>] = &[
            (
                "tree",
                &[
                    ("tree/a", Directory),
                    ("tree/b", Directory),
                    ("tree/c.log", File),
                    ("tree/d.txt", File),
                ],
            ),
            ("tree/a", &[("tree/a/deep", Directory), ("tree/a/1", File)]),
            (
                "tree/a/deep",
                &[("tree/a/deep/2", File), ("tree/a/deep/3", File)],
            ),
            ("tree/b", &[("tree/b/4", File), ("tree/b/5.log", File)]),
        ];
        let children = |folder: &str| {
            tree.iter()
                .find(|(name, _)| *name == folder)
                .map_or(&[][..], |(_, entries)| *entries)
        };
        for look in [SubtreeLook::All, look_under(&home, &["*.log"])] {
            let hides = matches!(look, SubtreeLook::NotHidden(_));
            let all = if hides { 7 } else { 10 };
            for cap in 1..=all + 1 {
                LISTING_CAP.set(cap);
                let (listing, _) = walk_tree(&look, tree);
                LISTING_CAP.set(SUBTREE_LISTING_CAP);
                let listing = listing.expect("the folder is there");
                let names = paths(&listing);
                assert_eq!(names.len(), cap.min(all), "cap {cap}: {names:?}");
                for (at, name) in names.iter().enumerate() {
                    for (child, _) in children(name) {
                        assert!(
                            names[..at].contains(child),
                            "cap {cap}: {name} is named, and {child} is not: {names:?}"
                        );
                    }
                }
                assert!(
                    matches!(listing, SubtreeListing::Settled { whole, .. } if whole == (cap > all)),
                    "cap {cap}"
                );
            }
        }
    }

    /// One failed request does not throw a look away. The folder is asked for
    /// again after a wait, the one that the cloud asks for when that is longer.
    /// An error that stays, a wait that is too long, the fourth failure, and
    /// waits that are too long in all end the look, and so does a daemon that
    /// stops.
    #[test]
    fn a_folder_whose_listing_fails_for_a_moment_is_asked_for_again() {
        let slow_down = |seconds: u64| {
            Some(ProviderError::rate_limited(
                Some(Duration::from_secs(seconds)),
                "slow down",
            ))
        };
        let away = || Some(ProviderError::transient("a server error"));
        let gone = || Some(ProviderError::not_found("the folder is gone"));
        for (what, answers, wanted, waits, ends_well) in [
            (
                "waits that are too long in all",
                vec![slow_down(20), slow_down(20), None],
                9,
                vec![20],
                false,
            ),
            (
                "two failures",
                vec![slow_down(7), away(), None],
                9,
                vec![7, 2],
                true,
            ),
            (
                "four failures",
                vec![away(), away(), away(), away(), None],
                9,
                vec![1, 2, 4],
                false,
            ),
            ("a long wait", vec![slow_down(31), None], 9, vec![], false),
            ("an error that stays", vec![gone(), None], 9, vec![], false),
            ("a stop", vec![away(), None], 1, vec![1], false),
        ] {
            let mut answers = answers.into_iter();
            let asked = std::cell::Cell::new(0);
            let waited = std::cell::RefCell::new(Vec::new());
            let waits_left = std::cell::Cell::new(Duration::from_secs(30));
            let listed = list_one_folder(
                &|| {
                    asked.set(asked.get() + 1);
                    asked.get() <= wanted
                },
                &|delay| waited.borrow_mut().push(delay.as_secs()),
                &waits_left,
                || match answers.next().expect("no more tries than answers") {
                    Some(error) => Err(error),
                    None => Ok(FolderListed {
                        entries: Vec::new(),
                        holds_what_is_left_out: false,
                    }),
                },
            );
            assert_eq!(listed.is_ok(), ends_well, "{what}");
            assert_eq!(waited.into_inner(), waits, "{what}");
        }
    }

    /// The daemon stops, and nobody reads the list any more: the walk opens no
    /// further folder.
    #[test]
    fn a_walk_that_is_not_wanted_any_more_opens_no_folder() {
        let cloud = tempfile::TempDir::new().expect("temp dir");
        std::fs::create_dir_all(cloud.path().join("tree/a/b")).expect("cloud folders");
        let provider = vapor_providers::filesystem::FilesystemProvider::with_root(cloud.path())
            .expect("provider");
        let asked = std::cell::Cell::new(0);
        let is_wanted = || {
            asked.set(asked.get() + 1);
            asked.get() == 1
        };
        let root = RemotePath::new("tree").expect("root");
        list_subtree(&provider, &root, &SubtreeLook::All, &is_wanted)
            .expect_err("a part of a folder is no list of it");
        assert_eq!(asked.get(), 2);
    }

    /// A folder that cannot be read says nothing about what is in it, also in
    /// a folder that a rule hides.
    #[test]
    fn a_hidden_folder_that_cannot_be_read_stops_the_listing() {
        use vapor_providers::RemoteEntryKind::{Directory, File};
        let home = tempfile::TempDir::new().expect("temp dir");
        let look = look_under(&home, &["build/"]);
        let (listing, opened) = walk_tree(
            &look,
            &[("tree", &[("tree/a.txt", File), ("tree/build", Directory)])],
        );
        assert_eq!(opened, ["tree", "tree/build"]);
        listing.expect_err("nobody knows what the folder holds");
    }

    #[test]
    fn a_folder_is_empty_only_when_the_cloud_lists_it_as_empty() {
        use vapor_providers::RemoteEntryKind::Directory;
        let (listing, walks) =
            walk_changing_tree(&[&[("tree", &[("tree/sub", Directory)])], &[("tree", &[])]]);
        assert_eq!(
            listing.expect("the folder is there"),
            SubtreeListing::Settled {
                entries: Vec::new(),
                whole: true,
                holds_hidden: false,
                rules: None,
            }
        );
        assert_eq!(walks, 2);
    }

    #[test]
    fn a_folder_that_changes_under_every_walk_is_unsettled() {
        use vapor_providers::RemoteEntryKind::Directory;
        let changing: &[FolderAnswer<'_>] = &[("tree", &[("tree/sub", Directory)])];
        let (listing, walks) = walk_changing_tree(&[changing; SUBTREE_LISTING_PASSES]);
        assert_eq!(listing.expect("no failure"), SubtreeListing::Unsettled);
        assert_eq!(walks, SUBTREE_LISTING_PASSES);
    }

    #[test]
    fn a_folder_that_is_gone_itself_makes_the_listing_not_found() {
        use vapor_providers::RemoteEntryKind::Directory;
        let (listing, _) = walk_changing_tree(&[&[]]);
        assert_eq!(
            listing.expect_err("the folder is gone").kind,
            vapor_shared::ProviderErrorKind::NotFound
        );
        // Also when it goes between two walks.
        let (listing, _) = walk_changing_tree(&[&[("tree", &[("tree/sub", Directory)])], &[]]);
        assert_eq!(
            listing.expect_err("the folder is gone").kind,
            vapor_shared::ProviderErrorKind::NotFound
        );
    }

    #[test]
    fn a_failure_below_the_folder_that_is_not_an_absence_stops_the_listing() {
        use vapor_providers::RemoteEntryKind::Directory;
        let root = RemotePath::new("tree").expect("root");
        let error = list_subtree_with(&root, &SubtreeLook::All, |directory| {
            match directory.as_str() {
                "tree" => Ok(FolderListed {
                    entries: vec![listed("tree/deeper", Directory)],
                    holds_what_is_left_out: false,
                }),
                _ => Err(ProviderError::transient("the listing timed out")),
            }
        })
        .expect_err("a listing that failed says nothing about the entries");
        assert_ne!(error.kind, vapor_shared::ProviderErrorKind::NotFound);
    }
}
