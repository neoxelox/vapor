use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use vapor_platform::fs_caps::NativeFilesystemCapabilities;
use vapor_platform::fs_watch::native_watcher_available;
use vapor_providers::Provider;
use vapor_providers::tags::OpIdTagStore;
use vapor_shared::{RunState, constants};

use crate::clock::{SharedClock, system_clock};
use crate::debounce::{DebounceLoop, DebounceWindows};
use crate::event_intents::BoundedFsEventRecorder;
use crate::executor::{ExecutionEnv, StagedExecutor, StagedExecutorSnapshot};
use crate::fs_events::{
    FsEventErrorRecord, FsEventKind, FsEventRecord, FsEventRecording, FsEventsWatcher,
    FsEventsWatcherError, normalize_watch_root,
};
use crate::ipc_service::{DaemonStatusSnapshot, StatusPublisher};
use crate::logging;
use crate::metrics::{MetricsSampler, StaticMetricsSampler};
use crate::path_filter::EventPathFilterOptions;
use crate::remote_sync::{RemotePollReport, RemotePoller};
use crate::scheduler::KeyedSupersedingScheduler;
use crate::self_write_cache::SelfWriteCache;
use crate::state_db::{DurableIntentRecord, DurableStateDb, StateDbError};
use crate::sync_directories::SyncScope;
use crate::throttle::ThrottleInputs;
use crate::{DaemonApp, event_intents::PendingIntentKind};

/// The profile id of a runtime that no profile set names (a runtime on
/// its own).
pub const DEFAULT_PROFILE_ID: &str = constants::profile::DEFAULT_PROFILE_ID;

/// Consecutive tick failures tolerated before the runtime loop gives up.
/// One inconsistent row or transient I/O error is logged and survived;
/// a structurally broken database fails fast after this many attempts.
const MAX_CONSECUTIVE_TICK_ERRORS: u32 = 5;

/// Why nothing moves before the first ignore rules are in.
const IGNORE_RULES_NOT_READ: &str =
    "reading the ignore files of the folder; no work starts before the rules are in";

/// What the whole-scope reconcile is doing, as `vapor status` reports
/// it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReconcileStatus {
    /// Nothing queued or running.
    Idle,
    /// A scan is queued and the throttle is holding it; `reason`
    /// names what it waits for.
    Waiting { reason: String },
    /// A scan holds the reconcile permit.
    Running { root: String },
}

impl ReconcileStatus {
    /// Wire label for the status payload.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Idle => constants::reconcile_state::IDLE,
            Self::Waiting { .. } => constants::reconcile_state::WAITING,
            Self::Running { .. } => constants::reconcile_state::RUNNING,
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Idle => String::new(),
            Self::Waiting { reason } => reason.clone(),
            Self::Running { root } => format!("scanning {root}"),
        }
    }

    fn rank(&self) -> u8 {
        match self {
            Self::Idle => 0,
            Self::Waiting { .. } => 1,
            Self::Running { .. } => 2,
        }
    }

    /// The more active of two, for the daemon-wide summary.
    pub fn more_active(self, other: Self) -> Self {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }
}

#[derive(Debug)]
pub enum DaemonRuntimeError {
    Watcher(FsEventsWatcherError),
    StateDb(StateDbError),
    /// The local root the profile adopted is not there. Waited for by
    /// the caller; never re-created.
    LocalRootMissing(PathBuf),
    /// The state database did not take the writes of a tick (a full
    /// drive, an I/O error at the commit). What the runtime holds in
    /// memory is ahead of the database from here on, so the caller
    /// composes the profile again from the database, as after a kill
    /// inside a tick.
    TickNotSaved(StateDbError),
}

impl From<FsEventsWatcherError> for DaemonRuntimeError {
    fn from(value: FsEventsWatcherError) -> Self {
        Self::Watcher(value)
    }
}

/// What a cloud-root ensure or identity probe found, computed on the
/// worker so the tick thread never waits on the provider.
#[derive(Debug)]
enum CloudRootOutcome {
    /// Present, ensured, and carrying the recorded identity (or just
    /// adopted: the identity to record is carried along).
    Ready {
        adopted: Option<String>,
    },
    Missing,
    /// The configuration names another place than the adopted root, and
    /// no folder is there. Nothing was made: the profile first records
    /// that it makes the folder, and the next probe makes it.
    NewPlaceIsFree,
    Unreachable(String),
    Replaced {
        found: Option<String>,
    },
    /// The provider refused the sign-in, so nothing about the root is
    /// known. Carries the provider's message.
    SignInRequired(String),
    /// The secret store could not be asked for the sign-in (a locked
    /// keychain): nothing about the sign-in or the root is known.
    /// Carries the provider's message, which says what to do.
    StoreUnavailable(String),
    /// The probe carried out the user's answer: the folder at the path
    /// is adopted with this identity, and the provider took it. Nothing
    /// of it is in the state database yet.
    Answered {
        identity: String,
    },
}

/// The answer about the cloud root that a probe carries out on the
/// worker, so the tick thread never waits on the provider for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CloudAnswer {
    /// `reattach`: the folder that is at the path now.
    Reattach,
    /// `recreate`: make the folder, empty.
    Recreate,
}

/// What the next probe of the cloud root does about an answer.
enum AnswerToCarry {
    /// No answer waits for a probe.
    Nothing,
    /// The probe carries out this answered decision.
    Carry(i64, CloudAnswer),
    /// A `recreate` waits for the record that the profile makes the
    /// folder, which the tick writes: no probe starts before it.
    Wait,
}

/// What [`take_the_root`] found.
enum Taken {
    /// The provider works in the folder that carries the identity.
    Yes,
    /// No folder is at the path.
    Gone,
    /// The folder at the path is another one now; carries what it
    /// holds.
    Another(Option<String>),
}

/// Has the provider take the folder at `cloud_root` as the root that it
/// works in when that folder carries `identity`. The take makes no
/// folder: a root that went away after the last read is missing for it
/// too. A folder with another identity is not taken, and the provider
/// keeps the root that it works in. The identity is the one that the
/// take found, never of a second read of the path, which another folder
/// can answer by then. A root with no identity is known by its place
/// alone, and is only taken.
fn take_the_root(
    provider: &dyn Provider,
    cloud_root: &str,
    identity: &str,
) -> Result<Taken, vapor_providers::ProviderError> {
    let expected = (!identity.is_empty()).then_some(identity);
    let found = match provider.take_cloud_root(cloud_root, expected) {
        Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
            return Ok(Taken::Gone);
        }
        taken => taken?,
    };
    if identity.is_empty() || found.as_deref() == Some(identity) {
        return Ok(Taken::Yes);
    }
    Ok(Taken::Another(found))
}

/// What a runtime does on its own while it is built.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Startup {
    /// A runtime on its own. It starts a watcher when asked, and it
    /// probes the cloud root before `build` returns.
    Standalone { start_watcher: bool },
    /// One profile of the daemon. The daemon owns the watchers, and the
    /// first cloud-root probe waits for the first tick, where it runs
    /// on a worker: a provider that does not answer must not delay the
    /// daemon's start, and with it the IPC server.
    DaemonProfile,
}

#[derive(Clone, Debug)]
struct RootHold {
    side: crate::root_identity::RootSide,
    reason: String,
    /// The open decision the hold waits on (`root-missing` or
    /// `root-replaced`).
    decision_id: Option<i64>,
    /// An absence rather than a replacement.
    missing: bool,
}

/// A scan whose walk stopped for the provider and keeps its place.
struct ScanThatStopped {
    intent_id: i64,
    /// Why the walk stopped last.
    reason: String,
    /// The log said that other scans wait behind it.
    others_told: bool,
}

/// What a worker found about the disks of a profile.
struct DiskLook {
    /// Each folder of the set, with the side whose disk keeps it out of
    /// sync now: `None` once its disk left.
    sides: Vec<(PathBuf, Option<crate::volumes::DiskSide>)>,
    /// The folders inside the local root that a volume is mounted at;
    /// `None` when the list of the mounts cannot be read.
    mounted: Option<Vec<PathBuf>>,
}

/// What a worker that looks at the local root does it for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LocalRootJob {
    /// The check of the root.
    Check,
    /// The answer to this decision.
    Answer(i64),
}

/// The holds of the two roots. Each side holds on its own: a cloud
/// root that comes back, or an answer about it, lifts no hold of the
/// local root, and the other way round.
#[derive(Clone, Debug, Default)]
struct RootHolds {
    local: Option<RootHold>,
    cloud: Option<RootHold>,
}

impl RootHolds {
    fn of(&self, side: crate::root_identity::RootSide) -> Option<&RootHold> {
        match side {
            crate::root_identity::RootSide::Local => self.local.as_ref(),
            crate::root_identity::RootSide::Cloud => self.cloud.as_ref(),
        }
    }

    fn slot(&mut self, side: crate::root_identity::RootSide) -> &mut Option<RootHold> {
        match side {
            crate::root_identity::RootSide::Local => &mut self.local,
            crate::root_identity::RootSide::Cloud => &mut self.cloud,
        }
    }

    fn set(&mut self, hold: RootHold) {
        let side = hold.side;
        *self.slot(side) = Some(hold);
    }

    fn clear(&mut self, side: crate::root_identity::RootSide) {
        *self.slot(side) = None;
    }

    /// The hold that the status names: the local one first.
    fn any(&self) -> Option<&RootHold> {
        self.local.as_ref().or(self.cloud.as_ref())
    }
}

/// Checks the cloud root, on whichever thread calls it, and carries out
/// an answer about it. With no adopted root the root is made (when the
/// backend allows) and adopted: the first contact. With one, the
/// identity at the path is read and compared. The adopted root is never
/// made again at its own place. A place that the user set since, and
/// that holds no folder, is a first contact too: the folder is made and
/// adopted there, once the profile has a record that it makes it. A
/// folder that is there already asks.
///
/// The provider works in the folder that it took last. While it holds
/// the adopted root (`holds_the_root`), a check reads the identity and
/// calls nothing that can make a folder. Otherwise a root that matches
/// is taken ([`take_the_root`]), and so is every folder that the probe
/// adopts.
///
/// `answer` is what the user answered about the root, while the
/// profile holds for that question. It acts only on the root that the
/// question was about: a root that settled another way in the meantime
/// (the adopted folder came back, another folder came or went) gets the
/// outcome of a check, and the answer is not carried out.
fn probe_cloud_root(
    provider: Arc<dyn Provider>,
    cloud_root: &str,
    adopted: Option<crate::root_identity::AdoptedCloudRoot>,
    makes_a_new_folder: bool,
    holds_the_root: bool,
    answer: Option<CloudAnswer>,
    device_id: &str,
) -> CloudRootOutcome {
    use crate::root_identity::{RootStatus, classify_cloud_probe};
    let unreachable = |error: vapor_providers::ProviderError| match error.kind {
        vapor_shared::ProviderErrorKind::Authentication => {
            CloudRootOutcome::SignInRequired(error.message)
        }
        vapor_shared::ProviderErrorKind::StoreUnavailable => {
            CloudRootOutcome::StoreUnavailable(error.message)
        }
        _ => CloudRootOutcome::Unreachable(error.message),
    };
    // Adopts the folder at the path and has the provider take it. The
    // identity is read before the folder is taken, and checked after,
    // so the provider never works in a folder other than the one that
    // the state database is about to record.
    let adopt = |make: bool| -> Result<String, CloudRootOutcome> {
        if make {
            provider
                .ensure_cloud_root(cloud_root)
                .map_err(unreachable)?;
        }
        let identity = provider
            .adopt_root(cloud_root, device_id)
            .map_err(unreachable)?
            .unwrap_or_default();
        match take_the_root(provider.as_ref(), cloud_root, &identity).map_err(unreachable)? {
            Taken::Yes => {
                logging::info(
                    "Adopted the cloud root",
                    &[
                        ("cloud_root", cloud_root.to_string()),
                        (
                            "identity",
                            if identity.is_empty() {
                                "none".to_string()
                            } else {
                                identity.clone()
                            },
                        ),
                    ],
                );
                Ok(identity)
            }
            Taken::Gone | Taken::Another(_) => Err(CloudRootOutcome::Unreachable(format!(
                "the cloud folder {cloud_root} changed while it was adopted"
            ))),
        }
    };
    let first_contact = || match adopt(true) {
        Ok(identity) => CloudRootOutcome::Ready {
            adopted: Some(identity),
        },
        Err(outcome) => outcome,
    };
    let Some(mut adopted) = adopted else {
        return first_contact();
    };
    if let Some(adopted_at) = adopted.adopted_at.as_deref().filter(|_| adopted.elsewhere) {
        match provider.same_cloud_place(adopted_at, cloud_root) {
            // Another spelling of the adopted root: no place that the
            // user set, and no folder to make there.
            Ok(same) => adopted.elsewhere = !same,
            Err(error) => return unreachable(error),
        }
    }
    let probe = match provider.root_identity(cloud_root) {
        Err(error)
            if matches!(
                error.kind,
                vapor_shared::ProviderErrorKind::Authentication
                    | vapor_shared::ProviderErrorKind::StoreUnavailable
            ) =>
        {
            return unreachable(error);
        }
        probe => probe,
    };
    // A root that was adopted with no identity is known by its place
    // alone, so a folder at another place is another folder.
    let status = match probe {
        Ok(found) if adopted.elsewhere && adopted.identity.is_empty() => RootStatus::Replaced {
            expected: String::new(),
            found,
        },
        probe => classify_cloud_probe(&adopted.identity, probe),
    };
    match status {
        RootStatus::Ready if holds_the_root => CloudRootOutcome::Ready { adopted: None },
        RootStatus::Ready => {
            match take_the_root(provider.as_ref(), cloud_root, &adopted.identity) {
                Ok(Taken::Yes) => CloudRootOutcome::Ready { adopted: None },
                // The root went away between the read and the take.
                Ok(Taken::Gone) => CloudRootOutcome::Missing,
                // Another folder took its place in that moment.
                Ok(Taken::Another(found)) => CloudRootOutcome::Replaced { found },
                Err(error) => unreachable(error),
            }
        }
        RootStatus::Missing if answer == Some(CloudAnswer::Recreate) && makes_a_new_folder => {
            match adopt(true) {
                Ok(identity) => CloudRootOutcome::Answered { identity },
                Err(outcome) => outcome,
            }
        }
        RootStatus::Missing if !makes_a_new_folder => CloudRootOutcome::Missing,
        RootStatus::Missing if adopted.elsewhere && adopted.creation_recorded => first_contact(),
        RootStatus::Missing if adopted.elsewhere => CloudRootOutcome::NewPlaceIsFree,
        RootStatus::Missing => CloudRootOutcome::Missing,
        RootStatus::Unreachable(message) => CloudRootOutcome::Unreachable(message),
        // The folder that this profile made before a stop that came
        // ahead of the record of its adoption: at a place that the user
        // set, or for the answer `recreate`.
        RootStatus::Replaced { .. }
            if adopted.elsewhere && adopted.creation_recorded && makes_a_new_folder =>
        {
            first_contact()
        }
        RootStatus::Replaced { .. }
            if answer == Some(CloudAnswer::Recreate)
                && adopted.creation_recorded
                && makes_a_new_folder =>
        {
            match adopt(false) {
                Ok(identity) => CloudRootOutcome::Answered { identity },
                Err(outcome) => outcome,
            }
        }
        RootStatus::Replaced { .. } if answer == Some(CloudAnswer::Reattach) => {
            match adopt(false) {
                Ok(identity) => CloudRootOutcome::Answered { identity },
                Err(outcome) => outcome,
            }
        }
        RootStatus::Replaced { found, .. } => CloudRootOutcome::Replaced { found },
    }
}

/// Whether a profile in `sync_mode` makes a cloud folder at a place
/// that the user set and that holds none. A `pull-only` profile does
/// not. The new folder would be an empty source of truth, and after one
/// confirmation the mirror would move every file of the device to the
/// trash. Such a profile waits and asks, as for a root that is missing.
fn makes_a_new_cloud_folder(sync_mode: vapor_shared::SyncMode) -> bool {
    sync_mode != vapor_shared::SyncMode::PullOnly
}

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Tick waker the shutdown path pings so the loop exits immediately
/// instead of sleeping out a full idle interval. Set by the running
/// multi-profile runtime. The shutdown handler runs on a dedicated
/// thread (not a raw signal context), so taking this lock is safe.
static SHUTDOWN_WAKER: Mutex<Option<Arc<TickWaker>>> = Mutex::new(None);

pub fn register_shutdown_waker(waker: Arc<TickWaker>) {
    *SHUTDOWN_WAKER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(waker);
}

pub fn request_shutdown() {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
    if let Some(waker) = SHUTDOWN_WAKER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
    {
        waker.notify();
    }
}

pub fn is_shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::SeqCst)
}

impl From<StateDbError> for DaemonRuntimeError {
    fn from(value: StateDbError) -> Self {
        Self::StateDb(value)
    }
}

/// Wakes the runtime loop out of its inter-tick sleep. Signaled by the
/// fs-event callback (via [`NotifyingRecorder`]) and by IPC control
/// requests so the daemon reacts immediately instead of waiting out the
/// poll interval, which in turn lets a fully idle daemon sleep at the
/// longer [`constants::engine::IDLE_TICK_MILLIS`] cadence.
#[derive(Debug, Default)]
pub struct TickWaker {
    signaled: Mutex<bool>,
    condvar: Condvar,
}

impl TickWaker {
    pub fn notify(&self) {
        let mut signaled = self.signaled.lock().expect("TickWaker mutex poisoned");
        *signaled = true;
        self.condvar.notify_all();
    }

    /// Blocks until notified or until `timeout` elapses, whichever comes
    /// first, then clears the signal.
    pub fn wait_timeout(&self, timeout: Duration) {
        let mut signaled = self.signaled.lock().expect("TickWaker mutex poisoned");
        if !*signaled {
            let (guard, _) = self
                .condvar
                .wait_timeout(signaled, timeout)
                .expect("TickWaker mutex poisoned");
            signaled = guard;
        }
        *signaled = false;
    }
}

/// Recorder adapter handed to the fs watcher: forwards every callback to
/// the real bounded recorder and pings the tick waker so the runtime
/// drains promptly.
struct NotifyingRecorder {
    inner: Arc<BoundedFsEventRecorder>,
    waker: Arc<TickWaker>,
}

impl FsEventRecording for NotifyingRecorder {
    fn record_event(&self, event: FsEventRecord) {
        self.inner.record_event(event);
        self.waker.notify();
    }

    fn record_error(&self, error: FsEventErrorRecord) {
        self.inner.record_error(error);
        self.waker.notify();
    }
}

/// The retry state of an answer that could not be applied.
#[derive(Debug)]
struct DecisionRetry {
    failures: usize,
    next_attempt: SystemTime,
    /// The reason last logged, so the same reason is logged once.
    last_error: Option<String>,
}

impl Default for DecisionRetry {
    fn default() -> Self {
        Self {
            failures: 0,
            next_attempt: SystemTime::UNIX_EPOCH,
            last_error: None,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RuntimeTickReport {
    pub released_deferred_reconciles: usize,
    pub drained_pending_intents: usize,
    pub stabilized_events: usize,
    /// Stabilized local events suppressed as echoes of the daemon's own
    /// local applies (loop prevention).
    pub suppressed_local_echoes: usize,
    pub durable_enqueues: usize,
    pub leased_intents: usize,
    pub started_staged_intents: usize,
    pub completed_intents: usize,
    pub requeued_intents: usize,
    /// Intents finalized as terminal failures this tick.
    pub failed_intents: usize,
    /// Strict-mirror reverts observed this tick (one-way modes).
    pub mirror_reverts: usize,
    /// Strict-mirror deletions performed this tick (one-way modes).
    pub mirror_deletes: usize,
    /// Keep-both conflict copies created this tick.
    pub conflicts: usize,
    /// The files those copies belong to, one path for each copy.
    pub conflict_paths: Vec<PathBuf>,
    /// Renames carried out as moves (server-side or local) instead of
    /// transfers.
    pub moves: usize,
    /// What this tick removed from the cloud, each with the cause.
    pub cloud_deletes: Vec<(PathBuf, &'static str)>,
    pub started_reconcile_root: Option<PathBuf>,
    pub completed_reconcile_root: Option<PathBuf>,
    pub staged_executor: StagedExecutorSnapshot,
    /// Remote changes-feed poll outcome.
    pub remote_poll: RemotePollReport,
}

/// Downloads that wait for room on this device.
#[derive(Debug)]
struct DeviceFullWait {
    /// What the status says: the reason of the last download that found
    /// no room.
    message: String,
    /// The smallest payload that found no room since the downloads last
    /// tried. A read of the room that holds it lets them try again.
    /// `None` while none has answered since, and while only writes
    /// found no room: a read cannot tell when those fit.
    smallest: Option<u64>,
}

pub struct DaemonRuntime {
    app: DaemonApp,
    sync_scope: SyncScope,
    /// Which paths are on the volume of the local root. What is on
    /// another volume syncs in no direction.
    volumes: Option<crate::volumes::VolumeBoundary>,
    /// The folders on another volume that the log already named, so a
    /// walk that meets one again says nothing.
    other_volume_dirs_reported: std::collections::BTreeSet<PathBuf>,
    /// The folders on another volume that the walk under way has met
    /// so far, over all of its slices, each with the side of its disk.
    other_volume_seen_by_walk: std::collections::BTreeMap<PathBuf, crate::volumes::DiskSide>,
    /// The folders on another volume as the walks and the checks of
    /// the disks last found them, each with nothing of the set under
    /// it. `None` until a whole-scope walk has finished.
    other_volume_folders: Option<std::collections::BTreeMap<PathBuf, crate::volumes::DiskSide>>,
    /// The folders whose cloud listing failed and that a walk set
    /// aside, so the log names each one time, and once more when it
    /// can be listed again.
    cloud_dirs_set_aside: std::collections::BTreeSet<PathBuf>,
    /// A scan that stopped for the provider and keeps its place. Every
    /// other scan of the profile waits until it ends: a scan that starts
    /// in between would take the place of its walk.
    scan_that_stopped: Option<ScanThatStopped>,
    state_db: DurableStateDb,
    recorder: Option<Arc<BoundedFsEventRecorder>>,
    debounce: DebounceLoop,
    staged_executor: StagedExecutor,
    /// How long a stop waits for the compared deletions that run
    /// ([`Self::end_compared_deletions`]).
    stop_waits_for_deletions: Duration,
    scheduler: KeyedSupersedingScheduler,
    watcher: Option<FsEventsWatcher>,
    /// Ignore-rule filter for this scope, shared with the watcher (when
    /// one runs in-process) or with the multi-profile deduplicated
    /// watcher for the same root. Consulted by the reconcile walk and
    /// the remote-change mapping so ignore rules apply symmetrically:
    /// an ignored name never syncs in either direction.
    path_filter: Option<Arc<crate::fs_events::SharedEventPathFilter>>,
    metrics_sampler: Arc<dyn MetricsSampler>,
    clock: SharedClock,
    tick_waker: Arc<TickWaker>,
    runtime_control: Option<Arc<crate::runtime_control::RuntimeControl>>,
    status_publisher: Option<Arc<dyn StatusPublisher>>,
    last_throttle_sample_inst: Option<Instant>,
    last_stale_lease_sweep_inst: Option<Instant>,
    /// Wall time of the last whole-scope scan (its start counts until
    /// one completes). Wall time, because a device that sleeps for the
    /// night is a day older when it wakes and the monotonic clock is
    /// not. Every start queues a whole-scope scan, so this starts at
    /// the start.
    last_whole_scope_scan_at: Option<SystemTime>,
    /// The names that cannot be synced which the whole-scope walk
    /// under way has met so far, over all of its slices.
    unsyncable_seen_by_walk: Vec<crate::unsyncable::UnsyncableName>,
    /// The folders that the whole-scope walk under way did not compare
    /// (it could not read or list them, or their rules were not in
    /// force), over all of its slices.
    dirs_not_compared_by_walk: Vec<PathBuf>,
    /// Why the local root cannot be read, while a walk found it so (a
    /// privacy permission the user refused, an I/O error). The run
    /// state carries it until a whole-scope walk reads the root again.
    local_root_unreadable: Option<String>,
    local_root_unreadable_this_walk: bool,
    /// The last look at the local root could not read its marker: the
    /// guards hold every lease on the root, and status says why.
    local_marker_unreadable: Option<String>,
    running_reconcile_intent_id: Option<i64>,
    /// Set while a queued reconcile was refused a start because the
    /// throttle is not idle; cleared the moment one starts. Carries
    /// the throttle reason so status can say what it waits for.
    reconcile_wait_reason: Option<String>,
    startup_reconstruction_barrier: bool,
    /// The time of the first tick: when this profile started to work.
    started_at: Option<SystemTime>,
    startup_barrier_expires_inst: Option<Instant>,
    /// The run before this one ended in order: what it held in memory
    /// only is in the durable queue. The scan of this start then finds
    /// nothing that other work has to wait for.
    stopped_cleanly: bool,
    tick_interval: Duration,
    idle_tick_interval: Duration,
    throttle_sample_interval: Duration,
    stale_lease_sweep_interval: Duration,
    startup_barrier_deadline: Duration,
    /// Local-side op-id tag store (downloads tag applied files; echo
    /// suppression reads the tags back).
    tags: OpIdTagStore,
    /// Echo cache keyed by local path (suppresses watcher echoes of
    /// downloads / local applies).
    local_echoes: SelfWriteCache,
    /// Echo cache keyed by remote path (suppresses feed echoes of
    /// uploads / remote deletes).
    remote_echoes: SelfWriteCache,
    remote_poller: RemotePoller,
    /// Inline in tests; threaded once `enable_transfer_workers` runs so
    /// the changes poll, reconcile enumerate and cloud-root retry never
    /// hold the tick thread on a network round trip.
    provider_call_mode: crate::provider_jobs::ProviderCallMode,
    /// A cloud-root ensure or identity probe started on an earlier tick.
    cloud_root_call: Option<crate::provider_jobs::ProviderCall<CloudRootOutcome>>,
    /// The answered decision that the probe in flight carries out.
    cloud_answer_call: Option<i64>,
    /// The answered decision that the next probe was started early for.
    /// Each answer gets one such probe; after that it rides on the
    /// probes of the hold, at their pace.
    cloud_answer_requested: Option<i64>,
    /// A probe carried out this answer (the decision and the identity
    /// that it adopted), and the write that records it has not landed
    /// yet. No probe runs until it lands: a check would read the folder
    /// of the answer as one that the profile never adopted.
    cloud_answer_taken: Option<(i64, String)>,
    /// The provider works in the adopted cloud root: a probe had it
    /// take that folder, and no probe since found anything else. A
    /// check then only reads the identity at the path, and calls
    /// nothing that can make a folder.
    cloud_root_taken: bool,
    /// The last probe of the cloud root found no folder at its place.
    /// Only then does a `recreate` answer record that the profile makes
    /// the folder.
    cloud_root_seen_missing: bool,
    /// Why the last probe of the cloud root got no answer: a cloud with
    /// no route to it, or a sign-in that the secret store cannot give
    /// now. The run reason names it, so a store that cannot be asked is
    /// never shown as a cloud that is away.
    cloud_root_error: Option<String>,
    /// What the secret store said when the last probe of the cloud root
    /// could not read the sign-in. While the profile waits for a
    /// sign-in, the run reason gives it: the store comes first.
    store_unavailable: Option<String>,
    /// The path of the local root as the configuration gives it, before
    /// its links are resolved. A check resolves it again: a link can get
    /// another target, and a folder other capitals.
    configured_local_root: Option<PathBuf>,
    /// The last check found that the configured path leads to this
    /// other folder, or to the same folder under another spelling. The
    /// profile syncs nothing; the daemon composes it again on that path.
    local_root_elsewhere: Option<PathBuf>,
    /// A worker that reads, makes, or adopts the local root, and what
    /// for. Every read and write of the marker's content runs there.
    local_root_call: Option<(
        LocalRootJob,
        crate::provider_jobs::ProviderCall<crate::root_identity::LocalRootLook>,
    )>,
    /// A worker carried out this answer about the local root, and the
    /// write that records it has not landed yet. No check starts until
    /// it lands: it would read the folder of the answer as one that the
    /// profile never adopted.
    local_answer_taken: Option<(i64, crate::root_identity::LocalRootLook)>,
    /// A worker that checks the disks of the profile at the pace of the
    /// root checks.
    disk_look_call: Option<crate::provider_jobs::ProviderCall<DiskLook>>,
    /// The stamp of the marker file (size and modification time) that a
    /// guard last asked a worker to read. A guard asks again only for a
    /// file that changed since.
    local_look_asked_for: Option<Option<(u64, u128)>>,
    /// A profile of the daemon has not had the first look of a worker
    /// at its local root: it syncs nothing until that look lands.
    first_local_check_pending: bool,
    /// A replaced or missing root holds the profile: nothing is leased
    /// and the status names why, until the root returns or its
    /// question is answered.
    root_holds: RootHolds,
    /// Set while the profile is in a one-way mode that the user did
    /// not acknowledge yet: the reason for status. Nothing syncs.
    one_way_hold: Option<String>,
    /// The root whose new folder still owes the one-way question: its
    /// write failed, and the next tick tries again.
    one_way_question_owed: Option<crate::root_identity::RootSide>,
    last_root_check_inst: Option<Instant>,
    /// A watcher signal asked for a whole-scope reconcile; it is
    /// queued once the next root check finds the adopted root in
    /// place.
    reconcile_after_root_check: bool,
    /// Whether the provider-side sync root has been ensured. While
    /// `false`, no work is leased and the remote feed is not polled;
    /// ingest keeps capturing intent state durably.
    cloud_root_ready: bool,
    /// The ids of the folders on the way to the cloud root, the root
    /// last, that the daemon judges this profile by: what the last run
    /// recorded, until the provider found the root here.
    known_cloud_ancestry: Vec<String>,
    /// The last run recorded that chain for this place.
    came_up_with_cloud_ancestry: bool,
    /// The provider found another chain of folders in this tick. The
    /// daemon judges it after the tick, and holds the profile when its
    /// cloud folder and the one of a neighbour hold each other, so the
    /// tick leases no work.
    cloud_ancestry_unjudged: bool,
    /// Set by the daemon while a profile before this one, on the same
    /// local folder, looks for its cloud folder for the first time: the
    /// two cannot be judged until both chains are known. The reason
    /// for the status. No work is leased meanwhile.
    neighbour_wait: Option<String>,
    /// Whether the last tick could poll the changes feed of the
    /// provider: what the feed holds back is current only while it is
    /// read.
    changes_feed_read: bool,
    /// The folder at the local root is not the one the watcher was
    /// started on: the root went away and came back, or the user
    /// reattached another folder. A watch that follows the folder, not
    /// the path (inotify), reports nothing from the new one, so the
    /// owner of the watchers starts them again.
    local_root_changed: bool,
    /// The generation of the ignore rules this runtime has reconciled
    /// for (`SharedEventPathFilter::rules_generation`).
    seen_rules_generation: u64,
    /// The number of the last ignore-rule rebuild whose landing this
    /// runtime acted on.
    seen_rules_landed: u64,
    /// How many local entries the ignore rules hid from the last
    /// whole-scope scan that finished. `None` until one has.
    ignored_paths: Option<u64>,
    /// The cloud had no room for an upload: the provider's message.
    /// Uploads wait and come back on their own; status says why until
    /// none waits any more.
    cloud_full: Option<String>,
    /// Downloads wait for room on this device. The status says so until
    /// the last of them lands.
    device_full: Option<DeviceFullWait>,
    /// The room on this device for downloads, shared by every profile of
    /// the daemon. `None` in a runtime with no reader of the room.
    device_room: Option<Arc<crate::device_room::DeviceRoom>>,
    /// The read of the room while downloads wait, and when the last
    /// look at the wait was.
    device_room_call: Option<crate::provider_jobs::ProviderCall<std::io::Result<bool>>>,
    last_device_room_look_inst: Option<Instant>,
    /// The user paused this profile. A hold that comes and goes while
    /// the pause is on (a root that went away, a full cloud) changes
    /// what the state says, and never ends the pause.
    user_paused: bool,
    /// A profile of the daemon has not had the answer of its first
    /// cloud-root probe yet. That answer is the start of the profile,
    /// not the end of an outage.
    first_cloud_probe_pending: bool,
    /// The provider of this run has the ids of the synced files and
    /// folders. It gets them when the cloud root is the folder they
    /// were read in: ready, and held for no question.
    remote_ids_restored: bool,
    /// The polls of earlier runtimes of this profile that are still
    /// out. A provider does its follow-up work inside a poll, and the
    /// provider of this run holds the same stored work: it polls only
    /// after them.
    earlier_polls: Vec<crate::remote_sync::EarlierPoll>,
    last_cloud_root_attempt_inst: Option<Instant>,
    /// When the probe of the cloud root that is on its way started.
    cloud_probe_started_inst: Option<Instant>,
    /// When the last probe that found the cloud root started. The
    /// changes feed vouches for the root only for what came after it
    /// (`RemotePoller::covers_the_root`).
    cloud_root_found: Option<Instant>,
    /// The changes feed reported a change that can move the cloud root,
    /// and no probe has found the root since: no new work is leased.
    cloud_root_in_question: bool,
    /// The provider refused the sign-in. Like an unavailable root it
    /// stops admission and the changes poll while ingest keeps
    /// recording intents; unlike one, nothing about the tree is in
    /// doubt, so release resumes the queue as it stands.
    sign_in_hold: bool,
    /// Incremental comparison walk of the currently-running reconcile.
    /// Survives slice pauses so a large tree converges across slices
    /// instead of restarting from scratch (strict mirror).
    reconcile_walker: Option<crate::reconcile_walk::ReconcileWalker>,
    /// A whole-scope reconcile was asked for while a whole-scope walk
    /// was under way. That walk passed some folders before the request,
    /// so one more runs after it.
    whole_scope_rescan_wanted: bool,
    /// Folders that appeared with an ignore file inside, and when. The
    /// files under them are reported once the rules of that file are in
    /// force; reported before, a file the rules hide would upload.
    folders_waiting_for_rules: Vec<(PathBuf, SystemTime)>,
    /// Folders a reconcile walk left for the same reason: each gets a
    /// walk of its own when the rules are in.
    walks_waiting_for_rules: Vec<PathBuf>,
    /// Cumulative strict-mirror observability counters:
    /// one-way modes must never be silent about the data they rewrite.
    mirror_revert_count: u64,
    mirror_delete_count: u64,
    /// Cumulative keep-both conflict copies created.
    conflict_count: u64,
    /// Daemon-wide activity timeline; shared across profiles.
    timeline: Option<Arc<crate::timeline::TimelineBuffer>>,
    /// Daemon-wide resource budget; shared across profiles.
    resource_budget: Arc<Mutex<crate::resource_budget::ResourceBudget>>,
    /// Daemon-wide bandwidth state (the two buckets and the measured
    /// link capacity); shared across profiles.
    bandwidth: Arc<crate::bandwidth::TransferBandwidth>,
    /// User-idle signal for the idle-boost gates. The daemon shares the
    /// host's notifier across profiles; a runtime on its own counts as
    /// always idle.
    idle_notifier: Arc<dyn vapor_platform::IdleNotifier>,
    /// Latest published ceilings + last sampled inputs.
    latest_ceilings: Option<crate::resource_budget::EffectiveCeilings>,
    last_sampled_inputs: Option<ThrottleInputs>,
    /// Last states emitted to the timeline, so transitions emit once.
    last_timeline_run_state: Option<RunState>,
    last_timeline_throttle: Option<vapor_shared::ThrottleState>,
    /// Stable device identifier. Resolved and persisted by the
    /// bootstrap; ephemeral (hostname-derived, unpersisted) in ad-hoc
    /// embeddings and tests.
    device_id: String,
    /// The resolved profile id this runtime serves. Used to attribute
    /// activity on the shared multi-profile timeline; defaults to the
    /// implicit `default` profile.
    profile_id: String,
    /// Timeline capacity captured before the first memory-pressure
    /// squeeze, so the configured limit is restored once pressure clears.
    timeline_default_entries: Option<usize>,
    /// Where a file Vapor removes on this device goes. `None` until
    /// the profile runtime attaches one; the bare fixtures unlink.
    trash: Option<Arc<crate::trash::LocalTrash>>,
    last_trash_purge_inst: Option<Instant>,
    /// The trash purge in flight, if any.
    trash_purge: Option<crate::provider_jobs::ProviderCall<usize>>,
    last_conflict_sync_inst: Option<Instant>,
    /// Bumped whenever this runtime opens or closes a decision, so the
    /// status publisher knows the open count moved without querying it
    /// on every idle tick.
    decision_changes: u64,
    /// Answers that could not be applied, by decision id: how many
    /// tries failed and when the next one is due. In memory only; a
    /// restart tries each answer again at once.
    decision_retries: std::collections::HashMap<i64, DecisionRetry>,
    /// The trash moves that answers wait for, by decision id: a folder,
    /// or an item that only a copy moves, goes on a worker.
    decision_discards:
        std::collections::HashMap<i64, crate::provider_jobs::ProviderCall<std::io::Result<()>>>,
    /// Deadline of the reconcile boost (monotonic). `vapor reconcile`
    /// starts it; while it runs, deferred reconciles release at once,
    /// whatever their not-before time.
    reconcile_boost_until_inst: Option<Instant>,
}

impl DaemonRuntime {
    pub fn start(
        sync_scope: SyncScope,
        state_db: DurableStateDb,
        provider: Box<dyn Provider>,
    ) -> Result<Self, DaemonRuntimeError> {
        Self::start_with_sampler(
            sync_scope,
            state_db,
            provider,
            Arc::new(StaticMetricsSampler::default()),
        )
    }

    pub fn start_with_sampler(
        sync_scope: SyncScope,
        state_db: DurableStateDb,
        provider: Box<dyn Provider>,
        metrics_sampler: Arc<dyn MetricsSampler>,
    ) -> Result<Self, DaemonRuntimeError> {
        Self::start_with_sampler_and_clock(
            sync_scope,
            state_db,
            provider,
            metrics_sampler,
            system_clock(),
        )
    }

    pub fn start_with_sampler_and_clock(
        sync_scope: SyncScope,
        state_db: DurableStateDb,
        provider: Box<dyn Provider>,
        metrics_sampler: Arc<dyn MetricsSampler>,
        clock: SharedClock,
    ) -> Result<Self, DaemonRuntimeError> {
        Self::start_configured(
            sync_scope,
            EventPathFilterOptions::from_config(&vapor_shared::config::VaporConfig::default()),
            state_db,
            provider,
            metrics_sampler,
            clock,
        )
    }

    /// Fully-parameterized start used by the daemon bootstrap: explicit
    /// filter options resolved from `vapor.json`.
    pub fn start_configured(
        sync_scope: SyncScope,
        filter_options: EventPathFilterOptions,
        state_db: DurableStateDb,
        provider: Box<dyn Provider>,
        metrics_sampler: Arc<dyn MetricsSampler>,
        clock: SharedClock,
    ) -> Result<Self, DaemonRuntimeError> {
        let mut runtime = Self::build(
            sync_scope,
            filter_options,
            state_db,
            provider,
            metrics_sampler,
            clock.clone(),
            true,
        )?;
        runtime.schedule_startup_reconcile(clock.now_system())?;
        Ok(runtime)
    }

    pub fn run_forever(&mut self) -> Result<(), DaemonRuntimeError> {
        let mut consecutive_tick_errors = 0u32;
        while !is_shutdown_requested() {
            match self.tick(self.clock.now_system()) {
                Ok(report) => {
                    consecutive_tick_errors = 0;
                    // Fully idle → coarser cadence; fs events and IPC
                    // requests re-arm the waker for an immediate tick.
                    let wait = if self.has_pending_work(&report) {
                        self.tick_interval
                    } else {
                        self.idle_tick_interval
                    };
                    self.tick_waker.wait_timeout(wait);
                }
                Err(error) => {
                    consecutive_tick_errors += 1;
                    logging::error(
                        "Daemon tick failed",
                        &[
                            ("error", format!("{error:?}")),
                            ("consecutive_failures", consecutive_tick_errors.to_string()),
                        ],
                    );
                    if consecutive_tick_errors >= MAX_CONSECUTIVE_TICK_ERRORS {
                        return Err(error);
                    }
                    thread::sleep(self.tick_interval);
                }
            }
        }
        let flushed = self.flush_for_shutdown(self.clock.now_system())?;
        logging::info(
            "Received shutdown signal; exiting daemon runtime loop cleanly",
            &[("intents_flushed", flushed.to_string())],
        );
        Ok(())
    }

    /// Whether anything is in flight or queued that justifies keeping the
    /// fast tick cadence. When this is false, the loop parks on the tick
    /// waker at the idle cadence instead.
    fn has_pending_work(&self, report: &RuntimeTickReport) -> bool {
        let report_saw_work = report.released_deferred_reconciles > 0
            || report.drained_pending_intents > 0
            || report.stabilized_events > 0
            || report.durable_enqueues > 0
            || report.leased_intents > 0
            || report.started_staged_intents > 0
            || report.completed_intents > 0
            || report.requeued_intents > 0
            || report.failed_intents > 0
            || report.remote_poll.enqueued_intents > 0;
        if report_saw_work
            || report.staged_executor.active_total > 0
            || report.staged_executor.owed_transfer
            || self.running_reconcile_intent_id.is_some()
            || self.scheduler.pending_count() > 0
            || !self.folders_waiting_for_rules.is_empty()
            || !self.walks_waiting_for_rules.is_empty()
        {
            return true;
        }

        // A deferred scan is work to come back for only while it can be
        // released. Held, it would keep the loop at the working cadence
        // for as long as the hold lasts.
        let scans_can_be_released = self.deferred_scans_can_be_released();
        self.recorder
            .as_ref()
            .map(|recorder| {
                recorder.with_state(|maps| {
                    maps.pending_event_count() > 0
                        || maps.pending_intent_count() > 0
                        || (scans_can_be_released && maps.deferred_reconcile_count() > 0)
                })
            })
            .unwrap_or(false)
    }

    /// Whether a scan that was put off can start when its time comes:
    /// not during a pause, a hold of the profile, or a `Suspended`
    /// throttle.
    fn deferred_scans_can_be_released(&self) -> bool {
        let snapshot = self.app.snapshot();
        snapshot.run_state != RunState::Paused
            && snapshot.throttle_state != vapor_shared::ThrottleState::Suspended
            && self.cloud_root_ready
            && self.root_holds.any().is_none()
            && !self.first_local_check_pending
            && self.local_root_elsewhere.is_none()
            && self.neighbour_wait.is_none()
            && self.one_way_hold.is_none()
            && !self.sign_in_hold
    }

    pub fn tick(&mut self, now: SystemTime) -> Result<RuntimeTickReport, DaemonRuntimeError> {
        let inputs = self.metrics_sampler.sample();
        self.tick_with_inputs(now, inputs)
    }

    /// Attach a `RuntimeControl` so the runtime tick observes IPC-driven
    /// control requests (pause / resume / flush / reconcile). The
    /// `vapor` CLI commands write into this control through the IPC
    /// service. The control also gets the tick waker so an IPC request
    /// wakes the loop immediately instead of waiting out the sleep.
    pub fn attach_control(&mut self, control: Arc<crate::runtime_control::RuntimeControl>) {
        control.set_waker(self.tick_waker.clone());
        self.runtime_control = Some(control);
    }

    /// Attach a `StatusPublisher` so consumers like the IPC service see
    /// fresh `DaemonStatusSnapshot`s after every tick. Without this, the
    /// IPC `Status` endpoint would return whatever snapshot the
    /// publisher was constructed with, i.e. it would lie about
    /// pause/throttle changes the tick loop made.
    pub fn attach_status_publisher(&mut self, publisher: Arc<dyn StatusPublisher>) {
        // Publish the current state immediately so consumers don't wait
        // until the first post-startup tick to see anything other than
        // their construction-time snapshot.
        publisher.publish(DaemonStatusSnapshot::from_app(&self.app));
        self.status_publisher = Some(publisher);
    }

    pub fn tick_with_inputs(
        &mut self,
        now: SystemTime,
        throttle_inputs: ThrottleInputs,
    ) -> Result<RuntimeTickReport, DaemonRuntimeError> {
        // Every write of the tick is one write to the log of the state
        // database. What the tick did before an error or a panic stays
        // done, as it did when each statement was a transaction of its
        // own, and the batch never outlives the tick: a profile that is
        // suspended after a panic is composed again on this database.
        //
        // A commit that fails takes every write of the tick with it,
        // while the memory of the runtime moved on (the cursor of the
        // changes feed, the changes the scheduler handed over). That
        // error has a name of its own, and the caller ends this runtime.
        //
        // An upload leaves only after the commit: the record that this
        // device writes before an upload is then on disk, whatever stops
        // the daemon while the upload is out. A file that lost a race of
        // uploads moves to its conflict name only after the commit too:
        // its name is never empty while its index row is on disk.
        self.state_db.begin_batch()?;
        self.staged_executor.hold_until_saved();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let report = self.tick_in_batch(now, throttle_inputs);
            // After the last harvest of the tick and inside its batch:
            // a provider reports the work it owes for a write before
            // the transfer ends, so the record is saved with the sync
            // index row of that transfer. Also after a tick that
            // failed: what it harvested before the failure stays
            // written.
            let saved = crate::follow_ups::save(&mut self.state_db, self.app.provider(), now);
            let report = report?;
            saved?;
            Ok(report)
        }));
        let committed = self.state_db.commit_batch();
        match outcome {
            Ok(report) => {
                if let Err(error) = committed {
                    self.staged_executor.discard_held();
                    return Err(DaemonRuntimeError::TickNotSaved(error));
                }
                self.staged_executor.release_after_save(
                    &self.state_db,
                    self.sync_scope.local_root.as_deref(),
                    &mut self.local_echoes,
                    &self.tags,
                );
                report
            }
            Err(panic) => {
                self.staged_executor.discard_held();
                std::panic::resume_unwind(panic)
            }
        }
    }

    fn tick_in_batch(
        &mut self,
        now: SystemTime,
        throttle_inputs: ThrottleInputs,
    ) -> Result<RuntimeTickReport, DaemonRuntimeError> {
        // The daemon judged the chain of the tick before.
        self.cloud_ancestry_unjudged = false;
        self.apply_pending_control_requests(now)?;
        self.sample_throttle_inputs(now, throttle_inputs);
        self.queue_whole_scope_scan_when_due(now)?;
        self.reload_path_filter_if_requested(now)?;
        self.sweep_stale_leases_if_due(now)?;
        self.purge_trash_if_due(now);
        self.retry_cloud_root_if_needed(now)?;
        self.clear_cloud_full_if_over(now)?;
        self.look_at_device_room(now)?;
        self.check_roots_if_due(now)?;
        self.apply_resolved_decisions(now)?;
        self.sync_conflict_decisions(now)?;
        if let Some(side) = self.one_way_question_owed {
            self.ask_for_the_mirror_again(side, now);
        }
        if self.one_way_hold.is_some() {
            self.release_one_way_hold_if_acknowledged(now)?;
        }

        self.note_cloud_ancestry(now)?;
        let (stabilized_events, suppressed_local_echoes) = self.stabilize_events(now);

        // Pause semantics ("stops admitting new work"): ingest, debounce,
        // and the durable flush keep running so intent state is never
        // lost, and work already in flight runs to completion, but no
        // new work is released or leased while paused. An unavailable
        // cloud root blocks the same way.
        let paused = self.app.snapshot().run_state == RunState::Paused
            || !self.cloud_root_ready
            || self.root_holds.any().is_some()
            || self.cloud_root_in_question
            || self.first_local_check_pending
            || self.local_root_elsewhere.is_some()
            || self.cloud_ancestry_unjudged
            || self.neighbour_wait.is_some()
            || self.one_way_hold.is_some()
            || self.sign_in_hold
            // The ignore files of the tree are not read yet: a name
            // they hide must not be polled, walked, or leased as work.
            || self
                .path_filter
                .as_ref()
                .is_some_and(|filter| !filter.rules_ready());
        // The provider of this run knows no id yet. It gets the ids of
        // the synced files and folders before the first poll and the
        // first listing, so its feed can say which path a rename or a
        // deletion is about. They are the ids of one cloud root: while
        // the root waits for an answer (it is missing, or another
        // folder is at its path) the provider gets none, and an answer
        // that takes another folder drops them.
        if !paused && !self.remote_ids_restored {
            crate::remote_ids::restore(
                &self.state_db,
                self.app.provider(),
                self.sync_scope.local_root.as_deref(),
            )?;
            crate::follow_ups::note_lost_uploads(
                &self.state_db,
                self.app.provider(),
                self.sync_scope.local_root.as_deref(),
            )?;
            self.remote_ids_restored = true;
        }
        let mut report = RuntimeTickReport {
            released_deferred_reconciles: if paused {
                0
            } else {
                self.release_ready_deferred_reconciles(now)
            },
            drained_pending_intents: self.drain_pending_intents(),
            stabilized_events,
            suppressed_local_echoes,
            durable_enqueues: self.flush_scheduler_to_durable_queue()?,
            ..RuntimeTickReport::default()
        };

        // Remote→local ingest: poll the provider changes feed on its
        // throttle-aware cadence and durably enqueue surviving changes.
        // Requires an ensured cloud root; a paused daemon also skips
        // polling (nothing would be leased anyway) but keeps every
        // already-enqueued intent durable. A poll of an earlier runtime
        // of this profile that is still out can do the follow-up work
        // that the provider of this run holds too: this runtime polls
        // after it, and syncs the changes of the device meanwhile.
        self.earlier_polls.retain_mut(|poll| !poll.ended());
        let feed_open = self.cloud_root_ready && !paused && self.earlier_polls.is_empty();
        self.changes_feed_read = feed_open
            && self.app.snapshot().throttle_state != vapor_shared::ThrottleState::Suspended
            && self.app.remote_poll_allowed();
        if feed_open {
            report.remote_poll = self.remote_poller.poll_if_due(
                &mut self.app,
                &mut self.state_db,
                crate::remote_sync::PollEnv {
                    remote_echoes: &mut self.remote_echoes,
                    local_echoes: &mut self.local_echoes,
                    tags: Some(&self.tags),
                    local_root: self.sync_scope.local_root.as_deref(),
                    path_filter: self.path_filter.as_deref(),
                    sync_mode: self.sync_scope.sync_mode,
                    volumes: self.volumes.as_ref(),
                },
                &self.clock,
                now,
                &self.provider_call_mode,
            )?;
            report.mirror_reverts += report.remote_poll.mirror_reverts;
            report.mirror_deletes += report.remote_poll.mirror_deletes;
            report.moves += report.remote_poll.renamed_on_device;
            if report.remote_poll.observed_changes > 0 {
                // The cloud is busy: the next change is likely near.
                self.remote_poller.note_activity(self.clock.now());
            }
            if report.remote_poll.sign_in_refused
                && let Some(message) = self.remote_poller.take_refused_sign_in()
            {
                self.mark_sign_in_required(&message, now);
            }
            if report.remote_poll.root_changed {
                self.probe_the_cloud_root_now(now)?;
                // A probe that landed at once can have found another
                // chain of folders.
                self.note_cloud_ancestry(now)?;
            }
            if report.remote_poll.name_collisions > 0
                && let Some(timeline) = &self.timeline
            {
                for (wanted, existing) in self.remote_poller.take_name_collisions() {
                    timeline.push(
                        constants::timeline::KIND_COLLISION,
                        self.profile_id.clone(),
                        name_collision_message(&wanted, &existing),
                        now,
                    );
                }
            }
            self.mirror_revert_count += report.remote_poll.mirror_reverts as u64;
            self.mirror_delete_count += report.remote_poll.mirror_deletes as u64;
        }

        // A report of the feed put the root in question in this tick,
        // or its probe held the root, or the feed refused the sign-in:
        // no new work is leased. In the daemon the probe runs on a
        // worker, and the root stays in question until it lands.
        let paused = paused
            || !self.cloud_root_ready
            || self.root_holds.any().is_some()
            || self.cloud_root_in_question
            || self.cloud_ancestry_unjudged
            || self.sign_in_hold;

        // One view of the renames in flight for the whole tick.
        let mut move_hints = crate::executor::MoveHints::default();
        let local_changes_pending = self.scheduler.pending_count() > 0
            || self
                .recorder
                .as_ref()
                .is_some_and(|recorder| recorder.with_state(|maps| maps.pending_event_count() > 0));
        let remote_changes_pending = self.remote_poller.more_changes_expected();
        // A provider with no feed has nothing that reports a removal.
        let cloud_removals_settle_in = self
            .app
            .provider()
            .capabilities()
            .supports_remote_changes_feed
            .then(|| self.remote_poller.removals_settle_in(self.clock.now()))
            .flatten();
        let started_at = *self.started_at.get_or_insert(now);
        let staged_report = {
            let mut env = ExecutionEnv {
                local_root: self.sync_scope.local_root.as_deref(),
                cloud_root: Some(self.sync_scope.cloud_root.as_str()),
                sync_mode: self.sync_scope.sync_mode,
                device_id: &self.device_id,
                profile_id: &self.profile_id,
                hash_algorithm: self.app.provider().content_hash_algorithm(),
                bandwidth: &self.bandwidth,
                move_hints: &mut move_hints,
                tags: &self.tags,
                local_echoes: &mut self.local_echoes,
                remote_echoes: &mut self.remote_echoes,
                trash: self.trash.as_ref(),
                device_room: self.device_room.as_ref(),
                local_changes_pending,
                remote_changes_pending,
                cloud_removals_settle_in,
                started_at,
                path_filter: self.path_filter.as_deref(),
                volumes: self.volumes.as_ref(),
            };
            self.staged_executor.let_owed_transfers_start(!paused);
            self.staged_executor
                .advance(&mut self.app, &mut self.state_db, &mut env, now)?
        };
        self.take_executor_report(staged_report, &mut report, now)?;

        if let Some(reconcile_intent_id) = self.running_reconcile_intent_id {
            // A running reconcile performs one bounded chunk of real
            // comparison work per tick, then answers to the controller's
            // slice/throttle checkpoint. The walker survives pauses so a
            // large tree converges across slices instead of restarting.
            match self.process_reconcile_walk(now) {
                Err(walk_error) => {
                    use crate::reconcile_walk::WalkError;
                    let listing_failed = match &walk_error {
                        WalkError::Provider(provider_error)
                            if provider_error.kind
                                == vapor_shared::ProviderErrorKind::CloudRootUnavailable =>
                        {
                            // Not a walk bug: the cloud root itself
                            // vanished. Block admission and let the
                            // ensure-retry loop recreate it instead of
                            // retrying the walk forever.
                            self.mark_cloud_root_unavailable(&provider_error.message, now);
                            None
                        }
                        WalkError::Provider(provider_error)
                            if provider_error.kind
                                == vapor_shared::ProviderErrorKind::Authentication =>
                        {
                            self.mark_sign_in_required(&provider_error.message, now);
                            None
                        }
                        WalkError::Provider(provider_error) => Some(provider_error.clone()),
                        WalkError::StateDb(_) => {
                            logging::warning(
                                "Reconcile comparison walk failed; yielding and retrying later",
                                &[("error", format!("{walk_error:?}"))],
                            );
                            None
                        }
                    };
                    self.forget_the_walk();
                    // Only the queue row says when the scan runs again.
                    if let Some(root) = self.app.abort_reconcile(&mut self.scheduler, now) {
                        self.scheduler.discard_pending(&root);
                    }
                    match listing_failed {
                        Some(error) => {
                            self.retry_the_scan_later(reconcile_intent_id, &error, None, now)?
                        }
                        None => self.requeue_runtime_intent(
                            reconcile_intent_id,
                            now + blocked_intent_requeue_delay(),
                            "reconcile comparison walk failed; will retry",
                        )?,
                    }
                    self.running_reconcile_intent_id = None;
                    report.requeued_intents += 1;
                }
                Ok(walk_done) => {
                    // A walk that stopped for the provider ends its slice
                    // as any slice does: what the slice found is taken in
                    // first, and the scan then waits for its retry.
                    let mut stop = None;
                    if let Some(walker) = self.reconcile_walker.as_mut() {
                        stop = walker.take_stop();
                        let (mirror_reverts, mirror_deletes) = walker.take_mirror_deltas();
                        report.mirror_reverts += mirror_reverts;
                        report.mirror_deletes += mirror_deletes;
                        self.mirror_revert_count += mirror_reverts as u64;
                        self.mirror_delete_count += mirror_deletes as u64;
                        let mismatches = walker.take_type_mismatches();
                        let unsyncable = walker.take_unsyncable_names();
                        let whole_scope = walker.is_whole_scope();
                        let collisions = walker.take_name_collisions();
                        // A folder that was not read was not compared:
                        // it is walked again later, sooner than the
                        // daily whole-scope scan.
                        let retry_at = now
                            + Duration::from_secs(
                                constants::engine::RECONCILE_UNREADABLE_RETRY_SECONDS,
                            );
                        let unreadable_dirs = walker.take_unreadable_dirs();
                        let unlisted_dirs = walker.take_unlisted_dirs();
                        let waiting_for_rules = walker.take_dirs_waiting_for_rules();
                        let left_out = walker.take_entries_left_out();
                        if whole_scope {
                            self.dirs_not_compared_by_walk.extend(
                                unreadable_dirs
                                    .iter()
                                    .map(|(directory, _)| directory)
                                    .chain(unlisted_dirs.iter().map(|(directory, _)| directory))
                                    .chain(&waiting_for_rules)
                                    .chain(&left_out)
                                    .cloned(),
                            );
                        }
                        self.walks_waiting_for_rules.extend(waiting_for_rules);
                        for (folder, side) in walker.take_other_volume_dirs() {
                            report_other_volume_folder(
                                &mut self.other_volume_dirs_reported,
                                &self.sync_scope,
                                &folder,
                                side,
                            );
                            self.other_volume_seen_by_walk.insert(folder, side);
                        }
                        // The root itself: nothing under it can sync,
                        // and status has to say why.
                        if let Some((root, kind)) = unreadable_dirs.iter().find(|(directory, _)| {
                            self.sync_scope.local_root.as_ref() == Some(directory)
                        }) {
                            let reason = if *kind == std::io::ErrorKind::PermissionDenied {
                                format!(
                                    "cannot read {}: permission denied; {}",
                                    root.display(),
                                    constants::FOLDER_ACCESS_HINT
                                )
                            } else {
                                format!("cannot read {}: {kind}", root.display())
                            };
                            if self.app.snapshot().run_state != RunState::Paused {
                                self.app.set_run_state(RunState::Error, reason.clone());
                            }
                            self.local_root_unreadable = Some(reason);
                            self.local_root_unreadable_this_walk = true;
                        }
                        // A folder that is gone from this device is not
                        // one that cannot be read: there is nothing to
                        // wait for. Its walk runs now and ends at once
                        // when the cloud has none either, in place of a
                        // marker that sits in the queue for minutes.
                        let unreadable: Vec<_> = unreadable_dirs
                            .into_iter()
                            .map(|(directory, _)| {
                                // Only "no such folder" means gone. A
                                // folder that cannot be looked at (no
                                // permission on the way to it) is the
                                // other case, and its walk waits.
                                let gone =
                                    std::fs::symlink_metadata(&directory).is_err_and(|error| {
                                        error.kind() == std::io::ErrorKind::NotFound
                                    });
                                let at = if gone { now } else { retry_at };
                                (directory, PendingIntentKind::ReconcileSubtree, at)
                            })
                            .collect();
                        if !unreadable.is_empty() {
                            self.state_db.enqueue_intents_coalesced(
                                &unreadable,
                                crate::safeguards::IntentSource::ReconcileBacklog,
                            )?;
                            logging::info(
                                "Queued another walk of the folders that could not be read",
                                &[("folders", unreadable.len().to_string())],
                            );
                        }
                        // The walk renamed these on this device, for a
                        // name or a place that the cloud changed. The
                        // watcher reports each one as the old path
                        // leaving and the new one coming.
                        for (old_path, new_path) in walker.take_renamed() {
                            self.local_echoes.record_rename(&old_path, &new_path, now);
                            report.moves += 1;
                        }
                        self.queue_walks_of_cloud_dirs_set_aside(unlisted_dirs, now)?;
                        for path in mismatches {
                            self.open_type_mismatch_decision(&path, now)?;
                        }
                        // Each slice of a walk asks about the names it
                        // met. Which questions to withdraw is known only
                        // when the whole scope was walked: a slice saw a
                        // part of the tree, and a name it did not see
                        // is not a name that is gone.
                        self.reconcile_unsyncable_names(&unsyncable, false, now)?;
                        if whole_scope {
                            self.unsyncable_seen_by_walk.extend(unsyncable);
                        }
                        if let Some(timeline) = &self.timeline {
                            for (wanted, existing) in collisions {
                                timeline.push(
                                    constants::timeline::KIND_COLLISION,
                                    self.profile_id.clone(),
                                    name_collision_message(&wanted, &existing),
                                    now,
                                );
                            }
                        }
                    }
                    if let Some(stop) = stop {
                        self.hold_the_scan_that_stopped(reconcile_intent_id, stop, now)?;
                        report.requeued_intents += 1;
                    } else if walk_done {
                        // A finished walk completes regardless of the slice
                        // checkpoint: there is nothing left to slice, and
                        // yielding here would re-lease the done walk every
                        // tick (spinning forever under a coarse clock while
                        // holding the startup barrier up and starving every
                        // non-reconcile intent behind it).
                        if let Some(completed_root) = self.complete_running_reconcile()? {
                            let ignored = self
                                .reconcile_walker
                                .as_mut()
                                .map(|walker| walker.take_ignored_local_entries());
                            let set_aside_listed = self
                                .reconcile_walker
                                .as_mut()
                                .map(|walker| walker.take_set_aside_dirs_listed())
                                .unwrap_or_default();
                            self.forget_the_walk();
                            self.state_db.complete_leased(reconcile_intent_id)?;
                            self.running_reconcile_intent_id = None;
                            let seen = std::mem::take(&mut self.unsyncable_seen_by_walk);
                            self.settle_other_volume_folders(&completed_root);
                            // The walk of a folder that was set aside
                            // listed it: it ended with no error.
                            if self.cloud_dirs_set_aside.remove(&completed_root) {
                                logging::info(
                                    "A cloud folder that was set aside can be listed again; it syncs",
                                    &[("folder", completed_root.display().to_string())],
                                );
                            }
                            if self.sync_scope.local_root.as_ref() == Some(&completed_root) {
                                self.reconcile_unsyncable_names(&seen, true, now)?;
                                self.settle_cloud_dirs_set_aside(set_aside_listed, now)?;
                                self.dirs_not_compared_by_walk.clear();
                                self.last_whole_scope_scan_at = Some(now);
                                self.ignored_paths = ignored;
                                // A whole-scope walk that ended without
                                // reporting the root unreadable read it.
                                if !std::mem::take(&mut self.local_root_unreadable_this_walk)
                                    && self.local_root_unreadable.take().is_some()
                                {
                                    self.restore_run_state_after_root_recovery(
                                        "local root is readable again",
                                    );
                                }
                                if std::mem::take(&mut self.whole_scope_rescan_wanted) {
                                    // The merge flag stays for the walk
                                    // that follows: the request may be
                                    // the one that set it.
                                    self.state_db
                                        .enqueue_startup_reconcile_intent(&completed_root, now)?;
                                    logging::info(
                                        "A whole-scope reconcile was requested while one walked; walking once more",
                                        &[("root", completed_root.display().to_string())],
                                    );
                                } else {
                                    // The merge flag covers one whole-scope walk.
                                    self.state_db.delete_state(
                                        constants::state::MERGE_WITHOUT_DELETIONS_KEY,
                                    )?;
                                }
                                if self.startup_reconstruction_barrier {
                                    self.startup_reconstruction_barrier = false;
                                    self.startup_barrier_expires_inst = None;
                                }
                            }
                            report.completed_intents += 1;
                            report.completed_reconcile_root = Some(completed_root);
                        } else {
                            // The controller lost the running reconcile:
                            // abort defensively so the durable intent can
                            // retry instead of wedging leased.
                            self.forget_the_walk();
                            self.app.abort_reconcile(&mut self.scheduler, now);
                            self.requeue_runtime_intent(
                                reconcile_intent_id,
                                now + blocked_intent_requeue_delay(),
                                "reconcile completed its walk without a controller; will retry",
                            )?;
                            self.running_reconcile_intent_id = None;
                            report.requeued_intents += 1;
                        }
                    } else if self
                        .app
                        .checkpoint_reconcile(&mut self.scheduler, now)
                        .is_some()
                    {
                        // A walk that used its slice on the tick thread
                        // gives the next tick to other work. One that
                        // waits for a listing used none of it: it is
                        // due at once, so the tick that the listing
                        // wakes goes on with the walk. With a wait for
                        // the timer of the loop after each slice, a
                        // walk of a cloud API took a second a folder.
                        //
                        // A scan holds a planner slot and a read token.
                        // It takes them back in this tick only when
                        // that leaves one of each for other work: in a
                        // throttle state with one read token, a walk
                        // that never let go would keep every hash, and
                        // so every upload, waiting until it ends.
                        let waits_for_a_listing = self
                            .reconcile_walker
                            .as_ref()
                            .is_some_and(|walker| walker.waits_for_a_listing());
                        let gate = self.app.workgate_snapshot();
                        let leaves_room = gate.available_planner_workers() > 1
                            && gate.available_read_tokens() > 1;
                        let due = if waits_for_a_listing && leaves_room {
                            now
                        } else {
                            now + self.tick_interval
                        };
                        self.requeue_runtime_intent(
                            reconcile_intent_id,
                            due,
                            "reconcile yielded for next safe slice",
                        )?;
                        self.running_reconcile_intent_id = None;
                        report.requeued_intents += 1;
                    }
                }
            }
        }

        let started_intent_ids = if paused {
            Vec::new()
        } else {
            self.process_ready_queue(now, &mut report)?
        };
        let mut admission_report = crate::executor::StagedExecutorReport::default();
        {
            let mut env = ExecutionEnv {
                local_root: self.sync_scope.local_root.as_deref(),
                cloud_root: Some(self.sync_scope.cloud_root.as_str()),
                sync_mode: self.sync_scope.sync_mode,
                device_id: &self.device_id,
                profile_id: &self.profile_id,
                hash_algorithm: self.app.provider().content_hash_algorithm(),
                bandwidth: &self.bandwidth,
                move_hints: &mut move_hints,
                tags: &self.tags,
                local_echoes: &mut self.local_echoes,
                remote_echoes: &mut self.remote_echoes,
                trash: self.trash.as_ref(),
                device_room: self.device_room.as_ref(),
                local_changes_pending,
                remote_changes_pending,
                cloud_removals_settle_in,
                started_at,
                path_filter: self.path_filter.as_deref(),
                volumes: self.volumes.as_ref(),
            };
            if !started_intent_ids.is_empty() {
                // Freshly-leased intents start planning in their lease
                // tick: without this pass every file would pay one full
                // tick of dead latency between admission and its planner.
                self.staged_executor.advance_intents(
                    &mut self.app,
                    &mut self.state_db,
                    &mut env,
                    now,
                    &started_intent_ids,
                    &mut admission_report,
                )?;
            }
            // After the admission: a scan that it started had the first
            // free planner place. A probe in work goes on in a pause.
            self.staged_executor
                .send_waiting_probes(&mut self.app, &env);
        }
        if !started_intent_ids.is_empty() {
            self.take_executor_report(admission_report, &mut report, now)?;
        }

        report.staged_executor = self.staged_executor.snapshot();
        self.emit_timeline_events(&report, now);

        if let Some(publisher) = self.status_publisher.as_ref() {
            publisher.publish(DaemonStatusSnapshot::from_app(&self.app));
        }

        Ok(report)
    }

    /// Adds what a pass of the staged executor did to the report of the
    /// tick and to the counts of the runtime, and acts on what it found.
    /// The pass of the tick and the pass that starts the intents leased
    /// in the tick both land transfers, so both go through here.
    fn take_executor_report(
        &mut self,
        executor_report: crate::executor::StagedExecutorReport,
        report: &mut RuntimeTickReport,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        if executor_report.completed > 0 {
            // This device is syncing: another device may answer soon.
            self.remote_poller.note_activity(self.clock.now());
        }
        if executor_report.remote_change_expected {
            // An intent waits for the feed to say where a cloud object
            // went.
            self.remote_poller.request_immediate_poll();
        }
        report.completed_intents += executor_report.completed;
        report.requeued_intents += executor_report.retried;
        report.failed_intents += executor_report.failed;
        report.mirror_deletes += executor_report.mirror_deletes;
        self.mirror_delete_count += executor_report.mirror_deletes as u64;
        report.mirror_reverts += executor_report.mirror_reverts;
        self.mirror_revert_count += executor_report.mirror_reverts as u64;
        report.conflicts += executor_report.conflict_paths.len();
        self.conflict_count += executor_report.conflict_paths.len() as u64;
        report.conflict_paths.extend(executor_report.conflict_paths);
        report.moves += executor_report.moves;
        report.cloud_deletes.extend(executor_report.cloud_deletes);
        if executor_report.cloud_root_unavailable > 0 {
            self.mark_cloud_root_unavailable("a provider transfer reported the root missing", now);
        }
        if executor_report.local_root_suspect || executor_report.cloud_root_suspect {
            self.last_root_check_inst = None;
        }
        if executor_report.cloud_root_suspect {
            // The cloud side is checked at once too, not at its cadence.
            self.last_cloud_root_attempt_inst = None;
        }
        if let Some(message) = &executor_report.cloud_storage_full {
            self.mark_cloud_full(message, now);
        }
        if let Some((message, size)) = &executor_report.device_full {
            self.mark_device_full(message, *size, now);
        }
        self.tell_what_the_trash_gave(now);
        // A download that was leased waits no more. The state says so at
        // once, not at the next read of the room. An upload that went up
        // ends the wait for room in the cloud the same way.
        self.end_device_full_wait_if_over(now)?;
        self.clear_cloud_full_if_over(now)?;
        self.reconcile_unsyncable_names(&executor_report.unsyncable_names, false, now)?;
        if let Some(message) = &executor_report.authentication_required {
            self.mark_sign_in_required(message, now);
        }
        Ok(())
    }

    /// Whether a reconcile walk has to wait for the changes feed: the
    /// provider has a feed, a poll may run now, and the poller has no
    /// cursor that a poll confirmed. Without a feed, or while no poll
    /// may run, there is nothing to wait for.
    fn walk_waits_for_cursor(&mut self) -> bool {
        self.remote_poller.awaits_cursor()
            && self.cloud_root_ready
            && self.sync_scope.local_root.is_some()
            && self
                .app
                .provider()
                .capabilities()
                .supports_remote_changes_feed
            && self.app.remote_poll_allowed()
    }

    /// Moves an ignore-rule rebuild forward (an ignore file changed, or
    /// a rule key in `vapor.json`). The tree walk and the compilation
    /// run on a worker; the rules in force stay until the new ones are
    /// in. When the new rules decide a path another way, a whole-scope
    /// reconcile follows: a file the old rules hid is in scope now, and
    /// nothing else would notice it until it changes.
    fn reload_path_filter_if_requested(
        &mut self,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        let Some(path_filter) = self.path_filter.clone() else {
            return Ok(());
        };
        path_filter.drive_rebuild(&self.provider_call_mode);
        // Profiles with one local root share the filter, and any of
        // them can be the one whose call puts a rebuild in force. So
        // each one reads the number of the last rebuild that landed. A
        // rebuild that failed lands nothing: the folders keep waiting,
        // and the filter tries again.
        let landed = path_filter.rebuilds_landed();
        if landed != self.seen_rules_landed {
            self.seen_rules_landed = landed;
            for (folder, observed_at) in std::mem::take(&mut self.folders_waiting_for_rules) {
                let reported = self.report_subtree_events(&folder, observed_at);
                logging::info(
                    "Reported the children of a directory that appeared with ignore rules of its own",
                    &[
                        ("path", folder.display().to_string()),
                        ("files", reported.to_string()),
                    ],
                );
            }
            let mut walks = std::mem::take(&mut self.walks_waiting_for_rules);
            walks.sort();
            walks.dedup();
            if !walks.is_empty() {
                let batch: Vec<_> = walks
                    .into_iter()
                    .map(|folder| (folder, PendingIntentKind::ReconcileSubtree, now))
                    .collect();
                self.state_db.enqueue_intents_coalesced(
                    &batch,
                    crate::safeguards::IntentSource::ReconcileBacklog,
                )?;
                logging::info(
                    "Queued a walk of the folders that waited for their ignore rules",
                    &[("folders", batch.len().to_string())],
                );
            }
        }
        let generation = path_filter.rules_generation();
        if generation != self.seen_rules_generation {
            self.seen_rules_generation = generation;
            logging::info(
                "The ignore rules changed; a whole-scope reconcile syncs what they freed",
                &[],
            );
            self.enqueue_whole_scope_reconcile(now)?;
        }
        Ok(())
    }

    /// Keeps one `conflict` decision per conflicted file, listing every
    /// version: a file with copies gets its question, a question whose
    /// versions changed is rewritten in place, and a question with no
    /// copy left (resolved in the Finder, on another device, or through
    /// `vapor decisions resolve`) closes. Runs on its own cadence, and
    /// not while the throttle is `Suspended`.
    fn sync_conflict_decisions(&mut self, now: SystemTime) -> Result<(), DaemonRuntimeError> {
        let now_inst = self.clock.now();
        let interval = Duration::from_secs(constants::conflict::DECISION_SYNC_SECONDS);
        let due = self
            .last_conflict_sync_inst
            .map(|last| now_inst.saturating_duration_since(last) >= interval)
            .unwrap_or(true);
        if !due || self.app.snapshot().throttle_state == vapor_shared::ThrottleState::Suspended {
            return Ok(());
        }
        self.last_conflict_sync_inst = Some(now_inst);

        let originals: std::collections::BTreeSet<PathBuf> = self
            .state_db
            .conflict_copy_paths()?
            .iter()
            .filter(|copy| copy.is_file())
            .filter_map(|copy| crate::conflict::original_path(copy))
            .collect();
        let trash_enabled = self
            .trash
            .as_ref()
            .is_none_or(|trash| trash.settings().enabled);
        let mut asked = std::collections::BTreeSet::new();
        for decision in self.state_db.decisions(false)? {
            if decision.kind != constants::decision::KIND_CONFLICT {
                continue;
            }
            let Some(original) = decision.path.clone() else {
                continue;
            };
            let conflict = match crate::conflict::Conflict::find(&original) {
                Ok(found) => found,
                Err(error) => {
                    // Cannot look (an unplugged drive): the question
                    // stands until the folder can be read again.
                    logging::debug(
                        "Cannot list a conflicted file's folder; leaving its question as it is",
                        &[
                            ("decision_id", decision.id.to_string()),
                            ("error", error.to_string()),
                        ],
                    );
                    asked.insert(original);
                    continue;
                }
            };
            let Some(conflict) = conflict else {
                self.withdraw_decision(decision.id, now)?;
                logging::info(
                    "Closed a conflict question: no copy is left",
                    &[("decision_id", decision.id.to_string())],
                );
                continue;
            };
            let fresh = crate::conflict::question(&conflict, &self.device_id, trash_enabled);
            if fresh.options != decision.options
                || fresh.question != decision.question
                || fresh.evidence != decision.evidence
            {
                self.state_db.update_open_decision(
                    decision.id,
                    &fresh.question,
                    &fresh.options,
                    &fresh.evidence,
                )?;
            }
            asked.insert(conflict.original);
        }
        // An answer the CLI is applying keeps its versions for a moment;
        // asking again would duplicate the question.
        for decision in self.state_db.resolved_unapplied_decisions()? {
            if decision.kind == constants::decision::KIND_CONFLICT
                && let Some(original) = decision.path
            {
                asked.insert(original);
            }
        }

        let mut opened = Vec::new();
        for original in originals.difference(&asked) {
            // A keep-both moves this device's edit aside before the
            // cloud's version lands under the name; ask once both are
            // there. While the name is still empty, a copy made by
            // answering a file/folder clash with `keep-both` is that
            // answer (the folder is on its way), not a question.
            if !original.exists() {
                let landing = !self.state_db.queued_kinds_at(original)?.is_empty();
                let kept_both = self.state_db.decision_answered(
                    crate::type_mismatch::DECISION_KIND,
                    original,
                    crate::type_mismatch::OPTION_KEEP_BOTH,
                )?;
                if landing || kept_both {
                    continue;
                }
            }
            let Ok(Some(conflict)) = crate::conflict::Conflict::find(original) else {
                continue;
            };
            // With no file under the original name, only a copy that
            // this device made is a conflict to ask about. A file that
            // came with such a name from elsewhere (an export, another
            // tool, a device whose original is long gone) is a file.
            if conflict.versions.iter().all(|version| {
                version
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(crate::conflict::parse_conflict_copy_name)
                    .is_some_and(|copy| copy.device_id != self.device_id)
            }) {
                continue;
            }
            let asking = crate::conflict::question(&conflict, &self.device_id, trash_enabled);
            opened.push(self.state_db.create_decision(
                constants::decision::KIND_CONFLICT,
                crate::state_db::DecisionScope::Path,
                Some(original),
                &asking.question,
                &asking.options,
                &asking.evidence,
                now,
            )?);
        }
        if !opened.is_empty() {
            logging::info(
                "Asked which version of a conflicted file stays",
                &[
                    ("profile_id", self.profile_id.clone()),
                    ("questions", opened.len().to_string()),
                ],
            );
            self.announce_decisions(&opened, now);
        }
        Ok(())
    }

    /// Drops managed-trash entries past their retention, at startup and
    /// then on a slow cadence. A directory scan of the trash, cheap at
    /// the cadence and only while the daemon is otherwise ticking.
    fn purge_trash_if_due(&mut self, now: SystemTime) {
        if let Some(purged) = self.trash_purge.as_mut().and_then(|call| call.take()) {
            self.trash_purge = None;
            match purged {
                Ok(0) => {}
                Ok(purged) => logging::info(
                    "Purged expired trash entries",
                    &[
                        ("profile_id", self.profile_id.clone()),
                        ("purged", purged.to_string()),
                    ],
                ),
                Err(panic) => logging::warning(
                    "The trash purge failed; it runs again at the next interval",
                    &[("error", panic)],
                ),
            }
        }
        let Some(trash) = &self.trash else {
            return;
        };
        let now_inst = self.clock.now();
        let interval = Duration::from_secs(constants::trash::PURGE_INTERVAL_SECONDS);
        let due = self
            .last_trash_purge_inst
            .map(|last| now_inst.saturating_duration_since(last) >= interval)
            .unwrap_or(true);
        if !due || self.trash_purge.is_some() {
            return;
        }
        self.last_trash_purge_inst = Some(now_inst);
        // Removing a discarded tree is disk work that grows with the
        // tree: it runs on a worker, and a later tick logs the count.
        self.trash_purge = Some(crate::provider_jobs::ProviderCall::start(
            &self.provider_call_mode,
            "trash-purge",
            trash.purge_job(now),
        ));
    }

    /// Periodic in-run recovery of leases that exceeded the lease
    /// timeout (an orphaned execution). Startup recovery handles dead
    /// processes; this sweep handles a lease lost *within* a live run.
    fn sweep_stale_leases_if_due(&mut self, now: SystemTime) -> Result<(), DaemonRuntimeError> {
        let now_inst = self.clock.now();
        let due = self
            .last_stale_lease_sweep_inst
            .map(|last| now_inst.saturating_duration_since(last) >= self.stale_lease_sweep_interval)
            .unwrap_or(true);
        if !due {
            return Ok(());
        }

        self.last_stale_lease_sweep_inst = Some(now_inst);
        // Renew the leases the executor still holds so an in-flight large
        // transfer (or a Suspended stall longer than the lease timeout) is
        // not reclaimed as "orphaned" and duplicated.
        let mut live_ids = self.staged_executor.active_intent_ids();
        if let Some(reconcile_id) = self.running_reconcile_intent_id {
            live_ids.push(reconcile_id);
        }
        self.state_db.renew_leases(&live_ids, now)?;
        let recovered = self.state_db.recover_stale_leases(now)?;
        if recovered > 0 {
            logging::warning(
                "Recovered stale leases during in-run sweep",
                &[("recovered_leases", recovered.to_string())],
            );
        }
        Ok(())
    }

    pub fn app(&self) -> &DaemonApp {
        &self.app
    }

    #[cfg(test)]
    pub(crate) fn state_db_mut(&mut self) -> &mut DurableStateDb {
        &mut self.state_db
    }

    pub fn state_db(&self) -> &DurableStateDb {
        &self.state_db
    }

    pub fn sync_scope(&self) -> &SyncScope {
        &self.sync_scope
    }

    pub fn has_live_watcher(&self) -> bool {
        self.watcher.is_some()
    }

    /// The bounded event recorder this runtime ingests from. The
    /// multi-profile runtime fans deduplicated watcher callbacks into
    /// these per-profile recorders.
    pub(crate) fn event_recorder(&self) -> Option<Arc<BoundedFsEventRecorder>> {
        self.recorder.clone()
    }

    /// This scope's ignore-rule filter (present whenever a local sync
    /// directory is configured). The multi-profile runtime keys these
    /// by canonical root to share one instance per watched directory.
    pub(crate) fn shared_path_filter(
        &self,
    ) -> Option<Arc<crate::fs_events::SharedEventPathFilter>> {
        self.path_filter.clone()
    }

    /// Replaces this runtime's filter with a shared per-root instance so
    /// profiles watching the same directory, and the deduplicated
    /// watcher feeding them: reload ignore-rule changes together.
    pub(crate) fn adopt_shared_path_filter(
        &mut self,
        path_filter: Arc<crate::fs_events::SharedEventPathFilter>,
    ) {
        self.path_filter = Some(path_filter);
    }

    /// Whether any queued or in-flight work justifies the fast tick
    /// cadence: the multi-profile loop aggregates this across
    /// profiles.
    pub(crate) fn profile_has_pending_work(&self, report: &RuntimeTickReport) -> bool {
        self.has_pending_work(report)
    }

    /// Schedules the startup whole-scope reconcile (exposed for the
    /// multi-profile composition, which builds runtimes watcher-less).
    ///
    /// After a stop that was not in order (a crash, a kill, a first
    /// start) the last run may have held changes in memory only, and
    /// every other piece of work waits for the scan that finds them.
    /// After a stop in order nothing waits.
    pub(crate) fn schedule_startup_reconcile(
        &mut self,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        if std::mem::take(&mut self.stopped_cleanly) {
            logging::info(
                "The last stop was in order; no work waits for the scan of this start",
                &[],
            );
            return self.enqueue_whole_scope_reconcile(now);
        }
        self.enqueue_startup_reconstruction_reconcile(now)
    }

    #[cfg(test)]
    pub(crate) fn replace_provider_for_testing(
        &mut self,
        provider: Box<dyn vapor_providers::Provider>,
    ) {
        self.app.replace_provider_for_testing(provider);
        // A new provider holds no root yet.
        self.cloud_root_taken = false;
    }

    fn build(
        sync_scope: SyncScope,
        filter_options: EventPathFilterOptions,
        state_db: DurableStateDb,
        provider: Box<dyn Provider>,
        metrics_sampler: Arc<dyn MetricsSampler>,
        clock: SharedClock,
        start_watcher: bool,
    ) -> Result<Self, DaemonRuntimeError> {
        let app = DaemonApp::new_with_clock(provider, clock.clone());
        Self::build_with_app(
            sync_scope,
            filter_options,
            state_db,
            app,
            metrics_sampler,
            clock,
            Startup::Standalone { start_watcher },
        )
    }

    /// Composition seam for the multi-profile runtime: the caller
    /// builds the `DaemonApp` (possibly around a shared workgate) and
    /// manages watchers itself.
    pub(crate) fn build_with_app(
        mut sync_scope: SyncScope,
        filter_options: EventPathFilterOptions,
        mut state_db: DurableStateDb,
        mut app: DaemonApp,
        metrics_sampler: Arc<dyn MetricsSampler>,
        clock: SharedClock,
        startup: Startup,
    ) -> Result<Self, DaemonRuntimeError> {
        let start_watcher = startup
            == Startup::Standalone {
                start_watcher: true,
            };
        let now = clock.now_system();
        let recovered_count = state_db.recover_leased(now)?;
        match state_db.prune_failed_intents(now) {
            Ok(pruned) if pruned > 0 => logging::info(
                "Pruned terminally-failed intents past the retention window / cap",
                &[("pruned", pruned.to_string())],
            ),
            Ok(_) => {}
            Err(error) => logging::warning(
                "Failed-intent pruning failed; continuing",
                &[("error", error.to_string())],
            ),
        }
        logging::info(
            "Durable queue/state DB is ready",
            &[
                ("database_path", state_db.path().display().to_string()),
                ("recovered_leased_intents", recovered_count.to_string()),
            ],
        );

        if let Some(slowdown_until) = app.restore_retry_slowdown(&mut state_db, now)? {
            logging::warning(
                "Restored retry slowdown window from durable state",
                &[("retry_slowdown_until", format!("{:?}", slowdown_until))],
            );
        }
        // The provider of this run starts with nothing in memory: it
        // gets the work that the last run stored and did not end.
        crate::follow_ups::resume(&mut state_db, app.provider())?;
        // The mark of a stop in order is good for one start: this run
        // may end in any way.
        let stopped_cleanly = state_db.state(constants::state::CLEAN_STOP_KEY)?.is_some();
        if stopped_cleanly {
            state_db.delete_state(constants::state::CLEAN_STOP_KEY)?;
        }
        let device_id = vapor_shared::device_id::for_process();
        let mut local_replacement: Option<Option<String>> = None;
        let mut local_root_is_the_adopted_one = false;
        let mut first_local_check_pending = false;
        if let Some(local_root) = sync_scope.local_root.as_deref() {
            // A profile of the daemon reads no file of its root here: the
            // marker file that a worker read before, unchanged, is the
            // adopted root, and anything else waits for a worker's look
            // on the first tick.
            let status = match startup {
                Startup::Standalone { .. } => crate::root_identity::check_local_root(
                    &mut state_db,
                    local_root,
                    &device_id,
                    now,
                )?,
                Startup::DaemonProfile => {
                    match crate::root_identity::local_root_at_start(&state_db, local_root)? {
                        Some(status) => status,
                        None => {
                            first_local_check_pending = true;
                            crate::root_identity::RootStatus::Unreachable(
                                "not read yet".to_string(),
                            )
                        }
                    }
                }
            };
            match status {
                crate::root_identity::RootStatus::Ready => local_root_is_the_adopted_one = true,
                crate::root_identity::RootStatus::Missing => {
                    return Err(DaemonRuntimeError::LocalRootMissing(
                        local_root.to_path_buf(),
                    ));
                }
                crate::root_identity::RootStatus::Replaced { found, .. } => {
                    local_replacement = Some(found);
                }
                crate::root_identity::RootStatus::Unreachable(_) => {}
            }
        }
        let configured_local_root = sync_scope.local_root.clone();
        sync_scope.local_root = sync_scope
            .local_root
            .take()
            .map(normalize_watch_root)
            .transpose()?;
        if let Some(local_root) = sync_scope.local_root.as_deref() {
            vapor_shared::paths::note_sync_root(local_root);
            // The adopted folder, found at the path that the profile
            // has now. When the user moved it there, the sync index and
            // the queue still name the path before, and they go before
            // anything reads them. A folder that is not the adopted one
            // keeps them until the user answers for it.
            if local_root_is_the_adopted_one {
                crate::root_identity::settle_local_path(&mut state_db, local_root, now)?;
            }
        }
        // The cloud root: adopted on first contact, checked against the
        // recorded identity afterwards. A runtime on its own probes it
        // here; a profile of the daemon leaves the first probe to the
        // first tick, on a worker like every later one. A runtime with
        // no local root (a parked profile) never touches the cloud.
        let first_cloud_probe_pending =
            startup == Startup::DaemonProfile && sync_scope.local_root.is_some();
        let provider_name = app.provider().name();
        let known_cloud_ancestry = crate::root_identity::recorded_cloud_ancestry(
            &state_db,
            provider_name,
            sync_scope.cloud_root.as_str(),
        )?;
        let probe = |state_db: &DurableStateDb| -> Result<CloudRootOutcome, StateDbError> {
            Ok(probe_cloud_root(
                app.provider_handle(),
                sync_scope.cloud_root.as_str(),
                crate::root_identity::adopted_cloud_root(
                    state_db,
                    provider_name,
                    sync_scope.cloud_root.as_str(),
                    now,
                )?,
                makes_a_new_cloud_folder(sync_scope.sync_mode),
                false,
                None,
                &device_id,
            ))
        };
        let cloud_outcome = if first_cloud_probe_pending {
            CloudRootOutcome::Unreachable("not probed yet".to_string())
        } else if sync_scope.local_root.is_some() {
            match probe(&state_db)? {
                // The record that the profile makes the folder is
                // durable before the probe that makes it.
                CloudRootOutcome::NewPlaceIsFree => {
                    crate::root_identity::record_cloud_creation(
                        &mut state_db,
                        provider_name,
                        sync_scope.cloud_root.as_str(),
                        now,
                    )?;
                    probe(&state_db)?
                }
                outcome => outcome,
            }
        } else {
            CloudRootOutcome::Missing
        };
        let mut cloud_replacement: Option<Option<String>> = None;
        let mut cloud_missing = false;
        let mut cloud_root_is_another_folder = false;
        let mut startup_sign_in_hold: Option<String> = None;
        let cloud_root_ready = match cloud_outcome {
            CloudRootOutcome::Ready { adopted } => {
                match adopted {
                    Some(identity) => {
                        cloud_root_is_another_folder = crate::root_identity::adopt_cloud(
                            &mut state_db,
                            provider_name,
                            sync_scope.cloud_root.as_str(),
                            &identity,
                            now,
                        )?;
                    }
                    None => crate::root_identity::note_cloud_place(
                        &mut state_db,
                        provider_name,
                        sync_scope.cloud_root.as_str(),
                        now,
                    )?,
                }
                true
            }
            // Not ready: the profile holds, and the root is checked
            // again at the pace of the root check.
            CloudRootOutcome::Replaced { found } => {
                crate::root_identity::forget_cloud_creation(&mut state_db)?;
                cloud_replacement = Some(found);
                false
            }
            CloudRootOutcome::Missing => {
                // A runtime with no local root asked no provider.
                cloud_missing = sync_scope.local_root.is_some();
                if cloud_missing {
                    crate::root_identity::forget_cloud_creation(&mut state_db)?;
                }
                false
            }
            CloudRootOutcome::NewPlaceIsFree
            | CloudRootOutcome::Unreachable(_)
            | CloudRootOutcome::StoreUnavailable(_) => false,
            CloudRootOutcome::SignInRequired(message) => {
                startup_sign_in_hold = Some(message);
                false
            }
            // A probe that carries no answer gives no answer's outcome.
            CloudRootOutcome::Answered { .. } => false,
        };

        let tick_waker = Arc::new(TickWaker::default());
        let recorder = sync_scope
            .local_root
            .as_ref()
            .map(|watch_root| Arc::new(BoundedFsEventRecorder::new(watch_root.clone())));
        // Built even when no watcher starts (multi-profile, tests): the
        // reconcile walk and remote-change mapping filter through it, so
        // remote-side ingest honors the same rules as local ingest.
        let path_filter = sync_scope.local_root.as_ref().map(|watch_root| {
            Arc::new(crate::fs_events::SharedEventPathFilter::new(
                watch_root,
                filter_options,
            ))
        });
        let watcher = if start_watcher {
            match (&sync_scope.local_root, &recorder, &path_filter) {
                (Some(watch_root), Some(recorder), Some(path_filter)) => {
                    if native_watcher_available() {
                        Some(FsEventsWatcher::start_with_shared_filter(
                            watch_root.clone(),
                            Arc::new(NotifyingRecorder {
                                inner: recorder.clone(),
                                waker: tick_waker.clone(),
                            }),
                            path_filter.clone(),
                        )?)
                    } else {
                        // A missing capability is not a startup failure: the
                        // runtime comes up without a watcher and the run
                        // state below says so. A native watcher that exists
                        // but fails to start still aborts startup.
                        logging::warning(
                            "No native filesystem watcher on this host; local changes are not detected until one ships",
                            &[("watch_root", watch_root.display().to_string())],
                        );
                        None
                    }
                }
                _ => None,
            }
        } else {
            None
        };

        if first_cloud_probe_pending {
            app.set_run_state(
                RunState::Starting,
                format!("checking the cloud folder {}", sync_scope.cloud_root),
            );
        } else if first_local_check_pending && let Some(local_root) = &sync_scope.local_root {
            app.set_run_state(
                RunState::Starting,
                format!("checking the local folder {}", local_root.display()),
            );
        } else if !cloud_root_ready {
            app.set_run_state(
                RunState::Error,
                format!(
                    "cloud root {} is unavailable; sync work is blocked until it can be ensured",
                    sync_scope.cloud_root
                ),
            );
        } else if let Some(local_root) = &sync_scope.local_root {
            if start_watcher && watcher.is_none() {
                app.set_run_state(
                    RunState::Error,
                    format!(
                        "no native filesystem watcher on this host yet; local changes under {} are not detected",
                        local_root.display()
                    ),
                );
            } else {
                app.set_run_state(
                    RunState::Running,
                    format!("watching {}", local_root.display()),
                );
            }
        } else {
            app.set_run_state(RunState::Paused, "no local root configured");
        }

        let debounce =
            DebounceLoop::with_windows_and_clock(DebounceWindows::default(), clock.clone());
        let tick_interval = debounce.tick_interval();
        let provider = app.provider_arc();
        let mut runtime = Self {
            app,
            volumes: sync_scope
                .local_root
                .as_deref()
                .map(|root| crate::volumes::VolumeBoundary::new(root).with_provider(provider)),
            other_volume_dirs_reported: std::collections::BTreeSet::new(),
            other_volume_seen_by_walk: std::collections::BTreeMap::new(),
            other_volume_folders: None,
            cloud_dirs_set_aside: std::collections::BTreeSet::new(),
            scan_that_stopped: None,
            sync_scope,
            state_db,
            recorder,
            debounce,
            staged_executor: StagedExecutor::with_clock(clock.clone()),
            stop_waits_for_deletions: Duration::from_secs(
                constants::engine::STOP_WAITS_FOR_DELETIONS_SECONDS,
            ),
            scheduler: KeyedSupersedingScheduler::default(),
            watcher,
            path_filter,
            metrics_sampler,
            clock,
            tick_waker,
            runtime_control: None,
            status_publisher: None,
            last_throttle_sample_inst: None,
            last_stale_lease_sweep_inst: None,
            last_whole_scope_scan_at: None,
            unsyncable_seen_by_walk: Vec::new(),
            dirs_not_compared_by_walk: Vec::new(),
            local_root_unreadable: None,
            local_root_unreadable_this_walk: false,
            local_marker_unreadable: None,
            running_reconcile_intent_id: None,
            reconcile_wait_reason: None,
            startup_reconstruction_barrier: false,
            started_at: None,
            startup_barrier_expires_inst: None,
            stopped_cleanly,
            tick_interval,
            idle_tick_interval: Duration::from_millis(constants::engine::IDLE_TICK_MILLIS),
            throttle_sample_interval: Duration::from_millis(
                constants::engine::THROTTLE_SAMPLE_INTERVAL_MILLIS,
            ),
            stale_lease_sweep_interval: Duration::from_millis(
                constants::engine::STALE_LEASE_SWEEP_INTERVAL_MILLIS,
            ),
            startup_barrier_deadline: Duration::from_millis(
                constants::engine::STARTUP_RECONSTRUCTION_BARRIER_DEADLINE_MILLIS,
            ),
            tags: OpIdTagStore::new(Arc::new(NativeFilesystemCapabilities::for_current_host())),
            local_echoes: SelfWriteCache::new(),
            remote_echoes: SelfWriteCache::new(),
            remote_poller: RemotePoller::new(DEFAULT_PROFILE_ID),
            provider_call_mode: crate::provider_jobs::ProviderCallMode::Inline,
            cloud_root_call: None,
            cloud_answer_call: None,
            cloud_answer_requested: None,
            cloud_answer_taken: None,
            cloud_root_taken: cloud_root_ready,
            cloud_root_seen_missing: cloud_missing,
            cloud_root_error: None,
            store_unavailable: None,
            configured_local_root,
            local_root_elsewhere: None,
            local_root_call: None,
            local_answer_taken: None,
            disk_look_call: None,
            local_look_asked_for: None,
            first_local_check_pending,
            root_holds: RootHolds::default(),
            one_way_hold: None,
            one_way_question_owed: None,
            last_root_check_inst: None,
            reconcile_after_root_check: false,
            profile_id: DEFAULT_PROFILE_ID.to_string(),
            timeline_default_entries: None,
            cloud_root_ready,
            came_up_with_cloud_ancestry: !known_cloud_ancestry.is_empty(),
            known_cloud_ancestry,
            cloud_ancestry_unjudged: false,
            neighbour_wait: None,
            changes_feed_read: false,
            local_root_changed: false,
            seen_rules_generation: 0,
            seen_rules_landed: 0,
            ignored_paths: None,
            cloud_full: None,
            device_full: None,
            device_room: None,
            device_room_call: None,
            last_device_room_look_inst: None,
            user_paused: false,
            first_cloud_probe_pending,
            remote_ids_restored: false,
            earlier_polls: Vec::new(),
            last_cloud_root_attempt_inst: None,
            cloud_probe_started_inst: None,
            cloud_root_found: None,
            cloud_root_in_question: false,
            sign_in_hold: false,
            reconcile_walker: None,
            whole_scope_rescan_wanted: false,
            folders_waiting_for_rules: Vec::new(),
            walks_waiting_for_rules: Vec::new(),
            mirror_revert_count: 0,
            mirror_delete_count: 0,
            conflict_count: 0,
            timeline: None,
            resource_budget: Arc::new(Mutex::new(crate::resource_budget::ResourceBudget::new(
                crate::resource_budget::EffectiveBudgetConfig::resolve(
                    &vapor_shared::config::VaporConfig::default(),
                ),
            ))),
            bandwidth: Arc::default(),
            idle_notifier: Arc::new(vapor_platform::AlwaysIdleNotifier),
            latest_ceilings: None,
            last_sampled_inputs: None,
            last_timeline_run_state: None,
            last_timeline_throttle: None,
            device_id,
            trash: None,
            last_trash_purge_inst: None,
            trash_purge: None,
            last_conflict_sync_inst: None,
            decision_changes: 0,
            decision_retries: std::collections::HashMap::new(),
            decision_discards: std::collections::HashMap::new(),
            reconcile_boost_until_inst: None,
        };
        if cloud_root_is_another_folder {
            runtime.forget_the_outage()?;
        }
        if let Some(found) = local_replacement {
            runtime.hold_for_replaced_root(crate::root_identity::RootSide::Local, found, now)?;
        } else if let Some(found) = cloud_replacement {
            runtime.hold_for_replaced_root(crate::root_identity::RootSide::Cloud, found, now)?;
        } else if cloud_missing {
            runtime.hold_for_missing_root(crate::root_identity::RootSide::Cloud, now)?;
        } else if let Some(message) = startup_sign_in_hold {
            runtime.mark_sign_in_required(&message, now);
        }
        runtime.hold_until_one_way_is_acknowledged(now)?;
        runtime.drop_renames_that_a_mirror_owed()?;
        runtime.recall_uploads_that_wait_for_room()?;
        runtime.recall_downloads_that_wait_for_room(now)?;
        if !cloud_root_ready && !first_cloud_probe_pending {
            runtime.last_cloud_root_attempt_inst = Some(runtime.clock.now());
        }
        Ok(runtime)
    }

    /// Whether the profile waits for a local root that is not there.
    /// No watcher can start on such a folder, and the runtime says
    /// when it is back ([`Self::take_local_root_changed`]).
    pub(crate) fn waits_for_its_local_root(&self) -> bool {
        self.root_holds
            .of(crate::root_identity::RootSide::Local)
            .is_some_and(|hold| hold.missing)
    }

    /// The folder that the configured path of the local root leads to
    /// now, when it is not the watched one: the profile waits to be
    /// composed again on that path.
    pub(crate) fn local_root_elsewhere(&self) -> Option<&Path> {
        self.local_root_elsewhere.as_deref()
    }

    /// Whether the folder at the local root changed since the last
    /// call; the caller that owns the watchers starts them again.
    pub(crate) fn take_local_root_changed(&mut self) -> bool {
        std::mem::take(&mut self.local_root_changed)
    }

    /// Wires the shared daemon activity timeline in.
    pub fn attach_timeline(&mut self, timeline: Arc<crate::timeline::TimelineBuffer>) {
        self.timeline = Some(timeline);
    }

    /// Switches this runtime's provider I/O (probes, transfer sessions,
    /// remote deletes) onto worker threads so provider RTT never stalls
    /// the tick loop. Production only: tests keep the deterministic
    /// inline mode. `waker` is notified on every completed job so the
    /// tick loop harvests promptly.
    pub fn enable_transfer_workers(&mut self, waker: Option<Arc<TickWaker>>) {
        self.staged_executor.enable_worker_threads(waker.clone());
        self.provider_call_mode = crate::provider_jobs::ProviderCallMode::Threaded { waker };
    }

    /// Attaches the profile's trash. Every local removal the engine
    /// performs from then on goes through it.
    pub fn attach_trash(&mut self, trash: crate::trash::LocalTrash) {
        self.trash = Some(Arc::new(trash));
        self.tell_the_provider_the_retention();
    }

    /// The `trash` settings cover both sides. A backend that keeps a
    /// trash for Vapor (a cloud folder on a disk) keeps a deleted file
    /// for as long as this device keeps one, and removes it for good
    /// when the user turned the trash off.
    fn tell_the_provider_the_retention(&self) {
        let retention = self
            .trash
            .as_ref()
            .map(|trash| trash.settings())
            .filter(|settings| settings.enabled)
            .map(|settings| settings.retention);
        self.app.provider().set_deleted_retention(retention);
    }

    /// Applies the `trash` config group to the attached trash.
    pub fn configure_trash(&mut self, settings: crate::trash::TrashSettings) {
        // A worker may hold the trash for a copy that runs: the new
        // settings go into a new one.
        if let Some(trash) = self.trash.take() {
            self.trash = Some(Arc::new(trash.with_settings(settings)));
        }
        self.tell_the_provider_the_retention();
    }

    pub fn trash(&self) -> Option<&crate::trash::LocalTrash> {
        self.trash.as_deref()
    }

    /// Passes the explicit transfer-concurrency ceiling to the app (see
    /// `resourceLimits.concurrentTransfers`).
    pub fn set_concurrent_transfers(&mut self, ceiling: Option<usize>) {
        self.app.set_concurrent_transfers(ceiling);
    }

    /// Wires the daemon-wide resource management set in:
    /// the budget, the bandwidth shaper, the shared transfer step knob,
    /// and the idle signal. The multi-profile runtime shares one of
    /// each across every profile.
    pub fn attach_resource_management(
        &mut self,
        budget: Arc<Mutex<crate::resource_budget::ResourceBudget>>,
        bandwidth: Arc<crate::bandwidth::TransferBandwidth>,
        idle_notifier: Arc<dyn vapor_platform::IdleNotifier>,
    ) {
        self.resource_budget = budget;
        self.bandwidth = bandwidth;
        self.idle_notifier = idle_notifier;
    }

    /// Fixes the link capacity instead of measuring it (the static
    /// throttle inputs of the test harnesses).
    pub fn pin_link_capacity_kbps(&mut self, kbps: u32) {
        self.bandwidth.pin_capacity_kbps(kbps);
    }

    pub fn set_idle_notifier(&mut self, idle_notifier: Arc<dyn vapor_platform::IdleNotifier>) {
        self.idle_notifier = idle_notifier;
    }

    /// Latest effective ceilings + utilization for the IPC surface
    ///. `None` until the first 1s sample.
    pub fn resources_status(&self) -> Option<vapor_ipc::ResourcesStatus> {
        let ceilings = self.latest_ceilings.as_ref()?;
        let inputs = self.last_sampled_inputs.as_ref();
        let now_inst = self.clock.now();
        let capacity_kbps = |direction| {
            self.bandwidth
                .capacity_bytes_per_second(direction, now_inst)
                .map(|bytes_per_second| bytes_per_second * 8 / 1_000)
        };
        Some(vapor_ipc::ResourcesStatus {
            cpu: vapor_ipc::Ceiling {
                limit_percent: ceilings.cpu_percent,
                used_percent: inputs.map(|i| i.vapor_cpu_load_percent).unwrap_or(0),
            },
            memory: vapor_ipc::Ceiling {
                limit_percent: ceilings.memory_percent,
                used_percent: inputs
                    .and_then(|i| memory_share_percent(i.vapor_memory_bytes, i.device_memory_bytes))
                    .unwrap_or(0),
            },
            bandwidth: vapor_ipc::BandwidthCeiling {
                limit_percent: ceilings.bandwidth_percent,
                used_kbps: self.bandwidth.used_kbps(now_inst),
                upload_capacity_kbps: capacity_kbps(crate::bandwidth::TransferDirection::Upload),
                download_capacity_kbps: capacity_kbps(
                    crate::bandwidth::TransferDirection::Download,
                ),
            },
            idle_boost: vapor_ipc::StateReason {
                state: ceilings.boost_state.to_string(),
                reason: ceilings.reason.clone(),
            },
        })
    }

    /// Cumulative loop-prevention suppressions across both echo caches.
    pub fn loop_suppression_count(&self) -> u64 {
        self.local_echoes.suppressed_count() + self.remote_echoes.suppressed_count()
    }

    /// The files that wait for their writer at `now`: on this device,
    /// a file that changed for longer than the longest quiet window
    /// with no pause as long as its own window; in the cloud, what the
    /// provider holds back by the same rule, while the feed is read,
    /// less what this profile would not sync: a name that the ignore
    /// rules hide, or a place on this device that is on another disk.
    /// Neither has a queue row. Reads memory only.
    pub fn writer_wait(&self, now: SystemTime) -> vapor_ipc::WriterWait {
        let longer_than = Duration::from_millis(constants::engine::MAX_DEBOUNCE_WINDOW_MILLIS);
        let on_a_disk_of_this_device = |path: &Path| {
            self.other_volume_folders.as_ref().is_some_and(|folders| {
                folders.iter().any(|(folder, side)| {
                    *side == crate::volumes::DiskSide::ThisDevice && path.starts_with(folder)
                })
            })
        };
        let local = self.recorder.as_ref().map_or(0, |recorder| {
            recorder.with_state(|maps| {
                maps.files_written_for_longer_than(now, longer_than, |record| {
                    self.debounce.windows().window_for(record).1
                })
                .filter(|path| !on_a_disk_of_this_device(path))
                .count()
            })
        });
        let cloud = match self.sync_scope.local_root.as_deref() {
            Some(local_root) if self.changes_feed_read => self
                .app
                .provider()
                .files_waiting_for_writer()
                .iter()
                .map(|remote| remote.to_local(local_root))
                .filter(|local| {
                    !self
                        .path_filter
                        .as_ref()
                        .is_some_and(|filter| filter.should_ignore_kind(local, false))
                })
                .filter(|local| !on_a_disk_of_this_device(local))
                .count(),
            _ => 0,
        };
        vapor_ipc::WriterWait {
            local: local as u64,
            cloud: cloud as u64,
        }
    }

    /// Events dropped at the bounded ingest boundary since startup.
    pub fn dropped_incoming_event_count(&self) -> u64 {
        self.recorder
            .as_ref()
            .map(|recorder| recorder.dropped_incoming_event_count() as u64)
            .unwrap_or(0)
    }

    /// Per-intent "why stuck" rows: active executor stages plus
    /// the oldest queued/retrying durable rows, each with a
    /// human-readable blocker.
    pub fn work_items(
        &self,
        profile_id: &str,
        limit: usize,
        now: SystemTime,
    ) -> Vec<vapor_ipc::WorkItem> {
        let mut rows = Vec::new();
        let mut active_ids = std::collections::BTreeSet::new();
        let workgate = self.app.workgate_snapshot();
        let paused = self.app.snapshot().run_state == RunState::Paused;

        // The lane of small transfers, when it is open: a small
        // transfer waits only while the lane and the slots are full.
        let small_lane = |active: usize, slots: usize| {
            if workgate.small_transfers_per_slot == 0 {
                return String::new();
            }
            format!(
                ", small transfers {active}/{}",
                slots * workgate.small_transfers_per_slot
            )
        };
        for (intent_id, path, kind, stage, elapsed_ms, attempt_count, last_error) in
            self.staged_executor.active_stages()
        {
            active_ids.insert(intent_id);
            let blocker_reason = match stage {
                crate::executor::ExecutionStage::WaitingForHash => format!(
                    "hash workers {}/{} and read tokens {}/{} in use",
                    workgate.active_hash_workers,
                    workgate.caps.hash_workers,
                    workgate.active_read_tokens,
                    workgate.caps.read_tokens
                ),
                crate::executor::ExecutionStage::WaitingForUpload => format!(
                    "upload concurrency {}/{} in use{}",
                    workgate.active_uploads,
                    workgate.caps.upload_concurrency,
                    small_lane(
                        workgate.active_small_uploads,
                        workgate.caps.upload_concurrency
                    )
                ),
                crate::executor::ExecutionStage::WaitingForDownload => format!(
                    "download concurrency {}/{} in use{}",
                    workgate.active_downloads,
                    workgate.caps.download_concurrency,
                    small_lane(
                        workgate.active_small_downloads,
                        workgate.caps.download_concurrency
                    )
                ),
                _ => String::new(),
            };
            rows.push(vapor_ipc::WorkItem {
                id: intent_id,
                profile_id: profile_id.to_string(),
                path: path.to_string_lossy().into_owned(),
                action: kind.wire_action().to_string(),
                stage: stage.wire_name().to_string(),
                elapsed_ms,
                attempts: attempt_count,
                error: last_error,
                reason: blocker_reason,
            });
            if rows.len() >= limit {
                return rows;
            }
        }

        let queued = match self.state_db.list_queue_intents(limit) {
            Ok(queued) => queued,
            Err(error) => {
                logging::warning(
                    "Could not list queue intents for diagnostics",
                    &[("error", error.to_string())],
                );
                return rows;
            }
        };
        for intent in queued {
            if active_ids.contains(&intent.id) || rows.len() >= limit {
                continue;
            }
            let retrying = intent.available_at > now;
            let stage = if retrying {
                constants::intent::STAGE_RETRYING
            } else {
                constants::intent::STAGE_QUEUED
            };
            let blocker_reason = if paused {
                "daemon is paused".to_string()
            } else if let Some(reason) = self.sign_in_reason() {
                reason
            } else if !self.cloud_root_ready {
                "cloud root is unavailable".to_string()
            } else if self
                .path_filter
                .as_ref()
                .is_some_and(|filter| !filter.rules_ready())
            {
                IGNORE_RULES_NOT_READ.to_string()
            } else if self.startup_reconstruction_barrier {
                "waiting for the startup reconstruction reconcile".to_string()
            } else if retrying {
                format!(
                    "retry backoff active (attempt {}); next try in {}",
                    intent.tries(),
                    vapor_shared::duration_text(
                        intent.available_at.duration_since(now).unwrap_or_default()
                    )
                )
            } else {
                format!(
                    "waiting for admission; planner workers {}/{} in use",
                    workgate.active_planner_workers, workgate.caps.planner_workers
                )
            };
            let elapsed_in_stage_ms = now
                .duration_since(intent.enqueued_at)
                .map(|duration| duration.as_millis() as u64)
                .unwrap_or(0);
            rows.push(vapor_ipc::WorkItem {
                id: intent.id,
                profile_id: profile_id.to_string(),
                path: intent.path.to_string_lossy().into_owned(),
                action: intent.kind.wire_action().to_string(),
                stage: stage.to_string(),
                elapsed_ms: elapsed_in_stage_ms,
                attempts: intent.tries(),
                error: intent.last_error.unwrap_or_default(),
                reason: blocker_reason,
            });
        }
        rows
    }

    /// Emits timeline entries for state transitions and notable tick
    /// outcomes. Cheap: only fires on changes and non-zero
    /// counters.
    fn emit_timeline_events(&mut self, report: &RuntimeTickReport, now: SystemTime) {
        let Some(timeline) = self.timeline.clone() else {
            return;
        };
        let profile_id = self.profile_id.as_str();

        let run_state = self.app.snapshot().run_state;
        if self.last_timeline_run_state != Some(run_state) {
            timeline.push(
                constants::timeline::KIND_RUN_STATE,
                profile_id,
                format!("{}: {}", run_state.wire_name(), self.app.snapshot().reason),
                now,
            );
            self.last_timeline_run_state = Some(run_state);
        }
        let throttle_state = self.app.snapshot().throttle_state;
        if self.last_timeline_throttle != Some(throttle_state) {
            timeline.push(
                constants::timeline::KIND_THROTTLE,
                profile_id,
                format!(
                    "{}: {}",
                    throttle_state.wire_name(),
                    self.app
                        .throttle_decision()
                        .map(|decision| decision.reason.clone())
                        .unwrap_or_default()
                ),
                now,
            );
            self.last_timeline_throttle = Some(throttle_state);
        }
        if let Some(path) = report.conflict_paths.first() {
            let others = report.conflict_paths.len() - 1;
            let message = if others == 0 {
                format!("kept both versions of {}", path.display())
            } else {
                format!(
                    "kept both versions of {} and {others} more path(s)",
                    path.display()
                )
            };
            timeline.push(constants::timeline::KIND_CONFLICT, profile_id, message, now);
        }
        if report.failed_intents > 0 {
            timeline.push(
                constants::timeline::KIND_FAILURE,
                profile_id,
                format!("{} change(s) failed for good", report.failed_intents),
                now,
            );
        }
        if report.mirror_reverts > 0 || report.mirror_deletes > 0 {
            timeline.push(
                constants::timeline::KIND_MIRROR,
                profile_id,
                format!(
                    "strict mirror reverted {} and removed {} path(s)",
                    report.mirror_reverts, report.mirror_deletes
                ),
                now,
            );
        }
        if let Some((path, cause)) = report.cloud_deletes.first() {
            let others = report.cloud_deletes.len() - 1;
            let message = if others == 0 {
                format!("removed {} from the cloud: {cause}", path.display())
            } else {
                format!(
                    "removed {} and {others} more path(s) from the cloud: {cause}",
                    path.display()
                )
            };
            timeline.push(
                constants::timeline::KIND_CLOUD_DELETE,
                profile_id,
                message,
                now,
            );
        }
        if let Some(root) = &report.completed_reconcile_root {
            timeline.push(
                constants::timeline::KIND_RECONCILE,
                profile_id,
                format!("reconcile completed for {}", root.display()),
                now,
            );
        }
        if report.remote_poll.cursor_expired {
            timeline.push(
                constants::timeline::KIND_FEED,
                profile_id,
                "remote changes cursor expired; whole-scope reconcile scheduled",
                now,
            );
        }
    }

    /// Sets the device identifier. The daemon passes the value that
    /// `vapor.json` holds, which is written one time and kept.
    pub fn set_device_id(&mut self, device_id: impl Into<String>) {
        self.device_id = device_id.into();
    }

    /// Sets the resolved profile id (multi-profile shell). Rebuilds the
    /// remote poller so its durable cursor key is namespaced per profile,
    /// and re-attributes timeline events to this profile.
    pub fn set_profile_id(&mut self, profile_id: impl Into<String>) {
        let profile_id = profile_id.into();
        self.remote_poller = RemotePoller::new(&profile_id);
        self.profile_id = profile_id;
        // A hold found at startup was phrased before the id was known.
        if self.app.snapshot().run_state != RunState::Paused
            && let Some(reason) = self.sign_in_reason()
        {
            self.app.set_run_state(RunState::Error, reason);
        }
    }

    /// The provider refused the sign-in and the profile waits for the
    /// user to sign in again.
    pub fn sign_in_required(&self) -> bool {
        self.sign_in_hold
    }

    /// The run-state reason while the sign-in hold is on: what happened
    /// and the command that ends it.
    fn sign_in_reason(&self) -> Option<String> {
        self.sign_in_hold.then(|| match &self.store_unavailable {
            // The sign-in cannot be read until the store answers, so
            // what to do about the store comes first.
            Some(reason) => reason.clone(),
            None => format!(
                "Vapor needs to sign in to {}: sync is on hold until then \
                 (vapor auth login --profile {})",
                self.app.provider_name(),
                self.profile_id
            ),
        })
    }

    /// Keeps what the last probe of the cloud root said of the secret
    /// store. A store that cannot be asked says how to make it answer,
    /// and one that answers again leaves the ask for a sign-in. The
    /// caller shows the reason once the outcome is applied, so a hold
    /// that the outcome ends never shows it.
    fn note_store_answer(&mut self, outcome: &CloudRootOutcome) {
        self.store_unavailable = match outcome {
            CloudRootOutcome::StoreUnavailable(message) => Some(message.clone()),
            _ => None,
        };
    }

    /// Shows the sign-in reason while the profile waits for a sign-in.
    /// A pause stays a pause, and a reason that is shown already is not
    /// written again, so each check of the root can call it.
    fn show_sign_in_reason(&mut self) {
        let Some(reason) = self.sign_in_reason() else {
            return;
        };
        let shown = self.app.snapshot();
        if shown.run_state == RunState::Paused
            || (shown.run_state == RunState::Error && shown.reason == reason)
        {
            return;
        }
        self.app.set_run_state(RunState::Error, reason);
    }

    /// The cloud had no room for an upload. The first time, the user is
    /// told (a WARNING, the timeline, the run reason); each later
    /// failure only keeps the state alive.
    fn mark_cloud_full(&mut self, message: &str, now: SystemTime) {
        let newly_full = self.cloud_full.is_none();
        self.cloud_full = Some(message.to_string());
        if !newly_full {
            return;
        }
        logging::warning(
            "The cloud has no room; uploads wait and are tried again later",
            &[
                ("profile_id", self.profile_id.clone()),
                ("provider", self.app.provider_name().to_string()),
                ("error", message.to_string()),
                (
                    "retry_in_seconds",
                    constants::engine::CLOUD_FULL_RETRY_SECONDS.to_string(),
                ),
            ],
        );
        if let Some(timeline) = &self.timeline {
            timeline.push(
                constants::timeline::KIND_CLOUD_FULL,
                self.profile_id.clone(),
                format!("The cloud has no room: uploads wait. {message}"),
                now,
            );
        }
        self.restore_run_state_after_root_recovery("the cloud is full");
    }

    /// Ends the cloud-full state when no upload waits for room in the
    /// cloud any more: each one went up, or went, and no transfer that
    /// the provider owes waits for it. An upload that is on its next
    /// try still waits, so a cloud that stays full says so one time,
    /// not at each try.
    fn clear_cloud_full_if_over(&mut self, now: SystemTime) -> Result<(), StateDbError> {
        if self.cloud_full.is_none()
            || self.staged_executor.owed_transfer_waits_for_cloud_room()
            || self.state_db.uploads_wait_for_cloud_room()?
        {
            return Ok(());
        }
        self.cloud_full = None;
        logging::info(
            "Uploads get through again; the cloud has room",
            &[("profile_id", self.profile_id.clone())],
        );
        if let Some(timeline) = &self.timeline {
            timeline.push(
                constants::timeline::KIND_CLOUD_FULL,
                self.profile_id.clone(),
                "The cloud has room again; uploads resume",
                now,
            );
        }
        self.restore_run_state_after_root_recovery("the cloud has room again");
        Ok(())
    }

    /// Holds the profile because the provider refused the sign-in (an
    /// expired or revoked token, no token at all). Admission and the
    /// changes poll stop; the root check keeps probing, and the first
    /// probe that gets through releases the hold.
    fn mark_sign_in_required(&mut self, message: &str, now: SystemTime) {
        if self.sign_in_hold {
            return;
        }
        self.sign_in_hold = true;
        // A refusal is newer than what an earlier check of the root said
        // of the store: the store answered, or the cloud refused the
        // tokens in memory. The next check says again if it cannot be
        // asked.
        self.store_unavailable = None;
        // The sign-in that comes next can be for another account, where
        // the path names another folder: the probe after it has the
        // provider take the root again. A probe on its way read the
        // root before the refusal, and what it found is not taken.
        self.cloud_root_taken = false;
        self.cloud_root_call = None;
        self.cloud_answer_call = None;
        // The check that ends the hold must not wait for the feed, which
        // the hold stops.
        self.cloud_root_found = None;
        logging::warning(
            "The provider refused the sign-in; sync is on hold until the user signs in again",
            &[
                ("profile_id", self.profile_id.clone()),
                ("provider", self.app.provider_name().to_string()),
                ("error", message.to_string()),
            ],
        );
        self.show_sign_in_reason();
        if let Some(timeline) = &self.timeline {
            timeline.push(
                constants::timeline::KIND_SIGN_IN,
                self.profile_id.clone(),
                format!(
                    "Vapor needs to sign in to {}; sync is on hold until then",
                    self.app.provider_name()
                ),
                now,
            );
        }
    }

    /// Ends the sign-in hold when a call failed for another reason than
    /// the sign-in: the cloud is not reachable, and the root stays not
    /// ready, so nothing is released to run. A sign-in that the cloud
    /// refuses once it is reachable puts the hold back. Returns whether
    /// a hold was ended.
    fn note_stored_sign_in(&mut self, now: SystemTime) -> bool {
        if !std::mem::take(&mut self.sign_in_hold) {
            return false;
        }
        logging::info(
            "A sign-in is stored; the cloud is not reachable yet",
            &[
                ("profile_id", self.profile_id.clone()),
                ("provider", self.app.provider_name().to_string()),
            ],
        );
        if let Some(timeline) = &self.timeline {
            timeline.push(
                constants::timeline::KIND_SIGN_IN,
                self.profile_id.clone(),
                format!(
                    "a sign-in to {} is stored; the cloud is not reachable yet",
                    self.app.provider_name()
                ),
                now,
            );
        }
        true
    }

    /// Ends the sign-in hold after a provider call got through. Returns
    /// whether a hold was released; the caller re-derives the run state.
    fn release_sign_in_hold(&mut self, now: SystemTime) -> bool {
        if !std::mem::take(&mut self.sign_in_hold) {
            return false;
        }
        logging::info(
            "Signed in again; sync resumes",
            &[
                ("profile_id", self.profile_id.clone()),
                ("provider", self.app.provider_name().to_string()),
            ],
        );
        if let Some(timeline) = &self.timeline {
            timeline.push(
                constants::timeline::KIND_SIGN_IN,
                self.profile_id.clone(),
                format!(
                    "signed in to {} again; sync resumes",
                    self.app.provider_name()
                ),
                now,
            );
        }
        true
    }

    /// How many entries on this device the ignore rules keep out of
    /// sync, as the last whole-scope scan counted them.
    pub fn ignored_paths(&self) -> Option<u64> {
        self.ignored_paths
    }

    /// Takes what the walk that ended at `walked` found on another
    /// volume. A whole-scope walk gives the whole set. A walk of one
    /// folder gives what is at or under that folder now, so a disk
    /// that left it leaves the set too.
    fn settle_other_volume_folders(&mut self, walked: &Path) {
        let seen = std::mem::take(&mut self.other_volume_seen_by_walk);
        let folders = if self.sync_scope.local_root.as_deref() == Some(walked) {
            self.other_volume_folders
                .insert(std::collections::BTreeMap::new())
        } else if let Some(folders) = self.other_volume_folders.as_mut() {
            folders.retain(|folder, _| !folder.starts_with(walked));
            folders
        } else {
            return;
        };
        folders.extend(seen);
        // A folder stands for everything under it, so a folder under
        // another one of the set is not one more.
        let mut outermost: Option<PathBuf> = None;
        folders.retain(|folder, _| {
            if outermost
                .as_ref()
                .is_some_and(|outer| folder.starts_with(outer))
            {
                return false;
            }
            outermost = Some(folder.clone());
            true
        });
    }

    /// How many folders are on another volume than their sync folder,
    /// as the walks and the checks of the disks last found them, and
    /// the first of them by path, at most
    /// `STATUS_OTHER_VOLUME_FOLDERS_MAX`. No count until a whole-scope
    /// walk has finished.
    pub fn other_volume_folders(&self) -> (Option<u64>, Vec<String>) {
        let Some(folders) = &self.other_volume_folders else {
            return (None, Vec::new());
        };
        (
            Some(folders.len() as u64),
            folders
                .iter()
                .take(constants::state::STATUS_OTHER_VOLUME_FOLDERS_MAX)
                .map(|(folder, side)| name_other_volume_folder(&self.sync_scope, folder, *side))
                .collect(),
        )
    }

    /// Cumulative keep-both conflict copies created since daemon start.
    pub fn conflict_count(&self) -> u64 {
        self.conflict_count
    }

    /// What the whole-scope scan is doing, for status: running,
    /// waiting on the throttle (with the reason), or nothing pending.
    pub fn reconcile_status(&self) -> ReconcileStatus {
        if let Some(root) = self.app.running_reconcile_root() {
            return ReconcileStatus::Running {
                root: root.display().to_string(),
            };
        }
        if let Some(reason) = &self.reconcile_wait_reason {
            return ReconcileStatus::Waiting {
                reason: reason.clone(),
            };
        }
        // The scan of a start waits for the ignore rules, and a tree
        // that is slow to read must not look like a profile at rest.
        if self
            .path_filter
            .as_ref()
            .is_some_and(|filter| !filter.rules_ready())
        {
            return ReconcileStatus::Waiting {
                reason: IGNORE_RULES_NOT_READ.to_string(),
            };
        }
        // A folder that took a burst waits for one scan of the folder.
        // Its changes are in no queue until then, and a status that
        // said "nothing to do" for them would be wrong.
        if let Some(reason) = self.deferred_scan_reason() {
            return ReconcileStatus::Waiting { reason };
        }
        ReconcileStatus::Idle
    }

    /// What `vapor status` says while the changes of a burst wait for
    /// the scan of their folder: how many, where, and when the scan
    /// starts.
    fn deferred_scan_reason(&self) -> Option<String> {
        let recorder = self.recorder.as_ref()?;
        let deferred = recorder.with_state(|maps| maps.deferred_reconcile_summaries());
        let (folder, _, _) = deferred.first()?;
        let changes: usize = deferred.iter().map(|(_, held, _)| held).sum();
        let shown = self
            .sync_scope
            .local_root
            .as_deref()
            .and_then(|root| folder.strip_prefix(root).ok())
            .filter(|below| !below.as_os_str().is_empty())
            .map_or_else(
                || "the sync folder".to_string(),
                |below| below.display().to_string(),
            );
        let place = match deferred.len() {
            1 => shown,
            more => format!("{shown} and {} more", more - 1),
        };
        if !self.deferred_scans_can_be_released() {
            return Some(format!(
                "{changes} change(s) in {place} wait for one scan, which starts when sync runs again"
            ));
        }
        let wait = if self.app.snapshot().throttle_state == vapor_shared::ThrottleState::Idle {
            constants::engine::DEFERRED_RECONCILE_IDLE_QUIET_RELEASE_MILLIS
        } else {
            constants::engine::DEFERRED_RECONCILE_DELAY_MILLIS
        };
        Some(format!(
            "{changes} change(s) in {place} wait for one scan, which starts {} s after the burst there ends",
            wait.div_ceil(1_000)
        ))
    }

    /// Cumulative count of strict-mirror reverts / deletions performed
    /// by the one-way modes since daemon start (diagnostics).
    pub fn mirror_counters(&self) -> (u64, u64) {
        (self.mirror_revert_count, self.mirror_delete_count)
    }

    /// Flips the profile into the blocked cloud-root state when the root
    /// vanishes *mid-run* (deleted, unmounted, remote folder removed).
    /// Admission stops on the next tick (`paused` derives from
    /// `cloud_root_ready`), and the retry probes the root. A root that
    /// is back with the adopted identity schedules a whole-scope
    /// reconcile; one that is missing is waited for and asks.
    fn mark_cloud_root_unavailable(&mut self, reason: &str, now: SystemTime) {
        if !self.cloud_root_ready {
            return;
        }
        self.cloud_root_ready = false;
        // The provider said that the root it works in is not there: the
        // next probe has it take the root again. A check on its way read
        // the root before that news, and what it found is not taken.
        self.cloud_root_taken = false;
        self.cloud_root_call = None;
        self.cloud_answer_call = None;
        // Retry immediately on the next tick, then at the ensure cadence.
        self.last_cloud_root_attempt_inst = None;
        logging::warning(
            "Cloud root became unavailable; blocking sync work until it is re-ensured",
            &[
                ("cloud_root", self.sync_scope.cloud_root.clone()),
                ("reason", reason.to_string()),
            ],
        );
        // Preserve an explicit pause: the root recovery path must not
        // silently resume either.
        if self.app.snapshot().run_state != RunState::Paused {
            self.app.set_run_state(
                RunState::Error,
                format!(
                    "cloud root {} is unavailable; sync work is blocked until it can be ensured",
                    self.sync_scope.cloud_root
                ),
            );
        }
        if let Some(timeline) = &self.timeline {
            timeline.push(
                constants::timeline::KIND_CLOUD_ROOT,
                self.profile_id.clone(),
                "cloud root became unavailable; sync blocked until it is restored",
                now,
            );
        }
    }

    /// Probes the cloud root while it is not ready: at the start of a
    /// profile, while it is unavailable, and while the profile holds
    /// for a question about it (missing or replaced). A probe that finds
    /// the adopted identity lifts the hold with no answer. An answer to
    /// the question rides on the probe, so its provider calls run on
    /// the worker too.
    fn retry_cloud_root_if_needed(
        &mut self,
        tick_now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        // An answer that is no longer waiting (the user changed the
        // profile, a question closed it) has no write to wait for.
        if let Some((decision_id, _)) = &self.cloud_answer_taken
            && !self.answer_waits(*decision_id)?
        {
            self.cloud_answer_taken = None;
        }
        // An answer whose provider calls are done waits for its write.
        // A probe before that would read the folder of the answer as
        // one that the profile never adopted.
        if self.cloud_root_ready || self.cloud_answer_taken.is_some() {
            return Ok(());
        }
        let now_inst = self.clock.now();
        // A root that was adopted is probed at the root-check cadence
        // (a stat, cheap); creating one that never existed retries at
        // the slower ensure cadence. A probe held by the sign-in fails
        // before any request, so it runs at the fast cadence too and a
        // new sign-in is noticed quickly.
        let interval = if self
            .root_holds
            .of(crate::root_identity::RootSide::Cloud)
            .is_some()
            || self.sign_in_hold
        {
            Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS)
        } else {
            Duration::from_secs(constants::engine::CLOUD_ROOT_ENSURE_RETRY_SECONDS)
        };
        let Some(outcome) = self.harvest_or_start_cloud_probe(now_inst, interval, tick_now) else {
            return Ok(());
        };
        let answer = self.cloud_answer_call.take();
        let now = self.clock.now_system();
        let first_probe = std::mem::take(&mut self.first_cloud_probe_pending);
        let provider_name = self.app.provider().name();
        self.cloud_root_seen_missing = matches!(outcome, CloudRootOutcome::Missing);
        self.cloud_root_error = match &outcome {
            CloudRootOutcome::Unreachable(message)
            | CloudRootOutcome::StoreUnavailable(message) => Some(message.clone()),
            _ => None,
        };
        self.note_store_answer(&outcome);
        // A probe that read the root got through with the sign-in. The
        // run state is derived again, because a hold of the root that
        // is on already does not set it. A pause stays: the end of the
        // pause derives it.
        if matches!(
            outcome,
            CloudRootOutcome::Missing
                | CloudRootOutcome::Replaced { .. }
                | CloudRootOutcome::Answered { .. }
                | CloudRootOutcome::NewPlaceIsFree
        ) && self.release_sign_in_hold(now)
            && self.app.snapshot().run_state != RunState::Paused
        {
            self.restore_run_state_after_root_recovery("signed in again");
        }
        match outcome {
            CloudRootOutcome::Answered { identity } => match answer {
                // Applied with the rest of the answer, in its one write,
                // later in this tick.
                Some(decision_id) => self.cloud_answer_taken = Some((decision_id, identity)),
                None => logging::warning(
                    "A cloud root probe carried out an answer that it did not carry",
                    &[("identity", identity)],
                ),
            },
            CloudRootOutcome::Ready { adopted } => {
                let cloud_root = self.sync_scope.cloud_root.as_str();
                let recorded = match adopted {
                    Some(identity) => crate::root_identity::adopt_cloud(
                        &mut self.state_db,
                        provider_name,
                        cloud_root,
                        &identity,
                        now,
                    ),
                    None => crate::root_identity::note_cloud_place(
                        &mut self.state_db,
                        provider_name,
                        cloud_root,
                        now,
                    )
                    .map(|()| false),
                };
                let another_folder = match recorded {
                    Ok(another_folder) => another_folder,
                    Err(error) => {
                        // Nothing syncs with a root that has no record:
                        // the next probe finds the folder and records
                        // it.
                        logging::warning(
                            "Could not record the adopted cloud root; the next check tries again",
                            &[("error", error.to_string())],
                        );
                        self.first_cloud_probe_pending = first_probe;
                        return Ok(());
                    }
                };
                self.cloud_root_ready = true;
                self.release_sign_in_hold(now);
                self.release_root_hold(crate::root_identity::RootSide::Cloud, now);
                self.withdraw_root_questions(crate::root_identity::RootSide::Cloud, now)?;
                if another_folder {
                    self.ask_for_the_mirror_again(crate::root_identity::RootSide::Cloud, now);
                }
                if first_probe {
                    // The profile's start, not the end of an outage:
                    // the queue holds what the last run left, and the
                    // startup reconcile is queued already. With another
                    // folder as the cloud root, the deletions in that
                    // queue are about the folder before it.
                    if another_folder {
                        self.forget_the_outage()?;
                    }
                    self.restore_run_state_after_root_recovery("cloud root ready");
                    return Ok(());
                }
                if let Err(error) = self.forget_the_outage() {
                    logging::warning(
                        "Could not drop the deletions queued during the outage",
                        &[("error", error.to_string())],
                    );
                }
                // A recovered root may have drifted while unreachable: a
                // whole-scope reconcile converges it. The two-way walk
                // applies a cloud deletion here only to a file the sync
                // index vouches for.
                if let Err(error) = self.enqueue_startup_reconstruction_reconcile(now) {
                    logging::warning(
                        "Could not schedule the post-recovery whole-scope reconcile",
                        &[("error", format!("{error:?}"))],
                    );
                }
                self.restore_run_state_after_root_recovery("cloud root recovered");
            }
            CloudRootOutcome::Replaced { found } => {
                // A try of a `recreate` answer that failed can have made
                // the folder. While the record of that try holds, the
                // folder is the answer's: its next try takes it, and
                // nothing asks about it.
                if self
                    .root_holds
                    .of(crate::root_identity::RootSide::Cloud)
                    .is_some_and(|hold| hold.missing)
                    && self.a_try_of_recreate_waits(now)?
                {
                    return Ok(());
                }
                crate::root_identity::forget_cloud_creation(&mut self.state_db)?;
                if let Err(error) =
                    self.hold_for_replaced_root(crate::root_identity::RootSide::Cloud, found, now)
                {
                    logging::warning(
                        "Could not open the root-replaced decision",
                        &[("error", format!("{error:?}"))],
                    );
                }
            }
            CloudRootOutcome::Missing => {
                crate::root_identity::forget_cloud_creation(&mut self.state_db)?;
                self.hold_for_missing_root(crate::root_identity::RootSide::Cloud, now)?;
            }
            CloudRootOutcome::NewPlaceIsFree => {
                // The worker makes the folder at the next probe, which
                // starts on a later tick: this record is in the state
                // database by then.
                crate::root_identity::record_cloud_creation(
                    &mut self.state_db,
                    provider_name,
                    self.sync_scope.cloud_root.as_str(),
                    now,
                )?;
                self.first_cloud_probe_pending = first_probe;
                self.last_cloud_root_attempt_inst = None;
            }
            CloudRootOutcome::Unreachable(message)
            | CloudRootOutcome::StoreUnavailable(message) => {
                // The root gave no answer: the probe after this one is
                // still the first of the start.
                self.first_cloud_probe_pending = first_probe;
                // The answer is tried again after its wait, and the user
                // reads why in the log.
                if let Some(decision_id) = answer
                    && let Some(decision) = self.state_db.decision(decision_id)?
                {
                    self.retry_decision_later(&decision, message.clone(), tick_now);
                }
                logging::debug(
                    "Cloud root probe failed; retrying at the ensure cadence",
                    &[("error", message)],
                );
                // A provider that cannot read its sign-in says so before
                // it sends anything. A store that cannot be asked says
                // nothing of the sign-in, and a hold for one stays. Any
                // other failure came later: a sign-in is stored, and the
                // way to the cloud is what is missing. The status must
                // not go on asking for a sign-in that the user has just
                // given.
                let sign_in_is_stored =
                    self.store_unavailable.is_none() && self.note_stored_sign_in(now);
                if first_probe || sign_in_is_stored {
                    self.restore_run_state_after_root_recovery("cloud root checked");
                }
            }
            CloudRootOutcome::SignInRequired(message) => {
                self.first_cloud_probe_pending = first_probe;
                self.mark_sign_in_required(&message, now);
            }
        }
        // At each check: one that ended early shows it at the next.
        self.show_sign_in_reason();
        Ok(())
    }

    /// Whether a `recreate` answer about the cloud root waits for its
    /// next try after one that failed, and the record that the profile
    /// makes the folder is still recent.
    fn a_try_of_recreate_waits(&self, now: SystemTime) -> Result<bool, StateDbError> {
        use crate::root_identity::{MISSING_DECISION_KIND, OPTION_RECREATE, RootSide};
        let recorded = crate::root_identity::adopted_cloud_root(
            &self.state_db,
            self.app.provider().name(),
            self.sync_scope.cloud_root.as_str(),
            now,
        )?
        .is_some_and(|adopted| adopted.creation_recorded);
        Ok(recorded
            && self
                .state_db
                .resolved_unapplied_decisions()?
                .iter()
                .any(|decision| {
                    decision.kind == MISSING_DECISION_KIND
                        && decision.choice.as_deref() == Some(OPTION_RECREATE)
                        && decision.evidence["side"] == RootSide::Cloud.label()
                        && decision.evidence["root"] == self.sync_scope.cloud_root.as_str()
                        && self.decision_retries.contains_key(&decision.id)
                }))
    }

    /// Whether the answered decision `decision_id` still waits to be
    /// applied.
    fn answer_waits(&self, decision_id: i64) -> Result<bool, StateDbError> {
        Ok(self
            .state_db
            .decision(decision_id)?
            .is_some_and(|decision| decision.waits_to_be_applied()))
    }

    /// Harvests a cloud probe started on an earlier tick, or starts one
    /// when the cadence allows. `None` while nothing has landed.
    fn harvest_or_start_cloud_probe(
        &mut self,
        now_inst: Instant,
        interval: Duration,
        now: SystemTime,
    ) -> Option<CloudRootOutcome> {
        if let Some(call) = self.cloud_root_call.as_mut() {
            let outcome = call.take()?;
            self.cloud_root_call = None;
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(panic) => CloudRootOutcome::Unreachable(panic),
            };
            self.note_what_the_provider_holds(&outcome);
            self.note_when_the_root_was_found(&outcome);
            return Some(outcome);
        }
        let due = self
            .last_cloud_root_attempt_inst
            .map(|last| now_inst.saturating_duration_since(last) >= interval)
            .unwrap_or(true);
        if !due {
            return None;
        }
        let adopted = match crate::root_identity::adopted_cloud_root(
            &self.state_db,
            self.app.provider().name(),
            self.sync_scope.cloud_root.as_str(),
            self.clock.now_system(),
        ) {
            Ok(adopted) => adopted,
            Err(error) => {
                logging::warning(
                    "Could not read the recorded cloud root identity",
                    &[("error", error.to_string())],
                );
                return None;
            }
        };
        let answer = match self.cloud_answer_to_carry(adopted.as_ref(), now) {
            AnswerToCarry::Carry(decision_id, answer) => Some((decision_id, answer)),
            AnswerToCarry::Nothing => None,
            // The probe that would start now reads a root that the
            // answer changes; the one after the record carries it.
            AnswerToCarry::Wait => return None,
        };
        self.last_cloud_root_attempt_inst = Some(now_inst);
        self.cloud_probe_started_inst = Some(now_inst);
        self.cloud_answer_call = answer.map(|(decision_id, _)| decision_id);
        let answer = answer.map(|(_, answer)| answer);
        let provider = self.app.provider_handle();
        let cloud_root = self.sync_scope.cloud_root.clone();
        let device_id = self.device_id.clone();
        let makes_a_new_folder = makes_a_new_cloud_folder(self.sync_scope.sync_mode);
        let holds_the_root = self.cloud_root_taken;
        let mut call = crate::provider_jobs::ProviderCall::start(
            &self.provider_call_mode,
            "probe-cloud-root",
            move || {
                probe_cloud_root(
                    provider,
                    cloud_root.as_str(),
                    adopted,
                    makes_a_new_folder,
                    holds_the_root,
                    answer,
                    &device_id,
                )
            },
        );
        let outcome = match call.take() {
            Some(Ok(outcome)) => outcome,
            Some(Err(panic)) => CloudRootOutcome::Unreachable(panic),
            None => {
                self.cloud_root_call = Some(call);
                return None;
            }
        };
        self.note_what_the_provider_holds(&outcome);
        self.note_when_the_root_was_found(&outcome);
        Some(outcome)
    }

    /// Notes when a probe that found the cloud root started: the
    /// changes feed vouches for the root from then on. Any other answer
    /// leaves the feed nothing to vouch for. A probe that started after
    /// a report of the feed, and found the root or carried an answer
    /// out, ends the question that the report put.
    fn note_when_the_root_was_found(&mut self, outcome: &CloudRootOutcome) {
        let started = self.cloud_probe_started_inst.take();
        if started.is_some()
            && matches!(
                outcome,
                CloudRootOutcome::Ready { .. } | CloudRootOutcome::Answered { .. }
            )
        {
            self.cloud_root_in_question = false;
        }
        self.cloud_root_found =
            started.filter(|_| matches!(outcome, CloudRootOutcome::Ready { .. }));
    }

    /// The changes feed reported a change that can move the cloud root.
    /// A probe starts now, in place of one on its way that read the
    /// root before the change. No new work is leased, and the feed
    /// vouches for the root again, only after a probe found it.
    fn probe_the_cloud_root_now(&mut self, now: SystemTime) -> Result<(), DaemonRuntimeError> {
        logging::info(
            "The changes feed reported a change of the cloud root or of a folder above it; checking the root now",
            &[("cloud_root", self.sync_scope.cloud_root.clone())],
        );
        self.cloud_root_in_question = true;
        // A probe that carries an answer goes on: it reads the root
        // when it carries the answer out. It started before the change,
        // so what it finds does not vouch for the root.
        if self.cloud_answer_call.is_none() {
            self.cloud_root_call = None;
        }
        self.cloud_probe_started_inst = None;
        self.cloud_root_found = None;
        self.last_cloud_root_attempt_inst = None;
        self.last_root_check_inst = None;
        self.check_roots_if_due(now)
    }

    /// Whether the provider works in the adopted root after a probe: only
    /// a probe that found that root, or adopted a folder, leaves it so.
    /// Any other answer (a hold, a root that cannot be reached, a refused
    /// sign-in) has the next probe that finds the root take it again.
    fn note_what_the_provider_holds(&mut self, outcome: &CloudRootOutcome) {
        self.cloud_root_taken = matches!(
            outcome,
            CloudRootOutcome::Ready { .. } | CloudRootOutcome::Answered { .. }
        );
    }

    /// The answered question about the cloud root that the next probe
    /// carries out: the profile holds for it, and its wait after a try
    /// that failed is over. A `pull-only` profile makes no cloud folder,
    /// so it carries no `recreate`: the tick refuses that answer. A
    /// `recreate` waits for the record that the profile makes the
    /// folder, so a stop between the folder and the write of the answer
    /// finds that record: the first probe of the next start then
    /// carries the answer on, before any hold.
    fn cloud_answer_to_carry(
        &self,
        adopted: Option<&crate::root_identity::AdoptedCloudRoot>,
        now: SystemTime,
    ) -> AnswerToCarry {
        use crate::root_identity::{
            DECISION_KIND, MISSING_DECISION_KIND, OPTION_REATTACH, OPTION_RECREATE, RootSide,
        };
        let hold = self.root_holds.of(RootSide::Cloud);
        // A start whose cloud root has given no answer yet: an answer of
        // a run before this one can have made the folder already. A
        // hold of the local root does not change that.
        let start = hold.is_none() && self.first_cloud_probe_pending;
        if !start && hold.is_none() {
            return AnswerToCarry::Nothing;
        }
        let creation_recorded = adopted.is_some_and(|adopted| adopted.creation_recorded);
        let answers = match self.state_db.resolved_unapplied_decisions() {
            Ok(answers) => answers,
            Err(error) => {
                logging::warning(
                    "Could not read the answered decisions",
                    &[("error", error.to_string())],
                );
                return AnswerToCarry::Nothing;
            }
        };
        let mut wait = false;
        let carried = answers.into_iter().find_map(|decision| {
            if decision.evidence["side"] != RootSide::Cloud.label()
                || decision.evidence["root"] != self.sync_scope.cloud_root.as_str()
                || self
                    .decision_retries
                    .get(&decision.id)
                    .is_some_and(|retry| now < retry.next_attempt)
            {
                return None;
            }
            let answer = match (decision.kind.as_str(), decision.choice.as_deref()?) {
                (MISSING_DECISION_KIND, OPTION_RECREATE)
                    if (start || hold.is_some_and(|hold| hold.missing))
                        && crate::root_identity::offers_recreate(
                            RootSide::Cloud,
                            self.sync_scope.sync_mode,
                        ) =>
                {
                    CloudAnswer::Recreate
                }
                (DECISION_KIND, OPTION_REATTACH) if hold.is_some_and(|hold| !hold.missing) => {
                    CloudAnswer::Reattach
                }
                _ => return None,
            };
            if answer == CloudAnswer::Recreate && !creation_recorded {
                // The tick records that the profile makes the folder
                // once a probe saw no folder at the place, and the probe
                // after that record makes it. Until a probe saw that,
                // one looks first, without the answer. At a start, no
                // record means that no folder of this answer was made.
                wait = !start && self.cloud_root_seen_missing;
                return None;
            }
            Some((decision.id, answer))
        });
        match carried {
            Some((decision_id, answer)) => AnswerToCarry::Carry(decision_id, answer),
            None if wait => AnswerToCarry::Wait,
            None => AnswerToCarry::Nothing,
        }
    }

    /// Re-derives the run state once a root is back. An explicit pause
    /// (the user's) stays a pause: recovery never resumes silently.
    fn restore_run_state_after_root_recovery(&mut self, what: &str) {
        if self.app.snapshot().run_state != RunState::Paused
            && let Some(reason) = self.sign_in_reason()
        {
            self.app.set_run_state(RunState::Error, reason);
            return;
        }
        if let Some(hold) = self.root_holds.any() {
            let reason = hold.reason.clone();
            self.app.set_run_state(RunState::Error, reason);
            return;
        }
        if let Some(reason) = self.one_way_hold.clone() {
            self.app.set_run_state(RunState::Error, reason);
            return;
        }
        if !self.cloud_root_ready {
            let reason = match &self.cloud_root_error {
                Some(error) => format!(
                    "cloud root {} cannot be checked: {error}",
                    self.sync_scope.cloud_root
                ),
                None => format!(
                    "cloud root {} is unavailable; sync work is blocked until it comes back",
                    self.sync_scope.cloud_root
                ),
            };
            self.app.set_run_state(RunState::Error, reason);
            return;
        }
        if self.app.snapshot().run_state == RunState::Paused {
            return;
        }
        if self.first_local_check_pending
            && let Some(local_root) = &self.sync_scope.local_root
        {
            self.app.set_run_state(
                RunState::Starting,
                format!("checking the local folder {}", local_root.display()),
            );
            return;
        }
        if let Some(reason) = self
            .local_root_unreadable
            .clone()
            .or_else(|| self.local_marker_unreadable.clone())
        {
            self.app.set_run_state(RunState::Error, reason);
            return;
        }
        if let Some(reason) = &self.neighbour_wait {
            self.app.set_run_state(RunState::Starting, reason.clone());
            return;
        }
        if let Some(message) = &self.cloud_full {
            // Downloads and deletions go on; the state says what waits.
            self.app
                .set_run_state(RunState::Error, format!("uploads wait: {message}"));
            return;
        }
        if let Some(wait) = &self.device_full {
            // Uploads, deletions, and the downloads that fit go on.
            self.app
                .set_run_state(RunState::Error, format!("downloads wait: {}", wait.message));
            return;
        }
        if self.user_paused {
            // A hold that sat over the pause is gone. The pause is not.
            self.app
                .set_run_state(RunState::Paused, "user paused via vapor pause");
            return;
        }
        match self.sync_scope.local_root.as_ref() {
            Some(path) => self.app.set_run_state(
                RunState::Running,
                format!("{what}; watching {}", path.display()),
            ),
            None => self
                .app
                .set_run_state(RunState::Paused, "no local root configured"),
        }
    }

    /// A one-way mode overwrites and removes on one side. It runs only
    /// after the user acknowledged that for this mode and this pair of
    /// roots; until then the profile holds behind a decision and syncs
    /// nothing. A decision left from another mode or another pair of
    /// roots is withdrawn.
    fn hold_until_one_way_is_acknowledged(
        &mut self,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        use crate::one_way;
        let mode = self.sync_scope.sync_mode;
        let Some(local_root) = self.sync_scope.local_root.clone() else {
            return Ok(());
        };
        let cloud_root = self.sync_scope.cloud_root.clone();
        let wanted = one_way::fingerprint(mode, &local_root, &cloud_root);
        let asks_for_this_mirror = |decision: &crate::state_db::DecisionRecord| {
            decision.evidence["fingerprint"].as_str() == Some(wanted.as_str())
        };
        // A question about another mirror goes, also one that names
        // another local root: the profile had that folder before.
        let stale: Vec<i64> = self
            .state_db
            .decisions(false)?
            .into_iter()
            .filter(|decision| {
                decision.kind == one_way::DECISION_KIND
                    && (mode == vapor_shared::SyncMode::TwoWay || !asks_for_this_mirror(decision))
            })
            .map(|decision| decision.id)
            .collect();
        for id in stale {
            self.withdraw_decision(id, now)?;
        }
        let open = self
            .state_db
            .open_decision(one_way::DECISION_KIND, Some(&local_root))?;
        if mode == vapor_shared::SyncMode::TwoWay {
            // A confirmation is for the mirror that ran. A profile that
            // synced both ways since then holds changes the user made
            // on both sides, so a return to the mirror asks again.
            self.state_db
                .delete_state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY)?;
            return Ok(());
        }
        if one_way::acknowledged(&self.state_db, mode, &local_root, &cloud_root)? {
            // Confirmed on another surface while this question was open.
            if let Some(answered) = open.filter(asks_for_this_mirror) {
                self.withdraw_decision(answered.id, now)?;
            }
            return Ok(());
        }
        let decision_id = match open.filter(asks_for_this_mirror) {
            Some(decision) => decision.id,
            None => {
                let id = self.state_db.create_decision(
                    one_way::DECISION_KIND,
                    crate::state_db::DecisionScope::Profile,
                    Some(&local_root),
                    &one_way::question(mode, &local_root, &cloud_root),
                    &one_way::options(mode),
                    &serde_json::json!({
                        "mode": mode.as_config_value(),
                        "localRoot": local_root.display().to_string(),
                        "cloudRoot": cloud_root,
                        "fingerprint": wanted,
                    }),
                    now,
                )?;
                logging::warning(
                    "A one-way mode needs the user's confirmation; holding the profile behind a decision",
                    &[
                        ("sync_mode", mode.as_config_value().to_string()),
                        ("decision_id", id.to_string()),
                    ],
                );
                self.announce_decisions(&[id], now);
                id
            }
        };
        let reason = format!(
            "{} needs your confirmation before it runs: it overwrites and removes files; \
             answer decision #{decision_id} (vapor decisions list)",
            mode.as_config_value()
        );
        if self.app.snapshot().run_state != RunState::Paused {
            self.app.set_run_state(RunState::Error, reason.clone());
        }
        self.one_way_hold = Some(reason);
        Ok(())
    }

    /// A write that adopted another folder as a root ended the
    /// acknowledgement of a one-way mode: the mirror asks again before
    /// it runs over the new pair of roots. A question that cannot be
    /// written still holds the profile, and each tick tries to write it
    /// again.
    fn ask_for_the_mirror_again(&mut self, side: crate::root_identity::RootSide, now: SystemTime) {
        if self.sync_scope.sync_mode == vapor_shared::SyncMode::TwoWay {
            self.one_way_question_owed = None;
            return;
        }
        match self.hold_until_one_way_is_acknowledged(now) {
            Ok(()) => self.one_way_question_owed = None,
            Err(error) => {
                if self.one_way_question_owed.is_none() {
                    logging::error(
                        "Could not ask for the confirmation of a one-way mode; holding the profile",
                        &[("error", format!("{error:?}"))],
                    );
                }
                self.one_way_question_owed = Some(side);
                let reason = format!(
                    "{} needs its confirmation again for the new {} folder, and the question could not be written",
                    self.sync_scope.sync_mode.as_config_value(),
                    side.label()
                );
                if self.app.snapshot().run_state != RunState::Paused {
                    self.app.set_run_state(RunState::Error, reason.clone());
                }
                self.one_way_hold = Some(reason);
            }
        }
    }

    /// A name that this device still owed the cloud as one move, from a
    /// run in another mode. A mirror of the cloud sends nothing to it,
    /// so the move is never made, and the scan leaves the names of such
    /// a record out for as long as the record is there. The records go
    /// when the mirror runs, and not before: a profile that still waits
    /// for the confirmation of its mode can go back to the mode before,
    /// and then the move is still owed.
    fn drop_renames_that_a_mirror_owed(&mut self) -> Result<(), DaemonRuntimeError> {
        if self.sync_scope.sync_mode.allows_local_to_remote() || self.one_way_hold.is_some() {
            return Ok(());
        }
        let dropped = self.state_db.clear_name_carries()?;
        if dropped > 0 {
            logging::info(
                "Dropped the renames that were owed to the cloud: this mode sends nothing to it",
                &[
                    ("renames", dropped.to_string()),
                    (
                        "sync_mode",
                        self.sync_scope.sync_mode.as_config_value().to_string(),
                    ),
                ],
            );
        }
        Ok(())
    }

    /// Lets a held one-way profile run when the confirmation arrived
    /// from another surface: `vapor profiles add` on a terminal asks the
    /// question itself and records the answer in the state database,
    /// and the daemon can compose the profile before that write lands.
    fn release_one_way_hold_if_acknowledged(
        &mut self,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        use crate::one_way;
        let mode = self.sync_scope.sync_mode;
        let Some(local_root) = self.sync_scope.local_root.clone() else {
            return Ok(());
        };
        let cloud_root = self.sync_scope.cloud_root.clone();
        if !one_way::acknowledged(&self.state_db, mode, &local_root, &cloud_root)? {
            return Ok(());
        }
        if let Some(open) = self
            .state_db
            .open_decision(one_way::DECISION_KIND, Some(&local_root))?
        {
            self.withdraw_decision(open.id, now)?;
        }
        self.one_way_hold = None;
        self.drop_renames_that_a_mirror_owed()?;
        self.restore_run_state_after_root_recovery("one-way mode confirmed");
        logging::info(
            "One-way mode was confirmed on another surface; the profile runs as a strict mirror",
            &[("sync_mode", mode.as_config_value().to_string())],
        );
        Ok(())
    }

    /// Applies an `enable` answer: records the acknowledgement for the
    /// mirror the question was about and lets the profile run.
    fn enable_one_way_mode(
        &mut self,
        decision: &crate::state_db::DecisionRecord,
        now: SystemTime,
    ) -> Result<String, String> {
        use crate::one_way;
        let mode = self.sync_scope.sync_mode;
        let local_root = self
            .sync_scope
            .local_root
            .clone()
            .ok_or_else(|| "the profile has no local root".to_string())?;
        let cloud_root = self.sync_scope.cloud_root.clone();
        if decision.evidence["fingerprint"].as_str()
            != Some(one_way::fingerprint(mode, &local_root, &cloud_root).as_str())
        {
            // The answer is about a mirror this profile no longer is.
            return Ok("ignored: the profile's mode or roots changed since the question".into());
        }
        one_way::acknowledge(&mut self.state_db, mode, &local_root, &cloud_root, now)
            .map_err(|error| error.to_string())?;
        self.one_way_hold = None;
        self.drop_renames_that_a_mirror_owed()
            .map_err(|error| format!("{error:?}"))?;
        self.restore_run_state_after_root_recovery("one-way mode confirmed");
        logging::info(
            "One-way mode confirmed by the user; the profile runs as a strict mirror",
            &[("sync_mode", mode.as_config_value().to_string())],
        );
        Ok(format!(
            "enabled: {} runs for these two folders",
            mode.as_config_value()
        ))
    }

    /// Records the acknowledgement of this profile's one-way mode, the
    /// way an `enable` answer does.
    #[cfg(test)]
    pub(crate) fn acknowledge_one_way_mode(&mut self, now: SystemTime) {
        let open = self
            .state_db
            .open_decision(
                crate::one_way::DECISION_KIND,
                self.sync_scope.local_root.as_deref(),
            )
            .expect("read decision")
            .expect("a one-way profile asks before it runs");
        self.state_db
            .resolve_decision(open.id, crate::one_way::OPTION_ENABLE, now)
            .expect("answer");
        self.apply_resolved_decisions(now).expect("apply");
        assert!(self.one_way_hold.is_none(), "the answer releases the hold");
    }

    /// The text of the root of `side` as the questions about it name it.
    fn root_text(&self, side: crate::root_identity::RootSide) -> String {
        match side {
            crate::root_identity::RootSide::Local => self
                .sync_scope
                .local_root
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            crate::root_identity::RootSide::Cloud => self.sync_scope.cloud_root.clone(),
        }
    }

    /// The decision that a hold for a root question waits on. An open
    /// question that asks what the profile asks now is kept. One that
    /// asks about another path or in the words of another mode (the
    /// user changed the profile since) goes, and a new one opens. An
    /// answer to this very question that a run before this one recorded
    /// and did not apply is the one: the question is not asked twice.
    fn root_question(
        &mut self,
        kind: &str,
        side: crate::root_identity::RootSide,
        question: &str,
        options: &[crate::state_db::DecisionOption],
        evidence: serde_json::Value,
        now: SystemTime,
    ) -> Result<i64, DaemonRuntimeError> {
        let path = match side {
            crate::root_identity::RootSide::Local => self.sync_scope.local_root.clone(),
            crate::root_identity::RootSide::Cloud => None,
        };
        // A profile has one root on each side: an open question of this
        // kind about the side that asks anything else (another path,
        // the words of another mode) goes.
        let mut kept = None;
        for open in self.state_db.decisions(false)? {
            if open.kind != kind || open.evidence["side"] != side.label() {
                continue;
            }
            if kept.is_none()
                && open.path == path
                && open.question == question
                && open.options.as_slice() == options
            {
                kept = Some(open.id);
                continue;
            }
            self.withdraw_decision(open.id, now)?;
        }
        if let Some(id) = kept {
            return Ok(id);
        }
        let root = self.root_text(side);
        if let Some(answered) = self
            .state_db
            .resolved_unapplied_decisions()?
            .into_iter()
            .find(|decision| {
                decision.kind == kind
                    && decision.evidence["side"] == side.label()
                    && decision.evidence["root"] == root.as_str()
            })
        {
            return Ok(answered.id);
        }
        let id = self.state_db.create_decision(
            kind,
            crate::state_db::DecisionScope::Profile,
            path.as_deref(),
            question,
            options,
            &evidence,
            now,
        )?;
        logging::warning(
            if kind == crate::root_identity::MISSING_DECISION_KIND {
                "Sync root is missing; holding the profile until it returns"
            } else {
                "Sync root replaced; holding the profile behind a decision"
            },
            &[
                ("side", side.label().to_string()),
                ("root", root),
                ("decision_id", id.to_string()),
            ],
        );
        self.announce_decisions(&[id], now);
        Ok(id)
    }

    /// Opens (or finds) the `root-replaced` decision for `side` and holds
    /// the profile behind it.
    fn hold_for_replaced_root(
        &mut self,
        side: crate::root_identity::RootSide,
        found: Option<String>,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        use crate::root_identity::{DECISION_KIND, OPTION_REATTACH, question};
        if self.root_holds.of(side).is_some_and(|hold| !hold.missing) {
            return Ok(());
        }
        self.withdraw_root_decisions(side, crate::root_identity::MISSING_DECISION_KIND, now)?;
        let root = self.root_text(side);
        let mode = self.sync_scope.sync_mode;
        let options = [crate::state_db::DecisionOption {
            key: OPTION_REATTACH.to_string(),
            label: match mode {
                vapor_shared::SyncMode::TwoWay => {
                    "Reattach this folder and merge, deleting nothing".to_string()
                }
                mode => format!(
                    "Reattach this folder, then confirm {} again",
                    mode.as_config_value()
                ),
            },
        }];
        let decision_id = self.root_question(
            DECISION_KIND,
            side,
            &question(side, &root, found.as_deref(), mode),
            &options,
            serde_json::json!({
                "side": side.label(),
                "root": root,
                "found_identity": found,
            }),
            now,
        )?;
        let reason = format!(
            "{} root {root} is not the folder this profile adopted; answer decision #{decision_id} (vapor decisions list) or put the original folder back",
            side.label()
        );
        self.root_holds.set(RootHold {
            side,
            reason: reason.clone(),
            decision_id: Some(decision_id),
            missing: false,
        });
        if self.app.snapshot().run_state != RunState::Paused {
            self.app.set_run_state(RunState::Error, reason);
        }
        Ok(())
    }

    /// Holds the profile because a root went away, with a `root-missing`
    /// decision. Where the mode lets the folder be made again empty, the
    /// user can ask for that instead of waiting.
    fn hold_for_missing_root(
        &mut self,
        side: crate::root_identity::RootSide,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        use crate::root_identity::{MISSING_DECISION_KIND, missing_options, missing_question};
        if self.root_holds.of(side).is_some_and(|hold| hold.missing) {
            return Ok(());
        }
        self.withdraw_root_decisions(side, crate::root_identity::DECISION_KIND, now)?;
        let root = self.root_text(side);
        let mode = self.sync_scope.sync_mode;
        let decision_id = self.root_question(
            MISSING_DECISION_KIND,
            side,
            &missing_question(side, &root, mode),
            &missing_options(side, mode),
            serde_json::json!({
                "side": side.label(),
                "root": root,
            }),
            now,
        )?;
        let reason = format!(
            "{} root {root} is missing; Vapor waits for it and never re-creates a folder it synced before (decision #{decision_id}: vapor decisions list)",
            side.label()
        );
        self.root_holds.set(RootHold {
            side,
            reason: reason.clone(),
            decision_id: Some(decision_id),
            missing: true,
        });
        if self.app.snapshot().run_state != RunState::Paused {
            self.app.set_run_state(RunState::Error, reason);
        }
        Ok(())
    }

    /// Withdraws every open decision of `kind` about `side`: the
    /// condition it asked about is gone.
    fn withdraw_root_decisions(
        &mut self,
        side: crate::root_identity::RootSide,
        kind: &str,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        for decision in self.state_db.decisions(false)? {
            if decision.kind == kind && decision.evidence["side"] == side.label() {
                self.withdraw_decision(decision.id, now)?;
                if let Some(timeline) = &self.timeline {
                    timeline.push(
                        constants::timeline::KIND_DECISION,
                        self.profile_id.clone(),
                        format!(
                            "Decision {} ({kind}) withdrawn: the {} root changed state",
                            decision.id,
                            side.label()
                        ),
                        now,
                    );
                }
            }
        }
        Ok(())
    }

    /// Clears a hold on `side` once its root is back or reattached,
    /// withdrawing the decision the hold was waiting on.
    fn release_root_hold(&mut self, side: crate::root_identity::RootSide, now: SystemTime) {
        let Some(hold) = self.root_holds.of(side).cloned() else {
            return;
        };
        if let Some(decision_id) = hold.decision_id
            && let Ok(Some(decision)) = self.state_db.decision(decision_id)
            && decision.is_open()
        {
            if let Err(error) = self.withdraw_decision(decision_id, now) {
                logging::warning(
                    "Could not withdraw the root-replaced decision",
                    &[("error", error.to_string())],
                );
            }
            if let Some(timeline) = &self.timeline {
                timeline.push(
                    constants::timeline::KIND_DECISION,
                    self.profile_id.clone(),
                    format!(
                        "Decision {decision_id} ({}) withdrawn: the original {} root is back",
                        decision.kind,
                        side.label()
                    ),
                    now,
                );
            }
        }
        self.root_holds.clear(side);
        self.local_root_changed |= side == crate::root_identity::RootSide::Local;
        logging::info(
            "Sync root is back; releasing the profile",
            &[("side", side.label().to_string())],
        );
    }

    /// Checks both roots on a cadence, each through a worker: the local
    /// one reads the marker, the cloud one probes the provider. What a
    /// worker found lands on a later tick, and the root counts as it was
    /// until then.
    fn check_roots_if_due(&mut self, now: SystemTime) -> Result<(), DaemonRuntimeError> {
        let now_inst = self.clock.now();
        let interval = Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS);
        let due = self
            .last_root_check_inst
            .map(|last| now_inst.saturating_duration_since(last) >= interval)
            .unwrap_or(true);
        // A check that is in flight is harvested when it answers, not
        // at the next cadence: a root in doubt holds work until then.
        if !due
            && self.cloud_root_call.is_none()
            && self.local_root_call.is_none()
            && self.disk_look_call.is_none()
        {
            return Ok(());
        }
        if due {
            self.last_root_check_inst = Some(now_inst);
        }
        if let Some(local_root) = self.sync_scope.local_root.clone() {
            if let Some((decision_id, _)) = &self.local_answer_taken
                && !self.answer_waits(*decision_id)?
            {
                self.local_answer_taken = None;
            }
            if due && self.local_root_call.is_none() && self.local_answer_taken.is_none() {
                let first_contact = crate::root_identity::recorded_identity(
                    &self.state_db,
                    crate::root_identity::RootSide::Local,
                )?
                .is_none();
                self.start_local_look(
                    LocalRootJob::Check,
                    crate::root_identity::LocalRootTask::Check { first_contact },
                );
            }
            match self.harvest_local_look() {
                Some((
                    LocalRootJob::Check,
                    crate::root_identity::LocalRootLook::Elsewhere(path),
                )) => {
                    if self.local_root_elsewhere.as_ref() != Some(&path) {
                        logging::info(
                            "The path of the local root leads to another folder, or to its folder under another spelling; holding the profile until it is composed on that path",
                            &[
                                ("watched", local_root.display().to_string()),
                                ("now", path.display().to_string()),
                            ],
                        );
                    }
                    self.local_root_elsewhere = Some(path);
                }
                Some((LocalRootJob::Check, look)) => {
                    if self.local_root_elsewhere.take().is_some() {
                        logging::info(
                            "The path of the local root leads to the watched folder again",
                            &[("path", local_root.display().to_string())],
                        );
                    }
                    let status = crate::root_identity::settle_local_look(
                        &mut self.state_db,
                        &local_root,
                        look,
                        now,
                    )?;
                    self.note_local_root_status(status, now)?;
                }
                Some((LocalRootJob::Answer(decision_id), look)) => {
                    self.local_answer_taken = Some((decision_id, look));
                }
                None => {}
            }
        }
        self.look_at_disks(due, now);
        // While the changes feed reports each change that can move the
        // cloud root, it does the check, and a probe runs on a long
        // timer for a report that never came. A probe costs a request
        // for each folder of the path.
        let cloud_interval = if self.remote_poller.covers_the_root(
            self.app.provider().capabilities(),
            self.app.snapshot().throttle_state,
            now_inst,
            self.cloud_root_found,
        ) {
            Duration::from_secs(constants::engine::CLOUD_ROOT_CHECK_FALLBACK_SECONDS)
        } else {
            interval
        };
        if self.cloud_root_ready
            && self
                .root_holds
                .of(crate::root_identity::RootSide::Cloud)
                .is_none()
            && let Some(outcome) = self.harvest_or_start_cloud_probe(now_inst, cloud_interval, now)
        {
            self.note_store_answer(&outcome);
            match outcome {
                CloudRootOutcome::Ready { .. } => {
                    if self.release_sign_in_hold(now) {
                        self.restore_run_state_after_root_recovery("signed in again");
                    }
                }
                CloudRootOutcome::SignInRequired(message) => {
                    self.mark_sign_in_required(&message, now);
                }
                CloudRootOutcome::Unreachable(message)
                | CloudRootOutcome::StoreUnavailable(message) => logging::debug(
                    "Cloud root check failed; keeping the last known state",
                    &[("error", message)],
                ),
                CloudRootOutcome::Missing => {
                    self.release_sign_in_hold(now);
                    self.mark_cloud_root_unavailable("the cloud root is missing", now);
                    self.cloud_root_seen_missing = true;
                    self.hold_for_missing_root(crate::root_identity::RootSide::Cloud, now)?;
                }
                CloudRootOutcome::Replaced { found } => {
                    self.release_sign_in_hold(now);
                    // Not ready while the profile holds: the retry checks
                    // the root at the pace of this check, and lifts the
                    // hold when the adopted folder is back.
                    self.cloud_root_ready = false;
                    self.cloud_root_seen_missing = false;
                    self.hold_for_replaced_root(crate::root_identity::RootSide::Cloud, found, now)?;
                }
                // A root that is ready has its place on record, and only
                // the probe of a held root carries an answer, so no probe
                // of it gives these. If one does, the retry takes it
                // from here.
                CloudRootOutcome::NewPlaceIsFree | CloudRootOutcome::Answered { .. } => {
                    self.mark_cloud_root_unavailable("the cloud root changed", now);
                }
            }
            self.show_sign_in_reason();
        }
        Ok(())
    }

    /// Checks at the pace of the root checks that each folder of the set
    /// is still on another disk, and finds a disk mounted inside the
    /// local root since the last walk. No event says that a disk came
    /// or left. A worker reads the mounts and the device of each folder.
    fn look_at_disks(&mut self, due: bool, now: SystemTime) {
        if due
            && self.disk_look_call.is_none()
            && let (Some(volumes), Some(folders)) =
                (self.volumes.clone(), self.other_volume_folders.clone())
        {
            self.disk_look_call = Some(crate::provider_jobs::ProviderCall::start(
                &self.provider_call_mode,
                "look-at-disks",
                move || {
                    let look = volumes.look();
                    // With a root that cannot be read, every folder would
                    // look as if its disk left: the root check answers
                    // for a root that is away.
                    if !look.read_the_root() {
                        return DiskLook {
                            sides: Vec::new(),
                            mounted: None,
                        };
                    }
                    let known: Vec<PathBuf> = folders.keys().cloned().collect();
                    // A mount of a folder of the same device (a bind
                    // mount) syncs, as the walk judges it.
                    let mounted = volumes.mount_points_inside(&known).map(|points| {
                        points
                            .into_iter()
                            .filter(|point| {
                                look.side_of_the_disk(point)
                                    == Some(crate::volumes::DiskSide::ThisDevice)
                            })
                            .collect()
                    });
                    let sides = folders
                        .into_iter()
                        .map(|(folder, was)| {
                            // Only an absent folder or one on the volume
                            // of the root says that the disk left: a
                            // folder that cannot be read keeps its side.
                            let side = match std::fs::symlink_metadata(&folder) {
                                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                                    Some(was)
                                }
                                _ => look.side_of_the_disk(&folder),
                            };
                            (folder, side)
                        })
                        .collect();
                    DiskLook { sides, mounted }
                },
            ));
        }
        let Some(result) = self.disk_look_call.as_mut().and_then(|call| call.take()) else {
            return;
        };
        self.disk_look_call = None;
        match result {
            Ok(look) => self.settle_disk_look(look, now),
            Err(panic) => logging::error(
                "The check of the disks inside the sync folders failed",
                &[("error", panic)],
            ),
        }
    }

    /// Applies what the check of the disks found. A folder whose disk
    /// left leaves the set and is walked, so what the disk hid syncs
    /// now. A disk mounted inside the local root joins the set. A walk
    /// that runs sets the set again when it ends.
    fn settle_disk_look(&mut self, look: DiskLook, now: SystemTime) {
        // A root that is not the adopted folder says nothing about the
        // disks of the adopted one.
        if self.first_local_check_pending
            || self
                .root_holds
                .of(crate::root_identity::RootSide::Local)
                .is_some()
        {
            return;
        }
        let Some(folders) = self.other_volume_folders.as_mut() else {
            return;
        };
        for (folder, side) in look.sides {
            match side {
                Some(side) => {
                    if let Some(held) = folders.get_mut(&folder) {
                        *held = side;
                    }
                }
                None => {
                    let Some(was) = folders.remove(&folder) else {
                        continue;
                    };
                    self.other_volume_dirs_reported.remove(&folder);
                    logging::info(
                        "A disk left a folder inside a sync folder; the folder syncs again",
                        &[(
                            "folder",
                            name_other_volume_folder(&self.sync_scope, &folder, was),
                        )],
                    );
                    self.scheduler
                        .upsert_intent(folder, PendingIntentKind::ReconcileSubtree, now);
                }
            }
        }
        // A disk under an ignored folder is the rule's, as in a walk.
        let ignored = |folder: &Path| {
            self.path_filter
                .as_ref()
                .is_some_and(|filter| filter.should_ignore_kind(folder, true))
        };
        for folder in look
            .mounted
            .into_iter()
            .flatten()
            .filter(|folder| !ignored(folder))
        {
            add_other_volume_folder(
                folders,
                &mut self.other_volume_dirs_reported,
                &self.sync_scope,
                &folder,
                crate::volumes::DiskSide::ThisDevice,
            );
        }
    }

    /// Starts a worker that looks at the local root for `job`. A check
    /// of an adopted root first resolves the configured path again.
    fn start_local_look(&mut self, job: LocalRootJob, task: crate::root_identity::LocalRootTask) {
        let Some(root) = self.sync_scope.local_root.clone() else {
            return;
        };
        let configured = self.configured_local_root.clone();
        let device_id = self.device_id.clone();
        let now = self.clock.now_system();
        let call = crate::provider_jobs::ProviderCall::start(
            &self.provider_call_mode,
            "look-at-local-root",
            move || {
                crate::root_identity::look_at_the_configured_local_root(
                    configured.as_deref(),
                    &root,
                    task,
                    &device_id,
                    now,
                )
            },
        );
        self.local_root_call = Some((job, call));
    }

    /// What the worker that looks at the local root found, once it has
    /// landed. A worker that panicked read nothing.
    fn harvest_local_look(
        &mut self,
    ) -> Option<(LocalRootJob, crate::root_identity::LocalRootLook)> {
        let (_, call) = self.local_root_call.as_mut()?;
        let result = call.take()?;
        let (job, _) = self.local_root_call.take()?;
        Some((
            job,
            result.unwrap_or_else(|panic| crate::root_identity::LocalRootLook::Present(Err(panic))),
        ))
    }

    /// Acts on what a look at the local root found: the hold it starts
    /// or lifts, and the end of the start of the profile.
    fn note_local_root_status(
        &mut self,
        status: crate::root_identity::RootStatus,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        use crate::root_identity::{RootSide, RootStatus};
        let first_check = std::mem::take(&mut self.first_local_check_pending);
        let marker_was_unreadable = match &status {
            RootStatus::Unreachable(_) => false,
            _ => self.local_marker_unreadable.take().is_some(),
        };
        match status {
            RootStatus::Ready => {
                if first_check && let Some(local_root) = self.sync_scope.local_root.clone() {
                    // The adopted folder, found at the path that the
                    // profile has now. When the user moved it there, the
                    // sync index and the queue still name the path
                    // before, and they go before anything reads them.
                    crate::root_identity::settle_local_path(&mut self.state_db, &local_root, now)?;
                }
                if self.root_holds.of(RootSide::Local).is_some() {
                    self.release_root_hold(RootSide::Local, now);
                    self.enqueue_startup_reconstruction_reconcile(now)?;
                    self.restore_run_state_after_root_recovery("local root is back");
                } else if std::mem::take(&mut self.reconcile_after_root_check) {
                    self.enqueue_startup_reconstruction_reconcile(now)?;
                } else if (first_check || marker_was_unreadable)
                    && (!self.first_cloud_probe_pending || self.cloud_root_ready)
                {
                    // A first probe of the cloud root that has not
                    // landed sets the state when it does.
                    self.restore_run_state_after_root_recovery("local root checked");
                }
                // A question left by a start that found no folder
                // here, or another one, is moot now that the adopted
                // folder is here.
                self.withdraw_root_questions(RootSide::Local, now)?;
            }
            RootStatus::Missing => {
                self.reconcile_after_root_check = false;
                self.hold_for_missing_root(RootSide::Local, now)?;
            }
            RootStatus::Replaced { found, .. } => {
                self.reconcile_after_root_check = false;
                self.hold_for_replaced_root(RootSide::Local, found, now)?;
            }
            // A marker that cannot be read says nothing about which
            // folder this is. The guards hold every lease on the root
            // until a read works, and status says why.
            RootStatus::Unreachable(reason) => {
                self.local_marker_unreadable = Some(reason);
                if !self.first_cloud_probe_pending || self.cloud_root_ready {
                    self.restore_run_state_after_root_recovery("local root checked");
                }
            }
        }
        Ok(())
    }

    /// The guards found a marker file that no worker read: a worker
    /// reads it now, unless one is on its way or already read this very
    /// file. A file that cannot be read is read again at the cadence of
    /// the check, not at every tick.
    fn ask_for_a_local_look(
        &mut self,
        root: &std::path::Path,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        if self.local_root_call.is_some() {
            return Ok(());
        }
        let stamp = crate::root_identity::marker_stamp(root);
        if self.local_look_asked_for == Some(stamp) {
            return Ok(());
        }
        self.local_look_asked_for = Some(stamp);
        self.last_root_check_inst = None;
        self.check_roots_if_due(now)
    }

    /// Drains any pause / resume / flush / reconcile requests recorded
    /// on the attached `RuntimeControl` and applies them. Called at
    /// the top of every tick.
    fn apply_pending_control_requests(
        &mut self,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        // Snapshot the pending requests up-front so we can drop the
        // immutable borrow on `self.runtime_control` before mutating
        // `self` via `enqueue_startup_reconstruction_reconcile`.
        let (pause_request, reconcile_request) = match self.runtime_control.as_ref() {
            Some(control) => (
                control.take_pause_request(),
                control.take_reconcile_request(),
            ),
            None => (None, false),
        };
        // `vapor reconcile` is the user's own request: a whole-scope
        // scan now, plus the boost that releases deferred work, so what
        // the scan finds moves at once.
        if reconcile_request {
            if let Some(timeline) = &self.timeline {
                timeline.push(
                    constants::timeline::KIND_RECONCILE,
                    self.profile_id.as_str(),
                    "reconcile requested by the user",
                    now,
                );
            }
            logging::info("Reconcile requested by the user", &[]);
        }

        if let Some(pause) = pause_request {
            self.user_paused = pause;
            if pause {
                self.app
                    .set_run_state(RunState::Paused, "user paused via vapor pause");
            } else {
                // The pause ends. The state then says what still stops
                // work, if anything does: a sign-in, a question about a
                // root or about a one-way mode, a cloud root that is not
                // there, a full cloud. Reporting Running over one of
                // those would hide the real blocker, since the tick loop
                // still leases nothing.
                self.app
                    .set_run_state(RunState::Running, "user resumed via vapor resume");
                self.restore_run_state_after_root_recovery("user resumed via vapor resume");
            }
        }
        if reconcile_request {
            // Execution still answers to the normal throttle ladder, so
            // device-impact invariants hold; deferred reconciles release
            // at once and the cloud feed polls on the next tick.
            let window = Duration::from_secs(constants::engine::RECONCILE_BOOST_SECONDS);
            self.reconcile_boost_until_inst = Some(self.clock.now() + window);
            self.remote_poller.request_immediate_poll();
            logging::info(
                "Reconcile boost activated",
                &[(
                    "window_seconds",
                    constants::engine::RECONCILE_BOOST_SECONDS.to_string(),
                )],
            );
        }
        if reconcile_request {
            // The scan of the whole tree that the user asks for takes the
            // place of a stopped scan of a part of it. A whole-scope scan
            // that stopped is the same scan: its row is due at once, and
            // it goes on from its place.
            if self.scan_that_stopped.is_some()
                && self.running_reconcile_intent_id.is_none()
                && self
                    .reconcile_walker
                    .as_ref()
                    .is_some_and(|walker| !walker.is_whole_scope())
            {
                self.forget_the_walk();
            }
            self.enqueue_whole_scope_reconcile(now)?;
            self.try_uploads_that_wait_for_room(now)?;
            self.try_downloads_that_wait_for_room("on the user's request", true, now)?;
            // What waits in a retry backoff is tried now: the user may
            // have fixed its cause, and asked for a sync to see.
            let woken = self.state_db.wake_all_retries(now)?;
            if woken > 0 {
                logging::info(
                    "Trying the waiting retries at once on the user's request",
                    &[("retries", woken.to_string())],
                );
            }
        }
        Ok(())
    }

    /// Uploads that waited for room in the cloud when the daemon
    /// stopped still wait: the queue rows say so. The state says it
    /// from the start, not only when the next upload meets the full
    /// cloud.
    fn recall_uploads_that_wait_for_room(&mut self) -> Result<(), DaemonRuntimeError> {
        if let Some(message) = self.state_db.wait_for_cloud_room_message()? {
            self.cloud_full = Some(message);
        }
        Ok(())
    }

    /// The user asked for sync now while uploads wait for room in the
    /// cloud. The user may have just made that room, so the uploads are
    /// tried at once and the state stops saying that they wait. A cloud
    /// that is still full says so again at the first upload.
    fn try_uploads_that_wait_for_room(
        &mut self,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        let released = self.state_db.end_wait_for_cloud_room(now)?;
        let owed = self.staged_executor.try_owed_transfer_for_room_now();
        if self.cloud_full.take().is_none() && released == 0 && !owed {
            return Ok(());
        }
        logging::info(
            "Trying the uploads that wait for room in the cloud, on the user's request",
            &[
                ("profile_id", self.profile_id.clone()),
                ("uploads", released.to_string()),
            ],
        );
        if let Some(timeline) = &self.timeline {
            timeline.push(
                constants::timeline::KIND_CLOUD_FULL,
                self.profile_id.clone(),
                "Trying the waiting uploads now, on request",
                now,
            );
        }
        self.restore_run_state_after_root_recovery("uploads are tried again on request");
        Ok(())
    }

    /// Room on this device for the downloads of every profile.
    pub fn attach_device_room(&mut self, room: Arc<crate::device_room::DeviceRoom>) {
        self.device_room = Some(room);
    }

    /// A download found no room on this device; `size` is its payload,
    /// or `None` for a write that found no room. The first one tells
    /// the user (a WARNING, the timeline, the run reason). A later one
    /// keeps the wait, and the reason and the smallest payload up to
    /// date.
    fn mark_device_full(&mut self, message: &str, size: Option<u64>, now: SystemTime) {
        if let Some(wait) = &mut self.device_full {
            wait.smallest = match (wait.smallest, size) {
                (Some(smallest), Some(size)) => Some(smallest.min(size)),
                (smallest, size) => smallest.or(size),
            };
            if wait.message != message {
                wait.message = message.to_string();
                self.restore_run_state_after_root_recovery("another download waits for room");
            }
            return;
        }
        self.device_full = Some(DeviceFullWait {
            message: message.to_string(),
            smallest: size,
        });
        self.last_device_room_look_inst = Some(self.clock.now());
        logging::warning(
            "This device has no room; downloads wait until it has",
            &[
                ("profile_id", self.profile_id.clone()),
                ("reason", message.to_string()),
            ],
        );
        if let Some(timeline) = &self.timeline {
            timeline.push(
                constants::timeline::KIND_DEVICE_FULL,
                self.profile_id.clone(),
                format!("This device has no room: downloads wait. {message}"),
                now,
            );
        }
        self.restore_run_state_after_root_recovery("this device is full");
    }

    /// While downloads wait for room on this device, a worker reads the
    /// room at each check of the roots. Room for the smallest of them
    /// lets every one try again. The wait ends when none waits in the
    /// queue any more.
    fn look_at_device_room(&mut self, now: SystemTime) -> Result<(), DaemonRuntimeError> {
        if let Some(call) = self.device_room_call.as_mut()
            && let Some(result) = call.take()
        {
            self.device_room_call = None;
            // A read that failed says nothing of the room: the downloads
            // keep their wait until a read works or their own time comes.
            if matches!(result, Ok(Ok(true))) {
                self.try_downloads_that_wait_for_room("this device has room again", false, now)?;
            }
        }
        if self.device_full.is_none() {
            return Ok(());
        }
        let now_inst = self.clock.now();
        let interval = Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS);
        if self
            .last_device_room_look_inst
            .is_some_and(|last| now_inst.saturating_duration_since(last) < interval)
        {
            return Ok(());
        }
        self.last_device_room_look_inst = Some(now_inst);
        if self.end_device_full_wait_if_over(now)? {
            return Ok(());
        }
        let smallest = self.device_full.as_ref().and_then(|wait| wait.smallest);
        if self.device_room_call.is_none()
            && let (Some(size), Some(room), Some(root)) = (
                smallest,
                self.device_room.clone(),
                self.sync_scope.local_root.clone(),
            )
        {
            self.device_room_call = Some(crate::provider_jobs::ProviderCall::start(
                &self.provider_call_mode,
                "read-device-room",
                move || room.holds(&root, size),
            ));
        }
        Ok(())
    }

    /// Tells the room that the trash gave to the downloads of this
    /// profile: an INFO line and a timeline entry for each time. Nobody
    /// has to act, and the download went on.
    fn tell_what_the_trash_gave(&mut self, now: SystemTime) {
        let Some(room) = &self.device_room else {
            return;
        };
        for gift in room.take_gifts_of(&self.profile_id) {
            logging::info(
                "Removed the oldest days of the trash to make room for a download",
                &[
                    ("profile_id", self.profile_id.clone()),
                    ("days", gift.days.to_string()),
                    ("bytes", gift.bytes.to_string()),
                ],
            );
            if !gift.room_came {
                logging::info(
                    "The trash gave its oldest days and the room did not come, as under a local snapshot; downloads take no room from the trash of that volume for a while",
                    &[
                        ("profile_id", self.profile_id.clone()),
                        ("bytes", gift.bytes.to_string()),
                        (
                            "pause_seconds",
                            constants::engine::TRASH_ROOM_PAUSE_SECONDS.to_string(),
                        ),
                    ],
                );
            }
            if let Some(timeline) = &self.timeline {
                timeline.push(
                    constants::timeline::KIND_TRASH_ROOM,
                    self.profile_id.clone(),
                    format!(
                        "The trash gave its oldest {} ({}) to make room for a download",
                        if gift.days == 1 {
                            "day".to_string()
                        } else {
                            format!("{} days", gift.days)
                        },
                        vapor_shared::size_text(gift.bytes)
                    ),
                    now,
                );
            }
        }
    }

    /// Ends the wait for room on this device when no download waits in
    /// the queue any more: each one was leased, landed, or went. Returns
    /// whether it ended.
    fn end_device_full_wait_if_over(&mut self, now: SystemTime) -> Result<bool, StateDbError> {
        if self.device_full.is_none() || self.state_db.wait_for_device_room_message()?.is_some() {
            return Ok(false);
        }
        self.device_full = None;
        logging::info(
            "Downloads come down again; this device has room",
            &[("profile_id", self.profile_id.clone())],
        );
        if let Some(timeline) = &self.timeline {
            timeline.push(
                constants::timeline::KIND_DEVICE_FULL,
                self.profile_id.clone(),
                "This device has room again: downloads go on",
                now,
            );
        }
        self.restore_run_state_after_root_recovery("this device has room again");
        Ok(true)
    }

    /// The downloads that wait for room on this device are due now: the
    /// ones that found no room before they wrote, and with `after_write`
    /// the ones whose write found no room too. The ones that still find
    /// no room say so again, with the room of that moment.
    fn try_downloads_that_wait_for_room(
        &mut self,
        why: &str,
        after_write: bool,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        let released = if after_write {
            self.state_db.end_every_wait_for_device_room(now)?
        } else {
            self.state_db.end_wait_for_device_room(now)?
        };
        if let Some(wait) = &mut self.device_full {
            wait.smallest = None;
        }
        if released > 0 {
            logging::info(
                "Trying the downloads that wait for room on this device",
                &[
                    ("profile_id", self.profile_id.clone()),
                    ("downloads", released.to_string()),
                    ("why", why.to_string()),
                ],
            );
        }
        Ok(())
    }

    /// Downloads that waited for room on this device when the daemon
    /// stopped still wait: the queue rows say so, and the state says it
    /// from the start. They try again once now: the room may be free.
    fn recall_downloads_that_wait_for_room(
        &mut self,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        if let Some(message) = self.state_db.wait_for_device_room_message()? {
            self.device_full = Some(DeviceFullWait {
                message,
                smallest: None,
            });
            self.state_db.end_every_wait_for_device_room(now)?;
            self.restore_run_state_after_root_recovery("downloads wait for room on this device");
        }
        Ok(())
    }

    fn sample_throttle_inputs(&mut self, now: SystemTime, inputs: ThrottleInputs) {
        // Sampling cadence uses the monotonic clock so wall-clock rewinds
        // cannot force an extra sample (or skip one). The injected clock
        // makes that property test-checkable.
        let now_inst = self.clock.now();
        let should_sample = self
            .last_throttle_sample_inst
            .map(|last| now_inst.saturating_duration_since(last) >= self.throttle_sample_interval)
            .unwrap_or(true);
        if should_sample {
            let slower_direction_kbps = [
                crate::bandwidth::TransferDirection::Upload,
                crate::bandwidth::TransferDirection::Download,
            ]
            .into_iter()
            .filter_map(|direction| {
                self.bandwidth
                    .capacity_bytes_per_second(direction, now_inst)
            })
            .min()
            .map(|bytes_per_second| {
                u32::try_from(bytes_per_second * 8 / 1_000).unwrap_or(u32::MAX)
            });
            self.app.set_link_capacity_kbps(slower_direction_kbps);
            let decision = self.app.apply_throttle_inputs(inputs);
            self.last_throttle_sample_inst = Some(now_inst);
            // Loop-prevention TTL sweeps share the 1s sampling cadence
            // (`data-flow.md §Loop prevention`).
            self.local_echoes.purge_expired(now);
            self.remote_echoes.purge_expired(now);

            // Resource budget evaluation on the same
            // cadence: resolve ceilings, scale workgate caps, retarget
            // the bandwidth shaper, and react to the memory ceiling.
            // Idle boost reads the state of the host, which leaves the
            // daemon's own CPU out: boost is what lets that CPU go higher.
            let idle_for = self.idle_notifier.idle_for();
            let ceilings = self
                .resource_budget
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .tick(decision.host_state, &inputs, idle_for, now_inst);
            self.app
                .apply_resource_cpu_ceiling(ceilings.cpu_percent, now);
            // The ceiling is a share of what the link carries, and the
            // link is measured: the OS figure is only where the
            // estimate starts.
            self.bandwidth.set_os_reported_kbps(inputs.link_speed_kbps);
            self.bandwidth
                .apply_ceiling(ceilings.bandwidth_percent, now_inst);
            self.apply_memory_ceiling(ceilings.memory_percent, &inputs);
            self.latest_ceilings = Some(ceilings);
            self.last_sampled_inputs = Some(inputs);
        }
    }

    /// Memory-ceiling reactions. The ceiling is a share of device
    /// memory, compared with the resident size the host reports for
    /// the daemon. While the process sits over its share the bounded
    /// caches trim toward their documented floors; they are restored
    /// once it is clearly under (hysteresis at half the share). The
    /// caches are bounded by their own capacity, so a host without a
    /// memory sampler gets no trim: a count of cache entries says
    /// nothing about memory, and a bulk transfer, which fills the echo
    /// caches, is when an evicted echo costs a planning pass with a
    /// hash and a remote probe.
    fn apply_memory_ceiling(&mut self, memory_percent: u8, inputs: &ThrottleInputs) {
        let (Some(resident), Some(device)) =
            (inputs.vapor_memory_bytes, inputs.device_memory_bytes)
        else {
            return;
        };
        if device == 0 {
            return;
        }
        let share = device / 100 * u64::from(memory_percent);

        if resident > share {
            let squeezed_ttl =
                Duration::from_millis(vapor_shared::constants::self_write_cache::MIN_TTL_MILLIS);
            let squeezed_entries = vapor_shared::constants::self_write_cache::MIN_ENTRIES;
            self.local_echoes.set_bounds(squeezed_ttl, squeezed_entries);
            self.remote_echoes
                .set_bounds(squeezed_ttl, squeezed_entries);
            if let Some(timeline) = &self.timeline {
                // Capture the configured capacity once so it can be
                // restored when pressure clears (without it, a single
                // transient squeeze permanently shrank the timeline).
                let configured = *self
                    .timeline_default_entries
                    .get_or_insert(timeline.max_entries());
                timeline.set_max_entries(configured / 4);
            }
        } else if resident < share / 2 {
            let default_ttl = Duration::from_millis(
                vapor_shared::constants::self_write_cache::DEFAULT_TTL_MILLIS,
            );
            let default_entries = vapor_shared::constants::self_write_cache::MAX_ENTRIES;
            self.local_echoes.set_bounds(default_ttl, default_entries);
            self.remote_echoes.set_bounds(default_ttl, default_entries);
            if let (Some(timeline), Some(default)) =
                (&self.timeline, self.timeline_default_entries.take())
            {
                timeline.set_max_entries(default);
            }
        }
    }

    /// Queues a scan of everything that other work does not wait for:
    /// the user asked for one, or the ignore rules changed. The daemon
    /// runs and holds its memory, so a file that changes meanwhile
    /// syncs next to the scan. Only a scan that rebuilds what a run
    /// lost holds the rest ([`Self::enqueue_startup_reconstruction_reconcile`]).
    fn enqueue_whole_scope_reconcile(&mut self, now: SystemTime) -> Result<(), DaemonRuntimeError> {
        let Some(local_root) = self.sync_scope.local_root.clone() else {
            return Ok(());
        };
        self.queue_whole_scope_reconcile_intent(&local_root, now)?;
        logging::info(
            "Queued a whole-scope reconcile",
            &[("root", local_root.display().to_string())],
        );
        Ok(())
    }

    fn queue_whole_scope_reconcile_intent(
        &mut self,
        local_root: &Path,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        // The queue holds one whole-scope reconcile at a time, so a
        // request made while one walks joins it. The walk already
        // compared some folders, and the request is for a scan from
        // now: a rule that changed, events that were dropped, the
        // user's own `vapor reconcile`.
        if self
            .reconcile_walker
            .as_ref()
            .is_some_and(|walker| walker.is_whole_scope())
        {
            self.whole_scope_rescan_wanted = true;
        }
        self.state_db
            .enqueue_startup_reconcile_intent(local_root, now)?;
        Ok(())
    }

    /// Queues the scan of everything that every other piece of work
    /// waits for, up to the deadline of the barrier. It is for a scan
    /// that rebuilds what the profile cannot trust: at a start, where
    /// the last run held changes in memory only, and after a root came
    /// back or was attached again.
    fn enqueue_startup_reconstruction_reconcile(
        &mut self,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        let Some(local_root) = self.sync_scope.local_root.clone() else {
            return Ok(());
        };
        let local_root = &local_root;
        // A walk that kept its place read the profile as it was before.
        self.forget_the_walk();
        self.queue_whole_scope_reconcile_intent(local_root, now)?;
        self.hold_other_work_behind_the_scan();
        Ok(())
    }

    /// Holds every other piece of work behind the whole-scope scan that
    /// is in the queue, up to the deadline of the barrier.
    fn hold_other_work_behind_the_scan(&mut self) {
        let Some(local_root) = self.sync_scope.local_root.as_deref() else {
            return;
        };
        self.startup_reconstruction_barrier = true;
        // Monotonic deadline: a wall-clock rewind must not extend the
        // barrier (discipline, same as every other elapsed check).
        self.startup_barrier_expires_inst = Some(self.clock.now() + self.startup_barrier_deadline);
        logging::info(
            "Queued startup whole-scope reconcile for volatile-state reconstruction",
            &[
                ("root", local_root.display().to_string()),
                (
                    "barrier_deadline_ms",
                    self.startup_barrier_deadline.as_millis().to_string(),
                ),
            ],
        );
    }

    /// Events can be lost: a watcher that dropped some, a folder the
    /// walk could not read, a provider feed with a gap. A daemon that
    /// runs for weeks would carry each such miss until its next
    /// restart. One whole-scope scan a day bounds that. The scan is the
    /// quick check, so an unchanged tree costs one listing a folder.
    /// It waits while the throttle admits no scan.
    fn queue_whole_scope_scan_when_due(
        &mut self,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        let Some(local_root) = self.sync_scope.local_root.clone() else {
            return Ok(());
        };
        let Some(last) = self.last_whole_scope_scan_at else {
            self.last_whole_scope_scan_at = Some(now);
            return Ok(());
        };
        let interval =
            Duration::from_secs(constants::engine::WHOLE_SCOPE_RECONCILE_INTERVAL_SECONDS);
        // A wall clock that went back says nothing about the age.
        let due = now
            .duration_since(last)
            .map(|age| age >= interval)
            .unwrap_or(false);
        if !due || !self.app.reconcile_admissible() {
            return Ok(());
        }
        self.state_db.enqueue_intents_coalesced(
            &[(local_root.clone(), PendingIntentKind::ReconcileSubtree, now)],
            crate::safeguards::IntentSource::ReconcileBacklog,
        )?;
        self.last_whole_scope_scan_at = Some(now);
        logging::info(
            "Queued the daily whole-scope reconcile",
            &[("root", local_root.display().to_string())],
        );
        Ok(())
    }

    fn evaluate_startup_barrier(&mut self, _now: SystemTime) {
        if !self.startup_reconstruction_barrier {
            return;
        }

        let Some(expires_inst) = self.startup_barrier_expires_inst else {
            return;
        };

        if self.clock.now() < expires_inst {
            return;
        }

        self.startup_reconstruction_barrier = false;
        self.startup_barrier_expires_inst = None;
        logging::info(
            "Cleared startup reconstruction barrier after deadline; allowing non-reconcile work to proceed",
            &[(
                "barrier_deadline_ms",
                self.startup_barrier_deadline.as_millis().to_string(),
            )],
        );
    }

    fn release_ready_deferred_reconciles(&mut self, now: SystemTime) -> usize {
        let Some(recorder) = &self.recorder else {
            return 0;
        };

        // The reconcile boost: while it runs, deferred reconciles
        // release at once, whatever their not-before time. Execution
        // still answers to the throttle ladder; the boost only moves
        // work from "deferred" to "queued".
        if self.reconcile_boost_active() {
            let scheduler = &mut self.scheduler;
            return recorder.with_mut_state(|maps| {
                let released = maps.take_all_deferred_reconcile_intents(now);
                for intent in &released {
                    scheduler.upsert_pending_intent_record(intent.clone());
                }
                released.len()
            });
        }

        let app = &mut self.app;
        let scheduler = &mut self.scheduler;
        recorder.with_mut_state(|maps| app.release_ready_deferred_reconciles(maps, scheduler, now))
    }

    fn reconcile_boost_active(&self) -> bool {
        self.reconcile_boost_until_inst
            .map(|until| self.clock.now() < until)
            .unwrap_or(false)
    }

    fn drain_pending_intents(&mut self) -> usize {
        let Some(recorder) = &self.recorder else {
            return 0;
        };

        let pending_intents = recorder.with_mut_state(|maps| maps.drain_pending_intents());
        let count = pending_intents.len();
        for intent in pending_intents {
            self.scheduler.upsert_pending_intent_record(intent);
        }
        count
    }

    fn stabilize_events(&mut self, now: SystemTime) -> (usize, usize) {
        self.stabilize_events_with(now, false)
    }

    /// With `force`, every pending event stabilizes now regardless of
    /// its quiet window (shutdown flush).
    fn stabilize_events_with(&mut self, now: SystemTime, force: bool) -> (usize, usize) {
        let Some(recorder) = self.recorder.clone() else {
            return (0, 0);
        };

        let Some(watch_root) = self.sync_scope.local_root.clone() else {
            return (0, 0);
        };
        let watch_root = watch_root.as_path();

        // While the ignore rules are being read again (the first time,
        // or after an ignore file changed), no event becomes an intent:
        // the rules in force may still let through a name that the new
        // ones hide. The events wait in the recorder; what a stop loses
        // of them, the startup reconcile finds.
        let path_filter = self.path_filter.clone();
        if path_filter
            .as_ref()
            .is_some_and(|filter| filter.rebuild_pending())
        {
            return (0, 0);
        }

        let stabilized = if force {
            self.debounce.drain_all_for_recorder(&recorder, now)
        } else {
            self.debounce.run_tick_for_recorder(&recorder, now)
        };
        let mut accepted = 0;
        let mut suppressed = 0;
        for event in stabilized {
            // The watcher bridge let this event through under the rules
            // of its moment; the rules in force now decide.
            if path_filter
                .as_ref()
                .is_some_and(|filter| filter.should_ignore(&event.path))
            {
                continue;
            }
            if !crate::fs_events::resolve_event_path_within_watch_root(watch_root, &event.path) {
                // A link that points out of the root, or a path through
                // one. Links are outside the sync contract, so this is
                // routine and nobody has to act on it.
                logging::debug(
                    "Dropped stabilized event that resolves outside watch root",
                    &[
                        ("watch_root", watch_root.display().to_string()),
                        ("path", event.path.display().to_string()),
                    ],
                );
                continue;
            }
            if is_local_self_write_echo(&mut self.local_echoes, &event, now) {
                suppressed += 1;
                logging::debug(
                    "Suppressed stabilized event as a self-write echo",
                    &[("path", event.path.display().to_string())],
                );
                continue;
            }
            match own_rename_echo(&mut self.local_echoes, &self.state_db, &event, now) {
                OwnRenameEcho::No => {}
                OwnRenameEcho::Yes { changed_file } => {
                    // The event names a path that the daemon renamed.
                    // A file that the user changed under the old path
                    // is under the new one now, and its change syncs
                    // from there.
                    if let Some(changed_file) = changed_file
                        && self.sync_scope.sync_mode != vapor_shared::SyncMode::PullOnly
                    {
                        self.scheduler.upsert_intent(
                            changed_file,
                            PendingIntentKind::Upload,
                            event.last_observed_at,
                        );
                    }
                    suppressed += 1;
                    logging::debug(
                        "Suppressed stabilized event as the report of a rename the daemon made",
                        &[("path", event.path.display().to_string())],
                    );
                    continue;
                }
            }
            let intent_kind = crate::scheduler::intent_kind_for_stabilized_event(&event);
            if event.path == watch_root {
                // The watcher lost events (a full kernel queue), or
                // reported the root itself, of any kind: a root that
                // went away can be reported as made or changed too. It
                // is never a transfer or a deletion: the root has no
                // place in the other folder. The root identity check
                // runs next, and only a root that is still the adopted
                // one gets the whole-scope reconcile; a walk over a
                // replacement folder would read it as deletions.
                logging::info(
                    "The filesystem watcher dropped events or reported the root itself; checking the root, then reconciling",
                    &[("watch_root", watch_root.display().to_string())],
                );
                self.last_root_check_inst = None;
                self.reconcile_after_root_check = true;
                accepted += 1;
                continue;
            }
            if intent_kind != PendingIntentKind::Delete
                && std::fs::symlink_metadata(&event.path).is_ok_and(|metadata| metadata.is_dir())
            {
                // A directory that appeared (created, or renamed in from
                // elsewhere) carries children the watcher never reported
                // as events. Report them ourselves, as the events the
                // watcher would have delivered had the files been created
                // one by one, so they flow through the same debounce,
                // storm compaction, filters and guards as a `cp -r`. A
                // subtree too large to enumerate here becomes a deferred
                // reconcile marker, exactly as a storm would.
                if matches!(self.state_db.sync_index(&event.path), Ok(Some(_)))
                    && let Some(folder) = event.path.parent()
                {
                    // A folder where a synced file was. The file left
                    // this device, and the cloud still has it: the walk
                    // of the folder removes it there, so the files of
                    // the new folder have a place to go.
                    self.scheduler.upsert_intent(
                        folder.to_path_buf(),
                        PendingIntentKind::ReconcileSubtree,
                        event.last_observed_at,
                    );
                }
                let synthesized =
                    self.synthesize_subtree_events(&event.path, event.last_observed_at);
                logging::info(
                    "Directory appeared; reported its children as watcher events",
                    &[
                        ("path", event.path.display().to_string()),
                        ("files", synthesized.to_string()),
                    ],
                );
                accepted += 1;
                continue;
            }
            if self.sync_scope.sync_mode == vapor_shared::SyncMode::PullOnly {
                // Pull-only: local events never produce
                // local-to-remote intents. A local change is divergence
                // from the cloud source of truth, so it schedules a
                // restore-from-cloud for that path instead: the download
                // reverts edits, re-materializes deletions, and removes
                // local-only files when no remote counterpart exists. A
                // folder that appeared was expanded into its files above,
                // so what reaches here is a file or a vanished path. The
                // revert counts where the download lands, and only when
                // it replaces other bytes.
                self.scheduler.upsert_intent(
                    event.path.clone(),
                    PendingIntentKind::Download,
                    event.last_observed_at,
                );
                accepted += 1;
                continue;
            }
            self.scheduler
                .upsert_stabilized_event_as(event, intent_kind);
            accepted += 1;
        }
        (accepted, suppressed)
    }

    /// Reports the files under a directory that just appeared, as the
    /// events the watcher would have delivered for them. A directory
    /// that brings an ignore file with it (a project folder moved in)
    /// waits: its rules are not in force yet, and the watcher bridge,
    /// which asks for the reload when it sees an ignore file change,
    /// never saw this one. The reload is asked for here, and the files
    /// are reported when it is in. Returns the number of files
    /// reported now.
    fn synthesize_subtree_events(&mut self, directory: &Path, observed_at: SystemTime) -> usize {
        // A disk that was just mounted inside the root arrives as a
        // folder that appeared. Nothing on it syncs, so it is not
        // walked: the walk of a whole disk would run on this thread.
        if let Some(side) = self
            .volumes
            .as_ref()
            .and_then(|volumes| volumes.look().side_of_the_disk(directory))
        {
            if let Some(folders) = self.other_volume_folders.as_mut() {
                add_other_volume_folder(
                    folders,
                    &mut self.other_volume_dirs_reported,
                    &self.sync_scope,
                    directory,
                    side,
                );
            }
            return 0;
        }
        if let Some(filter) = self.path_filter.clone()
            && may_hold_an_ignore_file(directory, &filter)
        {
            filter.request_reload();
            self.folders_waiting_for_rules
                .push((directory.to_path_buf(), observed_at));
            return 0;
        }
        self.report_subtree_events(directory, observed_at)
    }

    /// Walks a directory and records one `Created` event per regular
    /// file underneath it, pruning ignored names the way the watcher
    /// bridge would. Stops at `SYNTHESIZED_SUBTREE_EVENT_CAP` files and
    /// leaves a subtree reconcile marker for the rest. Returns the
    /// number of files reported.
    fn report_subtree_events(&mut self, directory: &Path, observed_at: SystemTime) -> usize {
        let Some(recorder) = self.recorder.clone() else {
            return 0;
        };
        let filter = self.path_filter.clone();
        let ignored = |path: &Path| {
            filter
                .as_ref()
                .is_some_and(|filter| filter.should_ignore(path))
        };
        let volumes = self.volumes.as_ref().map(|volumes| volumes.look());
        let mut reported = 0usize;
        let mut pending = vec![directory.to_path_buf()];
        while let Some(current) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&current) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if ignored(&path)
                    || volumes
                        .as_ref()
                        .is_some_and(|volumes| volumes.entry_is_outside(&path, &metadata))
                {
                    continue;
                }
                if metadata.is_dir() {
                    pending.push(path);
                } else if metadata.is_file() {
                    if reported >= constants::engine::SYNTHESIZED_SUBTREE_EVENT_CAP {
                        self.scheduler.upsert_intent(
                            directory.to_path_buf(),
                            PendingIntentKind::ReconcileSubtree,
                            observed_at,
                        );
                        logging::info(
                            "Directory too large to report file by file; scheduled a subtree reconcile",
                            &[
                                ("path", directory.display().to_string()),
                                ("reported", reported.to_string()),
                            ],
                        );
                        return reported;
                    }
                    FsEventRecording::record_event(
                        recorder.as_ref(),
                        FsEventRecord {
                            path,
                            kind: FsEventKind::Created,
                            observed_at,
                        },
                    );
                    reported += 1;
                }
            }
        }
        reported
    }

    /// Shutdown flush: stabilizes every pending local event regardless
    /// of its debounce window and writes the resulting intents to the
    /// durable queue, so nothing the watcher reported lives only in
    /// memory when the process exits. The work a provider reported
    /// since the last tick is stored too, after the wait for the
    /// compared deletions that still run
    /// ([`Self::end_compared_deletions`]). Returns the number of
    /// intents enqueued.
    pub fn flush_for_shutdown(&mut self, now: SystemTime) -> Result<usize, DaemonRuntimeError> {
        let deadline = self.deadline_of_the_stop();
        let flushed = self.flush_and_stop_deletions(now)?;
        self.end_compared_deletions(deadline)?;
        Ok(flushed)
    }

    /// The flush of [`Self::flush_for_shutdown`] with no wait: no
    /// compared deletion starts from now on, and the work that the
    /// provider reported so far is stored.
    pub fn flush_and_stop_deletions(
        &mut self,
        now: SystemTime,
    ) -> Result<usize, DaemonRuntimeError> {
        // Before the flush, whose failure ends the stop here.
        self.staged_executor.stop_compared_deletions();
        self.stabilize_events_with(now, true);
        self.drain_pending_intents();
        let flushed = self.flush_scheduler_to_durable_queue()?;
        // A transfer that ended after the last tick has no outcome in
        // the database. The work its provider owes for it is stored
        // all the same, so the next start does it.
        crate::follow_ups::save(&mut self.state_db, self.app.provider(), now)?;
        if self.nothing_is_in_memory_only() {
            self.state_db
                .set_state(constants::state::CLEAN_STOP_KEY, "1", now)?;
        }
        Ok(flushed)
    }

    /// Waits until `deadline` at most for the compared deletions that
    /// still run, and stores the work that the provider reported. A
    /// deletion that compares what it takes out reports its record
    /// before it takes anything out, and its end when the comparison
    /// ends: a deletion that outlasts the wait after it reported its
    /// record leaves that record stored, and the next start ends its
    /// comparison.
    pub fn end_compared_deletions(&mut self, deadline: Instant) -> Result<(), DaemonRuntimeError> {
        let still_running = self.staged_executor.wait_for_compared_deletions(deadline);
        if still_running > 0 {
            logging::info(
                "A deletion in the cloud still ran at the end of the wait of the stop; a record that it reported is stored, and the next start ends its comparison",
                &[
                    ("profile_id", self.profile_id.clone()),
                    ("deletions", still_running.to_string()),
                ],
            );
        }
        let now = self.clock.now_system();
        crate::follow_ups::save(&mut self.state_db, self.app.provider(), now)?;
        Ok(())
    }

    /// The end of the wait of a stop that starts now
    /// ([`Self::end_compared_deletions`]).
    pub fn deadline_of_the_stop(&self) -> Instant {
        Instant::now() + self.stop_waits_for_deletions
    }

    /// How long a stop of this runtime waits for its compared
    /// deletions. A test that holds a deletion past the wait sets a
    /// short one.
    #[cfg(test)]
    pub(crate) fn set_stop_wait_for_deletions(&mut self, wait: Duration) {
        self.stop_waits_for_deletions = wait;
    }

    /// Whether the durable queue and a scan that already ended account
    /// for everything this run knows, so that the next start has
    /// nothing to rebuild before other work may go on. Not while a scan
    /// that holds the rest is still owed (the one of this start, or the
    /// one after a root came back): the next start then owes it too.
    /// Not while events wait for the ignore rules, which the last flush
    /// leaves in memory, and not while a scan that was put off, a
    /// folder that waits for its rules, or a scan after a root check
    /// exists only here.
    fn nothing_is_in_memory_only(&self) -> bool {
        let rules_are_read_again = self
            .path_filter
            .as_ref()
            .is_some_and(|filter| filter.rebuild_pending());
        let recorder_is_empty = self.recorder.as_ref().is_none_or(|recorder| {
            recorder.with_state(|maps| {
                maps.pending_event_count() == 0 && maps.deferred_reconcile_count() == 0
            })
        });
        !self.startup_reconstruction_barrier
            && !rules_are_read_again
            && recorder_is_empty
            && self.scheduler.pending_count() == 0
            && self.folders_waiting_for_rules.is_empty()
            && self.walks_waiting_for_rules.is_empty()
            && !self.reconcile_after_root_check
    }

    /// Pushes a timeline event for every decision the executor opened
    /// this tick, so surfaces learn about the question right away.
    /// How many times this runtime opened or closed a decision; the
    /// status publisher compares it between ticks.
    pub fn decision_changes(&self) -> u64 {
        self.decision_changes
    }

    fn withdraw_decision(
        &mut self,
        id: i64,
        now: SystemTime,
    ) -> Result<(), crate::state_db::StateDbError> {
        self.decision_changes += 1;
        self.state_db.withdraw_decision(id, now)
    }

    fn announce_decisions(&mut self, ids: &[i64], now: SystemTime) {
        self.decision_changes += ids.len() as u64;
        for id in ids {
            let Ok(Some(decision)) = self.state_db.decision(*id) else {
                continue;
            };
            if let Some(timeline) = &self.timeline {
                timeline.push(
                    constants::timeline::KIND_DECISION,
                    self.profile_id.clone(),
                    format!(
                        "{} Answer with `vapor decisions resolve {} --choose <option>` ({}).",
                        decision.question,
                        decision.id,
                        decision
                            .options
                            .iter()
                            .map(|option| option.key.as_str())
                            .collect::<Vec<_>>()
                            .join(" | ")
                    ),
                    now,
                );
            }
        }
    }

    /// Asks once about each name the walk could not carry, and after a
    /// whole-scope walk withdraws the questions whose name is gone (the
    /// user renamed or removed the file). A name the user chose to
    /// skip is not asked about again.
    fn reconcile_unsyncable_names(
        &mut self,
        found: &[crate::unsyncable::UnsyncableName],
        whole_scope: bool,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        use crate::unsyncable::{DECISION_KIND, OPTION_SKIP, options, question};
        for name in found {
            if self
                .state_db
                .open_decision(DECISION_KIND, Some(&name.shown_path))?
                .is_some()
                || self
                    .state_db
                    .decision_answered(DECISION_KIND, &name.shown_path, OPTION_SKIP)?
            {
                continue;
            }
            let id = self.state_db.create_decision(
                DECISION_KIND,
                crate::state_db::DecisionScope::Path,
                Some(&name.shown_path),
                &question(name),
                &options(),
                &serde_json::json!({
                    "reason": name.reason,
                    "side": if name.in_the_cloud { "cloud" } else { "local" },
                }),
                now,
            )?;
            logging::warning(
                if name.in_the_cloud {
                    "A file in the cloud folder has a name that cannot be synced; asking once"
                } else {
                    "A local file has a name that cannot be synced; asking once"
                },
                &[
                    ("path", name.shown_path.display().to_string()),
                    ("reason", name.reason.clone()),
                    ("decision_id", id.to_string()),
                ],
            );
            self.announce_decisions(&[id], now);
        }
        if !whole_scope {
            return Ok(());
        }
        for decision in self.state_db.decisions(false)? {
            if decision.kind != DECISION_KIND {
                continue;
            }
            // A name under a folder that the walk did not compare was
            // not looked for: it is not a name that is gone.
            let still_there = decision.path.as_ref().is_some_and(|path| {
                found.iter().any(|name| &name.shown_path == path)
                    || self
                        .dirs_not_compared_by_walk
                        .iter()
                        .any(|folder| path.starts_with(folder))
            });
            if still_there {
                continue;
            }
            self.withdraw_decision(decision.id, now)?;
            if let Some(timeline) = &self.timeline {
                timeline.push(
                    constants::timeline::KIND_DECISION,
                    self.profile_id.clone(),
                    format!(
                        "Decision {} (unsyncable-name) withdrawn: the name is gone",
                        decision.id
                    ),
                    now,
                );
            }
        }
        Ok(())
    }

    /// Acts on decisions the user answered through the CLI since the
    /// last tick, and marks each one applied.
    fn apply_resolved_decisions(&mut self, now: SystemTime) -> Result<(), DaemonRuntimeError> {
        let resolved = self.state_db.resolved_unapplied_decisions()?;
        self.decision_retries
            .retain(|id, _| resolved.iter().any(|decision| decision.id == *id));
        self.decision_discards
            .retain(|id, _| resolved.iter().any(|decision| decision.id == *id));
        for decision in resolved {
            if self
                .decision_retries
                .get(&decision.id)
                .is_some_and(|retry| now < retry.next_attempt)
            {
                continue;
            }
            // An answer about a sync root, earlier in this list, can
            // have closed this one: it drops every question about a
            // path of the folder before.
            if self
                .state_db
                .decision(decision.id)?
                .is_none_or(|current| current.applied_at.is_some())
            {
                continue;
            }
            // An answer about one path acts on that path. While the
            // profile is on another local folder, the path is no part
            // of it, and the answer waits: for the first folder set
            // back, or for the answer about the root, which closes it.
            if decision.scope == crate::state_db::DecisionScope::Path
                && let (Some(path), Some(root)) = (
                    decision.path.as_deref(),
                    self.sync_scope.local_root.as_deref(),
                )
                && !path.starts_with(root)
            {
                continue;
            }
            // While a root holds, the folder at its path may not be the
            // adopted one, and an answer about a path would act on it.
            // The answer waits: for the root that comes back, or for the
            // answer about the root, which closes it.
            if decision.scope == crate::state_db::DecisionScope::Path
                && (self.root_holds.any().is_some()
                    || self.first_local_check_pending
                    || self.local_root_elsewhere.is_some())
            {
                continue;
            }
            // The roots were checked some seconds ago, and the answer
            // moves or removes at its path now. With another folder at
            // the local root it waits as well, and the roots are checked
            // at once: the hold that follows is what the user reads.
            if decision.scope == crate::state_db::DecisionScope::Path
                && let Some(root) = self.sync_scope.local_root.clone()
                && !crate::root_identity::local_root_is_adopted(&self.state_db, &root)
            {
                // A folder that cannot be read is looked at again at
                // the cadence of the check, not at every tick.
                let stamp = crate::root_identity::marker_stamp(&root);
                if self.local_look_asked_for != Some(stamp) {
                    self.local_look_asked_for = Some(stamp);
                    self.last_root_check_inst = None;
                }
                continue;
            }
            let choice = decision.choice.clone().unwrap_or_default();
            let summary = match (decision.kind.as_str(), choice.as_str()) {
                (crate::type_mismatch::DECISION_KIND, choice) => {
                    match self.apply_type_mismatch(&decision, choice, now) {
                        Ok(Some(summary)) => summary,
                        // A worker moves the local side: a later tick
                        // takes its answer.
                        Ok(None) => continue,
                        Err(message) => {
                            self.retry_decision_later(&decision, message, now);
                            continue;
                        }
                    }
                }
                (
                    crate::root_identity::MISSING_DECISION_KIND,
                    crate::root_identity::OPTION_RECREATE,
                )
                | (crate::root_identity::DECISION_KIND, crate::root_identity::OPTION_REATTACH) => {
                    // Recorded as applied in the write of the answer.
                    match self.reattach_root(&decision, now) {
                        Ok(Some(summary)) => self.note_applied_decision(&decision, &summary, now),
                        Ok(None) => {}
                        Err(message) => self.retry_decision_later(&decision, message, now),
                    }
                    continue;
                }
                (crate::unsyncable::DECISION_KIND, crate::unsyncable::OPTION_SKIP) => {
                    "skipped: the file stays on this device only".to_string()
                }
                (crate::one_way::DECISION_KIND, crate::one_way::OPTION_ENABLE) => {
                    match self.enable_one_way_mode(&decision, now) {
                        Ok(summary) => summary,
                        Err(message) => {
                            self.retry_decision_later(&decision, message, now);
                            continue;
                        }
                    }
                }
                (constants::decision::KIND_CONFLICT, _) => {
                    // `vapor decisions resolve` applies a conflict answer
                    // itself and records it applied; the daemon never
                    // moves conflict files. One still unapplied past the
                    // grace period belongs to a command that died: ask
                    // again, about the versions there are now.
                    let grace = Duration::from_secs(constants::conflict::ANSWER_GRACE_SECONDS);
                    let stale = decision
                        .resolved_at
                        .and_then(|at| now.duration_since(at).ok())
                        .is_some_and(|age| age >= grace);
                    if stale {
                        self.state_db.reopen_decision(decision.id)?;
                        self.decision_changes += 1;
                        // A command that died between its two renames
                        // left the file under the name aside, under an
                        // internal name that no event reports. The walk
                        // of its folder puts it back.
                        if let Some(folder) = decision.path.as_deref().and_then(Path::parent) {
                            self.state_db.enqueue_intents_coalesced(
                                &[(
                                    folder.to_path_buf(),
                                    PendingIntentKind::ReconcileSubtree,
                                    now,
                                )],
                                crate::safeguards::IntentSource::ReconcileBacklog,
                            )?;
                        }
                        logging::info(
                            "Reopened a conflict question whose answer was never applied; its folder is compared again",
                            &[("decision_id", decision.id.to_string())],
                        );
                    }
                    continue;
                }
                (kind, choice) => {
                    // A kind this runtime does not know how to apply is
                    // left answered-but-unapplied for a build that does;
                    // it is reported, never silently consumed.
                    let message = format!("this build has no applier for {kind} / {choice}");
                    self.retry_decision_later(&decision, message, now);
                    continue;
                }
            };
            self.state_db.mark_decision_applied(decision.id, now)?;
            self.note_applied_decision(&decision, &summary, now);
        }
        Ok(())
    }

    /// Says that an answer was applied, and what it did: in the log and
    /// in the timeline. The answer is recorded as applied already.
    fn note_applied_decision(
        &mut self,
        decision: &crate::state_db::DecisionRecord,
        summary: &str,
        now: SystemTime,
    ) {
        self.decision_retries.remove(&decision.id);
        logging::info(
            "Applied a resolved decision",
            &[
                ("decision_id", decision.id.to_string()),
                ("kind", decision.kind.clone()),
                ("choice", decision.choice.clone().unwrap_or_default()),
                ("outcome", summary.to_string()),
            ],
        );
        if let Some(timeline) = &self.timeline {
            timeline.push(
                constants::timeline::KIND_DECISION,
                self.profile_id.clone(),
                format!("Decision {} ({}) {}", decision.id, decision.kind, summary),
                now,
            );
        }
    }

    /// Leaves an answer that could not be applied for a later try. The
    /// first failure is a WARNING with the reason; the tries after it
    /// say nothing until the reason changes, so an answer that stays
    /// unappliable costs one log line and one try per wait.
    fn retry_decision_later(
        &mut self,
        decision: &crate::state_db::DecisionRecord,
        error: String,
        now: SystemTime,
    ) {
        let waits = constants::decision::APPLY_RETRY_SECONDS;
        let retry = self.decision_retries.entry(decision.id).or_default();
        let wait = Duration::from_secs(waits[retry.failures.min(waits.len() - 1)]);
        retry.failures += 1;
        retry.next_attempt = now + wait;
        if retry.last_error.as_deref() != Some(error.as_str()) {
            logging::warning(
                "Could not apply an answered decision; it is tried again later",
                &[
                    ("decision_id", decision.id.to_string()),
                    ("kind", decision.kind.clone()),
                    ("choice", decision.choice.clone().unwrap_or_default()),
                    ("error", error.clone()),
                    ("retry_in_seconds", wait.as_secs().to_string()),
                ],
            );
            retry.last_error = Some(error);
        }
    }

    /// A path that is a file on one side and a directory on the other
    /// gets a `type-mismatch` decision, once; both sides stay untouched
    /// until it is answered.
    fn open_type_mismatch_decision(
        &mut self,
        path: &Path,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        use crate::type_mismatch::{DECISION_KIND, options, question};
        if self
            .state_db
            .open_decision(DECISION_KIND, Some(path))?
            .is_some()
        {
            return Ok(());
        }
        let grace = Duration::from_secs(constants::engine::DECISION_APPLY_GRACE_SECONDS);
        if self.state_db.decision_applied_since(
            DECISION_KIND,
            path,
            now.checked_sub(grace).unwrap_or(SystemTime::UNIX_EPOCH),
        )? {
            // An answer is still landing (a delete in flight); asking
            // again would be noise.
            return Ok(());
        }
        let local_is_dir = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
        let trash_enabled = self
            .trash
            .as_ref()
            .is_some_and(|trash| trash.settings().enabled);
        let id = self.state_db.create_decision(
            DECISION_KIND,
            crate::state_db::DecisionScope::Path,
            Some(path),
            &question(path, local_is_dir, trash_enabled),
            &options(local_is_dir, trash_enabled),
            &serde_json::json!({
                "local": if local_is_dir { "directory" } else { "file" },
                "cloud": if local_is_dir { "file" } else { "directory" },
            }),
            now,
        )?;
        logging::warning(
            "Reconcile found a file/directory type mismatch; asking which side wins",
            &[
                ("path", path.display().to_string()),
                ("decision_id", id.to_string()),
            ],
        );
        self.announce_decisions(&[id], now);
        Ok(())
    }

    /// Applies a `type-mismatch` answer. `keep-both` and `prefer-cloud`
    /// move the local side out of the way (to a conflict name, or into
    /// the trash) and let the cloud side come down; `prefer-local`
    /// removes the cloud side and lets the local side go up. The
    /// local move is echo-suppressed so the watcher's `Removed` never
    /// turns into a delete of the cloud side. `Ok(None)` says that a
    /// worker still moves the local side to the trash.
    fn apply_type_mismatch(
        &mut self,
        decision: &crate::state_db::DecisionRecord,
        choice: &str,
        now: SystemTime,
    ) -> Result<Option<String>, String> {
        use crate::type_mismatch::{OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD, OPTION_PREFER_LOCAL};
        let path = decision
            .path
            .clone()
            .ok_or_else(|| "decision has no path".to_string())?;
        // An answer that keeps the cloud side takes the local side away.
        // The index rows at the path and under it describe what synced
        // before the clash: left in place, with no file here, they read
        // as removals made on this device, and the cloud side would go.
        // They go first, before anything moves. With no row nothing is
        // deleted on either side, and the walk below brings the cloud
        // side down.
        if choice == OPTION_KEEP_BOTH || choice == OPTION_PREFER_CLOUD {
            self.state_db
                .remove_sync_index_tree(&path)
                .map_err(|error| {
                    format!("cannot forget the rows of {}: {error}", path.display())
                })?;
        }
        let summary = match choice {
            OPTION_KEEP_BOTH => {
                let copy = crate::conflict::conflict_copy_path(
                    &path,
                    &self.device_id,
                    now.duration_since(SystemTime::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0),
                    |candidate| candidate.exists(),
                );
                match std::fs::rename(&path, &copy) {
                    Ok(()) => {
                        self.local_echoes
                            .record_delete(crate::executor::path_key(&path), now);
                        self.state_db
                            .enqueue_intents_coalesced(
                                &[(copy.clone(), PendingIntentKind::Upload, now)],
                                crate::safeguards::IntentSource::Fresh,
                            )
                            .map_err(|error| error.to_string())?;
                        format!(
                            "kept both: the local side moved to {}; the cloud side comes down under the original name",
                            copy.display()
                        )
                    }
                    // The local side is not at the path any more: an
                    // earlier try moved it and failed after that, or the
                    // user moved it. The reconcile below uploads a copy
                    // that is there and brings the cloud side down.
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        "kept both: the local side is not at the path any more; the cloud side comes down under the original name"
                            .to_string()
                    }
                    Err(error) => {
                        return Err(format!("cannot rename {} aside: {error}", path.display()));
                    }
                }
            }
            OPTION_PREFER_CLOUD => {
                if !self.local_side_in_the_trash(decision.id, &path, now)? {
                    return Ok(None);
                }
                self.local_echoes
                    .record_delete(crate::executor::path_key(&path), now);
                "preferred the cloud side: the local side is in the trash; the cloud side comes down"
                    .to_string()
            }
            OPTION_PREFER_LOCAL => {
                // A Delete for the path removes the cloud side whatever
                // it is (a directory expands into guarded per-entry
                // deletes); a local file then uploads through the
                // reconcile below, and a local directory through the
                // subtree reconcile the completed delete enqueues.
                // Approved: the cloud side was never synced here, so
                // no index row vouches for it; the answer does.
                self.state_db
                    .enqueue_intents_coalesced_with(
                        &[(path.clone(), PendingIntentKind::Delete, now)],
                        crate::safeguards::IntentSource::Fresh,
                        crate::state_db::Approval::NamedPath,
                    )
                    .map_err(|error| error.to_string())?;
                "preferred the local side: the cloud side is being removed; the local side goes up"
                    .to_string()
            }
            other => return Err(format!("no applier for choice {other:?}")),
        };
        // The reconcile that follows materializes the winning side, and
        // the work that failed at the clash is tried now, not at the
        // end of its backoff.
        self.state_db
            .wake_retries_under(&path, now)
            .map_err(|error| error.to_string())?;
        self.enqueue_startup_reconstruction_reconcile(now)
            .map_err(|error| format!("{error:?}"))?;
        Ok(Some(summary))
    }

    /// Moves the local side of a `prefer-cloud` answer to the trash.
    /// `Ok(false)` while a worker moves it: the tick thread walks no
    /// folder and copies no file, so a folder, and an item that only a
    /// copy moves, go on a worker, and a later tick takes the answer.
    fn local_side_in_the_trash(
        &mut self,
        decision_id: i64,
        path: &Path,
        now: SystemTime,
    ) -> Result<bool, String> {
        let trash = self
            .trash
            .clone()
            .ok_or_else(|| "no trash attached".to_string())?;
        let moved = match self.decision_discards.get_mut(&decision_id) {
            Some(call) => match call.take() {
                None => return Ok(false),
                Some(done) => {
                    self.decision_discards.remove(&decision_id);
                    done?
                }
            },
            None => {
                // The caller looked at the local root in this tick. A
                // worker starts later: it reads the marker again, right
                // before it moves, and in a root that is another folder
                // then it moves nothing.
                let adopted = match self.sync_scope.local_root.as_deref() {
                    Some(root) => {
                        crate::root_identity::AdoptedLocalRoot::recorded(&self.state_db, root)
                            .map_err(|error| error.to_string())?
                    }
                    None => None,
                };
                match trash.discard_without_copy(path, constants::trash::REASON_CLOUD_DELETE, now) {
                    Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
                        let item = path.to_path_buf();
                        let mut call = crate::provider_jobs::ProviderCall::start(
                            &self.provider_call_mode,
                            "trash-move",
                            move || {
                                let root_is_there = || {
                                    adopted.as_ref().is_none_or(
                                        crate::root_identity::AdoptedLocalRoot::is_there,
                                    )
                                };
                                trash
                                    .discard(
                                        &item,
                                        constants::trash::REASON_CLOUD_DELETE,
                                        now,
                                        &root_is_there,
                                    )
                                    .map(|_| ())
                            },
                        );
                        match call.take() {
                            None => {
                                self.decision_discards.insert(decision_id, call);
                                return Ok(false);
                            }
                            Some(done) => done?,
                        }
                    }
                    other => other.map(|_| ()),
                }
            }
        };
        match moved {
            Ok(()) => Ok(true),
            // A try before this one moved it.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
            // The worker found another folder at the local root, and
            // moved nothing. The answer waits for the root, as it does
            // when the look of the tick finds that folder.
            Err(error) if crate::root_identity::is_not_the_adopted_root(&error) => {
                self.last_root_check_inst = None;
                Ok(false)
            }
            Err(error) => Err(format!(
                "cannot move {} to the trash: {error}",
                path.display()
            )),
        }
    }

    /// Applies a `reattach` or a `recreate` answer: the folder now at
    /// the root becomes the profile's root, the next whole-scope
    /// reconcile merges the two sides without propagating any deletion,
    /// and the hold lifts. `Ok(Some(_))` says what became of the answer,
    /// which is recorded as applied; `Ok(None)`, that it is not done.
    ///
    /// The sync index describes the pair of folders that the profile
    /// had, so it goes with the answer, on either side: read against
    /// another folder, a row is a file that was deleted there, and a
    /// scan after the merge would carry that deletion to the other
    /// side. A local root at another path takes the queue with it too,
    /// because every intent names a path of the folder before.
    /// Everything that the answer writes to the state database lands in
    /// one write with the record that it was applied, or none of it
    /// does, and the hold lifts after that write.
    ///
    /// The provider calls of an answer about the cloud root run on the
    /// worker that checks the root ([`probe_cloud_root`]): this tick
    /// asks for that probe, and a later tick applies what it adopted.
    fn reattach_root(
        &mut self,
        decision: &crate::state_db::DecisionRecord,
        now: SystemTime,
    ) -> Result<Option<String>, String> {
        use crate::root_identity::RootSide;
        let side = match decision.evidence["side"].as_str() {
            Some("cloud") => RootSide::Cloud,
            _ => RootSide::Local,
        };
        let recreate = decision.kind == crate::root_identity::MISSING_DECISION_KIND;
        // The path of the local root leads to another folder now: the
        // profile is composed again on it, and the runtime of that
        // folder applies the answer or closes it.
        if side == RootSide::Local && self.local_root_elsewhere.is_some() {
            return Ok(None);
        }
        // An answer is for the hold that asks, about the root that it
        // asked about. It can wait for its turn (a device with no
        // network), and the root can settle another way in that time:
        // the folder comes back, or the user sets another path. Applied
        // then, the answer would drop the index and the queued
        // deletions of a profile that runs. It is closed with no action.
        let held = self.root_holds.of(side);
        // A worker that carried the answer out acted on the question: a
        // probe of the cloud root at the first probe of a start, before
        // any hold, or a look at the local root.
        let carried = match side {
            RootSide::Cloud => self
                .cloud_answer_taken
                .as_ref()
                .is_some_and(|(id, _)| *id == decision.id),
            RootSide::Local => self
                .local_answer_taken
                .as_ref()
                .is_some_and(|(id, _)| *id == decision.id),
        };
        let asked = carried
            || (held.is_some_and(|hold| hold.missing == recreate)
                && decision.evidence["root"] == self.root_text(side).as_str());
        // The root has not answered yet in this run (the first look of a
        // start, a root that cannot be reached or read), or a worker
        // carries this answer: the answer waits. Closed now, it would be
        // lost while its question still stands.
        let unsettled = match side {
            RootSide::Cloud => {
                self.cloud_answer_call == Some(decision.id)
                    || (held.is_none() && !self.cloud_root_ready)
            }
            RootSide::Local => {
                self.first_local_check_pending
                    || (held.is_none() && self.local_marker_unreadable.is_some())
                    || matches!(
                        self.local_root_call,
                        Some((LocalRootJob::Answer(id), _)) if id == decision.id
                    )
            }
        };
        if !asked && unsettled {
            return Ok(None);
        }
        if !asked {
            if carried {
                match side {
                    RootSide::Cloud => self.cloud_answer_taken = None,
                    RootSide::Local => self.local_answer_taken = None,
                }
            }
            self.state_db
                .mark_decision_applied(decision.id, now)
                .map_err(|error| error.to_string())?;
            return Ok(Some(match held {
                Some(_) => format!(
                    "not applied: the profile asks another question about the {} root now",
                    side.label()
                ),
                None => "not needed any more: the root is settled".to_string(),
            }));
        }
        if recreate && !crate::root_identity::offers_recreate(side, self.sync_scope.sync_mode) {
            self.refuse_recreate(decision, side, now)
                .map_err(|error| error.to_string())?;
            return Ok(None);
        }
        // What the answer changes outside the state database comes
        // first, on a worker. When that fails, nothing of the profile
        // has changed, and the answer is tried again.
        enum Adopted {
            Local(PathBuf, Result<crate::root_identity::MarkerSeen, String>),
            Cloud(String),
        }
        let adopted = match side {
            RootSide::Local => {
                use crate::root_identity::LocalRootLook;
                let root = self
                    .sync_scope
                    .local_root
                    .clone()
                    .ok_or_else(|| "no local root configured".to_string())?;
                let Some(look) = self.local_answer_look(decision.id, recreate) else {
                    return Ok(None);
                };
                let recorded =
                    crate::root_identity::recorded_identity(&self.state_db, RootSide::Local)
                        .map_err(|error| error.to_string())?;
                match look {
                    LocalRootLook::CannotMake(error) | LocalRootLook::Present(Err(error)) => {
                        return Err(error);
                    }
                    LocalRootLook::Elsewhere(path) => {
                        logging::info(
                            "The path of the local root leads to another folder, or to its folder under another spelling; holding the profile until it is composed on that path",
                            &[
                                ("watched", root.display().to_string()),
                                ("now", path.display().to_string()),
                            ],
                        );
                        self.local_root_elsewhere = Some(path);
                        return Ok(None);
                    }
                    LocalRootLook::Adopted(adopted)
                        if !adopted
                            .as_ref()
                            .is_ok_and(|seen| Some(&seen.root_id) == recorded.as_ref()) =>
                    {
                        Adopted::Local(root, adopted)
                    }
                    // The root settled another way while the answer
                    // waited: the adopted folder is back, another folder
                    // came, or the folder went. The look counts as a
                    // check, and the answer is closed with no action.
                    look => {
                        let look = match look {
                            LocalRootLook::Adopted(Ok(seen)) => {
                                LocalRootLook::Present(Ok(Some(seen)))
                            }
                            look => look,
                        };
                        let status = crate::root_identity::settle_local_look(
                            &mut self.state_db,
                            &root,
                            look,
                            now,
                        )
                        .map_err(|error| error.to_string())?;
                        let settled = status == crate::root_identity::RootStatus::Ready;
                        self.note_local_root_status(status, now)
                            .map_err(|error| format!("{error:?}"))?;
                        self.state_db
                            .mark_decision_applied(decision.id, now)
                            .map_err(|error| error.to_string())?;
                        return Ok(Some(if settled {
                            "not needed any more: the root is settled".to_string()
                        } else {
                            "not applied: the profile asks another question about the local root now"
                                .to_string()
                        }));
                    }
                }
            }
            RootSide::Cloud => match &self.cloud_answer_taken {
                Some((id, identity)) if *id == decision.id => Adopted::Cloud(identity.clone()),
                _ => {
                    // The next probe carries the answer out. For
                    // `recreate`, the record that the profile makes the
                    // folder lands first, in this tick, once a probe saw
                    // no folder at the place: the probe that makes it
                    // starts on a later tick. The record is written once
                    // for each try, so a folder that someone else puts
                    // at the place later is no folder of the answer.
                    if recreate
                        && self.cloud_answer_call != Some(decision.id)
                        && self.cloud_root_seen_missing
                    {
                        // On the clock that the probe reads it with.
                        let written = self.clock.now_system();
                        let provider_name = self.app.provider().name();
                        let recorded = crate::root_identity::adopted_cloud_root(
                            &self.state_db,
                            provider_name,
                            self.sync_scope.cloud_root.as_str(),
                            written,
                        )
                        .map_err(|error| error.to_string())?
                        .is_some_and(|adopted| adopted.creation_recorded);
                        if !recorded {
                            crate::root_identity::record_cloud_creation(
                                &mut self.state_db,
                                provider_name,
                                self.sync_scope.cloud_root.as_str(),
                                written,
                            )
                            .map_err(|error| error.to_string())?;
                        }
                    }
                    // The first probe starts at once.
                    if self.cloud_answer_requested != Some(decision.id) {
                        self.cloud_answer_requested = Some(decision.id);
                        self.last_cloud_root_attempt_inst = None;
                    }
                    return Ok(None);
                }
            },
        };
        // What started before the hold belongs to the folders that the
        // profile had: a transfer that ends now would write an index
        // row for a file of the folder before, a deletion that waits
        // for its turn would go on from a row that the answer drops,
        // and a scan in progress holds listings of the folder before.
        // None of it goes on. The intents return to the queue, and the
        // scan of the answer starts from nothing. No check of the cloud
        // root is on its way: the answer about it rode on the last one,
        // and none starts while its result waits for this write.
        self.abort_and_release(now);
        self.forget_the_walk();
        self.whole_scope_rescan_wanted = false;
        let provider_name = self.app.provider().name();
        let cloud_root = self.sync_scope.cloud_root.clone();
        let scan_root = self.sync_scope.local_root.clone();
        let (queue_went_too, withdrawn) = self
            .state_db
            .in_one_write(|state_db| {
                let moved = match &adopted {
                    Adopted::Local(root, adopted) => {
                        crate::root_identity::reattach_local(state_db, root, adopted, now)?
                    }
                    Adopted::Cloud(identity) => {
                        crate::root_identity::adopt_cloud(
                            state_db,
                            provider_name,
                            cloud_root.as_str(),
                            identity,
                            now,
                        )?;
                        false
                    }
                };
                let went = crate::root_identity::merge_after_an_answer(state_db, now)?;
                state_db.recover_leased(now)?;
                // The answer settles the root: a second question about
                // it, left by a start that came between the answer and
                // this tick, has nothing to ask.
                let withdrawn =
                    went + crate::root_identity::withdraw_questions(state_db, side, now)?;
                if let Some(root) = &scan_root {
                    state_db.enqueue_startup_reconcile_intent(root, now)?;
                }
                state_db.mark_decision_applied(decision.id, now)?;
                Ok((moved, withdrawn))
            })
            .map_err(|error| error.to_string())?;
        // Nothing from here on can fail: the answer is applied whole.
        for kind in [
            PendingIntentKind::Delete,
            PendingIntentKind::ApplyRemoteDelete,
        ] {
            self.scheduler.discard_pending_of_kind(kind);
        }
        self.remote_poller.discard_history();
        self.decision_changes += withdrawn as u64;
        self.hold_other_work_behind_the_scan();
        self.root_holds.clear(side);
        if side == RootSide::Cloud {
            self.cloud_answer_taken = None;
            self.cloud_root_ready = true;
        }
        self.local_root_changed |= side == RootSide::Local;
        self.ask_for_the_mirror_again(side, now);
        self.restore_run_state_after_root_recovery("sync root reattached");
        Ok(Some(format!(
            "{} the {} root; {}, from an empty sync index{}",
            if recreate { "re-created" } else { "reattached" },
            side.label(),
            match self.sync_scope.sync_mode {
                vapor_shared::SyncMode::TwoWay => "merging without deletions".to_string(),
                mode => format!(
                    "{} waits for its confirmation again",
                    mode.as_config_value()
                ),
            },
            if queue_went_too {
                " and an empty queue"
            } else {
                ""
            }
        )))
    }

    /// What a worker found for the answer `decision_id` about the local
    /// root: the look that landed, or one that lands at once (the
    /// inline mode of tests). `None` while it is on its way; one starts
    /// here when no look is.
    fn local_answer_look(
        &mut self,
        decision_id: i64,
        recreate: bool,
    ) -> Option<crate::root_identity::LocalRootLook> {
        if self
            .local_answer_taken
            .as_ref()
            .is_some_and(|(id, _)| *id == decision_id)
        {
            return self.local_answer_taken.take().map(|(_, look)| look);
        }
        if self.local_root_call.is_some() || self.local_answer_taken.is_some() {
            return None;
        }
        self.start_local_look(
            LocalRootJob::Answer(decision_id),
            crate::root_identity::LocalRootTask::Answer { recreate },
        );
        self.harvest_local_look().map(|(_, look)| look)
    }

    /// Refuses a `recreate` answer where the mode makes no empty folder
    /// on that side ([`crate::root_identity::refuse_recreate`]).
    fn refuse_recreate(
        &mut self,
        decision: &crate::state_db::DecisionRecord,
        side: crate::root_identity::RootSide,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let root = self.root_text(side);
        let reason = crate::root_identity::refuse_recreate(
            &mut self.state_db,
            decision,
            side,
            &root,
            self.sync_scope.sync_mode,
        )?;
        self.decision_retries.remove(&decision.id);
        self.decision_changes += 1;
        if let Some(timeline) = &self.timeline {
            timeline.push(
                constants::timeline::KIND_DECISION,
                self.profile_id.clone(),
                format!(
                    "Decision {} ({}) recreate refused: {reason}",
                    decision.id, decision.kind
                ),
                now,
            );
        }
        Ok(())
    }

    /// Withdraws every open question about the root of `side`. The root
    /// is settled: it carries the recorded identity, or the user just
    /// answered for it. A question can be older than this runtime, from
    /// a profile that was composed again after its folder was set back.
    fn withdraw_root_questions(
        &mut self,
        side: crate::root_identity::RootSide,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        self.withdraw_root_decisions(side, crate::root_identity::MISSING_DECISION_KIND, now)?;
        self.withdraw_root_decisions(side, crate::root_identity::DECISION_KIND, now)
    }

    /// A sync root that went away and came back: the deletions the
    /// watchers reported while it was going describe the outage, not
    /// the user, and so does the feed's history across the gap. Both
    /// are dropped; the whole-scope reconcile the caller schedules
    /// merges the two sides instead.
    fn forget_the_outage(&mut self) -> Result<(), StateDbError> {
        let mut dropped = 0;
        for kind in [
            PendingIntentKind::Delete,
            PendingIntentKind::ApplyRemoteDelete,
        ] {
            dropped += self.scheduler.discard_pending_of_kind(kind);
            dropped += self.state_db.discard_queued_of_kind(kind)?;
        }
        if dropped > 0 {
            logging::info(
                "Dropped deletions queued while the sync root was missing",
                &[("count", dropped.to_string())],
            );
        }
        self.remote_poller.discard_history();
        Ok(())
    }

    fn flush_scheduler_to_durable_queue(&mut self) -> Result<usize, DaemonRuntimeError> {
        // Claim everything first, then persist in ONE transaction with
        // per-(path, kind) coalescing against already-pending durable
        // rows: N pending intents cost one fsync instead of N, and a
        // checkpoint-paused reconcile (tracked both in the scheduler and
        // as a requeued durable row) cannot multiply into duplicates.
        let mut claimed = Vec::new();
        while let Some(intent) = self.scheduler.claim_next() {
            claimed.push(intent);
        }
        if claimed.is_empty() {
            return Ok(0);
        }

        // Priority classes: the durable priority_rank column orders
        // leasing across batches; this in-batch stable sort additionally
        // gives key config and code paths the lower durable ids that
        // break ties inside one class, preserving arrival order.
        let windows = crate::debounce::DebounceWindows::default();
        claimed.sort_by_key(|intent| {
            crate::safeguards::intent_priority_rank(windows.classify_path(&intent.path).0)
        });

        let batch: Vec<_> = claimed
            .iter()
            .map(|intent| (intent.path.clone(), intent.kind, intent.last_observed_at))
            .collect();
        let enqueued = self
            .state_db
            .enqueue_intents_coalesced(&batch, crate::safeguards::IntentSource::Fresh)?;

        for intent in &claimed {
            let disposition = self
                .scheduler
                .complete_running(&intent.path)
                .expect("claimed scheduler intent should still exist on completion");
            if disposition == crate::scheduler::CompletionDisposition::RequeuedDirty {
                logging::debug(
                    "Scheduler intent stayed pending after durable enqueue because newer work arrived",
                    &[("path", intent.path.display().to_string())],
                );
            }
        }
        Ok(enqueued)
    }

    /// Leases ready intents and starts them on the staged executor.
    /// Returns the ids of the executions started this call so the tick
    /// can immediately advance them (no dead tick between admission and
    /// planning).
    fn process_ready_queue(
        &mut self,
        now: SystemTime,
        report: &mut RuntimeTickReport,
    ) -> Result<Vec<i64>, DaemonRuntimeError> {
        self.evaluate_startup_barrier(now);
        let mut started_intent_ids = Vec::new();

        if self.startup_reconstruction_barrier && self.running_reconcile_intent_id.is_some() {
            return Ok(started_intent_ids);
        }

        // Only `Suspended` refuses a scan. Leasing one to refuse it
        // costs two database writes each tick for as long as the state
        // holds, so a scan that cannot start is left in the queue, and
        // the barrier that waits for it holds nothing: its caps are
        // zero for every other kind of work too.
        let next_ready = self.state_db.peek_next_ready_kind(now)?;
        // Work is about to start on what the local root holds. A root
        // that was swapped since the last periodic check (a volume
        // unmounted, a folder put in its place) holds nothing the
        // profile synced: its files would read as deleted, and its own
        // files as changes. A marker file that is not the one a worker
        // read holds every lease, and a worker reads the root; what it
        // finds holds the profile or lets the leases go.
        if next_ready.is_some()
            && let Some(root) = self.sync_scope.local_root.clone()
            && self.root_holds.any().is_none()
            && !crate::root_identity::local_root_is_adopted(&self.state_db, &root)
        {
            self.ask_for_a_local_look(&root, now)?;
            if self.root_holds.any().is_some()
                || !crate::root_identity::local_root_is_adopted(&self.state_db, &root)
            {
                return Ok(started_intent_ids);
            }
        }
        let next_is_reconcile = next_ready
            .map(|kind| kind == PendingIntentKind::ReconcileSubtree)
            .unwrap_or(false);
        // A walk that starts before the changes feed has its cursor can
        // list a folder ahead of it, and a change between the two is in
        // neither. So a scan also waits for the poll that gives the
        // cursor: the first one after a start, or the baseline after an
        // expiry. That poll is under way or due, and its answer ends the
        // wait whatever it is.
        let waits_for_cursor = self.app.reconcile_admissible() && self.walk_waits_for_cursor();
        let reconcile_may_start = self.app.reconcile_admissible() && !waits_for_cursor;
        if !reconcile_may_start {
            if next_is_reconcile || self.startup_reconstruction_barrier {
                let reason = if waits_for_cursor {
                    "the changes feed takes its cursor first".to_string()
                } else {
                    self.app
                        .throttle_decision()
                        .map(|decision| decision.reason.clone())
                        .filter(|reason| !reason.is_empty())
                        .unwrap_or_else(|| "sync is suspended".to_string())
                };
                self.reconcile_wait_reason = Some(format!("waiting: {reason}"));
            }
            if self.startup_reconstruction_barrier {
                return Ok(started_intent_ids);
            }
        }

        let batch_limit = if self.startup_reconstruction_barrier {
            1
        } else {
            self.staged_executor.admission_capacity(&self.app)
                + usize::from(
                    self.running_reconcile_intent_id.is_none()
                        && next_is_reconcile
                        && reconcile_may_start,
                )
        };

        // `lease_ready_batch` marks every returned row leased up front, so
        // any early `break` below must hand the unprocessed remainder back
        // to the pending state: an abandoned leased row would sit invisible
        // until the stale-lease sweep.
        let mut leased_batch = self
            .state_db
            .lease_ready_batch(now, batch_limit)?
            .into_iter();
        for intent in leased_batch.by_ref() {
            report.leased_intents += 1;

            match intent.kind {
                PendingIntentKind::ReconcileSubtree => {
                    let is_startup_root_reconcile = self.startup_reconstruction_barrier
                        && self.sync_scope.local_root.as_ref() == Some(&intent.path);
                    // A wait is no failure. A scan that failed before
                    // keeps the reason of its failure, which the status
                    // shows for a scan that keeps failing.
                    if waits_for_cursor {
                        self.requeue_runtime_intent(
                            intent.id,
                            now + blocked_intent_requeue_delay(),
                            intent
                                .last_error
                                .as_deref()
                                .unwrap_or("waiting for the cursor of the changes feed"),
                        )?;
                        report.requeued_intents += 1;
                        continue;
                    }
                    if let Some(due) = self.wait_behind_the_scan_that_stopped(intent.id, now)? {
                        self.requeue_runtime_intent(
                            intent.id,
                            due,
                            intent
                                .last_error
                                .as_deref()
                                .unwrap_or("waiting for a scan that stopped to go on"),
                        )?;
                        report.requeued_intents += 1;
                        continue;
                    }
                    self.scheduler.upsert_intent(
                        intent.path.clone(),
                        intent.kind,
                        intent.available_at,
                    );
                    match self.app.try_start_reconcile(&mut self.scheduler, now) {
                        Ok(Some(root)) => {
                            self.running_reconcile_intent_id = Some(intent.id);
                            self.reconcile_wait_reason = None;
                            report.started_reconcile_root = Some(root);
                            if is_startup_root_reconcile {
                                break;
                            }
                            continue;
                        }
                        Ok(None) => {
                            // Another scan holds the slot, or the state
                            // turned `Suspended` since the peek.
                            self.scheduler.discard_pending(&intent.path);
                            self.requeue_runtime_intent(
                                intent.id,
                                now + blocked_intent_requeue_delay(),
                                "waiting for the reconcile slot",
                            )?;
                            report.requeued_intents += 1;
                            if self.startup_reconstruction_barrier {
                                break;
                            }
                            continue;
                        }
                        Err(_) => {
                            self.scheduler.discard_pending(&intent.path);
                            self.requeue_runtime_intent(
                                intent.id,
                                now + blocked_intent_requeue_delay(),
                                "waiting for reconcile permit",
                            )?;
                            report.requeued_intents += 1;
                            if self.startup_reconstruction_barrier {
                                break;
                            }
                            continue;
                        }
                    }
                }
                _ => {
                    if self.startup_reconstruction_barrier {
                        self.requeue_runtime_intent(
                            intent.id,
                            now + blocked_intent_requeue_delay(),
                            admission_wait_reason(
                                intent.last_error.as_deref(),
                                "waiting for startup reconstruction reconcile",
                            ),
                        )?;
                        report.requeued_intents += 1;
                        break;
                    }

                    let intent_id = intent.id;
                    let last_error = intent.last_error.clone();
                    match self.try_start_staged_intent(intent, now) {
                        crate::executor::StartDecision::Started => {
                            report.started_staged_intents += 1;
                            started_intent_ids.push(intent_id);
                        }
                        crate::executor::StartDecision::PathBusy => {
                            // Per-path serialization blocks only this
                            // intent (an execution is in flight for the
                            // same path); the rest of the batch keeps
                            // admitting: breaking here would pin every
                            // later-id intent behind one long transfer.
                            self.requeue_runtime_intent(
                                intent_id,
                                now + blocked_intent_requeue_delay(),
                                admission_wait_reason(
                                    last_error.as_deref(),
                                    "waiting for in-flight work on the same path",
                                ),
                            )?;
                            report.requeued_intents += 1;
                        }
                        crate::executor::StartDecision::AtCapacity => {
                            self.requeue_runtime_intent(
                                intent_id,
                                now + blocked_intent_requeue_delay(),
                                admission_wait_reason(
                                    last_error.as_deref(),
                                    "waiting for planner permit",
                                ),
                            )?;
                            report.requeued_intents += 1;
                            break;
                        }
                    }
                }
            }
        }

        for abandoned in leased_batch {
            self.requeue_runtime_intent(
                abandoned.id,
                now + blocked_intent_requeue_delay(),
                admission_wait_reason(
                    abandoned.last_error.as_deref(),
                    "requeued unprocessed remainder of an interrupted lease batch",
                ),
            )?;
            report.requeued_intents += 1;
        }

        Ok(started_intent_ids)
    }

    fn try_start_staged_intent(
        &mut self,
        intent: DurableIntentRecord,
        now: SystemTime,
    ) -> crate::executor::StartDecision {
        self.staged_executor.try_start(&mut self.app, intent, now)
    }

    /// One bounded chunk of the running reconcile's comparison walk.
    /// Creates (or re-targets) the walker for the currently-running
    /// root; returns whether the walk has finished.
    fn process_reconcile_walk(
        &mut self,
        now: SystemTime,
    ) -> Result<bool, crate::reconcile_walk::WalkError> {
        let Some(scope_root) = self.sync_scope.local_root.clone() else {
            return Ok(true);
        };
        let Some(running_root) = self.app.running_reconcile_root() else {
            return Ok(true);
        };
        let needs_new_walker = self
            .reconcile_walker
            .as_ref()
            .map(|walker| walker.subtree_root() != running_root.as_path())
            .unwrap_or(true);
        if needs_new_walker {
            // A whole-scope walk after a reattached or re-created root
            // merges the two sides and propagates no deletion.
            let merge = running_root == scope_root
                && self
                    .state_db
                    .state(constants::state::MERGE_WITHOUT_DELETIONS_KEY)
                    .ok()
                    .flatten()
                    .is_some();
            if merge {
                logging::info(
                    "Whole-scope reconcile merges without propagating deletions",
                    &[("root", scope_root.display().to_string())],
                );
            }
            // A new walk starts its own list of the names it meets. A
            // scan that stopped and kept its place loses that place.
            self.scan_that_stopped = None;
            self.unsyncable_seen_by_walk.clear();
            self.other_volume_seen_by_walk.clear();
            self.dirs_not_compared_by_walk.clear();
            let mut walker = crate::reconcile_walk::ReconcileWalker::new(
                &scope_root,
                &running_root,
                self.path_filter.clone(),
            )
            .with_merge_without_deletions(merge)
            .with_device_id(&self.device_id)
            .with_tags(self.tags.clone());
            if let Some(volumes) = &self.volumes {
                walker = walker.with_volumes(volumes.clone());
            }
            if running_root == scope_root && !self.cloud_dirs_set_aside.is_empty() {
                walker = walker.with_cloud_dirs_set_aside(self.cloud_dirs_set_aside.clone());
            }
            self.reconcile_walker = Some(walker);
        }
        // Bound the chunk by a wall-clock slice so a slow provider's
        // enumerate cannot hold the tick thread for the whole directory
        // budget; the high directory budget lets a fast provider converge
        // a large tree quickly under Idle.
        let clock = self.clock.clone();
        let deadline =
            clock.now() + Duration::from_millis(constants::engine::RECONCILE_SLICE_MILLIS);
        let should_continue = move || clock.now() < deadline;
        // A provider that asked for fewer requests gets one listing at
        // a time, as it gets one transfer at a time.
        let slowed = self
            .app
            .retry_slowdown_until()
            .is_some_and(|until| until > now);
        let listings = if slowed {
            1
        } else {
            listings_in_flight(self.app.snapshot().throttle_state)
        };
        let walker = self
            .reconcile_walker
            .as_mut()
            .expect("walker was just ensured");
        walker.set_listings_in_flight(listings);
        walker.process(
            self.app.provider_handle(),
            &self.provider_call_mode,
            self.sync_scope.sync_mode,
            &mut self.state_db,
            constants::engine::RECONCILE_DIRS_PER_SLICE_IDLE,
            now,
            &should_continue,
        )
    }

    /// The identities of the folders on the way to the cloud root of
    /// this profile, the root last; empty until the provider confirmed
    /// the root, and for a backend whose root is a path on a disk.
    pub fn cloud_root_ancestry(&self) -> Vec<String> {
        if self.cloud_root_ready {
            self.app.provider().root_ancestry()
        } else {
            self.known_cloud_ancestry.clone()
        }
    }

    /// Records the chain of folders that the provider found, when it is
    /// another one than the chain the daemon knows, and keeps the work
    /// of this tick back until the daemon judged it. A chain found while
    /// the profile waits for a neighbour is not recorded: it is not
    /// judged yet.
    pub(crate) fn note_cloud_ancestry(
        &mut self,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        if !self.cloud_root_ready {
            return Ok(());
        }
        let found = self.app.provider().root_ancestry();
        if found == self.known_cloud_ancestry {
            return Ok(());
        }
        if self.neighbour_wait.is_some() {
            self.known_cloud_ancestry = found;
        } else {
            self.found_cloud_ancestry(found, now)?;
        }
        self.cloud_ancestry_unjudged = true;
        Ok(())
    }

    /// Takes `found` as the chain of folders on the way to the cloud
    /// root, and records it for the next run.
    pub(crate) fn found_cloud_ancestry(
        &mut self,
        found: Vec<String>,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        crate::root_identity::record_cloud_ancestry(
            &mut self.state_db,
            self.app.provider().name(),
            self.sync_scope.cloud_root.as_str(),
            &found,
            now,
        )?;
        logging::info(
            "Recorded the folders on the way to the cloud root",
            &[("folders", found.len().to_string())],
        );
        self.known_cloud_ancestry = found;
        Ok(())
    }

    /// Whether this run came up with the chain of folders that the run
    /// before recorded for its cloud root.
    pub(crate) fn came_up_with_cloud_ancestry(&self) -> bool {
        self.came_up_with_cloud_ancestry
    }

    /// Whether the first check of the cloud root of this run is on its
    /// way: no answer yet, no error, and no sign-in to wait for. A
    /// profile in any other state does not find its chain by itself
    /// soon, and nobody waits for it.
    pub(crate) fn looks_for_its_cloud_root(&self) -> bool {
        self.first_cloud_probe_pending && self.cloud_root_error.is_none() && !self.sign_in_hold
    }

    /// Keeps the work of this profile back while `reason` is set: a
    /// profile before it, on the same local folder, looks for its cloud
    /// folder for the first time.
    ///
    /// The record of the chain goes while the profile waits, and comes
    /// back when the wait ends: a run that comes up with a record does
    /// not wait, and a stop in the middle of a wait must not give the
    /// next run a chain that was never judged.
    pub(crate) fn wait_for_neighbour(
        &mut self,
        reason: Option<String>,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        if self.neighbour_wait == reason {
            return Ok(());
        }
        match &reason {
            Some(reason) => logging::info(
                "Waiting for another profile on the same local folder to find its cloud folder",
                &[
                    ("profile_id", self.profile_id.clone()),
                    ("reason", reason.clone()),
                ],
            ),
            None => logging::info(
                "No other profile on the same local folder is looking for its cloud folder now",
                &[("profile_id", self.profile_id.clone())],
            ),
        }
        self.neighbour_wait = reason;
        self.restore_run_state_after_root_recovery(
            "the cloud folders of the profiles on this local folder are known",
        );
        let judged = if self.neighbour_wait.is_some() {
            Vec::new()
        } else {
            self.known_cloud_ancestry.clone()
        };
        crate::root_identity::record_cloud_ancestry(
            &mut self.state_db,
            self.app.provider().name(),
            self.sync_scope.cloud_root.as_str(),
            &judged,
            now,
        )?;
        Ok(())
    }

    /// Forces this runtime into the blocking `Error` run state with a
    /// reason (used by the multi-profile shell to surface a profile that
    /// cannot run, e.g. an invalid provider, without performing any sync
    /// work for it).
    pub fn set_error_state(&mut self, reason: impl Into<String>) {
        self.app.set_run_state(RunState::Error, reason.into());
    }

    /// The polls that are still out for this profile, for the runtime
    /// that is composed next for it: the poll of this runtime, and the
    /// polls of earlier runtimes that this one waits for.
    pub(crate) fn take_polls_in_flight(&mut self) -> Vec<crate::remote_sync::EarlierPoll> {
        let mut polls = std::mem::take(&mut self.earlier_polls);
        polls.retain_mut(|poll| !poll.ended());
        polls.extend(self.remote_poller.take_poll_in_flight());
        polls
    }

    /// The polls of earlier runtimes of this profile that are still
    /// out: this runtime polls after them.
    pub(crate) fn poll_after(&mut self, polls: Vec<crate::remote_sync::EarlierPoll>) {
        self.earlier_polls.extend(polls);
    }

    /// Reclaims every shared-workgate permit this runtime holds when it is
    /// being suspended (panic or repeated tick failures): the staged
    /// executor's in-flight sessions and a running reconcile would
    /// otherwise leak their permits for the process lifetime, starving all
    /// other profiles' uploads/hashing/reconciles on the shared workgate.
    pub fn abort_and_release(&mut self, now: SystemTime) {
        self.staged_executor.abort_all(&mut self.app);
        if self.running_reconcile_intent_id.take().is_some() {
            self.app.abort_reconcile(&mut self.scheduler, now);
        }
    }

    fn complete_running_reconcile(&mut self) -> Result<Option<PathBuf>, DaemonRuntimeError> {
        let Some(recorder) = &self.recorder else {
            return Ok(None);
        };

        let app = &mut self.app;
        let scheduler = &mut self.scheduler;
        let completion = recorder.with_mut_state(|maps| app.complete_reconcile(maps, scheduler));
        Ok(completion.map(|completion| completion.root))
    }

    /// Queues a walk of each cloud folder that a walk set aside, at
    /// the first delay of the retry module for its error: a few seconds
    /// for a fault that can pass, the longest wait for one that will
    /// not pass on its own. A folder that has a walk in the queue keeps
    /// it, with its delay and its count of tries.
    fn queue_walks_of_cloud_dirs_set_aside(
        &mut self,
        unlisted: Vec<(PathBuf, vapor_providers::ProviderError)>,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        if unlisted.is_empty() {
            return Ok(());
        }
        let mut walks = Vec::with_capacity(unlisted.len());
        for (folder, error) in unlisted {
            let retry_at = crate::retry::RetryPolicy::default()
                .decide(0, 1, error.kind.retry_classification(), now)
                .available_at
                .unwrap_or_else(|| {
                    now + Duration::from_secs(constants::engine::RECONCILE_UNREADABLE_RETRY_SECONDS)
                });
            if self.cloud_dirs_set_aside.insert(folder.clone()) {
                let metadata = [
                    ("folder", folder.display().to_string()),
                    ("error", error.message.clone()),
                ];
                let message = "Cannot list a cloud folder; the scan goes on without it and tries it again later";
                // Only a fault that will not pass on its own is one that
                // the user may have to act on.
                if error.kind.retry_classification() == vapor_shared::RetryFailureKind::Permanent {
                    logging::warning(message, &metadata);
                } else {
                    logging::info(message, &metadata);
                }
            }
            walks.push((folder, PendingIntentKind::ReconcileSubtree, retry_at));
        }
        self.state_db
            .enqueue_intents_coalesced(&walks, crate::safeguards::IntentSource::ReconcileBacklog)?;
        Ok(())
    }

    /// Puts back a scan whose walk ended at a listing that failed. The
    /// delay comes from the retry module and grows with each failure;
    /// the count is in the queue row, so a restart keeps it. A fault
    /// that will not pass on its own waits the longest delay each time.
    /// `stop` is set for a walk that stopped for the provider and keeps
    /// its place: it says whether the walk compared a folder since it
    /// started or last stopped. Such a walk moves on between its stops,
    /// so its count starts again, and only stops in a row make it a
    /// blocked scan.
    fn retry_the_scan_later(
        &mut self,
        intent_id: i64,
        error: &vapor_providers::ProviderError,
        stop: Option<bool>,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        if stop == Some(true) {
            self.state_db.restart_try_count(intent_id)?;
        }
        let Some(record) = self.state_db.intent_record(intent_id)? else {
            return Ok(());
        };
        let class = error.kind.retry_classification();
        let passes = matches!(
            class,
            vapor_shared::RetryFailureKind::Transient
                | vapor_shared::RetryFailureKind::RateLimited { .. }
        );
        let retry_at = if passes && record.attempt_count < constants::state::MAX_ATTEMPT_COUNT {
            self.app
                .schedule_retry(&mut self.state_db, intent_id, class, &error.message, now)?
                .intent
                .available_at
        } else {
            let retry_at =
                now + Duration::from_secs(constants::engine::RECONCILE_UNREADABLE_RETRY_SECONDS);
            self.state_db
                .defer_leased(intent_id, retry_at, &error.message)?;
            retry_at
        };
        let metadata = [
            ("root", record.path.display().to_string()),
            ("error", error.message.clone()),
            (
                "retry_in_ms",
                retry_at
                    .duration_since(now)
                    .unwrap_or_default()
                    .as_millis()
                    .to_string(),
            ),
        ];
        if stop.is_some() {
            logging::info(
                "The scan stopped at a listing that failed for the provider; it goes on from there later",
                &metadata,
            );
        } else if self.cloud_dirs_set_aside.contains(&record.path) {
            // The scan of a folder that a walk set aside: the log named
            // the folder when the walk set it aside.
        } else if passes {
            logging::info(
                "A scan cannot list its cloud folder for now; it tries again later",
                &metadata,
            );
        } else {
            self.cloud_dirs_set_aside.insert(record.path.clone());
            logging::warning(
                "A scan cannot list its cloud folder; it tries again later",
                &metadata,
            );
        }
        Ok(())
    }

    /// A walk stopped for the provider. It keeps its place, its scan
    /// waits for the retry delay, and every other scan of the profile
    /// waits behind it.
    fn hold_the_scan_that_stopped(
        &mut self,
        intent_id: i64,
        stop: crate::reconcile_walk::WalkStop,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        // Only the queue row says when the scan goes on.
        if let Some(root) = self.app.abort_reconcile(&mut self.scheduler, now) {
            self.scheduler.discard_pending(&root);
        }
        self.retry_the_scan_later(intent_id, &stop.error, Some(stop.after_progress), now)?;
        self.running_reconcile_intent_id = None;
        let others_told = self
            .scan_that_stopped
            .as_ref()
            .is_some_and(|stopped| stopped.intent_id == intent_id && stopped.others_told);
        self.scan_that_stopped = Some(ScanThatStopped {
            intent_id,
            reason: stop.error.message,
            others_told,
        });
        Ok(())
    }

    /// When another scan may go on: one second after the scan that
    /// stopped is due, read from its queue row each time, so the wait
    /// follows that row when its time moves. `None` when no scan
    /// stopped, or for the scan that stopped itself.
    fn wait_behind_the_scan_that_stopped(
        &mut self,
        intent_id: i64,
        now: SystemTime,
    ) -> Result<Option<SystemTime>, DaemonRuntimeError> {
        let Some(stopped) = &self.scan_that_stopped else {
            return Ok(None);
        };
        if stopped.intent_id == intent_id {
            return Ok(None);
        }
        let Some(record) = self.state_db.intent_record(stopped.intent_id)? else {
            // The row went with its scan: nothing holds the place.
            self.forget_the_walk();
            return Ok(None);
        };
        if !std::mem::replace(
            &mut self
                .scan_that_stopped
                .as_mut()
                .expect("checked above")
                .others_told,
            true,
        ) {
            logging::info(
                "Scans wait for a scan that stopped to go on from its place",
                &[
                    ("root", record.path.display().to_string()),
                    (
                        "reason",
                        self.scan_that_stopped
                            .as_ref()
                            .map(|stopped| stopped.reason.clone())
                            .unwrap_or_default(),
                    ),
                ],
            );
        }
        Ok(Some(
            record.available_at.max(now) + blocked_intent_requeue_delay(),
        ))
    }

    /// A whole-scope walk ended. A folder that an earlier walk set aside
    /// and this one listed with no error can be listed again: its own
    /// scan is due at once, so the queue holds no wait for it. A folder
    /// that the walk did not reach keeps its wait.
    fn settle_cloud_dirs_set_aside(
        &mut self,
        listed: Vec<PathBuf>,
        now: SystemTime,
    ) -> Result<(), DaemonRuntimeError> {
        for folder in listed {
            self.cloud_dirs_set_aside.remove(&folder);
            self.state_db
                .make_due_now(&folder, PendingIntentKind::ReconcileSubtree, now)?;
            logging::info(
                "A cloud folder that was set aside can be listed again; it syncs",
                &[("folder", folder.display().to_string())],
            );
        }
        Ok(())
    }

    /// Drops the walk in memory, and the place of a scan that stopped
    /// with it.
    fn forget_the_walk(&mut self) {
        self.reconcile_walker = None;
        self.scan_that_stopped = None;
    }

    fn requeue_runtime_intent(
        &mut self,
        intent_id: i64,
        available_at: SystemTime,
        last_error: &str,
    ) -> Result<(), DaemonRuntimeError> {
        if !self
            .state_db
            .requeue_leased(intent_id, available_at, Some(last_error))?
        {
            // The row vanished or changed state underneath us: an
            // inconsistency worth loud logging, but not worth failing the
            // tick (and, transitively, the daemon) over one intent.
            logging::warning(
                "Durable intent was not leased during runtime requeue; dropping it",
                &[
                    ("intent_id", intent_id.to_string()),
                    ("reason", last_error.to_string()),
                ],
            );
        }
        Ok(())
    }
}

/// Whether an ignore file whose rules are not in force lies under
/// `directory`, in a place the rules in force do not hide. The look is
/// bounded, because it runs on the tick thread: a tree with more
/// entries than one report covers counts as "may hold one", and waits
/// for a reload of the rules, which walks it on a worker.
fn may_hold_an_ignore_file(
    directory: &Path,
    filter: &crate::fs_events::SharedEventPathFilter,
) -> bool {
    let mut budget = constants::engine::SYNTHESIZED_SUBTREE_EVENT_CAP;
    let mut pending = vec![directory.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            if budget == 0 {
                return true;
            }
            budget -= 1;
            let path = entry.path();
            if filter.should_ignore(&path) {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(path),
                Ok(kind) if kind.is_file() && filter.is_ignore_file(&path) => {
                    let state = entry
                        .metadata()
                        .map(|metadata| (metadata.modified().ok(), metadata.len()));
                    if !state.is_ok_and(|state| filter.covers(&path, state)) {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

/// Timeline text for a remote name that would alias a local file.
fn name_collision_message(wanted: &Path, existing: &Path) -> String {
    format!(
        "{} exists in the cloud but this filesystem cannot hold it next to {}; \
         both are left untouched until you rename one of them",
        wanted.display(),
        existing.display()
    )
}

/// Cloud listings a reconcile walk asks for at one time under `state`.
/// A throttle state makes the scan slower and never stops it.
fn listings_in_flight(state: vapor_shared::ThrottleState) -> usize {
    use vapor_shared::ThrottleState;
    match state {
        ThrottleState::Idle => constants::engine::RECONCILE_LISTINGS_IN_FLIGHT,
        ThrottleState::Light => constants::engine::RECONCILE_LISTINGS_IN_FLIGHT / 2,
        ThrottleState::Throttled | ThrottleState::Suspended => 1,
    }
}

/// The reason of a requeue at admission, which is no try. A row that
/// waits (for room, for its file to stay the same) keeps the mark of its
/// wait: the status, the blocked count, and the end of that wait read
/// it.
fn admission_wait_reason<'a>(last_error: Option<&'a str>, reason: &'a str) -> &'a str {
    last_error
        .filter(|text| crate::state_db::is_wait_mark(text))
        .unwrap_or(reason)
}

/// Requeue delay applied when a leased intent cannot start because no
/// permit / slot is available. Coarser than the tick interval so blocked
/// intents don't churn a lease+requeue write pair on every tick.
fn blocked_intent_requeue_delay() -> Duration {
    Duration::from_millis(constants::engine::BLOCKED_INTENT_REQUEUE_DELAY_MILLIS)
}

/// Loop prevention on the local ingest path: decides whether a
/// stabilized local event is an echo of a write/delete the daemon itself
/// performed while applying remote changes.
///
/// Removals correlate by path + recency, and by the state of the path:
/// a path that is gone matches a delete record whatever kind the
/// watcher delivered last. FSEvents reports the daemon's own renames
/// and trash moves as `Renamed`, and a file written seconds before
/// ends its burst with `Modified`. Writes correlate by the size and
/// the modification time of the file as the daemon applied it.
fn is_local_self_write_echo(
    local_echoes: &mut SelfWriteCache,
    event: &crate::debounce::StabilizedEvent,
    now: SystemTime,
) -> bool {
    let key = event.path.to_string_lossy();
    // Gone, or stored under another spelling now: this name left.
    if !crate::name_collision::exactly_present(&event.path) {
        return local_echoes.matches_delete(&key, now);
    }
    let Ok(metadata) = std::fs::symlink_metadata(&event.path) else {
        return local_echoes.matches_delete(&key, now);
    };

    // The path is here. A delete the daemon made at it is over: what
    // is here now came after, and its removal will be a real one.
    local_echoes.forget_delete(&key);

    // A write echo is the file exactly as the daemon applied it: the
    // size and the modification time the apply recorded. The op-id tag
    // alone is not that evidence: it survives later writes, so a
    // tag-only match would suppress a user's edit for the record's
    // whole lifetime. Nothing is read from the file: this runs on the
    // tick thread, in every throttle state, for every downloaded file.
    if !local_echoes.has_write_record(&key, now) {
        return false;
    }
    if !metadata.is_file() {
        return false;
    }
    local_echoes.matches_write_state(&key, metadata.len(), metadata.modified().ok(), now)
}

/// Whether an event is the watcher's report of a rename that the
/// daemon made on this device.
enum OwnRenameEcho {
    No,
    /// `changed_file` is a file under the new path that is not what
    /// the sync index holds for it: the user changed it, or added it,
    /// around the moment of the rename, and the event that said so
    /// named the old path.
    Yes {
        changed_file: Option<PathBuf>,
    },
}

/// Loop prevention for a rename the daemon made (a file or a folder
/// that got another name or place in the cloud). A watcher reports the
/// folder that left and the folder that came, and some report each
/// file in it.
///
/// - An event for a path that is gone, at or under the old path of the
///   rename, is the daemon's own.
/// - An event at or under the new path is the daemon's own when it
///   names the renamed folder, a synced folder in it, or a file that
///   still has the size and the time of its index row. A file that
///   differs from its row is a change of the user, and the event goes
///   on as one. So does a folder that is new to the index.
fn own_rename_echo(
    local_echoes: &mut SelfWriteCache,
    state_db: &DurableStateDb,
    event: &crate::debounce::StabilizedEvent,
    now: SystemTime,
) -> OwnRenameEcho {
    // The common case costs nothing: no rename, no look at the volume.
    if !local_echoes.remembers_a_rename() {
        return OwnRenameEcho::No;
    }
    // A file is as the rename left it while it has the size and the
    // time of its index row.
    let file_as_synced =
        |path: &Path| {
            std::fs::symlink_metadata(path).is_ok_and(|metadata| {
                metadata.is_file()
                    && state_db.sync_index(path).ok().flatten().is_some_and(|row| {
                        row.matches_local(metadata.len(), metadata.modified().ok())
                    })
            })
        };
    if !crate::name_collision::exactly_present(&event.path) {
        let Some(new_path) = local_echoes.new_path_after_own_rename(&event.path, now) else {
            return OwnRenameEcho::No;
        };
        local_echoes.note_suppressed();
        // What the event was about is under the new path now.
        let changed_file = (std::fs::symlink_metadata(&new_path)
            .is_ok_and(|metadata| metadata.is_file())
            && !file_as_synced(&new_path))
        .then_some(new_path);
        return OwnRenameEcho::Yes { changed_file };
    }
    let Some(renamed_to) = local_echoes.own_rename_that_made(&event.path, now) else {
        return OwnRenameEcho::No;
    };
    let is_the_daemons_own = match std::fs::symlink_metadata(&event.path) {
        // The folder that was renamed, or a synced folder in it. A
        // folder that is new to the index came after the rename, and
        // its files are reported as those of any new folder.
        Ok(metadata) if metadata.is_dir() => {
            event.path == renamed_to
                || state_db
                    .sync_index_has_rows_under(&event.path)
                    .unwrap_or(false)
                || matches!(state_db.synced_folder_id(&event.path), Ok(Some(_)))
        }
        Ok(_) => file_as_synced(&event.path),
        Err(_) => false,
    };
    if !is_the_daemons_own {
        return OwnRenameEcho::No;
    }
    local_echoes.note_suppressed();
    OwnRenameEcho::Yes { changed_file: None }
}

/// Resident size as a whole-number share of device memory, rounded up so
/// a running daemon never reports 0% while it holds memory.
fn memory_share_percent(resident: Option<u64>, device: Option<u64>) -> Option<u8> {
    let (resident, device) = (resident?, device?);
    if device == 0 {
        return None;
    }
    Some((resident.saturating_mul(100)).div_ceil(device).min(100) as u8)
}

#[cfg(test)]
#[path = "runtime_cloud_rename_tests.rs"]
mod cloud_rename_tests;

/// Adds a folder that a disk keeps out of sync to the set, unless a
/// folder of the set holds it: a folder stands for everything under it.
fn add_other_volume_folder(
    folders: &mut std::collections::BTreeMap<PathBuf, crate::volumes::DiskSide>,
    reported: &mut std::collections::BTreeSet<PathBuf>,
    scope: &SyncScope,
    folder: &Path,
    side: crate::volumes::DiskSide,
) {
    if folders.keys().any(|held| folder.starts_with(held)) {
        return;
    }
    folders.retain(|held, _| !held.starts_with(folder));
    folders.insert(folder.to_path_buf(), side);
    report_other_volume_folder(reported, scope, folder, side);
}

/// Names a folder on another volume in the log, the first time it is
/// found after its disk came.
fn report_other_volume_folder(
    reported: &mut std::collections::BTreeSet<PathBuf>,
    scope: &SyncScope,
    folder: &Path,
    side: crate::volumes::DiskSide,
) {
    if !reported.insert(folder.to_path_buf()) {
        return;
    }
    let message = match side {
        crate::volumes::DiskSide::ThisDevice => {
            "Left out a folder on another volume than the sync root; a disk mounted inside the root does not sync"
        }
        crate::volumes::DiskSide::Cloud => {
            "Left out a folder of the cloud folder on another volume; a disk mounted inside the cloud folder does not sync"
        }
    };
    logging::info(
        message,
        &[("folder", name_other_volume_folder(scope, folder, side))],
    );
}

/// The name of a folder on another volume for the user: its path on
/// this device, or for a disk in the cloud folder its path there. The
/// walk gives every folder as the path that it has on this device, and
/// a disk in the cloud folder is not there.
fn name_other_volume_folder(
    scope: &SyncScope,
    folder: &Path,
    side: crate::volumes::DiskSide,
) -> String {
    if side == crate::volumes::DiskSide::Cloud
        && let Some(relative) = scope
            .local_root
            .as_deref()
            .and_then(|root| folder.strip_prefix(root).ok())
    {
        return Path::new(&scope.cloud_root)
            .join(relative)
            .display()
            .to_string();
    }
    folder.display().to_string()
}

#[cfg(test)]
#[path = "runtime_root_check_tests.rs"]
mod root_check_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_events::{FsEventKind, FsEventRecord, FsEventRecording};

    use crate::sync_directories::SyncScope;
    use crate::throttle::ThermalPressure;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::time::Instant;
    use tempfile::TempDir;
    use vapor_providers::inert_stub_provider;

    #[test]
    fn start_queues_whole_scope_reconcile_for_restart_reconstruction() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let state_db = DurableStateDb::open(&database_path).expect("open durable state db");

        let runtime = DaemonRuntime::start(
            test_sync_scope(&watch_root),
            state_db,
            inert_stub_provider(),
        )
        .expect("runtime");

        assert_eq!(
            runtime.has_live_watcher(),
            native_watcher_available(),
            "a live watcher exists exactly where the host has a native one"
        );
        assert_eq!(runtime.state_db().queue_depth().expect("queue depth"), 1);
        assert_eq!(
            runtime.state_db().pending_depth().expect("pending depth"),
            1
        );
    }

    #[test]
    fn start_surfaces_missing_native_watcher_instead_of_failing() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let state_db = DurableStateDb::open(&database_path).expect("open durable state db");

        let runtime = DaemonRuntime::start(
            test_sync_scope(&watch_root),
            state_db,
            inert_stub_provider(),
        )
        .expect("runtime starts on every host");

        let snapshot = runtime.app().snapshot();
        if native_watcher_available() {
            assert!(runtime.has_live_watcher());
            assert_eq!(snapshot.run_state, RunState::Running);
        } else {
            assert!(!runtime.has_live_watcher());
            assert_eq!(snapshot.run_state, RunState::Error);
            assert!(
                snapshot.reason.contains("no native filesystem watcher"),
                "reason must name the missing capability: {}",
                snapshot.reason
            );
        }
    }

    #[test]
    fn start_skips_whole_scope_reconcile_when_no_local_root_exists() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let state_db = DurableStateDb::open(&database_path).expect("open durable state db");

        let runtime = DaemonRuntime::start(
            SyncScope {
                local_root: None,
                cloud_root: "/Vapor".to_string(),
                sync_mode: vapor_shared::SyncMode::TwoWay,
            },
            state_db,
            inert_stub_provider(),
        )
        .expect("runtime");

        assert!(!runtime.has_live_watcher());
        assert_eq!(runtime.state_db().queue_depth().expect("queue depth"), 0);
    }

    #[cfg(unix)]
    #[test]
    fn start_canonicalizes_symlinked_local_sync_root() {
        let temp_dir = TempDir::new().expect("temp dir");
        let real_watch_root = temp_dir.path().join("real-watch");
        let symlink_watch_root = temp_dir.path().join("watch-link");
        std::fs::create_dir_all(&real_watch_root).expect("create real watch root");
        symlink(&real_watch_root, &symlink_watch_root).expect("create watch root symlink");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let state_db = DurableStateDb::open(&database_path).expect("open durable state db");

        let runtime = DaemonRuntime::start(
            test_sync_scope(&symlink_watch_root),
            state_db,
            inert_stub_provider(),
        )
        .expect("runtime");

        assert_eq!(
            runtime.sync_scope().local_root,
            Some(
                vapor_shared::paths::canonicalize(&real_watch_root).expect("canonical watch root"),
            )
        );
        let leased = runtime
            .state_db()
            .intent_record(1)
            .expect("load startup reconcile")
            .expect("startup reconcile record");
        assert_eq!(
            leased.path,
            runtime.sync_scope().local_root.clone().unwrap()
        );

        // The second start finds the adopted root through the link.
        drop(runtime);
        let state_db = DurableStateDb::open(&database_path).expect("reopen durable state db");
        let runtime = DaemonRuntime::start(
            test_sync_scope(&symlink_watch_root),
            state_db,
            inert_stub_provider(),
        )
        .expect("a root that is a link is present on the second start");
        assert_eq!(
            runtime.sync_scope().local_root,
            Some(
                vapor_shared::paths::canonicalize(&real_watch_root).expect("canonical watch root"),
            )
        );
    }

    #[test]
    fn start_adds_startup_reconcile_even_when_other_durable_work_exists() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        // The paths of the queue start at the root with its links
        // resolved, as every path that the daemon queues does.
        let watch_root =
            vapor_shared::paths::canonicalize(&watch_root).expect("canonical watch root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut state_db = DurableStateDb::open(&database_path).expect("open durable state db");

        state_db
            .enqueue_intent(
                &watch_root.join("src/main.rs"),
                PendingIntentKind::Upload,
                timestamp_ms(100),
            )
            .expect("enqueue existing upload intent");

        let runtime = DaemonRuntime::start(
            test_sync_scope(&watch_root),
            state_db,
            inert_stub_provider(),
        )
        .expect("runtime");

        assert_eq!(runtime.state_db().queue_depth().expect("queue depth"), 2);
        assert_eq!(
            runtime.state_db().pending_depth().expect("pending depth"),
            2
        );
    }

    #[test]
    fn startup_reconstruction_reconcile_runs_before_older_durable_uploads() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        // The paths of the queue start at the root with its links
        // resolved, as every path that the daemon queues does.
        let watch_root =
            vapor_shared::paths::canonicalize(&watch_root).expect("canonical watch root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut state_db = DurableStateDb::open(&database_path).expect("open durable state db");

        state_db
            .enqueue_intent(
                &watch_root.join("src/main.rs"),
                PendingIntentKind::Upload,
                timestamp_ms(100),
            )
            .expect("enqueue existing upload intent");

        let mut runtime = DaemonRuntime::start(
            test_sync_scope(&watch_root),
            state_db,
            inert_stub_provider(),
        )
        .expect("runtime");

        let first_tick = runtime
            .tick_with_inputs(timestamp_ms(1_000), ThrottleInputs::default())
            .expect("runtime tick");

        assert_eq!(
            first_tick.started_reconcile_root,
            runtime.sync_scope().local_root.clone()
        );
        assert_eq!(first_tick.completed_intents, 0);
        assert_eq!(runtime.state_db().leased_depth().expect("leased depth"), 1);
        assert_eq!(
            runtime.state_db().pending_depth().expect("pending depth"),
            1
        );
    }

    #[test]
    fn runtime_tick_moves_stabilized_event_through_scheduler_and_durable_queue() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        let cloud_root = temp_dir.path().join("cloud");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let state_db = DurableStateDb::open(&database_path).expect("open durable state db");
        let clock = Arc::new(crate::clock::ManualClock::at_now());
        // A real filesystem provider rooted in the sandbox: the scope's
        // cloud directory names the provider-side root.
        let sync_scope = SyncScope {
            local_root: Some(watch_root.clone()),
            cloud_root: cloud_root.to_string_lossy().into_owned(),
            sync_mode: vapor_shared::SyncMode::TwoWay,
        };
        let mut runtime = DaemonRuntime::build(
            sync_scope,
            EventPathFilterOptions::default(),
            state_db,
            Box::new(vapor_providers::FilesystemProvider::new()),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            false,
        )
        .expect("runtime");
        let runtime_watch_root = runtime
            .sync_scope()
            .local_root
            .clone()
            .expect("runtime watch root");
        // Real payload on disk: the pipeline hashes and uploads actual
        // bytes, no simulator.
        let local_file = runtime_watch_root.join("src/main.rs");
        std::fs::create_dir_all(local_file.parent().unwrap()).expect("dirs");
        std::fs::write(&local_file, b"fn main() {}\n").expect("seed local file");
        let recorder = runtime.recorder.as_ref().expect("runtime recorder");
        FsEventRecording::record_event(
            recorder.as_ref(),
            FsEventRecord {
                path: local_file.clone(),
                kind: FsEventKind::Modified,
                observed_at: timestamp_ms(0),
            },
        );

        // Each scripted tick advances the monotonic clock by 250 ms so the
        // debounce elapsed-time gates fire deterministically. The SystemTime
        // arg keeps documenting the durable wall-clock value recorded in the
        // state DB.
        clock.advance(Duration::from_millis(1_500));
        let first_tick = runtime
            .tick_with_inputs(timestamp_ms(1_500), ThrottleInputs::default())
            .expect("runtime tick");
        assert_eq!(first_tick.stabilized_events, 1);
        assert_eq!(first_tick.durable_enqueues, 1);
        assert_eq!(first_tick.started_staged_intents, 1);

        // Drive follow-up ticks until the pipeline completes the upload.
        // (Stage chaining can complete a small file within its lease
        // tick, so the first tick may already report the completion.)
        let mut completed = first_tick.completed_intents;
        for tick_index in 0..8 {
            clock.advance(Duration::from_millis(250));
            let report = runtime
                .tick_with_inputs(
                    timestamp_ms(1_750 + tick_index * 250),
                    ThrottleInputs::default(),
                )
                .expect("runtime tick");
            completed += report.completed_intents;
            if completed > 0 {
                break;
            }
        }

        assert_eq!(completed, 1);
        assert_eq!(runtime.state_db().queue_depth().expect("queue depth"), 0);
        // The provider holds the real bytes: local→remote propagation is
        // observable, not simulated.
        assert_eq!(
            std::fs::read(cloud_root.join("src/main.rs")).expect("uploaded payload"),
            b"fn main() {}\n"
        );
    }

    #[test]
    fn runtime_starts_multiple_upload_intents_up_to_planner_cap() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        // Durable intent paths must live under the runtime's *canonical*
        // watch root, exactly like real watcher events do.
        let watch_root =
            vapor_shared::paths::canonicalize(&watch_root).expect("canonical watch root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut state_db = DurableStateDb::open(&database_path).expect("open durable state db");
        let planner_cap = crate::throttle::idle_concurrency();
        for index in 0..planner_cap + 2 {
            state_db
                .enqueue_intent(
                    &watch_root.join(format!("src/file-{index}.rs")),
                    PendingIntentKind::Upload,
                    timestamp_ms(0),
                )
                .expect("enqueue upload intent");
        }
        let mut runtime = DaemonRuntime::build(
            test_sync_scope(&watch_root),
            EventPathFilterOptions::default(),
            state_db,
            inert_stub_provider(),
            Arc::new(StaticMetricsSampler::default()),
            system_clock(),
            false,
        )
        .expect("runtime");

        let first_tick = runtime
            .tick_with_inputs(timestamp_ms(250), ThrottleInputs::default())
            .expect("runtime tick");

        // Admission is capped at the planner-worker tier: two of the
        // ready intents must wait for the next tick. Stage chaining then
        // runs the admitted intents through the stub provider within the
        // same tick, so they complete rather than sit in the planner
        // stage.
        assert_eq!(first_tick.started_staged_intents, planner_cap);
        assert_eq!(first_tick.completed_intents, planner_cap);
        assert_eq!(runtime.state_db().leased_depth().expect("leased depth"), 0);
        assert_eq!(
            runtime.state_db().pending_depth().expect("pending depth"),
            2
        );
    }

    /// A timing guard-rail (`testing-strategy.md`): a flake here means a
    /// saturated host, not a logic failure, and is triaged as such.
    #[test]
    fn timing_guardrail_composed_runtime_tick_stays_under_budget() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let state_db = DurableStateDb::open(&database_path).expect("open durable state db");
        let mut runtime = DaemonRuntime::build(
            test_sync_scope(&watch_root),
            EventPathFilterOptions::default(),
            state_db,
            inert_stub_provider(),
            Arc::new(StaticMetricsSampler::default()),
            system_clock(),
            false,
        )
        .expect("runtime");
        let runtime_watch_root = runtime
            .sync_scope()
            .local_root
            .clone()
            .expect("runtime watch root");
        let recorder = runtime.recorder.as_ref().expect("runtime recorder");

        for index in 0..150 {
            FsEventRecording::record_event(
                recorder.as_ref(),
                FsEventRecord {
                    path: runtime_watch_root.join(format!("src/file-{index}.rs")),
                    kind: FsEventKind::Modified,
                    observed_at: timestamp_ms(0),
                },
            );
        }

        let start = Instant::now();
        let report = runtime
            .tick_with_inputs(timestamp_ms(1_500), ThrottleInputs::default())
            .expect("runtime tick");
        let elapsed = start.elapsed();

        assert_eq!(report.stabilized_events, 150);
        assert_eq!(report.durable_enqueues, 150);
        assert!(report.started_staged_intents >= 4);
        // Gross-regression guard-rail (Tier 1), not an SLO. One tick that
        // durably enqueues 150 intents performs 150 SQLite writes, which is
        // fsync-bound and slow on cold-cache CI runners: Windows disk I/O in
        // particular measured ~3s. The bound is deliberately generous so it
        // only trips on an order-of-magnitude regression, never on runner
        // variance; precise timing lives in the Tier-2 perf suite.
        assert!(
            elapsed < Duration::from_secs(10),
            "composed runtime tick took {:?}, expected < 10s",
            elapsed
        );
    }

    #[test]
    fn runtime_reconcile_flow_waits_out_suspension_and_completes_across_ticks() {
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let state_db = DurableStateDb::open(&database_path).expect("open durable state db");
        let clock = Arc::new(crate::clock::ManualClock::at_now());
        let mut runtime = DaemonRuntime::build(
            test_sync_scope(&watch_root),
            EventPathFilterOptions::default(),
            state_db,
            inert_stub_provider(),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            false,
        )
        .expect("runtime");
        let runtime_watch_root = runtime
            .sync_scope()
            .local_root
            .clone()
            .expect("runtime watch root");
        let recorder = runtime.recorder.as_ref().expect("runtime recorder");

        for index in 0..200 {
            FsEventRecording::record_event(
                recorder.as_ref(),
                FsEventRecord {
                    path: runtime_watch_root
                        .join("project/sub")
                        .join(format!("file-{index}.txt")),
                    kind: FsEventKind::Modified,
                    observed_at: timestamp_ms(0),
                },
            );
        }

        clock.advance(Duration::from_secs(31));
        let blocked = runtime
            .tick_with_inputs(
                timestamp_ms(31_000),
                ThrottleInputs {
                    thermal_pressure: crate::throttle::ThermalPressure::Critical,
                    ..ThrottleInputs::default()
                },
            )
            .expect("runtime tick");
        assert_eq!(blocked.released_deferred_reconciles, 0);
        assert!(blocked.started_reconcile_root.is_none());

        // Advance past the throttle dwell window for `Throttled`
        // (MIN_DWELL_THROTTLED_SECONDS = 5 s) before the second
        // evaluation so the controller is allowed to transition back to
        // Idle.
        clock.advance(Duration::from_secs(6));
        let started = runtime
            .tick_with_inputs(timestamp_ms(32_000), ThrottleInputs::default())
            .expect("runtime tick");
        assert_eq!(started.released_deferred_reconciles, 1);
        assert!(started.started_reconcile_root.is_some());
        assert_eq!(runtime.state_db().leased_depth().expect("leased depth"), 1);

        clock.advance(Duration::from_millis(250));
        let completed = runtime
            .tick_with_inputs(timestamp_ms(32_250), ThrottleInputs::default())
            .expect("runtime tick");
        assert!(completed.completed_reconcile_root.is_some());
        assert_eq!(runtime.state_db().queue_depth().expect("queue depth"), 0);
    }

    fn test_sync_scope(watch_root: &std::path::Path) -> SyncScope {
        SyncScope {
            local_root: Some(watch_root.to_path_buf()),
            cloud_root: "/Vapor".to_string(),
            sync_mode: vapor_shared::SyncMode::TwoWay,
        }
    }

    /// Bidirectional tick-harness fixture: a real filesystem
    /// provider with a manually-driven changes feed, composed into a
    /// full `DaemonRuntime`. Tests drive local events through the
    /// recorder and remote events through the feed handle, then tick
    /// with a manual clock.
    struct BidirectionalFixture {
        _temp: TempDir,
        watch_root: PathBuf,
        cloud_root: PathBuf,
        runtime: DaemonRuntime,
        feed: vapor_providers::filesystem::ManualFeedHandle,
        clock: Arc<crate::clock::ManualClock>,
        now_ms: u64,
        /// The local tree as the stand-in watcher last saw it; `None`
        /// while the test records every event by hand.
        watched_tree: Option<LocalTreeState>,
    }

    /// Path to (is a directory, size, modification time).
    pub(super) type LocalTreeState =
        std::collections::BTreeMap<PathBuf, (bool, u64, Option<SystemTime>)>;

    pub(super) fn local_tree_state(root: &std::path::Path) -> LocalTreeState {
        let mut state = LocalTreeState::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if metadata.is_dir() {
                    pending.push(path.clone());
                }
                state.insert(
                    path,
                    (metadata.is_dir(), metadata.len(), metadata.modified().ok()),
                );
            }
        }
        state
    }

    impl BidirectionalFixture {
        fn new() -> Self {
            Self::new_with_mode(vapor_shared::SyncMode::TwoWay)
        }

        /// Turns on the stand-in watcher: before and after each tick
        /// the local tree is compared with what was last seen, and
        /// each difference is delivered the way FSEvents delivers it.
        /// That covers the writes the daemon makes itself (a rename
        /// to a conflict copy, a move to the trash, a download put in
        /// place), which a test that records events by hand leaves
        /// out. A path that went away arrives as `Renamed`, because
        /// the daemon renames and never unlinks; a path that appeared
        /// or changed arrives as `Renamed` then `Modified`, the order
        /// a file written seconds before ends its burst in.
        fn watching_the_local_tree(mut self) -> Self {
            self.watched_tree = Some(local_tree_state(&self.watch_root));
            self
        }

        fn deliver_local_tree_changes(&mut self) {
            let Some(seen) = self.watched_tree.take() else {
                return;
            };
            let current = local_tree_state(&self.watch_root);
            // The watcher bridge drops what the ignore rules hide, and
            // that covers Vapor's own files: on a host with no extended
            // attributes the op-id tag of a file is a side-file next to
            // it.
            let filter = self.runtime.path_filter.clone();
            let hidden = |path: &std::path::Path| {
                filter
                    .as_ref()
                    .is_some_and(|filter| filter.should_ignore(path))
            };
            for path in seen
                .keys()
                .filter(|path| !current.contains_key(*path) && !hidden(path))
            {
                self.record_local_event(path, FsEventKind::Renamed, self.now_ms);
            }
            for (path, state) in &current {
                if seen.get(path) != Some(state) && !state.0 && !hidden(path) {
                    self.record_local_event(path, FsEventKind::Renamed, self.now_ms);
                    self.record_local_event(path, FsEventKind::Modified, self.now_ms);
                }
            }
            self.watched_tree = Some(current);
        }

        /// A fixture in `sync_mode`. A one-way mode is confirmed the
        /// way the user confirms it, so the profile runs.
        fn new_with_mode(sync_mode: vapor_shared::SyncMode) -> Self {
            let mut fixture = Self::unconfirmed_with_mode(sync_mode);
            if sync_mode != vapor_shared::SyncMode::TwoWay {
                fixture.runtime.acknowledge_one_way_mode(timestamp_ms(0));
            }
            fixture
        }

        /// A fixture in `sync_mode` as the daemon composes it: a
        /// one-way mode still waits for the user.
        fn unconfirmed_with_mode(sync_mode: vapor_shared::SyncMode) -> Self {
            Self::new_with_provider(sync_mode, |provider| Box::new(provider))
        }

        /// A fixture whose provider can be signed out and back in.
        fn new_signing_out(signed_out: bool) -> (Self, Arc<std::sync::atomic::AtomicBool>) {
            let flag = Arc::new(std::sync::atomic::AtomicBool::new(signed_out));
            let handle = flag.clone();
            let fixture =
                Self::new_with_provider(vapor_shared::SyncMode::TwoWay, move |provider| {
                    Box::new(SwitchedProvider {
                        inner: provider,
                        signed_out: flag,
                        downloads_fail: Arc::default(),
                        device_full: Arc::default(),
                        cloud_full: Arc::default(),
                        offline: Arc::default(),
                        listings_held: Arc::default(),
                        root_calls: Arc::default(),
                        owed_copies: Arc::default(),
                    })
                });
            (fixture, handle)
        }

        /// A fixture whose downloads fail with a transient error while
        /// the returned switch is on: a download that takes longer
        /// than the debounce window.
        /// A fixture whose provider refuses uploads, the way a full
        /// cloud does, while the returned switch is set.
        fn new_with_cloud_full_switch() -> (Self, Arc<std::sync::atomic::AtomicBool>) {
            let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let handle = flag.clone();
            let fixture =
                Self::new_with_provider(vapor_shared::SyncMode::TwoWay, move |provider| {
                    Box::new(SwitchedProvider {
                        inner: provider,
                        signed_out: Arc::default(),
                        downloads_fail: Arc::default(),
                        device_full: Arc::default(),
                        cloud_full: flag,
                        offline: Arc::default(),
                        listings_held: Arc::default(),
                        root_calls: Arc::default(),
                        owed_copies: Arc::default(),
                    })
                });
            (fixture, handle)
        }

        /// A fixture whose provider owes one copy after a write, which
        /// finds the cloud full while the returned switch is set. The
        /// count of the copies owed comes back too.
        fn new_owing_a_copy_with_cloud_full_switch() -> (
            Self,
            Arc<std::sync::atomic::AtomicBool>,
            Arc<std::sync::atomic::AtomicUsize>,
        ) {
            let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let handle = flag.clone();
            let owed = Arc::new(std::sync::atomic::AtomicUsize::new(1));
            let owed_handle = owed.clone();
            let fixture =
                Self::new_with_provider(vapor_shared::SyncMode::TwoWay, move |provider| {
                    Box::new(SwitchedProvider {
                        inner: provider,
                        signed_out: Arc::default(),
                        downloads_fail: Arc::default(),
                        device_full: Arc::default(),
                        cloud_full: flag,
                        offline: Arc::default(),
                        listings_held: Arc::default(),
                        root_calls: Arc::default(),
                        owed_copies: owed,
                    })
                });
            (fixture, handle, owed_handle)
        }

        /// A fixture whose downloads find no room on this device at
        /// their first write while the returned switch is set.
        fn new_with_device_full_switch() -> (Self, Arc<std::sync::atomic::AtomicBool>) {
            let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let handle = flag.clone();
            let fixture =
                Self::new_with_provider(vapor_shared::SyncMode::TwoWay, move |provider| {
                    Box::new(SwitchedProvider {
                        inner: provider,
                        signed_out: Arc::default(),
                        downloads_fail: Arc::default(),
                        device_full: flag,
                        cloud_full: Arc::default(),
                        offline: Arc::default(),
                        listings_held: Arc::default(),
                        root_calls: Arc::default(),
                        owed_copies: Arc::default(),
                    })
                });
            (fixture, handle)
        }

        /// Room on this device for the downloads, on a volume of
        /// `capacity` bytes that holds the local tree and `others` bytes
        /// of other programs.
        fn with_device_room(&mut self, capacity: u64, others: u64) -> Arc<FixtureVolume> {
            let volume = Arc::new(FixtureVolume {
                trees: vec![self.watch_root.clone()],
                capacity: std::sync::atomic::AtomicU64::new(capacity),
                others: std::sync::atomic::AtomicU64::new(others),
            });
            self.runtime
                .attach_device_room(crate::device_room::DeviceRoom::new(volume.clone()));
            volume
        }

        /// A fixture whose provider does not answer a listing while the
        /// returned hold is set.
        fn new_with_listing_hold() -> (Self, Arc<ListingHold>) {
            let hold = Arc::new(ListingHold::default());
            let handle = hold.clone();
            let fixture =
                Self::new_with_provider(vapor_shared::SyncMode::TwoWay, move |provider| {
                    Box::new(SwitchedProvider {
                        inner: provider,
                        signed_out: Arc::default(),
                        downloads_fail: Arc::default(),
                        device_full: Arc::default(),
                        cloud_full: Arc::default(),
                        offline: Arc::default(),
                        listings_held: hold,
                        root_calls: Arc::default(),
                        owed_copies: Arc::default(),
                    })
                });
            (fixture, handle)
        }

        /// A fixture in `sync_mode` (a one-way mode confirmed) whose
        /// provider lets a test see and hold the calls about the cloud
        /// root, and hold its listings.
        fn new_with_root_calls(
            sync_mode: vapor_shared::SyncMode,
        ) -> (Self, Arc<RootCalls>, Arc<ListingHold>) {
            let calls = Arc::new(RootCalls::default());
            let hold = Arc::new(ListingHold::default());
            let (calls_handle, hold_handle) = (calls.clone(), hold.clone());
            let mut fixture = Self::new_with_provider(sync_mode, move |provider| {
                Box::new(SwitchedProvider {
                    inner: provider,
                    signed_out: Arc::default(),
                    downloads_fail: Arc::default(),
                    device_full: Arc::default(),
                    cloud_full: Arc::default(),
                    offline: Arc::default(),
                    listings_held: hold,
                    root_calls: calls,
                    owed_copies: Arc::default(),
                })
            });
            if sync_mode != vapor_shared::SyncMode::TwoWay {
                fixture.runtime.acknowledge_one_way_mode(timestamp_ms(0));
            }
            (fixture, calls_handle, hold_handle)
        }

        /// Provider calls run on worker threads from now on, as in the
        /// daemon: a scan spans ticks, and a check of the root is on its
        /// way while the ticks go on. A call about the root on the
        /// thread of the test is one that a tick waited on.
        fn on_workers(&mut self, calls: &RootCalls) {
            let waker = self.runtime.tick_waker.clone();
            self.runtime.enable_transfer_workers(Some(waker));
            calls.ticks_on_this_thread();
        }

        /// Ticks until `done`, and gives the workers a moment between
        /// two ticks. Bounded, so a test that fails ends.
        fn tick_until(&mut self, advance_ms: u64, done: impl Fn(&Self) -> bool) -> bool {
            for _ in 0..2_000 {
                if done(self) {
                    return true;
                }
                self.tick(advance_ms);
                self.runtime
                    .tick_waker
                    .wait_timeout(Duration::from_millis(5));
            }
            done(self)
        }

        /// The open question of `kind` about the cloud root, or about
        /// the local root.
        fn open_root_question(
            &self,
            kind: &str,
            side: crate::root_identity::RootSide,
        ) -> Option<crate::state_db::DecisionRecord> {
            let path = match side {
                crate::root_identity::RootSide::Local => Some(self.watch_root.as_path()),
                crate::root_identity::RootSide::Cloud => None,
            };
            self.runtime
                .state_db()
                .open_decision(kind, path)
                .expect("query")
        }

        fn new_with_download_switch() -> (Self, Arc<std::sync::atomic::AtomicBool>) {
            let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let handle = flag.clone();
            let fixture =
                Self::new_with_provider(vapor_shared::SyncMode::TwoWay, move |provider| {
                    Box::new(SwitchedProvider {
                        inner: provider,
                        signed_out: Arc::default(),
                        downloads_fail: flag,
                        device_full: Arc::default(),
                        cloud_full: Arc::default(),
                        offline: Arc::default(),
                        listings_held: Arc::default(),
                        root_calls: Arc::default(),
                        owed_copies: Arc::default(),
                    })
                });
            (fixture, handle)
        }

        fn new_with_provider(
            sync_mode: vapor_shared::SyncMode,
            wrap: impl FnOnce(vapor_providers::FilesystemProvider) -> Box<dyn Provider>,
        ) -> Self {
            let temp = TempDir::new().expect("temp dir");
            let watch_root = temp.path().join("watch");
            let cloud_root = temp.path().join("cloud");
            std::fs::create_dir_all(&watch_root).expect("watch root");
            std::fs::create_dir_all(&cloud_root).expect("cloud root");
            let cloud_root =
                vapor_shared::paths::canonicalize(&cloud_root).expect("canonical cloud root");
            let database_path = temp.path().join("state/vapor.sqlite");
            let state_db = DurableStateDb::open(&database_path).expect("open durable state db");
            let clock = Arc::new(crate::clock::ManualClock::at_now());
            let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
                Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
            let (provider, feed) =
                vapor_providers::FilesystemProvider::with_manual_feed(&cloud_root, caps)
                    .expect("manual-feed provider");
            let sync_scope = SyncScope {
                local_root: Some(watch_root.clone()),
                cloud_root: cloud_root.to_string_lossy().into_owned(),
                sync_mode,
            };
            let runtime = DaemonRuntime::build(
                sync_scope,
                EventPathFilterOptions::default(),
                state_db,
                wrap(provider),
                Arc::new(StaticMetricsSampler::default()),
                clock.clone(),
                false,
            )
            .expect("runtime");
            let watch_root = runtime
                .sync_scope()
                .local_root
                .clone()
                .expect("normalized watch root");
            Self {
                _temp: temp,
                watch_root,
                cloud_root,
                runtime,
                feed,
                clock,
                now_ms: 0,
                watched_tree: None,
            }
        }

        /// The same profile after a stop of the daemon: a runtime
        /// built again on the state database, with a provider that
        /// holds nothing of the run before, and the scan of a start in
        /// its queue.
        fn restarted(
            self,
            wrap: impl FnOnce(vapor_providers::FilesystemProvider) -> Box<dyn Provider>,
        ) -> Self {
            let Self {
                _temp: temp,
                watch_root,
                cloud_root,
                runtime,
                clock,
                now_ms,
                ..
            } = self;
            let sync_mode = runtime.sync_scope().sync_mode;
            drop(runtime);
            let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
                Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
            let (provider, feed) =
                vapor_providers::FilesystemProvider::with_manual_feed(&cloud_root, caps)
                    .expect("manual-feed provider");
            let mut runtime = DaemonRuntime::build(
                SyncScope {
                    local_root: Some(watch_root.clone()),
                    cloud_root: cloud_root.to_string_lossy().into_owned(),
                    sync_mode,
                },
                EventPathFilterOptions::default(),
                DurableStateDb::open(temp.path().join("state/vapor.sqlite")).expect("open"),
                wrap(provider),
                Arc::new(StaticMetricsSampler::default()),
                clock.clone(),
                false,
            )
            .expect("runtime");
            runtime
                .schedule_startup_reconcile(timestamp_ms(now_ms))
                .expect("the scan of a start");
            Self {
                _temp: temp,
                watch_root,
                cloud_root,
                runtime,
                feed,
                clock,
                now_ms,
                watched_tree: None,
            }
        }

        /// The same profile started again as the daemon starts it: the
        /// first looks at both roots run at the first tick.
        fn restarted_in_the_daemon(
            self,
            wrap: impl FnOnce(vapor_providers::FilesystemProvider) -> Box<dyn Provider>,
        ) -> Self {
            let Self {
                _temp: temp,
                watch_root,
                cloud_root,
                runtime,
                clock,
                now_ms,
                ..
            } = self;
            let sync_mode = runtime.sync_scope().sync_mode;
            drop(runtime);
            let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
                Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
            let (provider, feed) =
                vapor_providers::FilesystemProvider::with_manual_feed(&cloud_root, caps)
                    .expect("manual-feed provider");
            let runtime = DaemonRuntime::build_with_app(
                SyncScope {
                    local_root: Some(watch_root.clone()),
                    cloud_root: cloud_root.to_string_lossy().into_owned(),
                    sync_mode,
                },
                EventPathFilterOptions::default(),
                DurableStateDb::open(temp.path().join("state/vapor.sqlite")).expect("open"),
                DaemonApp::new_with_clock(wrap(provider), clock.clone()),
                Arc::new(StaticMetricsSampler::default()),
                clock.clone(),
                Startup::DaemonProfile,
            )
            .expect("runtime");
            Self {
                _temp: temp,
                watch_root,
                cloud_root,
                runtime,
                feed,
                clock,
                now_ms,
                watched_tree: None,
            }
        }

        /// A local change, recorded the way the watcher reports it.
        fn write_local(&mut self, name: &str, content: &[u8]) -> PathBuf {
            let path = self.watch_root.join(name);
            std::fs::write(&path, content).expect("write");
            self.record_local_event(&path, FsEventKind::Created, self.now_ms);
            path
        }

        /// A local deletion, recorded the way the watcher reports it.
        fn remove_local(&mut self, name: &str) {
            let path = self.watch_root.join(name);
            std::fs::remove_file(&path).expect("remove");
            self.record_local_event(&path, FsEventKind::Removed, self.now_ms);
        }

        /// No periodic check of the roots is due for its whole interval
        /// from now: a look at a root in that time is one that a guard
        /// asked for.
        fn root_check_just_ran(&mut self) {
            self.runtime.last_root_check_inst = Some(self.runtime.clock.now());
        }

        /// One tick, advancing both clocks by `advance_ms`.
        fn tick(&mut self, advance_ms: u64) -> RuntimeTickReport {
            // What changed since the last tick was seen back then.
            self.deliver_local_tree_changes();
            self.clock.advance(Duration::from_millis(advance_ms));
            self.now_ms += advance_ms;
            let report = self
                .runtime
                .tick_with_inputs(timestamp_ms(self.now_ms), ThrottleInputs::default())
                .expect("runtime tick");
            self.deliver_local_tree_changes();
            report
        }

        /// Ticks until the durable queue drains and the executor goes
        /// quiet (or the budget runs out). Remote polls gate on a 5s
        /// idle cadence, so ticks advance well past it.
        fn converge(&mut self, max_ticks: usize) -> usize {
            let mut completed = 0;
            for _ in 0..max_ticks {
                let report = self.tick(6_000);
                completed += report.completed_intents;
                let quiet = report.staged_executor.active_total == 0
                    && self.runtime.state_db().queue_depth().expect("depth") == 0;
                if quiet {
                    break;
                }
            }
            completed
        }

        fn record_local_event(&self, path: &std::path::Path, kind: FsEventKind, at_ms: u64) {
            let recorder = self.runtime.recorder.as_ref().expect("recorder");
            FsEventRecording::record_event(
                recorder.as_ref(),
                FsEventRecord {
                    path: path.to_path_buf(),
                    kind,
                    observed_at: timestamp_ms(at_ms),
                },
            );
        }
    }

    /// A download whose first write finds no room on this device. The
    /// session of the provider made the payload file; it goes with the
    /// session.
    struct NoRoomOnFirstWrite(Box<dyn vapor_providers::TransferSession>);

    impl vapor_providers::TransferSession for NoRoomOnFirstWrite {
        fn step(
            &mut self,
            _max_bytes: u64,
        ) -> Result<vapor_providers::TransferStep, vapor_providers::ProviderError> {
            Err(vapor_providers::ProviderError::device_full(
                "this device has no room to write the download payload",
            ))
        }

        fn abort(&mut self) {
            self.0.abort();
        }
    }

    /// A volume of `capacity` bytes that holds the trees of a fixture
    /// (its local tree, a trash) and `others` bytes of other programs.
    /// What a download writes in a tree takes its room, as on a real
    /// disk.
    struct FixtureVolume {
        trees: Vec<PathBuf>,
        capacity: std::sync::atomic::AtomicU64,
        others: std::sync::atomic::AtomicU64,
    }

    impl vapor_platform::VolumeSpace for FixtureVolume {
        fn reading(
            &self,
            _path: &std::path::Path,
        ) -> std::io::Result<vapor_platform::VolumeSpaceReading> {
            let tree: u64 = self
                .trees
                .iter()
                .flat_map(|tree| local_tree_state(tree).into_values())
                .filter(|(is_dir, _, _)| !is_dir)
                .map(|(_, size, _)| size)
                .sum();
            let capacity = self.capacity.load(std::sync::atomic::Ordering::SeqCst);
            let used = tree + self.others.load(std::sync::atomic::Ordering::SeqCst);
            Ok(vapor_platform::VolumeSpaceReading {
                available_bytes: capacity.saturating_sub(used),
                capacity_bytes: capacity,
            })
        }
    }

    /// The download payloads under `root` that did not land.
    fn staged_payloads(root: &std::path::Path) -> Vec<PathBuf> {
        local_tree_state(root)
            .into_keys()
            .filter(|path| {
                path.file_name().is_some_and(|name| {
                    name.to_string_lossy()
                        .starts_with(constants::provider::TEMP_FILE_PREFIX)
                })
            })
            .collect()
    }

    /// The filesystem provider behind switches that a test sets. While signed out
    /// every call fails the way an expired or revoked token does.
    /// While downloads fail, each download start fails the way a
    /// dropped connection does.
    struct SwitchedProvider {
        inner: vapor_providers::FilesystemProvider,
        signed_out: Arc<std::sync::atomic::AtomicBool>,
        downloads_fail: Arc<std::sync::atomic::AtomicBool>,
        /// While set, the first write of each download finds no room on
        /// this device: a volume that another program filled after the
        /// download started.
        device_full: Arc<std::sync::atomic::AtomicBool>,
        /// While set, each upload is refused the way a full cloud does.
        cloud_full: Arc<std::sync::atomic::AtomicBool>,
        /// While set, a call that got past the sign-in fails the way a
        /// cloud with no route to it does.
        offline: Arc<std::sync::atomic::AtomicBool>,
        /// While held, a listing does not answer: a cloud that is slow.
        listings_held: Arc<ListingHold>,
        /// The calls about the cloud root, as a test sees and holds them.
        root_calls: Arc<RootCalls>,
        /// The copies that the provider owes after a write. Each finds
        /// the cloud full while `cloud_full` is set, and is owed again.
        owed_copies: Arc<std::sync::atomic::AtomicUsize>,
    }

    /// A copy that [`SwitchedProvider`] owes, as the copy of a replaced
    /// version is on Google Drive.
    struct OwedCopy {
        owed: Arc<std::sync::atomic::AtomicUsize>,
        cloud_full: Arc<std::sync::atomic::AtomicBool>,
    }

    impl vapor_providers::TransferSession for OwedCopy {
        fn step(
            &mut self,
            _max_bytes: u64,
        ) -> Result<vapor_providers::TransferStep, vapor_providers::ProviderError> {
            if self.cloud_full.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(vapor_providers::ProviderError::storage_full(
                    "the cloud storage is full; free space, then uploads resume",
                ));
            }
            self.owed.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            Ok(vapor_providers::TransferStep::Completed(
                vapor_providers::TransferOutcome {
                    bytes_total: 1,
                    content_hash: String::new(),
                    remote_modified_at: None,
                    remote_id: None,
                },
            ))
        }
        fn step_bytes(&self) -> u64 {
            1
        }
        fn remaining_bytes(&self) -> Option<u64> {
            Some(1)
        }
        fn abort(&mut self) {}
    }

    /// What a test sees of the calls about the cloud root, and the hold
    /// that keeps them from answering: a cloud that answers late.
    #[derive(Default)]
    struct RootCalls {
        /// How many more calls may answer; `None`, every one.
        permits: Mutex<Option<usize>>,
        granted: Condvar,
        /// The thread that ticks. A call on it never waits, and counts:
        /// the tick would wait on the provider.
        tick_thread: Mutex<Option<std::thread::ThreadId>>,
        on_the_tick_thread: std::sync::atomic::AtomicUsize,
        ensures: std::sync::atomic::AtomicUsize,
        takes: std::sync::atomic::AtomicUsize,
        root_listings: std::sync::atomic::AtomicUsize,
        /// A folder to remove once, right after a read of the identity
        /// of the root, once this many other reads went by: a user who
        /// deletes it at that moment.
        remove_after_a_read: Mutex<Option<(usize, PathBuf)>>,
        /// How many adoptions of a root fail next, the way a request
        /// with no answer does.
        adopt_fails: std::sync::atomic::AtomicUsize,
        /// While set, each call about the root fails with this message,
        /// the way a provider does whose secret store cannot be asked
        /// (a locked keychain). The store is asked before the cloud, so
        /// this comes before a refused sign-in.
        store_away: Mutex<Option<String>>,
    }

    impl RootCalls {
        fn hold(&self) {
            *self.permits.lock().expect("permits") = Some(0);
        }

        fn grant(&self, calls: usize) {
            let mut permits = self.permits.lock().expect("permits");
            *permits = Some(permits.unwrap_or(0) + calls);
            self.granted.notify_all();
        }

        fn release(&self) {
            *self.permits.lock().expect("permits") = None;
            self.granted.notify_all();
        }

        fn ticks_on_this_thread(&self) {
            *self.tick_thread.lock().expect("thread") = Some(std::thread::current().id());
        }

        fn enter(&self) {
            if *self.tick_thread.lock().expect("thread") == Some(std::thread::current().id()) {
                self.on_the_tick_thread
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return;
            }
            let mut permits = self.permits.lock().expect("permits");
            while *permits == Some(0) {
                permits = self.granted.wait(permits).expect("permits");
            }
            if let Some(left) = permits.as_mut() {
                *left -= 1;
            }
        }

        fn count(counter: &std::sync::atomic::AtomicUsize) -> usize {
            counter.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn store_answers(&self) -> Result<(), vapor_providers::ProviderError> {
            match self.store_away.lock().expect("store").clone() {
                Some(message) => Err(vapor_providers::ProviderError::new(
                    vapor_shared::ProviderErrorKind::StoreUnavailable,
                    message,
                )),
                None => Ok(()),
            }
        }
    }

    #[derive(Default)]
    struct ListingHold {
        held: Mutex<bool>,
        released: Condvar,
    }

    impl ListingHold {
        fn set(&self, held: bool) {
            *self.held.lock().expect("hold") = held;
            self.released.notify_all();
        }

        fn wait(&self) {
            let mut held = self.held.lock().expect("hold");
            while *held {
                held = self.released.wait(held).expect("hold");
            }
        }
    }

    impl SwitchedProvider {
        fn gate(&self) -> Result<(), vapor_providers::ProviderError> {
            if self.signed_out.load(std::sync::atomic::Ordering::SeqCst) {
                Err(vapor_providers::ProviderError::authentication(
                    "authorization is no longer valid (invalid_grant)",
                ))
            } else if self.offline.load(std::sync::atomic::Ordering::SeqCst) {
                Err(vapor_providers::ProviderError::transient(
                    "the cloud is unreachable",
                ))
            } else {
                Ok(())
            }
        }
    }

    impl Provider for SwitchedProvider {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn take_owed_transfer(
            self: Arc<Self>,
        ) -> Option<Box<dyn vapor_providers::TransferSession>> {
            if self.owed_copies.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                return None;
            }
            Some(Box::new(OwedCopy {
                owed: self.owed_copies.clone(),
                cloud_full: self.cloud_full.clone(),
            }))
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn content_hash_algorithm(&self) -> vapor_providers::HashAlgorithm {
            self.inner.content_hash_algorithm()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), vapor_providers::ProviderError> {
            self.root_calls.store_answers()?;
            self.gate()?;
            self.root_calls.enter();
            self.root_calls
                .ensures
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.root_calls.store_answers()?;
            self.gate()?;
            self.root_calls.enter();
            self.root_calls
                .takes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.take_cloud_root(dir, identity)
        }
        fn root_identity(
            &self,
            dir: &str,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.root_calls.store_answers()?;
            self.gate()?;
            self.root_calls.enter();
            let identity = self.inner.root_identity(dir);
            let mut removal = self.root_calls.remove_after_a_read.lock().expect("removal");
            match removal.take() {
                Some((0, folder)) => {
                    std::fs::remove_dir_all(folder).expect("the user removes the folder")
                }
                Some((reads, folder)) => *removal = Some((reads - 1, folder)),
                None => {}
            }
            identity
        }
        fn adopt_root(
            &self,
            dir: &str,
            device_id: &str,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.root_calls.store_answers()?;
            self.gate()?;
            self.root_calls.enter();
            if self
                .root_calls
                .adopt_fails
                .try_update(
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                    |left| left.checked_sub(1),
                )
                .is_ok()
            {
                return Err(vapor_providers::ProviderError::transient(
                    "the request got no answer",
                ));
            }
            self.inner.adopt_root(dir, device_id)
        }
        fn enumerate(
            &self,
            directory: &vapor_providers::RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.gate()?;
            if directory.as_str() == vapor_providers::RemotePath::root().as_str() {
                self.root_calls
                    .root_listings
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            self.listings_held.wait();
            self.inner.enumerate(directory)
        }
        fn stat(
            &self,
            path: &vapor_providers::RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.gate()?;
            self.inner.stat(path)
        }
        fn content_hash(
            &self,
            path: &vapor_providers::RemotePath,
        ) -> Result<String, vapor_providers::ProviderError> {
            self.gate()?;
            self.inner.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.gate()?;
            if self.cloud_full.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(vapor_providers::ProviderError::storage_full(
                    "the cloud storage is full; free space, then uploads resume",
                ));
            }
            self.inner.begin_upload(request)
        }
        fn begin_download(
            &self,
            request: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.gate()?;
            if self
                .downloads_fail
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(vapor_providers::ProviderError::transient(
                    "the connection dropped",
                ));
            }
            let session = self.inner.begin_download(request)?;
            if self.device_full.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(Box::new(NoRoomOnFirstWrite(session)));
            }
            Ok(session)
        }
        fn delete(
            &self,
            path: &vapor_providers::RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, vapor_providers::ProviderError> {
            self.gate()?;
            self.inner.delete(path, op_id, seen)
        }
        fn move_object(
            &self,
            from: &vapor_providers::RemotePath,
            to: &vapor_providers::RemotePath,
            op_id: &str,
        ) -> Result<(), vapor_providers::ProviderError> {
            self.gate()?;
            self.inner.move_object(from, to, op_id)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            self.gate()?;
            self.inner.poll_changes(cursor, max)
        }
    }

    /// What a test sees of an [`OwingUploads`] provider: what it has
    /// to tell the engine, and what the engine handed back to it.
    #[derive(Clone, Default)]
    struct OwedWork {
        changes: Arc<Mutex<Vec<vapor_providers::FollowUpChange>>>,
        resumed: Arc<Mutex<Vec<String>>>,
        told: Arc<Mutex<Vec<ToldWrite>>>,
        poll_gate: Arc<CallGate>,
        /// In each deletion that compares what it takes out, after the
        /// deletion reported its record.
        delete_gate: Arc<CallGate>,
    }

    /// A gate in a call of an [`OwingUploads`] provider: a test holds
    /// the call open on its thread, and lets it go.
    #[derive(Default)]
    struct CallGate {
        held: Mutex<bool>,
        opened: std::sync::Condvar,
        passes: Mutex<usize>,
        passed: std::sync::Condvar,
    }

    impl CallGate {
        fn hold(&self) {
            *self.held.lock().expect("lock") = true;
        }

        fn release(&self) {
            *self.held.lock().expect("lock") = false;
            self.opened.notify_all();
        }

        fn pass(&self) {
            *self.passes.lock().expect("lock") += 1;
            self.passed.notify_all();
            let mut held = self.held.lock().expect("lock");
            while *held {
                held = self.opened.wait(held).expect("lock");
            }
        }

        fn passes(&self) -> usize {
            *self.passes.lock().expect("lock")
        }

        /// Waits until a call reached the gate, `timeout` at most.
        fn reached(&self, timeout: Duration) -> bool {
            let passes = self.passes.lock().expect("lock");
            let (passes, _) = self
                .passed
                .wait_timeout_while(passes, timeout, |passes| *passes == 0)
                .expect("lock");
            *passes > 0
        }
    }

    /// A write with no recorded outcome that the engine told of: its
    /// record, and the time after which it left.
    type ToldWrite = (String, Option<SystemTime>);

    impl OwedWork {
        fn report(&self, change: vapor_providers::FollowUpChange) {
            self.changes.lock().expect("lock").push(change);
        }

        fn resumed(&self) -> Vec<String> {
            self.resumed.lock().expect("lock").clone()
        }

        fn told(&self) -> Vec<ToldWrite> {
            self.told.lock().expect("lock").clone()
        }
    }

    /// The filesystem provider, owing one piece of work for each
    /// upload that lands, the way Google Drive owes a check after a
    /// guarded overwrite.
    struct OwingUploads {
        inner: vapor_providers::FilesystemProvider,
        owed: OwedWork,
    }

    struct OwingUpload {
        inner: Box<dyn vapor_providers::TransferSession>,
        record: String,
        owed: OwedWork,
    }

    impl vapor_providers::TransferSession for OwingUpload {
        fn step(
            &mut self,
            max_bytes: u64,
        ) -> Result<vapor_providers::TransferStep, vapor_providers::ProviderError> {
            let step = self.inner.step(max_bytes)?;
            // In the list before the step that ends the transfer
            // returns, as the contract asks.
            if matches!(step, vapor_providers::TransferStep::Completed(_)) {
                self.owed.report(vapor_providers::FollowUpChange::Started(
                    self.record.clone(),
                ));
            }
            Ok(step)
        }
        fn step_bytes(&self) -> u64 {
            self.inner.step_bytes()
        }
        fn remaining_bytes(&self) -> Option<u64> {
            self.inner.remaining_bytes()
        }
        fn abort(&mut self) {
            self.inner.abort();
        }
    }

    impl Provider for OwingUploads {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn content_hash_algorithm(&self) -> vapor_providers::HashAlgorithm {
            self.inner.content_hash_algorithm()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), vapor_providers::ProviderError> {
            self.inner.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.take_cloud_root(dir, identity)
        }
        fn root_identity(
            &self,
            dir: &str,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.root_identity(dir)
        }
        fn adopt_root(
            &self,
            dir: &str,
            device_id: &str,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.adopt_root(dir, device_id)
        }
        fn enumerate(
            &self,
            directory: &vapor_providers::RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.inner.enumerate(directory)
        }
        fn stat(
            &self,
            path: &vapor_providers::RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.inner.stat(path)
        }
        fn content_hash(
            &self,
            path: &vapor_providers::RemotePath,
        ) -> Result<String, vapor_providers::ProviderError> {
            self.inner.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            let record = format!("check {}", request.remote_path);
            Ok(Box::new(OwingUpload {
                inner: self.inner.begin_upload(request)?,
                record,
                owed: self.owed.clone(),
            }))
        }
        fn begin_download(
            &self,
            request: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.inner.begin_download(request)
        }
        fn delete(
            &self,
            path: &vapor_providers::RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, vapor_providers::ProviderError> {
            if seen.is_none() {
                return self.inner.delete(path, op_id, seen);
            }
            // A provider that compares what it takes out owes that
            // comparison from before it takes anything out.
            let record = format!("compare the deletion of {path}");
            self.owed
                .report(vapor_providers::FollowUpChange::Started(record.clone()));
            self.owed.delete_gate.pass();
            let outcome = self.inner.delete(path, op_id, seen)?;
            self.owed
                .report(vapor_providers::FollowUpChange::Finished(record));
            Ok(outcome)
        }
        fn move_object(
            &self,
            from: &vapor_providers::RemotePath,
            to: &vapor_providers::RemotePath,
            op_id: &str,
        ) -> Result<(), vapor_providers::ProviderError> {
            self.inner.move_object(from, to, op_id)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            self.owed.poll_gate.pass();
            self.inner.poll_changes(cursor, max)
        }
        fn take_follow_up_changes(&self) -> Vec<vapor_providers::FollowUpChange> {
            std::mem::take(&mut self.owed.changes.lock().expect("lock"))
        }
        fn resume_follow_ups(&self, records: Vec<String>) -> Vec<String> {
            *self.owed.resumed.lock().expect("lock") = records;
            Vec::new()
        }
        fn note_unrecorded_write(
            &self,
            path: &vapor_providers::RemotePath,
            base_hash: &str,
            content_hash: &str,
            op_id: &str,
            sent_after: Option<SystemTime>,
        ) {
            let record = unrecorded_write_record(path.as_str(), base_hash, content_hash, op_id);
            self.owed
                .told
                .lock()
                .expect("lock")
                .push((record.clone(), sent_after));
            self.owed
                .report(vapor_providers::FollowUpChange::Started(record));
        }
    }

    /// The record that [`OwingUploads`] owes for a write with no
    /// recorded outcome.
    fn unrecorded_write_record(
        path: &str,
        base_hash: &str,
        content_hash: &str,
        op_id: &str,
    ) -> String {
        format!("check {path} for {content_hash} over {base_hash}, tagged {op_id}")
    }

    /// A fixture whose provider owes work for each upload that lands.
    fn fixture_with_owing_uploads() -> (BidirectionalFixture, OwedWork) {
        let owed = OwedWork::default();
        let handle = owed.clone();
        let fixture =
            BidirectionalFixture::new_with_provider(vapor_shared::SyncMode::TwoWay, |provider| {
                Box::new(OwingUploads {
                    inner: provider,
                    owed,
                })
            });
        (fixture, handle)
    }

    /// The follow-up records in the state database of `runtime`.
    fn stored_follow_ups(runtime: &DaemonRuntime) -> Vec<String> {
        runtime
            .state_db()
            .states_with_prefix(constants::provider::FOLLOW_UP_STATE_KEY_PREFIX)
            .expect("stored follow-ups")
            .into_iter()
            .map(|entry| entry.value)
            .collect()
    }

    #[test]
    fn the_work_a_provider_owes_for_an_upload_is_stored_in_the_tick_of_its_index_row() {
        let (mut fixture, owed) = fixture_with_owing_uploads();
        fixture.tick(6_000);
        let file = fixture.watch_root.join("doc.txt");
        std::fs::write(&file, b"an edit").expect("seed");
        fixture.record_local_event(&file, FsEventKind::Created, fixture.now_ms);

        // At the end of each tick the database holds the index row of
        // the upload and the record of its work, or neither: a daemon
        // that stops between two ticks never has the row alone.
        let mut landed = false;
        for _ in 0..12 {
            fixture.tick(6_000);
            let indexed = fixture
                .runtime
                .state_db()
                .sync_index(&file)
                .expect("index")
                .is_some();
            let stored = stored_follow_ups(&fixture.runtime);
            assert_eq!(
                stored.len(),
                usize::from(indexed),
                "index row: {indexed}, records: {stored:?}"
            );
            if indexed {
                assert_eq!(stored, ["check doc.txt"]);
                landed = true;
                break;
            }
        }
        assert!(landed, "the upload lands");
        assert!(fixture.cloud_root.join("doc.txt").is_file());

        // The record stays while its work waits, and goes when the
        // provider reports the end.
        fixture.tick(6_000);
        assert_eq!(stored_follow_ups(&fixture.runtime), ["check doc.txt"]);
        owed.report(vapor_providers::FollowUpChange::Finished(
            "check doc.txt".to_string(),
        ));
        fixture.tick(6_000);
        assert!(stored_follow_ups(&fixture.runtime).is_empty());
    }

    #[test]
    fn the_work_for_a_write_with_no_recorded_outcome_is_stored_in_the_tick_of_its_index_row() {
        let (mut fixture, owed) = fixture_with_owing_uploads();
        fixture.tick(6_000);
        let file = fixture.watch_root.join("doc.txt");
        std::fs::write(&file, b"base").expect("seed");
        fixture.record_local_event(&file, FsEventKind::Created, fixture.now_ms);
        assert!(fixture.converge(12) >= 1, "the base is synced");
        owed.report(vapor_providers::FollowUpChange::Finished(
            "check doc.txt".to_string(),
        ));
        fixture.tick(6_000);
        assert!(stored_follow_ups(&fixture.runtime).is_empty());
        let indexed = |fixture: &BidirectionalFixture| {
            fixture
                .runtime
                .state_db()
                .sync_index(&file)
                .expect("index")
                .expect("an index row")
                .content_hash
        };
        let base = indexed(&fixture);

        // An edit went up and landed, and the daemon stopped before it
        // stored the outcome: both sides hold the edit, the object has
        // the tag of that upload, the index holds the base and the tag
        // of the upload before, and the upload runs again.
        let lost_op_id = format!(
            "{}77-a0-t1",
            crate::executor::own_op_id_prefix(
                &fixture.runtime.device_id,
                &fixture.runtime.profile_id
            )
        );
        std::fs::write(&file, b"our edit").expect("edit");
        let object = fixture.cloud_root.join("doc.txt");
        std::fs::write(&object, b"our edit").expect("the write");
        OpIdTagStore::new(Arc::new(NativeFilesystemCapabilities::for_current_host()))
            .write_op_id(&object, &lost_op_id)
            .expect("the tag of the write");
        fixture.record_local_event(&file, FsEventKind::Modified, fixture.now_ms);

        // At the end of each tick the database holds the index row of
        // the edit and the record of the work, or neither: a daemon
        // that stops between two ticks never has the row alone.
        let mut converged = false;
        for _ in 0..12 {
            fixture.tick(6_000);
            let now = indexed(&fixture);
            let stored = stored_follow_ups(&fixture.runtime);
            if now == base {
                assert!(stored.is_empty(), "{stored:?}");
                continue;
            }
            assert_eq!(
                stored,
                [unrecorded_write_record("doc.txt", &base, &now, &lost_op_id)]
            );
            converged = true;
            break;
        }
        assert!(converged, "the upload finds its content in the cloud");
    }

    #[test]
    fn a_tick_that_the_database_does_not_save_keeps_neither_the_index_row_nor_the_record() {
        // A fixture with one new file, and the event for it recorded.
        let seeded = || {
            let (mut fixture, owed) = fixture_with_owing_uploads();
            fixture.tick(6_000);
            let file = fixture.watch_root.join("doc.txt");
            std::fs::write(&file, b"an edit").expect("seed");
            fixture.record_local_event(&file, FsEventKind::Created, fixture.now_ms);
            (fixture, owed, file)
        };
        // The commit of the next tick fails, as on a full drive. The
        // batch of that tick is the one that is open here.
        let tick_not_saved = |fixture: &mut BidirectionalFixture| {
            fixture
                .runtime
                .state_db_mut()
                .begin_batch()
                .expect("the batch of the tick");
            fixture
                .runtime
                .state_db_mut()
                .fail_the_commit_of_the_open_batch();
            fixture.clock.advance(Duration::from_millis(250));
            fixture.now_ms += 250;
            let outcome = fixture
                .runtime
                .tick_with_inputs(timestamp_ms(fixture.now_ms), ThrottleInputs::default());
            assert!(matches!(outcome, Err(DaemonRuntimeError::TickNotSaved(_))));
        };
        // The clock is in the hands of the test, so the upload lands
        // in the same tick of every run. This run counts to it.
        let (mut counted, _owed, _file) = seeded();
        let mut ticks_to_the_upload = 0;
        while !counted.cloud_root.join("doc.txt").exists() {
            counted.tick(250);
            ticks_to_the_upload += 1;
            assert!(ticks_to_the_upload < 100, "the upload lands");
        }

        // The tick that sends the upload is not saved, and the record
        // of the upload with it: the upload does not leave.
        let (mut fixture, _owed, file) = seeded();
        for _ in 1..ticks_to_the_upload {
            fixture.tick(250);
        }
        tick_not_saved(&mut fixture);
        assert!(!fixture.cloud_root.join("doc.txt").exists());
        assert!(
            fixture
                .runtime
                .state_db()
                .sync_index(&file)
                .expect("index")
                .is_none()
        );

        // The upload landed, and the tick that harvests it is not
        // saved. The provider reported its work. The index row and the
        // record were one write, and it is gone as one: the next start
        // plans the upload again.
        let (mut fixture, owed, file) = seeded();
        for _ in 0..ticks_to_the_upload {
            fixture.tick(250);
        }
        assert!(fixture.cloud_root.join("doc.txt").is_file());
        tick_not_saved(&mut fixture);
        assert!(owed.changes.lock().expect("lock").is_empty());
        assert!(
            fixture
                .runtime
                .state_db()
                .sync_index(&file)
                .expect("index")
                .is_none()
        );
        assert!(stored_follow_ups(&fixture.runtime).is_empty());
    }

    #[test]
    fn the_stored_work_goes_back_to_the_provider_of_the_next_start_until_it_ends() {
        let (mut fixture, owed) = fixture_with_owing_uploads();
        fixture.tick(6_000);
        let file = fixture.watch_root.join("doc.txt");
        std::fs::write(&file, b"an edit").expect("seed");
        fixture.record_local_event(&file, FsEventKind::Created, fixture.now_ms);
        assert!(fixture.converge(12) >= 1, "the upload lands");
        assert_eq!(stored_follow_ups(&fixture.runtime), ["check doc.txt"]);
        assert!(owed.resumed().is_empty(), "nothing was stored at the start");

        // The provider reports one more piece after the last tick (an
        // upload whose answer came as the daemon stops). A clean stop
        // stores it.
        owed.report(vapor_providers::FollowUpChange::Started(
            "check late.txt".to_string(),
        ));
        fixture
            .runtime
            .flush_for_shutdown(timestamp_ms(fixture.now_ms + 20))
            .expect("shutdown flush");

        // The daemon stops. The next one is built on the same
        // database, with a provider that has nothing in memory.
        let BidirectionalFixture {
            _temp: temp,
            watch_root,
            cloud_root,
            runtime,
            clock,
            now_ms,
            ..
        } = fixture;
        drop(runtime);
        let next = OwedWork::default();
        let build = |owed: OwedWork| {
            let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
                Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
            let (provider, _feed) =
                vapor_providers::FilesystemProvider::with_manual_feed(&cloud_root, caps)
                    .expect("manual-feed provider");
            DaemonRuntime::build(
                SyncScope {
                    local_root: Some(watch_root.clone()),
                    cloud_root: cloud_root.to_string_lossy().into_owned(),
                    sync_mode: vapor_shared::SyncMode::TwoWay,
                },
                EventPathFilterOptions::default(),
                DurableStateDb::open(temp.path().join("state/vapor.sqlite")).expect("reopen"),
                Box::new(OwingUploads {
                    inner: provider,
                    owed,
                }),
                Arc::new(StaticMetricsSampler::default()),
                clock.clone(),
                false,
            )
            .expect("the next runtime")
        };
        let mut runtime = build(next.clone());
        assert_eq!(
            next.resumed(),
            ["check doc.txt", "check late.txt"],
            "oldest first"
        );
        assert_eq!(
            stored_follow_ups(&runtime),
            ["check doc.txt", "check late.txt"],
            "a record stays until its work ends"
        );

        // The work of one record ends in this run.
        next.report(vapor_providers::FollowUpChange::Finished(
            "check doc.txt".to_string(),
        ));
        runtime
            .tick_with_inputs(timestamp_ms(now_ms + 6_000), ThrottleInputs::default())
            .expect("tick");
        assert_eq!(stored_follow_ups(&runtime), ["check late.txt"]);

        // One more stop: the record that is left goes to the next
        // provider, and the one that ended does not.
        drop(runtime);
        let last = OwedWork::default();
        let runtime = build(last.clone());
        assert_eq!(last.resumed(), ["check late.txt"]);
        drop(runtime);
    }

    /// Stops the daemon of `fixture` and builds the next one on the
    /// same database, with an [`OwingUploads`] provider that has
    /// nothing in memory. Returns the temporary directory that holds
    /// both trees, the next runtime, what its provider sees, and the
    /// time of the test.
    fn start_again(fixture: BidirectionalFixture) -> (TempDir, DaemonRuntime, OwedWork, u64) {
        let BidirectionalFixture {
            _temp: temp,
            watch_root,
            cloud_root,
            mut runtime,
            clock,
            now_ms,
            ..
        } = fixture;
        runtime
            .flush_for_shutdown(timestamp_ms(now_ms))
            .expect("shutdown flush");
        drop(runtime);
        let owed = OwedWork::default();
        let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
            Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
        let (provider, _feed) =
            vapor_providers::FilesystemProvider::with_manual_feed(&cloud_root, caps)
                .expect("manual-feed provider");
        let runtime = DaemonRuntime::build(
            SyncScope {
                local_root: Some(watch_root),
                cloud_root: cloud_root.to_string_lossy().into_owned(),
                sync_mode: vapor_shared::SyncMode::TwoWay,
            },
            EventPathFilterOptions::default(),
            DurableStateDb::open(temp.path().join("state/vapor.sqlite")).expect("reopen"),
            Box::new(OwingUploads {
                inner: provider,
                owed: owed.clone(),
            }),
            Arc::new(StaticMetricsSampler::default()),
            clock,
            false,
        )
        .expect("the next runtime");
        (temp, runtime, owed, now_ms)
    }

    /// A fixture with `doc.txt` synced as "base", and no work owed.
    /// Returns its index hash too.
    fn fixture_with_a_synced_base() -> (BidirectionalFixture, PathBuf, String) {
        let (mut fixture, owed) = fixture_with_owing_uploads();
        fixture.tick(6_000);
        let file = fixture.watch_root.join("doc.txt");
        std::fs::write(&file, b"base").expect("seed");
        fixture.record_local_event(&file, FsEventKind::Created, fixture.now_ms);
        assert!(fixture.converge(12) >= 1, "the base is synced");
        owed.report(vapor_providers::FollowUpChange::Finished(
            "check doc.txt".to_string(),
        ));
        fixture.tick(6_000);
        let base = fixture
            .runtime
            .state_db()
            .sync_index(&file)
            .expect("index")
            .expect("an index row")
            .content_hash;
        (fixture, file, base)
    }

    #[test]
    fn a_start_tells_the_provider_of_an_upload_whose_outcome_no_run_stored() {
        let (mut fixture, file, base) = fixture_with_a_synced_base();
        // An edit went up, and the daemon was killed before it stored
        // the outcome: the record of the upload is in the database.
        // Another device wrote over the object since, with no tag of
        // this device, so no look at the object finds the upload.
        let lost_op_id = format!(
            "{}77-a0-t1",
            crate::executor::own_op_id_prefix(
                &fixture.runtime.device_id,
                &fixture.runtime.profile_id
            )
        );
        let sent = vapor_providers::filesystem::hash_hex_of_bytes(b"our edit");
        let recorded_at = timestamp_ms(fixture.now_ms + 1);
        fixture
            .runtime
            .state_db_mut()
            .set_upload_record(&file, &[(lost_op_id.clone(), sent.clone())], recorded_at)
            .expect("the record of the upload");
        std::fs::write(&file, b"our edit").expect("the edit");
        std::fs::write(fixture.cloud_root.join("doc.txt"), b"their edit").expect("their write");

        let (_temp, mut runtime, owed, mut now_ms) = start_again(fixture);
        assert!(owed.told().is_empty(), "nothing is told before a tick");
        for _ in 0..6 {
            now_ms += 6_000;
            runtime
                .tick_with_inputs(timestamp_ms(now_ms), ThrottleInputs::default())
                .expect("tick");
        }
        assert_eq!(
            owed.told(),
            [(
                unrecorded_write_record("doc.txt", &base, &sent, &lost_op_id),
                Some(recorded_at)
            )],
            "one call for the record, with the content it sent, the base of the index, and its time"
        );
    }

    #[test]
    fn the_next_runtime_of_a_profile_polls_after_the_poll_of_the_last_one_ended() {
        let (mut fixture, owed) = fixture_with_owing_uploads();
        fixture.tick(6_000);
        let file = fixture.watch_root.join("doc.txt");
        std::fs::write(&file, b"an edit").expect("seed");
        fixture.record_local_event(&file, FsEventKind::Created, fixture.now_ms);
        assert!(fixture.converge(12) >= 1, "the upload lands");
        assert_eq!(stored_follow_ups(&fixture.runtime), ["check doc.txt"]);

        // The runtime ends while its poll is out on its thread: the
        // provider of that runtime can still do the stored work there,
        // and the provider of the next one holds that work too.
        let waker = Arc::new(TickWaker::default());
        fixture.runtime.enable_transfer_workers(Some(waker.clone()));
        owed.poll_gate.hold();
        let mut poll = None;
        for _ in 0..20 {
            fixture.tick(6_000);
            poll = fixture.runtime.take_polls_in_flight().pop();
            if poll.is_some() {
                break;
            }
        }
        let poll = poll.expect("a poll is out");
        let later = fixture.watch_root.join("later.txt");
        let cloud_root = fixture.cloud_root.clone();

        let (_temp, mut runtime, next, mut now_ms) = start_again(fixture);
        assert_eq!(next.resumed(), ["check doc.txt"]);
        runtime.poll_after(vec![poll]);
        std::fs::write(&later, b"written while the poll is out").expect("seed");
        FsEventRecording::record_event(
            runtime.recorder.as_ref().expect("recorder").as_ref(),
            FsEventRecord {
                path: later.clone(),
                kind: FsEventKind::Created,
                observed_at: timestamp_ms(now_ms),
            },
        );
        for _ in 0..12 {
            now_ms += 6_000;
            runtime
                .tick_with_inputs(timestamp_ms(now_ms), ThrottleInputs::default())
                .expect("tick");
        }
        assert_eq!(
            next.poll_gate.passes(),
            0,
            "no poll while the old one is out"
        );
        assert_eq!(
            std::fs::read(cloud_root.join("later.txt")).expect("the profile syncs meanwhile"),
            b"written while the poll is out"
        );
        // A runtime that ends in that time hands that poll on too.
        let polls = runtime.take_polls_in_flight();
        assert_eq!(polls.len(), 1, "the poll that this runtime waits for");
        runtime.poll_after(polls);

        // The poll ends: its thread wakes the tick when its answer is in.
        waker.wait_timeout(Duration::ZERO);
        owed.poll_gate.release();
        waker.wait_timeout(Duration::from_secs(30));
        now_ms += 6_000;
        runtime
            .tick_with_inputs(timestamp_ms(now_ms), ThrottleInputs::default())
            .expect("tick");
        assert_eq!(next.poll_gate.passes(), 1, "the poll of this runtime");
    }

    #[test]
    fn a_start_with_no_upload_record_tells_the_provider_of_no_write() {
        let (fixture, _file, _base) = fixture_with_a_synced_base();
        let (_temp, mut runtime, owed, mut now_ms) = start_again(fixture);
        for _ in 0..6 {
            now_ms += 6_000;
            runtime
                .tick_with_inputs(timestamp_ms(now_ms), ThrottleInputs::default())
                .expect("tick");
        }
        assert!(owed.told().is_empty(), "{:?}", owed.told());
    }

    #[test]
    fn a_stop_ends_at_its_deadline_and_stores_the_record_of_a_deletion_that_still_runs() {
        let (mut fixture, owed) = fixture_with_owing_uploads();
        fixture.tick(6_000);
        let file = fixture.watch_root.join("doc.txt");
        std::fs::write(&file, b"base").expect("seed");
        fixture.record_local_event(&file, FsEventKind::Created, fixture.now_ms);
        assert!(fixture.converge(12) >= 1, "the base is synced");

        // The deletion reports its record and hangs on its worker. Its
        // probe runs on a worker too, and a later tick dispatches it:
        // each tick waits for a worker to end before the next one.
        let waker = Arc::new(TickWaker::default());
        fixture.runtime.enable_transfer_workers(Some(waker.clone()));
        owed.delete_gate.hold();
        std::fs::remove_file(&file).expect("the local deletion");
        fixture.record_local_event(&file, FsEventKind::Removed, fixture.now_ms);
        for _ in 0..300 {
            fixture.tick(6_000);
            if owed.delete_gate.passes() > 0 {
                break;
            }
            waker.wait_timeout(Duration::from_millis(100));
        }
        assert!(
            owed.delete_gate.reached(Duration::from_secs(30)),
            "the deletion runs"
        );

        fixture
            .runtime
            .set_stop_wait_for_deletions(Duration::from_millis(50));
        let now = timestamp_ms(fixture.now_ms);
        let runtime = &mut fixture.runtime;
        let stopped = std::thread::scope(|scope| {
            let (ended, stop) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let _ = ended.send(runtime.flush_for_shutdown(now).is_ok());
            });
            let stopped = stop.recv_timeout(Duration::from_secs(30));
            owed.delete_gate.release();
            stopped
        });

        assert_eq!(stopped, Ok(true), "the stop ends while the deletion runs");
        assert_eq!(owed.delete_gate.passes(), 1);
        assert!(
            stored_follow_ups(&fixture.runtime)
                .contains(&"compare the deletion of doc.txt".to_string()),
            "{:?}",
            stored_follow_ups(&fixture.runtime)
        );
    }

    #[test]
    fn a_refused_sign_in_holds_the_queue_and_signing_in_again_resumes_it() {
        let (mut fixture, signed_out) = BidirectionalFixture::new_signing_out(false);
        fixture.tick(6_000);
        let kept = fixture.watch_root.join("kept.txt");
        std::fs::write(&kept, b"synced before the sign-in expired").expect("seed");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        assert!(fixture.converge(12) >= 1, "baseline upload");
        let cloud_kept = fixture.cloud_root.join("kept.txt");
        assert!(cloud_kept.is_file());

        // The token expires. A new file and a deletion arrive while the
        // provider refuses every call.
        signed_out.store(true, std::sync::atomic::Ordering::SeqCst);
        let fresh = fixture.watch_root.join("fresh.txt");
        std::fs::write(&fresh, b"written while signed out").expect("seed");
        fixture.record_local_event(&fresh, FsEventKind::Created, fixture.now_ms);
        std::fs::remove_file(&kept).expect("local delete");
        fixture.record_local_event(&kept, FsEventKind::Removed, fixture.now_ms);
        for _ in 0..8 {
            fixture.tick(6_000);
        }

        assert!(fixture.runtime.sign_in_required());
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0,
            "a refused sign-in never fails an intent"
        );
        assert!(
            fixture.runtime.state_db().queue_depth().expect("depth") >= 2,
            "both changes wait in the queue"
        );
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Error);
        assert!(
            snapshot
                .reason
                .contains("vapor auth login --profile default"),
            "the reason names the command that ends the hold: {}",
            snapshot.reason
        );
        assert!(!fixture.cloud_root.join("fresh.txt").exists());

        // The user signs in again. The next root check gets through,
        // the hold lifts, and both changes land: the deletion made
        // during the hold is not forgotten.
        signed_out.store(false, std::sync::atomic::Ordering::SeqCst);
        fixture.converge(24);
        assert!(!fixture.runtime.sign_in_required());
        assert_eq!(
            fixture.runtime.app().snapshot().run_state,
            RunState::Running
        );
        assert!(fixture.cloud_root.join("fresh.txt").is_file());
        assert!(!cloud_kept.exists(), "the held deletion propagated");
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0
        );
    }

    #[test]
    fn a_sign_in_given_while_the_cloud_is_away_stops_the_ask_for_one() {
        let offline = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let signed_out = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (offline_switch, signed_out_switch) = (offline.clone(), signed_out.clone());
        let mut fixture = BidirectionalFixture::new_with_provider(
            vapor_shared::SyncMode::TwoWay,
            move |provider| {
                Box::new(SwitchedProvider {
                    inner: provider,
                    signed_out: signed_out_switch,
                    downloads_fail: Arc::default(),
                    device_full: Arc::default(),
                    cloud_full: Arc::default(),
                    offline: offline_switch,
                    listings_held: Arc::default(),
                    root_calls: Arc::default(),
                    owed_copies: Arc::default(),
                })
            },
        );
        assert!(fixture.runtime.sign_in_required());

        // The user signs in on a device with no route to the cloud.
        offline.store(true, std::sync::atomic::Ordering::SeqCst);
        signed_out.store(false, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..6 {
            fixture.tick(6_000);
        }
        assert!(
            !fixture.runtime.sign_in_required(),
            "the sign-in is stored: nothing asks for it any more"
        );
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Error);
        assert!(
            snapshot
                .reason
                .contains("cannot be checked: the cloud is unreachable")
                && !snapshot.reason.contains("sign in"),
            "the reason is the cloud now: {}",
            snapshot.reason
        );

        // The cloud is back: sync runs.
        offline.store(false, std::sync::atomic::Ordering::SeqCst);
        let local = fixture.watch_root.join("draft.txt");
        std::fs::write(&local, b"written after the sign-in").expect("seed");
        fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
        fixture.converge(24);
        assert_eq!(
            fixture.runtime.app().snapshot().run_state,
            RunState::Running
        );
        assert!(fixture.cloud_root.join("draft.txt").is_file());
    }

    #[test]
    fn a_daemon_that_starts_signed_out_waits_for_the_sign_in() {
        let (mut fixture, signed_out) = BidirectionalFixture::new_signing_out(true);
        fixture.runtime.set_profile_id("work");
        assert!(fixture.runtime.sign_in_required());
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Error);
        assert!(
            snapshot.reason.contains("--profile work"),
            "the startup reason names the profile once it is known: {}",
            snapshot.reason
        );

        let local = fixture.watch_root.join("draft.txt");
        std::fs::write(&local, b"queued at startup").expect("seed");
        fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
        for _ in 0..4 {
            fixture.tick(6_000);
        }
        assert!(!fixture.cloud_root.join("draft.txt").exists());
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0
        );

        signed_out.store(false, std::sync::atomic::Ordering::SeqCst);
        fixture.converge(24);
        assert!(!fixture.runtime.sign_in_required());
        assert!(fixture.cloud_root.join("draft.txt").is_file());
    }

    /// A daemon that starts while its secret store cannot be asked (a
    /// locked keychain) asks for no sign-in: it waits with the reason
    /// of the store, and runs at the first check of the root after the
    /// store answers again.
    #[test]
    fn a_store_that_cannot_be_asked_is_the_reason_until_it_answers() {
        const UNREADABLE: &str = "the sign-in of profile 'default' cannot be read now: \
             the login keychain is locked";
        let root_calls = Arc::new(RootCalls::default());
        *root_calls.store_away.lock().expect("store") = Some(UNREADABLE.to_string());
        let calls = root_calls.clone();
        let mut fixture = BidirectionalFixture::new().restarted_in_the_daemon(move |provider| {
            Box::new(SwitchedProvider {
                inner: provider,
                signed_out: Arc::default(),
                downloads_fail: Arc::default(),
                device_full: Arc::default(),
                cloud_full: Arc::default(),
                offline: Arc::default(),
                listings_held: Arc::default(),
                root_calls: calls,
                owed_copies: Arc::default(),
            })
        });
        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .runtime
                .app()
                .snapshot()
                .reason
                .contains(UNREADABLE)),
            "the reason names the store: {}",
            fixture.runtime.app().snapshot().reason
        );
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
        assert!(
            !fixture.runtime.sign_in_required(),
            "a store that cannot be asked is no sign-out"
        );

        // The user unlocks the keychain.
        *root_calls.store_away.lock().expect("store") = None;
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.app().snapshot().run_state
                == RunState::Running),
            "the next check of the root runs the profile: {}",
            fixture.runtime.app().snapshot().reason
        );
        assert!(!fixture.runtime.sign_in_required());
    }

    /// A profile that waits for a sign-in goes on waiting while its
    /// secret store cannot be asked (a locked keychain): the run reason
    /// says how to make the store answer, and nothing says that a
    /// sign-in is stored. Once the store answers, the profile asks for
    /// the sign-in again, with no new line in the timeline.
    #[test]
    fn a_store_that_cannot_be_asked_keeps_the_wait_for_a_sign_in() {
        const UNREADABLE: &str = "the sign-in of profile 'default' cannot be read now: \
             the login keychain is locked";
        // The store holds a sign-in that the provider refuses.
        let signed_out = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let root_calls = Arc::new(RootCalls::default());
        let calls = root_calls.clone();
        let mut fixture = BidirectionalFixture::new_with_provider(
            vapor_shared::SyncMode::TwoWay,
            move |provider| {
                Box::new(SwitchedProvider {
                    inner: provider,
                    signed_out,
                    downloads_fail: Arc::default(),
                    device_full: Arc::default(),
                    cloud_full: Arc::default(),
                    offline: Arc::default(),
                    listings_held: Arc::default(),
                    root_calls: calls,
                    owed_copies: Arc::default(),
                })
            },
        );
        let timeline = crate::timeline::TimelineBuffer::new(64);
        fixture.runtime.attach_timeline(timeline.clone());
        assert!(fixture.runtime.sign_in_required());

        // The keychain locks.
        *root_calls.store_away.lock().expect("store") = Some(UNREADABLE.to_string());
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.app().snapshot().reason
                == UNREADABLE),
            "the reason says how to make the store answer: {}",
            fixture.runtime.app().snapshot().reason
        );
        for _ in 0..4 {
            fixture.tick(6_000);
        }
        assert!(
            fixture.runtime.sign_in_required(),
            "a store that cannot be asked says nothing of the sign-in"
        );
        assert_eq!(fixture.runtime.app().snapshot().reason, UNREADABLE);
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);

        // The keychain is unlocked, and the sign-in is still refused.
        *root_calls.store_away.lock().expect("store") = None;
        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .runtime
                .app()
                .snapshot()
                .reason
                .contains("Vapor needs to sign in")),
            "the ask for a sign-in is back: {}",
            fixture.runtime.app().snapshot().reason
        );
        assert!(fixture.runtime.sign_in_required());
        let sign_in_lines: Vec<String> = timeline
            .snapshot(None)
            .into_iter()
            .filter(|entry| entry.kind == constants::timeline::KIND_SIGN_IN)
            .map(|entry| entry.message)
            .collect();
        assert!(
            sign_in_lines.is_empty(),
            "the wait went on, so nothing about the sign-in changed: {sign_in_lines:?}"
        );
    }

    /// A check of the root found the store locked while nothing waited
    /// for a sign-in. A refusal that comes later, from a poll or a
    /// transfer, asks for the sign-in: the store answered since.
    #[test]
    fn a_refusal_after_a_locked_store_asks_for_the_sign_in() {
        let (mut fixture, _signed_out) = BidirectionalFixture::new_signing_out(false);
        fixture.tick(6_000);
        assert!(!fixture.runtime.sign_in_required());
        fixture
            .runtime
            .note_store_answer(&CloudRootOutcome::StoreUnavailable(
                "the sign-in of profile 'default' cannot be read now: \
                 the login keychain is locked"
                    .to_string(),
            ));
        fixture.runtime.mark_sign_in_required(
            "authorization is no longer valid (invalid_grant)",
            timestamp_ms(fixture.now_ms),
        );
        let reason = fixture.runtime.app().snapshot().reason.clone();
        assert!(reason.contains("Vapor needs to sign in"), "{reason}");
    }

    /// A sign-in given while the profile waits for its missing cloud
    /// root ends the ask for a sign-in: the run reason is the wait for
    /// the root again.
    #[test]
    fn a_sign_in_while_the_cloud_root_is_missing_shows_the_wait_for_the_root() {
        use crate::root_identity::RootSide;
        let (mut fixture, signed_out) = BidirectionalFixture::new_signing_out(false);
        fixture.tick(6_000);
        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture.runtime.root_holds.of(RootSide::Cloud).is_some()
        }));

        signed_out.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(fixture.tick_until(6_000, |fixture| fixture.runtime.sign_in_required()));
        let reason = fixture.runtime.app().snapshot().reason.clone();
        assert!(reason.contains("Vapor needs to sign in"), "{reason}");

        // The user signs in. The root is still missing.
        signed_out.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(fixture.tick_until(6_000, |fixture| !fixture.runtime.sign_in_required()));
        let reason = fixture.runtime.app().snapshot().reason.clone();
        assert!(
            reason.contains("is missing"),
            "the wait for the root shows again: {reason}"
        );
    }

    /// The same sign-in, given while the user paused: the pause stays,
    /// and the end of the pause shows the wait for the root.
    #[test]
    fn a_sign_in_while_the_cloud_root_is_missing_keeps_a_pause() {
        use crate::root_identity::RootSide;
        let (mut fixture, signed_out) = BidirectionalFixture::new_signing_out(false);
        fixture.tick(6_000);
        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture.runtime.root_holds.of(RootSide::Cloud).is_some()
        }));
        signed_out.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(fixture.tick_until(6_000, |fixture| fixture.runtime.sign_in_required()));
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        control.request_pause();
        assert!(fixture.tick_until(1_000, |fixture| {
            fixture.runtime.app().snapshot().run_state == RunState::Paused
        }));

        // The user signs in. The root is still missing.
        signed_out.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(fixture.tick_until(6_000, |fixture| !fixture.runtime.sign_in_required()));
        let snapshot = fixture.runtime.app().snapshot().clone();
        assert_eq!(snapshot.run_state, RunState::Paused, "{}", snapshot.reason);

        control.request_resume();
        fixture.tick(1_000);
        let reason = fixture.runtime.app().snapshot().reason.clone();
        assert!(reason.contains("is missing"), "{reason}");
    }

    /// The check of a root that is ready. A profile that lost its
    /// sign-in while it ran waits on while its store cannot be asked,
    /// and the run reason follows the store. A pause stays a pause.
    #[test]
    fn a_store_that_cannot_be_asked_while_the_root_is_ready_keeps_the_wait_and_the_pause() {
        use crate::root_identity::RootSide;
        const UNREADABLE: &str = "the sign-in of profile 'default' cannot be read now: \
             the login keychain is locked";
        let signed_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let root_calls = Arc::new(RootCalls::default());
        let (switch, calls) = (signed_out.clone(), root_calls.clone());
        let mut fixture = BidirectionalFixture::new_with_provider(
            vapor_shared::SyncMode::TwoWay,
            move |provider| {
                Box::new(SwitchedProvider {
                    inner: provider,
                    signed_out: switch,
                    downloads_fail: Arc::default(),
                    device_full: Arc::default(),
                    cloud_full: Arc::default(),
                    offline: Arc::default(),
                    listings_held: Arc::default(),
                    root_calls: calls,
                    owed_copies: Arc::default(),
                })
            },
        );
        fixture.tick(6_000);
        let lock = |message: Option<&str>| {
            *root_calls.store_away.lock().expect("store") = message.map(str::to_string);
        };
        let reason =
            |fixture: &BidirectionalFixture| fixture.runtime.app().snapshot().reason.clone();

        signed_out.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(fixture.tick_until(1_000, |fixture| fixture.runtime.sign_in_required()));
        lock(Some(UNREADABLE));
        assert!(
            fixture.tick_until(1_000, |fixture| reason(fixture) == UNREADABLE),
            "the reason says how to make the store answer: {}",
            reason(&fixture)
        );
        assert!(fixture.runtime.sign_in_required());
        lock(None);
        assert!(
            fixture.tick_until(1_000, |fixture| reason(fixture)
                .contains("Vapor needs to sign in")),
            "the ask for a sign-in is back: {}",
            reason(&fixture)
        );

        // The local root goes away, and the user pauses. The keychain
        // locks again.
        std::fs::remove_dir_all(&fixture.watch_root).expect("remove the local root");
        assert!(fixture.tick_until(1_000, |fixture| {
            fixture.runtime.root_holds.of(RootSide::Local).is_some()
        }));
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        control.request_pause();
        assert!(fixture.tick_until(1_000, |fixture| {
            fixture.runtime.app().snapshot().run_state == RunState::Paused
        }));
        lock(Some(UNREADABLE));
        for _ in 0..40 {
            fixture.tick(1_000);
        }
        assert_eq!(
            fixture.runtime.app().snapshot().run_state,
            RunState::Paused,
            "{}",
            reason(&fixture)
        );
    }

    #[test]
    fn cloud_deletion_of_a_previously_uploaded_file_propagates_locally() {
        // Field-testing repro: local create A (uploads), cloud create B
        // (downloads), local delete B (propagates up), cloud delete A:
        // the final removal must propagate down. Every feed event the
        // real cloud-root watcher would emit is reproduced, including
        // the echoes of Vapor's own provider writes.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);

        // 1. Local create A -> upload. The cloud watcher then sees our
        // own write and echoes Created(A).
        let local_a = fixture.watch_root.join("a.txt");
        std::fs::write(&local_a, b"file a").expect("seed a");
        fixture.record_local_event(&local_a, FsEventKind::Created, fixture.now_ms);
        assert!(fixture.converge(12) >= 1, "A must upload");
        let cloud_a = fixture.cloud_root.join("a.txt");
        assert!(cloud_a.exists());
        fixture
            .feed
            .emit_created(cloud_a.clone(), timestamp_ms(fixture.now_ms));

        // 2. Cloud create B -> download.
        let cloud_b = fixture.cloud_root.join("b.txt");
        std::fs::write(&cloud_b, b"file b").expect("seed b");
        fixture
            .feed
            .emit_created(cloud_b.clone(), timestamp_ms(fixture.now_ms));
        assert!(fixture.converge(12) >= 1, "B must download");
        let local_b = fixture.watch_root.join("b.txt");
        assert!(local_b.exists());

        // 3. Local delete B -> remote delete. The cloud watcher echoes
        // Removed(B) for our own provider delete.
        std::fs::remove_file(&local_b).expect("delete local b");
        fixture.record_local_event(&local_b, FsEventKind::Removed, fixture.now_ms);
        assert!(fixture.converge(12) >= 1, "B's deletion must propagate up");
        assert!(!cloud_b.exists(), "cloud B must be deleted");
        fixture
            .feed
            .emit_removed(cloud_b.clone(), timestamp_ms(fixture.now_ms));
        fixture.converge(12);
        assert!(
            !local_b.exists(),
            "the echo of our own remote delete must not resurrect B"
        );

        // 4. Cloud delete A -> the removal must propagate down.
        std::fs::remove_file(&cloud_a).expect("delete cloud a");
        fixture
            .feed
            .emit_removed(cloud_a.clone(), timestamp_ms(fixture.now_ms));
        fixture.converge(24);
        assert!(
            !local_a.exists(),
            "a cloud deletion of a previously-uploaded file must propagate locally"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_renamed_in_a_cloud_folder_on_a_disk_is_one_rename_of_the_folder() {
        use std::os::unix::fs::MetadataExt;
        let mut fixture = BidirectionalFixture::new().watching_the_local_tree();
        let trash = fixture._temp.path().join("trash/default");
        fixture.runtime.attach_trash(crate::trash::LocalTrash::new(
            "default",
            trash.clone(),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        ));
        // A feed with a native watcher reads the clock at each poll.
        let run = |fixture: &mut BidirectionalFixture, seconds: u64| {
            for _ in 0..seconds {
                fixture
                    .feed
                    .set_poll_time(timestamp_ms(fixture.now_ms + 1_000));
                fixture.tick(1_000);
            }
        };
        run(&mut fixture, 6);
        // Another device makes a folder with two files in the cloud.
        let album = fixture.cloud_root.join("album");
        std::fs::create_dir(&album).expect("cloud folder");
        std::fs::write(album.join("beach.jpg"), b"sand").expect("cloud file");
        std::fs::write(album.join("snow.jpg"), b"cold").expect("cloud file");
        fixture
            .feed
            .emit_created(album.clone(), timestamp_ms(fixture.now_ms));
        run(&mut fixture, 30);
        // A file that only this device holds: a default rule leaves
        // `*.log` out of sync.
        std::fs::write(fixture.watch_root.join("album/notes.log"), b"mine").expect("local file");
        let node_of = |path: &Path| std::fs::metadata(path).expect("entry").ino();
        let folder_node = node_of(&fixture.watch_root.join("album"));
        let file_node = node_of(&fixture.watch_root.join("album/beach.jpg"));
        let cloud_node = node_of(&album.join("beach.jpg"));

        let pictures = fixture.cloud_root.join("pictures");
        std::fs::rename(&album, &pictures).expect("cloud rename");
        for half in [album, pictures.clone()] {
            fixture.feed.emit(
                half,
                vapor_platform::fs_watch::WatchEventKind::Renamed,
                timestamp_ms(fixture.now_ms),
            );
        }
        run(&mut fixture, 30);

        // The folder itself got the new name, with all it holds. Moved
        // file by file, it would be a new folder, and the old one would
        // stay for the file that only this device holds.
        let moved = fixture.watch_root.join("pictures");
        assert!(!fixture.watch_root.join("album").exists());
        assert_eq!(node_of(&moved), folder_node, "one rename of the folder");
        assert!(moved.join("notes.log").is_file());
        assert_eq!(
            node_of(&moved.join("beach.jpg")),
            file_node,
            "not downloaded"
        );
        assert!(moved.join("snow.jpg").is_file());
        assert_eq!(
            node_of(&pictures.join("beach.jpg")),
            cloud_node,
            "no upload"
        );
        let trashed = std::fs::read_dir(&trash).map_or(0, |entries| entries.count());
        assert_eq!(trashed, 0, "nothing went to the trash");
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_removed_in_the_cloud_just_before_its_folder_got_another_name_goes_from_this_device() {
        use std::os::unix::fs::MetadataExt;
        let mut fixture = BidirectionalFixture::new().watching_the_local_tree();
        // A feed with a native watcher reads the clock at each poll.
        let run = |fixture: &mut BidirectionalFixture, seconds: u64| {
            for _ in 0..seconds {
                fixture
                    .feed
                    .set_poll_time(timestamp_ms(fixture.now_ms + 1_000));
                fixture.tick(1_000);
            }
        };
        run(&mut fixture, 6);
        // One file more than the entries that tell a folder apart, so
        // the last one by name is not among them.
        let album = fixture.cloud_root.join("album");
        std::fs::create_dir(&album).expect("cloud folder");
        let files = constants::engine::SAME_FOLDER_EVIDENCE_ENTRIES + 1;
        for index in 0..files {
            std::fs::write(album.join(format!("p{index:02}.jpg")), b"photo").expect("cloud file");
        }
        fixture
            .feed
            .emit_created(album.clone(), timestamp_ms(fixture.now_ms));
        run(&mut fixture, 30);
        let last = format!("p{:02}.jpg", files - 1);
        assert!(fixture.watch_root.join("album").join(&last).is_file());
        let folder_node = std::fs::metadata(fixture.watch_root.join("album"))
            .expect("folder")
            .ino();

        // Another device removes the last file and gives the folder
        // another name in the same moment.
        std::fs::remove_file(album.join(&last)).expect("cloud removal");
        let pictures = fixture.cloud_root.join("pictures");
        std::fs::rename(&album, &pictures).expect("cloud rename");
        let at = timestamp_ms(fixture.now_ms);
        fixture.feed.emit_removed(album.join(&last), at);
        for half in [album, pictures.clone()] {
            fixture
                .feed
                .emit(half, vapor_platform::fs_watch::WatchEventKind::Renamed, at);
        }
        run(&mut fixture, 30);

        let moved = fixture.watch_root.join("pictures");
        let node = std::fs::metadata(&moved).expect("moved folder").ino();
        assert_eq!(node, folder_node, "one rename of the folder");
        assert!(moved.join("p00.jpg").is_file());
        assert!(
            !moved.join(&last).exists(),
            "the removal reached this device"
        );
        assert!(
            !pictures.join(&last).exists(),
            "no upload of what the cloud removed"
        );
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_edited_here_after_its_removal_in_a_renamed_cloud_folder_stays_and_goes_up() {
        use std::os::unix::fs::MetadataExt;
        let mut fixture = BidirectionalFixture::new().watching_the_local_tree();
        // A feed with a native watcher reads the clock at each poll.
        let run = |fixture: &mut BidirectionalFixture, seconds: u64| {
            for _ in 0..seconds {
                fixture
                    .feed
                    .set_poll_time(timestamp_ms(fixture.now_ms + 1_000));
                fixture.tick(1_000);
            }
        };
        run(&mut fixture, 6);
        let album = fixture.cloud_root.join("album");
        std::fs::create_dir(&album).expect("cloud folder");
        let files = constants::engine::SAME_FOLDER_EVIDENCE_ENTRIES + 1;
        for index in 0..files {
            std::fs::write(album.join(format!("p{index:02}.jpg")), b"photo").expect("cloud file");
        }
        fixture
            .feed
            .emit_created(album.clone(), timestamp_ms(fixture.now_ms));
        run(&mut fixture, 30);
        let last = format!("p{:02}.jpg", files - 1);
        assert!(fixture.watch_root.join("album").join(&last).is_file());
        let folder_node = std::fs::metadata(fixture.watch_root.join("album"))
            .expect("folder")
            .ino();

        // Another device removes the last file and gives the folder
        // another name in the same moment.
        std::fs::remove_file(album.join(&last)).expect("cloud removal");
        let pictures = fixture.cloud_root.join("pictures");
        std::fs::rename(&album, &pictures).expect("cloud rename");
        let at = timestamp_ms(fixture.now_ms);
        fixture.feed.emit_removed(album.join(&last), at);
        for half in [album, pictures.clone()] {
            fixture
                .feed
                .emit(half, vapor_platform::fs_watch::WatchEventKind::Renamed, at);
        }
        // The move reaches this device, and the removal still waits in
        // the feed: the user edits the file here.
        let moved = fixture.watch_root.join("pictures");
        for _ in 0..8 {
            fixture
                .feed
                .set_poll_time(timestamp_ms(fixture.now_ms + 250));
            fixture.tick(250);
            if moved.exists() {
                break;
            }
        }
        assert!(moved.join(&last).is_file(), "the move came first");
        std::fs::write(moved.join(&last), b"photo, edited here").expect("local edit");
        // No upload can read the file until the removal is decided, so
        // the edit is on this device only. With an upload first, the
        // removal finds the file in the cloud again.
        let set_mode = |mode| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(moved.join(&last), std::fs::Permissions::from_mode(mode))
        };
        set_mode(0o000).expect("lock");
        for _ in 0..40 {
            fixture
                .feed
                .set_poll_time(timestamp_ms(fixture.now_ms + 250));
            fixture.tick(250);
        }
        set_mode(0o644).expect("the edited file is still on this device");
        run(&mut fixture, 30);

        let node = std::fs::metadata(&moved).expect("moved folder").ino();
        assert_eq!(node, folder_node, "one rename of the folder");
        let edited = b"photo, edited here";
        assert_eq!(
            std::fs::read(moved.join(&last)).expect("the edit stays"),
            edited
        );
        assert_eq!(
            std::fs::read(pictures.join(&last)).expect("the edit goes up"),
            edited
        );
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);
    }

    /// Makes `count` files on this device and syncs them to the cloud.
    /// Returns their names.
    fn synced_files(fixture: &mut BidirectionalFixture, count: usize) -> Vec<String> {
        fixture.tick(6_000);
        let names: Vec<String> = (0..count).map(|index| format!("f{index:02}.txt")).collect();
        for name in &names {
            fixture.write_local(name, name.as_bytes());
        }
        fixture.converge(24);
        for name in &names {
            assert!(fixture.cloud_root.join(name).is_file(), "{name} is synced");
        }
        names
    }

    /// The cloud removes the file `name`, and its watcher reports it.
    fn remove_in_the_cloud(fixture: &BidirectionalFixture, name: &str) {
        let path = fixture.cloud_root.join(name);
        std::fs::remove_file(&path).expect("removed in the cloud");
        fixture
            .feed
            .emit_removed(path, timestamp_ms(fixture.now_ms));
    }

    /// Ticks in steps of 250 ms until the feed handed a removal over.
    fn tick_until_a_removal_is_queued(fixture: &mut BidirectionalFixture) {
        for _ in 0..40 {
            if fixture.tick(250).remote_poll.enqueued_intents > 0 {
                return;
            }
        }
        panic!("the feed never handed the removal over");
    }

    /// Ticks for `seconds`, in steps of 250 ms.
    fn tick_for(fixture: &mut BidirectionalFixture, seconds: u64) {
        for _ in 0..seconds * 4 {
            fixture.tick(250);
        }
    }

    /// The queued deletion of the local file `name`.
    fn queued_deletion(fixture: &BidirectionalFixture, name: &str) -> Option<DurableIntentRecord> {
        let path = fixture.watch_root.join(name);
        fixture
            .runtime
            .state_db()
            .list_queue_intents(1_000)
            .expect("queue")
            .into_iter()
            .find(|intent| {
                intent.path == path && intent.kind == PendingIntentKind::ApplyRemoteDelete
            })
    }

    #[test]
    fn a_cloud_root_that_goes_file_by_file_removes_nothing_on_this_device() {
        let mut fixture = BidirectionalFixture::new();
        let names = synced_files(&mut fixture, 1);
        let kept = fixture.watch_root.join(&names[0]);

        // The removal of a folder with all it holds is not one step.
        // The file goes first, and for two seconds the folder is still
        // there with its marker: every look of that time finds a file
        // that was deleted from a root that is the adopted one.
        remove_in_the_cloud(&fixture, &names[0]);
        tick_until_a_removal_is_queued(&mut fixture);
        tick_for(&mut fixture, 2);
        assert!(
            fixture
                .cloud_root
                .join(constants::provider::ROOT_MARKER_FILE_NAME)
                .is_file(),
            "the root is still the adopted one"
        );
        std::fs::remove_dir_all(&fixture.cloud_root).expect("the rest of the root goes");
        tick_for(&mut fixture, 40);

        assert!(
            kept.is_file(),
            "a root that is removed is never mirrored as deletions on this device"
        );
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
        assert!(
            fixture
                .open_root_question(
                    crate::root_identity::MISSING_DECISION_KIND,
                    crate::root_identity::RootSide::Cloud,
                )
                .is_some(),
            "the user is asked about the root"
        );
    }

    #[test]
    fn a_file_that_a_scan_finds_gone_from_a_root_on_its_way_out_stays_on_this_device() {
        let mut fixture = BidirectionalFixture::new();
        let names = synced_files(&mut fixture, 1);
        let kept = fixture.watch_root.join(&names[0]);

        // The removal of the root began, and the feed has not reported
        // it: a scan is the first to see that the file is gone.
        std::fs::remove_file(fixture.cloud_root.join(&names[0])).expect("removed in the cloud");
        let (root, now) = (fixture.watch_root.clone(), timestamp_ms(fixture.now_ms));
        fixture
            .runtime
            .state_db_mut()
            .enqueue_intent(&root, PendingIntentKind::ReconcileSubtree, now)
            .expect("a scan");
        tick_for(&mut fixture, 2);
        assert!(
            queued_deletion(&fixture, &names[0]).is_some(),
            "the scan asked for the removal, and the removal waits"
        );
        std::fs::remove_dir_all(&fixture.cloud_root).expect("the rest of the root goes");
        tick_for(&mut fixture, 40);

        assert!(kept.is_file());
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
    }

    #[test]
    fn a_cloud_deletion_waits_while_the_cloud_removes_and_goes_when_it_stops() {
        let mut fixture = BidirectionalFixture::new();
        let names = synced_files(&mut fixture, 8);
        let first = fixture.watch_root.join(&names[0]);

        // The cloud removes a file each two seconds.
        remove_in_the_cloud(&fixture, &names[0]);
        tick_until_a_removal_is_queued(&mut fixture);
        for name in &names[1..] {
            tick_for(&mut fixture, 2);
            assert!(
                first.is_file(),
                "the deletion waits while the cloud still removes ({name} goes now)"
            );
            remove_in_the_cloud(&fixture, name);
        }
        // The wait is a state of the queue with a reason, and no
        // failure: it uses no try, and the file is not blocked.
        let waiting = queued_deletion(&fixture, &names[0]).expect("the deletion is queued");
        assert_eq!(
            waiting.last_error.as_deref(),
            Some(constants::engine::CLOUD_REMOVAL_WAIT_REASON)
        );
        assert_eq!(waiting.tries(), 0);
        assert_eq!(
            fixture.runtime.state_db().blocked_depth().expect("depth"),
            0
        );

        // The cloud stops. The root is the adopted one, so every
        // deletion is the user's.
        tick_for(&mut fixture, 8);
        for name in &names {
            assert!(!fixture.watch_root.join(name).exists(), "{name} is removed");
        }
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);
    }

    #[test]
    fn a_cloud_that_never_stops_removing_delays_a_deletion_and_does_not_stop_it() {
        let mut fixture = BidirectionalFixture::new();
        let names = synced_files(&mut fixture, 36);
        let first = fixture.watch_root.join(&names[0]);
        let bound = constants::engine::CLOUD_REMOVAL_SETTLE_MAX_SECONDS;

        // A file leaves the cloud each two seconds, for longer than
        // the longest wait.
        remove_in_the_cloud(&fixture, &names[0]);
        tick_until_a_removal_is_queued(&mut fixture);
        let queued_at_ms = fixture.now_ms;
        let mut removed_at_ms = None;
        for name in &names[1..] {
            tick_for(&mut fixture, 2);
            if removed_at_ms.is_none() && !first.exists() {
                removed_at_ms = Some(fixture.now_ms);
            }
            remove_in_the_cloud(&fixture, name);
        }
        let waited_ms =
            removed_at_ms.expect("the first deletion went while the cloud removed") - queued_at_ms;
        assert!(
            (bound * 1_000..=(bound + 4) * 1_000).contains(&waited_ms),
            "the wait ends at its bound: {waited_ms} ms"
        );
        // A file that left the cloud a moment ago still waits.
        assert!(fixture.watch_root.join(&names[35]).is_file());
        assert!(fixture.watch_root.join(&names[34]).is_file());
    }

    #[test]
    fn a_start_while_the_cloud_removes_applies_no_deletion_before_the_feed_answers() {
        let mut fixture = BidirectionalFixture::new();
        let names = synced_files(&mut fixture, 4);

        // The removal of the cloud root is on its way: three files
        // went, two seconds apart, and their deletions wait.
        remove_in_the_cloud(&fixture, &names[0]);
        tick_until_a_removal_is_queued(&mut fixture);
        for name in &names[1..3] {
            tick_for(&mut fixture, 2);
            remove_in_the_cloud(&fixture, name);
        }
        tick_for(&mut fixture, 1);
        assert!(queued_deletion(&fixture, &names[0]).is_some());

        // The daemon stops and starts. The new process knows nothing
        // of the removals that the old one saw.
        let mut fixture = fixture.restarted(|provider| Box::new(provider));
        tick_for(&mut fixture, 1);
        assert!(
            fixture.watch_root.join(&names[0]).is_file(),
            "a deletion of the queue waits for the first answer of the feed and its quiet"
        );
        // The rest of the root goes.
        std::fs::remove_dir_all(&fixture.cloud_root).expect("the rest of the root goes");
        tick_for(&mut fixture, 40);

        for name in &names {
            assert!(
                fixture.watch_root.join(name).is_file(),
                "{name} stays: the root was removed"
            );
        }
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
    }

    #[test]
    fn a_deletion_queued_long_before_a_start_waits_for_the_feed_of_that_start() {
        let mut fixture = BidirectionalFixture::new();
        let names = synced_files(&mut fixture, 2);

        // The removal of the cloud root is on its way: one file went,
        // and its deletion waits.
        remove_in_the_cloud(&fixture, &names[0]);
        tick_until_a_removal_is_queued(&mut fixture);
        assert!(queued_deletion(&fixture, &names[0]).is_some());

        // The daemon is down for longer than a deletion can wait. The
        // end of the wait counts from the start of the profile: the
        // new process knows nothing of what the cloud did since.
        let down = Duration::from_secs(constants::engine::CLOUD_REMOVAL_SETTLE_MAX_SECONDS * 2);
        fixture.clock.advance(down);
        fixture.now_ms += u64::try_from(down.as_millis()).expect("milliseconds");
        let mut fixture = fixture.restarted(|provider| Box::new(provider));
        tick_for(&mut fixture, 2);
        assert!(
            fixture.watch_root.join(&names[0]).is_file(),
            "an old deletion of the queue waits for the first answer of the feed and its quiet"
        );
        // The rest of the root goes.
        std::fs::remove_dir_all(&fixture.cloud_root).expect("the rest of the root goes");
        tick_for(&mut fixture, 40);

        for name in &names {
            assert!(
                fixture.watch_root.join(name).is_file(),
                "{name} stays: the root was removed"
            );
        }
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
    }

    #[test]
    fn a_deletion_of_the_queue_goes_on_after_a_start_when_the_feed_is_quiet() {
        let mut fixture = BidirectionalFixture::new();
        let names = synced_files(&mut fixture, 1);
        remove_in_the_cloud(&fixture, &names[0]);
        tick_until_a_removal_is_queued(&mut fixture);
        tick_for(&mut fixture, 1);

        let mut fixture = fixture.restarted(|provider| Box::new(provider));
        tick_for(&mut fixture, 2);
        assert!(fixture.watch_root.join(&names[0]).is_file());
        tick_for(&mut fixture, 10);
        assert!(
            !fixture.watch_root.join(&names[0]).exists(),
            "the cloud is quiet and the root is the adopted one: the deletion is the user's"
        );
    }

    #[test]
    fn deleted_cloud_root_holds_the_profile_and_recreate_reuploads() {
        let mut fixture = BidirectionalFixture::new();
        // Baseline the feed cursor, then sync one file normally.
        fixture.tick(6_000);
        let first = fixture.watch_root.join("kept.txt");
        std::fs::write(&first, b"survives the outage").expect("seed local");
        fixture.record_local_event(&first, FsEventKind::Created, fixture.now_ms);
        assert!(fixture.converge(12) >= 1, "baseline upload must complete");
        assert!(fixture.cloud_root.join("kept.txt").exists());
        assert!(
            fixture
                .cloud_root
                .join(constants::provider::ROOT_MARKER_FILE_NAME)
                .is_file(),
            "adoption wrote the cloud root marker"
        );

        // The user deletes the whole cloud sync root out from under the
        // running daemon. A per-directory watcher (inotify) reports the
        // files inside as removed before the root itself.
        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete cloud root");
        fixture.feed.emit_removed(
            fixture.cloud_root.join("kept.txt"),
            timestamp_ms(fixture.now_ms),
        );

        // New local work cannot reach the provider: the daemon must
        // block (Error state), not finalize failures or spin forever.
        let second = fixture.watch_root.join("during-outage.txt");
        std::fs::write(&second, b"written while root is gone").expect("seed local");
        fixture.record_local_event(&second, FsEventKind::Created, fixture.now_ms);
        let mut blocked = false;
        for _ in 0..12 {
            fixture.tick(1_000);
            if fixture.runtime.app().snapshot().run_state == RunState::Error {
                blocked = true;
                break;
            }
        }
        assert!(blocked, "root loss must surface as the blocked Error state");
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0,
            "root loss must never finalize intents into failed_intents"
        );

        // The root is never re-created on Vapor's own: the profile waits
        // and asks. The reason names the decision.
        for _ in 0..30 {
            fixture.tick(6_000);
        }
        assert!(
            !fixture.cloud_root.exists(),
            "an adopted root is never re-created silently"
        );
        assert!(
            first.is_file(),
            "a missing root is never mirrored as deletions on this device"
        );
        let decision = fixture
            .runtime
            .state_db()
            .open_decision(crate::root_identity::MISSING_DECISION_KIND, None)
            .expect("query")
            .expect("a root-missing decision is open");
        assert_eq!(decision.evidence["side"], "cloud");
        assert!(
            fixture
                .runtime
                .app()
                .snapshot()
                .reason
                .contains(&format!("decision #{}", decision.id)),
            "reason: {}",
            fixture.runtime.app().snapshot().reason
        );

        // The user asks for it back: the root is re-created, adopted
        // afresh, and the reconcile re-uploads local content into it.
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(decision.id, "recreate", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        let mut recovered = false;
        for _ in 0..30 {
            fixture.tick(6_000);
            if fixture.runtime.app().snapshot().run_state == RunState::Running {
                recovered = true;
                break;
            }
        }
        assert!(recovered, "recreate must bring the profile back to Running");
        fixture.converge(60);
        assert!(
            first.is_file(),
            "the deletion queued while the root was missing is not applied after recreate"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("kept.txt")).expect("re-uploaded"),
            b"survives the outage",
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("during-outage.txt")).expect("uploaded"),
            b"written while root is gone",
        );
        assert!(
            fixture
                .runtime
                .state_db()
                .open_decision(crate::root_identity::MISSING_DECISION_KIND, None)
                .expect("query")
                .is_none()
        );
    }

    /// A cloud folder that another folder takes the place of while the
    /// provider takes it, and that is back at its path when the path is
    /// read again: the provider works in the other folder.
    struct SwappedDuringTheTake(vapor_providers::FilesystemProvider);

    impl Provider for SwappedDuringTheTake {
        fn name(&self) -> &'static str {
            self.0.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.0.capabilities()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), vapor_providers::ProviderError> {
            self.0.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.0.take_cloud_root(dir, identity)?;
            Ok(Some("the other folder".to_string()))
        }
        fn root_identity(
            &self,
            _dir: &str,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            Ok(Some("adopted".to_string()))
        }
        fn enumerate(
            &self,
            directory: &vapor_providers::RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.0.enumerate(directory)
        }
        fn stat(
            &self,
            path: &vapor_providers::RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.0.stat(path)
        }
        fn content_hash(
            &self,
            path: &vapor_providers::RemotePath,
        ) -> Result<String, vapor_providers::ProviderError> {
            self.0.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.0.begin_upload(request)
        }
        fn begin_download(
            &self,
            request: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.0.begin_download(request)
        }
        fn delete(
            &self,
            path: &vapor_providers::RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, vapor_providers::ProviderError> {
            self.0.delete(path, op_id, seen)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max_changes: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            self.0.poll_changes(cursor, max_changes)
        }
    }

    #[test]
    fn a_take_that_lands_in_another_folder_is_another_folder() {
        use crate::root_identity::AdoptedCloudRoot;
        let temp = TempDir::new().expect("temp dir");
        let root = temp.path().join("cloud");
        std::fs::create_dir_all(&root).expect("root");
        // A read of the path finds the adopted folder, and the take lands
        // in another one: the identity of the folder taken decides.
        let outcome = probe_cloud_root(
            Arc::new(SwappedDuringTheTake(
                vapor_providers::FilesystemProvider::new(),
            )),
            &root.to_string_lossy(),
            Some(AdoptedCloudRoot {
                identity: "adopted".to_string(),
                elsewhere: false,
                adopted_at: None,
                creation_recorded: false,
            }),
            true,
            false,
            None,
            "testdev",
        );
        assert!(
            matches!(
                outcome,
                CloudRootOutcome::Replaced { found: Some(ref found) } if found == "the other folder"
            ),
            "{outcome:?}"
        );
    }

    #[test]
    fn a_probe_makes_a_cloud_folder_only_at_a_place_that_the_user_set() {
        use crate::root_identity::AdoptedCloudRoot;
        let temp = TempDir::new().expect("temp dir");
        let root = temp.path().join("cloud/Vapor");
        let probe = |identity: &str, elsewhere: bool, creation_recorded: bool| {
            probe_cloud_root(
                Arc::new(vapor_providers::FilesystemProvider::new()),
                &root.to_string_lossy(),
                Some(AdoptedCloudRoot {
                    identity: identity.to_string(),
                    elsewhere,
                    adopted_at: None,
                    creation_recorded,
                }),
                true,
                false,
                None,
                "testdev",
            )
        };

        // The adopted root, gone from its own place: it is waited for,
        // and no probe makes it again. A root of an older build, which
        // has no place on record, reads the same way.
        assert!(matches!(
            probe("adopted", false, false),
            CloudRootOutcome::Missing
        ));
        assert!(!root.exists());

        // A place that the user set, with no folder: nothing is made
        // before the profile has its record of that.
        assert!(matches!(
            probe("adopted", true, false),
            CloudRootOutcome::NewPlaceIsFree
        ));
        assert!(!root.exists());

        // With the record, the folder is made and adopted.
        let CloudRootOutcome::Ready {
            adopted: Some(made),
        } = probe("adopted", true, true)
        else {
            panic!("the folder is made and adopted");
        };
        assert!(root.is_dir());
        assert!(!made.is_empty() && made != "adopted");

        // A daemon that stopped before it recorded that adoption finds
        // the folder there at its next start. The record says that the
        // folder is its own, so it adopts it and does not ask.
        assert!(matches!(
            probe("adopted", true, true),
            CloudRootOutcome::Ready { adopted: Some(again) } if again == made
        ));

        // A folder that is there with no such record is another
        // folder: it asks. That holds for a root that was adopted with
        // no identity too, which is known by its place alone.
        for identity in ["adopted", ""] {
            assert!(
                matches!(
                    probe(identity, true, false),
                    CloudRootOutcome::Replaced { found: Some(ref found) } if *found == made
                ),
                "identity {identity:?}"
            );
        }
        // At its own place, a root with no identity is only present.
        assert!(matches!(
            probe("", false, false),
            CloudRootOutcome::Ready { adopted: None }
        ));
        // The adopted folder under a path that the user gave it is the
        // adopted folder.
        assert!(matches!(
            probe(&made, true, false),
            CloudRootOutcome::Ready { adopted: None }
        ));
    }

    #[test]
    fn a_scan_after_a_new_cloud_root_reads_no_file_as_deleted_in_the_cloud() {
        // The index says what each file was in the cloud folder before.
        // The folder of the answer is empty, and the uploads that fill
        // it can wait for a long time. No scan in that time may read a
        // row as a file that the cloud deleted.
        let (mut fixture, cloud_full) = BidirectionalFixture::new_with_cloud_full_switch();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        fixture.tick(6_000);
        let kept = fixture.watch_root.join("kept.txt");
        std::fs::write(&kept, b"synced before").expect("seed local");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        assert!(fixture.converge(12) >= 1, "the file syncs");
        assert!(fixture.cloud_root.join("kept.txt").is_file());

        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete cloud root");
        let mut decision = None;
        for _ in 0..30 {
            fixture.tick(6_000);
            decision = fixture
                .runtime
                .state_db()
                .open_decision(crate::root_identity::MISSING_DECISION_KIND, None)
                .expect("query");
            if decision.is_some() {
                break;
            }
        }
        let decision = decision.expect("a root-missing decision is open");

        // The cloud takes no upload for now.
        cloud_full.store(true, std::sync::atomic::Ordering::SeqCst);
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(decision.id, "recreate", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        for _ in 0..10 {
            fixture.tick(6_000);
        }
        assert!(fixture.cloud_root.is_dir(), "the answer made the folder");
        assert!(
            !fixture.cloud_root.join("kept.txt").exists(),
            "the upload waits for room"
        );
        assert_eq!(
            fixture
                .runtime
                .state_db()
                .sync_index_count()
                .expect("count"),
            0,
            "no row describes a file of the new folder"
        );

        // A second scan and a third, with the upload still in the queue.
        for scan in 2..=3 {
            control.request_reconcile();
            for _ in 0..10 {
                fixture.tick(6_000);
            }
            assert!(
                kept.is_file(),
                "scan {scan} read the file as deleted in the cloud"
            );
        }

        // And the scan of the next start, with the upload still there.
        let full = cloud_full.clone();
        let mut fixture = fixture.restarted(move |provider| {
            Box::new(SwitchedProvider {
                inner: provider,
                signed_out: Arc::default(),
                downloads_fail: Arc::default(),
                device_full: Arc::default(),
                cloud_full: full,
                offline: Arc::default(),
                listings_held: Arc::default(),
                root_calls: Arc::default(),
                owed_copies: Arc::default(),
            })
        });
        for _ in 0..10 {
            fixture.tick(6_000);
        }
        assert!(
            kept.is_file(),
            "the scan of the next start read the file as deleted in the cloud"
        );
        assert!(!fixture.cloud_root.join("kept.txt").exists());

        cloud_full.store(false, std::sync::atomic::Ordering::SeqCst);
        fixture.tick(constants::engine::CLOUD_FULL_RETRY_SECONDS * 1_000 + 1_000);
        fixture.converge(12);
        assert_eq!(
            std::fs::read(&kept).expect("still on this device"),
            b"synced before"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("kept.txt")).expect("uploaded"),
            b"synced before"
        );
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0
        );
    }

    #[test]
    fn a_scan_after_a_new_local_root_reads_no_file_as_deleted_on_this_device() {
        // The mirror image: the folder of the answer is empty on this
        // device, and the downloads that fill it can take a long time.
        // No scan in that time may read a row as a file that this
        // device deleted, and remove it from the cloud.
        let (mut fixture, downloads_fail) = BidirectionalFixture::new_with_download_switch();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        fixture.tick(6_000);
        let kept = fixture.watch_root.join("kept.txt");
        std::fs::write(&kept, b"synced before").expect("seed local");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        assert!(fixture.converge(12) >= 1, "the file syncs");
        let in_the_cloud = fixture.cloud_root.join("kept.txt");
        assert!(in_the_cloud.is_file());

        // Another folder at the path of the local root, with no file.
        std::fs::remove_dir_all(&fixture.watch_root).expect("remove the local root");
        std::fs::create_dir_all(&fixture.watch_root).expect("an empty folder at its path");
        let mut decision = None;
        for _ in 0..30 {
            fixture.tick(6_000);
            decision = fixture
                .runtime
                .state_db()
                .open_decision(
                    crate::root_identity::DECISION_KIND,
                    Some(&fixture.watch_root),
                )
                .expect("query");
            if decision.is_some() {
                break;
            }
        }
        let decision = decision.expect("a root-replaced decision is open");
        assert!(
            in_the_cloud.is_file(),
            "nothing is deleted before the answer"
        );

        downloads_fail.store(true, std::sync::atomic::Ordering::SeqCst);
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(decision.id, "reattach", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        for _ in 0..10 {
            fixture.tick(6_000);
        }
        assert!(!kept.exists(), "the download does not land yet");

        // A second scan and a third, with the download still in the queue.
        for scan in 2..=3 {
            control.request_reconcile();
            for _ in 0..10 {
                fixture.tick(6_000);
            }
            assert!(
                in_the_cloud.is_file(),
                "scan {scan} read the file as deleted on this device"
            );
        }

        downloads_fail.store(false, std::sync::atomic::Ordering::SeqCst);
        control.request_reconcile();
        fixture.converge(60);
        assert_eq!(std::fs::read(&kept).expect("downloaded"), b"synced before");
        assert_eq!(
            std::fs::read(&in_the_cloud).expect("still in the cloud"),
            b"synced before"
        );
    }

    #[test]
    fn an_answer_about_a_root_leaves_nothing_in_flight_and_loses_no_intent() {
        // A transfer that started before the hold belongs to the folders
        // that the profile had. When the user answers, it must not go
        // on: its end would write an index row for a file of the folder
        // before. Its intent goes back to the queue.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        // A link that carries about 31 bytes each second: an upload
        // starts and then holds at its checkpoint for as long as the
        // test needs it in flight.
        fixture.runtime.pin_link_capacity_kbps(1);
        fixture.tick(6_000);
        let slow = fixture.watch_root.join("slow.bin");
        std::fs::write(&slow, vec![7_u8; 64 * 1024]).expect("a file");
        fixture.record_local_event(&slow, FsEventKind::Created, fixture.now_ms);
        let in_flight = |fixture: &BidirectionalFixture| {
            !fixture
                .runtime
                .staged_executor
                .active_intent_ids()
                .is_empty()
        };
        let mut started = false;
        for _ in 0..10 {
            fixture.tick(1_500);
            if in_flight(&fixture) {
                started = true;
                break;
            }
        }
        assert!(started, "the upload is in flight");
        assert!(!fixture.cloud_root.join("slow.bin").exists());

        // Another folder at the path of the cloud root, and the answer.
        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
        std::fs::create_dir_all(&fixture.cloud_root).expect("empty folder");
        let mut decision = None;
        for _ in 0..30 {
            fixture.tick(6_000);
            decision = fixture
                .runtime
                .state_db()
                .open_decision(crate::root_identity::DECISION_KIND, None)
                .expect("query");
            if decision.is_some() {
                break;
            }
        }
        let decision = decision.expect("a root-replaced decision is open");
        assert!(
            in_flight(&fixture),
            "the upload is still held when the user answers"
        );
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(decision.id, "reattach", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        // The tick that applies the answer ends what was in flight. The
        // intent is in the queue again, and the same tick may start it
        // anew: against the folder of the answer.
        let report = fixture.tick(250);
        assert_eq!(report.completed_intents, 0, "{report:?}");
        assert!(
            !fixture
                .runtime
                .state_db()
                .queued_kinds_at(&slow)
                .expect("queue")
                .is_empty(),
            "the intent of the transfer is not lost"
        );
        assert_eq!(
            fixture
                .runtime
                .state_db()
                .sync_index_count()
                .expect("count"),
            0,
            "no row was written for the transfer that started before the answer"
        );
        // The transfer starts again, into the folder of the answer: its
        // staging file is there. The one that was in flight wrote into
        // the folder before.
        let staging_in_the_new_folder = |fixture: &BidirectionalFixture| {
            std::fs::read_dir(&fixture.cloud_root)
                .expect("list")
                .flatten()
                .any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(constants::provider::TEMP_FILE_PREFIX)
                })
        };
        let mut started_again = staging_in_the_new_folder(&fixture);
        for _ in 0..6 {
            if started_again {
                break;
            }
            fixture.tick(1_500);
            started_again = staging_in_the_new_folder(&fixture);
        }
        assert!(
            started_again,
            "the transfer that was in flight went on, and none started for the new folder"
        );

        // A link that carries more: the file reaches the new folder.
        fixture.runtime.pin_link_capacity_kbps(100_000);
        fixture.converge(60);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("slow.bin")).expect("uploaded"),
            vec![7_u8; 64 * 1024]
        );
        assert!(slow.is_file());
    }

    #[test]
    fn an_answer_about_a_root_that_settled_another_way_is_closed_with_no_action() {
        // An answer can wait for its turn: `recreate` needs the cloud,
        // and the device has no network. The folder comes back in that
        // time, and the profile runs. When the answer is tried again it
        // must do nothing: applied to a profile that runs, it drops the
        // index, and a deletion that the user just made comes back.
        let offline = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let switch = offline.clone();
        let mut fixture = BidirectionalFixture::new_with_provider(
            vapor_shared::SyncMode::TwoWay,
            move |provider| {
                Box::new(SwitchedProvider {
                    inner: provider,
                    signed_out: Arc::default(),
                    downloads_fail: Arc::default(),
                    device_full: Arc::default(),
                    cloud_full: Arc::default(),
                    offline: switch,
                    listings_held: Arc::default(),
                    root_calls: Arc::default(),
                    owed_copies: Arc::default(),
                })
            },
        );
        fixture.tick(6_000);
        let kept = fixture.watch_root.join("kept.txt");
        std::fs::write(&kept, b"kept").expect("seed local");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        assert!(fixture.converge(12) >= 1, "the file syncs");
        let in_the_cloud = fixture.cloud_root.join("kept.txt");
        assert!(in_the_cloud.is_file());

        // The cloud folder goes away, and the user asks for a new one
        // while the device has no network.
        let parked = fixture._temp.path().join("parked");
        std::fs::rename(&fixture.cloud_root, &parked).expect("unmount");
        let mut decision = None;
        for _ in 0..30 {
            fixture.tick(6_000);
            decision = fixture
                .runtime
                .state_db()
                .open_decision(crate::root_identity::MISSING_DECISION_KIND, None)
                .expect("query");
            if decision.is_some() {
                break;
            }
        }
        let decision = decision.expect("a root-missing decision is open");
        offline.store(true, std::sync::atomic::Ordering::SeqCst);
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(decision.id, "recreate", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        // Two tries fail, so the next one is a minute away. Each try is
        // a probe of the root that carries the answer.
        for _ in 0..8 {
            if fixture
                .runtime
                .decision_retries
                .get(&decision.id)
                .is_some_and(|retry| retry.failures == 2)
            {
                break;
            }
            fixture.tick(6_000);
        }
        let waits = constants::decision::APPLY_RETRY_SECONDS;
        let next_try = fixture.runtime.decision_retries[&decision.id].next_attempt;
        assert_eq!(fixture.runtime.decision_retries[&decision.id].failures, 2);
        assert!(!fixture.cloud_root.exists(), "nothing was made");

        // The folder comes back on its own and the network with it: the
        // profile runs, with its index.
        std::fs::rename(&parked, &fixture.cloud_root).expect("mount again");
        offline.store(false, std::sync::atomic::Ordering::SeqCst);
        let mut running = false;
        for _ in 0..4 {
            fixture.tick(6_000);
            if fixture.runtime.app().snapshot().run_state == RunState::Running {
                running = true;
                break;
            }
        }
        assert!(running, "the root that came back lifts the hold");
        assert!(
            timestamp_ms(fixture.now_ms) < next_try,
            "the answer was not tried again yet"
        );
        fixture.converge(12);

        // The user deletes the file, just before the answer has its
        // next try.
        let until_the_try = next_try
            .duration_since(timestamp_ms(fixture.now_ms))
            .expect("the try is ahead")
            .as_millis() as u64;
        assert!(until_the_try <= waits[1] * 1_000);
        std::fs::remove_file(&kept).expect("delete local");
        fixture.record_local_event(&kept, FsEventKind::Removed, fixture.now_ms);
        fixture.tick(until_the_try + 250);
        fixture.converge(30);
        assert!(
            !in_the_cloud.exists(),
            "the deletion of the user reached the cloud"
        );
        assert!(!kept.exists(), "the deleted file did not come back");
        assert!(
            fixture
                .runtime
                .state_db()
                .resolved_unapplied_decisions()
                .expect("answers")
                .is_empty(),
            "the answer is closed"
        );
    }

    #[test]
    fn reattach_of_a_cloud_folder_that_is_gone_by_then_makes_no_folder_and_asks() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let kept = fixture.watch_root.join("kept.txt");
        std::fs::write(&kept, b"kept").expect("seed local");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        // Another folder where the cloud root was: the profile asks.
        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
        std::fs::create_dir_all(&fixture.cloud_root).expect("empty folder");
        let mut decision = None;
        for _ in 0..30 {
            fixture.tick(6_000);
            decision = fixture
                .runtime
                .state_db()
                .open_decision(crate::root_identity::DECISION_KIND, None)
                .expect("query");
            if decision.is_some() {
                break;
            }
        }
        let decision = decision.expect("a root-replaced decision is open");

        // That folder goes too, and then the user answers for it.
        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(decision.id, "reattach", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        for _ in 0..5 {
            fixture.tick(6_000);
        }
        assert!(
            !fixture.cloud_root.exists(),
            "`reattach` is for a folder that is there, and makes none"
        );
        assert!(kept.is_file());
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
        assert!(
            fixture
                .runtime
                .state_db()
                .resolved_unapplied_decisions()
                .expect("answers")
                .is_empty(),
            "the answer is closed"
        );
        let missing = fixture
            .runtime
            .state_db()
            .open_decision(crate::root_identity::MISSING_DECISION_KIND, None)
            .expect("query")
            .expect("the profile asks about a root that is missing");
        assert_eq!(missing.evidence["side"], "cloud");

        // The question that fits is answered: the folder is made and
        // the device fills it.
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(missing.id, "recreate", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        for _ in 0..4 {
            fixture.tick(6_000);
        }
        fixture.converge(30);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("kept.txt")).expect("uploaded"),
            b"kept"
        );
    }

    /// Another folder is another pair of roots, so every answer that
    /// adopts one ends the confirmation of a one-way mode: the profile
    /// holds behind the one-way question, also after a stop, and the
    /// mirror runs over the new folder only after the user confirms.
    /// Each row answers every option that its question offers, so an
    /// answer that a root question offers later lands here too.
    #[test]
    fn every_answer_that_adopts_another_folder_asks_for_the_mirror_again() {
        use crate::root_identity::{
            DECISION_KIND, MISSING_DECISION_KIND, OPTION_REATTACH, OPTION_RECREATE, RootSide,
        };
        use vapor_shared::SyncMode::{PullOnly, PushOnly};
        // What takes the place of the root before the user answers.
        #[derive(Clone, Copy, Debug)]
        enum Before {
            Missing,
            Empty,
            WithItsOwnFiles,
        }
        fn with_trash(fixture: &mut BidirectionalFixture) {
            fixture.runtime.attach_trash(crate::trash::LocalTrash::new(
                "default",
                fixture._temp.path().join("trash/default"),
                crate::trash::TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            ));
        }
        // A synced profile in `mode` whose root of `side` is then
        // replaced as `before` says, with the question that it asks.
        fn asked(
            mode: vapor_shared::SyncMode,
            side: RootSide,
            before: Before,
        ) -> (BidirectionalFixture, crate::state_db::DecisionRecord) {
            let mut fixture = BidirectionalFixture::new_with_mode(mode);
            with_trash(&mut fixture);
            std::fs::write(fixture.watch_root.join("kept.txt"), b"kept").expect("seed local");
            std::fs::write(fixture.cloud_root.join("kept.txt"), b"kept").expect("seed cloud");
            fixture.tick(6_000);
            fixture.converge(12);
            let root = match side {
                RootSide::Local => fixture.watch_root.clone(),
                RootSide::Cloud => fixture.cloud_root.clone(),
            };
            std::fs::rename(&root, fixture._temp.path().join("parked")).expect("unplug");
            if !matches!(before, Before::Missing) {
                std::fs::create_dir_all(&root).expect("another folder");
            }
            if matches!(before, Before::WithItsOwnFiles) {
                std::fs::write(root.join("own.txt"), b"own").expect("own file");
                std::fs::write(root.join("kept.txt"), b"another version").expect("own version");
            }
            let kind = match before {
                Before::Missing => MISSING_DECISION_KIND,
                _ => DECISION_KIND,
            };
            assert!(
                fixture.tick_until(6_000, |fixture| fixture
                    .open_root_question(kind, side)
                    .is_some()),
                "the root question opens"
            );
            let question = fixture.open_root_question(kind, side).expect("question");
            (fixture, question)
        }
        fn files(fixture: &BidirectionalFixture) -> [[Option<Vec<u8>>; 2]; 2] {
            [&fixture.watch_root, &fixture.cloud_root]
                .map(|root| ["kept.txt", "own.txt"].map(|name| std::fs::read(root.join(name)).ok()))
        }
        fn held(fixture: &BidirectionalFixture) -> bool {
            fixture.runtime.one_way_hold.is_some()
                && fixture
                    .runtime
                    .state_db()
                    .open_decision(crate::one_way::DECISION_KIND, Some(&fixture.watch_root))
                    .expect("query")
                    .is_some()
                && fixture.runtime.app().snapshot().run_state == RunState::Error
                && fixture
                    .runtime
                    .app()
                    .snapshot()
                    .reason
                    .contains("needs your confirmation")
        }
        let mut answered = std::collections::BTreeSet::new();
        for (mode, side, before) in [
            // The source of truth is replaced by an empty folder.
            (PullOnly, RootSide::Cloud, Before::Empty),
            (PushOnly, RootSide::Local, Before::Empty),
            // The side that the mirror writes is replaced by a folder
            // with files of its own.
            (PullOnly, RootSide::Local, Before::WithItsOwnFiles),
            (PushOnly, RootSide::Cloud, Before::WithItsOwnFiles),
            // The side that the mirror writes is missing.
            (PullOnly, RootSide::Local, Before::Missing),
            (PushOnly, RootSide::Cloud, Before::Missing),
        ] {
            let mut option = 0;
            loop {
                let (mut fixture, question) = asked(mode, side, before);
                let key = question.options[option].key.clone();
                let row = format!(
                    "{before:?} {} root, {}, answer {key}",
                    side.label(),
                    mode.as_config_value()
                );
                assert!(
                    question
                        .question
                        .contains(&format!("confirm {}", mode.as_config_value())),
                    "{row}: the question says that the mode is confirmed again: {}",
                    question.question
                );
                let (source, target) = match mode {
                    PullOnly => (fixture.cloud_root.clone(), fixture.watch_root.clone()),
                    _ => (fixture.watch_root.clone(), fixture.cloud_root.clone()),
                };
                fixture
                    .runtime
                    .state_db_mut()
                    .resolve_decision(question.id, &key, timestamp_ms(fixture.now_ms))
                    .expect("answer");
                assert!(
                    fixture.tick_until(1_000, |fixture| fixture
                        .runtime
                        .state_db()
                        .decision(question.id)
                        .expect("read")
                        .is_some_and(|decision| decision.applied_at.is_some())),
                    "{row}: the answer lands"
                );
                assert!(
                    held(&fixture),
                    "{row}: the mirror runs with no confirmation"
                );
                let after_the_answer = files(&fixture);
                for _ in 0..20 {
                    fixture.tick(6_000);
                }
                assert!(held(&fixture), "{row}");
                assert_eq!(
                    files(&fixture),
                    after_the_answer,
                    "{row}: a file changed before the confirmation"
                );

                // A stop after the answer: the next start holds too.
                let mut fixture = fixture.restarted_in_the_daemon(|provider| Box::new(provider));
                with_trash(&mut fixture);
                assert!(
                    fixture.tick_until(1_000, held),
                    "{row}: the start after the answer runs the mirror"
                );
                for _ in 0..20 {
                    fixture.tick(6_000);
                }
                assert!(held(&fixture), "{row}");
                assert_eq!(
                    files(&fixture),
                    after_the_answer,
                    "{row}: a file changed after the start"
                );

                // The user confirms: the mirror runs over the new pair.
                let confirm = fixture
                    .runtime
                    .state_db()
                    .open_decision(crate::one_way::DECISION_KIND, Some(&fixture.watch_root))
                    .expect("query")
                    .expect("the one-way question");
                fixture
                    .runtime
                    .state_db_mut()
                    .resolve_decision(
                        confirm.id,
                        crate::one_way::OPTION_ENABLE,
                        timestamp_ms(fixture.now_ms),
                    )
                    .expect("confirm");
                assert!(
                    fixture.tick_until(1_000, |_| {
                        !target.join("own.txt").exists()
                            && std::fs::read(target.join("kept.txt")).ok()
                                == std::fs::read(source.join("kept.txt")).ok()
                    }),
                    "{row}: the mirror makes the target a copy of the source"
                );
                assert!(!held(&fixture), "{row}");
                answered.insert(key);
                option += 1;
                if option == question.options.len() {
                    break;
                }
            }
        }
        assert_eq!(
            answered,
            std::collections::BTreeSet::from([
                OPTION_REATTACH.to_string(),
                OPTION_RECREATE.to_string()
            ]),
            "every answer that a root question offers is in a row of this test"
        );
    }

    /// A profile that holds behind the one-way question, with the
    /// reason in its status.
    fn held_for_the_mirror(fixture: &BidirectionalFixture) -> bool {
        fixture.runtime.one_way_hold.is_some()
            && fixture
                .runtime
                .state_db()
                .open_decision(crate::one_way::DECISION_KIND, Some(&fixture.watch_root))
                .expect("query")
                .is_some()
            && fixture
                .runtime
                .app()
                .snapshot()
                .reason
                .contains("needs your confirmation")
    }

    #[test]
    fn a_cloud_folder_of_another_provider_asks_for_the_mirror_again() {
        // The confirmation names the two paths and not the provider: a
        // profile that the user moves to another provider, with the
        // same cloud path, gets another folder at its first contact.
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PushOnly);
        std::fs::write(fixture.watch_root.join("kept.txt"), b"kept").expect("seed local");
        std::fs::write(fixture.cloud_root.join("kept.txt"), b"kept").expect("seed cloud");
        fixture.tick(6_000);
        fixture.converge(12);
        // The place of another provider, where no folder is yet.
        std::fs::rename(&fixture.cloud_root, fixture._temp.path().join("parked")).expect("away");
        let cloud_root = fixture.cloud_root.display().to_string();
        fixture
            .runtime
            .state_db_mut()
            .set_state(
                constants::state::CLOUD_ROOT_PATH_KEY,
                &format!("another-provider\n{cloud_root}"),
                timestamp_ms(fixture.now_ms),
            )
            .expect("the place of another provider");
        let mut fixture = fixture.restarted_in_the_daemon(|provider| Box::new(provider));
        // The filesystem provider makes its folder when it is built;
        // the place of another provider has none.
        std::fs::remove_dir(&fixture.cloud_root).expect("no folder at the place");
        // The daemon queues the scan of the start when it composes the
        // profile.
        fixture
            .runtime
            .schedule_startup_reconcile(timestamp_ms(fixture.now_ms))
            .expect("the scan of the start");
        assert!(
            fixture.tick_until(6_000, |fixture| fixture.cloud_root.is_dir()
                && held_for_the_mirror(fixture)),
            "the first contact with the folder of another provider runs the mirror"
        );
        for _ in 0..20 {
            fixture.tick(6_000);
        }
        assert!(held_for_the_mirror(&fixture));
        assert!(
            !fixture.cloud_root.join("kept.txt").exists(),
            "the mirror ran before the confirmation"
        );
        fixture
            .runtime
            .acknowledge_one_way_mode(timestamp_ms(fixture.now_ms));
        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .cloud_root
                .join("kept.txt")
                .is_file()),
            "the confirmed mirror fills the new folder"
        );
    }

    #[test]
    fn a_one_way_question_that_cannot_be_written_holds_and_is_written_later() {
        use crate::root_identity::{DECISION_KIND, RootSide};
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PullOnly);
        std::fs::write(fixture.watch_root.join("kept.txt"), b"kept").expect("seed local");
        std::fs::write(fixture.cloud_root.join("kept.txt"), b"kept").expect("seed cloud");
        fixture.tick(6_000);
        fixture.converge(12);
        std::fs::rename(&fixture.cloud_root, fixture._temp.path().join("parked")).expect("away");
        std::fs::create_dir_all(&fixture.cloud_root).expect("an empty folder");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture
                .open_root_question(DECISION_KIND, RootSide::Cloud)
                .is_some()
        }));
        let question = fixture
            .open_root_question(DECISION_KIND, RootSide::Cloud)
            .expect("question");
        // A full drive refuses the one-way question.
        fixture.runtime.state_db_mut().fail_writes(
            "INSERT",
            "pending_decisions",
            &format!("NEW.kind = '{}'", crate::one_way::DECISION_KIND),
        );
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(
                question.id,
                crate::root_identity::OPTION_REATTACH,
                timestamp_ms(fixture.now_ms),
            )
            .expect("answer");
        assert!(fixture.tick_until(1_000, |fixture| {
            fixture
                .runtime
                .state_db()
                .decision(question.id)
                .expect("read")
                .is_some_and(|decision| decision.applied_at.is_some())
        }));
        for _ in 0..20 {
            fixture.tick(6_000);
        }
        assert!(fixture.runtime.one_way_hold.is_some(), "the profile runs");
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
        assert!(
            fixture
                .runtime
                .app()
                .snapshot()
                .reason
                .contains("could not be written"),
            "{}",
            fixture.runtime.app().snapshot().reason
        );
        assert!(
            fixture.watch_root.join("kept.txt").is_file(),
            "the mirror emptied the device with no confirmation"
        );
        // The drive has room again: the question is asked.
        fixture.runtime.state_db_mut().clear_write_faults();
        assert!(
            fixture.tick_until(1_000, held_for_the_mirror),
            "the question was never written"
        );
        assert!(fixture.watch_root.join("kept.txt").is_file());
    }

    #[test]
    fn a_path_answer_waits_while_a_root_holds_and_goes_with_the_root_answer() {
        use crate::root_identity::{DECISION_KIND, RootSide};
        let mut fixture = BidirectionalFixture::new();
        fixture.runtime.attach_trash(crate::trash::LocalTrash::new(
            "default",
            fixture._temp.path().join("trash/default"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        ));
        fixture.tick(6_000);
        fixture.converge(12);
        // A question about a path of the adopted folder.
        let notes = fixture.watch_root.join("notes");
        let asked = fixture
            .runtime
            .state_db_mut()
            .create_decision(
                crate::type_mismatch::DECISION_KIND,
                crate::state_db::DecisionScope::Path,
                Some(&notes),
                "notes is a folder here and a file in the cloud",
                &[crate::state_db::DecisionOption {
                    key: crate::type_mismatch::OPTION_PREFER_CLOUD.to_string(),
                    label: "Keep the cloud side".to_string(),
                }],
                &serde_json::json!({ "local": "directory", "cloud": "file" }),
                timestamp_ms(fixture.now_ms),
            )
            .expect("question");
        // Another folder takes the place of the local root, with a
        // folder of its own at that path.
        std::fs::rename(&fixture.watch_root, fixture._temp.path().join("parked")).expect("away");
        std::fs::create_dir_all(notes.join("deep")).expect("another folder");
        std::fs::write(notes.join("deep/own.txt"), b"own").expect("own file");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture
                .open_root_question(DECISION_KIND, RootSide::Local)
                .is_some()
        }));
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(
                asked,
                crate::type_mismatch::OPTION_PREFER_CLOUD,
                timestamp_ms(fixture.now_ms),
            )
            .expect("answer about the path");
        for _ in 0..20 {
            fixture.tick(6_000);
        }
        assert!(
            notes.join("deep/own.txt").is_file(),
            "an answer about the folder before moved a folder of the new one to the trash"
        );
        assert!(
            fixture
                .runtime
                .state_db()
                .decision(asked)
                .expect("read")
                .is_some_and(|decision| decision.applied_at.is_none()),
            "the answer about the path did not wait"
        );
        // The answer about the root closes the question about the path.
        let root = fixture
            .open_root_question(DECISION_KIND, RootSide::Local)
            .expect("question");
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(
                root.id,
                crate::root_identity::OPTION_REATTACH,
                timestamp_ms(fixture.now_ms),
            )
            .expect("answer about the root");
        assert!(fixture.tick_until(1_000, |fixture| {
            fixture
                .runtime
                .state_db()
                .decision(asked)
                .expect("read")
                .is_some_and(|decision| decision.choice.as_deref() == Some("withdrawn"))
        }));
        fixture.converge(20);
        assert!(notes.join("deep/own.txt").is_file());
    }

    #[test]
    fn a_path_answer_acts_on_nothing_in_a_local_root_that_was_swapped_since_the_last_check() {
        use crate::root_identity::{DECISION_KIND, RootSide};
        use crate::type_mismatch::{OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD};
        for choice in [OPTION_PREFER_CLOUD, OPTION_KEEP_BOTH] {
            let mut fixture = BidirectionalFixture::new();
            fixture.runtime.attach_trash(crate::trash::LocalTrash::new(
                "default",
                fixture._temp.path().join("trash/default"),
                crate::trash::TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            ));
            fixture.tick(6_000);
            fixture.converge(12);
            let notes = fixture.watch_root.join("notes");
            let asked = fixture
                .runtime
                .state_db_mut()
                .create_decision(
                    crate::type_mismatch::DECISION_KIND,
                    crate::state_db::DecisionScope::Path,
                    Some(&notes),
                    "notes is a folder here and a file in the cloud",
                    &[
                        crate::state_db::DecisionOption {
                            key: OPTION_PREFER_CLOUD.to_string(),
                            label: "Keep the cloud side".to_string(),
                        },
                        crate::state_db::DecisionOption {
                            key: OPTION_KEEP_BOTH.to_string(),
                            label: "Keep both".to_string(),
                        },
                    ],
                    &serde_json::json!({ "local": "directory", "cloud": "file" }),
                    timestamp_ms(fixture.now_ms),
                )
                .expect("question");
            // The roots were checked, and no check is due for a while.
            // Then another folder takes the place of the local root,
            // with a folder of its own at the path, and the answer
            // comes before any check saw it.
            fixture.root_check_just_ran();
            std::fs::rename(&fixture.watch_root, fixture._temp.path().join("parked"))
                .expect("away");
            std::fs::create_dir_all(notes.join("deep")).expect("another folder");
            std::fs::write(notes.join("deep/own.txt"), b"own").expect("own file");
            fixture
                .runtime
                .state_db_mut()
                .resolve_decision(asked, choice, timestamp_ms(fixture.now_ms))
                .expect("answer about the path");

            fixture.tick(250);

            let names: Vec<_> = std::fs::read_dir(&fixture.watch_root)
                .expect("read")
                .flatten()
                .map(|entry| entry.file_name())
                .collect();
            assert_eq!(
                names,
                [std::ffi::OsString::from("notes")],
                "{choice}: the answer moved a folder of another root"
            );
            assert!(notes.join("deep/own.txt").is_file(), "{choice}");
            assert!(
                fixture.runtime.trash().expect("trash").list().is_empty(),
                "{choice}"
            );
            assert!(
                fixture
                    .open_root_question(DECISION_KIND, RootSide::Local)
                    .is_none(),
                "{choice}: no hold stopped the answer, the look of this tick did"
            );
            assert!(
                fixture.runtime.decision_retries.is_empty(),
                "{choice}: an answer that waits for the root is no failed try"
            );
            // The roots are checked at once, not at the end of the
            // interval, and the hold takes the answer from there.
            for _ in 0..8 {
                fixture.tick(250);
                fixture
                    .runtime
                    .tick_waker
                    .wait_timeout(Duration::from_millis(5));
            }
            assert!(
                fixture
                    .open_root_question(DECISION_KIND, RootSide::Local)
                    .is_some(),
                "{choice}: the look that stopped the answer asked for no check"
            );
            assert!(
                fixture
                    .runtime
                    .state_db()
                    .decision(asked)
                    .expect("read")
                    .is_some_and(|decision| decision.applied_at.is_none()),
                "{choice}: the answer did not wait"
            );
            assert!(notes.join("deep/own.txt").is_file(), "{choice}");
        }
    }

    #[test]
    fn a_missing_root_asks_what_its_mode_allows() {
        use crate::root_identity::{MISSING_DECISION_KIND, RootSide};
        use vapor_shared::SyncMode::{PullOnly, PushOnly, TwoWay};
        // An empty folder that is made again is the source of truth of a
        // mirror on one side of each one-way mode, and the mirror would
        // then empty the other side: the question offers nothing there.
        for (side, mode, offers) in [
            (RootSide::Local, TwoWay, true),
            (RootSide::Local, PullOnly, true),
            (RootSide::Local, PushOnly, false),
            (RootSide::Cloud, TwoWay, true),
            (RootSide::Cloud, PullOnly, false),
            (RootSide::Cloud, PushOnly, true),
        ] {
            let row = format!("{} root, {}", side.label(), mode.as_config_value());
            let mut fixture = BidirectionalFixture::new_with_mode(mode);
            let (local_file, cloud_file) = (
                fixture.watch_root.join("kept.txt"),
                fixture.cloud_root.join("kept.txt"),
            );
            std::fs::write(&local_file, b"kept").expect("seed local");
            std::fs::write(&cloud_file, b"kept").expect("seed cloud");
            fixture.tick(6_000);
            fixture.converge(12);
            let (root, other_file) = match side {
                RootSide::Local => (fixture.watch_root.clone(), cloud_file.clone()),
                RootSide::Cloud => (fixture.cloud_root.clone(), local_file.clone()),
            };
            let parked = fixture._temp.path().join("parked");
            std::fs::rename(&root, &parked).expect("unplug");
            assert!(
                fixture.tick_until(6_000, |fixture| fixture
                    .open_root_question(MISSING_DECISION_KIND, side)
                    .is_some()),
                "{row}: a root-missing question opens"
            );
            let decision = fixture
                .open_root_question(MISSING_DECISION_KIND, side)
                .expect("question");
            let recreate = |decision: &crate::state_db::DecisionRecord| {
                decision
                    .options
                    .iter()
                    .any(|option| option.key == crate::root_identity::OPTION_RECREATE)
            };
            assert_eq!(recreate(&decision), offers, "{row}");
            assert_eq!(
                decision.question.contains("re-create it empty"),
                offers,
                "{row}: {}",
                decision.question
            );
            if offers {
                fixture
                    .runtime
                    .state_db_mut()
                    .resolve_decision(decision.id, "recreate", timestamp_ms(fixture.now_ms))
                    .expect("resolve");
                if mode != TwoWay {
                    // The new folder is another pair of roots: the
                    // mirror asks again before it fills the folder.
                    assert!(
                        fixture.tick_until(6_000, |fixture| fixture.runtime.one_way_hold.is_some()),
                        "{row}: the mirror runs with no confirmation"
                    );
                    fixture
                        .runtime
                        .acknowledge_one_way_mode(timestamp_ms(fixture.now_ms));
                }
                assert!(
                    fixture.tick_until(6_000, |fixture| fixture.runtime.app().snapshot().run_state
                        == RunState::Running),
                    "{row}: the answer lifts the hold"
                );
                fixture.converge(30);
                assert_eq!(
                    std::fs::read(root.join("kept.txt")).expect("filled"),
                    b"kept",
                    "{row}: the other side fills the folder that was made"
                );
            } else {
                assert!(
                    decision.question.contains(mode.as_config_value()),
                    "{row}: {}",
                    decision.question
                );
                // A question of another mode, or of an older build,
                // offered the answer: it still reaches the daemon.
                let offered = [crate::state_db::DecisionOption {
                    key: crate::root_identity::OPTION_RECREATE.to_string(),
                    label: "Re-create the folder".to_string(),
                }];
                let database = fixture.runtime.state_db_mut();
                database
                    .update_open_decision(
                        decision.id,
                        &decision.question,
                        &offered,
                        &decision.evidence,
                    )
                    .expect("an older question");
                database
                    .resolve_decision(decision.id, "recreate", timestamp_ms(fixture.now_ms))
                    .expect("resolve");
                for _ in 0..5 {
                    fixture.tick(6_000);
                }
                assert!(!root.exists(), "{row}: the answer made a folder");
                let asked_again = fixture
                    .open_root_question(MISSING_DECISION_KIND, side)
                    .expect("the question is open again");
                assert_eq!(asked_again.id, decision.id, "{row}");
                assert!(!recreate(&asked_again), "{row}");
                assert_eq!(
                    std::fs::read(&other_file).expect("kept"),
                    b"kept",
                    "{row}: the other side keeps its file"
                );
                // The folder comes back: the profile goes on, and the
                // question goes.
                std::fs::rename(&parked, &root).expect("plug in");
                assert!(
                    fixture.tick_until(6_000, |fixture| fixture.runtime.app().snapshot().run_state
                        == RunState::Running),
                    "{row}: the folder that is back lifts the hold"
                );
                assert!(
                    fixture
                        .open_root_question(MISSING_DECISION_KIND, side)
                        .is_none(),
                    "{row}"
                );
            }
            assert_eq!(std::fs::read(&other_file).expect("kept"), b"kept", "{row}");
        }
    }

    #[test]
    fn a_question_about_a_missing_root_follows_the_mode_and_the_path_of_the_profile() {
        use crate::root_identity::{MISSING_DECISION_KIND, RootSide};
        // A two-way profile asks with `recreate`. The user makes it
        // pull-only, and the daemon composes the profile again on the
        // same state database: the question of the other mode goes, and
        // one in the words of this mode opens. Back in two-way, it
        // offers `recreate` again.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture
                .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
                .is_some()
        }));
        let mut asked = fixture
            .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
            .expect("question");
        assert!(!asked.options.is_empty());
        // Last, another cloud folder path that names no folder, in
        // pull-only: the question about the path before goes too.
        let elsewhere = fixture._temp.path().join("elsewhere");
        for (mode, cloud_root, offers) in [
            (vapor_shared::SyncMode::PullOnly, None, false),
            (vapor_shared::SyncMode::TwoWay, None, true),
            (
                vapor_shared::SyncMode::PullOnly,
                Some(elsewhere.clone()),
                false,
            ),
        ] {
            let BidirectionalFixture {
                _temp,
                watch_root,
                cloud_root: adopted_root,
                runtime,
                feed,
                clock,
                now_ms,
                ..
            } = fixture;
            let cloud_root = cloud_root.unwrap_or(adopted_root);
            let state_db =
                DurableStateDb::open(_temp.path().join("state/vapor.sqlite")).expect("open");
            drop(runtime);
            let provider = vapor_providers::FilesystemProvider::new();
            let runtime = DaemonRuntime::build(
                SyncScope {
                    local_root: Some(watch_root.clone()),
                    cloud_root: cloud_root.to_string_lossy().into_owned(),
                    sync_mode: mode,
                },
                EventPathFilterOptions::default(),
                state_db,
                Box::new(provider),
                Arc::new(StaticMetricsSampler::default()),
                clock.clone(),
                false,
            )
            .expect("runtime");
            fixture = BidirectionalFixture {
                _temp,
                watch_root,
                cloud_root,
                runtime,
                feed,
                clock,
                now_ms,
                watched_tree: None,
            };
            fixture.tick(6_000);
            let now_asked = fixture
                .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
                .expect("the profile asks");
            assert_ne!(
                now_asked.id, asked.id,
                "{mode:?}: a question of another mode"
            );
            assert_eq!(!now_asked.options.is_empty(), offers, "{mode:?}");
            assert_eq!(
                now_asked.evidence["root"],
                fixture.cloud_root.to_string_lossy().as_ref(),
                "{mode:?}"
            );
            assert_eq!(
                fixture
                    .runtime
                    .state_db()
                    .decision(asked.id)
                    .expect("read")
                    .expect("kept")
                    .choice
                    .as_deref(),
                Some("withdrawn")
            );
            asked = now_asked;
        }
        assert!(!fixture.cloud_root.exists(), "nothing made a folder");
        assert!(!elsewhere.exists());
    }

    #[test]
    fn a_replaced_cloud_root_that_comes_back_lifts_the_hold_with_no_answer() {
        use crate::root_identity::{DECISION_KIND, RootSide};
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let names = ["a.txt", "b.txt"];
        for name in names {
            let file = fixture.watch_root.join(name);
            std::fs::write(&file, name).expect("seed");
            fixture.record_local_event(&file, FsEventKind::Created, fixture.now_ms);
        }
        fixture.converge(12);
        let rows = fixture
            .runtime
            .state_db()
            .sync_index_count()
            .expect("count");
        assert_eq!(rows, names.len());

        // Another folder at the path of the cloud root. The feed of the
        // folder that went reports each file as removed: deletions that
        // the outage queued, not the user.
        let parked = fixture._temp.path().join("parked");
        std::fs::rename(&fixture.cloud_root, &parked).expect("swap");
        std::fs::create_dir_all(&fixture.cloud_root).expect("another folder");
        for name in names {
            fixture
                .feed
                .emit_removed(fixture.cloud_root.join(name), timestamp_ms(fixture.now_ms));
        }
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture
                .open_root_question(DECISION_KIND, RootSide::Cloud)
                .is_some()
        }));
        for _ in 0..4 {
            fixture.tick(6_000);
        }

        // The adopted folder is back: no answer is needed.
        std::fs::remove_dir(&fixture.cloud_root).expect("the other folder goes");
        std::fs::rename(&parked, &fixture.cloud_root).expect("the adopted one is back");
        assert!(
            fixture.tick_until(6_000, |fixture| fixture.runtime.app().snapshot().run_state
                == RunState::Running),
            "the adopted folder lifts the hold: {}",
            fixture.runtime.app().snapshot().reason
        );
        assert!(
            fixture
                .open_root_question(DECISION_KIND, RootSide::Cloud)
                .is_none(),
            "the question goes"
        );
        assert_eq!(
            fixture
                .runtime
                .state_db()
                .sync_index_count()
                .expect("count"),
            rows,
            "the same root came back, so the index stays"
        );
        fixture.converge(30);
        for name in names {
            assert!(
                fixture.watch_root.join(name).is_file(),
                "a deletion queued by the outage ran: {name}"
            );
            assert!(fixture.cloud_root.join(name).is_file());
        }
        // And the profile syncs again.
        let after = fixture.watch_root.join("after.txt");
        std::fs::write(&after, b"after").expect("write");
        fixture.record_local_event(&after, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        assert!(fixture.cloud_root.join("after.txt").is_file());
    }

    #[test]
    fn a_cloud_root_removed_between_its_read_and_its_take_is_not_made_again() {
        use crate::root_identity::{MISSING_DECISION_KIND, RootSide};
        let (mut fixture, calls, _) =
            BidirectionalFixture::new_with_root_calls(vapor_shared::SyncMode::TwoWay);
        fixture.tick(6_000);
        let kept = fixture.watch_root.join("kept.txt");
        std::fs::write(&kept, b"kept").expect("seed");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        let adopted =
            crate::root_identity::recorded_identity(fixture.runtime.state_db(), RootSide::Cloud)
                .expect("read")
                .expect("adopted");

        // The next start: its provider holds no root yet, so the first
        // check reads the identity and then takes the root. The user
        // deletes the folder between the two.
        let removal = calls.clone();
        let cloud_root = fixture.cloud_root.clone();
        *removal.remove_after_a_read.lock().expect("removal") = Some((0, cloud_root.clone()));
        let mut fixture = fixture.restarted(move |provider| {
            Box::new(SwitchedProvider {
                inner: provider,
                signed_out: Arc::default(),
                downloads_fail: Arc::default(),
                device_full: Arc::default(),
                cloud_full: Arc::default(),
                offline: Arc::default(),
                listings_held: Arc::default(),
                root_calls: removal,
                owed_copies: Arc::default(),
            })
        });
        assert!(RootCalls::count(&calls.takes) > 0);
        assert!(
            !cloud_root.exists(),
            "the take made a folder where the root was"
        );
        assert!(
            !fixture.runtime.cloud_root_ready && fixture.runtime.root_holds.any().is_some(),
            "the start took a root that is gone"
        );
        assert!(
            fixture.tick_until(6_000, |fixture| fixture
                .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
                .is_some()),
            "the adopted root is missing: the profile waits and asks"
        );
        assert!(!cloud_root.exists());
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
        assert_eq!(
            crate::root_identity::recorded_identity(fixture.runtime.state_db(), RootSide::Cloud)
                .expect("read")
                .as_deref(),
            Some(adopted.as_str())
        );
        assert_eq!(
            std::fs::read(&kept).expect("nothing is removed on this device"),
            b"kept"
        );
    }

    #[test]
    fn a_check_takes_the_root_only_when_its_provider_does_not_hold_it() {
        let (mut fixture, calls, _) =
            BidirectionalFixture::new_with_root_calls(vapor_shared::SyncMode::TwoWay);
        let check = |fixture: &mut BidirectionalFixture| {
            let before = RootCalls::count(&calls.takes);
            fixture.tick(constants::engine::ROOT_CHECK_INTERVAL_SECONDS * 1_000);
            RootCalls::count(&calls.takes) - before
        };
        // The start took the root: the checks after it only read.
        fixture.tick(6_000);
        for _ in 0..3 {
            assert_eq!(check(&mut fixture), 0, "a check of a root that is held");
        }

        // A hold: the root goes away and comes back. The check that
        // finds it takes it again, once.
        let parked = fixture._temp.path().join("parked");
        std::fs::rename(&fixture.cloud_root, &parked).expect("unplug");
        assert!(fixture.tick_until(6_000, |fixture| fixture.runtime.root_holds.any().is_some()));
        assert!(!fixture.runtime.cloud_root_taken);
        std::fs::rename(&parked, &fixture.cloud_root).expect("plug in");
        assert!(fixture.tick_until(6_000, |fixture| fixture.runtime.root_holds.any().is_none()));
        assert!(fixture.runtime.cloud_root_taken);
        assert_eq!(check(&mut fixture), 0);

        // A refused sign-in: the next sign-in can be for another account.
        fixture
            .runtime
            .mark_sign_in_required("signed out", timestamp_ms(fixture.now_ms));
        assert!(!fixture.runtime.cloud_root_taken);

        // A profile composed again (a new provider, or another cloud
        // path, which the daemon composes the profile again for) starts
        // with a provider that holds no root.
        let restarted_calls = Arc::new(RootCalls::default());
        let handle = restarted_calls.clone();
        let mut fixture = fixture.restarted(move |provider| {
            Box::new(SwitchedProvider {
                inner: provider,
                signed_out: Arc::default(),
                downloads_fail: Arc::default(),
                device_full: Arc::default(),
                cloud_full: Arc::default(),
                offline: Arc::default(),
                listings_held: Arc::default(),
                root_calls: handle,
                owed_copies: Arc::default(),
            })
        });
        assert_eq!(
            RootCalls::count(&restarted_calls.takes),
            1,
            "the start of a profile takes the root"
        );
        assert_eq!(RootCalls::count(&restarted_calls.ensures), 0);
        fixture.tick(6_000);
        let before = RootCalls::count(&restarted_calls.takes);
        fixture.tick(constants::engine::ROOT_CHECK_INTERVAL_SECONDS * 1_000);
        assert_eq!(RootCalls::count(&restarted_calls.takes), before);
    }

    #[test]
    fn an_answer_about_the_cloud_root_never_holds_the_tick() {
        use crate::root_identity::{MISSING_DECISION_KIND, RootSide};
        let (mut fixture, calls, _) =
            BidirectionalFixture::new_with_root_calls(vapor_shared::SyncMode::TwoWay);
        fixture.tick(6_000);
        let kept = fixture.watch_root.join("kept.txt");
        std::fs::write(&kept, b"kept").expect("seed");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        fixture.on_workers(&calls);

        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture
                .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
                .is_some()
        }));
        let decision = fixture
            .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
            .expect("question");

        // The cloud answers late. The user asks for a new folder, and
        // the ticks go on while the provider holds the calls.
        calls.hold();
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(decision.id, "recreate", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        for _ in 0..20 {
            fixture.tick(6_000);
        }
        assert!(
            fixture.runtime.cloud_answer_call == Some(decision.id),
            "a probe carries the answer"
        );
        assert!(
            fixture.runtime.root_holds.any().is_some(),
            "the answer waits"
        );
        assert!(!fixture.cloud_root.exists());

        calls.release();
        assert!(
            fixture.tick_until(250, |fixture| fixture.runtime.app().snapshot().run_state
                == RunState::Running),
            "the answer lands"
        );
        assert!(fixture.tick_until(250, |fixture| fixture.cloud_root.join("kept.txt").is_file()));
        assert_eq!(
            RootCalls::count(&calls.on_the_tick_thread),
            0,
            "no call about the root ran on the tick thread"
        );
        assert!(
            fixture
                .runtime
                .state_db()
                .decision(decision.id)
                .expect("read")
                .expect("kept")
                .applied_at
                .is_some()
        );
    }

    #[test]
    fn an_answer_whose_write_fails_keeps_the_hold_and_lands_whole_later() {
        use crate::root_identity::{MISSING_DECISION_KIND, RootSide};
        // Each write of the answer, made to fail in turn: the identity
        // of the folder, the scan that merges, the record that the
        // answer was applied.
        let faults = [
            (
                "INSERT",
                "state_entries",
                format!("NEW.key = '{}'", constants::state::CLOUD_ROOT_IDENTITY_KEY),
            ),
            (
                "INSERT",
                "queue_intents",
                "NEW.kind = 'reconcile_subtree'".to_string(),
            ),
            (
                "UPDATE",
                "pending_decisions",
                "NEW.applied_at_ms IS NOT NULL".to_string(),
            ),
        ];
        for (event, table, condition) in faults {
            let case = format!("{event} {table}");
            let (mut fixture, calls, _) =
                BidirectionalFixture::new_with_root_calls(vapor_shared::SyncMode::TwoWay);
            fixture.tick(6_000);
            let kept = fixture.watch_root.join("kept.txt");
            std::fs::write(&kept, b"kept").expect("seed");
            fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
            fixture.converge(12);
            let identity = |fixture: &BidirectionalFixture| {
                crate::root_identity::recorded_identity(fixture.runtime.state_db(), RootSide::Cloud)
                    .expect("read")
            };
            let adopted = identity(&fixture);

            std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
            assert!(fixture.tick_until(6_000, |fixture| {
                fixture
                    .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
                    .is_some()
            }));
            let decision = fixture
                .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
                .expect("question");
            fixture
                .runtime
                .state_db_mut()
                .fail_writes(event, table, &condition);
            fixture
                .runtime
                .state_db_mut()
                .resolve_decision(decision.id, "recreate", timestamp_ms(fixture.now_ms))
                .expect("resolve");
            assert!(
                fixture.tick_until(250, |fixture| fixture
                    .runtime
                    .decision_retries
                    .contains_key(&decision.id)),
                "{case}: the write of the answer fails"
            );
            assert!(fixture.cloud_root.is_dir(), "{case}: the folder was made");
            assert!(
                fixture.runtime.root_holds.any().is_some(),
                "{case}: the hold stays"
            );
            assert_eq!(identity(&fixture), adopted, "{case}");
            assert_eq!(
                fixture
                    .runtime
                    .state_db()
                    .sync_index_count()
                    .expect("count"),
                1,
                "{case}: the index stays"
            );
            assert!(
                fixture
                    .runtime
                    .state_db()
                    .state(constants::state::MERGE_WITHOUT_DELETIONS_KEY)
                    .expect("read")
                    .is_none(),
                "{case}"
            );
            assert!(
                fixture
                    .runtime
                    .state_db()
                    .decision(decision.id)
                    .expect("read")
                    .expect("kept")
                    .applied_at
                    .is_none(),
                "{case}"
            );

            // The drive has room again. The answer lands whole, and
            // its provider calls are not made a second time.
            fixture.runtime.state_db_mut().clear_write_faults();
            let ensures = RootCalls::count(&calls.ensures);
            assert!(
                fixture.tick_until(1_000, |fixture| fixture.runtime.root_holds.any().is_none()),
                "{case}: the answer lands"
            );
            assert_eq!(RootCalls::count(&calls.ensures), ensures, "{case}");
            assert_ne!(identity(&fixture), adopted, "{case}");
            assert!(
                fixture
                    .runtime
                    .state_db()
                    .decision(decision.id)
                    .expect("read")
                    .expect("kept")
                    .applied_at
                    .is_some(),
                "{case}"
            );
            fixture.converge(30);
            assert_eq!(
                std::fs::read(fixture.cloud_root.join("kept.txt")).expect("uploaded"),
                b"kept",
                "{case}"
            );
            assert!(kept.is_file(), "{case}");
        }
    }

    #[test]
    fn an_answer_drops_the_scan_in_progress_and_the_word_of_a_check_before_it() {
        use crate::root_identity::{DECISION_KIND, RootSide};
        let (mut fixture, calls, listings) =
            BidirectionalFixture::new_with_root_calls(vapor_shared::SyncMode::TwoWay);
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        fixture.tick(6_000);
        let kept = fixture.watch_root.join("kept.txt");
        std::fs::write(&kept, b"kept").expect("seed");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        fixture.on_workers(&calls);

        // A scan starts, and the cloud does not answer its listing: the
        // scan spans ticks.
        listings.set(true);
        control.request_reconcile();
        assert!(fixture.tick_until(250, |fixture| fixture.runtime.reconcile_walker.is_some()));
        // Another folder takes the place of the cloud root, with a file
        // of its own, while the scan waits.
        let parked = fixture._temp.path().join("parked");
        std::fs::rename(&fixture.cloud_root, &parked).expect("swap");
        std::fs::create_dir_all(&fixture.cloud_root).expect("another folder");
        std::fs::write(fixture.cloud_root.join("theirs.txt"), b"theirs").expect("seed");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture
                .open_root_question(DECISION_KIND, RootSide::Cloud)
                .is_some()
        }));
        assert!(
            fixture.runtime.reconcile_walker.is_some(),
            "the scan of the folder before is still in progress"
        );
        let decision = fixture
            .open_root_question(DECISION_KIND, RootSide::Cloud)
            .expect("question");

        // A check of the root is on its way when the user answers.
        calls.hold();
        let probes_before = fixture.runtime.cloud_root_call.is_some();
        assert!(
            fixture.tick_until(6_000, |fixture| fixture.runtime.cloud_root_call.is_some()),
            "a check is on its way"
        );
        assert!(!probes_before || fixture.runtime.cloud_answer_call.is_none());
        assert_eq!(fixture.runtime.cloud_answer_call, None);
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(decision.id, "reattach", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        for _ in 0..4 {
            fixture.tick(250);
        }
        // That check read the root as it was before the answer. Its word
        // keeps the profile on hold, and applies no answer.
        calls.grant(1);
        assert!(
            fixture.tick_until(250, |fixture| fixture.runtime.cloud_root_call.is_none()
                || fixture.runtime.cloud_answer_call.is_some())
        );
        assert!(fixture.runtime.root_holds.any().is_some());
        assert!(
            fixture
                .runtime
                .state_db()
                .decision(decision.id)
                .expect("read")
                .expect("kept")
                .applied_at
                .is_none()
        );

        // The probe that carries the answer lands, and the answer is
        // applied: the scan of the folder before goes with it.
        calls.release();
        assert!(fixture.tick_until(250, |fixture| fixture.runtime.root_holds.any().is_none()));
        let root_listings = RootCalls::count(&calls.root_listings);
        listings.set(false);
        assert!(
            fixture.tick_until(1_000, |fixture| {
                fixture.cloud_root.join("kept.txt").is_file()
                    && fixture.watch_root.join("theirs.txt").is_file()
            }),
            "the two folders merge"
        );
        assert!(
            RootCalls::count(&calls.root_listings) > root_listings,
            "the scan of the answer lists the root again"
        );
        assert_eq!(std::fs::read(&kept).expect("kept"), b"kept");
        assert!(parked.join("kept.txt").is_file());
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0
        );
    }

    #[test]
    fn an_event_for_the_local_root_itself_never_becomes_an_intent() {
        // A local root that goes away can be reported by the watcher as
        // made or changed, not only as removed or renamed.
        for kind in [FsEventKind::Created, FsEventKind::Modified] {
            let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PushOnly);
            fixture.tick(6_000);
            let kept = fixture.watch_root.join("kept.txt");
            std::fs::write(&kept, b"kept").expect("seed");
            fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
            fixture.converge(12);
            let parked = fixture._temp.path().join("parked");
            std::fs::rename(&fixture.watch_root, &parked).expect("unplug");
            let root = fixture.watch_root.clone();
            fixture.record_local_event(&root, kind, fixture.now_ms);
            for _ in 0..4 {
                fixture.tick(1_000);
            }
            assert!(
                fixture
                    .runtime
                    .state_db()
                    .queued_kinds_at(&root)
                    .expect("queue")
                    .is_empty(),
                "{kind:?}: the root itself was queued"
            );
            std::fs::rename(&parked, &fixture.watch_root).expect("plug in");
            assert!(
                fixture.tick_until(6_000, |fixture| fixture.runtime.app().snapshot().run_state
                    == RunState::Running),
                "{kind:?}: the folder that is back lifts the hold"
            );
            fixture.converge(12);
            assert_eq!(
                fixture.runtime.state_db().failed_depth().expect("failed"),
                0,
                "{kind:?}"
            );
            assert!(fixture.cloud_root.join("kept.txt").is_file());
        }
    }

    #[test]
    fn a_one_way_profile_on_another_local_folder_asks_only_about_its_new_pair() {
        let mut fixture =
            BidirectionalFixture::unconfirmed_with_mode(vapor_shared::SyncMode::PushOnly);
        fixture.tick(6_000);
        let one_way_questions =
            |fixture: &BidirectionalFixture| -> Vec<crate::state_db::DecisionRecord> {
                fixture
                    .runtime
                    .state_db()
                    .decisions(false)
                    .expect("decisions")
                    .into_iter()
                    .filter(|decision| decision.kind == crate::one_way::DECISION_KIND)
                    .collect()
            };
        let first = one_way_questions(&fixture);
        assert_eq!(first.len(), 1, "the mirror asks first");

        // The user gives the profile another local folder before the
        // answer, and the daemon composes it again.
        let other = fixture._temp.path().join("other-local");
        std::fs::create_dir_all(&other).expect("other folder");
        let BidirectionalFixture {
            _temp,
            cloud_root,
            runtime,
            feed,
            clock,
            now_ms,
            ..
        } = fixture;
        drop(runtime);
        let runtime = DaemonRuntime::build(
            SyncScope {
                local_root: Some(other.clone()),
                cloud_root: cloud_root.to_string_lossy().into_owned(),
                sync_mode: vapor_shared::SyncMode::PushOnly,
            },
            EventPathFilterOptions::default(),
            DurableStateDb::open(_temp.path().join("state/vapor.sqlite")).expect("open"),
            Box::new(vapor_providers::FilesystemProvider::new()),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            false,
        )
        .expect("runtime");
        let watch_root = runtime.sync_scope().local_root.clone().expect("root");
        let mut fixture = BidirectionalFixture {
            _temp,
            watch_root,
            cloud_root,
            runtime,
            feed,
            clock,
            now_ms,
            watched_tree: None,
        };
        fixture.tick(6_000);
        let now = one_way_questions(&fixture);
        assert_eq!(now.len(), 1, "one question, about the pair of now: {now:?}");
        assert_eq!(now[0].path.as_deref(), Some(fixture.watch_root.as_path()));
        assert_eq!(
            fixture
                .runtime
                .state_db()
                .decision(first[0].id)
                .expect("read")
                .expect("kept")
                .choice
                .as_deref(),
            Some("withdrawn")
        );
    }

    #[test]
    fn a_stop_after_recreate_made_the_cloud_folder_finishes_the_answer_at_the_next_start() {
        use crate::root_identity::{DECISION_KIND, MISSING_DECISION_KIND, RootSide};
        let (mut fixture, _calls, _) =
            BidirectionalFixture::new_with_root_calls(vapor_shared::SyncMode::TwoWay);
        fixture.tick(6_000);
        let kept = fixture.watch_root.join("kept.txt");
        std::fs::write(&kept, b"kept").expect("seed");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture
                .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
                .is_some()
        }));
        let decision = fixture
            .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
            .expect("question");

        // The probe makes and adopts the folder, and the write that
        // records the answer does not land. Then the daemon stops: what
        // the probe adopted is gone with it.
        fixture.runtime.state_db_mut().fail_writes(
            "INSERT",
            "state_entries",
            &format!("NEW.key = '{}'", constants::state::CLOUD_ROOT_IDENTITY_KEY),
        );
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(decision.id, "recreate", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        assert!(fixture.tick_until(250, |fixture| {
            fixture.runtime.decision_retries.contains_key(&decision.id)
        }));
        assert!(
            fixture
                .cloud_root
                .join(constants::provider::ROOT_MARKER_FILE_NAME)
                .is_file(),
            "the probe made and adopted the folder"
        );
        let BidirectionalFixture {
            _temp,
            watch_root,
            cloud_root,
            runtime,
            feed,
            clock,
            now_ms,
            ..
        } = fixture;
        drop(runtime);

        // The next start, as a profile of the daemon: the first probe of
        // the cloud root runs at the first tick.
        let app = DaemonApp::new_with_clock(
            Box::new(vapor_providers::FilesystemProvider::new()),
            clock.clone(),
        );
        let runtime = DaemonRuntime::build_with_app(
            SyncScope {
                local_root: Some(watch_root.clone()),
                cloud_root: cloud_root.to_string_lossy().into_owned(),
                sync_mode: vapor_shared::SyncMode::TwoWay,
            },
            EventPathFilterOptions::default(),
            DurableStateDb::open(_temp.path().join("state/vapor.sqlite")).expect("open"),
            app,
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            Startup::DaemonProfile,
        )
        .expect("runtime");
        let mut fixture = BidirectionalFixture {
            _temp,
            watch_root,
            cloud_root,
            runtime,
            feed,
            clock,
            now_ms,
            watched_tree: None,
        };
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.app().snapshot().run_state
                == RunState::Running),
            "the start finishes the answer: {}",
            fixture.runtime.app().snapshot().reason
        );
        let answered = fixture
            .runtime
            .state_db()
            .decision(decision.id)
            .expect("read")
            .expect("kept");
        assert_eq!(answered.choice.as_deref(), Some("recreate"));
        assert!(answered.applied_at.is_some(), "the answer is applied");
        assert!(
            fixture
                .runtime
                .state_db()
                .decisions(true)
                .expect("decisions")
                .iter()
                .all(|decision| decision.kind != DECISION_KIND),
            "the start asked about the folder that the answer made"
        );
        fixture.converge(30);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("kept.txt")).expect("uploaded"),
            b"kept"
        );
        assert!(kept.is_file());
    }

    #[test]
    fn a_cloud_root_that_returns_on_its_own_releases_the_hold_without_an_answer() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let first = fixture.watch_root.join("kept.txt");
        std::fs::write(&first, b"kept").expect("seed local");
        fixture.record_local_event(&first, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        // The volume goes away and comes back with the same marker. A
        // per-directory watcher reports the file under it as removed
        // on the way out.
        let parked = fixture._temp.path().join("parked");
        std::fs::rename(&fixture.cloud_root, &parked).expect("unmount");
        fixture.feed.emit_removed(
            fixture.cloud_root.join("kept.txt"),
            timestamp_ms(fixture.now_ms),
        );
        for _ in 0..12 {
            fixture.tick(6_000);
        }
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
        assert!(
            fixture
                .runtime
                .state_db()
                .open_decision(crate::root_identity::MISSING_DECISION_KIND, None)
                .expect("query")
                .is_some()
        );
        std::fs::rename(&parked, &fixture.cloud_root).expect("mount again");
        let mut recovered = false;
        for _ in 0..30 {
            fixture.tick(6_000);
            if fixture.runtime.app().snapshot().run_state == RunState::Running {
                recovered = true;
                break;
            }
        }
        assert!(
            recovered,
            "the original root returning resumes sync on its own"
        );
        fixture.converge(30);
        assert!(
            first.is_file() && fixture.cloud_root.join("kept.txt").is_file(),
            "the removal the feed reported on the way out is the outage's, not the user's"
        );
        let closed = fixture
            .runtime
            .state_db()
            .decisions(true)
            .expect("decisions")
            .into_iter()
            .find(|decision| decision.kind == crate::root_identity::MISSING_DECISION_KIND)
            .expect("the decision is kept in history");
        assert_eq!(closed.choice.as_deref(), Some("withdrawn"));
    }

    #[test]
    fn a_cloud_root_replaced_by_an_empty_folder_asks_before_syncing() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let first = fixture.watch_root.join("kept.txt");
        std::fs::write(&first, b"kept").expect("seed local");
        fixture.record_local_event(&first, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        // A fresh, empty folder appears where the cloud root was.
        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
        std::fs::create_dir_all(&fixture.cloud_root).expect("empty folder");
        for _ in 0..12 {
            fixture.tick(6_000);
        }
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
        let decision = fixture
            .runtime
            .state_db()
            .open_decision(crate::root_identity::DECISION_KIND, None)
            .expect("query")
            .expect("a root-replaced decision is open");
        assert_eq!(decision.evidence["side"], "cloud");
        assert!(
            !fixture.cloud_root.join("kept.txt").exists(),
            "nothing is synced into a folder that was not adopted"
        );
        assert!(first.exists(), "and nothing is deleted on this device");

        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(decision.id, "reattach", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        for _ in 0..30 {
            fixture.tick(6_000);
            if fixture.runtime.app().snapshot().run_state == RunState::Running {
                break;
            }
        }
        fixture.converge(60);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("kept.txt")).expect("merged up"),
            b"kept"
        );
        assert!(
            fixture
                .cloud_root
                .join(constants::provider::ROOT_MARKER_FILE_NAME)
                .is_file(),
            "the reattached folder carries a marker now"
        );
    }

    #[test]
    fn remote_create_flows_through_download_pipeline_to_local_file() {
        let mut fixture = BidirectionalFixture::new();
        // First tick baselines the changes-feed cursor.
        fixture.tick(6_000);

        std::fs::create_dir_all(fixture.cloud_root.join("docs")).expect("dirs");
        std::fs::write(
            fixture.cloud_root.join("docs/from-cloud.txt"),
            b"cloud payload",
        )
        .expect("seed remote");
        fixture.feed.emit_created(
            fixture.cloud_root.join("docs/from-cloud.txt"),
            timestamp_ms(fixture.now_ms),
        );

        let completed = fixture.converge(12);
        assert!(completed >= 1, "download intent must complete");
        let local_target = fixture.watch_root.join("docs/from-cloud.txt");
        assert_eq!(
            std::fs::read(&local_target).expect("applied payload"),
            b"cloud payload"
        );
        assert_eq!(
            fixture.runtime.state_db().queue_depth().expect("depth"),
            0,
            "remote apply must complete durably"
        );
    }

    #[test]
    fn remote_delete_flows_through_apply_pipeline_and_removes_local_file() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline

        // Sync the file for real first (download establishes the sync
        // index); only a synced, unmodified file may be deleted by a
        // remote deletion (preservation guard).
        std::fs::write(fixture.cloud_root.join("stale.txt"), b"stale").expect("seed remote");
        fixture.feed.emit_created(
            fixture.cloud_root.join("stale.txt"),
            timestamp_ms(fixture.now_ms),
        );
        fixture.converge(12);
        let local_file = fixture.watch_root.join("stale.txt");
        assert!(local_file.exists(), "download must land first");

        std::fs::remove_file(fixture.cloud_root.join("stale.txt")).expect("cloud delete");
        fixture.feed.emit_removed(
            fixture.cloud_root.join("stale.txt"),
            timestamp_ms(fixture.now_ms),
        );
        let completed = fixture.converge(12);
        assert!(completed >= 1, "apply-remote-delete must complete");
        assert!(!local_file.exists(), "local replica must be removed");
    }

    #[test]
    fn upload_echo_from_remote_feed_is_suppressed_by_loop_prevention() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline

        // Local file → upload completes for real.
        let local_file = fixture.watch_root.join("mine.txt");
        std::fs::write(&local_file, b"my payload").expect("seed local");
        fixture.record_local_event(&local_file, FsEventKind::Created, fixture.now_ms);
        let completed = fixture.converge(12);
        assert!(completed >= 1, "upload must complete");
        let remote_file = fixture.cloud_root.join("mine.txt");
        assert!(remote_file.exists(), "upload must land remotely");

        // The remote watcher would now observe our own write: emit that
        // echo through the feed. Loop prevention must suppress it, no
        // new intents, no re-download.
        fixture
            .feed
            .emit_created(remote_file.clone(), timestamp_ms(fixture.now_ms));
        let report = fixture.tick(6_000);
        assert_eq!(
            report.remote_poll.suppressed_echoes, 1,
            "the upload echo must be suppressed, not re-applied"
        );
        assert_eq!(report.remote_poll.enqueued_intents, 0);
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);
    }

    #[test]
    fn a_cloud_deletion_is_named_in_the_timeline_with_its_cause() {
        let mut fixture = BidirectionalFixture::new();
        let timeline = crate::timeline::TimelineBuffer::new(64);
        fixture.runtime.attach_timeline(timeline.clone());
        fixture.tick(6_000); // baseline
        let local_file = fixture.watch_root.join("old-plan.txt");
        std::fs::write(&local_file, b"payload").expect("seed local");
        fixture.record_local_event(&local_file, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        std::fs::remove_file(&local_file).expect("local delete");
        fixture.record_local_event(&local_file, FsEventKind::Removed, fixture.now_ms);
        fixture.converge(12);
        assert!(!fixture.cloud_root.join("old-plan.txt").exists());

        let entries = timeline.snapshot(None);
        let entry = entries
            .iter()
            .find(|entry| entry.kind == constants::timeline::KIND_CLOUD_DELETE)
            .expect("the cloud deletion has a timeline entry");
        assert!(entry.message.contains("old-plan.txt"), "{}", entry.message);
        assert!(
            entry.message.contains("it was deleted on this device"),
            "{}",
            entry.message
        );
    }

    /// The pass of the tick and the pass that starts the intents leased
    /// in the tick both land transfers, and both report through one
    /// method: a revert counts in either.
    #[test]
    fn a_revert_that_a_pass_of_the_executor_landed_counts() {
        let mut fixture = BidirectionalFixture::new();
        let mut report = RuntimeTickReport::default();
        fixture
            .runtime
            .take_executor_report(
                crate::executor::StagedExecutorReport {
                    mirror_reverts: 1,
                    ..Default::default()
                },
                &mut report,
                timestamp_ms(fixture.now_ms),
            )
            .expect("take the report");
        assert_eq!(report.mirror_reverts, 1);
        assert_eq!(fixture.runtime.mirror_counters().0, 1);
    }

    #[test]
    fn remote_delete_echo_is_suppressed_after_local_delete_propagates() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline

        // Sync a file, then delete it locally and propagate.
        let local_file = fixture.watch_root.join("shared.txt");
        std::fs::write(&local_file, b"payload").expect("seed local");
        fixture.record_local_event(&local_file, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        assert!(fixture.cloud_root.join("shared.txt").exists());
        std::fs::remove_file(&local_file).expect("local delete");
        fixture.record_local_event(&local_file, FsEventKind::Removed, fixture.now_ms);
        let completed = fixture.converge(12);
        assert!(completed >= 1, "remote delete must complete");
        assert!(!fixture.cloud_root.join("shared.txt").exists());

        // The feed echoes the removal we caused; suppression must catch it.
        fixture.feed.emit_removed(
            fixture.cloud_root.join("shared.txt"),
            timestamp_ms(fixture.now_ms),
        );
        let report = fixture.tick(6_000);
        assert_eq!(report.remote_poll.suppressed_echoes, 1);
        assert_eq!(report.remote_poll.enqueued_intents, 0);
    }

    #[test]
    fn a_file_made_again_after_the_daemons_delete_can_be_deleted_by_the_user() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let cloud_file = fixture.cloud_root.join("again.txt");
        let local_file = fixture.watch_root.join("again.txt");
        std::fs::write(&cloud_file, b"first").expect("seed remote");
        fixture
            .feed
            .emit_created(cloud_file.clone(), timestamp_ms(fixture.now_ms));
        fixture.converge(12);
        assert!(local_file.exists(), "download must land first");

        // The cloud deletes the file; the daemon removes the local copy
        // and remembers that delete as its own for 30 s.
        std::fs::remove_file(&cloud_file).expect("cloud delete");
        fixture
            .feed
            .emit_removed(cloud_file.clone(), timestamp_ms(fixture.now_ms));
        fixture.converge(12);
        assert!(!local_file.exists(), "the local copy is removed");
        let deleted_at_ms = fixture.now_ms;

        // Inside those 30 s the user makes the file again, and it syncs.
        std::fs::write(&local_file, b"second").expect("made again");
        fixture.record_local_event(&local_file, FsEventKind::Created, fixture.now_ms);
        fixture.converge(2);
        assert_eq!(std::fs::read(&cloud_file).expect("uploaded"), b"second");

        // Then the user deletes it. That delete is the user's, not an
        // echo of the daemon's: it must reach the cloud.
        std::fs::remove_file(&local_file).expect("user delete");
        fixture.record_local_event(&local_file, FsEventKind::Removed, fixture.now_ms);
        fixture.converge(2);
        assert!(
            fixture.now_ms - deleted_at_ms
                < vapor_shared::constants::self_write_cache::DEFAULT_TTL_MILLIS,
            "the test stays inside the life of the daemon's delete record"
        );
        assert!(
            !cloud_file.exists(),
            "the user's delete was dropped as an echo of the daemon's earlier one"
        );
    }

    #[test]
    fn download_echo_from_local_watcher_is_suppressed_by_loop_prevention() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline

        // Remote create → download applies locally.
        std::fs::write(fixture.cloud_root.join("inbound.txt"), b"inbound").expect("seed remote");
        fixture.feed.emit_created(
            fixture.cloud_root.join("inbound.txt"),
            timestamp_ms(fixture.now_ms),
        );
        let completed = fixture.converge(12);
        assert!(completed >= 1, "download must complete");
        let local_target = fixture.watch_root.join("inbound.txt");
        assert!(local_target.exists());

        // The local watcher would now observe the daemon's own apply:
        // record that echo. It must be suppressed before the scheduler,
        // no upload back to the cloud.
        fixture.record_local_event(&local_target, FsEventKind::Created, fixture.now_ms);
        let mut suppressed = 0;
        for _ in 0..4 {
            let report = fixture.tick(6_000);
            suppressed += report.suppressed_local_echoes;
            if suppressed > 0 {
                break;
            }
        }
        assert_eq!(suppressed, 1, "the download echo must be suppressed");
        assert_eq!(
            fixture.runtime.state_db().queue_depth().expect("depth"),
            0,
            "no upload intent may be born from the echo"
        );
    }

    #[test]
    fn pull_only_reverts_local_edits_and_removes_local_only_files_without_uploading() {
        // Cloud is authoritative. A local edit converges
        // back to the cloud canonical, local-only content is removed,
        // and nothing is ever uploaded.
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PullOnly);
        std::fs::write(fixture.cloud_root.join("shared.txt"), b"canonical").expect("seed remote");
        std::fs::write(fixture.watch_root.join("shared.txt"), b"canonical").expect("seed local");
        fixture.tick(6_000); // baseline

        // Local divergence: an edit and a brand-new local-only file.
        std::fs::write(fixture.watch_root.join("shared.txt"), b"local tampering")
            .expect("local edit");
        fixture.record_local_event(
            &fixture.watch_root.join("shared.txt"),
            FsEventKind::Modified,
            fixture.now_ms,
        );
        std::fs::write(fixture.watch_root.join("local-only.txt"), b"L").expect("local only");
        fixture.record_local_event(
            &fixture.watch_root.join("local-only.txt"),
            FsEventKind::Created,
            fixture.now_ms,
        );

        fixture.converge(16);

        assert_eq!(
            std::fs::read(fixture.watch_root.join("shared.txt")).expect("restored"),
            b"canonical",
            "the local edit must be reverted to the cloud canonical"
        );
        assert!(
            !fixture.watch_root.join("local-only.txt").exists(),
            "local-only content must be removed in pull-only"
        );
        // The cloud side is untouched: same single file, same content.
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("shared.txt")).expect("cloud intact"),
            b"canonical"
        );
        assert!(
            !fixture.cloud_root.join("local-only.txt").exists(),
            "pull-only must never upload"
        );
        let (reverts, deletes) = fixture.runtime.mirror_counters();
        assert!(reverts >= 1, "the revert must be observable");
        assert!(deletes >= 1, "the removal must be observable");
    }

    #[test]
    fn pull_only_counts_a_revert_only_for_bytes_that_it_replaced() {
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PullOnly);
        for name in ["touched.txt", "edited.txt"] {
            std::fs::write(fixture.cloud_root.join(name), b"canonical").expect("seed remote");
            std::fs::write(fixture.watch_root.join(name), b"canonical").expect("seed local");
        }
        fixture
            .runtime
            .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
            .expect("queue a whole-scope scan");
        fixture.converge(16);
        let reverts = |fixture: &BidirectionalFixture| fixture.runtime.mirror_counters().0;
        assert_eq!(reverts(&fixture), 0, "the trees were the same");

        // A touch: the same bytes with a new time. The mirror puts the
        // file back, and nothing that it replaced differs.
        let touched = fixture.watch_root.join("touched.txt");
        let touched_at = SystemTime::now() + Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&touched)
            .expect("open")
            .set_modified(touched_at)
            .expect("touch");
        fixture.record_local_event(&touched, FsEventKind::Modified, fixture.now_ms);
        fixture.converge(16);
        let modified = std::fs::metadata(&touched)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        // A margin, so a filesystem that keeps a coarser time than the
        // touch does not pass for a file that was put back.
        assert!(
            modified + Duration::from_secs(30) < touched_at,
            "the mirror put the touched file back"
        );
        assert_eq!(std::fs::read(&touched).expect("touched"), b"canonical");
        assert_eq!(reverts(&fixture), 0, "a touch replaces no other bytes");

        // An edit: the mirror replaces other bytes, one revert.
        let edited = fixture.watch_root.join("edited.txt");
        std::fs::write(&edited, b"an edit").expect("edit");
        fixture.record_local_event(&edited, FsEventKind::Modified, fixture.now_ms);
        fixture.converge(16);
        assert_eq!(std::fs::read(&edited).expect("edited"), b"canonical");
        assert_eq!(reverts(&fixture), 1);
    }

    #[test]
    fn pull_only_removes_a_local_only_folder_without_a_folder_download() {
        // A folder created locally in pull-only is local-only content:
        // its files are removed one by one. The folder itself must
        // never become a download (a directory has no payload, and the
        // intent would retry forever, holding the queue open).
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PullOnly);
        fixture.tick(6_000); // baseline
        let folder = fixture.watch_root.join("scratch");
        std::fs::create_dir_all(&folder).expect("local folder");
        std::fs::write(folder.join("note.txt"), b"local only").expect("local file");
        fixture.record_local_event(&folder, FsEventKind::Created, fixture.now_ms);
        // The folder's event stabilizes on one tick and reports its
        // file as a fresh watcher event, which stabilizes on the next.
        for _ in 0..3 {
            fixture.tick(6_000);
        }
        fixture.converge(16);
        assert!(
            !folder.join("note.txt").exists(),
            "local-only content is removed in pull-only"
        );
        assert_eq!(
            fixture.runtime.state_db().queue_depth().expect("depth"),
            0,
            "no intent may be left retrying"
        );
        assert!(
            !fixture.cloud_root.join("scratch").exists(),
            "pull-only never uploads"
        );
    }

    #[test]
    fn pull_only_restores_a_folder_this_device_removed() {
        // Removing a synced folder locally is divergence from the cloud
        // source of truth: the files come back. The folder's own
        // vanish event reaches the queue as a download of a directory,
        // which resolves into a walk instead of a transfer that can
        // never complete.
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PullOnly);
        std::fs::create_dir_all(fixture.cloud_root.join("keep")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("keep/a.txt"), b"canonical").expect("cloud file");
        std::fs::create_dir_all(fixture.watch_root.join("keep")).expect("local folder");
        std::fs::write(fixture.watch_root.join("keep/a.txt"), b"canonical").expect("local file");
        fixture.tick(6_000); // baseline
        fixture.converge(8);

        std::fs::remove_dir_all(fixture.watch_root.join("keep")).expect("local removal");
        fixture.record_local_event(
            &fixture.watch_root.join("keep/a.txt"),
            FsEventKind::Removed,
            fixture.now_ms,
        );
        fixture.record_local_event(
            &fixture.watch_root.join("keep"),
            FsEventKind::Removed,
            fixture.now_ms,
        );
        fixture.converge(16);
        assert_eq!(
            std::fs::read(fixture.watch_root.join("keep/a.txt")).expect("restored"),
            b"canonical"
        );
        assert_eq!(
            fixture.runtime.state_db().queue_depth().expect("depth"),
            0,
            "the folder's own event must not leave a download retrying"
        );
    }

    #[test]
    fn an_in_place_cloud_append_is_not_taken_for_the_daemons_own_write() {
        // The op-id tag survives an append made in place on the cloud
        // object, so the feed reports a change carrying Vapor's own
        // op-id. The size no longer matches what the upload recorded:
        // this is another writer's edit and it must reach this device.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let local = fixture.watch_root.join("log.txt");
        std::fs::write(&local, b"line one\n").expect("seed local");
        fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
        fixture.converge(16);
        let cloud = fixture.cloud_root.join("log.txt");
        assert_eq!(std::fs::read(&cloud).expect("uploaded"), b"line one\n");

        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&cloud)
                .expect("open the cloud object");
            file.write_all(b"line two\n").expect("append in place");
        }
        fixture
            .feed
            .emit_modified(cloud.clone(), timestamp_ms(fixture.now_ms));
        fixture.converge(16);
        assert_eq!(
            std::fs::read(&local).expect("local copy"),
            b"line one\nline two\n",
            "the cloud append must reach this device"
        );
    }

    #[test]
    fn pull_only_applies_cloud_deletions_locally() {
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PullOnly);
        std::fs::write(fixture.cloud_root.join("doomed.txt"), b"x").expect("seed remote");
        std::fs::write(fixture.watch_root.join("doomed.txt"), b"x").expect("seed local");
        fixture.tick(6_000); // baseline

        std::fs::remove_file(fixture.cloud_root.join("doomed.txt")).expect("cloud delete");
        fixture.feed.emit_removed(
            fixture.cloud_root.join("doomed.txt"),
            timestamp_ms(fixture.now_ms),
        );
        fixture.converge(12);
        assert!(
            !fixture.watch_root.join("doomed.txt").exists(),
            "a cloud deletion removes the local replica"
        );
    }

    #[test]
    fn push_only_overwrites_remote_divergence_and_removes_cloud_only_files_without_downloading() {
        // Local is authoritative. Remote edits are
        // overwritten with the local canonical, cloud-only content is
        // removed, and nothing is ever downloaded or deleted locally.
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PushOnly);
        std::fs::write(fixture.cloud_root.join("shared.txt"), b"canonical").expect("seed remote");
        std::fs::write(fixture.watch_root.join("shared.txt"), b"canonical").expect("seed local");
        fixture.tick(6_000); // baseline

        // Remote divergence: a tampered edit and a cloud-only file.
        std::fs::write(fixture.cloud_root.join("shared.txt"), b"remote tampering!")
            .expect("remote edit");
        fixture.feed.emit_modified(
            fixture.cloud_root.join("shared.txt"),
            timestamp_ms(fixture.now_ms),
        );
        std::fs::write(fixture.cloud_root.join("cloud-only.txt"), b"C").expect("cloud only");
        fixture.feed.emit_created(
            fixture.cloud_root.join("cloud-only.txt"),
            timestamp_ms(fixture.now_ms),
        );

        fixture.converge(16);

        assert_eq!(
            std::fs::read(fixture.cloud_root.join("shared.txt")).expect("restored"),
            b"canonical",
            "the remote edit must be overwritten with the local canonical"
        );
        assert!(
            !fixture.cloud_root.join("cloud-only.txt").exists(),
            "cloud-only content must be removed in push-only"
        );
        assert!(
            !fixture.watch_root.join("cloud-only.txt").exists(),
            "push-only must never download"
        );
        assert_eq!(
            std::fs::read(fixture.watch_root.join("shared.txt")).expect("local intact"),
            b"canonical"
        );
        // One upload replaced the edit of the cloud. The first sync sent
        // nothing, since the cloud held the same bytes.
        let (reverts, deletes) = fixture.runtime.mirror_counters();
        assert_eq!(reverts, 1);
        assert!(deletes >= 1);
    }

    #[test]
    fn push_only_puts_back_a_spelling_that_the_cloud_changed() {
        // The cloud renames `report.txt` to `Report.txt`. On a volume
        // that folds case the two are one name, so a restore through
        // the cloud's spelling finds nothing to send, and the upload of
        // the local spelling is refused while the other one is there.
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PushOnly);
        // Past the startup scan: from here on only the watcher and the
        // feed report changes.
        for _ in 0..20 {
            fixture.tick(6_000);
        }
        std::fs::write(fixture.watch_root.join("report.txt"), b"canonical").expect("local file");
        fixture.record_local_event(
            &fixture.watch_root.join("report.txt"),
            FsEventKind::Created,
            fixture.now_ms,
        );
        fixture.converge(16);
        assert_eq!(names_in(&fixture.cloud_root), vec!["report.txt"]);
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);

        std::fs::rename(
            fixture.cloud_root.join("report.txt"),
            fixture.cloud_root.join("Report.txt"),
        )
        .expect("cloud rename");
        // What a watcher on a volume that folds case reports: both
        // spellings, and each resolves to the one file that is there.
        fixture.feed.emit_modified(
            fixture.cloud_root.join("report.txt"),
            timestamp_ms(fixture.now_ms),
        );
        fixture.feed.emit_created(
            fixture.cloud_root.join("Report.txt"),
            timestamp_ms(fixture.now_ms),
        );
        for _ in 0..30 {
            fixture.tick(1_000);
        }
        fixture.converge(24);

        assert_eq!(names_in(&fixture.cloud_root), vec!["report.txt"]);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("report.txt")).expect("cloud"),
            b"canonical"
        );
        assert_eq!(names_in(&fixture.watch_root), vec!["report.txt"]);
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0
        );
    }

    #[test]
    fn push_only_propagates_local_deletions_to_the_cloud() {
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PushOnly);
        std::fs::write(fixture.cloud_root.join("gone.txt"), b"x").expect("seed remote");
        std::fs::write(fixture.watch_root.join("gone.txt"), b"x").expect("seed local");
        fixture.tick(6_000); // baseline

        std::fs::remove_file(fixture.watch_root.join("gone.txt")).expect("local delete");
        fixture.record_local_event(
            &fixture.watch_root.join("gone.txt"),
            FsEventKind::Removed,
            fixture.now_ms,
        );
        fixture.converge(12);
        assert!(
            !fixture.cloud_root.join("gone.txt").exists(),
            "a local deletion removes the cloud copy"
        );
    }

    #[test]
    fn two_way_mode_keeps_the_one_way_gates_inert() {
        // The default mode still moves both directions and never
        // records a mirror revert/delete.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline

        std::fs::write(fixture.watch_root.join("up.txt"), b"up").expect("seed local");
        fixture.record_local_event(
            &fixture.watch_root.join("up.txt"),
            FsEventKind::Created,
            fixture.now_ms,
        );
        std::fs::write(fixture.cloud_root.join("down.txt"), b"down").expect("seed remote");
        fixture.feed.emit_created(
            fixture.cloud_root.join("down.txt"),
            timestamp_ms(fixture.now_ms),
        );

        fixture.converge(16);
        assert!(fixture.cloud_root.join("up.txt").exists());
        assert!(fixture.watch_root.join("down.txt").exists());
        assert_eq!(
            fixture.runtime.mirror_counters(),
            (0, 0),
            "two-way must never take a strict-mirror action"
        );
    }

    #[test]
    fn mode_change_mid_run_converges_by_dropping_stale_direction_intents() {
        // Intents durably enqueued under the previous mode must
        // not fire after a mode change (restart with new config). Stale
        // Upload intents complete as gated no-ops in pull-only.
        let temp = TempDir::new().expect("temp dir");
        let watch_root = temp.path().join("watch");
        let cloud_root = temp.path().join("cloud");
        std::fs::create_dir_all(&watch_root).expect("watch root");
        std::fs::create_dir_all(&cloud_root).expect("cloud root");
        let watch_root =
            vapor_shared::paths::canonicalize(&watch_root).expect("canonical watch root");
        let database_path = temp.path().join("state/vapor.sqlite");
        let local_file = watch_root.join("pending-upload.txt");
        std::fs::write(&local_file, b"was queued in two-way").expect("seed local");

        // Durably enqueue an Upload intent as a two-way daemon would
        // have, then "restart" into pull-only.
        {
            let mut state_db = DurableStateDb::open(&database_path).expect("open durable state db");
            state_db
                .enqueue_intent(&local_file, PendingIntentKind::Upload, timestamp_ms(0))
                .expect("enqueue");
        }
        let state_db = DurableStateDb::open(&database_path).expect("reopen durable state db");
        let clock = Arc::new(crate::clock::ManualClock::at_now());
        let mut runtime = DaemonRuntime::build(
            SyncScope {
                local_root: Some(watch_root.clone()),
                cloud_root: cloud_root.to_string_lossy().into_owned(),
                sync_mode: vapor_shared::SyncMode::PullOnly,
            },
            EventPathFilterOptions::default(),
            state_db,
            Box::new(vapor_providers::FilesystemProvider::new()),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            false,
        )
        .expect("runtime");
        runtime.acknowledge_one_way_mode(timestamp_ms(0));

        let mut completed = 0;
        for tick_index in 0..8 {
            clock.advance(Duration::from_millis(250));
            let report = runtime
                .tick_with_inputs(
                    timestamp_ms(250 + tick_index * 250),
                    ThrottleInputs::default(),
                )
                .expect("tick");
            completed += report.completed_intents;
            if completed > 0 {
                break;
            }
        }
        assert!(completed >= 1, "the stale intent must complete as a no-op");
        assert!(
            !cloud_root.join("pending-upload.txt").exists(),
            "the gated direction must not fire after the mode change"
        );
    }

    /// Simulates a foreign device editing a remote file: new content,
    /// and no Vapor op-id tag (foreign writers do not tag).
    fn foreign_remote_edit(fixture: &BidirectionalFixture, name: &str, content: &[u8]) {
        let remote_file = fixture.cloud_root.join(name);
        std::fs::write(&remote_file, content).expect("foreign remote edit");
        let tags = vapor_providers::tags::OpIdTagStore::new(Arc::new(
            vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host(),
        ));
        let _ = tags.remove(&remote_file);
    }

    fn files_in(directory: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .filter(|entry| entry.file_type().map(|t| t.is_file()).unwrap_or(false))
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| !name.starts_with(".vapor-tmp-"))
                    .filter(|name| !name.ends_with(".vapor-meta.json"))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// Both roots hold a different `alex.txt` written while no daemon
    /// watched; the startup scan is queued the way the composed daemon
    /// queues it at start.
    fn fixture_with_offline_divergence() -> BidirectionalFixture {
        let mut fixture = BidirectionalFixture::new();
        std::fs::write(fixture.watch_root.join("alex.txt"), b"local").expect("seed local");
        std::fs::write(fixture.cloud_root.join("alex.txt"), b"cloud").expect("seed cloud");
        fixture
            .runtime
            .schedule_startup_reconcile(timestamp_ms(fixture.now_ms))
            .expect("startup scan");
        fixture
    }

    /// Ticks under `inputs` until the divergence is a keep-both copy
    /// on both sides and the queue is empty.
    fn keeps_both_under(fixture: &mut BidirectionalFixture, inputs: ThrottleInputs) -> bool {
        for _ in 0..40 {
            fixture.clock.advance(Duration::from_secs(6));
            fixture.now_ms += 6_000;
            fixture
                .runtime
                .tick_with_inputs(timestamp_ms(fixture.now_ms), inputs)
                .expect("tick");
            let local = files_in(&fixture.watch_root);
            let cloud = files_in(&fixture.cloud_root);
            if fixture.runtime.state_db().queue_depth().expect("depth") == 0
                && local.iter().any(|name| name.starts_with("alex~conflict-"))
                && cloud.iter().any(|name| name.starts_with("alex~conflict-"))
            {
                return true;
            }
        }
        false
    }

    #[test]
    fn the_startup_scan_runs_under_each_condition_that_can_last() {
        // A device on battery, a user at the keyboard, Low Power Mode:
        // each can hold for hours. Sync gets slower. It does not stop.
        let conditions: [(&str, ThrottleInputs, vapor_shared::ThrottleState); 3] = [
            (
                "a user at the keyboard",
                ThrottleInputs {
                    user_active: true,
                    ..ThrottleInputs::default()
                },
                vapor_shared::ThrottleState::Throttled,
            ),
            (
                "battery power",
                ThrottleInputs {
                    on_battery: true,
                    ..ThrottleInputs::default()
                },
                vapor_shared::ThrottleState::Light,
            ),
            (
                "Low Power Mode",
                ThrottleInputs {
                    low_power_mode: true,
                    on_battery: true,
                    ..ThrottleInputs::default()
                },
                vapor_shared::ThrottleState::Throttled,
            ),
        ];
        for (name, inputs, state) in conditions {
            let mut fixture = fixture_with_offline_divergence();
            assert!(
                keeps_both_under(&mut fixture, inputs),
                "the scan must run under {name}; local {:?} cloud {:?}",
                files_in(&fixture.watch_root),
                files_in(&fixture.cloud_root)
            );
            assert_eq!(
                fixture.runtime.app.snapshot().throttle_state,
                state,
                "{name}"
            );
            assert_eq!(fixture.runtime.reconcile_status(), ReconcileStatus::Idle);
        }
    }

    #[test]
    fn the_memory_ceiling_reacts_to_measured_memory_and_not_to_cache_population() {
        let mut fixture = BidirectionalFixture::new();
        let timeline = crate::timeline::TimelineBuffer::new(256);
        fixture.runtime.attach_timeline(timeline.clone());
        let device = 16_u64 * 1024 * 1024 * 1024;
        let sample = |fixture: &mut BidirectionalFixture, resident: Option<u64>| {
            fixture.clock.advance(Duration::from_secs(2));
            fixture.now_ms += 2_000;
            fixture
                .runtime
                .tick_with_inputs(
                    timestamp_ms(fixture.now_ms),
                    ThrottleInputs {
                        vapor_memory_bytes: resident,
                        device_memory_bytes: resident.map(|_| device),
                        ..ThrottleInputs::default()
                    },
                )
                .expect("tick");
        };

        // A bulk of synced files fills the echo caches. With no memory
        // reading nothing is trimmed, whatever the caches hold.
        seed_synced_files(&mut fixture, 40);
        sample(&mut fixture, None);
        assert_eq!(timeline.max_entries(), 256);

        // Far over any share the ceiling can be: the caches trim.
        sample(&mut fixture, Some(device / 2));
        assert_eq!(timeline.max_entries(), 64);
        // Clearly under: restored.
        sample(&mut fixture, Some(device / 1_000));
        assert_eq!(timeline.max_entries(), 256);
    }

    #[cfg(unix)]
    #[test]
    fn a_local_root_that_cannot_be_read_is_a_run_reason_until_it_can() {
        use std::os::unix::fs::PermissionsExt;
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let root = fixture.watch_root.clone();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).expect("lock");
        if std::fs::read_dir(&root).is_ok() {
            // Running as a user that permissions do not stop.
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).ok();
            return;
        }
        fixture
            .runtime
            .schedule_startup_reconcile(timestamp_ms(fixture.now_ms))
            .expect("scan");
        for _ in 0..4 {
            fixture.tick(6_000);
        }
        let snapshot = fixture.runtime.app.snapshot().clone();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).expect("unlock");
        assert_eq!(snapshot.run_state, RunState::Error);
        assert!(
            snapshot.reason.contains("permission denied")
                && snapshot.reason.contains("Privacy & Security"),
            "the reason names the cause and where to allow it: {:?}",
            snapshot.reason
        );

        // The folder can be read again: the walk that the runtime queued
        // for it clears the reason.
        for _ in 0..200 {
            fixture.tick(60_000);
            if fixture.runtime.app.snapshot().run_state == RunState::Running {
                break;
            }
        }
        assert_eq!(fixture.runtime.app.snapshot().run_state, RunState::Running);
    }

    #[test]
    fn a_reconcile_requested_while_one_walks_gets_a_walk_of_its_own() {
        let mut fixture = BidirectionalFixture::new();
        // More folders than one slice of the walk compares.
        let folders = constants::engine::RECONCILE_DIRS_PER_SLICE_IDLE + 16;
        for index in 0..folders {
            std::fs::create_dir(fixture.watch_root.join(format!("folder-{index:03}")))
                .expect("folder");
        }
        fixture
            .runtime
            .schedule_startup_reconcile(timestamp_ms(fixture.now_ms))
            .expect("startup scan");
        // A walker that outlives a tick has folders left to compare.
        for _ in 0..10 {
            if fixture.runtime.reconcile_walker.is_some() {
                break;
            }
            fixture.tick(1_000);
        }
        assert!(
            fixture.runtime.reconcile_walker.is_some(),
            "the walk is under way"
        );

        // A file appears in the root, which the walk compared first,
        // and no watcher event tells of it. The user asks for a
        // reconcile.
        std::fs::write(
            fixture.watch_root.join("late.txt"),
            b"after the root was compared",
        )
        .expect("late file");
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        control.request_reconcile();

        fixture.converge(40);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("late.txt")).expect("uploaded"),
            b"after the root was compared",
            "the walk that was under way had passed the root; the request got a walk of its own"
        );
    }

    #[test]
    fn a_running_daemon_scans_the_whole_scope_once_a_day() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline: the day starts here
        // A file put in the cloud with no feed event, the way a lost
        // event leaves it: nothing tells the daemon about it.
        std::fs::write(fixture.cloud_root.join("missed.txt"), b"nobody said").expect("seed");
        for _ in 0..20 {
            fixture.tick(60 * 60 * 1_000);
        }
        assert!(
            !fixture.watch_root.join("missed.txt").exists(),
            "inside the day nothing looks"
        );

        for _ in 0..5 {
            fixture.tick(60 * 60 * 1_000);
        }
        fixture.converge(12);
        assert_eq!(
            std::fs::read(fixture.watch_root.join("missed.txt")).expect("found by the daily scan"),
            b"nobody said"
        );

        // One scan a day, not one a tick: the next one is a day away.
        std::fs::write(fixture.cloud_root.join("later.txt"), b"later").expect("seed");
        for _ in 0..6 {
            fixture.tick(60 * 60 * 1_000);
        }
        assert!(!fixture.watch_root.join("later.txt").exists());
    }

    #[test]
    fn critical_thermal_pressure_holds_the_startup_scan_and_says_why() {
        let mut fixture = fixture_with_offline_divergence();
        let critical = ThrottleInputs {
            thermal_pressure: crate::throttle::ThermalPressure::Critical,
            ..ThrottleInputs::default()
        };
        let mut database_writes = 0;
        for _ in 0..5 {
            fixture.clock.advance(Duration::from_secs(6));
            fixture.now_ms += 6_000;
            let report = fixture
                .runtime
                .tick_with_inputs(timestamp_ms(fixture.now_ms), critical)
                .expect("tick");
            assert!(report.started_reconcile_root.is_none());
            database_writes += report.leased_intents + report.requeued_intents;
        }
        assert_eq!(
            database_writes, 0,
            "a scan that cannot start is not leased and handed back on every tick"
        );
        match fixture.runtime.reconcile_status() {
            ReconcileStatus::Waiting { reason } => assert_eq!(
                reason, "waiting: thermal pressure is critical",
                "status must name what the scan waits for"
            ),
            other => panic!("the startup scan must report itself as waiting: {other:?}"),
        }
        assert_eq!(
            std::fs::read(fixture.watch_root.join("alex.txt")).expect("local"),
            b"local",
            "nothing may move while sync is suspended"
        );

        // The device cools down: the scan runs with no request.
        assert!(keeps_both_under(&mut fixture, ThrottleInputs::default()));
    }

    #[test]
    fn concurrent_edit_conflict_keeps_both_versions_on_both_sides() {
        // Simultaneous local + foreign remote edits of a synced
        // file resolve as keep-both: the remote canonical lands at the
        // original path, the local edit survives as a conflict copy, and
        // the copy propagates to the cloud.
        let mut fixture = BidirectionalFixture::new();
        let timeline = crate::timeline::TimelineBuffer::new(64);
        fixture.runtime.attach_timeline(timeline.clone());
        fixture.tick(6_000); // baseline

        // Establish a synced file (upload → sync index).
        let local_file = fixture.watch_root.join("doc.txt");
        std::fs::write(&local_file, b"v1 shared").expect("seed local");
        fixture.record_local_event(&local_file, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        assert!(fixture.cloud_root.join("doc.txt").exists());

        // Concurrent divergence.
        foreign_remote_edit(&fixture, "doc.txt", b"v2 from another device");
        std::fs::write(&local_file, b"v2 local edit").expect("local edit");
        fixture.record_local_event(&local_file, FsEventKind::Modified, fixture.now_ms);

        fixture.converge(24);

        // Local side: canonical carries the remote version; the local
        // edit survives in a conflict copy named per the conflict-suffix template.
        assert_eq!(
            std::fs::read(&local_file).expect("canonical"),
            b"v2 from another device"
        );
        let local_files = files_in(&fixture.watch_root);
        let conflict_name = local_files
            .iter()
            .find(|name| name.contains("~conflict-"))
            .expect("a conflict copy must exist locally");
        assert!(
            conflict_name.starts_with("doc~conflict-") && conflict_name.ends_with(".txt"),
            "conflict name must follow {{stem}}~conflict-{{device}}-{{ts}}{{ext}}: {conflict_name}"
        );
        assert_eq!(
            std::fs::read(fixture.watch_root.join(conflict_name)).expect("conflict copy"),
            b"v2 local edit",
            "the losing local edit must survive in the conflict copy"
        );
        // Cloud side: both versions present after the copy uploads.
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("doc.txt")).expect("cloud canonical"),
            b"v2 from another device"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join(conflict_name)).expect("cloud conflict copy"),
            b"v2 local edit"
        );
        assert!(fixture.runtime.conflict_count() >= 1);
        // The timeline names the file, so a notification can too.
        let entries = timeline.snapshot(None);
        let entry = entries
            .iter()
            .find(|entry| entry.kind == constants::timeline::KIND_CONFLICT)
            .expect("the conflict has a timeline entry");
        assert!(
            entry.message.ends_with("doc.txt"),
            "the conflicted file, not its copy: {}",
            entry.message
        );
    }

    #[test]
    fn a_slow_download_after_a_conflict_keeps_the_winning_version_in_the_cloud() {
        // The daemon renames the local edit to a conflict copy and
        // queues the download of the cloud version. While that
        // download is still failing, the watcher reports the rename;
        // the original path is gone at stabilization. Nothing may read
        // that as a deletion of the cloud file.
        let (fixture, downloads_fail) = BidirectionalFixture::new_with_download_switch();
        let mut fixture = fixture.watching_the_local_tree();
        fixture.tick(6_000); // baseline

        let local_file = fixture.watch_root.join("doc.txt");
        std::fs::write(&local_file, b"v1 shared").expect("seed local");
        fixture.converge(12);
        assert!(fixture.cloud_root.join("doc.txt").exists());

        downloads_fail.store(true, std::sync::atomic::Ordering::SeqCst);
        foreign_remote_edit(&fixture, "doc.txt", b"v2 from another device");
        std::fs::write(&local_file, b"v2 local edit").expect("local edit");
        // Longer than the debounce window, the settle window, and a
        // few retries of the download.
        for _ in 0..40 {
            fixture.tick(1_000);
        }
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("doc.txt")).expect("cloud canonical"),
            b"v2 from another device",
            "the version that won the conflict stays in the cloud"
        );

        downloads_fail.store(false, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..12 {
            fixture.tick(60_000);
        }
        assert_eq!(
            std::fs::read(&local_file).expect("canonical"),
            b"v2 from another device"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("doc.txt")).expect("cloud canonical"),
            b"v2 from another device"
        );
        let conflict_name = files_in(&fixture.watch_root)
            .into_iter()
            .find(|name| name.contains("~conflict-"))
            .expect("a conflict copy must exist locally");
        assert_eq!(
            std::fs::read(fixture.cloud_root.join(&conflict_name)).expect("cloud conflict copy"),
            b"v2 local edit"
        );
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0
        );
    }

    #[test]
    fn a_file_removed_and_put_back_within_seconds_stays_in_the_cloud() {
        let mut fixture = BidirectionalFixture::new().watching_the_local_tree();
        fixture.tick(6_000); // baseline

        let local_file = fixture.watch_root.join("notes.txt");
        std::fs::write(&local_file, b"keep me").expect("seed local");
        fixture.converge(12);
        assert!(fixture.cloud_root.join("notes.txt").exists());

        // Out of the folder for longer than the debounce window, back
        // before the settle window of the delete ends.
        let outside = fixture._temp.path().join("notes.txt.elsewhere");
        std::fs::rename(&local_file, &outside).expect("move out");
        for _ in 0..3 {
            fixture.tick(1_000);
        }
        std::fs::rename(&outside, &local_file).expect("move back");
        for _ in 0..30 {
            fixture.tick(1_000);
        }
        fixture.converge(12);

        assert_eq!(std::fs::read(&local_file).expect("local"), b"keep me");
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("notes.txt")).expect("cloud copy stays"),
            b"keep me"
        );
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);
    }

    fn conflict_questions(fixture: &BidirectionalFixture) -> Vec<crate::state_db::DecisionRecord> {
        fixture
            .runtime
            .state_db()
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .filter(|decision| decision.kind == constants::decision::KIND_CONFLICT)
            .collect()
    }

    /// `report.md` and one copy of it, indexed the way a synced copy is.
    fn seed_conflict(fixture: &mut BidirectionalFixture) -> (PathBuf, PathBuf) {
        let original = fixture.watch_root.join("report.md");
        let copy = fixture
            .watch_root
            .join("report~conflict-other-mac-1750000000123.md");
        std::fs::write(&original, b"the cloud's version").expect("seed original");
        std::fs::write(&copy, b"the other mac's version").expect("seed copy");
        fixture
            .runtime
            .state_db
            .set_sync_index(
                &copy,
                "hash",
                23,
                None,
                None,
                "op",
                timestamp_ms(fixture.now_ms),
            )
            .expect("index the copy");
        (original, copy)
    }

    #[test]
    fn a_file_that_only_looks_like_a_conflict_copy_is_not_asked_about() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        // No `report.txt`, and no conflict that this device resolved:
        // the name came from somewhere else.
        let lookalike = fixture
            .watch_root
            .join("report~conflict-otherdevice-1700000000000.txt");
        std::fs::write(&lookalike, b"an export of something").expect("seed");
        fixture.record_local_event(&lookalike, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        for _ in 0..6 {
            fixture.tick(6_000);
        }

        assert!(
            fixture
                .cloud_root
                .join("report~conflict-otherdevice-1700000000000.txt")
                .is_file(),
            "the file syncs like any file"
        );
        assert!(
            conflict_questions(&fixture).is_empty(),
            "{:?}",
            conflict_questions(&fixture)
        );
    }

    #[test]
    fn a_burst_shows_as_waiting_work_and_is_scanned_a_moment_after_it_ends() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let project = fixture.watch_root.join("project");
        std::fs::create_dir_all(&project).expect("dir");
        // One burst: more paths in two seconds than a folder takes
        // one by one.
        let files = constants::engine::STORM_DIRECTORY_UNIQUE_PATHS_THRESHOLD + 50;
        for index in 0..files {
            let path = project.join(format!("f{index}.txt"));
            std::fs::write(&path, format!("payload {index}")).expect("seed");
            fixture.record_local_event(&path, FsEventKind::Created, fixture.now_ms);
        }
        fixture.tick(250);

        // The changes are in no queue yet, and the status says so.
        match fixture.runtime.reconcile_status() {
            ReconcileStatus::Waiting { reason } => {
                assert!(
                    reason.contains("change(s) in project wait for one scan"),
                    "{reason}"
                );
            }
            other => panic!("a folder that waits for its scan must show: {other:?}"),
        }
        assert!(
            fixture
                .runtime
                .has_pending_work(&RuntimeTickReport::default())
        );

        // The device is idle: two seconds after the burst the scan is
        // released, long before the delay of a device in use.
        fixture.tick(2_000);
        fixture.tick(250);
        assert!(
            fixture.runtime.state_db().queue_depth().expect("depth") > 0
                || fixture.runtime.reconcile_status() != ReconcileStatus::Idle,
            "the scan of the folder started"
        );
        fixture.converge(60);
        assert_eq!(names_in(&fixture.cloud_root.join("project")).len(), files);
        assert_eq!(fixture.runtime.reconcile_status(), ReconcileStatus::Idle);
    }

    #[test]
    fn a_walk_that_waits_for_a_listing_when_its_slice_ends_goes_on_in_the_same_tick() {
        let (mut fixture, hold) = BidirectionalFixture::new_with_listing_hold();
        fixture.runtime.enable_transfer_workers(None);
        std::fs::write(fixture.watch_root.join("a.txt"), b"a").expect("seed");
        hold.set(true);
        fixture
            .runtime
            .schedule_startup_reconcile(timestamp_ms(fixture.now_ms))
            .expect("schedule");
        // The walk starts when the threads that it waits for have
        // answered.
        crate::test_wait::until("the start of the walk", || {
            if fixture.runtime.running_reconcile_intent_id.is_some() {
                return true;
            }
            fixture.tick(250);
            false
        });

        // The cloud does not answer the listing, and the slice of the
        // walk ends. The walk used none of it on this thread, so it is
        // the running reconcile again when the tick ends: the answer
        // wakes the loop, and no timer stands between the two.
        let mut yields = 0;
        for _ in 0..8 {
            let report = fixture.tick(250);
            yields += report.requeued_intents;
            assert!(
                fixture.runtime.running_reconcile_intent_id.is_some(),
                "the walk waits for the cloud as the running reconcile"
            );
        }
        assert!(yields > 0, "the slice ended while the listing was out");

        // On battery the gate has one read token, and a scan holds one.
        // A walk that took it back in the same tick would keep every
        // hash waiting until the walk ends. So there it lets go for a
        // tick, as a walk that used its slice does.
        let on_battery = |fixture: &mut BidirectionalFixture| {
            fixture.clock.advance(Duration::from_millis(250));
            fixture.now_ms += 250;
            fixture
                .runtime
                .tick_with_inputs(
                    timestamp_ms(fixture.now_ms),
                    ThrottleInputs {
                        on_battery: true,
                        ..ThrottleInputs::default()
                    },
                )
                .expect("runtime tick");
        };
        for _ in 0..40 {
            if fixture.runtime.app.snapshot().throttle_state == vapor_shared::ThrottleState::Light {
                break;
            }
            on_battery(&mut fixture);
        }
        assert_eq!(
            fixture.runtime.app.snapshot().throttle_state,
            vapor_shared::ThrottleState::Light
        );
        // Four slices pass: the first can still end on the caps of
        // the state before, and each later one ends on those of now.
        let mut let_go = false;
        for _ in 0..8 {
            on_battery(&mut fixture);
            let_go |= fixture.runtime.running_reconcile_intent_id.is_none();
        }
        assert!(let_go, "the permit is free for a tick between two slices");

        hold.set(false);
        crate::test_wait::until("the end of the walk", || {
            fixture.tick(250);
            fixture.runtime.reconcile_walker.is_none()
                && fixture.runtime.running_reconcile_intent_id.is_none()
        });
    }

    #[test]
    fn a_conflicted_file_is_one_decision_until_no_copy_is_left() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline
        let (original, copy) = seed_conflict(&mut fixture);

        fixture.tick(6_000);
        let asked = conflict_questions(&fixture);
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(asked[0].path.as_deref(), Some(original.as_path()));
        let keys = |decision: &crate::state_db::DecisionRecord| {
            decision
                .options
                .iter()
                .map(|option| option.key.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            keys(&asked[0]),
            vec!["report.md", "report~conflict-other-mac-1750000000123.md"]
        );

        // A third device's edit lands as a second copy: the same
        // question now offers three versions.
        let third = fixture
            .watch_root
            .join("report~conflict-third-mac-1750000000456.md");
        std::fs::write(&third, b"the third mac's version").expect("seed copy");
        fixture.tick(6_000);
        let grown = conflict_questions(&fixture);
        assert_eq!(grown.len(), 1, "one question per file: {grown:?}");
        assert_eq!(grown[0].id, asked[0].id, "the id the user saw stays valid");
        assert_eq!(keys(&grown[0]).len(), 3);
        assert!(
            grown[0].question.contains("all 3 versions"),
            "{}",
            grown[0].question
        );

        // Resolved by hand (the Finder, another device): the question
        // closes on its own.
        std::fs::remove_file(&copy).expect("resolve by hand");
        std::fs::remove_file(&third).expect("resolve by hand");
        fixture.tick(6_000);
        assert!(conflict_questions(&fixture).is_empty());
    }

    /// A command that died between the two renames of its answer, on a
    /// volume with no exchange, left the file under the name aside. The
    /// reopen of the question walks its folder, and only that folder,
    /// which puts the file back.
    #[test]
    fn a_conflict_answer_that_died_between_its_renames_gets_its_file_back() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline
        let folder = fixture.watch_root.join("docs");
        std::fs::create_dir_all(&folder).expect("folder");
        let original = folder.join("report.md");
        let copy = folder.join("report~conflict-other-mac-1750000000123.md");
        std::fs::write(&original, b"the cloud's version").expect("seed original");
        std::fs::write(&copy, b"the other mac's version").expect("seed copy");
        fixture
            .runtime
            .state_db
            .set_sync_index(
                &copy,
                "hash",
                23,
                None,
                None,
                "op",
                timestamp_ms(fixture.now_ms),
            )
            .expect("index the copy");
        fixture.tick(6_000);
        let id = conflict_questions(&fixture)[0].id;
        let choice = copy.file_name().unwrap().to_str().unwrap().to_string();
        fixture
            .runtime
            .state_db
            .resolve_decision(id, &choice, timestamp_ms(fixture.now_ms))
            .expect("answer");
        let aside = crate::conflict::aside_path(&original, "keep-1-1");
        std::fs::rename(&original, &aside).expect("the first rename, then the kill");

        fixture.tick(constants::conflict::ANSWER_GRACE_SECONDS * 1_000);
        assert!(conflict_questions(&fixture)[0].is_open(), "asked again");
        assert_eq!(walks_of(&fixture, &folder).len(), 1, "a walk of the folder");
        assert!(
            walks_of(&fixture, &fixture.watch_root).is_empty(),
            "no walk of everything"
        );
        fixture.converge(12);

        assert_eq!(
            std::fs::read(&original).expect("back at its name"),
            b"the cloud's version"
        );
        assert!(!aside.exists());
        assert_eq!(
            std::fs::read(&copy).expect("the copy stays"),
            b"the other mac's version"
        );
    }

    #[test]
    fn a_conflict_answer_never_applied_is_asked_again_and_the_files_stay() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline
        let (original, copy) = seed_conflict(&mut fixture);
        fixture.tick(6_000);
        let id = conflict_questions(&fixture)[0].id;
        let choice = copy.file_name().unwrap().to_str().unwrap().to_string();

        // A command that recorded the answer and died before applying it.
        fixture
            .runtime
            .state_db
            .resolve_decision(id, &choice, timestamp_ms(fixture.now_ms))
            .expect("answer");
        fixture.tick(6_000);
        let pending = fixture
            .runtime
            .state_db()
            .decision(id)
            .expect("read")
            .expect("decision");
        assert!(
            pending.resolved_at.is_some(),
            "left alone inside the grace period"
        );
        assert!(
            original.exists() && copy.exists(),
            "the daemon never moves conflict files"
        );

        fixture.tick(constants::conflict::ANSWER_GRACE_SECONDS * 1_000);
        fixture.tick(6_000);
        let reopened = fixture
            .runtime
            .state_db()
            .decision(id)
            .expect("read")
            .expect("decision");
        assert!(reopened.is_open(), "asked again: {reopened:?}");
        assert!(reopened.choice.is_none());
        assert_eq!(
            std::fs::read(&original).expect("untouched"),
            b"the cloud's version"
        );
        assert!(copy.exists());
        assert_eq!(
            conflict_questions(&fixture).len(),
            1,
            "one question, not two"
        );
    }

    #[test]
    fn delete_modify_race_resolves_for_the_modification() {
        // A remote deletion racing a local modification loses:
        // data preservation wins over deletion, deterministically, in
        // both intent orderings.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline

        let local_file = fixture.watch_root.join("contested.txt");
        std::fs::write(&local_file, b"v1").expect("seed local");
        fixture.record_local_event(&local_file, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        assert!(fixture.cloud_root.join("contested.txt").exists());

        // Remote deletes while local modifies.
        std::fs::remove_file(fixture.cloud_root.join("contested.txt")).expect("cloud delete");
        fixture.feed.emit_removed(
            fixture.cloud_root.join("contested.txt"),
            timestamp_ms(fixture.now_ms),
        );
        std::fs::write(&local_file, b"v2 modified during delete").expect("local modify");
        fixture.record_local_event(&local_file, FsEventKind::Modified, fixture.now_ms);

        fixture.converge(24);

        assert_eq!(
            std::fs::read(&local_file).expect("local survives"),
            b"v2 modified during delete",
            "the modification must survive the racing deletion"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("contested.txt"))
                .expect("modification restored remotely"),
            b"v2 modified during delete"
        );
    }

    #[test]
    fn concurrent_write_race_smoke_converges_across_runs() {
        // Happy-path race smoke: five runs alternating which side
        // wins the enqueue race; every run converges with no version
        // lost (canonical matches on both sides; the other version, when
        // divergent, survives as a conflict copy).
        for run in 0..5 {
            let mut fixture = BidirectionalFixture::new();
            fixture.tick(6_000); // baseline

            let local_file = fixture.watch_root.join("raced.txt");
            std::fs::write(&local_file, b"base").expect("seed local");
            fixture.record_local_event(&local_file, FsEventKind::Created, fixture.now_ms);
            fixture.converge(12);

            let local_content = format!("local-{run}");
            let remote_content = format!("remote-{run}");
            if run % 2 == 0 {
                std::fs::write(&local_file, &local_content).expect("local edit");
                fixture.record_local_event(&local_file, FsEventKind::Modified, fixture.now_ms);
                foreign_remote_edit(&fixture, "raced.txt", remote_content.as_bytes());
                fixture.feed.emit_modified(
                    fixture.cloud_root.join("raced.txt"),
                    timestamp_ms(fixture.now_ms),
                );
            } else {
                foreign_remote_edit(&fixture, "raced.txt", remote_content.as_bytes());
                fixture.feed.emit_modified(
                    fixture.cloud_root.join("raced.txt"),
                    timestamp_ms(fixture.now_ms),
                );
                std::fs::write(&local_file, &local_content).expect("local edit");
                fixture.record_local_event(&local_file, FsEventKind::Modified, fixture.now_ms);
            }

            fixture.converge(24);

            // Convergence: local and cloud canonicals agree.
            let local_canonical = std::fs::read(&local_file).expect("local canonical");
            let cloud_canonical =
                std::fs::read(fixture.cloud_root.join("raced.txt")).expect("cloud canonical");
            assert_eq!(
                local_canonical, cloud_canonical,
                "run {run}: both sides must converge on one canonical"
            );
            // No version lost: every written content exists somewhere.
            let mut all_contents: Vec<Vec<u8>> = files_in(&fixture.watch_root)
                .iter()
                .map(|name| std::fs::read(fixture.watch_root.join(name)).expect("read"))
                .collect();
            all_contents.extend(
                files_in(&fixture.cloud_root)
                    .iter()
                    .map(|name| std::fs::read(fixture.cloud_root.join(name)).expect("read")),
            );
            assert!(
                all_contents.iter().any(|c| c == local_content.as_bytes()),
                "run {run}: the local edit must survive somewhere"
            );
            assert!(
                all_contents.iter().any(|c| c == remote_content.as_bytes()),
                "run {run}: the remote edit must survive somewhere"
            );
        }
    }

    #[test]
    fn loop_prevention_survives_a_provider_without_xattr_support() {
        // Constraint compatibility: on filesystems without xattr
        // (FAT, network mounts), op-id tags fall back to side-files.
        // The full echo-suppression flow must still hold.
        let temp = TempDir::new().expect("temp dir");
        let watch_root = temp.path().join("watch");
        let cloud_root = temp.path().join("cloud");
        std::fs::create_dir_all(&watch_root).expect("watch root");
        std::fs::create_dir_all(&cloud_root).expect("cloud root");
        let cloud_root = vapor_shared::paths::canonicalize(&cloud_root).expect("canonical cloud");
        let state_db = DurableStateDb::open(temp.path().join("state/vapor.sqlite"))
            .expect("open durable state db");
        let clock = Arc::new(crate::clock::ManualClock::at_now());
        let no_xattr: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> = Arc::new(
            vapor_platform::fs_caps::InMemoryFilesystemCapabilities::new(
                false,
                vapor_platform::fs_caps::CaseSensitivity::Sensitive,
            ),
        );
        let (provider, feed) =
            vapor_providers::FilesystemProvider::with_manual_feed(&cloud_root, no_xattr)
                .expect("no-xattr provider");
        let mut runtime = DaemonRuntime::build(
            SyncScope {
                local_root: Some(watch_root.clone()),
                cloud_root: cloud_root.to_string_lossy().into_owned(),
                sync_mode: vapor_shared::SyncMode::TwoWay,
            },
            EventPathFilterOptions::default(),
            state_db,
            Box::new(provider),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            false,
        )
        .expect("runtime");
        let watch_root = runtime
            .sync_scope()
            .local_root
            .clone()
            .expect("normalized root");

        fn tick_once(
            runtime: &mut DaemonRuntime,
            clock: &Arc<crate::clock::ManualClock>,
            now_ms: &mut u64,
            advance: u64,
        ) -> RuntimeTickReport {
            clock.advance(Duration::from_millis(advance));
            *now_ms += advance;
            runtime
                .tick_with_inputs(timestamp_ms(*now_ms), ThrottleInputs::default())
                .expect("tick")
        }
        let mut now_ms: u64 = 0;
        tick_once(&mut runtime, &clock, &mut now_ms, 6_000); // baseline

        // Upload a local file: the remote copy gets a SIDE-FILE tag.
        let local_file = watch_root.join("side-file-mode.txt");
        std::fs::write(&local_file, b"payload").expect("seed");
        {
            let recorder = runtime.recorder.as_ref().expect("recorder");
            FsEventRecording::record_event(
                recorder.as_ref(),
                FsEventRecord {
                    path: local_file.clone(),
                    kind: FsEventKind::Created,
                    observed_at: timestamp_ms(now_ms),
                },
            );
        }
        let mut completed = 0;
        for _ in 0..12 {
            let report = tick_once(&mut runtime, &clock, &mut now_ms, 6_000);
            completed += report.completed_intents;
            if completed > 0 && runtime.state_db().queue_depth().expect("depth") == 0 {
                break;
            }
        }
        assert!(completed >= 1, "upload must complete");
        assert!(
            cloud_root
                .join("side-file-mode.txt.vapor-meta.json")
                .exists(),
            "op-id must land in a side-file when xattr is unsupported"
        );

        // The feed echo of our own upload must still be suppressed:
        // correlated through the side-file, not xattr.
        feed.emit_created(cloud_root.join("side-file-mode.txt"), timestamp_ms(now_ms));
        let report = tick_once(&mut runtime, &clock, &mut now_ms, 6_000);
        assert_eq!(
            report.remote_poll.suppressed_echoes, 1,
            "side-file op-id must still suppress the echo"
        );
        assert_eq!(runtime.state_db().queue_depth().expect("depth"), 0);
    }

    #[test]
    fn burst_of_real_uploads_drains_without_admission_serialization() {
        // Guard-rail: a burst of provider-backed uploads must
        // drain with parallel admission (planner cap 4 in Idle),
        // not one-intent-per-tick serialization. 40 files with 4-wide
        // stages should finish comfortably under 60 ticks; a regression
        // to serialized admission would need 120+.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline

        const BURST: usize = 40;
        for index in 0..BURST {
            let path = fixture.watch_root.join(format!("burst-{index}.txt"));
            std::fs::write(&path, format!("payload {index}")).expect("seed");
            fixture.record_local_event(&path, FsEventKind::Created, fixture.now_ms);
        }

        let mut completed = 0;
        let mut ticks = 0;
        for _ in 0..60 {
            ticks += 1;
            let report = fixture.tick(6_000);
            completed += report.completed_intents;
            if completed >= BURST && fixture.runtime.state_db().queue_depth().expect("depth") == 0 {
                break;
            }
        }
        assert_eq!(completed, BURST, "every upload must complete");
        assert!(
            ticks < 60,
            "burst did not drain within the tick budget ({ticks} ticks)"
        );
        for index in 0..BURST {
            assert!(
                fixture
                    .cloud_root
                    .join(format!("burst-{index}.txt"))
                    .exists(),
                "burst-{index} must land remotely"
            );
        }
    }

    #[test]
    fn bandwidth_ceiling_holds_transfers_until_tokens_refill() {
        // With a tiny link capacity the bucket grants almost nothing
        // each second, so an upload holds at its checkpoint; a link
        // that carries more lets it complete. The capacity is pinned,
        // so no probe step runs past the bucket.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline (default inputs)

        // About 31 bytes each second at the default 25%.
        fixture.runtime.pin_link_capacity_kbps(1);
        let starved_inputs = ThrottleInputs::default();
        // Sample once so the bucket takes the new rate.
        fixture.clock.advance(Duration::from_millis(6_000));
        fixture.now_ms += 6_000;
        fixture
            .runtime
            .tick_with_inputs(timestamp_ms(fixture.now_ms), starved_inputs)
            .expect("tick");

        let local_file = fixture.watch_root.join("starved.bin");
        std::fs::write(&local_file, vec![9_u8; 64 * 1024]).expect("seed 64KiB");
        fixture.record_local_event(&local_file, FsEventKind::Created, fixture.now_ms);

        // Several ticks under starvation: the payload must NOT complete
        // (a few stray bytes may trickle, the file cannot finish).
        let mut completed = 0;
        for _ in 0..6 {
            fixture.clock.advance(Duration::from_millis(1_500));
            fixture.now_ms += 1_500;
            let report = fixture
                .runtime
                .tick_with_inputs(timestamp_ms(fixture.now_ms), starved_inputs)
                .expect("tick");
            completed += report.completed_intents;
        }
        assert_eq!(completed, 0, "starved bandwidth must hold the upload");
        assert!(!fixture.cloud_root.join("starved.bin").exists());

        // A link that carries more: the transfer completes.
        fixture.runtime.pin_link_capacity_kbps(100_000);
        let restored = ThrottleInputs::default();
        for _ in 0..12 {
            fixture.clock.advance(Duration::from_millis(6_000));
            fixture.now_ms += 6_000;
            let report = fixture
                .runtime
                .tick_with_inputs(timestamp_ms(fixture.now_ms), restored)
                .expect("tick");
            completed += report.completed_intents;
            if completed > 0 {
                break;
            }
        }
        assert!(
            completed >= 1,
            "restored bandwidth must complete the upload"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("starved.bin"))
                .expect("uploaded")
                .len(),
            64 * 1024
        );
    }

    #[test]
    fn idle_boost_scales_workgate_caps_and_snaps_back_on_throttle_exit() {
        // The AlwaysIdle notifier + Idle inputs engage
        // boost; after the ramp the workgate caps exceed their base, and
        // a throttle exit snaps them back in the same sample.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);

        // Ride out the min-idle + ramp (AlwaysIdle reports a day).
        for _ in 0..8 {
            fixture.tick(6_000);
        }
        let boosted = fixture.runtime.app().workgate_snapshot();
        assert!(
            boosted.caps.planner_workers > crate::throttle::idle_concurrency(),
            "boost must raise caps above the base ({} <= {})",
            boosted.caps.planner_workers,
            crate::throttle::idle_concurrency()
        );
        let status = fixture
            .runtime
            .resources_status()
            .expect("published after first sample");
        assert_eq!(status.idle_boost.state, "active");
        assert!(status.cpu.limit_percent > 15);

        // Heavy foreign load drives the throttle out of Idle: caps
        // snap to (at most) their throttled base values immediately.
        let busy = ThrottleInputs {
            system_cpu_load_percent: 70,
            ..ThrottleInputs::default()
        };
        fixture.clock.advance(Duration::from_millis(6_000));
        fixture.now_ms += 6_000;
        fixture
            .runtime
            .tick_with_inputs(timestamp_ms(fixture.now_ms), busy)
            .expect("tick");
        let snapped = fixture.runtime.app().workgate_snapshot();
        assert!(
            snapped.caps.planner_workers <= crate::throttle::idle_concurrency(),
            "post-Idle states never run against boosted caps"
        );
        let status = fixture.runtime.resources_status().expect("still published");
        assert_eq!(status.idle_boost.state, "off");
        assert_eq!(status.cpu.limit_percent, 15);
    }

    #[test]
    fn restart_recovers_in_flight_upload_and_completes_it() {
        let temp = TempDir::new().expect("temp dir");
        let watch_root = temp.path().join("watch");
        let cloud_root = temp.path().join("cloud");
        std::fs::create_dir_all(&watch_root).expect("watch root");
        std::fs::create_dir_all(&cloud_root).expect("cloud root");
        // Durable intent paths must live under the runtime's *canonical*
        // watch root, exactly like real watcher events do.
        let watch_root =
            vapor_shared::paths::canonicalize(&watch_root).expect("canonical watch root");
        let database_path = temp.path().join("state/vapor.sqlite");
        let local_file = watch_root.join("durable.txt");
        std::fs::write(&local_file, b"survives restarts").expect("seed local");

        let sync_scope = || SyncScope {
            local_root: Some(watch_root.clone()),
            cloud_root: cloud_root.to_string_lossy().into_owned(),
            sync_mode: vapor_shared::SyncMode::TwoWay,
        };

        // First daemon: lease the intent into flight, then "crash"
        // (drop) before completing it. The lease is taken directly on
        // the durable DB: exactly the state a daemon that died between
        // leasing and completing leaves behind. (A ticking runtime
        // cannot model this window: stage chaining completes a small
        // upload within its lease tick.)
        {
            let mut state_db = DurableStateDb::open(&database_path).expect("open durable state db");
            state_db
                .enqueue_intent(&local_file, PendingIntentKind::Upload, timestamp_ms(0))
                .expect("enqueue");
            let leased = state_db
                .lease_next_ready(timestamp_ms(250))
                .expect("lease")
                .expect("intent leased");
            assert_eq!(leased.path, local_file);
            assert_eq!(state_db.leased_depth().expect("leased"), 1);
            // Dropped here with the lease still open: simulated crash.
        }

        // Second daemon on the same durable state: startup recovery
        // re-pends the lease and the pipeline completes it for real.
        let state_db = DurableStateDb::open(&database_path).expect("reopen durable state db");
        let clock = Arc::new(crate::clock::ManualClock::at_now());
        let mut runtime = DaemonRuntime::build(
            sync_scope(),
            EventPathFilterOptions::default(),
            state_db,
            Box::new(vapor_providers::FilesystemProvider::new()),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            false,
        )
        .expect("second runtime");
        assert_eq!(
            runtime.state_db().leased_depth().expect("leased"),
            0,
            "startup recovery must re-pend the orphaned lease"
        );

        // Recovery re-pends the intent at the *recovery* wall time, so
        // ticks must use the fixture clock's wall axis, not synthetic
        // 1970-based stamps.
        use crate::clock::Clock as _;
        let mut completed = 0;
        for _ in 0..12 {
            clock.advance(Duration::from_millis(250));
            clock.advance_system(Duration::from_millis(250));
            let report = runtime
                .tick_with_inputs(clock.now_system(), ThrottleInputs::default())
                .expect("tick");
            completed += report.completed_intents;
            if completed > 0 && runtime.state_db().queue_depth().expect("depth") == 0 {
                break;
            }
        }
        assert!(completed >= 1);
        assert_eq!(
            std::fs::read(cloud_root.join("durable.txt")).expect("uploaded after restart"),
            b"survives restarts"
        );
    }

    #[test]
    fn offline_same_size_edit_is_uploaded_by_the_startup_reconcile() {
        // A file synced by one daemon run is edited while no daemon is
        // running, keeping its byte count. The watcher never sees the
        // edit; only the startup reconcile can, through the mtime the
        // sync index recorded.
        let temp = TempDir::new().expect("temp dir");
        let watch_root = temp.path().join("watch");
        let cloud_root = temp.path().join("cloud");
        std::fs::create_dir_all(&watch_root).expect("watch root");
        std::fs::create_dir_all(&cloud_root).expect("cloud root");
        let watch_root =
            vapor_shared::paths::canonicalize(&watch_root).expect("canonical watch root");
        let database_path = temp.path().join("state/vapor.sqlite");
        let local_file = watch_root.join("notes.txt");
        std::fs::write(&local_file, b"version-A").expect("seed local");

        let sync_scope = || SyncScope {
            local_root: Some(watch_root.clone()),
            cloud_root: cloud_root.to_string_lossy().into_owned(),
            sync_mode: vapor_shared::SyncMode::TwoWay,
        };
        use crate::clock::Clock as _;
        let drive = |runtime: &mut DaemonRuntime, clock: &Arc<crate::clock::ManualClock>| {
            for _ in 0..400 {
                clock.advance(Duration::from_millis(250));
                clock.advance_system(Duration::from_millis(250));
                runtime
                    .tick_with_inputs(clock.now_system(), ThrottleInputs::default())
                    .expect("tick");
                if runtime.state_db().queue_depth().expect("depth") == 0
                    && runtime.state_db().leased_depth().expect("leased") == 0
                {
                    break;
                }
            }
        };

        // First run: upload the file so the sync index records its
        // size and mtime.
        {
            let mut state_db = DurableStateDb::open(&database_path).expect("open state db");
            state_db
                .enqueue_intent(&local_file, PendingIntentKind::Upload, timestamp_ms(0))
                .expect("enqueue");
            let clock = Arc::new(crate::clock::ManualClock::at_now());
            let mut runtime = DaemonRuntime::build(
                sync_scope(),
                EventPathFilterOptions::default(),
                state_db,
                Box::new(vapor_providers::FilesystemProvider::new()),
                Arc::new(StaticMetricsSampler::default()),
                clock.clone(),
                false,
            )
            .expect("first runtime");
            drive(&mut runtime, &clock);
            assert_eq!(
                std::fs::read(cloud_root.join("notes.txt")).expect("uploaded"),
                b"version-A"
            );
            let index = runtime
                .state_db()
                .sync_index(&local_file)
                .expect("index")
                .expect("indexed after upload");
            assert!(index.local_modified_at.is_some());
        }

        // Offline edit: same length, new content, mtime clearly later
        // than what the index recorded.
        std::fs::write(&local_file, b"version-B").expect("edit offline");
        let later = std::fs::metadata(&local_file)
            .expect("metadata")
            .modified()
            .expect("mtime")
            + Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&local_file)
            .expect("open for mtime")
            .set_modified(later)
            .expect("set mtime");
        assert_eq!(
            std::fs::metadata(cloud_root.join("notes.txt"))
                .expect("cloud metadata")
                .len(),
            9,
            "the edit must keep the byte count for this test to mean anything"
        );

        // Second run: the startup whole-scope reconcile must notice the
        // touched file and upload it.
        let state_db = DurableStateDb::open(&database_path).expect("reopen state db");
        let clock = Arc::new(crate::clock::ManualClock::at_now());
        let mut runtime = DaemonRuntime::build(
            sync_scope(),
            EventPathFilterOptions::default(),
            state_db,
            Box::new(vapor_providers::FilesystemProvider::new()),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            false,
        )
        .expect("second runtime");
        runtime
            .enqueue_startup_reconstruction_reconcile(clock.now_system())
            .expect("queue startup reconcile");
        drive(&mut runtime, &clock);
        assert_eq!(
            std::fs::read(cloud_root.join("notes.txt")).expect("cloud copy"),
            b"version-B",
            "the offline same-size edit must reach the cloud"
        );
    }

    /// Two daemon runs over one state DB with a gap between them where
    /// no daemon watches either side.
    pub(super) struct OfflineFixture {
        temp: TempDir,
        pub(super) watch_root: PathBuf,
        pub(super) cloud_root: PathBuf,
        database_path: PathBuf,
        /// The clock of the last start. A start comes after it in
        /// time, as a daemon that starts again does.
        last_clock: Mutex<Option<Arc<crate::clock::ManualClock>>>,
    }

    impl OfflineFixture {
        pub(super) fn new() -> Self {
            let temp = TempDir::new().expect("temp dir");
            let watch_root = temp.path().join("watch");
            let cloud_root = temp.path().join("cloud");
            std::fs::create_dir_all(&watch_root).expect("watch root");
            std::fs::create_dir_all(&cloud_root).expect("cloud root");
            let watch_root =
                vapor_shared::paths::canonicalize(&watch_root).expect("canonical watch root");
            let database_path = temp.path().join("state/vapor.sqlite");
            Self {
                temp,
                watch_root,
                cloud_root,
                database_path,
                last_clock: Mutex::new(None),
            }
        }

        /// A clock that starts after the end of the last start.
        fn clock_of_a_new_start(&self) -> Arc<crate::clock::ManualClock> {
            use crate::clock::Clock as _;
            let mut last = self.last_clock.lock().expect("lock");
            let now = SystemTime::now();
            let start = match last.as_ref() {
                Some(clock) => now.max(clock.now_system() + Duration::from_secs(1)),
                None => now,
            };
            let clock = Arc::new(crate::clock::ManualClock::new(Instant::now(), start));
            *last = Some(clock.clone());
            clock
        }

        fn scope(&self) -> SyncScope {
            SyncScope {
                local_root: Some(self.watch_root.clone()),
                cloud_root: self.cloud_root.to_string_lossy().into_owned(),
                sync_mode: vapor_shared::SyncMode::TwoWay,
            }
        }

        /// A runtime on the shared DB as the daemon starts one, with
        /// the scan of the start queued and no tick made.
        fn start(&self) -> (DaemonRuntime, Arc<crate::clock::ManualClock>) {
            self.start_in_mode(vapor_shared::SyncMode::TwoWay)
        }

        /// [`Self::start`] in `sync_mode`. Nobody confirmed a one-way
        /// mode, so such a profile holds.
        fn start_in_mode(
            &self,
            sync_mode: vapor_shared::SyncMode,
        ) -> (DaemonRuntime, Arc<crate::clock::ManualClock>) {
            use crate::clock::Clock as _;
            let clock = self.clock_of_a_new_start();
            let mut runtime = DaemonRuntime::build(
                SyncScope {
                    sync_mode,
                    ..self.scope()
                },
                EventPathFilterOptions::default(),
                DurableStateDb::open(&self.database_path).expect("open state db"),
                Box::new(vapor_providers::FilesystemProvider::new()),
                Arc::new(StaticMetricsSampler::default()),
                clock.clone(),
                false,
            )
            .expect("runtime");
            runtime
                .schedule_startup_reconcile(clock.now_system())
                .expect("queue the scan of the start");
            (runtime, clock)
        }

        /// Builds a runtime on the shared DB, schedules the startup
        /// reconcile, and drives it to quiescence.
        pub(super) fn run(&self, seed_uploads: &[&Path]) -> DaemonRuntime {
            self.run_as(vapor_shared::SyncMode::TwoWay, seed_uploads)
        }

        /// [`Self::run`] in a one-way mode that the user confirmed.
        pub(super) fn run_in_mode(&self, sync_mode: vapor_shared::SyncMode) -> DaemonRuntime {
            self.run_as(sync_mode, &[])
        }

        fn run_as(
            &self,
            sync_mode: vapor_shared::SyncMode,
            seed_uploads: &[&Path],
        ) -> DaemonRuntime {
            use crate::clock::Clock as _;
            let mut state_db = DurableStateDb::open(&self.database_path).expect("open state db");
            for path in seed_uploads {
                state_db
                    .enqueue_intent(path, PendingIntentKind::Upload, timestamp_ms(0))
                    .expect("enqueue");
            }
            let clock = self.clock_of_a_new_start();
            let mut runtime = DaemonRuntime::build(
                SyncScope {
                    sync_mode,
                    ..self.scope()
                },
                EventPathFilterOptions::default(),
                state_db,
                Box::new(vapor_providers::FilesystemProvider::new()),
                Arc::new(StaticMetricsSampler::default()),
                clock.clone(),
                false,
            )
            .expect("runtime");
            runtime.attach_trash(crate::trash::LocalTrash::new(
                "default",
                self.temp.path().join("trash/default"),
                crate::trash::TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            ));
            if sync_mode != vapor_shared::SyncMode::TwoWay {
                runtime.acknowledge_one_way_mode(clock.now_system());
            }
            runtime
                .enqueue_startup_reconstruction_reconcile(clock.now_system())
                .expect("queue startup reconcile");
            for _ in 0..400 {
                clock.advance(Duration::from_millis(250));
                clock.advance_system(Duration::from_millis(250));
                runtime
                    .tick_with_inputs(clock.now_system(), ThrottleInputs::default())
                    .expect("tick");
                if runtime.state_db().queue_depth().expect("depth") == 0
                    && runtime.state_db().leased_depth().expect("leased") == 0
                {
                    break;
                }
            }
            runtime
        }

        /// Pushes a file's mtime clearly past whatever the index saw.
        fn touch_later(path: &Path) {
            let later = std::fs::metadata(path)
                .expect("metadata")
                .modified()
                .expect("mtime")
                + Duration::from_secs(5);
            std::fs::File::options()
                .write(true)
                .open(path)
                .expect("open for mtime")
                .set_modified(later)
                .expect("set mtime");
        }
    }

    #[test]
    fn a_file_deleted_here_while_no_daemon_ran_is_deleted_in_the_cloud() {
        let fixture = OfflineFixture::new();
        let local = fixture.watch_root.join("gone.txt");
        std::fs::write(&local, b"deleted offline").expect("seed");
        let first = fixture.run(&[&local]);
        assert!(fixture.cloud_root.join("gone.txt").exists());
        drop(first);

        std::fs::remove_file(&local).expect("delete while away");
        let second = fixture.run(&[]);
        assert!(
            !fixture.cloud_root.join("gone.txt").exists(),
            "the offline deletion propagates to an unchanged cloud copy"
        );
        assert!(!local.exists(), "and is not resurrected");
        assert_eq!(second.state_db().failed_depth().expect("failed"), 0);
    }

    #[test]
    fn a_file_deleted_here_while_away_is_restored_when_the_cloud_copy_changed() {
        let fixture = OfflineFixture::new();
        let local = fixture.watch_root.join("gone.txt");
        std::fs::write(&local, b"deleted offline").expect("seed");
        drop(fixture.run(&[&local]));

        std::fs::remove_file(&local).expect("delete while away");
        let cloud = fixture.cloud_root.join("gone.txt");
        std::fs::write(&cloud, b"but edited in the cloud meanwhile").expect("cloud edit");
        OfflineFixture::touch_later(&cloud);
        drop(fixture.run(&[]));
        assert_eq!(
            std::fs::read(&local).expect("restored"),
            b"but edited in the cloud meanwhile",
            "data preservation wins over a deletion the other side outran"
        );
        assert!(cloud.exists());
    }

    #[test]
    fn a_file_deleted_here_while_away_after_an_unrecorded_upload_is_deleted_in_the_cloud() {
        // A save went up, the daemon stopped before it stored the
        // outcome, and the user deleted the file while no daemon ran.
        // The object changed since the index row, or the file is new
        // and has no row, and the record of the upload says this device
        // sent what it holds: the deletion reaches the cloud. A program
        // that kept the tag and wrote other bytes is no such upload,
        // and that file comes back.
        let another_program = Some(&b"another program wrote this"[..]);
        for (with_a_row, other_bytes) in [
            (true, None),
            (true, another_program),
            (false, None),
            (false, another_program),
        ] {
            let fixture = OfflineFixture::new();
            let local = fixture.watch_root.join("gone.txt");
            if with_a_row {
                std::fs::write(&local, b"deleted offline").expect("seed");
                drop(fixture.run(&[&local]));
            } else {
                std::fs::write(fixture.watch_root.join("seed.txt"), b"seed").expect("seed");
                drop(fixture.run(&[]));
            }

            std::fs::write(&local, b"a later save").expect("save");
            let provider = vapor_providers::FilesystemProvider::with_root(&fixture.cloud_root)
                .expect("provider");
            let remote_path = vapor_providers::RemotePath::root()
                .join("gone.txt")
                .expect("path");
            let mut upload = provider
                .begin_upload(vapor_providers::UploadRequest {
                    planned_hash: vapor_providers::PlannedHash::new(
                        vapor_providers::filesystem::hash_hex_of_file(&local).expect("hash"),
                    )
                    .expect("a hash"),
                    local_source: local.clone(),
                    remote_path: remote_path.clone(),
                    op_id: "op-lost".to_string(),
                    precondition: vapor_providers::RemotePrecondition::None,
                })
                .expect("upload");
            while !matches!(
                upload.step(u64::MAX).expect("step"),
                vapor_providers::TransferStep::Completed(_)
            ) {}
            let sent = provider.content_hash(&remote_path).expect("hash");
            {
                let mut db = DurableStateDb::open(&fixture.database_path).expect("open");
                let row = db.sync_index(&local).expect("index");
                assert_eq!(row.is_some(), with_a_row);
                let at = row.map_or_else(SystemTime::now, |row| {
                    row.updated_at + Duration::from_millis(1)
                });
                db.set_upload_record(&local, &[("op-lost".to_string(), sent)], at)
                    .expect("record");
            }
            let cloud = fixture.cloud_root.join("gone.txt");
            if let Some(other_bytes) = other_bytes {
                std::fs::write(&cloud, other_bytes).expect("a write that keeps the tag");
                OfflineFixture::touch_later(&cloud);
            }
            std::fs::remove_file(&local).expect("delete while away");

            let second = fixture.run(&[]);
            match other_bytes {
                None => {
                    assert!(
                        !cloud.exists(),
                        "an index row: {with_a_row}: the deletion reaches the cloud"
                    );
                    assert!(!local.exists(), "and the file does not come back");
                }
                Some(other_bytes) => {
                    assert_eq!(std::fs::read(&cloud).expect("kept"), other_bytes);
                    assert_eq!(std::fs::read(&local).expect("back"), other_bytes);
                }
            }
            assert_eq!(second.state_db().failed_depth().expect("failed"), 0);
        }
    }

    #[test]
    fn a_file_deleted_in_the_cloud_while_no_daemon_ran_is_removed_here_into_the_trash() {
        let fixture = OfflineFixture::new();
        let local = fixture.watch_root.join("gone.txt");
        std::fs::write(&local, b"deleted in the cloud offline").expect("seed");
        drop(fixture.run(&[&local]));

        std::fs::remove_file(fixture.cloud_root.join("gone.txt")).expect("cloud delete");
        let second = fixture.run(&[]);
        assert!(!local.exists(), "the offline cloud deletion applies here");
        assert!(
            !fixture.cloud_root.join("gone.txt").exists(),
            "and the file is not re-uploaded"
        );
        let trashed = second.trash().expect("trash").list();
        assert_eq!(trashed.len(), 1, "kept in the trash");
        assert_eq!(trashed[0].original_path, local);
    }

    #[test]
    fn a_file_deleted_in_the_cloud_while_away_is_reuploaded_when_the_local_copy_changed() {
        let fixture = OfflineFixture::new();
        let local = fixture.watch_root.join("gone.txt");
        std::fs::write(&local, b"deleted in the cloud offline").expect("seed");
        drop(fixture.run(&[&local]));

        std::fs::remove_file(fixture.cloud_root.join("gone.txt")).expect("cloud delete");
        std::fs::write(&local, b"edited here meanwhile, longer").expect("local edit");
        OfflineFixture::touch_later(&local);
        drop(fixture.run(&[]));
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("gone.txt")).expect("re-uploaded"),
            b"edited here meanwhile, longer"
        );
        assert!(local.exists());
    }

    #[test]
    fn a_merge_after_reattach_restores_instead_of_deleting() {
        let fixture = OfflineFixture::new();
        let local = fixture.watch_root.join("kept.txt");
        std::fs::write(&local, b"kept").expect("seed");
        drop(fixture.run(&[&local]));

        std::fs::remove_file(&local).expect("delete while away");
        {
            let mut db = DurableStateDb::open(&fixture.database_path).expect("open");
            db.set_state(
                constants::state::MERGE_WITHOUT_DELETIONS_KEY,
                "1",
                timestamp_ms(0),
            )
            .expect("flag");
        }
        let second = fixture.run(&[]);
        assert_eq!(
            std::fs::read(&local).expect("restored by the merge"),
            b"kept"
        );
        assert!(fixture.cloud_root.join("kept.txt").exists());
        assert!(
            second
                .state_db()
                .state(constants::state::MERGE_WITHOUT_DELETIONS_KEY)
                .expect("read")
                .is_none(),
            "the flag covers one whole-scope walk"
        );
    }

    /// A local file and a cloud directory under one name, or the
    /// reverse: the pair the walk cannot decide on its own.
    fn mismatched_pair(fixture: &OfflineFixture, local_is_dir: bool) -> PathBuf {
        let local = fixture.watch_root.join("notes");
        let cloud = fixture.cloud_root.join("notes");
        if local_is_dir {
            std::fs::create_dir_all(&local).expect("local dir");
            std::fs::write(local.join("inner.txt"), b"inside the local folder").expect("inner");
            std::fs::write(&cloud, b"the cloud file").expect("cloud file");
        } else {
            std::fs::write(&local, b"the local file").expect("local file");
            std::fs::create_dir_all(&cloud).expect("cloud dir");
            std::fs::write(cloud.join("inner.txt"), b"inside the cloud folder").expect("inner");
        }
        local
    }

    fn open_mismatch(runtime: &DaemonRuntime) -> crate::state_db::DecisionRecord {
        runtime
            .state_db()
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .find(|decision| decision.kind == crate::type_mismatch::DECISION_KIND)
            .expect("a type-mismatch decision is open")
    }

    /// A profile with `name` synced as a file, or as a folder with two
    /// files, through one offline run.
    fn offline_fixture_with_synced_entry(name: &str, as_folder: bool) -> OfflineFixture {
        let fixture = OfflineFixture::new();
        let entry = fixture.watch_root.join(name);
        if as_folder {
            std::fs::create_dir_all(&entry).expect("dir");
            std::fs::write(entry.join("one.txt"), b"one").expect("seed");
            std::fs::write(entry.join("two.txt"), b"two").expect("seed");
        } else {
            std::fs::write(&entry, b"a synced file").expect("seed");
        }
        drop(fixture.run(&[]));
        assert_eq!(names_in(&fixture.cloud_root), vec![name.to_string()]);
        fixture
    }

    fn assert_no_question_and_nothing_failed(runtime: &DaemonRuntime) {
        assert!(
            runtime
                .state_db()
                .decisions(false)
                .expect("decisions")
                .is_empty(),
            "one side made the swap: nothing to ask"
        );
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    }

    #[test]
    fn a_file_replaced_by_a_folder_on_this_device_reaches_the_cloud_with_no_question() {
        let fixture = offline_fixture_with_synced_entry("thing", false);
        let local = fixture.watch_root.join("thing");
        std::fs::remove_file(&local).expect("remove file");
        std::fs::create_dir(&local).expect("folder");
        std::fs::write(local.join("inner.txt"), b"inside").expect("inner");

        let runtime = fixture.run(&[]);

        assert_eq!(
            std::fs::read(fixture.cloud_root.join("thing/inner.txt")).expect("cloud"),
            b"inside"
        );
        assert_no_question_and_nothing_failed(&runtime);
    }

    #[test]
    fn a_folder_replaced_by_a_file_on_this_device_reaches_the_cloud_with_no_question() {
        let fixture = offline_fixture_with_synced_entry("thing", true);
        let local = fixture.watch_root.join("thing");
        std::fs::remove_dir_all(&local).expect("remove folder");
        std::fs::write(&local, b"now a file").expect("file");

        let runtime = fixture.run(&[]);

        assert_eq!(
            std::fs::read(fixture.cloud_root.join("thing")).expect("cloud"),
            b"now a file"
        );
        assert_no_question_and_nothing_failed(&runtime);
    }

    #[test]
    fn a_folder_replaced_by_a_file_in_the_cloud_reaches_this_device_with_no_question() {
        let fixture = offline_fixture_with_synced_entry("thing", true);
        let cloud = fixture.cloud_root.join("thing");
        std::fs::remove_dir_all(&cloud).expect("remove folder");
        std::fs::write(&cloud, b"now a file").expect("file");

        let runtime = fixture.run(&[]);

        assert_eq!(
            std::fs::read(fixture.watch_root.join("thing")).expect("local"),
            b"now a file"
        );
        // The two files of the folder are in the trash, not lost.
        assert_eq!(runtime.trash().expect("trash").list().len(), 2);
        assert_no_question_and_nothing_failed(&runtime);
    }

    #[cfg(unix)]
    #[test]
    fn a_download_that_waits_for_a_replaced_folder_to_empty_stays_one_queue_row() {
        use std::os::unix::fs::PermissionsExt;
        // The files of the folder cannot leave: the folder refuses a
        // change, so each removal fails and waits for its next try. The
        // download of the file that took the folder's place waits with
        // them. It must wait as the same queue row: completed and
        // queued again by a walk that it asked for itself, it is a
        // loop with no pause.
        let fixture = OfflineFixture::new();
        let folder = fixture.watch_root.join("thing");
        std::fs::create_dir_all(&folder).expect("dir");
        for index in 0..12 {
            std::fs::write(folder.join(format!("{index}.txt")), b"synced").expect("seed");
        }
        drop(fixture.run(&[]));
        let cloud = fixture.cloud_root.join("thing");
        std::fs::remove_dir_all(&cloud).expect("remove folder");
        std::fs::write(&cloud, b"now a file").expect("file");
        let allow_changes = |allowed: bool| {
            let mode = if allowed { 0o755 } else { 0o555 };
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode))
                .expect("permissions");
        };
        allow_changes(false);
        if std::fs::write(folder.join("probe"), b"").is_ok() {
            // Running as a user that permissions do not stop.
            allow_changes(true);
            return;
        }

        let waiting_download = |runtime: &DaemonRuntime| {
            runtime
                .state_db()
                .list_queue_intents(100)
                .expect("queue")
                .into_iter()
                .find(|intent| intent.kind == PendingIntentKind::Download && intent.path == folder)
                .map(|intent| intent.id)
        };
        let first = fixture.run(&[]);
        let files_left = names_in(&folder).len();
        let row = waiting_download(&first);
        drop(first);
        let second = fixture.run(&[]);
        let row_after_a_restart = waiting_download(&second);
        allow_changes(true);
        assert_eq!(files_left, 12, "the files cannot leave");
        let row = row.expect("the download waits");
        assert_eq!(
            row_after_a_restart,
            Some(row),
            "the same row waits; it was not completed and queued again"
        );
    }

    #[test]
    fn a_file_replaced_by_a_folder_in_the_cloud_reaches_this_device_with_no_question() {
        let fixture = offline_fixture_with_synced_entry("thing", false);
        let cloud = fixture.cloud_root.join("thing");
        std::fs::remove_file(&cloud).expect("remove file");
        std::fs::create_dir(&cloud).expect("folder");
        std::fs::write(cloud.join("inner.txt"), b"inside").expect("inner");

        let runtime = fixture.run(&[]);

        assert_eq!(
            std::fs::read(fixture.watch_root.join("thing/inner.txt")).expect("local"),
            b"inside"
        );
        assert_eq!(runtime.trash().expect("trash").list().len(), 1);
        assert_no_question_and_nothing_failed(&runtime);
    }

    #[test]
    fn a_swap_on_one_side_with_an_edit_on_the_other_is_a_question() {
        let fixture = offline_fixture_with_synced_entry("thing", false);
        // This device swaps the file for a folder, and the cloud file
        // changes: both sides moved.
        let local = fixture.watch_root.join("thing");
        std::fs::remove_file(&local).expect("remove file");
        std::fs::create_dir(&local).expect("folder");
        std::fs::write(local.join("inner.txt"), b"inside").expect("inner");
        std::fs::write(
            fixture.cloud_root.join("thing"),
            b"edited in the cloud, longer",
        )
        .expect("cloud edit");

        let runtime = fixture.run(&[]);

        let decision = open_mismatch(&runtime);
        assert_eq!(decision.path.as_deref(), Some(local.as_path()));
        assert!(local.join("inner.txt").is_file(), "nothing is touched");
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("thing")).expect("cloud"),
            b"edited in the cloud, longer"
        );
    }

    #[test]
    fn a_folder_tree_removed_while_away_leaves_no_empty_folders_in_the_cloud() {
        let fixture = OfflineFixture::new();
        for name in [
            "proj/a/b/deep.txt",
            "proj/a/mid.txt",
            "proj/top.txt",
            "keep.txt",
        ] {
            let path = fixture.watch_root.join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            std::fs::write(&path, name).expect("seed");
        }
        drop(fixture.run(&[]));
        assert!(fixture.cloud_root.join("proj/a/b/deep.txt").is_file());
        // Another device added a file to the tree; this one never saw it.
        std::fs::write(
            fixture.cloud_root.join("proj/a/theirs.txt"),
            b"not mine to delete",
        )
        .expect("cloud-only file");

        std::fs::remove_dir_all(fixture.watch_root.join("proj")).expect("rm -rf");
        let runtime = fixture.run(&[]);

        // The files this device synced are gone, with the folders they
        // left empty. The file it never compared is kept, on both
        // sides, and so is the folder chain that holds it.
        assert!(!fixture.cloud_root.join("proj/a/b").exists());
        assert!(!fixture.cloud_root.join("proj/top.txt").exists());
        assert_eq!(names_in(&fixture.cloud_root.join("proj")), vec!["a"]);
        assert_eq!(
            names_in(&fixture.cloud_root.join("proj/a")),
            vec!["theirs.txt"]
        );
        assert_eq!(
            std::fs::read(fixture.watch_root.join("proj/a/theirs.txt")).expect("kept here too"),
            b"not mine to delete"
        );
        assert!(fixture.cloud_root.join("keep.txt").is_file());
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    }

    #[test]
    fn a_type_mismatch_asks_once_and_touches_nothing() {
        let fixture = OfflineFixture::new();
        let local = mismatched_pair(&fixture, false);
        let runtime = fixture.run(&[]);
        let decision = open_mismatch(&runtime);
        assert_eq!(decision.path.as_deref(), Some(local.as_path()));
        assert_eq!(decision.evidence["local"], "file");
        assert_eq!(decision.evidence["cloud"], "directory");
        assert_eq!(std::fs::read(&local).expect("local"), b"the local file");
        assert!(fixture.cloud_root.join("notes/inner.txt").is_file());
        drop(runtime);
        // A second reconcile finds the question already open.
        let runtime = fixture.run(&[]);
        let open: Vec<_> = runtime
            .state_db()
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .filter(|decision| decision.kind == crate::type_mismatch::DECISION_KIND)
            .collect();
        assert_eq!(open.len(), 1, "asked once");
    }

    #[test]
    fn keep_both_moves_the_local_side_aside_and_brings_the_cloud_side_down() {
        let fixture = OfflineFixture::new();
        let local = mismatched_pair(&fixture, false);
        let runtime = fixture.run(&[]);
        let decision = open_mismatch(&runtime);
        drop(runtime);
        {
            let mut db = DurableStateDb::open(&fixture.database_path).expect("open");
            db.resolve_decision(decision.id, "keep-both", timestamp_ms(1))
                .expect("resolve");
        }
        let runtime = fixture.run(&[]);
        // The local file lives on under a conflict name, on both sides.
        let copies: Vec<PathBuf> = std::fs::read_dir(&fixture.watch_root)
            .expect("list")
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("notes~conflict-"))
            })
            .collect();
        assert_eq!(copies.len(), 1, "one conflict copy: {copies:?}");
        assert_eq!(std::fs::read(&copies[0]).expect("copy"), b"the local file");
        let copy_name = copies[0].file_name().unwrap().to_owned();
        assert!(
            fixture.cloud_root.join(&copy_name).is_file(),
            "the copy uploaded"
        );
        // The cloud folder came down under the original name.
        assert!(local.is_dir(), "the cloud directory materialized locally");
        assert_eq!(
            std::fs::read(local.join("inner.txt")).expect("inner"),
            b"inside the cloud folder"
        );
        assert!(fixture.cloud_root.join("notes/inner.txt").is_file());
        let open = runtime.state_db().decisions(false).expect("open");
        assert!(open.is_empty(), "{open:?}");
    }

    #[test]
    fn a_daemon_profile_starts_before_the_provider_answers_and_keeps_its_queue() {
        let temp = TempDir::new().expect("temp dir");
        let watch_root = temp.path().join("watch");
        let cloud_root = temp.path().join("cloud");
        std::fs::create_dir_all(&watch_root).expect("watch root");
        // The paths of the queue start at the root with its links
        // resolved, as every path that the daemon queues does.
        let watch_root =
            vapor_shared::paths::canonicalize(&watch_root).expect("canonical watch root");
        std::fs::create_dir_all(&cloud_root).expect("cloud root");
        let cloud_root = vapor_shared::paths::canonicalize(&cloud_root).expect("canonical");
        // What the last run left in the queue.
        let mut state_db =
            DurableStateDb::open(temp.path().join("state/vapor.sqlite")).expect("state db");
        state_db
            .enqueue_intents_coalesced(
                &[(
                    watch_root.join("removed-last-run.txt"),
                    PendingIntentKind::Delete,
                    timestamp_ms(1),
                )],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("enqueue");
        // A provider that refuses every call: a probe made while the
        // runtime is built would leave it held for a sign-in.
        let signed_out = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
            Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
        let (provider, _feed) =
            vapor_providers::FilesystemProvider::with_manual_feed(&cloud_root, caps)
                .expect("provider");
        let clock = Arc::new(crate::clock::ManualClock::at_now());
        let app = DaemonApp::new_with_clock(
            Box::new(SwitchedProvider {
                inner: provider,
                signed_out: signed_out.clone(),
                downloads_fail: Arc::default(),
                device_full: Arc::default(),
                cloud_full: Arc::default(),
                offline: Arc::default(),
                listings_held: Arc::default(),
                root_calls: Arc::default(),
                owed_copies: Arc::default(),
            }),
            clock.clone(),
        );
        let mut runtime = DaemonRuntime::build_with_app(
            SyncScope {
                local_root: Some(watch_root.clone()),
                cloud_root: cloud_root.to_string_lossy().into_owned(),
                sync_mode: vapor_shared::SyncMode::TwoWay,
            },
            EventPathFilterOptions::default(),
            state_db,
            app,
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            Startup::DaemonProfile,
        )
        .expect("runtime");
        let snapshot = runtime.app.snapshot();
        assert_eq!(snapshot.run_state, RunState::Starting, "{snapshot:?}");
        assert!(
            snapshot.reason.contains("checking the cloud folder"),
            "no provider call was made while building: {snapshot:?}"
        );
        assert!(!runtime.sign_in_hold);

        // The first tick probes. Nothing is leased under a critical
        // thermal state, so the queue shows what the probe did to it.
        signed_out.store(false, std::sync::atomic::Ordering::SeqCst);
        runtime
            .tick_with_inputs(
                timestamp_ms(1_000),
                ThrottleInputs {
                    thermal_pressure: crate::throttle::ThermalPressure::Critical,
                    ..ThrottleInputs::default()
                },
            )
            .expect("tick");
        assert!(runtime.cloud_root_ready, "the first tick adopted the root");
        assert!(
            !runtime
                .state_db
                .queued_paths_of_kind(PendingIntentKind::Delete)
                .expect("queue")
                .is_empty(),
            "the first answer is the profile's start, not the end of an outage: \
             the deletion from the last run stays queued"
        );
        runtime.tick(timestamp_ms(2_000)).expect("tick");
        assert_eq!(runtime.app.snapshot().run_state, RunState::Running);
    }

    #[test]
    fn keep_both_still_applies_when_the_local_side_already_moved() {
        let fixture = OfflineFixture::new();
        let local = mismatched_pair(&fixture, false);
        let runtime = fixture.run(&[]);
        let decision = open_mismatch(&runtime);
        drop(runtime);
        {
            let mut db = DurableStateDb::open(&fixture.database_path).expect("open");
            db.resolve_decision(decision.id, "keep-both", timestamp_ms(1))
                .expect("resolve");
        }
        // What an earlier try leaves when it fails after its rename: the
        // local side under another name, and nothing at the path.
        let moved = fixture.watch_root.join("notes-moved");
        std::fs::rename(&local, &moved).expect("move aside");

        let runtime = fixture.run(&[]);
        assert!(
            runtime
                .state_db()
                .decisions(false)
                .expect("open")
                .is_empty(),
            "the answer applied instead of failing on the rename for ever"
        );
        assert_eq!(std::fs::read(&moved).expect("moved"), b"the local file");
        assert!(fixture.cloud_root.join("notes-moved").is_file());
        assert!(local.is_dir(), "the cloud directory came down");
    }

    #[test]
    fn an_answer_that_cannot_be_applied_is_tried_again_after_a_wait_and_logged_once() {
        let fixture = OfflineFixture::new();
        let mut runtime = fixture.run(&[]);
        // A question of a kind this build has no applier for, answered.
        let id = runtime
            .state_db
            .create_decision(
                "a-kind-from-a-newer-build",
                crate::state_db::DecisionScope::Profile,
                None,
                "A question a newer build asked",
                &[crate::state_db::DecisionOption {
                    key: "go".to_string(),
                    label: "Go".to_string(),
                }],
                &serde_json::json!({}),
                timestamp_ms(1),
            )
            .expect("create");
        runtime
            .state_db
            .resolve_decision(id, "go", timestamp_ms(2))
            .expect("resolve");
        let start = timestamp_ms(10_000);
        let tries = |runtime: &DaemonRuntime| {
            runtime
                .decision_retries
                .get(&id)
                .map(|retry| retry.failures)
                .unwrap_or(0)
        };

        runtime.apply_resolved_decisions(start).expect("apply");
        assert_eq!(tries(&runtime), 1);
        // The ticks inside the wait do not try, so they log nothing.
        for offset_ms in [100, 1_000, 4_900] {
            runtime
                .apply_resolved_decisions(start + Duration::from_millis(offset_ms))
                .expect("apply");
        }
        assert_eq!(tries(&runtime), 1, "one try per wait, not one per tick");
        let waits = constants::decision::APPLY_RETRY_SECONDS;
        runtime
            .apply_resolved_decisions(start + Duration::from_secs(waits[0]))
            .expect("apply");
        assert_eq!(tries(&runtime), 2);
        runtime
            .apply_resolved_decisions(start + Duration::from_secs(waits[0] + waits[1] - 1))
            .expect("apply");
        assert_eq!(tries(&runtime), 2, "the second wait is longer");
        assert!(
            runtime
                .state_db()
                .decision(id)
                .expect("read")
                .expect("decision")
                .applied_at
                .is_none(),
            "the answer stays recorded and unapplied"
        );

        // The question is asked again: its retry state goes with the answer.
        runtime.state_db.reopen_decision(id).expect("reopen");
        runtime
            .apply_resolved_decisions(start + Duration::from_secs(3_600))
            .expect("apply");
        assert!(runtime.decision_retries.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_cannot_be_synced_is_asked_about_once_and_withdrawn_when_renamed() {
        use std::os::unix::ffi::OsStrExt;
        let fixture = OfflineFixture::new();
        let bad = fixture
            .watch_root
            .join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
        if std::fs::write(&bad, b"latin-1 name").is_err() {
            // This filesystem refuses a name that is not UTF-8 (APFS
            // does), so the case cannot arise here.
            return;
        }
        std::fs::write(fixture.watch_root.join("fine.txt"), b"fine").expect("seed");

        let runtime = fixture.run(&[]);
        let open: Vec<_> = runtime
            .state_db()
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .filter(|decision| decision.kind == crate::unsyncable::DECISION_KIND)
            .collect();
        assert_eq!(open.len(), 1, "asked once: {open:?}");
        assert!(
            open[0].question.contains("not valid UTF-8"),
            "{}",
            open[0].question
        );
        assert!(fixture.cloud_root.join("fine.txt").is_file());
        assert_eq!(
            std::fs::read_dir(&fixture.cloud_root)
                .expect("cloud")
                .flatten()
                .filter(|entry| entry.file_name().to_str().is_none())
                .count(),
            0,
            "the name never reaches the cloud"
        );
        drop(runtime);

        // Another walk asks nothing new.
        let runtime = fixture.run(&[]);
        assert_eq!(
            runtime
                .state_db()
                .decisions(true)
                .expect("history")
                .iter()
                .filter(|decision| decision.kind == crate::unsyncable::DECISION_KIND)
                .count(),
            1
        );
        drop(runtime);

        // Renamed to something the model carries: the question goes
        // and the file syncs.
        std::fs::rename(&bad, fixture.watch_root.join("cafe.txt")).expect("rename");
        let runtime = fixture.run(&[]);
        let history: Vec<_> = runtime
            .state_db()
            .decisions(true)
            .expect("history")
            .into_iter()
            .filter(|decision| decision.kind == crate::unsyncable::DECISION_KIND)
            .collect();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].choice.as_deref(), Some("withdrawn"));
        assert!(fixture.cloud_root.join("cafe.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_name_with_a_backslash_is_asked_about_one_time_over_a_walk_of_many_slices() {
        let fixture = OfflineFixture::new();
        // A tree that one slice of the walk does not cover, with the
        // name in the first folder the walk reads.
        std::fs::write(fixture.watch_root.join("back\\slash.txt"), b"kept here").expect("seed");
        for index in 0..150 {
            let folder = fixture.watch_root.join(format!("d{index:03}"));
            std::fs::create_dir_all(&folder).expect("dir");
            std::fs::write(folder.join("f.txt"), b"x").expect("seed");
        }
        let questions = |runtime: &DaemonRuntime, closed_too: bool| {
            runtime
                .state_db()
                .decisions(closed_too)
                .expect("decisions")
                .into_iter()
                .filter(|decision| decision.kind == crate::unsyncable::DECISION_KIND)
                .count()
        };

        let runtime = fixture.run(&[]);
        assert_eq!(questions(&runtime, false), 1, "the question stays open");
        assert_eq!(questions(&runtime, true), 1, "and it was asked one time");
        drop(runtime);

        // The next walk finds the same name: the same question.
        let runtime = fixture.run(&[]);
        assert_eq!(questions(&runtime, false), 1);
        assert_eq!(questions(&runtime, true), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_name_in_the_cloud_folder_that_cannot_be_synced_is_asked_about_too() {
        let fixture = OfflineFixture::new();
        std::fs::write(
            fixture.cloud_root.join("back\\slash.txt"),
            b"stays in the cloud",
        )
        .expect("seed");
        std::fs::write(fixture.cloud_root.join("fine.txt"), b"fine").expect("seed");
        let questions = |runtime: &DaemonRuntime, closed_too: bool| -> Vec<_> {
            runtime
                .state_db()
                .decisions(closed_too)
                .expect("decisions")
                .into_iter()
                .filter(|decision| decision.kind == crate::unsyncable::DECISION_KIND)
                .collect()
        };

        let runtime = fixture.run(&[]);
        let open = questions(&runtime, false);
        assert_eq!(open.len(), 1, "asked once: {open:?}");
        assert!(
            open[0]
                .question
                .starts_with("back\\slash.txt in the cloud folder cannot be synced"),
            "{}",
            open[0].question
        );
        assert_eq!(open[0].evidence["side"], "cloud");
        assert!(fixture.watch_root.join("fine.txt").is_file());
        assert!(
            !fixture.watch_root.join("back\\slash.txt").exists(),
            "the name never reaches this device"
        );
        drop(runtime);

        // The next walk finds the same name: the same question.
        let runtime = fixture.run(&[]);
        assert_eq!(questions(&runtime, true).len(), 1);
        drop(runtime);

        // Renamed in the cloud: the question goes and the file syncs.
        std::fs::rename(
            fixture.cloud_root.join("back\\slash.txt"),
            fixture.cloud_root.join("slash.txt"),
        )
        .expect("rename");
        let runtime = fixture.run(&[]);
        let history = questions(&runtime, true);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].choice.as_deref(), Some("withdrawn"));
        assert!(fixture.watch_root.join("slash.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn skipping_an_unsyncable_name_stops_the_asking() {
        use std::os::unix::ffi::OsStrExt;
        let fixture = OfflineFixture::new();
        let bad = fixture
            .watch_root
            .join(std::ffi::OsStr::from_bytes(b"bad\xff.bin"));
        if std::fs::write(&bad, b"x").is_err() {
            return;
        }
        let runtime = fixture.run(&[]);
        let decision = runtime
            .state_db()
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .find(|decision| decision.kind == crate::unsyncable::DECISION_KIND)
            .expect("asked");
        drop(runtime);
        {
            let mut db = DurableStateDb::open(&fixture.database_path).expect("open");
            db.resolve_decision(decision.id, "skip", timestamp_ms(1))
                .expect("resolve");
        }
        let runtime = fixture.run(&[]);
        let all: Vec<_> = runtime
            .state_db()
            .decisions(true)
            .expect("history")
            .into_iter()
            .filter(|decision| decision.kind == crate::unsyncable::DECISION_KIND)
            .collect();
        assert_eq!(all.len(), 1, "skip is honoured on the next walk: {all:?}");
        assert!(all[0].applied_at.is_some(), "the skip answer is applied");
    }

    #[test]
    fn prefer_cloud_trashes_the_local_side() {
        let fixture = OfflineFixture::new();
        let local = mismatched_pair(&fixture, true);
        let runtime = fixture.run(&[]);
        let decision = open_mismatch(&runtime);
        assert_eq!(decision.evidence["local"], "directory");
        drop(runtime);
        {
            let mut db = DurableStateDb::open(&fixture.database_path).expect("open");
            db.resolve_decision(decision.id, "prefer-cloud", timestamp_ms(1))
                .expect("resolve");
        }
        let runtime = fixture.run(&[]);
        assert!(local.is_file(), "the cloud file took the name");
        assert_eq!(std::fs::read(&local).expect("file"), b"the cloud file");
        let trashed = runtime.trash().expect("trash").list();
        assert_eq!(trashed.len(), 1);
        assert_eq!(trashed[0].kind, "directory");
        assert!(
            runtime
                .trash()
                .expect("trash")
                .root()
                .join(&trashed[0].id)
                .join("notes/inner.txt")
                .is_file(),
            "the local folder is whole in the trash"
        );
        assert!(
            !fixture.cloud_root.join("notes/inner.txt").exists(),
            "nothing of the local folder went up"
        );
    }

    #[test]
    fn prefer_cloud_waits_for_the_worker_that_moves_the_local_folder() {
        use crate::clock::Clock as _;
        let fixture = OfflineFixture::new();
        let local = mismatched_pair(&fixture, true);
        let decision = open_mismatch(&fixture.run(&[]));
        {
            let mut db = DurableStateDb::open(&fixture.database_path).expect("open");
            db.resolve_decision(decision.id, "prefer-cloud", timestamp_ms(1))
                .expect("resolve");
        }
        // As in the daemon: the folder moves on a worker, and a later
        // tick takes its answer.
        let (mut runtime, clock) = fixture.start();
        runtime.attach_trash(crate::trash::LocalTrash::new(
            "default",
            fixture.temp.path().join("trash/default"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        ));
        runtime.provider_call_mode =
            crate::provider_jobs::ProviderCallMode::Threaded { waker: None };
        crate::test_wait::until("the name for the cloud file", || {
            clock.advance(Duration::from_millis(250));
            clock.advance_system(Duration::from_millis(250));
            runtime
                .tick_with_inputs(clock.now_system(), ThrottleInputs::default())
                .expect("tick");
            assert!(
                runtime.decision_retries.is_empty(),
                "a move on a worker is no failed try"
            );
            local.is_file()
        });
        assert_eq!(
            std::fs::read(&local).expect("the cloud file took the name"),
            b"the cloud file"
        );
        let trashed = runtime.trash().expect("trash").list();
        assert_eq!(trashed.len(), 1);
        assert_eq!(trashed[0].kind, "directory");
    }

    #[test]
    fn prefer_local_removes_the_cloud_side_and_uploads_the_local_folder() {
        let fixture = OfflineFixture::new();
        let local = mismatched_pair(&fixture, true);
        let runtime = fixture.run(&[]);
        let decision = open_mismatch(&runtime);
        drop(runtime);
        {
            let mut db = DurableStateDb::open(&fixture.database_path).expect("open");
            db.resolve_decision(decision.id, "prefer-local", timestamp_ms(1))
                .expect("resolve");
        }
        let runtime = fixture.run(&[]);
        assert!(local.is_dir(), "the local folder stays");
        assert!(
            fixture.cloud_root.join("notes").is_dir(),
            "the cloud file is gone and the folder went up"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("notes/inner.txt")).expect("uploaded"),
            b"inside the local folder"
        );
        assert!(
            runtime
                .state_db()
                .decisions(false)
                .expect("open")
                .is_empty(),
            "no second question while the answer lands"
        );
    }

    #[test]
    fn a_prefer_local_answer_that_joins_a_deletion_in_the_queue_removes_the_cloud_side() {
        // A deletion of the name, with no answer behind it, waits in the
        // queue when the answer comes. The answer joins that row, and
        // the row must carry the answer.
        let fixture = OfflineFixture::new();
        let local = mismatched_pair(&fixture, true);
        let decision = open_mismatch(&fixture.run(&[]));
        {
            let mut db = DurableStateDb::open(&fixture.database_path).expect("open");
            db.enqueue_intent(&local, PendingIntentKind::Delete, timestamp_ms(1))
                .expect("a deletion that waits");
            db.resolve_decision(decision.id, "prefer-local", timestamp_ms(1))
                .expect("resolve");
        }
        let runtime = fixture.run(&[]);
        assert!(local.is_dir(), "the local folder stays");
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("notes/inner.txt")).ok(),
            Some(b"inside the local folder".to_vec()),
            "the cloud file is gone and the folder went up"
        );
        assert!(
            runtime
                .state_db()
                .decisions(false)
                .expect("open")
                .is_empty(),
            "no second question"
        );
    }

    #[test]
    fn a_removal_whose_pull_only_revert_waits_reaches_the_cloud_once_the_mode_is_two_way() {
        // In pull-only, the user removed a synced file, and the download
        // that puts it back waits in the queue. Then the profile changes
        // to two-way. The work of the queue follows the mode of now: the
        // index row is the evidence of a removal made on this device,
        // and the cloud copy goes to the trash of the provider.
        let fixture = OfflineFixture::new();
        std::fs::write(fixture.cloud_root.join("notes.txt"), b"from the cloud")
            .expect("cloud file");
        drop(fixture.run_in_mode(vapor_shared::SyncMode::PullOnly));
        let local = fixture.watch_root.join("notes.txt");
        assert_eq!(
            std::fs::read(&local).ok().as_deref(),
            Some(&b"from the cloud"[..])
        );
        std::fs::remove_file(&local).expect("the user removes the file");
        {
            let mut db = DurableStateDb::open(&fixture.database_path).expect("open");
            db.enqueue_intent(&local, PendingIntentKind::Download, timestamp_ms(1))
                .expect("the revert waits");
        }

        let runtime = fixture.run(&[]);

        assert!(!local.exists(), "the revert of pull-only does not run");
        assert!(
            !fixture.cloud_root.join("notes.txt").exists(),
            "the removal reaches the cloud"
        );
        let trash = vapor_providers::filesystem::cloud_trash_root(&fixture.cloud_root);
        assert!(
            local_tree_state(&trash)
                .into_iter()
                .any(|(path, (is_dir, _, _))| !is_dir
                    && std::fs::read(path).ok().as_deref() == Some(&b"from the cloud"[..])),
            "the trash of the provider keeps the copy"
        );
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    }

    #[test]
    fn a_crash_between_the_renames_of_a_download_loses_neither_the_edit_nor_the_cloud_copy() {
        // A download set aside the file, which held an edit, and the
        // daemon stopped before the download took the name. Then the
        // cloud copy holds the bytes of the last sync again (another
        // device put them back). The empty name is no removal: the edit
        // goes back to its name and up, and the cloud copy is not
        // deleted.
        let fixture = OfflineFixture::new();
        let local = fixture.watch_root.join("plan.md");
        std::fs::write(&local, b"synced").expect("seed");
        drop(fixture.run(&[&local]));
        let cloud = fixture.cloud_root.join("plan.md");
        assert_eq!(std::fs::read(&cloud).ok().as_deref(), Some(&b"synced"[..]));
        let aside = crate::conflict::aside_path(&local, "testdev-1-1");
        std::fs::rename(&local, &aside).expect("the first rename of the download");
        std::fs::write(&aside, b"an edit of the user").expect("the edit");

        let runtime = fixture.run(&[]);

        assert_eq!(
            std::fs::read(&local).ok().as_deref(),
            Some(&b"an edit of the user"[..]),
            "the edit is back at its name"
        );
        assert_eq!(
            std::fs::read(&cloud).ok().as_deref(),
            Some(&b"an edit of the user"[..]),
            "the cloud copy is not deleted, and the edit reaches it"
        );
        assert_eq!(
            names_in(&fixture.watch_root),
            ["plan.md"],
            "no conflict copy"
        );
        let trash = vapor_providers::filesystem::cloud_trash_root(&fixture.cloud_root);
        assert!(
            local_tree_state(&trash)
                .into_iter()
                .all(|(_, (is_dir, _, _))| is_dir),
            "nothing went to the trash of the provider"
        );
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    }

    #[test]
    fn a_crash_after_a_conflict_was_saved_and_before_its_rename_loses_nothing() {
        // A file lost a race of uploads. The tick saved its writes (the
        // index row is gone, a download of the cloud version and an
        // upload of the conflict copy wait), and the daemon stopped
        // before the file moved to its conflict name. The start keeps
        // both versions and deletes nothing in the cloud. The upload of
        // a copy that is not there ends with no failure.
        let fixture = OfflineFixture::new();
        let local = fixture.watch_root.join("plan.md");
        std::fs::write(&local, b"synced").expect("seed");
        drop(fixture.run(&[&local]));
        let cloud = fixture.cloud_root.join("plan.md");
        std::fs::write(&cloud, b"the edit of another device").expect("their edit");
        std::fs::write(&local, b"the edit of the user").expect("our edit");
        let copy = crate::conflict::conflict_copy_path(&local, "testdev", 1_000, |_| false);
        {
            let mut db = DurableStateDb::open(&fixture.database_path).expect("open");
            db.remove_sync_index(&local)
                .expect("the row went with the save");
            db.enqueue_intent(&local, PendingIntentKind::Download, timestamp_ms(1))
                .expect("the download waits");
            db.enqueue_intent(&copy, PendingIntentKind::Upload, timestamp_ms(1))
                .expect("the upload of the copy waits");
        }

        let runtime = fixture.run(&[]);

        let contents_in = |root: &Path| -> Vec<Vec<u8>> {
            local_tree_state(root)
                .into_iter()
                .filter(|(_, (is_dir, _, _))| !is_dir)
                .filter_map(|(path, _)| std::fs::read(path).ok())
                .collect()
        };
        for version in [&b"the edit of the user"[..], b"the edit of another device"] {
            for (side, root) in [
                ("this device", &fixture.watch_root),
                ("the cloud", &fixture.cloud_root),
            ] {
                assert!(
                    contents_in(root).iter().any(|bytes| bytes == version),
                    "{side} keeps {:?}: {:?}",
                    String::from_utf8_lossy(version),
                    names_in(root)
                );
            }
        }
        assert!(cloud.exists(), "the cloud file at the name stays");
        let trash = vapor_providers::filesystem::cloud_trash_root(&fixture.cloud_root);
        assert!(
            local_tree_state(&trash)
                .into_iter()
                .all(|(_, (is_dir, _, _))| is_dir),
            "nothing went to the trash of the provider"
        );
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
        assert!(
            runtime
                .state_db()
                .list_queue_intents(100)
                .expect("queue")
                .iter()
                .all(|intent| intent.last_error.is_none()),
            "no work failed on the way"
        );
    }

    #[test]
    fn offline_same_size_cloud_edit_is_downloaded_by_the_startup_reconcile() {
        // The mirror image: the cloud copy is rewritten with the same
        // byte count while no daemon runs (the filesystem provider's
        // changes cursor is process-local, so the feed never reports
        // it). Only the remote mtime the index recorded can reveal it,
        // and since the local copy is untouched the answer is a
        // download, never a conflict copy.
        let temp = TempDir::new().expect("temp dir");
        let watch_root = temp.path().join("watch");
        let cloud_root = temp.path().join("cloud");
        std::fs::create_dir_all(&watch_root).expect("watch root");
        std::fs::create_dir_all(&cloud_root).expect("cloud root");
        let watch_root =
            vapor_shared::paths::canonicalize(&watch_root).expect("canonical watch root");
        let database_path = temp.path().join("state/vapor.sqlite");
        let local_file = watch_root.join("notes.txt");
        std::fs::write(&local_file, b"version-A").expect("seed local");

        let sync_scope = || SyncScope {
            local_root: Some(watch_root.clone()),
            cloud_root: cloud_root.to_string_lossy().into_owned(),
            sync_mode: vapor_shared::SyncMode::TwoWay,
        };
        use crate::clock::Clock as _;
        let drive = |runtime: &mut DaemonRuntime, clock: &Arc<crate::clock::ManualClock>| {
            for _ in 0..400 {
                clock.advance(Duration::from_millis(250));
                clock.advance_system(Duration::from_millis(250));
                runtime
                    .tick_with_inputs(clock.now_system(), ThrottleInputs::default())
                    .expect("tick");
                if runtime.state_db().queue_depth().expect("depth") == 0
                    && runtime.state_db().leased_depth().expect("leased") == 0
                {
                    break;
                }
            }
        };
        {
            let mut state_db = DurableStateDb::open(&database_path).expect("open state db");
            state_db
                .enqueue_intent(&local_file, PendingIntentKind::Upload, timestamp_ms(0))
                .expect("enqueue");
            let clock = Arc::new(crate::clock::ManualClock::at_now());
            let mut runtime = DaemonRuntime::build(
                sync_scope(),
                EventPathFilterOptions::default(),
                state_db,
                Box::new(vapor_providers::FilesystemProvider::new()),
                Arc::new(StaticMetricsSampler::default()),
                clock.clone(),
                false,
            )
            .expect("first runtime");
            drive(&mut runtime, &clock);
            let index = runtime
                .state_db()
                .sync_index(&local_file)
                .expect("index")
                .expect("indexed after upload");
            assert!(
                index.remote_modified_at.is_some(),
                "an upload must record the remote mtime"
            );
        }

        // The cloud side rewrites the file with the same length. The
        // op-id tag survives an in-place write on this filesystem, so
        // the tag alone would call the remote unchanged.
        let cloud_file = cloud_root.join("notes.txt");
        std::fs::write(&cloud_file, b"version-C").expect("edit cloud offline");
        let later = std::fs::metadata(&cloud_file)
            .expect("metadata")
            .modified()
            .expect("mtime")
            + Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&cloud_file)
            .expect("open for mtime")
            .set_modified(later)
            .expect("set mtime");

        let state_db = DurableStateDb::open(&database_path).expect("reopen state db");
        let clock = Arc::new(crate::clock::ManualClock::at_now());
        let mut runtime = DaemonRuntime::build(
            sync_scope(),
            EventPathFilterOptions::default(),
            state_db,
            Box::new(vapor_providers::FilesystemProvider::new()),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            false,
        )
        .expect("second runtime");
        runtime
            .enqueue_startup_reconstruction_reconcile(clock.now_system())
            .expect("queue startup reconcile");
        drive(&mut runtime, &clock);
        assert_eq!(
            std::fs::read(&local_file).expect("local copy"),
            b"version-C",
            "the offline same-size cloud edit must reach this device"
        );
        assert_eq!(
            std::fs::read(&cloud_file).expect("cloud copy"),
            b"version-C",
            "the cloud copy must not be overwritten by the stale local one"
        );
        let entries: Vec<String> = std::fs::read_dir(&watch_root)
            .expect("list")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !vapor_providers::filesystem::is_internal_file_name(name))
            .collect();
        assert_eq!(entries, vec!["notes.txt".to_string()], "no conflict copy");
    }

    #[test]
    fn paused_daemon_stops_admitting_new_work_and_resume_restores_it() {
        // A pause is more than the status string: ingest keeps
        // capturing intents, and nothing new is leased until resume.
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        // The paths of the queue start at the root with its links
        // resolved, as every path that the daemon queues does.
        let watch_root =
            vapor_shared::paths::canonicalize(&watch_root).expect("canonical watch root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut state_db = DurableStateDb::open(&database_path).expect("open durable state db");
        state_db
            .enqueue_intent(
                &watch_root.join("src/main.rs"),
                PendingIntentKind::Upload,
                timestamp_ms(0),
            )
            .expect("enqueue upload intent");

        let clock = Arc::new(crate::clock::ManualClock::at_now());
        let mut runtime = DaemonRuntime::build(
            test_sync_scope(&watch_root),
            EventPathFilterOptions::default(),
            state_db,
            inert_stub_provider(),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            false,
        )
        .expect("runtime");
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        runtime.attach_control(control.clone());

        control.request_pause();
        clock.advance(Duration::from_millis(250));
        let paused_tick = runtime
            .tick_with_inputs(timestamp_ms(250), ThrottleInputs::default())
            .expect("paused tick");

        assert_eq!(runtime.app().snapshot().run_state, RunState::Paused);
        assert_eq!(paused_tick.leased_intents, 0, "paused must not lease work");
        assert_eq!(paused_tick.started_staged_intents, 0);
        assert_eq!(runtime.state_db().pending_depth().expect("pending"), 1);

        // Ingest keeps capturing intent state while paused.
        let recorder = runtime.recorder.as_ref().expect("recorder").clone();
        let runtime_watch_root = runtime.sync_scope().local_root.clone().expect("watch root");
        FsEventRecording::record_event(
            recorder.as_ref(),
            FsEventRecord {
                path: runtime_watch_root.join("src/other.rs"),
                kind: FsEventKind::Modified,
                observed_at: timestamp_ms(300),
            },
        );
        clock.advance(Duration::from_millis(1_500));
        let capture_tick = runtime
            .tick_with_inputs(timestamp_ms(1_750), ThrottleInputs::default())
            .expect("capture tick");
        assert_eq!(capture_tick.stabilized_events, 1);
        assert_eq!(capture_tick.durable_enqueues, 1);
        assert_eq!(capture_tick.leased_intents, 0, "still paused");
        assert_eq!(runtime.state_db().pending_depth().expect("pending"), 2);

        control.request_resume();
        clock.advance(Duration::from_millis(250));
        let resumed_tick = runtime
            .tick_with_inputs(timestamp_ms(2_000), ThrottleInputs::default())
            .expect("resumed tick");
        assert_eq!(runtime.app().snapshot().run_state, RunState::Running);
        assert_eq!(resumed_tick.leased_intents, 2, "resume admits the backlog");
    }

    #[test]
    fn checkpoint_paused_reconcile_does_not_duplicate_durable_rows() {
        // A checkpoint-paused reconcile is tracked both as a requeued
        // durable row and as a pending scheduler intent. The flush must
        // coalesce the two: a fresh durable row for the scheduler copy
        // on every pause would multiply whole-subtree reconciles.
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        // Canonical paths throughout: the walker maps local paths under
        // the runtime's canonicalized scope root, so the enqueued
        // subtree intent must live under the same canonical form.
        let watch_root =
            vapor_shared::paths::canonicalize(&watch_root).expect("canonical watch root");
        let cloud_root = temp_dir.path().join("cloud");
        std::fs::create_dir_all(&cloud_root).expect("create cloud root");
        let cloud_root =
            vapor_shared::paths::canonicalize(&cloud_root).expect("canonical cloud root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut state_db = DurableStateDb::open(&database_path).expect("open durable state db");
        let subtree_root = watch_root.join("project");
        // Enough matched directories on BOTH sides that one walk chunk
        // (RECONCILE_DIRS_PER_SLICE_IDLE) cannot finish the
        // comparison: a finished walk completes instead of pausing, so
        // observing pause cycles requires a genuinely in-progress walk.
        for index in 0..(constants::engine::RECONCILE_DIRS_PER_SLICE_IDLE * 2) {
            std::fs::create_dir_all(subtree_root.join(format!("dir-{index}")))
                .expect("create local walk fodder");
            std::fs::create_dir_all(cloud_root.join(format!("project/dir-{index}")))
                .expect("create cloud walk fodder");
        }
        state_db
            .enqueue_intent(
                &subtree_root,
                PendingIntentKind::ReconcileSubtree,
                timestamp_ms(0),
            )
            .expect("enqueue reconcile intent");

        let clock = Arc::new(crate::clock::ManualClock::at_now());
        let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
            Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
        let (provider, _feed) =
            vapor_providers::FilesystemProvider::with_manual_feed(&cloud_root, caps)
                .expect("manual-feed provider");
        let sync_scope = SyncScope {
            local_root: Some(watch_root.clone()),
            cloud_root: cloud_root.to_string_lossy().into_owned(),
            sync_mode: vapor_shared::SyncMode::TwoWay,
        };
        let mut runtime = DaemonRuntime::build(
            sync_scope,
            EventPathFilterOptions::default(),
            state_db,
            Box::new(provider),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            false,
        )
        .expect("runtime");

        // Tick 1 (idle): the reconcile is leased and starts running.
        // Ticks step 1 s so each one re-samples the throttle inputs.
        clock.advance(Duration::from_secs(1));
        let started = runtime
            .tick_with_inputs(timestamp_ms(1_000), ThrottleInputs::default())
            .expect("start tick");
        assert!(started.started_reconcile_root.is_some());
        assert_eq!(runtime.state_db().queue_depth().expect("depth"), 1);

        // Tick 2 (the device is about to overheat): the reconcile checkpoint-pauses.
        clock.advance(Duration::from_secs(1));
        let paused = runtime
            .tick_with_inputs(
                timestamp_ms(2_000),
                ThrottleInputs {
                    thermal_pressure: crate::throttle::ThermalPressure::Critical,
                    ..ThrottleInputs::default()
                },
            )
            .expect("pause tick");
        assert_eq!(paused.requeued_intents, 1, "report: {paused:?}");
        assert_eq!(runtime.state_db().queue_depth().expect("depth"), 1);

        // Ticks 3..6 (still suspended): coalescing keeps the depth at 1
        // through every pause cycle.
        for step in 1..=4u64 {
            clock.advance(Duration::from_secs(1));
            runtime
                .tick_with_inputs(
                    timestamp_ms(2_000 + step * 1_000),
                    ThrottleInputs {
                        thermal_pressure: crate::throttle::ThermalPressure::Critical,
                        ..ThrottleInputs::default()
                    },
                )
                .expect("busy tick");
            assert_eq!(
                runtime.state_db().queue_depth().expect("depth"),
                1,
                "paused reconcile must never multiply durable rows"
            );
        }
    }

    #[test]
    fn tick_consults_metrics_sampler_and_propagates_decision_to_workgate() {
        // Invariant: the runtime's public `tick(now)` path must obtain
        // its ThrottleInputs from the injected `MetricsSampler` and feed
        // them through to the throttle controller / workgate. We inject a
        // sampler that reports user-active + warm thermal state; the
        // resulting throttle decision must downshift away from `Idle`.
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let state_db = DurableStateDb::open(&database_path).expect("open durable state db");

        let active_user_inputs = ThrottleInputs {
            user_active: true,
            thermal_pressure: ThermalPressure::Fair,
            ..ThrottleInputs::default()
        };
        let sampler: Arc<dyn MetricsSampler> =
            Arc::new(StaticMetricsSampler::new(active_user_inputs));

        let mut runtime = DaemonRuntime::start_with_sampler(
            test_sync_scope(&watch_root),
            state_db,
            inert_stub_provider(),
            sampler,
        )
        .expect("runtime");

        // The sampler's first sample drives the first tick's throttle
        // decision. We assert via the live decision exposed on the app.
        runtime.tick(SystemTime::now()).expect("runtime tick");

        let decision = runtime
            .app()
            .throttle_decision()
            .expect("throttle decision recorded after first tick");
        assert_eq!(decision.state, vapor_shared::ThrottleState::Throttled);
    }

    #[test]
    fn tick_with_default_static_sampler_picks_idle() {
        // Sanity check: with no overrides, the default static sampler
        // mirrors `ThrottleInputs::default()` so the engine starts in
        // Idle: the existing behavior the clock plumbing must preserve.
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let state_db = DurableStateDb::open(&database_path).expect("open durable state db");

        let mut runtime = DaemonRuntime::start(
            test_sync_scope(&watch_root),
            state_db,
            inert_stub_provider(),
        )
        .expect("runtime");
        runtime.tick(SystemTime::now()).expect("runtime tick");

        let decision = runtime
            .app()
            .throttle_decision()
            .expect("throttle decision recorded after first tick");
        assert_eq!(decision.state, vapor_shared::ThrottleState::Idle);
    }

    pub(super) fn timestamp_ms(milliseconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(milliseconds)
    }

    #[test]
    fn attached_status_publisher_receives_fresh_snapshot_each_tick() {
        // Without the publisher hook, `vapor status` would return the
        // boot snapshot for ever. A recording publisher shows the run
        // state flip through it after a pause request.
        let temp_dir = TempDir::new().expect("temp dir");
        let watch_root = temp_dir.path().join("watch");
        std::fs::create_dir_all(&watch_root).expect("create watch root");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let state_db = DurableStateDb::open(&database_path).expect("open durable state db");

        let mut runtime = DaemonRuntime::build(
            test_sync_scope(&watch_root),
            EventPathFilterOptions::default(),
            state_db,
            inert_stub_provider(),
            Arc::new(StaticMetricsSampler::default()),
            system_clock(),
            false,
        )
        .expect("runtime");

        let publisher = Arc::new(RecordingStatusPublisher::default());
        runtime.attach_status_publisher(publisher.clone());

        // Attaching the publisher must immediately flush an initial
        // snapshot so consumers don't wait for the first tick.
        let initial = publisher.last().expect("attach publishes initial snapshot");
        assert_eq!(initial.run_state, "running");

        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        runtime.attach_control(control.clone());
        control.request_pause();

        runtime
            .tick_with_inputs(timestamp_ms(1_500), ThrottleInputs::default())
            .expect("runtime tick");

        let after = publisher
            .last()
            .expect("publisher saw a post-tick snapshot");
        assert_eq!(after.run_state, "paused");
    }

    #[derive(Debug, Default)]
    struct RecordingStatusPublisher {
        last: std::sync::Mutex<Option<crate::ipc_service::DaemonStatusSnapshot>>,
    }

    impl RecordingStatusPublisher {
        fn last(&self) -> Option<crate::ipc_service::DaemonStatusSnapshot> {
            self.last
                .lock()
                .expect("RecordingStatusPublisher mutex poisoned")
                .clone()
        }
    }

    impl crate::ipc_service::StatusPublisher for RecordingStatusPublisher {
        fn publish(&self, snapshot: crate::ipc_service::DaemonStatusSnapshot) {
            *self
                .last
                .lock()
                .expect("RecordingStatusPublisher mutex poisoned") = Some(snapshot);
        }
    }

    #[test]
    fn repeated_download_intent_for_an_already_synced_path_completes() {
        // Overlapping whole-scope reconciles (startup + cursor-expiry +
        // user-requested) can schedule a second download for a path the
        // first pass already converged. The second intent must complete
        // (as a no-op or harmless re-download), never wedge leased.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline

        std::fs::write(fixture.cloud_root.join("twice.txt"), b"payload").expect("seed remote");
        fixture.feed.emit_created(
            fixture.cloud_root.join("twice.txt"),
            timestamp_ms(fixture.now_ms),
        );
        fixture.converge(12);
        assert!(fixture.watch_root.join("twice.txt").is_file());

        fixture
            .runtime
            .state_db
            .enqueue_intent(
                &fixture.watch_root.join("twice.txt"),
                PendingIntentKind::Download,
                timestamp_ms(fixture.now_ms),
            )
            .expect("second download enqueues");
        fixture.converge(12);
        assert_eq!(
            fixture.runtime.state_db().queue_depth().expect("depth"),
            0,
            "duplicate download must complete, not wedge leased"
        );
    }

    /// A folder with every permission taken off, until the guard goes.
    #[cfg(unix)]
    struct LockedFolder(PathBuf);

    #[cfg(unix)]
    impl LockedFolder {
        /// `None` when the tests run as a user that permissions do not
        /// stop: the folder is then as it was.
        fn lock(folder: &std::path::Path) -> Option<Self> {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o000)).expect("lock");
            let locked = Self(folder.to_path_buf());
            std::fs::read_dir(folder).is_err().then_some(locked)
        }
    }

    #[cfg(unix)]
    impl Drop for LockedFolder {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    /// The walks of `folder` in the queue.
    fn walks_of(
        fixture: &BidirectionalFixture,
        folder: &std::path::Path,
    ) -> Vec<DurableIntentRecord> {
        fixture
            .runtime
            .state_db()
            .list_queue_intents(256)
            .expect("queue")
            .into_iter()
            .filter(|intent| {
                intent.kind == PendingIntentKind::ReconcileSubtree && intent.path == folder
            })
            .collect()
    }

    /// A profile whose cloud folder holds `locked` with one file, synced,
    /// and an empty folder `other`; then a file in each that only a
    /// scan finds, and `locked` loses its permissions in the cloud.
    /// `None` when permissions do not stop this user.
    #[cfg(unix)]
    fn a_profile_with_a_cloud_folder_that_cannot_be_listed() -> Option<(
        BidirectionalFixture,
        Arc<crate::runtime_control::RuntimeControl>,
        LockedFolder,
    )> {
        let mut fixture = BidirectionalFixture::new();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        let cloud_locked = fixture.cloud_root.join("locked");
        let cloud_other = fixture.cloud_root.join("other");
        std::fs::create_dir_all(&cloud_locked).expect("cloud folder");
        std::fs::create_dir_all(&cloud_other).expect("cloud folder");
        std::fs::write(cloud_locked.join("kept.txt"), b"kept").expect("seed");
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .watch_root
                .join("locked")
                .join("kept.txt")
                .is_file()),
            "the first scan syncs the folder"
        );
        fixture.converge(32);
        std::fs::write(cloud_locked.join("later.txt"), b"later").expect("seed");
        std::fs::write(cloud_other.join("new.txt"), b"new").expect("seed");
        let lock = LockedFolder::lock(&cloud_locked)?;
        Some((fixture, control, lock))
    }

    #[cfg(unix)]
    #[test]
    fn a_scan_ends_past_two_cloud_folders_in_a_row_that_cannot_be_listed() {
        let mut fixture = BidirectionalFixture::new();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        for folder in ["a", "b", "c"] {
            std::fs::create_dir_all(fixture.cloud_root.join(folder)).expect("cloud folder");
            std::fs::write(fixture.cloud_root.join(folder).join("kept.txt"), b"kept")
                .expect("seed");
        }
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .watch_root
                .join("c")
                .join("kept.txt")
                .is_file()),
            "the first scan syncs the folders"
        );
        fixture.converge(32);
        std::fs::write(fixture.cloud_root.join("c").join("new.txt"), b"new").expect("seed");
        let Some(_a) = LockedFolder::lock(&fixture.cloud_root.join("a")) else {
            return;
        };
        let Some(_b) = LockedFolder::lock(&fixture.cloud_root.join("b")) else {
            return;
        };

        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .watch_root
                .join("c")
                .join("new.txt")
                .is_file()),
            "the scan gets past the two folders and syncs the third"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_scan_goes_on_past_a_cloud_folder_that_cannot_be_listed_and_tries_it_again_later() {
        let Some((mut fixture, control, lock)) =
            a_profile_with_a_cloud_folder_that_cannot_be_listed()
        else {
            return;
        };
        let locked = fixture.watch_root.join("locked");
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .watch_root
                .join("other")
                .join("new.txt")
                .is_file()),
            "the scan goes on with the other folder"
        );
        assert_eq!(
            walks_of(&fixture, &locked).len(),
            1,
            "one walk of the folder waits"
        );

        // Each walk of the folder that fails waits longer than the one
        // before it.
        let mut waits = Vec::new();
        while waits.len() < 5 {
            let tries = walks_of(&fixture, &locked)[0].tries();
            assert!(
                fixture.tick_until(1_000, |fixture| walks_of(fixture, &locked)
                    .first()
                    .is_some_and(|walk| walk.tries() > tries)),
                "the folder is tried again"
            );
            let walk = walks_of(&fixture, &locked).remove(0);
            waits.push(
                walk.available_at
                    .duration_since(timestamp_ms(fixture.now_ms))
                    .expect("a wait"),
            );
        }
        assert!(waits.windows(2).all(|pair| pair[1] > pair[0]), "{waits:?}");
        assert_eq!(
            walks_of(&fixture, &locked).len(),
            1,
            "one walk for the folder"
        );
        let blocked = fixture
            .runtime
            .state_db()
            .blocked_intents(8)
            .expect("blocked");
        assert!(
            blocked.iter().any(|walk| walk.path == locked
                && walk
                    .last_error
                    .as_deref()
                    .is_some_and(|reason| reason.contains("Permission denied"))),
            "status names the folder and the reason: {blocked:?}"
        );
        assert!(
            locked.join("kept.txt").is_file(),
            "nothing in the folder is touched"
        );
        assert!(
            !locked.join("later.txt").exists(),
            "nothing in the folder is compared"
        );

        // The listing works again: the next walk of the folder syncs it.
        drop(lock);
        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .watch_root
                .join("locked")
                .join("later.txt")
                .is_file()),
            "the folder syncs again"
        );
        assert!(fixture.tick_until(1_000, |fixture| walks_of(fixture, &locked).is_empty()));
        assert!(fixture.runtime.cloud_dirs_set_aside.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_restart_keeps_the_wait_of_a_cloud_folder_that_was_set_aside() {
        let Some((mut fixture, control, _lock)) =
            a_profile_with_a_cloud_folder_that_cannot_be_listed()
        else {
            return;
        };
        let locked = fixture.watch_root.join("locked");
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| walks_of(fixture, &locked)
                .first()
                .is_some_and(|walk| walk.tries() >= 2)),
            "the walk of the folder failed twice"
        );
        let before = walks_of(&fixture, &locked).remove(0);
        std::fs::write(fixture.cloud_root.join("other").join("after.txt"), b"after").expect("seed");

        let mut fixture = fixture.restarted(|provider| Box::new(provider));
        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .watch_root
                .join("other")
                .join("after.txt")
                .is_file()),
            "the scan of the start goes on past the folder"
        );
        let walks = walks_of(&fixture, &locked);
        assert_eq!(walks.len(), 1, "the scan of the start adds no second walk");
        assert!(
            walks[0].tries() >= before.tries(),
            "the count of tries is kept: {} after, {} before",
            walks[0].tries(),
            before.tries()
        );
        assert!(locked.join("kept.txt").is_file());
        assert!(!locked.join("later.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_scan_keeps_the_questions_about_names_in_a_folder_that_it_did_not_compare() {
        let mut fixture = BidirectionalFixture::new();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        let folder = fixture.watch_root.join("odd");
        std::fs::create_dir_all(&folder).expect("folder");
        let odd = folder.join("a\\b.txt");
        std::fs::write(&odd, b"odd").expect("seed");
        let asked = |fixture: &BidirectionalFixture| {
            fixture
                .runtime
                .state_db()
                .open_decision(crate::unsyncable::DECISION_KIND, Some(&odd))
                .expect("decision")
                .is_some()
        };
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| asked(fixture)),
            "the name is asked about"
        );
        fixture.converge(32);

        let Some(_lock) = LockedFolder::lock(&folder) else {
            return;
        };
        let scanned_before = fixture.runtime.last_whole_scope_scan_at;
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.last_whole_scope_scan_at
                != scanned_before),
            "the scan ends"
        );
        assert!(
            asked(&fixture),
            "the scan did not look in the folder, so the name is not gone"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_scan_keeps_the_questions_about_names_in_a_folder_that_waits_for_its_move() {
        let mut fixture = BidirectionalFixture::new();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        let folder = fixture.watch_root.join("Pics");
        std::fs::create_dir_all(&folder).expect("folder");
        let odd = folder.join("a\\b.txt");
        std::fs::write(&odd, b"odd").expect("seed");
        let asked = |fixture: &BidirectionalFixture| {
            fixture
                .runtime
                .state_db()
                .open_decision(crate::unsyncable::DECISION_KIND, Some(&odd))
                .expect("decision")
                .is_some()
        };
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| asked(fixture)),
            "the name is asked about"
        );
        fixture.converge(32);

        // The folder is owed a move in the cloud, so a scan compares
        // nothing in it until the move is made.
        fixture
            .runtime
            .state_db
            .record_name_carry(
                &crate::state_db::NameCarry {
                    new: folder.clone(),
                    rows_at: fixture.watch_root.join("Photos"),
                    cloud_at: fixture.watch_root.join("Pictures"),
                },
                timestamp_ms(fixture.now_ms),
            )
            .expect("carry");
        let scanned_before = fixture.runtime.last_whole_scope_scan_at;
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.last_whole_scope_scan_at
                != scanned_before),
            "the scan ends"
        );
        assert!(
            asked(&fixture),
            "the scan did not look in the folder, so the name is not gone"
        );
    }

    /// The filesystem provider, with the listing of each folder that a
    /// test names failing with the error that it gives, a given number
    /// of times; and a count of the listings of each folder.
    #[derive(Clone, Default)]
    struct ListingFaults {
        faults:
            Arc<Mutex<std::collections::BTreeMap<String, (vapor_providers::ProviderError, usize)>>>,
        listings: Arc<Mutex<std::collections::BTreeMap<String, usize>>>,
    }

    impl ListingFaults {
        fn fail(&self, folder: &str, error: vapor_providers::ProviderError, times: usize) {
            self.faults
                .lock()
                .expect("faults")
                .insert(folder.to_string(), (error, times));
        }

        fn root_listings(&self) -> usize {
            self.listings_of("")
        }

        fn listings_of(&self, folder: &str) -> usize {
            self.listings
                .lock()
                .expect("listings")
                .get(folder)
                .copied()
                .unwrap_or(0)
        }
    }

    struct FaultyListings {
        inner: vapor_providers::FilesystemProvider,
        faults: ListingFaults,
    }

    impl Provider for FaultyListings {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn content_hash_algorithm(&self) -> vapor_providers::HashAlgorithm {
            self.inner.content_hash_algorithm()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), vapor_providers::ProviderError> {
            self.inner.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.take_cloud_root(dir, identity)
        }
        fn root_identity(
            &self,
            dir: &str,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.root_identity(dir)
        }
        fn adopt_root(
            &self,
            dir: &str,
            device_id: &str,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.adopt_root(dir, device_id)
        }
        fn enumerate(
            &self,
            directory: &vapor_providers::RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            *self
                .faults
                .listings
                .lock()
                .expect("listings")
                .entry(directory.as_str().to_string())
                .or_default() += 1;
            let mut faults = self.faults.faults.lock().expect("faults");
            if let Some((error, times)) = faults.get_mut(directory.as_str())
                && *times > 0
            {
                *times -= 1;
                return Err(error.clone());
            }
            drop(faults);
            self.inner.enumerate(directory)
        }
        fn stat(
            &self,
            path: &vapor_providers::RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.inner.stat(path)
        }
        fn content_hash(
            &self,
            path: &vapor_providers::RemotePath,
        ) -> Result<String, vapor_providers::ProviderError> {
            self.inner.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.inner.begin_upload(request)
        }
        fn begin_download(
            &self,
            request: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.inner.begin_download(request)
        }
        fn delete(
            &self,
            path: &vapor_providers::RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, vapor_providers::ProviderError> {
            self.inner.delete(path, op_id, seen)
        }
        fn move_object(
            &self,
            from: &vapor_providers::RemotePath,
            to: &vapor_providers::RemotePath,
            op_id: &str,
        ) -> Result<(), vapor_providers::ProviderError> {
            self.inner.move_object(from, to, op_id)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            self.inner.poll_changes(cursor, max)
        }
    }

    #[test]
    fn a_rate_limit_stops_a_scan_that_goes_on_from_where_it_stopped() {
        let faults = ListingFaults::default();
        let in_the_provider = faults.clone();
        let mut fixture =
            BidirectionalFixture::new_with_provider(vapor_shared::SyncMode::TwoWay, move |inner| {
                Box::new(FaultyListings {
                    inner,
                    faults: in_the_provider,
                })
            });
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        for folder in ["a", "b"] {
            std::fs::create_dir_all(fixture.cloud_root.join(folder)).expect("cloud folder");
        }
        fixture.converge(32);
        for folder in ["a", "b"] {
            std::fs::write(fixture.cloud_root.join(folder).join("new.txt"), b"new").expect("seed");
        }
        faults.fail(
            "b",
            vapor_providers::ProviderError::rate_limited(
                Some(Duration::from_secs(30)),
                "Drive rate limit exceeded (429)",
            ),
            1,
        );
        let root_listings = faults.root_listings();
        let root = fixture.watch_root.clone();
        control.request_reconcile();
        assert!(
            fixture.tick_until(250, |fixture| walks_of(fixture, &root)
                .first()
                .is_some_and(|walk| walk.attempt_count > 0)),
            "the scan stops at the limit"
        );
        let scan = walks_of(&fixture, &root).remove(0);
        let now = timestamp_ms(fixture.now_ms);
        assert!(
            scan.available_at >= now + Duration::from_secs(30),
            "the scan waits as long as the provider asked"
        );
        assert!(
            fixture
                .runtime
                .state_db()
                .retry_slowdown_until()
                .expect("slowdown")
                .is_some_and(|until| until > now),
            "the next listings go one at a time"
        );

        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .watch_root
                .join("b")
                .join("new.txt")
                .is_file()),
            "the scan goes on after the wait"
        );
        assert!(fixture.watch_root.join("a").join("new.txt").is_file());
        assert_eq!(
            faults.root_listings(),
            root_listings + 1,
            "the scan went on from the folder that stopped it, and did not start again"
        );
    }

    #[test]
    fn a_scan_that_stops_at_rate_limits_and_moves_on_between_them_is_not_blocked() {
        let faults = ListingFaults::default();
        let in_the_provider = faults.clone();
        let mut fixture =
            BidirectionalFixture::new_with_provider(vapor_shared::SyncMode::TwoWay, move |inner| {
                Box::new(FaultyListings {
                    inner,
                    faults: in_the_provider,
                })
            });
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        let folders = ["a", "b", "c", "d", "e", "f", "g"];
        for folder in folders {
            std::fs::create_dir_all(fixture.cloud_root.join(folder)).expect("cloud folder");
        }
        fixture.converge(32);
        for folder in folders {
            std::fs::write(fixture.cloud_root.join(folder).join("new.txt"), b"new").expect("seed");
        }
        // Each folder after the first meets one rate limit: the walk
        // compares a folder between two stops.
        for folder in &folders[1..] {
            faults.fail(
                folder,
                vapor_providers::ProviderError::rate_limited(
                    Some(Duration::from_secs(30)),
                    "Drive rate limit exceeded (429)",
                ),
                1,
            );
        }
        let root = fixture.watch_root.clone();
        control.request_reconcile();
        let mut most_tries = 0;
        let mut ever_blocked = false;
        for _ in 0..2_000 {
            if fixture.watch_root.join("g").join("new.txt").is_file() {
                break;
            }
            fixture.tick(1_000);
            if let Some(scan) = walks_of(&fixture, &root).first() {
                most_tries = most_tries.max(scan.attempt_count);
            }
            ever_blocked |= fixture.runtime.state_db().blocked_depth().expect("blocked") > 0;
        }
        assert!(
            fixture.watch_root.join("g").join("new.txt").is_file(),
            "the scan gets to the last folder"
        );
        assert!(!ever_blocked, "the scan is never shown as blocked");
        assert_eq!(
            most_tries, 1,
            "each stop after a folder was compared counts as the first"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_scan_that_stopped_keeps_the_questions_about_names_in_a_folder_that_it_set_aside() {
        let faults = ListingFaults::default();
        let in_the_provider = faults.clone();
        let mut fixture =
            BidirectionalFixture::new_with_provider(vapor_shared::SyncMode::TwoWay, move |inner| {
                Box::new(FaultyListings {
                    inner,
                    faults: in_the_provider,
                })
            });
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        let folder = fixture.watch_root.join("odd");
        std::fs::create_dir_all(&folder).expect("folder");
        let odd = folder.join("a\\b.txt");
        std::fs::write(&odd, b"odd").expect("seed");
        std::fs::create_dir_all(fixture.cloud_root.join("p")).expect("cloud folder");
        let asked = |fixture: &BidirectionalFixture| {
            fixture
                .runtime
                .state_db()
                .open_decision(crate::unsyncable::DECISION_KIND, Some(&odd))
                .expect("decision")
                .is_some()
        };
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| asked(fixture)),
            "the name is asked about"
        );
        fixture.converge(32);

        // The walk sets the first folder aside, then stops at the second
        // one and goes on from there after the wait. The scan of the
        // folder set aside is due before that, and waits.
        faults.fail(
            "odd",
            vapor_providers::ProviderError::transient("the cloud is unreachable"),
            usize::MAX,
        );
        faults.fail(
            "p",
            vapor_providers::ProviderError::rate_limited(
                Some(Duration::from_secs(30)),
                "Drive rate limit exceeded (429)",
            ),
            1,
        );
        let scanned_before = fixture.runtime.last_whole_scope_scan_at;
        let root_listings = faults.root_listings();
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.last_whole_scope_scan_at
                != scanned_before),
            "the scan ends"
        );
        assert_eq!(
            faults.faults.lock().expect("faults")["p"].1,
            0,
            "the scan stopped at the rate limit"
        );
        assert_eq!(
            faults.root_listings(),
            root_listings + 1,
            "the scan went on from its place: the scan of the folder set aside did not take it"
        );
        assert!(
            asked(&fixture),
            "the scan did not compare the folder, so the name is not gone"
        );
    }

    /// A profile on the filesystem provider whose listings fail where a
    /// test says, with the first scan done.
    fn a_profile_with_listing_faults() -> (
        BidirectionalFixture,
        Arc<crate::runtime_control::RuntimeControl>,
        ListingFaults,
    ) {
        let faults = ListingFaults::default();
        let in_the_provider = faults.clone();
        let mut fixture =
            BidirectionalFixture::new_with_provider(vapor_shared::SyncMode::TwoWay, move |inner| {
                Box::new(FaultyListings {
                    inner,
                    faults: in_the_provider,
                })
            });
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        fixture.converge(32);
        (fixture, control, faults)
    }

    fn a_rate_limit() -> vapor_providers::ProviderError {
        vapor_providers::ProviderError::rate_limited(
            Some(Duration::from_secs(30)),
            "Drive rate limit exceeded (429)",
        )
    }

    #[test]
    fn a_save_uploads_while_a_scan_waits_to_go_on_and_a_scan_that_waited_runs_after_it() {
        let (mut fixture, control, faults) = a_profile_with_listing_faults();
        for folder in ["a", "b"] {
            std::fs::create_dir_all(fixture.watch_root.join(folder)).expect("local folder");
            std::fs::create_dir_all(fixture.cloud_root.join(folder)).expect("cloud folder");
            std::fs::write(fixture.cloud_root.join(folder).join("new.txt"), b"new").expect("seed");
        }
        // The walk sets `a` aside, and its own scan is due in seconds;
        // then the walk stops at `b` for longer.
        faults.fail(
            "a",
            vapor_providers::ProviderError::transient("the cloud is unreachable"),
            1,
        );
        faults.fail("b", a_rate_limit(), 1);
        let scanned_before = fixture.runtime.last_whole_scope_scan_at;
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.scan_that_stopped.is_some()),
            "the scan stops at the rate limit"
        );

        let saved = fixture.write_local("saved.txt", b"saved here");
        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .cloud_root
                .join("saved.txt")
                .is_file()),
            "the save uploads"
        );
        assert!(
            fixture.runtime.scan_that_stopped.is_some(),
            "the save did not wait for the scan to go on"
        );
        assert!(saved.is_file());

        let a_file = fixture.watch_root.join("a").join("new.txt");
        assert!(
            fixture.tick_until(1_000, |_| a_file.is_file()),
            "the scan of the folder set aside runs"
        );
        assert_ne!(
            fixture.runtime.last_whole_scope_scan_at, scanned_before,
            "the scan of the folder set aside ran after the scan that stopped ended"
        );
        assert!(fixture.watch_root.join("b").join("new.txt").is_file());
    }

    #[test]
    fn a_question_that_a_scan_found_before_it_stopped_is_asked_while_the_scan_waits() {
        let (mut fixture, control, faults) = a_profile_with_listing_faults();
        // The clock of the fixture starts at the epoch, and a question
        // looks for an answer given in the minutes before it.
        fixture.tick(constants::engine::DECISION_APPLY_GRACE_SECONDS * 1_000);
        // A file here and a folder in the cloud under one name, and a
        // folder after it whose listing meets a rate limit.
        std::fs::write(fixture.watch_root.join("m"), b"a file here").expect("local file");
        std::fs::create_dir_all(fixture.cloud_root.join("m")).expect("cloud folder");
        std::fs::write(
            fixture.cloud_root.join("m").join("inner.txt"),
            b"in the cloud",
        )
        .expect("seed");
        std::fs::create_dir_all(fixture.watch_root.join("p")).expect("local folder");
        std::fs::create_dir_all(fixture.cloud_root.join("p")).expect("cloud folder");
        faults.fail("p", a_rate_limit(), 1);
        let asked = |fixture: &BidirectionalFixture| {
            fixture
                .runtime
                .state_db()
                .decisions(false)
                .expect("decisions")
                .iter()
                .any(|decision| decision.kind == crate::type_mismatch::DECISION_KIND)
        };
        let root = fixture.watch_root.clone();
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| asked(fixture)),
            "the question is asked"
        );
        let now = timestamp_ms(fixture.now_ms);
        assert!(
            walks_of(&fixture, &root)
                .first()
                .is_some_and(|scan| scan.available_at > now),
            "the question was asked in the tick of the stop, before the scan went on"
        );
    }

    #[test]
    fn a_scan_after_a_root_came_back_reads_the_tree_from_its_root() {
        let (mut fixture, control, faults) = a_profile_with_listing_faults();
        for folder in ["a", "b"] {
            std::fs::create_dir_all(fixture.cloud_root.join(folder)).expect("cloud folder");
        }
        fixture.converge(32);
        for folder in ["a", "b"] {
            std::fs::write(fixture.cloud_root.join(folder).join("new.txt"), b"new").expect("seed");
        }
        faults.fail("b", a_rate_limit(), 1);
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.scan_that_stopped.is_some()),
            "the scan stops at the rate limit"
        );

        // What a root that comes back, or an answer about a root, does:
        // the walk read the tree as it was before.
        let root_listings = faults.root_listings();
        fixture
            .runtime
            .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
            .expect("scan");
        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .watch_root
                .join("b")
                .join("new.txt")
                .is_file()),
            "the scan ends"
        );
        assert_eq!(
            faults.root_listings(),
            root_listings + 1,
            "the scan read the tree again from its root"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_scan_of_the_whole_tree_that_lists_a_folder_set_aside_ends_its_wait() {
        let Some((mut fixture, control, lock)) =
            a_profile_with_a_cloud_folder_that_cannot_be_listed()
        else {
            return;
        };
        let locked = fixture.watch_root.join("locked");
        control.request_reconcile();
        // The walk of the folder failed a few times, so it waits long.
        assert!(
            fixture.tick_until(1_000, |fixture| walks_of(fixture, &locked)
                .first()
                .is_some_and(|walk| walk.tries() >= 4)),
            "the walk of the folder fails"
        );
        assert!(fixture.runtime.cloud_dirs_set_aside.contains(&locked));

        // A scan of the whole tree that the user did not ask for, as the
        // daily one, lists the folder.
        drop(lock);
        let scanned_before = fixture.runtime.last_whole_scope_scan_at;
        fixture
            .runtime
            .enqueue_whole_scope_reconcile(timestamp_ms(fixture.now_ms))
            .expect("scan");
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.last_whole_scope_scan_at
                != scanned_before),
            "the scan ends"
        );
        assert!(!fixture.runtime.cloud_dirs_set_aside.contains(&locked));
        let now = timestamp_ms(fixture.now_ms);
        assert!(
            walks_of(&fixture, &locked)
                .iter()
                .all(|walk| walk.available_at <= now),
            "the walk of the folder does not wait any more"
        );
        assert!(locked.join("later.txt").is_file(), "the folder syncs");
    }

    #[test]
    fn a_scan_of_the_whole_tree_that_does_not_reach_a_folder_set_aside_keeps_its_wait() {
        let mut fixture = BidirectionalFixture::new();
        // The clock of the fixture starts at the epoch, and a question
        // looks for an answer given in the minutes before it.
        fixture.tick(constants::engine::DECISION_APPLY_GRACE_SECONDS * 1_000);
        // A file here and a folder in the cloud under one name: the walk
        // asks about the name, and does not go into the folder.
        std::fs::write(fixture.watch_root.join("sub"), b"a file here").expect("local file");
        std::fs::create_dir_all(fixture.cloud_root.join("sub").join("locked"))
            .expect("cloud folder");
        // An earlier walk set `sub/locked` aside: the cloud refused its
        // listing.
        let locked = fixture.watch_root.join("sub").join("locked");
        fixture
            .runtime
            .queue_walks_of_cloud_dirs_set_aside(
                vec![(
                    locked.clone(),
                    vapor_providers::ProviderError::permanent("Drive denied the operation (403)"),
                )],
                timestamp_ms(fixture.now_ms),
            )
            .expect("set aside");
        let waits_until = walks_of(&fixture, &locked)
            .first()
            .expect("the scan of the folder")
            .available_at;

        let scanned_before = fixture.runtime.last_whole_scope_scan_at;
        fixture
            .runtime
            .enqueue_whole_scope_reconcile(timestamp_ms(fixture.now_ms))
            .expect("scan");
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.last_whole_scope_scan_at
                != scanned_before),
            "the scan ends"
        );
        assert!(
            fixture.runtime.cloud_dirs_set_aside.contains(&locked),
            "the scan did not list the folder"
        );
        assert_eq!(
            walks_of(&fixture, &locked)
                .first()
                .map(|walk| walk.available_at),
            Some(waits_until),
            "the folder keeps its wait"
        );
    }

    #[test]
    fn a_reconcile_asked_while_the_scan_of_one_folder_waits_reads_that_folder_again_from_its_top() {
        let (mut fixture, control, faults) = a_profile_with_listing_faults();
        for folder in ["a/sub", "c"] {
            std::fs::create_dir_all(fixture.watch_root.join(folder)).expect("local folder");
            std::fs::create_dir_all(fixture.cloud_root.join(folder)).expect("cloud folder");
        }
        std::fs::write(fixture.cloud_root.join("a/sub/new.txt"), b"new").expect("seed");
        // The walk sets `a` aside. The scan of `a` then stops at `a/sub`
        // for longer.
        faults.fail(
            "a",
            vapor_providers::ProviderError::transient("the cloud is unreachable"),
            1,
        );
        faults.fail("a/sub", a_rate_limit(), 1);
        let folder = fixture.watch_root.join("a");
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.scan_that_stopped.is_some()
                && fixture
                    .runtime
                    .reconcile_walker
                    .as_ref()
                    .is_some_and(|walker| walker.subtree_root() == folder.as_path())),
            "the scan of the folder stops at the rate limit"
        );

        // A file that only a scan finds, out of the folder. The user asks
        // for a scan.
        std::fs::write(fixture.cloud_root.join("c/new.txt"), b"new").expect("seed");
        let listings_of_the_folder = faults.listings_of("a");
        let scanned_before = fixture.runtime.last_whole_scope_scan_at;
        control.request_reconcile();
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.last_whole_scope_scan_at
                != scanned_before
                && walks_of(fixture, &folder).is_empty()),
            "the scan of the tree and the scan of the folder end"
        );
        assert!(fixture.watch_root.join("c/new.txt").is_file());
        assert!(fixture.watch_root.join("a/sub/new.txt").is_file());
        assert_eq!(
            faults.listings_of("a"),
            listings_of_the_folder + 2,
            "the scan of the tree listed the folder, and the scan of the folder read it again from its top"
        );
    }

    /// Queues the scan of `folder` and fails it once with `reason`, as a
    /// listing of its own that failed leaves it. Its retry is due at
    /// once.
    fn a_scan_that_failed_once(
        fixture: &mut BidirectionalFixture,
        folder: &std::path::Path,
        reason: &str,
    ) {
        let now = timestamp_ms(fixture.now_ms);
        let state_db = &mut fixture.runtime.state_db;
        state_db
            .enqueue_intents_coalesced(
                &[(
                    folder.to_path_buf(),
                    PendingIntentKind::ReconcileSubtree,
                    now,
                )],
                crate::safeguards::IntentSource::ReconcileBacklog,
            )
            .expect("queue");
        let leased = state_db.lease_ready_batch(now, 8).expect("lease");
        assert_eq!(leased.len(), 1, "the scan is the one row that is due");
        state_db
            .schedule_retry(
                leased[0].id,
                vapor_shared::RetryFailureKind::Transient,
                reason,
                now,
            )
            .expect("retry");
        state_db
            .make_due_now(folder, PendingIntentKind::ReconcileSubtree, now)
            .expect("due now");
    }

    #[test]
    fn a_scan_that_waits_behind_a_scan_that_stopped_keeps_the_reason_of_its_last_failure() {
        let (mut fixture, _control, faults) = a_profile_with_listing_faults();
        std::fs::create_dir_all(fixture.watch_root.join("b")).expect("local folder");
        std::fs::create_dir_all(fixture.cloud_root.join("b")).expect("cloud folder");
        faults.fail("b", a_rate_limit(), 1);
        fixture
            .runtime
            .enqueue_whole_scope_reconcile(timestamp_ms(fixture.now_ms))
            .expect("scan");
        assert!(
            fixture.tick_until(1_000, |fixture| fixture.runtime.scan_that_stopped.is_some()),
            "the scan stops at the rate limit"
        );

        // The scan of a folder failed before, and is due while the scan
        // that stopped waits.
        let folder = fixture.watch_root.join("a");
        a_scan_that_failed_once(&mut fixture, &folder, "the cloud is unreachable");
        assert!(
            fixture.tick_until(1_000, |fixture| walks_of(fixture, &folder)
                .first()
                .is_some_and(|scan| scan.available_at > timestamp_ms(fixture.now_ms))),
            "the scan of the folder waits behind the scan that stopped"
        );
        assert_eq!(
            walks_of(&fixture, &folder)[0].last_error.as_deref(),
            Some("the cloud is unreachable"),
            "the status names the failure, not the wait"
        );
    }

    #[test]
    fn a_scan_that_waits_for_the_cursor_of_the_feed_keeps_the_reason_of_its_last_failure() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        // The scan of a folder failed before. A restart, and the feed
        // does not know the stored cursor any more: scans wait for the
        // poll that takes a new one.
        let folder = fixture.watch_root.join("a");
        a_scan_that_failed_once(&mut fixture, &folder, "the cloud is unreachable");
        let cursor_key = format!(
            "{}{}",
            constants::provider::CHANGES_CURSOR_STATE_KEY_PREFIX,
            fixture.runtime.profile_id
        );
        fixture
            .runtime
            .state_db
            .set_state(&cursor_key, "999999", timestamp_ms(fixture.now_ms))
            .expect("stale cursor");
        fixture.runtime.remote_poller = RemotePoller::new(&fixture.runtime.profile_id.clone());
        assert!(
            fixture.tick_until(1_000, |fixture| walks_of(fixture, &folder)
                .first()
                .is_some_and(|scan| scan.leased_at.is_none()
                    && scan.available_at > timestamp_ms(fixture.now_ms))),
            "the scan of the folder waits for the cursor"
        );
        assert_eq!(
            walks_of(&fixture, &folder)[0].last_error.as_deref(),
            Some("the cloud is unreachable"),
            "the status names the failure, not the wait"
        );
    }

    #[test]
    fn requested_reconcile_downloads_external_cloud_file_and_drains() {
        // The e2e S10 shape: a file appears in the cloud root without a
        // feed event (external write) and the user runs `vapor
        // reconcile`. The scheduled download must complete and the queue
        // drain: nothing may wedge leased.
        let mut fixture = BidirectionalFixture::new();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        fixture.tick(6_000); // baseline

        std::fs::write(fixture.cloud_root.join("external.txt"), b"external payload")
            .expect("seed cloud file without a feed event");
        control.request_reconcile();

        let mut drained = false;
        for _ in 0..30 {
            fixture.tick(1_000);
            if fixture.runtime.state_db().queue_depth().expect("depth") == 0
                && fixture.watch_root.join("external.txt").is_file()
            {
                drained = true;
                break;
            }
        }
        let leftovers = fixture
            .runtime
            .state_db()
            .list_queue_intents(16)
            .expect("list");
        assert!(
            drained,
            "queue must drain and the external file must download; leftovers: {leftovers:?}"
        );
    }

    #[test]
    fn a_scan_that_the_user_asks_for_holds_no_other_work() {
        let mut fixture = BidirectionalFixture::new();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        // A tree that a scan needs many ticks for: far more than a
        // file needs from its event to the cloud.
        for folder in 0..2_000 {
            std::fs::create_dir_all(fixture.watch_root.join(format!("tree/folder-{folder:04}")))
                .expect("folder");
        }
        fixture.converge(96);
        assert!(
            fixture.runtime.running_reconcile_intent_id.is_none(),
            "the scan of the start ended"
        );

        // The user asks for a scan, and saves a file while it walks.
        control.request_reconcile();
        fixture.tick(250);
        assert!(
            fixture.runtime.running_reconcile_intent_id.is_some(),
            "the scan that was asked for walks"
        );
        let saved = fixture.watch_root.join("saved.txt");
        std::fs::write(&saved, b"saved while the scan walks").expect("save");
        fixture.record_local_event(&saved, FsEventKind::Created, fixture.now_ms);
        let mut synced_next_to_the_scan = false;
        for _ in 0..8 {
            fixture.tick(250);
            if fixture.cloud_root.join("saved.txt").is_file() {
                synced_next_to_the_scan = fixture.runtime.running_reconcile_intent_id.is_some();
                break;
            }
        }
        assert!(
            synced_next_to_the_scan,
            "the file syncs while the scan still walks, and does not wait for its end"
        );
    }

    #[test]
    fn ignored_names_never_cross_sides_or_manufacture_conflicts() {
        // The `.DS_Store` shape from manual testing: Finder writes
        // divergent metadata into both the watched root and the cloud
        // mirror. Ignore rules must hold in *both* directions, through
        // the changes feed and through a requested reconcile, so the
        // divergence never downloads, never uploads, and never produces
        // a keep-both conflict copy.
        let mut fixture = BidirectionalFixture::new();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        fixture.tick(6_000); // baseline

        std::fs::write(fixture.watch_root.join(".DS_Store"), b"local finder state")
            .expect("seed local");
        std::fs::write(
            fixture.cloud_root.join(".DS_Store"),
            b"divergent cloud bytes",
        )
        .expect("seed cloud");
        fixture.feed.emit_created(
            fixture.cloud_root.join(".DS_Store"),
            timestamp_ms(fixture.now_ms),
        );
        // Control file proving the pipeline still moves real content.
        std::fs::write(fixture.cloud_root.join("real.txt"), b"real payload").expect("seed cloud");

        control.request_reconcile();
        fixture.converge(20);

        assert_eq!(
            std::fs::read(fixture.watch_root.join("real.txt")).expect("control file downloads"),
            b"real payload"
        );
        assert_eq!(
            std::fs::read(fixture.watch_root.join(".DS_Store")).expect("local bytes"),
            b"local finder state",
            "local ignored file must never be overwritten from the cloud side"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join(".DS_Store")).expect("cloud bytes"),
            b"divergent cloud bytes",
            "cloud ignored file must never be overwritten from the local side"
        );
        for root in [&fixture.watch_root, &fixture.cloud_root] {
            let conflicts: Vec<_> = std::fs::read_dir(root)
                .expect("read root")
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().contains("~conflict-"))
                .collect();
            assert!(
                conflicts.is_empty(),
                "ignored divergence must not manufacture conflict copies: {conflicts:?}"
            );
        }
    }

    #[test]
    fn local_deletion_propagates_even_when_a_write_fragment_arrives_last() {
        // Real fs-watch backends split one unlink into several
        // fragments and the write-kind one can land last (FSEvents flag
        // coalescing). The delete must still reach the cloud: read as
        // an upload, it would end as "vanished before upload" and leave
        // the remote copy there for ever.
        let mut fixture = BidirectionalFixture::new();
        std::fs::write(fixture.watch_root.join("doomed.txt"), b"payload").expect("seed");
        fixture.record_local_event(
            &fixture.watch_root.join("doomed.txt"),
            FsEventKind::Created,
            fixture.now_ms,
        );
        fixture.converge(12);
        assert!(
            fixture.cloud_root.join("doomed.txt").is_file(),
            "seed file must upload first"
        );

        std::fs::remove_file(fixture.watch_root.join("doomed.txt")).expect("unlink");
        fixture.record_local_event(
            &fixture.watch_root.join("doomed.txt"),
            FsEventKind::Removed,
            fixture.now_ms,
        );
        // The trailing write-kind fragment notify delivers after the
        // unlink: the part that must not flip the intent to Upload.
        fixture.record_local_event(
            &fixture.watch_root.join("doomed.txt"),
            FsEventKind::Modified,
            fixture.now_ms,
        );

        fixture.converge(12);
        assert!(
            !fixture.cloud_root.join("doomed.txt").exists(),
            "the local deletion must propagate to the cloud"
        );
    }

    #[test]
    fn a_renamed_directory_uploads_its_children_and_removes_the_old_tree_remotely() {
        // A directory rename reaches the daemon as Removed(old) +
        // Created(new) with no events for the children. The new
        // directory's files must upload (reported as synthesized
        // events) and the old remote tree must go, file by file, through
        // the guarded delete path.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let old_dir = fixture.watch_root.join("folder");
        std::fs::create_dir_all(old_dir.join("sub")).expect("dirs");
        std::fs::write(old_dir.join("a.txt"), b"child a").expect("a");
        std::fs::write(old_dir.join("sub/b.txt"), b"child b").expect("b");
        for name in ["a.txt", "sub/b.txt"] {
            fixture.record_local_event(&old_dir.join(name), FsEventKind::Created, fixture.now_ms);
        }
        fixture.converge(12);
        assert!(
            fixture.cloud_root.join("folder/sub/b.txt").is_file(),
            "seed must upload"
        );

        let new_dir = fixture.watch_root.join("moved");
        std::fs::rename(&old_dir, &new_dir).expect("rename directory");
        fixture.record_local_event(&old_dir, FsEventKind::Removed, fixture.now_ms);
        fixture.record_local_event(&new_dir, FsEventKind::Created, fixture.now_ms);
        // Directory events debounce like any other; the synthesized
        // child events then need their own window.
        fixture.converge(24);

        assert_eq!(
            std::fs::read(fixture.cloud_root.join("moved/a.txt")).expect("moved a"),
            b"child a"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("moved/sub/b.txt")).expect("moved b"),
            b"child b"
        );
        assert!(
            !fixture.cloud_root.join("folder").exists(),
            "the old remote tree must be removed: {:?}",
            files_in(&fixture.cloud_root)
        );
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);
    }

    #[test]
    fn a_folder_that_moves_in_with_an_ignore_file_syncs_by_the_rules_of_that_file() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        // A project made elsewhere, then moved in: the watcher reports
        // the folder, and nothing for the files under it.
        let staged = fixture
            .watch_root
            .parent()
            .expect("parent")
            .join("staged-project");
        std::fs::create_dir_all(staged.join("src")).expect("dirs");
        std::fs::write(staged.join(".gitignore"), "secret.env\nbuild-output/\n").expect("rules");
        std::fs::write(staged.join("secret.env"), b"TOKEN=not-for-the-cloud").expect("secret");
        std::fs::write(staged.join("src/main.rs"), b"fn main() {}").expect("source");
        std::fs::create_dir_all(staged.join("build-output")).expect("dirs");
        std::fs::write(staged.join("build-output/app.bin"), b"binary").expect("output");
        let project = fixture.watch_root.join("project");
        std::fs::rename(&staged, &project).expect("move in");
        fixture.record_local_event(&project, FsEventKind::Created, fixture.now_ms);
        // The folder's event, the reload of the rules, then the events
        // of its files, each with a quiet window of its own.
        for _ in 0..4 {
            fixture.tick(6_000);
        }
        fixture.converge(24);

        assert_eq!(
            std::fs::read(fixture.cloud_root.join("project/src/main.rs")).expect("source"),
            b"fn main() {}"
        );
        assert!(fixture.cloud_root.join("project/.gitignore").is_file());
        assert!(
            !fixture.cloud_root.join("project/secret.env").exists()
                && !fixture.cloud_root.join("project/build-output").exists(),
            "what the folder's own rules hide never reaches the cloud: {:?}",
            files_in(&fixture.cloud_root)
        );
    }

    #[test]
    fn shutdown_flush_persists_events_still_inside_their_debounce_window() {
        // A write reported by the watcher moments before SIGTERM has not
        // stabilized yet. The shutdown flush must turn it into a durable
        // intent instead of leaving it in memory for the process to take
        // with it.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let file = fixture.watch_root.join("late.txt");
        std::fs::write(&file, b"written just before shutdown").expect("seed");
        fixture.record_local_event(&file, FsEventKind::Created, fixture.now_ms);
        // One immediate tick: the event is inside its quiet window, so
        // nothing reaches the durable queue yet.
        let report = fixture.tick(10);
        assert_eq!(
            report.durable_enqueues, 0,
            "the event must still be debouncing"
        );
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);

        let flushed = fixture
            .runtime
            .flush_for_shutdown(timestamp_ms(fixture.now_ms + 20))
            .expect("flush");
        assert_eq!(flushed, 1);
        assert_eq!(
            fixture.runtime.state_db().pending_depth().expect("pending"),
            1,
            "the write is durable"
        );
        let diagnostics =
            fixture
                .runtime
                .work_items("default", 10, timestamp_ms(fixture.now_ms + 20));
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].path, file.display().to_string());
        assert_eq!(diagnostics[0].action, "upload");
    }

    #[test]
    fn editing_a_file_last_synced_from_an_external_write_uploads_without_conflict() {
        // Real-provider everyday shape: an external writer changes the
        // cloud file (no op-id tag), we download it, then the user edits
        // locally. The upload must overwrite: the index hash proves the
        // remote is exactly what we synced from. This used to
        // manufacture a keep-both copy on every such round-trip.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // baseline

        std::fs::write(fixture.cloud_root.join("shared.txt"), b"external v1")
            .expect("external cloud write");
        fixture.feed.emit_created(
            fixture.cloud_root.join("shared.txt"),
            timestamp_ms(fixture.now_ms),
        );
        fixture.converge(12);
        assert_eq!(
            std::fs::read(fixture.watch_root.join("shared.txt")).expect("downloaded"),
            b"external v1"
        );

        std::fs::write(fixture.watch_root.join("shared.txt"), b"local edit v2")
            .expect("local edit");
        fixture.record_local_event(
            &fixture.watch_root.join("shared.txt"),
            FsEventKind::Modified,
            fixture.now_ms,
        );
        fixture.converge(12);

        assert_eq!(
            std::fs::read(fixture.cloud_root.join("shared.txt")).expect("uploaded"),
            b"local edit v2"
        );
        for root in [&fixture.watch_root, &fixture.cloud_root] {
            let conflicts: Vec<_> = std::fs::read_dir(root)
                .expect("read root")
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().contains("~conflict-"))
                .collect();
            assert!(
                conflicts.is_empty(),
                "editing after syncing from an external write must not conflict: {conflicts:?}"
            );
        }
    }

    // ---- A one-way mode asks before it runs ----

    #[test]
    fn a_one_way_profile_syncs_nothing_until_the_user_confirms_the_mode() {
        let mut fixture =
            BidirectionalFixture::unconfirmed_with_mode(vapor_shared::SyncMode::PullOnly);
        let local_only = fixture.watch_root.join("only-here.txt");
        std::fs::write(&local_only, b"a pull-only mirror removes this").expect("seed local");
        std::fs::write(fixture.cloud_root.join("from-cloud.txt"), b"cloud").expect("seed cloud");
        fixture
            .runtime
            .schedule_startup_reconcile(timestamp_ms(fixture.now_ms))
            .expect("startup scan");
        for _ in 0..10 {
            fixture.tick(6_000);
        }
        assert!(local_only.exists(), "nothing is removed before the answer");
        assert!(
            !fixture.watch_root.join("from-cloud.txt").exists(),
            "nothing syncs before the answer, the safe direction included"
        );
        let snapshot = fixture.runtime.app.snapshot().clone();
        assert_eq!(snapshot.run_state, RunState::Error);
        assert!(
            snapshot
                .reason
                .contains("pull-only needs your confirmation")
                && snapshot.reason.contains("vapor decisions list"),
            "{:?}",
            snapshot.reason
        );

        // A pause and a resume do not hide the question behind "running".
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        control.request_pause();
        fixture.tick(1_000);
        assert_eq!(fixture.runtime.app.snapshot().run_state, RunState::Paused);
        control.request_resume();
        fixture.tick(1_000);
        let resumed = fixture.runtime.app.snapshot().clone();
        assert_eq!(resumed.run_state, RunState::Error);
        assert!(
            resumed.reason.contains("pull-only needs your confirmation"),
            "{:?}",
            resumed.reason
        );
        assert!(local_only.exists());
        let decision = fixture
            .runtime
            .state_db()
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .find(|decision| decision.kind == constants::decision::KIND_ONE_WAY_MODE)
            .expect("the question is a decision");
        assert!(
            decision
                .question
                .contains("removes each file that is only on this device")
        );
        assert_eq!(decision.options.len(), 1);
        assert_eq!(decision.options[0].key, constants::decision::OPTION_ENABLE);

        fixture
            .runtime
            .acknowledge_one_way_mode(timestamp_ms(fixture.now_ms));
        fixture.converge(20);
        assert!(!local_only.exists(), "confirmed: the mirror removes it");
        assert_eq!(
            std::fs::read(fixture.watch_root.join("from-cloud.txt")).expect("mirrored"),
            b"cloud"
        );
        assert_eq!(fixture.runtime.app.snapshot().run_state, RunState::Running);
    }

    #[test]
    fn a_confirmation_holds_for_one_mode_and_one_pair_of_roots() {
        let temp = TempDir::new().expect("temp dir");
        let watch_root = temp.path().join("watch");
        let cloud_root = temp.path().join("cloud");
        let other_cloud = temp.path().join("other-cloud");
        for directory in [&watch_root, &cloud_root, &other_cloud] {
            std::fs::create_dir_all(directory).expect("dir");
        }
        let database_path = temp.path().join("state/vapor.sqlite");
        let start = |mode: vapor_shared::SyncMode, cloud: &std::path::Path| {
            DaemonRuntime::build(
                SyncScope {
                    local_root: Some(watch_root.clone()),
                    cloud_root: cloud.to_string_lossy().into_owned(),
                    sync_mode: mode,
                },
                EventPathFilterOptions::default(),
                DurableStateDb::open(&database_path).expect("open durable state db"),
                Box::new(vapor_providers::FilesystemProvider::new()),
                Arc::new(StaticMetricsSampler::default()),
                Arc::new(crate::clock::ManualClock::at_now()),
                false,
            )
            .expect("runtime")
        };
        let open_questions = |runtime: &DaemonRuntime| {
            runtime
                .state_db()
                .decisions(false)
                .expect("decisions")
                .into_iter()
                .filter(|decision| {
                    decision.kind == constants::decision::KIND_ONE_WAY_MODE && decision.is_open()
                })
                .count()
        };

        let mut first = start(vapor_shared::SyncMode::PushOnly, &cloud_root);
        assert_eq!(open_questions(&first), 1);
        first.acknowledge_one_way_mode(timestamp_ms(1));
        drop(first);

        // The same mirror on the next start: no question.
        let again = start(vapor_shared::SyncMode::PushOnly, &cloud_root);
        assert!(again.one_way_hold.is_none());
        assert_eq!(open_questions(&again), 0);
        drop(again);

        // Another cloud folder is another mirror, and so is the other
        // mode: each one asks.
        let moved = start(vapor_shared::SyncMode::PushOnly, &other_cloud);
        assert!(moved.one_way_hold.is_some());
        assert_eq!(open_questions(&moved), 1);
        drop(moved);
        let flipped = start(vapor_shared::SyncMode::PullOnly, &cloud_root);
        assert!(flipped.one_way_hold.is_some());
        assert_eq!(
            open_questions(&flipped),
            1,
            "the question about the other mirror is withdrawn, not left open"
        );
        drop(flipped);

        // Back to two-way: nothing to confirm, and no question stays.
        let two_way = start(vapor_shared::SyncMode::TwoWay, &cloud_root);
        assert!(two_way.one_way_hold.is_none());
        assert_eq!(open_questions(&two_way), 0);
        drop(two_way);

        // The first mirror again, after the profile ran both ways: the
        // old confirmation does not cover what changed since.
        let back = start(vapor_shared::SyncMode::PushOnly, &cloud_root);
        assert!(back.one_way_hold.is_some());
        assert_eq!(open_questions(&back), 1);
    }

    #[test]
    fn a_confirmation_from_another_surface_releases_a_held_mirror() {
        let temp = TempDir::new().expect("temp dir");
        let watch_root = temp.path().join("watch");
        let cloud_root = temp.path().join("cloud");
        for directory in [&watch_root, &cloud_root] {
            std::fs::create_dir_all(directory).expect("dir");
        }
        let database_path = temp.path().join("state/vapor.sqlite");
        let start = || {
            DaemonRuntime::build(
                SyncScope {
                    local_root: Some(watch_root.clone()),
                    cloud_root: cloud_root.to_string_lossy().into_owned(),
                    sync_mode: vapor_shared::SyncMode::PullOnly,
                },
                EventPathFilterOptions::default(),
                DurableStateDb::open(&database_path).expect("open durable state db"),
                Box::new(vapor_providers::FilesystemProvider::new()),
                Arc::new(StaticMetricsSampler::default()),
                Arc::new(crate::clock::ManualClock::at_now()),
                false,
            )
            .expect("runtime")
        };
        let open_questions = |runtime: &DaemonRuntime| {
            runtime
                .state_db()
                .decisions(false)
                .expect("decisions")
                .into_iter()
                .filter(|decision| {
                    decision.kind == constants::decision::KIND_ONE_WAY_MODE && decision.is_open()
                })
                .count()
        };
        // What `vapor profiles add` does on a terminal after a yes: it
        // writes the confirmation through a connection of its own.
        let confirm_elsewhere = |runtime: &DaemonRuntime| {
            let scope = runtime.sync_scope.clone();
            let mut other = DurableStateDb::open(&database_path).expect("second connection");
            crate::one_way::acknowledge(
                &mut other,
                scope.sync_mode,
                scope.local_root.as_deref().expect("local root"),
                &scope.cloud_root,
                timestamp_ms(1),
            )
            .expect("confirm");
        };

        // The daemon composed the profile before the confirmation
        // landed: it asks, then finds the confirmation and runs.
        let mut held = start();
        assert!(held.one_way_hold.is_some());
        assert_eq!(open_questions(&held), 1);
        confirm_elsewhere(&held);
        held.tick(timestamp_ms(2)).expect("tick");
        assert!(held.one_way_hold.is_none());
        assert_eq!(open_questions(&held), 0);
        assert_eq!(held.app.snapshot().run_state, RunState::Running);
        drop(held);

        // A question left open by a daemon that stopped before the
        // confirmation landed is withdrawn at the next start.
        let mut other = DurableStateDb::open(&database_path).expect("second connection");
        other
            .delete_state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY)
            .expect("forget");
        drop(other);
        let asks = start();
        assert_eq!(open_questions(&asks), 1);
        confirm_elsewhere(&asks);
        drop(asks);
        let runs = start();
        assert!(runs.one_way_hold.is_none());
        assert_eq!(open_questions(&runs), 0);
    }

    // ---- A change in only the spelling of a name ----

    /// The user-visible names in a folder, as the filesystem spells them.
    pub(super) fn names_in(directory: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .expect("list")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with(".vapor"))
            .filter(|name| !name.ends_with(".vapor-meta.json"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_local_rename_that_changes_only_the_case_moves_the_cloud_object() {
        let mut fixture = BidirectionalFixture::new().watching_the_local_tree();
        fixture.tick(6_000); // baseline
        std::fs::write(fixture.watch_root.join("report.txt"), b"quarterly").expect("seed");
        fixture.converge(12);
        assert_eq!(names_in(&fixture.cloud_root), vec!["report.txt"]);

        std::fs::rename(
            fixture.watch_root.join("report.txt"),
            fixture.watch_root.join("Report.txt"),
        )
        .expect("rename");
        for _ in 0..30 {
            fixture.tick(1_000);
        }
        fixture.converge(12);

        assert_eq!(names_in(&fixture.watch_root), vec!["Report.txt"]);
        assert_eq!(names_in(&fixture.cloud_root), vec!["Report.txt"]);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Report.txt")).expect("cloud"),
            b"quarterly"
        );
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0
        );
        assert_eq!(fixture.runtime.conflict_count(), 0);
    }

    #[test]
    fn a_cloud_rename_that_changes_only_the_case_renames_the_local_file() {
        let mut fixture = BidirectionalFixture::new().watching_the_local_tree();
        fixture.tick(6_000); // baseline
        std::fs::write(fixture.watch_root.join("notes.txt"), b"minutes").expect("seed");
        fixture.converge(12);
        assert_eq!(names_in(&fixture.cloud_root), vec!["notes.txt"]);

        std::fs::rename(
            fixture.cloud_root.join("notes.txt"),
            fixture.cloud_root.join("Notes.txt"),
        )
        .expect("cloud rename");
        fixture.feed.emit_removed(
            fixture.cloud_root.join("notes.txt"),
            timestamp_ms(fixture.now_ms),
        );
        fixture.feed.emit_created(
            fixture.cloud_root.join("Notes.txt"),
            timestamp_ms(fixture.now_ms),
        );
        for _ in 0..30 {
            fixture.tick(1_000);
        }
        fixture.converge(12);

        assert_eq!(names_in(&fixture.cloud_root), vec!["Notes.txt"]);
        assert_eq!(names_in(&fixture.watch_root), vec!["Notes.txt"]);
        assert_eq!(
            std::fs::read(fixture.watch_root.join("Notes.txt")).expect("local"),
            b"minutes"
        );
        assert_eq!(
            fixture.runtime.state_db().queue_depth().expect("depth"),
            0,
            "{:?}",
            fixture.runtime.state_db().queued_summaries()
        );
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0,
            "{:?}",
            fixture.runtime.state_db().failed_summaries()
        );
        assert_eq!(fixture.runtime.conflict_count(), 0);
    }

    #[test]
    fn a_local_folder_rename_that_changes_only_the_case_reaches_the_cloud() {
        let mut fixture = BidirectionalFixture::new().watching_the_local_tree();
        fixture.tick(6_000); // baseline
        std::fs::create_dir(fixture.watch_root.join("photos")).expect("dir");
        std::fs::write(fixture.watch_root.join("photos/a.jpg"), b"first").expect("seed");
        std::fs::write(fixture.watch_root.join("photos/b.jpg"), b"second").expect("seed");
        fixture.converge(12);
        assert_eq!(names_in(&fixture.cloud_root), vec!["photos"]);

        std::fs::rename(
            fixture.watch_root.join("photos"),
            fixture.watch_root.join("Photos"),
        )
        .expect("rename");
        for _ in 0..40 {
            fixture.tick(1_000);
        }
        fixture.converge(24);

        assert_eq!(names_in(&fixture.watch_root), vec!["Photos"]);
        assert_eq!(names_in(&fixture.cloud_root), vec!["Photos"]);
        assert_eq!(
            names_in(&fixture.cloud_root.join("Photos")),
            vec!["a.jpg", "b.jpg"]
        );
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_spelling_changed_while_the_cloud_folder_cannot_be_read_is_carried_when_it_can() {
        use std::os::unix::fs::PermissionsExt;
        let mut fixture = BidirectionalFixture::new().watching_the_local_tree();
        fixture.tick(6_000); // baseline
        let root = fixture.watch_root.clone();
        std::fs::write(root.join("report.txt"), "quarterly").expect("seed");
        fixture.converge(12);
        assert_eq!(names_in(&fixture.cloud_root), vec!["report.txt"]);

        // The cloud folder cannot be read for a while (a share that
        // lost its permissions), and the name changes spelling on this
        // device in that time. "Not there" is not what the cloud says:
        // nothing can be asked.
        let readable = std::fs::metadata(&fixture.cloud_root)
            .expect("stat")
            .permissions();
        std::fs::set_permissions(&fixture.cloud_root, std::fs::Permissions::from_mode(0o000))
            .expect("lock the cloud folder");
        std::fs::rename(root.join("report.txt"), root.join("Report.txt")).expect("rename");
        for _ in 0..12 {
            fixture.tick(1_000);
        }
        std::fs::set_permissions(&fixture.cloud_root, readable).expect("unlock");

        // The rename is still this device's change: it goes to the
        // cloud, and it is not undone here.
        for _ in 0..60 {
            fixture.tick(1_000);
        }
        fixture.converge(24);
        assert_eq!(names_in(&root), vec!["Report.txt"]);
        assert_eq!(names_in(&fixture.cloud_root), vec!["Report.txt"]);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Report.txt")).expect("cloud"),
            b"quarterly"
        );
    }

    #[test]
    fn work_inside_a_folder_just_renamed_by_case_is_synced_as_what_it_is() {
        let mut fixture = BidirectionalFixture::new().watching_the_local_tree();
        fixture.tick(6_000); // baseline
        let root = fixture.watch_root.clone();
        std::fs::create_dir_all(root.join("Folder/inner")).expect("dirs");
        for (name, body) in [
            ("Folder/edit.txt", "the synced bytes"),
            ("Folder/gone.txt", "to be deleted"),
            ("Folder/keep.txt", "untouched"),
            ("Folder/inner/1.txt", "one"),
            ("Folder/inner/2.txt", "two"),
        ] {
            std::fs::write(root.join(name), body).expect("seed");
        }
        fixture.converge(12);
        assert_eq!(names_in(&fixture.cloud_root), vec!["Folder"]);

        // The rename, and a second and a half later an edit, a
        // deletion, and a rename of a folder inside it: before the
        // rename itself is through its quiet window.
        std::fs::rename(root.join("Folder"), root.join("FOLDER")).expect("rename");
        fixture.tick(1_500);
        std::fs::write(root.join("FOLDER/edit.txt"), "edited after the rename").expect("edit");
        std::fs::remove_file(root.join("FOLDER/gone.txt")).expect("delete");
        std::fs::rename(root.join("FOLDER/inner"), root.join("FOLDER/moved")).expect("rename");
        for _ in 0..60 {
            fixture.tick(1_000);
        }
        fixture.converge(24);

        for side in [&fixture.watch_root, &fixture.cloud_root] {
            assert_eq!(names_in(side), vec!["FOLDER"], "{}", side.display());
            assert_eq!(
                names_in(&side.join("FOLDER")),
                vec!["edit.txt", "keep.txt", "moved"],
                "{}",
                side.display()
            );
            assert_eq!(
                names_in(&side.join("FOLDER/moved")),
                vec!["1.txt", "2.txt"],
                "{}",
                side.display()
            );
            assert_eq!(
                std::fs::read(side.join("FOLDER/edit.txt")).expect("edit"),
                b"edited after the rename",
                "{}",
                side.display()
            );
        }
        assert_eq!(fixture.runtime.conflict_count(), 0);
        assert_eq!(
            fixture.runtime.state_db().queue_depth().expect("depth"),
            0,
            "{:?}",
            fixture.runtime.state_db().queued_summaries()
        );
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0,
            "{:?}",
            fixture.runtime.state_db().failed_summaries()
        );

        // What the cloud says about the move of the folder is not a
        // change: nothing comes down, and nothing leaves this device.
        let at = timestamp_ms(fixture.now_ms);
        fixture
            .feed
            .emit_removed(fixture.cloud_root.join("Folder"), at);
        fixture
            .feed
            .emit_removed(fixture.cloud_root.join("Folder/keep.txt"), at);
        for name in ["FOLDER/keep.txt", "FOLDER/edit.txt", "FOLDER/moved/1.txt"] {
            fixture.feed.emit_created(fixture.cloud_root.join(name), at);
        }
        fixture.converge(12);
        assert_eq!(
            names_in(&fixture.watch_root.join("FOLDER")),
            vec!["edit.txt", "keep.txt", "moved"]
        );
        assert_eq!(fixture.runtime.conflict_count(), 0);
    }

    #[test]
    fn a_folder_renamed_in_the_cloud_by_capitals_only_is_renamed_here() {
        let mut fixture = BidirectionalFixture::new().watching_the_local_tree();
        fixture.tick(6_000); // baseline
        std::fs::create_dir(fixture.watch_root.join("CaseDir")).expect("dir");
        std::fs::write(fixture.watch_root.join("CaseDir/a.txt"), b"first").expect("seed");
        std::fs::write(fixture.watch_root.join("CaseDir/b.txt"), b"second").expect("seed");
        fixture.converge(12);
        assert_eq!(names_in(&fixture.cloud_root), vec!["CaseDir"]);

        // The rename in the cloud, as its watcher reports it: the files
        // under the new spelling appear, the ones under the old one go.
        std::fs::rename(
            fixture.cloud_root.join("CaseDir"),
            fixture.cloud_root.join("casedir"),
        )
        .expect("rename in the cloud");
        let at = timestamp_ms(fixture.now_ms);
        for name in ["a.txt", "b.txt"] {
            fixture
                .feed
                .emit_removed(fixture.cloud_root.join("CaseDir").join(name), at);
            fixture
                .feed
                .emit_created(fixture.cloud_root.join("casedir").join(name), at);
        }
        for _ in 0..20 {
            fixture.tick(1_000);
        }
        fixture.converge(24);

        assert_eq!(names_in(&fixture.watch_root), vec!["casedir"]);
        assert_eq!(names_in(&fixture.cloud_root), vec!["casedir"]);
        assert_eq!(
            names_in(&fixture.watch_root.join("casedir")),
            vec!["a.txt", "b.txt"]
        );
        assert_eq!(fixture.runtime.conflict_count(), 0);
        assert_eq!(fixture.runtime.state_db().queue_depth().expect("depth"), 0);
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0
        );
    }

    /// Syncs `name` through one offline run and returns the fixture.
    pub(super) fn offline_fixture_with_synced(name: &str, body: &[u8]) -> OfflineFixture {
        let fixture = OfflineFixture::new();
        std::fs::write(fixture.watch_root.join(name), body).expect("seed");
        drop(fixture.run(&[]));
        assert_eq!(names_in(&fixture.cloud_root), vec![name.to_string()]);
        fixture
    }

    #[test]
    fn an_edit_made_while_an_ignore_rule_hid_the_file_uploads_when_the_rule_goes() {
        let fixture = offline_fixture_with_synced("a.secret", b"synced");
        let (local, cloud) = (
            fixture.watch_root.join("a.secret"),
            fixture.cloud_root.join("a.secret"),
        );
        // The rule hides the file, the file changes here, and a walk
        // passes while it is hidden.
        std::fs::write(fixture.watch_root.join(".vaporignore"), "*.secret\n").expect("rule");
        std::fs::write(&local, b"edited while hidden").expect("edit");
        drop(fixture.run(&[]));
        assert_eq!(std::fs::read(&cloud).expect("cloud"), b"synced");

        // The rule goes. The cloud copy never changed: the edit is the
        // one change, and it goes up under the name.
        std::fs::remove_file(fixture.watch_root.join(".vaporignore")).expect("rule gone");
        let runtime = fixture.run(&[]);
        assert_eq!(
            std::fs::read(&cloud).expect("cloud"),
            b"edited while hidden"
        );
        assert_eq!(
            std::fs::read(&local).expect("local"),
            b"edited while hidden"
        );
        for side in [&fixture.watch_root, &fixture.cloud_root] {
            assert!(
                names_in(side)
                    .iter()
                    .all(|name| !name.contains("~conflict-")),
                "{:?}",
                names_in(side)
            );
        }
        assert_eq!(runtime.conflict_count(), 0);
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    }

    #[test]
    fn a_file_removed_while_an_ignore_rule_hid_it_is_not_removed_from_the_cloud() {
        let fixture = offline_fixture_with_synced("a.secret", b"synced");
        let (local, cloud) = (
            fixture.watch_root.join("a.secret"),
            fixture.cloud_root.join("a.secret"),
        );
        // The rule hides the file and a walk passes. Then the file is
        // removed here: under the rule that frees space on this device,
        // it does not say "delete it everywhere".
        std::fs::write(fixture.watch_root.join(".vaporignore"), "*.secret\n").expect("rule");
        drop(fixture.run(&[]));
        std::fs::remove_file(&local).expect("remove under the rule");
        drop(fixture.run(&[]));
        assert_eq!(std::fs::read(&cloud).expect("cloud"), b"synced");

        // The rule goes. The cloud copy stays, and the file comes back.
        std::fs::remove_file(fixture.watch_root.join(".vaporignore")).expect("rule gone");
        let runtime = fixture.run(&[]);
        assert_eq!(std::fs::read(&cloud).expect("cloud"), b"synced");
        assert_eq!(std::fs::read(&local).expect("local"), b"synced");
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);

        // From here on the file is watched again: removed now, it is a
        // deletion like any other.
        std::fs::remove_file(&local).expect("remove in scope");
        drop(fixture.run(&[]));
        assert!(!cloud.exists(), "a removal in scope reaches the cloud");
    }

    #[test]
    fn a_new_file_removed_under_an_ignore_rule_stays_in_the_cloud_after_an_unrecorded_upload() {
        // The first upload of a new file landed and the daemon stopped
        // before it stored the outcome: a record, no index row. A rule
        // then hides the file and it is removed here. What was removed
        // under the rule was not removed from sync, whatever the record
        // says: when the rule goes, the cloud copy stays and comes back.
        let fixture = offline_fixture_with_synced("seed.txt", b"seed");
        let (local, cloud) = (
            fixture.watch_root.join("a.secret"),
            fixture.cloud_root.join("a.secret"),
        );
        std::fs::write(&local, b"a first save").expect("save");
        let provider =
            vapor_providers::FilesystemProvider::with_root(&fixture.cloud_root).expect("provider");
        let remote_path = vapor_providers::RemotePath::root()
            .join("a.secret")
            .expect("path");
        let mut upload = provider
            .begin_upload(vapor_providers::UploadRequest {
                planned_hash: vapor_providers::PlannedHash::new(
                    vapor_providers::filesystem::hash_hex_of_file(&local).expect("hash"),
                )
                .expect("a hash"),
                local_source: local.clone(),
                remote_path: remote_path.clone(),
                op_id: "op-lost".to_string(),
                precondition: vapor_providers::RemotePrecondition::None,
            })
            .expect("upload");
        while !matches!(
            upload.step(u64::MAX).expect("step"),
            vapor_providers::TransferStep::Completed(_)
        ) {}
        let sent = provider.content_hash(&remote_path).expect("hash");
        DurableStateDb::open(&fixture.database_path)
            .expect("open")
            .set_upload_record(&local, &[("op-lost".to_string(), sent)], SystemTime::now())
            .expect("record");

        std::fs::write(fixture.watch_root.join(".vaporignore"), "*.secret\n").expect("rule");
        drop(fixture.run(&[]));
        std::fs::remove_file(&local).expect("remove under the rule");
        drop(fixture.run(&[]));
        assert_eq!(std::fs::read(&cloud).expect("cloud"), b"a first save");

        std::fs::remove_file(fixture.watch_root.join(".vaporignore")).expect("rule gone");
        let runtime = fixture.run(&[]);
        assert_eq!(std::fs::read(&cloud).expect("cloud"), b"a first save");
        assert_eq!(std::fs::read(&local).expect("local"), b"a first save");
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    }

    #[test]
    fn a_spelling_changed_on_this_device_while_stopped_is_carried_to_the_cloud() {
        let fixture = offline_fixture_with_synced("report.txt", b"quarterly");
        std::fs::rename(
            fixture.watch_root.join("report.txt"),
            fixture.watch_root.join("Report.txt"),
        )
        .expect("rename");

        let runtime = fixture.run(&[]);
        assert_eq!(names_in(&fixture.watch_root), vec!["Report.txt"]);
        assert_eq!(names_in(&fixture.cloud_root), vec!["Report.txt"]);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Report.txt")).expect("cloud"),
            b"quarterly"
        );
        assert!(runtime.trash().expect("trash").list().is_empty());
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    }

    #[test]
    fn a_spelling_changed_in_the_cloud_while_stopped_is_carried_to_this_device() {
        let fixture = offline_fixture_with_synced("notes.txt", b"minutes");
        std::fs::rename(
            fixture.cloud_root.join("notes.txt"),
            fixture.cloud_root.join("Notes.txt"),
        )
        .expect("cloud rename");

        let runtime = fixture.run(&[]);
        assert_eq!(names_in(&fixture.cloud_root), vec!["Notes.txt"]);
        assert_eq!(names_in(&fixture.watch_root), vec!["Notes.txt"]);
        assert_eq!(
            std::fs::read(fixture.watch_root.join("Notes.txt")).expect("local"),
            b"minutes"
        );
        assert!(runtime.trash().expect("trash").list().is_empty());
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    }

    #[test]
    fn when_both_sides_changed_the_spelling_the_spelling_of_this_device_stays() {
        let fixture = offline_fixture_with_synced("draft.txt", b"chapter one");
        if std::fs::symlink_metadata(fixture.watch_root.join("DRAFT.TXT")).is_err() {
            // A volume that keeps spellings apart sees two plain
            // renames to two names; there is no one name to settle.
            return;
        }
        std::fs::rename(
            fixture.watch_root.join("draft.txt"),
            fixture.watch_root.join("DRAFT.txt"),
        )
        .expect("local rename");
        std::fs::rename(
            fixture.cloud_root.join("draft.txt"),
            fixture.cloud_root.join("Draft.txt"),
        )
        .expect("cloud rename");

        // No time decides: in two-way the name on this device has
        // priority, and the cloud object is moved to it.
        let runtime = fixture.run(&[]);
        assert_eq!(names_in(&fixture.cloud_root), vec!["DRAFT.txt"]);
        assert_eq!(names_in(&fixture.watch_root), vec!["DRAFT.txt"]);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("DRAFT.txt")).expect("cloud"),
            b"chapter one"
        );
        assert!(runtime.trash().expect("trash").list().is_empty());
        assert_eq!(runtime.conflict_count(), 0);
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
        assert!(
            runtime
                .state_db()
                .sync_index(&fixture.watch_root.join("DRAFT.txt"))
                .expect("read")
                .is_some(),
            "the index row is under the spelling that stayed"
        );
    }

    #[test]
    fn a_folder_spelling_changed_in_the_cloud_while_stopped_renames_the_local_folder() {
        let fixture = OfflineFixture::new();
        std::fs::create_dir(fixture.watch_root.join("photos")).expect("dir");
        std::fs::write(fixture.watch_root.join("photos/a.jpg"), b"first").expect("seed");
        drop(fixture.run(&[]));
        std::fs::rename(
            fixture.cloud_root.join("photos"),
            fixture.cloud_root.join("Photos"),
        )
        .expect("cloud rename");

        let runtime = fixture.run(&[]);
        assert_eq!(names_in(&fixture.cloud_root), vec!["Photos"]);
        if crate::name_collision::folds_case_at(&fixture.watch_root) {
            // One folder under two spellings: the local one is renamed.
            assert_eq!(names_in(&fixture.watch_root), vec!["Photos"]);
        } else {
            // Two different names on this volume: the file moves to the
            // new folder, and the old folder holds no file.
            assert!(names_in(&fixture.watch_root).contains(&"Photos".to_string()));
            assert!(!fixture.watch_root.join("photos/a.jpg").exists());
        }
        assert_eq!(names_in(&fixture.watch_root.join("Photos")), vec!["a.jpg"]);
        assert_eq!(
            std::fs::read(fixture.watch_root.join("Photos/a.jpg")).expect("local"),
            b"first"
        );
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
        if crate::name_collision::folds_case_at(&fixture.watch_root) {
            assert!(runtime.trash().expect("trash").list().is_empty());
        }
    }

    /// Seeds `count` synced files (uploaded, indexed).
    fn seed_synced_files(fixture: &mut BidirectionalFixture, count: usize) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for index in 0..count {
            let path = fixture
                .watch_root
                .join(format!("d{}/f{index}.txt", index % 5));
            std::fs::create_dir_all(path.parent().unwrap()).expect("dir");
            std::fs::write(&path, format!("payload {index}")).expect("seed");
            fixture.record_local_event(&path, FsEventKind::Created, fixture.now_ms);
            paths.push(path);
        }
        fixture.converge(30);
        assert_eq!(
            fixture
                .runtime
                .state_db()
                .sync_index_count()
                .expect("index"),
            count,
            "every seeded file must be indexed"
        );
        paths
    }

    #[test]
    fn a_cloud_deletion_applied_locally_lands_in_the_trash_and_restores() {
        let mut fixture = BidirectionalFixture::new();
        let trash_root = fixture._temp.path().join("trash/default");
        fixture.runtime.attach_trash(crate::trash::LocalTrash::new(
            "default",
            trash_root,
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        ));
        fixture.tick(6_000);
        let local = fixture.watch_root.join("docs/keep.txt");
        std::fs::create_dir_all(local.parent().unwrap()).expect("dir");
        std::fs::write(&local, b"worth keeping").expect("seed");
        fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
        fixture.converge(20);
        let cloud = fixture.cloud_root.join("docs/keep.txt");
        assert!(cloud.exists());

        // Another device deletes it in the cloud.
        std::fs::remove_file(&cloud).expect("cloud unlink");
        fixture
            .feed
            .emit_removed(cloud.clone(), timestamp_ms(fixture.now_ms));
        fixture.converge(20);
        if local.exists() {
            let queue: Vec<_> = fixture
                .runtime
                .state_db()
                .list_queue_intents(16)
                .expect("queue")
                .into_iter()
                .map(|r| (r.kind, r.attempt_count, r.last_error, r.path))
                .collect();
            let failed = fixture.runtime.state_db().failed_depth().expect("failed");
            let decisions: Vec<_> = fixture
                .runtime
                .state_db()
                .decisions(true)
                .expect("decisions")
                .into_iter()
                .map(|d| (d.kind, d.question))
                .collect();
            panic!(
                "the deletion applies locally; queue={queue:?} failed={failed} decisions={decisions:?} local_root={:?} cloud_root={:?}",
                fixture.watch_root, fixture.cloud_root
            );
        }
        let entries = fixture.runtime.trash().expect("trash").list();
        assert_eq!(entries.len(), 1, "the removed file is kept in the trash");
        assert_eq!(entries[0].original_path, local);
        assert_eq!(entries[0].reason, constants::trash::REASON_CLOUD_DELETE);

        // The user brings it back; it syncs up like any other write.
        let landed = fixture
            .runtime
            .trash()
            .expect("trash")
            .restore(&entries[0].id)
            .expect("restore");
        assert_eq!(landed, local);
        assert_eq!(std::fs::read(&local).expect("restored"), b"worth keeping");
        fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
        fixture.converge(20);
        assert_eq!(
            std::fs::read(&cloud).expect("re-uploaded"),
            b"worth keeping"
        );
        assert!(fixture.runtime.trash().expect("trash").list().is_empty());
    }

    #[test]
    fn a_pull_only_mirror_removal_lands_in_the_trash() {
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PullOnly);
        let trash_root = fixture._temp.path().join("trash/default");
        fixture.runtime.attach_trash(crate::trash::LocalTrash::new(
            "default",
            trash_root,
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        ));
        let local_only = fixture.watch_root.join("only-here.txt");
        std::fs::write(&local_only, b"not in the cloud").expect("seed");
        fixture
            .runtime
            .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
            .expect("reconcile");
        fixture.converge(30);
        assert!(
            !local_only.exists(),
            "pull-only removes the local-only file"
        );
        let entries = fixture.runtime.trash().expect("trash").list();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].reason, constants::trash::REASON_MIRROR_DELETE);
        assert_eq!(entries[0].original_path, local_only);
    }

    #[test]
    fn a_local_rename_becomes_a_server_side_move_instead_of_a_reupload() {
        let mut fixture = BidirectionalFixture::new();
        let timeline = crate::timeline::TimelineBuffer::new(64);
        fixture.runtime.attach_timeline(timeline.clone());
        fixture.tick(6_000);
        let before = fixture.watch_root.join("report-v1.bin");
        let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&before, &payload).expect("seed");
        fixture.record_local_event(&before, FsEventKind::Created, fixture.now_ms);
        fixture.converge(30);
        assert!(fixture.cloud_root.join("report-v1.bin").exists());

        // The user renames it. The watcher reports a delete and a create.
        let after = fixture.watch_root.join("archive/report-final.bin");
        std::fs::create_dir_all(after.parent().unwrap()).expect("dir");
        std::fs::rename(&before, &after).expect("rename");
        fixture.record_local_event(&before, FsEventKind::Removed, fixture.now_ms);
        fixture.record_local_event(&after, FsEventKind::Created, fixture.now_ms);
        let mut moves = 0;
        for _ in 0..30 {
            let report = fixture.tick(6_000);
            moves += report.moves;
            if report.staged_executor.active_total == 0
                && fixture.runtime.state_db().queue_depth().expect("depth") == 0
            {
                break;
            }
        }
        assert_eq!(moves, 1, "the rename is one server-side move");
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("archive/report-final.bin")).expect("moved"),
            payload
        );
        assert!(!fixture.cloud_root.join("report-v1.bin").exists());
        assert!(
            fixture
                .runtime
                .state_db()
                .sync_index(&after)
                .expect("index")
                .is_some(),
            "the moved file is indexed under its new path"
        );
        assert!(
            fixture
                .runtime
                .state_db()
                .sync_index(&before)
                .expect("index")
                .is_none()
        );
    }

    #[test]
    fn a_cloud_rename_becomes_a_local_rename_instead_of_a_download() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let local = fixture.watch_root.join("photo.raw");
        let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
        std::fs::write(&local, &payload).expect("seed");
        fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
        fixture.converge(30);
        let cloud_before = fixture.cloud_root.join("photo.raw");
        assert!(cloud_before.exists());

        // Another device renames it in the cloud; the feed reports a
        // removal and a creation.
        let cloud_after = fixture.cloud_root.join("2026/photo-renamed.raw");
        std::fs::create_dir_all(cloud_after.parent().unwrap()).expect("dir");
        std::fs::rename(&cloud_before, &cloud_after).expect("cloud rename");
        fixture
            .feed
            .emit_removed(cloud_before.clone(), timestamp_ms(fixture.now_ms));
        fixture
            .feed
            .emit_created(cloud_after.clone(), timestamp_ms(fixture.now_ms));
        let mut moves = 0;
        for _ in 0..30 {
            let report = fixture.tick(6_000);
            moves += report.moves;
            if report.staged_executor.active_total == 0
                && fixture.runtime.state_db().queue_depth().expect("depth") == 0
            {
                break;
            }
        }
        let local_after = fixture.watch_root.join("2026/photo-renamed.raw");
        assert_eq!(moves, 1, "the cloud rename is one local rename");
        assert_eq!(std::fs::read(&local_after).expect("renamed"), payload);
        assert!(
            !local.exists(),
            "the old name is gone, not trashed as a deletion"
        );
        assert!(
            fixture.runtime.trash().is_none()
                || fixture.runtime.trash().expect("trash").list().is_empty()
        );
        assert!(
            fixture
                .runtime
                .state_db()
                .sync_index(&local_after)
                .expect("index")
                .is_some()
        );
    }

    #[test]
    fn a_folder_renamed_in_the_cloud_leaves_no_empty_local_folder_behind() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let root = fixture.watch_root.clone();
        std::fs::create_dir_all(root.join("albums")).expect("albums");
        std::fs::create_dir_all(root.join("inbox")).expect("inbox");
        let payload =
            |seed: u32| -> Vec<u8> { (0..200_000u32).map(|i| ((i + seed) % 251) as u8).collect() };
        for (path, seed) in [
            ("albums/a.raw", 1),
            ("albums/b.raw", 2),
            ("inbox/note.raw", 3),
        ] {
            std::fs::write(root.join(path), payload(seed)).expect("seed");
            fixture.record_local_event(&root.join(path), FsEventKind::Created, fixture.now_ms);
        }
        fixture.converge(30);
        assert!(fixture.cloud_root.join("albums/b.raw").exists());

        // Another device renames one folder in the cloud, and moves the
        // only file out of the other folder, which it keeps.
        let cloud = fixture.cloud_root.clone();
        std::fs::rename(cloud.join("albums"), cloud.join("archive")).expect("folder rename");
        std::fs::rename(cloud.join("inbox/note.raw"), cloud.join("note.raw")).expect("file move");
        for (from, to) in [
            ("albums/a.raw", "archive/a.raw"),
            ("albums/b.raw", "archive/b.raw"),
            ("inbox/note.raw", "note.raw"),
        ] {
            fixture
                .feed
                .emit_removed(cloud.join(from), timestamp_ms(fixture.now_ms));
            fixture
                .feed
                .emit_created(cloud.join(to), timestamp_ms(fixture.now_ms));
        }
        let mut moves = 0;
        for _ in 0..40 {
            let report = fixture.tick(6_000);
            moves += report.moves;
            if report.staged_executor.active_total == 0
                && fixture.runtime.state_db().queue_depth().expect("depth") == 0
            {
                break;
            }
        }

        assert_eq!(moves, 3, "each file moved with no transfer");
        assert!(root.join("archive/a.raw").is_file());
        assert!(root.join("archive/b.raw").is_file());
        assert!(root.join("note.raw").is_file());
        assert!(
            !root.join("albums").exists(),
            "the cloud has no such folder any more, and the local one was empty"
        );
        assert!(
            root.join("inbox").is_dir(),
            "the cloud still has this folder, so the empty local one stays"
        );
    }

    #[test]
    fn a_start_with_a_cursor_that_expired_runs_one_whole_scope_scan_after_the_baseline() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        std::fs::write(fixture.watch_root.join("kept.txt"), b"kept").expect("seed");
        let kept = fixture.watch_root.join("kept.txt");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        fixture.converge(20);

        // A restart: the feed does not know the stored cursor any more,
        // and the startup reconcile is queued.
        let now = timestamp_ms(fixture.now_ms);
        let cursor_key = format!(
            "{}{}",
            constants::provider::CHANGES_CURSOR_STATE_KEY_PREFIX,
            fixture.runtime.profile_id
        );
        fixture
            .runtime
            .state_db
            .set_state(&cursor_key, "999999", now)
            .expect("stale cursor");
        fixture.runtime.remote_poller = RemotePoller::new(&fixture.runtime.profile_id.clone());
        fixture
            .runtime
            .schedule_startup_reconcile(now)
            .expect("startup reconcile");

        let mut scans = 0;
        let mut expired_at_tick = None;
        let mut first_scan_started_at_tick = None;
        for tick in 0..30 {
            let report = fixture.tick(6_000);
            if report.remote_poll.cursor_expired {
                expired_at_tick = Some(tick);
            }
            if report.started_reconcile_root.is_some() && first_scan_started_at_tick.is_none() {
                first_scan_started_at_tick = Some(tick);
            }
            scans += usize::from(report.completed_reconcile_root.is_some());
        }

        let expired = expired_at_tick.expect("the stale cursor was reported");
        let started = first_scan_started_at_tick.expect("the scan ran");
        assert!(
            started > expired,
            "the scan started at tick {started}, before the baseline that follows the expiry at tick {expired}"
        );
        assert_eq!(scans, 1, "one scan repairs the gap of the feed");
        assert!(
            fixture
                .runtime
                .state_db
                .state(&cursor_key)
                .expect("state read")
                .is_some(),
            "the feed has a cursor again"
        );
    }

    #[test]
    fn dropped_watcher_events_schedule_a_whole_scope_reconcile() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        fixture.converge(20);
        // A file lands while the watcher's queue overflows: the only
        // report the engine gets is "something changed" on the root.
        std::fs::write(fixture.watch_root.join("missed.txt"), b"never reported").expect("seed");
        let root = fixture.watch_root.clone();
        fixture.record_local_event(&root, FsEventKind::Other, fixture.now_ms);
        let mut scheduled = false;
        for _ in 0..8 {
            fixture.tick(6_000);
            let queued = fixture
                .runtime
                .state_db()
                .list_queue_intents(16)
                .expect("queue")
                .into_iter()
                .any(|intent| {
                    intent.kind == PendingIntentKind::ReconcileSubtree && intent.path == root
                });
            let running =
                fixture.runtime.app().running_reconcile_root().as_deref() == Some(root.as_path());
            if queued || running {
                scheduled = true;
                break;
            }
        }
        assert!(
            scheduled,
            "a whole-scope reconcile is what answers dropped events"
        );
        fixture.converge(30);
        assert!(
            fixture.cloud_root.join("missed.txt").exists(),
            "the whole-scope reconcile finds what the watcher dropped"
        );
    }

    #[test]
    fn a_watcher_event_for_the_root_itself_checks_the_root_before_reconciling() {
        // FSEvents reports a root change as a rename-away and a mount
        // as a create; inotify reports a deleted or moved root. None
        // of it is a deletion to mirror, and a reconcile over a
        // replacement folder would read that folder as deletions, so
        // the root is checked first.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let kept = fixture.watch_root.join("kept.txt");
        std::fs::write(&kept, b"kept").expect("seed");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        assert!(fixture.cloud_root.join("kept.txt").is_file());

        // The adopted root is swapped for an empty folder, and the
        // watcher reports the root removed.
        let parked = fixture._temp.path().join("parked");
        std::fs::rename(&fixture.watch_root, &parked).expect("swap out");
        std::fs::create_dir_all(&fixture.watch_root).expect("empty replacement");
        let root = fixture.watch_root.clone();
        fixture.record_local_event(&root, FsEventKind::Removed, fixture.now_ms);
        for _ in 0..12 {
            fixture.tick(6_000);
        }
        assert!(
            fixture.cloud_root.join("kept.txt").is_file(),
            "the replacement folder is never mirrored as deletions"
        );
        assert!(
            fixture
                .runtime
                .state_db()
                .decisions(false)
                .expect("decisions")
                .iter()
                .any(|decision| decision.kind == crate::root_identity::DECISION_KIND),
            "the replaced root is put to the user"
        );
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
        assert_eq!(
            fixture
                .runtime
                .state_db()
                .list_queue_intents(16)
                .expect("queue")
                .iter()
                .filter(|record| record.kind == PendingIntentKind::Delete)
                .count(),
            0,
            "no delete of the root or its files is queued"
        );
    }

    #[test]
    fn a_file_that_an_ignore_rule_change_frees_syncs_without_a_restart() {
        let mut fixture = BidirectionalFixture::new();
        let filter = fixture
            .runtime
            .path_filter
            .clone()
            .expect("the fixture has a path filter");
        // The daemon runs: its first rules are in.
        fixture.tick(6_000);
        assert!(filter.rules_ready());
        // Two files that no event announced; a rule hides one of them.
        std::fs::write(fixture.watch_root.join(".vaporignore"), "draft.txt\n").expect("rules");
        std::fs::write(fixture.watch_root.join("draft.txt"), b"not ready").expect("draft");
        std::fs::write(fixture.watch_root.join("plain.txt"), b"plain").expect("plain");
        // The watcher saw the rules file change.
        filter.request_reload();
        fixture.converge(24);
        assert!(
            fixture.cloud_root.join("plain.txt").is_file(),
            "the new rules decide another way, so a whole-scope reconcile ran"
        );
        assert!(!fixture.cloud_root.join("draft.txt").exists(), "hidden");

        // The rule goes. Nothing touches the draft, and no restart and
        // no `vapor reconcile` follows.
        std::fs::write(fixture.watch_root.join(".vaporignore"), "").expect("rules");
        filter.request_reload();
        fixture.converge(24);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("draft.txt")).expect("the freed file synced"),
            b"not ready"
        );

        // A reload that changes nothing queues no reconcile.
        let generation = filter.rules_generation();
        filter.request_reload();
        fixture.tick(6_000);
        assert_eq!(filter.rules_generation(), generation);
    }

    #[test]
    fn no_event_becomes_an_intent_while_the_ignore_rules_are_read_again() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000); // the first rules are in
        let filter = fixture
            .runtime
            .path_filter
            .clone()
            .expect("the fixture has a path filter");
        // An ignore file appears next to the folder it hides, and the
        // watcher reports the files one by one, under the old rules.
        let root = fixture.watch_root.clone();
        std::fs::create_dir_all(root.join("build")).expect("build dir");
        std::fs::create_dir_all(root.join("src")).expect("src dir");
        std::fs::write(root.join(".gitignore"), "build/\n").expect("rules");
        std::fs::write(root.join("build/out.bin"), b"artifact").expect("artifact");
        std::fs::write(root.join("src/main.rs"), b"fn main() {}").expect("source");
        filter.request_reload();
        for path in ["build/out.bin", "src/main.rs"] {
            fixture.record_local_event(&root.join(path), FsEventKind::Created, fixture.now_ms);
        }

        // The rebuild has not run. However long the events have been
        // quiet, none is released on the word of the old rules.
        let long_after = timestamp_ms(fixture.now_ms + 60_000);
        let (released, _) = fixture.runtime.stabilize_events(long_after);
        assert_eq!(released, 0);

        // The rules land, and they decide for the events that waited.
        fixture.converge(24);
        assert!(fixture.cloud_root.join("src/main.rs").is_file());
        assert!(
            !fixture.cloud_root.join("build/out.bin").exists(),
            "a file the new rules hide never reached the cloud"
        );
    }

    #[test]
    fn nothing_is_polled_or_leased_before_the_first_ignore_rules_are_in() {
        let mut fixture = BidirectionalFixture::new();
        // As in the daemon: the walk for the ignore files runs on a
        // worker, and lands on a later tick.
        fixture.runtime.provider_call_mode =
            crate::provider_jobs::ProviderCallMode::Threaded { waker: None };
        let filter = fixture
            .runtime
            .path_filter
            .clone()
            .expect("the fixture has a path filter");
        let root = fixture.watch_root.clone();
        std::fs::write(root.join(".gitignore"), "secret.txt\n").expect("rules");
        std::fs::write(root.join("secret.txt"), b"hidden").expect("hidden file");
        std::fs::write(root.join("plain.txt"), b"plain").expect("plain file");
        for path in ["secret.txt", "plain.txt"] {
            fixture.record_local_event(&root.join(path), FsEventKind::Created, fixture.now_ms);
        }

        crate::test_wait::until("the rules from the worker", || {
            let report = fixture.tick(6_000);
            if filter.rules_ready() {
                return true;
            }
            assert_eq!(report.leased_intents, 0, "{report:?}");
            assert_eq!(report.durable_enqueues, 0, "{report:?}");
            assert!(!report.remote_poll.polled, "{report:?}");
            false
        });

        crate::test_wait::until("the upload of the plain file", || {
            fixture.tick(6_000);
            fixture.cloud_root.join("plain.txt").is_file()
        });
        assert!(!fixture.cloud_root.join("secret.txt").exists());
    }

    #[test]
    fn a_full_cloud_makes_uploads_wait_and_they_go_up_when_there_is_room() {
        let (mut fixture, cloud_full) = BidirectionalFixture::new_with_cloud_full_switch();
        fixture.tick(6_000);
        cloud_full.store(true, std::sync::atomic::Ordering::SeqCst);

        let local = fixture.watch_root.join("report.txt");
        std::fs::write(&local, b"waits for room").expect("local file");
        fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
        fixture.converge(4);
        assert!(!fixture.cloud_root.join("report.txt").exists());
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Error, "{snapshot:?}");
        assert!(snapshot.reason.contains("uploads wait"), "{snapshot:?}");
        // The upload is queued, not failed, and no attempt was spent.
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0
        );
        let queued = fixture
            .runtime
            .state_db()
            .list_queue_intents(4)
            .expect("queue");
        assert_eq!(queued.len(), 1, "{queued:?}");
        assert_eq!(queued[0].attempt_count, 0);

        // A download does not wait for room in the cloud.
        std::fs::write(fixture.cloud_root.join("inbound.txt"), b"inbound").expect("cloud file");
        fixture.feed.emit_created(
            fixture.cloud_root.join("inbound.txt"),
            timestamp_ms(fixture.now_ms),
        );
        fixture.converge(4);
        assert!(fixture.watch_root.join("inbound.txt").is_file());

        // Someone frees space. The upload comes back on its own.
        cloud_full.store(false, std::sync::atomic::Ordering::SeqCst);
        fixture.tick(constants::engine::CLOUD_FULL_RETRY_SECONDS * 1_000 + 1_000);
        fixture.converge(4);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("report.txt")).expect("uploaded"),
            b"waits for room"
        );
        fixture.tick(120_000);
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Running, "{snapshot:?}");
    }

    #[test]
    fn a_new_version_of_a_file_that_waits_for_room_in_the_cloud_goes_up_at_once() {
        let (mut fixture, cloud_full) = BidirectionalFixture::new_with_cloud_full_switch();
        fixture.tick(6_000);
        cloud_full.store(true, std::sync::atomic::Ordering::SeqCst);
        let local = fixture.watch_root.join("movie.bin");
        std::fs::write(&local, vec![1u8; 4_000]).expect("local file");
        fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
        fixture.converge(4);
        assert!(!fixture.cloud_root.join("movie.bin").exists());
        assert!(
            fixture
                .runtime
                .app()
                .snapshot()
                .reason
                .contains("uploads wait")
        );

        // The user puts a smaller file in its place, and the cloud has
        // room for that one. It goes up long before the next try of the
        // wait.
        cloud_full.store(false, std::sync::atomic::Ordering::SeqCst);
        std::fs::write(&local, vec![2u8; 400]).expect("smaller version");
        fixture.record_local_event(&local, FsEventKind::Modified, fixture.now_ms);
        let changed_at_ms = fixture.now_ms;
        assert!(fixture.tick_until(1_000, |fixture| {
            std::fs::read(fixture.cloud_root.join("movie.bin"))
                .is_ok_and(|bytes| bytes == vec![2u8; 400])
        }));
        assert!(
            fixture.now_ms - changed_at_ms < 60_000,
            "went up {} ms after the change",
            fixture.now_ms - changed_at_ms
        );
        // No upload waits any more once the upload is recorded, so the
        // state says so at once.
        fixture.tick(1_000);
        assert!(fixture.runtime.cloud_full.is_none());
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Running, "{snapshot:?}");
    }

    #[test]
    fn a_copy_that_the_provider_owes_keeps_the_wait_for_room_in_the_cloud_until_it_lands() {
        let (mut fixture, cloud_full, owed) =
            BidirectionalFixture::new_owing_a_copy_with_cloud_full_switch();
        let timeline = crate::timeline::TimelineBuffer::new(64);
        fixture.runtime.attach_timeline(timeline.clone());
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        cloud_full.store(true, std::sync::atomic::Ordering::SeqCst);
        fixture.converge(4);
        // The copy has no queue row, and the state still says that the
        // cloud is full.
        assert!(fixture.runtime.cloud_full.is_some());
        let snapshot = fixture.runtime.app().snapshot();
        assert!(snapshot.reason.contains("uploads wait"), "{snapshot:?}");
        let said = |text: &str| {
            timeline
                .snapshot(None)
                .iter()
                .filter(|entry| {
                    entry.kind == constants::timeline::KIND_CLOUD_FULL
                        && entry.message.contains(text)
                })
                .count()
        };
        assert_eq!(said("has no room"), 1);
        assert_eq!(said("room again"), 0);

        // The next try after the wait finds room, and the state ends.
        cloud_full.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(fixture.tick_until(30_000, |fixture| fixture.runtime.cloud_full.is_none()));
        assert_eq!(said("has no room"), 1);
        assert_eq!(said("room again"), 1);
        assert_eq!(
            fixture.runtime.app().snapshot().run_state,
            RunState::Running
        );

        // A copy that the provider stops owing while the cloud is still
        // full ends the wait at the next ask.
        cloud_full.store(true, std::sync::atomic::Ordering::SeqCst);
        owed.store(1, std::sync::atomic::Ordering::SeqCst);
        assert!(fixture.tick_until(30_000, |fixture| fixture.runtime.cloud_full.is_some()));
        owed.store(0, std::sync::atomic::Ordering::SeqCst);
        assert!(fixture.tick_until(30_000, |fixture| fixture.runtime.cloud_full.is_none()));

        // Sync now tries the copy at once, long before the 15 minutes
        // of the next automatic try are over.
        owed.store(1, std::sync::atomic::Ordering::SeqCst);
        assert!(fixture.tick_until(30_000, |fixture| fixture.runtime.cloud_full.is_some()));
        cloud_full.store(false, std::sync::atomic::Ordering::SeqCst);
        control.request_reconcile();
        // The copy runs on a worker. Steps of 100 ms keep the clock far
        // below the 15 minutes, with time enough for a slow runner.
        assert!(fixture.tick_until(100, |fixture| {
            owed.load(std::sync::atomic::Ordering::SeqCst) == 0
                && fixture.runtime.cloud_full.is_none()
        }));
    }

    #[test]
    fn a_request_for_sync_now_tries_the_uploads_that_wait_for_room_at_once() {
        let (mut fixture, cloud_full) = BidirectionalFixture::new_with_cloud_full_switch();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        fixture.tick(6_000);
        cloud_full.store(true, std::sync::atomic::Ordering::SeqCst);
        let local = fixture.watch_root.join("report.txt");
        std::fs::write(&local, b"waits for room").expect("local file");
        fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
        fixture.converge(4);
        assert!(!fixture.cloud_root.join("report.txt").exists());
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);

        // The user frees space and asks for sync now, long before the
        // 15 minutes of the automatic retry are over.
        cloud_full.store(false, std::sync::atomic::Ordering::SeqCst);
        control.request_reconcile();
        fixture.converge(8);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("report.txt")).expect("uploaded"),
            b"waits for room"
        );
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Running, "{snapshot:?}");

        // A request while the cloud is still full changes nothing for
        // good: the upload waits again, and the state says so again.
        cloud_full.store(true, std::sync::atomic::Ordering::SeqCst);
        let second = fixture.watch_root.join("second.txt");
        std::fs::write(&second, b"still no room").expect("local file");
        fixture.record_local_event(&second, FsEventKind::Created, fixture.now_ms);
        fixture.converge(4);
        control.request_reconcile();
        fixture.converge(8);
        assert!(!fixture.cloud_root.join("second.txt").exists());
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Error, "{snapshot:?}");
        assert!(snapshot.reason.contains("uploads wait"), "{snapshot:?}");
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0
        );
    }

    #[test]
    fn a_request_for_sync_now_finds_the_waiting_uploads_after_a_restart() {
        let (mut fixture, cloud_full) = BidirectionalFixture::new_with_cloud_full_switch();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        fixture.tick(6_000);
        cloud_full.store(true, std::sync::atomic::Ordering::SeqCst);
        let local = fixture.watch_root.join("report.txt");
        std::fs::write(&local, b"waits for room").expect("local file");
        fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
        fixture.converge(4);
        assert!(!fixture.cloud_root.join("report.txt").exists());

        // A restart keeps the queue and nothing of the memory. The
        // daemon that starts reads from the queue that uploads wait.
        fixture.runtime.cloud_full = None;
        fixture
            .runtime
            .recall_uploads_that_wait_for_room()
            .expect("recall");
        let recalled = fixture.runtime.cloud_full.as_ref().expect("recalled");
        assert!(
            recalled.contains("the cloud storage is full"),
            "{recalled:?}"
        );
        assert!(
            !recalled.contains(constants::engine::CLOUD_FULL_WAIT_PREFIX.trim_end()),
            "the state repeats the provider's message, not the mark of the queue row"
        );

        // Even with no memory of the full cloud, the request finds the
        // waiting upload in the queue.
        fixture.runtime.cloud_full = None;
        cloud_full.store(false, std::sync::atomic::Ordering::SeqCst);
        control.request_reconcile();
        fixture.converge(8);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("report.txt")).expect("uploaded"),
            b"waits for room"
        );
        assert!(fixture.runtime.cloud_full.is_none());
    }

    fn emit_cloud_file(fixture: &BidirectionalFixture, name: &str, size: usize) {
        let path = fixture.cloud_root.join(name);
        std::fs::write(&path, vec![7u8; size]).expect("cloud file");
        fixture
            .feed
            .emit_created(path, timestamp_ms(fixture.now_ms));
    }

    fn landed_size(fixture: &BidirectionalFixture, name: &str) -> Option<usize> {
        std::fs::read(fixture.watch_root.join(name))
            .ok()
            .map(|bytes| bytes.len())
    }

    #[test]
    fn a_download_with_no_room_on_this_device_waits_while_the_next_one_lands() {
        let mut fixture = BidirectionalFixture::new();
        let timeline = crate::timeline::TimelineBuffer::new(64);
        fixture.runtime.attach_timeline(timeline.clone());
        fixture.tick(6_000);
        // 1 000 bytes keep a reserve of 50: the big file does not fit,
        // and the small one does.
        let volume = fixture.with_device_room(1_000, 0);
        emit_cloud_file(&fixture, "big.bin", 2_000);
        emit_cloud_file(&fixture, "small.bin", 100);
        fixture.converge(4);

        assert_eq!(landed_size(&fixture, "small.bin"), Some(100));
        assert_eq!(landed_size(&fixture, "big.bin"), None);
        assert_eq!(staged_payloads(&fixture.watch_root), Vec::<PathBuf>::new());
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Error, "{snapshot:?}");
        assert!(
            snapshot
                .reason
                .starts_with("downloads wait: big.bin needs 2.0 KiB on this device; "),
            "{snapshot:?}"
        );
        // The download is queued: no try spent, not blocked, not failed.
        let state_db = fixture.runtime.state_db();
        assert_eq!(state_db.failed_depth().expect("failed"), 0);
        assert_eq!(state_db.blocked_depth().expect("blocked"), 0);
        let queued = state_db.list_queue_intents(4).expect("queue");
        assert_eq!(queued.len(), 1, "{queued:?}");
        assert_eq!(queued[0].attempt_count, 0);
        assert!(
            queued[0]
                .last_error
                .as_deref()
                .is_some_and(|error| error.starts_with(constants::engine::DEVICE_FULL_WAIT_PREFIX)),
            "{queued:?}"
        );

        // The user frees space. The download comes down on its own, at
        // the next read of the room, with no request. The state says so
        // as the download starts, not at the read after it.
        volume
            .capacity
            .store(1_000_000, std::sync::atomic::Ordering::SeqCst);
        fixture.tick(constants::engine::ROOT_CHECK_INTERVAL_SECONDS * 1_000);
        let read_at_ms = fixture.now_ms;
        assert!(fixture.tick_until(1_000, |fixture| {
            landed_size(fixture, "big.bin") == Some(2_000)
        }));
        assert!(
            fixture.now_ms - read_at_ms < constants::engine::ROOT_CHECK_INTERVAL_SECONDS * 1_000,
            "the download landed before the next read of the room"
        );
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Running, "{snapshot:?}");
        let entries: Vec<_> = timeline
            .snapshot(None)
            .into_iter()
            .filter(|entry| entry.kind == constants::timeline::KIND_DEVICE_FULL)
            .collect();
        assert_eq!(
            entries.len(),
            2,
            "one at the start, one at the end: {entries:?}"
        );
    }

    #[test]
    fn a_download_that_does_not_fit_takes_room_from_the_oldest_day_of_the_trash() {
        let mut fixture = BidirectionalFixture::new();
        let timeline = crate::timeline::TimelineBuffer::new(64);
        fixture.runtime.attach_timeline(timeline.clone());
        let trash_home = fixture._temp.path().join("trash");
        let trash = || {
            crate::trash::LocalTrash::new(
                "default",
                trash_home.join("default"),
                crate::trash::TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            )
        };
        fixture.runtime.attach_trash(trash());
        fixture.tick(6_000);

        // The trash holds one day: a file that the cloud removed.
        emit_cloud_file(&fixture, "old.bin", 30_000);
        fixture.converge(4);
        assert_eq!(landed_size(&fixture, "old.bin"), Some(30_000));
        let old_cloud = fixture.cloud_root.join("old.bin");
        std::fs::remove_file(&old_cloud).expect("cloud unlink");
        fixture
            .feed
            .emit_removed(old_cloud, timestamp_ms(fixture.now_ms));
        fixture.converge(8);
        assert_eq!(landed_size(&fixture, "old.bin"), None);
        assert_eq!(trash().list().len(), 1);

        // 80 000 bytes keep 4 000 free. Other programs take 30 000 and
        // the trash 30 000, so a file of 30 000 bytes is 14 000 short.
        let volume = Arc::new(FixtureVolume {
            trees: vec![fixture.watch_root.clone(), trash_home.clone()],
            capacity: std::sync::atomic::AtomicU64::new(80_000),
            others: std::sync::atomic::AtomicU64::new(30_000),
        });
        fixture
            .runtime
            .attach_device_room(crate::device_room::DeviceRoom::with_trash(
                volume,
                Some(trash_home.clone()),
            ));
        emit_cloud_file(&fixture, "new.bin", 30_000);
        fixture.converge(4);

        assert_eq!(landed_size(&fixture, "new.bin"), Some(30_000));
        assert!(trash().list().is_empty(), "the day of the trash went");
        assert!(fixture.runtime.device_full.is_none(), "nothing waited");
        let entries: Vec<_> = timeline
            .snapshot(None)
            .into_iter()
            .filter(|entry| entry.kind == constants::timeline::KIND_TRASH_ROOM)
            .collect();
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert!(
            entries[0].message.contains("oldest day (29.3 KiB)"),
            "{entries:?}"
        );
    }

    #[test]
    fn two_downloads_that_fit_alone_but_not_together_never_take_the_reserve() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        // 60 000 bytes are free and 5 000 stay free: one file of
        // 40 000 bytes fits, and two do not. A landed file also takes
        // the room of its op-id tag, a side file on a host with no
        // extended attributes, and the reserve holds that. The
        // downloads run on workers at the same moment.
        let volume = fixture.with_device_room(100_000, 40_000);
        let waker = fixture.runtime.tick_waker.clone();
        fixture.runtime.enable_transfer_workers(Some(waker));
        emit_cloud_file(&fixture, "first.bin", 40_000);
        emit_cloud_file(&fixture, "second.bin", 40_000);
        let landed = |fixture: &BidirectionalFixture| {
            ["first.bin", "second.bin"]
                .into_iter()
                .filter(|name| landed_size(fixture, name) == Some(40_000))
                .count()
        };
        assert!(fixture.tick_until(1_000, |fixture| {
            landed(fixture) == 1
                && fixture
                    .runtime
                    .app()
                    .snapshot()
                    .reason
                    .starts_with("downloads wait: ")
        }));
        let reading = vapor_platform::VolumeSpace::reading(volume.as_ref(), &fixture.watch_root)
            .expect("room");
        assert!(
            reading.available_bytes >= crate::device_room::reserve_for(100_000),
            "{reading:?}"
        );
        assert_eq!(staged_payloads(&fixture.watch_root), Vec::<PathBuf>::new());

        // The other program gives its room back: the second lands too.
        volume.others.store(0, std::sync::atomic::Ordering::SeqCst);
        assert!(fixture.tick_until(1_000, |fixture| landed(fixture) == 2));
        assert!(fixture.tick_until(1_000, |fixture| {
            fixture.runtime.app().snapshot().run_state == RunState::Running
        }));
    }

    /// The step and the due time of the wait of the download of
    /// `name` whose write found no room.
    fn write_wait(fixture: &BidirectionalFixture, name: &str) -> Option<(u32, SystemTime)> {
        fixture
            .runtime
            .state_db()
            .list_queue_intents(8)
            .expect("queue")
            .into_iter()
            .filter(|intent| intent.path.ends_with(name))
            .find_map(|intent| {
                let step = intent
                    .last_error
                    .as_deref()?
                    .strip_prefix(constants::engine::DEVICE_FULL_WRITE_WAIT_PREFIX)?
                    .strip_prefix('(')?
                    .split_once(')')?
                    .0
                    .parse()
                    .ok()?;
                Some((step, intent.available_at))
            })
    }

    #[test]
    fn a_write_with_no_room_waits_longer_each_time_and_a_request_for_sync_tries_it_at_once() {
        let (mut fixture, no_room) = BidirectionalFixture::new_with_device_full_switch();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        fixture.tick(6_000);
        // The read of the room says that the payload fits, and each
        // write finds no room: a quota on the folder.
        fixture.with_device_room(1_000_000_000, 0);
        no_room.store(true, std::sync::atomic::Ordering::SeqCst);
        emit_cloud_file(&fixture, "photo.jpg", 500);
        assert!(fixture.tick_until(1_000, |fixture| {
            write_wait(fixture, "photo.jpg").is_some()
        }));

        assert_eq!(landed_size(&fixture, "photo.jpg"), None);
        assert_eq!(
            staged_payloads(&fixture.watch_root),
            Vec::<PathBuf>::new(),
            "the payload that found no room is gone"
        );
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Error, "{snapshot:?}");
        assert!(
            snapshot.reason.starts_with("downloads wait: photo.jpg"),
            "{snapshot:?}"
        );
        let state_db = fixture.runtime.state_db();
        assert_eq!(state_db.failed_depth().expect("failed"), 0);
        assert_eq!(state_db.blocked_depth().expect("blocked"), 0);
        let queued = state_db.list_queue_intents(4).expect("queue");
        assert_eq!(queued.len(), 1, "{queued:?}");
        assert_eq!(queued[0].attempt_count, 0);

        // A read of the room that holds the payload does not end this
        // wait: the read said the same before the write.
        let (_, due) = write_wait(&fixture, "photo.jpg").expect("waits");
        fixture
            .runtime
            .try_downloads_that_wait_for_room(
                "this device has room again",
                false,
                timestamp_ms(fixture.now_ms),
            )
            .expect("read");
        assert_eq!(write_wait(&fixture, "photo.jpg").expect("waits").1, due);

        // Ten minutes of checks of the roots: each wait is at least as
        // long as the one before, and they grow.
        let mut waits = Vec::new();
        let mut last_step = 0;
        for _ in 0..40 {
            fixture.tick(constants::engine::ROOT_CHECK_INTERVAL_SECONDS * 1_000);
            let (step, due) = write_wait(&fixture, "photo.jpg").expect("still waits");
            if step != last_step {
                last_step = step;
                waits.push(
                    due.duration_since(timestamp_ms(fixture.now_ms))
                        .expect("due later"),
                );
            }
        }
        assert!((5..=12).contains(&last_step), "{last_step}: {waits:?}");
        assert!(waits.windows(2).all(|pair| pair[0] <= pair[1]), "{waits:?}");
        assert!(
            waits.last().expect("a wait")
                >= &Duration::from_secs(4 * constants::engine::ROOT_CHECK_INTERVAL_SECONDS),
            "{waits:?}"
        );

        // A request for sync tries it at once, long before its time.
        let asked_at_ms = fixture.now_ms;
        control.request_reconcile();
        assert!(fixture.tick_until(1_000, |fixture| {
            write_wait(fixture, "photo.jpg").is_some_and(|(step, _)| step == last_step + 1)
        }));
        assert!(
            fixture.now_ms - asked_at_ms < constants::engine::ROOT_CHECK_INTERVAL_SECONDS * 1_000,
            "tried {} ms after the request",
            fixture.now_ms - asked_at_ms
        );

        // The user frees the room and asks again: the download lands,
        // and the state says so as it starts.
        no_room.store(false, std::sync::atomic::Ordering::SeqCst);
        control.request_reconcile();
        assert!(fixture.tick_until(1_000, |fixture| {
            landed_size(fixture, "photo.jpg") == Some(500)
        }));
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Running, "{snapshot:?}");
        assert!(fixture.runtime.device_full.is_none());
    }

    #[test]
    fn a_daemon_that_starts_says_that_downloads_wait_and_lets_them_try_once() {
        let (mut fixture, no_room) = BidirectionalFixture::new_with_device_full_switch();
        fixture.tick(6_000);
        no_room.store(true, std::sync::atomic::Ordering::SeqCst);
        emit_cloud_file(&fixture, "photo.jpg", 500);
        fixture.converge(4);
        assert_eq!(landed_size(&fixture, "photo.jpg"), None);

        // A restart keeps the queue and nothing of the memory. The
        // daemon that starts reads from the queue that downloads wait,
        // and its state says so from the start.
        fixture.runtime.device_full = None;
        fixture
            .runtime
            .app
            .set_run_state(RunState::Running, "a daemon that starts");
        no_room.store(false, std::sync::atomic::Ordering::SeqCst);
        fixture
            .runtime
            .recall_downloads_that_wait_for_room(timestamp_ms(fixture.now_ms))
            .expect("recall");
        let recalled = fixture.runtime.device_full.as_ref().expect("recalled");
        assert!(recalled.message.starts_with("photo.jpg: "), "{recalled:?}");
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Error, "{snapshot:?}");
        assert!(
            snapshot.reason.starts_with("downloads wait: photo.jpg: "),
            "the state repeats the reason, not the mark of the queue row: {snapshot:?}"
        );

        // The room is free now: the download lands with no request, and
        // the state says so as it starts.
        assert!(fixture.tick_until(1_000, |fixture| {
            landed_size(fixture, "photo.jpg") == Some(500)
        }));
        assert!(fixture.runtime.device_full.is_none());
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Running, "{snapshot:?}");
    }

    #[test]
    fn a_download_that_waits_for_room_keeps_its_wait_when_it_cannot_start() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        fixture.with_device_room(1_000, 0);
        emit_cloud_file(&fixture, "big.bin", 2_000);
        fixture.converge(4);
        assert!(fixture.runtime.device_full.is_some());

        // A read of the room lets the download try, and the scan at the
        // start holds every other lease: the download goes back to the
        // queue with no try, and still waits for room.
        fixture.runtime.startup_reconstruction_barrier = true;
        fixture
            .runtime
            .try_downloads_that_wait_for_room(
                "this device has room again",
                false,
                timestamp_ms(fixture.now_ms),
            )
            .expect("read");
        let report = fixture.tick(1_000);
        assert_eq!(report.leased_intents, 1, "{report:?}");
        fixture.tick(constants::engine::ROOT_CHECK_INTERVAL_SECONDS * 1_000);

        let queued = fixture
            .runtime
            .state_db()
            .list_queue_intents(4)
            .expect("queue");
        assert_eq!(queued.len(), 1, "{queued:?}");
        assert!(
            queued[0]
                .last_error
                .as_deref()
                .is_some_and(|error| error.starts_with(constants::engine::DEVICE_FULL_WAIT_PREFIX)),
            "{queued:?}"
        );
        assert!(fixture.runtime.device_full.is_some());
        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Error, "{snapshot:?}");
    }

    #[test]
    fn a_hold_that_comes_and_goes_does_not_end_the_users_pause() {
        let mut fixture = BidirectionalFixture::new();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        fixture.tick(6_000);
        control.request_pause();
        fixture.tick(250);
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Paused);

        // A hold sits over the pause for a while (a cloud root that
        // went away), and then it is gone.
        fixture
            .runtime
            .app
            .set_run_state(RunState::Error, "the cloud folder is missing");
        fixture
            .runtime
            .restore_run_state_after_root_recovery("the cloud folder is back");

        let snapshot = fixture.runtime.app().snapshot();
        assert_eq!(snapshot.run_state, RunState::Paused, "{snapshot:?}");

        control.request_resume();
        fixture.tick(250);
        assert_eq!(
            fixture.runtime.app().snapshot().run_state,
            RunState::Running
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_name_with_a_backslash_is_asked_about_one_time_and_never_fails() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let file = fixture.watch_root.join("report\\2025.txt");
        let folder = fixture.watch_root.join("old\\archive");
        std::fs::write(&file, b"a backslash in the name").expect("file");
        std::fs::create_dir_all(&folder).expect("folder");
        std::fs::write(folder.join("inside.txt"), b"inside").expect("inside");
        std::fs::write(fixture.watch_root.join("plain.txt"), b"plain").expect("plain");

        // The watcher reports the file, and a whole-scope scan follows.
        fixture.record_local_event(&file, FsEventKind::Created, fixture.now_ms);
        fixture
            .runtime
            .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
            .expect("queue a whole-scope scan");
        fixture.converge(24);

        assert!(fixture.cloud_root.join("plain.txt").is_file());
        assert_eq!(
            std::fs::read_dir(&fixture.cloud_root)
                .expect("cloud")
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().contains('\\'))
                .count(),
            0,
            "no name with a backslash reaches the cloud"
        );
        assert_eq!(
            fixture.runtime.state_db().failed_depth().expect("failed"),
            0,
            "a name that cannot sync is not a failed intent"
        );
        let mut asked: Vec<PathBuf> = fixture
            .runtime
            .state_db()
            .decisions(true)
            .expect("decisions")
            .into_iter()
            .filter(|decision| decision.kind == crate::unsyncable::DECISION_KIND)
            .filter_map(|decision| decision.path)
            .collect();
        asked.sort();
        let mut expected = vec![file.clone(), folder.clone()];
        expected.sort();
        assert_eq!(asked, expected, "the file and the folder, each one time");

        // Renamed: the next scan withdraws the question and the file syncs.
        std::fs::rename(&file, fixture.watch_root.join("report-2025.txt")).expect("rename");
        fixture
            .runtime
            .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
            .expect("queue a whole-scope scan");
        fixture.converge(24);
        assert!(fixture.cloud_root.join("report-2025.txt").is_file());
        let open: Vec<PathBuf> = fixture
            .runtime
            .state_db()
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .filter(|decision| decision.kind == crate::unsyncable::DECISION_KIND)
            .filter_map(|decision| decision.path)
            .collect();
        assert_eq!(open, vec![folder]);
    }

    #[test]
    fn the_folders_on_another_volume_are_those_that_the_last_walks_found() {
        let mut fixture = BidirectionalFixture::new();
        let first = fixture.watch_root.join("a").join("disk");
        let second = fixture.watch_root.join("b").join("disk");
        for folder in [&first, &second] {
            std::fs::create_dir_all(folder.join("inner")).expect("folder");
            std::fs::write(folder.join("inner/file.txt"), b"disk").expect("seed");
        }
        let boundary = fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root");
        boundary.pretend_outside(&first);
        boundary.pretend_outside(&second);
        let whole_scope = |fixture: &mut BidirectionalFixture| {
            fixture
                .runtime
                .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
                .expect("queue a whole-scope scan");
            fixture.converge(24);
        };
        whole_scope(&mut fixture);
        let named = |folders: &[&PathBuf]| -> (Option<u64>, Vec<String>) {
            (
                Some(folders.len() as u64),
                folders
                    .iter()
                    .map(|folder| folder.display().to_string())
                    .collect(),
            )
        };
        assert_eq!(
            fixture.runtime.other_volume_folders(),
            named(&[&first, &second]),
            "each disk once, and nothing under it"
        );

        // The first disk leaves. A walk of its folder takes it out of
        // the set and leaves the other one.
        let boundary = fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root");
        boundary.pretend_nothing_outside();
        boundary.pretend_outside(&second);
        fixture
            .runtime
            .state_db
            .enqueue_intent(
                &fixture.watch_root.join("a"),
                PendingIntentKind::ReconcileSubtree,
                timestamp_ms(fixture.now_ms),
            )
            .expect("queue a walk of one folder");
        fixture.converge(24);
        assert_eq!(fixture.runtime.other_volume_folders(), named(&[&second]));

        // A walk of a folder on the disk adds nothing under it.
        fixture
            .runtime
            .state_db
            .enqueue_intent(
                &second.join("inner"),
                PendingIntentKind::ReconcileSubtree,
                timestamp_ms(fixture.now_ms),
            )
            .expect("queue a walk on the disk");
        fixture.converge(24);
        assert_eq!(fixture.runtime.other_volume_folders(), named(&[&second]));

        // With no disk, a scan of everything counts none.
        fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root")
            .pretend_nothing_outside();
        whole_scope(&mut fixture);
        assert_eq!(fixture.runtime.other_volume_folders(), named(&[]));
    }

    #[test]
    fn a_disk_in_the_cloud_folder_is_named_by_its_path_there() {
        let cloud_mounts = Arc::new(vapor_platform::InMemoryMountTable::new([PathBuf::from(
            "/",
        )]));
        let mounts = cloud_mounts.clone();
        let mut fixture = BidirectionalFixture::new_with_provider(
            vapor_shared::SyncMode::TwoWay,
            move |provider| Box::new(provider.with_mounts(mounts, Duration::ZERO)),
        );
        let disk = fixture.cloud_root.join("archive");
        std::fs::create_dir_all(&disk).expect("the mount point");
        std::fs::write(disk.join("of-the-disk.txt"), b"disk").expect("a file of the disk");
        cloud_mounts.mount(disk.clone());
        fixture
            .runtime
            .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
            .expect("queue a whole-scope scan");
        fixture.converge(24);
        assert!(
            !fixture.watch_root.join("archive/of-the-disk.txt").exists(),
            "a file of the disk does not come down"
        );
        assert_eq!(
            fixture.runtime.other_volume_folders(),
            (Some(1), vec![disk.display().to_string()]),
            "the disk is in the cloud folder, and no folder of this device is on it"
        );

        // The disk leaves and no event says so. The check of the disks
        // finds it, and the walk of the folder brings down what the
        // disk hid.
        cloud_mounts.unmount(&disk);
        for _ in 0..3 {
            fixture.tick(6_000);
        }
        fixture.converge(24);
        assert_eq!(fixture.runtime.other_volume_folders(), (Some(0), vec![]));
        assert!(fixture.watch_root.join("archive/of-the-disk.txt").is_file());
    }

    /// No event says that a disk came or left. The check of the disks,
    /// at the pace of the root checks, finds both with no scan asked
    /// for, and the folder of a disk that left syncs again.
    #[test]
    fn a_disk_that_comes_or_leaves_while_the_daemon_runs_is_found_with_no_scan() {
        let mut fixture = BidirectionalFixture::new();
        let mounts = Arc::new(vapor_platform::InMemoryMountTable::new([PathBuf::from(
            "/",
        )]));
        let boundary = fixture
            .runtime
            .volumes
            .take()
            .expect("a boundary for the local root")
            .with_mounts(mounts.clone());
        fixture.runtime.volumes = Some(boundary);
        fixture
            .runtime
            .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
            .expect("queue a whole-scope scan");
        fixture.converge(24);
        assert_eq!(fixture.runtime.other_volume_folders(), (Some(0), vec![]));

        // A disk is mounted at a folder: only the list of the mounts
        // says so. Another one arrives as a folder that appeared. The
        // cloud folder holds a file at the place of the first one.
        let mounted = fixture.watch_root.join("mounted");
        let appeared = fixture.watch_root.join("appeared");
        // A disk under a folder that a rule ignores is the rule's.
        let under_a_rule = fixture.watch_root.join("node_modules").join("disk");
        std::fs::create_dir_all(&under_a_rule).expect("an ignored folder");
        for folder in [&mounted, &appeared, &under_a_rule] {
            std::fs::create_dir_all(folder).expect("the mount point");
            fixture
                .runtime
                .volumes
                .as_mut()
                .expect("a boundary for the local root")
                .pretend_outside(folder);
        }
        // A folder of this device mounted at another place of it (a
        // bind mount) is on the volume of the root, and syncs.
        let bound = fixture.watch_root.join("bound");
        std::fs::create_dir(&bound).expect("the mount point");
        for folder in [&mounted, &under_a_rule, &bound] {
            mounts.mount(vapor_shared::paths::canonicalize(folder).expect("canonical"));
        }
        std::fs::create_dir_all(fixture.cloud_root.join("mounted")).expect("a cloud folder");
        std::fs::write(fixture.cloud_root.join("mounted/hidden.txt"), b"cloud")
            .expect("a cloud file");
        fixture.feed.emit_created(
            fixture.cloud_root.join("mounted/hidden.txt"),
            timestamp_ms(fixture.now_ms),
        );
        assert_eq!(
            fixture
                .runtime
                .synthesize_subtree_events(&appeared, timestamp_ms(fixture.now_ms)),
            0
        );
        assert_eq!(
            fixture.runtime.other_volume_folders(),
            (Some(1), vec![appeared.display().to_string()]),
            "a disk that arrives as a folder is counted at once"
        );
        for _ in 0..3 {
            fixture.tick(6_000);
        }
        let mut both = vec![
            appeared.display().to_string(),
            mounted.display().to_string(),
        ];
        both.sort();
        assert_eq!(fixture.runtime.other_volume_folders(), (Some(2), both));

        // A root that cannot be read says nothing of its disks: the set
        // stays while it is away and after it is back.
        let away = fixture.watch_root.with_file_name("watch-away");
        std::fs::rename(&fixture.watch_root, &away).expect("the root goes away");
        for _ in 0..3 {
            fixture.tick(6_000);
        }
        assert_eq!(fixture.runtime.other_volume_folders().0, Some(2));
        // Nor does another folder at the path of the root, with no disk
        // in it.
        std::fs::create_dir(&fixture.watch_root).expect("another folder");
        let pretend = |fixture: &mut BidirectionalFixture, folders: &[&PathBuf]| {
            let boundary = fixture
                .runtime
                .volumes
                .as_mut()
                .expect("a boundary for the local root");
            boundary.pretend_nothing_outside();
            for folder in folders {
                boundary.pretend_outside(folder);
            }
        };
        pretend(&mut fixture, &[]);
        for _ in 0..3 {
            fixture.tick(6_000);
        }
        assert!(
            fixture
                .runtime
                .root_holds
                .of(crate::root_identity::RootSide::Local)
                .is_some()
        );
        assert_eq!(fixture.runtime.other_volume_folders().0, Some(2));
        std::fs::remove_dir(&fixture.watch_root).expect("the other folder goes");
        std::fs::rename(&away, &fixture.watch_root).expect("the root is back");
        pretend(&mut fixture, &[&mounted, &appeared, &under_a_rule]);
        for _ in 0..3 {
            fixture.tick(6_000);
        }
        fixture.converge(24);
        assert_eq!(fixture.runtime.other_volume_folders().0, Some(2));
        assert!(
            !mounted.join("hidden.txt").exists(),
            "the disk keeps it out"
        );

        // The disks leave, and no event says so. The check of the disks
        // finds it and walks their folders, with no scan of everything.
        let last_scan = fixture.runtime.last_whole_scope_scan_at;
        mounts.unmount(&vapor_shared::paths::canonicalize(&mounted).expect("canonical"));
        pretend(&mut fixture, &[]);
        for _ in 0..3 {
            fixture.tick(6_000);
        }
        fixture.converge(24);
        assert_eq!(fixture.runtime.other_volume_folders(), (Some(0), vec![]));
        assert!(
            mounted.join("hidden.txt").is_file(),
            "the folder of the disk that left was walked"
        );
        assert_eq!(fixture.runtime.last_whole_scope_scan_at, last_scan);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_of_a_disk_that_cannot_be_read_keeps_its_place_in_the_set() {
        use std::os::unix::fs::PermissionsExt;
        let mut fixture = BidirectionalFixture::new();
        fixture
            .runtime
            .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
            .expect("queue a whole-scope scan");
        fixture.converge(24);
        // The folder that holds the mount point cannot be searched: no
        // look at the disk says whether it is still there.
        let locked = fixture.watch_root.join("locked");
        let disk = locked.join("disk");
        std::fs::create_dir_all(&disk).expect("the mount point");
        fixture.runtime.other_volume_folders = Some(std::collections::BTreeMap::from([(
            disk.clone(),
            crate::volumes::DiskSide::ThisDevice,
        )]));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("lock");
        if std::fs::symlink_metadata(&disk).is_ok() {
            // Running as a user that permissions do not stop.
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).ok();
            return;
        }
        for _ in 0..3 {
            fixture.tick(6_000);
        }
        let named = fixture.runtime.other_volume_folders();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("unlock");
        assert_eq!(named, (Some(1), vec![disk.display().to_string()]));
    }

    #[test]
    fn a_disk_mounted_inside_the_root_syncs_nothing_and_deletes_nothing_when_it_leaves() {
        let mut fixture = BidirectionalFixture::new();
        let folder = fixture.watch_root.join("disk");
        std::fs::create_dir_all(&folder).expect("folder");
        let kept = folder.join("kept.txt");
        std::fs::write(&kept, b"kept").expect("seed");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        fixture.converge(24);
        let cloud_kept = fixture.cloud_root.join("disk/kept.txt");
        assert!(cloud_kept.is_file(), "synced before the disk came");

        // A disk is mounted at the folder. The synced file is out of
        // sight, and a file of the disk is there.
        fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root")
            .pretend_outside(&folder);
        std::fs::remove_file(&kept).expect("out of sight");
        let of_the_disk = folder.join("of-the-disk.txt");
        std::fs::write(&of_the_disk, b"disk").expect("a file of the disk");
        assert_eq!(
            fixture
                .runtime
                .synthesize_subtree_events(&folder, timestamp_ms(fixture.now_ms)),
            0,
            "a disk that appears as a new folder is not walked"
        );
        fixture.record_local_event(&kept, FsEventKind::Removed, fixture.now_ms);
        fixture.record_local_event(&of_the_disk, FsEventKind::Created, fixture.now_ms);
        fixture.converge(24);
        let cloud_of_the_disk = fixture.cloud_root.join("disk/of-the-disk.txt");
        assert!(
            cloud_kept.is_file(),
            "an event under the disk deletes nothing"
        );
        assert!(
            !cloud_of_the_disk.exists(),
            "a file of the disk is not sent"
        );

        // A scan of everything leaves the folder out too, and a file
        // that the cloud folder gets does not come down onto the disk.
        std::fs::write(fixture.cloud_root.join("disk/from-the-cloud.txt"), b"cloud")
            .expect("a cloud file");
        fixture
            .runtime
            .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
            .expect("queue a whole-scope scan");
        fixture.converge(24);
        assert!(cloud_kept.is_file());
        assert!(!cloud_of_the_disk.exists());
        assert!(!folder.join("from-the-cloud.txt").exists());

        // The disk leaves and no event says so. The folder is empty, on
        // the volume of the root again. Nothing is deleted in the cloud,
        // and what the cloud folder holds comes down.
        fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root")
            .pretend_nothing_outside();
        std::fs::remove_file(&of_the_disk).expect("gone with the disk");
        fixture
            .runtime
            .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
            .expect("queue a whole-scope scan");
        fixture.converge(24);
        assert!(cloud_kept.is_file(), "the absence of a disk is no deletion");
        assert_eq!(std::fs::read(&kept).expect("back from the cloud"), b"kept");
        assert!(folder.join("from-the-cloud.txt").is_file());
    }

    #[test]
    fn a_folder_that_the_cloud_removed_keeps_the_disk_that_is_mounted_in_it() {
        let mut fixture = BidirectionalFixture::new();
        let parent = fixture.watch_root.join("parent");
        let disk = parent.join("deep/disk");
        std::fs::create_dir_all(&disk).expect("folders");
        let plain = parent.join("plain.txt");
        let moved = disk.join("moved.txt");
        for file in [&plain, &moved] {
            std::fs::write(file, b"synced").expect("seed");
            fixture.record_local_event(file, FsEventKind::Created, fixture.now_ms);
        }
        fixture.converge(24);
        assert!(fixture.cloud_root.join("parent/plain.txt").is_file());
        assert!(
            fixture
                .cloud_root
                .join("parent/deep/disk/moved.txt")
                .is_file()
        );

        // The user moved the folder to a disk and mounted the disk in
        // its place: the file is as the index last saw it, and it is a
        // file of the disk now. The disk has a file of its own too.
        fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root")
            .pretend_outside(&disk);
        let of_the_disk = disk.join("of-the-disk.txt");
        std::fs::write(&of_the_disk, b"disk").expect("a file of the disk");

        // The folder is removed in the cloud.
        std::fs::remove_dir_all(fixture.cloud_root.join("parent")).expect("removed in the cloud");
        fixture.feed.emit_removed(
            fixture.cloud_root.join("parent"),
            timestamp_ms(fixture.now_ms),
        );
        fixture.converge(24);

        assert!(!plain.exists(), "the synced file goes with the folder");
        assert_eq!(
            std::fs::read(&moved).expect("the file that moved to the disk"),
            b"synced",
            "the disk is not entered"
        );
        assert!(of_the_disk.is_file());
        assert!(
            !fixture.cloud_root.join("parent/deep/disk").exists(),
            "nothing of the disk is sent"
        );
    }

    #[test]
    fn a_mirror_of_the_cloud_removes_no_folder_while_a_disk_is_mounted_in_it() {
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PullOnly);
        fixture.tick(6_000); // baseline
        let cloud_file = fixture.cloud_root.join("parent/plain.txt");
        std::fs::create_dir_all(cloud_file.parent().expect("parent")).expect("cloud folder");
        std::fs::write(&cloud_file, b"plain").expect("cloud file");
        fixture
            .feed
            .emit_created(cloud_file.clone(), timestamp_ms(fixture.now_ms));
        for _ in 0..3 {
            fixture.tick(6_000);
        }
        fixture.converge(24);
        let parent = fixture.watch_root.join("parent");
        let plain = parent.join("plain.txt");
        assert!(plain.is_file(), "mirrored before the disk came");

        let disk = parent.join("deep/disk");
        std::fs::create_dir_all(&disk).expect("the mount point");
        fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root")
            .pretend_outside(&disk);
        let of_the_disk = disk.join("of-the-disk.txt");
        std::fs::write(&of_the_disk, b"disk").expect("a file of the disk");

        // The folder is removed in the cloud. A mirror removes a folder
        // as a whole, so it waits for as long as the disk is there.
        std::fs::remove_dir_all(fixture.cloud_root.join("parent")).expect("removed in the cloud");
        fixture.feed.emit_removed(
            fixture.cloud_root.join("parent"),
            timestamp_ms(fixture.now_ms),
        );
        for _ in 0..12 {
            fixture.tick(6_000);
        }
        assert!(of_the_disk.is_file(), "the disk is not removed");
        assert!(plain.is_file(), "the folder waits as a whole");
        let waiting = fixture
            .runtime
            .state_db()
            .list_queue_intents(8)
            .expect("read the queue")
            .into_iter()
            .find(|intent| intent.path == parent)
            .expect("the removal waits in the queue");
        assert_eq!(waiting.attempt_count, 0, "a wait is no failure");
        assert!(waiting.wait_count > 0);

        // The disk leaves: the folder goes.
        fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root")
            .pretend_nothing_outside();
        std::fs::remove_file(&of_the_disk).expect("gone with the disk");
        for _ in 0..40 {
            fixture.tick(6_000);
        }
        assert!(!parent.exists(), "the mirror removes the folder");
    }

    #[test]
    fn a_mirror_waits_to_remove_a_folder_of_this_device_that_holds_a_disk() {
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PullOnly);
        fixture.tick(6_000); // baseline
        // A folder that only this device has, with a disk mounted in
        // it. A restore from the cloud is queued for its path (the
        // folder was gone when the watcher reported it, and is there
        // again), and the cloud has nothing for it.
        let folder = fixture.watch_root.join("scratch");
        let disk = folder.join("disk");
        std::fs::create_dir_all(&disk).expect("the mount point");
        fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root")
            .pretend_outside(&disk);
        let of_the_disk = disk.join("of-the-disk.txt");
        std::fs::write(&of_the_disk, b"disk").expect("a file of the disk");
        fixture
            .runtime
            .state_db
            .enqueue_intent(
                &folder,
                PendingIntentKind::Download,
                timestamp_ms(fixture.now_ms),
            )
            .expect("queue the restore");
        for _ in 0..12 {
            fixture.tick(6_000);
        }

        assert!(of_the_disk.is_file(), "the disk is not removed");
        let waiting = fixture
            .runtime
            .state_db()
            .list_queue_intents(8)
            .expect("read the queue")
            .into_iter()
            .find(|intent| intent.path == folder)
            .expect("the removal waits in the queue");
        assert_eq!(waiting.attempt_count, 0, "a wait is no failure");
        assert!(waiting.wait_count > 0);

        // The disk leaves: the mirror removes the folder.
        fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root")
            .pretend_nothing_outside();
        std::fs::remove_file(&of_the_disk).expect("gone with the disk");
        for _ in 0..40 {
            fixture.tick(6_000);
        }
        assert!(!folder.exists());
    }

    #[test]
    fn a_disk_mounted_while_a_mirror_moves_its_folder_keeps_the_folder_until_it_leaves() {
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PullOnly);
        fixture.tick(6_000); // baseline
        let cloud_file = fixture.cloud_root.join("parent/plain.txt");
        std::fs::create_dir_all(cloud_file.parent().expect("parent")).expect("cloud folder");
        std::fs::write(&cloud_file, b"plain").expect("cloud file");
        fixture
            .feed
            .emit_created(cloud_file.clone(), timestamp_ms(fixture.now_ms));
        fixture.converge(24);
        let parent = vapor_shared::paths::canonicalize(&fixture.watch_root.join("parent"))
            .expect("mirrored");
        std::fs::create_dir(parent.join("disk")).expect("a folder for the disk");

        // One list of mounts for the root and for the trash. The disk is
        // mounted after the planner looked, while the folder moves to
        // the trash: it moves with the folder, and the mounts list it
        // under the new path, and under the old one once it is back.
        let mounts = Arc::new(vapor_platform::InMemoryMountTable::new([PathBuf::from(
            "/",
        )]));
        let boundary = fixture
            .runtime
            .volumes
            .take()
            .expect("a boundary for the local root")
            .with_mounts(mounts.clone());
        fixture.runtime.volumes = Some(boundary);
        let trash_root = fixture.watch_root.parent().expect("temp").join("trash");
        let mut trash = crate::trash::LocalTrash::new(
            "default",
            trash_root.clone(),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        )
        .with_sync_root(Some(fixture.watch_root.clone()))
        .with_mounts(mounts.clone());
        let armed = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (seen, hook_root, hook_parent, hook_armed) = (
            mounts.clone(),
            trash_root.clone(),
            parent.clone(),
            armed.clone(),
        );
        trash.after_move = Some(Arc::new(move || {
            if !hook_armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let entry = std::fs::read_dir(&hook_root)
                .expect("the trash")
                .flatten()
                .next()
                .expect("an entry");
            seen.mount(
                vapor_shared::paths::canonicalize(&entry.path().join("parent"))
                    .expect("landed")
                    .join("disk"),
            );
            seen.mount(hook_parent.join("disk"));
        }));
        fixture.runtime.attach_trash(trash);

        std::fs::remove_dir_all(fixture.cloud_root.join("parent")).expect("removed in the cloud");
        fixture.feed.emit_removed(
            fixture.cloud_root.join("parent"),
            timestamp_ms(fixture.now_ms),
        );
        for _ in 0..12 {
            fixture.tick(6_000);
        }
        assert!(
            !armed.load(std::sync::atomic::Ordering::SeqCst),
            "the folder went to the trash once"
        );
        assert!(parent.join("plain.txt").is_file(), "the folder is back");
        assert!(parent.join("disk").is_dir());
        assert!(
            fixture.runtime.trash().expect("a trash").list().is_empty(),
            "nothing is in the trash"
        );
        let waiting = fixture
            .runtime
            .state_db()
            .list_queue_intents(8)
            .expect("read the queue")
            .into_iter()
            .find(|intent| intent.path == parent)
            .expect("the removal waits in the queue");
        assert_eq!(waiting.attempt_count, 0, "a wait is no failure");
        assert!(waiting.wait_count > 0);

        // The disk leaves: the mirror moves the folder to the trash.
        mounts.unmount(&parent.join("disk"));
        let landed = vapor_platform::MountTable::mount_points(mounts.as_ref()).expect("mounts");
        for point in landed.iter().filter(|point| point.starts_with(&trash_root)) {
            mounts.unmount(point);
        }
        for _ in 0..40 {
            fixture.tick(6_000);
        }
        assert!(!parent.exists());
        assert_eq!(fixture.runtime.trash().expect("a trash").list().len(), 1);
    }

    /// The disk goes back with the folder on each try, and is listed
    /// under the old path no more: what says that the removal waits is
    /// the answer of the worker, not a later look at the folder.
    #[test]
    fn a_folder_that_goes_back_with_a_disk_on_each_try_spends_no_attempt() {
        let mut fixture = BidirectionalFixture::new_with_mode(vapor_shared::SyncMode::PullOnly);
        fixture.tick(6_000); // baseline
        let cloud_file = fixture.cloud_root.join("parent/plain.txt");
        std::fs::create_dir_all(cloud_file.parent().expect("parent")).expect("cloud folder");
        std::fs::write(&cloud_file, b"plain").expect("cloud file");
        fixture
            .feed
            .emit_created(cloud_file.clone(), timestamp_ms(fixture.now_ms));
        fixture.converge(24);
        let parent = vapor_shared::paths::canonicalize(&fixture.watch_root.join("parent"))
            .expect("mirrored");
        std::fs::create_dir(parent.join("disk")).expect("a folder for the disk");

        let mounts = Arc::new(vapor_platform::InMemoryMountTable::new([PathBuf::from(
            "/",
        )]));
        let boundary = fixture
            .runtime
            .volumes
            .take()
            .expect("a boundary for the local root")
            .with_mounts(mounts.clone());
        fixture.runtime.volumes = Some(boundary);
        let trash_root = fixture.watch_root.parent().expect("temp").join("trash");
        let mut trash = crate::trash::LocalTrash::new(
            "default",
            trash_root.clone(),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        )
        .with_sync_root(Some(fixture.watch_root.clone()))
        .with_mounts(mounts.clone());
        let armed = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let tries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (seen, hook_root, hook_armed, hook_tries) = (
            mounts.clone(),
            trash_root.clone(),
            armed.clone(),
            tries.clone(),
        );
        trash.after_move = Some(Arc::new(move || {
            if !hook_armed.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            hook_tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let entry = std::fs::read_dir(&hook_root)
                .expect("the trash")
                .flatten()
                .next()
                .expect("an entry");
            seen.mount(
                vapor_shared::paths::canonicalize(&entry.path().join("parent"))
                    .expect("landed")
                    .join("disk"),
            );
        }));
        fixture.runtime.attach_trash(trash);

        std::fs::remove_dir_all(fixture.cloud_root.join("parent")).expect("removed in the cloud");
        fixture.feed.emit_removed(
            fixture.cloud_root.join("parent"),
            timestamp_ms(fixture.now_ms),
        );
        for _ in 0..12 {
            fixture.tick(6_000);
        }
        assert!(tries.load(std::sync::atomic::Ordering::SeqCst) >= 2);
        assert!(parent.join("plain.txt").is_file(), "the folder is back");
        let waiting = fixture
            .runtime
            .state_db()
            .list_queue_intents(8)
            .expect("read the queue")
            .into_iter()
            .find(|intent| intent.path == parent)
            .expect("the removal waits in the queue");
        assert_eq!(waiting.attempt_count, 0, "a wait is no failure");
        assert!(waiting.wait_count >= 2);

        armed.store(false, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..40 {
            fixture.tick(6_000);
        }
        assert!(!parent.exists());
        assert_eq!(fixture.runtime.trash().expect("a trash").list().len(), 1);
    }

    #[test]
    fn a_folder_removed_here_takes_no_cloud_file_that_was_out_of_sight_with_it() {
        let mut fixture = BidirectionalFixture::new();
        let parent = fixture.watch_root.join("parent");
        let plain = parent.join("a.txt");
        let under_the_disk = parent.join("disk/b.txt");
        std::fs::create_dir_all(parent.join("disk")).expect("folders");
        for file in [&plain, &under_the_disk] {
            std::fs::write(file, b"synced").expect("seed");
            fixture.record_local_event(file, FsEventKind::Created, fixture.now_ms);
        }
        fixture.converge(24);
        let cloud_plain = fixture.cloud_root.join("parent/a.txt");
        let cloud_under = fixture.cloud_root.join("parent/disk/b.txt");
        assert!(cloud_plain.is_file() && cloud_under.is_file());

        // A disk is mounted at `parent/disk`, and a scan puts the row
        // of the file under it out of sight.
        fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root")
            .pretend_outside(&parent.join("disk"));
        fixture
            .runtime
            .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
            .expect("queue a whole-scope scan");
        fixture.converge(24);
        assert!(
            fixture
                .runtime
                .state_db()
                .sync_index_was_hidden(&under_the_disk)
                .expect("read the row")
        );

        // The disk leaves with the file, and before any scan the user
        // removes the folder. Its own file goes from the cloud. The
        // file that was out of sight was not removed by this device:
        // it stays in the cloud and comes back.
        fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root")
            .pretend_nothing_outside();
        std::fs::remove_dir_all(&parent).expect("removed here");
        fixture.record_local_event(&parent, FsEventKind::Removed, fixture.now_ms);
        fixture.converge(40);

        assert!(
            !cloud_plain.exists(),
            "the deletion of the synced file syncs"
        );
        assert_eq!(
            std::fs::read(&cloud_under).expect("kept in the cloud"),
            b"synced"
        );
        assert_eq!(
            std::fs::read(&under_the_disk).expect("back on the device"),
            b"synced"
        );
    }

    #[test]
    fn only_a_start_after_a_stop_that_was_not_in_order_holds_work_behind_its_scan() {
        use crate::clock::Clock as _;
        let fixture = OfflineFixture::new();
        // A tree that a scan needs many ticks for.
        for folder in 0..640 {
            std::fs::create_dir_all(fixture.watch_root.join(format!("tree/folder-{folder:03}")))
                .expect("folder");
        }
        let tick = |runtime: &mut DaemonRuntime, clock: &crate::clock::ManualClock| {
            clock.advance(Duration::from_millis(250));
            clock.advance_system(Duration::from_millis(250));
            runtime
                .tick_with_inputs(clock.now_system(), ThrottleInputs::default())
                .expect("tick")
        };
        let queue_upload = |name: &str| {
            let path = fixture.watch_root.join(name);
            std::fs::write(&path, name.as_bytes()).expect("a file to send");
            DurableStateDb::open(&fixture.database_path)
                .expect("state db")
                .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(0))
                .expect("queued while no daemon ran");
        };
        // Ticks until `name` is in the cloud, and says whether the scan
        // of the start had not ended by then. The scan starts after the
        // first poll of the feed, and it ends no sooner than every
        // folder of the tree was compared.
        let sent_before_the_scan_ended =
            |runtime: &mut DaemonRuntime, clock: &crate::clock::ManualClock, name: &str| {
                let mut scan_ended = false;
                for _ in 0..400 {
                    let report = tick(runtime, clock);
                    scan_ended |= report.completed_reconcile_root.as_deref()
                        == Some(fixture.watch_root.as_path());
                    if fixture.cloud_root.join(name).is_file() {
                        return !scan_ended;
                    }
                }
                panic!("{name} never reached the cloud");
            };

        // The first start of a profile: nothing says how the run before
        // it ended, so the scan holds the rest.
        queue_upload("first.txt");
        let (mut first, clock) = fixture.start();
        assert!(!sent_before_the_scan_ended(&mut first, &clock, "first.txt"));
        for _ in 0..40 {
            tick(&mut first, &clock);
        }
        // A stop in order, then a start: the file that waits in the
        // queue is sent while the scan still walks.
        first
            .flush_for_shutdown(clock.now_system())
            .expect("the last flush");
        drop(first);
        queue_upload("after-a-stop.txt");
        let (mut second, clock) = fixture.start();
        assert!(sent_before_the_scan_ended(
            &mut second,
            &clock,
            "after-a-stop.txt"
        ));

        // A crash: the mark of the stop before it was used up, so the
        // scan of the next start holds the rest again.
        drop(second);
        queue_upload("after-a-crash.txt");
        let (mut third, clock) = fixture.start();
        assert!(!sent_before_the_scan_ended(
            &mut third,
            &clock,
            "after-a-crash.txt"
        ));

        // A crash, then a start that is stopped in order before its
        // scan ended: what the crash lost is still not found, so that
        // stop leaves no mark and the next start holds the rest too.
        drop(third);
        let (mut fourth, clock) = fixture.start();
        tick(&mut fourth, &clock);
        fourth
            .flush_for_shutdown(clock.now_system())
            .expect("the last flush");
        drop(fourth);
        queue_upload("after-a-short-run.txt");
        let (mut fifth, clock) = fixture.start();
        assert!(!sent_before_the_scan_ended(
            &mut fifth,
            &clock,
            "after-a-short-run.txt"
        ));
    }

    #[test]
    fn a_file_deleted_here_waits_in_the_trash_of_a_cloud_folder_on_a_disk() {
        let mut fixture = BidirectionalFixture::new();
        let attach = |fixture: &mut BidirectionalFixture, enabled: bool| {
            fixture.runtime.attach_trash(crate::trash::LocalTrash::new(
                "default",
                fixture._temp.path().join("trash/default"),
                crate::trash::TrashSettings {
                    enabled,
                    ..crate::trash::TrashSettings::default()
                },
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            ));
        };
        let trashed = |fixture: &BidirectionalFixture| -> Vec<Vec<u8>> {
            let root = vapor_providers::filesystem::cloud_trash_root(&fixture.cloud_root);
            local_tree_state(&root)
                .into_iter()
                .filter(|(_, (is_dir, _, _))| !is_dir)
                .map(|(path, _)| std::fs::read(path).expect("a trashed file"))
                .collect()
        };
        let sync_then_delete = |fixture: &mut BidirectionalFixture, name: &str| {
            let local = fixture.watch_root.join(name);
            std::fs::write(&local, name.as_bytes()).expect("seed");
            fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
            fixture.converge(24);
            assert!(fixture.cloud_root.join(name).is_file());
            std::fs::remove_file(&local).expect("deleted on this device");
            fixture.record_local_event(&local, FsEventKind::Removed, fixture.now_ms);
            fixture.converge(24);
            assert!(
                !fixture.cloud_root.join(name).exists(),
                "the deletion synced"
            );
        };

        attach(&mut fixture, true);
        fixture.tick(6_000);
        sync_then_delete(&mut fixture, "kept.txt");
        assert_eq!(trashed(&fixture), vec![b"kept.txt".to_vec()]);

        // The user turned the trash off: the next deletion is for good.
        attach(&mut fixture, false);
        sync_then_delete(&mut fixture, "gone.txt");
        assert_eq!(trashed(&fixture), vec![b"kept.txt".to_vec()]);
    }

    #[test]
    fn a_change_to_pull_only_drops_the_renames_that_were_owed_to_the_cloud() {
        let fixture = OfflineFixture::new();
        let synced = fixture.watch_root.join("Photos/a.txt");
        std::fs::create_dir_all(synced.parent().expect("parent")).expect("folder");
        std::fs::write(&synced, b"a").expect("seed");
        drop(fixture.run(&[&synced]));
        assert!(fixture.cloud_root.join("Photos/a.txt").is_file());

        // Both sides gave the folder another name, and the two-way run
        // ended before it carried the name of this device to the cloud.
        std::fs::rename(
            fixture.watch_root.join("Photos"),
            fixture.watch_root.join("Pics"),
        )
        .expect("renamed here");
        std::fs::rename(
            fixture.cloud_root.join("Photos"),
            fixture.cloud_root.join("Pictures"),
        )
        .expect("renamed in the cloud");
        {
            let mut state_db = DurableStateDb::open(&fixture.database_path).expect("state db");
            state_db
                .record_name_carry(
                    &crate::state_db::NameCarry {
                        new: fixture.watch_root.join("Pics"),
                        rows_at: fixture.watch_root.join("Photos"),
                        cloud_at: fixture.watch_root.join("Pictures"),
                    },
                    timestamp_ms(0),
                )
                .expect("the move that is owed");
        }

        // The profile is a mirror of the cloud now, and the user did
        // not confirm that yet. The move is still owed: a profile that
        // goes back to two-way carries it.
        let carries =
            |runtime: &DaemonRuntime| runtime.state_db().name_carries().expect("carries").len();
        {
            use crate::clock::Clock as _;
            let (mut unconfirmed, clock) = fixture.start_in_mode(vapor_shared::SyncMode::PullOnly);
            for _ in 0..8 {
                clock.advance(Duration::from_millis(250));
                clock.advance_system(Duration::from_millis(250));
                unconfirmed
                    .tick_with_inputs(clock.now_system(), ThrottleInputs::default())
                    .expect("tick");
            }
            assert_eq!(carries(&unconfirmed), 1, "kept until the mirror runs");
            assert!(fixture.watch_root.join("Pics/a.txt").is_file());
        }

        // The user confirms: the cloud's name stands, and nothing keeps
        // the scan from the three names.
        let runtime = fixture.run_in_mode(vapor_shared::SyncMode::PullOnly);
        assert!(
            runtime
                .state_db()
                .name_carries()
                .expect("carries")
                .is_empty()
        );
        assert_eq!(
            std::fs::read(fixture.watch_root.join("Pictures/a.txt")).expect("the cloud's name"),
            b"a"
        );
        assert!(!fixture.watch_root.join("Pics").exists());
    }

    #[test]
    fn a_file_whose_writes_never_pause_counts_as_waiting_for_its_writer() {
        let mut fixture = BidirectionalFixture::new();
        let path = fixture.write_local("growing.csv", b"a");
        // A file on a disk inside the root syncs in no direction, and
        // waits for no writer.
        let disk = fixture.watch_root.join("disk");
        std::fs::create_dir(&disk).expect("the mount point");
        fixture
            .runtime
            .volumes
            .as_mut()
            .expect("a boundary for the local root")
            .pretend_outside(&disk);
        fixture.runtime.other_volume_folders = Some(std::collections::BTreeMap::from([(
            disk.clone(),
            crate::volumes::DiskSide::ThisDevice,
        )]));
        let on_the_disk = disk.join("growing.csv");
        std::fs::write(&on_the_disk, b"a").expect("a file on the disk");
        fixture.record_local_event(&on_the_disk, FsEventKind::Created, fixture.now_ms);
        let waits = |fixture: &BidirectionalFixture| {
            fixture
                .runtime
                .writer_wait(timestamp_ms(fixture.now_ms))
                .local
        };
        // A write every half second: the file never has its quiet
        // window. It counts once it has waited longer than the longest
        // window, and not before: a file that is saved waits a moment
        // too.
        let longest = constants::engine::MAX_DEBOUNCE_WINDOW_MILLIS;
        let mut waited = 0;
        while waited <= longest {
            assert_eq!(waits(&fixture), 0, "after {waited} ms");
            fixture.tick(500);
            waited += 500;
            for written in [&path, &on_the_disk] {
                std::fs::write(written, format!("{waited}")).expect("write on");
                fixture.record_local_event(written, FsEventKind::Modified, fixture.now_ms);
            }
        }
        assert_eq!(waits(&fixture), 1);
        assert!(!fixture.cloud_root.join("growing.csv").exists());

        // The writer stops: the file syncs, and nothing waits.
        fixture.converge(8);
        assert!(fixture.cloud_root.join("growing.csv").is_file());
        assert_eq!(waits(&fixture), 0);
    }

    #[test]
    fn a_cloud_file_counts_as_waiting_for_its_writer_only_while_it_can_sync() {
        let mut fixture = BidirectionalFixture::new();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        fixture.tick(6_000);
        let cloud_waits = |fixture: &BidirectionalFixture| {
            fixture
                .runtime
                .writer_wait(timestamp_ms(fixture.now_ms))
                .cloud
        };
        // Two cloud files that a program appends to twice a second. A
        // default rule hides `*.log`, so that one never syncs.
        let growing = fixture.cloud_root.join("growing.csv");
        let hidden = fixture.cloud_root.join("app.log");
        let write_on = |fixture: &BidirectionalFixture| {
            for path in [&growing, &hidden] {
                let mut writer = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .expect("writer");
                std::io::Write::write_all(&mut writer, b"a line\n").expect("a line");
                fixture
                    .feed
                    .emit_modified(path.clone(), timestamp_ms(fixture.now_ms));
            }
            fixture
                .feed
                .set_poll_time(timestamp_ms(fixture.now_ms + 500));
        };
        let longest = constants::engine::MAX_DEBOUNCE_WINDOW_MILLIS;
        let mut waited = 0;
        while waited <= longest + 6_000 {
            write_on(&fixture);
            fixture.tick(500);
            waited += 500;
        }
        assert_eq!(cloud_waits(&fixture), 1);
        assert!(!fixture.watch_root.join("growing.csv").exists());

        // Suspended, the feed is not read either.
        let critical = ThrottleInputs {
            thermal_pressure: crate::throttle::ThermalPressure::Critical,
            ..ThrottleInputs::default()
        };
        write_on(&fixture);
        fixture.clock.advance(Duration::from_millis(500));
        fixture.now_ms += 500;
        fixture
            .runtime
            .tick_with_inputs(timestamp_ms(fixture.now_ms), critical)
            .expect("tick");
        assert_eq!(
            fixture.runtime.app().snapshot().throttle_state,
            vapor_shared::ThrottleState::Suspended
        );
        assert_eq!(cloud_waits(&fixture), 0);
        let suspended_for = crate::throttle::ThrottleController::min_dwell_for(
            vapor_shared::ThrottleState::Suspended,
        );
        let mut waited = Duration::ZERO;
        while waited <= suspended_for {
            write_on(&fixture);
            fixture.tick(500);
            waited += Duration::from_millis(500);
        }
        assert_ne!(
            fixture.runtime.app().snapshot().throttle_state,
            vapor_shared::ThrottleState::Suspended
        );
        assert_eq!(cloud_waits(&fixture), 1);

        // Paused, nothing reads the feed, and nothing says that a file
        // still waits.
        control.request_pause();
        fixture.tick(250);
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Paused);
        assert_eq!(cloud_waits(&fixture), 0);
    }

    #[test]
    fn a_whole_scope_scan_counts_what_the_ignore_rules_hide() {
        let mut fixture = BidirectionalFixture::new();
        assert_eq!(
            fixture.runtime.ignored_paths(),
            None,
            "no scan has finished"
        );
        // `build/` and `*.log` are default rules. A folder counts one
        // time, whatever it holds.
        for file in [
            "build/a.o",
            "build/deep/b.o",
            "notes/today.log",
            "notes/plan.txt",
        ] {
            let path = fixture.watch_root.join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            std::fs::write(path, b"x").expect("seed");
        }
        fixture
            .runtime
            .enqueue_startup_reconstruction_reconcile(timestamp_ms(fixture.now_ms))
            .expect("queue a whole-scope scan");
        fixture.converge(24);
        assert!(fixture.cloud_root.join("notes/plan.txt").is_file());
        assert_eq!(fixture.runtime.ignored_paths(), Some(2));
    }

    #[test]
    fn a_local_root_that_comes_back_asks_for_new_watchers_one_time() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        assert!(!fixture.runtime.take_local_root_changed());

        // The root goes away (a volume unplugged) and comes back as the
        // same folder under the same path.
        let parked = fixture._temp.path().join("parked");
        std::fs::rename(&fixture.watch_root, &parked).expect("unplug");
        for _ in 0..12 {
            fixture.tick(6_000);
        }
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
        assert!(!fixture.runtime.take_local_root_changed(), "still away");

        std::fs::rename(&parked, &fixture.watch_root).expect("plug back in");
        for _ in 0..12 {
            fixture.tick(6_000);
        }
        assert_eq!(
            fixture.runtime.app().snapshot().run_state,
            RunState::Running
        );
        assert!(
            fixture.runtime.take_local_root_changed(),
            "a watch that follows the old folder reports nothing from this one"
        );
        assert!(!fixture.runtime.take_local_root_changed(), "asked one time");
    }

    #[test]
    fn a_file_gone_from_a_swapped_root_is_never_deleted_from_the_cloud() {
        // The watcher can report the files of a root that was swapped
        // before it reports the root, or without reporting the root at
        // all. The periodic root check is seconds away. Nothing may be
        // deleted in that window.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let kept = fixture.watch_root.join("kept.txt");
        std::fs::write(&kept, b"kept").expect("seed");
        fixture.record_local_event(&kept, FsEventKind::Created, fixture.now_ms);
        fixture.converge(12);
        assert!(fixture.cloud_root.join("kept.txt").is_file());

        let parked = fixture._temp.path().join("parked");
        std::fs::rename(&fixture.watch_root, &parked).expect("swap out");
        std::fs::create_dir_all(&fixture.watch_root).expect("empty replacement");
        // Only the file's own event arrives.
        fixture.record_local_event(&kept, FsEventKind::Removed, fixture.now_ms);
        for _ in 0..12 {
            fixture.tick(1_000);
        }
        assert!(
            fixture.cloud_root.join("kept.txt").is_file(),
            "a file that is gone because the root was swapped was deleted from the cloud"
        );
        assert!(
            fixture
                .runtime
                .state_db()
                .decisions(false)
                .expect("decisions")
                .iter()
                .any(|decision| decision.kind == crate::root_identity::DECISION_KIND),
            "the replaced root is put to the user"
        );
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
    }

    /// The reads and writes of a marker's content on the thread of
    /// the test since the last call.
    fn marker_reads_here() -> usize {
        crate::root_identity::MARKER_CONTENT_IO.with(|count| count.replace(0))
    }

    /// The marker file of `root` written again with the same content and
    /// a later modification time: a file that no worker read.
    fn touch_marker(root: &std::path::Path) {
        let path = root.join(constants::provider::ROOT_MARKER_FILE_NAME);
        let content = std::fs::read(&path).expect("marker");
        std::fs::write(&path, content).expect("rewrite");
        let file = std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open");
        file.set_modified(SystemTime::now() + Duration::from_secs(60))
            .expect("modification time");
    }

    #[test]
    fn the_guards_read_no_marker_on_the_tick_thread() {
        let (mut fixture, calls, _) =
            BidirectionalFixture::new_with_root_calls(vapor_shared::SyncMode::TwoWay);
        fixture.tick(6_000);
        fixture.write_local("gone.txt", b"gone");
        fixture.converge(12);
        assert!(fixture.cloud_root.join("gone.txt").is_file());

        // The marker file changes under the profile: no worker read this
        // one. A lease and a cloud deletion each pass a guard.
        fixture.on_workers(&calls);
        marker_reads_here();
        touch_marker(&fixture.watch_root);
        fixture.remove_local("gone.txt");
        fixture.write_local("added.txt", b"added");
        assert!(fixture.tick_until(1_000, |fixture| {
            !fixture.cloud_root.join("gone.txt").exists()
                && fixture.cloud_root.join("added.txt").is_file()
        }));
        for _ in 0..3 {
            fixture.tick(constants::engine::ROOT_CHECK_INTERVAL_SECONDS * 1_000);
        }
        assert_eq!(
            marker_reads_here(),
            0,
            "a guard or a check read the marker on the tick thread"
        );
        assert!(fixture.runtime.root_holds.any().is_none());
    }

    #[test]
    fn a_marker_that_is_not_the_one_a_worker_read_holds_every_lease_until_a_read_names_why() {
        for removed in [false, true] {
            let mut fixture = BidirectionalFixture::new();
            fixture.tick(6_000);
            fixture.write_local("kept.txt", b"kept");
            fixture.converge(12);
            assert!(fixture.cloud_root.join("kept.txt").is_file());

            // After the last read, the marker is replaced by the one of
            // another folder, or removed.
            let marker = fixture
                .watch_root
                .join(constants::provider::ROOT_MARKER_FILE_NAME);
            if removed {
                std::fs::remove_file(&marker).expect("remove");
            } else {
                vapor_providers::root_marker::write_marker(
                    &fixture.watch_root,
                    "other",
                    SystemTime::now(),
                )
                .expect("another marker");
            }
            fixture.root_check_just_ran();
            fixture.remove_local("kept.txt");
            for _ in 0..8 {
                fixture.tick(1_000);
            }
            assert!(
                fixture.cloud_root.join("kept.txt").is_file(),
                "a file deleted from a root that is not the adopted one was deleted from the cloud (marker removed: {removed})"
            );
            let hold = fixture
                .runtime
                .root_holds
                .of(crate::root_identity::RootSide::Local)
                .expect("the read that the guard asked for holds the profile");
            assert!(!hold.missing);
            assert!(
                fixture
                    .open_root_question(
                        crate::root_identity::DECISION_KIND,
                        crate::root_identity::RootSide::Local
                    )
                    .is_some(),
                "the hold has its question"
            );
        }
    }

    #[test]
    fn an_unchanged_marker_lets_the_lease_and_the_deletion_go_with_no_read() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        fixture.write_local("gone.txt", b"gone");
        fixture.converge(12);
        fixture.root_check_just_ran();
        marker_reads_here();
        fixture.remove_local("gone.txt");
        fixture.write_local("added.txt", b"added");
        for _ in 0..10 {
            fixture.tick(1_000);
        }
        assert!(!fixture.cloud_root.join("gone.txt").exists());
        assert!(fixture.cloud_root.join("added.txt").is_file());
        assert_eq!(marker_reads_here(), 0, "a guard waited for a read");
    }

    #[test]
    fn a_reading_from_before_a_restart_counts_while_the_marker_is_unchanged() {
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        fixture.write_local("first.txt", b"first");
        fixture.converge(12);

        // The daemon starts again. The marker file is the one that a
        // worker read before the stop: the profile starts on it with no
        // read, and its first lease goes.
        marker_reads_here();
        let mut fixture = fixture.restarted_in_the_daemon(|provider| Box::new(provider));
        assert!(!fixture.runtime.first_local_check_pending);
        fixture.root_check_just_ran();
        fixture.write_local("second.txt", b"second");
        for _ in 0..10 {
            fixture.tick(1_000);
        }
        assert!(fixture.cloud_root.join("second.txt").is_file());
        assert_eq!(marker_reads_here(), 0, "the start read the marker");

        // The marker file changed while the daemon was stopped: the
        // profile waits for a worker's look before it syncs anything.
        touch_marker(&fixture.watch_root);
        let mut fixture = fixture.restarted_in_the_daemon(|provider| Box::new(provider));
        assert!(fixture.runtime.first_local_check_pending);
        let snapshot = fixture.runtime.app().snapshot().clone();
        assert_eq!(snapshot.run_state, RunState::Starting);
        fixture.write_local("third.txt", b"third");
        fixture.converge(12);
        assert!(fixture.cloud_root.join("third.txt").is_file());
        assert!(marker_reads_here() > 0, "the first look read the marker");
        assert!(!fixture.runtime.first_local_check_pending);
    }

    #[test]
    fn a_cloud_file_that_a_path_answer_keeps_comes_down_over_the_row_of_the_last_sync() {
        // The file synced. Then this device made it a folder, and the
        // cloud copy was touched: the same bytes with a new time. The
        // answer keeps the cloud side, and the index row of the file
        // stays. With no file here, that row must not read as a removal
        // made on this device.
        use crate::type_mismatch::{OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD};
        for choice in [OPTION_PREFER_CLOUD, OPTION_KEEP_BOTH] {
            let mut fixture = BidirectionalFixture::new();
            fixture.runtime.attach_trash(crate::trash::LocalTrash::new(
                "default",
                fixture._temp.path().join("trash/default"),
                crate::trash::TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            ));
            fixture.tick(6_000);
            let notes = fixture.write_local("notes", b"synced");
            fixture.converge(12);
            let cloud = fixture.cloud_root.join("notes");
            assert_eq!(std::fs::read(&cloud).expect("synced"), b"synced");

            std::fs::remove_file(&notes).expect("the file goes");
            std::fs::create_dir_all(&notes).expect("a folder takes its name");
            std::fs::write(notes.join("inner.txt"), b"inner").expect("a file in it");
            std::fs::File::options()
                .write(true)
                .open(&cloud)
                .expect("open")
                .set_modified(SystemTime::now() + Duration::from_secs(60))
                .expect("touch");
            let asked = fixture
                .runtime
                .state_db_mut()
                .create_decision(
                    crate::type_mismatch::DECISION_KIND,
                    crate::state_db::DecisionScope::Path,
                    Some(&notes),
                    "notes is a folder here and a file in the cloud",
                    &[
                        crate::state_db::DecisionOption {
                            key: OPTION_PREFER_CLOUD.to_string(),
                            label: "Keep the cloud side".to_string(),
                        },
                        crate::state_db::DecisionOption {
                            key: OPTION_KEEP_BOTH.to_string(),
                            label: "Keep both".to_string(),
                        },
                    ],
                    &serde_json::json!({ "local": "directory", "cloud": "file" }),
                    timestamp_ms(fixture.now_ms),
                )
                .expect("question");
            fixture
                .runtime
                .state_db_mut()
                .resolve_decision(asked, choice, timestamp_ms(fixture.now_ms))
                .expect("answer about the path");

            fixture.converge(20);

            assert_eq!(
                std::fs::read(&cloud).ok().as_deref(),
                Some(&b"synced"[..]),
                "{choice}: the cloud side stays in the cloud"
            );
            assert_eq!(
                std::fs::read(&notes).ok().as_deref(),
                Some(&b"synced"[..]),
                "{choice}: the cloud side comes down"
            );
        }
    }

    #[test]
    fn a_cloud_folder_that_a_path_answer_keeps_comes_down_with_its_synced_files() {
        // The folder synced with a file in it. Then this device made the
        // name a file. The answer keeps the cloud side: the rows of the
        // files of the folder must not read as removals made here.
        use crate::type_mismatch::{OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD};
        for choice in [OPTION_PREFER_CLOUD, OPTION_KEEP_BOTH] {
            let mut fixture = BidirectionalFixture::new();
            fixture.runtime.attach_trash(crate::trash::LocalTrash::new(
                "default",
                fixture._temp.path().join("trash/default"),
                crate::trash::TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            ));
            fixture.tick(6_000);
            let notes = fixture.watch_root.join("notes");
            std::fs::create_dir_all(&notes).expect("folder");
            let inner = fixture.write_local("notes/a.txt", b"in the folder");
            fixture.converge(12);
            let cloud = fixture.cloud_root.join("notes/a.txt");
            assert_eq!(std::fs::read(&cloud).expect("synced"), b"in the folder");

            std::fs::remove_dir_all(&notes).expect("the folder goes");
            std::fs::write(&notes, b"a file now").expect("a file takes its name");
            let asked = fixture
                .runtime
                .state_db_mut()
                .create_decision(
                    crate::type_mismatch::DECISION_KIND,
                    crate::state_db::DecisionScope::Path,
                    Some(&notes),
                    "notes is a file here and a folder in the cloud",
                    &[
                        crate::state_db::DecisionOption {
                            key: OPTION_PREFER_CLOUD.to_string(),
                            label: "Keep the cloud side".to_string(),
                        },
                        crate::state_db::DecisionOption {
                            key: OPTION_KEEP_BOTH.to_string(),
                            label: "Keep both".to_string(),
                        },
                    ],
                    &serde_json::json!({ "local": "file", "cloud": "directory" }),
                    timestamp_ms(fixture.now_ms),
                )
                .expect("question");
            fixture
                .runtime
                .state_db_mut()
                .resolve_decision(asked, choice, timestamp_ms(fixture.now_ms))
                .expect("answer about the path");

            fixture.converge(20);

            assert_eq!(
                std::fs::read(&cloud).ok().as_deref(),
                Some(&b"in the folder"[..]),
                "{choice}: the file of the cloud side stays in the cloud"
            );
            assert_eq!(
                std::fs::read(&inner).ok().as_deref(),
                Some(&b"in the folder"[..]),
                "{choice}: the cloud side comes down"
            );
        }
    }

    #[test]
    fn a_late_download_does_not_bring_back_a_file_removed_here_and_the_removal_reaches_the_cloud() {
        // The file synced, and the user removed it here. A change of the
        // feed for the file comes after that, as the echo of an upload
        // that the cloud reports late does, and asks for a download.
        // The watcher reported the removal, or it did not and only a
        // scan can find it.
        for the_watcher_reports_it in [true, false] {
            let case = format!("the watcher reports the removal: {the_watcher_reports_it}");
            let mut fixture = BidirectionalFixture::new();
            fixture.tick(6_000);
            let local = fixture.write_local("notes.txt", b"synced");
            fixture.converge(12);
            let cloud = fixture.cloud_root.join("notes.txt");
            assert_eq!(std::fs::read(&cloud).expect("synced"), b"synced");

            if !the_watcher_reports_it {
                fixture.watched_tree = None;
            }
            std::fs::remove_file(&local).expect("the user removes the file");
            fixture
                .runtime
                .state_db_mut()
                .enqueue_intent(
                    &local,
                    PendingIntentKind::Download,
                    timestamp_ms(fixture.now_ms),
                )
                .expect("the late change of the feed");
            fixture.converge(20);

            assert!(
                !local.exists(),
                "{case}: the late change brought the file back"
            );
            assert!(!cloud.exists(), "{case}: the removal reaches the cloud");
            assert_eq!(
                fixture.runtime.state_db().failed_depth().expect("failed"),
                0,
                "{case}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_path_answer_asks_for_one_look_at_a_local_root_that_cannot_be_read() {
        use crate::type_mismatch::{OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD};
        use std::os::unix::fs::PermissionsExt;
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        fixture.converge(12);
        let root = fixture.watch_root.clone();
        let asked = fixture
            .runtime
            .state_db_mut()
            .create_decision(
                crate::type_mismatch::DECISION_KIND,
                crate::state_db::DecisionScope::Path,
                Some(&root.join("notes")),
                "notes is a folder here and a file in the cloud",
                &[
                    crate::state_db::DecisionOption {
                        key: OPTION_PREFER_CLOUD.to_string(),
                        label: "Keep the cloud side".to_string(),
                    },
                    crate::state_db::DecisionOption {
                        key: OPTION_KEEP_BOTH.to_string(),
                        label: "Keep both".to_string(),
                    },
                ],
                &serde_json::json!({ "local": "directory", "cloud": "file" }),
                timestamp_ms(fixture.now_ms),
            )
            .expect("question");
        fixture.root_check_just_ran();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).expect("lock");
        if std::fs::read_dir(&root).is_ok() {
            // Running as a user that permissions do not stop.
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).ok();
            return;
        }
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(asked, OPTION_KEEP_BOTH, timestamp_ms(fixture.now_ms))
            .expect("answer about the path");

        // A tick that ends with no time of the last check asked for a
        // look at the next one.
        let mut looks_asked = 0;
        for _ in 0..8 {
            fixture.tick(250);
            if fixture.runtime.last_root_check_inst.is_none() {
                looks_asked += 1;
            }
        }
        let waits = fixture
            .runtime
            .state_db()
            .decision(asked)
            .expect("read")
            .is_some_and(|decision| decision.applied_at.is_none());
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).expect("unlock");
        assert_eq!(
            looks_asked, 1,
            "a folder that cannot be read is looked at once, then at the cadence"
        );
        assert!(waits, "the answer did not wait for a root that reads");
    }

    #[cfg(unix)]
    #[test]
    fn an_answer_about_the_local_root_waits_while_its_marker_cannot_be_read() {
        use crate::root_identity::{DECISION_KIND, RootSide};
        use std::os::unix::fs::PermissionsExt;
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        fixture.write_local("kept.txt", b"kept");
        fixture.converge(12);
        // Another folder takes the place of the local root.
        std::fs::remove_dir_all(&fixture.watch_root).expect("remove");
        std::fs::create_dir_all(&fixture.watch_root).expect("another folder");
        let other = vapor_providers::root_marker::write_marker(
            &fixture.watch_root,
            "other",
            SystemTime::now(),
        )
        .expect("its marker")
        .root_id;
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture
                .open_root_question(DECISION_KIND, RootSide::Local)
                .is_some()
        }));
        let question = fixture
            .open_root_question(DECISION_KIND, RootSide::Local)
            .expect("question");
        // The user answers while the daemon is stopped, and the daemon
        // starts with no right to read the marker.
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(question.id, "reattach", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        let marker = fixture
            .watch_root
            .join(constants::provider::ROOT_MARKER_FILE_NAME);
        std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o000)).expect("lock");
        if std::fs::read(&marker).is_ok() {
            // Running as a user that permissions do not stop.
            return;
        }
        let mut fixture = fixture.restarted_in_the_daemon(|provider| Box::new(provider));
        for _ in 0..5 {
            fixture.tick(constants::engine::ROOT_CHECK_INTERVAL_SECONDS * 1_000);
        }
        let waiting = fixture
            .runtime
            .state_db()
            .decision(question.id)
            .expect("read")
            .expect("kept");
        std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o644)).expect("unlock");
        assert!(
            waiting.applied_at.is_none(),
            "the answer was closed before the root could be read"
        );
        assert!(fixture.tick_until(1_000, |fixture| {
            fixture
                .runtime
                .state_db()
                .decision(question.id)
                .expect("read")
                .is_some_and(|decision| decision.applied_at.is_some())
        }));
        assert_eq!(
            crate::root_identity::recorded_identity(fixture.runtime.state_db(), RootSide::Local)
                .expect("read")
                .as_deref(),
            Some(other.as_str()),
            "the answer adopted the folder that the user answered for"
        );
        assert!(
            fixture
                .open_root_question(DECISION_KIND, RootSide::Local)
                .is_none(),
            "the user is asked a second time"
        );
    }

    #[test]
    fn an_answer_given_while_the_daemon_was_stopped_waits_for_the_first_probe() {
        use crate::root_identity::{DECISION_KIND, RootSide};
        let (mut fixture, _calls, _) =
            BidirectionalFixture::new_with_root_calls(vapor_shared::SyncMode::TwoWay);
        fixture.tick(6_000);
        fixture.write_local("kept.txt", b"kept");
        fixture.converge(12);
        // Another folder takes the place of the cloud root.
        std::fs::remove_dir_all(&fixture.cloud_root).expect("remove");
        std::fs::create_dir_all(&fixture.cloud_root).expect("another folder");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture
                .open_root_question(DECISION_KIND, RootSide::Cloud)
                .is_some()
        }));
        let question = fixture
            .open_root_question(DECISION_KIND, RootSide::Cloud)
            .expect("question");
        // The user answers while the daemon is stopped.
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(question.id, "reattach", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        let calls = Arc::new(RootCalls::default());
        let handle = calls.clone();
        let mut fixture = fixture.restarted_in_the_daemon(move |provider| {
            Box::new(SwitchedProvider {
                inner: provider,
                signed_out: Arc::default(),
                downloads_fail: Arc::default(),
                device_full: Arc::default(),
                cloud_full: Arc::default(),
                offline: Arc::default(),
                listings_held: Arc::default(),
                root_calls: handle,
                owed_copies: Arc::default(),
            })
        });
        // The first probe of the cloud root is on its way, and slow.
        calls.hold();
        fixture.on_workers(&calls);
        for _ in 0..5 {
            fixture.tick(1_000);
        }
        let waiting = fixture
            .runtime
            .state_db()
            .decision(question.id)
            .expect("read")
            .expect("kept");
        assert!(
            waiting.applied_at.is_none(),
            "the answer was closed before the root answered"
        );
        calls.release();
        assert!(fixture.tick_until(1_000, |fixture| {
            fixture.runtime.app().snapshot().run_state == RunState::Running
        }));
        let applied = fixture
            .runtime
            .state_db()
            .decision(question.id)
            .expect("read")
            .expect("kept");
        assert!(applied.applied_at.is_some());
        assert_eq!(
            fixture
                .runtime
                .state_db()
                .decisions(true)
                .expect("decisions")
                .iter()
                .filter(|decision| decision.kind == DECISION_KIND)
                .count(),
            1,
            "the question was asked a second time"
        );
        assert!(
            fixture.tick_until(1_000, |fixture| fixture
                .cloud_root
                .join("kept.txt")
                .is_file()),
            "the answer merged"
        );
    }

    #[test]
    fn a_hold_of_one_root_outlives_the_other_root_coming_back() {
        use crate::root_identity::RootSide;
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        fixture.write_local("kept.txt", b"kept");
        fixture.converge(12);
        // Another folder's marker in the local root, then the cloud root
        // goes away.
        vapor_providers::root_marker::write_marker(&fixture.watch_root, "other", SystemTime::now())
            .expect("another marker");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture.runtime.root_holds.of(RootSide::Local).is_some()
        }));
        let parked = fixture._temp.path().join("parked");
        std::fs::rename(&fixture.cloud_root, &parked).expect("unplug");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture.runtime.root_holds.of(RootSide::Cloud).is_some()
        }));
        assert!(fixture.runtime.root_holds.of(RootSide::Local).is_some());

        // The cloud root comes back: its hold lifts, and the hold of the
        // local root stays.
        std::fs::rename(&parked, &fixture.cloud_root).expect("plug in");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture.runtime.root_holds.of(RootSide::Cloud).is_none()
        }));
        for _ in 0..4 {
            fixture.tick(6_000);
        }
        assert!(
            fixture.runtime.root_holds.of(RootSide::Local).is_some(),
            "the cloud root lifted the hold of the local root"
        );
        assert_eq!(fixture.runtime.app().snapshot().run_state, RunState::Error);
    }

    #[test]
    fn a_check_on_its_way_when_the_root_goes_away_does_not_bring_it_back() {
        let (mut fixture, calls, _) =
            BidirectionalFixture::new_with_root_calls(vapor_shared::SyncMode::TwoWay);
        fixture.tick(6_000);
        fixture.on_workers(&calls);
        assert!(fixture.runtime.cloud_root_taken);
        // A check of the root starts and is slow.
        calls.hold();
        fixture.tick(constants::engine::ROOT_CHECK_INTERVAL_SECONDS * 1_000);
        assert!(fixture.runtime.cloud_root_call.is_some());
        // A transfer finds the root gone meanwhile.
        fixture
            .runtime
            .mark_cloud_root_unavailable("a transfer found no root", timestamp_ms(fixture.now_ms));
        let takes = RootCalls::count(&calls.takes);
        calls.release();
        assert!(fixture.tick_until(1_000, |fixture| fixture.runtime.cloud_root_ready));
        assert!(
            RootCalls::count(&calls.takes) > takes,
            "the check that read the root before the news brought it back untaken"
        );
        assert!(fixture.runtime.cloud_root_taken);
    }

    #[test]
    fn a_folder_that_a_failed_try_of_recreate_made_waits_for_the_next_try() {
        use crate::root_identity::{DECISION_KIND, MISSING_DECISION_KIND, RootSide};
        let (mut fixture, calls, _) =
            BidirectionalFixture::new_with_root_calls(vapor_shared::SyncMode::TwoWay);
        fixture.tick(6_000);
        fixture.write_local("kept.txt", b"kept");
        fixture.converge(12);
        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture
                .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
                .is_some()
        }));
        let question = fixture
            .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
            .expect("question");
        // Two tries make the folder and get no answer when they adopt it.
        calls
            .adopt_fails
            .store(2, std::sync::atomic::Ordering::SeqCst);
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(question.id, "recreate", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        assert!(fixture.tick_until(1_000, |fixture| {
            fixture
                .runtime
                .decision_retries
                .get(&question.id)
                .is_some_and(|retry| retry.failures == 2)
        }));
        assert!(fixture.cloud_root.is_dir(), "the tries made the folder");
        // Checks of the root run while the answer waits for its next try.
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture
                .runtime
                .state_db()
                .decision(question.id)
                .expect("read")
                .is_some_and(|decision| decision.applied_at.is_some())
        }));
        assert!(
            fixture
                .runtime
                .state_db()
                .decisions(true)
                .expect("decisions")
                .iter()
                .all(|decision| decision.kind != DECISION_KIND),
            "a check asked about the folder that the answer made"
        );
        fixture.converge(30);
        assert!(fixture.cloud_root.join("kept.txt").is_file());
    }

    #[test]
    fn a_recreate_that_waits_for_a_sign_in_records_its_folder_once() {
        use crate::root_identity::{DECISION_KIND, MISSING_DECISION_KIND, RootSide};
        let (mut fixture, signed_out) = BidirectionalFixture::new_signing_out(false);
        // The age of the record is read on the wall clock.
        let tick = |fixture: &mut BidirectionalFixture, ms: u64| {
            fixture.clock.advance_system(Duration::from_millis(ms));
            fixture.tick(ms);
        };
        tick(&mut fixture, 6_000);
        fixture.write_local("kept.txt", b"kept");
        fixture.converge(12);
        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
        for _ in 0..200 {
            if fixture
                .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
                .is_some()
            {
                break;
            }
            tick(&mut fixture, 6_000);
        }
        let question = fixture
            .open_root_question(MISSING_DECISION_KIND, RootSide::Cloud)
            .expect("question");
        signed_out.store(true, std::sync::atomic::Ordering::SeqCst);
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(question.id, "recreate", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        let record = |fixture: &BidirectionalFixture| {
            fixture
                .runtime
                .state_db()
                .state(constants::state::CLOUD_ROOT_PENDING_KEY)
                .expect("read")
                .map(|entry| entry.updated_at)
        };
        for _ in 0..10 {
            if record(&fixture).is_some() {
                break;
            }
            tick(&mut fixture, 1_000);
        }
        let written = record(&fixture);
        assert!(
            written.is_some(),
            "the answer records that it makes the folder"
        );
        for _ in 0..20 {
            tick(&mut fixture, 1_000);
        }
        assert!(fixture.runtime.sign_in_hold);
        assert_eq!(record(&fixture), written, "the record was written again");

        // Long after, the user signs in to an account that has another
        // folder at that path. The answer takes no folder that it did
        // not make: the profile asks about it.
        for _ in 0..8 {
            tick(&mut fixture, 60_000);
        }
        std::fs::create_dir_all(&fixture.cloud_root).expect("another account's folder");
        std::fs::write(fixture.cloud_root.join("theirs.txt"), b"theirs").expect("their file");
        signed_out.store(false, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..20 {
            if fixture
                .open_root_question(DECISION_KIND, RootSide::Cloud)
                .is_some()
            {
                break;
            }
            tick(&mut fixture, 6_000);
        }
        assert!(
            fixture
                .open_root_question(DECISION_KIND, RootSide::Cloud)
                .is_some(),
            "the folder of another account was taken as the answer's"
        );
        assert!(!fixture.watch_root.join("theirs.txt").exists());
    }

    #[test]
    fn a_question_about_another_path_of_the_root_is_withdrawn() {
        use crate::root_identity::{DECISION_KIND, RootSide};
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        // A question about the folder that the profile had at another
        // path, left open.
        let elsewhere = fixture._temp.path().join("elsewhere");
        let stale = fixture
            .runtime
            .state_db_mut()
            .create_decision(
                DECISION_KIND,
                crate::state_db::DecisionScope::Profile,
                Some(&elsewhere),
                "an old question",
                &[],
                &serde_json::json!({ "side": "local", "root": elsewhere.display().to_string() }),
                timestamp_ms(fixture.now_ms),
            )
            .expect("stale question");
        vapor_providers::root_marker::write_marker(&fixture.watch_root, "other", SystemTime::now())
            .expect("another marker");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture.runtime.root_holds.of(RootSide::Local).is_some()
        }));
        let open: Vec<_> = fixture
            .runtime
            .state_db()
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .filter(|decision| decision.kind == DECISION_KIND)
            .collect();
        assert_eq!(open.len(), 1, "{open:?}");
        assert_ne!(
            open[0].id, stale,
            "the question about the old path stays open"
        );
    }

    #[test]
    fn a_recreate_for_a_local_root_that_came_back_keeps_its_index() {
        use crate::root_identity::{MISSING_DECISION_KIND, RootSide};
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        fixture.write_local("kept.txt", b"kept");
        fixture.converge(12);
        let rows = fixture.runtime.state_db().sync_index_count().expect("rows");
        assert!(rows > 0);
        let parked = fixture._temp.path().join("parked");
        std::fs::rename(&fixture.watch_root, &parked).expect("unplug");
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture
                .open_root_question(MISSING_DECISION_KIND, RootSide::Local)
                .is_some()
        }));
        let question = fixture
            .open_root_question(MISSING_DECISION_KIND, RootSide::Local)
            .expect("question");
        fixture
            .runtime
            .state_db_mut()
            .resolve_decision(question.id, "recreate", timestamp_ms(fixture.now_ms))
            .expect("resolve");
        // The folder comes back before the answer is carried out, and
        // before a check sees it.
        std::fs::rename(&parked, &fixture.watch_root).expect("plug in");
        fixture.root_check_just_ran();
        fixture.tick(1_000);
        let closed = fixture
            .runtime
            .state_db()
            .decision(question.id)
            .expect("read")
            .expect("kept");
        assert!(closed.applied_at.is_some());
        assert_eq!(
            fixture.runtime.state_db().sync_index_count().expect("rows"),
            rows,
            "the answer dropped the index of the adopted folder"
        );
        assert!(fixture.runtime.root_holds.any().is_none());
    }

    #[test]
    fn a_probe_that_reads_the_root_ends_the_sign_in_hold() {
        use crate::root_identity::RootSide;
        let (mut fixture, signed_out) = BidirectionalFixture::new_signing_out(false);
        fixture.tick(6_000);
        signed_out.store(true, std::sync::atomic::Ordering::SeqCst);
        fixture
            .runtime
            .mark_sign_in_required("signed out", timestamp_ms(fixture.now_ms));
        std::fs::remove_dir_all(&fixture.cloud_root).expect("delete");
        signed_out.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(fixture.tick_until(6_000, |fixture| {
            fixture.runtime.root_holds.of(RootSide::Cloud).is_some()
        }));
        assert!(!fixture.runtime.sign_in_hold, "the sign-in got through");
        let reason = fixture.runtime.app().snapshot().reason.clone();
        assert!(reason.contains("missing"), "{reason}");
    }

    #[test]
    fn a_repeated_create_event_for_a_synced_file_never_rewrites_the_cloud_copy() {
        // FSEvents can report a directory's creation after the file
        // events inside it; the runtime then reports the directory's
        // children again. A file that is already synced and unchanged
        // must not be uploaded a second time: a rewrite races any
        // cloud-side change of the same moment, and the changes feed
        // reads the rewrite's own events as echoes.
        let mut fixture = BidirectionalFixture::new();
        fixture.tick(6_000);
        let local = fixture.watch_root.join("docs/keep.txt");
        std::fs::create_dir_all(local.parent().unwrap()).expect("dir");
        std::fs::write(&local, b"worth keeping").expect("seed");
        fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
        fixture.converge(20);
        let cloud = fixture.cloud_root.join("docs/keep.txt");
        let before = std::fs::metadata(&cloud).expect("cloud copy");

        // The directory is reported again, and with it the file.
        let docs = fixture.watch_root.join("docs");
        fixture.record_local_event(&docs, FsEventKind::Created, fixture.now_ms);
        let mut completed = 0;
        for _ in 0..8 {
            completed += fixture.tick(6_000).completed_intents;
        }
        assert!(completed >= 1, "the repeated event is worked, as a no-op");
        let after = std::fs::metadata(&cloud).expect("cloud copy");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(after.ino(), before.ino(), "the cloud copy was rewritten");
        }
        assert_eq!(
            after.modified().expect("mtime"),
            before.modified().expect("mtime"),
            "the cloud copy was rewritten"
        );
    }

    #[test]
    fn a_repeated_create_event_for_a_file_the_cloud_just_deleted_applies_the_deletion() {
        // The same late directory report, but the cloud copy was
        // deleted a moment earlier and the feed has not said so yet.
        // The local copy is exactly what was last synced, so this is
        // the cloud's deletion to apply here, not a modification to
        // re-upload; a re-upload would undo the deletion and the feed
        // would read its own events as echoes.
        let mut fixture = BidirectionalFixture::new();
        let trash_root = fixture._temp.path().join("trash/default");
        fixture.runtime.attach_trash(crate::trash::LocalTrash::new(
            "default",
            trash_root,
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        ));
        fixture.tick(6_000);
        let local = fixture.watch_root.join("docs/keep.txt");
        std::fs::create_dir_all(local.parent().unwrap()).expect("dir");
        std::fs::write(&local, b"worth keeping").expect("seed");
        fixture.record_local_event(&local, FsEventKind::Created, fixture.now_ms);
        fixture.converge(20);
        let cloud = fixture.cloud_root.join("docs/keep.txt");
        assert!(cloud.is_file());

        std::fs::remove_file(&cloud).expect("cloud delete");
        let docs = fixture.watch_root.join("docs");
        fixture.record_local_event(&docs, FsEventKind::Created, fixture.now_ms);
        for _ in 0..12 {
            fixture.tick(6_000);
        }
        assert!(!cloud.exists(), "the deletion is not undone by a re-upload");
        assert!(!local.exists(), "the deletion applies here");
        assert_eq!(
            fixture.runtime.trash().expect("trash").list().len(),
            1,
            "the removed copy is in the trash"
        );
    }

    #[test]
    fn cloud_root_recovery_does_not_override_an_active_pause() {
        let mut fixture = BidirectionalFixture::new();
        // Boot state: cloud root was unavailable and the user's pause
        // is active.
        fixture.runtime.cloud_root_ready = false;
        fixture
            .runtime
            .app
            .set_run_state(RunState::Paused, "user paused via vapor pause");

        // The cloud root becomes reachable and the retry recovers it.
        fixture.tick(70_000);

        assert!(
            fixture.runtime.cloud_root_ready,
            "the retry must recover the cloud root"
        );
        // The key guarantee: recovery does not flip Paused -> Running.
        // (The human-facing `reason` string is shared with throttle-state
        // updates and is refreshed every tick, so it is not asserted here.)
        assert_eq!(
            fixture.runtime.app.snapshot().run_state,
            RunState::Paused,
            "recovery must not silently clear an active pause"
        );
    }

    #[test]
    fn resume_while_cloud_root_unavailable_reports_error_not_running() {
        let mut fixture = BidirectionalFixture::new();
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());
        // Cloud root unavailable → build's Error state, then a user pause.
        fixture.runtime.cloud_root_ready = false;
        fixture.runtime.app.set_run_state(
            RunState::Error,
            "cloud root /nope is unavailable; sync work is blocked until it can be ensured",
        );

        // Resume while still unavailable: applied in isolation (retry would
        // otherwise recover the fixture's real cloud dir) it must re-derive
        // Error, not report Running.
        control.request_resume();
        fixture
            .runtime
            .apply_pending_control_requests(timestamp_ms(1_000))
            .expect("apply control");

        assert_eq!(
            fixture.runtime.app.snapshot().run_state,
            RunState::Error,
            "resume must not report Running while the cloud root is unavailable"
        );
        assert!(
            fixture.runtime.app.snapshot().reason.contains("cloud root"),
            "the real blocker must remain visible in the reason"
        );
    }

    #[test]
    fn reconcile_request_boosts_remote_poll_cadence_and_lands_on_timeline() {
        let mut fixture = BidirectionalFixture::new();
        let timeline = crate::timeline::TimelineBuffer::new(256);
        fixture.runtime.attach_timeline(timeline.clone());
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        fixture.runtime.attach_control(control.clone());

        let first = fixture.tick(6_000); // baseline poll
        assert!(first.remote_poll.polled);
        // A quarter of a second later: the watched feed is read each
        // second, so it is not due.
        let quiet = fixture.tick(250);
        assert!(!quiet.remote_poll.polled);

        control.request_reconcile();
        let boosted = fixture.tick(250);
        assert!(
            boosted.remote_poll.polled,
            "the reconcile boost must clear the remote poll cadence"
        );
        assert!(
            timeline
                .snapshot(None)
                .iter()
                .any(|entry| entry.kind == constants::timeline::KIND_RECONCILE),
            "a reconcile request must land on the activity timeline"
        );
    }
}
