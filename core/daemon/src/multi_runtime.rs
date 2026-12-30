//! Multi-profile daemon composition.
//!
//! One daemon process serves every enabled profile:
//!
//! - **Per-profile isolation**: each profile owns its `DaemonRuntime`
//!   (debounce, scheduler, executor, echo caches) and its own durable
//!   state DB (`state/profiles/<id>/vapor.sqlite`; the one of the
//!   first profile, `main`, sits in `state/` itself).
//! - **Deduplicated watches**: one fs watcher per distinct
//!   canonical local root; the raw callback fans events out into each
//!   matching profile's bounded ingest recorder, tagged implicitly by
//!   the recorder it lands in.
//! - **Shared workgate** (`data-flow.md §Multi-profile watch
//!   coordination`): every profile's `DaemonApp` gates work against one
//!   daemon-level `ThrottleWorkgate`, so per-profile queues cannot
//!   multiply the daemon's device impact.
//! - **Blast-radius containment**: each profile ticks under a
//!   panic catcher and its own consecutive-error budget; a failed
//!   profile suspends only its own queue and is composed again with
//!   a backoff. Release builds unwind on panic, so the catcher holds
//!   there too.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use vapor_shared::device_id::DeviceId;
use vapor_shared::{RunState, ThrottleState, constants, waits};

use crate::DaemonApp;
use crate::clock::SharedClock;
use crate::fs_events::{
    FsEventErrorRecord, FsEventRecord, FsEventRecording, FsEventsWatcher, FsEventsWatcherError,
    SharedEventPathFilter, normalize_watch_root,
};
use crate::ipc_service::{DaemonStatusSnapshot, StatusPublisher};
use crate::kept_pause::{KeptPause, Paused};
use crate::logging;
use crate::metrics::MetricsSampler;
use crate::path_filter::EventPathFilterOptions;
use crate::profiles::ResolvedProfile;
use crate::runtime::{DaemonRuntime, DaemonRuntimeError, TickWaker, is_shutdown_requested};
use crate::runtime_control::{ControlRequest, RuntimeControl};
use crate::state_db::DurableStateDb;
use crate::statistics::{DaemonStatistics, Statistics};
use crate::sync_directories::SyncScope;
use crate::throttle::ThrottleCaps;
use crate::workgate::ThrottleWorkgate;

/// Consecutive tick failures tolerated per profile before that profile
/// (and only that profile) is suspended.
const MAX_CONSECUTIVE_PROFILE_TICK_ERRORS: u32 = 5;

/// Fan-out recorder handed to each deduplicated watcher: every callback
/// is forwarded to the profiles whose canonical root contains the event
/// path, then the shared tick waker fires.
struct FanOutRecorder {
    targets: Vec<(PathBuf, Arc<crate::event_intents::BoundedFsEventRecorder>)>,
    waker: Arc<TickWaker>,
}

impl FsEventRecording for FanOutRecorder {
    fn record_event(&self, event: FsEventRecord) {
        for (root, recorder) in &self.targets {
            if event.path.starts_with(root) {
                recorder.record_event(event.clone());
            }
        }
        self.waker.notify();
    }

    fn record_error(&self, error: FsEventErrorRecord) {
        for (_, recorder) in &self.targets {
            recorder.record_error(error.clone());
        }
        self.waker.notify();
    }
}

struct ProfileSlot {
    profile: ResolvedProfile,
    runtime: DaemonRuntime,
    /// The numbers of the sync that goes on.
    round: crate::sync_round::SyncRound,
    control: Arc<RuntimeControl>,
    consecutive_tick_errors: u32,
    /// `Some(reason)` once the profile is suspended (panic or repeated
    /// tick errors). A suspended profile stops ticking; the others and
    /// the watcher keep running.
    failed: Option<String>,
    /// The suspension happened while composing the daemon (invalid
    /// provider, overlapping roots, unopenable DB, watcher that could not
    /// start): a configuration problem the user has to fix, not a
    /// runtime failure worth restarting for.
    failed_at_composition: bool,
    /// The local root this profile waits for. The slot is a placeholder
    /// composed again when the folder returns or is re-created.
    missing_root: Option<PathBuf>,
    /// The profile whose mirror copied from the local folder of this one
    /// when it was composed ([`neighbour_mirror`]).
    neighbour: Option<String>,
    /// What keeps the profile from [`Self::missing_root`].
    root_wait: RootWait,
    /// The worker that makes the folder of a first contact. The system
    /// can hold it for as long as a dialog asks the user for access to a
    /// disk.
    root_maker: Option<crate::provider_jobs::ProviderCall<Result<(), String>>>,
    /// Set when the runtime suspended the profile: when to compose it
    /// again, and how many times that was tried.
    runtime_retry: Option<RuntimeRetry>,
    /// Set on a profile that was composed again after a suspension,
    /// until it ran without a failure for the wait it had reached. A
    /// profile that composes and then fails the same way would
    /// otherwise start from the shortest wait every time, and each
    /// attempt opens a database and builds a filter on the tick thread.
    relapse: Option<Relapse>,
    /// Set while the profile is held because its cloud folder and the
    /// cloud folder of another profile on the same local folder are one
    /// folder, or one is inside the other. The next change of the
    /// profile set composes it again, and so does a look at its cloud
    /// folder that finds the two apart.
    neighbour_hold: Option<NeighbourHold>,
    /// The thread that ends the workers of a runtime that the profile
    /// suspended: it waits for them and stores what they reported. No
    /// new runtime of the profile starts before it ended.
    workers_end: Option<std::thread::JoinHandle<()>>,
    /// The retry of the suspension is due, and waits for
    /// [`Self::workers_end`].
    waits_for_its_workers: bool,
}

impl ProfileSlot {
    /// The numbers of the sync, for a status that has the rest of the row. A
    /// database that cannot be read gives none, and its fault shows at the
    /// next write.
    fn look_at_the_round(
        &mut self,
        status: &vapor_ipc::ProfileStatus,
        now: Instant,
        at: SystemTime,
    ) -> Option<vapor_ipc::SyncRoundStatus> {
        let work = match self.failed {
            None => self.runtime.sync_work(status, at).ok(),
            Some(_) => None,
        };
        let Some(work) = work else {
            // A round that nobody looks at would never end.
            self.round = Default::default();
            return None;
        };
        let reason = || self.runtime.why_nothing_moves(at);
        let numbers = self.round.look(&work, reason, now, at);
        if !self.round.goes_on()
            && let Err(error) = self.runtime.sync_rests()
        {
            logging::debug(
                "Could not store the end of the first sync; the next look tries again",
                &[
                    ("profile_id", self.profile.id.clone()),
                    ("error", error.to_string()),
                ],
            );
        }
        numbers
    }

    /// A long sync of the profile gets further now. What holds the whole
    /// profile ends that at once.
    fn wants_the_device_awake(&self, now: Instant) -> bool {
        self.failed.is_none()
            && self.round.is_worth_staying_awake(now)
            && self.runtime.work_can_go_on()
    }

    /// The first sync of the profile gets further, nothing holds it, and the
    /// user did not ask for the usual pace.
    fn first_sync_runs_at_full_speed(&self, now: Instant) -> bool {
        self.failed.is_none()
            && self.round.is_a_first_sync_that_advances(now)
            && self.runtime.work_can_go_on()
            && self.runtime.first_sync_takes_full_speed()
    }

    /// The user signed the profile out, or in again. The looks of a held
    /// profile use a provider of their own, with the sign-in in memory.
    fn note_sign_in_change(&mut self, now: Instant) {
        self.control.note_sign_in_change();
        if let Some(hold) = self.neighbour_hold.as_mut() {
            if let Some(provider) = hold.provider.get() {
                provider.sign_in_changed();
            }
            hold.next_look = now;
        }
    }
}

/// The looks at the cloud folder of a profile that is held for the
/// cloud folder of a neighbour.
struct NeighbourHold {
    next_look: Instant,
    /// The provider of the looks, from the first one on: a new one
    /// would sign in again at each look. The worker of the first look
    /// makes it.
    provider: Arc<std::sync::OnceLock<Arc<dyn vapor_providers::Provider>>>,
    /// The ids of the folders on the way to the cloud root, the root last.
    look: Option<crate::provider_jobs::ProviderCall<Result<Vec<String>, String>>>,
}

#[derive(Clone, Copy, Debug)]
struct RuntimeRetry {
    attempts: usize,
    at: Instant,
}

#[derive(Clone, Copy, Debug)]
struct Relapse {
    /// The attempts the next suspension starts from.
    attempts: usize,
    /// From here on the profile counts as healthy again.
    forgiven_at: Instant,
}

/// Why the runtime of a profile ends while the daemon runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Retirement {
    /// The configuration no longer names the profile, or names it
    /// disabled.
    Left,
    /// The configuration gives the profile other folders, another
    /// provider, or another mode. It is composed again from them.
    Changed,
    /// The profile is held for the cloud folder of a neighbour. A
    /// stand-in keeps its place.
    Held,
    /// The path of its local folder leads to another folder now, or to
    /// its folder under another spelling. It is composed again on that
    /// path.
    Moved,
}

/// Whether `wanted` is the profile that `running` was composed from. A
/// name decides nothing of a runtime.
fn same_definition(running: &ResolvedProfile, wanted: &ResolvedProfile) -> bool {
    running.provider_kind == wanted.provider_kind
        && running.scope == wanted.scope
        && running.invalid == wanted.invalid
}

/// Whether a profile has to wait for the end of the runtime of
/// `ending`: the two have one id, which is one state database, or a
/// folder of one is a folder of the other or inside it. A call in
/// flight of the runtime that ends can still write there. Two cloud
/// paths of one provider count as one place also when they are in two
/// accounts: the wait is short, and a wrong guess the other way is not.
fn shares_a_place(ending: &ResolvedProfile, wanted: &ResolvedProfile) -> bool {
    use crate::sync_directories::{
        filesystem_cloud_roots_overlap, local_roots_are_one, local_roots_nest,
    };
    if ending.id == wanted.id {
        return true;
    }
    if let (Some(one), Some(other)) = (&ending.scope.local_root, &wanted.scope.local_root)
        && (local_roots_are_one(one, other) || local_roots_nest(one, other).is_some())
    {
        return true;
    }
    let provider = ending.provider_kind.trim();
    if provider != wanted.provider_kind.trim() {
        return false;
    }
    let (one, other) = (&ending.scope.cloud_root, &wanted.scope.cloud_root);
    if provider == constants::provider::FILESYSTEM {
        return filesystem_cloud_roots_overlap(one, other).is_some();
    }
    let inside = |outer: &str, inner: &str| {
        let outer = outer.trim_end_matches('/');
        inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    inside(one, other) || inside(other, one)
}

/// The wait before the next attempt to compose a suspended profile.
fn suspended_profile_retry_delay(attempts: usize) -> Duration {
    let waits = constants::engine::SUSPENDED_PROFILE_RETRY_SECONDS;
    Duration::from_secs(waits[attempts.min(waits.len() - 1)])
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AllSuspended {
    /// Every profile was suspended while composing the daemon.
    AtComposition,
    /// At least one profile was suspended by a runtime failure.
    AtRuntime,
    /// Every profile is parked on a local root that is not
    /// there; each is composed again when its folder returns.
    WaitingForRoots,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MultiTickReport {
    pub ticked_profiles: usize,
    pub failed_profiles: usize,
    pub any_pending_work: bool,
}

pub struct MultiProfileRuntime {
    slots: Vec<ProfileSlot>,
    _watchers: Vec<FsEventsWatcher>,
    tick_waker: Arc<TickWaker>,
    external_control: Option<Arc<RuntimeControl>>,
    status_publisher: Option<Arc<dyn StatusPublisher>>,
    /// Tells an app that a published status shows something new.
    change_messages: Option<crate::change_messages::ChangeMessages>,
    timeline: Arc<crate::timeline::TimelineBuffer>,
    /// What the daemon counts about its own work, once it is asked to.
    statistics: Option<DaemonStatistics>,
    clock: SharedClock,
    tick_interval: Duration,
    idle_tick_interval: Duration,
    /// Per-slot state fingerprints at the last status publish; a
    /// mismatch marks the published snapshot stale.
    last_published_slot_states: Vec<SlotStateFingerprint>,
    last_status_publish_inst: Option<Instant>,
    /// When the trash of the profiles that do not run was last purged,
    /// and the purge in flight.
    last_other_trash_purge_inst: Option<Instant>,
    other_trash_purge: Option<crate::provider_jobs::ProviderCall<(usize, usize)>>,
    /// The profiles whose state database and cloud folder that purge
    /// reads.
    other_trash_purge_of: Vec<String>,
    /// Whether the previous tick reported pending work: publishes one
    /// trailing snapshot after work quiets so final counts land.
    last_any_pending_work: bool,
    /// Daemon-wide resource budget shared by every profile runtime; kept
    /// here so a live configuration change can replace it.
    shared_budget: Arc<Mutex<crate::resource_budget::ResourceBudget>>,
    /// Watches `vapor.json` once the daemon asks for live reload.
    config_reloader: Option<crate::config_reload::ConfigReloader>,
    /// Restart-required keys that changed since start, for status.
    restart_required: Vec<&'static str>,
    /// Bumped on every applied configuration change so the next status
    /// publish is not skipped as "nothing observable changed".
    config_generation: u64,
    last_published_config_generation: u64,
    /// The last entry of the timeline at the last status publish. An entry
    /// can say what no fingerprint has, such as an answer that was applied.
    last_published_entry: u64,
    /// What profiles are composed from, for composing a parked profile
    /// again once its local root is back.
    composer: SlotComposer,
    watchers_enabled: bool,
    last_missing_root_check_inst: Option<Instant>,
    /// Workers that make the local root of a parked profile for its
    /// `recreate` answer. Every read and write of the marker runs there.
    parked_recreates: Vec<ParkedRecreate>,
    /// Provider I/O runs on worker threads; a profile composed later
    /// gets the same.
    transfer_workers: bool,
    /// What the user paused and did not resume yet. A profile that is
    /// composed again while its name is here starts paused.
    paused: Paused,
    kept_pause: KeptPause,
    /// What stops `vapor.json` from giving the profiles it means to,
    /// for the status of a daemon with no profile.
    config_problems: Vec<String>,
    /// The runtimes of profiles that left the configuration while the
    /// daemon ran, each ending on a thread of its own: the end of a
    /// runtime waits for its provider calls in flight, and the tick
    /// thread must not wait with it.
    retiring: Vec<(ResolvedProfile, std::thread::JoinHandle<()>)>,
    /// Profiles that the configuration names while a runtime that
    /// shares a place with them still ends. Two runtimes on one state
    /// database would both lease its queue, and two on one folder would
    /// both write into it, so each is composed when every such end is
    /// over. A runtime on other folders holds nobody up. A profile whose
    /// id is the one of an open removal waits for that too.
    awaiting_retirement: Vec<ResolvedProfile>,
    /// The removals that `vapor profiles remove` ordered and that are not
    /// over, by profile id. No profile with one of these ids is composed.
    removals: BTreeMap<String, OpenRemoval>,
    last_removal_look_inst: Option<Instant>,
    /// Where a removal finds the sign-in that it deletes.
    open_secrets: Arc<crate::profile_removal::OpenSecrets>,
    /// The ids of the profiles in the order of the configuration, which
    /// is the order status lists them in.
    profile_order: Vec<String>,
    /// The profiles that the configuration names and has disabled. With
    /// no profile left to run, status says how to start one.
    disabled_profiles: Vec<String>,
    /// The local folders of every profile that the configuration names,
    /// enabled or not: the trash of a profile that does not run can be
    /// on the volume of its folder.
    local_roots: Vec<PathBuf>,
    /// The id and the cloud folder of every profile on a disk that the
    /// configuration names, enabled or not: the purge reaches the trash
    /// of the cloud folder of one that has no runtime. A `pull-only`
    /// profile is not in it, because it deletes nothing in the cloud.
    cloud_folders: Vec<(String, PathBuf)>,
    /// The `userActivity` setting that the idle sources of this host
    /// read; a live change of the key sets it.
    user_activity: Arc<vapor_platform::SharedUserActivity>,
    /// Keeps the device awake while files move, once the daemon asks for
    /// it.
    awake_for_files: Option<crate::awake_for_files::AwakeForFiles>,
}

/// The removal of a profile that this daemon took up. Its order is
/// committed.
struct OpenRemoval {
    order: crate::profile_removal::RemovalOrder,
    work: Option<crate::provider_jobs::ProviderCall<Result<(), crate::profile_removal::FailedTry>>>,
    /// Set when a try failed: the stamp that the order had then. The
    /// next try comes when the command writes the order again, and at
    /// the next start of the daemon.
    failed_at: Option<crate::config_reload::FileStamp>,
}

impl OpenRemoval {
    fn new(order: crate::profile_removal::RemovalOrder) -> Self {
        Self {
            order,
            work: None,
            failed_at: None,
        }
    }
}

/// The cheap observable state of one profile: enough to detect that a
/// published status snapshot went stale without re-running its SQL.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SlotStateFingerprint {
    run_state: RunState,
    throttle_state: ThrottleState,
    suspended: bool,
    reason: String,
    decision_changes: u64,
    sign_in_required: bool,
    reconcile: crate::runtime::ReconcileStatus,
    /// What the throttle reason says, without its figures: its cause,
    /// and whether the dwell holds the state. A figure that moves (the
    /// CPU load from 69% to 71%) waits for the next publish; a reason
    /// that stops being true does not.
    throttle_cause: Option<(crate::throttle::ThrottleCause, bool)>,
    writer_wait: vapor_ipc::WriterWait,
}

fn slot_state_fingerprint(slot: &ProfileSlot, now: SystemTime) -> SlotStateFingerprint {
    let app_snapshot = slot.runtime.app().snapshot();
    SlotStateFingerprint {
        throttle_cause: slot
            .runtime
            .app()
            .throttle_decision()
            .map(|decision| (decision.cause, decision.held)),
        writer_wait: slot.runtime.writer_wait(now),
        run_state: slot_effective_run_state(slot),
        throttle_state: app_snapshot.throttle_state,
        suspended: slot.failed.is_some(),
        reason: suspension_reason(slot).unwrap_or_else(|| app_snapshot.reason.clone()),
        decision_changes: slot.runtime.decision_changes(),
        sign_in_required: slot.runtime.sign_in_required(),
        reconcile: slot.runtime.reconcile_status(),
    }
}

impl MultiProfileRuntime {
    /// Composes the full multi-profile daemon: shared workgate, one
    /// runtime per enabled profile (each on its own durable DB), and
    /// deduplicated watchers with per-profile fan-out.
    pub fn start(
        profiles: Vec<ResolvedProfile>,
        filter_options: EventPathFilterOptions,
        metrics_sampler: Arc<dyn MetricsSampler>,
        clock: SharedClock,
        device: DeviceId<'_>,
        start_watchers: bool,
        budget_config: crate::resource_budget::EffectiveBudgetConfig,
    ) -> Result<Self, DaemonRuntimeError> {
        Self::start_with_state_root(
            profiles,
            filter_options,
            metrics_sampler,
            clock,
            device,
            start_watchers,
            None,
            budget_config,
        )
    }

    /// The shared daemon activity timeline. Every profile
    /// runtime appends to it; the IPC service reads it.
    pub fn timeline(&self) -> Arc<crate::timeline::TimelineBuffer> {
        self.timeline.clone()
    }

    /// Moves every profile's provider I/O onto worker threads (see
    /// [`DaemonRuntime::enable_transfer_workers`]). The daemon
    /// bootstrap calls this once after composition; tests keep the
    /// deterministic inline mode by not calling it.
    pub fn enable_transfer_workers(&mut self) {
        self.transfer_workers = true;
        let waker = self.tick_waker.clone();
        for slot in &mut self.slots {
            slot.runtime.enable_transfer_workers(Some(waker.clone()));
        }
    }

    /// Counts the work of every profile from now on, and keeps the counts in
    /// a file of the state directory. The daemon bootstrap calls this once,
    /// after [`Self::enable_transfer_workers`]; a test that does not call it
    /// writes no such file.
    pub fn collect_statistics(&mut self) {
        let shared = Statistics::new(&self.composer.state_directory(), self.transfer_workers);
        shared.begin(self.clock.now_system());
        for slot in &mut self.slots {
            slot.runtime.attach_statistics(shared.clone());
        }
        self.composer.statistics = Some(shared.clone());
        self.statistics = Some(DaemonStatistics::new(shared));
    }

    pub fn statistics(&self) -> Option<Arc<Statistics>> {
        self.composer.statistics.clone()
    }

    /// The end after the last tick. It writes what is counted and not
    /// written yet, and notes that this run ended in order. Then it ends one
    /// part after another, each under its name, so that the log can say
    /// which one takes too long.
    pub fn end(mut self) {
        if let Some(statistics) = &self.composer.statistics {
            let _waits = waits::begin("the last write of the statistics");
            statistics.end(self.clock.now_system());
        }
        for slot in self.slots.drain(..) {
            let _waits = waits::begin("the end of a profile");
            slot.runtime.end();
        }
        let _waits = waits::begin("the end of what the profiles share");
        drop(self);
    }

    fn count_the_tick(&mut self, now: SystemTime) {
        let Some(statistics) = &mut self.statistics else {
            return;
        };
        let mut running = self
            .slots
            .iter()
            .filter(|slot| slot.failed.is_none())
            .map(|slot| &slot.runtime);
        let slowed_by = running.clone().find_map(DaemonRuntime::work_slowed_by);
        let paused = running.clone().next().is_some()
            && running.clone().all(DaemonRuntime::counts_as_paused);
        statistics.look(
            slowed_by,
            paused,
            || running.next()?.usage_sample(),
            now,
            self.clock.now(),
        );
    }

    /// What stops the configuration from giving its profiles; shown in
    /// status when the daemon has none.
    pub fn set_config_problems(&mut self, problems: Vec<String>) {
        self.config_problems = problems;
    }

    /// How a call of the daemon itself to a provider runs: on a thread
    /// in the daemon, inline in a test.
    fn provider_call_mode(&self) -> crate::provider_jobs::ProviderCallMode {
        if self.transfer_workers {
            crate::provider_jobs::ProviderCallMode::Threaded {
                waker: Some(self.tick_waker.clone()),
            }
        } else {
            crate::provider_jobs::ProviderCallMode::Inline
        }
    }

    /// Gives a profile composed while the daemon runs what the ones
    /// composed at start got from the bootstrap.
    fn finish_late_slot(&self, slot: &mut ProfileSlot) {
        if self.transfer_workers && slot.failed.is_none() {
            slot.runtime
                .enable_transfer_workers(Some(self.tick_waker.clone()));
        }
        // `vapor pause` with no profile is for the whole daemon. A
        // profile that joins while it holds starts paused, like the
        // ones that were there, and so does one the user paused by
        // name and that is composed again.
        if self.paused.all || self.paused.profiles.contains(&slot.profile.id) {
            slot.control.request_pause();
        }
    }

    /// Fixes the link capacity for every profile instead of measuring
    /// it. The daemon uses it to honour `VAPOR_THROTTLE_INPUTS=static`.
    pub fn pin_link_capacity_kbps(&mut self, kbps: u32) {
        self.composer.shared_bandwidth.pin_capacity_kbps(kbps);
    }

    /// Replaces the idle source every profile runtime consults for idle
    /// boost. The daemon uses it to honour `VAPOR_THROTTLE_INPUTS=static`.
    pub fn set_idle_notifier(&mut self, notifier: Arc<dyn vapor_platform::IdleNotifier>) {
        self.composer.idle_notifier = notifier.clone();
        for slot in &mut self.slots {
            slot.runtime.set_idle_notifier(notifier.clone());
        }
    }

    /// Gives every profile runtime, and every profile composed later,
    /// `idle`, the idle source that reads `user_activity`, and keeps the
    /// setting for a live change of `userActivity`.
    pub fn share_user_activity(
        &mut self,
        user_activity: Arc<vapor_platform::SharedUserActivity>,
        idle: Arc<dyn vapor_platform::IdleNotifier>,
    ) {
        self.set_idle_notifier(idle);
        self.user_activity = user_activity;
    }

    /// From now on the device stays awake while files move, when `is_on`
    /// (the `keepAwake` setting) says so.
    pub fn keep_awake_for_files(
        &mut self,
        keep_awake: Arc<dyn vapor_platform::KeepAwake>,
        is_on: bool,
    ) {
        self.awake_for_files = Some(crate::awake_for_files::AwakeForFiles::new(
            keep_awake, is_on,
        ));
    }

    /// The budget is one for every profile, so the first sync of one gives
    /// its speed to all of them.
    fn set_the_speed_of_a_first_sync(&mut self) {
        let now = self.clock.now();
        let runs = (self.slots.iter()).any(|slot| slot.first_sync_runs_at_full_speed(now));
        self.shared_budget
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_first_sync_runs(runs);
    }

    /// Applies the `trash` config group to every profile's trash.
    pub fn configure_trash(&mut self, settings: crate::trash::TrashSettings) {
        self.composer.trash_settings = settings;
        for slot in &mut self.slots {
            slot.runtime.configure_trash(settings);
        }
    }

    /// Applies the configured `timelineLimit`.
    pub fn set_timeline_limit(&self, limit: i64) {
        if let Ok(limit) = usize::try_from(limit)
            && limit > 0
        {
            self.timeline.set_max_entries(limit);
        }
    }

    /// `state_root` overrides where per-profile durable DBs live
    /// (tests use a fixture directory; production resolves under
    /// `vapor_dir/state`).
    #[allow(clippy::too_many_arguments)]
    pub fn start_with_state_root(
        profiles: Vec<ResolvedProfile>,
        filter_options: EventPathFilterOptions,
        metrics_sampler: Arc<dyn MetricsSampler>,
        clock: SharedClock,
        device: DeviceId<'_>,
        start_watchers: bool,
        state_root: Option<PathBuf>,
        budget_config: crate::resource_budget::EffectiveBudgetConfig,
    ) -> Result<Self, DaemonRuntimeError> {
        let now = clock.now_system();
        let tick_waker = Arc::new(TickWaker::default());
        let timeline = crate::timeline::TimelineBuffer::new(
            constants::config::DEFAULT_TIMELINE_LIMIT as usize,
        );
        let initial_state = ThrottleState::Light;
        let shared_workgate = Arc::new(Mutex::new(ThrottleWorkgate::new(
            initial_state,
            initial_caps(initial_state),
        )));
        // Daemon-wide resource management: one budget,
        // one bandwidth shaper for every profile.
        let concurrent_transfers = budget_config.concurrent_transfers;
        let trash_directory = match &state_root {
            Some(root) => root.join(constants::runtime::TRASH_DIRECTORY_NAME),
            None => vapor_shared::runtime_paths::trash_directory(),
        };
        let shared_budget = Arc::new(Mutex::new(crate::resource_budget::ResourceBudget::new(
            budget_config,
        )));
        let shared_bandwidth = Arc::new(crate::bandwidth::TransferBandwidth::default());
        let idle_notifier: Arc<dyn vapor_platform::IdleNotifier> =
            Arc::new(vapor_platform::NativeIdleNotifier::for_current_host());
        // An id for this run only would name a folder in the trash of a
        // volume that no later run reads.
        let volume_trash_id = if device.stored {
            device.id.to_string()
        } else {
            String::new()
        };

        let mut composer = SlotComposer {
            state_root,
            filter_options,
            metrics_sampler,
            clock: clock.clone(),
            device_id: device.id.to_string(),
            shared_workgate,
            timeline: timeline.clone(),
            statistics: None,
            shared_budget: shared_budget.clone(),
            shared_bandwidth,
            idle_notifier,
            device_room: crate::device_room::DeviceRoom::with_trash(
                Arc::new(vapor_platform::NativeVolumeSpace),
                Some(trash_directory),
                &volume_trash_id,
            ),
            volume_trash_id,
            concurrent_transfers,
            trash_settings: crate::trash::TrashSettings::default(),
            configuration: None,
            filters_by_root: BTreeMap::new(),
            earlier_polls: BTreeMap::new(),
            providers: Vec::new(),
            mirror_sources: mirror_sources_of(&profiles),
        };
        let mut slots = Vec::new();
        let mut profile_order = Vec::new();
        let disabled_profiles: Vec<String> = profiles
            .iter()
            .filter(|profile| !profile.enabled)
            .map(|profile| profile.id.clone())
            .collect();
        let local_roots = local_roots_of(&profiles);
        let cloud_folders = cloud_folders_to_purge(&profiles);
        // On a busy disk a start can wait for half a minute. These lines say
        // for what.
        logging::debug("Looking at the version of each state DB", &[]);
        crate::state_migrations::carry_over_every_database(
            &composer.state_directory(),
            now,
            &crate::state_migrations::Schema::SHIPPED,
        );
        // A profile whose id is the one of a removal that is not over
        // must not start on what the removal still deletes.
        let removals: BTreeMap<String, OpenRemoval> =
            crate::profile_removal::orders(&composer.state_directory())
                .into_iter()
                .filter(|(order, _)| order.committed)
                .map(|(order, _)| (order.profile_id.clone(), OpenRemoval::new(order)))
                .collect();
        let mut awaiting_retirement = Vec::new();
        for profile in profiles.into_iter().filter(|profile| profile.enabled) {
            profile_order.push(profile.id.clone());
            if removals.contains_key(&profile.id) {
                awaiting_retirement.push(profile);
            } else {
                slots.push(compose_slot(&mut composer, profile, now));
            }
        }

        let watchers = if start_watchers {
            start_deduplicated_watchers(&mut slots, &tick_waker)
        } else {
            Vec::new()
        };

        Ok(Self {
            slots,
            _watchers: watchers,
            tick_waker,
            external_control: None,
            status_publisher: None,
            change_messages: None,
            timeline,
            statistics: None,
            clock,
            tick_interval: Duration::from_millis(constants::engine::DEBOUNCE_TICK_MILLIS),
            idle_tick_interval: Duration::from_millis(constants::engine::IDLE_TICK_MILLIS),
            last_published_slot_states: Vec::new(),
            last_status_publish_inst: None,
            last_other_trash_purge_inst: None,
            other_trash_purge: None,
            other_trash_purge_of: Vec::new(),
            last_any_pending_work: false,
            shared_budget,
            config_reloader: None,
            restart_required: Vec::new(),
            config_generation: 0,
            last_published_config_generation: 0,
            last_published_entry: 0,
            composer,
            watchers_enabled: start_watchers,
            last_missing_root_check_inst: None,
            parked_recreates: Vec::new(),
            transfer_workers: false,
            paused: Paused::default(),
            kept_pause: KeptPause::default(),
            config_problems: Vec::new(),
            retiring: Vec::new(),
            awaiting_retirement,
            removals,
            last_removal_look_inst: None,
            open_secrets: Arc::new(|| {
                vapor_platform::open_store(vapor_platform::SecretAccess::Background).map(Arc::from)
            }),
            profile_order,
            disabled_profiles,
            local_roots,
            cloud_folders,
            user_activity: Arc::default(),
            awake_for_files: None,
        })
    }

    /// Composes again every profile parked on a missing local root
    /// whose folder is back, whose `root-missing` decision was answered
    /// `recreate`, or whose folder the system did not let Vapor make at
    /// the first contact. On the root-check cadence; what a worker made
    /// lands on any tick.
    fn retry_missing_roots_if_due(&mut self, now: SystemTime) {
        use crate::root_identity::LocalRootFolder;
        self.harvest_parked_recreates(now);
        self.harvest_root_makers(now);
        if !self.slots.iter().any(|slot| slot.missing_root.is_some()) {
            return;
        }
        let now_inst = self.clock.now();
        let interval = Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS);
        let due = self
            .last_missing_root_check_inst
            .map(|last| now_inst.saturating_duration_since(last) >= interval)
            .unwrap_or(true);
        if !due {
            return;
        }
        self.last_missing_root_check_inst = Some(now_inst);
        for index in 0..self.slots.len() {
            let Some(root) = self.slots[index].missing_root.clone() else {
                continue;
            };
            // Whether two paths are one folder can change with the disks
            // and the links on the way to them.
            let slot = &self.slots[index];
            if slot.neighbour.as_deref()
                != neighbour_mirror(&self.composer.mirror_sources, &slot.profile)
            {
                self.compose_parked_again(index, &root, false, now);
                continue;
            }
            if self.slots[index].root_wait == RootWait::Make {
                if self.slots[index].root_maker.is_none() {
                    self.slots[index].root_maker = Some(crate::provider_jobs::ProviderCall::start(
                        &self.provider_call_mode(),
                        "make-local-root",
                        move || crate::root_identity::make_local_root(&root),
                    ));
                }
                continue;
            }
            let profile = self.slots[index].profile.clone();
            if self
                .parked_recreates
                .iter()
                .any(|recreate| recreate.profile_id == profile.id)
            {
                continue;
            }
            let answer = match self.recreate_answer(&profile, &root, now) {
                Ok(answer) => answer,
                Err(error) => {
                    logging::warning(
                        "Could not read the answer about the local root; trying again later",
                        &[
                            ("profile_id", profile.id.clone()),
                            ("path", root.display().to_string()),
                            ("error", error),
                        ],
                    );
                    continue;
                }
            };
            match crate::root_identity::local_root_folder(&root) {
                // A folder that is there now was not made by the answer:
                // the profile is composed, and its first look at the
                // folder settles the answer.
                LocalRootFolder::There => {
                    self.compose_parked_again(index, &root, false, now);
                    continue;
                }
                // The folder that the system did not show is gone: the
                // profile asks about it, as at a start.
                LocalRootFolder::Gone if self.slots[index].root_wait == RootWait::Read => {
                    self.compose_parked_again(index, &root, false, now);
                    continue;
                }
                LocalRootFolder::Gone => {}
                // A question that is open stays: the folder was gone
                // when it opened.
                LocalRootFolder::Refused(cause) => {
                    self.slots[index].root_wait = RootWait::Read;
                    self.note_root_hold(index, &root, RootHold::Read, &cause);
                    continue;
                }
            }
            // `recreate` answered: a worker makes the folder and gives it
            // a fresh marker, and the tick that harvests it records the
            // new root with a merge that deletes nothing.
            if let Some(creation) = answer {
                let mode = self.provider_call_mode();
                let device_id = self.composer.device_id.clone();
                let made = root.clone();
                let root_id = creation.root_id;
                let call = crate::provider_jobs::ProviderCall::start(
                    &mode,
                    "recreate-local-root",
                    move || {
                        crate::root_identity::look_at_local_root(
                            &made,
                            crate::root_identity::LocalRootTask::Recreate,
                            Some(&root_id),
                            &device_id,
                            now,
                        )
                    },
                );
                self.parked_recreates.push(ParkedRecreate {
                    profile_id: profile.id.clone(),
                    root,
                    decision_id: creation.decision_id,
                    call,
                });
            }
        }
        self.harvest_parked_recreates(now);
        self.harvest_root_makers(now);
    }

    /// Composes each profile whose first local root a worker made, and
    /// puts a refusal in the status.
    fn harvest_root_makers(&mut self, now: SystemTime) {
        for index in 0..self.slots.len() {
            let slot = &mut self.slots[index];
            let Some(result) = slot.root_maker.as_mut().and_then(|call| call.take()) else {
                continue;
            };
            slot.root_maker = None;
            let Some(root) = slot.missing_root.clone() else {
                continue;
            };
            match result.and_then(|made| made) {
                Ok(()) => self.compose_parked_again(index, &root, false, now),
                Err(cause) => self.note_root_hold(index, &root, RootHold::Make, &cause),
            }
        }
    }

    /// Records the folder that a worker made for a `recreate` answer,
    /// and composes the profile on it.
    fn harvest_parked_recreates(&mut self, now: SystemTime) {
        use crate::root_identity::LocalRootLook;
        let mut index = 0;
        while index < self.parked_recreates.len() {
            let Some(result) = self.parked_recreates[index].call.take() else {
                index += 1;
                continue;
            };
            let recreate = self.parked_recreates.remove(index);
            let Some(slot_index) = self.slots.iter().position(|slot| {
                slot.profile.id == recreate.profile_id
                    && slot.missing_root.as_deref() == Some(recreate.root.as_path())
            }) else {
                continue;
            };
            let look = result.unwrap_or_else(|panic| LocalRootLook::Present(Err(panic)));
            let (hold, cause) = match look {
                // The mode changed while the worker made the folder: an
                // empty folder is no source of truth for this mode. The
                // profile's first look at it asks.
                LocalRootLook::Adopted { .. }
                    if !crate::root_identity::offers_recreate(
                        crate::root_identity::RootSide::Local,
                        self.slots[slot_index].profile.scope.sync_mode,
                    ) =>
                {
                    self.compose_parked_again(slot_index, &recreate.root, false, now);
                    continue;
                }
                // Nothing but a marker would tell the folder from another
                // one later: the answer waits until the folder takes it.
                LocalRootLook::Adopted {
                    marker: Err(no_marker),
                    ..
                } if no_marker.folder.is_none() => (
                    RootHold::Take,
                    if no_marker.full {
                        format!("the disk is full ({})", no_marker.cause)
                    } else {
                        format!("the folder takes no marker of Vapor ({})", no_marker.cause)
                    },
                ),
                LocalRootLook::Adopted {
                    marker: adopted, ..
                } => {
                    let sync_mode = self.slots[slot_index].profile.scope.sync_mode;
                    match self.record_parked_recreate(&recreate, &adopted, sync_mode, now) {
                        Ok(()) => {
                            self.compose_parked_again(slot_index, &recreate.root, true, now);
                            continue;
                        }
                        Err(error) => (RootHold::Take, error),
                    }
                }
                // Another folder came in the meantime: the profile's first
                // look at it asks.
                LocalRootLook::Present(Ok(_))
                | LocalRootLook::Unmarked(_)
                | LocalRootLook::Elsewhere(_) => {
                    self.compose_parked_again(slot_index, &recreate.root, false, now);
                    continue;
                }
                LocalRootLook::Present(Err(error)) => (RootHold::Take, error),
                LocalRootLook::Refused(cause) => (RootHold::Read, cause),
                LocalRootLook::CannotMake(error) => (RootHold::Make, error),
                LocalRootLook::Missing => (RootHold::Make, "the folder is not there".to_string()),
            };
            self.note_root_hold(slot_index, &recreate.root, hold, &cause);
        }
    }

    /// Puts the cause in the status of a profile that waits for its local
    /// root. The tries go on at each root check, and only a new cause
    /// gets a line in the log.
    fn note_root_hold(&mut self, index: usize, root: &Path, hold: RootHold, cause: &str) {
        let reason = hold.reason(root, cause);
        let slot = &mut self.slots[index];
        if slot.failed.as_ref() == Some(&reason) {
            return;
        }
        hold.log(&slot.profile.id, root, cause);
        slot.runtime.set_error_state(reason.clone());
        slot.failed = Some(reason);
        self.last_published_slot_states.clear();
    }

    /// Composes a parked profile again: what it waits for changed.
    fn compose_parked_again(
        &mut self,
        index: usize,
        root: &Path,
        recreated: bool,
        now: SystemTime,
    ) {
        let profile = self.slots[index].profile.clone();
        self.composer
            .keep_polls_in_flight(&profile.id, &mut self.slots[index].runtime);
        logging::info(
            "The local root of a waiting profile changed; composing the profile again",
            &[
                ("profile_id", profile.id.clone()),
                ("path", root.display().to_string()),
                ("recreated", recreated.to_string()),
            ],
        );
        let mut slot = compose_slot(&mut self.composer, profile.clone(), now);
        self.finish_late_slot(&mut slot);
        if slot.missing_root.is_none() && slot.failed.is_none() {
            if let Ok(mut state_db) = DurableStateDb::open(self.composer.database_path(&profile.id))
                && let Ok(Some(decision)) =
                    state_db.open_decision(crate::root_identity::MISSING_DECISION_KIND, Some(root))
            {
                let _ = state_db.withdraw_decision(decision.id, now);
                self.timeline.push(
                    constants::timeline::KIND_DECISION,
                    profile.id.clone(),
                    format!(
                        "Decision {} (root-missing) withdrawn: the local root is back",
                        decision.id
                    ),
                    now,
                );
            }
            if self.watchers_enabled {
                let single = std::slice::from_mut(&mut slot);
                let watchers = start_deduplicated_watchers(single, &self.tick_waker);
                self._watchers.extend(watchers);
            }
        }
        self.slots[index] = slot;
        self.last_published_slot_states.clear();
    }

    /// The `recreate` answer to the profile's `root-missing` decision
    /// for `root` that was not applied yet, with the id of the marker
    /// that it writes, recorded before a worker writes it. A mode that
    /// makes no empty device folder refuses the answer: the question
    /// opens again in its words, and nothing is made.
    fn recreate_answer(
        &self,
        profile: &ResolvedProfile,
        root: &Path,
        now: SystemTime,
    ) -> Result<Option<crate::root_identity::LocalCreation>, String> {
        use crate::root_identity::RootSide;
        let profile_id = profile.id.as_str();
        let mut state_db = DurableStateDb::open(self.composer.database_path(profile_id))
            .map_err(|error| format!("cannot open the state database: {error}"))?;
        let answered = state_db
            .resolved_unapplied_decisions()
            .map_err(|error| format!("cannot read the decisions: {error}"))?
            .into_iter()
            .find(|decision| {
                decision.kind == crate::root_identity::MISSING_DECISION_KIND
                    && decision
                        .path
                        .as_deref()
                        .is_some_and(|path| crate::root_identity::same_local_folder(path, root))
                    && decision.choice.as_deref() == Some(crate::root_identity::OPTION_RECREATE)
            });
        let Some(decision) = answered else {
            return Ok(None);
        };
        let mode = profile.scope.sync_mode;
        let missing = crate::root_identity::MissingRoot::local(
            &state_db,
            root,
            mode,
            neighbour_mirror(&self.composer.mirror_sources, profile),
        )
        .map_err(|error| format!("cannot read the adopted root: {error}"))?;
        if !missing.offers_recreate(RootSide::Local, mode) {
            let reason = crate::root_identity::refuse_recreate(
                &mut state_db,
                &decision,
                RootSide::Local,
                &root.display().to_string(),
                &missing,
                mode,
                now,
            )
            .map_err(|error| format!("cannot open the question again: {error}"))?;
            self.timeline.push(
                constants::timeline::KIND_DECISION,
                profile_id.to_string(),
                format!(
                    "Decision {} (root-missing) recreate refused: {reason}",
                    decision.id
                ),
                now,
            );
            return Ok(None);
        }
        let creation = match crate::root_identity::local_creation(&mut state_db, root) {
            Ok(Some(creation)) if creation.decision_id == decision.id => creation,
            Ok(_) => {
                crate::root_identity::record_local_creation(&mut state_db, decision.id, root, now)
                    .map_err(|error| {
                    format!("cannot record the folder that the answer makes: {error}")
                })?
            }
            Err(error) => {
                return Err(format!(
                    "cannot read the folder that the answer makes: {error}"
                ));
            }
        };
        Ok(Some(creation))
    }

    /// Records the folder that a worker made for a `recreate` answer.
    fn record_parked_recreate(
        &self,
        recreate: &ParkedRecreate,
        adopted: &Result<crate::root_identity::MarkerSeen, crate::root_identity::NoMarker>,
        sync_mode: vapor_shared::SyncMode,
        now: SystemTime,
    ) -> Result<(), String> {
        let mut state_db = DurableStateDb::open(self.composer.database_path(&recreate.profile_id))
            .map_err(|error| format!("cannot open the state database: {error}"))?;
        // One write, or none: a new identity with no merge flag, or
        // with the sync index of the folder before, would let the next
        // walk read the empty folder as "everything was deleted".
        state_db
            .in_one_write(|state_db| {
                crate::root_identity::reattach_local(state_db, &recreate.root, adopted, now)?;
                crate::root_identity::merge_after_an_answer(state_db, now)?;
                state_db.mark_decision_applied(recreate.decision_id, now)
            })
            .map_err(|error| format!("cannot record the new root: {error}"))?;
        self.timeline.push(
            constants::timeline::KIND_DECISION,
            recreate.profile_id.clone(),
            format!(
                "Decision {} (root-missing) recreate: re-created {}; {}",
                recreate.decision_id,
                recreate.root.display(),
                match sync_mode {
                    vapor_shared::SyncMode::TwoWay => "merging without deletions".to_string(),
                    mode => format!(
                        "{} waits for its confirmation again",
                        mode.as_config_value()
                    ),
                }
            ),
            now,
        );
        Ok(())
    }

    /// Composes again each profile that the runtime suspended, when its
    /// wait is over. A profile that fails again waits longer.
    fn retry_suspended_profiles(&mut self, now: SystemTime) {
        let now_inst = self.clock.now();
        let mut recomposed = false;
        for index in 0..self.slots.len() {
            let Some(retry) = self.slots[index].runtime_retry else {
                continue;
            };
            if now_inst < retry.at {
                continue;
            }
            let profile = self.slots[index].profile.clone();
            // A worker of the runtime that failed can still act in the
            // cloud, and its record must be stored before a new runtime
            // reads the records back. The thread wakes the tick when it
            // ends.
            let suspended = &mut self.slots[index];
            if suspended
                .workers_end
                .as_ref()
                .is_some_and(|end| !end.is_finished())
            {
                if !suspended.waits_for_its_workers {
                    suspended.waits_for_its_workers = true;
                    logging::info(
                        "A suspended profile starts again when the workers of its earlier run end",
                        &[("profile_id", profile.id.clone())],
                    );
                }
                continue;
            }
            if let Some(end) = suspended.workers_end.take() {
                let _ = end.join();
            }
            self.composer
                .keep_polls_in_flight(&profile.id, &mut self.slots[index].runtime);
            let mut slot = compose_slot(&mut self.composer, profile.clone(), now);
            self.finish_late_slot(&mut slot);
            match slot {
                // Running again, or parked on a missing root, which has
                // its own way back.
                slot if slot.failed.is_none() || slot.missing_root.is_some() => {
                    logging::info(
                        "Composed a suspended profile again",
                        &[
                            ("profile_id", profile.id.clone()),
                            ("attempt", (retry.attempts + 1).to_string()),
                        ],
                    );
                    self.timeline.push(
                        constants::timeline::KIND_PROFILE,
                        profile.id.clone(),
                        "profile composed again after a runtime failure",
                        now,
                    );
                    let attempts = retry.attempts + 1;
                    self.slots[index] = slot;
                    self.slots[index].relapse = Some(Relapse {
                        attempts,
                        forgiven_at: now_inst + suspended_profile_retry_delay(attempts),
                    });
                    recomposed = true;
                }
                mut still_failing => {
                    // The runtime that failed took the polls; the next
                    // try waits for them too.
                    self.composer
                        .keep_polls_in_flight(&profile.id, &mut still_failing.runtime);
                    let attempts = retry.attempts + 1;
                    let wait = suspended_profile_retry_delay(attempts);
                    if let Some(reason) = still_failing.failed {
                        self.slots[index].failed = Some(reason);
                    }
                    self.slots[index].waits_for_its_workers = false;
                    self.slots[index].runtime_retry = Some(RuntimeRetry {
                        attempts,
                        at: now_inst + wait,
                    });
                    logging::warning(
                        "A suspended profile could not be composed again",
                        &[
                            ("profile_id", profile.id.clone()),
                            ("attempt", attempts.to_string()),
                            ("next_attempt_in_seconds", wait.as_secs().to_string()),
                        ],
                    );
                }
            }
        }
        if recomposed {
            self.last_published_slot_states.clear();
            if self.watchers_enabled {
                // New watchers for every live profile before the old
                // ones go: the old ones feed the recorder of the
                // runtime that was replaced. The overlap gives a few
                // duplicate events, which coalesce; a gap would lose
                // some.
                let watchers = start_deduplicated_watchers(&mut self.slots, &self.tick_waker);
                self._watchers = watchers;
            }
        }
    }

    /// Brings the profiles that run in step with the set the
    /// configuration names now. A profile with the definition it was
    /// composed from stays as it is, and takes a new name. One the set
    /// no longer names, or names disabled, ends. One that is new is
    /// composed. A profile whose folders, provider, or mode changed
    /// ends and is composed again from the new ones, and the other
    /// profiles go on meanwhile.
    ///
    /// The file says which profiles may run next to each other (a
    /// one-way profile and another profile on one folder may not), for
    /// the set it names. Every runtime on a definition that the file
    /// no longer has ends in this same step, so the set that runs
    /// afterwards is the set the file was checked for.
    fn reshape_profiles(&mut self, set: crate::profiles::ProfileSet, now: SystemTime) {
        self.config_problems = set.problems;
        self.disabled_profiles = set
            .profiles
            .iter()
            .filter(|profile| !profile.enabled)
            .map(|profile| profile.id.clone())
            .collect();
        self.local_roots = local_roots_of(&set.profiles);
        self.cloud_folders = cloud_folders_to_purge(&set.profiles);
        self.composer.mirror_sources = mirror_sources_of(&set.profiles);
        self.timeline
            .keep_files_of(|id| set.profiles.iter().any(|profile| profile.id == id));
        let wanted: Vec<ResolvedProfile> = set
            .profiles
            .into_iter()
            .filter(|profile| profile.enabled)
            .collect();
        self.profile_order = wanted.iter().map(|profile| profile.id.clone()).collect();
        // A profile that waited for the end of its old runtime is
        // decided again from the set of now.
        self.awaiting_retirement.clear();

        let mut changed = false;
        let mut kept: Vec<ProfileSlot> = Vec::new();
        for mut slot in std::mem::take(&mut self.slots) {
            let target = wanted.iter().find(|profile| profile.id == slot.profile.id);
            match target {
                // A profile that was held for the cloud folder of a
                // neighbour is composed and judged again: the
                // neighbour may be the one that changed.
                Some(_) if slot.neighbour_hold.is_some() => {
                    drop(slot);
                    changed = true;
                }
                // Whether Vapor makes the folder that this profile waits
                // for can depend on the mirror of a neighbour.
                Some(_)
                    if slot.missing_root.is_some()
                        && slot.neighbour.as_deref()
                            != neighbour_mirror(&self.composer.mirror_sources, &slot.profile) =>
                {
                    drop(slot);
                    changed = true;
                }
                Some(profile) if same_definition(&slot.profile, profile) => {
                    if slot.profile.name != profile.name {
                        logging::info(
                            "A profile has a new name",
                            &[
                                ("profile_id", profile.id.clone()),
                                ("name", profile.name.clone()),
                            ],
                        );
                        slot.profile.name = profile.name.clone();
                        changed = true;
                    }
                    slot.runtime.set_neighbour_mirror(neighbour_mirror(
                        &self.composer.mirror_sources,
                        &slot.profile,
                    ));
                    kept.push(slot);
                }
                // A stand-in for a profile that was never composed
                // holds no state and no work: the profile is composed
                // from what the file says now.
                Some(_) if slot.failed_at_composition => {
                    drop(slot);
                    changed = true;
                }
                Some(_) => {
                    self.retire_slot(slot, now, Retirement::Changed);
                    changed = true;
                }
                None => {
                    self.retire_slot(slot, now, Retirement::Left);
                    changed = true;
                }
            }
        }
        self.slots = kept;
        // The order of the file is the order of status, and of two
        // profiles that cannot run next to each other the later one is
        // held: a new order alone is a change.
        let order = &self.profile_order;
        changed |= !self
            .slots
            .is_sorted_by_key(|slot| order.iter().position(|id| *id == slot.profile.id));
        // A runtime that still ends can have a call in flight that
        // writes into one of its folders, and it holds its state
        // database. No profile is composed on a place of such a
        // runtime: a new profile can name the same folders under
        // another id.
        self.retiring.retain(|(_, handle)| !handle.is_finished());
        let mut composed = false;
        for profile in wanted {
            if self.slots.iter().any(|slot| slot.profile.id == profile.id) {
                continue;
            }
            if self.removals.contains_key(&profile.id)
                || self
                    .retiring
                    .iter()
                    .any(|(ending, _)| shares_a_place(ending, &profile))
            {
                self.awaiting_retirement.push(profile);
                continue;
            }
            self.compose_late(profile, now);
            composed = true;
        }
        if changed || composed {
            self.after_reshape();
        }
    }

    /// Two profiles may share one local folder, each with its own cloud
    /// folder. When the cloud folder of one is the cloud folder of the
    /// other, or inside it, each file that one profile downloads the
    /// other uploads one level deeper, without end. For a cloud folder
    /// on a disk the paths say so and the configuration refuses the
    /// pair. For a cloud API the path says nothing (two accounts can
    /// both hold `/Vapor`), so the pair is known only when each
    /// provider found the ids of the folders on the way to its root.
    /// The later profile of such a pair is held here, with the reason
    /// in its status, until the profile set changes or a look at its
    /// cloud folder finds the two apart. A profile is judged from the
    /// ids that its last run recorded until its provider found them, so
    /// a profile composed again is held before its first tick.
    fn hold_profiles_whose_cloud_roots_hold_each_other(&mut self, now: SystemTime) {
        let mut held = false;
        let mut chains: Vec<Vec<String>> = self
            .slots
            .iter()
            .map(|slot| {
                if slot.failed.is_some() {
                    Vec::new()
                } else {
                    slot.runtime.cloud_root_ancestry()
                }
            })
            .collect();
        for later in 1..self.slots.len() {
            if chains[later].is_empty() {
                continue;
            }
            let clash = (0..later).find(|&earlier| {
                cloud_roots_hold_each_other(
                    &self.slots[earlier].profile,
                    &chains[earlier],
                    &self.slots[later].profile,
                    &chains[later],
                )
            });
            let Some(earlier) = clash else {
                continue;
            };
            let reason = format!(
                "its cloud folder and the cloud folder of profile `{}` are one folder, or one \
                 is inside the other, and both profiles sync {}; give this profile a cloud \
                 folder that is apart (vapor profiles set {} --cloud <path>)",
                self.slots[earlier].profile.id,
                self.slots[later]
                    .profile
                    .scope
                    .local_root
                    .as_deref()
                    .map(|root| root.display().to_string())
                    .unwrap_or_default(),
                self.slots[later].profile.id,
            );
            let profile = self.slots[later].profile.clone();
            // The chain that it was judged by holds it again at the
            // next start, before its first tick.
            if let Err(error) = self.slots[later]
                .runtime
                .found_cloud_ancestry(chains[later].clone(), now)
            {
                logging::warning(
                    "Could not record the folders on the way to the cloud root of a held profile",
                    &[
                        ("profile_id", profile.id.clone()),
                        ("error", format!("{error:?}")),
                    ],
                );
            }
            logging::warning(
                "Holding a profile whose cloud folder holds, or is inside, the cloud folder of another profile on the same local folder",
                &[
                    ("profile_id", profile.id.clone()),
                    ("reason", reason.clone()),
                ],
            );
            // The runtime ends as one that leaves does, off this
            // thread, and a stand-in with the reason takes its place.
            let mut stand_in = suspended_placeholder(&mut self.composer, profile, reason);
            stand_in.neighbour_hold = Some(NeighbourHold {
                next_look: self.clock.now()
                    + Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS),
                provider: Arc::default(),
                look: None,
            });
            let running = std::mem::replace(&mut self.slots[later], stand_in);
            self.retire_slot(running, now, Retirement::Held);
            // A profile that is held is no neighbour of a third one. A
            // profile after it that was held for it looks again at once.
            chains[later].clear();
            let now_inst = self.clock.now();
            for slot in &mut self.slots[later + 1..] {
                if let Some(hold) = slot.neighbour_hold.as_mut() {
                    hold.next_look = now_inst;
                }
            }
            held = true;
        }
        // A profile with no record of its chain from the run before
        // waits while a profile before it, on the same local folder,
        // looks for its cloud folder for the first time: the pair is
        // known when both chains are. A profile in any other state finds
        // no chain soon, and the wait ends. The first profile waits for
        // none: a new order of the profiles can make it the first.
        for later in 0..self.slots.len() {
            if self.slots[later].failed.is_some() {
                continue;
            }
            let waits_for = if chains[later].is_empty()
                || self.slots[later].runtime.came_up_with_cloud_ancestry()
            {
                None
            } else {
                (0..later).find(|&earlier| {
                    let neighbour = &self.slots[earlier];
                    neighbour.failed.is_none()
                        && chains[earlier].is_empty()
                        && neighbour.runtime.looks_for_its_cloud_root()
                        && sync_one_local_folder_with_one_provider(
                            &neighbour.profile,
                            &self.slots[later].profile,
                        )
                })
            };
            let reason = waits_for.map(|earlier| {
                format!(
                    "waiting for profile `{}` to find its cloud folder: both profiles sync {}, \
                     and this profile syncs once it is known that their cloud folders are apart",
                    self.slots[earlier].profile.id,
                    self.slots[later]
                        .profile
                        .scope
                        .local_root
                        .as_deref()
                        .map(|root| root.display().to_string())
                        .unwrap_or_default(),
                )
            });
            if let Err(error) = self.slots[later].runtime.wait_for_neighbour(reason, now) {
                logging::warning(
                    "Could not record whether the chain of folders of a profile is judged",
                    &[
                        ("profile_id", self.slots[later].profile.id.clone()),
                        ("error", format!("{error:?}")),
                    ],
                );
            }
        }
        if held {
            self.after_reshape();
        }
    }

    /// Looks again at the cloud folder of each profile that is held for
    /// the cloud folder of a neighbour, on a worker, at the pace of the
    /// root checks. The folders can be moved apart with no change of
    /// the configuration. A look that finds the cloud folder apart from
    /// the cloud folders of the profiles before it composes the profile
    /// again, with the ids that it found.
    fn look_again_at_held_neighbours(&mut self, now: SystemTime) {
        let now_inst = self.clock.now();
        let mode = self.provider_call_mode();
        let mut found = Vec::new();
        self.retiring.retain(|(_, handle)| !handle.is_finished());
        for (index, slot) in self.slots.iter_mut().enumerate() {
            let Some(hold) = slot.neighbour_hold.as_mut() else {
                continue;
            };
            let Some(look) = hold.look.as_mut() else {
                // A runtime that still ends on its place holds a state
                // database: the look starts once it ended.
                if now_inst >= hold.next_look
                    && !self
                        .retiring
                        .iter()
                        .any(|(ending, _)| shares_a_place(ending, &slot.profile))
                {
                    hold.next_look = now_inst
                        + Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS);
                    let kind = slot.profile.provider_kind.clone();
                    let profile_id = slot.profile.id.clone();
                    let cloud_root = slot.profile.scope.cloud_root.as_str().to_string();
                    let kept = hold.provider.clone();
                    // The look can make its provider on the worker, so a
                    // mark that lives as long as the look counts for it.
                    let in_use: Arc<dyn Send + Sync> = Arc::new(());
                    self.composer
                        .note_provider(&slot.profile.id, Arc::downgrade(&in_use));
                    hold.look = Some(crate::provider_jobs::ProviderCall::start(
                        &mode,
                        "neighbour-look",
                        move || {
                            let _in_use = in_use;
                            if kept.get().is_none() {
                                let made = provider_for(&kind, &profile_id)
                                    .map_err(|error| error.message)?;
                                let _ = kept.set(Arc::from(made));
                            }
                            let provider = kept.get().ok_or("no provider")?;
                            provider
                                .root_identity(&cloud_root)
                                .map(|_| provider.root_ancestry())
                                .map_err(|error| error.message)
                        },
                    ));
                }
                continue;
            };
            let Some(result) = look.take() else {
                continue;
            };
            hold.look = None;
            match result.unwrap_or_else(Err) {
                Ok(chain) => found.push((index, chain)),
                Err(error) => logging::debug(
                    "A look at the cloud folder of a held profile failed; it stays held",
                    &[("profile_id", slot.profile.id.clone()), ("error", error)],
                ),
            }
        }
        self.retiring.retain(|(_, handle)| !handle.is_finished());
        let mut composed = false;
        for (index, chain) in found {
            let profile = &self.slots[index].profile;
            let held = (0..index).any(|earlier| {
                let neighbour = &self.slots[earlier];
                neighbour.failed.is_none()
                    && cloud_roots_hold_each_other(
                        &neighbour.profile,
                        &neighbour.runtime.cloud_root_ancestry(),
                        profile,
                        &chain,
                    )
            });
            // A runtime of the profile that still ends holds its state
            // database: the next look tries again.
            if held
                || self
                    .retiring
                    .iter()
                    .any(|(ending, _)| shares_a_place(ending, profile))
            {
                continue;
            }
            let profile = profile.clone();
            logging::info(
                "The cloud folder of a held profile is apart from the cloud folders of its neighbours now; composing it again",
                &[("profile_id", profile.id.clone())],
            );
            self.timeline.push(
                constants::timeline::KIND_PROFILE,
                profile.id.clone(),
                "profile composed again: its cloud folder is apart from its neighbours now",
                now,
            );
            let mut slot = compose_slot(&mut self.composer, profile, now);
            if slot.failed.is_none()
                && let Err(error) = slot.runtime.found_cloud_ancestry(chain, now)
            {
                logging::warning(
                    "Could not record the folders on the way to the cloud root; the profile is judged by the record before",
                    &[
                        ("profile_id", slot.profile.id.clone()),
                        ("error", format!("{error:?}")),
                    ],
                );
            }
            self.finish_late_slot(&mut slot);
            self.slots[index] = slot;
            composed = true;
        }
        if composed {
            self.after_reshape();
        }
    }

    /// Ends the runtime of each profile whose local folder path leads to
    /// another folder now (a link that got another target), or to its
    /// folder under another spelling (other capitals on a volume that
    /// folds case). The runtime resolved the path when it was composed,
    /// and its watch does not follow. The profile is composed again on
    /// the path and looks at the folder as at a start: another folder
    /// asks, and the adopted one under a new spelling syncs on, each
    /// file checked one time.
    fn compose_again_where_the_local_path_leads_elsewhere(&mut self, now: SystemTime) {
        let (moved, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.slots)
            .into_iter()
            .partition(|slot| {
                slot.failed.is_none() && slot.runtime.local_root_elsewhere().is_some()
            });
        self.slots = kept;
        if moved.is_empty() {
            return;
        }
        for slot in moved {
            let profile = slot.profile.clone();
            self.retire_slot(slot, now, Retirement::Moved);
            self.awaiting_retirement.push(profile);
        }
        self.after_reshape();
    }

    /// Composes a profile that joins while the daemon runs.
    fn compose_late(&mut self, profile: ResolvedProfile, now: SystemTime) {
        logging::info(
            "Composing a profile from the new configuration",
            &[("profile_id", profile.id.clone())],
        );
        self.timeline.push(
            constants::timeline::KIND_PROFILE,
            profile.id.clone(),
            "profile composed from the new configuration",
            now,
        );
        let mut slot = compose_slot(&mut self.composer, profile, now);
        self.finish_late_slot(&mut slot);
        self.slots.push(slot);
    }

    /// What every change of the set of slots needs: the order of the
    /// configuration, watchers for the profiles of now, and a status
    /// that is published again.
    fn after_reshape(&mut self) {
        let order = &self.profile_order;
        self.slots.sort_by_key(|slot| {
            order
                .iter()
                .position(|id| *id == slot.profile.id)
                .unwrap_or(usize::MAX)
        });
        // The filter of a folder that no profile watches any more goes:
        // a profile that comes back builds one from the rules of then.
        let in_use: Vec<Arc<SharedEventPathFilter>> = self
            .slots
            .iter()
            .filter_map(|slot| slot.runtime.shared_path_filter())
            .collect();
        self.composer
            .filters_by_root
            .retain(|_, filter| in_use.iter().any(|used| Arc::ptr_eq(used, filter)));
        if self.watchers_enabled {
            // New watchers before the old ones go, so no event falls in
            // between; the overlap gives duplicates, which coalesce.
            let watchers = start_deduplicated_watchers(&mut self.slots, &self.tick_waker);
            self._watchers = watchers;
        }
        self.last_published_slot_states.clear();
    }

    /// Ends the runtime of a profile that left the configuration, or
    /// that the configuration changed. What its watcher reported goes
    /// to the durable queue first, as at a shutdown, so the runtime
    /// that is composed for the profile next finds it there.
    fn retire_slot(&mut self, mut slot: ProfileSlot, now: SystemTime, why: Retirement) {
        let profile = slot.profile.clone();
        let profile_id = profile.id.clone();
        let (log, entry) = match why {
            Retirement::Left => (
                "A profile left the configuration or was disabled; ending its runtime",
                "profile stopped: it is disabled or no longer in the configuration",
            ),
            Retirement::Changed => (
                "The folders, the provider, or the mode of a profile changed; ending its runtime to compose it again",
                "profile restarted: its folders, its provider, or its mode changed",
            ),
            Retirement::Held => (
                "A profile is held for the cloud folder of another profile; ending its runtime",
                "profile held: its cloud folder overlaps the one of another profile on the same local folder",
            ),
            Retirement::Moved => (
                "The path of the local folder of a profile leads to another folder, or to its folder under another spelling; ending its runtime to compose it again",
                "profile restarted: the path of its local folder leads to another folder or spelling",
            ),
        };
        logging::info(log, &[("profile_id", profile_id.clone())]);
        self.timeline.push(
            constants::timeline::KIND_PROFILE,
            profile_id.clone(),
            entry,
            now,
        );
        // The wait for the workers of the runtime runs on the thread that
        // ends it, not on the tick thread, and a profile on its places is
        // composed after that thread. A runtime that failed runs nothing
        // here: the thread of its suspension ends its workers.
        let deadline = slot.runtime.deadline_of_the_stop();
        let mut workers = None;
        if slot.failed.is_none() {
            match catch_unwind(AssertUnwindSafe(|| {
                slot.runtime.flush_and_stop_deletions(now)
            })) {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => logging::warning(
                    "The last flush of a profile that ends failed; its pending changes wait for its next startup reconcile",
                    &[
                        ("profile_id", profile_id.clone()),
                        ("error", format!("{error:?}")),
                    ],
                ),
                Err(_) => logging::warning(
                    "The last flush of a profile that ends panicked; its pending changes wait for its next startup reconcile",
                    &[("profile_id", profile_id.clone())],
                ),
            }
            let _ = catch_unwind(AssertUnwindSafe(|| slot.runtime.abort_and_release()));
            workers = catch_unwind(AssertUnwindSafe(|| {
                slot.runtime.hand_over_workers(deadline)
            }))
            .ok();
        }
        self.composer
            .keep_polls_in_flight(&profile_id, &mut slot.runtime);
        if !self.transfer_workers {
            // No worker thread holds a call of this runtime, so the ends
            // here only store what the provider reported.
            if let Some(end) = slot.workers_end.take() {
                let _ = end.join();
            }
            if let Some(workers) = workers {
                workers.end(&profile_id);
                slot.runtime.end_the_old_files(None);
            }
            drop(slot);
            return;
        }
        let waker = self.tick_waker.clone();
        #[cfg(test)]
        let at_work = crate::runtime::WorkerAtWork::begins(&waker);
        let ended = std::thread::Builder::new()
            .name("vapor-profile-retire".to_string())
            .spawn(move || {
                if let Some(end) = slot.workers_end.take() {
                    let _ = end.join();
                }
                if let Some(workers) = workers {
                    workers.end(&slot.profile.id);
                    let _ = catch_unwind(AssertUnwindSafe(|| slot.runtime.end_the_old_files(None)));
                }
                drop(slot);
                waker.notify();
                #[cfg(test)]
                drop(at_work);
            });
        match ended {
            Ok(handle) => self.retiring.push((profile, handle)),
            // The runtime ended on this thread, with the closure.
            Err(error) => logging::warning(
                "Could not start a thread to end a profile; it ended on the tick thread, and what its workers report from now on is not stored",
                &[("profile_id", profile_id), ("error", error.to_string())],
            ),
        }
    }

    /// Composes each profile that waited for a runtime that ended.
    fn compose_after_retirements(&mut self, now: SystemTime) {
        if self.awaiting_retirement.is_empty() && self.retiring.is_empty() {
            return;
        }
        self.retiring.retain(|(_, handle)| !handle.is_finished());
        let (retiring, removals) = (&self.retiring, &self.removals);
        let (waiting, ready): (Vec<_>, Vec<_>) = std::mem::take(&mut self.awaiting_retirement)
            .into_iter()
            .partition(|profile| {
                removals.contains_key(&profile.id)
                    || retiring
                        .iter()
                        .any(|(ending, _)| shares_a_place(ending, profile))
            });
        self.awaiting_retirement = waiting;
        if ready.is_empty() {
            return;
        }
        for profile in ready {
            self.compose_late(profile, now);
        }
        self.after_reshape();
    }

    /// Carries out the removals that `vapor profiles remove` ordered: a
    /// look at the orders once a second, and the end of a removal on any
    /// tick. The disks, the state files, and the secret store are a
    /// worker's.
    fn carry_out_removals(&mut self, now: SystemTime) {
        self.harvest_removals(now);
        let now_inst = self.clock.now();
        let interval = Duration::from_millis(constants::engine::REMOVAL_LOOK_MILLIS);
        if self
            .last_removal_look_inst
            .is_some_and(|last| now_inst.saturating_duration_since(last) < interval)
        {
            return;
        }
        let Some(config_path) = self
            .config_reloader
            .as_ref()
            .map(|reloader| reloader.path().to_path_buf())
        else {
            return;
        };
        self.last_removal_look_inst = Some(now_inst);
        self.take_up_removals(&config_path, now);
        self.start_removals();
        self.harvest_removals(now);
    }

    /// Reads the orders. One that never reached its commit, and whose
    /// profile is in `vapor.json`, goes, and the profile keeps
    /// everything.
    fn take_up_removals(&mut self, config_path: &Path, now: SystemTime) {
        let state_directory = self.composer.state_directory();
        let orders = crate::profile_removal::orders(&state_directory);
        self.removals.retain(|id, removal| {
            removal.work.is_some() || orders.iter().any(|(order, _)| order.profile_id == *id)
        });
        for (order, stamp) in orders {
            if let Some(removal) = self.removals.get_mut(&order.profile_id) {
                if removal.failed_at.is_some_and(|failed| failed != stamp) {
                    *removal = OpenRemoval::new(order);
                }
                continue;
            }
            let committed = vapor_shared::runtime_paths::try_with_config_lock(config_path, || {
                self.committed_order(&state_directory, config_path, &order.profile_id)
            });
            // The command still writes, or the file says nothing now:
            // the next look asks again.
            let Ok(Some(Some(order))) = committed else {
                continue;
            };
            let id = order.profile_id.clone();
            logging::info(
                "Removing a profile that left the configuration",
                &[("profile_id", id.clone())],
            );
            self.removals.insert(id.clone(), OpenRemoval::new(order));
            // What the user says about the new profile can come before the
            // removal of the old one is over, so the old pause goes first.
            self.paused.profiles.remove(&id);
            self.kept_pause.keep(&self.paused, false, self.clock.now());
            // The id can be back in the file before the daemon saw it
            // leave. Its runtime still runs on the state of the old
            // profile, so it ends, and the new profile waits.
            if let Some(index) = self.slots.iter().position(|slot| slot.profile.id == id) {
                let slot = self.slots.remove(index);
                self.awaiting_retirement.push(slot.profile.clone());
                self.retire_slot(slot, now, Retirement::Changed);
                self.after_reshape();
            }
        }
    }

    /// The order for `profile_id`, when it stands and the daemon runs the
    /// profiles that `vapor.json` names now: a removal that is carried
    /// out before the daemon read the file could be over when a profile
    /// with this id is composed from the list of before. The caller holds
    /// the configuration lock.
    fn committed_order(
        &self,
        state_directory: &Path,
        config_path: &Path,
        profile_id: &str,
    ) -> Option<crate::profile_removal::RemovalOrder> {
        let mut order = crate::profile_removal::read_order(state_directory, profile_id)?;
        if !self.config_reloader.as_ref()?.read_version().is_current() {
            return None;
        }
        if !order.stands(&vapor_shared::config::load_from(config_path))? {
            let deleted = crate::profile_removal::delete_order(state_directory, profile_id);
            logging::info(
                "Dropped the order to remove a profile: the profile is in vapor.json",
                &[
                    ("profile_id", profile_id.to_string()),
                    (
                        "error",
                        deleted.err().map(|e| e.to_string()).unwrap_or_default(),
                    ),
                ],
            );
            return None;
        }
        if !order.committed {
            order.committed = true;
            if let Err(error) = crate::profile_removal::write_order(state_directory, &order) {
                logging::warning(
                    "Could not note in its order that a profile left the configuration",
                    &[
                        ("profile_id", profile_id.to_string()),
                        ("error", error.to_string()),
                    ],
                );
            }
        }
        Some(order)
    }

    /// Starts each removal whose profile nothing uses any more.
    fn start_removals(&mut self) {
        let mode = self.provider_call_mode();
        let state_directory = self.composer.state_directory();
        let ready: Vec<String> = self
            .removals
            .iter()
            .filter(|(id, removal)| {
                removal.work.is_none() && removal.failed_at.is_none() && !self.is_in_use(id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ready {
            let Some(removal) = self.removals.get_mut(&id) else {
                continue;
            };
            let order = removal.order.clone();
            let state_directory = state_directory.clone();
            let open_secrets = self.open_secrets.clone();
            if let Some(statistics) = &self.composer.statistics {
                // The next look, a moment later, starts it.
                if statistics.is_writing() {
                    continue;
                }
                statistics.forget(&id);
            }
            removal.work = Some(crate::provider_jobs::ProviderCall::start(
                &mode,
                "profile-removal",
                move || crate::profile_removal::carry_out(&state_directory, &order, &*open_secrets),
            ));
        }
    }

    /// Whether something of this daemon can still read or write the
    /// state, the sign-in, or the cloud folder of the profile: its
    /// runtime, a runtime that ends, a call to its provider that outlives
    /// one, or a purge that opens its database because it does not run.
    fn is_in_use(&self, profile_id: &str) -> bool {
        self.slots.iter().any(|slot| slot.profile.id == profile_id)
            || self
                .retiring
                .iter()
                .any(|(profile, handle)| profile.id == profile_id && !handle.is_finished())
            || (self.other_trash_purge.is_some()
                && self.other_trash_purge_of.iter().any(|id| id == profile_id))
            || self.composer.provider_is_in_use(profile_id)
    }

    fn harvest_removals(&mut self, now: SystemTime) {
        let state_directory = self.composer.state_directory();
        let mut over = Vec::new();
        for (id, removal) in &mut self.removals {
            let Some(result) = removal.work.as_mut().and_then(|work| work.take()) else {
                continue;
            };
            removal.work = None;
            let failed = match result {
                Ok(Ok(())) => {
                    over.push(id.clone());
                    continue;
                }
                Ok(Err(failed)) => failed,
                Err(panic) => {
                    crate::profile_removal::note_panic(&state_directory, &removal.order, &panic)
                }
            };
            let stamp = crate::profile_removal::order_stamp(&state_directory, id);
            match crate::profile_removal::read_order(&state_directory, id) {
                Some(order) if failed.noted && order.waits_for.is_none() => {
                    *removal = OpenRemoval::new(order);
                }
                _ => removal.failed_at = Some(stamp),
            }
        }
        for id in over {
            self.removals.remove(&id);
            self.forget_the_pause_of_a_removed(&id);
            self.timeline.push(
                constants::timeline::KIND_PROFILE,
                id,
                "profile removed: its sync state and its sign-in are gone",
                now,
            );
        }
    }

    /// Starts watching `path` for changes to the configuration the daemon
    /// was composed from. Live keys apply on the tick that notices the
    /// change; the rest are reported as restart-required in status.
    /// `loaded` is the stamp of the file taken before `applied` was read
    /// from it.
    pub fn watch_config(
        &mut self,
        path: &Path,
        applied: vapor_shared::config::VaporConfig,
        loaded: crate::config_reload::FileStamp,
    ) {
        let reloader = crate::config_reload::ConfigReloader::new(path, applied, loaded);
        let read = reloader.read_version();
        for slot in &mut self.slots {
            slot.runtime.attach_configuration(read.clone());
        }
        self.composer.configuration = Some(read);
        self.config_reloader = Some(reloader);
    }

    /// Restart-required keys changed since the daemon started.
    pub fn restart_required(&self) -> &[&'static str] {
        &self.restart_required
    }

    fn apply_config_changes(&mut self, now_inst: Instant) {
        let Some(reloader) = self.config_reloader.as_mut() else {
            return;
        };
        let Some((change, config)) = reloader.poll(now_inst) else {
            return;
        };
        use vapor_shared::constants::config as keys;
        self.config_generation += 1;
        let live_keys: Vec<String> = change.live.iter().map(|key| key.to_string()).collect();
        if change.live.iter().any(|key| {
            matches!(
                *key,
                keys::KEY_RESOURCE_LIMITS | keys::KEY_IDLE_BOOST | keys::KEY_PROFILES
            )
        }) {
            let budget = crate::resource_budget::EffectiveBudgetConfig::resolve(&config);
            let ceiling = budget.concurrent_transfers;
            // A profile composed later starts from the settings that
            // hold now, not from the ones the daemon started with.
            self.composer.concurrent_transfers = ceiling;
            self.shared_budget
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .replace_config(budget);
            for slot in &mut self.slots {
                slot.runtime.set_concurrent_transfers(ceiling);
            }
        }
        if change.live.contains(&keys::KEY_TRASH) {
            let settings = crate::trash::TrashSettings::resolve(&config);
            self.composer.trash_settings = settings;
            for slot in &mut self.slots {
                slot.runtime.configure_trash(settings);
            }
        }
        if change.live.iter().any(|key| {
            matches!(
                *key,
                keys::KEY_USE_GITIGNORE
                    | keys::KEY_USE_VAPORIGNORE
                    | keys::KEY_PRE_IGNORE_RULES
                    | keys::KEY_POST_IGNORE_RULES
            )
        }) {
            let options = EventPathFilterOptions::from_config(&config);
            self.composer.filter_options = options.clone();
            // Every filter a profile holds is in this map, and so is
            // the filter of a profile that waits for its local root: it
            // is composed again with the filter of its folder, which
            // must hold the rules of now.
            for filter in self.composer.filters_by_root.values() {
                filter.replace_options(options.clone());
            }
        }
        if change.live.contains(&keys::KEY_TIMELINE_LIMIT) {
            self.set_timeline_limit(config.timeline_limit);
        }
        if change.live.contains(&keys::KEY_USER_ACTIVITY) {
            self.user_activity.set(config.user_activity);
            logging::info(
                "Applied the user activity setting",
                &[
                    (
                        "setting",
                        config.user_activity.as_config_value().to_string(),
                    ),
                    ("effect", self.user_activity.effect().to_string()),
                ],
            );
        }
        if change.live.contains(&keys::KEY_KEEP_AWAKE)
            && let Some(awake) = &mut self.awake_for_files
        {
            awake.set_on(config.keep_awake);
        }
        if !live_keys.is_empty() {
            logging::info(
                "Applied a live configuration change",
                &[("keys", live_keys.join(","))],
            );
            self.timeline.push(
                constants::timeline::KIND_CONFIG,
                constants::timeline::INSTALL_PROFILE_ID,
                format!("applied live settings: {}", live_keys.join(", ")),
                self.clock.now_system(),
            );
        }
        // A change of the profile set applies now: a profile that was
        // added or enabled is composed, one that was removed or
        // disabled ends, a new name is taken, and a profile with other
        // folders, another provider, or another mode ends and is
        // composed again.
        let scope_keys = [
            keys::KEY_PROFILES,
            keys::KEY_LOCAL_ROOT,
            keys::KEY_CLOUD_ROOT,
            keys::KEY_PROVIDER,
            keys::KEY_SYNC_MODE,
        ];
        if change.live.iter().any(|key| scope_keys.contains(key)) {
            let set = crate::profiles::resolve_profile_set_from(&config);
            let now = self.clock.now_system();
            self.reshape_profiles(set, now);
        }
        for key in change.restart {
            if !self.restart_required.contains(&key) {
                self.restart_required.push(key);
            }
        }
        if !self.restart_required.is_empty() {
            logging::warning(
                "Configuration keys changed that take effect on the next daemon start",
                &[("keys", self.restart_required.join(","))],
            );
        }
    }

    /// Daemon-wide control channel (IPC): requests are broadcast to
    /// every profile on the next cycle.
    pub fn attach_control(&mut self, control: Arc<RuntimeControl>) {
        control.set_waker(self.tick_waker.clone());
        self.external_control = Some(control);
    }

    pub fn attach_status_publisher(&mut self, publisher: Arc<dyn StatusPublisher>) {
        publisher.publish(self.aggregate_status(self.clock.now_system()));
        self.status_publisher = Some(publisher);
    }

    /// From the next tick on, an app that listens hears of each change.
    pub fn attach_change_messages(&mut self, messages: Arc<dyn vapor_platform::AppMessages>) {
        self.change_messages = Some(crate::change_messages::ChangeMessages::new(messages));
    }

    pub fn profile_count(&self) -> usize {
        self.slots.len()
    }

    pub fn failed_profile_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.failed.is_some())
            .count()
    }

    /// Per-profile view for diagnostics: id, display
    /// name, sync mode, run state, mirror counters, conflicts.
    pub fn profile_summaries(&self) -> Vec<ProfileSummary> {
        self.slots
            .iter()
            .map(|slot| {
                let (mirror_reverts, mirror_deletes) = slot.runtime.mirror_counters();
                ProfileSummary {
                    id: slot.profile.id.clone(),
                    name: slot.profile.name.clone(),
                    provider_kind: slot.profile.provider_kind.clone(),
                    sync_mode: slot.profile.scope.sync_mode,
                    run_state: slot.runtime.app().snapshot().run_state,
                    failed_reason: slot.failed.clone(),
                    mirror_reverts,
                    mirror_deletes,
                    conflicts: slot.runtime.conflict_count(),
                }
            })
            .collect()
    }

    /// Direct access for composition tests.
    pub fn runtime_for(&mut self, profile_id: &str) -> Option<&mut DaemonRuntime> {
        self.slots
            .iter_mut()
            .find(|slot| slot.profile.id == profile_id)
            .map(|slot| &mut slot.runtime)
    }

    /// Purges the trash of every profile that has no runtime to do it:
    /// one that is disabled, one that is suspended, one that left
    /// `vapor.json`. Same cadence and same retention as a running
    /// profile's own purge, on a worker.
    fn purge_other_trash_if_due(&mut self, now: SystemTime) {
        if let Some(purged) = self.other_trash_purge.as_mut().and_then(|call| call.take()) {
            self.other_trash_purge = None;
            match purged {
                Ok((0, 0)) => {}
                Ok((purged, cloud_days)) => logging::info(
                    "Purged expired trash entries of profiles that do not run",
                    &[
                        ("purged", purged.to_string()),
                        ("cloud_days", cloud_days.to_string()),
                    ],
                ),
                Err(panic) => logging::warning(
                    "The trash purge failed; it runs again at the next interval",
                    &[("error", panic)],
                ),
            }
        }
        let settings = self.composer.trash_settings;
        if !settings.enabled || self.other_trash_purge.is_some() {
            return;
        }
        let now_inst = self.clock.now();
        let interval = Duration::from_secs(constants::trash::PURGE_INTERVAL_SECONDS);
        let due = self
            .last_other_trash_purge_inst
            .map(|last| now_inst.saturating_duration_since(last) >= interval)
            .unwrap_or(true);
        if !due {
            return;
        }
        self.last_other_trash_purge_inst = Some(now_inst);
        // A runtime that still ends can still discard, delete, or take
        // room in its trash.
        let ending: Vec<String> = self
            .retiring
            .iter()
            .filter(|(_, handle)| !handle.is_finished())
            .map(|(profile, _)| profile.id.clone())
            .collect();
        let running: Vec<(String, Option<PathBuf>)> = self
            .slots
            .iter()
            .filter(|slot| slot.failed.is_none())
            .map(|slot| &slot.profile)
            .chain(
                self.retiring
                    .iter()
                    .filter(|(profile, _)| ending.contains(&profile.id))
                    .map(|(profile, _)| profile),
            )
            .map(|profile| (profile.id.clone(), profile.scope.local_root.clone()))
            .collect();
        // A slot that waits for its local folder can run an inert
        // runtime, whose provider purges nothing.
        let purged: Vec<&(String, PathBuf)> = self
            .cloud_folders
            .iter()
            .filter(|(id, _)| {
                !ending.contains(id)
                    && !self.removals.contains_key(id)
                    && !self.slots.iter().any(|slot| {
                        slot.profile.id == *id
                            && slot.failed.is_none()
                            && slot.missing_root.is_none()
                    })
            })
            .collect();
        self.other_trash_purge_of = purged.iter().map(|(id, _)| id.clone()).collect();
        let cloud_folders: Vec<(PathBuf, PathBuf)> = purged
            .iter()
            .map(|(id, cloud_folder)| (cloud_folder.clone(), self.composer.database_path(id)))
            .collect();
        let local = crate::trash::purge_other_profiles_job(
            self.composer.trash_directory(),
            self.local_roots.clone(),
            self.composer.volume_trash_id.clone(),
            running,
            settings.retention,
            now,
        );
        let retention = settings.retention;
        self.other_trash_purge = Some(crate::provider_jobs::ProviderCall::start(
            &self.provider_call_mode(),
            "trash-purge",
            move || (local(), purge_cloud_trashes(&cloud_folders, retention, now)),
        ));
    }

    /// Ticks every live profile once. Panics and repeated errors
    /// suspend only the offending profile.
    pub fn tick_all(&mut self, now: SystemTime) -> MultiTickReport {
        let began = self.clock.now();
        let (control_forwarded, pause_is_asked) = self.forward_external_control();
        self.kept_pause
            .keep(&self.paused, pause_is_asked, self.clock.now());
        if let Some(external) = &self.external_control {
            external.answer_the_pause(self.kept_pause.problem());
        }
        self.apply_config_changes(self.clock.now());
        // While a writer has the settings empty, no profile is composed
        // from the ones of before: the user may have resumed it for the
        // ones that come.
        let settings_are_there = self
            .config_reloader
            .as_ref()
            .is_none_or(|reloader| !reloader.waits_for_the_file());
        if settings_are_there {
            self.compose_after_retirements(now);
            self.retry_missing_roots_if_due(now);
            self.retry_suspended_profiles(now);
        }
        self.purge_other_trash_if_due(now);
        self.composer.forget_ended_polls();
        self.carry_out_removals(now);
        if settings_are_there {
            self.look_again_at_held_neighbours(now);
        }
        // A profile composed since the last tick is judged before it
        // ticks, from the folders that its last run recorded.
        self.hold_profiles_whose_cloud_roots_hold_each_other(now);
        self.set_the_speed_of_a_first_sync();

        let mut report = MultiTickReport::default();
        let now_inst = self.clock.now();
        for slot in &mut self.slots {
            if slot.failed.is_some() {
                report.failed_profiles += 1;
                continue;
            }
            // The wait a profile starts from when it is suspended now.
            let attempts = slot.relapse.map_or(0, |relapse| relapse.attempts);
            slot.runtime.note_begin_of_ticks(began);
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.runtime.tick(now)));
            match outcome {
                Ok(Ok(tick_report)) => {
                    slot.consecutive_tick_errors = 0;
                    if slot
                        .relapse
                        .is_some_and(|relapse| now_inst >= relapse.forgiven_at)
                    {
                        slot.relapse = None;
                    }
                    report.ticked_profiles += 1;
                    report.any_pending_work |= slot.runtime.profile_has_pending_work(&tick_report);
                }
                Ok(Err(error)) => {
                    slot.consecutive_tick_errors += 1;
                    logging::error(
                        "Profile tick failed",
                        &[
                            ("profile_id", slot.profile.id.clone()),
                            ("error", format!("{error:?}")),
                            (
                                "consecutive_failures",
                                slot.consecutive_tick_errors.to_string(),
                            ),
                        ],
                    );
                    // A tick whose writes the database did not take
                    // left the runtime ahead of the database. One such
                    // tick ends the runtime: the profile is composed
                    // again from the database, and its first scan finds
                    // what the lost tick had queued.
                    let not_saved = matches!(error, DaemonRuntimeError::TickNotSaved(_));
                    if not_saved
                        || slot.consecutive_tick_errors >= MAX_CONSECUTIVE_PROFILE_TICK_ERRORS
                    {
                        let cause = if not_saved {
                            "a tick the state database did not save"
                        } else {
                            "repeated tick failures"
                        };
                        self.timeline.push(
                            constants::timeline::KIND_PROFILE,
                            slot.profile.id.clone(),
                            format!("profile suspended after {cause}"),
                            now,
                        );
                        suspend_profile(slot, format!("{cause}: {error:?}"), &self.tick_waker);
                        slot.runtime_retry = Some(RuntimeRetry {
                            attempts,
                            at: now_inst + suspended_profile_retry_delay(attempts),
                        });
                        report.failed_profiles += 1;
                    }
                }
                Err(panic) => {
                    let reason = panic_message(panic);
                    self.timeline.push(
                        constants::timeline::KIND_PROFILE,
                        slot.profile.id.clone(),
                        format!("profile suspended after panic: {reason}"),
                        now,
                    );
                    suspend_profile(slot, format!("panicked: {reason}"), &self.tick_waker);
                    slot.runtime_retry = Some(RuntimeRetry {
                        attempts,
                        at: now_inst + suspended_profile_retry_delay(attempts),
                    });
                    report.failed_profiles += 1;
                }
            }
        }

        // A local root that came back, or that the user reattached, is
        // a folder the running watch may not follow: a watch on the
        // folder itself (inotify) stays with the old one. New watchers
        // start before the old ones go, so no event falls in between.
        let mut local_root_changed = false;
        for slot in &mut self.slots {
            local_root_changed |= slot.runtime.take_local_root_changed();
        }
        if local_root_changed && self.watchers_enabled {
            logging::info(
                "A local root is back; starting the filesystem watchers again",
                &[],
            );
            let watchers = start_deduplicated_watchers(&mut self.slots, &self.tick_waker);
            self._watchers = watchers;
        }
        self.compose_again_where_the_local_path_leads_elsewhere(now);
        self.hold_profiles_whose_cloud_roots_hold_each_other(now);

        let now_inst = self.clock.now();
        let awake_changed = self.awake_for_files.as_mut().is_some_and(|awake| {
            let wanted = (self.slots.iter()).any(|slot| slot.wants_the_device_awake(now_inst));
            awake.update(wanted, now_inst, || {
                self.composer.metrics_sampler.sample().on_battery
            })
        });
        // Publish a fresh status snapshot only when something observable
        // could have changed: building one runs per-profile SQL (depths,
        // failed counts, diagnostics rows), which a fully idle daemon
        // must not pay on every 1 Hz wakeup. Busy ticks (plus one
        // trailing tick so final counts land), control requests,
        // per-slot state flips, and a slow heartbeat for anything the
        // fingerprint misses all mark it stale.
        if let Some(publisher) = self.status_publisher.as_ref() {
            let slot_states: Vec<SlotStateFingerprint> = self
                .slots
                .iter()
                .map(|slot| slot_state_fingerprint(slot, now))
                .collect();
            let heartbeat_due = self
                .last_status_publish_inst
                .map(|last| {
                    now_inst.saturating_duration_since(last)
                        >= Duration::from_secs(
                            constants::engine::STATUS_REPUBLISH_HEARTBEAT_SECONDS,
                        )
                })
                .unwrap_or(true);
            // Work in flight changes the counts at every tick. Those
            // are published a few times a second; everything else that
            // can change is published at once, and so is the tick
            // after the work ended, where the final counts land.
            let busy_due = self
                .last_status_publish_inst
                .map(|last| {
                    now_inst.saturating_duration_since(last)
                        >= Duration::from_millis(constants::engine::STATUS_BUSY_REPUBLISH_MILLIS)
                })
                .unwrap_or(true);
            let work_ended = self.last_any_pending_work && !report.any_pending_work;
            let entry = self.timeline.last_sequence();
            let moves = report.any_pending_work || entry != self.last_published_entry;
            let stale = (moves && busy_due)
                || work_ended
                || control_forwarded
                || heartbeat_due
                || awake_changed
                || self.slots.iter().any(|slot| slot.round.is_over(now_inst))
                || slot_states != self.last_published_slot_states
                || self.config_generation != self.last_published_config_generation;
            if stale {
                let mut status = self.aggregate_status(now);
                let runs_fast = self
                    .shared_budget
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .first_sync_runs();
                for (slot, row) in self.slots.iter_mut().zip(&mut status.profiles) {
                    row.round = slot.look_at_the_round(row, now_inst, now);
                    if let Some(round) = &mut row.round {
                        round.full_speed = runs_fast
                            && round.first
                            && slot.failed.is_none()
                            && slot.round.advances(now_inst)
                            && slot.runtime.work_can_go_on()
                            && slot.runtime.first_sync_takes_full_speed()
                            && !slot.runtime.is_slowed(now);
                    }
                }
                if let Some(messages) = &mut self.change_messages {
                    messages.look(&status, self.config_generation, now_inst);
                }
                publisher.publish(status);
                self.last_status_publish_inst = Some(now_inst);
                self.last_published_slot_states = slot_states;
                self.last_published_config_generation = self.config_generation;
                self.last_published_entry = entry;
            }
        }
        if let Some(messages) = &mut self.change_messages {
            messages.send_due(self.timeline.last_sequence(), now_inst);
        }
        self.last_any_pending_work = report.any_pending_work;
        self.count_the_tick(now);
        report
    }

    /// Runs the multi-profile tick loop until shutdown. A broken profile
    /// never takes the daemon down, and neither do all of them.
    pub fn run_forever(&mut self) -> Result<(), DaemonRuntimeError> {
        // Let a shutdown signal wake the loop out of its idle sleep so
        // `vapor stop` / SIGTERM exits promptly instead of waiting out a
        // full idle interval.
        crate::runtime::register_shutdown_waker(self.tick_waker.clone());
        let mut reported_all_suspended = false;
        while !is_shutdown_requested() {
            let report = self.tick_all(self.clock.now_system());
            match self.all_suspended() {
                // Every profile is suspended by a runtime failure. Each
                // is composed again with a backoff, so the daemon stays
                // up: an exit would hand a failure that clears on its
                // own (a full disk, a locked database) to the crash-loop
                // guard, which gives up after a few restarts.
                Some(AllSuspended::AtRuntime) if !reported_all_suspended => {
                    reported_all_suspended = true;
                    logging::error(
                        "Every profile is suspended after a runtime failure; each is tried again with a backoff",
                        &[],
                    );
                }
                // Every profile is misconfigured: exiting would only feed
                // the crash-loop guard and hide the reason. Stay up on the
                // idle cadence so `vapor status` can name what to fix.
                Some(AllSuspended::AtComposition) if !reported_all_suspended => {
                    reported_all_suspended = true;
                    logging::warning(
                        "Every profile is suspended by its configuration; serving status \
                         only until the configuration is fixed",
                        &[],
                    );
                }
                // Every profile waits for a sync root that is not there:
                // nothing to fix, nothing to restart. The profiles are
                // composed again when their roots return.
                Some(AllSuspended::WaitingForRoots) if !reported_all_suspended => {
                    reported_all_suspended = true;
                    logging::info(
                        "Every profile is waiting for its local root; serving status until one returns",
                        &[],
                    );
                }
                Some(_) | None => {}
            }
            if reported_all_suspended && self.all_suspended().is_none() {
                reported_all_suspended = false;
            }
            // A profile that waits for the end of a runtime is composed
            // by a tick, and the thread that ends the runtime wakes the
            // loop a moment before it is over.
            let composes_soon = self
                .awaiting_retirement
                .iter()
                .any(|profile| !self.removals.contains_key(&profile.id));
            let wait = if report.any_pending_work || composes_soon {
                self.tick_interval
            } else {
                self.idle_tick_interval
            };
            let message_in = self
                .change_messages
                .as_ref()
                .and_then(|messages| messages.rest(self.clock.now()));
            self.tick_waker
                .wait_timeout(message_in.map_or(wait, |message_in| message_in.min(wait)));
        }
        // Before the stop, which also waits for a profile that is on its way
        // out, with the watch of its cloud folder.
        vapor_platform::fs_watch::keep_watches();
        let flushed = self.stop_every_profile();
        logging::info(
            "Received shutdown signal; exiting multi-profile runtime loop cleanly",
            &[("intents_flushed", flushed.to_string())],
        );
        Ok(())
    }

    /// The stop of the daemon: flushes each profile, and waits for the
    /// workers of every runtime until one deadline. Returns the number
    /// of intents flushed.
    fn stop_every_profile(&mut self) -> usize {
        let mut flushed = 0usize;
        let now = self.clock.now_system();
        // One wait for the compared deletions of every profile: each
        // profile stops them first, and all wait for one deadline.
        let deadline = Instant::now()
            + Duration::from_secs(constants::engine::STOP_WAITS_FOR_DELETIONS_SECONDS);
        for slot in &mut self.slots {
            if slot.failed.is_some() {
                continue;
            }
            match catch_unwind(AssertUnwindSafe(|| {
                slot.runtime.flush_and_stop_deletions(now)
            })) {
                Ok(Ok(count)) => flushed += count,
                Ok(Err(error)) => logging::warning(
                    "Shutdown flush failed for a profile; its pending changes wait for the startup reconcile",
                    &[
                        ("profile_id", slot.profile.id.clone()),
                        ("error", format!("{error:?}")),
                    ],
                ),
                Err(_) => logging::warning(
                    "Shutdown flush panicked for a profile; its pending changes wait for the startup reconcile",
                    &[("profile_id", slot.profile.id.clone())],
                ),
            }
        }
        for slot in &mut self.slots {
            if slot.failed.is_some() {
                continue;
            }
            match catch_unwind(AssertUnwindSafe(|| {
                slot.runtime.end_compared_deletions(deadline)
            })) {
                Ok(Ok(())) => {}
                Ok(Err(error)) => logging::warning(
                    "Could not store the work that the deletions of a profile left at the stop; their comparison is lost",
                    &[
                        ("profile_id", slot.profile.id.clone()),
                        ("error", format!("{error:?}")),
                    ],
                ),
                Err(_) => logging::warning(
                    "The wait for the deletions of a profile panicked at the stop; their comparison is lost",
                    &[("profile_id", slot.profile.id.clone())],
                ),
            }
        }
        // A profile that ended on its own thread, and a profile that was
        // suspended, store the work of their workers on their thread; the
        // stop waits for them until the same deadline.
        let retiring: Vec<_> = std::mem::take(&mut self.retiring)
            .into_iter()
            .map(|(_, handle)| handle)
            .chain(
                self.slots
                    .iter_mut()
                    .filter_map(|slot| slot.workers_end.take()),
            )
            .collect();
        if !retiring.is_empty() {
            let (all_ended, ended) = std::sync::mpsc::channel::<()>();
            let joins = std::thread::Builder::new()
                .name("vapor-profile-retire-wait".to_string())
                .spawn(move || {
                    for handle in retiring {
                        let _ = handle.join();
                    }
                    let _ = all_ended.send(());
                });
            if joins.is_ok() {
                let _ = ended.recv_timeout(deadline.saturating_duration_since(Instant::now()));
            }
        }
        flushed
    }

    /// `Some` when no profile can do any work. Which kind decides whether
    /// the daemon exits (runtime failures) or keeps serving status
    /// (configuration failures); a mix counts as runtime.
    pub fn all_suspended(&self) -> Option<AllSuspended> {
        if self.slots.is_empty() || self.slots.iter().any(|slot| slot.failed.is_none()) {
            return None;
        }
        if self.slots.iter().all(|slot| slot.missing_root.is_some()) {
            Some(AllSuspended::WaitingForRoots)
        } else if self.slots.iter().all(|slot| slot.failed_at_composition) {
            Some(AllSuspended::AtComposition)
        } else {
            Some(AllSuspended::AtRuntime)
        }
    }

    /// Takes up the pause of before the start, and keeps each later one in
    /// the state directory. A profile that is there starts paused.
    pub fn keep_the_pause_in(&mut self, state_directory: &Path) {
        let (kept, mut paused) = KeptPause::read(state_directory);
        if let Some(problem) = kept.problem() {
            logging::warning(
                "The pause cannot be read; every profile is paused until the user resumes",
                &[("reason", problem.to_string())],
            );
        }
        // A daemon that was killed did not take these out.
        for id in self.removals.keys() {
            if !self.profiles_with_no_row().any(|known| known == *id) {
                paused.profiles.remove(id);
            }
        }
        for slot in &self.slots {
            if paused.all || paused.profiles.contains(&slot.profile.id) {
                slot.control.request_pause();
            }
        }
        (self.kept_pause, self.paused) = (kept, paused);
    }

    /// Hands pending external control requests on: one with no profile
    /// to every profile, one that names a profile to that profile.
    /// Returns whether any request was forwarded (a status-publish
    /// trigger), and whether a pause or a resume was one of them.
    fn forward_external_control(&mut self) -> (bool, bool) {
        let Some(external) = self.external_control.as_ref() else {
            return (false, false);
        };
        let pause = external.take_pause_request();
        let reconcile = external.take_reconcile_request();
        let sign_in_changed = external.take_sign_in_change();
        let for_profile = external.take_profile_requests();
        let now_inst = self.clock.now();
        if let Some(pause) = pause {
            // The whole daemon was just paused or resumed: what was
            // said about single profiles before no longer holds.
            self.paused = Paused {
                all: pause,
                ..Paused::default()
            };
        }
        for slot in &mut self.slots {
            match pause {
                Some(true) => slot.control.request_pause(),
                Some(false) => slot.control.request_resume(),
                None => {}
            }
            if reconcile {
                slot.control.request_reconcile();
            }
            if sign_in_changed {
                slot.note_sign_in_change(now_inst);
            }
        }
        for (profile, request) in &for_profile {
            match request {
                ControlRequest::Pause => {
                    self.paused.profiles.insert(profile.clone());
                }
                ControlRequest::Resume => {
                    if self.paused.all {
                        // One profile leaves a pause of the whole
                        // daemon: the others stay paused, by name.
                        self.paused.all = false;
                        self.paused.profiles = self
                            .slots
                            .iter()
                            .map(|slot| slot.profile.id.clone())
                            .chain(self.profiles_with_no_row())
                            .collect();
                    }
                    self.paused.profiles.remove(profile);
                }
                ControlRequest::Reconcile | ControlRequest::SignInChanged => {}
            }
            if let Some(slot) = self
                .slots
                .iter_mut()
                .find(|slot| &slot.profile.id == profile)
            {
                match request {
                    ControlRequest::Pause => slot.control.request_pause(),
                    ControlRequest::Resume => slot.control.request_resume(),
                    ControlRequest::Reconcile => slot.control.request_reconcile(),
                    ControlRequest::SignInChanged => slot.note_sign_in_change(now_inst),
                }
            }
        }
        let pause_is_asked = pause.is_some()
            || for_profile.iter().any(|(_, request)| {
                matches!(request, ControlRequest::Pause | ControlRequest::Resume)
            });
        let is_forwarded =
            pause_is_asked || reconcile || sign_in_changed || !for_profile.is_empty();
        (is_forwarded, pause_is_asked)
    }

    /// A profile that gets the id later is another one. One that has it now
    /// keeps what the user said about it.
    fn forget_the_pause_of_a_removed(&mut self, id: &str) {
        let is_known = self.slots.iter().any(|slot| slot.profile.id == id)
            || self.profiles_with_no_row().any(|known| known == id);
        if !is_known && self.paused.profiles.remove(id) {
            self.kept_pause.keep(&self.paused, false, self.clock.now());
        }
    }

    /// The profiles of the configuration that no row of the status shows: one
    /// that is disabled, and one that ends to take its new settings.
    fn profiles_with_no_row(&self) -> impl Iterator<Item = String> {
        let ending = self.awaiting_retirement.iter().map(|profile| &profile.id);
        ending.chain(&self.disabled_profiles).cloned()
    }

    /// Whether the daemon could not end the removal of an earlier profile
    /// with this id.
    fn waits_for_a_removal_that_failed(&self, profile_id: &str) -> bool {
        self.removals
            .get(profile_id)
            .is_some_and(|removal| removal.failed_at.is_some())
    }

    /// Why a profile of the configuration does not run and has no row in
    /// the status: an entry that the daemon skips, or an id that a
    /// removal still holds.
    fn problems(&self) -> Vec<String> {
        let held = self
            .awaiting_retirement
            .iter()
            .filter(|profile| self.waits_for_a_removal_that_failed(&profile.id))
            .map(|profile| crate::profile_removal::removal_open_message(&profile.id));
        self.config_problems.iter().cloned().chain(held).collect()
    }

    /// One status snapshot for the whole daemon: the most
    /// conservative run state wins, totals aggregate across profiles,
    /// and each profile contributes a status row plus a bounded slice
    /// of per-intent diagnostics.
    fn aggregate_status(&self, now: SystemTime) -> DaemonStatusSnapshot {
        /// Per-response bound on diagnostics rows: recency beats
        /// completeness in a status payload.
        const DIAGNOSTICS_ROW_CAP: usize = 100;

        let mut worst: Option<&ProfileSlot> = None;
        for slot in &self.slots {
            let candidate_rank = run_state_rank(slot_effective_run_state(slot));
            let current_rank = worst
                .map(|w| run_state_rank(slot_effective_run_state(w)))
                .unwrap_or(-1);
            if candidate_rank > current_rank {
                worst = Some(slot);
            }
        }
        let Some(worst) = worst else {
            // No profile: the daemon is up and syncs nothing. Either
            // nothing is set up yet, or the file has something to fix.
            let problems = self.problems();
            let (run_state, run_reason) = if let Some(first) = self
                .awaiting_retirement
                .iter()
                .find(|profile| !self.waits_for_a_removal_that_failed(&profile.id))
            {
                // The one profile ended to take its new settings, and
                // it is composed again in a moment.
                (
                    RunState::Starting,
                    format!("profile `{}` starts again with its new settings", first.id),
                )
            } else if !problems.is_empty() {
                (RunState::Error, problems.join("; "))
            } else if let Some(first) = self.disabled_profiles.first() {
                // Set up, and switched off: `vapor init` has nothing
                // to do here, and the way on is another command.
                (
                    RunState::Unconfigured,
                    format!(
                        "every profile is disabled ({}); start one with `vapor profiles enable {first}`",
                        self.disabled_profiles.join(", ")
                    ),
                )
            } else {
                (
                    RunState::Unconfigured,
                    "no sync profile yet; set Vapor up with `vapor init`".to_string(),
                )
            };
            return DaemonStatusSnapshot {
                run_state: run_state.wire_name().to_string(),
                run_reason,
                throttle_state: ThrottleState::Idle,
                provider: "none".to_string(),
                throttle_reason: "no sync profile to throttle".to_string(),
                pause_problem: self.kept_pause.problem().map(str::to_string),
                profiles_with_no_row: self.profiles_with_no_row().collect(),
                ..DaemonStatusSnapshot::default()
            };
        };

        let mut snapshot = DaemonStatusSnapshot::from_app(worst.runtime.app());
        // A suspended or parked profile runs on an inert stand-in that
        // never ticks: name its configured provider, and take the
        // throttle from a profile that is actually running.
        snapshot.provider = worst.profile.provider_kind.clone();
        if let Some(live) = self.slots.iter().find(|slot| slot.failed.is_none()) {
            let live_snapshot = DaemonStatusSnapshot::from_app(live.runtime.app());
            snapshot.throttle_state = live_snapshot.throttle_state;
            snapshot.throttle_reason = live_snapshot.throttle_reason;
        }
        snapshot.pause_problem = self.kept_pause.problem().map(str::to_string);
        snapshot.profiles_with_no_row = self.profiles_with_no_row().collect();
        snapshot.restart_required = (!self.restart_required.is_empty()).then(|| {
            format!(
                "{} changed; restart the daemon to apply (vapor service restart)",
                self.restart_required.join(", ")
            )
        });
        snapshot.keeps_awake = (self.awake_for_files.as_ref()).is_some_and(|awake| awake.is_held());
        snapshot.run_state = slot_effective_run_state(worst).wire_name().to_string();
        snapshot.resources = self
            .slots
            .iter()
            .find_map(|slot| slot.runtime.resources_status());
        if self.slots.len() > 1 {
            let live = self.slots.iter().filter(|s| s.failed.is_none()).count();
            snapshot.throttle_reason = format!(
                "{} of {} profiles active; {}",
                live,
                self.slots.len(),
                snapshot.throttle_reason
            );
        }

        let per_profile_cap = (DIAGNOSTICS_ROW_CAP / self.slots.len().max(1)).max(10);
        let mut daemon_reconcile = crate::runtime::ReconcileStatus::Idle;
        for slot in &self.slots {
            // A file that keeps failing is not work in progress: it is
            // counted apart, and named with its reason.
            let blocked = slot.runtime.state_db().blocked_depth().unwrap_or(0) as u64;
            let queued =
                (slot.runtime.state_db().queue_depth().unwrap_or(0) as u64).saturating_sub(blocked);
            let failed = slot.runtime.state_db().failed_depth().unwrap_or(0) as u64;
            let room = constants::state::STATUS_BLOCKED_FILES_MAX
                .saturating_sub(snapshot.blocked_files.len());
            if blocked > 0 && room > 0 {
                let rows = slot
                    .runtime
                    .state_db()
                    .blocked_intents(room)
                    .unwrap_or_default();
                snapshot
                    .blocked_files
                    .extend(rows.into_iter().map(|intent| {
                        vapor_ipc::BlockedFile {
                            profile_id: slot.profile.id.clone(),
                            path: intent.path.to_string_lossy().into_owned(),
                            action: intent.kind.wire_action().to_string(),
                            attempts: intent.tries(),
                            next_attempt_ms: (!intent
                                .last_error
                                .as_deref()
                                .is_some_and(crate::state_db::is_unknown_rules_mark))
                            .then(|| {
                                intent
                                    .available_at
                                    .duration_since(SystemTime::UNIX_EPOCH)
                                    .map(|since| since.as_millis() as u64)
                                    .unwrap_or(0)
                            }),
                            reason: intent.last_error.unwrap_or_default(),
                        }
                    }));
            }
            let decisions = slot
                .runtime
                .state_db()
                .decisions_tally()
                .unwrap_or_default();
            let (reverts, deletes) = slot.runtime.mirror_counters();
            let reconcile = slot.runtime.reconcile_status();
            let writer_wait = slot.runtime.writer_wait(now);
            let (other_volume_folder_count, other_volume_folders) =
                slot.runtime.other_volume_folders();
            let reason = suspension_reason(slot)
                .unwrap_or_else(|| slot.runtime.app().snapshot().reason.clone());
            let run_state = slot_effective_run_state(slot);
            let refused_folder = (run_state == RunState::Error)
                .then(|| {
                    let scope = &slot.profile.scope;
                    let provider = slot.runtime.app().provider();
                    let cloud = provider.root_on_this_device(&scope.cloud_root);
                    // A runtime knows the folder with its links resolved, as
                    // the reason names it. A profile that waits has none.
                    let local = slot.runtime.sync_scope().local_root.as_deref();
                    refused_folder(
                        &reason,
                        local.or(scope.local_root.as_deref()),
                        (&scope.cloud_root, cloud.ok().flatten().as_deref()),
                    )
                })
                .flatten();
            snapshot.profiles.push(vapor_ipc::ProfileStatus {
                id: slot.profile.id.clone(),
                name: slot.profile.name.clone(),
                provider: slot.profile.provider_kind.clone(),
                sync_mode: slot.profile.scope.sync_mode.as_config_value().to_string(),
                run: vapor_ipc::StateReason {
                    state: run_state.wire_name().to_string(),
                    reason,
                },
                refused_folder,
                reconcile: vapor_ipc::ReconcileStatus {
                    state: reconcile.label().to_string(),
                    detail: reconcile.detail(now),
                },
                queued,
                failed,
                blocked,
                decisions: decisions.open,
                decisions_revision: decisions.revision,
                mirror: vapor_ipc::MirrorCounts { reverts, deletes },
                round: None,
                suspended: slot.failed.is_some(),
                sign_in_required: slot.runtime.sign_in_required(),
                local_root_unknown: slot.runtime.local_root_unknown().is_some(),
                local_root_full: slot
                    .runtime
                    .local_root_unknown()
                    .is_some_and(|unknown| unknown.full),
                // The inert stand-in of a profile that does not run knows
                // neither.
                unread_rules: slot
                    .failed
                    .is_none()
                    .then(|| slot.runtime.folders_with_unread_rules(blocked))
                    .flatten(),
                cloud_unreachable: slot
                    .failed
                    .is_none()
                    .then(|| slot.runtime.cloud_unreachable()),
                ignored_paths: slot.runtime.ignored_paths(),
                other_volume_folder_count,
                other_volume_folders,
                waiting_for_writer: writer_wait.clone(),
                requests: slot
                    .runtime
                    .app()
                    .provider()
                    .request_counts()
                    .into_iter()
                    .map(|count| vapor_ipc::RequestCount {
                        kind: count.kind.wire_name().to_string(),
                        sent: count.sent,
                        rate_limited: count.rate_limited,
                        failed: count.failed,
                    })
                    .collect(),
                small_lanes: slot.runtime.app().small_lane_width().map(|lanes| {
                    vapor_ipc::SmallLanes {
                        width: lanes.width as u64,
                        floor: lanes.floor as u64,
                        cap: lanes.cap as u64,
                    }
                }),
                // A profile that does not run has an inert stand-in
                // whose throttle says nothing.
                throttle: slot.failed.is_none().then(|| {
                    let live = DaemonStatusSnapshot::from_app(slot.runtime.app());
                    vapor_ipc::StateReason {
                        state: live.throttle_state.wire_name().to_string(),
                        reason: live.throttle_reason,
                    }
                }),
            });
            daemon_reconcile = daemon_reconcile.more_active(reconcile);
            snapshot.queued += queued;
            snapshot.failed += failed;
            snapshot.blocked += blocked;
            snapshot.decisions += decisions.open;
            snapshot.mirror.reverts += reverts;
            snapshot.mirror.deletes += deletes;
            snapshot.waiting_for_writer.local += writer_wait.local;
            snapshot.waiting_for_writer.cloud += writer_wait.cloud;
            snapshot.suppressed_echoes += slot.runtime.loop_suppression_count();
            snapshot.dropped_events += slot.runtime.dropped_incoming_event_count();

            if snapshot.work_items.len() < DIAGNOSTICS_ROW_CAP {
                let remaining = DIAGNOSTICS_ROW_CAP - snapshot.work_items.len();
                let rows =
                    slot.runtime
                        .work_items(&slot.profile.id, per_profile_cap.min(remaining), now);
                if rows.len() == per_profile_cap.min(remaining) && queued > rows.len() as u64 {
                    snapshot.diagnostics_truncated = true;
                }
                snapshot.work_items.extend(rows);
            } else {
                snapshot.diagnostics_truncated = true;
            }
        }
        snapshot.reconcile = vapor_ipc::ReconcileStatus {
            state: daemon_reconcile.label().to_string(),
            detail: daemon_reconcile.detail(now),
        };
        snapshot.run_reason = daemon_run_reason(&snapshot.profiles, &snapshot.run_state)
            .unwrap_or(snapshot.run_reason);
        // An entry that the daemon skips has no row. It counts as a
        // profile that cannot run does, and the reason names it also
        // next to such a profile. With no profile the reason has it.
        let problems = self.problems();
        if !problems.is_empty() && !snapshot.profiles.is_empty() {
            let error = RunState::Error.wire_name();
            let mut reason = problems.join("; ");
            if snapshot.run_state == error && !snapshot.run_reason.is_empty() {
                reason = format!("{}; {reason}", snapshot.run_reason);
            }
            snapshot.run_state = error.to_string();
            snapshot.run_reason = reason;
        }
        snapshot
    }
}

/// The reason that explains the daemon-wide run state: a suspended
/// profile names itself first, otherwise the first profile in the
/// daemon-wide state that gives a reason.
fn daemon_run_reason(profiles: &[vapor_ipc::ProfileStatus], state: &str) -> Option<String> {
    profiles
        .iter()
        .find(|profile| profile.suspended && !profile.run.reason.is_empty())
        .or_else(|| {
            profiles
                .iter()
                .find(|profile| profile.run.state == state && !profile.run.reason.is_empty())
        })
        .map(|profile| profile.run.reason.clone())
}

/// The reason that the status gives for a suspended profile, also
/// while its next start waits for the workers of its earlier run.
fn suspension_reason(slot: &ProfileSlot) -> Option<String> {
    let suspension = slot.failed.as_ref()?;
    Some(if slot.waits_for_its_workers {
        format!("{suspension}; it starts again once the work of its earlier run ends")
    } else {
        suspension.clone()
    })
}

/// The sync folder that `reason` says the system does not let Vapor read.
/// `cloud` is the cloud root as the settings have it, and its folder when it
/// is on a disk.
fn refused_folder(
    reason: &str,
    local: Option<&Path>,
    cloud: (&str, Option<&Path>),
) -> Option<vapor_ipc::RefusedFolder> {
    let refusal = vapor_platform::fs_ops::Refusal::hinted_in(reason)?;
    let is_the_cloud = reason.contains(&format!("cloud root {}", cloud.0));
    let path = if is_the_cloud { cloud.1 } else { local }?;
    Some(vapor_ipc::RefusedFolder {
        path: path.display().to_string(),
        by: refusal.wire_name().to_string(),
    })
}

fn slot_effective_run_state(slot: &ProfileSlot) -> RunState {
    if slot.failed.is_some() {
        RunState::Error
    } else {
        slot.runtime.app().snapshot().run_state
    }
}

fn run_state_rank(state: RunState) -> i32 {
    match state {
        RunState::Running => 0,
        RunState::Starting => 1,
        RunState::Paused => 2,
        RunState::Error => 3,
        // A profile is never unconfigured; the daemon with no profile is.
        RunState::Unconfigured => 0,
    }
}

fn suspend_profile(slot: &mut ProfileSlot, reason: String, waker: &Arc<TickWaker>) {
    logging::error(
        "Suspending failed profile; other profiles keep running",
        &[
            ("profile_id", slot.profile.id.clone()),
            ("reason", reason.clone()),
        ],
    );
    // Reclaim the shared-workgate permits the suspended runtime holds so
    // healthy profiles are not starved of concurrency for the process
    // lifetime. Best-effort: guarded against a panic in the post-panic
    // suspension path (the runtime may be half-mutated).
    let _ = catch_unwind(AssertUnwindSafe(|| slot.runtime.abort_and_release()));
    slot.runtime.leave_the_shared_rules();
    slot.failed = Some(reason);
    // A worker that acts in the cloud goes on after the suspension, and
    // its provider holds the record of what it does. No part of the
    // runtime runs for it: a thread waits for the workers and stores
    // the records through a connection of its own. The pool of the
    // runtime runs no job when the thread ends, so the next try drops
    // it on the tick thread: a job still in its queue only aborts the
    // session that it holds.
    let profile_id = slot.profile.id.clone();
    let handed = catch_unwind(AssertUnwindSafe(|| {
        let mut workers = slot
            .runtime
            .hand_over_workers(slot.runtime.deadline_of_the_stop());
        let still = workers.wait(Instant::now());
        let holds_records = workers.holds_records();
        (still.any() || holds_records).then_some((workers, still))
    }));
    let (workers, still) = match handed {
        Ok(Some(handed)) => handed,
        Ok(None) => return,
        Err(_) => {
            logging::warning(
                "Could not take the workers of a suspended profile; what they report after the suspension is not stored",
                &[("profile_id", profile_id)],
            );
            return;
        }
    };
    logging::info(
        "A suspended profile waits for its workers, and stores what they report",
        &[
            ("profile_id", profile_id.clone()),
            ("deletions", still.deletions.to_string()),
            (
                "removals_of_files_that_do_not_sync",
                still.removals.to_string(),
            ),
            ("provider_jobs", still.jobs.to_string()),
            (
                "merges_of_the_cloud_root",
                u8::from(still.root_merge).to_string(),
            ),
        ],
    );
    let waker = waker.clone();
    #[cfg(test)]
    let at_work = crate::runtime::WorkerAtWork::begins(&waker);
    let ended = std::thread::Builder::new()
        .name("vapor-profile-suspended".to_string())
        .spawn(move || {
            workers.end(&profile_id);
            waker.notify();
            #[cfg(test)]
            drop(at_work);
        });
    match ended {
        Ok(handle) => slot.workers_end = Some(handle),
        Err(error) => logging::warning(
            "Could not start a thread to end the workers of a suspended profile; what they report after the suspension is not stored",
            &[
                ("profile_id", slot.profile.id.clone()),
                ("error", error.to_string()),
            ],
        ),
    }
}

fn panic_message(panic: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = panic.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = panic.downcast_ref::<String>() {
        message.clone()
    } else {
        "opaque panic payload".to_string()
    }
}

fn initial_caps(state: ThrottleState) -> ThrottleCaps {
    crate::throttle::ThrottleController::default().caps_for(state)
}

/// One watcher per distinct canonical local root, fanning out to every
/// profile that watches that root. Each watcher adopts the
/// per-root shared filter its profile runtimes already hold, so the
/// callback path and the runtimes' reconcile/remote filtering stay one
/// instance (and reload together).
/// Everything one profile's runtime is composed from, kept so a profile
/// that could not be composed (its local root missing) can be composed
/// again when the root returns, without a daemon restart.
struct SlotComposer {
    state_root: Option<PathBuf>,
    filter_options: EventPathFilterOptions,
    metrics_sampler: Arc<dyn MetricsSampler>,
    clock: SharedClock,
    device_id: String,
    /// The device id that names the folder of this install in the trash
    /// of a volume: the one of `vapor.json`, and empty when the file
    /// could not store it.
    volume_trash_id: String,
    shared_workgate: Arc<Mutex<ThrottleWorkgate>>,
    timeline: Arc<crate::timeline::TimelineBuffer>,
    statistics: Option<Arc<Statistics>>,
    shared_budget: Arc<Mutex<crate::resource_budget::ResourceBudget>>,
    shared_bandwidth: Arc<crate::bandwidth::TransferBandwidth>,
    idle_notifier: Arc<dyn vapor_platform::IdleNotifier>,
    /// One account of the room on this device for every profile, so two
    /// profiles on one volume never take its reserve together.
    device_room: Arc<crate::device_room::DeviceRoom>,
    concurrent_transfers: Option<usize>,
    trash_settings: crate::trash::TrashSettings,
    /// `None` in a daemon that watches no configuration file.
    configuration: Option<Arc<crate::config_reload::ReadVersion>>,
    /// One ignore-rule filter per canonical local root: profiles that
    /// watch the same directory share the instance, so an ignore-file
    /// reload observed by the deduplicated watcher reaches every runtime
    /// that filters through it.
    filters_by_root: BTreeMap<PathBuf, Arc<SharedEventPathFilter>>,
    /// The polls of ended runtimes that are still out, by profile and
    /// provider: the runtime composed next for the profile with that
    /// provider polls after them. A provider of another kind holds none
    /// of their work, and a poll that hangs does not hold it up.
    earlier_polls: BTreeMap<(String, &'static str), Vec<crate::remote_sync::EarlierPoll>>,
    /// The providers that this daemon made, by profile. A call that
    /// outlives its runtime holds its provider, and can write a token
    /// that it refreshed.
    providers: Vec<(String, ProviderInUse)>,
    /// The local folders that a mirror copies from, each with the
    /// profile of the mirror ([`mirror_sources_of`]).
    mirror_sources: Vec<(String, PathBuf)>,
}

/// The local folder of each profile that copies from it in a one-way
/// mode. Another profile on such a folder does not make it either.
fn mirror_sources_of(profiles: &[ResolvedProfile]) -> Vec<(String, PathBuf)> {
    profiles
        .iter()
        .filter(|profile| profile.enabled && profile.invalid.is_none())
        .filter(|profile| {
            crate::root_identity::source_of_the_mirror(profile.scope.sync_mode)
                == Some(crate::root_identity::RootSide::Local)
        })
        .filter_map(|profile| Some((profile.id.clone(), profile.scope.local_root.clone()?)))
        .collect()
}

/// The profile other than `profile` whose mirror copies from the local
/// folder of `profile`.
fn neighbour_mirror<'a>(
    sources: &'a [(String, PathBuf)],
    profile: &ResolvedProfile,
) -> Option<&'a str> {
    let root = profile.scope.local_root.as_deref()?;
    sources
        .iter()
        .filter(|(id, _)| *id != profile.id)
        .find(|(_, source)| crate::sync_directories::local_roots_are_one(source, root))
        .map(|(id, _)| id.as_str())
}

/// Alive while something holds the provider.
type ProviderInUse = std::sync::Weak<dyn Send + Sync>;

/// Purges the trash of each cloud folder of `profiles`, each with the
/// path of the state database of its profile, as the runtime of a disk
/// profile does: only in the cloud root that the profile adopted. A
/// profile with no database, or with no adopted cloud root,
/// never put a file in that trash, and a database that cannot be read
/// says nothing: each keeps the trash whole. Returns how many days
/// went.
fn purge_cloud_trashes(
    profiles: &[(PathBuf, PathBuf)],
    retention: Duration,
    now: SystemTime,
) -> usize {
    profiles
        .iter()
        .filter_map(|(cloud_folder, database)| {
            // With no answer from the database, the trash stays whole.
            let identity = crate::root_identity::stored_identity(
                database,
                crate::root_identity::RootSide::Cloud,
            )
            .ok()??;
            Some(vapor_providers::filesystem::purge_trash_of_stored(
                cloud_folder,
                &identity,
                retention,
                now,
            ))
        })
        .sum()
}

/// The id and the cloud folder of each profile of `profiles` whose trash
/// in a cloud folder on a disk this device purges.
fn cloud_folders_to_purge(profiles: &[ResolvedProfile]) -> Vec<(String, PathBuf)> {
    let deletes_in_the_cloud: Vec<ResolvedProfile> = profiles
        .iter()
        .filter(|profile| profile.scope.sync_mode.allows_local_to_remote())
        .cloned()
        .collect();
    crate::profiles::cloud_folders_on_a_disk(&deletes_in_the_cloud)
}

/// The local folders of `profiles`, each one time.
fn local_roots_of(profiles: &[ResolvedProfile]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = profiles
        .iter()
        .filter_map(|profile| profile.scope.local_root.clone())
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

impl SlotComposer {
    /// Keeps the polls that `runtime` has out or waits for, for the
    /// next runtime of `profile_id`.
    fn keep_polls_in_flight(&mut self, profile_id: &str, runtime: &mut DaemonRuntime) {
        let polls = runtime.take_polls_in_flight();
        if !polls.is_empty() {
            self.earlier_polls
                .entry((profile_id.to_string(), runtime.provider_name()))
                .or_default()
                .extend(polls);
        }
    }

    /// Drops the polls that ended: a profile that is not composed again
    /// does not keep the answer of its last poll.
    fn forget_ended_polls(&mut self) {
        self.earlier_polls.retain(|_, polls| {
            polls.retain_mut(|poll| !poll.ended());
            !polls.is_empty()
        });
    }

    /// Keeps count of a provider that was made for `profile_id`.
    fn note_provider(&mut self, profile_id: &str, provider: ProviderInUse) {
        self.providers
            .retain(|(_, provider)| provider.strong_count() > 0);
        self.providers.push((profile_id.to_string(), provider));
    }

    /// Whether a runtime or a call still holds a provider of the
    /// profile.
    fn provider_is_in_use(&self, profile_id: &str) -> bool {
        self.providers
            .iter()
            .any(|(id, provider)| id == profile_id && provider.strong_count() > 0)
    }

    fn state_directory(&self) -> PathBuf {
        match &self.state_root {
            Some(root) => root.clone(),
            None => vapor_shared::runtime_paths::state_directory(),
        }
    }

    /// The directory that holds one trash per profile.
    fn trash_directory(&self) -> PathBuf {
        match &self.state_root {
            Some(root) => root.join(constants::runtime::TRASH_DIRECTORY_NAME),
            None => vapor_shared::runtime_paths::trash_directory(),
        }
    }

    fn trash_root(&self, profile_id: &str) -> PathBuf {
        self.trash_directory().join(profile_id)
    }

    fn database_path(&self, profile_id: &str) -> PathBuf {
        match &self.state_root {
            Some(root) => root
                .join(constants::runtime::PROFILES_DIRECTORY_NAME)
                .join(profile_id)
                .join(constants::runtime::SQLITE_DATABASE_FILE_NAME),
            None => vapor_shared::runtime_paths::profile_database_path(profile_id),
        }
    }
}

/// The provider of a profile. A test gives the providers of its
/// profiles here.
fn provider_for(
    kind: &str,
    profile_id: &str,
) -> Result<Box<dyn vapor_providers::Provider>, vapor_providers::ProviderError> {
    #[cfg(test)]
    if let Some(provider) = tests::PROVIDERS_OF_THE_TEST
        .with(|make| make.borrow().as_ref().map(|make| make(kind, profile_id)))
    {
        return Ok(provider);
    }
    vapor_providers::select_provider_for_profile(kind, profile_id)
}

/// Whether `one` and `other` sync one local folder with cloud folders of
/// one provider that are one folder, or one inside the other, by the
/// ids of the folders on the way to each cloud root, the root last.
fn cloud_roots_hold_each_other(
    one: &ResolvedProfile,
    one_chain: &[String],
    other: &ResolvedProfile,
    other_chain: &[String],
) -> bool {
    let (Some(root_of_one), Some(root_of_other)) = (one_chain.last(), other_chain.last()) else {
        return false;
    };
    // The ids first: they are in memory, and the look at the two local
    // folders is not.
    (other_chain.contains(root_of_one) || one_chain.contains(root_of_other))
        && sync_one_local_folder_with_one_provider(one, other)
}

/// Whether `one` and `other` sync one local folder through one kind of
/// provider: the pairs whose cloud folders the daemon judges.
fn sync_one_local_folder_with_one_provider(one: &ResolvedProfile, other: &ResolvedProfile) -> bool {
    one.provider_kind.trim() == other.provider_kind.trim()
        && one
            .scope
            .local_root
            .as_deref()
            .zip(other.scope.local_root.as_deref())
            .is_some_and(|(one, other)| crate::sync_directories::local_roots_are_one(one, other))
}

/// Composes one profile's slot. Every profile gets one: a profile that
/// cannot run (its state DB does not open, its scope is not valid)
/// comes back suspended with the reason, and a profile whose local
/// root is missing comes back as a placeholder that waits for the root.
fn compose_slot(
    composer: &mut SlotComposer,
    profile: ResolvedProfile,
    now: SystemTime,
) -> ProfileSlot {
    let neighbour = neighbour_mirror(&composer.mirror_sources, &profile).map(str::to_string);
    let mut slot = compose_slot_next_to(composer, profile, neighbour.clone(), now);
    slot.neighbour = neighbour;
    slot
}

/// [`compose_slot`], where the mirror of the profile `neighbour` copies
/// from the local folder.
fn compose_slot_next_to(
    composer: &mut SlotComposer,
    profile: ResolvedProfile,
    neighbour: Option<String>,
    now: SystemTime,
) -> ProfileSlot {
    use crate::root_identity::{LocalRootFolder, MissingRoot, RootSide, local_root_folder};
    // A profile that cannot run as it is written is still a profile:
    // it stands in status with its reason, and syncs nothing.
    if let Some(reason) = profile.invalid.clone() {
        logging::warning(
            "Suspending a profile that cannot run as configured",
            &[
                ("profile_id", profile.id.clone()),
                ("reason", reason.clone()),
            ],
        );
        return suspended_placeholder(composer, profile, reason);
    }
    // The roots and the provider are checked before anything of the
    // profile is touched: the first contact with a local root creates
    // and adopts it, and a profile that cannot run must leave no folder
    // behind. Overlapping roots on a filesystem-backed profile feed the
    // engine its own provider writes (and can strict-mirror over
    // content the user never chose).
    if profile.provider_kind.trim() == vapor_shared::constants::provider::FILESYSTEM
        && let Some(local_root) = profile.scope.local_root.as_deref()
        && let Some(reason) = crate::sync_directories::filesystem_roots_overlap(
            local_root,
            profile.scope.cloud_root.as_str(),
        )
    {
        let reason = format!("invalid sync directories: {reason}");
        logging::error(
            "Suspending profile whose local and cloud sync directories overlap",
            &[
                ("profile_id", profile.id.clone()),
                ("reason", reason.clone()),
            ],
        );
        return suspended_placeholder(composer, profile, reason);
    }
    // An invalid provider must NOT fall back to a functioning stub:
    // the stub reports empty enumerations, so a startup reconcile
    // on a pull-only profile would classify the whole local root as
    // local-only and strict-mirror-delete it. The profile is suspended
    // instead: it surfaces in status and performs zero sync work.
    let provider = match provider_for(&profile.provider_kind, &profile.id) {
        Ok(provider) => provider,
        Err(error) => {
            let reason = format!(
                "invalid provider '{}': {}",
                vapor_shared::constants::provider::display_name(&profile.provider_kind),
                error.message
            );
            logging::error(
                "Profile has an invalid provider; suspending it until the config is fixed",
                &[
                    ("profile_id", profile.id.clone()),
                    ("reason", reason.clone()),
                ],
            );
            return suspended_placeholder(composer, profile, reason);
        }
    };
    let database_path = composer.database_path(&profile.id);
    // Per-profile startup failures suspend that profile, never the
    // whole daemon (which would stop every healthy profile and feed
    // the crash-loop guard).
    logging::debug("Opening the state DB of a profile", &[]);
    let mut state_db = match DurableStateDb::open_with_corruption_recovery(&database_path, now) {
        Ok(state_db) => {
            logging::debug("Opened the state DB of a profile", &[]);
            state_db
        }
        Err(error) => {
            logging::error(
                "Suspending profile whose durable state DB could not be opened",
                &[
                    ("profile_id", profile.id.clone()),
                    ("error", error.to_string()),
                ],
            );
            let reason = format!("the state database cannot be opened: {error}");
            return retried_placeholder(composer, profile, reason);
        }
    };
    if let Some(local_root) = profile.scope.local_root.as_deref()
        && let Err(error) = crate::root_identity::leave_an_unknown_local_root(
            &mut state_db,
            profile.scope.sync_mode,
            local_root,
            profile.provider_kind.trim(),
            profile.scope.cloud_root.as_str(),
            now,
        )
    {
        let reason = format!("the state database cannot be written: {error}");
        return retried_placeholder(composer, profile, reason);
    }
    // The folder of a first contact is made here, where a refusal of
    // the system can hold the profile with its cause. A folder that
    // Vapor makes is empty, so it makes none that a mirror copies from:
    // the one of this profile, which the runtime waits for, or the one
    // of a neighbour on the same folder. An adopted root that is gone is
    // left to the runtime too: nothing makes it again on its own.
    let sync_mode = profile.scope.sync_mode;
    // What the profile knows about its local root, for when it is not
    // there.
    let known = profile
        .scope
        .local_root
        .as_deref()
        .map(|root| MissingRoot::local(&state_db, root, sync_mode, neighbour.as_deref()))
        .transpose();
    let missing = match known {
        Ok(missing) => missing.unwrap_or(MissingRoot::Adopted),
        Err(error) => {
            let reason = format!("the state database cannot be read: {error}");
            return retried_placeholder(composer, profile, reason);
        }
    };
    if matches!(
        missing,
        MissingRoot::FirstContact | MissingRoot::SourceOf(_)
    ) && crate::root_identity::offers_recreate(RootSide::Local, sync_mode)
        && let Some(local_root) = profile.scope.local_root.clone()
    {
        if neighbour.is_some() {
            match local_root_folder(&local_root) {
                LocalRootFolder::There => {}
                LocalRootFolder::Gone => {
                    drop(state_db);
                    return missing_root_placeholder(composer, profile, local_root, &missing, now);
                }
                LocalRootFolder::Refused(reason) => {
                    RootHold::Read.log(&profile.id, &local_root, &reason);
                    return waiting_slot(composer, profile, local_root, RootWait::Read, reason);
                }
            }
        } else if let Err(cause) = crate::root_identity::make_local_root(&local_root) {
            RootHold::Make.log(&profile.id, &local_root, &cause);
            // The profile can have waited for the folder in another mode.
            // That question names another cause than the one of now.
            withdraw_missing_root_questions(&mut state_db, |_| false, now);
            let reason = RootHold::Make.reason(&local_root, &cause);
            let mut slot = suspended_placeholder(composer, profile, reason);
            slot.missing_root = Some(local_root);
            slot.root_wait = RootWait::Make;
            return slot;
        }
    }
    let app = DaemonApp::new_with_shared_workgate(
        provider,
        composer.clock.clone(),
        composer.shared_workgate.clone(),
    );
    let provider: Arc<dyn Send + Sync> = app.provider_arc();
    composer.note_provider(&profile.id, Arc::downgrade(&provider));
    drop(provider);
    let mut runtime = match DaemonRuntime::build_with_app(
        profile.scope.clone(),
        composer.filter_options.clone(),
        state_db,
        app,
        composer.metrics_sampler.clone(),
        composer.clock.clone(),
        crate::runtime::Startup::DaemonProfile {
            neighbour_mirror: neighbour,
        },
    ) {
        Ok(runtime) => runtime,
        Err(DaemonRuntimeError::LocalRootMissing(root)) => {
            // Never re-created once adopted, and never made where a
            // mirror copies from it: the profile waits for the folder
            // (a volume being plugged back in) and is composed again
            // when it returns or when the user asks for it to be
            // re-created.
            logging::warning(
                "Local root is missing; holding the profile until it returns",
                &[
                    ("profile_id", profile.id.clone()),
                    ("path", root.display().to_string()),
                ],
            );
            return missing_root_placeholder(composer, profile, root, &missing, now);
        }
        Err(DaemonRuntimeError::LocalRootRefused { root, reason }) => {
            RootHold::Read.log(&profile.id, &root, &reason);
            return waiting_slot(composer, profile, root, RootWait::Read, reason);
        }
        Err(error) => {
            logging::error(
                "Suspending profile that could not be composed",
                &[
                    ("profile_id", profile.id.clone()),
                    ("error", format!("{error:?}")),
                ],
            );
            let reason = format!("the profile could not be composed: {error:?}");
            return retried_placeholder(composer, profile, reason);
        }
    };
    if let Some(built_filter) = runtime.shared_path_filter() {
        let canonical_root = built_filter.watch_root().to_path_buf();
        match composer.filters_by_root.entry(canonical_root) {
            std::collections::btree_map::Entry::Occupied(shared) => {
                runtime.adopt_shared_path_filter(shared.get().clone());
            }
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(built_filter);
            }
        }
    }
    runtime.set_device_id(composer.device_id.as_str());
    runtime.set_profile_id(profile.id.clone());
    let trash_root = composer.trash_root(&profile.id);
    runtime.attach_trash(
        crate::trash::LocalTrash::new(
            &profile.id,
            trash_root,
            composer.trash_settings,
            Arc::new(vapor_platform::NativeTrashBin::for_current_host()),
        )
        .with_sync_root(profile.scope.local_root.clone())
        .with_device_id(&composer.volume_trash_id)
        .with_copies_named_after(composer.device_id.as_str()),
    );
    runtime.set_concurrent_transfers(composer.concurrent_transfers);
    runtime.attach_device_room(composer.device_room.clone());
    if let Some(configuration) = &composer.configuration {
        runtime.attach_configuration(configuration.clone());
    }
    runtime.attach_timeline(composer.timeline.clone());
    if let Some(statistics) = &composer.statistics {
        runtime.attach_statistics(statistics.clone());
    }
    runtime.attach_resource_management(
        composer.shared_budget.clone(),
        composer.shared_bandwidth.clone(),
        composer.idle_notifier.clone(),
    );
    // A profile whose startup reconcile cannot be scheduled starts no
    // watcher; it only surfaces its Error state.
    let mut failed = None;
    if let Err(error) = runtime.schedule_startup_reconcile(now) {
        let reason = format!("could not schedule startup reconcile: {error:?}");
        logging::error(
            "Suspending profile whose startup reconcile could not be scheduled",
            &[
                ("profile_id", profile.id.clone()),
                ("reason", reason.clone()),
            ],
        );
        runtime.set_error_state(reason.clone());
        failed = Some(reason);
    }
    let control = Arc::new(RuntimeControl::new());
    runtime.attach_control(control.clone());
    if let Some(polls) = composer
        .earlier_polls
        .remove(&(profile.id.clone(), runtime.provider_name()))
    {
        runtime.poll_after(polls);
    }
    // The schedule of the startup reconcile is a write to the state
    // database: a failure of it can pass, like one of the open.
    let runtime_retry = failed.as_ref().map(|_| RuntimeRetry {
        attempts: 0,
        at: composer.clock.now() + suspended_profile_retry_delay(0),
    });
    ProfileSlot {
        profile,
        round: Default::default(),
        runtime,
        control,
        consecutive_tick_errors: 0,
        failed_at_composition: false,
        failed,
        missing_root: None,
        neighbour: None,
        root_wait: RootWait::Return,
        root_maker: None,
        runtime_retry,
        relapse: None,
        neighbour_hold: None,
        workers_end: None,
        waits_for_its_workers: false,
    }
}

/// A slot for a profile whose composition failed for a reason that can
/// pass on its own: a state database that cannot be opened (a full
/// disk, a lock held by another process), a runtime that cannot be
/// built. Nothing in the configuration is wrong, so nothing the user
/// changes there would bring it back; the profile is composed again
/// after the waits of a suspended profile, as one that ran and then
/// failed is.
fn retried_placeholder(
    composer: &mut SlotComposer,
    profile: ResolvedProfile,
    reason: String,
) -> ProfileSlot {
    let first_try = composer.clock.now() + suspended_profile_retry_delay(0);
    let mut slot = suspended_placeholder(composer, profile, reason);
    slot.failed_at_composition = false;
    slot.runtime_retry = Some(RuntimeRetry {
        attempts: 0,
        at: first_try,
    });
    slot
}

/// A slot for a profile that cannot be composed: an inert runtime on
/// the stub provider with a state DB in memory. It never ticks; it
/// carries the reason into status.
fn suspended_placeholder(
    composer: &mut SlotComposer,
    profile: ResolvedProfile,
    reason: String,
) -> ProfileSlot {
    let mut runtime = inert_runtime(composer, &profile);
    runtime.set_device_id(composer.device_id.as_str());
    runtime.set_profile_id(profile.id.clone());
    runtime.attach_timeline(composer.timeline.clone());
    runtime.set_error_state(reason.clone());
    let control = Arc::new(RuntimeControl::new());
    runtime.attach_control(control.clone());
    ProfileSlot {
        profile,
        round: Default::default(),
        runtime,
        control,
        consecutive_tick_errors: 0,
        failed_at_composition: true,
        failed: Some(reason),
        missing_root: None,
        neighbour: None,
        root_wait: RootWait::Return,
        root_maker: None,
        runtime_retry: None,
        relapse: None,
        neighbour_hold: None,
        workers_end: None,
        waits_for_its_workers: false,
    }
}

/// A runtime with no roots, the stub provider, and a state DB in
/// memory: it holds a slot's place and does no work.
fn inert_runtime(composer: &SlotComposer, profile: &ResolvedProfile) -> DaemonRuntime {
    let app = DaemonApp::new_with_shared_workgate(
        vapor_providers::suspended_provider(),
        composer.clock.clone(),
        composer.shared_workgate.clone(),
    );
    DaemonRuntime::build_with_app(
        SyncScope {
            local_root: None,
            ..profile.scope.clone()
        },
        composer.filter_options.clone(),
        DurableStateDb::open_in_memory().expect("in-memory state DB"),
        app,
        composer.metrics_sampler.clone(),
        composer.clock.clone(),
        crate::runtime::Startup::DaemonProfile {
            neighbour_mirror: None,
        },
    )
    .expect("an inert runtime with no roots always builds")
}

/// What a parked profile waits for at the path of its local root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RootWait {
    /// The adopted folder went. The profile waits until it returns, or
    /// until the user asks for a new one.
    Return,
    /// The folder of a first contact, which the system refused. Making
    /// it is the work of Vapor and no question for the user: each root
    /// check tries again.
    Make,
    /// The system does not show the adopted folder. It can be there, so
    /// nothing is asked about it.
    Read,
}

/// What failed at the local root of a parked profile, for the status
/// and the log.
#[derive(Clone, Copy)]
enum RootHold {
    /// The system refused to make the folder.
    Make,
    /// The folder is there, and its marker or the state database could
    /// not be read or written.
    Take,
    /// The system does not show the folder.
    Read,
}

impl RootHold {
    fn reason(self, root: &Path, cause: &str) -> String {
        match self {
            Self::Make => crate::root_identity::cannot_make_reason(root, cause),
            Self::Take => crate::root_identity::cannot_take_reason(root, cause),
            Self::Read => cause.to_string(),
        }
    }

    fn log(self, profile_id: &str, root: &Path, cause: &str) {
        logging::warning(
            match self {
                Self::Make => {
                    "Cannot make the local root; holding the profile until the folder is there"
                }
                Self::Take => "Cannot use the local root that was made; trying again later",
                Self::Read => {
                    "Cannot read the local root; holding the profile until it can be read"
                }
            },
            &[
                ("profile_id", profile_id.to_string()),
                ("path", root.display().to_string()),
                ("error", cause.to_string()),
            ],
        );
    }
}

/// A worker that makes the local root of a parked profile for the
/// `recreate` answer `decision_id`.
struct ParkedRecreate {
    profile_id: String,
    root: PathBuf,
    decision_id: i64,
    call: crate::provider_jobs::ProviderCall<crate::root_identity::LocalRootLook>,
}

/// Withdraws the open `root-missing` questions about the local root, but
/// for the first one that `stays`. Returns whether one stays, or cannot
/// be looked up.
fn withdraw_missing_root_questions(
    state_db: &mut DurableStateDb,
    stays: impl Fn(&crate::state_db::DecisionRecord) -> bool,
    now: SystemTime,
) -> bool {
    use crate::root_identity::{MISSING_DECISION_KIND, RootSide};
    let open = match state_db.decisions(false) {
        Ok(open) => open,
        Err(error) => {
            logging::warning(
                "Could not look up the root-missing decision",
                &[("error", error.to_string())],
            );
            return true;
        }
    };
    let mut asked = false;
    for decision in open.into_iter().filter(|decision| {
        decision.kind == MISSING_DECISION_KIND
            && decision.evidence["side"] == RootSide::Local.label()
    }) {
        if !asked && stays(&decision) {
            asked = true;
        } else if let Err(error) = state_db.withdraw_decision(decision.id, now) {
            logging::warning(
                "Could not withdraw a root-missing decision of another mode or path",
                &[("error", error.to_string())],
            );
        }
    }
    asked
}

/// A slot for a profile whose local root is not there, and that Vapor
/// does not make on its own: an inert runtime on the stub provider that
/// never ticks, a `root-missing` decision in the profile's state DB so
/// the user can ask for the folder to be re-created where the mode
/// offers it, and the path the multi runtime watches for.
fn missing_root_placeholder(
    composer: &mut SlotComposer,
    profile: ResolvedProfile,
    root: PathBuf,
    missing: &crate::root_identity::MissingRoot,
    now: SystemTime,
) -> ProfileSlot {
    use crate::root_identity::{MISSING_DECISION_KIND, RootSide};
    let mode = profile.scope.sync_mode;
    let shown = root.display().to_string();
    let options = missing.options(RootSide::Local, mode);
    let question = missing.question(RootSide::Local, &shown, mode);
    let reason = format!(
        "{} ({})",
        missing.reason(RootSide::Local, &shown, mode),
        if options.is_empty() {
            "put a folder there, or change the folder or the mode of the profile"
        } else {
            "answer the root-missing decision to re-create it"
        }
    );
    let database_path = composer.database_path(&profile.id);
    let opened = DurableStateDb::open(&database_path);
    if let Ok(mut state_db) = opened {
        // A yes to the mirror counts for a folder that is there: its
        // question opens again with the first contact.
        if *missing == crate::root_identity::MissingRoot::FirstContact
            && !crate::root_identity::offers_recreate(RootSide::Local, mode)
        {
            let _ = state_db.withdraw_open_questions_of_kind(crate::one_way::DECISION_KIND, now);
        }
        // A question in the words of another mode, or about another
        // spelling or another path of the local root, goes, and the one
        // of this mode opens. An answer that waits to be applied is the
        // question of this start.
        let answered = state_db
            .resolved_unapplied_decisions()
            .is_ok_and(|answers| {
                answers.iter().any(|decision| {
                    decision.kind == MISSING_DECISION_KIND
                        && decision.path.as_deref().is_some_and(|path| {
                            crate::root_identity::same_local_folder(path, &root)
                        })
                })
            });
        let asked = withdraw_missing_root_questions(
            &mut state_db,
            |decision| {
                decision.path.as_deref() == Some(root.as_path())
                    && decision.question == question
                    && decision.options == options
            },
            now,
        );
        if !asked && !answered {
            let evidence = missing.evidence(RootSide::Local, &shown);
            match state_db.create_decision(
                MISSING_DECISION_KIND,
                crate::state_db::DecisionScope::Profile,
                Some(&root),
                &question,
                &options,
                &evidence,
                now,
            ) {
                Ok(id) => composer.timeline.push(
                    constants::timeline::KIND_DECISION,
                    profile.id.clone(),
                    format!("Decision {id} (root-missing) opened: {question}"),
                    now,
                ),
                Err(error) => logging::warning(
                    "Could not open the root-missing decision",
                    &[("error", error.to_string())],
                ),
            }
        }
    }
    waiting_slot(composer, profile, root, RootWait::Return, reason)
}

/// A slot that waits for its local root with `reason` in its status, on
/// an inert runtime with the state database of the profile: its queue
/// and its questions stay in sight.
fn waiting_slot(
    composer: &mut SlotComposer,
    profile: ResolvedProfile,
    root: PathBuf,
    wait: RootWait,
    reason: String,
) -> ProfileSlot {
    let state_db = DurableStateDb::open(composer.database_path(&profile.id)).ok();
    let scope = SyncScope {
        local_root: None,
        ..profile.scope.clone()
    };
    let app = DaemonApp::new_with_shared_workgate(
        vapor_providers::suspended_provider(),
        composer.clock.clone(),
        composer.shared_workgate.clone(),
    );
    let mut runtime = match state_db.and_then(|state_db| {
        DaemonRuntime::build_with_app(
            scope,
            composer.filter_options.clone(),
            state_db,
            app,
            composer.metrics_sampler.clone(),
            composer.clock.clone(),
            crate::runtime::Startup::DaemonProfile {
                neighbour_mirror: None,
            },
        )
        .ok()
    }) {
        Some(runtime) => runtime,
        // The state DB is unreadable: the slot still parks with its
        // reason.
        None => inert_runtime(composer, &profile),
    };
    runtime.set_device_id(composer.device_id.as_str());
    runtime.set_profile_id(profile.id.clone());
    runtime.attach_timeline(composer.timeline.clone());
    runtime.set_error_state(reason.clone());
    let control = Arc::new(RuntimeControl::new());
    runtime.attach_control(control.clone());
    ProfileSlot {
        profile,
        round: Default::default(),
        runtime,
        control,
        consecutive_tick_errors: 0,
        failed_at_composition: true,
        failed: Some(reason),
        missing_root: Some(root),
        neighbour: None,
        root_wait: wait,
        root_maker: None,
        runtime_retry: None,
        relapse: None,
        neighbour_hold: None,
        workers_end: None,
        waits_for_its_workers: false,
    }
}

fn start_deduplicated_watchers(
    slots: &mut [ProfileSlot],
    waker: &Arc<TickWaker>,
) -> Vec<FsEventsWatcher> {
    start_watchers_with(slots, waker, |root, recorder, filter| {
        FsEventsWatcher::start_with_shared_filter(root, recorder, filter)
    })
}

/// No watcher can start on the local root of the profile. The folder went, or the
/// system does not show it, since the last root check. The next check tells which, and
/// the profile goes on when it is back.
fn wait_for_the_local_root(slot: &mut ProfileSlot, error: &FsEventsWatcherError) {
    logging::info(
        "No filesystem watcher can start on the local root now; the next root check says why",
        &[
            ("profile_id", slot.profile.id.clone()),
            ("error", error.to_string()),
        ],
    );
    slot.runtime
        .doubt_the_local_root(format!("cannot watch the local root: {error}"));
}

/// [`start_deduplicated_watchers`], with what starts each watcher.
fn start_watchers_with(
    slots: &mut [ProfileSlot],
    waker: &Arc<TickWaker>,
    mut start: impl FnMut(
        PathBuf,
        Arc<dyn FsEventRecording>,
        Arc<SharedEventPathFilter>,
    ) -> Result<FsEventsWatcher, FsEventsWatcherError>,
) -> Vec<FsEventsWatcher> {
    struct RootGroup {
        recorder: FanOutRecorder,
        filter: Arc<SharedEventPathFilter>,
        profile_ids: Vec<String>,
    }
    let mut by_root: BTreeMap<PathBuf, RootGroup> = BTreeMap::new();
    // (profile_id, reason) for profiles whose watcher could not start: a
    // watcher failure suspends only the affected profiles, never the whole
    // daemon.
    let mut suspend: Vec<(String, String)> = Vec::new();
    for slot in slots.iter_mut() {
        if slot.failed.is_some() {
            continue;
        }
        let Some(root) = slot.profile.scope.local_root.clone() else {
            continue;
        };
        let Some(recorder) = slot.runtime.event_recorder() else {
            continue;
        };
        let Some(path_filter) = slot.runtime.shared_path_filter() else {
            continue;
        };
        // A profile that waits for its folder has nothing to watch. It
        // keeps its runtime and its wait, and it asks for the watchers
        // again when the folder is back.
        if slot.runtime.waits_for_its_local_root() {
            continue;
        }
        let canonical = match normalize_watch_root(root) {
            Ok(canonical) => canonical,
            Err(error) => {
                wait_for_the_local_root(slot, &error);
                continue;
            }
        };
        let group = by_root
            .entry(canonical.clone())
            .or_insert_with(|| RootGroup {
                recorder: FanOutRecorder {
                    targets: Vec::new(),
                    waker: waker.clone(),
                },
                filter: path_filter,
                profile_ids: Vec::new(),
            });
        group.recorder.targets.push((canonical, recorder));
        group.profile_ids.push(slot.profile.id.clone());
    }

    let mut watchers = Vec::new();
    for (root, group) in by_root {
        let shared_profiles = group.recorder.targets.len();
        match start(root.clone(), Arc::new(group.recorder), group.filter) {
            Ok(watcher) => {
                watchers.push(watcher);
                logging::info(
                    "Started deduplicated fs watcher",
                    &[
                        ("watch_root", root.display().to_string()),
                        ("fan_out_profiles", shared_profiles.to_string()),
                    ],
                );
            }
            Err(error) => {
                // The folder can go while its watches are added.
                if let Err(gone) = normalize_watch_root(root) {
                    let of_the_root =
                        |slot: &&mut ProfileSlot| group.profile_ids.contains(&slot.profile.id);
                    for slot in slots.iter_mut().filter(of_the_root) {
                        wait_for_the_local_root(slot, &gone);
                    }
                    continue;
                }
                for profile_id in group.profile_ids {
                    suspend.push((profile_id, format!("fs watcher failed to start: {error:?}")));
                }
            }
        }
    }

    for (profile_id, reason) in suspend {
        if let Some(slot) = slots.iter_mut().find(|slot| slot.profile.id == profile_id) {
            logging::error(
                "Suspending profile whose fs watcher could not start; others keep running",
                &[
                    ("profile_id", profile_id.clone()),
                    ("reason", reason.clone()),
                ],
            );
            slot.runtime.set_error_state(reason.clone());
            slot.failed = Some(reason);
            slot.failed_at_composition = true;
        }
    }
    watchers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock as _, ManualClock};
    use crate::metrics::StaticMetricsSampler;
    use crate::profiles::ResolvedProfile;
    use crate::sync_directories::SyncScope;
    use std::path::Path;
    use tempfile::TempDir;
    use vapor_platform::fs_watch::WatchEventKind;
    use vapor_shared::SyncMode;

    /// A maker of the provider of each profile, by its kind and the id
    /// of the profile.
    type ProvidersOfTheTest = Box<dyn Fn(&str, &str) -> Box<dyn vapor_providers::Provider>>;

    thread_local! {
        /// What `provider_for` gives in a test that sets it, for a
        /// profile composed or looked at on the thread of the test.
        pub(super) static PROVIDERS_OF_THE_TEST: std::cell::RefCell<Option<ProvidersOfTheTest>> =
            const { std::cell::RefCell::new(None) };
    }

    struct MultiFixture {
        _temp: TempDir,
        clock: Arc<ManualClock>,
        multi: MultiProfileRuntime,
        cloud_roots: BTreeMap<String, PathBuf>,
        local_roots: BTreeMap<String, PathBuf>,
        feeds: BTreeMap<String, vapor_providers::filesystem::ManualFeedHandle>,
        now_ms: u64,
    }

    fn timestamp_ms(ms: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(ms)
    }

    impl MultiFixture {
        /// Builds a multi-profile runtime over `specs`:
        /// (profile id, sync mode, shares_local_root_with_first).
        fn new(specs: &[(&str, SyncMode, bool)]) -> Self {
            Self::new_after(specs, |_| {})
        }

        /// [`Self::new`], with `prepare` run on the fixture's directory
        /// before the daemon composes its profiles.
        fn new_after(specs: &[(&str, SyncMode, bool)], prepare: impl FnOnce(&Path)) -> Self {
            Self::new_sampling(specs, Arc::new(StaticMetricsSampler::default()), prepare)
        }

        fn new_sampling(
            specs: &[(&str, SyncMode, bool)],
            sampler: Arc<dyn MetricsSampler>,
            prepare: impl FnOnce(&Path),
        ) -> Self {
            let temp = TempDir::new().expect("temp dir");
            let clock = Arc::new(ManualClock::at_now());
            prepare(temp.path());

            let shared_local = temp.path().join("local-shared");
            std::fs::create_dir_all(&shared_local).expect("shared local root");

            let mut profiles = Vec::new();
            let mut cloud_roots = BTreeMap::new();
            let mut local_roots = BTreeMap::new();
            let mut feeds = BTreeMap::new();
            for (id, mode, shares_root) in specs {
                let local_root = if *shares_root {
                    shared_local.clone()
                } else {
                    let dedicated = temp.path().join(format!("local-{id}"));
                    std::fs::create_dir_all(&dedicated).expect("local root");
                    dedicated
                };
                let cloud_root = temp.path().join(format!("cloud-{id}"));
                std::fs::create_dir_all(&cloud_root).expect("cloud root");
                let cloud_root =
                    vapor_shared::paths::canonicalize(&cloud_root).expect("canonical cloud");
                cloud_roots.insert(id.to_string(), cloud_root.clone());
                local_roots.insert(
                    id.to_string(),
                    vapor_shared::paths::canonicalize(&local_root).expect("canonical local"),
                );
                profiles.push(ResolvedProfile {
                    id: id.to_string(),
                    name: id.to_string(),
                    provider_kind: "filesystem".to_string(),
                    scope: SyncScope {
                        local_root: Some(local_root),
                        cloud_root: cloud_root.to_string_lossy().into_owned(),
                        sync_mode: *mode,
                    },
                    enabled: true,
                    invalid: None,
                });
            }

            let mut multi = MultiProfileRuntime::start_with_state_root(
                profiles,
                EventPathFilterOptions::default(),
                sampler,
                clock.clone(),
                DeviceId::stored("testdev"),
                false,
                Some(temp.path().join("state")),
                crate::resource_budget::EffectiveBudgetConfig::resolve(
                    &vapor_shared::config::VaporConfig::default(),
                ),
            )
            .expect("multi runtime");

            // Swap each profile's provider feed for a manual handle so
            // remote events are test-driven: rebuild is heavyweight, so
            // instead the fixture drives remote changes through real
            // files + the per-profile provider's native feed being off;
            // remote propagation tests use the feed handles below.
            for (id, _, _) in specs {
                let cloud = cloud_roots.get(*id).expect("cloud root").clone();
                let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> = Arc::new(
                    vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host(),
                );
                let (provider, feed) =
                    vapor_providers::FilesystemProvider::with_manual_feed(&cloud, caps)
                        .expect("manual provider");
                let runtime = multi.runtime_for(id).expect("runtime");
                runtime.replace_provider_for_testing(Box::new(provider));
                feeds.insert(id.to_string(), feed);
            }

            Self {
                _temp: temp,
                clock,
                multi,
                cloud_roots,
                local_roots,
                feeds,
                now_ms: 0,
            }
        }

        fn tick(&mut self, advance_ms: u64) -> MultiTickReport {
            self.clock.advance(Duration::from_millis(advance_ms));
            self.now_ms += advance_ms;
            self.multi.tick_all(timestamp_ms(self.now_ms))
        }

        fn converge(&mut self, max_ticks: usize) {
            for _ in 0..max_ticks {
                let report = self.tick(6_000);
                if !report.any_pending_work {
                    break;
                }
            }
        }

        fn record_local_event(&mut self, profile_id: &str, path: &Path, kind: WatchEventKind) {
            let observed_at = timestamp_ms(self.now_ms);
            let runtime = self.multi.runtime_for(profile_id).expect("runtime");
            let recorder = runtime.event_recorder().expect("recorder");
            crate::fs_events::FsEventRecording::record_event(
                recorder.as_ref(),
                FsEventRecord {
                    path: path.to_path_buf(),
                    kind: match kind {
                        WatchEventKind::Created => crate::fs_events::FsEventKind::Created,
                        WatchEventKind::Modified => crate::fs_events::FsEventKind::Modified,
                        WatchEventKind::Removed => crate::fs_events::FsEventKind::Removed,
                        WatchEventKind::Renamed => crate::fs_events::FsEventKind::Renamed,
                        _ => crate::fs_events::FsEventKind::Other,
                    },
                    observed_at,
                },
            );
        }
    }

    #[derive(Default)]
    struct LastStatus(std::sync::Mutex<Option<DaemonStatusSnapshot>>);

    impl StatusPublisher for LastStatus {
        fn publish(&self, snapshot: DaemonStatusSnapshot) {
            *self.0.lock().expect("status") = Some(snapshot);
        }
    }

    impl LastStatus {
        fn round(&self) -> Option<vapor_ipc::SyncRoundStatus> {
            self.round_of(0)
        }

        fn round_of(&self, profile: usize) -> Option<vapor_ipc::SyncRoundStatus> {
            let status = self.0.lock().expect("status");
            status.as_ref()?.profiles.get(profile)?.round.clone()
        }
    }

    /// The reasons are the ones that the daemon makes, also around a cause.
    #[test]
    fn a_reason_names_the_folder_that_the_system_refuses() {
        use vapor_platform::fs_ops::Refusal;
        let local = Path::new("/Users/sam/Work: 2026/Vapor");
        let cloud = ("~/Backup", Path::new("/Users/sam/Backup"));
        let folder = |reason: &str| {
            refused_folder(reason, Some(local), (cloud.0, Some(cloud.1)))
                .map(|folder| (folder.path, folder.by))
        };
        for (refusal, by) in [
            (Refusal::Macos, "macos"),
            (Refusal::Permissions, "permissions"),
        ] {
            let words = refusal.words();
            let here = Some((local.display().to_string(), by.to_string()));
            let there = Some((cloud.1.display().to_string(), by.to_string()));
            let read = format!("cannot read {}: {words}", local.display());
            assert_eq!(folder(&read), here);
            assert_eq!(
                folder(&crate::root_identity::cannot_take_reason(local, &read)),
                here
            );
            let cloud_reason = format!(
                "cloud root {} cannot be checked: cannot read filesystem cloud root {}: \
                 Operation not permitted (os error 1); {words}",
                cloud.0,
                cloud.1.display()
            );
            assert_eq!(folder(&cloud_reason), there);
        }
        for other in [
            "cannot read /Users/sam/Vapor: Input/output error (os error 5)",
            "cannot read the ignore file /Users/sam/Vapor/.gitignore: permission denied; \
             nothing in its folder syncs until Vapor can read it",
            &crate::root_identity::cannot_make_reason(local, Refusal::Permissions.cause()),
        ] {
            assert_eq!(folder(other), None, "{other}");
        }
    }

    /// The workers of the test end every file of the queue in one tick.
    #[test]
    fn the_status_has_the_numbers_of_a_sync_until_it_rests_and_says_why_it_stands_still() {
        let mut fixture = MultiFixture::new(&[("work", SyncMode::TwoWay, false)]);
        let status = Arc::new(LastStatus::default());
        fixture.multi.attach_status_publisher(status.clone());
        for file in 0..30 {
            let path = fixture.local_roots["work"].join(format!("first-{file}.txt"));
            std::fs::write(&path, b"text").expect("a file");
        }
        fixture.tick(300);
        assert!(status.round().is_some_and(|round| round.first));
        // The files end some milliseconds after a count.
        let mut first = None;
        for _ in 0..200 {
            let report = fixture.tick(20);
            first = status.round().or(first);
            if !report.any_pending_work {
                break;
            }
        }
        let first = first.expect("the numbers of the first sync");
        assert_eq!((first.done, first.files), (30, 30), "{first:?}");
        fixture.converge(8);
        fixture.tick(11_000);
        fixture.tick(11_000);
        assert_eq!(status.round(), None, "the first sync is over");

        let save = |fixture: &mut MultiFixture, files: std::ops::Range<u64>| {
            for file in files {
                let path = fixture.local_roots["work"].join(format!("{file}.txt"));
                std::fs::write(&path, b"text").expect("a file");
                fixture.record_local_event("work", &path, WatchEventKind::Created);
            }
        };
        // Ticks until the numbers are these, which never go back.
        let until = |fixture: &mut MultiFixture, before: &mut (u64, u64), wanted: (u64, u64)| {
            let mut seen = Vec::new();
            for _ in 0..40 {
                fixture.tick(300);
                let Some(round) = status.round() else {
                    continue;
                };
                let now = (round.done, round.files);
                assert!(!round.first && now.0 <= now.1, "{round:?}");
                assert!(
                    now.0 >= before.0 && now.1 >= before.1,
                    "{before:?}, {now:?}"
                );
                *before = now;
                seen.push(now);
                if now == wanted {
                    return round;
                }
            }
            panic!("never {wanted:?}: {seen:?}");
        };
        // A pause ends what runs, so it comes before the files.
        let mut last = (0, 0);
        fixture.multi.slots[0].control.request_pause();
        fixture.tick(300);
        save(&mut fixture, 0..60);
        let round = until(&mut fixture, &mut last, (0, 60));
        assert_eq!(round.still_since_ms, None);
        for _ in 0..20 {
            fixture.tick(10_000);
        }
        let still = status.round().expect("a pause ends no sync");
        assert_eq!((still.done, still.files), (0, 60));
        assert!(still.still_since_ms.is_some() && still.seconds_left.is_none());
        let reason = still.still_reason.expect("a reason");
        assert!(reason.contains("pause"), "{reason}");

        fixture.multi.slots[0].control.request_resume();
        let round = until(&mut fixture, &mut last, (60, 60));
        assert_eq!((round.still_since_ms, round.bytes_left), (None, 0));
        // More files before the rest is over are of the same sync.
        save(&mut fixture, 60..80);
        until(&mut fixture, &mut last, (60, 80));
        until(&mut fixture, &mut last, (80, 80));
        fixture.tick(9_000);
        assert!(status.round().is_some());
        fixture.tick(2_000);
        assert_eq!(status.round(), None, "at rest");
    }

    /// Somebody copies 2,000 files in, and the watcher reports each of them.
    /// The bytes that are left are right before the first transfer.
    #[test]
    fn a_folder_that_somebody_copies_in_has_the_right_bytes_before_its_first_transfer() {
        let mut fixture = MultiFixture::new(&[("work", SyncMode::TwoWay, false)]);
        let status = Arc::new(LastStatus::default());
        fixture.multi.attach_status_publisher(status.clone());
        fixture.converge(8);
        fixture.multi.slots[0].control.request_pause();
        fixture.tick(300);
        // No folder has so many files that a scan takes the place of the events.
        let mut bytes = 0;
        for file in 0..2_000_usize {
            let folder = fixture.local_roots["work"].join(format!("{}", file % 20));
            std::fs::create_dir_all(&folder).expect("a folder");
            let path = folder.join(format!("{file}.bin"));
            std::fs::write(&path, vec![b'x'; file]).expect("a file");
            // Many programs write a file under another name first.
            let event = match file % 3 {
                0 => WatchEventKind::Renamed,
                _ => WatchEventKind::Created,
            };
            fixture.record_local_event("work", &path, event);
            bytes += file as u64;
        }
        // One file is gone before anything looks at it, and one grows.
        let gone = fixture.local_roots["work"].join("gone.bin");
        fixture.record_local_event("work", &gone, WatchEventKind::Created);
        let mut round = None;
        for _ in 0..40 {
            fixture.tick(300);
            round = status.round();
            if round.as_ref().is_some_and(|round| round.files == 2_001) {
                break;
            }
        }
        let round = round.expect("the numbers of the sync");
        assert_eq!(
            (round.done, round.files, round.bytes_left),
            (0, 2_001, bytes)
        );
        let grown = fixture.local_roots["work"].join("7").join("7.bin");
        std::fs::write(&grown, vec![b'x'; 1_007]).expect("a file");
        fixture.record_local_event("work", &grown, WatchEventKind::Modified);
        for _ in 0..10 {
            fixture.tick(300);
        }
        let round = status.round().expect("the numbers of the sync");
        assert_eq!((round.files, round.bytes_left), (2_001, bytes + 1_000));
    }

    /// The watcher reports a file, and nothing is there when the daemon looks
    /// at its size.
    #[test]
    fn a_file_that_is_gone_before_the_look_at_its_size_stops_nothing() {
        let mut fixture = MultiFixture::new(&[("work", SyncMode::TwoWay, false)]);
        let status = Arc::new(LastStatus::default());
        fixture.multi.attach_status_publisher(status.clone());
        fixture.converge(8);
        let gone = fixture.local_roots["work"].join("gone.bin");
        fixture.record_local_event("work", &gone, WatchEventKind::Created);
        for file in 0..5 {
            let path = fixture.local_roots["work"].join(format!("{file}.bin"));
            std::fs::write(&path, [b'x'; 10]).expect("a file");
            fixture.record_local_event("work", &path, WatchEventKind::Created);
        }
        fixture.converge(20);
        let there = |file: usize| {
            fixture.cloud_roots["work"]
                .join(format!("{file}.bin"))
                .exists()
        };
        assert!((0..5).all(there));
        let status = status.0.lock().expect("status");
        let profile = &status.as_ref().expect("a status").profiles[0];
        assert_eq!((profile.queued, profile.failed, profile.blocked), (0, 0, 0));
    }

    /// Inputs that a test changes while the daemon runs.
    #[derive(Default)]
    struct ChangingInputs(std::sync::Mutex<vapor_shared::ThrottleInputs>);

    impl MetricsSampler for ChangingInputs {
        fn sample(&self) -> vapor_shared::ThrottleInputs {
            *self.0.lock().expect("inputs")
        }
    }

    impl ChangingInputs {
        fn change(&self, change: impl FnOnce(&mut vapor_shared::ThrottleInputs)) {
            change(&mut self.0.lock().expect("inputs"));
        }
    }

    /// Each file of the test ends in one tick. So a file waits in a pause
    /// until it is old work, and what holds the device is the rest of 10
    /// seconds after it.
    #[test]
    fn a_long_sync_keeps_the_device_awake_and_each_end_of_it_lets_it_sleep() {
        let inputs = Arc::new(ChangingInputs::default());
        let specs = [("work", SyncMode::TwoWay, false)];
        let mut fixture = MultiFixture::new_sampling(&specs, inputs.clone(), |_| {});
        let status = Arc::new(LastStatus::default());
        fixture.multi.attach_status_publisher(status.clone());
        let device = vapor_platform::InMemoryKeepAwake::default();
        fixture
            .multi
            .keep_awake_for_files(Arc::new(device.clone()), true);
        fixture.converge(8);
        for _ in 0..8 {
            fixture.tick(5_000);
        }
        assert!(!device.is_held(), "at rest");

        let mut number = 0;
        let mut save = |fixture: &mut MultiFixture| {
            number += 1;
            let path = fixture.local_roots["work"].join(format!("{number}.txt"));
            std::fs::write(&path, b"text").expect("a file");
            fixture.record_local_event("work", &path, WatchEventKind::Created);
            fixture.cloud_roots["work"].join(format!("{number}.txt"))
        };
        // A program that saves one file every 5 seconds, for ten minutes.
        let database = fixture.local_roots["work"].join("database.txt");
        for version in 0..120 {
            let text = format!("version {version}");
            std::fs::write(&database, &text).expect("a save");
            fixture.record_local_event("work", &database, WatchEventKind::Modified);
            for _ in 0..10 {
                fixture.tick(500);
                assert!(!device.is_held(), "each save is up in a moment");
            }
            let arrived = std::fs::read_to_string(fixture.cloud_roots["work"].join("database.txt"));
            assert_eq!(arrived.expect("the cloud file"), text);
        }
        // The daily scan of everything, and Sync Now, find nothing.
        fixture.multi.slots[0].control.request_reconcile();
        for _ in 0..40 {
            fixture.tick(300);
            assert!(!device.is_held(), "a scan of a profile that is in sync");
        }

        let mut long_sync = |fixture: &mut MultiFixture| {
            fixture.multi.slots[0].control.request_pause();
            fixture.tick(300);
            let arrives = save(fixture);
            for _ in 0..8 {
                fixture.tick(5_000);
            }
            assert!(!device.is_held() && !arrives.exists(), "a pause");
            fixture.multi.slots[0].control.request_resume();
            let held = (0..40).any(|_| {
                fixture.tick(300);
                device.is_held()
            });
            assert!(held && arrives.is_file(), "{arrives:?} moved");
        };
        let says_awake = |status: &LastStatus| {
            let status = status.0.lock().expect("status");
            status.as_ref().expect("a status").keeps_awake
        };
        long_sync(&mut fixture);
        assert!(says_awake(&status));
        for _ in 0..5 {
            fixture.tick(3_000);
        }
        assert!(!device.is_held(), "the sync is over");
        assert!(!says_awake(&status));

        long_sync(&mut fixture);
        inputs.change(|inputs| inputs.on_battery = true);
        fixture.tick(300);
        assert!(!device.is_held(), "on battery");
        inputs.change(|inputs| inputs.on_battery = false);

        long_sync(&mut fixture);
        inputs.change(|inputs| {
            inputs.thermal_pressure = vapor_shared::ThermalPressure::Critical;
        });
        // The daemon samples once a second.
        fixture.tick(1_000);
        assert!(!device.is_held(), "too hot to sync");
        inputs.change(|inputs| *inputs = vapor_shared::ThrottleInputs::default());
        for _ in 0..4 {
            fixture.tick(60_000);
        }

        long_sync(&mut fixture);
        fixture.multi.slots[0].control.request_pause();
        fixture.tick(300);
        assert!(!device.is_held(), "paused");
        fixture.multi.slots[0].control.request_resume();

        long_sync(&mut fixture);
        fixture
            .multi
            .keep_awake_for_files(Arc::new(device.clone()), false);
        fixture.tick(300);
        assert!(!device.is_held(), "switched off");
        fixture
            .multi
            .keep_awake_for_files(Arc::new(device.clone()), true);

        long_sync(&mut fixture);
        let waker = fixture.multi.tick_waker.clone();
        let fault = "a fault of the test".to_string();
        suspend_profile(&mut fixture.multi.slots[0], fault, &waker);
        fixture.tick(300);
        assert!(!device.is_held(), "the profile stopped");
    }

    /// The answer that the setup stores.
    fn the_first_sync_runs_at_full_speed(fixture: &mut MultiFixture, is_on: bool) {
        let runtime = &mut fixture.multi.slots[0].runtime;
        let now = timestamp_ms(fixture.now_ms);
        (runtime.state_db_mut())
            .run_the_first_sync(is_on, now)
            .expect("the answer");
    }

    /// Somebody is at the device, and a program saves a new file all the
    /// time. The speed is for the files that the first scan found.
    #[test]
    fn a_first_sync_runs_at_full_speed_until_each_file_of_its_scan_had_its_turn() {
        const FILES: usize = 150;
        for is_on in [true, false] {
            let inputs = Arc::new(ChangingInputs::default());
            inputs.change(|inputs| inputs.user_active = true);
            let specs = [("work", SyncMode::TwoWay, false)];
            let mut fixture = MultiFixture::new_sampling(&specs, inputs.clone(), |temp| {
                let folder = temp.join("local-work");
                std::fs::create_dir_all(&folder).expect("the local folder");
                for file in 0..FILES {
                    std::fs::write(folder.join(format!("{file}.txt")), b"text").expect("a file");
                }
            });
            let status = Arc::new(LastStatus::default());
            fixture.multi.attach_status_publisher(status.clone());
            the_first_sync_runs_at_full_speed(&mut fixture, is_on);
            let pace = |fixture: &mut MultiFixture| {
                let runtime = fixture.multi.runtime_for("work").expect("runtime");
                let limit = runtime
                    .resources_status()
                    .map(|resources| resources.cpu.limit_percent);
                (runtime.app().snapshot().throttle_state, limit)
            };
            let fast = (ThrottleState::Idle, Some(50));
            let slow = (ThrottleState::Throttled, Some(15));
            let mut saved = 0;
            let mut save = |fixture: &mut MultiFixture| {
                let path = fixture.local_roots["work"].join(format!("new-{saved}.txt"));
                std::fs::write(&path, b"text").expect("a save");
                fixture.record_local_event("work", &path, WatchEventKind::Created);
                saved += 1;
            };
            let left = |fixture: &MultiFixture| {
                let cloud = &fixture.cloud_roots["work"];
                (0..FILES).any(|file| !cloud.join(format!("{file}.txt")).is_file())
            };
            let (mut ticks_at_full_speed, mut ticks_after_one, mut ticks) = (0, 0, 0);
            while left(&fixture) {
                ticks += 1;
                assert!(ticks < 2_000, "the files of the scan arrive");
                if ticks % 10 == 0 {
                    save(&mut fixture);
                }
                fixture.tick(300);
                let says_so = status.round().is_some_and(|round| round.full_speed);
                let is_fast = says_so && pace(&mut fixture) == fast;
                ticks_at_full_speed += usize::from(is_fast);
                ticks_after_one += usize::from(is_fast || ticks_after_one > 0);
            }
            assert_eq!(ticks_at_full_speed > 0, is_on, "of {ticks} ticks");
            assert_eq!(ticks_at_full_speed, ticks_after_one, "it never stops");

            // The look for old work comes every 5 seconds.
            for _ in 0..40 {
                save(&mut fixture);
                fixture.tick(300);
            }
            for _ in 0..100 {
                save(&mut fixture);
                fixture.tick(300);
                assert_eq!(pace(&mut fixture), slow);
                let round = status.round().expect("files still come");
                assert!(round.first && !round.full_speed, "{round:?}");
            }
        }
    }

    /// The budget is one, so the first sync with a no is faster for that time.
    /// Its own answer still holds for what the status says of it.
    #[test]
    fn a_first_sync_with_a_no_never_says_full_speed_next_to_one_with_a_yes() {
        let inputs = Arc::new(ChangingInputs::default());
        inputs.change(|inputs| inputs.user_active = true);
        let specs = [
            ("no", SyncMode::TwoWay, false),
            ("yes", SyncMode::TwoWay, false),
        ];
        let mut fixture = MultiFixture::new_sampling(&specs, inputs, |temp| {
            for profile in ["no", "yes"] {
                let folder = temp.join(format!("local-{profile}"));
                std::fs::create_dir_all(&folder).expect("the local folder");
                for file in 0..100 {
                    std::fs::write(folder.join(format!("{file}.txt")), b"text").expect("a file");
                }
            }
        });
        let status = Arc::new(LastStatus::default());
        fixture.multi.attach_status_publisher(status.clone());
        the_first_sync_runs_at_full_speed(&mut fixture, false);
        let (mut next_to_a_fast_one, mut ticks, mut began) = (0, 0, false);
        while ticks < 2_000 {
            fixture.tick(300);
            ticks += 1;
            let (no, yes) = (status.round_of(0), status.round_of(1));
            let goes_on = yes.as_ref().is_some_and(|round| round.first);
            if began && !goes_on {
                break;
            }
            began |= goes_on;
            let is_fast = |round: Option<vapor_ipc::SyncRoundStatus>| {
                round.is_some_and(|round| round.full_speed)
            };
            let no_is_first = no.as_ref().is_some_and(|round| round.first);
            assert!(!is_fast(no), "tick {ticks}");
            next_to_a_fast_one += usize::from(is_fast(yes) && no_is_first);
        }
        assert!(next_to_a_fast_one > 0, "of {ticks} ticks");
    }

    /// Each thing that ends the speed of a first sync, and its way back.
    #[test]
    fn a_pause_a_stand_still_and_the_answer_of_the_user_each_end_the_speed_of_a_first_sync() {
        let inputs = Arc::new(ChangingInputs::default());
        inputs.change(|inputs| inputs.user_active = true);
        let specs = [("work", SyncMode::TwoWay, false)];
        let mut fixture = MultiFixture::new_sampling(&specs, inputs.clone(), |_| {});
        fixture
            .multi
            .attach_status_publisher(Arc::new(LastStatus::default()));
        fixture.converge(8);
        let runs = |fixture: &MultiFixture| {
            let budget = fixture.multi.shared_budget.lock().expect("budget");
            budget.first_sync_runs()
        };
        // The scan of the first sync goes on.
        let held = Default::default();
        let first_sync = |moved| crate::sync_round::Work {
            first: Some(held),
            first_goes_on: true,
            scans: true,
            moved,
            ..Default::default()
        };
        let mut moved = 0;
        let mut advance = |fixture: &mut MultiFixture| {
            for _ in 0..2 {
                moved += 1;
                let now = crate::clock::Clock::now(fixture.clock.as_ref());
                let at = timestamp_ms(fixture.now_ms);
                let round = &mut fixture.multi.slots[0].round;
                round.look(&first_sync(moved), String::new, now, at);
            }
        };
        advance(&mut fixture);
        fixture.multi.set_the_speed_of_a_first_sync();
        assert!(runs(&fixture));

        the_first_sync_runs_at_full_speed(&mut fixture, false);
        fixture.multi.set_the_speed_of_a_first_sync();
        assert!(!runs(&fixture), "the answer of the user");
        the_first_sync_runs_at_full_speed(&mut fixture, true);
        fixture.multi.set_the_speed_of_a_first_sync();
        assert!(runs(&fixture));

        let still = constants::engine::SYNC_STANDS_STILL_SECONDS;
        fixture.clock.advance(Duration::from_secs(still));
        fixture.multi.set_the_speed_of_a_first_sync();
        assert!(!runs(&fixture), "it stands still");
        advance(&mut fixture);
        fixture.multi.set_the_speed_of_a_first_sync();
        assert!(runs(&fixture), "the first byte brings it back");

        for (is_paused, why) in [(true, "a pause"), (false, "and its end")] {
            let control = &fixture.multi.slots[0].control;
            match is_paused {
                true => control.request_pause(),
                false => control.request_resume(),
            }
            fixture.tick(300);
            advance(&mut fixture);
            fixture.multi.set_the_speed_of_a_first_sync();
            assert_eq!(runs(&fixture), !is_paused, "{why}");
        }
    }

    /// The runtime tells the statistics why it is slow, and that a pause is
    /// no slowness.
    #[test]
    fn the_statistics_hear_of_the_battery_and_of_a_pause() {
        use vapor_shared::statistics::{Counts, SlowCause};
        let mut fixture = MultiFixture::new(&[("work", SyncMode::TwoWay, false)]);
        fixture.multi.collect_statistics();
        fixture.converge(8);
        let counted = |fixture: &MultiFixture| {
            let statistics = fixture.multi.statistics().expect("statistics");
            let mut sum = Counts::default();
            for row in statistics.not_written().1 {
                if row.profile == "work" {
                    sum.add(&row.counts);
                }
            }
            sum
        };
        let on_battery = vapor_shared::ThrottleInputs {
            on_battery: true,
            ..vapor_shared::ThrottleInputs::default()
        };
        let tick = |fixture: &mut MultiFixture| {
            fixture.clock.advance(Duration::from_secs(1));
            fixture.now_ms += 1_000;
            let now = timestamp_ms(fixture.now_ms);
            let runtime = fixture.multi.runtime_for("work").expect("runtime");
            runtime.tick_with_inputs(now, on_battery).expect("a tick");
        };
        let battery = SlowCause::Battery as usize;
        // A folder of files, so that there is work for some ticks.
        for file in 0..40 {
            let path = fixture.local_roots["work"].join(format!("{file}.txt"));
            std::fs::write(&path, b"text").expect("a file");
            fixture.record_local_event("work", &path, WatchEventKind::Created);
        }
        for _ in 0..12 {
            tick(&mut fixture);
        }
        let slow = counted(&fixture);
        assert!(slow.slowed_ms[battery] > 0, "{slow:?}");
        assert_eq!(slow.paused_ms, 0);

        fixture.multi.slots[0].control.request_pause();
        for _ in 0..10 {
            tick(&mut fixture);
        }
        let paused = counted(&fixture);
        // The pause begins with the first of these ticks.
        assert!(paused.paused_ms >= 8_000, "{paused:?}");
        assert!(
            paused.slowed_ms[battery] <= slow.slowed_ms[battery] + 2_000,
            "{paused:?}"
        );
    }

    /// Files with a marked word in every name go both ways. The statistics
    /// count them, and the word is nowhere in what they keep.
    #[test]
    fn the_statistics_count_both_directions_and_keep_no_name() {
        const WORD: &str = "marzipan";
        let mut fixture = MultiFixture::new(&[("work", SyncMode::TwoWay, false)]);
        fixture.multi.collect_statistics();
        fixture.converge(8);
        let local = fixture.local_roots["work"].join(WORD);
        let cloud = fixture.cloud_roots["work"].clone();
        std::fs::create_dir(&local).expect("folder");
        std::fs::write(local.join("up-marzipan.txt"), b"up").expect("a file here");
        fixture.record_local_event("work", &local, WatchEventKind::Created);
        fixture.record_local_event(
            "work",
            &local.join("up-marzipan.txt"),
            WatchEventKind::Created,
        );
        fixture.converge(16);
        assert!(cloud.join(WORD).join("up-marzipan.txt").exists());
        std::fs::write(cloud.join("down-marzipan.txt"), b"down").expect("a file there");
        let seen_at = timestamp_ms(fixture.now_ms);
        fixture.feeds["work"].emit_created(cloud.join("down-marzipan.txt"), seen_at);
        fixture.converge(16);
        assert!(
            fixture.local_roots["work"]
                .join("down-marzipan.txt")
                .exists()
        );

        let statistics = fixture.multi.statistics().expect("statistics");
        statistics.end(timestamp_ms(fixture.now_ms));
        let state = fixture._temp.path().join("state");
        let history = crate::statistics::read_history(&state).expect("history");
        let mut sum = vapor_shared::statistics::Counts::default();
        for row in &history.rows {
            if row.profile == "work" && row.span_seconds == constants::statistics::HOUR_SPAN_SECONDS
            {
                sum.add(&row.counts);
            }
        }
        assert_eq!((sum.up.added, sum.up.bytes), (1, 2));
        assert_eq!((sum.down.added, sum.down.bytes), (1, 4));
        assert_eq!(sum.up.times.files(), 1);
        assert_eq!(
            sum.up.times.parts_ms.iter().sum::<u64>(),
            sum.up.times.slowest_ms
        );
        assert!(sum.up.times.slowest_ms > 0);
        assert!(sum.ran_ms > 0);

        // The rows are in the log until it moves into the file.
        let mut bytes = Vec::new();
        for end in ["", "-wal"] {
            let name = format!("{}{end}", constants::runtime::STATISTICS_DATABASE_FILE_NAME);
            bytes.extend(std::fs::read(state.join(name)).expect("the file"));
        }
        let holds = |word: &str| bytes.windows(word.len()).any(|at| at == word.as_bytes());
        assert!(holds("work"), "the rows are not in these files");
        assert!(!holds(WORD), "a name is in the file of the statistics");
    }

    /// The trash of a profile has a folder of this install on another
    /// volume only when `vapor.json` stores the device id: an id that
    /// changes at each start would leave a folder behind at each start.
    #[test]
    fn the_trash_has_a_folder_on_another_volume_only_for_a_stored_device_id() {
        for stored in [true, false] {
            let temp = TempDir::new().expect("temp dir");
            let (local_root, cloud_root) = (temp.path().join("local"), temp.path().join("cloud"));
            for root in [&local_root, &cloud_root] {
                std::fs::create_dir_all(root).expect("root");
            }
            let mut multi = MultiProfileRuntime::start_with_state_root(
                vec![ResolvedProfile {
                    id: "default".to_string(),
                    name: "default".to_string(),
                    provider_kind: "filesystem".to_string(),
                    scope: SyncScope {
                        local_root: Some(local_root),
                        cloud_root: cloud_root.to_string_lossy().into_owned(),
                        sync_mode: SyncMode::TwoWay,
                    },
                    enabled: true,
                    invalid: None,
                }],
                EventPathFilterOptions::default(),
                Arc::new(StaticMetricsSampler::default()),
                Arc::new(ManualClock::at_now()),
                DeviceId {
                    id: "testdev",
                    stored,
                },
                false,
                Some(temp.path().join("state")),
                crate::resource_budget::EffectiveBudgetConfig::resolve(
                    &vapor_shared::config::VaporConfig::default(),
                ),
            )
            .expect("multi runtime");
            let scope = multi
                .runtime_for("default")
                .expect("runtime")
                .trash()
                .expect("a trash")
                .volume_scope()
                .map(str::to_string);
            let expected = stored
                .then(|| vapor_shared::runtime_paths::volume_trash_scope("testdev"))
                .flatten();
            assert_eq!(scope, expected, "stored: {stored}");
        }
    }

    /// A profile whose adopted local root is gone at start.
    fn parked_profile() -> (TempDir, Arc<ManualClock>, MultiProfileRuntime, PathBuf) {
        parked_profile_in(SyncMode::TwoWay)
    }

    /// Starts the daemon for one profile in `sync_mode`, with the
    /// folders `home/local` and `cloud` of `temp`.
    fn start_one_profile(
        temp: &TempDir,
        clock: &Arc<ManualClock>,
        sync_mode: SyncMode,
    ) -> MultiProfileRuntime {
        MultiProfileRuntime::start_with_state_root(
            vec![ResolvedProfile {
                id: "default".to_string(),
                name: "default".to_string(),
                provider_kind: "filesystem".to_string(),
                scope: SyncScope {
                    local_root: Some(temp.path().join("home/local")),
                    cloud_root: temp.path().join("cloud").to_string_lossy().into_owned(),
                    sync_mode,
                },
                enabled: true,
                invalid: None,
            }],
            EventPathFilterOptions::default(),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            DeviceId::stored("testdev"),
            false,
            Some(temp.path().join("state")),
            crate::resource_budget::EffectiveBudgetConfig::resolve(
                &vapor_shared::config::VaporConfig::default(),
            ),
        )
        .expect("multi runtime")
    }

    /// Runs `pass` until `done`: `passes` times, then until 60 seconds of
    /// real time are over, so a test that fails ends. The feed of a cloud
    /// folder on a disk has a real watcher, and it asks the system clock
    /// if a file there is still being written: a download that waits for
    /// that needs real time, and then a later time of the manual clock.
    /// So each pass moves the manual clock, and the ones after `passes`
    /// also wait a moment.
    fn passes_until<S>(
        state: &mut S,
        passes: usize,
        mut pass: impl FnMut(&mut S),
        mut done: impl FnMut(&mut S) -> bool,
    ) -> bool {
        let end = Instant::now() + Duration::from_secs(60);
        let mut passed = 0;
        while passed < passes || Instant::now() < end {
            if done(state) {
                return true;
            }
            if passed >= passes {
                std::thread::sleep(Duration::from_millis(5));
            }
            pass(state);
            passed += 1;
        }
        done(state)
    }

    /// Whether `file` comes to its place, in passes 6 seconds apart. They
    /// go on for the first 30 while the profile has work.
    fn arrives(multi: &mut MultiProfileRuntime, clock: &ManualClock, file: &Path) -> bool {
        let mut state = (multi, 0, true);
        passes_until(
            &mut state,
            30,
            |(multi, passed, has_work)| {
                clock.advance(Duration::from_secs(6));
                clock.advance_system(Duration::from_secs(6));
                *has_work = multi.tick_all(clock.now_system()).any_pending_work;
                *passed += 1;
            },
            |(_, passed, has_work)| file.exists() && (!*has_work || *passed >= 30),
        )
    }

    /// A profile in `sync_mode` that adopted its roots and synced
    /// `kept.txt`, and whose daemon stopped.
    fn synced_profile_in(sync_mode: SyncMode) -> (TempDir, Arc<ManualClock>, PathBuf) {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let local_root = temp.path().join("home/local");
        std::fs::create_dir_all(&local_root).expect("local root");
        let cloud_root = temp.path().join("cloud");
        std::fs::create_dir_all(&cloud_root).expect("cloud root");
        {
            // The file starts on the side that the mode sends from.
            let (from, to) = match sync_mode {
                SyncMode::PullOnly => (&cloud_root, &local_root),
                _ => (&local_root, &cloud_root),
            };
            std::fs::write(from.join("kept.txt"), b"kept").expect("seed");
            let mut multi = start_one_profile(&temp, &clock, sync_mode);
            if sync_mode != SyncMode::TwoWay {
                // The yes comes after the first look at both roots.
                multi.tick_all(clock.now_system());
                multi
                    .runtime_for("default")
                    .expect("runtime")
                    .acknowledge_one_way_mode(clock.now_system());
            }
            assert!(
                arrives(&mut multi, &clock, &to.join("kept.txt")),
                "baseline sync"
            );
        }
        (temp, clock, local_root)
    }

    /// A profile in `sync_mode` that synced one file, and whose local
    /// root is not there when the daemon starts again.
    fn parked_profile_in(
        sync_mode: SyncMode,
    ) -> (TempDir, Arc<ManualClock>, MultiProfileRuntime, PathBuf) {
        let (temp, clock, local_root) = synced_profile_in(sync_mode);
        // The volume is unplugged before the next start.
        std::fs::rename(&local_root, temp.path().join("parked")).expect("unplug");
        let multi = start_one_profile(&temp, &clock, sync_mode);
        assert_eq!(multi.failed_profile_count(), 1);
        let summary = &multi.profile_summaries()[0];
        assert!(
            summary
                .failed_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("is missing")),
            "{summary:?}"
        );
        assert!(
            !local_root.exists(),
            "a once-adopted root is never re-created silently"
        );
        (temp, clock, multi, local_root)
    }

    #[test]
    fn a_parked_profile_is_composed_again_when_its_local_root_returns() {
        let (temp, clock, mut multi, local_root) = parked_profile();
        let db = DurableStateDb::open(temp.path().join("state/profiles/default/vapor.sqlite"))
            .expect("open");
        let decision = db
            .open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root),
            )
            .expect("query")
            .expect("a root-missing decision is open while parked");
        assert_eq!(decision.evidence["side"], "local");
        drop(db);

        // The volume comes back, marker and all.
        std::fs::rename(temp.path().join("parked"), &local_root).expect("plug in");
        for _ in 0..4 {
            clock.advance(Duration::from_secs(16));
            clock.advance_system(Duration::from_secs(16));
            multi.tick_all(clock.now_system());
        }
        assert_eq!(
            multi.failed_profile_count(),
            0,
            "the profile is composed again"
        );
        assert_eq!(multi.profile_summaries()[0].run_state, RunState::Running);
        let db = DurableStateDb::open(temp.path().join("state/profiles/default/vapor.sqlite"))
            .expect("open");
        assert!(
            db.open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root)
            )
            .expect("query")
            .is_none(),
            "the question is withdrawn"
        );
        // And the profile syncs: a new file reaches the cloud.
        std::fs::write(local_root.join("after.txt"), b"after").expect("write");
        let runtime = multi.runtime_for("default").expect("runtime");
        let recorder = runtime.event_recorder().expect("recorder");
        crate::fs_events::FsEventRecording::record_event(
            recorder.as_ref(),
            FsEventRecord {
                path: vapor_shared::paths::canonicalize(&local_root)
                    .expect("canonical")
                    .join("after.txt"),
                kind: crate::fs_events::FsEventKind::Created,
                observed_at: clock.now_system(),
            },
        );
        for _ in 0..30 {
            clock.advance(Duration::from_secs(6));
            clock.advance_system(Duration::from_secs(6));
            let report = multi.tick_all(clock.now_system());
            if !report.any_pending_work && temp.path().join("cloud/after.txt").exists() {
                break;
            }
        }
        assert!(temp.path().join("cloud/after.txt").exists());
    }

    #[test]
    fn a_parked_profile_recreates_its_local_root_on_request() {
        let (temp, clock, mut multi, local_root) = parked_profile();
        let mut db = DurableStateDb::open(temp.path().join("state/profiles/default/vapor.sqlite"))
            .expect("open");
        let decision = db
            .open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root),
            )
            .expect("query")
            .expect("decision");
        db.resolve_decision(
            decision.id,
            crate::root_identity::OPTION_RECREATE,
            clock.now_system(),
        )
        .expect("resolve");
        drop(db);
        for _ in 0..4 {
            clock.advance(Duration::from_secs(16));
            clock.advance_system(Duration::from_secs(16));
            multi.tick_all(clock.now_system());
        }
        assert!(local_root.is_dir(), "re-created on request");
        assert!(
            local_root
                .join(constants::provider::ROOT_MARKER_FILE_NAME)
                .is_file(),
            "and adopted afresh"
        );
        assert_eq!(multi.failed_profile_count(), 0);
        // The cloud fills the empty folder: nothing is deleted anywhere.
        assert!(arrives(&mut multi, &clock, &local_root.join("kept.txt")));
        assert_eq!(
            std::fs::read(local_root.join("kept.txt")).expect("downloaded"),
            b"kept"
        );
        assert!(temp.path().join("cloud/kept.txt").exists());
    }

    /// Takes away each look at what is in `folder`. `false` when this
    /// user is one that permissions do not stop.
    #[cfg(unix)]
    fn refuse_looks_in(folder: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o000)).expect("lock");
        if std::fs::metadata(folder.join("local")).is_err() {
            return true;
        }
        permit_new_folders_in(folder);
        false
    }

    #[cfg(unix)]
    fn run_status(multi: &mut MultiProfileRuntime) -> vapor_shared::StatusSnapshot {
        let runtime = multi.runtime_for("default").expect("runtime");
        runtime.app().snapshot().clone()
    }

    /// The system can refuse a look at the local root: a permission of
    /// a folder above it, the privacy rules of macOS. That does not say
    /// that the folder is gone.
    #[cfg(unix)]
    #[test]
    fn an_adopted_local_root_that_the_system_refuses_holds_with_its_cause_and_no_question() {
        for sync_mode in [SyncMode::TwoWay, SyncMode::PushOnly, SyncMode::PullOnly] {
            for refused_at_start in [true, false] {
                let case = format!("{sync_mode:?}, refused at start: {refused_at_start}");
                let (temp, clock, local_root) = synced_profile_in(sync_mode);
                let home = temp.path().join("home");
                let cloud_file = temp.path().join("cloud/kept.txt");
                let questions = || {
                    DurableStateDb::open(temp.path().join("state/profiles/default/vapor.sqlite"))
                        .expect("open")
                        .decisions(false)
                        .expect("decisions")
                };
                let check = |multi: &mut MultiProfileRuntime| {
                    for _ in 0..4 {
                        clock.advance(Duration::from_secs(16));
                        clock.advance_system(Duration::from_secs(16));
                        multi.tick_all(clock.now_system());
                    }
                };
                // A second name of the file, out of the refused folder:
                // a change through it is one that no event tells.
                let second_name = temp.path().join("second-name.txt");
                std::fs::hard_link(local_root.join("kept.txt"), &second_name).expect("link");
                let mut multi = if refused_at_start {
                    if !refuse_looks_in(&home) {
                        return;
                    }
                    start_one_profile(&temp, &clock, sync_mode)
                } else {
                    let mut multi = start_one_profile(&temp, &clock, sync_mode);
                    check(&mut multi);
                    assert_eq!(
                        multi.profile_summaries()[0].run_state,
                        RunState::Running,
                        "{case}"
                    );
                    if !refuse_looks_in(&home) {
                        return;
                    }
                    multi
                };
                check(&mut multi);
                std::fs::write(&second_name, b"changed while refused").expect("change");

                let status = run_status(&mut multi);
                let asked = questions();
                let row = &multi.aggregate_status(clock.now_system()).profiles[0];
                permit_new_folders_in(&home);
                assert_eq!(status.run_state, RunState::Error, "{case}");
                let folder = row.refused_folder.as_ref().expect(&case);
                assert_eq!(folder.by, "permissions", "{case}");
                // A runtime has its links resolved, and so has its reason.
                assert!(
                    folder.path.ends_with(&local_root.display().to_string())
                        && status.reason.contains(&format!(" {}", folder.path)),
                    "{case}: {folder:?} in {:?}",
                    status.reason
                );
                assert!(
                    status.reason.contains("cannot read")
                        && status.reason.contains(&local_root.display().to_string())
                        && status.reason.contains("permission denied"),
                    "{case}: the reason names the folder and the cause: {:?}",
                    status.reason
                );
                assert_eq!(
                    asked,
                    vec![],
                    "{case}: the folder is not known to be missing"
                );

                // It can be read again: the profile syncs, with what
                // changed in the meantime, and nothing was taken for a
                // deletion.
                check(&mut multi);
                let settled = || {
                    let text = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
                    let wanted = match sync_mode {
                        SyncMode::PullOnly => "kept",
                        _ => "changed while refused",
                    };
                    text(&cloud_file) == wanted && text(&local_root.join("kept.txt")) == wanted
                };
                assert!(
                    passes_until(&mut multi, 30, |multi| check(multi), |_| settled()),
                    "{case}: the change has to sync"
                );
                let status = run_status(&mut multi);
                assert_eq!(status.run_state, RunState::Running, "{case}: {status:?}");
                assert_eq!(multi.failed_profile_count(), 0, "{case}");
                assert_eq!(questions(), vec![], "{case}");
                assert!(local_root.join("kept.txt").exists(), "{case}");
                assert!(cloud_file.exists(), "{case}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_local_root_that_goes_while_the_system_refuses_it_asks_once_that_shows() {
        let (temp, clock, local_root) = synced_profile_in(SyncMode::TwoWay);
        let home = temp.path().join("home");
        if !refuse_looks_in(&home) {
            return;
        }
        let mut multi = start_one_profile(&temp, &clock, SyncMode::TwoWay);
        permit_new_folders_in(&home);
        std::fs::rename(&local_root, temp.path().join("parked")).expect("unplug");
        clock.advance(Duration::from_secs(16));
        clock.advance_system(Duration::from_secs(16));
        multi.tick_all(clock.now_system());

        let status = run_status(&mut multi);
        assert!(status.reason.contains("is missing"), "{status:?}");
        let asked = DurableStateDb::open(temp.path().join("state/profiles/default/vapor.sqlite"))
            .expect("open")
            .open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root),
            )
            .expect("query");
        assert!(asked.is_some());
        assert!(!local_root.exists(), "never re-created silently");
    }

    /// Takes the write permission of `folder` away. `false` when this
    /// user is one that permissions do not stop.
    #[cfg(unix)]
    fn refuse_new_folders_in(folder: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o555)).expect("lock");
        let probe = folder.join("probe");
        if std::fs::create_dir(&probe).is_err() {
            return true;
        }
        vapor_platform::fs_ops::remove_empty_folder(&probe).expect("probe");
        permit_new_folders_in(folder);
        false
    }

    #[cfg(unix)]
    fn permit_new_folders_in(folder: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755)).expect("unlock");
    }

    #[cfg(unix)]
    #[test]
    fn a_first_folder_that_the_system_refuses_holds_with_its_cause_until_it_can_be_made() {
        for sync_mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
            let temp = TempDir::new().expect("temp dir");
            let clock = Arc::new(ManualClock::at_now());
            let cloud_root = temp.path().join("cloud");
            std::fs::create_dir_all(&cloud_root).expect("cloud root");
            std::fs::write(cloud_root.join("kept.txt"), b"kept").expect("cloud file");
            let locked = temp.path().join("locked");
            std::fs::create_dir_all(&locked).expect("parent");
            let local_root = locked.join("sync");
            let database = temp.path().join("state/profiles/default/vapor.sqlite");
            std::fs::create_dir_all(database.parent().expect("parent")).expect("state");
            // The user confirmed the mode while the folder was not there.
            if sync_mode != SyncMode::TwoWay {
                record_a_yes(
                    &mut DurableStateDb::open(&database).expect("open"),
                    sync_mode,
                    &vapor_shared::paths::canonicalize_ahead(&local_root),
                    &cloud_root.to_string_lossy(),
                    &EventPathFilterOptions::default(),
                    clock.now_system(),
                );
            }
            if !refuse_new_folders_in(&locked) {
                return;
            }
            let mut multi = MultiProfileRuntime::start_with_state_root(
                vec![ResolvedProfile {
                    id: "default".to_string(),
                    name: "default".to_string(),
                    provider_kind: "filesystem".to_string(),
                    scope: SyncScope {
                        local_root: Some(local_root.clone()),
                        cloud_root: cloud_root.to_string_lossy().into_owned(),
                        sync_mode,
                    },
                    enabled: true,
                    invalid: None,
                }],
                EventPathFilterOptions::default(),
                Arc::new(StaticMetricsSampler::default()),
                clock.clone(),
                DeviceId::stored("testdev"),
                false,
                Some(temp.path().join("state")),
                crate::resource_budget::EffectiveBudgetConfig::resolve(
                    &vapor_shared::config::VaporConfig::default(),
                ),
            )
            .expect("multi runtime");
            let check = |multi: &mut MultiProfileRuntime| {
                clock.advance(Duration::from_secs(16));
                clock.advance_system(Duration::from_secs(16));
                multi.tick_all(clock.now_system());
            };
            check(&mut multi);
            check(&mut multi);

            let summary = &multi.profile_summaries()[0];
            let reason = summary.failed_reason.clone().unwrap_or_default();
            assert_eq!(summary.run_state, RunState::Error, "{sync_mode:?}");
            assert!(
                reason.contains(&local_root.display().to_string())
                    && reason.contains("permission denied"),
                "{sync_mode:?}: the reason names the folder and the cause: {reason:?}"
            );
            let questions = || {
                DurableStateDb::open(&database)
                    .expect("open")
                    .decisions(true)
                    .expect("decisions")
            };
            assert_eq!(
                questions(),
                vec![],
                "{sync_mode:?}: a folder that Vapor makes itself is no question"
            );

            permit_new_folders_in(&locked);
            check(&mut multi);
            assert!(local_root.is_dir(), "{sync_mode:?}: the folder is made");
            assert_eq!(multi.failed_profile_count(), 0, "{sync_mode:?}");

            // The folder that Vapor made is empty. The cloud fills it.
            for _ in 0..30 {
                clock.advance(Duration::from_secs(6));
                clock.advance_system(Duration::from_secs(6));
                multi.tick_all(clock.now_system());
            }
            assert!(cloud_root.join("kept.txt").exists(), "{sync_mode:?}");
            assert_eq!(questions(), vec![], "{sync_mode:?}");
            assert!(
                arrives(&mut multi, &clock, &local_root.join("kept.txt")),
                "{sync_mode:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_recreate_that_the_system_refuses_shows_its_cause_and_stays_the_order() {
        let (temp, clock, mut multi, local_root) = parked_profile();
        let database = temp.path().join("state/profiles/default/vapor.sqlite");
        let mut db = DurableStateDb::open(&database).expect("open");
        let decision = db
            .open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root),
            )
            .expect("query")
            .expect("decision");
        db.resolve_decision(
            decision.id,
            crate::root_identity::OPTION_RECREATE,
            clock.now_system(),
        )
        .expect("resolve");
        drop(db);
        let home = local_root.parent().expect("parent");
        if !refuse_new_folders_in(home) {
            return;
        }
        let check = |multi: &mut MultiProfileRuntime| {
            for _ in 0..3 {
                clock.advance(Duration::from_secs(16));
                clock.advance_system(Duration::from_secs(16));
                multi.tick_all(clock.now_system());
            }
        };
        check(&mut multi);
        let summary = multi.profile_summaries()[0].clone();
        let asked = DurableStateDb::open(&database)
            .expect("open")
            .decisions(false)
            .expect("decisions");
        permit_new_folders_in(home);
        let reason = summary.failed_reason.unwrap_or_default();
        assert!(
            reason.contains(&local_root.display().to_string())
                && reason.contains("permission denied"),
            "the reason names the folder and the cause: {reason:?}"
        );
        assert_eq!(asked, vec![], "the answer is given: nothing asks again");

        check(&mut multi);
        assert!(local_root.is_dir(), "the order is carried out");
        assert_eq!(multi.failed_profile_count(), 0);
    }

    #[test]
    fn a_folder_that_was_made_and_cannot_be_taken_does_not_read_as_refused() {
        let (_temp, clock, mut multi, local_root) = parked_profile();
        multi.parked_recreates.push(ParkedRecreate {
            profile_id: "default".to_string(),
            root: local_root.clone(),
            decision_id: 1,
            call: crate::provider_jobs::ProviderCall::start(
                &crate::provider_jobs::ProviderCallMode::Inline,
                "recreate-local-root",
                || crate::root_identity::LocalRootLook::Present(Err("the disk is full".into())),
            ),
        });
        multi.tick_all(clock.now_system());
        let reason = multi.profile_summaries()[0]
            .failed_reason
            .clone()
            .unwrap_or_default();
        assert!(
            reason.contains("is there") && reason.contains("the disk is full"),
            "{reason:?}"
        );
        assert!(!reason.contains("cannot make"), "{reason:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_parked_profile_takes_an_answer_that_names_its_folder_another_way() {
        // The runtime names a folder by its resolved path, and a parked
        // profile by the path in the configuration: `/tmp` and
        // `/private/tmp` on macOS.
        let (temp, clock, mut multi, local_root) = parked_profile();
        let alias = temp.path().join("alias");
        let home = local_root.parent().expect("parent");
        std::os::unix::fs::symlink(home, &alias).expect("alias");
        let spelled = alias.join(local_root.file_name().expect("name"));
        let mut db = DurableStateDb::open(temp.path().join("state/profiles/default/vapor.sqlite"))
            .expect("open");
        let parked_question = db
            .open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root),
            )
            .expect("query")
            .expect("decision");
        db.withdraw_decision(parked_question.id, clock.now_system())
            .expect("withdraw");
        let answered = db
            .create_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                crate::state_db::DecisionScope::Profile,
                Some(&spelled),
                &parked_question.question,
                &parked_question.options,
                &serde_json::json!({ "side": "local", "root": spelled.display().to_string() }),
                clock.now_system(),
            )
            .expect("question");
        db.resolve_decision(
            answered,
            crate::root_identity::OPTION_RECREATE,
            clock.now_system(),
        )
        .expect("resolve");
        drop(db);
        for _ in 0..4 {
            clock.advance(Duration::from_secs(16));
            clock.advance_system(Duration::from_secs(16));
            multi.tick_all(clock.now_system());
        }
        assert!(local_root.is_dir(), "the answer was not carried out");
        assert_eq!(multi.failed_profile_count(), 0);
    }

    #[test]
    fn a_recreate_for_a_parked_folder_that_came_back_keeps_its_index() {
        let (temp, clock, mut multi, local_root) = parked_profile();
        let database = temp.path().join("state/profiles/default/vapor.sqlite");
        let mut db = DurableStateDb::open(&database).expect("open");
        let rows = db.sync_index_count().expect("rows");
        assert!(rows > 0);
        let decision = db
            .open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root),
            )
            .expect("query")
            .expect("decision");
        db.resolve_decision(
            decision.id,
            crate::root_identity::OPTION_RECREATE,
            clock.now_system(),
        )
        .expect("resolve");
        drop(db);
        // The volume comes back before the answer is carried out.
        std::fs::rename(temp.path().join("parked"), &local_root).expect("plug in");
        clock.advance(Duration::from_secs(16));
        clock.advance_system(Duration::from_secs(16));
        multi.tick_all(clock.now_system());
        // Read before a scan of the composed profile can write rows again.
        let kept = DurableStateDb::open(&database)
            .expect("open")
            .sync_index_count()
            .expect("rows");
        assert_eq!(
            kept, rows,
            "the answer dropped the index of the folder that came back"
        );
        for _ in 0..3 {
            clock.advance(Duration::from_secs(16));
            clock.advance_system(Duration::from_secs(16));
            multi.tick_all(clock.now_system());
        }
        assert_eq!(multi.failed_profile_count(), 0);
        let db = DurableStateDb::open(&database).expect("open");
        assert!(
            db.decision(decision.id)
                .expect("read")
                .expect("kept")
                .applied_at
                .is_some(),
            "the answer is closed"
        );
        assert_eq!(
            db.sync_index_count().expect("rows"),
            rows,
            "the answer dropped the index of the folder that came back"
        );
    }

    #[test]
    fn a_parked_recreate_that_a_change_of_mode_overtakes_adopts_nothing() {
        use crate::root_identity::{RootSide, recorded_identity};
        let (temp, clock, mut multi, local_root) = parked_profile();
        let database = temp.path().join("state/profiles/default/vapor.sqlite");
        let mut db = DurableStateDb::open(&database).expect("open");
        let adopted = recorded_identity(&db, RootSide::Local)
            .expect("read")
            .expect("adopted");
        let decision = db
            .open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root),
            )
            .expect("query")
            .expect("decision");
        db.resolve_decision(
            decision.id,
            crate::root_identity::OPTION_RECREATE,
            clock.now_system(),
        )
        .expect("resolve");
        drop(db);
        // A worker of the two-way profile makes the folder. Before its
        // result lands, the profile is parked again in push-only, where
        // the folder on this device is the source of truth.
        let made = local_root.clone();
        let call = crate::provider_jobs::ProviderCall::start(
            &crate::provider_jobs::ProviderCallMode::Inline,
            "recreate-local-root",
            move || {
                crate::root_identity::look_at_local_root(
                    &made,
                    crate::root_identity::LocalRootTask::Recreate,
                    None,
                    "dev",
                    SystemTime::now(),
                )
            },
        );
        multi.parked_recreates.push(ParkedRecreate {
            profile_id: "default".to_string(),
            root: local_root.clone(),
            decision_id: decision.id,
            call,
        });
        assert!(local_root.is_dir(), "the worker made the folder");
        multi
            .slots
            .iter_mut()
            .find(|slot| slot.profile.id == "default")
            .expect("slot")
            .profile
            .scope
            .sync_mode = SyncMode::PushOnly;
        clock.advance(Duration::from_secs(16));
        clock.advance_system(Duration::from_secs(16));
        multi.tick_all(clock.now_system());
        assert_eq!(
            recorded_identity(
                &DurableStateDb::open(&database).expect("open"),
                RootSide::Local
            )
            .expect("read")
            .as_deref(),
            Some(adopted.as_str()),
            "the empty folder became the source of truth of a push-only profile"
        );
    }

    #[test]
    fn a_stop_after_a_parked_recreate_made_the_folder_finishes_the_answer_at_the_next_start() {
        use crate::root_identity::{DECISION_KIND, LocalRootLook, RootSide, recorded_identity};
        let (temp, clock, multi, local_root) = parked_profile();
        let database = temp.path().join("state/profiles/default/vapor.sqlite");
        let mut db = DurableStateDb::open(&database).expect("open");
        let decision = db
            .open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root),
            )
            .expect("query")
            .expect("decision");
        db.resolve_decision(
            decision.id,
            crate::root_identity::OPTION_RECREATE,
            clock.now_system(),
        )
        .expect("resolve");
        drop(db);
        // The answer records the folder that it makes, a worker makes
        // it, and the daemon stops before the tick that records it.
        let profile = multi
            .slots
            .iter()
            .find(|slot| slot.profile.id == "default")
            .expect("slot")
            .profile
            .clone();
        let creation = multi
            .recreate_answer(&profile, &local_root, clock.now_system())
            .expect("answer")
            .expect("recreate");
        assert!(matches!(
            crate::root_identity::look_at_local_root(
                &local_root,
                crate::root_identity::LocalRootTask::Recreate,
                Some(&creation.root_id),
                "testdev",
                clock.now_system(),
            ),
            LocalRootLook::Adopted { marker: Ok(_), .. }
        ));
        drop(multi);
        let mut multi = MultiProfileRuntime::start_with_state_root(
            vec![profile],
            EventPathFilterOptions::default(),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            DeviceId::stored("testdev"),
            false,
            Some(temp.path().join("state")),
            crate::resource_budget::EffectiveBudgetConfig::resolve(
                &vapor_shared::config::VaporConfig::default(),
            ),
        )
        .expect("multi runtime");
        for _ in 0..4 {
            clock.advance(Duration::from_secs(16));
            clock.advance_system(Duration::from_secs(16));
            multi.tick_all(clock.now_system());
        }
        assert_eq!(multi.failed_profile_count(), 0);
        let db = DurableStateDb::open(&database).expect("open");
        assert!(
            db.decision(decision.id)
                .expect("read")
                .expect("kept")
                .applied_at
                .is_some(),
            "the answer is applied"
        );
        assert!(
            db.decisions(true)
                .expect("decisions")
                .iter()
                .all(|decision| decision.kind != DECISION_KIND),
            "a question asked about the folder that the answer made"
        );
        assert_eq!(
            recorded_identity(&db, RootSide::Local).expect("read"),
            Some(creation.root_id)
        );
        assert!(
            db.state(constants::state::LOCAL_ROOT_PENDING_KEY)
                .expect("read")
                .is_none(),
            "the record of the folder outlived its answer"
        );
    }

    #[test]
    fn a_parked_pull_only_recreate_asks_for_the_mirror_again() {
        // The folder that the answer makes is another root: the mirror
        // fills it only after the user confirms pull-only for it.
        let (temp, clock, mut multi, local_root) = parked_profile_in(SyncMode::PullOnly);
        let database = temp.path().join("state/profiles/default/vapor.sqlite");
        let mut db = DurableStateDb::open(&database).expect("open");
        let decision = db
            .open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root),
            )
            .expect("query")
            .expect("decision");
        db.resolve_decision(
            decision.id,
            crate::root_identity::OPTION_RECREATE,
            clock.now_system(),
        )
        .expect("resolve");
        drop(db);
        let held = |multi: &mut MultiProfileRuntime| {
            let runtime = multi.runtime_for("default").expect("composed");
            // The question names the folder by its resolved path.
            let root = runtime.sync_scope().local_root.clone();
            runtime
                .state_db()
                .open_decision(crate::one_way::DECISION_KIND, root.as_deref())
                .expect("query")
                .is_some()
                && runtime
                    .app()
                    .snapshot()
                    .reason
                    .contains("needs your confirmation")
        };
        for _ in 0..30 {
            clock.advance(Duration::from_secs(6));
            clock.advance_system(Duration::from_secs(6));
            multi.tick_all(clock.now_system());
        }
        assert!(local_root.is_dir(), "re-created on request");
        assert_eq!(multi.failed_profile_count(), 0);
        assert!(held(&mut multi), "the mirror runs with no confirmation");
        assert!(
            !local_root.join("kept.txt").exists(),
            "the mirror filled the folder before the confirmation"
        );
        multi
            .runtime_for("default")
            .expect("composed")
            .acknowledge_one_way_mode(clock.now_system());
        assert!(arrives(&mut multi, &clock, &local_root.join("kept.txt")));
        assert_eq!(
            std::fs::read(local_root.join("kept.txt")).expect("downloaded"),
            b"kept"
        );
    }

    #[test]
    fn a_confirmation_given_before_a_recreate_does_not_cover_the_new_folder() {
        // The user answers the one-way question while the profile is
        // parked, and then `recreate`. The confirmation was for the
        // folder before, and the answer to it is not applied yet when
        // the new folder is adopted.
        let (temp, clock, mut multi, local_root) = parked_profile_in(SyncMode::PullOnly);
        let database = temp.path().join("state/profiles/default/vapor.sqlite");
        let mut db = DurableStateDb::open(&database).expect("open");
        let confirmed = db
            .decisions(true)
            .expect("history")
            .into_iter()
            .find(|decision| decision.kind == crate::one_way::DECISION_KIND)
            .expect("the confirmation of the first start");
        db.delete_state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY)
            .expect("never confirmed");
        let early = db
            .create_decision(
                crate::one_way::DECISION_KIND,
                crate::state_db::DecisionScope::Profile,
                confirmed.path.as_deref(),
                &confirmed.question,
                &confirmed.options,
                &confirmed.evidence,
                clock.now_system(),
            )
            .expect("the question of the folder before");
        db.resolve_decision(early, crate::one_way::OPTION_ENABLE, clock.now_system())
            .expect("enable");
        let missing = db
            .open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root),
            )
            .expect("query")
            .expect("decision");
        db.resolve_decision(
            missing.id,
            crate::root_identity::OPTION_RECREATE,
            clock.now_system(),
        )
        .expect("recreate");
        drop(db);
        for _ in 0..30 {
            clock.advance(Duration::from_secs(6));
            clock.advance_system(Duration::from_secs(6));
            multi.tick_all(clock.now_system());
        }
        assert!(local_root.is_dir(), "re-created on request");
        let runtime = multi.runtime_for("default").expect("composed");
        assert!(
            runtime
                .app()
                .snapshot()
                .reason
                .contains("needs your confirmation"),
            "the answer for the folder before let the mirror run: {}",
            runtime.app().snapshot().reason
        );
        assert!(
            !local_root.join("kept.txt").exists(),
            "the mirror filled the folder before the confirmation"
        );
        assert_eq!(
            runtime
                .state_db()
                .decision(early)
                .expect("read")
                .expect("kept")
                .choice
                .as_deref(),
            Some("withdrawn")
        );
    }

    /// The user gives a profile another local folder while it holds for
    /// one that nothing tells apart, as the status advises: that is a
    /// first contact, with no question and no deletion. In a one-way mode
    /// that the user confirmed for that folder, the mirror runs.
    #[test]
    fn a_profile_that_holds_for_its_local_root_takes_another_folder_with_no_question() {
        use vapor_shared::constants::state;
        for mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
            let (temp, clock, local_root) = synced_profile_in(mode);
            let database = temp.path().join("state/profiles/default/vapor.sqlite");
            let mut db = DurableStateDb::open(&database).expect("open");
            let now = clock.now_system();
            db.set_state(state::LOCAL_ROOT_IDENTITY_KEY, "", now)
                .expect("no identity");
            db.delete_state(state::LOCAL_ROOT_MARKER_KEY)
                .expect("no marker");
            let held = vapor_shared::paths::canonicalize(temp.path())
                .expect("canonical")
                .join("home/card");
            db.set_state(
                state::LOCAL_ROOT_PATH_KEY,
                held.to_str().expect("text"),
                now,
            )
            .expect("the path before");
            drop(db);
            std::fs::remove_dir_all(&local_root).expect("not the folder of the run before");
            std::fs::create_dir_all(&local_root).expect("the chosen folder");
            std::fs::write(local_root.join("chosen.txt"), b"chosen").expect("its file");

            let mut multi = start_one_profile(&temp, &clock, mode);
            let cloud_root = temp.path().join("cloud");
            for _ in 0..30 {
                clock.advance(Duration::from_secs(6));
                clock.advance_system(Duration::from_secs(6));
                multi.tick_all(clock.now_system());
            }
            assert!(
                arrives(&mut multi, &clock, &local_root.join("kept.txt")),
                "the cloud's file comes"
            );
            let runtime = multi.runtime_for("default").expect("runtime");
            assert_eq!(
                runtime.app().snapshot().run_state,
                RunState::Running,
                "{mode:?}"
            );
            assert_eq!(runtime.state_db().decisions_tally().expect("tally").open, 0);
            assert!(cloud_root.join("kept.txt").is_file(), "nothing is deleted");
            let merges = mode == SyncMode::TwoWay;
            assert_eq!(cloud_root.join("chosen.txt").is_file(), merges, "{mode:?}");
            assert_eq!(local_root.join("chosen.txt").is_file(), merges, "{mode:?}");
        }
    }

    /// The path of a held `pull-only` profile is set to another folder and
    /// back, and another disk is at the first path by then. The
    /// confirmation was for the disk before, so the mirror asks again.
    #[test]
    fn a_path_that_is_set_back_after_the_hold_ended_asks_for_the_mirror_again() {
        use vapor_shared::constants::state;
        let (temp, clock, local_root) = synced_profile_in(SyncMode::PullOnly);
        let first = vapor_shared::paths::canonicalize(&local_root).expect("canonical");
        let database = temp.path().join("state/profiles/default/vapor.sqlite");
        let cloud_root = temp.path().join("cloud").to_string_lossy().into_owned();
        let mut db = DurableStateDb::open(&database).expect("open");
        let now = clock.now_system();
        db.set_state(state::LOCAL_ROOT_IDENTITY_KEY, "", now)
            .expect("the hold");
        db.delete_state(state::LOCAL_ROOT_MARKER_KEY)
            .expect("no marker");
        assert!(
            crate::one_way::acknowledged(
                &db,
                SyncMode::PullOnly,
                &first,
                "filesystem",
                &cloud_root
            )
            .expect("read"),
            "confirmed for the first disk"
        );
        // The profile is composed on the other folder, and the daemon
        // stops before it looks at it.
        let other = temp.path().join("home/other");
        std::fs::create_dir_all(&other).expect("another folder");
        crate::root_identity::leave_an_unknown_local_root(
            &mut db,
            SyncMode::PullOnly,
            &other,
            "filesystem",
            &cloud_root,
            now,
        )
        .expect("another path");
        drop(db);
        std::fs::remove_dir_all(&local_root).expect("the first disk leaves");
        std::fs::create_dir_all(&local_root).expect("another disk");
        std::fs::write(local_root.join("theirs.txt"), b"theirs").expect("its file");

        let mut multi = start_one_profile(&temp, &clock, SyncMode::PullOnly);
        for _ in 0..12 {
            clock.advance(Duration::from_secs(6));
            clock.advance_system(Duration::from_secs(6));
            multi.tick_all(clock.now_system());
        }
        assert!(
            local_root.join("theirs.txt").is_file(),
            "the mirror ran over another disk"
        );
        let runtime = multi.runtime_for("default").expect("composed");
        let reason = runtime.app().snapshot().reason.clone();
        assert!(reason.contains("needs your confirmation"), "{reason:?}");
    }

    /// The folder above a held disk becomes a link, so the disk has
    /// another path for a while. Then the link goes, and another disk is
    /// at the first path. The confirmation for that path was for the
    /// first disk.
    #[cfg(unix)]
    #[test]
    fn a_folder_above_that_was_a_link_for_a_while_brings_no_confirmation_back() {
        use crate::root_identity::{ADOPT_FAILS, DiskHooks, NO_FOLDER_TIME};
        use vapor_shared::constants::state;
        let _hooks = DiskHooks;
        let (temp, clock, local_root) = synced_profile_in(SyncMode::PullOnly);
        let database = temp.path().join("state/profiles/default/vapor.sqlite");
        let mut db = DurableStateDb::open(&database).expect("open");
        db.set_state(state::LOCAL_ROOT_IDENTITY_KEY, "", clock.now_system())
            .expect("the hold");
        db.delete_state(state::LOCAL_ROOT_MARKER_KEY)
            .expect("no marker");
        drop(db);
        std::fs::remove_file(vapor_providers::root_marker::marker_path(&local_root))
            .expect("no marker");
        let ticks = |multi: &mut MultiProfileRuntime| {
            for _ in 0..12 {
                clock.advance(Duration::from_secs(6));
                clock.advance_system(Duration::from_secs(6));
                multi.tick_all(clock.now_system());
            }
        };

        let above = local_root.parent().expect("above").to_path_buf();
        let moved = temp.path().join("moved");
        std::fs::rename(&above, &moved).expect("the folder above moves");
        std::os::unix::fs::symlink(&moved, &above).expect("a link in its place");
        NO_FOLDER_TIME.set(true);
        ADOPT_FAILS.set(Some(std::io::ErrorKind::ReadOnlyFilesystem));
        let mut multi = start_one_profile(&temp, &clock, SyncMode::PullOnly);
        ticks(&mut multi);
        assert!(
            multi
                .runtime_for("default")
                .expect("composed")
                .local_root_unknown()
                .is_some()
        );
        drop(multi);

        std::fs::remove_file(&above).expect("the link goes");
        std::fs::create_dir_all(&local_root).expect("another disk");
        std::fs::write(local_root.join("theirs.txt"), b"theirs").expect("its file");
        NO_FOLDER_TIME.set(false);
        ADOPT_FAILS.set(None);
        let mut multi = start_one_profile(&temp, &clock, SyncMode::PullOnly);
        ticks(&mut multi);
        assert!(
            local_root.join("theirs.txt").is_file(),
            "the mirror ran over another disk"
        );
        let runtime = multi.runtime_for("default").expect("composed");
        let reason = runtime.app().snapshot().reason.clone();
        assert!(reason.contains("needs your confirmation"), "{reason:?}");
    }

    /// The local path is a link to a disk that the profile holds for, and
    /// the daemon starts while the disk is away. The path leads nowhere
    /// then, which is no other path: another disk that comes there is
    /// asked about, and a mirror that the user confirmed for the first
    /// one never runs over it.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_disk_that_is_away_is_no_other_path_for_a_profile_that_holds() {
        use vapor_shared::constants::state;
        let (temp, clock, local_root) = synced_profile_in(SyncMode::PullOnly);
        let home = vapor_shared::paths::canonicalize(local_root.parent().expect("home"))
            .expect("canonical");
        let disk = home.join("disk");
        std::fs::remove_dir_all(&local_root).expect("no folder at the path");
        std::os::unix::fs::symlink(&disk, &local_root).expect("a link to the disk");
        let database = temp.path().join("state/profiles/default/vapor.sqlite");
        let mut db = DurableStateDb::open(&database).expect("open");
        let now = clock.now_system();
        db.set_state(state::LOCAL_ROOT_IDENTITY_KEY, "", now)
            .expect("no identity");
        db.delete_state(state::LOCAL_ROOT_MARKER_KEY)
            .expect("no marker");
        db.set_state(
            state::LOCAL_ROOT_PATH_KEY,
            disk.to_str().expect("text"),
            now,
        )
        .expect("the disk that the profile holds for");
        crate::one_way::acknowledge(
            &mut db,
            SyncMode::PullOnly,
            &disk,
            "filesystem",
            &temp.path().join("cloud").to_string_lossy(),
            now,
        )
        .expect("confirmed for that disk");
        drop(db);

        let mut multi = start_one_profile(&temp, &clock, SyncMode::PullOnly);
        let ticks = |multi: &mut MultiProfileRuntime| {
            for _ in 0..12 {
                clock.advance(Duration::from_secs(6));
                clock.advance_system(Duration::from_secs(6));
                multi.tick_all(clock.now_system());
            }
        };
        ticks(&mut multi);
        std::fs::create_dir(&disk).expect("another disk");
        std::fs::write(disk.join("theirs.txt"), b"theirs").expect("its file");
        ticks(&mut multi);
        assert!(
            disk.join("theirs.txt").is_file(),
            "the mirror ran over another disk"
        );
        let runtime = multi.runtime_for("default").expect("composed");
        assert!(
            runtime
                .state_db()
                .decisions(false)
                .expect("decisions")
                .iter()
                .any(|decision| decision.kind == crate::root_identity::DECISION_KIND),
            "the profile asks about the folder: {:?}",
            runtime.app().snapshot().reason
        );
    }

    /// A `recreate` answer whose folder takes no marker, and that nothing
    /// tells from another one, waits with the cause in the status.
    #[test]
    fn a_recreate_answer_waits_for_the_marker_of_a_folder_that_nothing_tells_apart() {
        use crate::root_identity::{ADOPT_FAILS, DiskHooks, NO_FOLDER_TIME};
        let _hooks = DiskHooks;
        let (temp, clock, mut multi, local_root) = parked_profile_in(SyncMode::TwoWay);
        let mut db = DurableStateDb::open(temp.path().join("state/profiles/default/vapor.sqlite"))
            .expect("open");
        let decision = db
            .open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root),
            )
            .expect("query")
            .expect("a root-missing question");
        db.resolve_decision(
            decision.id,
            crate::root_identity::OPTION_RECREATE,
            clock.now_system(),
        )
        .expect("recreate");
        drop(db);
        NO_FOLDER_TIME.set(true);
        ADOPT_FAILS.set(Some(std::io::ErrorKind::ReadOnlyFilesystem));
        let ticks = |multi: &mut MultiProfileRuntime| {
            for _ in 0..12 {
                clock.advance(Duration::from_secs(6));
                clock.advance_system(Duration::from_secs(6));
                multi.tick_all(clock.now_system());
            }
        };
        ticks(&mut multi);
        let runtime = multi
            .runtime_for("default")
            .expect("composed on the folder that the answer made");
        assert!(
            runtime
                .state_db()
                .decision_waits_to_be_applied(decision.id)
                .expect("read"),
            "the answer is not applied yet"
        );
        let snapshot = runtime.app().snapshot().clone();
        assert_eq!(snapshot.run_state, RunState::Error);
        assert!(
            snapshot.reason.contains("from another one"),
            "{:?}",
            snapshot.reason
        );
        assert!(!local_root.join("kept.txt").exists());

        ADOPT_FAILS.set(None);
        ticks(&mut multi);
        assert!(local_root.join("kept.txt").is_file(), "the cloud fills it");
    }

    #[test]
    fn a_parked_push_only_profile_waits_for_its_local_root_and_makes_no_folder() {
        // In push-only the folder on this device is the source of truth:
        // an empty one would empty the cloud folder. The question offers
        // no answer, and one that an older question offered is refused.
        let (temp, clock, mut multi, local_root) = parked_profile_in(SyncMode::PushOnly);
        let database = temp.path().join("state/profiles/default/vapor.sqlite");
        let question = |db: &DurableStateDb| {
            db.open_decision(
                crate::root_identity::MISSING_DECISION_KIND,
                Some(&local_root),
            )
            .expect("query")
        };
        let mut db = DurableStateDb::open(&database).expect("open");
        let decision = question(&db).expect("a root-missing question");
        assert!(decision.options.is_empty(), "{:?}", decision.options);
        assert!(
            decision.question.contains("push-only"),
            "{}",
            decision.question
        );
        let offered = [crate::state_db::DecisionOption {
            key: crate::root_identity::OPTION_RECREATE.to_string(),
            label: "Re-create the folder".to_string(),
        }];
        db.update_open_decision(
            decision.id,
            &decision.question,
            &offered,
            &decision.evidence,
            clock.now_system(),
        )
        .expect("an older question");
        db.resolve_decision(
            decision.id,
            crate::root_identity::OPTION_RECREATE,
            clock.now_system(),
        )
        .expect("resolve");
        drop(db);
        for _ in 0..4 {
            clock.advance(Duration::from_secs(16));
            clock.advance_system(Duration::from_secs(16));
            multi.tick_all(clock.now_system());
        }
        assert!(!local_root.exists(), "the answer made a folder");
        assert_eq!(multi.failed_profile_count(), 1, "the profile still waits");
        let db = DurableStateDb::open(&database).expect("open");
        let asked_again = question(&db).expect("the question is open again");
        assert_eq!(asked_again.id, decision.id);
        assert!(asked_again.options.is_empty());
        drop(db);
        assert!(temp.path().join("cloud/kept.txt").is_file());

        // The folder comes back: the profile goes on, and the question
        // goes.
        std::fs::rename(temp.path().join("parked"), &local_root).expect("plug in");
        for _ in 0..4 {
            clock.advance(Duration::from_secs(16));
            clock.advance_system(Duration::from_secs(16));
            multi.tick_all(clock.now_system());
        }
        assert_eq!(multi.failed_profile_count(), 0);
        let db = DurableStateDb::open(&database).expect("open");
        assert!(question(&db).is_none());
        assert!(temp.path().join("cloud/kept.txt").is_file());
        assert!(local_root.join("kept.txt").is_file());
    }

    #[test]
    fn profiles_sync_concurrently_with_isolated_state() {
        // Two profiles with different roots sync in parallel and
        // never cross-pollinate.
        let mut fixture = MultiFixture::new(&[
            ("alpha", SyncMode::TwoWay, false),
            ("beta", SyncMode::TwoWay, false),
        ]);
        fixture.tick(6_000); // baseline

        let alpha_local = fixture.local_roots["alpha"].clone();
        let beta_local = fixture.local_roots["beta"].clone();
        std::fs::write(alpha_local.join("a.txt"), b"alpha payload").expect("seed alpha");
        std::fs::write(beta_local.join("b.txt"), b"beta payload").expect("seed beta");
        fixture.record_local_event("alpha", &alpha_local.join("a.txt"), WatchEventKind::Created);
        fixture.record_local_event("beta", &beta_local.join("b.txt"), WatchEventKind::Created);

        fixture.converge(16);

        assert_eq!(
            std::fs::read(fixture.cloud_roots["alpha"].join("a.txt")).expect("alpha upload"),
            b"alpha payload"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_roots["beta"].join("b.txt")).expect("beta upload"),
            b"beta payload"
        );
        assert!(
            !fixture.cloud_roots["alpha"].join("b.txt").exists(),
            "profiles must not cross-pollinate"
        );
        assert!(!fixture.cloud_roots["beta"].join("a.txt").exists());
    }

    #[test]
    fn shared_local_root_fans_out_to_every_matching_profile() {
        // Two profiles over the same local root, different
        // clouds: one local change reaches both clouds.
        let mut fixture = MultiFixture::new(&[
            ("primary", SyncMode::TwoWay, true),
            ("backup", SyncMode::TwoWay, true),
        ]);
        fixture.tick(6_000); // baseline

        let local = fixture.local_roots["primary"].clone();
        std::fs::write(local.join("shared.txt"), b"fan out").expect("seed");
        // In production the deduplicated watcher fans out; watcher-less
        // tests record into each profile's recorder the way the fan-out
        // recorder would.
        fixture.record_local_event(
            "primary",
            &local.join("shared.txt"),
            WatchEventKind::Created,
        );
        fixture.record_local_event("backup", &local.join("shared.txt"), WatchEventKind::Created);

        fixture.converge(16);

        assert_eq!(
            std::fs::read(fixture.cloud_roots["primary"].join("shared.txt")).expect("primary"),
            b"fan out"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_roots["backup"].join("shared.txt")).expect("backup"),
            b"fan out"
        );
    }

    #[test]
    fn two_profiles_on_one_folder_each_take_the_answer_about_it() {
        // Another folder takes the place of the shared one. The first
        // answer gives it a marker, and it is the same folder for the
        // other profile: the question of that one stays as it is, and
        // its answer counts, whether it came before or after.
        const PROFILES: [&str; 2] = ["primary", "backup"];
        for answers_at_once in [true, false] {
            let mut fixture = MultiFixture::new(&[
                (PROFILES[0], SyncMode::TwoWay, true),
                (PROFILES[1], SyncMode::TwoWay, true),
            ]);
            fixture.converge(8);
            let local = fixture.local_roots[PROFILES[0]].clone();
            std::fs::rename(&local, fixture._temp.path().join("aside")).expect("the folder goes");
            crate::root_identity::another_folder_at(&local);
            std::fs::write(local.join("other.txt"), b"other").expect("its file");

            let questions = |fixture: &mut MultiFixture| {
                PROFILES.map(|id| {
                    let runtime = fixture.multi.runtime_for(id).expect("runtime");
                    runtime.state_db().decisions(true).expect("decisions")
                })
            };
            let answer = |fixture: &mut MultiFixture, id: &str, question: i64| {
                let now = timestamp_ms(fixture.now_ms);
                let runtime = fixture.multi.runtime_for(id).expect("runtime");
                runtime
                    .state_db_mut()
                    .resolve_decision(question, "reattach", now)
                    .expect("resolve");
            };
            for _ in 0..10 {
                fixture.tick(6_000);
            }
            let asked = questions(&mut fixture);
            let [first, second] = &asked;
            assert!(first.len() == 1 && second.len() == 1, "{asked:?}");

            answer(&mut fixture, PROFILES[0], first[0].id);
            if answers_at_once {
                answer(&mut fixture, PROFILES[1], second[0].id);
            }
            for _ in 0..10 {
                fixture.tick(6_000);
            }
            if !answers_at_once {
                assert!(
                    fixture.cloud_roots[PROFILES[0]].join("other.txt").is_file(),
                    "the answer of the first profile counts for it alone"
                );
                assert!(!fixture.cloud_roots[PROFILES[1]].join("other.txt").exists());
                assert_eq!(&questions(&mut fixture)[1], second);
                answer(&mut fixture, PROFILES[1], second[0].id);
                for _ in 0..10 {
                    fixture.tick(6_000);
                }
            }
            for id in PROFILES {
                assert!(fixture.cloud_roots[id].join("other.txt").is_file(), "{id}");
            }
            let after = questions(&mut fixture);
            for (id, asked) in PROFILES.iter().zip(&after) {
                assert!(
                    matches!(asked.as_slice(), [one] if one.applied_at.is_some()),
                    "{id}, at once: {answers_at_once}: {asked:?}"
                );
            }
            let identities = PROFILES.map(|id| {
                let runtime = fixture.multi.runtime_for(id).expect("runtime");
                crate::root_identity::recorded_identity(
                    runtime.state_db(),
                    crate::root_identity::RootSide::Local,
                )
                .expect("read")
            });
            assert!(
                identities[0].is_some() && identities[0] == identities[1],
                "{identities:?}"
            );
        }
    }

    /// Two profiles on one folder share the read of its ignore files. The
    /// one whose tick puts a read in force is not the only one that takes
    /// it in: each profile holds its own work, and lets it go.
    #[cfg(unix)]
    #[test]
    fn two_profiles_on_one_folder_each_hold_a_folder_with_unknown_rules() {
        const PROFILES: [&str; 2] = ["primary", "backup"];
        let mut fixture = MultiFixture::new(&[
            (PROFILES[0], SyncMode::TwoWay, true),
            (PROFILES[1], SyncMode::TwoWay, true),
        ]);
        fixture.converge(8);
        let project = fixture.local_roots[PROFILES[0]].join("project");
        let rules = fixture._temp.path().join("shared-rules");
        std::fs::create_dir_all(&project).expect("folder");
        std::os::unix::fs::symlink(&rules, project.join(".gitignore")).expect("a link to nothing");
        std::fs::write(project.join("secret.env"), b"TOKEN=not-for-the-cloud").expect("secret");
        std::fs::write(project.join("notes.txt"), b"notes").expect("notes");
        for id in PROFILES {
            fixture.record_local_event(id, &project, WatchEventKind::Created);
        }
        for _ in 0..8 {
            fixture.tick(6_000);
        }
        let blocked = |fixture: &mut MultiFixture| {
            PROFILES.map(|id| {
                let runtime = fixture.multi.runtime_for(id).expect("runtime");
                runtime.state_db().blocked_depth().expect("blocked")
            })
        };
        let in_the_clouds = |fixture: &MultiFixture, name: &str| {
            PROFILES.map(|id| fixture.cloud_roots[id].join("project").join(name).exists())
        };
        let unread_rules = |fixture: &MultiFixture| {
            fixture
                .multi
                .aggregate_status(fixture.clock.now_system())
                .profiles
                .iter()
                .map(|row| row.unread_rules)
                .collect::<Vec<_>>()
        };
        assert_eq!(blocked(&mut fixture), [1, 1]);
        assert_eq!(unread_rules(&fixture), [Some(1), Some(1)]);
        assert_eq!(in_the_clouds(&fixture, "notes.txt"), [false, false]);

        std::fs::write(&rules, "secret.env\n").expect("rules");
        // A look at the file runs once a minute.
        for _ in 0..30 {
            fixture.tick(6_000);
        }
        assert_eq!(blocked(&mut fixture), [0, 0]);
        assert_eq!(unread_rules(&fixture), [Some(0), Some(0)]);
        assert_eq!(in_the_clouds(&fixture, "notes.txt"), [true, true]);
        assert_eq!(in_the_clouds(&fixture, "secret.env"), [false, false]);
    }

    #[test]
    fn mixed_sync_modes_stay_isolated_per_profile() {
        // A pull-only mirror beside a two-way profile on one
        // daemon; each applies its own mode.
        let mut fixture = MultiFixture::new(&[
            ("normal", SyncMode::TwoWay, false),
            ("mirror", SyncMode::PullOnly, false),
        ]);
        std::fs::write(fixture.cloud_roots["mirror"].join("cloud.txt"), b"cloud").expect("seed");
        fixture.tick(6_000); // baseline, with the first look of the mirror
        let now = timestamp_ms(fixture.now_ms);
        fixture
            .multi
            .runtime_for("mirror")
            .expect("the mirror")
            .acknowledge_one_way_mode(now);

        // Two-way profile: local edit uploads.
        let normal_local = fixture.local_roots["normal"].clone();
        std::fs::write(normal_local.join("up.txt"), b"goes up").expect("seed");
        fixture.record_local_event(
            "normal",
            &normal_local.join("up.txt"),
            WatchEventKind::Created,
        );

        // Pull-only profile: a local-only file must be removed, never
        // uploaded.
        let mirror_local = fixture.local_roots["mirror"].clone();
        std::fs::write(mirror_local.join("local-only.txt"), b"doomed").expect("seed");
        fixture.record_local_event(
            "mirror",
            &mirror_local.join("local-only.txt"),
            WatchEventKind::Created,
        );

        fixture.converge(20);

        assert!(
            fixture.cloud_roots["normal"].join("up.txt").exists(),
            "two-way profile must upload"
        );
        assert!(
            !fixture.cloud_roots["mirror"]
                .join("local-only.txt")
                .exists(),
            "pull-only profile must never upload"
        );
        assert!(
            !mirror_local.join("local-only.txt").exists(),
            "pull-only mirror removes local-only content"
        );

        let summaries = fixture.multi.profile_summaries();
        let mirror = summaries.iter().find(|s| s.id == "mirror").expect("mirror");
        assert_eq!(mirror.sync_mode, SyncMode::PullOnly);
        assert!(
            mirror.mirror_deletes >= 1,
            "mirror actions must be observable"
        );
        let normal = summaries.iter().find(|s| s.id == "normal").expect("normal");
        assert_eq!(normal.mirror_deletes, 0);
        assert_eq!(normal.mirror_reverts, 0);
    }

    #[test]
    fn overlapping_filesystem_roots_suspend_the_profile_instead_of_syncing_into_itself() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());

        // The "cloud" directory nests inside the watched local root: the
        // provider would write into the watched tree and the engine would
        // re-ingest its own output forever.
        let local = temp.path().join("local");
        std::fs::create_dir_all(&local).expect("local root");
        let nested_cloud = local.join("cloud-copy");

        // A healthy disjoint profile alongside, to prove isolation.
        let good_local = temp.path().join("good-local");
        std::fs::create_dir_all(&good_local).expect("good local");
        let good_cloud = temp.path().join("good-cloud");
        std::fs::create_dir_all(&good_cloud).expect("good cloud");

        let profiles = vec![
            ResolvedProfile {
                id: "overlap".to_string(),
                name: "overlap".to_string(),
                provider_kind: "filesystem".to_string(),
                scope: SyncScope {
                    local_root: Some(local.clone()),
                    cloud_root: nested_cloud.to_string_lossy().into_owned(),
                    sync_mode: SyncMode::TwoWay,
                },
                enabled: true,
                invalid: None,
            },
            ResolvedProfile {
                id: "good".to_string(),
                name: "good".to_string(),
                provider_kind: "filesystem".to_string(),
                scope: SyncScope {
                    local_root: Some(good_local.clone()),
                    cloud_root: good_cloud.to_string_lossy().into_owned(),
                    sync_mode: SyncMode::TwoWay,
                },
                enabled: true,
                invalid: None,
            },
        ];

        let mut multi = MultiProfileRuntime::start_with_state_root(
            profiles,
            EventPathFilterOptions::default(),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            DeviceId::stored("testdev"),
            false,
            Some(temp.path().join("state")),
            crate::resource_budget::EffectiveBudgetConfig::resolve(
                &vapor_shared::config::VaporConfig::default(),
            ),
        )
        .expect("multi runtime");

        let statuses = multi.profile_summaries();
        let overlap = statuses
            .iter()
            .find(|status| status.id == "overlap")
            .expect("overlap profile present");
        assert!(
            overlap
                .failed_reason
                .as_deref()
                .is_some_and(|reason: &str| reason.contains("inside")),
            "overlapping roots must suspend with an actionable reason, got {:?}",
            overlap.failed_reason
        );
        let good = statuses
            .iter()
            .find(|status| status.id == "good")
            .expect("good profile present");
        assert!(good.failed_reason.is_none(), "disjoint profile must run");

        // The suspended profile performs zero sync work.
        use crate::clock::Clock as _;
        let report = multi.tick_all(clock.now_system());
        assert_eq!(report.failed_profiles, 1);
        assert_eq!(report.ticked_profiles, 1);
        assert!(
            !nested_cloud.exists(),
            "a suspended overlap profile must not create or write its cloud root"
        );
    }

    #[test]
    fn a_profile_that_cannot_run_creates_no_local_folder() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        // Neither local folder exists yet. One profile names a provider
        // that does not exist; the other puts its cloud folder inside
        // its local folder.
        let unknown_local = temp.path().join("unknown-local");
        let nested_local = temp.path().join("nested-local");
        let profile = |id: &str, provider: &str, local: &Path, cloud: PathBuf| ResolvedProfile {
            id: id.to_string(),
            name: id.to_string(),
            provider_kind: provider.to_string(),
            scope: SyncScope {
                local_root: Some(local.to_path_buf()),
                cloud_root: cloud.to_string_lossy().into_owned(),
                sync_mode: SyncMode::TwoWay,
            },
            enabled: true,
            invalid: None,
        };
        let profiles = vec![
            profile(
                "unknown",
                "gdrvie",
                &unknown_local,
                temp.path().join("unknown-cloud"),
            ),
            profile(
                "nested",
                "filesystem",
                &nested_local,
                nested_local.join("cloud"),
            ),
        ];

        let mut multi = MultiProfileRuntime::start_with_state_root(
            profiles,
            EventPathFilterOptions::default(),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            DeviceId::stored("testdev"),
            false,
            Some(temp.path().join("state")),
            crate::resource_budget::EffectiveBudgetConfig::resolve(
                &vapor_shared::config::VaporConfig::default(),
            ),
        )
        .expect("multi runtime");

        assert_eq!(multi.failed_profile_count(), 2);
        let mut now_ms = 0;
        for _ in 0..4 {
            now_ms += 6_000;
            clock.advance(Duration::from_millis(6_000));
            multi.tick_all(timestamp_ms(now_ms));
        }
        assert!(
            !unknown_local.exists(),
            "a profile with no provider made its local folder"
        );
        assert!(
            !nested_local.exists(),
            "a profile with overlapping folders made its local folder"
        );
    }

    #[test]
    fn invalid_provider_suspends_the_profile_instead_of_mirror_deleting_its_local_root() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());

        // A pull-only profile with a misspelled provider and a local file
        // present. The old stub fallback would enumerate an empty remote
        // and strict-mirror-delete the whole local root; suspension must
        // prevent any sync work.
        let bad_local = temp.path().join("bad-local");
        std::fs::create_dir_all(&bad_local).expect("bad local");
        std::fs::write(bad_local.join("keep.txt"), b"precious").expect("seed");
        let bad_cloud = temp.path().join("bad-cloud");

        // A healthy filesystem profile alongside it, to prove isolation.
        let good_local = temp.path().join("good-local");
        std::fs::create_dir_all(&good_local).expect("good local");
        let good_cloud = temp.path().join("good-cloud");
        std::fs::create_dir_all(&good_cloud).expect("good cloud");

        let profiles = vec![
            ResolvedProfile {
                id: "bad".to_string(),
                name: "bad".to_string(),
                provider_kind: "gdrvie".to_string(),
                scope: SyncScope {
                    local_root: Some(bad_local.clone()),
                    cloud_root: bad_cloud.to_string_lossy().into_owned(),
                    sync_mode: SyncMode::PullOnly,
                },
                enabled: true,
                invalid: None,
            },
            ResolvedProfile {
                id: "good".to_string(),
                name: "good".to_string(),
                provider_kind: "filesystem".to_string(),
                scope: SyncScope {
                    local_root: Some(good_local.clone()),
                    cloud_root: good_cloud.to_string_lossy().into_owned(),
                    sync_mode: SyncMode::TwoWay,
                },
                enabled: true,
                invalid: None,
            },
        ];

        let mut multi = MultiProfileRuntime::start_with_state_root(
            profiles,
            EventPathFilterOptions::default(),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            DeviceId::stored("testdev"),
            false,
            Some(temp.path().join("state")),
            crate::resource_budget::EffectiveBudgetConfig::resolve(
                &vapor_shared::config::VaporConfig::default(),
            ),
        )
        .expect("multi runtime");

        assert_eq!(multi.failed_profile_count(), 1);
        let mut now_ms = 0;
        for _ in 0..8 {
            now_ms += 6_000;
            clock.advance(Duration::from_millis(6_000));
            multi.tick_all(timestamp_ms(now_ms));
        }
        // The suspended profile performed zero sync work: its local file
        // is intact.
        assert!(
            bad_local.join("keep.txt").exists(),
            "suspended profile must not touch its local root"
        );
    }

    /// Provider whose changes-feed poll panics: the inducement
    /// (a bug inside one profile's provider execution).
    struct PanickingProvider;

    impl vapor_providers::Provider for PanickingProvider {
        fn name(&self) -> &'static str {
            "panicking_test_provider"
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            vapor_providers::ProviderCapabilities::FILESYSTEM
        }
        fn ensure_cloud_root(
            &self,
            _cloud_root: &str,
        ) -> Result<(), vapor_providers::ProviderError> {
            Ok(())
        }
        fn take_cloud_root(
            &self,
            _cloud_root: &str,
            _identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            Ok(None)
        }
        fn enumerate(
            &self,
            _directory: &vapor_providers::RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            panic!("provider bug: enumerate exploded")
        }
        fn stat(
            &self,
            _path: &vapor_providers::RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            panic!("provider bug: stat exploded")
        }
        fn content_hash(
            &self,
            _path: &vapor_providers::RemotePath,
        ) -> Result<String, vapor_providers::ProviderError> {
            panic!("provider bug: content_hash exploded")
        }
        fn begin_upload(
            &self,
            _request: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            panic!("provider bug: begin_upload exploded")
        }
        fn begin_download(
            &self,
            _request: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            panic!("provider bug: begin_download exploded")
        }
        fn delete(
            &self,
            _path: &vapor_providers::RemotePath,
            _op_id: &str,
            _seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, vapor_providers::ProviderError> {
            panic!("provider bug: delete exploded")
        }
        fn poll_changes(
            &self,
            _cursor: Option<&str>,
            _max_changes: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            panic!("provider bug: poll_changes exploded")
        }
    }

    /// The filesystem provider, with the listing of one folder refused
    /// for good, as Google Drive refuses a folder that the account may
    /// not read.
    struct RefusedFolder {
        inner: vapor_providers::FilesystemProvider,
        folder: &'static str,
    }

    impl vapor_providers::Provider for RefusedFolder {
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
            if directory.as_str() == self.folder {
                return Err(vapor_providers::ProviderError::permanent(
                    "Drive denied the operation (403)",
                ));
            }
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
            folder_known: Option<&vapor_providers::RemotePath>,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<(), vapor_providers::ProviderError> {
            self.inner.move_object(from, to, op_id, folder_known, seen)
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
    fn status_shows_a_cloud_folder_that_was_set_aside_as_work_until_it_counts_as_blocked() {
        let mut fixture = MultiFixture::new_after(&[("p", SyncMode::TwoWay, false)], |dir| {
            let cloud = dir.join("cloud-p");
            for (folder, file) in [("refused", "kept.txt"), ("other", "new.txt")] {
                std::fs::create_dir_all(cloud.join(folder)).expect("cloud folder");
                std::fs::write(cloud.join(folder).join(file), b"cloud").expect("seed");
            }
        });
        let cloud = fixture.cloud_roots["p"].clone();
        let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
            Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
        let (inner, _feed) = vapor_providers::FilesystemProvider::with_manual_feed(&cloud, caps)
            .expect("manual provider");
        fixture
            .multi
            .runtime_for("p")
            .expect("runtime")
            .replace_provider_for_testing(Box::new(RefusedFolder {
                inner,
                folder: "refused",
            }));
        let local = fixture.local_roots["p"].clone();
        let refused = local.join("refused");
        let tries = |fixture: &mut MultiFixture| {
            fixture
                .multi
                .runtime_for("p")
                .expect("runtime")
                .state_db()
                .list_queue_intents(16)
                .expect("queue")
                .into_iter()
                .find(|intent| intent.path == refused)
                .map(|intent| intent.tries())
        };
        let profile_status = |fixture: &MultiFixture| {
            let status = fixture.multi.aggregate_status(fixture.clock.now_system());
            let profile = status.profiles[0].clone();
            (status, profile)
        };

        // The scan of the start syncs the other folder and sets the
        // refused one aside.
        assert!(
            passes_until(
                &mut fixture,
                200,
                |fixture| {
                    fixture.tick(1_000);
                    fixture.multi.tick_waker.wait_for_the_workers();
                },
                |fixture| {
                    local.join("other").join("new.txt").is_file() && tries(fixture).is_some()
                },
            ),
            "the scan goes on"
        );
        assert!(
            !refused.join("kept.txt").exists(),
            "nothing comes from the folder"
        );

        // Each try waits 15 minutes. Until the fifth, the folder is work
        // that waits, and the profile never reads as all synced; from
        // the fifth, it is named as blocked, with the reason.
        for try_number in 0..=5 {
            for _ in 0..200 {
                if tries(&mut fixture).is_some_and(|tries| tries >= try_number) {
                    break;
                }
                fixture.tick(60_000);
                fixture.multi.tick_waker.wait_for_the_workers();
            }
            assert_eq!(tries(&mut fixture), Some(try_number));
            let (status, profile) = profile_status(&fixture);
            if try_number < 5 {
                assert_eq!(
                    (profile.queued, profile.blocked),
                    (1, 0),
                    "try {try_number}: the folder is work that waits"
                );
                assert!(status.blocked_files.is_empty());
            } else {
                assert_eq!((profile.queued, profile.blocked), (0, 1));
                let blocked = &status.blocked_files[0];
                assert_eq!(Path::new(&blocked.path), refused);
                assert_eq!(blocked.action, "reconcile");
                assert_eq!(blocked.reason, "Drive denied the operation (403)");
                assert_eq!(blocked.attempts, 5);
            }
        }
    }

    /// A quiet provider that found these folder ids on the way to its
    /// cloud root, as a cloud API with ids does. It counts each call
    /// that would reach the cloud, the checks of the root included.
    struct ChainedProvider {
        /// What a walk of the path finds now.
        chain: Box<dyn Fn() -> Vec<String> + Send + Sync>,
        calls: Arc<CallCounts>,
        gate: Arc<RootGate>,
    }

    /// How the provider of a test answers when it makes its cloud root,
    /// as a profile does at its first contact, and when it starts an
    /// upload.
    #[derive(Default)]
    struct RootGate {
        /// While set, the make waits: a cloud API that is slow to answer.
        shut: Mutex<bool>,
        opened: std::sync::Condvar,
        /// The provider refuses the sign-in.
        signed_out: std::sync::atomic::AtomicBool,
        /// While set, an upload waits before it starts.
        uploads_held: Mutex<bool>,
        uploads_released: std::sync::Condvar,
        /// How many uploads wait now.
        uploads_waiting: std::sync::atomic::AtomicUsize,
        waiting: Mutex<crate::runtime::HeldWorkers>,
    }

    impl RootGate {
        fn shut(&self) {
            *self.shut.lock().expect("gate") = true;
        }

        fn open(&self) {
            *self.shut.lock().expect("gate") = false;
            self.opened.notify_all();
            *self.uploads_held.lock().expect("gate") = false;
            self.waiting.lock().expect("workers").lets_all_go();
            self.uploads_released.notify_all();
        }

        fn hold_uploads(&self) {
            *self.uploads_held.lock().expect("gate") = true;
        }

        fn pass_upload(&self) {
            let mut held = self.uploads_held.lock().expect("gate");
            self.uploads_waiting
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            while *held {
                self.waiting.lock().expect("workers").holds_this_one();
                held = self.uploads_released.wait(held).expect("gate");
            }
            self.uploads_waiting
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }

        fn sign_out(&self) {
            self.signed_out
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }

        fn pass(&self) -> Result<(), vapor_providers::ProviderError> {
            let mut shut = self.shut.lock().expect("gate");
            while *shut {
                self.waiting.lock().expect("workers").holds_this_one();
                shut = self.opened.wait(shut).expect("gate");
            }
            if self.signed_out.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(vapor_providers::ProviderError::authentication(
                    "the test signed the provider out",
                ));
            }
            Ok(())
        }
    }

    /// The calls of a provider that reach the cloud: the checks of the
    /// root, and the work.
    #[derive(Default)]
    struct CallCounts {
        root: std::sync::atomic::AtomicUsize,
        work: std::sync::atomic::AtomicUsize,
        /// How often the provider heard that the sign-in changed.
        sign_in_changes: std::sync::atomic::AtomicUsize,
    }

    impl CallCounts {
        fn all(&self) -> usize {
            self.root.load(std::sync::atomic::Ordering::SeqCst)
                + self.work.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl ChainedProvider {
        fn new(chain: Vec<String>) -> Self {
            Self {
                chain: Box::new(move || chain.clone()),
                calls: Arc::default(),
                gate: Arc::default(),
            }
        }

        fn root_call(&self) {
            self.calls
                .root
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }

        fn call(&self) {
            self.calls
                .work
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl vapor_providers::Provider for ChainedProvider {
        fn name(&self) -> &'static str {
            "chained_test_provider"
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            vapor_providers::ProviderCapabilities::FILESYSTEM
        }
        fn sign_in_changed(&self) {
            self.calls
                .sign_in_changes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        fn ensure_cloud_root(
            &self,
            _cloud_root: &str,
        ) -> Result<(), vapor_providers::ProviderError> {
            self.root_call();
            self.gate.pass()
        }
        fn take_cloud_root(
            &self,
            _cloud_root: &str,
            _identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.root_call();
            Ok(None)
        }
        fn root_identity(
            &self,
            _cloud_root: &str,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.root_call();
            Ok(None)
        }
        fn root_ancestry(&self) -> Vec<String> {
            (self.chain)()
        }
        fn enumerate(
            &self,
            _directory: &vapor_providers::RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.call();
            Ok(Vec::new())
        }
        fn stat(
            &self,
            _path: &vapor_providers::RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.call();
            Ok(None)
        }
        fn content_hash(
            &self,
            path: &vapor_providers::RemotePath,
        ) -> Result<String, vapor_providers::ProviderError> {
            self.call();
            Err(vapor_providers::ProviderError::not_found(format!(
                "no object at {path}"
            )))
        }
        fn begin_upload(
            &self,
            request: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.call();
            self.gate.pass_upload();
            Err(vapor_providers::ProviderError::transient(format!(
                "no upload of {}",
                request.remote_path
            )))
        }
        fn begin_download(
            &self,
            request: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.call();
            Err(vapor_providers::ProviderError::not_found(format!(
                "no object at {}",
                request.remote_path
            )))
        }
        fn delete(
            &self,
            path: &vapor_providers::RemotePath,
            _op_id: &str,
            _seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, vapor_providers::ProviderError> {
            self.call();
            Err(vapor_providers::ProviderError::not_found(format!(
                "no object at {path}"
            )))
        }
        fn poll_changes(
            &self,
            _cursor: Option<&str>,
            _max_changes: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            self.call();
            Ok(vapor_providers::ChangesPoll::CursorExpired)
        }
    }

    /// Two profiles on one local folder, the cloud folder of the second
    /// inside the cloud folder of the first, by the ids that each
    /// provider finds.
    fn nested_pair(
        temp: &TempDir,
        chains: Arc<Mutex<BTreeMap<String, Vec<String>>>>,
        calls: Arc<Mutex<BTreeMap<String, Arc<CallCounts>>>>,
        gates: Arc<Mutex<BTreeMap<String, Arc<RootGate>>>>,
    ) -> PathBuf {
        nested_profiles(
            temp,
            &[
                ("one", &["top", "vapor"]),
                ("two", &["top", "vapor", "sub"]),
            ],
            chains,
            calls,
            gates,
        )
    }

    /// The configuration of profiles on one local folder, each with a
    /// cloud folder of its own.
    fn profiles_on_one_folder(temp: &TempDir, ids: &[&str]) -> String {
        let profiles: Vec<_> = ids
            .iter()
            .map(|id| {
                serde_json::json!({
                    "id": id,
                    "localRoot": temp.path().join("shared"),
                    "cloudRoot": temp.path().join(format!("{id}-cloud")),
                })
            })
            .collect();
        serde_json::json!({ "profiles": profiles }).to_string()
    }

    /// Profiles on one local folder, each with the ids of the folders on
    /// the way to its cloud folder that its provider finds. `chains`
    /// gives the ids that the provider of each profile finds from then
    /// on, as a walk of its path would; `gates` how it makes its cloud
    /// root.
    fn nested_profiles(
        temp: &TempDir,
        profiles: &[(&str, &[&str])],
        chains: Arc<Mutex<BTreeMap<String, Vec<String>>>>,
        calls: Arc<Mutex<BTreeMap<String, Arc<CallCounts>>>>,
        gates: Arc<Mutex<BTreeMap<String, Arc<RootGate>>>>,
    ) -> PathBuf {
        let config_path = temp.path().join("vapor.json");
        let ids: Vec<&str> = profiles.iter().map(|(id, _)| *id).collect();
        std::fs::write(&config_path, profiles_on_one_folder(temp, &ids)).expect("seed config");
        {
            let mut chains = chains.lock().expect("chains");
            for (id, chain) in profiles {
                chains.insert(
                    id.to_string(),
                    chain.iter().map(|id| id.to_string()).collect(),
                );
            }
        }
        PROVIDERS_OF_THE_TEST.with(|make| {
            *make.borrow_mut() = Some(Box::new(move |_kind: &str, profile_id: &str| {
                let chains = chains.clone();
                let id = profile_id.to_string();
                let calls = calls
                    .lock()
                    .expect("calls")
                    .entry(profile_id.to_string())
                    .or_default()
                    .clone();
                let gate = gates
                    .lock()
                    .expect("gates")
                    .entry(profile_id.to_string())
                    .or_default()
                    .clone();
                Box::new(ChainedProvider {
                    chain: Box::new(move || {
                        chains
                            .lock()
                            .expect("chains")
                            .get(&id)
                            .cloned()
                            .unwrap_or_default()
                    }),
                    calls,
                    gate,
                })
            }));
        });
        config_path
    }

    fn held_profiles(multi: &MultiProfileRuntime) -> Vec<String> {
        multi
            .slots
            .iter()
            .filter(|slot| slot.failed.is_some())
            .map(|slot| slot.profile.id.clone())
            .collect()
    }

    /// Ticks until the profiles that are held are `expected`, ten
    /// times at most.
    fn tick_until_held(multi: &mut MultiProfileRuntime, clock: &ManualClock, expected: &[&str]) {
        for _ in 0..10 {
            if held_profiles(multi) == expected {
                return;
            }
            multi.tick_all(clock.now_system());
        }
        assert_eq!(held_profiles(multi), expected);
    }

    #[test]
    fn a_profile_held_for_the_cloud_folder_of_a_neighbour_is_held_before_it_ticks_after_a_restart()
    {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let chains = Arc::new(Mutex::new(BTreeMap::new()));
        let calls = Arc::new(Mutex::new(BTreeMap::new()));
        let config_path = nested_pair(&temp, chains, calls.clone(), Arc::default());
        let calls_of_two = || {
            calls
                .lock()
                .expect("calls")
                .get("two")
                .map_or(0, |calls| calls.all())
        };

        // The first run finds the pair and holds the later profile.
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        tick_until_held(&mut multi, &clock, &["two"]);

        // After a restart, the record of each profile says where its
        // cloud folder is: the later profile is held before its first
        // tick, and its provider reads nothing.
        let before = calls_of_two();
        let mut multi = restart(multi, &temp, &config_path, &clock);
        multi.tick_all(clock.now_system());
        assert_eq!(held_profiles(&multi), ["two"]);
        assert_eq!(calls_of_two(), before, "the held profile reached the cloud");
    }

    #[test]
    fn a_profile_whose_cloud_folder_moves_into_the_one_of_a_neighbour_is_held_before_it_ticks_after_a_restart()
     {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let chains = Arc::new(Mutex::new(BTreeMap::new()));
        let calls = Arc::new(Mutex::new(BTreeMap::new()));
        let config_path = nested_pair(&temp, chains.clone(), calls.clone(), Arc::default());
        let nested: Vec<String> = chains.lock().expect("chains")["two"].clone();
        chains
            .lock()
            .expect("chains")
            .insert("two".into(), vec!["top".into(), "sub".into()]);
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        for _ in 0..3 {
            multi.tick_all(clock.now_system());
        }
        assert!(held_profiles(&multi).is_empty());

        // The cloud folder of the second profile moves into the one of
        // the first while both run: the provider finds the new chain
        // between two ticks, and the daemon holds the profile before
        // its runtime ticks again. It records the chain that it was
        // judged by.
        chains
            .lock()
            .expect("chains")
            .insert("two".into(), nested.clone());
        multi
            .runtime_for("two")
            .expect("the profile runs")
            .replace_provider_for_testing(Box::new(ChainedProvider::new(nested)));
        multi.tick_all(clock.now_system());
        assert_eq!(held_profiles(&multi), ["two"]);

        let calls_of_two = || calls.lock().expect("calls")["two"].all();
        let before = calls_of_two();
        let mut multi = restart(multi, &temp, &config_path, &clock);
        multi.tick_all(clock.now_system());
        assert_eq!(held_profiles(&multi), ["two"]);
        assert_eq!(calls_of_two(), before, "the held profile reached the cloud");
    }

    /// Ends the daemon, as a stop does, and starts it again on the same
    /// files.
    fn restart(
        mut multi: MultiProfileRuntime,
        temp: &TempDir,
        config_path: &Path,
        clock: &Arc<ManualClock>,
    ) -> MultiProfileRuntime {
        for (_, ending) in multi.retiring.drain(..) {
            ending.join().expect("an ending runtime ends");
        }
        drop(multi);
        daemon_from_config(temp, config_path, clock.clone())
    }

    #[test]
    fn a_profile_whose_cloud_folder_is_inside_the_one_of_a_neighbour_does_no_work_before_it_is_held()
     {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let chains = Arc::new(Mutex::new(BTreeMap::new()));
        let calls = Arc::new(Mutex::new(BTreeMap::new()));
        let config_path = nested_pair(&temp, chains, calls.clone(), Arc::default());
        // A file waits to sync, and nothing is recorded yet: the pair
        // is known when the provider of the later profile finds its
        // cloud folder.
        std::fs::create_dir_all(temp.path().join("shared")).expect("local folder");
        std::fs::write(temp.path().join("shared/waiting.txt"), "waiting\n").expect("file");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        tick_until_held(&mut multi, &clock, &["two"]);
        let calls = calls.lock().expect("calls");
        let two = calls.get("two").expect("the provider of the later profile");
        assert!(
            two.root.load(std::sync::atomic::Ordering::SeqCst) > 0,
            "the root of the later profile was checked"
        );
        assert_eq!(
            two.work.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the later profile did work before it was held"
        );
    }

    /// Ticks until `done`: `ticks` ticks, then more until 30 seconds of
    /// real time have passed, so a test that fails ends. Each call that a
    /// worker ends wakes the next tick, so a number of ticks alone is over
    /// in less time than one slow worker takes. `tick` gets `true` during
    /// the first `ticks`, when it may move the clock; after them the clock
    /// stands still.
    fn tick_until_with_a_floor<S>(
        state: &mut S,
        ticks: usize,
        mut tick: impl FnMut(&mut S, bool),
        mut done: impl FnMut(&mut S) -> bool,
    ) -> bool {
        let end = Instant::now() + Duration::from_secs(30);
        let mut ticked = 0;
        while ticked < ticks || Instant::now() < end {
            if done(state) {
                return true;
            }
            tick(state, ticked < ticks);
            ticked += 1;
        }
        done(state)
    }

    /// `ticks` ticks with the provider calls on workers, as in the daemon.
    /// The workers end between two ticks.
    fn tick_on_workers(multi: &mut MultiProfileRuntime, clock: &ManualClock, ticks: usize) {
        for _ in 0..ticks {
            multi.tick_all(clock.now_system());
            multi.tick_waker.wait_for_the_workers();
        }
    }

    /// Ticks with the provider calls on workers until `done`, with the
    /// floor of [`tick_until_with_a_floor`]. The clock stands still.
    fn tick_on_workers_until(
        multi: &mut MultiProfileRuntime,
        clock: &ManualClock,
        ticks: usize,
        done: impl Fn(&MultiProfileRuntime) -> bool,
    ) -> bool {
        tick_until_with_a_floor(
            multi,
            ticks,
            |multi, _| tick_on_workers(multi, clock, 1),
            |multi| done(multi),
        )
    }

    fn reason_of(multi: &MultiProfileRuntime, profile_id: &str) -> String {
        multi
            .slots
            .iter()
            .find(|slot| slot.profile.id == profile_id)
            .map(|slot| slot.runtime.app().snapshot().reason.clone())
            .unwrap_or_default()
    }

    /// Opens a gate when the test ends, also when it fails: a worker
    /// that waits at the gate ends.
    struct OpenAtTheEnd(Arc<RootGate>);

    impl Drop for OpenAtTheEnd {
        fn drop(&mut self) {
            self.0.open();
        }
    }

    #[test]
    fn a_profile_whose_provider_finds_its_cloud_folder_first_waits_for_the_profile_before_it() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let chains = Arc::new(Mutex::new(BTreeMap::new()));
        let calls = Arc::new(Mutex::new(BTreeMap::new()));
        let gates: Arc<Mutex<BTreeMap<String, Arc<RootGate>>>> = Arc::default();
        let config_path = nested_pair(&temp, chains, calls.clone(), gates.clone());
        // Nothing is recorded yet, a file waits to sync, and the
        // provider of the first profile is slow to make its cloud
        // folder.
        std::fs::create_dir_all(temp.path().join("shared")).expect("local folder");
        std::fs::write(temp.path().join("shared/waiting.txt"), "waiting\n").expect("file");
        let gate_of_one = gates
            .lock()
            .expect("gates")
            .entry("one".into())
            .or_default()
            .clone();
        gate_of_one.shut();
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        let _open = OpenAtTheEnd(gate_of_one.clone());
        multi.enable_transfer_workers();
        let work_of_two = || {
            calls.lock().expect("calls").get("two").map_or(0, |calls| {
                calls.work.load(std::sync::atomic::Ordering::SeqCst)
            })
        };

        // The provider of the second profile finds its cloud folder
        // first. The pair is not known yet: the profile waits, and its
        // status says for which profile.
        let waits = |multi: &MultiProfileRuntime| {
            reason_of(multi, "two")
                .starts_with("waiting for profile `one` to find its cloud folder")
        };
        assert!(
            tick_on_workers_until(&mut multi, &clock, 2_000, waits),
            "{}",
            reason_of(&multi, "two")
        );
        tick_on_workers(&mut multi, &clock, 50);
        assert!(waits(&multi), "{}", reason_of(&multi, "two"));
        assert!(held_profiles(&multi).is_empty());
        assert_eq!(
            work_of_two(),
            0,
            "the later profile did work before the pair was known"
        );

        // The first profile finds its cloud folder: the pair is known,
        // and the second profile is held before it did any work.
        gate_of_one.open();
        assert!(tick_on_workers_until(&mut multi, &clock, 2_000, |multi| {
            held_profiles(multi) == ["two"]
        }));
        assert_eq!(
            work_of_two(),
            0,
            "the later profile did work before it was held"
        );
    }

    #[test]
    fn a_profile_does_not_wait_for_a_profile_before_it_that_waits_for_a_sign_in() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let chains = Arc::new(Mutex::new(BTreeMap::new()));
        let calls = Arc::new(Mutex::new(BTreeMap::new()));
        let gates: Arc<Mutex<BTreeMap<String, Arc<RootGate>>>> = Arc::default();
        let config_path = nested_pair(&temp, chains, calls.clone(), gates.clone());
        std::fs::create_dir_all(temp.path().join("shared")).expect("local folder");
        std::fs::write(temp.path().join("shared/waiting.txt"), "waiting\n").expect("file");
        gates
            .lock()
            .expect("gates")
            .entry("one".into())
            .or_default()
            .sign_out();
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        for _ in 0..5 {
            multi.tick_all(clock.now_system());
        }

        // The first profile waits for a sign-in, which can last. Its
        // chain is not known, and the second profile syncs all the same.
        assert!(
            multi
                .runtime_for("one")
                .expect("the first profile runs")
                .sign_in_required()
        );
        assert!(
            !reason_of(&multi, "two").starts_with("waiting for profile"),
            "{}",
            reason_of(&multi, "two")
        );
        assert!(
            calls.lock().expect("calls")["two"]
                .work
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0,
            "the later profile waited for a profile that waits for a sign-in"
        );
    }

    /// [`nested_pair`] with a file that waits to sync, nothing recorded
    /// yet, and a provider of the first profile that makes its cloud
    /// folder only once the test opens the gate that this gives.
    fn nested_pair_with_a_slow_first(
        temp: &TempDir,
        calls: Arc<Mutex<BTreeMap<String, Arc<CallCounts>>>>,
    ) -> (PathBuf, Arc<RootGate>) {
        let gates: Arc<Mutex<BTreeMap<String, Arc<RootGate>>>> = Arc::default();
        let config_path = nested_pair(temp, Arc::default(), calls, gates.clone());
        std::fs::create_dir_all(temp.path().join("shared")).expect("local folder");
        std::fs::write(temp.path().join("shared/waiting.txt"), "waiting\n").expect("file");
        let gate = gates
            .lock()
            .expect("gates")
            .entry("one".into())
            .or_default()
            .clone();
        gate.shut();
        (config_path, gate)
    }

    fn two_waits_for_one(multi: &MultiProfileRuntime) -> bool {
        reason_of(multi, "two").starts_with("waiting for profile `one` to find its cloud folder")
    }

    fn work_of(calls: &Mutex<BTreeMap<String, Arc<CallCounts>>>, profile_id: &str) -> usize {
        calls
            .lock()
            .expect("calls")
            .get(profile_id)
            .map_or(0, |calls| {
                calls.work.load(std::sync::atomic::Ordering::SeqCst)
            })
    }

    #[test]
    fn a_profile_that_waits_runs_when_the_profile_that_it_waits_for_leaves() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let calls = Arc::new(Mutex::new(BTreeMap::new()));
        let (config_path, gate_of_one) = nested_pair_with_a_slow_first(&temp, calls.clone());
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        let _open = OpenAtTheEnd(gate_of_one);
        multi.enable_transfer_workers();
        assert!(
            tick_on_workers_until(&mut multi, &clock, 2_000, two_waits_for_one),
            "{}",
            reason_of(&multi, "two")
        );

        // The first profile leaves the configuration while it looks for
        // its cloud folder. The second one is the first now: it waits
        // for no profile, and syncs.
        rewrite_config(&config_path, &profiles_on_one_folder(&temp, &["two"]), 5);
        clock.advance(Duration::from_secs(2));
        assert!(
            tick_on_workers_until(&mut multi, &clock, 2_000, |multi| {
                !two_waits_for_one(multi) && work_of(&calls, "two") > 0
            }),
            "{}",
            reason_of(&multi, "two")
        );
    }

    #[test]
    fn a_profile_composed_again_waits_until_its_runtime_before_ended_on_its_thread() {
        // With transfer workers on, a runtime ends on a thread of its
        // own, and the end waits for the calls of its workers. While it
        // ends, it holds the state database of the profile.
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let calls = Arc::new(Mutex::new(BTreeMap::new()));
        let gates: Arc<Mutex<BTreeMap<String, Arc<RootGate>>>> = Arc::default();
        let config_path = nested_profiles(
            &temp,
            &[("one", &["top", "vapor"])],
            Arc::default(),
            calls,
            gates.clone(),
        );
        std::fs::create_dir_all(temp.path().join("shared")).expect("local folder");
        std::fs::write(temp.path().join("shared/waiting.txt"), "waiting\n").expect("file");
        let gate = gates
            .lock()
            .expect("gates")
            .entry("one".into())
            .or_default()
            .clone();
        gate.hold_uploads();
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        let _open = OpenAtTheEnd(gate.clone());
        multi.enable_transfer_workers();
        let uploading = |_: &MultiProfileRuntime| {
            gate.uploads_waiting
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0
        };
        assert!(
            tick_on_workers_until(&mut multi, &clock, 2_000, uploading),
            "no upload started"
        );

        // The cloud folder of the profile changes while a worker uploads.
        let moved = serde_json::json!({ "profiles": [{
            "id": "one",
            "localRoot": temp.path().join("shared"),
            "cloudRoot": temp.path().join("one-moved"),
        }]})
        .to_string();
        rewrite_config(&config_path, &moved, 5);
        clock.advance(Duration::from_secs(2));
        clock.advance_system(Duration::from_secs(2));
        let runs =
            |multi: &MultiProfileRuntime| multi.slots.iter().any(|slot| slot.profile.id == "one");
        let waits = |multi: &MultiProfileRuntime| {
            multi
                .awaiting_retirement
                .iter()
                .any(|profile| profile.id == "one")
        };
        assert!(tick_on_workers_until(&mut multi, &clock, 50, waits));
        tick_on_workers(&mut multi, &clock, 20);
        assert!(
            waits(&multi) && !runs(&multi),
            "the profile ran before its runtime ended"
        );
        assert!(
            multi
                .retiring
                .iter()
                .any(|(ending, handle)| ending.id == "one" && !handle.is_finished())
        );

        // The upload ends, the runtime with it, and the profile runs on
        // its new cloud folder.
        gate.open();
        assert!(tick_on_workers_until(&mut multi, &clock, 2_000, runs));
        assert!(multi.retiring.is_empty() && multi.awaiting_retirement.is_empty());
        assert_eq!(
            multi
                .slots
                .iter()
                .find(|slot| slot.profile.id == "one")
                .expect("runs")
                .profile
                .scope
                .cloud_root
                .as_str(),
            temp.path().join("one-moved").to_string_lossy()
        );
    }

    #[test]
    fn a_profile_that_waited_when_the_daemon_stopped_waits_again_after_a_restart() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let calls = Arc::new(Mutex::new(BTreeMap::new()));
        let (config_path, gate_of_one) = nested_pair_with_a_slow_first(&temp, calls.clone());
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        let _open = OpenAtTheEnd(gate_of_one);
        multi.enable_transfer_workers();
        assert!(
            tick_on_workers_until(&mut multi, &clock, 2_000, two_waits_for_one),
            "{}",
            reason_of(&multi, "two")
        );

        // The daemon stops while the second profile waits. Its chain was
        // never judged: after a restart it waits again, and does no work.
        let mut multi = restart(multi, &temp, &config_path, &clock);
        multi.enable_transfer_workers();
        assert!(
            tick_on_workers_until(&mut multi, &clock, 2_000, two_waits_for_one),
            "{}",
            reason_of(&multi, "two")
        );
        tick_on_workers(&mut multi, &clock, 50);
        assert!(two_waits_for_one(&multi), "{}", reason_of(&multi, "two"));
        assert_eq!(
            work_of(&calls, "two"),
            0,
            "the later profile did work after the restart, before the pair was known"
        );
    }

    #[test]
    fn a_profile_held_for_a_neighbour_that_is_held_in_turn_runs_again_at_once() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let chains = Arc::new(Mutex::new(BTreeMap::new()));
        let config_path = nested_profiles(
            &temp,
            &[
                ("one", &["apart"]),
                ("two", &["drive"]),
                ("three", &["drive", "b"]),
            ],
            chains.clone(),
            Arc::default(),
            Arc::default(),
        );
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        tick_until_held(&mut multi, &clock, &["three"]);

        // The cloud folder of the first profile moves into the one of the
        // second: the second is held now. The third was held for the
        // second only, and its cloud folder is apart from the one of the
        // first: it runs again once the runtime of the second ended, with
        // no wait for the next look of its own.
        let inside: Vec<String> = vec!["drive".into(), "a".into()];
        chains
            .lock()
            .expect("chains")
            .insert("one".into(), inside.clone());
        multi
            .runtime_for("one")
            .expect("the profile runs")
            .replace_provider_for_testing(Box::new(ChainedProvider::new(inside)));
        tick_until_held(&mut multi, &clock, &["two", "three"]);
        for (_, ending) in multi.retiring.drain(..) {
            ending.join().expect("an ending runtime ends");
        }
        tick_until_held(&mut multi, &clock, &["two"]);
    }

    #[test]
    fn a_profile_held_for_the_cloud_folder_of_a_neighbour_runs_again_when_the_folders_move_apart() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let chains = Arc::new(Mutex::new(BTreeMap::new()));
        let calls = Arc::new(Mutex::new(BTreeMap::new()));
        let config_path = nested_pair(&temp, chains.clone(), calls, Arc::default());
        let config = std::fs::read(&config_path).expect("config");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        tick_until_held(&mut multi, &clock, &["two"]);
        let check = Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS);

        // A look that finds the folder where it was keeps the hold.
        clock.advance(check);
        multi.tick_all(clock.now_system());
        multi.tick_all(clock.now_system());
        assert_eq!(held_profiles(&multi), ["two"]);

        // The folder of the second profile moves out of the folder of
        // the first one, in the cloud. The next look finds it apart,
        // and the profile runs with no change of the configuration.
        chains
            .lock()
            .expect("chains")
            .insert("two".into(), vec!["top".into(), "sub".into()]);
        clock.advance(check);
        tick_until_held(&mut multi, &clock, &[]);
        assert_eq!(
            std::fs::read(&config_path).expect("config"),
            config,
            "the configuration is as it was"
        );
        assert_eq!(
            multi
                .runtime_for("two")
                .expect("the profile runs")
                .cloud_root_ancestry(),
            ["top", "sub"]
        );
    }

    #[test]
    fn a_sign_out_reaches_the_looks_of_a_profile_that_is_held_for_a_neighbour() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let calls: Arc<Mutex<BTreeMap<String, Arc<CallCounts>>>> = Arc::default();
        let config_path = nested_pair(&temp, Arc::default(), calls.clone(), Arc::default());
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        let control = Arc::new(RuntimeControl::new());
        multi.attach_control(control.clone());
        tick_until_held(&mut multi, &clock, &["two"]);
        let of_two = calls.lock().expect("calls")["two"].clone();
        let count = |counter: &std::sync::atomic::AtomicUsize| {
            counter.load(std::sync::atomic::Ordering::SeqCst)
        };
        // The first look makes the provider of the looks.
        clock.advance(Duration::from_secs(
            constants::engine::ROOT_CHECK_INTERVAL_SECONDS,
        ));
        multi.tick_all(clock.now_system());
        multi.tick_all(clock.now_system());

        // It hears of the change, and the next look waits for nothing.
        let (told, looks) = (count(&of_two.sign_in_changes), count(&of_two.root));
        control.request_for_profile("two", ControlRequest::SignInChanged);
        multi.tick_all(clock.now_system());
        multi.tick_all(clock.now_system());
        assert_eq!(count(&of_two.sign_in_changes), told + 1);
        assert_eq!(count(&of_two.root), looks + 1);
        assert_eq!(held_profiles(&multi), ["two"]);
    }

    #[test]
    fn of_two_profiles_on_one_folder_whose_cloud_folders_hold_each_other_the_later_one_is_held() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let config_path = temp.path().join("vapor.json");
        let root = |name: &str| temp.path().join(name);
        let with_cloud_of_two = |cloud: &str| {
            serde_json::json!({ "profiles": [
                { "id": "one", "localRoot": root("shared"), "cloudRoot": root("one-cloud") },
                { "id": "two", "localRoot": root("shared"), "cloudRoot": root(cloud) },
                { "id": "three", "localRoot": root("shared"), "cloudRoot": root("three-cloud") },
                { "id": "apart", "localRoot": root("other"), "cloudRoot": root("apart-cloud") },
            ] })
            .to_string()
        };
        std::fs::write(&config_path, with_cloud_of_two("two-cloud")).expect("seed config");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());
        assert_eq!(multi.failed_profile_count(), 0);
        let found = |multi: &mut MultiProfileRuntime, id: &str, chain: &[&str]| {
            multi
                .runtime_for(id)
                .expect("the profile runs")
                .replace_provider_for_testing(Box::new(ChainedProvider::new(
                    chain.iter().map(|id| id.to_string()).collect(),
                )));
        };
        let held = |multi: &MultiProfileRuntime| -> Vec<String> {
            multi
                .slots
                .iter()
                .filter(|slot| slot.failed.is_some())
                .map(|slot| slot.profile.id.clone())
                .collect()
        };

        // Each provider found another folder: every profile runs. A
        // profile on another local folder may hold the cloud folder of
        // one of them; that pair copies nothing in a circle.
        found(&mut multi, "one", &["vapor"]);
        found(&mut multi, "two", &["notes"]);
        found(&mut multi, "three", &["music"]);
        found(&mut multi, "apart", &["vapor"]);
        multi.tick_all(clock.now_system());
        assert!(held(&multi).is_empty());

        // The cloud folder of the second profile is inside the cloud
        // folder of the first one, and the cloud folder of the first
        // one is inside the cloud folder of the third. Of each pair
        // the later profile is held, with the reason.
        found(&mut multi, "one", &["top", "vapor"]);
        found(&mut multi, "two", &["top", "vapor", "sub"]);
        found(&mut multi, "three", &["top"]);
        found(&mut multi, "apart", &["top"]);
        multi.tick_all(clock.now_system());
        assert_eq!(held(&multi), ["two", "three"]);
        let reason = multi
            .slots
            .iter()
            .find(|slot| slot.profile.id == "two")
            .and_then(|slot| slot.failed.clone())
            .expect("a reason");
        assert!(
            reason.contains("profile `one`") && reason.contains("vapor profiles set two --cloud"),
            "{reason}"
        );

        // A change of the profile set: the profiles that were held are
        // composed again, with their own providers, and judged again.
        // The ids that they recorded name the provider of the test, and
        // say nothing about a folder of their own provider.
        rewrite_config(&config_path, &with_cloud_of_two("two-cloud-apart"), 5);
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        assert!(held(&multi).is_empty());
    }

    #[test]
    fn a_profile_that_is_held_is_a_stand_in_and_holds_no_third_profile() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let config_path = temp.path().join("vapor.json");
        let root = |name: &str| temp.path().join(name);
        // The local folder of the third profile is the same folder
        // under another spelling of its path.
        std::fs::create_dir_all(root("shared/sub")).expect("local folder");
        let config = serde_json::json!({ "profiles": [
            { "id": "one", "localRoot": root("shared"), "cloudRoot": root("one-cloud") },
            { "id": "two", "localRoot": root("shared"), "cloudRoot": root("two-cloud") },
            { "id": "three", "localRoot": root("shared/sub/.."), "cloudRoot": root("three-cloud") },
        ] })
        .to_string();
        std::fs::write(&config_path, config).expect("seed config");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());
        assert_eq!(multi.failed_profile_count(), 0);

        // The second profile has the whole account as its cloud
        // folder, so the folder of the first one is inside it. The
        // folders of the first and the third are apart.
        for (id, chain) in [
            ("one", vec!["drive", "a"]),
            ("two", vec!["drive"]),
            ("three", vec!["drive", "b"]),
        ] {
            multi
                .runtime_for(id)
                .expect("the profile runs")
                .replace_provider_for_testing(Box::new(ChainedProvider::new(
                    chain.into_iter().map(str::to_string).collect(),
                )));
        }
        multi.tick_all(clock.now_system());

        let held: Vec<&ProfileSlot> = multi
            .slots
            .iter()
            .filter(|slot| slot.failed.is_some())
            .collect();
        assert_eq!(
            held.iter()
                .map(|slot| slot.profile.id.as_str())
                .collect::<Vec<_>>(),
            ["two"],
            "the third profile is next to the first one only"
        );
        assert!(
            held[0].neighbour_hold.is_some() && held[0].runtime.sync_scope().local_root.is_none(),
            "the runtime ended, and a stand-in has its place"
        );
        let ended: Vec<String> = multi
            .timeline
            .snapshot(None)
            .into_iter()
            .filter(|entry| entry.message.starts_with("profile held"))
            .map(|entry| entry.profile_id)
            .collect();
        assert_eq!(ended, ["two"]);

        // The third profile on the folder of the first one: the path
        // of its local folder is spelled another way, and it is the
        // same folder.
        multi
            .runtime_for("three")
            .expect("the profile runs")
            .replace_provider_for_testing(Box::new(ChainedProvider::new(
                ["drive", "a", "deeper"].map(str::to_string).to_vec(),
            )));
        multi.tick_all(clock.now_system());
        assert_eq!(multi.failed_profile_count(), 2);
    }

    #[test]
    fn a_profile_waits_for_a_runtime_that_ends_on_its_folders_and_for_no_other() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let config_path = temp.path().join("vapor.json");
        let root = |name: &str| temp.path().join(name);
        let profiles = |entries: &[(&str, &str)]| {
            let profiles: Vec<serde_json::Value> = entries
                .iter()
                .map(|(id, cloud)| {
                    serde_json::json!({
                        "id": id,
                        "localRoot": root(&format!("{id}-local")),
                        "cloudRoot": root(cloud),
                    })
                })
                .collect();
            serde_json::json!({ "profiles": profiles }).to_string()
        };
        let ids = |multi: &MultiProfileRuntime| -> Vec<String> {
            multi
                .slots
                .iter()
                .map(|slot| slot.profile.id.clone())
                .collect()
        };
        let mut seconds = 0;
        let mut change = |multi: &mut MultiProfileRuntime, contents: &str| {
            seconds += 5;
            rewrite_config(&config_path, contents, seconds);
            clock.advance(Duration::from_secs(2));
            clock.advance_system(Duration::from_secs(2));
            multi.tick_all(clock.now_system());
        };
        // A runtime that still ends, under an id of its own, on the
        // local folder of `shares_with`: its thread waits for a call in
        // flight.
        let still_ends = |multi: &mut MultiProfileRuntime, shares_with: &str| {
            let mut ending = multi.slots[0].profile.clone();
            ending.id = "gone".to_string();
            ending.scope.local_root = Some(root(&format!("{shares_with}-local")));
            ending.scope.cloud_root = root("gone-cloud").to_string_lossy().into_owned();
            let (release, wait) = std::sync::mpsc::channel::<()>();
            let handle = std::thread::spawn(move || {
                let _ = wait.recv();
            });
            multi.retiring.push((ending, handle));
            release
        };
        let ended = |multi: &mut MultiProfileRuntime, release: std::sync::mpsc::Sender<()>| {
            drop(release);
            while !multi
                .retiring
                .iter()
                .all(|(_, handle)| handle.is_finished())
            {
                std::thread::yield_now();
            }
            multi.tick_all(clock.now_system());
        };

        std::fs::write(&config_path, profiles(&[("home", "home-cloud")])).expect("seed config");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());
        assert_eq!(ids(&multi), ["home"]);

        // Two new profiles. The folder of `work` is the folder of the
        // runtime that ends, so `work` waits. `other` shares nothing
        // with it and is composed at once.
        let release = still_ends(&mut multi, "work");
        let three = profiles(&[
            ("work", "work-cloud"),
            ("other", "other-cloud"),
            ("home", "home-cloud"),
        ]);
        change(&mut multi, &three);
        assert_eq!(ids(&multi), ["other", "home"]);
        ended(&mut multi, release);
        assert_eq!(
            ids(&multi),
            ["work", "other", "home"],
            "in the order of the file"
        );

        // The same profiles in another order: no runtime ends.
        change(
            &mut multi,
            &profiles(&[
                ("home", "home-cloud"),
                ("other", "other-cloud"),
                ("work", "work-cloud"),
            ]),
        );
        assert_eq!(ids(&multi), ["home", "other", "work"]);
        assert_eq!(multi.failed_profile_count(), 0);
        let restarts = multi
            .timeline
            .snapshot(None)
            .into_iter()
            .filter(|entry| entry.message.starts_with("profile restarted"))
            .count();
        assert_eq!(restarts, 0);

        // The one profile of the daemon gets another cloud folder while
        // a runtime on its local folder still ends: status says that
        // it starts again, and not that nothing is set up.
        change(&mut multi, &profiles(&[("home", "home-cloud")]));
        let release = still_ends(&mut multi, "home");
        change(&mut multi, &profiles(&[("home", "another-cloud")]));
        assert!(ids(&multi).is_empty());
        let status = multi.aggregate_status(clock.now_system());
        assert_eq!(status.run_state, RunState::Starting.wire_name());
        assert!(
            status.run_reason.contains("profile `home` starts again"),
            "{}",
            status.run_reason
        );
        ended(&mut multi, release);
        assert_eq!(ids(&multi), ["home"]);
    }

    /// A daemon composed from the configuration at `config_path`, the
    /// way the bootstrap composes it.
    fn daemon_from_config(
        temp: &TempDir,
        config_path: &Path,
        clock: Arc<ManualClock>,
    ) -> MultiProfileRuntime {
        let loaded = crate::config_reload::file_stamp(config_path);
        let load = vapor_shared::config::load_from(config_path);
        let set = crate::profiles::resolve_profile_set(&load);
        let mut multi = MultiProfileRuntime::start_with_state_root(
            set.profiles,
            EventPathFilterOptions::default(),
            Arc::new(StaticMetricsSampler::default()),
            clock,
            DeviceId::stored("testdev"),
            false,
            Some(temp.path().join("state")),
            crate::resource_budget::EffectiveBudgetConfig::resolve(&load.config),
        )
        .expect("multi runtime");
        multi.set_config_problems(set.problems);
        multi.watch_config(config_path, load.config, loaded);
        multi
    }

    /// Rewrites the configuration with a modification time the
    /// reloader sees as new.
    fn rewrite_config(config_path: &Path, contents: &str, seconds_later: u64) {
        std::fs::write(config_path, contents).expect("edit config");
        let later = SystemTime::now() + Duration::from_secs(seconds_later);
        std::fs::File::options()
            .write(true)
            .open(config_path)
            .and_then(|file| file.set_modified(later))
            .expect("advance mtime");
    }

    #[test]
    fn an_install_with_no_sync_scope_syncs_nothing_creates_nothing_and_says_so() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let config_path = temp.path().join("vapor.json");
        // No file at all, then a file that sets everything but a scope.
        for contents in [
            None,
            Some("{\"provider\": \"filesystem\", \"syncMode\": \"two-way\"}\n"),
        ] {
            if let Some(contents) = contents {
                std::fs::write(&config_path, contents).expect("seed config");
            }
            let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
            multi.tick_all(clock.now_system());
            assert_eq!(multi.failed_profile_count(), 0);
            assert_eq!(
                multi.all_suspended(),
                None,
                "nothing failed; nothing is set up"
            );
            let status = multi.aggregate_status(clock.now_system());
            assert_eq!(status.run_state, constants::run_state::UNCONFIGURED);
            assert!(
                status.run_reason.contains("vapor init"),
                "status names the command that sets a profile up: {:?}",
                status.run_reason
            );
            assert!(status.profiles.is_empty());
        }
        let created: Vec<_> = std::fs::read_dir(temp.path())
            .expect("list")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != "vapor.json")
            .collect();
        assert!(
            created.is_empty(),
            "no folder, no state, no marker for a scope nobody chose: {created:?}"
        );
    }

    #[test]
    fn a_configuration_that_cannot_be_read_runs_no_profile_and_names_the_problem() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let config_path = temp.path().join("vapor.json");
        std::fs::write(&config_path, "{ \"localRoot\": ").expect("seed broken config");

        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());
        let status = multi.aggregate_status(clock.now_system());
        assert_eq!(status.run_state, constants::run_state::ERROR);
        assert!(
            status.run_reason.starts_with("vapor.json cannot be read"),
            "{:?}",
            status.run_reason
        );
        assert!(
            status.profiles.is_empty(),
            "the default profile must not run in its place"
        );
    }

    #[test]
    fn a_profile_that_cannot_run_as_written_is_listed_suspended_with_its_reason() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let local = temp.path().join("local");
        let cloud = temp.path().join("cloud");
        let config_path = temp.path().join("vapor.json");
        std::fs::write(
            &config_path,
            serde_json::json!({
                "profiles": [
                    { "id": "typo", "localRoot": local, "cloudRoot": cloud,
                      "syncMode": "pull_only" },
                    { "id": "half", "localRoot": temp.path().join("other") },
                ]
            })
            .to_string(),
        )
        .expect("seed config");

        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());
        assert_eq!(multi.failed_profile_count(), 2);
        let status = multi.aggregate_status(clock.now_system());
        let reason_of = |id: &str| {
            let row = status
                .profiles
                .iter()
                .find(|profile| profile.id == id)
                .unwrap_or_else(|| panic!("profile {id} is listed"));
            assert!(row.suspended, "{id}");
            row.run.reason.clone()
        };
        assert!(
            reason_of("typo").contains("\"pull_only\""),
            "{}",
            reason_of("typo")
        );
        assert_eq!(reason_of("half"), "`cloudRoot` is not set");
        assert!(
            !local.exists() && !cloud.exists(),
            "a profile that cannot run creates no folder"
        );
    }

    #[test]
    fn each_profile_that_runs_names_its_own_throttle() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let local = temp.path().join("local");
        let cloud = temp.path().join("cloud");
        std::fs::create_dir_all(&local).expect("local root");
        std::fs::create_dir_all(&cloud).expect("cloud root");
        let config_path = temp.path().join("vapor.json");
        std::fs::write(
            &config_path,
            serde_json::json!({
                "profiles": [
                    { "id": "work", "localRoot": local, "cloudRoot": cloud },
                    { "id": "half", "localRoot": temp.path().join("other") },
                ]
            })
            .to_string(),
        )
        .expect("seed config");

        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());
        let status = multi.aggregate_status(clock.now_system());
        let row = |id: &str| {
            status
                .profiles
                .iter()
                .find(|profile| profile.id == id)
                .unwrap_or_else(|| panic!("profile {id} is listed"))
                .clone()
        };

        let work = row("work").throttle.expect("a profile that runs has one");
        assert_eq!(work.state, status.throttle_state.wire_name());
        assert!(!work.reason.is_empty(), "{work:?}");
        // The reason at the top counts the profiles; the row's own does not.
        assert!(
            status
                .throttle_reason
                .starts_with("1 of 2 profiles active; "),
            "{}",
            status.throttle_reason
        );
        assert!(
            status.throttle_reason.ends_with(&work.reason),
            "{} / {}",
            status.throttle_reason,
            work.reason
        );
        assert_eq!(
            row("half").throttle,
            None,
            "a profile that does not run has no throttle of its own"
        );
    }

    #[test]
    fn the_first_sync_scope_composes_without_a_restart() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let local = temp.path().join("local");
        let config_path = temp.path().join("vapor.json");
        std::fs::write(&config_path, "{}\n").expect("seed config");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());
        assert_eq!(
            multi.aggregate_status(clock.now_system()).run_state,
            constants::run_state::UNCONFIGURED
        );

        // One root: a profile that names what is missing, still no folder.
        rewrite_config(
            &config_path,
            &serde_json::json!({ "localRoot": local }).to_string(),
            5,
        );
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        let status = multi.aggregate_status(clock.now_system());
        assert_eq!(status.profiles.len(), 1);
        assert_eq!(status.profiles[0].run.reason, "`cloudRoot` is not set");
        assert!(!local.exists());
        assert!(multi.restart_required().is_empty());

        // The second root, one `config set` later: the profile runs,
        // still with no restart.
        let cloud = temp.path().join("cloud");
        rewrite_config(
            &config_path,
            &serde_json::json!({ "localRoot": local, "cloudRoot": cloud }).to_string(),
            10,
        );
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        assert_eq!(multi.failed_profile_count(), 0);
        assert!(multi.restart_required().is_empty());
        assert!(local.is_dir(), "the profile adopted its local root");

        // Another cloud folder for the profile that runs: it is composed
        // again from the file, with no restart. The folder it adopted
        // is not at the new path, so nothing is made there.
        let other = temp.path().join("other");
        rewrite_config(
            &config_path,
            &serde_json::json!({ "localRoot": local, "cloudRoot": other }).to_string(),
            15,
        );
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        assert!(multi.restart_required().is_empty());
        assert_eq!(
            multi.slots[0].profile.scope.cloud_root,
            other.to_string_lossy()
        );
        assert!(
            !other.exists(),
            "a cloud folder that was not adopted is not made"
        );
    }

    #[test]
    fn both_roots_set_on_an_unconfigured_daemon_start_the_profile() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let local = temp.path().join("local");
        let cloud = temp.path().join("cloud");
        let config_path = temp.path().join("vapor.json");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());

        rewrite_config(
            &config_path,
            &serde_json::json!({ "localRoot": local, "cloudRoot": cloud }).to_string(),
            5,
        );
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        assert_eq!(multi.failed_profile_count(), 0);
        assert!(
            multi.restart_required().is_empty(),
            "the first scope needs no restart"
        );
        assert!(local.is_dir(), "the profile adopted its local root");
        std::fs::write(local.join("first.txt"), b"hello").expect("seed");
        for _ in 0..40 {
            clock.advance(Duration::from_secs(6));
            clock.advance_system(Duration::from_secs(6));
            multi.tick_all(clock.now_system());
            if cloud.join("first.txt").exists() {
                break;
            }
        }
        assert!(
            cloud.join("first.txt").exists(),
            "the startup scan of the new profile uploads what is there"
        );
    }

    /// Ticks until `done` holds, with the clock moved between ticks.
    fn tick_until(
        multi: &mut MultiProfileRuntime,
        clock: &Arc<ManualClock>,
        mut done: impl FnMut() -> bool,
    ) -> bool {
        use crate::clock::Clock as _;
        passes_until(
            multi,
            40,
            |multi| {
                clock.advance(Duration::from_secs(6));
                clock.advance_system(Duration::from_secs(6));
                multi.tick_all(clock.now_system());
            },
            |_| done(),
        )
    }

    #[test]
    fn the_profiles_that_run_after_a_change_are_the_set_the_file_allows() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let config_path = temp.path().join("vapor.json");
        let root = |name: &str| temp.path().join(name);
        let profile = |id: &str, local: &str, mode: &str, enabled: bool| {
            serde_json::json!({
                "id": id,
                "localRoot": root(local),
                "cloudRoot": root(&format!("{id}-cloud")),
                "syncMode": mode,
                "enabled": enabled,
            })
        };
        let write = |profiles: Vec<serde_json::Value>, seconds_later: u64| {
            rewrite_config(
                &config_path,
                &serde_json::json!({ "profiles": profiles }).to_string(),
                seconds_later,
            );
        };
        let composed = |multi: &MultiProfileRuntime, id: &str| {
            multi
                .slots
                .iter()
                .any(|slot| slot.profile.id == id && !slot.failed_at_composition)
        };

        // A mirror and a two-way profile on one folder: the file allows
        // the first one only, and the second one is a stand-in.
        std::fs::write(
            &config_path,
            serde_json::json!({ "profiles": [
                profile("mirror", "shared", "pull-only", true),
                profile("work", "shared", "two-way", true),
            ] })
            .to_string(),
        )
        .expect("seed config");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());
        assert!(composed(&multi, "mirror"));
        assert!(!composed(&multi, "work"), "two profiles on one folder");

        // The mirror gets another folder in the file. Its runtime on
        // the old folder ends in the same step that starts the second
        // profile there, so the two never hold one folder.
        write(
            vec![
                profile("mirror", "elsewhere", "pull-only", true),
                profile("work", "shared", "two-way", true),
            ],
            5,
        );
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        assert!(multi.restart_required().is_empty());
        assert!(composed(&multi, "work"), "the file allows it now");
        let mirror = multi
            .slots
            .iter()
            .find(|slot| slot.profile.id == "mirror")
            .expect("the mirror is composed again");
        assert_eq!(
            mirror.profile.scope.local_root.as_deref(),
            Some(root("elsewhere").as_path())
        );

        // The other way round: a two-way profile runs alone, and a
        // mirror on its folder is enabled before it in the file. The
        // file refuses the profile that ran: its runtime ends, and the
        // mirror is the one that is composed.
        let temp = TempDir::new().expect("temp dir");
        let config_path = temp.path().join("vapor.json");
        let root = |name: &str| temp.path().join(name);
        let profile = |id: &str, local: &str, mode: &str, enabled: bool| {
            serde_json::json!({
                "id": id,
                "localRoot": root(local),
                "cloudRoot": root(&format!("{id}-cloud")),
                "syncMode": mode,
                "enabled": enabled,
            })
        };
        std::fs::write(
            &config_path,
            serde_json::json!({ "profiles": [
                profile("mirror", "shared", "pull-only", false),
                profile("work", "shared", "two-way", true),
            ] })
            .to_string(),
        )
        .expect("seed config");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());
        assert!(composed(&multi, "work"));
        rewrite_config(
            &config_path,
            &serde_json::json!({ "profiles": [
                profile("mirror", "shared", "pull-only", true),
                profile("work", "shared", "two-way", true),
            ] })
            .to_string(),
            5,
        );
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        assert!(multi.restart_required().is_empty());
        assert!(
            !composed(&multi, "work"),
            "the profile that the file refuses does not go on"
        );
        assert!(composed(&multi, "mirror"));
    }

    #[test]
    fn the_status_names_an_entry_that_the_daemon_skips_next_to_a_profile_that_runs() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let config_path = temp.path().join("vapor.json");
        let entry = |id: &str, cloud: &str, enabled: bool| {
            serde_json::json!({
                "id": id,
                "enabled": enabled,
                "localRoot": temp.path().join(format!("{id}-local")),
                "cloudRoot": temp.path().join(cloud),
            })
        };
        let profiles =
            |entries: &[serde_json::Value]| serde_json::json!({ "profiles": entries }).to_string();
        let skipped = constants::timeline::INSTALL_PROFILE_ID;
        let work = entry("work", "work-cloud", true);
        let with_a_skipped_one = profiles(&[entry(skipped, "cloud", true), work.clone()]);
        std::fs::write(&config_path, with_a_skipped_one).expect("seed config");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());
        let status = multi.aggregate_status(clock.now_system());
        assert_eq!(status.run_state, RunState::Error.wire_name());
        assert!(
            status.run_reason.contains("profile 1 does not sync"),
            "{}",
            status.run_reason
        );
        let rows: Vec<_> = status.profiles.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(rows, ["work"]);
        assert_ne!(status.profiles[0].run.state, RunState::Error.wire_name());

        // Next to a profile that cannot run, the reason names both.
        let broken = entry("broken", "broken-local/inside", true);
        let mut status_with = |entries: &[serde_json::Value], written: u64| {
            rewrite_config(&config_path, &profiles(entries), written);
            clock.advance(Duration::from_secs(2));
            multi.tick_all(clock.now_system());
            multi.aggregate_status(clock.now_system())
        };
        let status = status_with(&[entry(skipped, "cloud", true), work.clone(), broken], 5);
        for named in ["profile 1 does not sync", "is inside localRoot"] {
            assert!(
                status.run_reason.contains(named),
                "{named}: {}",
                status.run_reason
            );
        }

        // A disabled entry syncs nothing by the choice of the user.
        for (entries, written) in [
            (vec![entry(skipped, "cloud", false), work.clone()], 10),
            (vec![work], 15),
        ] {
            let status = status_with(&entries, written);
            assert_eq!(status.profiles.len(), 1);
            assert_eq!(status.run_state, status.profiles[0].run.state);
            assert_ne!(status.run_state, RunState::Error.wire_name());
        }
    }

    #[test]
    fn an_install_whose_profiles_are_all_disabled_says_how_to_start_one() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let config_path = temp.path().join("vapor.json");
        let profile = |enabled: bool| {
            serde_json::json!({ "profiles": [{
                "id": "home",
                "localRoot": temp.path().join("home-local"),
                "cloudRoot": temp.path().join("home-cloud"),
                "enabled": enabled,
            }] })
            .to_string()
        };
        std::fs::write(&config_path, profile(true)).expect("seed config");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());

        rewrite_config(&config_path, &profile(false), 5);
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        let status = multi.aggregate_status(clock.now_system());
        assert_eq!(status.run_state, RunState::Unconfigured.wire_name());
        assert_eq!(
            status.run_reason,
            "every profile is disabled (home); start one with `vapor profiles enable home`"
        );
    }

    #[test]
    fn a_change_of_the_profile_set_applies_to_a_daemon_that_runs() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let config_path = temp.path().join("vapor.json");
        let root = |name: &str| temp.path().join(name);
        let profile = |id: &str, enabled: bool, name: Option<&str>| {
            let mut entry = serde_json::json!({
                "id": id,
                "localRoot": root(&format!("{id}-local")),
                "cloudRoot": root(&format!("{id}-cloud")),
                "enabled": enabled,
            });
            if let Some(name) = name {
                entry["name"] = serde_json::json!(name);
            }
            entry
        };
        let write = |profiles: Vec<serde_json::Value>, seconds_later: u64| {
            rewrite_config(
                &config_path,
                &serde_json::json!({ "profiles": profiles }).to_string(),
                seconds_later,
            );
        };
        std::fs::write(
            &config_path,
            serde_json::json!({ "profiles": [profile("home", true, None)] }).to_string(),
        )
        .expect("seed config");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        // The test starts no watcher: a scan on request finds a change.
        let control = Arc::new(RuntimeControl::new());
        multi.attach_control(control.clone());
        std::fs::create_dir_all(root("home-local")).expect("local root");
        std::fs::write(root("home-local").join("a.txt"), b"a").expect("seed");
        assert!(
            tick_until(&mut multi, &clock, || root("home-cloud")
                .join("a.txt")
                .exists()),
            "the first profile syncs"
        );
        let ids = |multi: &MultiProfileRuntime| -> Vec<String> {
            multi
                .profile_summaries()
                .into_iter()
                .map(|profile| profile.id)
                .collect()
        };
        // The profiles whose synced files the timeline holds.
        let synced_files = |multi: &MultiProfileRuntime| -> Vec<(&'static str, usize)> {
            let files = multi.timeline().read().files;
            ["home", "work"]
                .into_iter()
                .filter_map(|id| {
                    let list = files.iter().find(|list| list.profile_id == id)?;
                    Some((id, list.rows.len()))
                })
                .collect()
        };

        // A second profile, written before the first one: it starts
        // with no restart, and status lists it where the file has it.
        write(
            vec![profile("work", true, None), profile("home", true, None)],
            5,
        );
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        assert_eq!(ids(&multi), ["work", "home"]);
        assert!(multi.restart_required().is_empty());
        std::fs::write(root("work-local").join("w.txt"), b"w").expect("seed");
        assert!(
            tick_until(&mut multi, &clock, || root("work-cloud")
                .join("w.txt")
                .exists()),
            "the profile that joined syncs"
        );

        clock.advance(Duration::from_secs(6));
        clock.advance_system(Duration::from_secs(6));
        multi.tick_all(clock.now_system());

        // Disabled: its runtime ends, and nothing of it syncs. The
        // other profile goes on.
        write(
            vec![profile("work", false, None), profile("home", true, None)],
            10,
        );
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        assert_eq!(ids(&multi), ["home"]);
        assert!(multi.restart_required().is_empty());
        assert_eq!(synced_files(&multi), [("home", 1), ("work", 1)]);
        std::fs::write(root("work-local").join("while-off.txt"), b"x").expect("seed");
        std::fs::write(root("home-local").join("b.txt"), b"b").expect("seed");
        control.request_reconcile();
        assert!(
            tick_until(&mut multi, &clock, || root("home-cloud")
                .join("b.txt")
                .exists()),
            "the profile that stays keeps syncing"
        );
        assert!(
            !root("work-cloud").join("while-off.txt").exists(),
            "a disabled profile syncs nothing"
        );

        // Enabled again, with a new name: it is composed on the state
        // it left, and its scan finds what changed meanwhile.
        write(
            vec![
                profile("work", true, Some("Work files")),
                profile("home", true, None),
            ],
            15,
        );
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        assert_eq!(ids(&multi), ["work", "home"]);
        assert!(multi.restart_required().is_empty());
        assert!(
            tick_until(&mut multi, &clock, || root("work-cloud")
                .join("while-off.txt")
                .exists()),
            "the profile that came back syncs what it missed"
        );

        // A new name alone: taken at once, and the runtime is the same
        // one (a profile composed again would scan its folders again).
        let scans_before = multi
            .runtime_for("home")
            .expect("home runs")
            .reconcile_status();
        write(
            vec![
                profile("work", true, Some("Work files")),
                profile("home", true, Some("Home")),
            ],
            20,
        );
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        let names: Vec<String> = multi
            .profile_summaries()
            .into_iter()
            .map(|profile| profile.name)
            .collect();
        assert_eq!(names, ["Work files", "Home"]);
        assert!(multi.restart_required().is_empty());
        assert_eq!(
            multi
                .runtime_for("home")
                .expect("home runs")
                .reconcile_status(),
            scans_before,
            "a new name starts no scan"
        );

        // Taken out of the file: the same as disabled, and the timeline
        // forgets the files that it synced.
        assert_eq!(synced_files(&multi), [("home", 2), ("work", 2)]);
        write(vec![profile("home", true, Some("Home"))], 25);
        clock.advance(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        assert_eq!(ids(&multi), ["home"]);
        assert!(multi.restart_required().is_empty());
        assert_eq!(synced_files(&multi), [("home", 2)]);
    }

    #[test]
    fn a_profile_whose_folders_change_is_composed_again_and_the_other_profile_goes_on() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let config_path = temp.path().join("vapor.json");
        let root = |name: &str| temp.path().join(name);
        let with_home_local = |local: &str| {
            serde_json::json!({ "profiles": [
                { "id": "home", "localRoot": root(local), "cloudRoot": root("home-cloud") },
                { "id": "work", "localRoot": root("work"), "cloudRoot": root("work-cloud") },
            ] })
            .to_string()
        };
        std::fs::write(&config_path, with_home_local("home")).expect("seed config");
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.tick_all(clock.now_system());
        assert_eq!(multi.failed_profile_count(), 0);
        let sync = |multi: &mut MultiProfileRuntime, local: &Path, cloud: &Path| {
            std::fs::write(local, b"payload").expect("a file to sync");
            for _ in 0..60 {
                clock.advance(Duration::from_secs(6));
                clock.advance_system(Duration::from_secs(6));
                multi.tick_all(clock.now_system());
                if cloud.is_file() {
                    return true;
                }
            }
            false
        };
        // The scan of the start finds a file that no event reported.
        assert!(sync(
            &mut multi,
            &root("home/first.txt"),
            &root("home-cloud/first.txt")
        ));
        // Another local folder for one profile, with no restart: the
        // profile is composed again from the file. The folder that it
        // adopted is not at the new path, so the profile holds, makes
        // no folder there, and removes nothing from its cloud folder.
        rewrite_config(&config_path, &with_home_local("moved"), 5);
        clock.advance(Duration::from_secs(2));
        clock.advance_system(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        assert!(multi.restart_required().is_empty());
        assert!(
            !root("moved").exists(),
            "a folder that was not adopted is not made"
        );
        for _ in 0..10 {
            clock.advance(Duration::from_secs(6));
            clock.advance_system(Duration::from_secs(6));
            multi.tick_all(clock.now_system());
        }
        assert!(
            root("home-cloud/first.txt").is_file(),
            "a profile whose folder moved away deletes nothing"
        );
        let restarted: Vec<String> = multi
            .timeline
            .snapshot(None)
            .into_iter()
            .filter(|entry| entry.message.starts_with("profile restarted"))
            .map(|entry| entry.profile_id)
            .collect();
        assert_eq!(restarted, ["home"], "the other profile keeps its runtime");

        // The change taken back: the profile runs on its folder again.
        rewrite_config(&config_path, &with_home_local("home"), 10);
        clock.advance(Duration::from_secs(2));
        clock.advance_system(Duration::from_secs(2));
        multi.tick_all(clock.now_system());
        assert!(multi.restart_required().is_empty());
        assert!(sync(
            &mut multi,
            &root("home/second.txt"),
            &root("home-cloud/second.txt")
        ));
    }

    #[test]
    fn a_live_config_change_applies_mid_work_and_a_restart_key_is_reported() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let local = temp.path().join("local");
        let cloud = temp.path().join("cloud");
        std::fs::create_dir_all(&local).expect("local");
        std::fs::create_dir_all(&cloud).expect("cloud");
        let config_path = temp.path().join("vapor.json");
        let local = vapor_shared::paths::canonicalize(&local).expect("canonical");
        let roots = serde_json::json!({ "localRoot": local, "cloudRoot": cloud });
        std::fs::write(&config_path, roots.to_string()).expect("seed config");
        // Work in flight across the reload: a durable upload queued
        // before the daemon starts.
        let keep = local.join("keep.txt");
        std::fs::write(&keep, b"survives a reload").expect("seed file");
        {
            let state_root = temp.path().join("state");
            let mut db = DurableStateDb::open(
                state_root
                    .join("profiles")
                    .join(constants::profile::DEFAULT_PROFILE_ID)
                    .join(constants::runtime::SQLITE_DATABASE_FILE_NAME),
            )
            .expect("open profile db");
            db.enqueue_intent(
                &keep,
                crate::event_intents::PendingIntentKind::Upload,
                SystemTime::now(),
            )
            .expect("enqueue");
        }

        let profiles = vec![ResolvedProfile {
            id: constants::profile::DEFAULT_PROFILE_ID.to_string(),
            name: constants::profile::DEFAULT_PROFILE_ID.to_string(),
            provider_kind: "filesystem".to_string(),
            scope: SyncScope {
                local_root: Some(local.clone()),
                cloud_root: cloud.to_string_lossy().into_owned(),
                sync_mode: SyncMode::TwoWay,
            },
            enabled: true,
            invalid: None,
        }];
        let loaded = crate::config_reload::file_stamp(&config_path);
        let applied = vapor_shared::config::load_from(&config_path).config;
        let mut multi = MultiProfileRuntime::start_with_state_root(
            profiles,
            EventPathFilterOptions::default(),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            DeviceId::stored("testdev"),
            false,
            Some(temp.path().join("state")),
            crate::resource_budget::EffectiveBudgetConfig::resolve(&applied),
        )
        .expect("multi runtime");
        multi.watch_config(&config_path, applied, loaded);
        use crate::clock::Clock as _;
        multi.tick_all(clock.now_system());

        // A live key: the ceiling drops without touching the queue.
        let mut edited = roots.clone();
        edited["resourceLimits"] = serde_json::json!({ "cpuPercent": 7, "concurrentTransfers": 3 });
        edited["postIgnoreRules"] = serde_json::json!(["*.late"]);
        edited["deviceId"] = serde_json::json!("another-device");
        std::fs::write(&config_path, edited.to_string()).expect("edit config");
        let later = std::fs::metadata(&config_path)
            .expect("metadata")
            .modified()
            .expect("mtime")
            + Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&config_path)
            .expect("open")
            .set_modified(later)
            .expect("set mtime");
        clock.advance(Duration::from_secs(2));
        clock.advance_system(Duration::from_secs(2));
        multi.tick_all(clock.now_system());

        assert_eq!(
            multi
                .shared_budget
                .lock()
                .expect("budget")
                .config()
                .cpu_percent,
            7,
            "resourceLimits applies live"
        );
        // A profile composed after this change starts from the settings
        // that hold now.
        assert_eq!(multi.composer.concurrent_transfers, Some(3));
        assert_eq!(
            multi.composer.filter_options.post_user_rules,
            vec!["*.late".to_string()]
        );
        assert_eq!(multi.restart_required(), &["deviceId"]);
        let status = multi.aggregate_status(clock.now_system());
        assert!(
            status
                .restart_required
                .as_deref()
                .is_some_and(|notice| notice.contains("deviceId") && notice.contains("restart")),
            "{:?}",
            status.restart_required
        );
        // The queued upload either finished or is still queued; a reload
        // never fails or drops it.
        for _ in 0..40 {
            clock.advance(Duration::from_millis(250));
            clock.advance_system(Duration::from_millis(250));
            multi.tick_all(clock.now_system());
            if cloud.join("keep.txt").exists() {
                break;
            }
        }
        let db = multi
            .runtime_for(constants::profile::DEFAULT_PROFILE_ID)
            .expect("runtime")
            .state_db();
        assert_eq!(db.failed_depth().expect("failed"), 0);
        assert!(
            cloud.join("keep.txt").exists() || db.queue_depth().expect("depth") >= 1,
            "a reload never drops queued intents"
        );
    }

    #[test]
    fn a_daemon_whose_only_profile_is_misconfigured_keeps_serving_status() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let local = temp.path().join("local");
        std::fs::create_dir_all(&local).expect("local");
        let profiles = vec![ResolvedProfile {
            id: "only".to_string(),
            name: "only".to_string(),
            provider_kind: "gdrvie".to_string(),
            scope: SyncScope {
                local_root: Some(local),
                cloud_root: "/Vapor".to_string(),
                sync_mode: SyncMode::TwoWay,
            },
            enabled: true,
            invalid: None,
        }];
        let mut multi = MultiProfileRuntime::start_with_state_root(
            profiles,
            EventPathFilterOptions::default(),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            DeviceId::stored("testdev"),
            false,
            Some(temp.path().join("state")),
            crate::resource_budget::EffectiveBudgetConfig::resolve(
                &vapor_shared::config::VaporConfig::default(),
            ),
        )
        .expect("multi runtime");
        assert_eq!(multi.failed_profile_count(), 1);
        // Ticking is harmless and the loop must not exit: the user needs
        // `vapor status` to name the reason.
        use crate::clock::Clock as _;
        multi.tick_all(clock.now_system());
        assert_eq!(multi.all_suspended(), Some(AllSuspended::AtComposition));
        let snapshot = multi.aggregate_status(clock.now_system());
        let only = snapshot
            .profiles
            .iter()
            .find(|profile| profile.id == "only")
            .expect("profile row");
        assert!(only.suspended);
        assert!(
            only.run.reason.contains("gdrvie"),
            "reason must name the bad provider: {:?}",
            only.run.reason
        );
        assert!(
            snapshot.run_reason.contains("gdrvie"),
            "the daemon-wide reason names the suspension: {:?}",
            snapshot.run_reason
        );
    }

    #[test]
    fn a_failing_profile_suspends_alone_and_the_rest_keep_running() {
        // Blast radius: one profile's provider panicking must not
        // stop the healthy profile (or poison the shared workgate).
        let mut fixture = MultiFixture::new(&[
            ("healthy", SyncMode::TwoWay, false),
            ("doomed", SyncMode::TwoWay, false),
        ]);
        fixture.tick(6_000);

        {
            let doomed = fixture.multi.runtime_for("doomed").expect("runtime");
            doomed.replace_provider_for_testing(Box::new(PanickingProvider));
        }

        // The next remote poll panics inside the doomed profile's tick;
        // the catcher suspends exactly that profile.
        fixture.tick(6_000);
        assert_eq!(fixture.multi.failed_profile_count(), 1);
        assert_eq!(
            fixture.multi.all_suspended(),
            None,
            "a healthy profile keeps the daemon alive"
        );

        // The healthy profile still syncs.
        let healthy_local = fixture.local_roots["healthy"].clone();
        std::fs::write(healthy_local.join("still-works.txt"), b"alive").expect("seed");
        fixture.record_local_event(
            "healthy",
            &healthy_local.join("still-works.txt"),
            WatchEventKind::Created,
        );
        fixture.converge(16);
        assert!(
            fixture.cloud_roots["healthy"]
                .join("still-works.txt")
                .exists(),
            "the healthy profile must keep syncing after a sibling fails"
        );

        let summaries = fixture.multi.profile_summaries();
        let doomed = summaries.iter().find(|s| s.id == "doomed").expect("doomed");
        assert!(doomed.failed_reason.is_some());
    }

    /// A question that gets other words keeps the count: the revision in
    /// the status row is what tells a surface to read the list again.
    #[test]
    fn the_status_of_a_profile_carries_the_revision_of_its_questions() {
        let mut fixture = MultiFixture::new(&[("only", SyncMode::TwoWay, false)]);
        fixture.tick(6_000);
        let row = |fixture: &MultiFixture| {
            let status = fixture.multi.aggregate_status(fixture.clock.now_system());
            let profile = &status.profiles[0];
            (profile.decisions, profile.decisions_revision)
        };
        assert_eq!(row(&fixture), (0, 0), "no question");

        let now = fixture.clock.now_system();
        let options = [crate::state_db::DecisionOption {
            key: "a.txt".to_string(),
            label: "Keep a.txt".to_string(),
        }];
        let database = fixture
            .multi
            .runtime_for("only")
            .expect("runtime")
            .state_db_mut();
        let id = database
            .create_decision(
                "conflict",
                crate::state_db::DecisionScope::Path,
                Some(Path::new("/r/a.txt")),
                "Which one stays?",
                &options,
                &serde_json::json!({}),
                now,
            )
            .expect("question");
        let (open, asked) = row(&fixture);
        assert_eq!(open, 1);
        assert!(asked > 0, "a question moves the revision");

        fixture
            .multi
            .runtime_for("only")
            .expect("runtime")
            .state_db_mut()
            .update_open_decision(id, "Which one?", &options, &serde_json::json!({}), now)
            .expect("rewrite");
        let (open, rewritten) = row(&fixture);
        assert_eq!(open, 1, "the same count");
        assert_ne!(rewritten, asked, "another revision");
    }

    #[test]
    fn a_profile_that_the_runtime_suspended_is_composed_again_after_its_wait() {
        let mut fixture = MultiFixture::new(&[("only", SyncMode::TwoWay, false)]);
        fixture.tick(6_000);
        fixture
            .multi
            .runtime_for("only")
            .expect("runtime")
            .replace_provider_for_testing(Box::new(PanickingProvider));
        fixture.tick(6_000);
        assert_eq!(fixture.multi.failed_profile_count(), 1);
        assert_eq!(
            fixture.multi.all_suspended(),
            Some(AllSuspended::AtRuntime),
            "the daemon stays up with its one profile suspended"
        );

        // Inside the first wait the profile stays suspended.
        fixture.tick(30_000);
        assert_eq!(fixture.multi.failed_profile_count(), 1);

        // The wait is over: the profile is composed again from its
        // configuration and syncs.
        fixture.tick(31_000);
        assert_eq!(fixture.multi.failed_profile_count(), 0);
        assert_eq!(fixture.multi.all_suspended(), None);
        let local = fixture.local_roots["only"].clone();
        std::fs::write(local.join("after-the-failure.txt"), b"back").expect("seed");
        fixture.record_local_event(
            "only",
            &local.join("after-the-failure.txt"),
            WatchEventKind::Created,
        );
        fixture.converge(16);
        assert!(
            fixture.cloud_roots["only"]
                .join("after-the-failure.txt")
                .exists(),
            "the profile syncs again"
        );
    }

    #[test]
    fn a_tick_that_the_database_did_not_save_ends_the_runtime_and_nothing_is_lost() {
        let mut fixture = MultiFixture::new(&[("only", SyncMode::TwoWay, false)]);
        fixture.tick(6_000);
        let local = fixture.local_roots["only"].clone();

        // A file is made, and the tick that queues its upload is the
        // one whose commit fails: the queue of the database never held
        // the upload, and the runtime handed the change over already.
        std::fs::write(local.join("in-the-lost-tick.txt"), b"kept").expect("seed");
        fixture.record_local_event(
            "only",
            &local.join("in-the-lost-tick.txt"),
            WatchEventKind::Created,
        );
        let database = fixture
            .multi
            .runtime_for("only")
            .expect("runtime")
            .state_db_mut();
        database.begin_batch().expect("begin");
        database.fail_the_commit_of_the_open_batch();
        fixture.tick(6_000);
        assert_eq!(
            fixture.multi.failed_profile_count(),
            1,
            "one such tick ends the runtime"
        );

        // The profile is composed again from the database after its
        // wait, and its first scan finds the file.
        fixture.tick(61_000);
        assert_eq!(fixture.multi.failed_profile_count(), 0);
        fixture.converge(16);
        assert_eq!(
            std::fs::read(fixture.cloud_roots["only"].join("in-the-lost-tick.txt"))
                .expect("uploaded"),
            b"kept"
        );
    }

    #[test]
    fn watchers_that_start_again_leave_a_profile_that_waits_for_its_folder_alone() {
        let mut fixture = MultiFixture::new(&[("only", SyncMode::TwoWay, false)]);
        fixture.tick(6_000);
        let local = fixture.local_roots["only"].clone();
        std::fs::remove_dir_all(&local).expect("the drive is unplugged");
        fixture.tick(16_000);
        fixture.tick(16_000);
        assert!(
            fixture
                .multi
                .runtime_for("only")
                .expect("runtime")
                .waits_for_its_local_root()
        );

        // Another profile gets a new name, a profile is added: each
        // change of the set starts the watchers again. The profile
        // that waits is not one whose watcher failed.
        let waker = fixture.multi.tick_waker.clone();
        let watchers = start_deduplicated_watchers(&mut fixture.multi.slots, &waker);
        assert!(watchers.is_empty(), "there is no folder to watch");
        assert_eq!(
            fixture.multi.failed_profile_count(),
            0,
            "the profile keeps its runtime and its wait"
        );
    }

    /// The watchers start again for a change of another profile, and one
    /// root went or is refused since the last root check.
    #[test]
    fn a_root_that_no_check_saw_go_before_the_watchers_start_again_suspends_nothing() {
        let mut fixture = MultiFixture::new(&[("only", SyncMode::TwoWay, false)]);
        fixture.tick(6_000);
        let local = fixture.local_roots["only"].clone();
        let parked = local.with_file_name("parked");
        std::fs::rename(&local, &parked).expect("the drive is unplugged");
        let waker = fixture.multi.tick_waker.clone();
        let watchers = start_deduplicated_watchers(&mut fixture.multi.slots, &waker);
        assert!(watchers.is_empty(), "there is no folder to watch");
        assert_eq!(fixture.multi.failed_profile_count(), 0);
        let runtime = fixture.multi.runtime_for("only").expect("runtime");
        assert!(runtime.waits_for_its_local_root());
        assert!(
            runtime.app().snapshot().reason.contains("cannot watch"),
            "{:?}",
            runtime.app().snapshot()
        );

        // Back before a check saw it go, and with a file that no
        // watcher reported.
        std::fs::rename(&parked, &local).expect("the drive is back");
        std::fs::write(local.join("unseen.txt"), b"unseen").expect("write");
        fixture.tick(16_000);
        fixture.tick(16_000);
        let runtime = fixture.multi.runtime_for("only").expect("runtime");
        assert!(!runtime.waits_for_its_local_root());
        assert_eq!(runtime.app().snapshot().run_state, RunState::Running);
        fixture.converge(16);
        assert_eq!(
            std::fs::read(fixture.cloud_roots["only"].join("unseen.txt")).expect("uploaded"),
            b"unseen"
        );
    }

    #[test]
    fn a_root_that_goes_while_its_watcher_starts_suspends_nothing() {
        let mut fixture = MultiFixture::new(&[("only", SyncMode::TwoWay, false)]);
        fixture.tick(6_000);
        let local = fixture.local_roots["only"].clone();
        let waker = fixture.multi.tick_waker.clone();
        let watchers = start_watchers_with(
            &mut fixture.multi.slots,
            &waker,
            |root, recorder, filter| {
                let parked = local.with_file_name("parked");
                std::fs::rename(&local, parked).expect("the drive is unplugged");
                FsEventsWatcher::start_with_shared_filter(root, recorder, filter)
            },
        );
        assert!(watchers.is_empty(), "there is no folder to watch");
        assert_eq!(fixture.multi.failed_profile_count(), 0);
        let runtime = fixture.multi.runtime_for("only").expect("runtime");
        assert!(runtime.waits_for_its_local_root());
    }

    #[test]
    fn a_profile_whose_state_database_cannot_be_opened_is_tried_again() {
        // A file stands where the folder of the profile's database
        // goes, as a full disk or a lock would stop the open.
        let in_the_way = |root: &Path| root.join("state/profiles/only");
        let mut fixture = MultiFixture::new_after(&[("only", SyncMode::TwoWay, false)], |root| {
            std::fs::create_dir_all(root.join("state/profiles")).expect("state");
            std::fs::write(in_the_way(root), b"in the way").expect("obstacle");
        });
        assert_eq!(fixture.multi.failed_profile_count(), 1);
        assert_eq!(
            fixture.multi.all_suspended(),
            Some(AllSuspended::AtRuntime),
            "nothing in the configuration is wrong: the daemon tries again"
        );

        // The cause is still there at the first try: the profile waits
        // for the next one.
        fixture.tick(61_000);
        assert_eq!(fixture.multi.failed_profile_count(), 1);

        // The cause goes, and the next try composes the profile. No
        // restart, and no change of the configuration.
        std::fs::remove_file(in_the_way(fixture._temp.path())).expect("the cause goes");
        fixture.tick(301_000);
        assert_eq!(fixture.multi.failed_profile_count(), 0);
        assert_eq!(fixture.multi.all_suspended(), None);
    }

    #[test]
    fn a_profile_composed_while_the_daemon_is_paused_starts_paused() {
        let mut fixture = MultiFixture::new(&[("only", SyncMode::TwoWay, false)]);
        let control = Arc::new(RuntimeControl::new());
        fixture.multi.attach_control(control.clone());
        fixture.tick(6_000);
        fixture
            .multi
            .runtime_for("only")
            .expect("runtime")
            .replace_provider_for_testing(Box::new(PanickingProvider));
        fixture.tick(6_000);
        assert_eq!(fixture.multi.failed_profile_count(), 1);

        // The user pauses the daemon while the profile is suspended.
        control.request_pause();
        fixture.tick(6_000);

        // The profile is composed again: it joins a paused daemon.
        let local = fixture.local_roots["only"].clone();
        std::fs::write(local.join("waits.txt"), b"paused").expect("seed");
        fixture.tick(61_000);
        assert_eq!(fixture.multi.failed_profile_count(), 0, "composed again");
        fixture.converge(8);
        assert_eq!(
            fixture
                .multi
                .runtime_for("only")
                .expect("runtime")
                .app()
                .snapshot()
                .run_state,
            RunState::Paused
        );
        assert!(
            !fixture.cloud_roots["only"].join("waits.txt").exists(),
            "a paused daemon admits no work, in a profile that joined late too"
        );

        control.request_resume();
        fixture.converge(16);
        assert!(fixture.cloud_roots["only"].join("waits.txt").exists());
    }

    #[test]
    fn a_pause_for_one_profile_leaves_the_others_syncing() {
        let mut fixture = MultiFixture::new(&[
            ("work", SyncMode::TwoWay, false),
            ("home", SyncMode::TwoWay, false),
        ]);
        let control = Arc::new(RuntimeControl::new());
        fixture.multi.attach_control(control.clone());
        fixture.tick(6_000);
        let run_state = |fixture: &mut MultiFixture, id: &str| {
            fixture
                .multi
                .runtime_for(id)
                .expect("runtime")
                .app()
                .snapshot()
                .run_state
        };

        control.request_for_profile("work", ControlRequest::Pause);
        fixture.tick(6_000);
        assert_eq!(run_state(&mut fixture, "work"), RunState::Paused);
        assert_eq!(run_state(&mut fixture, "home"), RunState::Running);

        for id in ["work", "home"] {
            let file = fixture.local_roots[id].join("note.txt");
            std::fs::write(&file, b"note").expect("seed");
            fixture.record_local_event(id, &file, WatchEventKind::Created);
        }
        fixture.converge(16);
        assert!(fixture.cloud_roots["home"].join("note.txt").exists());
        assert!(
            !fixture.cloud_roots["work"].join("note.txt").exists(),
            "the paused profile admits no work"
        );

        control.request_for_profile("work", ControlRequest::Resume);
        fixture.converge(16);
        assert!(fixture.cloud_roots["work"].join("note.txt").exists());
    }

    /// Each `MultiFixture` over the same state directory is one start of the
    /// daemon.
    #[test]
    fn a_pause_is_there_at_the_next_start_until_the_resume() {
        let state = TempDir::new().expect("temp");
        let start = |ids: &[&str]| {
            let profiles: Vec<_> = ids
                .iter()
                .map(|id| (*id, SyncMode::TwoWay, false))
                .collect();
            let mut fixture = MultiFixture::new(&profiles);
            let control = Arc::new(RuntimeControl::new());
            fixture.multi.attach_control(control.clone());
            fixture.multi.keep_the_pause_in(state.path());
            fixture.tick(1_000);
            (fixture, control)
        };
        let paused = |fixture: &mut MultiFixture, id: &str| {
            let runtime = fixture.multi.runtime_for(id).expect("runtime");
            runtime.app().snapshot().run_state == RunState::Paused
        };

        let (mut first, control) = start(&["work", "home"]);
        assert!(!paused(&mut first, "work"));
        control.request_for_profile("work", ControlRequest::Pause);
        first.tick(1_000);
        drop(first);

        let (mut second, control) = start(&["work", "home"]);
        assert!(paused(&mut second, "work") && !paused(&mut second, "home"));
        control.request_pause();
        second.tick(1_000);
        drop(second);

        // A profile that is new at this start is under the pause of all.
        let (mut third, control) = start(&["work", "home", "new"]);
        assert!(
            ["work", "home", "new"]
                .iter()
                .all(|id| paused(&mut third, id))
        );
        // One that is off is under it too, and stays so when it is on again.
        third.multi.disabled_profiles = vec!["off".to_string()];
        control.request_for_profile("home", ControlRequest::Resume);
        third.tick(1_000);
        let kept = KeptPause::read(state.path()).1;
        let ids = ["new", "off", "work"].map(str::to_string);
        assert_eq!(
            (kept.all, kept.profiles),
            (false, std::collections::BTreeSet::from(ids))
        );
        control.request_resume();
        third.tick(1_000);
        drop(third);

        let (mut fourth, _) = start(&["work", "home"]);
        assert!(!paused(&mut fourth, "work") && !paused(&mut fourth, "home"));
    }

    #[test]
    fn only_a_pause_or_a_resume_replaces_a_file_that_cannot_be_read() {
        let state = TempDir::new().expect("temp");
        let file = state.path().join("pause.json");
        std::fs::write(&file, "{}").expect("write");
        let mut fixture = MultiFixture::new(&[("work", SyncMode::TwoWay, false)]);
        let status = Arc::new(LastStatus::default());
        fixture.multi.attach_status_publisher(status.clone());
        let control = Arc::new(RuntimeControl::new());
        fixture.multi.attach_control(control.clone());
        fixture.multi.keep_the_pause_in(state.path());
        control.request_reconcile();
        control.note_sign_in_change();
        control.request_for_profile("work", ControlRequest::Reconcile);
        fixture.tick(1_000);
        assert_eq!(std::fs::read(&file).expect("read"), b"{}");
        let has_a_problem = || {
            let status = status.0.lock().expect("status");
            status.as_ref().expect("a status").pause_problem.is_some()
        };
        assert!(has_a_problem());
        control.request_for_profile("work", ControlRequest::Resume);
        fixture.tick(1_000);
        assert!(!file.exists() && !has_a_problem());
    }

    #[test]
    fn a_pause_that_cannot_be_saved_holds_and_the_answer_and_the_status_say_so() {
        let state = TempDir::new().expect("temp");
        let folder = state.path().join("state");
        let mut fixture = MultiFixture::new(&[("work", SyncMode::TwoWay, false)]);
        let status = Arc::new(LastStatus::default());
        fixture.multi.attach_status_publisher(status.clone());
        let control = Arc::new(RuntimeControl::new());
        fixture.multi.attach_control(control.clone());
        fixture.multi.keep_the_pause_in(&folder);
        // A file where the folder of the state has to be.
        std::fs::write(&folder, b"x").expect("write");

        control.request_pause();
        fixture.tick(1_000);
        let problem = control.problem_of_the_pause(Duration::from_secs(5));
        assert!(problem.is_some_and(|problem| problem.contains("syncs again")));
        let said = |status: &LastStatus| {
            let status = status.0.lock().expect("status");
            let status = status.as_ref().expect("a status");
            (status.run_state.clone(), status.pause_problem.is_some())
        };
        assert_eq!(said(&status), ("paused".to_string(), true));

        std::fs::remove_file(&folder).expect("remove");
        fixture.tick(31_000);
        fixture.tick(1_000);
        assert_eq!(said(&status), ("paused".to_string(), false));
        assert!(KeptPause::read(&folder).1.all);
    }

    #[test]
    fn the_news_of_a_changed_sign_in_reaches_the_profile_that_it_names() {
        let mut fixture = MultiFixture::new(&[
            ("work", SyncMode::TwoWay, false),
            ("home", SyncMode::TwoWay, false),
        ]);
        let control = Arc::new(RuntimeControl::new());
        fixture.multi.attach_control(control.clone());
        let told = |fixture: &MultiFixture| -> Vec<String> {
            fixture
                .multi
                .slots
                .iter()
                .filter(|slot| slot.control.take_sign_in_change())
                .map(|slot| slot.profile.id.clone())
                .collect()
        };

        control.request_for_profile("home", ControlRequest::SignInChanged);
        assert!(fixture.multi.forward_external_control().0);
        assert_eq!(told(&fixture), ["home"]);

        control.note_sign_in_change();
        assert!(fixture.multi.forward_external_control().0);
        assert_eq!(told(&fixture).len(), 2, "with no name it is for each one");
    }

    #[test]
    fn one_profile_can_leave_a_pause_of_the_whole_daemon() {
        let mut fixture = MultiFixture::new(&[
            ("work", SyncMode::TwoWay, false),
            ("home", SyncMode::TwoWay, false),
        ]);
        let control = Arc::new(RuntimeControl::new());
        fixture.multi.attach_control(control.clone());
        fixture.tick(6_000);

        control.request_pause();
        fixture.tick(6_000);
        control.request_for_profile("home", ControlRequest::Resume);
        fixture.tick(6_000);

        for id in ["work", "home"] {
            let file = fixture.local_roots[id].join("note.txt");
            std::fs::write(&file, b"note").expect("seed");
            fixture.record_local_event(id, &file, WatchEventKind::Created);
        }
        fixture.converge(16);
        assert!(fixture.cloud_roots["home"].join("note.txt").exists());
        assert!(
            !fixture.cloud_roots["work"].join("note.txt").exists(),
            "the other profile stays paused"
        );

        // A resume of the whole daemon ends every pause.
        control.request_resume();
        fixture.converge(16);
        assert!(fixture.cloud_roots["work"].join("note.txt").exists());
    }

    /// Makes the provider of `id` panic, so that the profile is
    /// suspended. A paused profile calls no provider, so this is for a
    /// profile that runs.
    fn suspend(fixture: &mut MultiFixture, id: &str) {
        fixture
            .multi
            .runtime_for(id)
            .expect("runtime")
            .replace_provider_for_testing(Box::new(PanickingProvider));
        fixture.tick(6_000);
        fixture.tick(6_000);
        assert_eq!(fixture.multi.failed_profile_count(), 1);
    }

    fn run_state_of(fixture: &mut MultiFixture, id: &str) -> RunState {
        fixture
            .multi
            .runtime_for(id)
            .expect("runtime")
            .app()
            .snapshot()
            .run_state
    }

    #[test]
    fn a_pause_by_name_of_a_suspended_profile_holds_when_it_is_composed_again() {
        let mut fixture = MultiFixture::new(&[
            ("work", SyncMode::TwoWay, false),
            ("home", SyncMode::TwoWay, false),
        ]);
        let control = Arc::new(RuntimeControl::new());
        fixture.multi.attach_control(control.clone());
        fixture.tick(6_000);
        suspend(&mut fixture, "work");

        // The request names a profile that does not run now.
        control.request_for_profile("work", ControlRequest::Pause);
        fixture.tick(6_000);
        fixture.tick(61_000);
        assert_eq!(fixture.multi.failed_profile_count(), 0, "composed again");
        fixture.tick(6_000);

        assert_eq!(run_state_of(&mut fixture, "work"), RunState::Paused);
        assert_eq!(run_state_of(&mut fixture, "home"), RunState::Running);
    }

    #[test]
    fn a_resume_of_everything_reaches_a_profile_that_is_suspended() {
        let mut fixture = MultiFixture::new(&[
            ("work", SyncMode::TwoWay, false),
            ("home", SyncMode::TwoWay, false),
        ]);
        let control = Arc::new(RuntimeControl::new());
        fixture.multi.attach_control(control.clone());
        fixture.tick(6_000);
        suspend(&mut fixture, "work");
        control.request_for_profile("work", ControlRequest::Pause);
        fixture.tick(6_000);

        // The resume comes while the profile does not run. The profile
        // that is composed later must not remember the old pause.
        control.request_resume();
        fixture.tick(61_000);
        assert_eq!(fixture.multi.failed_profile_count(), 0, "composed again");
        fixture.tick(6_000);

        assert_eq!(run_state_of(&mut fixture, "work"), RunState::Running);
    }

    #[test]
    fn a_reconcile_for_one_profile_is_for_that_profile_alone() {
        let mut fixture = MultiFixture::new(&[
            ("work", SyncMode::TwoWay, false),
            ("home", SyncMode::TwoWay, false),
        ]);
        let control = Arc::new(RuntimeControl::new());
        fixture.multi.attach_control(control.clone());
        fixture.tick(6_000);
        fixture.converge(16);
        let requests_of = |fixture: &MultiFixture, id: &str| {
            fixture
                .multi
                .timeline()
                .snapshot(None)
                .into_iter()
                .filter(|event| {
                    event.kind == constants::timeline::KIND_RECONCILE
                        && event.profile_id == id
                        && event.message.contains("requested by the user")
                })
                .count()
        };
        assert_eq!(requests_of(&fixture, "work"), 0);

        control.request_for_profile("work", ControlRequest::Reconcile);
        fixture.tick(6_000);

        assert_eq!(requests_of(&fixture, "work"), 1);
        assert_eq!(
            requests_of(&fixture, "home"),
            0,
            "the request named one profile"
        );

        // A request with no profile is for every profile.
        control.request_reconcile();
        fixture.tick(6_000);
        assert_eq!(requests_of(&fixture, "work"), 2);
        assert_eq!(requests_of(&fixture, "home"), 1);
    }

    #[test]
    fn a_profile_that_composes_and_fails_again_waits_longer_each_time() {
        let mut fixture = MultiFixture::new(&[("only", SyncMode::TwoWay, false)]);
        fixture.tick(6_000);
        let fail = |fixture: &mut MultiFixture| {
            fixture
                .multi
                .runtime_for("only")
                .expect("runtime")
                .replace_provider_for_testing(Box::new(PanickingProvider));
            fixture.tick(6_000);
            assert_eq!(fixture.multi.failed_profile_count(), 1);
        };

        // The first suspension waits the shortest time.
        fail(&mut fixture);
        fixture.tick(61_000);
        assert_eq!(fixture.multi.failed_profile_count(), 0, "composed again");

        // It fails again at once. The wait is the next one, not the
        // shortest one again.
        fail(&mut fixture);
        fixture.tick(61_000);
        assert_eq!(
            fixture.multi.failed_profile_count(),
            1,
            "one minute is not enough the second time"
        );
        fixture.tick(240_000);
        assert_eq!(fixture.multi.failed_profile_count(), 0);

        // A profile that then runs for as long as the wait it reached
        // starts from the shortest wait when it fails much later.
        fixture.tick(1_800_000);
        fixture.tick(6_000);
        fail(&mut fixture);
        fixture.tick(61_000);
        assert_eq!(fixture.multi.failed_profile_count(), 0);
    }

    #[test]
    fn the_wait_before_a_suspended_profile_is_tried_again_grows_to_thirty_minutes() {
        let waits: Vec<u64> = (0..5)
            .map(|attempts| suspended_profile_retry_delay(attempts).as_secs())
            .collect();
        assert_eq!(waits, vec![60, 300, 1_800, 1_800, 1_800]);
    }

    #[test]
    fn shared_workgate_caps_bound_total_in_flight_work_across_profiles() {
        // Budget isolation: two busy profiles share ONE daemon-
        // level workgate: combined admissions never exceed the caps a
        // single profile would get.
        let mut fixture = MultiFixture::new(&[
            ("busy-a", SyncMode::TwoWay, false),
            ("busy-b", SyncMode::TwoWay, false),
        ]);
        fixture.tick(6_000); // baseline + startup reconciles

        for id in ["busy-a", "busy-b"] {
            let local = fixture.local_roots[id].clone();
            for index in 0..6 {
                let path = local.join(format!("f-{index}.txt"));
                std::fs::write(&path, b"x").expect("seed");
                fixture.record_local_event(id, &path, WatchEventKind::Created);
            }
        }

        // One ingest tick: both profiles stabilize + enqueue + admit.
        fixture.tick(6_000);
        let snapshot = {
            let runtime = fixture.multi.runtime_for("busy-a").expect("runtime");
            runtime.app().workgate_snapshot()
        };
        let total_active = snapshot.active_planner_workers
            + snapshot.active_hash_workers
            + snapshot.active_uploads
            + snapshot.active_downloads;
        let cap_budget = snapshot.caps.planner_workers
            + snapshot.caps.hash_workers
            + snapshot.caps.upload_concurrency
            + snapshot.caps.download_concurrency;
        assert!(
            total_active <= cap_budget,
            "shared workgate must bound combined in-flight work: {total_active} > {cap_budget}"
        );

        // And everything still converges.
        fixture.converge(24);
        for id in ["busy-a", "busy-b"] {
            for index in 0..6 {
                assert!(
                    fixture.cloud_roots[id]
                        .join(format!("f-{index}.txt"))
                        .exists(),
                    "{id} f-{index} must upload"
                );
            }
        }
    }

    #[test]
    fn external_control_broadcasts_to_every_profile() {
        let mut fixture = MultiFixture::new(&[
            ("one", SyncMode::TwoWay, false),
            ("two", SyncMode::TwoWay, false),
        ]);
        let control = Arc::new(RuntimeControl::new());
        fixture.multi.attach_control(control.clone());
        fixture.tick(6_000);

        control.request_pause();
        fixture.tick(250);
        for id in ["one", "two"] {
            let runtime = fixture.multi.runtime_for(id).expect("runtime");
            assert_eq!(
                runtime.app().snapshot().run_state,
                RunState::Paused,
                "profile {id} must observe the daemon-wide pause"
            );
        }

        control.request_resume();
        fixture.tick(250);
        for id in ["one", "two"] {
            let runtime = fixture.multi.runtime_for(id).expect("runtime");
            assert_eq!(runtime.app().snapshot().run_state, RunState::Running);
        }
    }

    #[test]
    fn remote_changes_flow_per_profile_through_their_own_feeds() {
        // Multi-provider fan-out: remote changes in one profile's
        // cloud only land in that profile's local root.
        let mut fixture = MultiFixture::new(&[
            ("left", SyncMode::TwoWay, false),
            ("right", SyncMode::TwoWay, false),
        ]);
        fixture.tick(6_000); // baseline both feeds

        std::fs::write(
            fixture.cloud_roots["left"].join("inbound.txt"),
            b"left only",
        )
        .expect("seed left cloud");
        let left_feed = fixture.feeds["left"].clone();
        left_feed.emit_created(
            fixture.cloud_roots["left"].join("inbound.txt"),
            timestamp_ms(fixture.now_ms),
        );

        fixture.converge(16);

        assert_eq!(
            std::fs::read(fixture.local_roots["left"].join("inbound.txt")).expect("left local"),
            b"left only"
        );
        assert!(
            !fixture.local_roots["right"].join("inbound.txt").exists(),
            "remote changes must stay inside their profile"
        );
    }

    /// The yes of a user before the daemon looks, as a command records it:
    /// it looks at the folder that the mirror copies from.
    fn confirm_the_mirror(temp: &TempDir, config_path: &Path, clock: &ManualClock) {
        confirm_the_mirror_of("home", temp, config_path, clock);
    }

    fn confirm_the_mirror_of(id: &str, temp: &TempDir, config_path: &Path, clock: &ManualClock) {
        use crate::clock::Clock as _;
        let load = vapor_shared::config::load_from(config_path);
        let profile = crate::profiles::resolve_profile_set(&load)
            .profiles
            .into_iter()
            .find(|profile| profile.id == id)
            .expect("the profile");
        let database = temp
            .path()
            .join(format!("state/profiles/{id}/vapor.sqlite"));
        std::fs::create_dir_all(database.parent().expect("parent")).expect("state");
        record_a_yes(
            &mut DurableStateDb::open(&database).expect("open"),
            profile.scope.sync_mode,
            &vapor_shared::paths::canonicalize_ahead(
                profile.scope.local_root.as_deref().expect("local"),
            ),
            &profile.scope.cloud_root,
            &EventPathFilterOptions::from_config(&load.config),
            clock.now_system(),
        );
    }

    /// The yes to a mirror as a command records it: with what a look at the
    /// folder that the mirror copies from finds now. When nothing in it syncs, this is
    /// the yes of a caller that does not name what the user read.
    fn record_a_yes(
        database: &mut DurableStateDb,
        mode: SyncMode,
        local_root: &Path,
        cloud_root: &str,
        rules: &EventPathFilterOptions,
        now: SystemTime,
    ) {
        use crate::one_way;
        let look = || {
            crate::mirror_source::look_for_a_yes(
                mode,
                local_root,
                Some(Path::new(cloud_root)),
                rules,
                || panic!("the cloud is a folder on this device"),
            )
        };
        let record = |database: &mut DurableStateDb| {
            one_way::acknowledge(database, mode, local_root, "filesystem", cloud_root, now)
        };
        let yes = one_way::take_a_yes(
            database,
            one_way::MirrorRoots {
                mode,
                local_root,
                provider: "filesystem",
                cloud_root,
            },
            one_way::Read::BeforeTheProfile(None),
            &mut || look(),
            now,
            record,
        );
        if yes.expect("taken") == one_way::Yes::HasAnotherText {
            let mirror = one_way::fingerprint(mode, local_root, "filesystem", cloud_root);
            let found = look().expect("a folder");
            one_way::keep_the_confirmed_source(database, &mirror, found.for_a_yes(), now)
                .expect("kept");
            record(database).expect("the yes");
        }
    }

    /// A daemon with one profile, `home`, whose folders the test
    /// changes in `vapor.json` while the daemon runs, as an editor or
    /// `vapor profiles set` does.
    struct ChangingProfile {
        temp: TempDir,
        clock: Arc<ManualClock>,
        config_path: PathBuf,
        multi: MultiProfileRuntime,
        edits: u64,
    }

    impl ChangingProfile {
        fn config(root: &Path, local: &str, cloud: &str, mode: &str) -> String {
            serde_json::json!({ "profiles": [{
                "id": "home",
                "localRoot": root.join(local),
                "cloudRoot": root.join(cloud),
                "syncMode": mode,
            }] })
            .to_string()
        }

        /// The profile on the folders `local` and `cloud`, with the
        /// file `first.txt` synced between them.
        fn with_one_synced_file(local: &str, cloud: &str) -> Self {
            let temp = TempDir::new().expect("temp dir");
            let clock = Arc::new(ManualClock::at_now());
            let config_path = temp.path().join("vapor.json");
            std::fs::create_dir_all(temp.path().join(local)).expect("local folder");
            std::fs::write(temp.path().join(local).join("first.txt"), b"first")
                .expect("a file to sync");
            std::fs::write(
                &config_path,
                Self::config(temp.path(), local, cloud, "two-way"),
            )
            .expect("seed config");
            let multi = daemon_from_config(&temp, &config_path, clock.clone());
            let mut profile = Self {
                temp,
                clock,
                config_path,
                multi,
                edits: 0,
            };
            assert!(
                profile.tick_until(|profile| {
                    profile.path(cloud).join("first.txt").is_file()
                        && profile
                            .database()
                            .sync_index(&profile.indexed(local, "first.txt"))
                            .expect("index")
                            .is_some()
                }),
                "the first file syncs"
            );
            profile
        }

        /// The profile on the folders `local` and `cloud` in `mode`,
        /// composed and not ticked yet. The user confirmed the mode. Of
        /// the two folders only those in `there` exist, each with the
        /// file `<folder>.txt`.
        fn at_its_first_contact(local: &str, cloud: &str, mode: &str, there: &[&str]) -> Self {
            let temp = TempDir::new().expect("temp dir");
            for folder in there {
                std::fs::create_dir_all(temp.path().join(folder)).expect("folder");
                std::fs::write(
                    temp.path().join(folder).join(format!("{folder}.txt")),
                    b"kept",
                )
                .expect("its file");
            }
            let config = Self::config(temp.path(), local, cloud, mode);
            Self::composed(temp, &config, true)
        }

        fn composed(temp: TempDir, config: &str, confirmed: bool) -> Self {
            let clock = Arc::new(ManualClock::at_now());
            let config_path = temp.path().join("vapor.json");
            std::fs::write(&config_path, config).expect("seed config");
            if confirmed {
                confirm_the_mirror(&temp, &config_path, &clock);
            }
            let multi = daemon_from_config(&temp, &config_path, clock.clone());
            Self {
                temp,
                clock,
                config_path,
                multi,
                edits: 0,
            }
        }

        fn restart(&mut self) {
            self.multi = daemon_from_config(&self.temp, &self.config_path, self.clock.clone());
        }

        fn path(&self, name: &str) -> PathBuf {
            self.temp.path().join(name)
        }

        /// A path of the profile as the sync index and the queue hold
        /// it: under the folder with its links resolved.
        fn indexed(&self, folder: &str, name: &str) -> PathBuf {
            vapor_shared::paths::canonicalize(&self.path(folder))
                .expect("canonical")
                .join(name)
        }

        /// Writes the folders of the profile to the file, and lets the
        /// daemon read it.
        fn set_folders(&mut self, local: &str, cloud: &str) {
            self.set(local, cloud, "two-way");
        }

        fn set(&mut self, local: &str, cloud: &str, mode: &str) {
            self.write(&Self::config(self.temp.path(), local, cloud, mode));
            self.tick();
        }

        /// Writes the file. The daemon did not read it yet.
        fn write(&mut self, contents: &str) {
            self.edits += 1;
            rewrite_config(&self.config_path, contents, self.edits * 5);
        }

        /// The file `notes` in the local folder and a folder of that
        /// name in the cloud folder, with the question about them open.
        fn ask_about_a_file_against_a_folder(&mut self, local: &str, cloud: &str) {
            std::fs::create_dir_all(self.path(cloud).join("notes")).expect("a cloud folder");
            std::fs::write(self.path(cloud).join("notes/inner.txt"), b"inner").expect("its file");
            self.queue_an_upload(local, "notes");
            assert!(
                self.tick_until(|profile| profile.asks("type-mismatch (?)")),
                "{:?}",
                self.open_questions()
            );
        }

        fn tick(&mut self) {
            self.tick_after(Duration::from_secs(6));
        }

        fn tick_after(&mut self, wait: Duration) {
            use crate::clock::Clock as _;
            self.clock.advance(wait);
            self.clock.advance_system(wait);
            self.multi.tick_all(self.clock.now_system());
        }

        fn tick_until(&mut self, done: impl FnMut(&mut Self) -> bool) -> bool {
            passes_until(self, 80, Self::tick, done)
        }

        /// Ticks that come one millisecond after each other, as in a
        /// daemon that has much to do.
        fn tick_fast_until(&mut self, done: impl FnMut(&mut Self) -> bool) -> bool {
            passes_until(
                self,
                80,
                |profile| profile.tick_after(Duration::from_millis(1)),
                done,
            )
        }

        fn runs_in(&self, mode: SyncMode) -> bool {
            self.multi
                .profile_summaries()
                .iter()
                .any(|profile| profile.sync_mode == mode)
        }

        /// Gives the daemon a control, as the bootstrap does.
        fn attach_control(&mut self) -> Arc<RuntimeControl> {
            let control = Arc::new(RuntimeControl::new());
            self.multi.attach_control(control.clone());
            control
        }

        /// A confirmed `pull-only` profile that is in step and does no
        /// work, with the file `cloud.txt` on both sides.
        fn a_mirror_at_rest() -> (Self, Arc<RuntimeControl>) {
            let mut profile =
                Self::at_its_first_contact("home", "cloud", "pull-only", &["home", "cloud"]);
            let control = profile.attach_control();
            assert!(
                profile.tick_until(|profile| {
                    profile.path("home/cloud.txt").is_file()
                        && profile.runs()
                        && profile.database().queue_depth().expect("queue") == 0
                }),
                "{:?}",
                profile.open_questions()
            );
            (profile, control)
        }

        /// An edit of `cloud.txt` on this device, with the work of a
        /// `pull-only` mirror for it in the queue: a download over it.
        fn edit_what_the_mirror_takes_back(&self) {
            use crate::clock::Clock as _;
            std::fs::write(self.path("home/cloud.txt"), b"the edit").expect("edit");
            self.database()
                .enqueue_intent(
                    &self.indexed("home", "cloud.txt"),
                    crate::event_intents::PendingIntentKind::Download,
                    self.clock.now_system(),
                )
                .expect("intent");
        }

        fn has_the_edit(&self, side: &str) -> bool {
            self.read(&format!("{side}/cloud.txt")).as_deref() == Some(&b"the edit"[..])
        }

        /// Whether the edit comes to the cloud and stays here.
        fn syncs_the_edit(&mut self) -> bool {
            self.tick_until(|profile| profile.has_the_edit("cloud")) && self.has_the_edit("home")
        }

        /// A second handle on the state database of the profile, as a
        /// command of the CLI opens one.
        fn database(&self) -> DurableStateDb {
            DurableStateDb::open(self.path("state/profiles/home/vapor.sqlite")).expect("open")
        }

        fn open_questions(&self) -> Vec<String> {
            self.database()
                .decisions(false)
                .expect("decisions")
                .into_iter()
                .map(|decision| {
                    format!(
                        "{} ({})",
                        decision.kind,
                        decision.evidence["side"].as_str().unwrap_or("?")
                    )
                })
                .collect()
        }

        fn asks(&self, question: &str) -> bool {
            self.open_questions() == [question]
        }

        fn answer(&self, kind: &str, choice: &str) {
            use crate::clock::Clock as _;
            let mut database = self.database();
            let decision = database
                .decisions(false)
                .expect("decisions")
                .into_iter()
                .find(|decision| decision.kind == kind)
                .expect("the question is open");
            database
                .resolve_decision(decision.id, choice, self.clock.now_system())
                .expect("resolve");
        }

        fn runs(&self) -> bool {
            self.multi.profile_summaries()[0].run_state == RunState::Running
        }

        /// What the status says of the profile.
        fn reason(&mut self) -> String {
            let runtime = self.multi.runtime_for("home").expect("the profile");
            runtime.app().snapshot().reason.clone()
        }

        /// A file in `folder` with an upload of it in the queue, as a
        /// change that the profile had not sent yet.
        fn queue_an_upload(&self, folder: &str, name: &str) -> PathBuf {
            use crate::clock::Clock as _;
            std::fs::write(self.path(folder).join(name), b"not sent yet").expect("file");
            let path = self.indexed(folder, name);
            self.database()
                .enqueue_intent(
                    &path,
                    crate::event_intents::PendingIntentKind::Upload,
                    self.clock.now_system(),
                )
                .expect("intent");
            path
        }

        /// Asserts that no intent failed and that nothing of `folder`
        /// is left in the index or in the queue.
        fn holds_nothing_of(&self, folder: &str) {
            let database = self.database();
            assert_eq!(
                database.failed_depth().expect("failed"),
                0,
                "an intent failed"
            );
            let folder = vapor_shared::paths::canonicalize(&self.path(folder)).expect("canonical");
            assert!(
                !database.sync_index_has_rows_under(&folder).expect("index"),
                "the index still names {}",
                folder.display()
            );
            assert_eq!(
                database.intents_under(&folder, -1).expect("queue"),
                0,
                "the queue still names {}",
                folder.display()
            );
        }

        fn read(&self, name: &str) -> Option<Vec<u8>> {
            std::fs::read(self.path(name)).ok()
        }
    }

    /// The user ends a mirror to keep an edit. No look at the settings
    /// is due by the clock when the work comes.
    #[test]
    fn a_mirror_that_the_user_ended_takes_no_edit_whatever_starts_the_work() {
        let mut lost = Vec::new();
        for case in ["no pause", "resume", "resume of the profile"] {
            let (mut profile, control) = ChangingProfile::a_mirror_at_rest();
            if case != "no pause" {
                control.request_pause();
                profile.tick();
                assert!(!profile.runs(), "{case}");
            }
            profile.edit_what_the_mirror_takes_back();
            let two_way = ChangingProfile::config(profile.temp.path(), "home", "cloud", "two-way");
            profile.write(&two_way);
            match case {
                "resume" => control.request_resume(),
                "resume of the profile" => {
                    control.request_for_profile("home", ControlRequest::Resume);
                }
                _ => {}
            }
            profile.tick_fast_until(|profile| {
                profile.runs_in(SyncMode::TwoWay) || !profile.has_the_edit("home")
            });
            if !profile.has_the_edit("home") {
                lost.push(case);
                continue;
            }
            assert!(
                profile.syncs_the_edit(),
                "{case}: {:?}",
                profile.open_questions()
            );
        }
        assert_eq!(lost, Vec::<&str>::new(), "the mirror overwrote the edit");
    }

    /// A writer empties `vapor.json` and then writes it. A resume that
    /// comes in between waits for what the file says.
    #[test]
    fn a_resume_while_the_settings_are_written_waits_for_them() {
        let (mut profile, control) = ChangingProfile::a_mirror_at_rest();
        control.request_pause();
        profile.tick();
        profile.edit_what_the_mirror_takes_back();

        profile.write("");
        control.request_resume();
        for _ in 0..20 {
            profile.tick_after(Duration::from_millis(10));
            assert!(
                profile.runs_in(SyncMode::PullOnly) && !profile.runs(),
                "the profile stays, and stays paused"
            );
        }
        let two_way = ChangingProfile::config(profile.temp.path(), "home", "cloud", "two-way");
        profile.write(&two_way);
        assert!(profile.tick_fast_until(|profile| profile.runs_in(SyncMode::TwoWay)));
        assert!(profile.syncs_the_edit(), "{:?}", profile.open_questions());
        assert!(profile.runs(), "the resume reached the new runtime");
    }

    /// The same for a profile that waits for its folder: the folder comes
    /// back in the moment in which the file is empty.
    #[test]
    fn a_profile_is_not_composed_while_the_settings_are_written() {
        let (mut profile, _) = ChangingProfile::a_mirror_at_rest();
        profile.edit_what_the_mirror_takes_back();
        std::fs::rename(profile.path("home"), profile.path("away")).expect("unplug");
        profile.restart();
        let control = profile.attach_control();
        control.request_pause();
        profile.tick();

        profile.write("");
        control.request_resume();
        std::fs::rename(profile.path("away"), profile.path("home")).expect("plug in");
        profile.tick_after(Duration::from_secs(60));
        for _ in 0..20 {
            profile.tick_after(Duration::from_millis(10));
            assert!(!profile.runs(), "the mirror of before starts");
        }
        let two_way = ChangingProfile::config(profile.temp.path(), "home", "cloud", "two-way");
        profile.write(&two_way);
        assert!(profile.syncs_the_edit(), "{:?}", profile.open_questions());
        assert!(profile.runs_in(SyncMode::TwoWay) && profile.runs());
    }

    /// A file that waits to go up, and a new rule that hides it.
    #[test]
    fn a_file_that_a_new_rule_hides_stays_on_the_device_whatever_starts_the_work() {
        let mut leaked = Vec::new();
        for case in ["no request", "resume", "reconcile"] {
            let mut profile = ChangingProfile::with_one_synced_file("home", "cloud");
            let control = profile.attach_control();
            assert!(
                profile.tick_until(|profile| {
                    profile.database().queue_depth().expect("queue") == 0
                }),
                "the first scan ends"
            );
            if case == "resume" {
                control.request_pause();
                profile.tick();
            }
            if case == "reconcile" {
                std::fs::write(profile.path("home/private.txt"), b"hidden").expect("file");
            } else {
                profile.queue_an_upload("home", "private.txt");
            }
            let mut config: serde_json::Value = serde_json::from_str(&ChangingProfile::config(
                profile.temp.path(),
                "home",
                "cloud",
                "two-way",
            ))
            .expect("json");
            config["postIgnoreRules"] = serde_json::json!(["private.txt"]);
            profile.write(&config.to_string());
            match case {
                "resume" => control.request_resume(),
                "reconcile" => control.request_reconcile(),
                _ => {}
            }
            let before = profile.multi.config_generation;
            profile.tick_fast_until(|profile| {
                profile.multi.config_generation != before
                    || profile.path("cloud/private.txt").exists()
            });
            // The profile works on: a file that no rule hides syncs.
            profile.queue_an_upload("home", "open.txt");
            assert!(
                profile.tick_until(|profile| {
                    profile.path("cloud/open.txt").is_file()
                        && profile.database().queue_depth().expect("queue") == 0
                }),
                "{case}"
            );
            if profile.path("cloud/private.txt").exists() {
                leaked.push(case);
            }
        }
        assert_eq!(
            leaked,
            Vec::<&str>::new(),
            "a hidden file went to the cloud"
        );
    }

    #[test]
    fn a_cloud_folder_that_the_user_set_and_that_does_not_exist_is_made_with_no_question() {
        let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");

        // An edit of `vapor.json` by hand: another cloud folder, and no
        // folder is at that path. It is a first contact: the folder is
        // made, adopted, and filled from the device.
        profile.set_folders("home", "cloud-b");
        assert!(
            profile.tick_until(|profile| profile.path("cloud-b/first.txt").is_file()),
            "questions: {:?}",
            profile.open_questions()
        );
        assert!(profile.open_questions().is_empty(), "no question opens");
        assert!(profile.runs());
        assert!(
            profile
                .path("cloud-b")
                .join(constants::provider::ROOT_MARKER_FILE_NAME)
                .is_file(),
            "the new folder is adopted"
        );
        // Nothing is deleted on either side, the folder before included.
        assert_eq!(
            profile.read("home/first.txt").as_deref(),
            Some(&b"first"[..])
        );
        assert_eq!(
            profile.read("cloud-a/first.txt").as_deref(),
            Some(&b"first"[..])
        );
        assert_eq!(profile.database().failed_depth().expect("failed"), 0);

        // The new folder is the adopted root from here on. When it goes
        // missing, the profile waits for it and does not make it again.
        std::fs::remove_dir_all(profile.path("cloud-b")).expect("the cloud folder goes");
        assert!(profile.tick_until(|profile| profile.asks("root-missing (cloud)")));
        for _ in 0..10 {
            profile.tick();
        }
        assert!(
            !profile.path("cloud-b").exists(),
            "an adopted root is never made again"
        );
        assert!(profile.path("home/first.txt").is_file());
    }

    #[test]
    fn a_new_cloud_folder_path_is_made_in_two_way_and_push_only_and_asks_in_pull_only() {
        let one_way = |profile: &ChangingProfile| {
            profile
                .open_questions()
                .iter()
                .any(|question| question.starts_with(crate::one_way::DECISION_KIND))
        };
        for (mode, made) in [("two-way", true), ("push-only", true), ("pull-only", false)] {
            let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
            if mode != "two-way" {
                profile.set("home", "cloud-a", mode);
                assert!(profile.tick_until(|profile| one_way(profile)), "{mode}");
                profile.answer(crate::one_way::DECISION_KIND, crate::one_way::OPTION_ENABLE);
                assert!(profile.tick_until(|profile| profile.runs()), "{mode}");
            }

            profile.set("home", "cloud-b", mode);
            if !made {
                // The folder would be an empty source of truth, and the
                // mirror would empty the device after one confirmation.
                // So a `pull-only` profile makes none: it waits and
                // asks, as for a root that is missing.
                assert!(
                    profile.tick_until(|profile| profile
                        .open_questions()
                        .contains(&"root-missing (cloud)".to_string())),
                    "{mode}: {:?}",
                    profile.open_questions()
                );
                for _ in 0..10 {
                    profile.tick();
                }
                assert!(!profile.path("cloud-b").exists(), "{mode}");
                assert!(profile.path("home/first.txt").is_file(), "{mode}");
                continue;
            }
            assert!(
                profile.tick_until(|profile| profile.path("cloud-b").is_dir()),
                "{mode}: {:?}",
                profile.open_questions()
            );
            if mode != "two-way" {
                // Another pair of folders is another mirror: the
                // warning of the mode asks again, and nothing syncs
                // before the user confirms it.
                assert!(profile.tick_until(|profile| one_way(profile)), "{mode}");
                assert!(!profile.path("cloud-b/first.txt").exists(), "{mode}");
                profile.answer(crate::one_way::DECISION_KIND, crate::one_way::OPTION_ENABLE);
            }
            assert!(
                profile.tick_until(|profile| profile.path("cloud-b/first.txt").is_file()),
                "{mode}: {:?}",
                profile.open_questions()
            );
            assert!(profile.open_questions().is_empty(), "{mode}");
            assert!(profile.path("home/first.txt").is_file(), "{mode}");
            assert!(profile.path("cloud-a/first.txt").is_file(), "{mode}");
        }
    }

    /// Ticks for a minute and asserts that `profile` waits for the folder
    /// `source` of `side`: nobody made it, `kept` is where it was, and
    /// the one question has no answer. Gives the id of the question.
    fn waits_for_the_source(
        profile: &mut ChangingProfile,
        side: &str,
        source: &str,
        kept: &str,
    ) -> i64 {
        for _ in 0..10 {
            profile.tick();
        }
        assert!(!profile.path(source).exists(), "Vapor made {source}");
        assert!(profile.path(kept).is_file(), "{kept} is gone");
        assert!(
            profile.asks(&format!("root-missing ({side})")),
            "{:?}",
            profile.open_questions()
        );
        let question = profile
            .database()
            .decisions(false)
            .expect("decisions")
            .remove(0);
        assert_eq!(question.options, vec![], "the question offers an answer");
        assert!(!profile.runs());
        question.id
    }

    const ASKS_FOR_THE_MIRROR: &str = "one-way-mode (?)";

    /// An empty folder at the path that a mirror copies from would empty
    /// the other side, so Vapor makes none, also where the user confirmed
    /// the mirror before anybody saw that the folder is not there.
    #[test]
    fn a_mirror_waits_at_its_first_contact_for_the_folder_that_it_copies_from() {
        for (mode, side, source, target) in [
            ("push-only", "local", "home", "cloud"),
            ("pull-only", "cloud", "cloud", "home"),
        ] {
            let mut profile =
                ChangingProfile::at_its_first_contact("home", "cloud", mode, &[target]);
            let kept = format!("{target}/{target}.txt");
            let asked = waits_for_the_source(&mut profile, side, source, &kept);
            let reason = profile.reason();
            assert!(
                reason.contains("Otherwise Vapor asks you first"),
                "{mode}: the status says what comes next: {reason:?}"
            );

            profile.restart();
            assert_eq!(
                waits_for_the_source(&mut profile, side, source, &kept),
                asked,
                "{mode}: a restart asks no second question"
            );

            // A yes that another surface records while the folder is not
            // there is for no folder that the user could see. It ends
            // when the folder comes, also with a restart in between.
            confirm_the_mirror(&profile.temp, &profile.config_path, &profile.clock);
            profile.restart();
            std::fs::create_dir_all(profile.path(source)).expect("the folder comes");
            std::fs::write(profile.path(source).join("theirs.txt"), b"theirs").expect("its file");
            assert!(
                profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)),
                "{mode}: {:?}",
                profile.open_questions()
            );
            for _ in 0..10 {
                profile.tick();
            }
            assert!(
                profile.path(&kept).is_file(),
                "{mode}: before the user confirmed it, the mirror ran"
            );

            profile.answer(crate::one_way::DECISION_KIND, crate::one_way::OPTION_ENABLE);
            assert!(
                profile.tick_until(|profile| {
                    profile.path(target).join("theirs.txt").is_file()
                        && !profile.path(&kept).exists()
                }),
                "{mode}: the mirror runs: {:?}",
                profile.open_questions()
            );
            assert!(profile.open_questions().is_empty(), "{mode}");
        }
    }

    /// The daemon composes a new mirror before anybody looked into the
    /// folder that it copies from, as after an edit of `vapor.json`. The
    /// question says what is in the folder, so it comes after the look.
    #[test]
    fn a_new_mirror_asks_one_question_and_not_before_it_looked_into_its_source() {
        for (mode, source, target) in [
            ("push-only", "home", "cloud"),
            ("pull-only", "cloud", "home"),
        ] {
            for (is_empty, reason) in [(true, Some("nothing-syncs")), (false, None)] {
                let row = format!("{mode}, {reason:?}");
                let temp = TempDir::new().expect("temp dir");
                for folder in [source, target] {
                    std::fs::create_dir_all(temp.path().join(folder)).expect("folder");
                }
                std::fs::write(temp.path().join(target).join("kept.txt"), b"kept").expect("file");
                if !is_empty {
                    std::fs::write(temp.path().join(source).join("new.txt"), b"new").expect("file");
                }
                let config = ChangingProfile::config(temp.path(), "home", "cloud", mode);
                let mut profile = ChangingProfile::composed(temp, &config, false);
                assert_eq!(
                    profile.open_questions(),
                    Vec::<String>::new(),
                    "{row}: it asked before the first look"
                );

                assert!(
                    profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)),
                    "{row}: {:?}",
                    profile.open_questions()
                );
                for _ in 0..10 {
                    profile.tick();
                }
                let asked = profile.database().decisions(false).expect("decisions");
                // A question that went before keeps its number.
                assert_eq!(asked[0].id, 1, "{row}: another question came first");
                assert_eq!(asked[0].evidence["asksAgain"].as_str(), reason, "{row}");
                assert!(profile.path(target).join("kept.txt").is_file(), "{row}");

                profile.answer(crate::one_way::DECISION_KIND, crate::one_way::OPTION_ENABLE);
                assert!(
                    profile.tick_until(|profile| {
                        !profile.path(target).join("kept.txt").exists()
                            && profile.path(target).join("new.txt").exists() != is_empty
                    }),
                    "{row}: the mirror runs: {}",
                    profile.reason()
                );
                assert!(profile.open_questions().is_empty(), "{row}");
            }
        }
    }

    /// The disk of the folder leaves after the daemon composed the
    /// profile on it, and before a worker looked at it.
    #[test]
    fn a_mirror_does_not_make_a_local_folder_that_left_before_the_first_look() {
        let mut profile =
            ChangingProfile::at_its_first_contact("home", "cloud", "push-only", &["home", "cloud"]);
        std::fs::rename(profile.path("home"), profile.path("away")).expect("unplug");
        waits_for_the_source(&mut profile, "local", "home", "cloud/cloud.txt");

        // It is the folder that the user confirmed.
        std::fs::rename(profile.path("away"), profile.path("home")).expect("plug in");
        assert!(
            profile.tick_until(|profile| profile.path("cloud/home.txt").is_file()),
            "{:?}",
            profile.open_questions()
        );
        assert!(profile.open_questions().is_empty());
    }

    #[test]
    fn a_mirror_that_waits_for_its_local_folder_follows_a_change_of_the_profile() {
        // The user corrects the path. The folder that is there is
        // another mirror than the one confirmed.
        let mut profile =
            ChangingProfile::at_its_first_contact("hme", "cloud", "push-only", &["home", "cloud"]);
        waits_for_the_source(&mut profile, "local", "hme", "cloud/cloud.txt");
        profile.set("home", "cloud", "push-only");
        assert!(
            profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)),
            "{:?}",
            profile.open_questions()
        );
        assert!(profile.path("cloud/cloud.txt").is_file());
        assert!(!profile.path("hme").exists());

        // In a mode where the cloud fills the folder, Vapor makes it.
        for mode in ["two-way", "pull-only"] {
            let mut profile =
                ChangingProfile::at_its_first_contact("home", "cloud", "push-only", &["cloud"]);
            waits_for_the_source(&mut profile, "local", "home", "cloud/cloud.txt");
            profile.set("home", "cloud", mode);
            if mode != "two-way" {
                assert!(profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)));
                profile.answer(crate::one_way::DECISION_KIND, crate::one_way::OPTION_ENABLE);
            }
            assert!(
                profile.tick_until(|profile| profile.path("home/cloud.txt").is_file()),
                "{mode}: {:?}",
                profile.open_questions()
            );
            assert!(profile.open_questions().is_empty(), "{mode}");
        }
    }

    /// A `two-way` profile waits for a folder that the system does not
    /// let Vapor make. The user changes the mode, and then the system
    /// would let Vapor make it.
    #[cfg(unix)]
    #[test]
    fn a_change_to_push_only_ends_the_tries_to_make_the_local_folder() {
        let temp = TempDir::new().expect("temp dir");
        for folder in ["locked", "cloud"] {
            std::fs::create_dir_all(temp.path().join(folder)).expect("folder");
        }
        std::fs::write(temp.path().join("cloud/cloud.txt"), b"kept").expect("cloud file");
        if !refuse_new_folders_in(&temp.path().join("locked")) {
            return;
        }
        let config = ChangingProfile::config(temp.path(), "locked/home", "cloud", "two-way");
        let mut profile = ChangingProfile::composed(temp, &config, false);
        for _ in 0..5 {
            profile.tick();
        }
        let reason = profile.reason();
        assert!(reason.contains("permission denied"), "{reason:?}");
        profile.set("locked/home", "cloud", "push-only");
        permit_new_folders_in(&profile.path("locked"));
        waits_for_the_source(&mut profile, "local", "locked/home", "cloud/cloud.txt");
    }

    /// The same profile on a folder that nobody lets Vapor make: the
    /// question about the source of the mirror goes with the mode, and
    /// the status names the cause of now.
    #[cfg(unix)]
    #[test]
    fn a_change_to_two_way_withdraws_the_question_about_the_source() {
        let temp = TempDir::new().expect("temp dir");
        for folder in ["locked", "cloud"] {
            std::fs::create_dir_all(temp.path().join(folder)).expect("folder");
        }
        std::fs::write(temp.path().join("cloud/cloud.txt"), b"kept").expect("cloud file");
        if !refuse_new_folders_in(&temp.path().join("locked")) {
            return;
        }
        let config = ChangingProfile::config(temp.path(), "locked/home", "cloud", "push-only");
        let mut profile = ChangingProfile::composed(temp, &config, false);
        waits_for_the_source(&mut profile, "local", "locked/home", "cloud/cloud.txt");
        profile.set("locked/home", "cloud", "two-way");
        for _ in 0..5 {
            profile.tick();
        }
        let reason = profile.reason();
        assert!(reason.contains("permission denied"), "{reason:?}");
        assert_eq!(profile.open_questions(), Vec::<String>::new());
        permit_new_folders_in(&profile.path("locked"));
        assert!(profile.tick_until(|profile| profile.path("locked/home/cloud.txt").is_file()));
    }

    /// The profile leaves the mirror while its folder is missing, and
    /// comes back to it when the folder is there. The question that a
    /// command opened for that return is the only one.
    #[test]
    fn a_return_to_a_mirror_that_waited_for_its_source_asks_one_time() {
        let mut profile =
            ChangingProfile::at_its_first_contact("home", "cloud", "push-only", &["cloud"]);
        waits_for_the_source(&mut profile, "local", "home", "cloud/cloud.txt");
        profile.set("home", "cloud", "two-way");
        assert!(profile.tick_until(|profile| profile.path("home/cloud.txt").is_file()));

        profile.write(&ChangingProfile::config(
            profile.temp.path(),
            "home",
            "cloud",
            "push-only",
        ));
        let asked = {
            use crate::clock::Clock as _;
            crate::one_way::ask(
                &mut profile.database(),
                SyncMode::PushOnly,
                &vapor_shared::paths::canonicalize(&profile.path("home")).expect("canonical"),
                "filesystem",
                &profile.path("cloud").display().to_string(),
                profile.clock.now_system(),
            )
            .expect("ask")
            .expect("a question")
            .question
            .id
        };
        for _ in 0..10 {
            profile.tick();
        }
        let open: Vec<i64> = profile
            .database()
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .map(|decision| decision.id)
            .collect();
        assert_eq!(open, [asked]);
    }

    /// A folder that the system does not show is not a folder that is
    /// missing: the user confirmed the mirror for it, and the mirror runs
    /// when the system lets Vapor in.
    #[cfg(unix)]
    #[test]
    fn a_source_that_the_system_does_not_show_keeps_the_confirmation() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp dir");
        for folder in ["closed/home", "cloud"] {
            std::fs::create_dir_all(temp.path().join(folder)).expect("folder");
        }
        std::fs::write(temp.path().join("closed/home/mine.txt"), b"mine").expect("file");
        std::fs::write(temp.path().join("cloud/extra.txt"), b"extra").expect("cloud file");
        let config = ChangingProfile::config(temp.path(), "closed/home", "cloud", "push-only");
        let config_path = temp.path().join("vapor.json");
        std::fs::write(&config_path, &config).expect("config");
        confirm_the_mirror(&temp, &config_path, &ManualClock::at_now());
        let closed = temp.path().join("closed");
        let set_mode = |mode| {
            std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(mode)).expect("mode")
        };
        set_mode(0o000);
        if closed.join("home").is_dir() {
            // Permissions do not stop this user.
            set_mode(0o755);
            return;
        }
        let mut profile = ChangingProfile::composed(temp, &config, false);
        for _ in 0..5 {
            profile.tick();
        }
        let reason = profile.reason();
        let asked = profile.open_questions();
        set_mode(0o755);
        assert!(
            !profile.runs() && !reason.contains("is missing"),
            "{reason:?}"
        );
        assert_eq!(asked, Vec::<String>::new());
        assert!(profile.path("cloud/extra.txt").is_file());
        assert!(
            profile.tick_until(|profile| {
                profile.path("cloud/mine.txt").is_file()
                    && !profile.path("cloud/extra.txt").exists()
            }),
            "{:?}",
            profile.open_questions()
        );
    }

    /// The write that adopts the folder that came, and that ends an old
    /// confirmation, fails as on a full drive. The profile holds until
    /// that write lands.
    #[test]
    fn a_failed_write_when_the_source_comes_runs_no_mirror() {
        let mut profile =
            ChangingProfile::at_its_first_contact("home", "cloud", "pull-only", &["home"]);
        waits_for_the_source(&mut profile, "cloud", "cloud", "home/home.txt");
        confirm_the_mirror(&profile.temp, &profile.config_path, &profile.clock);
        for _ in 0..3 {
            profile.tick();
        }
        profile.multi.slots[0].runtime.state_db_mut().fail_writes(
            "INSERT",
            "state_entries",
            &format!("NEW.key = '{}'", constants::state::ONE_WAY_ASKS_AGAIN_KEY),
        );
        std::fs::create_dir_all(profile.path("cloud")).expect("the folder comes");
        std::fs::write(profile.path("cloud/theirs.txt"), b"theirs").expect("its file");
        for _ in 0..15 {
            profile.tick();
        }
        assert!(
            profile.path("home/home.txt").is_file() && !profile.path("home/theirs.txt").exists(),
            "the mirror ran on a confirmation for no folder"
        );

        profile.multi.slots[0]
            .runtime
            .state_db_mut()
            .clear_write_faults();
        assert!(
            profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)),
            "{:?}",
            profile.open_questions()
        );
        assert!(profile.path("home/home.txt").is_file());
    }

    /// The state database of `home` does not open: a file is where its
    /// folder was.
    fn block_the_state_database(root: &Path) {
        let folder = root.join("state/profiles/home");
        std::fs::rename(&folder, root.join("state/aside")).expect("the folder leaves");
        std::fs::write(folder, b"no folder").expect("a file");
    }

    fn free_the_state_database(root: &Path) {
        let folder = root.join("state/profiles/home");
        std::fs::remove_file(&folder).expect("the file goes");
        std::fs::rename(root.join("state/aside"), folder).expect("the folder is back");
    }

    /// What the folder that a mirror copies from holds.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Holds {
        AFile,
        Nothing,
        /// Only a file that a rule hides.
        AHiddenFile,
        /// Only a folder that the system does not list.
        AClosedFolder,
    }

    /// What comes of a yes.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Said {
        Counts,
        HasAnotherText,
        Refused,
        /// The question that the user read is not open any more.
        IsClosed,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum YesTo {
        /// The open question, which the caller names.
        TheQuestion,
        /// The open question, which the caller does not name.
        SomeQuestion,
        /// The question with the number that a person read, which they do not name.
        ANumber,
        ASetup,
    }

    #[derive(Clone, Copy, Debug)]
    enum Step {
        /// The folder with this name is at the path of the source, and the
        /// one that was there is away.
        At(&'static str),
        /// No folder is at the path.
        Away,
        Fill(Holds),
        /// The folder has the marker that another profile wrote.
        Marked,
        /// The volume keeps no creation time for a folder.
        NothingTells,
        /// The daemon starts, and runs as in `Tick`.
        Start,
        /// The daemon runs for a minute, and until it adopted the folder
        /// when one is at the path.
        Tick,
        Yes(Said),
        /// A yes of a caller that does not name the text that the user read.
        YesUnnamed(Said),
        /// A surface asks, and looks into the source for what the question says.
        Asked,
        /// A person reads the open question.
        Reads,
        /// That person answers later, by the number alone.
        YesByTheNumber(Said),
        /// A yes with these steps after its first look.
        YesDuring(&'static [Step], Said),
        /// The same to the question of a setup, which the user read before
        /// the profile was there.
        YesOfASetup(&'static [Step], Said),
        /// A yes while the profile is another mirror than the one of the
        /// question.
        YesOfAnotherMirror(Said),
        /// This folder comes to the path at a moment of the next look.
        SwapInTheLook(&'static str, crate::mirror_source::Moment),
        /// The open question has the words of another build.
        OtherWords,
        /// The state holds no reason for the open question.
        ForgetTheReason,
    }

    #[derive(Clone, Copy, Debug)]
    enum End {
        Runs,
        /// The mirror waits, and its question holds these words.
        Asks(&'static str),
        /// The profile waits for its root.
        Holds,
    }

    /// A mirror, and the folders that come to the path of its source.
    struct TableOfAYes {
        row: String,
        mode: SyncMode,
        source: &'static str,
        /// A file on the other side only: it goes when the mirror runs.
        kept: &'static str,
        now_at: Option<&'static str>,
        /// The number of the question that a person read.
        was_read: Option<i64>,
        profile: Option<ChangingProfile>,
        temp: Option<TempDir>,
    }

    impl TableOfAYes {
        fn new(row: String, mode: SyncMode) -> Self {
            let (source, kept) = match mode {
                SyncMode::PushOnly => ("home", "cloud/kept.txt"),
                _ => ("cloud", "home/kept.txt"),
            };
            let temp = TempDir::new().expect("temp dir");
            let kept_at = temp.path().join(kept);
            std::fs::create_dir_all(kept_at.parent().expect("parent")).expect("folder");
            std::fs::write(kept_at, b"kept").expect("file");
            Self {
                row,
                mode,
                source,
                kept,
                now_at: None,
                was_read: None,
                profile: None,
                temp: Some(temp),
            }
        }

        fn root(&self) -> &Path {
            match (&self.profile, &self.temp) {
                (Some(profile), _) => profile.temp.path(),
                (None, temp) => temp.as_ref().expect("temp dir").path(),
            }
        }

        fn config(&self) -> String {
            ChangingProfile::config(self.root(), "home", "cloud", self.mode.as_config_value())
        }

        fn look(&self) -> Result<crate::mirror_source::SourceLook, crate::mirror_source::NoLook> {
            crate::mirror_source::look_for_a_yes(
                self.mode,
                &self.local_root(),
                Some(&self.root().join("cloud")),
                &EventPathFilterOptions::default(),
                || panic!("the cloud is a folder on this device"),
            )
        }

        fn local_root(&self) -> PathBuf {
            vapor_shared::paths::canonicalize_ahead(&self.root().join("home"))
        }

        fn database(&self) -> DurableStateDb {
            let database = self.root().join("state/profiles/home/vapor.sqlite");
            std::fs::create_dir_all(database.parent().expect("parent")).expect("state");
            DurableStateDb::open(&database).expect("open")
        }

        /// A yes as a command takes it: to the question that is open, or
        /// with `YesTo::ASetup` to the one before the profile was there, which
        /// says what a look found. `after_the_first_look` runs before its write.
        fn says_yes(
            &mut self,
            local_root: &Path,
            to: YesTo,
            after_the_first_look: &'static [Step],
        ) -> Said {
            use crate::one_way;
            let mut database = self.database();
            let asked_for = self.local_root();
            let cloud_root = self.root().join("cloud").display().to_string();
            let mirror = one_way::MirrorRoots {
                mode: self.mode,
                local_root,
                provider: "filesystem",
                cloud_root: &cloud_root,
            };
            let now = SystemTime::now();
            let by_the_number = match to {
                YesTo::ANumber => self.was_read,
                _ => None,
            };
            let question = (to != YesTo::ASetup).then(|| {
                if let Some(number) = by_the_number {
                    let read = database.decision(number).expect("read");
                    return read.expect("a question");
                }
                one_way::ask(
                    &mut database,
                    mirror.mode,
                    &asked_for,
                    mirror.provider,
                    mirror.cloud_root,
                    now,
                )
                .expect("ask")
                .expect("no yes counted yet")
                .question
            });
            if question.as_ref().is_some_and(|asked| !asked.is_open()) {
                return Said::IsClosed;
            }
            let mut after_the_first_look = Some(after_the_first_look);
            let read = match &question {
                Some(asked) => one_way::Read::TheQuestion {
                    asked,
                    is_named: to == YesTo::TheQuestion,
                },
                None => one_way::Read::BeforeTheProfile(
                    (self.look().ok())
                        .and_then(|found| one_way::AsksAgain::for_what_is_in(found.holds)),
                ),
            };
            let taken = one_way::take_a_yes(
                &mut database,
                mirror,
                read,
                &mut || {
                    let found = self.look();
                    for step in after_the_first_look.take().unwrap_or_default() {
                        self.step(*step);
                    }
                    found
                },
                now,
                |database| match &question {
                    Some(question) => database
                        .answer_question(question, one_way::OPTION_ENABLE, None, now)
                        .map(drop),
                    None => one_way::acknowledge(
                        database,
                        mirror.mode,
                        mirror.local_root,
                        mirror.provider,
                        mirror.cloud_root,
                        now,
                    ),
                },
            );
            match taken {
                Ok(one_way::Yes::Counts(())) => Said::Counts,
                Ok(one_way::Yes::HasAnotherText) => Said::HasAnotherText,
                Ok(one_way::Yes::Refused(_)) => Said::Refused,
                Err(crate::state_db::StateDbError::QuestionClosed(_)) => Said::IsClosed,
                Err(error) => panic!("{}: {error:?}", self.row),
            }
        }

        fn step(&mut self, step: Step) {
            let source = self.root().join(self.source);
            match step {
                Step::Away => {
                    if let Some(name) = self.now_at.take() {
                        std::fs::rename(&source, self.root().join(name)).expect("it leaves");
                    }
                }
                Step::At(name) => {
                    self.step(Step::Away);
                    let parked = self.root().join(name);
                    if parked.exists() {
                        std::fs::rename(parked, &source).expect("it is back");
                    } else {
                        crate::root_identity::another_folder_at(&source);
                    }
                    self.now_at = Some(name);
                }
                Step::Fill(holds) => {
                    open_the_folder_in(&source);
                    let _ = vapor_platform::fs_ops::remove_empty_folder(&source.join("closed"));
                    for name in ["mine.txt", "run.log"] {
                        let _ = std::fs::remove_file(source.join(name));
                    }
                    match holds {
                        Holds::AFile => std::fs::write(source.join("mine.txt"), b"mine"),
                        Holds::AHiddenFile => std::fs::write(source.join("run.log"), b"log"),
                        Holds::Nothing => Ok(()),
                        Holds::AClosedFolder => close_a_folder_in(&source),
                    }
                    .expect("filled");
                }
                Step::Marked => {
                    vapor_providers::root_marker::adopt(&source, "another", SystemTime::now())
                        .expect("the marker");
                }
                Step::NothingTells => crate::root_identity::NO_FOLDER_TIME.set(true),
                Step::OtherWords => {
                    let mut database = self.database();
                    let open = database.decisions(false).expect("read").remove(0);
                    let (options, evidence) = (open.options, open.evidence);
                    let now = SystemTime::now();
                    database
                        .update_open_decision(open.id, "Other words?", &options, &evidence, now)
                        .expect("written");
                }
                Step::ForgetTheReason => {
                    self.database()
                        .delete_state(constants::state::ONE_WAY_ASKS_AGAIN_KEY)
                        .expect("written");
                }
                Step::SwapInTheLook(name, moment) => {
                    let leaves = self.now_at.replace(name).expect("a folder is there");
                    let (leaves, comes) = (self.root().join(leaves), self.root().join(name));
                    let swap = move || {
                        std::fs::rename(&source, leaves).expect("it leaves");
                        std::fs::rename(comes, &source).expect("another one comes");
                    };
                    crate::mirror_source::IN_A_LOOK
                        .with(|hook| *hook.borrow_mut() = Some((moment, Box::new(swap))));
                }
                Step::Start => {
                    let config = self.config();
                    let temp = self.temp.take().expect("it starts one time");
                    self.profile = Some(ChangingProfile::composed(temp, &config, false));
                    self.step(Step::Tick);
                }
                Step::Tick => {
                    let side =
                        crate::root_identity::source_of_the_mirror(self.mode).expect("a mirror");
                    let profile = self.profile.as_mut().expect("the daemon runs");
                    for _ in 0..10 {
                        profile.tick();
                    }
                    let adopted = profile.tick_until(|profile| {
                        !source.exists()
                            || crate::root_identity::has_adopted(&profile.database(), side)
                                .expect("read")
                    });
                    assert!(adopted, "{}: nothing is adopted", self.row);
                }
                Step::Yes(said) => self.step(Step::YesDuring(&[], said)),
                Step::YesDuring(steps, said) => {
                    let taken = self.says_yes(&self.local_root(), YesTo::TheQuestion, steps);
                    assert_eq!(taken, said, "{}", self.row);
                }
                Step::YesUnnamed(said) => {
                    let taken = self.says_yes(&self.local_root(), YesTo::SomeQuestion, &[]);
                    assert_eq!(taken, said, "{}", self.row);
                }
                Step::Asked => {
                    use crate::one_way;
                    let (local_root, cloud_root) = (self.local_root(), self.root().join("cloud"));
                    let mirror = one_way::MirrorRoots {
                        mode: self.mode,
                        local_root: &local_root,
                        provider: "filesystem",
                        cloud_root: &cloud_root.display().to_string(),
                    };
                    let (mut database, now) = (self.database(), SystemTime::now());
                    one_way::ask(
                        &mut database,
                        mirror.mode,
                        mirror.local_root,
                        mirror.provider,
                        mirror.cloud_root,
                        now,
                    )
                    .expect("ask");
                    if let Ok(found) = self.look() {
                        one_way::say_what_a_look_found(&mut database, mirror, &found, now)
                            .expect("the question says it");
                    }
                }
                Step::Reads => {
                    let open = self.database().decisions(false).expect("read");
                    self.was_read = Some(open[0].id);
                }
                Step::YesByTheNumber(said) => {
                    let taken = self.says_yes(&self.local_root(), YesTo::ANumber, &[]);
                    assert_eq!(taken, said, "{}", self.row);
                }
                Step::YesOfASetup(steps, said) => {
                    let taken = self.says_yes(&self.local_root(), YesTo::ASetup, steps);
                    assert_eq!(taken, said, "{}", self.row);
                }
                Step::YesOfAnotherMirror(said) => {
                    let elsewhere = self.root().join("elsewhere");
                    let taken = self.says_yes(&elsewhere, YesTo::TheQuestion, &[]);
                    assert_eq!(taken, said, "{}", self.row);
                }
            }
        }

        fn ends(&mut self, end: End) {
            let (what, kept) = (self.row.clone(), self.kept);
            let profile = self.profile.as_mut().expect("the daemon runs");
            let words = match end {
                End::Runs => {
                    assert!(
                        profile.tick_until(|profile| !profile.path(kept).exists()),
                        "{what}: the mirror waits: {:?}",
                        profile.open_questions()
                    );
                    assert_eq!(profile.open_questions(), [""; 0], "{what}");
                    return;
                }
                End::Holds => {
                    self.step(Step::Tick);
                    let profile = self.profile.as_ref().expect("the daemon runs");
                    assert!(profile.path(kept).is_file(), "{what}: the mirror ran");
                    assert!(!profile.runs(), "{what}");
                    return;
                }
                End::Asks(words) => words,
            };
            assert!(
                profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)),
                "{what}: {:?}",
                profile.open_questions()
            );
            self.step(Step::Tick);
            let profile = self.profile.as_ref().expect("the daemon runs");
            assert!(profile.path(kept).is_file(), "{what}: the mirror ran");
            let question = question_about_the_mirror(profile);
            match words {
                PLAIN => assert!(
                    question.starts_with("Replace the folder"),
                    "{what}: {question}"
                ),
                words => assert!(question.contains(words), "{what}: {question}"),
            }
        }
    }

    impl Drop for TableOfAYes {
        fn drop(&mut self) {
            for folder in [self.source, "one", "two"] {
                open_the_folder_in(&self.root().join(folder));
            }
        }
    }

    #[cfg(unix)]
    fn close_a_folder_in(source: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir(source.join("closed"))?;
        std::fs::set_permissions(
            source.join("closed"),
            std::fs::Permissions::from_mode(0o000),
        )
    }

    #[cfg(not(unix))]
    fn close_a_folder_in(_: &Path) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn open_the_folder_in(source: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                source.join("closed"),
                std::fs::Permissions::from_mode(0o755),
            );
        }
        #[cfg(not(unix))]
        let _ = source;
    }

    /// Whether this test can close a folder for itself.
    fn can_close_a_folder() -> bool {
        let temp = TempDir::new().expect("temp dir");
        let is_closed = close_a_folder_in(temp.path()).is_ok()
            && std::fs::read_dir(temp.path().join("closed")).is_err();
        open_the_folder_in(temp.path());
        is_closed
    }

    const PLAIN: &str = "";
    const EMPTY: &str = "has nothing to sync.";

    /// The contract of a yes to a mirror (`docs/architecture/sync-modes.md`):
    /// it counts for the folder that is at the path of the source when the
    /// user gives it, and only when that is the folder that the profile
    /// adopts later, or adopted before. Each row is one order of events.
    #[test]
    fn a_yes_counts_for_the_folder_that_was_there_and_is_adopted() {
        use crate::mirror_source::Moment::{AfterTheFirstRead, BeforeTheSecondRead};
        use End::{Asks, Runs};
        use Holds::{AClosedFolder, AFile, AHiddenFile, Nothing};
        use Said::{Counts, HasAnotherText, IsClosed, Refused};
        use Step::{
            Asked, At, Away, Fill, ForgetTheReason, Marked, NothingTells, OtherWords, Reads, Start,
            SwapInTheLook, Tick, Yes, YesByTheNumber, YesDuring, YesOfASetup, YesOfAnotherMirror,
            YesUnnamed,
        };
        const ANOTHER: &str = "is not the one that you confirmed";
        const CANNOT_TELL: &str = "cannot tell whether";
        const NOT_ALL_READ: &str = "could not read all of";
        const ONE: Step = At("one");
        const TWO: Step = At("two");
        let rows: &[(&str, &[Step], End)] = &[
            // The profile adopted no folder before the yes.
            ("1", &[ONE, Fill(AFile), Yes(Counts), Start], Runs),
            (
                "1, away and back before the start",
                &[ONE, Fill(AFile), Yes(Counts), Away, ONE, Start],
                Runs,
            ),
            (
                "1, away at the start",
                &[ONE, Fill(AFile), Yes(Counts), Away, Start, ONE],
                Runs,
            ),
            (
                "2",
                &[ONE, Fill(AFile), Yes(Counts), Fill(Nothing), Start],
                Asks(EMPTY),
            ),
            (
                "3",
                &[ONE, Fill(AFile), Yes(Counts), TWO, Fill(AFile), Start],
                Asks(ANOTHER),
            ),
            (
                "3, away at the start",
                &[ONE, Fill(AFile), Yes(Counts), Away, Start, TWO, Fill(AFile)],
                Asks(ANOTHER),
            ),
            (
                "4",
                &[ONE, Fill(AFile), Yes(Counts), NothingTells, Start],
                Asks(CANNOT_TELL),
            ),
            (
                "5",
                &[
                    ONE,
                    Fill(Nothing),
                    Yes(HasAnotherText),
                    YesUnnamed(Counts),
                    Fill(AFile),
                    Start,
                ],
                Asks(ANOTHER),
            ),
            (
                "6, no folder",
                &[Yes(Counts), ONE, Fill(AFile), Start],
                Asks(CANNOT_TELL),
            ),
            (
                "6, no folder until after the start",
                &[Yes(Counts), Start, ONE, Fill(AFile)],
                Asks(CANNOT_TELL),
            ),
            (
                "6, not all read",
                &[
                    ONE,
                    Fill(AClosedFolder),
                    Yes(HasAnotherText),
                    YesUnnamed(Counts),
                    Fill(AFile),
                    Start,
                ],
                Asks(CANNOT_TELL),
            ),
            (
                "7, empty, and nobody says what the user read",
                &[ONE, Fill(Nothing), Asked, YesUnnamed(Counts), Start],
                Asks(EMPTY),
            ),
            (
                "7, hidden files, and nobody says what the user read",
                &[ONE, Fill(AHiddenFile), Asked, YesUnnamed(Counts), Start],
                Asks(EMPTY),
            ),
            // The question said that nothing in the folder syncs, and the yes is to
            // exactly that.
            (
                "20, empty",
                &[ONE, Fill(Nothing), Asked, Yes(Counts), Start],
                Runs,
            ),
            (
                "20, empty, after the plain question",
                &[ONE, Fill(Nothing), Yes(HasAnotherText), Yes(Counts), Start],
                Runs,
            ),
            (
                "20, hidden files",
                &[ONE, Fill(AHiddenFile), Asked, Yes(Counts), Start],
                Runs,
            ),
            (
                "20, files came",
                &[ONE, Fill(Nothing), Asked, Yes(Counts), Fill(AFile), Start],
                Runs,
            ),
            (
                "20, away at the start",
                &[ONE, Fill(Nothing), Asked, Yes(Counts), Away, Start, ONE],
                Runs,
            ),
            (
                "20, a setup",
                &[ONE, Fill(Nothing), YesOfASetup(&[], Counts), Start],
                Runs,
            ),
            (
                "20, the daemon adopts it while the user reads",
                &[ONE, Fill(Nothing), Asked, Start, Yes(Counts)],
                Runs,
            ),
            (
                "20, the daemon adopts it during the look",
                &[Start, ONE, Fill(Nothing), Asked, YesDuring(&[Tick], Counts)],
                Runs,
            ),
            (
                "20, not all read",
                &[ONE, Fill(AClosedFolder), Asked, Yes(Counts), Start],
                Runs,
            ),
            // Anything else than what the user read asks.
            (
                "21, another empty folder, as the place of a disk",
                &[
                    ONE,
                    Fill(Nothing),
                    Asked,
                    Yes(Counts),
                    TWO,
                    Fill(Nothing),
                    Start,
                ],
                Asks(EMPTY),
            ),
            (
                "21, the disk is back",
                &[
                    ONE,
                    Fill(Nothing),
                    Asked,
                    Yes(Counts),
                    TWO,
                    Fill(AFile),
                    Start,
                ],
                Asks(ANOTHER),
            ),
            (
                "21, not all read, and then nothing syncs",
                &[
                    ONE,
                    Fill(AClosedFolder),
                    Asked,
                    Yes(Counts),
                    Fill(Nothing),
                    Start,
                ],
                Asks(EMPTY),
            ),
            (
                "21, empty, and then not all read",
                &[
                    ONE,
                    Fill(Nothing),
                    Asked,
                    Yes(Counts),
                    Fill(AClosedFolder),
                    Start,
                ],
                Asks(NOT_ALL_READ),
            ),
            (
                "21, nothing tells the folder",
                &[ONE, Fill(Nothing), NothingTells, Asked, Yes(Counts), Start],
                Asks(EMPTY),
            ),
            (
                "21, a weaker yes after it",
                &[
                    ONE,
                    Fill(Nothing),
                    YesOfASetup(&[], Counts),
                    TWO,
                    Fill(AFile),
                    YesOfASetup(&[], Counts),
                    ONE,
                    Start,
                ],
                Asks(EMPTY),
            ),
            (
                "21, files came before the yes, and went",
                &[
                    ONE,
                    Fill(Nothing),
                    Asked,
                    Fill(AFile),
                    Yes(Counts),
                    Fill(Nothing),
                    Start,
                ],
                Asks(EMPTY),
            ),
            (
                "21, the question was plain again",
                &[
                    ONE,
                    Fill(Nothing),
                    Asked,
                    Fill(AFile),
                    Asked,
                    Fill(Nothing),
                    Yes(HasAnotherText),
                    Start,
                ],
                Asks(EMPTY),
            ),
            // A number stands for one text, also for who read it before that text went.
            (
                "22, a number whose text says less",
                &[
                    ONE,
                    Fill(AFile),
                    Asked,
                    Reads,
                    Fill(Nothing),
                    Yes(HasAnotherText),
                    Start,
                    YesByTheNumber(IsClosed),
                ],
                Asks(EMPTY),
            ),
            (
                "22, a number whose text says less, and the folder is adopted",
                &[
                    ONE,
                    Fill(AFile),
                    Start,
                    Reads,
                    Fill(Nothing),
                    Yes(HasAnotherText),
                    YesByTheNumber(IsClosed),
                ],
                Asks(EMPTY),
            ),
            (
                "22, a number whose reason is gone",
                &[
                    ONE,
                    Fill(Nothing),
                    Asked,
                    Reads,
                    Fill(AFile),
                    Start,
                    YesByTheNumber(IsClosed),
                ],
                Asks(PLAIN),
            ),
            (
                "22, the number whose text is there",
                &[
                    ONE,
                    Fill(AFile),
                    Asked,
                    Reads,
                    Start,
                    YesByTheNumber(Counts),
                ],
                Runs,
            ),
            // A surface asks about the folder that the profile adopted.
            (
                "23",
                &[ONE, Fill(AFile), Start, Fill(Nothing), Asked, Yes(Counts)],
                Runs,
            ),
            (
                "23, a file came",
                &[ONE, Fill(Nothing), Start, Fill(AFile), Asked],
                Asks(PLAIN),
            ),
            (
                "23, another folder is at the path",
                &[ONE, Fill(AFile), Start, TWO, Asked, ONE],
                Asks(PLAIN),
            ),
            (
                "23, the question has a reason that the look does not see",
                &[
                    TWO,
                    Fill(AFile),
                    Yes(Counts),
                    ONE,
                    Fill(AFile),
                    Start,
                    Asked,
                ],
                Asks(ANOTHER),
            ),
            (
                "7, not all read",
                &[ONE, Fill(AFile), Yes(Counts), Fill(AClosedFolder), Start],
                Asks(NOT_ALL_READ),
            ),
            // The profile adopted the folder `one` before the yes.
            ("8", &[ONE, Fill(AFile), Start, Yes(Counts)], Runs),
            (
                "8, the question has a reason",
                &[ONE, Fill(Nothing), Start, Fill(AFile), Yes(Counts)],
                Runs,
            ),
            (
                "9",
                &[ONE, Fill(AFile), Start, Fill(Nothing), Yes(HasAnotherText)],
                Asks(EMPTY),
            ),
            ("10a", &[ONE, Fill(Nothing), Start, Yes(Counts)], Runs),
            (
                "10a, after 9",
                &[
                    ONE,
                    Fill(AFile),
                    Start,
                    Fill(Nothing),
                    Yes(HasAnotherText),
                    Yes(Counts),
                ],
                Runs,
            ),
            (
                "10b, the reason is another folder",
                &[
                    TWO,
                    Fill(AFile),
                    Yes(Counts),
                    ONE,
                    Fill(AFile),
                    Start,
                    Fill(Nothing),
                    Yes(HasAnotherText),
                ],
                Asks(EMPTY),
            ),
            (
                "10b, the reason is not all read",
                &[
                    ONE,
                    Fill(AFile),
                    Start,
                    Fill(AClosedFolder),
                    Yes(HasAnotherText),
                    Fill(Nothing),
                    Yes(HasAnotherText),
                ],
                Asks(EMPTY),
            ),
            (
                "10c",
                &[
                    ONE,
                    Fill(AFile),
                    Start,
                    Fill(AClosedFolder),
                    Yes(HasAnotherText),
                ],
                Asks(NOT_ALL_READ),
            ),
            (
                "10c, the reason is an empty folder",
                &[
                    ONE,
                    Fill(Nothing),
                    Start,
                    Fill(AClosedFolder),
                    Yes(HasAnotherText),
                ],
                Asks(NOT_ALL_READ),
            ),
            (
                "10c, and the yes to it",
                &[
                    ONE,
                    Fill(AFile),
                    Start,
                    Fill(AClosedFolder),
                    Yes(HasAnotherText),
                    Yes(Counts),
                ],
                Runs,
            ),
            (
                "11",
                &[
                    ONE,
                    Fill(AFile),
                    Start,
                    TWO,
                    Fill(AFile),
                    Yes(Refused),
                    Tick,
                    Yes(Refused),
                    ONE,
                ],
                Asks(PLAIN),
            ),
            (
                "12",
                &[
                    ONE,
                    Fill(AFile),
                    Start,
                    Away,
                    Yes(Refused),
                    Tick,
                    Yes(Refused),
                    ONE,
                ],
                Asks(PLAIN),
            ),
            // The profile adopts a folder during the look of the yes.
            (
                "13",
                &[Start, ONE, Fill(AFile), YesDuring(&[Tick], Counts)],
                Runs,
            ),
            (
                "14, another folder at the second look",
                &[
                    Start,
                    ONE,
                    Fill(AFile),
                    YesDuring(&[TWO, Fill(AFile), Tick], Refused),
                    ONE,
                    Yes(Refused),
                    TWO,
                ],
                Asks(PLAIN),
            ),
            (
                "14, an empty folder at the look, and another one is adopted",
                &[
                    Start,
                    ONE,
                    Fill(Nothing),
                    YesDuring(&[TWO, Fill(AFile), Tick, ONE], Refused),
                    TWO,
                ],
                Asks(PLAIN),
            ),
            (
                "14, the folder of the yes is back, and another one is adopted",
                &[
                    Start,
                    ONE,
                    Fill(AFile),
                    YesDuring(&[TWO, Fill(AFile), Tick, ONE], Refused),
                    TWO,
                ],
                Asks(PLAIN),
            ),
            (
                "14, no folder at the first look",
                &[Start, YesDuring(&[ONE, Fill(AFile), Tick], Refused)],
                Asks(PLAIN),
            ),
            (
                "14, it gets empty before the second look",
                &[
                    Start,
                    ONE,
                    Fill(AFile),
                    YesDuring(&[Tick, Fill(Nothing)], Refused),
                ],
                Asks(PLAIN),
            ),
            (
                "14, a file comes after the first look",
                &[
                    Start,
                    ONE,
                    Fill(Nothing),
                    YesDuring(&[Fill(AFile), Tick], Refused),
                ],
                Asks(PLAIN),
            ),
            // The folder has an identity before the profile adopts it.
            (
                "13, the folder has a marker",
                &[Start, ONE, Marked, Fill(AFile), YesDuring(&[Tick], Counts)],
                Runs,
            ),
            (
                "14, the folder has a marker, and another one is adopted",
                &[
                    Start,
                    ONE,
                    Marked,
                    Fill(AFile),
                    YesDuring(&[TWO, Fill(AFile), Tick, ONE], Refused),
                    TWO,
                ],
                Asks(PLAIN),
            ),
            // The profile, or its question, is another one than the user
            // read about.
            (
                "15",
                &[ONE, Fill(AFile), Start, YesOfAnotherMirror(Refused)],
                Asks(PLAIN),
            ),
            (
                "15, nothing is adopted",
                &[ONE, Fill(AFile), YesOfAnotherMirror(Refused), Start],
                Asks(PLAIN),
            ),
            (
                "16",
                &[
                    Start,
                    ONE,
                    Marked,
                    Fill(AFile),
                    YesDuring(&[Fill(Nothing), Tick], IsClosed),
                ],
                Asks(EMPTY),
            ),
            (
                "16, a setup",
                &[
                    ONE,
                    Marked,
                    Fill(AFile),
                    YesOfASetup(&[Fill(Nothing), Start], HasAnotherText),
                ],
                Asks(EMPTY),
            ),
            (
                "13, a setup",
                &[ONE, Marked, Fill(AFile), YesOfASetup(&[Start], Counts)],
                Runs,
            ),
            (
                "16, the question has the words of another build",
                &[
                    ONE,
                    Fill(Nothing),
                    Start,
                    OtherWords,
                    Yes(HasAnotherText),
                    Yes(Counts),
                ],
                Runs,
            ),
            (
                "16, the question has a reason and the state has none",
                &[
                    ONE,
                    Fill(Nothing),
                    Start,
                    ForgetTheReason,
                    Fill(AFile),
                    Yes(HasAnotherText),
                ],
                Asks(PLAIN),
            ),
            // Another folder comes to the path while the look reads.
            (
                "18",
                &[
                    TWO,
                    Fill(AFile),
                    ONE,
                    Fill(AFile),
                    Start,
                    Fill(Nothing),
                    SwapInTheLook("two", AfterTheFirstRead),
                    Yes(Refused),
                    ONE,
                ],
                Asks(PLAIN),
            ),
            (
                "18, nothing is adopted",
                &[
                    TWO,
                    Fill(AFile),
                    ONE,
                    Fill(Nothing),
                    SwapInTheLook("two", AfterTheFirstRead),
                    Yes(HasAnotherText),
                    ONE,
                    Fill(AFile),
                    Start,
                ],
                Asks(PLAIN),
            ),
            (
                "18, nothing tells the folders, and the adopted one comes back",
                &[
                    TWO,
                    Fill(AFile),
                    ONE,
                    Fill(AFile),
                    NothingTells,
                    Start,
                    Fill(Nothing),
                    TWO,
                    SwapInTheLook("one", BeforeTheSecondRead),
                    Yes(Refused),
                ],
                Asks(PLAIN),
            ),
            // A mirror whose yes counted carries over what the user does,
            // and the check of the root holds it for another folder.
            (
                "19",
                &[ONE, Fill(AFile), Start, Yes(Counts), Fill(Nothing)],
                Runs,
            ),
            (
                "after the yes, another folder comes",
                &[ONE, Fill(AFile), Start, Yes(Counts), TWO, Fill(AFile)],
                End::Holds,
            ),
            (
                "after the yes, another folder comes and goes",
                &[ONE, Fill(AFile), Start, Yes(Counts), TWO, Tick, ONE],
                Runs,
            ),
        ];
        let can_close = can_close_a_folder();
        for mode in [SyncMode::PushOnly, SyncMode::PullOnly] {
            for (row, steps, end) in rows {
                let closes = |step: &Step| matches!(step, Fill(AClosedFolder));
                if !can_close && steps.iter().any(closes) {
                    continue;
                }
                let _hooks = crate::root_identity::DiskHooks;
                let row = format!("{}, row {row}", mode.as_config_value());
                let mut table = TableOfAYes::new(row, mode);
                for step in *steps {
                    table.step(*step);
                }
                table.ends(*end);
            }
        }
    }

    /// The commit of the tick that saw no folder fails, as on a full
    /// drive, and the runtime ends with it. The next one still knows it.
    #[test]
    fn a_tick_that_is_not_saved_brings_no_old_confirmation_back() {
        for (mode, source, target) in [
            ("push-only", "home", "cloud"),
            ("pull-only", "cloud", "home"),
        ] {
            let mut profile =
                ChangingProfile::at_its_first_contact("home", "cloud", mode, &["home", "cloud"]);
            std::fs::remove_dir_all(profile.path(source)).expect("the folder leaves");
            let database = profile.multi.slots[0].runtime.state_db_mut();
            database.begin_batch().expect("begin");
            database.fail_the_commit_of_the_open_batch();
            profile.tick();
            assert_eq!(profile.multi.failed_profile_count(), 1, "{mode}");
            std::fs::create_dir_all(profile.path(source)).expect("an empty one comes");
            assert!(
                profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)),
                "{mode}: {:?}",
                profile.open_questions()
            );
            assert!(
                profile.path(&format!("{target}/{target}.txt")).is_file(),
                "{mode}: the mirror ran on the old confirmation"
            );
        }
    }

    /// The commit of the tick that adopts the folder and ends the old
    /// confirmation fails. Both are as before, and the next look compares
    /// again.
    #[test]
    fn an_adoption_that_is_not_saved_brings_no_old_confirmation_back() {
        let mut profile =
            ChangingProfile::at_its_first_contact("home", "cloud", "pull-only", &["home"]);
        waits_for_the_source(&mut profile, "cloud", "cloud", "home/home.txt");
        confirm_the_mirror(&profile.temp, &profile.config_path, &profile.clock);
        profile.multi.slots[0]
            .runtime
            .state_db_mut()
            .fail_the_commit_that_writes(constants::state::CLOUD_ROOT_IDENTITY_KEY);
        std::fs::create_dir_all(profile.path("cloud")).expect("an empty folder comes");
        assert!(
            profile.tick_until(|profile| profile.multi.failed_profile_count() == 1),
            "the tick that adopts the folder is not saved"
        );
        assert!(
            profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)),
            "{:?}",
            profile.open_questions()
        );
        assert!(profile.path("home/home.txt").is_file());
    }

    /// The profile changes to `two-way` while nothing could be recorded,
    /// waits for the folder of a neighbour, and changes back.
    #[test]
    fn a_detour_through_two_way_brings_no_old_confirmation_back() {
        let temp = two_cloud_folders(&[]);
        let as_home = |mode: &str| {
            let mut config: serde_json::Value =
                serde_json::from_str(&on_one_folder(temp.path(), &[])).expect("json");
            config["profiles"][0]["syncMode"] = mode.into();
            config.to_string()
        };
        let (mirror, two_way) = (as_home("push-only"), as_home("two-way"));
        let config_path = temp.path().join("vapor.json");
        std::fs::write(&config_path, &mirror).expect("config");
        confirm_the_mirror(&temp, &config_path, &ManualClock::at_now());
        block_the_state_database(temp.path());
        let mut profile = ChangingProfile::composed(temp, &mirror, false);
        profile.write(&two_way);
        profile.tick();
        free_the_state_database(profile.temp.path());
        for _ in 0..15 {
            profile.tick();
        }
        assert!(
            profile.reason().contains("`copy`"),
            "{:?}",
            profile.reason()
        );
        profile.write(&mirror);
        std::fs::create_dir_all(profile.path("home")).expect("an empty folder comes");
        assert!(
            profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)),
            "{:?}",
            profile.open_questions()
        );
        assert!(profile.path("cloud/kept.txt").is_file());
    }

    /// The text of the open question about the mirror.
    fn question_about_the_mirror(profile: &ChangingProfile) -> String {
        profile
            .database()
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .find(|decision| decision.kind == crate::one_way::DECISION_KIND)
            .expect("the mirror asks")
            .question
    }

    /// The two folders of a mirror. The one that it copies from is empty,
    /// and the other one holds a file.
    fn folders_with_an_empty_source(mode: &str) -> TempDir {
        let kept = match mode {
            "push-only" => "cloud/cloud.txt",
            _ => "home/home.txt",
        };
        let temp = TempDir::new().expect("temp dir");
        for folder in ["home", "cloud"] {
            std::fs::create_dir_all(temp.path().join(folder)).expect("folder");
        }
        std::fs::write(temp.path().join(kept), b"kept").expect("file");
        temp
    }

    /// With the daemon stopped, the user confirms a mirror and then picks
    /// the other one. That one adopts the empty folder, which it does not
    /// copy from. Back in the first mirror, no look at the folder comes.
    #[test]
    fn a_yes_ends_when_the_profile_becomes_the_other_mirror() {
        for (mode, other, kept) in [
            ("push-only", "pull-only", "cloud/cloud.txt"),
            ("pull-only", "push-only", "home/home.txt"),
        ] {
            let temp = folders_with_an_empty_source(mode);
            let of = |mode| ChangingProfile::config(temp.path(), "home", "cloud", mode);
            let (config, config_path) = (of(other), temp.path().join("vapor.json"));
            std::fs::write(&config_path, of(mode)).expect("config");
            confirm_the_mirror(&temp, &config_path, &ManualClock::at_now());
            let mut profile = ChangingProfile::composed(temp, &config, false);
            for _ in 0..10 {
                profile.tick();
            }
            assert!(profile.asks(ASKS_FOR_THE_MIRROR), "{other}");
            profile.set("home", "cloud", mode);
            for _ in 0..10 {
                profile.tick();
            }
            assert!(profile.path(kept).is_file(), "{mode}: the mirror ran");
            assert!(
                profile.asks(ASKS_FOR_THE_MIRROR),
                "{mode}: {:?}",
                profile.open_questions()
            );
        }
    }

    /// A write fails in the tick that adopts the empty cloud folder, after
    /// the adoption. That tick ends there, and the next one finds the root
    /// adopted.
    #[test]
    fn a_tick_that_fails_after_the_adoption_leaves_the_mirror_held() {
        use crate::clock::Clock as _;
        let temp = folders_with_an_empty_source("pull-only");
        let config = ChangingProfile::config(temp.path(), "home", "cloud", "pull-only");
        let mut profile = ChangingProfile::composed(temp, &config, true);
        let missing = crate::root_identity::MISSING_DECISION_KIND;
        profile
            .database()
            .create_decision(
                missing,
                crate::state_db::DecisionScope::Profile,
                None,
                "from an earlier run",
                &[],
                &serde_json::json!({
                    "side": crate::root_identity::RootSide::Cloud.label(),
                }),
                profile.clock.now_system(),
            )
            .expect("a question");
        profile.multi.slots[0].runtime.state_db_mut().fail_writes(
            "UPDATE",
            "pending_decisions",
            &format!("OLD.kind = '{missing}'"),
        );
        assert!(profile.tick_until(|profile| profile.multi.slots[0].consecutive_tick_errors > 0));
        profile.multi.slots[0]
            .runtime
            .state_db_mut()
            .clear_write_faults();
        for _ in 0..10 {
            profile.tick();
        }
        assert!(profile.path("home/home.txt").is_file(), "the mirror ran");
        assert!(
            profile
                .open_questions()
                .iter()
                .any(|asked| asked == ASKS_FOR_THE_MIRROR),
            "{:?}",
            profile.open_questions()
        );
    }

    /// Nothing tells the folder from another one, so the confirmed mirror
    /// holds until it takes its marker. A later write of that tick fails.
    #[test]
    fn a_tick_that_fails_after_the_folder_took_its_marker_leaves_the_mirror_held() {
        use crate::root_identity::{ADOPT_FAILS, DiskHooks, NO_FOLDER_TIME};
        let _hooks = DiskHooks;
        for (mode, kept) in [
            ("push-only", "cloud/cloud.txt"),
            ("pull-only", "home/home.txt"),
        ] {
            NO_FOLDER_TIME.set(true);
            ADOPT_FAILS.set(Some(std::io::ErrorKind::ReadOnlyFilesystem));
            let mut profile =
                ChangingProfile::at_its_first_contact("home", "cloud", mode, &["home", "cloud"]);
            for _ in 0..3 {
                profile.tick();
            }
            let runtime = &mut profile.multi.slots[0].runtime;
            assert!(runtime.local_root_unknown().is_some(), "{mode}");
            // The scan of the start waits in the queue. Without it, the tick
            // that takes the marker writes a new one.
            let database = runtime.state_db_mut();
            database
                .discard_queued_of_kind(crate::event_intents::PendingIntentKind::ReconcileSubtree)
                .expect("no scan waits");
            database.fail_writes("INSERT", "queue_intents", "1");
            ADOPT_FAILS.set(None);
            assert!(
                profile.tick_until(|profile| profile.multi.slots[0].consecutive_tick_errors > 0),
                "{mode}"
            );
            profile.multi.slots[0]
                .runtime
                .state_db_mut()
                .clear_write_faults();
            for _ in 0..10 {
                profile.tick();
            }
            assert!(profile.path(kept).is_file(), "{mode}: the mirror ran");
            assert!(
                profile.asks(ASKS_FOR_THE_MIRROR),
                "{mode}: {:?}",
                profile.open_questions()
            );
        }
    }

    /// The empty folder can come in any order of events: under another
    /// spelling of its path, while the state database did not open, or
    /// from Vapor itself, in a mode that the user left again.
    #[cfg(unix)]
    #[test]
    fn an_old_yes_never_counts_for_an_empty_source() {
        // The user writes the path through a link, and then the folder.
        let temp = two_cloud_folders(&["real"]);
        std::os::unix::fs::symlink(temp.path().join("real"), temp.path().join("link"))
            .expect("link");
        let config_of =
            |root: &Path, local: &str| ChangingProfile::config(root, local, "cloud", "push-only");
        let config_path = temp.path().join("vapor.json");
        std::fs::write(&config_path, config_of(temp.path(), "link")).expect("config");
        confirm_the_mirror(&temp, &config_path, &ManualClock::at_now());
        vapor_platform::fs_ops::remove_empty_folder(&temp.path().join("real"))
            .expect("the folder leaves");
        block_the_state_database(temp.path());
        let start = config_of(temp.path(), "link");
        let mut profile = ChangingProfile::composed(temp, &start, false);
        profile.tick();
        free_the_state_database(profile.temp.path());
        std::fs::create_dir(profile.path("real")).expect("an empty folder comes");
        profile.write(&config_of(profile.temp.path(), "real"));
        assert!(
            profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)),
            "another spelling: {:?}",
            profile.open_questions()
        );
        assert!(profile.path("cloud/kept.txt").is_file());

        // Vapor made the folder in `two-way` and did not get further.
        let temp = two_cloud_folders(&["home"]);
        let start = ChangingProfile::config(temp.path(), "home", "cloud", "push-only");
        let mut profile = ChangingProfile::composed(temp, &start, true);
        assert!(profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)));
        assert!(profile.path("cloud/kept.txt").is_file());
    }

    /// The profile held for a folder that nothing told from another one.
    /// With the daemon stopped, the user set another path and said yes to
    /// the mirror there, and its disk was away at the start.
    #[test]
    fn an_old_yes_does_not_count_after_a_hold_for_an_unknown_folder() {
        use crate::clock::Clock as _;
        use vapor_shared::constants::state;
        let temp = two_cloud_folders(&["old"]);
        let config = ChangingProfile::config(temp.path(), "home", "cloud", "push-only");
        let config_path = temp.path().join("vapor.json");
        std::fs::write(&config_path, &config).expect("config");
        let clock = ManualClock::at_now();
        confirm_the_mirror(&temp, &config_path, &clock);
        let old = vapor_shared::paths::canonicalize(&temp.path().join("old")).expect("canonical");
        let mut database =
            DurableStateDb::open(temp.path().join("state/profiles/home/vapor.sqlite"))
                .expect("open");
        for (key, value) in [
            (state::LOCAL_ROOT_IDENTITY_KEY, ""),
            (state::LOCAL_ROOT_PATH_KEY, old.to_str().expect("text")),
        ] {
            database
                .set_state(key, value, clock.now_system())
                .expect("the hold");
        }
        drop(database);
        let mut profile = ChangingProfile::composed(temp, &config, false);
        for _ in 0..5 {
            profile.tick();
        }
        assert!(profile.path("cloud/kept.txt").is_file());
        std::fs::create_dir_all(profile.path("home")).expect("an empty folder comes");
        assert!(
            profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)),
            "{:?}",
            profile.open_questions()
        );
        assert!(profile.path("cloud/kept.txt").is_file());
    }

    /// Another profile makes the folder that this mirror copies from: the
    /// cloud folder that both have, or the folder that is the cloud folder
    /// on a disk of one and the local folder of the other.
    #[test]
    fn a_folder_that_another_profile_made_is_no_source_unasked() {
        for (what, maker, mirror, kept) in [
            (
                "one cloud folder",
                ["other", "shared", "two-way"],
                ["home", "shared", "pull-only"],
                "home/home.txt",
            ),
            (
                "a local folder that is the cloud folder of the mirror",
                ["shared", "other", "two-way"],
                ["home", "shared", "pull-only"],
                "home/home.txt",
            ),
            (
                "a cloud folder that is the local folder of the mirror",
                ["other", "shared", "two-way"],
                ["shared", "cloud", "push-only"],
                "cloud/cloud.txt",
            ),
        ] {
            let temp = TempDir::new().expect("temp dir");
            let folder = temp.path().join(kept);
            std::fs::create_dir_all(folder.parent().expect("parent")).expect("folder");
            std::fs::write(&folder, b"kept").expect("file");
            let entry = |id: &str, [local, cloud, mode]: [&str; 3]| {
                serde_json::json!({
                    "id": id,
                    "localRoot": temp.path().join(local),
                    "cloudRoot": temp.path().join(cloud),
                    "syncMode": mode,
                })
            };
            let config = serde_json::json!({
                "profiles": [entry("other", maker), entry("home", mirror)],
            })
            .to_string();
            let config_path = temp.path().join("vapor.json");
            std::fs::write(&config_path, &config).expect("config");
            confirm_the_mirror(&temp, &config_path, &ManualClock::at_now());
            let mut profile = ChangingProfile::composed(temp, &config, false);
            for _ in 0..30 {
                profile.tick();
            }
            assert!(profile.path(kept).is_file(), "{what}: the mirror ran");
            assert!(
                profile
                    .open_questions()
                    .iter()
                    .any(|asked| asked == ASKS_FOR_THE_MIRROR || asked.starts_with("root-missing")),
                "{what}: {:?}",
                profile.open_questions()
            );
        }
    }

    /// A command can open the question while the folder is missing, and the
    /// user can say yes to it. That yes is for no folder: the mirror asks
    /// when one comes.
    #[test]
    fn a_yes_to_a_question_about_a_missing_source_is_ignored() {
        use crate::clock::Clock as _;
        let temp = folders_with_an_empty_source("pull-only");
        vapor_platform::fs_ops::remove_empty_folder(&temp.path().join("cloud")).expect("no folder");
        let config = ChangingProfile::config(temp.path(), "home", "cloud", "pull-only");
        let mut profile = ChangingProfile::composed(temp, &config, false);
        waits_for_the_source(&mut profile, "cloud", "cloud", "home/home.txt");
        crate::one_way::ask(
            &mut profile.database(),
            SyncMode::PullOnly,
            &vapor_shared::paths::canonicalize(&profile.path("home")).expect("canonical"),
            "filesystem",
            &profile.path("cloud").display().to_string(),
            profile.clock.now_system(),
        )
        .expect("ask")
        .expect("a question");
        profile.answer(crate::one_way::DECISION_KIND, crate::one_way::OPTION_ENABLE);
        for _ in 0..5 {
            profile.tick();
        }
        std::fs::create_dir_all(profile.path("cloud")).expect("the folder comes");
        std::fs::write(profile.path("cloud/theirs.txt"), b"theirs").expect("its file");
        // The tick that adopts the folder fails before it asks. Until the
        // next look at the folder, nothing but the ignored yes holds the
        // mirror.
        profile.multi.slots[0].runtime.state_db_mut().fail_writes(
            "UPDATE",
            "pending_decisions",
            "1",
        );
        assert!(
            profile.tick_until(|profile| { profile.multi.slots[0].consecutive_tick_errors > 0 })
        );
        profile.multi.slots[0]
            .runtime
            .state_db_mut()
            .clear_write_faults();
        for _ in 0..2 {
            profile.tick();
        }
        assert!(
            profile.path("home/home.txt").is_file(),
            "the mirror ran on a yes for no folder"
        );
        assert!(
            profile.tick_until(|profile| {
                profile
                    .open_questions()
                    .iter()
                    .any(|asked| asked == ASKS_FOR_THE_MIRROR)
            }),
            "{:?}",
            profile.open_questions()
        );
        assert!(profile.path("home/home.txt").is_file());
    }

    /// The user leaves a mirror that waits for its source, after a yes for
    /// it, and comes back. The other mirror made the folder in between.
    #[test]
    fn a_yes_for_a_missing_source_ends_when_the_profile_leaves_the_mirror() {
        let mut profile =
            ChangingProfile::at_its_first_contact("home", "cloud", "pull-only", &["home"]);
        waits_for_the_source(&mut profile, "cloud", "cloud", "home/home.txt");
        confirm_the_mirror(&profile.temp, &profile.config_path, &profile.clock);
        profile.set("home", "cloud", "push-only");
        assert!(profile.tick_until(|profile| profile.path("cloud").is_dir()));
        profile.set("home", "cloud", "pull-only");
        for _ in 0..10 {
            profile.tick();
        }
        assert!(profile.path("home/home.txt").is_file());
        assert!(
            profile.asks(ASKS_FOR_THE_MIRROR),
            "{:?}",
            profile.open_questions()
        );
    }

    /// A command opened the question about the mirror, and then the disk of
    /// its folder left. A yes would be for no folder, so the question goes
    /// until the folder is back.
    #[test]
    fn no_question_about_a_mirror_is_open_while_its_folder_is_away() {
        use crate::clock::Clock as _;
        let temp = TempDir::new().expect("temp dir");
        for (folder, file) in [("home", "home.txt"), ("cloud", "cloud.txt")] {
            std::fs::create_dir_all(temp.path().join(folder)).expect("folder");
            std::fs::write(temp.path().join(folder).join(file), b"kept").expect("file");
        }
        let database = temp.path().join("state/profiles/home/vapor.sqlite");
        std::fs::create_dir_all(database.parent().expect("parent")).expect("state");
        let home = vapor_shared::paths::canonicalize(&temp.path().join("home")).expect("home");
        crate::one_way::ask(
            &mut DurableStateDb::open(&database).expect("open"),
            SyncMode::PushOnly,
            &home,
            "filesystem",
            &temp.path().join("cloud").display().to_string(),
            ManualClock::at_now().now_system(),
        )
        .expect("ask")
        .expect("a question");
        std::fs::rename(temp.path().join("home"), temp.path().join("away")).expect("unplug");
        let config = ChangingProfile::config(temp.path(), "home", "cloud", "push-only");
        let mut profile = ChangingProfile::composed(temp, &config, false);
        waits_for_the_source(&mut profile, "local", "home", "cloud/cloud.txt");
        std::fs::rename(profile.path("away"), profile.path("home")).expect("plug in");
        assert!(
            profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)),
            "{:?}",
            profile.open_questions()
        );
        assert!(profile.path("cloud/cloud.txt").is_file());
    }

    /// Two paths can stop being one folder with no change of the
    /// configuration: a link on the way to one of them leads elsewhere.
    #[cfg(unix)]
    #[test]
    fn a_parked_profile_makes_its_folder_when_the_neighbour_is_on_another_one() {
        use std::os::unix::fs::symlink;
        let temp = two_cloud_folders(&["one", "two/home"]);
        symlink(temp.path().join("one"), temp.path().join("link")).expect("link");
        let place = |root: &Path, name: &str| serde_json::json!(root.join(name));
        let config = serde_json::json!({ "profiles": [
            {
                "id": "home",
                "localRoot": place(temp.path(), "one/home"),
                "cloudRoot": place(temp.path(), "cloud"),
                "syncMode": "two-way",
            },
            {
                "id": "copy",
                "localRoot": place(temp.path(), "link/home"),
                "cloudRoot": place(temp.path(), "backup"),
                "syncMode": "push-only",
            },
        ] })
        .to_string();
        let mut profile = ChangingProfile::composed(temp, &config, false);
        waits_for_the_source(&mut profile, "local", "one/home", "backup/kept.txt");
        std::fs::remove_file(profile.path("link")).expect("the link goes");
        symlink(profile.path("two"), profile.path("link")).expect("another target");
        assert!(
            profile.tick_until(|profile| profile.path("one/home/kept.txt").is_file()),
            "{:?}",
            profile.open_questions()
        );
        assert!(profile.path("backup/kept.txt").is_file());
    }

    /// The path of the source is a link. A command that looked while the
    /// folder was there records the confirmation for the folder behind
    /// it, after the daemon found nothing at the link.
    #[cfg(unix)]
    #[test]
    fn a_source_behind_a_link_that_was_missing_asks_when_it_comes() {
        let temp = TempDir::new().expect("temp dir");
        for folder in ["real", "cloud"] {
            std::fs::create_dir_all(temp.path().join(folder)).expect("folder");
        }
        std::fs::write(temp.path().join("cloud/cloud.txt"), b"kept").expect("cloud file");
        std::os::unix::fs::symlink(temp.path().join("real"), temp.path().join("link"))
            .expect("link");
        let config = ChangingProfile::config(temp.path(), "link", "cloud", "push-only");
        let config_path = temp.path().join("vapor.json");
        std::fs::write(&config_path, &config).expect("config");
        let confirm = |temp: &TempDir| {
            std::fs::create_dir_all(temp.path().join("real")).expect("the folder of the look");
            confirm_the_mirror(temp, &config_path, &ManualClock::at_now());
            vapor_platform::fs_ops::remove_empty_folder(&temp.path().join("real"))
                .expect("it goes");
        };
        confirm(&temp);
        let mut profile = ChangingProfile::composed(temp, &config, false);
        confirm(&profile.temp);
        waits_for_the_source(&mut profile, "local", "link", "cloud/cloud.txt");

        std::fs::create_dir_all(profile.path("real")).expect("an empty folder comes");
        assert!(
            profile.tick_until(|profile| profile.asks(ASKS_FOR_THE_MIRROR)),
            "{:?}",
            profile.open_questions()
        );
        assert!(profile.path("cloud/cloud.txt").is_file());
    }

    /// The configuration of two profiles on the local folder `home`:
    /// `home` syncs it `two-way` with `cloud`, and `copy` with `backup`
    /// as `copy` says.
    fn on_one_folder(root: &Path, copy: &[(&str, serde_json::Value)]) -> String {
        let mut second = serde_json::json!({
            "id": "copy",
            "localRoot": root.join("home"),
            "cloudRoot": root.join("backup"),
            "syncMode": "push-only",
        });
        for (key, value) in copy {
            second[key] = value.clone();
        }
        serde_json::json!({ "profiles": [
            {
                "id": "home",
                "localRoot": root.join("home"),
                "cloudRoot": root.join("cloud"),
                "syncMode": "two-way",
            },
            second,
        ] })
        .to_string()
    }

    /// The two cloud folders, each with a file, and the folders `more`.
    fn two_cloud_folders(more: &[&str]) -> TempDir {
        let temp = TempDir::new().expect("temp dir");
        for folder in ["cloud", "backup"] {
            std::fs::create_dir_all(temp.path().join(folder)).expect("folder");
            std::fs::write(temp.path().join(folder).join("kept.txt"), b"kept").expect("file");
        }
        for folder in more {
            std::fs::create_dir_all(temp.path().join(folder)).expect("folder");
        }
        temp
    }

    /// Two profiles on one local folder: a `two-way` one, and a mirror
    /// that copies from it. The folder that the first one would make is
    /// the empty source of the second one.
    #[test]
    fn a_profile_makes_no_local_folder_that_the_mirror_of_another_profile_copies_from() {
        let off = [("enabled", serde_json::json!(false))];
        let two_way = [("syncMode", serde_json::json!("two-way"))];
        for (what, copy) in [
            ("the folder comes", None),
            ("the mirror is off", Some(&off[..])),
            ("the mirror is two-way", Some(&two_way[..])),
        ] {
            let temp = two_cloud_folders(&[]);
            let start = on_one_folder(temp.path(), &[]);
            let mut profile = ChangingProfile::composed(temp, &start, false);
            waits_for_the_source(&mut profile, "local", "home", "backup/kept.txt");
            let reason = profile.reason();
            assert!(reason.contains("`copy`"), "{reason:?}");

            // Nothing copies from the folder any more, and the profile
            // makes it, or somebody else did.
            match copy {
                Some(copy) => profile.write(&on_one_folder(profile.temp.path(), copy)),
                None => std::fs::create_dir_all(profile.path("home")).expect("folder"),
            }
            assert!(
                profile.tick_until(|profile| profile.path("home/kept.txt").is_file()),
                "{what}: {:?}",
                profile.open_questions()
            );
            assert!(profile.open_questions().is_empty(), "{what}");
            assert!(profile.path("backup/kept.txt").is_file(), "{what}");
        }
    }

    /// The disk with the folder of both profiles leaves after the daemon
    /// composed them, and before a worker looked at it. The mirror is
    /// there from the start, or it comes while the other profile runs.
    #[test]
    fn a_shared_local_folder_that_left_before_the_first_look_is_made_by_nobody() {
        let off = [("enabled", serde_json::json!(false))];
        for comes_later in [false, true] {
            let temp = two_cloud_folders(&["home"]);
            std::fs::write(temp.path().join("home/mine.txt"), b"mine").expect("file");
            let config_path = temp.path().join("vapor.json");
            let both = on_one_folder(temp.path(), &[]);
            std::fs::write(&config_path, &both).expect("config");
            confirm_the_mirror_of("copy", &temp, &config_path, &ManualClock::at_now());
            let start = if comes_later {
                on_one_folder(temp.path(), &off)
            } else {
                both.clone()
            };
            let mut profile = ChangingProfile::composed(temp, &start, false);
            std::fs::rename(profile.path("home"), profile.path("away")).expect("unplug");
            if comes_later {
                profile.write(&both);
            }
            waits_for_the_source(&mut profile, "local", "home", "backup/kept.txt");
            let reason = profile.reason();
            assert!(reason.contains("`copy`"), "{comes_later}: {reason:?}");
            let question = profile
                .database()
                .decisions(false)
                .expect("decisions")
                .remove(0);
            assert_eq!(question.evidence["mirror"], "copy", "{comes_later}");

            std::fs::rename(profile.path("away"), profile.path("home")).expect("plug in");
            assert!(
                profile.tick_until(|profile| profile.path("cloud/mine.txt").is_file()),
                "{comes_later}: {:?}",
                profile.open_questions()
            );
            assert!(profile.path("backup/kept.txt").is_file(), "{comes_later}");
        }
    }

    /// A runtime that waits for the folder of a mirror sees when that
    /// mirror goes, and makes the folder then.
    #[test]
    fn a_running_profile_makes_the_shared_folder_when_the_mirror_goes() {
        let temp = two_cloud_folders(&["home"]);
        let start = on_one_folder(temp.path(), &[]);
        let mut profile = ChangingProfile::composed(temp, &start, false);
        vapor_platform::fs_ops::remove_empty_folder(&profile.path("home"))
            .expect("the folder leaves");
        waits_for_the_source(&mut profile, "local", "home", "backup/kept.txt");
        let alone = serde_json::json!({ "profiles": [
            serde_json::from_str::<serde_json::Value>(&start).expect("json")["profiles"][0],
        ] });
        profile.write(&alone.to_string());
        assert!(
            profile.tick_until(|profile| profile.path("home/kept.txt").is_file()),
            "{:?}",
            profile.open_questions()
        );
        assert!(profile.open_questions().is_empty());
        assert!(profile.path("backup/kept.txt").is_file());
    }

    #[test]
    fn a_cloud_folder_that_the_user_set_and_that_exists_still_asks() {
        let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
        std::fs::create_dir_all(profile.path("cloud-c")).expect("a folder that exists");
        std::fs::write(profile.path("cloud-c/theirs.txt"), b"theirs").expect("its file");

        profile.set_folders("home", "cloud-c");
        assert!(profile.tick_until(|profile| profile.asks("root-replaced (cloud)")));
        for _ in 0..10 {
            profile.tick();
        }
        assert!(!profile.runs());
        assert!(
            !profile.path("cloud-c/first.txt").exists()
                && !profile.path("home/theirs.txt").exists(),
            "nothing syncs with a folder that was not adopted"
        );
        assert!(profile.path("home/first.txt").is_file());
        assert!(profile.path("cloud-a/first.txt").is_file());

        // Another path, with a sync folder of another profile: the
        // question about the path before goes, and a new one asks.
        let before = profile.database().decisions(false).expect("decisions");
        std::fs::create_dir_all(profile.path("cloud-d")).expect("a folder that exists");
        vapor_providers::root_marker::write_marker(
            &profile.path("cloud-d"),
            "another-device",
            SystemTime::now(),
        )
        .expect("its marker");
        profile.set_folders("home", "cloud-d");
        assert!(profile.tick_until(|profile| {
            profile.asks("root-replaced (cloud)")
                && profile.database().decisions(false).expect("decisions")[0].id != before[0].id
        }));
        let withdrawn = profile
            .database()
            .decision(before[0].id)
            .expect("read")
            .expect("the question before");
        assert!(!withdrawn.is_open());
        assert_eq!(withdrawn.evidence, before[0].evidence);

        // The path taken back: the question goes, and the profile runs
        // on what it had.
        let row = profile
            .database()
            .sync_index(&profile.indexed("home", "first.txt"))
            .expect("index");
        assert!(row.is_some());
        profile.set_folders("home", "cloud-a");
        assert!(
            profile.tick_until(|profile| profile.runs() && profile.open_questions().is_empty()),
            "questions: {:?}",
            profile.open_questions()
        );
        assert_eq!(
            profile
                .database()
                .sync_index(&profile.indexed("home", "first.txt"))
                .expect("index"),
            row,
            "the index is as it was"
        );
    }

    #[test]
    fn reattach_of_a_cloud_folder_that_exists_syncs_with_that_folder_at_once() {
        use crate::clock::Clock as _;
        let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
        std::fs::create_dir_all(profile.path("cloud-c")).expect("a folder that exists");
        std::fs::write(profile.path("cloud-c/theirs.txt"), b"theirs").expect("its file");
        profile.set_folders("home", "cloud-c");
        assert!(profile.tick_until(|profile| profile.asks("root-replaced (cloud)")));
        // A check of the roots just ran, so the next one is 15 seconds
        // away. A provider that only took the folder of the answer at
        // that check would sync nothing with it until then.
        profile.clock.advance(Duration::from_secs(16));
        profile.clock.advance_system(Duration::from_secs(16));
        profile.multi.tick_all(profile.clock.now_system());

        profile.answer("root-replaced", "reattach");
        for _ in 0..10 {
            profile.clock.advance(Duration::from_secs(1));
            profile.clock.advance_system(Duration::from_secs(1));
            profile.multi.tick_all(profile.clock.now_system());
        }
        assert!(
            profile.path("cloud-c/first.txt").is_file(),
            "the two sides merge in the ticks after the answer"
        );
        assert!(profile.tick_until(|profile| profile.path("home/theirs.txt").is_file()));
        assert!(profile.runs());
        assert_eq!(profile.database().failed_depth().expect("failed"), 0);
        assert!(profile.path("cloud-a/first.txt").is_file());
    }

    #[test]
    fn an_answer_is_applied_with_the_trash_setting_that_the_user_had_when_they_answered() {
        let with_trash = |enabled: bool, root: &Path| {
            let mut document: serde_json::Value =
                serde_json::from_str(&ChangingProfile::config(root, "home", "cloud-a", "two-way"))
                    .expect("the configuration");
            document["trash"] = serde_json::json!({ "enabled": enabled });
            document.to_string()
        };
        for written_in_two_steps in [false, true] {
            let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
            let off = with_trash(false, profile.temp.path());
            let on = with_trash(true, profile.temp.path());
            profile.write(&off);
            profile.ask_about_a_file_against_a_folder("home", "cloud-a");

            // The trash goes on, and the answer follows at once. A writer
            // can also empty the file first, and the answer comes before
            // the settings are there again.
            profile.write(if written_in_two_steps { "" } else { &on });
            profile.answer("type-mismatch", crate::type_mismatch::OPTION_PREFER_CLOUD);
            profile.tick_after(Duration::from_millis(100));
            if written_in_two_steps {
                assert!(
                    profile.path("home/notes").is_file(),
                    "the answer waits until the daemon read the file"
                );
                profile.write(&on);
            }
            assert!(profile.tick_until(|profile| !profile.path("home/notes").is_file()));
            let kept: Vec<_> = profile
                .multi
                .runtime_for("home")
                .and_then(|runtime| runtime.trash())
                .expect("the trash of the profile")
                .list()
                .into_iter()
                .map(|entry| entry.original_path)
                .collect();
            assert_eq!(
                kept,
                [profile.indexed("home", "notes")],
                "in two steps: {written_in_two_steps}"
            );
        }
    }

    #[test]
    fn a_question_about_a_file_against_a_folder_ends_when_the_profile_becomes_a_mirror() {
        for mode in ["pull-only", "push-only"] {
            let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
            profile.ask_about_a_file_against_a_folder("home", "cloud-a");
            profile.write(&ChangingProfile::config(
                profile.temp.path(),
                "home",
                "cloud-a",
                mode,
            ));
            profile.answer("type-mismatch", crate::type_mismatch::OPTION_PREFER_LOCAL);
            assert!(
                profile.tick_until(|profile| profile.asks("one-way-mode (?)")),
                "{mode}"
            );
            for _ in 0..5 {
                profile.tick();
            }
            assert!(profile.path("home/notes").is_file(), "{mode}");
            assert!(profile.path("cloud-a/notes/inner.txt").is_file(), "{mode}");

            // The walk of the mirror meets the pair again, and its
            // source of truth decides: the question does not come back.
            profile.answer(crate::one_way::DECISION_KIND, crate::one_way::OPTION_ENABLE);
            assert!(
                profile.tick_until(|profile| {
                    if mode == "pull-only" {
                        !profile.path("home/notes").is_file()
                    } else {
                        profile.path("cloud-a/notes").is_file()
                    }
                }),
                "{mode}: {:?}",
                profile.open_questions()
            );
            for _ in 0..5 {
                profile.tick();
            }
            let asked: Vec<_> = profile
                .database()
                .decisions(true)
                .expect("decisions")
                .into_iter()
                .filter(|decision| decision.kind == crate::type_mismatch::DECISION_KIND)
                .map(|decision| decision.choice)
                .collect();
            assert_eq!(asked, [Some("withdrawn".to_string())], "{mode}");
        }
    }

    #[test]
    fn an_answer_about_a_path_of_the_folder_before_is_never_applied_there() {
        use crate::clock::Clock as _;
        let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
        std::fs::create_dir_all(profile.path("moved")).expect("another folder");
        std::fs::write(profile.path("home/later.txt"), b"later").expect("a second file");
        // A question about one path of the first folder, as the engine
        // asks it: the answer `prefer-cloud` moves the local side to
        // the trash.
        let ask_about = |profile: &ChangingProfile, name: &str| {
            let path = profile.indexed("home", name);
            profile
                .database()
                .create_decision(
                    crate::type_mismatch::DECISION_KIND,
                    crate::state_db::DecisionScope::Path,
                    Some(&path),
                    "?",
                    &crate::type_mismatch::options(false),
                    &serde_json::json!({ "local": "file", "cloud": "directory" }),
                    profile.clock.now_system(),
                )
                .expect("decision")
        };
        let prefer_cloud = |profile: &ChangingProfile, id: i64| {
            profile
                .database()
                .resolve_decision(
                    id,
                    crate::type_mismatch::OPTION_PREFER_CLOUD,
                    profile.clock.now_system(),
                )
                .expect("resolve");
        };
        // One question is older than the question about the root, and
        // one is newer: the answers are applied newest first.
        let older = ask_about(&profile, "first.txt");
        profile.set_folders("moved", "cloud-a");
        assert!(profile.tick_until(|profile| {
            profile
                .open_questions()
                .contains(&"root-replaced (local)".to_string())
        }));
        let newer = ask_about(&profile, "later.txt");

        // Answered while the profile is on the other folder: the paths
        // are no part of it, and nothing happens to them.
        prefer_cloud(&profile, older);
        prefer_cloud(&profile, newer);
        for _ in 0..5 {
            profile.tick();
        }
        assert!(profile.path("home/first.txt").is_file());
        assert!(profile.path("home/later.txt").is_file());

        // The answer about the root closes both, and neither is applied
        // in the tick that drops them.
        profile.answer("root-replaced", "reattach");
        assert!(profile.tick_until(|profile| profile.runs()));
        for _ in 0..5 {
            profile.tick();
        }
        assert!(profile.path("home/first.txt").is_file());
        assert!(profile.path("home/later.txt").is_file());
        let database = profile.database();
        assert!(
            database
                .resolved_unapplied_decisions()
                .expect("answers")
                .is_empty()
        );
        assert!(profile.open_questions().is_empty());
        profile.holds_nothing_of("home");
    }

    #[test]
    fn a_cloud_root_of_an_older_build_is_not_read_as_a_folder_that_the_user_set() {
        let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
        // What an older build left: the identities, and no place.
        let mut database = profile.database();
        for key in [
            constants::state::CLOUD_ROOT_PATH_KEY,
            constants::state::LOCAL_ROOT_PATH_KEY,
        ] {
            assert!(
                database.delete_state(key).expect("delete"),
                "{key} was recorded"
            );
        }
        drop(database);

        // With no place on record, a cloud path with no folder cannot
        // be told from the adopted root gone missing: the profile asks,
        // and makes nothing.
        profile.set_folders("home", "cloud-b");
        assert!(profile.tick_until(|profile| profile.asks("root-missing (cloud)")));
        for _ in 0..10 {
            profile.tick();
        }
        assert!(!profile.path("cloud-b").exists());

        // Back at its root, the profile records where the root is.
        profile.set_folders("home", "cloud-a");
        assert!(
            profile.tick_until(|profile| profile.runs() && profile.open_questions().is_empty())
        );
        assert!(
            profile
                .database()
                .state(constants::state::CLOUD_ROOT_PATH_KEY)
                .expect("read")
                .is_some()
        );
        // From then on the same change is a path that the user set.
        profile.set_folders("home", "cloud-b");
        assert!(
            profile.tick_until(|profile| profile.path("cloud-b/first.txt").is_file()),
            "questions: {:?}",
            profile.open_questions()
        );
        assert!(profile.open_questions().is_empty());
    }

    #[test]
    fn a_daemon_that_stops_before_it_records_the_new_cloud_folder_adopts_it_at_the_next_start() {
        let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
        profile.set_folders("home", "cloud-b");
        // The profile first records that it makes the folder. The tick
        // after that makes it, and that tick is the one that the state
        // database does not save: a stop between the folder and the
        // record of its adoption.
        assert!(profile.tick_until(|profile| {
            profile
                .database()
                .state(constants::state::CLOUD_ROOT_PENDING_KEY)
                .expect("read")
                .is_some()
        }));
        assert!(!profile.path("cloud-b").exists(), "the record comes first");
        let database = profile
            .multi
            .runtime_for("home")
            .expect("runtime")
            .state_db_mut();
        database.begin_batch().expect("begin");
        database.fail_the_commit_of_the_open_batch();
        profile.tick();
        assert!(profile.path("cloud-b").is_dir(), "the folder was made");
        assert_eq!(profile.multi.failed_profile_count(), 1);

        // The profile is composed again. The folder is there with an
        // identity that the database does not hold, and the record says
        // that the profile made it: no question, and the device fills
        // it.
        assert!(
            profile.tick_until(|profile| profile.path("cloud-b/first.txt").is_file()),
            "questions: {:?}",
            profile.open_questions()
        );
        assert!(profile.open_questions().is_empty());
        assert!(profile.runs());
        assert!(profile.path("home/first.txt").is_file());
        assert!(profile.path("cloud-a/first.txt").is_file());
        assert_eq!(profile.database().failed_depth().expect("failed"), 0);
    }

    #[test]
    fn a_local_folder_at_another_path_drops_the_index_and_the_queue_when_the_user_answers() {
        let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
        std::fs::create_dir_all(profile.path("moved")).expect("another folder");
        std::fs::write(profile.path("moved/other.txt"), b"other").expect("its file");
        let synced = profile.indexed("home", "first.txt");
        let queued = profile.queue_an_upload("home", "second.txt");

        profile.set_folders("moved", "cloud-a");
        assert!(profile.tick_until(|profile| profile.asks("root-replaced (local)")));
        for _ in 0..5 {
            profile.tick();
        }
        // Until the answer the profile keeps what it holds for the
        // folder before, and nothing syncs.
        let database = profile.database();
        assert!(database.sync_index(&synced).expect("index").is_some());
        assert!(!database.queued_kinds_at(&queued).expect("queue").is_empty());
        assert!(!profile.path("cloud-a/other.txt").exists());
        drop(database);

        profile.answer("root-replaced", "reattach");
        assert!(
            profile.tick_until(|profile| {
                profile.path("cloud-a/other.txt").is_file()
                    && profile.path("moved/first.txt").is_file()
            }),
            "the folder of the answer and the cloud folder merge"
        );
        assert!(profile.tick_until(|profile| profile.runs()));
        assert!(profile.open_questions().is_empty());
        // No intent was tried against a path of the folder before, and
        // no row names one.
        profile.holds_nothing_of("home");
        assert!(
            !profile.path("cloud-a/second.txt").exists(),
            "an intent for the folder before was not run"
        );
        // Nothing is deleted on either side, the folder before included.
        assert_eq!(
            profile.read("home/first.txt").as_deref(),
            Some(&b"first"[..])
        );
        assert_eq!(
            profile.read("cloud-a/first.txt").as_deref(),
            Some(&b"first"[..])
        );
        assert_eq!(
            profile.read("moved/other.txt").as_deref(),
            Some(&b"other"[..])
        );
    }

    #[test]
    fn a_local_folder_path_that_is_set_back_before_the_answer_loses_nothing() {
        let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
        std::fs::create_dir_all(profile.path("moved")).expect("another folder");
        let synced = profile.indexed("home", "first.txt");
        let row = profile.database().sync_index(&synced).expect("index");
        assert!(row.is_some());
        let queued = profile.queue_an_upload("home", "second.txt");
        let the_intent = profile
            .database()
            .list_queue_intents(8)
            .expect("queue")
            .into_iter()
            .find(|intent| intent.path == queued)
            .expect("the intent is queued")
            .id;

        profile.set_folders("moved", "cloud-a");
        assert!(profile.tick_until(|profile| profile.asks("root-replaced (local)")));

        // The first folder again, with no answer given. The daemon is
        // paused for the change, so the queue can be read before the
        // profile sends what is in it: the question goes, and the
        // intent is the one from before, not one that a scan queued
        // again.
        let control = Arc::new(RuntimeControl::new());
        profile.multi.attach_control(control.clone());
        control.request_pause();
        profile.set_folders("home", "cloud-a");
        assert!(
            profile.tick_until(|profile| profile.open_questions().is_empty()),
            "questions: {:?}",
            profile.open_questions()
        );
        assert!(
            profile
                .database()
                .intent_record(the_intent)
                .expect("queue")
                .is_some(),
            "the queued intent is still there"
        );
        assert!(!profile.path("cloud-a/second.txt").exists());

        // The index is as it was, and the change that waited is sent.
        control.request_resume();
        assert!(
            profile.tick_until(|profile| profile.path("cloud-a/second.txt").is_file()),
            "questions: {:?}",
            profile.open_questions()
        );
        assert!(profile.open_questions().is_empty());
        let database = profile.database();
        assert_eq!(database.sync_index(&synced).expect("index"), row);
        assert_eq!(database.failed_depth().expect("failed"), 0);
        assert!(!profile.path("moved/first.txt").exists());
        // The scan that the profile queued for the other folder while
        // it held there is no work of this folder, and it is gone.
        let other = profile.indexed("moved", "first.txt");
        let other = other.parent().expect("folder");
        assert!(database.queued_kinds_at(other).expect("queue").is_empty());
        assert_eq!(database.intents_under(other, -1).expect("queue"), 0);
    }

    #[test]
    fn a_local_folder_path_with_no_folder_drops_the_index_and_the_queue_at_recreate() {
        let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
        profile.queue_an_upload("home", "second.txt");

        profile.set_folders("gone", "cloud-a");
        assert!(profile.tick_until(|profile| profile.asks("root-missing (local)")));
        assert!(!profile.path("gone").exists(), "no folder is made unasked");

        profile.answer("root-missing", "recreate");
        assert!(
            profile.tick_until(|profile| profile.path("gone/first.txt").is_file()),
            "the cloud fills the folder of the answer"
        );
        assert!(profile.tick_until(|profile| profile.runs()));
        assert!(profile.open_questions().is_empty());
        profile.holds_nothing_of("home");
        assert!(!profile.path("cloud-a/second.txt").exists());
        assert!(profile.path("home/first.txt").is_file());
        assert!(profile.path("cloud-a/first.txt").is_file());
    }

    #[test]
    fn the_adopted_local_folder_moved_to_the_new_path_drops_the_index_and_the_queue_unasked() {
        let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
        let synced = profile.indexed("home", "first.txt");
        let queued = profile.queue_an_upload("home", "second.txt");

        // The user moves the folder, marker and all, and gives the
        // profile its new path. The folder is the adopted one, so no
        // question opens. Every row and every intent names the path
        // before.
        std::fs::rename(profile.path("home"), profile.path("moved")).expect("move the folder");
        profile.set_folders("moved", "cloud-a");
        assert!(
            profile.tick_until(|profile| profile.path("cloud-a/second.txt").is_file()),
            "the scan of the start finds the file at its new path; questions: {:?}",
            profile.open_questions()
        );
        assert!(profile.tick_until(|profile| profile.runs()));
        assert!(profile.open_questions().is_empty());
        let database = profile.database();
        assert_eq!(
            database.failed_depth().expect("failed"),
            0,
            "an intent failed"
        );
        assert!(database.sync_index(&synced).expect("index").is_none());
        assert!(database.queued_kinds_at(&queued).expect("queue").is_empty());
        assert!(
            database
                .sync_index(&profile.indexed("moved", "first.txt"))
                .expect("index")
                .is_some(),
            "the scan compared the file and wrote its row"
        );
        assert_eq!(
            profile.read("moved/first.txt").as_deref(),
            Some(&b"first"[..])
        );
        assert_eq!(
            profile.read("cloud-a/first.txt").as_deref(),
            Some(&b"first"[..])
        );
    }

    #[test]
    fn both_folders_changed_in_one_write_make_the_cloud_folder_and_ask_about_the_local_one() {
        let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
        std::fs::create_dir_all(profile.path("moved")).expect("another folder");
        std::fs::write(profile.path("moved/other.txt"), b"other").expect("its file");
        profile.queue_an_upload("home", "second.txt");

        profile.set_folders("moved", "cloud-b");
        assert!(profile.tick_until(|profile| profile.path("cloud-b").is_dir()));
        for _ in 0..10 {
            profile.tick();
        }
        // The cloud folder is a first contact and asks nothing. The
        // local folder is one that the profile did not adopt, and
        // nothing syncs until the user answers for it.
        assert!(
            profile.asks("root-replaced (local)"),
            "{:?}",
            profile.open_questions()
        );
        assert!(!profile.path("cloud-b/other.txt").exists());

        profile.answer("root-replaced", "reattach");
        assert!(profile.tick_until(|profile| profile.path("cloud-b/other.txt").is_file()));
        assert!(profile.tick_until(|profile| profile.runs()));
        assert!(profile.open_questions().is_empty());
        profile.holds_nothing_of("home");
        // The new pair holds what the new local folder held. The pair
        // before is as it was.
        assert!(!profile.path("cloud-b/first.txt").exists());
        assert!(!profile.path("cloud-b/second.txt").exists());
        assert!(!profile.path("moved/first.txt").exists());
        assert!(profile.path("home/first.txt").is_file());
        assert!(profile.path("cloud-a/first.txt").is_file());
    }

    #[test]
    fn an_answer_for_a_local_folder_that_the_database_did_not_save_is_applied_at_the_next_start() {
        let mut profile = ChangingProfile::with_one_synced_file("home", "cloud-a");
        std::fs::create_dir_all(profile.path("moved")).expect("another folder");
        std::fs::write(profile.path("moved/other.txt"), b"other").expect("its file");
        profile.queue_an_upload("home", "second.txt");
        profile.set_folders("moved", "cloud-a");
        assert!(profile.tick_until(|profile| profile.asks("root-replaced (local)")));

        // The tick that applies the answer is the one that the state
        // database does not save: a stop in the middle of the answer.
        profile.answer("root-replaced", "reattach");
        let database = profile
            .multi
            .runtime_for("home")
            .expect("runtime")
            .state_db_mut();
        database.begin_batch().expect("begin");
        database.fail_the_commit_of_the_open_batch();
        profile.tick();
        assert_eq!(profile.multi.failed_profile_count(), 1);
        assert!(
            profile
                .path("moved")
                .join(constants::provider::ROOT_MARKER_FILE_NAME)
                .is_file(),
            "the answer gave the folder its marker before the stop"
        );
        // None of the writes of the answer landed: the index and the
        // queue of the folder before are whole, and the answer waits.
        let database = profile.database();
        assert!(
            database
                .sync_index(&profile.indexed("home", "first.txt"))
                .expect("index")
                .is_some()
        );
        assert_eq!(
            database
                .resolved_unapplied_decisions()
                .expect("answers")
                .len(),
            1
        );
        drop(database);

        // The profile is composed again and applies the answer whole.
        assert!(
            profile.tick_until(|profile| {
                profile.path("cloud-a/other.txt").is_file()
                    && profile.path("moved/first.txt").is_file()
            }),
            "questions: {:?}",
            profile.open_questions()
        );
        assert!(profile.tick_until(|profile| profile.runs()));
        assert_eq!(
            profile.database().decisions(true).expect("decisions").len(),
            1,
            "the profile asks once about the folder"
        );
        profile.holds_nothing_of("home");
        assert!(profile.path("home/first.txt").is_file());
        assert!(profile.path("cloud-a/first.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn another_spelling_of_the_adopted_cloud_folder_is_the_adopted_folder() {
        let mut profile = ChangingProfile::with_one_synced_file("home", "disk/cloud");
        std::os::unix::fs::symlink(profile.path("disk"), profile.path("disk-link"))
            .expect("a link to the folder above the cloud root");
        let row = profile
            .database()
            .sync_index(&profile.indexed("home", "first.txt"))
            .expect("index");

        // The folder is there: the profile runs on it, as it was.
        profile.set_folders("home", "disk-link/cloud");
        assert!(
            profile.tick_until(|profile| profile.runs() && profile.open_questions().is_empty()),
            "questions: {:?}",
            profile.open_questions()
        );
        assert_eq!(
            profile
                .database()
                .sync_index(&profile.indexed("home", "first.txt"))
                .expect("index"),
            row,
            "the index is as it was"
        );

        // The folder is gone, and the user writes its path the first
        // way again: the adopted root is missing, and is not made again
        // as a place that the user set.
        std::fs::remove_dir_all(profile.path("disk/cloud")).expect("the root goes away");
        profile.set_folders("home", "disk/cloud");
        assert!(
            profile.tick_until(|profile| profile.asks("root-missing (cloud)")),
            "questions: {:?}",
            profile.open_questions()
        );
        for _ in 0..10 {
            profile.tick();
        }
        assert!(!profile.path("disk/cloud").exists());
        assert!(profile.path("home/first.txt").is_file());
    }

    /// A profile whose local folder is the link `home`, to the folder
    /// `first`, with `a.txt` synced. The folder `second` holds `b.txt`.
    #[cfg(unix)]
    fn on_a_link() -> ChangingProfile {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let config_path = temp.path().join("vapor.json");
        for (folder, file) in [("first", "a.txt"), ("second", "b.txt")] {
            std::fs::create_dir_all(temp.path().join(folder)).expect("folder");
            std::fs::write(temp.path().join(folder).join(file), file).expect("file");
        }
        std::os::unix::fs::symlink(temp.path().join("first"), temp.path().join("home"))
            .expect("link");
        std::fs::write(
            &config_path,
            ChangingProfile::config(temp.path(), "home", "cloud", "two-way"),
        )
        .expect("seed config");
        let multi = daemon_from_config(&temp, &config_path, clock.clone());
        let mut profile = ChangingProfile {
            temp,
            clock,
            config_path,
            multi,
            edits: 0,
        };
        assert!(
            profile.tick_until(|profile| profile.path("cloud/a.txt").is_file()),
            "the first file syncs"
        );
        profile
    }

    /// The link gets another target after the profile was composed, and
    /// before a worker looked at its folder for the first time.
    #[cfg(unix)]
    #[test]
    fn a_link_that_gets_another_target_before_the_first_look_leads_to_the_folder_of_the_profile() {
        let temp = TempDir::new().expect("temp dir");
        for folder in ["first", "second"] {
            std::fs::create_dir_all(temp.path().join(folder)).expect("folder");
            std::fs::write(
                temp.path().join(folder).join(format!("{folder}.txt")),
                b"file",
            )
            .expect("file");
        }
        std::os::unix::fs::symlink(temp.path().join("first"), temp.path().join("home"))
            .expect("link");
        let config = ChangingProfile::config(temp.path(), "home", "cloud", "two-way");
        let mut profile = ChangingProfile::composed(temp, &config, false);
        relink(&profile, "second");
        assert!(
            profile.tick_until(|profile| profile.path("cloud/second.txt").is_file()),
            "{:?}",
            profile.open_questions()
        );
        assert!(profile.open_questions().is_empty());
        assert!(!profile.path("cloud/first.txt").exists());
        assert!(
            !vapor_providers::root_marker::marker_path(&profile.path("first")).exists(),
            "the profile adopted the folder that its path left"
        );
    }

    #[cfg(unix)]
    fn relink(profile: &ChangingProfile, target: &str) {
        std::fs::remove_file(profile.path("home")).expect("unlink");
        std::os::unix::fs::symlink(profile.path(target), profile.path("home")).expect("relink");
    }

    #[cfg(unix)]
    #[test]
    fn a_local_root_link_that_gets_another_target_asks_about_the_folder_it_leads_to() {
        let mut profile = on_a_link();
        relink(&profile, "second");
        assert!(
            profile.tick_until(|profile| profile.asks("root-replaced (local)")),
            "questions: {:?}",
            profile.open_questions()
        );
        for _ in 0..10 {
            profile.tick();
        }
        assert!(!profile.runs());
        assert!(
            !profile.path("cloud/b.txt").exists(),
            "nothing of a folder that the profile did not adopt syncs"
        );
        assert!(profile.path("cloud/a.txt").is_file());
        assert!(profile.path("first/a.txt").is_file());

        // The user takes the folder: both sides keep what they hold.
        profile.answer("root-replaced", "reattach");
        assert!(
            profile.tick_until(|profile| profile.path("cloud/b.txt").is_file()
                && profile.path("second/a.txt").is_file()),
            "questions: {:?}",
            profile.open_questions()
        );
        assert!(profile.path("cloud/a.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_local_root_link_whose_target_goes_waits_for_it() {
        let mut profile = on_a_link();
        relink(&profile, "nowhere");
        assert!(
            profile.tick_until(|profile| profile.asks("root-missing (local)")),
            "questions: {:?}",
            profile.open_questions()
        );
        assert!(profile.path("first/a.txt").is_file());
        assert!(profile.path("cloud/a.txt").is_file());

        // The link leads to the adopted folder again: the profile runs
        // on, and the question goes.
        relink(&profile, "first");
        assert!(
            profile.tick_until(|profile| profile.runs() && profile.open_questions().is_empty()),
            "questions: {:?}",
            profile.open_questions()
        );
        assert!(profile.path("cloud/a.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn an_answer_about_a_local_root_link_whose_target_goes_acts_on_where_the_link_leads() {
        let mut profile = on_a_link();
        relink(&profile, "nowhere");
        assert!(
            profile.tick_until(|profile| profile.asks("root-missing (local)")),
            "questions: {:?}",
            profile.open_questions()
        );

        // The user asks for the folder again. The link leads to no
        // folder, and the answer makes none through it: the profile
        // stays held, the answer waits, and the folder that the link
        // left does not sync.
        profile.answer("root-missing", "recreate");
        let answer_waits = |profile: &ChangingProfile| {
            profile
                .database()
                .decisions(true)
                .expect("decisions")
                .iter()
                .any(|decision| decision.kind == "root-missing" && decision.waits_to_be_applied())
        };
        for _ in 0..10 {
            profile.tick();
            assert!(
                !profile.runs(),
                "the profile ran on a folder that its path does not lead to"
            );
            assert!(answer_waits(&profile), "the answer closed");
            assert!(
                profile.open_questions().is_empty(),
                "{:?}",
                profile.open_questions()
            );
        }
        assert!(!profile.path("nowhere").exists());

        // The link leads to a folder again: the answer closes with no
        // action, and the profile runs on.
        relink(&profile, "first");
        assert!(
            profile.tick_until(|profile| profile.runs() && !answer_waits(profile)),
            "questions: {:?}",
            profile.open_questions()
        );
        assert!(profile.open_questions().is_empty());
        assert!(profile.path("cloud/a.txt").is_file());
    }

    #[test]
    fn a_local_root_that_gets_other_capitals_is_followed_where_the_volume_folds_case() {
        let mut profile = ChangingProfile::with_one_synced_file("vapor", "cloud");
        std::fs::rename(profile.path("vapor"), profile.path("Vapor")).expect("respell");
        if !profile.path("vapor").exists() {
            // A volume that tells the two spellings apart: the folder of
            // the configuration is gone.
            assert!(
                profile.tick_until(|profile| profile.asks("root-missing (local)")),
                "questions: {:?}",
                profile.open_questions()
            );
            return;
        }
        // The same folder under other capitals: a file written there
        // now syncs, with no question, and each file is checked one
        // time under the new spelling.
        std::fs::write(profile.path("Vapor/second.txt"), b"second").expect("file");
        assert!(
            profile.tick_until(|profile| profile.path("cloud/second.txt").is_file()),
            "questions: {:?}",
            profile.open_questions()
        );
        assert!(profile.runs());
        assert!(profile.open_questions().is_empty());
        assert!(
            profile
                .database()
                .sync_index(&profile.indexed("Vapor", "first.txt"))
                .expect("index")
                .is_some(),
            "the index names the new spelling"
        );
        assert_eq!(
            std::fs::read_dir(profile.path("cloud"))
                .expect("cloud")
                .filter_map(Result::ok)
                .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
                // Where a file holds no tag of its own (Windows), the tag
                // is a file next to it.
                .filter(|entry| !vapor_providers::tags::OpIdTagStore::is_side_file(&entry.path()))
                .count(),
            2,
            "no copy and no conflict"
        );
    }

    #[test]
    fn a_folder_that_was_the_local_root_takes_other_capitals_in_the_cloud_after_a_move_to_its_parent()
     {
        use crate::clock::Clock as _;
        // With transfer workers the runtime before ends on a thread of
        // its own, after its workers, as in the daemon.
        for workers in [false, true] {
            let mut profile = ChangingProfile::with_one_synced_file("Vapor/Work", "cloud-a");
            if workers {
                profile.multi.enable_transfer_workers();
            }
            let tick_until =
                |profile: &mut ChangingProfile, done: &dyn Fn(&ChangingProfile) -> bool| {
                    tick_until_with_a_floor(
                        profile,
                        400,
                        |profile, moves| {
                            if moves {
                                profile.tick();
                            } else {
                                profile.multi.tick_all(profile.clock.now_system());
                            }
                            profile.multi.tick_waker.wait_for_the_workers();
                        },
                        |profile| done(profile),
                    )
                };
            profile.set_folders("Vapor", "cloud-b");
            assert!(
                tick_until(&mut profile, &|profile| profile
                    .asks("root-replaced (local)")),
                "workers: {workers}, questions: {:?}",
                profile.open_questions()
            );
            profile.answer("root-replaced", "reattach");
            assert!(
                tick_until(&mut profile, &|profile| {
                    profile.runs()
                        && profile.path("cloud-b/Work/first.txt").is_file()
                        && profile
                            .database()
                            .sync_index(&profile.indexed("Vapor", "Work/first.txt"))
                            .expect("index")
                            .is_some()
                }),
                "workers: {workers}, questions: {:?}",
                profile.open_questions()
            );

            // No watcher tells of the rename below, and a scan that is on its way
            // when a folder goes leaves the empty one in the cloud.
            assert!(
                tick_until(&mut profile, &|profile| {
                    profile.database().queue_depth().expect("depth") == 0
                }),
                "workers: {workers}, the scan of the new root ends"
            );

            // The folder of the root before is a folder of the root now:
            // other capitals of its name go to the cloud as a rename.
            std::fs::rename(profile.path("Vapor/Work"), profile.path("Vapor/work"))
                .expect("respell");
            let old_root = profile.indexed("Vapor", "Work");
            if old_root.exists() {
                assert_eq!(
                    vapor_shared::paths::stored_spelling(&old_root),
                    vapor_shared::paths::StoredSpelling::Other(profile.indexed("Vapor", "work")),
                    "workers: {workers}"
                );
            }
            let control = Arc::new(RuntimeControl::new());
            profile.multi.attach_control(control.clone());
            control.request_reconcile();
            let names = |folder: PathBuf| -> Vec<String> {
                let mut names: Vec<String> = std::fs::read_dir(folder)
                    .expect("folder")
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| !name.starts_with('.'))
                    .filter(|name| {
                        !vapor_providers::tags::OpIdTagStore::is_side_file(Path::new(name))
                    })
                    .collect();
                names.sort();
                names
            };
            assert!(
                tick_until(&mut profile, &|profile| names(profile.path("cloud-b"))
                    == ["work"]),
                "workers: {workers}, cloud: {:?}, questions: {:?}",
                names(profile.path("cloud-b")),
                profile.open_questions()
            );
            assert_eq!(names(profile.path("cloud-b/work")), ["first.txt"]);
            assert_eq!(profile.database().failed_depth().expect("failed"), 0);
        }
    }

    #[test]
    fn the_cloud_trash_of_a_disabled_profile_loses_the_days_past_the_retention() {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let cloud = temp.path().join("off-cloud");
        let old_day = vapor_providers::filesystem::cloud_trash_root(&cloud).join("2000-01-01");
        std::fs::create_dir_all(&old_day).expect("day");
        std::fs::write(old_day.join("f.bin"), b"f").expect("file");
        // The profile ran before, and adopted that folder.
        let identity = vapor_providers::root_marker::adopt(&cloud, "testdev", SystemTime::now())
            .expect("marker")
            .root_id;
        let mut db =
            DurableStateDb::open(temp.path().join("state/profiles/off/vapor.sqlite")).expect("db");
        crate::root_identity::adopt_cloud(
            &mut db,
            constants::provider::FILESYSTEM,
            &cloud.to_string_lossy(),
            &identity,
            SystemTime::now(),
        )
        .expect("adopted");
        drop(db);
        let profiles = vec![ResolvedProfile {
            id: "off".to_string(),
            name: "off".to_string(),
            provider_kind: constants::provider::FILESYSTEM.to_string(),
            scope: SyncScope {
                local_root: Some(temp.path().join("off-local")),
                cloud_root: cloud.to_string_lossy().into_owned(),
                sync_mode: SyncMode::TwoWay,
            },
            enabled: false,
            invalid: None,
        }];
        let mut multi = MultiProfileRuntime::start_with_state_root(
            profiles,
            EventPathFilterOptions::default(),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            DeviceId::stored("testdev"),
            false,
            Some(temp.path().join("state")),
            crate::resource_budget::EffectiveBudgetConfig::resolve(
                &vapor_shared::config::VaporConfig::default(),
            ),
        )
        .expect("multi runtime");

        multi.tick_all(clock.now_system());
        multi.tick_all(clock.now_system());

        assert!(!old_day.exists(), "the day past the retention went");
    }

    /// A profile in `mode` that is turned off, with a day in the trash
    /// of its cloud folder and an entry in the trash of this device.
    /// Both are past the retention once the clock goes on for 8 days.
    struct OffWithTrash {
        _temp: TempDir,
        clock: Arc<ManualClock>,
        profile: ResolvedProfile,
        multi: MultiProfileRuntime,
        old_day: PathBuf,
        entry: PathBuf,
    }

    fn off_with_trash(mode: SyncMode) -> OffWithTrash {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let cloud = temp.path().join("off-cloud");
        let old_day = vapor_providers::filesystem::cloud_trash_root(&cloud).join("2000-01-01");
        std::fs::create_dir_all(&old_day).expect("day");
        std::fs::write(old_day.join("f.bin"), b"f").expect("file");
        let identity = vapor_providers::root_marker::adopt(&cloud, "testdev", SystemTime::now())
            .expect("marker")
            .root_id;
        let mut db =
            DurableStateDb::open(temp.path().join("state/profiles/off/vapor.sqlite")).expect("db");
        crate::root_identity::adopt_cloud(
            &mut db,
            constants::provider::FILESYSTEM,
            &cloud.to_string_lossy(),
            &identity,
            SystemTime::now(),
        )
        .expect("adopted");
        drop(db);
        // An entry of the trash of this device, with no metadata: its
        // age is the age of its folder.
        let entry = temp.path().join("state/trash/off/100000-0001");
        std::fs::create_dir_all(&entry).expect("entry");
        let profile = ResolvedProfile {
            id: "off".to_string(),
            name: "off".to_string(),
            provider_kind: constants::provider::FILESYSTEM.to_string(),
            scope: SyncScope {
                local_root: Some(temp.path().join("off-local")),
                cloud_root: cloud.to_string_lossy().into_owned(),
                sync_mode: mode,
            },
            enabled: false,
            invalid: None,
        };
        let multi = MultiProfileRuntime::start_with_state_root(
            vec![profile.clone()],
            EventPathFilterOptions::default(),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            DeviceId::stored("testdev"),
            false,
            Some(temp.path().join("state")),
            crate::resource_budget::EffectiveBudgetConfig::resolve(
                &vapor_shared::config::VaporConfig::default(),
            ),
        )
        .expect("multi runtime");
        OffWithTrash {
            _temp: temp,
            clock,
            profile,
            multi,
            old_day,
            entry,
        }
    }

    #[test]
    fn the_trash_of_a_profile_whose_runtime_still_ends_waits_for_its_end() {
        let OffWithTrash {
            _temp,
            clock,
            profile,
            mut multi,
            old_day,
            entry,
        } = off_with_trash(SyncMode::TwoWay);
        // The runtime of the profile, turned off a moment ago, still
        // ends: its thread waits for a call in flight. Both trashes are
        // past the retention.
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            let _ = wait.recv();
        });
        multi.retiring.push((profile, handle));
        clock.advance_system(Duration::from_secs(8 * 86_400));

        multi.tick_all(clock.now_system());
        multi.tick_all(clock.now_system());
        assert!(old_day.exists(), "the cloud trash of a runtime that ends");
        assert!(entry.exists(), "the trash of a runtime that ends");

        drop(release);
        while !multi
            .retiring
            .iter()
            .all(|(_, handle)| handle.is_finished())
        {
            std::thread::yield_now();
        }
        clock.advance(Duration::from_secs(
            constants::trash::PURGE_INTERVAL_SECONDS,
        ));
        multi.tick_all(clock.now_system());
        multi.tick_all(clock.now_system());
        assert!(!old_day.exists(), "the cloud trash after the end");
        assert!(!entry.exists(), "the trash after the end");
    }

    /// The trash of a cloud folder is the one of every device, and a
    /// `pull-only` device deletes nothing in the cloud.
    #[test]
    fn the_purge_of_a_pull_only_profile_that_is_off_leaves_the_trash_of_its_cloud_folder() {
        for (mode, purges) in [(SyncMode::PullOnly, false), (SyncMode::PushOnly, true)] {
            let mut off = off_with_trash(mode);
            off.clock.advance_system(Duration::from_secs(8 * 86_400));
            off.multi.tick_all(off.clock.now_system());
            off.multi.tick_all(off.clock.now_system());
            assert!(!off.entry.exists(), "{mode:?}: the trash of this device");
            assert_eq!(!off.old_day.exists(), purges, "{mode:?}: the cloud trash");
        }
    }

    #[test]
    fn the_cloud_trash_of_a_profile_with_no_runtime_is_purged_only_in_the_folder_that_it_adopted() {
        use crate::root_identity::{RootSide, record_identity};
        let temp = TempDir::new().expect("temp dir");
        let day = 86_400;
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(20_600 * day);
        let retention = Duration::from_secs(7 * day);
        let cloud_with_days = |name: &str| {
            let cloud = temp.path().join(name);
            for day in ["2026-01-01", "2026-01-02"] {
                let folder = vapor_providers::filesystem::cloud_trash_root(&cloud).join(day);
                std::fs::create_dir_all(&folder).expect("day");
                std::fs::write(folder.join("f.bin"), b"f").expect("file");
            }
            vapor_shared::paths::canonicalize(&cloud).expect("canonical cloud folder")
        };
        let marker_of = |cloud: &Path| {
            vapor_providers::root_marker::adopt(cloud, "testdev", SystemTime::now())
                .expect("marker")
                .root_id
        };
        // The database of a profile that adopted a cloud root with
        // `identity`.
        let database = |name: &str, identity: Option<&str>| {
            let path = temp.path().join(format!("{name}.sqlite"));
            let mut db = DurableStateDb::open(&path).expect("state db");
            if let Some(identity) = identity {
                record_identity(&mut db, RootSide::Cloud, identity, now).expect("identity");
            }
            path
        };
        let days_left = |cloud: &Path| -> Vec<String> {
            let mut days: Vec<String> =
                std::fs::read_dir(vapor_providers::filesystem::cloud_trash_root(cloud))
                    .expect("trash")
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| name != constants::provider::CLOUD_TRASH_COMPARING_DIRECTORY)
                    .collect();
            days.sort();
            days
        };

        // The adopted folder, with a deletion whose comparison did not
        // end: its file is in the comparing area.
        let stored = cloud_with_days("stored");
        let compared = vapor_providers::filesystem::cloud_trash_root(&stored)
            .join(constants::provider::CLOUD_TRASH_COMPARING_DIRECTORY)
            .join("0123456789abcdef/default/0123456789abcdef-0/f.bin");
        std::fs::create_dir_all(compared.parent().expect("a folder")).expect("entry");
        std::fs::write(&compared, b"c").expect("file");
        let stored_db = database("stored", Some(&marker_of(&stored)));
        // A profile that holds for a replaced cloud root: the folder at
        // its path has a marker with another identity.
        let replaced = cloud_with_days("replaced");
        marker_of(&replaced);
        let replaced_db = database("replaced", Some("the-folder-it-adopted"));
        // A profile that never ran has no database.
        let never_ran = cloud_with_days("never-ran");
        // A profile that ran and never adopted its cloud root.
        let not_adopted = cloud_with_days("not-adopted");
        let not_adopted_db = database("not-adopted", None);
        // A database that cannot be read keeps its trash whole.
        let unreadable = cloud_with_days("unreadable");
        let unreadable_db = temp.path().join("unreadable.sqlite");
        std::fs::write(&unreadable_db, b"not a database").expect("damaged");
        // A root that the profile adopted with no identity: nothing
        // tells that the folder at the path is that root.
        let by_place = cloud_with_days("by-place");
        let by_place_db = database("by-place", Some(""));

        let purged = purge_cloud_trashes(
            &[
                (stored.clone(), stored_db),
                (replaced.clone(), replaced_db),
                (never_ran.clone(), temp.path().join("none.sqlite")),
                (not_adopted.clone(), not_adopted_db),
                (unreadable.clone(), unreadable_db),
                (by_place.clone(), by_place_db),
            ],
            retention,
            now,
        );

        assert_eq!(purged, 2);
        assert!(days_left(&stored).is_empty());
        assert!(compared.is_file(), "the purge reached the comparing area");
        for kept in [&replaced, &never_ran, &not_adopted, &unreadable, &by_place] {
            assert_eq!(
                days_left(kept),
                vec!["2026-01-01", "2026-01-02"],
                "{} keeps its trash",
                kept.display()
            );
        }
        assert!(
            !temp.path().join("none.sqlite").exists(),
            "the purge makes no database"
        );
    }
    /// A gate in a call that acts in the cloud, before the call reports
    /// its record: a test holds the call on its worker, and lets it go.
    #[derive(Default)]
    struct WorkGate {
        held: Mutex<bool>,
        waiting: Mutex<crate::runtime::HeldWorkers>,
        opened: std::sync::Condvar,
        passes: Mutex<usize>,
    }

    impl WorkGate {
        fn hold(&self) {
            *self.held.lock().expect("lock") = true;
        }

        fn release(&self) {
            let mut held = self.held.lock().expect("lock");
            *held = false;
            self.waiting.lock().expect("workers").lets_all_go();
            self.opened.notify_all();
        }

        fn pass(&self) {
            *self.passes.lock().expect("lock") += 1;
            let mut held = self.held.lock().expect("lock");
            while *held {
                self.waiting.lock().expect("workers").holds_this_one();
                held = self.opened.wait(held).expect("lock");
            }
        }

        fn passes(&self) -> usize {
            *self.passes.lock().expect("lock")
        }
    }

    /// What every provider of [`HeldProfile`] shares: each runtime of
    /// the profile gets a provider of its own.
    #[derive(Clone, Default)]
    struct HeldWork {
        gate: Arc<WorkGate>,
        /// The gate of the compared deletion of `last.txt`.
        last: Arc<WorkGate>,
        /// The gate of the upload of `slow.txt`.
        upload: Arc<WorkGate>,
        /// The upload of `slow.txt` panics after its gate.
        upload_panics: Arc<std::sync::atomic::AtomicBool>,
        /// The gate of each poll of a folder on a disk.
        poll: Arc<WorkGate>,
        /// The cloud of the other kinds cannot be reached.
        away: Arc<std::sync::atomic::AtomicBool>,
        /// What the providers reported, each with its kind.
        changes: Arc<Mutex<Vec<(&'static str, vapor_providers::FollowUpChange)>>>,
        /// The records that a new runtime handed back to its provider.
        resumed: Arc<Mutex<Vec<String>>>,
        /// The files that a move of files that do not sync took out.
        moved: Arc<Mutex<Vec<String>>>,
    }

    impl HeldWork {
        fn report(&self, kind: &'static str, record: String) {
            self.changes
                .lock()
                .expect("lock")
                .push((kind, vapor_providers::FollowUpChange::Started(record)));
        }
    }

    /// The filesystem provider, which holds each compared deletion and
    /// each file of a move of files that do not sync at the gate of its
    /// [`HeldWork`], and reports a record for it after the gate, as a
    /// provider that compares what it takes out does.
    struct HeldWorkProvider {
        /// The kind of the profile: a folder on a disk stands in for
        /// the cloud of any other kind.
        kind: &'static str,
        /// The folder that stands in for the top of the cloud of any
        /// other kind. `None` for a folder on a disk.
        top: Option<PathBuf>,
        inner: vapor_providers::FilesystemProvider,
        _feed: vapor_providers::filesystem::ManualFeedHandle,
        work: HeldWork,
    }

    impl HeldWorkProvider {
        /// The folder on this disk of the cloud folder `dir`.
        fn folder(&self, dir: &str) -> Result<String, vapor_providers::ProviderError> {
            let Some(top) = &self.top else {
                return Ok(dir.to_string());
            };
            if self.work.away.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(vapor_providers::ProviderError::transient(
                    "the cloud cannot be reached",
                ));
            }
            let folder = top.join(dir.trim_start_matches('/'));
            Ok(folder.to_str().expect("a text path").to_string())
        }
    }

    impl vapor_providers::Provider for HeldWorkProvider {
        fn name(&self) -> &'static str {
            self.kind
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn content_hash_algorithm(&self) -> vapor_providers::HashAlgorithm {
            self.inner.content_hash_algorithm()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), vapor_providers::ProviderError> {
            self.inner.ensure_cloud_root(&self.folder(dir)?)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.take_cloud_root(&self.folder(dir)?, identity)
        }
        fn root_identity(
            &self,
            dir: &str,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.root_identity(&self.folder(dir)?)
        }
        fn adopt_root(
            &self,
            dir: &str,
            device_id: &str,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.adopt_root(&self.folder(dir)?, device_id)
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
            if request.remote_path.to_string() == "slow.txt" {
                self.work.upload.pass();
                assert!(
                    !self
                        .work
                        .upload_panics
                        .load(std::sync::atomic::Ordering::SeqCst),
                    "the upload of slow.txt panics"
                );
            }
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
            if seen.is_some() {
                let gate = if path.to_string() == "last.txt" {
                    &self.work.last
                } else {
                    &self.work.gate
                };
                gate.pass();
                self.work
                    .report(self.kind, format!("compare the deletion of {path}"));
            }
            self.inner.delete(path, op_id, seen)
        }
        fn move_object(
            &self,
            from: &vapor_providers::RemotePath,
            to: &vapor_providers::RemotePath,
            op_id: &str,
            folder_known: Option<&vapor_providers::RemotePath>,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<(), vapor_providers::ProviderError> {
            self.inner.move_object(from, to, op_id, folder_known, seen)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            if self.top.is_none() {
                self.work.poll.pass();
            }
            self.inner.poll_changes(cursor, max)
        }
        fn remove_unlisted(
            &self,
            _folder: &vapor_providers::RemotePath,
            objects: &[vapor_providers::UnlistedObject],
            go_on: &dyn Fn() -> bool,
        ) -> Result<vapor_providers::UnlistedRemoval, vapor_providers::ProviderError> {
            let mut removal = vapor_providers::UnlistedRemoval::default();
            for (index, object) in objects.iter().enumerate() {
                if !go_on() {
                    removal.not_reached.extend_from_slice(&objects[index..]);
                    break;
                }
                self.work.gate.pass();
                self.work
                    .report(self.kind, format!("move {} to the trash", object.name));
                self.work
                    .moved
                    .lock()
                    .expect("lock")
                    .push(object.name.clone());
                removal.removed.push(object.clone());
            }
            Ok(removal)
        }
        fn take_follow_up_changes(&self) -> Vec<vapor_providers::FollowUpChange> {
            let mut changes = self.work.changes.lock().expect("lock");
            let (own, others) = std::mem::take(&mut *changes)
                .into_iter()
                .partition(|(kind, _)| *kind == self.kind);
            *changes = others;
            let own: Vec<_> = own;
            own.into_iter().map(|(_, change)| change).collect()
        }
        fn resume_follow_ups(&self, records: Vec<String>) -> Vec<String> {
            self.work.resumed.lock().expect("lock").extend(records);
            Vec::new()
        }
    }

    /// One profile, `only`, in `two-way`, with `doc.txt` synced, or the
    /// files of [`held_profile_with`], and the workers on. Its providers
    /// are [`HeldWorkProvider`]s.
    struct HeldProfile {
        temp: TempDir,
        clock: Arc<ManualClock>,
        multi: MultiProfileRuntime,
        config_path: PathBuf,
        local: PathBuf,
        cloud: PathBuf,
        work: HeldWork,
    }

    fn held_profile_config(local: &Path, cloud: &Path, mode: &str) -> String {
        serde_json::json!({
            "profiles": [{
                "id": "only",
                "localRoot": local,
                "cloudRoot": cloud,
                "syncMode": mode,
            }]
        })
        .to_string()
    }

    fn held_profile() -> HeldProfile {
        held_profile_with(&["doc.txt"])
    }

    fn held_profile_with(files: &[&str]) -> HeldProfile {
        held_profile_in(files, false)
    }

    /// [`held_profile_with`], and with `neighbour` a second profile,
    /// `other`, on folders of its own.
    fn held_profile_in(files: &[&str], neighbour: bool) -> HeldProfile {
        let temp = TempDir::new().expect("temp dir");
        let clock = Arc::new(ManualClock::at_now());
        let folder = |name: &str| {
            let path = temp.path().join(name);
            std::fs::create_dir_all(&path).expect("folder");
            vapor_shared::paths::canonicalize(&path).expect("canonical folder")
        };
        let (local, cloud) = (folder("local"), folder("cloud"));
        let (other_local, other_cloud) = (folder("other-local"), folder("other-cloud"));
        for file in files {
            std::fs::write(local.join(file), b"kept").expect("file");
        }
        let config_path = temp.path().join("vapor.json");
        let mut config: serde_json::Value =
            serde_json::from_str(&held_profile_config(&local, &cloud, "two-way")).expect("json");
        if neighbour {
            config["profiles"]
                .as_array_mut()
                .expect("profiles")
                .push(serde_json::json!({
                    "id": "other",
                    "localRoot": other_local,
                    "cloudRoot": other_cloud,
                }));
        }
        std::fs::write(&config_path, config.to_string()).expect("config");
        let work = HeldWork::default();
        let shared = work.clone();
        let root = cloud.clone();
        let top = vapor_shared::paths::canonicalize(temp.path()).expect("canonical folder");
        PROVIDERS_OF_THE_TEST.with(|make| {
            *make.borrow_mut() = Some(Box::new(move |kind: &str, profile_id: &str| {
                let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> = Arc::new(
                    vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host(),
                );
                let kind = *constants::provider::ALL
                    .iter()
                    .find(|known| **known == kind)
                    .expect("a kind of provider");
                let on_disk = kind == constants::provider::FILESYSTEM;
                // Another kind starts at the top of its cloud, and makes no
                // folder before the daemon asks for one.
                let root = match (on_disk, profile_id) {
                    (false, _) => &top,
                    (true, "other") => &other_cloud,
                    (true, _) => &root,
                };
                let (inner, feed) =
                    vapor_providers::FilesystemProvider::with_manual_feed(root, caps)
                        .expect("provider");
                Box::new(HeldWorkProvider {
                    kind,
                    top: (!on_disk).then(|| top.clone()),
                    inner,
                    _feed: feed,
                    work: shared.clone(),
                })
            }));
        });
        let mut multi = daemon_from_config(&temp, &config_path, clock.clone());
        multi.enable_transfer_workers();
        let mut fixture = HeldProfile {
            temp,
            clock,
            multi,
            config_path,
            local,
            cloud,
            work,
        };
        assert!(
            fixture.tick_until(200, |fixture| {
                files.iter().all(|file| fixture.cloud.join(file).is_file())
                    && fixture.multi.runtime_for("only").is_some_and(|runtime| {
                        runtime
                            .state_db()
                            .queue_depth()
                            .is_ok_and(|depth| depth == 0)
                    })
            }),
            "the files are synced"
        );
        fixture
    }

    impl Drop for HeldProfile {
        /// Opens the gates, also when the test fails, and waits for the
        /// threads that end the workers: one that outlived the test
        /// would make its folder again. A thread that still waits after
        /// 30 seconds fails a test that passed, and a test that failed
        /// leaves it behind, so a wait that never ends is no hang.
        fn drop(&mut self) {
            self.work.gate.release();
            self.work.last.release();
            self.work.upload.release();
            self.work.poll.release();
            let mut ends: Vec<std::thread::JoinHandle<()>> = self
                .multi
                .slots
                .iter_mut()
                .filter_map(|slot| slot.workers_end.take())
                .collect();
            ends.extend(self.multi.retiring.drain(..).map(|(_, retire)| retire));
            let deadline = Instant::now() + Duration::from_secs(30);
            while ends.iter().any(|end| !end.is_finished()) && Instant::now() < deadline {
                self.multi
                    .tick_waker
                    .wait_timeout(Duration::from_millis(20));
            }
            let mut still_waiting = 0;
            for end in ends {
                if end.is_finished() {
                    let _ = end.join();
                } else {
                    still_waiting += 1;
                }
            }
            assert!(
                still_waiting == 0 || std::thread::panicking(),
                "{still_waiting} threads that end workers still wait after 30 seconds"
            );
        }
    }

    impl HeldProfile {
        /// Ticks, 6 seconds later each time, until `done`, with the floor
        /// of [`tick_until_with_a_floor`].
        fn tick_until(&mut self, ticks: usize, done: impl Fn(&mut Self) -> bool) -> bool {
            tick_until_with_a_floor(
                self,
                ticks,
                |fixture, moves| {
                    if moves {
                        fixture.clock.advance(Duration::from_secs(6));
                        fixture.clock.advance_system(Duration::from_secs(6));
                    }
                    fixture.tick_and_wait();
                },
                done,
            )
        }

        /// `ticks` ticks, 6 seconds later each time.
        fn tick_times(&mut self, ticks: usize) {
            for _ in 0..ticks {
                self.clock.advance(Duration::from_secs(6));
                self.clock.advance_system(Duration::from_secs(6));
                self.tick_and_wait();
            }
        }

        fn tick_and_wait(&mut self) {
            self.multi.tick_all(self.clock.now_system());
            self.multi.tick_waker.wait_for_the_workers();
        }

        /// Waits with no tick until `done`, 30 seconds at most: a
        /// worker or a thread of the daemon wakes the tick waker.
        fn wait_until(&mut self, done: impl Fn(&mut Self) -> bool) -> bool {
            let end = Instant::now() + Duration::from_secs(30);
            while Instant::now() < end {
                if done(self) {
                    return true;
                }
                self.multi
                    .tick_waker
                    .wait_timeout(Duration::from_millis(20));
            }
            done(self)
        }

        /// Removes `doc.txt` on this device, and ticks until its
        /// deletion in the cloud holds at the gate, before its record.
        fn delete_and_hold(&mut self) {
            self.work.gate.hold();
            self.delete("doc.txt");
            assert!(
                self.tick_until(300, |fixture| fixture.work.gate.passes() > 0),
                "the deletion reaches the cloud"
            );
        }

        /// Ticks once, 6 seconds later, and opens the gates when the tick
        /// has not returned after 10 seconds. Whether it returned in that
        /// time.
        fn tick_returns(&mut self) -> bool {
            let (tick_ended, ended) = std::sync::mpsc::channel::<()>();
            let work = self.work.clone();
            let opener = std::thread::spawn(move || {
                let returned = ended.recv_timeout(Duration::from_secs(10)).is_ok();
                if !returned {
                    work.gate.release();
                    work.last.release();
                    work.upload.release();
                }
                returned
            });
            self.clock.advance(Duration::from_secs(6));
            self.clock.advance_system(Duration::from_secs(6));
            self.multi.tick_all(self.clock.now_system());
            let _ = tick_ended.send(());
            opener.join().expect("the opener")
        }

        /// Writes `name` in `folder` on this device, as the watcher of
        /// `profile` reports it.
        fn create(&mut self, profile: &str, folder: &Path, name: &str) {
            let file = folder.join(name);
            std::fs::write(&file, b"new").expect("the local file");
            let observed_at = self.clock.now_system();
            let runtime = self.multi.runtime_for(profile).expect("runtime");
            let recorder = runtime.event_recorder().expect("recorder");
            crate::fs_events::FsEventRecording::record_event(
                recorder.as_ref(),
                FsEventRecord {
                    path: file,
                    kind: crate::fs_events::FsEventKind::Created,
                    observed_at,
                },
            );
        }

        /// Removes `name` on this device, as the watcher reports it.
        fn delete(&mut self, name: &str) {
            let file = self.local.join(name);
            std::fs::remove_file(&file).expect("the local deletion");
            let observed_at = self.clock.now_system();
            let runtime = self.multi.runtime_for("only").expect("runtime");
            let recorder = runtime.event_recorder().expect("recorder");
            crate::fs_events::FsEventRecording::record_event(
                recorder.as_ref(),
                FsEventRecord {
                    path: file,
                    kind: crate::fs_events::FsEventKind::Removed,
                    observed_at,
                },
            );
        }

        /// Suspends the profile: one tick that the state database does
        /// not save ends its runtime.
        fn suspend(&mut self) {
            let database = self
                .multi
                .runtime_for("only")
                .expect("runtime")
                .state_db_mut();
            database.begin_batch().expect("begin");
            database.fail_the_commit_of_the_open_batch();
            self.multi.tick_all(self.clock.now_system());
            assert_eq!(
                self.multi.failed_profile_count(),
                1,
                "the profile is suspended"
            );
        }

        /// The records in the state database of the profile.
        fn stored_records(&self) -> Vec<String> {
            let path = self
                .temp
                .path()
                .join("state")
                .join(constants::runtime::PROFILES_DIRECTORY_NAME)
                .join("only")
                .join(constants::runtime::SQLITE_DATABASE_FILE_NAME);
            crate::state_db::DurableStateDb::open(path)
                .expect("state db")
                .states_with_prefix(constants::provider::FOLLOW_UP_STATE_KEY_PREFIX)
                .expect("records")
                .into_iter()
                .map(|entry| entry.value)
                .collect()
        }

        fn resumed(&self) -> Vec<String> {
            self.work.resumed.lock().expect("lock").clone()
        }

        fn state_db(&mut self) -> &mut DurableStateDb {
            self.multi
                .runtime_for("only")
                .expect("runtime")
                .state_db_mut()
        }

        /// The questions that wait for an answer.
        fn questions(&mut self) -> Vec<crate::state_db::DecisionRecord> {
            self.state_db().decisions(false).expect("decisions")
        }

        /// Leaves work that is for the cloud of now: the provider still
        /// owes the comparison of a deletion, `doc.txt`, and the queue
        /// holds a deletion that did not reach the cloud, `queued.txt`.
        fn owe_and_queue(&mut self) {
            self.delete_and_hold();
            self.work.gate.release();
            assert!(
                self.tick_until(300, |fixture| {
                    fixture.stored_records() == [RECORD_OF_THE_DELETION]
                }),
                "the provider owes the comparison"
            );
            let queued = self.local.join("queued.txt");
            std::fs::remove_file(&queued).expect("the local deletion");
            let now = self.clock.now_system();
            self.state_db()
                .enqueue_intent(
                    &queued,
                    crate::event_intents::PendingIntentKind::Delete,
                    now,
                )
                .expect("intent");
        }

        /// Gives the profile Google Drive, with the cloud folder
        /// `/new-cloud`, while the daemon runs. Returns the folder on
        /// this disk that stands in for it.
        fn change_the_provider(&mut self, mode: &str) -> PathBuf {
            let mut config: serde_json::Value = serde_json::from_str(&held_profile_config(
                &self.local,
                Path::new("/new-cloud"),
                mode,
            ))
            .expect("json");
            config["profiles"][0]["provider"] = constants::provider::GDRIVE.into();
            rewrite_config(&self.config_path, &config.to_string(), 5);
            self.temp.path().join("new-cloud")
        }

        /// Gives the profile the provider and the folder that it had.
        fn set_the_provider_back(&mut self) {
            let config = held_profile_config(&self.local, &self.cloud, "two-way");
            rewrite_config(&self.config_path, &config, 10);
        }

        /// Whether the profile runs with the provider `kind`.
        fn runs_with(&mut self, kind: &str) -> bool {
            self.multi
                .runtime_for("only")
                .is_some_and(|runtime| runtime.provider_name() == kind)
        }
    }

    const RECORD_OF_THE_DELETION: &str = "compare the deletion of doc.txt";

    #[test]
    fn a_profile_that_gets_another_provider_fills_its_folder_and_deletes_nothing() {
        let mut fixture = held_profile_with(&["doc.txt", "queued.txt", "kept.txt"]);
        fixture.owe_and_queue();
        let new_cloud = fixture.change_the_provider("two-way");
        assert!(
            fixture.tick_until(300, |fixture| {
                fixture.runs_with(constants::provider::GDRIVE)
                    && new_cloud.join("kept.txt").is_file()
                    && fixture.state_db().queue_depth().expect("queue") == 0
            }),
            "the new folder is made and filled"
        );
        fixture.tick_times(20);

        assert_eq!(fixture.questions(), [], "a first contact asks nothing");
        assert_eq!(fixture.stored_records(), Vec::<String>::new());
        assert_eq!(
            fixture.resumed(),
            Vec::<String>::new(),
            "the new provider gets no work of the one before"
        );
        assert!(fixture.local.join("kept.txt").is_file());
        assert!(!new_cloud.join("queued.txt").exists());
        for file in ["queued.txt", "kept.txt"] {
            assert!(
                fixture.cloud.join(file).is_file(),
                "{file}: the change deleted a file in the folder of the provider before"
            );
        }
    }

    #[test]
    fn a_provider_that_is_set_back_before_the_new_one_answers_goes_on_with_its_work() {
        let mut fixture = held_profile_with(&["doc.txt", "queued.txt", "kept.txt"]);
        fixture.owe_and_queue();
        // It also asked for fewer requests, for a day.
        let now = fixture.clock.now_system();
        let until = (now + Duration::from_secs(24 * 60 * 60))
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("a time after 1970")
            .as_millis();
        fixture
            .state_db()
            .set_state(
                constants::state::RETRY_SLOWDOWN_UNTIL_KEY,
                &until.to_string(),
                now,
            )
            .expect("the slowdown");
        let is_slowed = |fixture: &mut HeldProfile| {
            let runtime = fixture.multi.runtime_for("only").expect("runtime");
            runtime.app().retry_slowdown_until().is_some()
        };
        fixture
            .work
            .away
            .store(true, std::sync::atomic::Ordering::SeqCst);
        fixture.change_the_provider("two-way");
        assert!(
            fixture.tick_until(300, |fixture| {
                fixture.runs_with(constants::provider::GDRIVE)
            }),
            "the profile runs with the new provider"
        );
        fixture.tick_times(20);
        assert_eq!(fixture.stored_records(), [RECORD_OF_THE_DELETION]);
        assert_eq!(
            fixture.resumed(),
            Vec::<String>::new(),
            "the new provider gets no work of the one before"
        );
        assert!(!is_slowed(&mut fixture), "the new provider did not ask");

        fixture.set_the_provider_back();
        assert!(
            fixture.tick_until(300, |fixture| {
                fixture.runs_with(constants::provider::FILESYSTEM)
                    && !fixture.cloud.join("queued.txt").exists()
            }),
            "the deletion that waited reaches the cloud"
        );
        assert_eq!(fixture.resumed(), [RECORD_OF_THE_DELETION]);
        assert!(is_slowed(&mut fixture), "its slowdown still holds");
        assert_eq!(fixture.questions(), [], "it is the folder of the profile");
        assert!(fixture.cloud.join("kept.txt").is_file());
    }

    #[test]
    fn a_poll_that_hangs_holds_up_its_own_provider_and_no_other() {
        let mut fixture = held_profile_with(&["kept.txt"]);
        let polls_before = fixture.work.poll.passes();
        fixture.work.poll.hold();
        assert!(
            fixture.tick_until(300, |fixture| fixture.work.poll.passes() > polls_before),
            "a poll of the folder on the disk hangs"
        );
        let polls = fixture.work.poll.passes();
        let new_cloud = fixture.change_the_provider("two-way");
        assert!(
            fixture.tick_until(300, |_| new_cloud.join("kept.txt").is_file()),
            "the new folder is filled while the poll hangs"
        );

        // The provider that comes back still polls after that poll.
        fixture.set_the_provider_back();
        let asks = |fixture: &mut HeldProfile| {
            fixture.runs_with(constants::provider::FILESYSTEM) && !fixture.questions().is_empty()
        };
        assert!(
            fixture.tick_until(300, asks),
            "the daemon asks about the folder that exists"
        );
        let question = fixture.questions().remove(0);
        let now = fixture.clock.now_system();
        fixture
            .state_db()
            .resolve_decision(question.id, crate::root_identity::OPTION_REATTACH, now)
            .expect("resolve");
        fixture.tick_times(40);
        assert_eq!(fixture.questions(), []);
        assert_eq!(fixture.work.poll.passes(), polls, "it waits");
        fixture.work.poll.release();
        assert!(
            fixture.tick_until(300, |fixture| fixture.work.poll.passes() > polls),
            "it polls when that poll is over"
        );
    }

    #[test]
    fn a_profile_that_gets_another_provider_asks_about_a_folder_that_exists_and_merges_it() {
        let mut fixture = held_profile_with(&["doc.txt", "queued.txt", "kept.txt"]);
        fixture.owe_and_queue();
        let new_cloud = fixture.temp.path().join("new-cloud");
        std::fs::create_dir(&new_cloud).expect("a folder of the new provider");
        for file in ["queued.txt", "theirs.txt"] {
            std::fs::write(new_cloud.join(file), b"theirs").expect("its file");
        }
        fixture.change_the_provider("two-way");
        assert!(
            fixture.tick_until(300, |fixture| {
                fixture.runs_with(constants::provider::GDRIVE)
                    && fixture
                        .questions()
                        .iter()
                        .any(|question| question.kind == crate::root_identity::DECISION_KIND)
            }),
            "the daemon asks about the folder"
        );
        fixture.tick_times(20);
        assert!(!new_cloud.join("kept.txt").exists() && !fixture.local.join("theirs.txt").exists());

        let question = fixture.questions().remove(0);
        let now = fixture.clock.now_system();
        fixture
            .state_db()
            .resolve_decision(question.id, crate::root_identity::OPTION_REATTACH, now)
            .expect("resolve");
        assert!(
            fixture.tick_until(300, |fixture| {
                fixture.local.join("theirs.txt").is_file()
                    && fixture.local.join("queued.txt").is_file()
                    && new_cloud.join("kept.txt").is_file()
            }),
            "the two sides merge"
        );
        fixture.tick_times(20);
        // The queued deletion was for the folder of the provider before.
        for folder in [&fixture.local, &new_cloud] {
            assert_eq!(
                std::fs::read(folder.join("queued.txt")).expect("merged"),
                b"theirs"
            );
        }
        for file in ["queued.txt", "kept.txt"] {
            assert!(fixture.cloud.join(file).is_file(), "{file}");
        }
    }

    #[test]
    fn a_pull_only_profile_that_gets_another_provider_makes_no_empty_source() {
        let mut fixture = held_profile_with(&["doc.txt", "queued.txt", "kept.txt"]);
        fixture.owe_and_queue();
        let new_cloud = fixture.change_the_provider("pull-only");
        assert!(
            fixture.tick_until(300, |fixture| {
                fixture.runs_with(constants::provider::GDRIVE)
                    && fixture.questions().iter().any(|question| {
                        question.kind == crate::root_identity::MISSING_DECISION_KIND
                    })
            }),
            "the profile waits for the folder"
        );
        fixture.tick_times(20);
        assert!(!new_cloud.exists());
        assert!(fixture.local.join("kept.txt").is_file());
    }

    #[test]
    fn a_suspended_profile_stores_the_record_of_a_deletion_that_ends_after_the_suspension() {
        let mut fixture = held_profile();
        fixture.delete_and_hold();
        fixture.suspend();

        fixture.work.gate.release();
        assert!(
            fixture.wait_until(|fixture| !fixture.stored_records().is_empty()),
            "the record of the deletion is stored"
        );
        assert_eq!(fixture.stored_records(), [RECORD_OF_THE_DELETION]);
        assert!(!fixture.cloud.join("doc.txt").exists());
        assert_eq!(fixture.multi.failed_profile_count(), 1);
    }

    #[test]
    fn a_suspended_profile_stores_the_record_of_a_deletion_that_ends_while_another_one_still_acts()
    {
        let mut fixture = held_profile_with(&["doc.txt", "last.txt"]);
        fixture
            .multi
            .runtime_for("only")
            .expect("runtime")
            .set_stop_wait_for_deletions(Duration::from_millis(50));
        fixture.work.gate.hold();
        fixture.work.last.hold();
        fixture.delete("doc.txt");
        fixture.delete("last.txt");
        assert!(
            fixture.tick_until(300, |fixture| {
                fixture.work.gate.passes() > 0 && fixture.work.last.passes() > 0
            }),
            "both deletions reach the cloud"
        );
        fixture.suspend();

        // The first wait of the suspension ended with both deletions
        // held; then one of them ends.
        let first_wait_ended = Instant::now() + Duration::from_millis(200);
        fixture.wait_until(|_| Instant::now() >= first_wait_ended);
        fixture.work.gate.release();
        assert!(
            fixture.wait_until(|fixture| !fixture.stored_records().is_empty()),
            "the record of the deletion that ended is stored"
        );
        assert_eq!(fixture.stored_records(), [RECORD_OF_THE_DELETION]);
        assert!(
            fixture.cloud.join("last.txt").exists(),
            "the other deletion still acts"
        );
    }

    #[test]
    fn a_suspended_profile_stores_the_record_that_its_tick_took_and_did_not_save() {
        let mut fixture = held_profile();
        fixture.delete_and_hold();
        fixture.work.gate.release();
        assert!(
            fixture.wait_until(|fixture| !fixture.work.changes.lock().expect("lock").is_empty()),
            "the deletion reports its record"
        );

        // The tick that the state database does not save takes the
        // record from the provider.
        fixture.suspend();
        assert!(fixture.work.changes.lock().expect("lock").is_empty());
        assert!(
            fixture.wait_until(|fixture| !fixture.stored_records().is_empty()),
            "the record is stored"
        );
        assert_eq!(fixture.stored_records(), [RECORD_OF_THE_DELETION]);
    }

    /// The profile is turned off, or it changed. No scan comes to its folder
    /// after that.
    #[test]
    fn a_profile_that_leaves_ends_its_old_files() {
        for with_workers in [true, false] {
            let mut fixture = held_profile();
            let original = fixture.local.join("doc.txt");
            let aside = crate::conflict::aside_path(
                &original,
                &format!("the-profile-leaves-{with_workers}"),
            );
            std::fs::write(&aside, b"old").expect("an old version");
            let file = crate::files_aside::FileAside::at(&aside, &original, "replaced")
                .expect("a look")
                .expect("a file");
            let passes = fixture
                .multi
                .runtime_for("only")
                .expect("runtime")
                .files_aside();
            passes.files().add(file);
            fixture.multi.transfer_workers = with_workers;

            let slot = fixture.multi.slots.remove(0);
            let now = fixture.clock.now_system();
            fixture.multi.retire_slot(slot, now, Retirement::Held);
            for (_, end) in fixture.multi.retiring.drain(..) {
                end.join().expect("the end of the runtime");
            }

            assert!(!aside.exists(), "with workers: {with_workers}");
            assert!(original.exists());
        }
    }

    #[test]
    fn a_stop_whose_flush_could_not_store_a_record_stores_it_at_its_end() {
        let mut fixture = held_profile();
        fixture.delete_and_hold();
        fixture.work.gate.release();
        assert!(
            fixture.wait_until(|fixture| !fixture.work.changes.lock().expect("lock").is_empty()),
            "the deletion reports its record"
        );

        let now = fixture.clock.now_system();
        let runtime = fixture.multi.runtime_for("only").expect("runtime");
        runtime.state_db_mut().fail_writes(
            "INSERT",
            "state_entries",
            &format!(
                "NEW.key LIKE '{}%'",
                constants::provider::FOLLOW_UP_STATE_KEY_PREFIX
            ),
        );
        assert!(
            runtime.flush_and_stop_deletions(now).is_err(),
            "the flush cannot store the record"
        );
        runtime.state_db_mut().clear_write_faults();

        // The last pass over the old files comes after the record: it can
        // take the rest of the time, and the record cannot be made again.
        let original = runtime
            .sync_scope()
            .local_root
            .clone()
            .expect("a local folder")
            .join("old.txt");
        let aside = crate::conflict::aside_path(&original, "waits-at-the-stop-1");
        std::fs::write(&aside, b"old").expect("an old version");
        let file = crate::files_aside::FileAside::at(&aside, &original, "replaced")
            .expect("a look")
            .expect("a file");
        let database = runtime.state_db().path().to_path_buf();
        let stored_at_the_question = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
        let passes = runtime.files_aside();
        passes.files().add(file);
        passes.ask(Arc::new(vapor_platform::InMemoryOpenFiles::answering({
            let stored = stored_at_the_question.clone();
            move |_| {
                let records = crate::root_identity::read_stored(&database, |state_db| {
                    state_db
                        .count_states_with_prefix(constants::provider::FOLLOW_UP_STATE_KEY_PREFIX)
                });
                let records = records.expect("a read").expect("a database");
                stored.store(records, std::sync::atomic::Ordering::SeqCst);
                vapor_platform::Hold::Nobody
            }
        })));
        runtime
            .end_compared_deletions(Instant::now() + Duration::from_secs(60))
            .expect("the end of the stop");
        assert_eq!(fixture.stored_records(), [RECORD_OF_THE_DELETION]);
        let stored = stored_at_the_question.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(stored, 1, "the record was there at the question");
    }

    /// Holds the upload of `slow.txt` at its gate, suspends the profile
    /// `only`, and lets the time of its next try come.
    fn hold_an_upload_past_the_next_try(fixture: &mut HeldProfile) {
        fixture.work.upload.hold();
        let local = fixture.local.clone();
        fixture.create("only", &local, "slow.txt");
        assert!(
            fixture.tick_until(300, |fixture| fixture.work.upload.passes() > 0),
            "the upload reaches the cloud"
        );
        fixture.suspend();
        fixture.clock.advance(Duration::from_secs(61));
        fixture.clock.advance_system(Duration::from_secs(61));
    }

    #[test]
    fn a_suspended_profile_is_composed_after_a_transfer_of_its_earlier_run_and_the_other_profiles_go_on()
     {
        let mut fixture = held_profile_in(&["doc.txt"], true);
        hold_an_upload_past_the_next_try(&mut fixture);

        assert!(
            fixture.tick_returns(),
            "the tick goes on while the upload of the earlier run holds"
        );
        assert_eq!(fixture.multi.failed_profile_count(), 1);
        let other_local =
            vapor_shared::paths::canonicalize(&fixture.temp.path().join("other-local"))
                .expect("canonical folder");
        fixture.create("other", &other_local, "next.txt");
        assert!(
            fixture.tick_until(100, |fixture| {
                fixture.temp.path().join("other-cloud/next.txt").is_file()
            }),
            "the other profile syncs"
        );
        assert_eq!(
            fixture.multi.failed_profile_count(),
            1,
            "no runtime of the profile starts while the upload holds"
        );

        fixture.work.upload.release();
        assert!(
            fixture.tick_until(100, |fixture| fixture.multi.failed_profile_count() == 0),
            "the profile is composed again"
        );
    }

    #[test]
    fn a_suspended_profile_is_composed_after_a_job_of_its_earlier_run_that_panics() {
        let mut fixture = held_profile();
        fixture
            .work
            .upload_panics
            .store(true, std::sync::atomic::Ordering::SeqCst);
        hold_an_upload_past_the_next_try(&mut fixture);
        assert!(fixture.tick_returns(), "the tick goes on");
        assert_eq!(fixture.multi.failed_profile_count(), 1);

        fixture.work.upload.release();
        assert!(
            fixture.tick_until(100, |fixture| fixture.multi.failed_profile_count() == 0),
            "the profile is composed again after the job panicked"
        );
    }

    #[test]
    fn a_suspended_profile_stores_the_record_of_the_file_that_its_move_of_files_that_do_not_sync_ends()
     {
        let mut fixture = held_profile();
        fixture.work.gate.hold();
        {
            let now = fixture.clock.now_system();
            let objects = ["one", "two"].map(|name| vapor_providers::UnlistedObject {
                id: format!("id-{name}"),
                name: name.to_string(),
                modified_at_ms: 1_000,
                size: Some(4),
                folder: false,
            });
            let local = fixture.local.join("kept");
            let state_db = fixture
                .multi
                .runtime_for("only")
                .expect("runtime")
                .state_db_mut();
            let question = crate::cloud_only_files::create(
                state_db,
                &local,
                &vapor_providers::RemotePath::new("kept").expect("path"),
                &objects,
                crate::cloud_only_files::Here::TheFolder,
                now,
            )
            .expect("ask");
            state_db
                .resolve_decision(question, crate::cloud_only_files::OPTION_REMOVE, now)
                .expect("answer");
        }
        assert!(
            fixture.tick_until(100, |fixture| fixture.work.gate.passes() > 0),
            "the move starts"
        );
        fixture.suspend();

        // The file in work ends with its record, and the stop of the
        // suspension keeps the next one.
        fixture.work.gate.release();
        assert!(
            fixture.wait_until(|fixture| !fixture.stored_records().is_empty()),
            "the record of the file is stored"
        );
        assert_eq!(fixture.stored_records(), ["move one to the trash"]);
        assert_eq!(*fixture.work.moved.lock().expect("lock"), ["one"]);
    }

    #[test]
    fn a_suspended_profile_whose_mode_changes_is_composed_after_the_workers_of_its_earlier_run() {
        let mut fixture = held_profile();
        fixture.delete_and_hold();
        fixture.suspend();

        rewrite_config(
            &fixture.config_path,
            &held_profile_config(&fixture.local, &fixture.cloud, "push-only"),
            5,
        );
        fixture.tick_times(5);
        assert!(
            fixture.multi.runtime_for("only").is_none(),
            "no runtime of the profile starts while a worker of the earlier one acts"
        );

        fixture.work.gate.release();
        assert!(
            fixture.tick_until(100, |fixture| fixture.multi.runtime_for("only").is_some()),
            "the profile is composed again"
        );
        assert_eq!(fixture.resumed(), [RECORD_OF_THE_DELETION]);
    }

    #[test]
    fn a_profile_whose_mode_changes_is_composed_after_a_deletion_that_outlasts_the_wait_of_its_stop()
     {
        let mut fixture = held_profile();
        fixture
            .multi
            .runtime_for("only")
            .expect("runtime")
            .set_stop_wait_for_deletions(Duration::from_millis(50));
        fixture.delete_and_hold();

        rewrite_config(
            &fixture.config_path,
            &held_profile_config(&fixture.local, &fixture.cloud, "push-only"),
            5,
        );
        assert!(
            fixture.tick_until(5, |fixture| fixture.multi.runtime_for("only").is_none()),
            "the runtime of the profile ends"
        );
        let wait_of_the_stop = Instant::now() + Duration::from_millis(200);
        fixture.wait_until(|_| Instant::now() >= wait_of_the_stop);
        fixture.tick_times(2);
        assert!(
            fixture.multi.runtime_for("only").is_none(),
            "the deletion outlasted the wait of the stop, and still acts"
        );

        fixture.work.gate.release();
        assert!(
            fixture.tick_until(100, |fixture| fixture.multi.runtime_for("only").is_some()),
            "the profile is composed again"
        );
        assert_eq!(fixture.resumed(), [RECORD_OF_THE_DELETION]);
    }

    #[test]
    fn a_stop_of_the_daemon_stores_the_record_of_a_deletion_that_a_suspended_profile_left() {
        let mut fixture = held_profile();
        fixture.delete_and_hold();
        fixture.suspend();

        let gate = fixture.work.gate.clone();
        let multi = &mut fixture.multi;
        std::thread::scope(|scope| {
            scope.spawn(move || gate.release());
            multi.stop_every_profile();
        });
        assert_eq!(fixture.stored_records(), [RECORD_OF_THE_DELETION]);
    }

    #[test]
    fn a_suspended_profile_starts_again_after_the_workers_of_its_earlier_run_end() {
        let mut fixture = held_profile();
        fixture.delete_and_hold();
        fixture.suspend();

        // The wait of the suspension is over, and the deletion still
        // acts: the profile stays suspended, and says why.
        fixture.clock.advance(Duration::from_secs(61));
        fixture.multi.tick_all(fixture.clock.now_system());
        assert_eq!(fixture.multi.failed_profile_count(), 1);
        let status = fixture.multi.aggregate_status(fixture.clock.now_system());
        let row = status
            .profiles
            .iter()
            .find(|profile| profile.id == "only")
            .expect("the profile");
        assert!(row.suspended);
        assert!(
            row.run
                .reason
                .ends_with("; it starts again once the work of its earlier run ends"),
            "{}",
            row.run.reason
        );

        fixture.work.gate.release();
        assert!(
            fixture.tick_until(100, |fixture| fixture.multi.failed_profile_count() == 0),
            "the profile is composed again"
        );
        assert_eq!(fixture.resumed(), [RECORD_OF_THE_DELETION]);
    }

    /// A daemon whose profiles can be removed: each is on disk folders
    /// of its own unless the test says otherwise, with a sign-in in a
    /// store of the test.
    struct RemovalFixture {
        temp: TempDir,
        clock: Arc<ManualClock>,
        config_path: PathBuf,
        secrets: Arc<vapor_platform::InMemorySecretStore>,
        /// Whether the store refuses, and how often it was opened.
        store_refuses: Arc<std::sync::atomic::AtomicBool>,
        store_opened: Arc<std::sync::atomic::AtomicUsize>,
        control: Arc<RuntimeControl>,
        multi: MultiProfileRuntime,
        profiles: Vec<serde_json::Value>,
        written: u64,
    }

    impl RemovalFixture {
        /// Profiles of (id, local folder). The cloud folder of `work`
        /// is `work-cloud`.
        fn new(profiles: &[(&str, &str)]) -> Self {
            let temp = TempDir::new().expect("temp dir");
            let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
            let profiles: Vec<_> = profiles
                .iter()
                .map(|(id, local)| {
                    let entry = serde_json::json!({
                        "id": id,
                        "localRoot": root.join(local),
                        "cloudRoot": root.join(format!("{id}-cloud")),
                    });
                    std::fs::create_dir_all(root.join(local)).expect("local folder");
                    std::fs::write(root.join(local).join("a.txt"), b"a").expect("file");
                    entry
                })
                .collect();
            let config_path = temp.path().join("vapor.json");
            std::fs::write(
                &config_path,
                serde_json::json!({ "profiles": profiles }).to_string(),
            )
            .expect("config");
            let secrets = Arc::new(vapor_platform::InMemorySecretStore::new());
            for profile in &profiles {
                sign_in(&secrets, profile["id"].as_str().expect("id"));
            }
            let clock = Arc::new(ManualClock::at_now());
            let multi = daemon_from_config(&temp, &config_path, clock.clone());
            let mut fixture = Self {
                temp,
                clock,
                config_path,
                secrets,
                store_refuses: Arc::default(),
                store_opened: Arc::default(),
                control: Arc::new(RuntimeControl::new()),
                multi,
                profiles,
                written: 0,
            };
            fixture.attach();
            let synced: Vec<_> = fixture
                .profiles
                .iter()
                .map(|profile| PathBuf::from(profile["cloudRoot"].as_str().expect("root")))
                .collect();
            assert!(
                fixture.tick_until(|_| synced.iter().all(|cloud| cloud.join("a.txt").is_file())),
                "the profiles sync"
            );
            fixture
        }

        fn attach(&mut self) {
            let secrets = self.secrets.clone();
            let (refuses, opened) = (self.store_refuses.clone(), self.store_opened.clone());
            self.multi.open_secrets = Arc::new(move || {
                use std::sync::atomic::Ordering;
                opened.fetch_add(1, Ordering::Relaxed);
                if refuses.load(Ordering::Relaxed) {
                    return Err(vapor_platform::SecretStoreError::Unavailable(
                        "the keychain is locked".to_string(),
                    ));
                }
                Ok(secrets.clone() as Arc<dyn vapor_platform::SecretStore>)
            });
            self.multi.attach_control(self.control.clone());
        }

        /// Another start of the daemon on the same files.
        fn restart(&mut self) {
            self.multi = daemon_from_config(&self.temp, &self.config_path, self.clock.clone());
            self.attach();
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.temp.path().join(relative)
        }

        fn tick(&mut self) {
            use crate::clock::Clock as _;
            self.clock.advance(Duration::from_secs(6));
            self.clock.advance_system(Duration::from_secs(6));
            self.multi.tick_all(self.clock.now_system());
        }

        fn tick_until(&mut self, done: impl Fn(&Self) -> bool) -> bool {
            passes_until(self, 60, Self::tick, |fixture| done(fixture))
        }

        fn tick_times(&mut self, ticks: usize) {
            for _ in 0..ticks {
                self.tick();
            }
        }

        fn write_profiles(&mut self, profiles: &[serde_json::Value]) {
            self.written += 5;
            rewrite_config(
                &self.config_path,
                &serde_json::json!({ "profiles": profiles }).to_string(),
                self.written,
            );
        }

        /// What `vapor profiles remove` writes: the order, the file with
        /// no profile `id`, and that the order is committed.
        fn remove(&mut self, id: &str, provider: &str) {
            self.order(id, provider, false);
            self.profiles.retain(|profile| profile["id"] != id);
            let left = self.profiles.clone();
            self.write_profiles(&left);
            self.order(id, provider, true);
        }

        fn order(&self, id: &str, provider: &str, committed: bool) {
            crate::profile_removal::write_order(
                &self.path("state"),
                &crate::profile_removal::RemovalOrder {
                    profile_id: id.to_string(),
                    provider: Some(provider.to_string()),
                    cloud_root: Some(self.path(&format!("{id}-cloud")).display().to_string()),
                    committed,
                    ..crate::profile_removal::RemovalOrder::default()
                },
            )
            .expect("order");
        }

        fn status(&self) -> DaemonStatusSnapshot {
            self.multi
                .aggregate_status(crate::clock::Clock::now_system(&*self.clock))
        }

        fn ordered(&self, id: &str) -> Option<crate::profile_removal::RemovalOrder> {
            crate::profile_removal::read_order(&self.path("state"), id)
        }

        fn has_state(&self, id: &str) -> bool {
            self.path(&format!("state/profiles/{id}")).exists()
        }

        fn is_signed_in(&self, id: &str) -> bool {
            use vapor_platform::SecretStore as _;
            self.secrets
                .get(&crate::profiles::secret_key(id, "gdrive", "token"))
                .is_ok()
        }

        fn runs(&self, id: &str) -> bool {
            self.multi
                .slots
                .iter()
                .any(|slot| slot.profile.id == id && slot.failed.is_none())
        }
    }

    fn sign_in(secrets: &vapor_platform::InMemorySecretStore, id: &str) {
        use vapor_platform::SecretStore as _;
        secrets
            .set(&crate::profiles::secret_key(id, "gdrive", "token"), "t")
            .expect("sign in");
    }

    /// An app that reads when a message comes finds the new status, and a
    /// daemon with nothing to do sends no message.
    #[test]
    fn a_message_comes_after_the_status_that_it_is_about_and_none_comes_at_rest() {
        use vapor_platform::{AppMessages, InMemoryAppMessages, Topic};

        /// Reads the published status at each message, as an app does.
        #[derive(Default)]
        struct App {
            published: Mutex<DaemonStatusSnapshot>,
            read: Mutex<Vec<(Topic, DaemonStatusSnapshot)>>,
        }
        impl StatusPublisher for App {
            fn publish(&self, snapshot: DaemonStatusSnapshot) {
                *self.published.lock().expect("published") = snapshot;
            }
        }
        impl AppMessages for App {
            fn name(&self, topic: Topic) -> Option<String> {
                InMemoryAppMessages::default().name(topic)
            }
            fn send(&self, topic: Topic) -> std::io::Result<()> {
                let status = self.published.lock().expect("published").clone();
                self.read.lock().expect("read").push((topic, status));
                Ok(())
            }
        }
        let mut fixture = MultiFixture::new(&[("home", SyncMode::TwoWay, false)]);
        let app = Arc::new(App::default());
        fixture.multi.attach_status_publisher(app.clone());
        fixture.multi.attach_change_messages(app.clone());
        let read = || std::mem::take(&mut *app.read.lock().expect("read"));

        fixture.converge(40);
        assert!(!read().is_empty(), "the first answer of the daemon");
        // The numbers of a sync go when it rested for a while.
        for _ in 0..15 {
            fixture.tick(1_000);
        }
        assert!(!fixture.multi.slots[0].round.goes_on());
        read();
        for _ in 0..600 {
            fixture.tick(1_000);
        }
        assert_eq!(read().len(), 0, "ten minutes with nothing to do");

        let file = fixture.local_roots["home"].join("a.txt");
        std::fs::write(&file, b"a").expect("file");
        fixture.record_local_event("home", &file, WatchEventKind::Created);
        fixture.converge(40);
        fixture.tick(6_000);
        let told = read();
        let (_, last) = told.last().expect("a file that synced is told");
        assert_eq!(
            last.profiles[0].queued, 0,
            "and the app sees that it is done"
        );

        fixture.multi.slots[0].control.request_pause();
        fixture.tick(1_000);
        let told = read();
        let (_, status) = told
            .iter()
            .find(|(topic, _)| *topic == Topic::State)
            .expect("a pause is told");
        assert_eq!(status.profiles[0].run.state, "paused");
        fixture.multi.slots[0].control.request_resume();
        for _ in 0..5 {
            fixture.tick(6_000);
        }

        // A terminal answers a question, with nothing else to do.
        let state_db = fixture
            .multi
            .runtime_for("home")
            .expect("runtime")
            .state_db_mut();
        let name = crate::unsyncable::UnsyncableName::taken_by_a_hidden_folder(&file);
        let question = state_db
            .create_decision(
                crate::unsyncable::DECISION_KIND,
                crate::state_db::DecisionScope::Path,
                Some(&name.shown_path),
                &crate::unsyncable::question(&name),
                &crate::unsyncable::options(),
                &serde_json::json!({}),
                timestamp_ms(0),
            )
            .expect("question");
        fixture.tick(constants::engine::STATUS_REPUBLISH_HEARTBEAT_SECONDS * 1_000);
        assert_eq!(read().last().expect("told").1.profiles[0].decisions, 1);
        fixture
            .multi
            .runtime_for("home")
            .expect("runtime")
            .state_db_mut()
            .resolve_decision(question, crate::unsyncable::OPTION_SKIP, timestamp_ms(1))
            .expect("answer");
        fixture.tick(2_000);
        let told = read();
        let (_, status) = told
            .iter()
            .find(|(topic, _)| *topic == Topic::State)
            .expect("the answer is told at once");
        assert_eq!(status.profiles[0].decisions, 0);
    }

    #[test]
    fn a_removal_takes_the_state_and_the_sign_in_of_its_profile_and_the_others_sync_on() {
        // Two profiles on one local folder, and one on its own.
        let mut fixture =
            RemovalFixture::new(&[("work", "shared"), ("home", "shared"), ("apart", "apart")]);
        fixture.remove("work", "filesystem");
        assert!(
            fixture.tick_until(|fixture| fixture.ordered("work").is_none()),
            "the removal ends"
        );
        assert!(!fixture.has_state("work") && !fixture.is_signed_in("work"));
        assert!(!fixture.runs("work"));
        for file in ["shared/a.txt", "work-cloud/a.txt"] {
            assert!(fixture.path(file).is_file(), "{file} stays");
        }
        for id in ["home", "apart"] {
            assert!(fixture.has_state(id) && fixture.is_signed_in(id) && fixture.runs(id));
        }
        let entries = fixture.multi.timeline().snapshot(None);
        assert!(
            entries
                .iter()
                .any(|entry| entry.profile_id == "work"
                    && entry.message.starts_with("profile removed")),
            "{entries:?}"
        );

        std::fs::write(fixture.path("shared/b.txt"), b"b").expect("file");
        std::fs::write(fixture.path("apart/b.txt"), b"b").expect("file");
        fixture.control.request_reconcile();
        assert!(
            fixture.tick_until(|fixture| fixture.path("home-cloud/b.txt").is_file()
                && fixture.path("apart-cloud/b.txt").is_file()),
            "the other profiles sync on"
        );
        assert!(!fixture.path("work-cloud/b.txt").exists());
    }

    #[test]
    fn a_removal_waits_for_the_last_call_to_the_provider_of_its_profile() {
        let mut fixture = RemovalFixture::new(&[("work", "work"), ("home", "home")]);
        // A call that outlives the runtime: a poll that still runs.
        let call = fixture
            .multi
            .runtime_for("work")
            .expect("runtime")
            .app()
            .provider_arc();
        fixture.remove("work", "gdrive");
        fixture.tick_times(60);
        assert!(!fixture.runs("work"));
        assert!(
            fixture.has_state("work") && fixture.is_signed_in("work"),
            "nothing goes while the call runs"
        );

        // It ends with a token that it refreshed.
        sign_in(&fixture.secrets, "work");
        drop(call);
        assert!(fixture.tick_until(|fixture| fixture.ordered("work").is_none()));
        assert!(!fixture.has_state("work") && !fixture.is_signed_in("work"));
        assert!(fixture.runs("home") && fixture.is_signed_in("home"));
    }

    #[test]
    fn the_same_id_on_the_same_folders_after_a_removal_is_a_new_profile() {
        let mut fixture = RemovalFixture::new(&[("only", "only")]);
        let state = fixture.path("state");
        fixture.multi.keep_the_pause_in(&state);
        fixture
            .control
            .request_for_profile("only", ControlRequest::Pause);
        fixture.tick();
        assert!(state.join("pause.json").is_file());
        let entry = fixture.profiles.clone();
        fixture.remove("only", "filesystem");
        assert!(fixture.tick_until(|fixture| fixture.ordered("only").is_none()));
        assert!(fixture.tick_until(|_| !state.join("pause.json").exists()));
        assert_eq!(
            fixture.status().run_state,
            RunState::Unconfigured.wire_name()
        );

        // The user changed both sides meanwhile. With no index row,
        // neither change reads as a deletion on the other side.
        std::fs::remove_file(fixture.path("only/a.txt")).expect("gone on this device");
        std::fs::write(fixture.path("only/new.txt"), b"new").expect("new on this device");
        fixture.write_profiles(&entry);
        assert!(
            fixture.tick_until(|fixture| fixture.path("only-cloud/new.txt").is_file()
                && fixture.path("only/a.txt").is_file()),
            "the new profile is not paused, and it deletes nothing"
        );
    }

    #[test]
    fn a_removal_that_the_secret_store_refuses_stays_open_until_it_is_asked_for_again() {
        use std::sync::atomic::Ordering;
        let mut fixture = RemovalFixture::new(&[("work", "work"), ("home", "home")]);
        let entries = fixture.profiles.clone();
        fixture.store_refuses.store(true, Ordering::Relaxed);
        fixture.remove("work", "gdrive");
        fixture.tick_times(60);
        let order = fixture.ordered("work").expect("still open");
        let waits_for = order.waits_for.expect("the reason");
        assert_eq!(
            waits_for.code,
            constants::profile::REMOVAL_WAITS_FOR_SIGN_IN
        );
        assert!(
            waits_for.message.contains("the keychain is locked"),
            "{}",
            waits_for.message
        );
        assert_eq!(
            fixture.store_opened.load(Ordering::Relaxed),
            1,
            "one try, not one for each tick"
        );

        // The profile comes back into the file by hand: it waits for
        // the end of the removal, also after another start, and the
        // status says so.
        fixture.write_profiles(&entries);
        for _ in 0..2 {
            fixture.tick_times(60);
            assert!(!fixture.runs("work") && fixture.runs("home"));
            assert!(fixture.ordered("work").is_some() && fixture.is_signed_in("work"));
            let status = fixture.status();
            assert_eq!(status.run_state, RunState::Error.wire_name());
            assert!(
                status.run_reason.contains("the removal of profile `work`"),
                "{}",
                status.run_reason
            );
            fixture.restart();
        }

        fixture.tick_times(60);
        fixture.store_refuses.store(false, Ordering::Relaxed);
        fixture.order("work", "gdrive", true);
        assert!(fixture.tick_until(|fixture| fixture.ordered("work").is_none()));
        assert!(!fixture.is_signed_in("work") && fixture.is_signed_in("home"));
        assert!(fixture.tick_until(|fixture| fixture.runs("work")));
    }

    #[test]
    fn a_removal_that_is_asked_for_again_after_its_try_failed_gets_another_try() {
        use std::sync::atomic::Ordering;
        let mut fixture = RemovalFixture::new(&[("work", "work")]);
        fixture.store_refuses.store(true, Ordering::Relaxed);
        fixture.remove("work", "gdrive");
        // The profile ended, and the daemon did not look at the order yet.
        let state = fixture.path("state");
        let order = std::fs::read(state.join("removals/work.json")).expect("order");
        std::fs::remove_file(state.join("removals/work.json")).expect("no order");
        assert!(fixture.tick_until(|fixture| !fixture.runs("work")));
        std::fs::write(state.join("removals/work.json"), order).expect("order");

        let now = crate::clock::Clock::now_system(&*fixture.clock);
        let config_path = fixture.config_path.clone();
        fixture.multi.take_up_removals(&config_path, now);
        fixture.multi.start_removals();
        assert!(fixture.ordered("work").expect("open").waits_for.is_some());
        // The command writes between the end of the try and the tick
        // that takes it.
        fixture.store_refuses.store(false, Ordering::Relaxed);
        fixture.order("work", "gdrive", true);
        fixture.multi.harvest_removals(now);
        assert!(fixture.tick_until(|fixture| fixture.ordered("work").is_none()));
        assert!(!fixture.is_signed_in("work"));
    }

    #[test]
    fn an_id_that_comes_back_before_its_removal_is_over_gets_nothing_of_the_old_profile() {
        // The daemon runs and never saw the id leave the file, or it
        // starts after both edits.
        for starts_after in [false, true] {
            let mut fixture = RemovalFixture::new(&[("only", "only")]);
            let entry = fixture.profiles.clone();
            // With the old index, this would be a deletion to carry to
            // the cloud.
            std::fs::remove_file(fixture.path("only/a.txt")).expect("gone on this device");
            fixture.remove("only", "filesystem");
            fixture.write_profiles(&entry);
            if starts_after {
                drop(std::mem::take(&mut fixture.multi.slots));
                fixture.restart();
                assert!(!fixture.runs("only"), "it waits for the removal");
            }
            assert!(
                fixture.tick_until(|fixture| fixture.ordered("only").is_none()
                    && fixture.path("only/a.txt").is_file()),
                "starts after: {starts_after}"
            );
            assert!(fixture.runs("only") && fixture.path("only-cloud/a.txt").is_file());
            assert!(!fixture.is_signed_in("only"));
        }
    }

    /// The user pauses the new profile while the store still refuses to end the
    /// removal of the old one.
    #[test]
    fn a_pause_of_an_id_that_came_back_holds_when_the_removal_of_the_old_one_ends() {
        let mut fixture = RemovalFixture::new(&[("only", "only")]);
        let state = fixture.path("state");
        fixture.multi.keep_the_pause_in(&state);
        let entry = fixture.profiles.clone();
        let refuses = fixture.store_refuses.clone();
        refuses.store(true, std::sync::atomic::Ordering::SeqCst);
        fixture.remove("only", "gdrive");
        fixture.write_profiles(&entry);
        fixture.tick_times(20);
        assert!(fixture.ordered("only").is_some() && !fixture.runs("only"));
        fixture
            .control
            .request_for_profile("only", ControlRequest::Pause);
        fixture.tick();

        refuses.store(false, std::sync::atomic::Ordering::SeqCst);
        fixture.order("only", "gdrive", true);
        assert!(fixture.tick_until(|fixture| fixture.runs("only")));
        fixture.tick_times(3);
        assert_eq!(fixture.status().run_state, RunState::Paused.wire_name());
        assert!(KeptPause::read(&state).1.profiles.contains("only"));
    }

    #[test]
    fn a_purge_that_waits_for_a_disk_holds_only_the_removals_of_the_profiles_it_reads() {
        let mut fixture = RemovalFixture::new(&[("work", "work"), ("home", "home")]);
        let (answer, disk) = std::sync::mpsc::channel::<()>();
        fixture.multi.other_trash_purge = Some(crate::provider_jobs::ProviderCall::start(
            &crate::provider_jobs::ProviderCallMode::Threaded { waker: None },
            "trash-purge",
            move || {
                let _ = disk.recv();
                (0, 0)
            },
        ));
        fixture.multi.other_trash_purge_of = vec!["home".to_string()];
        assert!(fixture.multi.is_in_use("home"));
        fixture.remove("work", "filesystem");
        assert!(fixture.tick_until(|fixture| fixture.ordered("work").is_none()));
        drop(answer);
    }

    #[test]
    fn an_order_that_never_reached_vapor_json_removes_nothing() {
        let mut fixture = RemovalFixture::new(&[("work", "work")]);
        fixture.order("work", "gdrive", false);
        // A file that an editor emptied, or took away for a moment, says
        // nothing about its profiles.
        let held = std::fs::read(&fixture.config_path).expect("config");
        std::fs::write(&fixture.config_path, b"").expect("emptied");
        fixture.tick_times(60);
        assert!(fixture.ordered("work").is_some() && fixture.has_state("work"));
        std::fs::remove_file(&fixture.config_path).expect("taken away");
        fixture.tick_times(60);
        assert!(fixture.ordered("work").is_some() && fixture.has_state("work"));
        std::fs::write(&fixture.config_path, held).expect("config");
        // While the command holds the lock, it can still write the
        // file: the order is not judged.
        let config_path = fixture.config_path.clone();
        vapor_shared::runtime_paths::with_config_lock::<_, std::io::Error>(&config_path, || {
            fixture.tick_times(60);
            assert!(fixture.ordered("work").is_some());
            Ok(())
        })
        .expect("lock");
        assert!(fixture.tick_until(|fixture| fixture.ordered("work").is_none()));
        fixture.tick_times(60);
        assert!(fixture.runs("work") && fixture.has_state("work") && fixture.is_signed_in("work"));
    }

    #[test]
    fn a_removal_that_a_stop_cut_short_ends_at_the_next_start() {
        use vapor_platform::SecretStore as _;
        let token = crate::profiles::secret_key("work", "gdrive", "token");
        type Step<'a> = (&'a str, &'a dyn Fn(&RemovalFixture));
        let steps: [Step; 5] = [
            ("the commit", &|fixture| {
                fixture.order("work", "gdrive", false)
            }),
            ("the order", &|_| {}),
            ("the database", &|fixture| {
                std::fs::remove_file(fixture.path("state/profiles/work/vapor.sqlite"))
                    .expect("database");
            }),
            ("the state", &|fixture| {
                std::fs::remove_dir_all(fixture.path("state/profiles/work")).expect("state");
            }),
            ("the sign-in", &|fixture| {
                std::fs::remove_dir_all(fixture.path("state/profiles/work")).expect("state");
                fixture.secrets.delete(&token).expect("sign-in");
            }),
        ];
        for (last_step, done) in steps {
            let mut fixture = RemovalFixture::new(&[("work", "work"), ("home", "home")]);
            fixture.remove("work", "gdrive");
            drop(std::mem::take(&mut fixture.multi.slots));
            done(&fixture);
            fixture.restart();
            assert!(
                fixture.tick_until(|fixture| fixture.ordered("work").is_none()),
                "a stop after {last_step}: the removal ends"
            );
            assert!(!fixture.has_state("work") && !fixture.is_signed_in("work"));
            assert!(fixture.has_state("home") && fixture.is_signed_in("home"));
            assert!(fixture.path("work/a.txt").is_file());
            assert!(fixture.path("work-cloud/a.txt").is_file());
        }
    }
}

/// Per-profile diagnostics row (consumed by the IPC surface).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfileSummary {
    pub id: String,
    pub name: String,
    pub provider_kind: String,
    pub sync_mode: vapor_shared::SyncMode,
    pub run_state: RunState,
    pub failed_reason: Option<String>,
    pub mirror_reverts: u64,
    pub mirror_deletes: u64,
    pub conflicts: u64,
}
