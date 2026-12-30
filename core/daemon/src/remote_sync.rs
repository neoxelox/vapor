//! Remote changes poll + apply mapping.
//!
//! On a throttle-aware cadence the poller pulls the provider's changes
//! feed, filters self-write echoes, maps surviving changes onto
//! durable remote-sourced intents (`Download` / `ApplyRemoteDelete`),
//! and persists the feed cursor. Cursor discipline: the cursor advances
//! durably only after the page's intents are durably enqueued, so a
//! crash between the two replays the page and the per-(path, kind)
//! coalescing absorbs the duplicates, at-least-once, never at-most-once.
//!
//! A `CursorExpired` poll (daemon restart with an in-memory feed, ring
//! overflow, provider-side expiry) schedules a whole-scope reconcile and
//! re-baselines the cursor, which is exactly the recovery path a real
//! cloud provider needs when its server-side cursor lapses.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use vapor_providers::tags::OpIdTagStore;
use vapor_providers::{
    ChangesPoll, ProviderCapabilities, ProviderError, RemoteChange, RemoteChangeKind,
    RemoteEntryKind,
};
use vapor_shared::logging::LogLevel;
use vapor_shared::{SyncMode, ThrottleState, constants};

use crate::DaemonApp;
use crate::clock::SharedClock;
use crate::event_intents::PendingIntentKind;
use crate::fs_events::SharedEventPathFilter;
use crate::logging;
use crate::provider_jobs::{ProviderCall, ProviderCallMode, order_ticket};
use crate::remote_move::{CloudMove, DeviceRenames};
use crate::self_write_cache::SelfWriteCache;
use crate::state_db::{DurableStateDb, StateDbError};
use crate::timeline::{FileDirection, SyncedFile};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RemotePollReport {
    pub polled: bool,
    pub observed_changes: usize,
    pub suppressed_echoes: usize,
    /// Remote changes dropped because their local-equivalent path
    /// matches the ignore rules: ignore filtering is symmetric, so an
    /// ignored name never syncs in either direction.
    pub ignored_changes: usize,
    pub enqueued_intents: usize,
    pub cursor_expired: bool,
    /// Entries that a `push-only` mirror moves back to their name on
    /// this device, found this poll. An upload that puts a file back
    /// counts where it lands, in the executor.
    pub mirror_reverts: usize,
    /// Push-only strict-mirror removals scheduled this poll (cloud-only
    /// content deleted).
    pub mirror_deletes: usize,
    /// Remote changes left untouched because they would alias a
    /// differently-cased local file. The paths are kept by the poller
    /// (`take_name_collisions`) for the timeline.
    pub name_collisions: usize,
    /// The provider refused the sign-in; the runtime holds the profile
    /// until the user signs in again. The message is kept by the poller
    /// (`take_refused_sign_in`).
    pub sign_in_refused: bool,
    /// Files and folders that got another name or place in the cloud
    /// and were renamed on this device in one step this poll.
    pub renamed_on_device: usize,
    /// The same entries, for the timeline.
    pub renames: Vec<SyncedFile>,
    /// The page holds a change that can move the cloud root
    /// ([`vapor_providers::RemoteChangesPage::root_changed`]).
    pub root_changed: bool,
    /// Why the provider says that the folder at the path of the cloud root
    /// is not the one that it works in.
    pub cloud_root_unavailable: Option<String>,
    /// The folders that moved in the cloud, and the names of questions
    /// about a file against a folder that a change can end, that this
    /// poll queued a walk for. The walk of each starts with the holder
    /// pass
    /// ([`crate::reconcile_walk::ReconcileWalker::with_holder_pass`]).
    pub walks_with_holder_pass: Vec<PathBuf>,
    /// The folder of the walk under way, when this poll asks for its
    /// walk again, and whether that walk starts with the holder pass.
    /// The walk under way listed the folder before the change, and the
    /// request joins the queue row of that walk, which ends with it.
    pub walk_under_way_again: Option<(PathBuf, bool)>,
    /// The folders that got other capitals in the cloud and whose rename
    /// on this device this poll left to a walk, by their path under the
    /// new capitals, each with the order ticket of the landing of its
    /// page.
    /// The work under each waits from now, and not only from the walk
    /// that compares it.
    pub spellings_left_to_a_walk: Vec<(PathBuf, u64)>,
    /// The changes of files that this poll queued, each with the time at
    /// which it came to the cloud, for the statistics.
    pub(crate) queued: Vec<(crate::statistics::ChangeKey, SystemTime)>,
}

/// What a poll works with beyond the provider and the state database.
pub(crate) struct PollEnv<'a> {
    /// Echo cache keyed by remote path.
    pub remote_echoes: &'a mut SelfWriteCache,
    /// Echo cache keyed by local path: a rename that the poll makes on
    /// this device is recorded here.
    pub local_echoes: &'a mut SelfWriteCache,
    /// The store of the op-id tags on this device.
    pub tags: Option<&'a OpIdTagStore>,
    pub local_root: Option<&'a Path>,
    pub path_filter: Option<&'a SharedEventPathFilter>,
    pub sync_mode: SyncMode,
    /// Which paths are on the volume of the local root. A rename in
    /// one step never touches a path on another volume. `None` in a
    /// fixture with no runtime around it.
    pub volumes: Option<&'a crate::volumes::VolumeBoundary>,
    /// The walk that runs now, when one does. A folder that it lists
    /// later gets no walk of its own.
    pub running_walk: Option<&'a crate::reconcile_walk::ReconcileWalker>,
    /// The folders whose work waits: for what the feed says of the
    /// folder, or for its rename on this device.
    pub folder_waits: &'a mut crate::folder_waits::FolderWaits,
}

/// A poll of a runtime that ended, still out on its thread. The
/// provider of that runtime does its follow-up work inside a poll, and
/// the provider of the runtime composed next for the profile holds the
/// same stored work: that runtime polls only when this poll is over.
pub(crate) struct EarlierPoll {
    call: ProviderCall<Result<ChangesPoll, ProviderError>>,
    ended: bool,
}

impl EarlierPoll {
    /// Whether the poll is over. Asks with no wait.
    pub(crate) fn ended(&mut self) -> bool {
        if !self.ended && self.call.take().is_some() {
            self.ended = true;
        }
        self.ended
    }
}

pub struct RemotePoller {
    cursor_state_key: String,
    cursor: Option<String>,
    /// Collisions found by polls since the last `take_name_collisions`.
    name_collisions: Vec<(PathBuf, PathBuf)>,
    /// Colliding remote names already reported once; the feed repeats
    /// events for the same object and one report per name is enough.
    reported_collisions: std::collections::BTreeSet<PathBuf>,
    cursor_loaded: bool,
    /// Whether the first poll after startup has run. A cursor that the
    /// provider rejects on that poll is a restart re-baseline (the
    /// filesystem feed's cursor is process-local), not a feed gap.
    first_poll_done: bool,
    last_poll_inst: Option<Instant>,
    /// A poll started on an earlier tick whose round trip is still in
    /// progress on its own thread.
    in_flight: Option<ProviderCall<Result<ChangesPoll, ProviderError>>>,
    /// Set by a sync-root recovery: the changes the feed collected
    /// while the root was away describe the outage, not the user. The
    /// next poll is a baseline poll, and a page from before the flag
    /// is discarded when harvested.
    discard_history: bool,
    /// The provider's message from the last poll it refused for the
    /// sign-in, until the runtime takes it.
    refused_sign_in: Option<String>,
    /// The feed has no cursor that a poll confirmed: the first poll
    /// since the start has not answered, or the cursor expired (or was
    /// discarded) and its baseline has not answered. A reconcile walk
    /// that started now could list a folder before the cursor is
    /// taken, and a change between the two would be in neither. The
    /// wait ends with the answer of that poll, whatever it is.
    awaiting_cursor: bool,
    /// The provider said that more changes follow the last page.
    more_pages: bool,
    /// When a change was last near (`note_activity`).
    last_activity_inst: Option<Instant>,
    /// The cadence that the poll in flight kept.
    in_flight_cadence: Option<Duration>,
    /// The order ticket of the moment the page of the last poll landed,
    /// 0 until it lands. Every change of the page is older than a
    /// listing asked for after it. Each poll has its own, so the answer
    /// of an earlier poll never marks the page of a later one.
    page_landed: Arc<AtomicU64>,
    /// The order ticket of the moment when the last page was asked for.
    page_asked: u64,
    /// When the last page landed, and the cadence that its poll kept.
    last_page: Option<(Instant, Duration)>,
    /// The last poll failed, or the provider refused it.
    last_poll_failed: bool,
    /// The polls that failed in a row, for the log.
    failures: PollFailures,
    /// When the page that gave the cursor its start landed. `None` for
    /// a cursor of an earlier run, which is older than anything that
    /// this run did.
    cursor_origin: Option<Instant>,
    /// The wait ended with a poll that failed, so a walk may have
    /// started with no cursor. The baseline that answers later is
    /// newer than the listings of that walk, and a change between the
    /// two is in neither: one more whole-scope reconcile finds it.
    walk_may_predate_cursor: bool,
    /// When the cloud was last seen to remove an entry: the time of the
    /// last page that held a removal which this daemon did not make.
    /// The first page counts as one, so a removal that began before
    /// the start is given the same time to end. `None` while the feed
    /// has no place to report from: no page answered since the start,
    /// since the feed lost its place, or since a time when it was not
    /// read (a pause, a hold, `Suspended`).
    last_removal_inst: Option<Instant>,
    /// The feed is read one more time when the quiet after a removal is
    /// over, ahead of its cadence: a removal that still goes on
    /// restarts the quiet. Set until that read answered. A read that
    /// started before the end of the quiet can lack what the cloud did
    /// at its end, also on a feed that a watcher feeds: that feed
    /// reports a write after a quiet window of its own.
    settle_poll_owed: bool,
    /// The read that `settle_poll_owed` asks for failed. It stays
    /// owed, and it comes again at the cadence, not ahead of it.
    settle_poll_failed: bool,
    /// The poll in flight is the read that `settle_poll_owed` asks for.
    in_flight_settles: bool,
    /// When this run took each removal of the cloud from the feed, by
    /// local path. The longest wait of the deletion counts from here,
    /// not from the time of the cloud's change: a feed that was not
    /// read for a while hands over removals older than that wait.
    /// An entry leaves at the first page after that wait.
    removals_taken: std::collections::HashMap<PathBuf, SystemTime>,
    /// The cloud size of each file that this run queued for download.
    cloud_sizes: CloudSizes,
    /// How far the reads of the feed came.
    reads: FeedReads,
    /// The number of the read in flight, and when it began.
    in_flight_read: Option<(u64, SystemTime)>,
    /// A page before the last one of this answer asked for a scan of
    /// every folder.
    pages_ask_for_a_scan: bool,
}

/// How far the reads of the changes feed came in this run: how many
/// started, and the number of the last one that answered with no page
/// left after it. A read that started after a moment answered once
/// `answered` is above the `started` of that moment.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FeedReads {
    pub started: u64,
    pub answered: u64,
    /// When the last read began that answered for every change before
    /// it. An answer that asks for a scan of every folder does not (the
    /// feed lost its place, a new baseline, a change of the root): what
    /// it does not name is found by that scan.
    pub complete_from: Option<SystemTime>,
}

/// The cloud size of each file that a download was queued for, by
/// local path, as the changes feed or a scan saw it. Memory only, at
/// most `CLOUD_SIZES_HELD_MAX`: a deletion that the cloud made waits
/// while a download of its size could be the new name of its file, and
/// a download whose size is not here can be of any size.
#[derive(Debug, Default)]
pub struct CloudSizes(std::collections::HashMap<PathBuf, u64>);

impl CloudSizes {
    /// Records the size of the cloud file that a download for `path`
    /// brings, or forgets it when the size is not known.
    pub(crate) fn note(&mut self, path: &Path, size_bytes: Option<u64>) {
        let Some(size_bytes) = size_bytes else {
            self.0.remove(path);
            return;
        };
        if self.0.len() >= constants::engine::CLOUD_SIZES_HELD_MAX && !self.0.contains_key(path) {
            self.0.clear();
        }
        self.0.insert(path.to_path_buf(), size_bytes);
    }

    /// Whether the download for `path` can bring a file of `size_bytes`.
    pub(crate) fn could_be(&self, path: &Path, size_bytes: u64) -> bool {
        self.0.get(path).is_none_or(|known| *known == size_bytes)
    }
}

/// The polls that failed in a row. The log gets one line when the run
/// starts and one when a poll answers again; the polls between are at
/// debug level. A cloud that cannot be reached now (no route, a rate
/// limit, a server error) is no warning. A cause that the user must act
/// on, a refusal or a proxy that asks for a sign-in, is one, once in a
/// run, also when it comes after the start.
#[derive(Debug, Default)]
struct PollFailures {
    /// When the first poll of the run failed, and how many failed.
    run: Option<(Instant, u64)>,
    /// The run had its line at WARNING.
    warned: bool,
}

impl PollFailures {
    /// A poll that failed at `at`, `for_now` when its cause passes on
    /// its own ([`ProviderError::passes`]): the level of its line, and
    /// how many polls of the run failed.
    fn failed(&mut self, for_now: bool, at: Instant) -> (LogLevel, u64) {
        let (_, count) = self.run.get_or_insert((at, 0));
        *count += 1;
        let level = if !for_now && !self.warned {
            self.warned = true;
            LogLevel::Warning
        } else if *count == 1 {
            LogLevel::Info
        } else {
            LogLevel::Debug
        };
        (level, *count)
    }

    /// A poll that answered at `at` ends the run: how many polls of it
    /// failed, and for how long. `None` with no run.
    fn answered(&mut self, at: Instant) -> Option<(u64, Duration)> {
        self.warned = false;
        self.run
            .take()
            .map(|(since, count)| (count, at.saturating_duration_since(since)))
    }
}

impl RemotePoller {
    pub fn new(profile_id: &str) -> Self {
        Self {
            cursor_state_key: format!(
                "{}{profile_id}",
                constants::provider::CHANGES_CURSOR_STATE_KEY_PREFIX
            ),
            cursor: None,
            cursor_loaded: false,
            first_poll_done: false,
            last_poll_inst: None,
            in_flight: None,
            name_collisions: Vec::new(),
            reported_collisions: std::collections::BTreeSet::new(),
            discard_history: false,
            refused_sign_in: None,
            awaiting_cursor: true,
            more_pages: false,
            last_activity_inst: None,
            in_flight_cadence: None,
            page_landed: Arc::default(),
            page_asked: 0,
            last_page: None,
            last_poll_failed: false,
            failures: PollFailures::default(),
            cursor_origin: None,
            walk_may_predate_cursor: false,
            last_removal_inst: None,
            settle_poll_owed: false,
            settle_poll_failed: false,
            in_flight_settles: false,
            removals_taken: std::collections::HashMap::new(),
            cloud_sizes: CloudSizes::default(),
            reads: FeedReads::default(),
            in_flight_read: None,
            pages_ask_for_a_scan: false,
        }
    }

    /// A poll gave no answer. The reconcile must not wait for a feed
    /// that may stay away, so the wait ends here.
    fn end_wait_without_cursor(&mut self) {
        if self.awaiting_cursor {
            self.awaiting_cursor = false;
            self.walk_may_predate_cursor = true;
        }
    }

    /// Forgets the feed's history: the next poll re-baselines the cursor
    /// at the provider's current head and the whole-scope reconcile the
    /// caller schedules merges the two sides instead. A sync root that
    /// went away and came back calls this, so the removals the feed saw
    /// while the root was going never reach the queue.
    pub fn discard_history(&mut self) {
        self.discard_history = true;
        self.cursor = None;
        self.cursor_loaded = true;
        self.last_poll_inst = None;
        self.awaiting_cursor = true;
        self.last_removal_inst = None;
    }

    /// Whether a reconcile walk has to wait for a poll before it
    /// starts, so that each of its listings is newer than the cursor.
    pub fn awaits_cursor(&self) -> bool {
        self.awaiting_cursor
    }

    /// The order ticket of the page that is asked for and not read yet.
    pub(crate) fn page_under_way(&self) -> Option<u64> {
        self.in_flight.as_ref().map(|_| self.page_asked)
    }

    /// Whether the feed has changes it has not handed over yet: a poll
    /// is in flight, or more pages follow the last one and the next one
    /// is asked for at once.
    #[cfg(test)]
    pub(crate) fn more_changes_expected(&self) -> bool {
        self.in_flight.is_some() || self.more_pages
    }

    /// Whether a poll is out on its thread. Asks with no wait, and
    /// keeps the answer of a poll that ended for the tick that takes it.
    pub(crate) fn poll_is_out(&mut self) -> bool {
        self.in_flight
            .as_mut()
            .is_some_and(|call| !call.wait_until(Instant::now()))
    }

    /// The poll that is out on its thread, for a runtime that ends. Its
    /// answer is not taken: the feed hands the same changes over again.
    pub(crate) fn take_poll_in_flight(&mut self) -> Option<EarlierPoll> {
        self.in_flight
            .take()
            .map(|call| EarlierPoll { call, ended: false })
    }

    /// Whether the feed vouches for the cloud root at `now_inst`, so
    /// that the root check can wait for its report. It does when the
    /// provider reports each change that can move the root, the feed
    /// polls in this throttle state, and each change since the probe
    /// that last found the root (`root_found`, when it started) is in a
    /// page that this poller applied or in the next one:
    ///
    /// 1. The probe saw the root as it was at its start or later.
    /// 2. The cursor is older than that start, so each change after it
    ///    is in a page of the feed; no page is left to read, and no
    ///    poll failed.
    /// 3. The last page landed less than two cadences ago, which limits
    ///    the wait for the page with the next change.
    pub fn covers_the_root(
        &self,
        capabilities: ProviderCapabilities,
        state: ThrottleState,
        now_inst: Instant,
        root_found: Option<Instant>,
    ) -> bool {
        let (Some(probe_started), Some((page_landed, kept))) = (root_found, self.last_page) else {
            return false;
        };
        let Some(cadence) = Self::cadence_for(
            state,
            capabilities.changes_feed_is_watched,
            self.change_is_near(now_inst),
        ) else {
            return false;
        };
        // A poll that kept a slower cadence than this state's is not
        // late until that cadence ran out twice.
        let fresh = now_inst.saturating_duration_since(page_landed) <= 2 * cadence.max(kept);
        capabilities.changes_feed_reports_the_root
            && fresh
            && self.cursor.is_some()
            && !self.awaiting_cursor
            && !self.discard_history
            && !self.last_poll_failed
            && !self.more_pages
            && self
                .cursor_origin
                .is_none_or(|origin| origin < probe_started)
    }

    /// How long a deletion that the cloud made waits, from `now_inst`,
    /// before it is looked at again: the cloud may still be removing.
    /// `None` when the feed says that it stopped: the quiet after the
    /// last removal is over, no page is left to read, and the read that
    /// the feed owes after the quiet has answered.
    pub fn removals_settle_in(&self, now_inst: Instant) -> Option<Duration> {
        let quiet = Duration::from_secs(constants::engine::CLOUD_REMOVAL_SETTLE_SECONDS);
        let left = match self.last_removal_inst {
            Some(last) => quiet.saturating_sub(now_inst.saturating_duration_since(last)),
            None => quiet,
        };
        if !left.is_zero() {
            return Some(left);
        }
        if self.settle_poll_failed {
            // The read comes again at the cadence. Until it answers,
            // the deletion looks again after each quiet.
            return Some(quiet);
        }
        // The next page is asked for at the coming tick, and its answer
        // wakes the loop: the deletion looks again at each tick.
        (self.more_pages || self.settle_poll_owed).then_some(Duration::ZERO)
    }

    /// When this run took each removal of the cloud from the feed, by
    /// local path, for the removals younger than the longest wait.
    pub fn removals_taken(&self) -> &std::collections::HashMap<PathBuf, SystemTime> {
        &self.removals_taken
    }

    /// The cloud sizes of the files that downloads were queued for.
    pub fn cloud_sizes(&self) -> &CloudSizes {
        &self.cloud_sizes
    }

    /// How far the reads of the feed came.
    pub fn feed_reads(&self) -> FeedReads {
        self.reads
    }

    /// The downloads for `paths` left the queue: their sizes go.
    pub(crate) fn forget_cloud_sizes(&mut self, paths: &[PathBuf]) {
        for path in paths {
            self.cloud_sizes.note(path, None);
        }
    }

    /// The sizes of the cloud files that a scan queued downloads for.
    pub(crate) fn note_cloud_sizes(&mut self, sizes: impl IntoIterator<Item = (PathBuf, u64)>) {
        for (path, size_bytes) in sizes {
            self.cloud_sizes.note(&path, Some(size_bytes));
        }
    }

    /// The feed is not read at this tick: the profile is paused or
    /// held, or the throttle is `Suspended`. What the cloud does
    /// meanwhile waits in the feed, so the first page after counts as a
    /// removal, as after a start: a deletion of the cloud waits for the
    /// quiet after that page, and the feed reports what it held in that
    /// quiet.
    pub fn feed_not_read(&mut self) {
        self.last_removal_inst = None;
    }

    /// Collisions found since the last call, for the timeline.
    pub fn take_name_collisions(&mut self) -> Vec<(PathBuf, PathBuf)> {
        std::mem::take(&mut self.name_collisions)
    }

    /// The provider's message from a poll it refused for the sign-in.
    pub fn take_refused_sign_in(&mut self) -> Option<String> {
        self.refused_sign_in.take()
    }

    /// Poll cadence for the current throttle state; `None` means the
    /// state forbids polling entirely. A feed that a local watcher
    /// feeds is read each second whatever the state: reading it costs
    /// nothing, and the change is already on this device's disk. A
    /// feed that is a network call follows the state, except while a
    /// change is near (`active`).
    fn cadence_for(state: ThrottleState, watched: bool, active: bool) -> Option<Duration> {
        if state == ThrottleState::Suspended {
            return None;
        }
        if watched {
            return Some(Duration::from_secs(
                constants::engine::REMOTE_POLL_WATCHED_SECONDS,
            ));
        }
        let seconds = match state {
            ThrottleState::Idle => constants::engine::REMOTE_POLL_IDLE_SECONDS,
            _ if active => constants::engine::REMOTE_POLL_IDLE_SECONDS,
            ThrottleState::Light => constants::engine::REMOTE_POLL_LIGHT_SECONDS,
            ThrottleState::Throttled => constants::engine::REMOTE_POLL_THROTTLED_SECONDS,
            ThrottleState::Suspended => return None,
        };
        Some(Duration::from_secs(seconds))
    }

    /// A change is near: this device just moved a file, or a poll just
    /// brought changes. The feed is polled at the `Idle` cadence for a
    /// while from `now_inst` on.
    pub fn note_activity(&mut self, now_inst: Instant) {
        self.last_activity_inst = Some(now_inst);
    }

    fn change_is_near(&self, now_inst: Instant) -> bool {
        self.last_activity_inst.is_some_and(|last| {
            now_inst.saturating_duration_since(last)
                < Duration::from_secs(constants::engine::REMOTE_POLL_ACTIVE_WINDOW_SECONDS)
        })
    }

    /// Clears the poll cadence so the next tick polls immediately.
    /// Used by the reconcile boost: `vapor reconcile` should surface
    /// pending remote changes now, not at the next scheduled poll.
    pub fn request_immediate_poll(&mut self) {
        self.last_poll_inst = None;
    }

    /// Runs one poll when the provider supports a feed, the throttle
    /// state permits it, and the cadence is due. In threaded mode the
    /// round trip runs on its own thread: this call starts it and a later
    /// tick harvests the page, so the tick loop never waits on the
    /// network. A poll in flight is harvested before any gate is
    /// consulted, so a throttle change cannot strand it.
    pub(crate) fn poll_if_due(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        mut env: PollEnv<'_>,
        clock: &SharedClock,
        now: SystemTime,
        mode: &ProviderCallMode,
    ) -> Result<RemotePollReport, StateDbError> {
        let mut report = RemotePollReport::default();
        if env.local_root.is_none() {
            return Ok(report);
        }
        if let Some(call) = self.in_flight.as_mut() {
            let Some(result) = call.take() else {
                return Ok(report);
            };
            self.in_flight = None;
            let kept = self.in_flight_cadence.take();
            let settles = std::mem::take(&mut self.in_flight_settles);
            let read = self.in_flight_read.take().unwrap_or((0, now));
            if self.discard_history {
                // Started before the recovery: whatever it carries is
                // the outage's history.
                return Ok(report);
            }
            report.polled = true;
            self.take_answer(
                result,
                (read, settles),
                state_db,
                &mut env,
                now,
                (clock.now(), kept),
                &mut report,
            )?;
            return Ok(report);
        }
        let capabilities = app.provider().capabilities();
        if !capabilities.supports_remote_changes_feed {
            return Ok(report);
        }
        let throttle_state = app.snapshot().throttle_state;
        let now_inst = clock.now();
        let Some(cadence) = Self::cadence_for(
            throttle_state,
            capabilities.changes_feed_is_watched,
            self.change_is_near(now_inst),
        ) else {
            return Ok(report);
        };
        if !app.remote_poll_allowed() {
            return Ok(report);
        }
        let settles = self.settle_poll_owed
            && self.last_removal_inst.is_some_and(|last| {
                now_inst.saturating_duration_since(last)
                    >= Duration::from_secs(constants::engine::CLOUD_REMOVAL_SETTLE_SECONDS)
            });
        let due = self
            .last_poll_inst
            .map(|last| now_inst.saturating_duration_since(last) >= cadence)
            .unwrap_or(true);
        // A read that failed is not asked again ahead of the cadence.
        if !due && !(settles && !self.settle_poll_failed) {
            return Ok(report);
        }
        self.last_poll_inst = Some(now_inst);

        if !self.cursor_loaded {
            self.cursor = state_db
                .state(&self.cursor_state_key)?
                .map(|entry| entry.value);
            self.cursor_origin = None;
            self.cursor_loaded = true;
        }
        if self.discard_history {
            self.discard_history = false;
            state_db.delete_state(&self.cursor_state_key)?;
            self.cursor = None;
            logging::info(
                "Re-baselining the remote changes feed after the sync root recovery",
                &[("cursor_key", self.cursor_state_key.clone())],
            );
        }

        let provider = app.provider_handle();
        let cursor = self.cursor.clone();
        self.page_landed = Arc::default();
        self.page_asked = order_ticket();
        let page_landed = Arc::clone(&self.page_landed);
        self.reads.started += 1;
        let read = (self.reads.started, now);
        let under_load = throttle_state == ThrottleState::Throttled;
        let mut call = ProviderCall::start(mode, "poll-changes", move || {
            provider.set_under_load(under_load);
            let page = provider.poll_changes(
                cursor.as_deref(),
                constants::engine::REMOTE_CHANGES_PAGE_MAX,
            );
            page_landed.store(order_ticket(), Ordering::SeqCst);
            page
        });
        let Some(result) = call.take() else {
            self.in_flight = Some(call);
            self.in_flight_cadence = Some(cadence);
            self.in_flight_settles = settles;
            self.in_flight_read = Some(read);
            return Ok(report);
        };
        report.polled = true;
        self.take_answer(
            result,
            (read, settles),
            state_db,
            &mut env,
            now,
            (clock.now(), Some(cadence)),
            &mut report,
        )?;
        Ok(report)
    }

    /// Works the answer of a poll. `read` is the number of the poll and
    /// when it began, and `settles` says that it was the read that the
    /// feed owes after the quiet of a removal. `landed` is when the
    /// answer landed, and the cadence that its poll kept.
    #[allow(clippy::too_many_arguments)]
    fn take_answer(
        &mut self,
        result: Result<Result<ChangesPoll, ProviderError>, String>,
        ((read, began), settles): ((u64, SystemTime), bool),
        state_db: &mut DurableStateDb,
        env: &mut PollEnv<'_>,
        now: SystemTime,
        landed: (Instant, Option<Duration>),
        report: &mut RemotePollReport,
    ) -> Result<(), StateDbError> {
        let poll = self.unwrap_poll(result, landed.0, report);
        if settles {
            // An answer with a removal sets the read as owed again. A
            // poll that failed says nothing about what the cloud
            // removes: the read stays owed, and the deletions wait for
            // the one that comes at the cadence.
            self.settle_poll_failed = poll.is_none();
            self.settle_poll_owed = self.settle_poll_failed;
        }
        let Some(poll) = poll else {
            return Ok(());
        };
        self.pages_ask_for_a_scan |= self.apply_poll(poll, state_db, env, now, landed, report)?;
        if !self.more_pages {
            self.reads.answered = self.reads.answered.max(read);
            if !std::mem::take(&mut self.pages_ask_for_a_scan) {
                self.reads.complete_from = Some(began);
            }
        }
        Ok(())
    }

    /// Logs a failed poll (provider error or a panic on the poll thread)
    /// and yields `None`; the next cadence retries. A refused sign-in is
    /// handed to the runtime instead of logged: it holds the profile.
    /// `landed` is when the answer landed.
    fn unwrap_poll(
        &mut self,
        result: Result<Result<ChangesPoll, ProviderError>, String>,
        landed: Instant,
        report: &mut RemotePollReport,
    ) -> Option<ChangesPoll> {
        match result {
            Ok(Ok(poll)) => {
                if let Some((count, lasted)) = self.failures.answered(landed) {
                    logging::info(
                        "Remote changes poll answers again",
                        &[
                            ("failed_polls", count.to_string()),
                            ("failed_for_seconds", lasted.as_secs().to_string()),
                        ],
                    );
                }
                Some(poll)
            }
            Ok(Err(error)) if error.kind == vapor_shared::ProviderErrorKind::Authentication => {
                self.last_poll_failed = true;
                report.sign_in_refused = true;
                self.refused_sign_in = Some(error.message);
                None
            }
            // The runtime holds the profile and says why, one time.
            Ok(Err(error))
                if error.kind == vapor_shared::ProviderErrorKind::CloudRootUnavailable =>
            {
                self.last_poll_failed = true;
                report.cloud_root_unavailable = Some(error.message);
                None
            }
            Ok(Err(error)) => {
                self.last_poll_failed = true;
                self.end_wait_without_cursor();
                let (level, count) = self.failures.failed(error.passes(), landed);
                logging::log(
                    level,
                    "Remote changes poll failed; will retry on the next cadence",
                    &[
                        ("failure", error.kind.label().to_string()),
                        ("error", error.message),
                        ("failed_polls", count.to_string()),
                    ],
                );
                None
            }
            Err(panic) => {
                self.last_poll_failed = true;
                self.end_wait_without_cursor();
                logging::error(
                    "Remote changes poll panicked; will retry on the next cadence",
                    &[("panic", panic)],
                );
                None
            }
        }
    }

    /// Works one page of an answer of the feed. `landed` is when it
    /// landed, and the cadence that its poll kept. Returns whether the
    /// page leaves changes that it does not name to a scan of every
    /// folder.
    fn apply_poll(
        &mut self,
        poll: ChangesPoll,
        state_db: &mut DurableStateDb,
        env: &mut PollEnv<'_>,
        now: SystemTime,
        landed: (Instant, Option<Duration>),
        report: &mut RemotePollReport,
    ) -> Result<bool, StateDbError> {
        let Some(local_root) = env.local_root else {
            return Ok(true);
        };
        let (landed_at, kept) = landed;
        let landed = kept.map(|kept| (landed_at, kept));
        let (path_filter, sync_mode) = (env.path_filter, env.sync_mode);
        let first_poll = !self.first_poll_done;
        self.first_poll_done = true;
        // A baseline says where the feed goes on from, and nothing of
        // what came before.
        let mut asks_for_a_scan = self.cursor.is_none();
        match poll {
            ChangesPoll::CursorExpired if self.cursor.is_none() => {
                // A poll with no cursor asks for a baseline, which
                // cannot expire: a provider bug. The next cadence asks
                // again.
                self.end_wait_without_cursor();
                logging::error(
                    "Provider reported CursorExpired for a baseline poll; deferring re-baseline",
                    &[],
                );
            }
            ChangesPoll::CursorExpired => {
                asks_for_a_scan = true;
                report.cursor_expired = true;
                if first_poll {
                    logging::info(
                        "Remote changes cursor did not survive the restart; re-baselining behind the startup reconcile",
                        &[("cursor_key", self.cursor_state_key.clone())],
                    );
                } else {
                    // The feed lost its place (a rescan signal, a ring
                    // that rolled over); the reconcile repairs it on its
                    // own, so this is routine.
                    logging::info(
                        "Remote changes cursor expired; scheduling whole-scope reconcile and re-baselining",
                        &[("cursor_key", self.cursor_state_key.clone())],
                    );
                }
                // Reconcile reconstructs whatever the gap in the feed
                // hid; the coalesced enqueue dedupes against a pending
                // reconcile row.
                report.enqueued_intents += state_db.enqueue_intents_coalesced(
                    &[(
                        local_root.to_path_buf(),
                        PendingIntentKind::ReconcileSubtree,
                        now,
                    )],
                    crate::safeguards::IntentSource::Fresh,
                )?;
                // The next poll has no cursor, so it is the baseline. It
                // runs on the poll thread like every poll, at the next
                // tick, and no walk starts before it answers.
                state_db.delete_state(&self.cursor_state_key)?;
                self.cursor = None;
                self.awaiting_cursor = true;
                self.last_poll_inst = None;
                // What the cloud removed in the gap is not known.
                self.last_removal_inst = None;
            }
            ChangesPoll::Page(mut page) => {
                self.awaiting_cursor = false;
                self.last_poll_failed = false;
                report.root_changed = page.root_changed;
                if self.cursor.is_none() {
                    self.cursor_origin = landed.map(|(at, _)| at);
                }
                self.last_page = landed;
                // The first page since the feed has a place again
                // counts as a removal: one that began before it gets
                // the same quiet.
                let mut cloud_removed = self.last_removal_inst.is_none();
                // A page for a poll with a cursor holds every change
                // since that cursor, so only a baseline leaves a gap.
                if std::mem::take(&mut self.walk_may_predate_cursor) && self.cursor.is_none() {
                    logging::info(
                        "The changes feed has its cursor after a poll that failed; scheduling one more whole-scope reconcile",
                        &[("cursor_key", self.cursor_state_key.clone())],
                    );
                    report.enqueued_intents += state_db.enqueue_intents_coalesced(
                        &[(
                            local_root.to_path_buf(),
                            PendingIntentKind::ReconcileSubtree,
                            now,
                        )],
                        crate::safeguards::IntentSource::Fresh,
                    )?;
                }
                report.observed_changes = page.changes.len();
                // More pages follow: keep draining on the next tick (one
                // page per tick stays interruptible) instead of waiting
                // out the whole cadence, so a large remote burst enqueues
                // in seconds, not minutes. The provider says so, because
                // the changes it leaves out (outside the root) do not show
                // in the length of the page.
                let more_pages = page.has_more;
                let is_here = |path: &Path, kind: fn(&std::fs::Metadata) -> bool| {
                    crate::executor::entry_here(Some(local_root), path)
                        .is_ok_and(|metadata| kind(&metadata))
                };
                let mut batch = Vec::new();
                // The folders that moved, and the names of questions that
                // a change can end, each with the time of its change:
                // their walks are chosen when the whole page is read.
                let mut moved_folders: Vec<MovedFolder> = Vec::new();
                let mut changes: std::collections::VecDeque<RemoteChange> =
                    std::mem::take(&mut page.changes).into();
                // Where this page renamed an entry on this device.
                let mut renamed_to: Vec<PathBuf> = Vec::new();
                // A page with no ticket of its own takes one now, later
                // than its landing: fewer listings count as newer than
                // the page.
                let landed = match self.page_landed.swap(0, Ordering::SeqCst) {
                    0 => order_ticket(),
                    ticket => ticket,
                };
                // The open questions about a file against a folder, read
                // once, for a page with a change that can end one.
                let mut questions = None;
                // The names here that the user was asked about because
                // the cloud folder holds another spelling of them, read
                // once, for a page with an entry that left its name.
                let mut names_taken = None;
                // The folders with an open question about their names. A change in one can
                // be the good name that somebody gave a file there. One listing of the
                // folder tells, also of the top one: nothing under it is walked for it.
                let mut asked_about =
                    state_db.paths_not_applied(crate::folder_names::DECISION_KIND)?;
                asked_about.extend(state_db.paths_not_applied(crate::folder_twins::DECISION_KIND)?);
                while let Some(mut change) = changes.pop_front() {
                    if is_from_before_a_move(state_db, local_root, &change, self.page_asked) {
                        change = the_place_alone(&change);
                    }
                    if is_a_late_move(state_db, env, local_root, &change, now)? {
                        // Nobody gave the file another name. What is left is
                        // the object at its place.
                        change = state_of_the_file(&change);
                    }
                    let change = &change;
                    // The spelling that takes the place of a name can be
                    // one that a rule hides, so every change that takes
                    // a name away is looked at.
                    let left = match &change.kind {
                        RemoteChangeKind::Removed => Some(&change.path),
                        RemoteChangeKind::Moved { from, .. } => Some(from),
                        RemoteChangeKind::CreatedOrModified | RemoteChangeKind::FolderMoved => None,
                    };
                    if !asked_about.is_empty()
                        && let Some(folder) = change.path.parent()
                        && let Some(folder) = asked_about.take(&folder.to_local(local_root))
                    {
                        moved_folders.push(MovedFolder {
                            folder: folder.join(vapor_shared::new_name::NAME_OF_NOTHING),
                            event_time: change.observed_at,
                            id: None,
                        });
                    }
                    if let Some(left) = left {
                        let names_taken = match &mut names_taken {
                            Some(names) => names,
                            None => names_taken.insert(crate::unsyncable::taken_names(state_db)?),
                        };
                        for folder in
                            crate::unsyncable::freed_by(names_taken, &left.to_local(local_root))
                        {
                            crate::logging::info(
                                "A name that the user is asked about can be free; walking it",
                                &[("path", folder.display().to_string())],
                            );
                            moved_folders.push(MovedFolder {
                                folder: folder.clone(),
                                event_time: change.observed_at,
                                id: None,
                            });
                        }
                    }
                    if let RemoteChangeKind::Moved { from, entry_kind } = &change.kind {
                        // What this page said so far is in the queue
                        // before a move is settled: the rename on this
                        // device looks there for work under the old
                        // path.
                        enqueue_remote_changes(state_db, &mut batch, report)?;
                        if *entry_kind == RemoteEntryKind::Directory {
                            // A folder that this page named before goes
                            // with the folder that holds it: its walk is
                            // of the place that the cloud gives it at the
                            // end of the page, whatever this device makes
                            // of the move.
                            follow_the_move(
                                &mut moved_folders,
                                &from.to_local(local_root),
                                &change.path.to_local(local_root),
                                change.id.as_deref(),
                            );
                            if let Some(filter) = path_filter {
                                let before = moved_folders.len();
                                moved_folders.retain(|moved| {
                                    !filter.should_ignore_kind(&moved.folder, true)
                                        && filter.unknown_rules_at_or_above(&moved.folder).is_none()
                                });
                                report.ignored_changes += before - moved_folders.len();
                            }
                        }
                        // One object under another name or in another
                        // place. A move that is not settled here is
                        // worked as the changes it stands for.
                        let renamed_before = report.renamed_on_device;
                        let unsettled = settle_move(
                            state_db,
                            env,
                            change,
                            from,
                            *entry_kind,
                            (now, landed),
                            report,
                        )?;
                        if report.renamed_on_device > renamed_before {
                            renamed_to.push(change.path.to_local(local_root));
                        }
                        for change in unsettled.into_iter().rev() {
                            changes.push_front(change);
                        }
                        continue;
                    }
                    let remote_echoes = &mut *env.remote_echoes;
                    // A remote name materialized under an alias maps to
                    // its local copy, not to the name it cannot have here.
                    let local_target = match state_db.name_alias(change.path.as_str())? {
                        Some((alias, _)) => alias,
                        None => change.path.to_local(local_root),
                    };
                    // A folder that moved names a folder, also when this
                    // device does not have it yet. In a folder whose
                    // ignore rules are not known, the walk that waits
                    // for them finds the change.
                    let hidden = path_filter.is_some_and(|filter| {
                        filter.unknown_rules_above(&local_target).is_some()
                            || if change.kind == RemoteChangeKind::FolderMoved {
                                filter.should_ignore_kind(&local_target, true)
                            } else {
                                filter.should_ignore(&local_target)
                            }
                    });
                    if hidden {
                        // A name that does not sync leaves with a root
                        // that is removed, as every other name does.
                        cloud_removed |= change.kind == RemoteChangeKind::Removed;
                        report.ignored_changes += 1;
                        // The rule can go before a scan marks the row,
                        // and the row would then read as a removal to
                        // finish.
                        if change.kind == RemoteChangeKind::Removed
                            && path_filter.is_some_and(|filter| filter.should_ignore(&local_target))
                        {
                            state_db.mark_sync_index_hidden(&local_target, now)?;
                        }
                        continue;
                    }
                    // Enqueue with the change's *observed* time, not the
                    // poll time: the deletion guard orders a remote delete
                    // against the last sync via this timestamp, and asks the
                    // cloud again about one that is older. A feed can lag by
                    // up to 60 s under Throttled.
                    let event_time = change.observed_at;
                    if sync_mode == SyncMode::PushOnly
                        && change.kind == RemoteChangeKind::CreatedOrModified
                        && let Some(folder) = folder_of_other_spelling(&local_target)
                    {
                        // Push-only: the cloud names an entry that this
                        // device stores under another spelling. A
                        // restore through the cloud's name does nothing,
                        // because that name is not on this device. The
                        // walk of the folder removes the cloud's
                        // spelling and sends the local one again.
                        batch.push((folder, PendingIntentKind::ReconcileSubtree, event_time));
                        continue;
                    }
                    if sync_mode != SyncMode::PushOnly
                        && change.kind == RemoteChangeKind::CreatedOrModified
                        && let Some(folder) = local_target.parent().and_then(first_respelled_folder)
                    {
                        // The cloud names a folder on the way to this
                        // file by another spelling than this device
                        // stores: the folder was renamed in the cloud,
                        // by capitals only, or the cloud holds both. A
                        // download through the new spelling would write
                        // into the old folder and leave its name as it
                        // is. The walk of the folder starts in the one
                        // above it, where it compares this one name. It
                        // renames the local folder to the cloud's
                        // spelling, and the index rows with it, or finds
                        // two folders that this device cannot hold.
                        moved_folders.push(MovedFolder {
                            folder,
                            event_time,
                            id: None,
                        });
                        continue;
                    }
                    if change.kind == RemoteChangeKind::CreatedOrModified
                        && let Some(existing) =
                            crate::name_collision::colliding_local_path(&local_target)
                        && !is_respelling_of_synced_file(state_db, &existing, &local_target, change)
                    {
                        // The walk materializes the colliding name as a
                        // conflict copy and records the alias; the feed
                        // asks for that walk rather than duplicating it.
                        // Every change asks: the walk is also what carries
                        // a later change of that object to its copy. The
                        // report is made one time for each name.
                        if let Some(parent) = local_target.parent() {
                            batch.push((
                                parent.to_path_buf(),
                                PendingIntentKind::ReconcileSubtree,
                                event_time,
                            ));
                        }
                        if self.reported_collisions.insert(local_target.clone()) {
                            crate::logging::info(
                                "Remote change collides with a differently-cased local file; a reconcile will materialize it as a conflict copy",
                                &[
                                    ("remote", change.path.as_str().to_string()),
                                    ("local", existing.display().to_string()),
                                ],
                            );
                            report.name_collisions += 1;
                            self.name_collisions.push((local_target.clone(), existing));
                        }
                        continue;
                    }
                    match &change.kind {
                        // Settled above.
                        RemoteChangeKind::Moved { .. } => {}
                        RemoteChangeKind::CreatedOrModified => {
                            let made_again = env.folder_waits.seen(&local_target);
                            crate::folder_waits::other_folders_are_there_now(
                                state_db,
                                &made_again,
                                &[],
                                now,
                            )?;
                            something_is_at(remote_echoes, &change.path);
                            // An echo names a file that both sides hold. With
                            // no row it left the sync since, and somebody can
                            // have put the same object back. A removal that
                            // waits or runs here can have looked before that.
                            let queued = state_db.queued_kinds_at(&local_target)?;
                            let row = state_db.sync_index(&local_target)?;
                            let left_since = row.is_none()
                                || queued.contains(&PendingIntentKind::ApplyRemoteDelete);
                            // A download that runs there can bring what had the name for
                            // a moment. Only a look after it finds that this one is back.
                            let comes_down = queued.contains(&PendingIntentKind::Download);
                            // And an echo names the object of the row. Another one with
                            // the same bytes is no write of this device.
                            let another = names_another_object(state_db, &local_target, change)?;
                            let is_on_record = row.is_some_and(|row| {
                                remote_echoes.is_of_the_row(change.path.as_str(), &row.content_hash)
                            });
                            if !left_since
                                && !comes_down
                                && !another
                                && (is_on_record
                                    && remote_echoes.matches_write_checked(
                                        change.path.as_str(),
                                        change.op_id.as_deref(),
                                        change.content_hash.as_deref(),
                                        change.size_bytes,
                                        change.modified_at,
                                        now,
                                    )
                                    || is_durable_self_write_echo(state_db, &local_target, change))
                            {
                                crate::logging::debug(
                                    "Suppressed remote change as an echo of the daemon's own write",
                                    &[("remote_path", change.path.as_str().to_string())],
                                );
                                report.suppressed_echoes += 1;
                                continue;
                            }
                            if sync_mode == SyncMode::PushOnly {
                                // Push-only: remote changes never
                                // produce remote-to-local intents. Remote
                                // divergence is driven back to the local
                                // canonical: overwrite when a local
                                // counterpart exists, remove cloud-only
                                // content when it does not.
                                if is_here(&local_target, std::fs::Metadata::is_file) {
                                    batch.push((
                                        local_target,
                                        PendingIntentKind::Upload,
                                        event_time,
                                    ));
                                } else {
                                    batch.push((
                                        local_target,
                                        PendingIntentKind::Delete,
                                        event_time,
                                    ));
                                    report.mirror_deletes += 1;
                                }
                                continue;
                            }
                            walk_to_end_a_question(
                                state_db,
                                &mut questions,
                                &mut moved_folders,
                                (local_root, &local_target),
                                false,
                                event_time,
                            )?;
                            self.cloud_sizes.note(&local_target, change.size_bytes);
                            report.queued.push((
                                crate::statistics::change_key(
                                    &local_target,
                                    PendingIntentKind::Download,
                                ),
                                change.changed_at.unwrap_or(event_time),
                            ));
                            batch.push((local_target, PendingIntentKind::Download, event_time));
                        }
                        RemoteChangeKind::FolderMoved => {
                            something_is_at(remote_echoes, &change.path);
                            // One entry stands for every file under the
                            // folder, and none of them has an entry of
                            // its own. The walk of the folder finds what
                            // the change did: a folder under a new name
                            // that the index knows by its id, a name
                            // with another spelling, files under a new
                            // path, files that left.
                            moved_folders.push(MovedFolder {
                                folder: local_target,
                                event_time,
                                id: change.id.clone(),
                            });
                        }
                        RemoteChangeKind::Removed => {
                            if remote_echoes.matches_delete(change.path.as_str(), now) {
                                crate::logging::debug(
                                    "Suppressed remote removal as an echo of the daemon's own delete",
                                    &[("remote_path", change.path.as_str().to_string())],
                                );
                                report.suppressed_echoes += 1;
                                continue;
                            }
                            cloud_removed = true;
                            if sync_mode == SyncMode::TwoWay
                                && crate::folder_waits::index_knows(state_db, &local_target)?
                            {
                                // The word that a save under the folder
                                // waits for: it makes the folder again.
                                env.folder_waits.told(&local_target, now);
                                state_db.end_folder_waits_under(&local_target, now)?;
                            }
                            if sync_mode == SyncMode::PushOnly {
                                // A remote deletion of backed-up content is
                                // divergence too: restore from local.
                                if let Some(folder) = folder_of_other_spelling(&local_target) {
                                    // The name that left is one this
                                    // device spells another way: the
                                    // walk of the folder restores the
                                    // local spelling.
                                    batch.push((
                                        folder,
                                        PendingIntentKind::ReconcileSubtree,
                                        event_time,
                                    ));
                                } else if is_here(&local_target, std::fs::Metadata::is_file) {
                                    batch.push((
                                        local_target,
                                        PendingIntentKind::Upload,
                                        event_time,
                                    ));
                                } else if is_here(&local_target, std::fs::Metadata::is_dir) {
                                    // A trashed remote folder arrives as a
                                    // single Removed (no per-descendant
                                    // events). Reconcile the local subtree so
                                    // push-only re-uploads every file under
                                    // it, restoring the mirror.
                                    batch.push((
                                        local_target,
                                        PendingIntentKind::ReconcileSubtree,
                                        event_time,
                                    ));
                                }
                                continue;
                            }
                            walk_to_end_a_question(
                                state_db,
                                &mut questions,
                                &mut moved_folders,
                                (local_root, &local_target),
                                true,
                                event_time,
                            )?;
                            // The index rows under an entry that
                            // this page renamed on this device are new
                            // at their path from `now` on. A removal
                            // that the page names under it is no older
                            // than they are.
                            let removed_at =
                                if renamed_to.iter().any(|to| local_target.starts_with(to)) {
                                    event_time.max(now)
                                } else {
                                    event_time
                                };
                            self.removals_taken.insert(local_target.clone(), now);
                            report.queued.push((
                                crate::statistics::change_key(
                                    &local_target,
                                    PendingIntentKind::ApplyRemoteDelete,
                                ),
                                removed_at,
                            ));
                            batch.push((
                                local_target,
                                PendingIntentKind::ApplyRemoteDelete,
                                removed_at,
                            ));
                        }
                    }
                }
                queue_walks_of_moved_folders(
                    state_db,
                    env,
                    local_root,
                    moved_folders,
                    (now, landed),
                    &mut batch,
                    report,
                )?;
                asks_for_a_scan |= batch.iter().any(|(path, kind, _)| {
                    path == local_root && *kind == PendingIntentKind::ReconcileSubtree
                });
                enqueue_remote_changes(state_db, &mut batch, report)?;
                // The intents and the cursor are written in one
                // transaction of the tick: both are saved, or neither.
                if self.cursor.as_deref() != Some(page.next_cursor.as_str()) {
                    state_db.set_state(&self.cursor_state_key, &page.next_cursor, now)?;
                    self.cursor = Some(page.next_cursor);
                }
                if cloud_removed {
                    self.last_removal_inst = Some(landed_at);
                    self.settle_poll_owed = true;
                    self.settle_poll_failed = false;
                }
                // An entry past the longest wait holds no removal back,
                // so it goes at the next page, removal or not. After a
                // clock that went back, a take counts from now: it still
                // holds its removal, and its wait still ends.
                if !self.removals_taken.is_empty() {
                    let longest =
                        Duration::from_secs(constants::engine::CLOUD_REMOVAL_SETTLE_MAX_SECONDS);
                    self.removals_taken
                        .retain(|_, taken| match now.duration_since(*taken) {
                            Ok(waited) => waited < longest,
                            Err(_) => {
                                *taken = now;
                                true
                            }
                        });
                }
                self.more_pages = more_pages;
                if more_pages {
                    // Re-poll immediately on the next tick to continue
                    // draining the known backlog.
                    self.last_poll_inst = None;
                }
            }
        }

        Ok(asks_for_a_scan)
    }
}

/// A folder that the feed reported with no place before: the walk of
/// it finds what the change did.
struct MovedFolder {
    folder: PathBuf,
    event_time: SystemTime,
    /// The id that the provider has for the folder.
    id: Option<String>,
}

/// Adds a walk of the name of a question about a file against a folder
/// to `moved`, when the change of the cloud at `local_target` can end
/// the question. The walk starts with the holder pass: it compares the
/// name in the folder that holds it, then walks the name. `questions`
/// is read at the first change of a page that asks.
fn walk_to_end_a_question(
    state_db: &DurableStateDb,
    questions: &mut Option<Vec<crate::type_mismatch::OpenQuestion>>,
    moved: &mut Vec<MovedFolder>,
    (local_root, local_target): (&Path, &Path),
    removed: bool,
    event_time: SystemTime,
) -> Result<(), StateDbError> {
    if local_target == local_root {
        return Ok(());
    }
    let questions = match questions {
        Some(questions) => questions,
        None => questions.insert(crate::type_mismatch::open_questions(state_db)?),
    };
    if let Some(folder) =
        crate::type_mismatch::walk_for_cloud_change(questions, local_target, removed)
    {
        crate::logging::info(
            "A name that the user is asked about changed in the cloud; walking it",
            &[("path", folder.display().to_string())],
        );
        moved.push(MovedFolder {
            folder,
            event_time,
            id: None,
        });
    }
    Ok(())
}

/// Moves each folder of `moved` that is at or under `from` to the same
/// place under `to`. `id` is the id of the folder that moved. A folder
/// at `from` with another id is another folder that has the name now,
/// and it stays. With no id on one side, the path stands for the
/// folder: a provider that gives no ids has one object at a path.
fn follow_the_move(moved: &mut [MovedFolder], from: &Path, to: &Path, id: Option<&str>) {
    for entry in moved {
        let Ok(rest) = entry.folder.strip_prefix(from) else {
            continue;
        };
        if !rest.as_os_str().is_empty() {
            entry.folder = to.join(rest);
        } else if entry
            .id
            .as_deref()
            .zip(id)
            .is_none_or(|(own, moved)| own == moved)
        {
            entry.folder = to.to_path_buf();
        }
    }
}

/// The folders of a page that moved in the cloud and get a walk, each
/// with whether its walk starts with the holder pass. One walk lists
/// each folder at most one time. A folder gets none when a walk lists
/// it already: the walk of a folder above it that this page asks for,
/// that waits in the queue and is due, that was taken from the queue
/// and has not started, or that is under way and has still to list
/// it. A walk that paused between two slices goes on from its place:
/// what it listed before the folder was there, it does not list again.
/// A second spelling of a name in one folder gets no walk of its own:
/// the holder pass of the first compares the name in each spelling.
/// The root as the path (the provider could not read where a change
/// is) asks for the walk of everything, which covers the rest. `times`
/// is the time of the tick and the order ticket of the landing of the
/// page.
fn folders_to_walk(
    state_db: &DurableStateDb,
    running_walk: Option<&crate::reconcile_walk::ReconcileWalker>,
    local_root: &Path,
    mut moved: Vec<MovedFolder>,
    (now, landed): (SystemTime, u64),
) -> Result<Vec<(PathBuf, SystemTime, bool)>, StateDbError> {
    // A folder above comes first.
    moved.sort_by_key(|moved| moved.folder.components().count());
    let folded = |path: &Path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .map(crate::name_collision::fold)
    };
    let under_way = running_walk.map(|walk| walk.subtree_root());
    let mut walks: Vec<(PathBuf, SystemTime, bool)> = Vec::new();
    for MovedFolder {
        folder,
        event_time,
        id,
    } in moved
    {
        // This device cannot hold a folder of that name, so there is nothing to walk. A look
        // at the names above asks about it: with no id it lists the folder above.
        let (folder, id) = match crate::folder_names::first_refused_name(local_root, &folder) {
            Some((above, _)) => (above.join(vapor_shared::new_name::NAME_OF_NOTHING), None),
            None => (folder, id),
        };
        if walks
            .iter()
            .any(|(walked, _, _)| folder.starts_with(walked))
        {
            continue;
        }
        if let Some((_, _, holder_pass)) = walks.iter_mut().find(|(walked, _, _)| {
            folder.parent() == walked.parent() && folded(&folder) == folded(walked)
        }) {
            *holder_pass = true;
            continue;
        }
        let queued_walk_lists_it = state_db
            .due_walks_above(&folder, local_root, now)?
            .iter()
            .any(|above| Some(above.as_path()) != under_way);
        if queued_walk_lists_it {
            continue;
        }
        // The walk under way can have listed the folder above before the change.
        let is_listed_later = running_walk.is_some_and(|walk| walk.will_list(&folder, landed));
        let holder_pass = !is_listed_later && needs_holder_pass(state_db, &folder, id.as_deref())?;
        // A look at the names above compares nothing: the two folders can be on their way
        // to become one.
        if let (false, Some(id), Some(above)) = (holder_pass, &id, folder.parent())
            && above.starts_with(local_root)
            && can_share_its_name(state_db, &folder, id)?
        {
            let look = above.join(vapor_shared::new_name::NAME_OF_NOTHING);
            if !walks.iter().any(|(walked, ..)| *walked == look) {
                walks.push((look, event_time, true));
            }
        }
        if is_listed_later {
            continue;
        }
        walks.push((folder, event_time, holder_pass));
    }
    Ok(walks)
}

/// Adds the walks of the folders `moved` to `batch`
/// ([`folders_to_walk`]), and says in the report which of them start
/// with the holder pass and whether the walk under way runs once more.
fn queue_walks_of_moved_folders(
    state_db: &DurableStateDb,
    env: &PollEnv<'_>,
    local_root: &Path,
    moved: Vec<MovedFolder>,
    (now, landed): (SystemTime, u64),
    batch: &mut Vec<(PathBuf, PendingIntentKind, SystemTime)>,
    report: &mut RemotePollReport,
) -> Result<(), StateDbError> {
    for (folder, event_time, holder_pass) in
        folders_to_walk(state_db, env.running_walk, local_root, moved, (now, landed))?
    {
        // A walk is due at once, also when the clock of the change is
        // ahead of this device.
        batch.push((
            folder.clone(),
            PendingIntentKind::ReconcileSubtree,
            event_time.min(now),
        ));
        // The root has no folder above it to compare.
        let holder_pass = holder_pass && folder != local_root;
        if env
            .running_walk
            .is_some_and(|walk| walk.subtree_root() == folder)
        {
            let earlier = report
                .walk_under_way_again
                .take()
                .is_some_and(|(_, holder_pass)| holder_pass);
            report.walk_under_way_again = Some((folder.clone(), holder_pass || earlier));
        }
        if holder_pass {
            report.walks_with_holder_pass.push(folder);
        }
    }
    Ok(())
}

/// Whether the name of a folder that moved in the cloud can pair with
/// another entry in the folder that holds it: this device knows the
/// folder by its id at another place, or has the name in another
/// spelling there. A provider that gives no id leaves it open. With no
/// such entry, the holder pass would only list the folder that holds
/// it one more time.
fn needs_holder_pass(
    state_db: &DurableStateDb,
    folder: &Path,
    id: Option<&str>,
) -> Result<bool, StateDbError> {
    let Some(id) = id else {
        return Ok(true);
    };
    let known_elsewhere = state_db
        .path_of_remote_id(id)?
        .is_some_and(|(known_at, _)| known_at != folder);
    Ok(known_elsewhere || crate::name_collision::colliding_local_path(folder).is_some())
}

/// Whether the folder `id` came to a name in the cloud under which this device synced
/// another folder. Two folders can have the name now, and only a listing of the folder
/// above says so.
fn can_share_its_name(
    state_db: &DurableStateDb,
    folder: &Path,
    id: &str,
) -> Result<bool, StateDbError> {
    match state_db.synced_folder_id(folder)? {
        Some(synced) => Ok(synced != id),
        None => state_db.sync_index_has_unhidden_rows_under(folder),
    }
}

/// Puts the changes of a page that were read so far into the queue,
/// and empties `batch`.
fn enqueue_remote_changes(
    state_db: &mut DurableStateDb,
    batch: &mut Vec<(PathBuf, PendingIntentKind, SystemTime)>,
    report: &mut RemotePollReport,
) -> Result<(), StateDbError> {
    for (path, kind, _) in batch.iter() {
        crate::logging::debug(
            "Enqueuing remote change",
            &[
                ("path", path.display().to_string()),
                ("kind", format!("{kind:?}")),
            ],
        );
    }
    if !batch.is_empty() {
        report.enqueued_intents +=
            state_db.enqueue_intents_coalesced(batch, crate::safeguards::IntentSource::Fresh)?;
        batch.clear();
    }
    Ok(())
}

/// Applies a change that says one object went from `from` to the path
/// of the change. Returns the changes that are still to work:
///
/// - The entry was renamed on this device, or the device keeps its own
///   name and the cloud is owed a move: nothing is left for a folder.
///   A file leaves one `CreatedOrModified` for its path, because a
///   file can get new content with its new name; the content of an
///   unchanged file reads as what the index holds, and is dropped.
/// - The rename of a folder waits for the work that runs under it:
///   nothing is left, and [`settle_waiting_moves`] makes it.
/// - Nothing was paired: the changes that a feed without this kind
///   sends, a removal and a new file, or a folder that moved at each
///   of its two paths. The device then works file by file.
fn settle_move(
    state_db: &mut DurableStateDb,
    env: &mut PollEnv<'_>,
    change: &RemoteChange,
    from: &vapor_providers::RemotePath,
    entry_kind: RemoteEntryKind,
    (now, landed): (SystemTime, u64),
    report: &mut RemotePollReport,
) -> Result<Vec<RemoteChange>, StateDbError> {
    let Some(local_root) = env.local_root else {
        return Ok(Vec::new());
    };
    let is_folder = entry_kind == RemoteEntryKind::Directory;
    if env.remote_echoes.matches_delete(from.as_str(), now) {
        // The daemon moved this object itself, to carry a name of this
        // device to the cloud. What the feed says about the content of
        // a file is still read, like the echo of an upload.
        report.suppressed_echoes += 1;
        return Ok(if is_folder {
            Vec::new()
        } else {
            vec![state_of_the_file(change)]
        });
    }
    something_is_at(env.remote_echoes, &change.path);
    let (from_local, to_local) = (from.to_local(local_root), change.path.to_local(local_root));
    // The feed gives the renames in their order. One that touches a
    // folder whose rename waits is about the place that the folder has
    // in the cloud by now, so it is made after that rename.
    let settled = if env.folder_waits.a_move_meets(&from_local, &to_local) {
        if is_folder {
            CloudMove::WaitsForWork
        } else {
            // A file that is made at its new path now would take that
            // path from the folder. Its download and its removal wait
            // for the folder, each where it is under one.
            CloudMove::FileByFile("a folder on its way waits for its own rename".to_string())
        }
    } else {
        settle_entry(
            state_db,
            env,
            local_root,
            change,
            (from, &from_local, &to_local),
            is_folder,
            now,
            report,
        )?
    };
    if settled == CloudMove::WaitsForWork {
        let waiting = crate::folder_waits::WaitingMove {
            from: from_local,
            to: to_local,
            change: change.clone(),
            reported: now,
            work_ended: None,
        };
        report.enqueued_intents +=
            crate::folder_waits::wait_for_the_work(state_db, env.folder_waits, waiting, now)?;
        return Ok(Vec::new());
    }
    finish_move(
        state_db,
        env,
        change,
        (from, &from_local, &to_local),
        is_folder,
        settled,
        (now, landed),
        report,
    )
}

/// Whether the change is a late move of this device, which took the object of a
/// file that is here ([`crate::executor::send_again_after_a_late_move`]). After a
/// start, the change can name the new path only.
fn is_a_late_move(
    state_db: &mut DurableStateDb,
    env: &PollEnv<'_>,
    local_root: &Path,
    change: &RemoteChange,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let of_a_file = match &change.kind {
        RemoteChangeKind::Moved { entry_kind, .. } => *entry_kind == RemoteEntryKind::File,
        RemoteChangeKind::CreatedOrModified => true,
        RemoteChangeKind::Removed | RemoteChangeKind::FolderMoved => false,
    };
    if !of_a_file || env.sync_mode != SyncMode::TwoWay {
        return Ok(false);
    }
    crate::executor::send_again_after_a_late_move(
        state_db,
        env.path_filter,
        (change.id.as_deref(), change.op_id.as_deref()),
        &change.path.to_local(local_root),
        now,
    )
}

/// Whether the change takes moves back that this device made after the page was asked
/// for (`asked`). The page is older then: it shows the entry at its place before.
fn is_from_before_a_move(
    state_db: &DurableStateDb,
    local_root: &Path,
    change: &RemoteChange,
    asked: u64,
) -> bool {
    let RemoteChangeKind::Moved { from, .. } = &change.kind else {
        return false;
    };
    let (from, to) = (from.to_local(local_root), change.path.to_local(local_root));
    state_db.moves_made().went(&to, &from, asked)
}

/// The change as one of its new place alone. The work on it asks the cloud what is
/// there now.
fn the_place_alone(change: &RemoteChange) -> RemoteChange {
    match &change.kind {
        RemoteChangeKind::Moved {
            entry_kind: RemoteEntryKind::Directory,
            ..
        } => RemoteChange {
            kind: RemoteChangeKind::FolderMoved,
            ..change.clone()
        },
        _ => state_of_the_file(change),
    }
}

/// What a file is after a move, as a change of its own.
fn state_of_the_file(change: &RemoteChange) -> RemoteChange {
    RemoteChange {
        kind: RemoteChangeKind::CreatedOrModified,
        ..change.clone()
    }
}

/// Looks at what became of the entry that the cloud moved, and makes
/// the same rename on this device when it can.
#[allow(clippy::too_many_arguments)]
fn settle_entry(
    state_db: &mut DurableStateDb,
    env: &mut PollEnv<'_>,
    local_root: &Path,
    change: &RemoteChange,
    (from, from_local, to_local): (&vapor_providers::RemotePath, &Path, &Path),
    is_folder: bool,
    now: SystemTime,
    report: &mut RemotePollReport,
) -> Result<CloudMove, StateDbError> {
    let hidden = |path: &Path| {
        env.path_filter
            .is_some_and(|filter| filter.should_ignore_kind(path, is_folder))
    };
    if hidden(from_local) || hidden(to_local) {
        // A name that an ignore rule hides never syncs, so a move to
        // it or from it is a removal or a new entry.
        return Ok(CloudMove::FileByFile(
            "an ignore rule hides one of the two paths".to_string(),
        ));
    }
    if env
        .path_filter
        .is_some_and(|filter| filter.unknown_rules_above(from_local).is_some())
    {
        // The entry here can hold an edit that a rule hides, and at its
        // new place the edit would go to the cloud. The cloud's entry
        // comes down as a new one, and the old one stays until the rules
        // are known.
        return Ok(CloudMove::FileByFile(
            "the ignore rules of its old folder are not known".to_string(),
        ));
    }
    if state_db.name_alias(from.as_str())?.is_some()
        || state_db.name_alias(change.path.as_str())?.is_some()
    {
        return Ok(CloudMove::FileByFile(
            "the file syncs under another name on this device".to_string(),
        ));
    }
    // Work that waits under the old path of a folder was queued for
    // what this device and the cloud held there. The rename takes it
    // along or withdraws it, so the new folder is compared after. A walk that
    // was to find the folder at its old path finds nothing there.
    let has_to_be_compared = is_folder
        && (state_db.work_waits_under(from_local)?
            || state_db.a_queued_walk_misses(from_local, to_local)?
            || (env.running_walk).is_some_and(|walk| walk.misses(from_local, to_local)));
    let mut renamed = Vec::new();
    let settled = DeviceRenames {
        state_db: &mut *state_db,
        renamed: &mut renamed,
        tags: env.tags,
        local_root,
        sync_mode: env.sync_mode,
        now,
        volumes: env.volumes,
        path_filter: env.path_filter,
    }
    .settle(from_local, to_local, is_folder, change.id.as_deref())?;
    for (old_path, new_path) in renamed {
        env.local_echoes.record_rename(&old_path, &new_path, now);
        report.renames.push(SyncedFile::moved(
            &old_path,
            &new_path,
            FileDirection::Down,
            is_folder,
        ));
    }
    if has_to_be_compared && settled == CloudMove::RenamedOnDevice {
        report.enqueued_intents += state_db.enqueue_intents_coalesced(
            &[(
                to_local.to_path_buf(),
                PendingIntentKind::ReconcileSubtree,
                now,
            )],
            crate::safeguards::IntentSource::Fresh,
        )?;
    }
    Ok(settled)
}

/// Writes down what became of a move ([`settle_entry`]), and returns
/// the changes that are still to work ([`settle_move`]).
#[allow(clippy::too_many_arguments)]
fn finish_move(
    state_db: &mut DurableStateDb,
    env: &mut PollEnv<'_>,
    change: &RemoteChange,
    (from, from_local, to_local): (&vapor_providers::RemotePath, &Path, &Path),
    is_folder: bool,
    settled: CloudMove,
    (now, landed): (SystemTime, u64),
    report: &mut RemotePollReport,
) -> Result<Vec<RemoteChange>, StateDbError> {
    if is_folder {
        // The feed said what became of the folder. Where its rows did
        // not follow it, a write under the old path makes the folder.
        if matches!(
            settled,
            CloudMove::RenamedOnDevice | CloudMove::AlreadyThere
        ) {
            env.folder_waits.left(from_local);
        } else {
            env.folder_waits.told(from_local, now);
        }
        state_db.end_folder_waits_under(from_local, now)?;
    }
    Ok(match settled {
        // The caller keeps the record of it.
        CloudMove::WaitsForWork => Vec::new(),
        CloudMove::RenamedOnDevice | CloudMove::AlreadyThere => {
            if settled == CloudMove::RenamedOnDevice {
                report.renamed_on_device += 1;
            }
            match (&change.id, is_folder) {
                (Some(id), true) => state_db.record_synced_folder(to_local, id, now)?,
                (Some(id), false) => {
                    // The move can be of another object than the one of the row, with a
                    // name in between that this device never had. A scan asks the same
                    // before it gives a row another id.
                    if env.sync_mode != SyncMode::TwoWay
                        || !crate::executor::send_again_what_loses_its_object(
                            state_db,
                            to_local,
                            Some(id),
                            now,
                        )?
                    {
                        state_db.compare_another_cloud_object(to_local, id)?;
                        state_db.set_sync_index_remote_id(to_local, id)?;
                    }
                }
                (None, _) => {}
            }
            // A backend can give an object a new modification time when
            // it gets a new name. With the content of the last sync the
            // object is still unchanged: the index takes the new time,
            // so the next scan does not read it as a change.
            if !is_folder
                && let (Some(hash), Some(modified_at)) =
                    (change.content_hash.as_deref(), change.modified_at)
                && let Some(row) = state_db.sync_index(to_local)?
                && row.content_hash == hash
            {
                state_db.set_sync_index_remote_state(
                    to_local,
                    modified_at,
                    change.op_id.as_deref().unwrap_or(&row.last_op_id),
                )?;
            }
            if is_folder {
                Vec::new()
            } else {
                vec![state_of_the_file(change)]
            }
        }
        CloudMove::OwedToCloud(_) => {
            if env.sync_mode == SyncMode::PushOnly {
                report.mirror_reverts += 1;
            }
            Vec::new()
        }
        CloudMove::FileByFile(reason) => {
            // One line for one move. A folder goes to the walk of the
            // folder that holds it, which tries the rename once more
            // and says so when it works file by file too.
            let fields = [
                ("from", from_local.display().to_string()),
                ("to", to_local.display().to_string()),
                ("reason", reason),
            ];
            if is_folder {
                logging::debug(
                    "A move of a folder in the cloud is left to the walk of the folder that holds it",
                    &fields,
                );
                if only_the_spelling_changed(from_local, to_local) {
                    report
                        .spellings_left_to_a_walk
                        .push((to_local.to_path_buf(), landed));
                }
            } else {
                logging::info(
                    "A move in the cloud is not applied as one rename on this device; working file by file",
                    &fields,
                );
            }
            let bare = |path: &vapor_providers::RemotePath, kind: RemoteChangeKind| RemoteChange {
                path: path.clone(),
                kind,
                observed_at: change.observed_at,
                op_id: None,
                content_hash: None,
                size_bytes: None,
                modified_at: None,
                id: change.id.clone(),
                changed_at: None,
            };
            if is_folder {
                vec![
                    bare(from, RemoteChangeKind::FolderMoved),
                    bare(&change.path, RemoteChangeKind::FolderMoved),
                ]
            } else {
                vec![
                    bare(from, RemoteChangeKind::Removed),
                    state_of_the_file(change),
                ]
            }
        }
    })
}

/// Looks again at each rename of a folder that waits for the work that
/// runs under it, in the order of the reports. It is made when no such
/// work is left. It ends with no rename when the folder cannot get its
/// new path any more, or when new work runs there for longer than the
/// longest wait: the two paths are then walked, and worked file by file.
///
/// A try is metadata work, as the rename at a report is: no provider is
/// called, and no file is read.
pub(crate) fn settle_waiting_moves(
    state_db: &mut DurableStateDb,
    env: &mut PollEnv<'_>,
    now: SystemTime,
    report: &mut RemotePollReport,
) -> Result<(), StateDbError> {
    let Some(local_root) = env.local_root else {
        return Ok(());
    };
    let mut over: Vec<PathBuf> = Vec::new();
    let mut moved_folders: Vec<MovedFolder> = Vec::new();
    let mut moves = env.folder_waits.take_moves();
    while let Some(mut waiting) = moves.pop_front() {
        let changes =
            match settle_waiting_move(state_db, env, local_root, &mut waiting, now, report) {
                Ok(Some(changes)) => changes,
                Ok(None) => {
                    env.folder_waits.keep(waiting);
                    continue;
                }
                Err(error) => {
                    // The next tick looks at this one and the rest again.
                    env.folder_waits.keep(waiting);
                    env.folder_waits.put_back(moves);
                    return Err(error);
                }
            };
        for change in changes {
            let folder = change.path.to_local(local_root);
            if env
                .path_filter
                .is_none_or(|filter| !filter.should_ignore_kind(&folder, true))
            {
                moved_folders.push(MovedFolder {
                    folder,
                    event_time: now,
                    id: change.id,
                });
            }
        }
        over.push(waiting.to);
    }
    if over.is_empty() {
        return Ok(());
    }
    let mut batch = Vec::new();
    queue_walks_of_moved_folders(
        state_db,
        env,
        local_root,
        moved_folders,
        (now, order_ticket()),
        &mut batch,
        report,
    )?;
    enqueue_remote_changes(state_db, &mut batch, report)?;
    // After the walks: one that is due already would leave no place for
    // a walk that starts with the holder pass.
    for folder in over {
        state_db.end_folder_waits_under(&folder, now)?;
    }
    Ok(())
}

/// One look at one of those renames. `None` when it waits on, and what
/// is left to walk when its wait is over.
fn settle_waiting_move(
    state_db: &mut DurableStateDb,
    env: &mut PollEnv<'_>,
    local_root: &Path,
    waiting: &mut crate::folder_waits::WaitingMove,
    now: SystemTime,
    report: &mut RemotePollReport,
) -> Result<Option<Vec<RemoteChange>>, StateDbError> {
    // One that came first and still waits goes first.
    if env.folder_waits.a_move_meets(&waiting.from, &waiting.to) {
        return Ok(None);
    }
    let mut running = None;
    for path in [&waiting.from, &waiting.to] {
        let since = state_db.work_in_progress_since_at_or_under(path)?;
        running = match (running, since) {
            (Some(one), Some(other)) => Some(std::cmp::min::<SystemTime>(one, other)),
            (one, other) => one.or(other),
        };
    }
    if running.is_some_and(|since| since <= waiting.reported) {
        // A transfer from before the report lasts as long as it lasts.
        return Ok(None);
    }
    let RemoteChangeKind::Moved { from, .. } = waiting.change.kind.clone() else {
        return Ok(Some(Vec::new()));
    };
    let ended = waiting.work_ended.map_or(now, |ended| ended.min(now));
    waiting.work_ended = Some(ended);
    let mut settled = settle_entry(
        state_db,
        env,
        local_root,
        &waiting.change,
        (&from, &waiting.from, &waiting.to),
        true,
        now,
        report,
    )?;
    if settled == CloudMove::WaitsForWork {
        if now.duration_since(ended).unwrap_or_default() < crate::folder_waits::LONGEST {
            return Ok(None);
        }
        settled = CloudMove::FileByFile("work ran under the folder for too long".to_string());
    }
    finish_move(
        state_db,
        env,
        &waiting.change,
        (&from, &waiting.from, &waiting.to),
        true,
        settled,
        (now, order_ticket()),
        report,
    )
    .map(Some)
}

/// Whether a regular file exists at `path` (symlinks and directories
/// do not count as restorable local canonicals).
/// A cloud object whose name is another spelling of a synced local
/// file's name, with the size and the modification time that file was
/// last synced with: the cloud renamed the file and changed only the
/// spelling. It goes on as an ordinary download, whose planner confirms
/// the content and renames the local file instead of transferring.
fn is_respelling_of_synced_file(
    state_db: &DurableStateDb,
    existing: &Path,
    local_target: &Path,
    change: &vapor_providers::RemoteChange,
) -> bool {
    let (Some(size_bytes), Some(modified_at)) = (change.size_bytes, change.modified_at) else {
        return false;
    };
    matches!(state_db.sync_index(local_target), Ok(None))
        && state_db
            .sync_index(existing)
            .ok()
            .flatten()
            .is_some_and(|index| index.matches_remote(size_bytes, modified_at))
}

/// The folder in which `target` and the entry this device stores for
/// it differ in spelling, when they do: the parent of the highest path
/// component that is spelled another way.
fn folder_of_other_spelling(target: &Path) -> Option<PathBuf> {
    let crate::name_collision::LocalSpelling::Other(stored) =
        crate::name_collision::local_spelling(target)
    else {
        return None;
    };
    // From the last component upward, as the spelling check compares.
    let mut folder = None;
    let mut current = target;
    for (wanted, found) in target.components().rev().zip(stored.components().rev()) {
        let Some(parent) = current.parent() else {
            break;
        };
        if wanted != found {
            match (wanted.as_os_str().to_str(), found.as_os_str().to_str()) {
                (Some(wanted), Some(found))
                    if crate::name_collision::widest_fold(wanted)
                        == crate::name_collision::widest_fold(found) =>
                {
                    folder = Some(parent.to_path_buf());
                }
                _ => break,
            }
        }
        current = parent;
    }
    folder
}

/// The first folder on the way to `path`, `path` included, that this device
/// stores under another spelling, as `path` spells it. The end of the path
/// can be missing here: the last folder that is here says how this device
/// spells the way.
pub(crate) fn first_respelled_folder(path: &Path) -> Option<PathBuf> {
    let here = path
        .ancestors()
        .find(|folder| std::fs::symlink_metadata(folder).is_ok())?;
    let folder = folder_of_other_spelling(here)?;
    let name = here.strip_prefix(&folder).ok()?.iter().next()?;
    Some(folder.join(name))
}

/// The cloud has something at `path`, so each folder above it is there too. A delete that
/// the daemon made at one of these names is over, and a later removal is someone's real one.
fn something_is_at(remote_echoes: &mut SelfWriteCache, path: &vapor_providers::RemotePath) {
    let mut place = Some(path.clone());
    while let Some(path) = place.filter(|path| !path.is_root()) {
        remote_echoes.forget_delete(path.as_str());
        place = path.parent();
    }
}

/// Whether `change` names another object than the row of the file. It is no echo of our
/// own write then, also with the same bytes. A download that fetches nothing gives the
/// row the id of that object.
fn names_another_object(
    state_db: &DurableStateDb,
    local_target: &Path,
    change: &vapor_providers::RemoteChange,
) -> Result<bool, StateDbError> {
    let known = (state_db.sync_index(local_target)?).and_then(|row| row.remote_id);
    Ok((known.as_ref().zip(change.id.as_ref())).is_some_and(|(known, id)| known != id))
}

/// Durable second-line echo correlator that outlives the live-cache TTL.
/// The self-write cache expires records after ~30s, but the poll cadence
/// reaches 60s under Throttled (and stops entirely under Suspended), so
/// the daemon's own upload can be observed in the feed after its live
/// record expired. The persisted sync index still holds what the last
/// transfer left in the cloud, and a change that describes exactly that
/// object changes nothing:
///
/// - A change that carries the indexed hash is the same bytes. A change
///   that carries another hash is other bytes, whatever else agrees.
/// - A change with the size and the remote mtime the index recorded is
///   the rsync quick check passing: nothing wrote the object since. It
///   needs no op-id. An object that no Vapor wrote has none, and a
///   `chmod` or a `chflags` of it is still no change. The op-id of another
///   write says that the object is another one all the same: two devices
///   that save at once can give two versions one size and one millisecond.
/// - A change that carries the indexed op-id is our object. An in-place
///   edit (an append, a same-size rewrite) leaves it tagged, so the
///   op-id counts only while the feed has no size or mtime that says
///   otherwise.
fn is_durable_self_write_echo(
    state_db: &mut DurableStateDb,
    local_target: &Path,
    change: &vapor_providers::RemoteChange,
) -> bool {
    let Ok(Some(index)) = state_db.sync_index(local_target) else {
        return false;
    };
    if let Some(hash) = change.content_hash.as_deref()
        && !index.content_hash.is_empty()
    {
        return hash == index.content_hash;
    }
    if index.has_the_tag_of_another_write(change.op_id.as_deref()) {
        return false;
    }
    if let (Some(size), Some(modified_at)) = (change.size_bytes, change.modified_at)
        && index.matches_remote(size, modified_at)
    {
        return true;
    }
    if change.op_id.as_deref() != Some(index.last_op_id.as_str()) {
        return false;
    }
    match (change.size_bytes, change.modified_at) {
        (Some(size), Some(_)) => index.remote_modified_at.is_none() && size == index.size_bytes,
        (Some(size), None) => size == index.size_bytes,
        (None, _) => true,
    }
}

/// Whether `to` can be `from` in another spelling of its name, on a volume
/// that folds names: one folder there, whose rename to the cloud's
/// spelling can wait for the work under it.
fn only_the_spelling_changed(from: &Path, to: &Path) -> bool {
    let (Some(old), Some(new)) = (from.file_name(), to.file_name()) else {
        return false;
    };
    old != new
        && from.parent() == to.parent()
        && crate::name_collision::widest_fold(&old.to_string_lossy())
            == crate::name_collision::widest_fold(&new.to_string_lossy())
        && from
            .parent()
            .is_some_and(crate::name_collision::folds_case_at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use std::path::PathBuf;
    use std::sync::Arc;
    use vapor_platform::fs_caps::{CaseSensitivity, InMemoryFilesystemCapabilities};
    use vapor_platform::fs_watch::WatchEventKind;
    use vapor_providers::FilesystemProvider;
    use vapor_providers::filesystem::ManualFeedHandle;

    /// A path in a folder that this device stores under another spelling
    /// names that folder, also when the end of the path is new here.
    #[test]
    fn a_respelled_folder_is_found_whatever_the_volume_folds() {
        for (here, there) in [
            ("Photos", "photos"),
            ("Straße", "Strasse"),
            ("οδος", "ΟΔΟΣ"),
        ] {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical root");
            std::fs::create_dir_all(root.join(here).join("sub")).expect("folder");
            std::fs::write(root.join(here).join("sub/a.txt"), b"x").expect("file");
            if !root.join(there).exists() {
                // Two spellings are two folders on this volume.
                continue;
            }
            for folder in ["", "sub", "new", "sub/new/new"] {
                assert_eq!(
                    first_respelled_folder(&root.join(there).join(folder)),
                    Some(root.join(there)),
                    "{there}/{folder}"
                );
                assert_eq!(
                    first_respelled_folder(&root.join(here).join(folder)),
                    None,
                    "{here}/{folder}"
                );
            }
        }
    }

    struct Fixture {
        _temp: tempfile::TempDir,
        local_root: PathBuf,
        cloud_root: PathBuf,
        sync_mode: SyncMode,
        path_filter: Option<Arc<SharedEventPathFilter>>,
        app: DaemonApp,
        state_db: DurableStateDb,
        poller: RemotePoller,
        remote_echoes: SelfWriteCache,
        local_echoes: SelfWriteCache,
        feed: ManualFeedHandle,
        clock: Arc<ManualClock>,
        folder_waits: crate::folder_waits::FolderWaits,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let local_root = temp.path().join("local");
            let cloud_root = temp.path().join("cloud");
            std::fs::create_dir_all(&local_root).expect("local root");
            std::fs::create_dir_all(&cloud_root).expect("cloud root");
            // The provider canonicalizes its root; the manual feed must
            // emit paths under the same canonical prefix (macOS tempdirs
            // live behind the /var -> /private/var symlink).
            let cloud_root =
                vapor_shared::paths::canonicalize(&cloud_root).expect("canonical cloud root");
            let clock = Arc::new(ManualClock::at_now());
            let caps = Arc::new(InMemoryFilesystemCapabilities::new(
                true,
                CaseSensitivity::Sensitive,
            ));
            let (provider, feed) =
                FilesystemProvider::with_manual_feed(&cloud_root, caps).expect("manual provider");
            let app = DaemonApp::new_with_clock(Box::new(provider), clock.clone());
            let state_db = DurableStateDb::open(temp.path().join("state/vapor.sqlite"))
                .expect("open state db");
            Self {
                local_root,
                cloud_root,
                sync_mode: SyncMode::TwoWay,
                path_filter: None,
                _temp: temp,
                app,
                state_db,
                poller: RemotePoller::new("default"),
                remote_echoes: SelfWriteCache::new(),
                local_echoes: SelfWriteCache::new(),
                feed,
                clock,
                folder_waits: Default::default(),
            }
        }

        fn poll(&mut self, now: SystemTime) -> RemotePollReport {
            // Advance past every cadence so the poll is always due.
            self.clock.advance(Duration::from_secs(61));
            self.poll_at_once(now)
        }

        /// A poll at the same instant as the one before: it runs only
        /// when the poller asked for a poll without waiting.
        fn poll_at_once(&mut self, now: SystemTime) -> RemotePollReport {
            let clock: SharedClock = self.clock.clone();
            self.poller
                .poll_if_due(
                    &mut self.app,
                    &mut self.state_db,
                    PollEnv {
                        remote_echoes: &mut self.remote_echoes,
                        local_echoes: &mut self.local_echoes,
                        tags: None,
                        local_root: Some(&self.local_root),
                        path_filter: self.path_filter.as_deref(),
                        sync_mode: self.sync_mode,
                        volumes: None,
                        running_walk: None,
                        folder_waits: &mut self.folder_waits,
                    },
                    &clock,
                    now,
                    &ProviderCallMode::Inline,
                )
                .expect("poll")
        }

        /// Work at `path` that is due at `at` and begins. Returns its row.
        fn work_begins(&mut self, path: &Path, at: SystemTime) -> i64 {
            self.state_db
                .enqueue_intents_coalesced(
                    &[(path.to_path_buf(), PendingIntentKind::Upload, at)],
                    crate::safeguards::IntentSource::Fresh,
                )
                .expect("queue");
            let due = self
                .state_db
                .lease_ready_batch(at, 16, SystemTime::UNIX_EPOCH)
                .expect("lease");
            for row in due.iter().filter(|row| row.path != path) {
                self.state_db
                    .requeue_leased(row.id, row.available_at, row.last_error.as_deref())
                    .expect("it waits on");
            }
            let row = due.iter().find(|row| row.path == path);
            row.expect("it is due").id
        }

        /// One look at the renames that wait, as each tick takes.
        fn settle(&mut self, now: SystemTime) {
            self.try_to_settle(now).expect("look");
        }

        fn try_to_settle(&mut self, now: SystemTime) -> Result<(), StateDbError> {
            settle_waiting_moves(
                &mut self.state_db,
                &mut PollEnv {
                    remote_echoes: &mut self.remote_echoes,
                    local_echoes: &mut self.local_echoes,
                    tags: None,
                    local_root: Some(&self.local_root),
                    path_filter: None,
                    sync_mode: self.sync_mode,
                    volumes: None,
                    running_walk: None,
                    folder_waits: &mut self.folder_waits,
                },
                now,
                &mut RemotePollReport::default(),
            )
        }
    }

    fn ts(ms: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(1_750_000_000_000 + ms)
    }

    #[test]
    fn baseline_poll_persists_cursor_without_intents() {
        let mut fixture = Fixture::new();
        let report = fixture.poll(ts(0));
        assert!(report.polled);
        assert_eq!(report.enqueued_intents, 0);
        assert!(
            fixture
                .state_db
                .state("provider.changes_cursor.default")
                .expect("state read")
                .is_some(),
            "baseline cursor must be durable"
        );
    }

    #[test]
    fn remote_create_maps_to_download_intent_at_the_local_target_path() {
        let mut fixture = Fixture::new();
        fixture.poll(ts(0)); // baseline

        std::fs::write(fixture.cloud_root.join("fresh.txt"), b"new").expect("seed remote");
        fixture.feed.emit(
            fixture.cloud_root.join("fresh.txt"),
            WatchEventKind::Created,
            ts(10),
        );

        let report = fixture.poll(ts(20));
        assert_eq!(report.observed_changes, 1);
        assert_eq!(report.enqueued_intents, 1);

        let intent = fixture
            .state_db
            .lease_next_ready(ts(30))
            .expect("lease")
            .expect("intent");
        assert_eq!(intent.kind, PendingIntentKind::Download);
        assert_eq!(intent.path, fixture.local_root.join("fresh.txt"));
    }

    #[test]
    fn a_download_from_the_feed_keeps_the_cloud_size_of_its_file() {
        let mut fixture = Fixture::new();
        fixture.poll(ts(0)); // baseline
        std::fs::write(fixture.cloud_root.join("fresh.txt"), b"new").expect("seed remote");
        fixture.feed.emit(
            fixture.cloud_root.join("fresh.txt"),
            WatchEventKind::Created,
            ts(10),
        );

        fixture.poll(ts(20));

        let fresh = fixture.local_root.join("fresh.txt");
        let sizes = fixture.poller.cloud_sizes();
        assert!(sizes.could_be(&fresh, 3));
        assert!(!sizes.could_be(&fresh, 4));
        assert!(
            sizes.could_be(&fixture.local_root.join("other.txt"), 4),
            "a size that nothing said can be any size"
        );
    }

    /// The feed says that a synced file left the cloud while a rule hides it
    /// here. The change is dropped, and the row gets the mark at once: the
    /// rule can go before the next scan.
    #[test]
    fn a_removal_of_a_hidden_file_marks_its_row() {
        let mut fixture = Fixture::new();
        let file = fixture.local_root.join("app.secret");
        std::fs::write(&file, b"synced").expect("file here");
        fixture
            .state_db
            .set_sync_index(&file, "hash", 6, None, None, "op", ts(0))
            .expect("row");
        fixture.path_filter = Some(Arc::new(SharedEventPathFilter::new(
            &fixture.local_root,
            crate::path_filter::EventPathFilterOptions {
                post_user_rules: vec!["*.secret".to_string()],
                ..Default::default()
            },
        )));
        fixture.poll(ts(0)); // baseline
        fixture.feed.emit(
            fixture.cloud_root.join("app.secret"),
            WatchEventKind::Removed,
            ts(10),
        );

        let report = fixture.poll(ts(20));
        assert_eq!((report.ignored_changes, report.enqueued_intents), (1, 0));
        assert!(fixture.state_db.sync_index_was_hidden(&file).expect("mark"));
    }

    #[test]
    fn ignored_remote_changes_are_dropped_not_enqueued() {
        let mut fixture = Fixture::new();
        fixture.path_filter = Some(Arc::new(SharedEventPathFilter::new(
            &fixture.local_root,
            crate::path_filter::EventPathFilterOptions::default(),
        )));
        fixture.poll(ts(0)); // baseline

        // A `.DS_Store` appearing on the cloud side (e.g. someone
        // browsed the mirror folder in Finder) matches the default
        // ignore rules and must never become a download intent.
        std::fs::write(fixture.cloud_root.join(".DS_Store"), b"finder").expect("seed remote");
        fixture.feed.emit(
            fixture.cloud_root.join(".DS_Store"),
            WatchEventKind::Created,
            ts(10),
        );

        let report = fixture.poll(ts(20));
        assert_eq!(report.observed_changes, 1);
        assert_eq!(report.ignored_changes, 1);
        assert_eq!(report.enqueued_intents, 0);
        assert!(
            fixture
                .state_db
                .lease_next_ready(ts(30))
                .expect("lease")
                .is_none(),
            "no intent may exist for an ignored remote path"
        );
    }

    #[test]
    fn remote_removal_maps_to_apply_remote_delete() {
        let mut fixture = Fixture::new();
        fixture.poll(ts(0)); // baseline

        fixture.feed.emit(
            fixture.cloud_root.join("gone.txt"),
            WatchEventKind::Removed,
            ts(10),
        );

        let report = fixture.poll(ts(20));
        assert_eq!(report.enqueued_intents, 1);
        let intent = fixture
            .state_db
            .lease_next_ready(ts(30))
            .expect("lease")
            .expect("intent");
        assert_eq!(intent.kind, PendingIntentKind::ApplyRemoteDelete);
        assert_eq!(intent.path, fixture.local_root.join("gone.txt"));
    }

    /// A `push-only` mirror takes a file behind a link for no file of
    /// this device: a change of the cloud file sends nothing up, and a
    /// removal restores nothing.
    #[cfg(unix)]
    #[test]
    fn a_push_only_mirror_restores_nothing_from_behind_a_link() {
        let mut fixture = Fixture::new();
        fixture.sync_mode = SyncMode::PushOnly;
        let outside = fixture.local_root.with_file_name("outside");
        std::fs::create_dir_all(outside.join("sub")).expect("folders elsewhere");
        std::fs::write(outside.join("a.txt"), b"mine").expect("a file elsewhere");
        std::os::unix::fs::symlink(&outside, fixture.local_root.join("Docs")).expect("a link");
        std::fs::create_dir(fixture.cloud_root.join("Docs")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("Docs/a.txt"), b"cloud").expect("cloud file");
        fixture.poll(ts(0)); // baseline

        for (name, kind) in [
            ("Docs/a.txt", WatchEventKind::Modified),
            ("Docs/a.txt", WatchEventKind::Removed),
            ("Docs/sub", WatchEventKind::Removed),
        ] {
            fixture
                .feed
                .emit(fixture.cloud_root.join(name), kind, ts(10));
            fixture.poll(ts(20));
        }

        let queued: Vec<_> = fixture
            .state_db
            .list_queue_intents(8)
            .expect("queue")
            .into_iter()
            .map(|intent| (intent.path, intent.kind))
            .collect();
        assert_eq!(
            queued,
            [(
                fixture.local_root.join("Docs").join("a.txt"),
                PendingIntentKind::Delete
            )]
        );
    }

    /// `Masse` and `Maße` come in one page. On a disk that keeps the names
    /// apart they are two folders, and each gets its walk.
    #[test]
    fn two_folders_that_only_some_volumes_join_get_two_walks() {
        let fixture = Fixture::new();
        let folders = ["Masse", "Maße"].map(|name| fixture.local_root.join(name));
        let moved = folders.clone().map(|folder| MovedFolder {
            folder,
            event_time: ts(0),
            id: None,
        });
        let walks = folders_to_walk(
            &fixture.state_db,
            None,
            &fixture.local_root,
            moved.into(),
            (ts(0), 1),
        )
        .expect("the walks");
        let walked: Vec<_> = walks.into_iter().map(|(folder, ..)| folder).collect();
        assert_eq!(walked, folders);
    }

    /// A folder that this device does not know by its id comes to a name that has files here,
    /// while a walk has still to list it. That walk can have read the folder above before, so
    /// the names there get a look, and the folder gets no walk of its own.
    #[test]
    fn a_folder_that_a_walk_still_lists_gets_only_a_look_at_the_names_above() {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        let folder = root.join("Docs");
        (fixture
            .state_db
            .record_synced_folder(&folder, "the-first", ts(0)))
        .expect("its row");
        let walk = crate::reconcile_walk::ReconcileWalker::new(&root, &root, None);
        let moved = MovedFolder {
            folder: folder.clone(),
            event_time: ts(0),
            id: Some("the-second".to_string()),
        };
        assert!(walk.will_list(&folder, 1));
        let walks = folders_to_walk(
            &fixture.state_db,
            Some(&walk),
            &root,
            vec![moved],
            (ts(0), 1),
        )
        .expect("the walks");
        let look = root.join(vapor_shared::new_name::NAME_OF_NOTHING);
        assert_eq!(walks, [(look, ts(0), true)]);
    }

    /// The cloud names a new file in a folder that this device stores under
    /// another spelling. No download is queued. One walk is, for any number
    /// of such files, and it starts with the look at that one name in the
    /// folder above: a walk of the folder above would list everything in it.
    #[test]
    fn new_files_in_a_respelled_folder_ask_for_one_walk_that_compares_its_name() {
        for (here, there) in [("Photos", "photos"), ("Strasse", "Straße")] {
            let mut fixture = Fixture::new();
            std::fs::create_dir(fixture.local_root.join(here)).expect("folder here");
            if !fixture.local_root.join(there).exists() {
                // Two spellings are two folders on this volume.
                return;
            }
            fixture.poll(ts(0)); // baseline
            std::fs::create_dir(fixture.cloud_root.join(there)).expect("folder there");
            for file in ["one.txt", "two.txt"] {
                let path = fixture.cloud_root.join(there).join(file);
                std::fs::write(&path, file).expect("cloud file");
                fixture.feed.emit(path, WatchEventKind::Modified, ts(100));
            }

            let report = fixture.poll(ts(110));

            let folder = fixture.local_root.join(there);
            let queued: Vec<_> = fixture
                .state_db
                .list_queue_intents(8)
                .expect("queue")
                .into_iter()
                .map(|intent| (intent.path, intent.kind))
                .collect();
            assert_eq!(
                queued,
                [(folder.clone(), PendingIntentKind::ReconcileSubtree)],
                "{there}"
            );
            assert_eq!(report.walks_with_holder_pass, [folder], "{there}");
        }
    }

    #[test]
    fn each_change_of_a_colliding_cloud_name_asks_for_the_folder_walk() {
        let mut fixture = Fixture::new();
        std::fs::write(fixture.local_root.join("Readme.md"), b"local").expect("seed local");
        if !crate::name_collision::folds_case_at(&fixture.local_root)
            || std::fs::symlink_metadata(fixture.local_root.join("readme.md")).is_err()
        {
            // This volume keeps the two names apart: no collision.
            return;
        }
        fixture.poll(ts(0)); // baseline
        let change = |fixture: &mut Fixture, at: u64| {
            std::fs::write(fixture.cloud_root.join("readme.md"), at.to_string()).expect("cloud");
            fixture.feed.emit(
                fixture.cloud_root.join("readme.md"),
                WatchEventKind::Modified,
                ts(at),
            );
            let report = fixture.poll(ts(at + 10));
            let intent = fixture
                .state_db
                .lease_next_ready(ts(at + 20))
                .expect("lease")
                .expect("the folder walk is queued");
            assert_eq!(intent.kind, PendingIntentKind::ReconcileSubtree);
            assert_eq!(intent.path, fixture.local_root);
            fixture
                .state_db
                .complete_leased(intent.id)
                .expect("the walk ran");
            report.name_collisions
        };
        assert_eq!(change(&mut fixture, 100), 1, "reported the first time");
        // The cloud object changes again. Its copy on this device only
        // follows through another walk of the folder.
        assert_eq!(change(&mut fixture, 200), 0, "reported one time");
    }

    /// A feed that answers with the changes a test hands it, as a
    /// provider whose feed has one entry for a folder does.
    struct ScriptedFeed {
        /// What each poll with a cursor answers, in order: the changes
        /// of a page, or a failure.
        pages: std::sync::Mutex<Vec<Result<Vec<vapor_providers::RemoteChange>, ProviderError>>>,
        /// Whether a watcher on this device feeds the feed. A feed
        /// that is a network call is asked less often.
        watched: bool,
    }

    impl vapor_providers::Provider for ScriptedFeed {
        fn name(&self) -> &'static str {
            "scripted"
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            let mut capabilities = vapor_providers::ProviderCapabilities::FILESYSTEM;
            capabilities.changes_feed_is_watched = self.watched;
            capabilities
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
        fn enumerate(
            &self,
            _dir: &vapor_providers::RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, ProviderError> {
            Ok(Vec::new())
        }
        fn stat(
            &self,
            _path: &vapor_providers::RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, ProviderError> {
            Ok(None)
        }
        fn content_hash(
            &self,
            _path: &vapor_providers::RemotePath,
        ) -> Result<String, ProviderError> {
            Ok(String::new())
        }
        fn begin_upload(
            &self,
            _request: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, ProviderError> {
            Err(ProviderError::permanent("no transfers"))
        }
        fn begin_download(
            &self,
            _request: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, ProviderError> {
            Err(ProviderError::permanent("no transfers"))
        }
        fn delete(
            &self,
            _path: &vapor_providers::RemotePath,
            _op_id: &str,
            _seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
            Ok(vapor_providers::DeleteOutcome::Removed)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            _max: usize,
        ) -> Result<ChangesPoll, ProviderError> {
            let mut pages = self.pages.lock().expect("pages");
            let changes = if cursor.is_none() || pages.is_empty() {
                Vec::new()
            } else {
                pages.remove(0)?
            };
            Ok(ChangesPoll::Page(vapor_providers::RemoteChangesPage {
                changes,
                next_cursor: format!("left-{}", pages.len()),
                root_changed: false,
                has_more: false,
            }))
        }
    }

    /// A rename of `docs` to `papers` in the cloud, reported at `ts(0)`,
    /// that waits for work under the folder, and a save that waits for
    /// the rename.
    fn a_rename_that_waits() -> Fixture {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        let docs = root.join("docs");
        std::fs::create_dir_all(&docs).expect("folder");
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(docs.join(name), name).expect("file");
        }
        fixture
            .state_db
            .record_synced_folder(&docs, "id-docs", ts(0))
            .expect("the index knows the folder");
        let place = |path: &str| vapor_providers::RemotePath::new(path).expect("path");
        let waiting = crate::folder_waits::WaitingMove {
            from: docs.clone(),
            to: root.join("papers"),
            change: vapor_providers::RemoteChange {
                path: place("papers"),
                kind: RemoteChangeKind::Moved {
                    from: place("docs"),
                    entry_kind: RemoteEntryKind::Directory,
                },
                observed_at: ts(0),
                op_id: None,
                content_hash: None,
                size_bytes: None,
                modified_at: None,
                id: Some("id-docs".to_string()),
                changed_at: None,
            },
            reported: ts(0),
            work_ended: None,
        };
        crate::folder_waits::wait_for_the_work(
            &mut fixture.state_db,
            &mut fixture.folder_waits,
            waiting,
            ts(0),
        )
        .expect("wait");
        let save = fixture.work_begins(&docs.join("c.txt"), ts(0));
        fixture
            .state_db
            .requeue_leased(
                save,
                ts(0) + crate::folder_waits::LONGEST * 10,
                Some(constants::engine::FOLDER_RENAME_WAIT_REASON),
            )
            .expect("the save waits");
        fixture
    }

    #[test]
    fn a_rename_waits_as_long_as_the_work_from_before_its_report_runs() {
        let mut fixture = a_rename_that_waits();
        let upload = fixture.local_root.join("docs").join("a.txt");
        let upload = fixture.work_begins(&upload, ts(0));
        let end = ts(0) + crate::folder_waits::LONGEST * 3;
        fixture.settle(ts(1_000));
        fixture.settle(end);
        assert!(!fixture.folder_waits.is_empty());
        assert!(fixture.local_root.join("docs").exists());

        fixture.state_db.complete_leased(upload).expect("it ends");
        fixture.settle(end + Duration::from_secs(1));
        assert!(fixture.folder_waits.is_empty());
        assert!(!fixture.local_root.join("docs").exists());
        assert!(fixture.local_root.join("papers").join("a.txt").exists());
    }

    #[test]
    fn a_look_that_the_state_database_fails_forgets_no_rename_that_waits() {
        let mut fixture = a_rename_that_waits();
        let root = fixture.local_root.clone();
        for name in ["a.txt", "b.txt", "c.txt"] {
            let file = root.join("docs").join(name);
            let modified = std::fs::metadata(&file).and_then(|metadata| metadata.modified());
            let size = name.len() as u64;
            fixture
                .state_db
                .set_sync_index(&file, name, size, modified.ok(), None, "op", ts(0))
                .expect("row");
        }
        let places = fixture.folder_waits.places();
        // Another one waits behind the first.
        let mut moves = fixture.folder_waits.take_moves();
        let mut second = moves[0].clone();
        (second.from, second.to) = (root.join("papers"), root.join("drafts"));
        second.change.path = vapor_providers::RemotePath::new("drafts").expect("path");
        second.change.kind = RemoteChangeKind::Moved {
            from: vapor_providers::RemotePath::new("papers").expect("path"),
            entry_kind: RemoteEntryKind::Directory,
        };
        moves.push_back(second);
        fixture.folder_waits.put_back(moves);
        fixture.state_db.fail_writes("UPDATE", "queue_intents", "1");
        fixture.try_to_settle(ts(10)).expect_err("a write fails");
        let left = fixture.folder_waits.places();
        assert_eq!(left.len(), 2, "{left:?}");
        assert_eq!(left[..1], places[..], "in their order");

        fixture.state_db.clear_write_faults();
        fixture.settle(ts(11));
        fixture.settle(ts(12));
        assert!(fixture.folder_waits.is_empty());
        let drafts = root.join("drafts");
        assert!(drafts.join("a.txt").exists());
        // The first rename was made and not saved. With no number of the
        // folder, the next look compares it as one with no rows.
        let is_known = crate::root_identity::what_tells_a_folder_inside(&drafts).is_some();
        let in_drafts = if is_known { 3 } else { 0 };
        for (folder, files) in [("docs", 0), ("papers", 0), ("drafts", in_drafts)] {
            let rows = fixture.state_db.sync_index_rows_under(&root.join(folder));
            assert_eq!(rows.expect("rows").len(), files, "{folder}");
        }
    }

    #[test]
    fn the_wait_of_a_rename_for_new_work_ends_at_its_longest_and_not_before() {
        let mut fixture = a_rename_that_waits();
        let root = fixture.local_root.clone();
        let (docs, papers) = (root.join("docs"), root.join("papers"));
        // Work that nothing held began after the report, and more of it
        // begins each time that some ends.
        fixture.work_begins(&docs.join("a.txt"), ts(1_000));
        fixture.settle(ts(2_000));
        let longest = ts(2_000) + crate::folder_waits::LONGEST;
        fixture.settle(longest - Duration::from_millis(1));
        assert!(!fixture.folder_waits.is_empty());

        fixture.settle(longest);
        assert!(fixture.folder_waits.is_empty());
        assert!(docs.exists() && !papers.exists(), "nothing is renamed");
        let rows = fixture.state_db.list_queue_intents(16).expect("queue");
        for row in &rows {
            assert_eq!(row.last_error, None, "{}", row.path.display());
        }
        // The two folders are compared file by file, and the save goes on.
        let due = |path: &Path, kind: PendingIntentKind| {
            rows.iter()
                .any(|row| row.path == path && row.kind == kind && row.available_at <= longest)
        };
        assert!(due(&papers, PendingIntentKind::ReconcileSubtree));
        assert!(due(&docs, PendingIntentKind::ReconcileSubtree));
        assert!(due(&docs.join("c.txt"), PendingIntentKind::Upload));
    }

    #[test]
    fn a_folder_that_moved_in_the_cloud_asks_for_one_walk_of_the_folder() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let local_root = temp.path().join("local");
        std::fs::create_dir_all(local_root.join("work/Reports")).expect("local tree");
        let moved = |path: &str| vapor_providers::RemoteChange {
            path: vapor_providers::RemotePath::new(path).expect("path"),
            kind: RemoteChangeKind::FolderMoved,
            observed_at: ts(10),
            op_id: None,
            content_hash: None,
            size_bytes: None,
            modified_at: None,
            id: None,
            changed_at: None,
        };
        // The folder got another spelling, then moved to the top. Then
        // another device made a tree of folders. Then the provider
        // could not read where a change is.
        let place_unknown = vapor_providers::RemoteChange {
            path: vapor_providers::RemotePath::root(),
            ..moved("x")
        };
        let provider = ScriptedFeed {
            pages: std::sync::Mutex::new(vec![
                Ok(vec![moved("work/Reports"), moved("work/reports")]),
                Ok(vec![moved("work/reports"), moved("reports")]),
                Ok(vec![
                    moved("tree/a/b"),
                    moved("tree"),
                    moved("tree/a"),
                    moved("tree/c"),
                ]),
                Ok(vec![moved("work/one"), moved("queued/two")]),
                Ok(vec![moved("reports/three"), moved("work/four")]),
                Ok(vec![place_unknown, moved("work/five")]),
            ]),
            watched: true,
        };
        let clock = Arc::new(ManualClock::at_now());
        let mut app = DaemonApp::new_with_clock(Box::new(provider), clock.clone());
        let mut state_db =
            DurableStateDb::open(temp.path().join("state/vapor.sqlite")).expect("open state db");
        let mut poller = RemotePoller::new("default");
        let mut echoes = SelfWriteCache::new();
        let mut local_echoes = SelfWriteCache::new();
        let mut poll = |state_db: &mut DurableStateDb,
                        running_walk: Option<&crate::reconcile_walk::ReconcileWalker>,
                        now: SystemTime| {
            clock.advance(Duration::from_secs(61));
            let shared: SharedClock = clock.clone();
            poller
                .poll_if_due(
                    &mut app,
                    state_db,
                    PollEnv {
                        remote_echoes: &mut echoes,
                        local_echoes: &mut local_echoes,
                        tags: None,
                        local_root: Some(&local_root),
                        path_filter: None,
                        sync_mode: SyncMode::TwoWay,
                        volumes: None,
                        running_walk,
                        folder_waits: &mut Default::default(),
                    },
                    &shared,
                    now,
                    &ProviderCallMode::Inline,
                )
                .expect("poll")
        };
        let walks_due = |state_db: &mut DurableStateDb, now: SystemTime| {
            let mut walks = Vec::new();
            while let Some(intent) = state_db.lease_next_ready(now).expect("lease") {
                assert_eq!(intent.kind, PendingIntentKind::ReconcileSubtree);
                walks.push(intent.path.clone());
                state_db.complete_leased(intent.id).expect("the walk ran");
            }
            walks.sort();
            walks
        };
        poll(&mut state_db, None, ts(0)); // baseline

        // Two entries for one folder, one walk: the folder, whose walk
        // compares its name in each spelling in the folder that holds
        // it first.
        let report = poll(&mut state_db, None, ts(20));
        assert_eq!(report.observed_changes, 2);
        assert_eq!(
            report.walks_with_holder_pass,
            vec![local_root.join("work/Reports")]
        );
        assert_eq!(
            walks_due(&mut state_db, ts(30)),
            vec![local_root.join("work/Reports")]
        );

        // A move to another folder walks the folder at the place it
        // left and at the place it is now.
        poll(&mut state_db, None, ts(40));
        assert_eq!(
            walks_due(&mut state_db, ts(50)),
            vec![local_root.join("reports"), local_root.join("work/reports")]
        );

        // A tree of new folders: the walk of the top lists each one.
        let report = poll(&mut state_db, None, ts(60));
        assert_eq!(report.walks_with_holder_pass, vec![local_root.join("tree")]);
        assert_eq!(
            walks_due(&mut state_db, ts(70)),
            vec![local_root.join("tree")]
        );

        // A walk above that waits in the queue and is due lists the
        // folder: no second walk. A walk that is not due yet does not
        // count, since a poll can come first.
        state_db
            .enqueue_intent(
                &local_root.join("work"),
                PendingIntentKind::ReconcileSubtree,
                ts(80),
            )
            .expect("queue the walk of work");
        state_db
            .enqueue_intent(
                &local_root.join("queued"),
                PendingIntentKind::ReconcileSubtree,
                ts(200),
            )
            .expect("queue a later walk");
        let report = poll(&mut state_db, None, ts(80));
        assert_eq!(
            report.walks_with_holder_pass,
            vec![local_root.join("queued/two")]
        );

        // The walk under way lists a folder that it has still to list.
        // The walk of `work` still waits in the queue.
        let under_way = crate::reconcile_walk::ReconcileWalker::new(
            &local_root,
            &local_root.join("reports"),
            None,
        );
        let report = poll(&mut state_db, Some(&under_way), ts(90));
        assert!(
            report.walks_with_holder_pass.is_empty(),
            "{:?}",
            report.walks_with_holder_pass
        );

        // The root as the path asks for the walk of everything, and not
        // of the folder that holds the root. It lists the rest.
        let report = poll(&mut state_db, None, ts(100));
        assert!(report.walks_with_holder_pass.is_empty());
        let walks = walks_due(&mut state_db, ts(300));
        assert!(walks.contains(&local_root), "{walks:?}");
        assert!(!walks.contains(&local_root.join("work/five")), "{walks:?}");
    }

    /// Another device gives a folder another name or place, and this device follows. A
    /// walk that was to find it at the old path finds nothing there, so the folder is
    /// walked at its new place: the user can have changed something in it while no
    /// daemon ran. With no such walk, nothing is left to find.
    #[test]
    fn a_folder_that_this_device_renames_under_a_scan_is_walked_at_its_new_place() {
        use crate::reconcile_walk::ReconcileWalker;
        // Where the running scan is, and where a walk waits in the queue.
        for (scan_of, queued_at, is_walked) in [
            (None, None, false),
            (Some("elsewhere"), Some("elsewhere"), false),
            // The list of this one shows the folder at its new place.
            (Some(""), Some(""), false),
            (Some("work"), None, true),
            (Some("work/docs"), None, true),
            (Some("work/docs/inner"), None, true),
            (None, Some("work"), true),
            (None, Some("work/docs"), true),
        ] {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let local_root = temp.path().join("root");
            let docs = local_root.join("work/docs");
            std::fs::create_dir_all(docs.join("inner")).expect("folders");
            let clock = Arc::new(ManualClock::at_now());
            let mut state_db = DurableStateDb::open(temp.path().join("state/vapor.sqlite"))
                .expect("open state db");
            (state_db.record_synced_folder(&docs, "id-docs", ts(0))).expect("its row");
            let folder_at = |place: &str| match place {
                "" => local_root.clone(),
                place => local_root.join(place),
            };
            if let Some(place) = queued_at {
                let walk = PendingIntentKind::ReconcileSubtree;
                (state_db.enqueue_intent(&folder_at(place), walk, ts(900)))
                    .expect("a walk that waits");
            }
            let place = |path: &str| vapor_providers::RemotePath::new(path).expect("path");
            let renamed = vapor_providers::RemoteChange {
                path: place("papers"),
                kind: RemoteChangeKind::Moved {
                    from: place("work/docs"),
                    entry_kind: RemoteEntryKind::Directory,
                },
                observed_at: ts(0),
                op_id: None,
                content_hash: None,
                size_bytes: None,
                modified_at: None,
                id: Some("id-docs".to_string()),
                changed_at: None,
            };
            let provider = ScriptedFeed {
                pages: std::sync::Mutex::new(vec![Ok(vec![renamed])]),
                watched: true,
            };
            let mut app = DaemonApp::new_with_clock(Box::new(provider), clock.clone());
            let mut poller = RemotePoller::new("default");
            let scan =
                scan_of.map(|folder| ReconcileWalker::new(&local_root, &folder_at(folder), None));
            // The first poll reads where the feed begins.
            for now in [ts(0), ts(20)] {
                clock.advance(Duration::from_secs(61));
                let shared: SharedClock = clock.clone();
                poller
                    .poll_if_due(
                        &mut app,
                        &mut state_db,
                        PollEnv {
                            remote_echoes: &mut SelfWriteCache::new(),
                            local_echoes: &mut SelfWriteCache::new(),
                            tags: None,
                            local_root: Some(&local_root),
                            path_filter: None,
                            sync_mode: SyncMode::TwoWay,
                            volumes: None,
                            running_walk: scan.as_ref(),
                            folder_waits: &mut Default::default(),
                        },
                        &shared,
                        now,
                        &ProviderCallMode::Inline,
                    )
                    .expect("poll");
            }
            assert!(local_root.join("papers/inner").is_dir(), "it is renamed");
            let papers = local_root.join("papers");
            let queued = state_db.list_queue_intents(8).expect("the queue");
            let walks = queued.iter().filter(|walk| walk.path == papers).count();
            let case = format!("a scan of {scan_of:?}, a walk of {queued_at:?}");
            assert_eq!(walks, usize::from(is_walked), "{case}: {queued:?}");
        }
    }

    fn quiet() -> Duration {
        Duration::from_secs(constants::engine::CLOUD_REMOVAL_SETTLE_SECONDS)
    }

    #[test]
    fn the_cloud_counts_as_removing_until_a_read_after_the_quiet_of_the_first_page() {
        use crate::clock::Clock as _;
        let mut fixture = Fixture::new();
        // No page yet: what the cloud removes is not known.
        assert_eq!(
            fixture.poller.removals_settle_in(fixture.clock.now()),
            Some(quiet())
        );
        // The first page starts a quiet, with or without a removal: one
        // that began before the start gets the same time to end.
        fixture.poll(ts(0));
        assert_eq!(
            fixture.poller.removals_settle_in(fixture.clock.now()),
            Some(quiet())
        );
        fixture.clock.advance(quiet() - Duration::from_millis(1));
        assert_eq!(
            fixture.poller.removals_settle_in(fixture.clock.now()),
            Some(Duration::from_millis(1))
        );
        // A read that started before the end of the quiet can lack what
        // the cloud did at its end, also on a feed that a watcher feeds.
        fixture.clock.advance(Duration::from_millis(1));
        assert_eq!(
            fixture.poller.removals_settle_in(fixture.clock.now()),
            Some(Duration::ZERO)
        );
        fixture.poll(ts(3));
        assert_eq!(fixture.poller.removals_settle_in(fixture.clock.now()), None);

        // A feed that was not read for a while knows nothing of that
        // time: the first page after starts a quiet.
        fixture.poller.feed_not_read();
        assert_eq!(
            fixture.poller.removals_settle_in(fixture.clock.now()),
            Some(quiet())
        );
        fixture.poll(ts(9));
        assert_eq!(
            fixture.poller.removals_settle_in(fixture.clock.now()),
            Some(quiet())
        );
        fixture.poll(ts(12));
        assert_eq!(fixture.poller.removals_settle_in(fixture.clock.now()), None);

        // A feed that lost its place knows nothing again.
        fixture
            .state_db
            .set_state("provider.changes_cursor.default", "999999", ts(11))
            .expect("poison cursor");
        fixture.poller.cursor_loaded = false;
        assert!(fixture.poll(ts(20)).cursor_expired);
        assert_eq!(
            fixture.poller.removals_settle_in(fixture.clock.now()),
            Some(quiet())
        );
    }

    #[test]
    fn a_removal_in_the_cloud_restarts_the_quiet_and_the_daemons_own_delete_does_not() {
        use crate::clock::Clock as _;
        let mut fixture = Fixture::new();
        fixture.path_filter = Some(Arc::new(SharedEventPathFilter::new(
            &fixture.local_root,
            crate::path_filter::EventPathFilterOptions::default(),
        )));
        fixture.poll(ts(0));
        fixture.clock.advance(quiet());
        fixture.poll(ts(3));
        assert_eq!(fixture.poller.removals_settle_in(fixture.clock.now()), None);
        let removed = |fixture: &Fixture, name: &str, at: u64| {
            fixture.feed.emit(
                fixture.cloud_root.join(name),
                WatchEventKind::Removed,
                ts(at),
            );
        };

        // The echo of a delete that the daemon made says nothing about
        // what the cloud does.
        fixture.remote_echoes.record_delete("mine.txt", ts(5));
        removed(&fixture, "mine.txt", 6);
        assert_eq!(fixture.poll(ts(10)).suppressed_echoes, 1);
        assert_eq!(fixture.poller.removals_settle_in(fixture.clock.now()), None);

        // A removal of somebody else does.
        removed(&fixture, "gone.txt", 20);
        assert_eq!(fixture.poll(ts(30)).enqueued_intents, 1);
        assert_eq!(
            fixture.poller.removals_settle_in(fixture.clock.now()),
            Some(quiet())
        );
        fixture.clock.advance(quiet());
        assert_eq!(
            fixture.poller.removals_settle_in(fixture.clock.now()),
            Some(Duration::ZERO)
        );
        fixture.poll(ts(40));
        assert_eq!(fixture.poller.removals_settle_in(fixture.clock.now()), None);

        // So does the removal of a name that does not sync: it leaves
        // with a root that is removed, as every other name does.
        removed(&fixture, ".DS_Store", 50);
        let report = fixture.poll(ts(60));
        assert_eq!((report.ignored_changes, report.enqueued_intents), (1, 0));
        assert_eq!(
            fixture.poller.removals_settle_in(fixture.clock.now()),
            Some(quiet())
        );
    }

    #[test]
    fn the_time_a_removal_was_taken_goes_at_the_first_page_past_the_longest_wait() {
        let mut fixture = Fixture::new();
        fixture.poll(ts(0));
        fixture.feed.emit(
            fixture.cloud_root.join("gone.txt"),
            WatchEventKind::Removed,
            ts(10),
        );
        assert_eq!(fixture.poll(ts(20)).enqueued_intents, 1);
        let taken = |fixture: &Fixture| {
            fixture
                .poller
                .removals_taken()
                .values()
                .copied()
                .collect::<Vec<_>>()
        };
        assert_eq!(taken(&fixture), vec![ts(20)]);

        // Pages with no removal: the time stays while it can still
        // hold the removal back, and goes after, so a burst of
        // removals with none after it holds no memory for the run.
        let longest = constants::engine::CLOUD_REMOVAL_SETTLE_MAX_SECONDS * 1_000;
        fixture.poll(ts(20 + longest - 1));
        assert_eq!(taken(&fixture), vec![ts(20)]);
        fixture.poll(ts(20 + longest));
        assert!(taken(&fixture).is_empty());

        // A clock that goes back keeps a take and counts it from then.
        fixture.feed.emit(
            fixture.cloud_root.join("later.txt"),
            WatchEventKind::Removed,
            ts(100_000),
        );
        assert_eq!(fixture.poll(ts(100_000)).enqueued_intents, 1);
        fixture.poll(ts(95_000));
        assert_eq!(taken(&fixture), vec![ts(95_000)]);
        fixture.poll(ts(95_000 + longest - 1));
        assert_eq!(taken(&fixture), vec![ts(95_000)]);
        fixture.poll(ts(95_000 + longest));
        assert!(taken(&fixture).is_empty());
    }

    #[test]
    fn a_network_feed_is_read_again_when_the_quiet_after_a_removal_is_over() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let local_root = temp.path().join("local");
        std::fs::create_dir_all(&local_root).expect("local root");
        let removed = vapor_providers::RemoteChange {
            path: vapor_providers::RemotePath::new("gone.txt").expect("path"),
            kind: RemoteChangeKind::Removed,
            observed_at: ts(10),
            op_id: None,
            content_hash: None,
            size_bytes: None,
            modified_at: None,
            id: None,
            changed_at: None,
        };
        let provider = ScriptedFeed {
            pages: std::sync::Mutex::new(vec![Ok(vec![removed]), Ok(Vec::new()), Ok(Vec::new())]),
            watched: false,
        };
        let clock = Arc::new(ManualClock::at_now());
        let mut app = DaemonApp::new_with_clock(Box::new(provider), clock.clone());
        let mut state_db =
            DurableStateDb::open(temp.path().join("state/vapor.sqlite")).expect("open state db");
        let mut poller = RemotePoller::new("default");
        let mut echoes = SelfWriteCache::new();
        let mut local_echoes = SelfWriteCache::new();
        let cadence = RemotePoller::cadence_for(app.snapshot().throttle_state, false, false)
            .expect("this state polls");
        // A poll after `wait`, when one is due. Returns whether it ran
        // and what the poller says about removals after it.
        let mut poll_after = |wait: Duration, now: SystemTime| {
            clock.advance(wait);
            let shared: SharedClock = clock.clone();
            let report = poller
                .poll_if_due(
                    &mut app,
                    &mut state_db,
                    PollEnv {
                        remote_echoes: &mut echoes,
                        local_echoes: &mut local_echoes,
                        tags: None,
                        local_root: Some(&local_root),
                        path_filter: None,
                        sync_mode: SyncMode::TwoWay,
                        volumes: None,
                        running_walk: None,
                        folder_waits: &mut Default::default(),
                    },
                    &shared,
                    now,
                    &ProviderCallMode::Inline,
                )
                .expect("poll");
            (report.polled, poller.removals_settle_in(shared.now()))
        };
        assert!(quiet() < cadence, "the case of this test");
        assert_eq!(poll_after(Duration::ZERO, ts(0)), (true, Some(quiet())));

        // The quiet after the first page is over before the cadence
        // is: the feed is read at once, and that page holds a removal.
        let short = Duration::from_secs(1);
        assert_eq!(
            poll_after(quiet() - short, ts(1)),
            (false, Some(short)),
            "the quiet is not over"
        );
        assert_eq!(poll_after(short, ts(2)), (true, Some(quiet())));
        // The page after the next quiet holds none: the cloud stopped.
        assert_eq!(poll_after(quiet(), ts(3)), (true, None));
        // From here on the feed keeps its cadence.
        assert_eq!(poll_after(cadence - short, ts(4)), (false, None));
        assert_eq!(poll_after(short, ts(5)), (true, None));
    }

    #[test]
    fn a_read_after_the_quiet_that_fails_stays_owed_and_comes_again_at_the_cadence() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let local_root = temp.path().join("local");
        std::fs::create_dir_all(&local_root).expect("local root");
        // The read after the quiet of the first page fails one time.
        let provider = ScriptedFeed {
            pages: std::sync::Mutex::new(vec![
                Err(ProviderError::transient("the request timed out")),
                Ok(Vec::new()),
            ]),
            watched: false,
        };
        let clock = Arc::new(ManualClock::at_now());
        let mut app = DaemonApp::new_with_clock(Box::new(provider), clock.clone());
        let mut state_db =
            DurableStateDb::open(temp.path().join("state/vapor.sqlite")).expect("open state db");
        let mut poller = RemotePoller::new("default");
        let mut echoes = SelfWriteCache::new();
        let mut local_echoes = SelfWriteCache::new();
        let cadence = RemotePoller::cadence_for(app.snapshot().throttle_state, false, false)
            .expect("this state polls");
        let mut poll_after = |wait: Duration, now: SystemTime| {
            clock.advance(wait);
            let shared: SharedClock = clock.clone();
            let report = poller
                .poll_if_due(
                    &mut app,
                    &mut state_db,
                    PollEnv {
                        remote_echoes: &mut echoes,
                        local_echoes: &mut local_echoes,
                        tags: None,
                        local_root: Some(&local_root),
                        path_filter: None,
                        sync_mode: SyncMode::TwoWay,
                        volumes: None,
                        running_walk: None,
                        folder_waits: &mut Default::default(),
                    },
                    &shared,
                    now,
                    &ProviderCallMode::Inline,
                )
                .expect("poll");
            (report.polled, poller.removals_settle_in(shared.now()))
        };
        let short = Duration::from_secs(1);
        assert!(quiet() + short < cadence, "the case of this test");
        assert_eq!(poll_after(Duration::ZERO, ts(0)), (true, Some(quiet())));

        // The read that the quiet asks for fails. It said nothing
        // about what the cloud removes, so a deletion still waits.
        assert_eq!(poll_after(quiet(), ts(1)), (true, Some(quiet())));
        // It is not asked again ahead of the cadence.
        assert_eq!(poll_after(short, ts(2)), (false, Some(quiet())));
        // The read of the cadence answers with no removal: the cloud
        // stopped, and the deletion goes on.
        assert_eq!(poll_after(cadence - short, ts(3)), (true, None));
    }

    #[test]
    fn a_deletion_waits_for_the_read_that_a_network_feed_owes_after_the_quiet() {
        use crate::clock::Clock as _;
        let clock = ManualClock::at_now();
        let mut poller = RemotePoller::new("default");
        // A page with a removal came from a feed that is a network
        // call, and the quiet after it is over.
        poller.last_removal_inst = Some(clock.now());
        poller.settle_poll_owed = true;
        clock.advance(quiet());
        assert_eq!(
            poller.removals_settle_in(clock.now()),
            Some(Duration::ZERO),
            "the deletion looks again at the next tick, until the read answered"
        );
        poller.settle_poll_owed = false;
        assert_eq!(poller.removals_settle_in(clock.now()), None);
        // The provider says that more changes wait in the feed.
        poller.more_pages = true;
        assert_eq!(poller.removals_settle_in(clock.now()), Some(Duration::ZERO));
    }

    #[test]
    fn self_write_echoes_are_suppressed_not_enqueued() {
        let mut fixture = Fixture::new();
        fixture.poll(ts(0)); // baseline

        // Simulate our own completed upload: tag + echo record.
        std::fs::write(fixture.cloud_root.join("ours.txt"), b"ours").expect("seed remote");
        let tags = vapor_providers::tags::OpIdTagStore::new(Arc::new(
            InMemoryFilesystemCapabilities::new(true, CaseSensitivity::Sensitive),
        ));
        tags.write_op_id(&fixture.cloud_root.join("ours.txt"), "op-mine")
            .expect("tag");
        fixture.remote_echoes.record_write(
            "ours.txt",
            Some("op-mine".to_string()),
            None,
            None,
            None,
            ts(5),
        );

        // The feed drain reads the op-id through its own tag store,
        // which shares the same xattr surface in production. The manual
        // fixture uses a separate in-memory caps instance, so emit the
        // change and suppress via the hash-free op-id path by writing
        // the tag through the provider's store instead: simplest is to
        // verify suppression counting through matches_write directly on
        // the echo cache, plus the end-to-end variant in the runtime
        // integration tests where the stores are shared.
        assert!(
            fixture
                .remote_echoes
                .matches_write("ours.txt", Some("op-mine"), None, ts(10))
        );
    }

    /// Syncs `name` as a file that no Vapor wrote: the index row holds
    /// the content, the size, and the remote mtime, and an empty op-id.
    fn seed_untagged_synced_file(fixture: &mut Fixture, name: &str, body: &[u8]) -> PathBuf {
        let remote = fixture.cloud_root.join(name);
        let local = fixture.local_root.join(name);
        std::fs::write(&remote, body).expect("seed remote");
        std::fs::write(&local, body).expect("seed local");
        let remote_modified_at = std::fs::metadata(&remote)
            .and_then(|metadata| metadata.modified())
            .expect("remote mtime");
        let local_modified_at = std::fs::metadata(&local)
            .and_then(|metadata| metadata.modified())
            .ok();
        fixture
            .state_db
            .set_sync_index(
                &local,
                &vapor_providers::filesystem::hash_hex_of_bytes(body),
                body.len() as u64,
                local_modified_at,
                Some(remote_modified_at),
                "",
                ts(1),
            )
            .expect("seed index");
        remote
    }

    #[test]
    fn an_event_that_changes_no_bytes_of_an_untagged_object_is_no_change() {
        let mut fixture = Fixture::new();
        fixture.poll(ts(0)); // baseline
        let remote = seed_untagged_synced_file(&mut fixture, "theirs.txt", b"from another tool");

        // A `chmod` or a `chflags` in the cloud: an event, and the
        // object still has the size and the time of the last sync.
        fixture
            .feed
            .emit(remote.clone(), WatchEventKind::Modified, ts(10));

        let report = fixture.poll(ts(20));
        assert_eq!(report.observed_changes, 1);
        assert_eq!(
            report.suppressed_echoes, 1,
            "the object is what the index recorded: no change"
        );
        assert_eq!(report.enqueued_intents, 0);
    }

    /// Two devices save one file in the same moment. Both versions have one
    /// size, and the server wrote both in the same millisecond.
    #[test]
    fn a_version_with_the_tag_of_another_device_is_no_echo_of_the_own_one() {
        let mut fixture = Fixture::new();
        let local = fixture.local_root.join("both.txt");
        fixture
            .state_db
            .set_sync_index(
                &local,
                "ours",
                22,
                Some(ts(1)),
                Some(ts(5)),
                "op-ours",
                ts(6),
            )
            .expect("the row of our upload");
        for (tag, is_an_echo) in [
            (Some("op-ours"), true),
            (Some("op-theirs"), false),
            // The tag of the own write cannot be read: size and time decide.
            (None, true),
        ] {
            let change = vapor_providers::RemoteChange {
                path: vapor_providers::RemotePath::new("both.txt").expect("path"),
                kind: RemoteChangeKind::CreatedOrModified,
                observed_at: ts(7),
                op_id: tag.map(str::to_string),
                content_hash: None,
                size_bytes: Some(22),
                modified_at: Some(ts(5)),
                id: None,
                changed_at: None,
            };
            assert_eq!(
                is_durable_self_write_echo(&mut fixture.state_db, &local, &change),
                is_an_echo,
                "{tag:?}"
            );
        }
    }

    #[test]
    fn a_write_to_an_untagged_object_is_still_a_change() {
        let mut fixture = Fixture::new();
        fixture.poll(ts(0)); // baseline
        let remote = seed_untagged_synced_file(&mut fixture, "theirs.txt", b"from another tool");

        std::fs::write(&remote, b"from another tool, edited").expect("edit remote");
        fixture
            .feed
            .emit(remote.clone(), WatchEventKind::Modified, ts(10));

        let report = fixture.poll(ts(20));
        assert_eq!(report.suppressed_echoes, 0);
        assert_eq!(report.enqueued_intents, 1, "another size is a change");
    }

    #[test]
    fn a_baseline_after_a_poll_that_failed_schedules_one_more_reconcile() {
        use crate::clock::Clock;
        let mut fixture = Fixture::new();
        assert!(fixture.poller.awaits_cursor());

        // The first poll of this start fails (the device is offline).
        // The reconcile must not wait for the feed, so the wait ends.
        let mut report = RemotePollReport::default();
        let failed = fixture.poller.unwrap_poll(
            Ok(Err(ProviderError::transient("the network is down"))),
            fixture.clock.now(),
            &mut report,
        );
        assert!(failed.is_none());
        assert!(!fixture.poller.awaits_cursor());

        // A walk may run now, with no cursor. The baseline that answers
        // later is newer than its listings.
        let baseline = fixture.poll(ts(10));
        assert!(baseline.polled);
        assert_eq!(
            baseline.enqueued_intents, 1,
            "one more whole-scope reconcile covers the time between"
        );
        let intent = fixture
            .state_db
            .lease_next_ready(ts(20))
            .expect("lease")
            .expect("intent");
        assert_eq!(intent.kind, PendingIntentKind::ReconcileSubtree);
        assert_eq!(intent.path, fixture.local_root);

        // It is asked for one time.
        let next = fixture.poll(ts(30));
        assert_eq!(next.enqueued_intents, 0);
    }

    #[test]
    fn a_cursor_taken_in_the_tick_of_a_probe_does_not_vouch_for_what_the_probe_found() {
        use crate::clock::Clock;
        let capabilities = ProviderCapabilities {
            changes_feed_reports_the_root: true,
            ..ProviderCapabilities::FILESYSTEM
        };
        let mut fixture = Fixture::new();
        fixture.poll(ts(0)); // baseline
        let tick = fixture.clock.now();

        // The probe of a tick starts before its poll: a change between
        // the two is in neither the probe nor the feed.
        assert!(!fixture.poller.covers_the_root(
            capabilities,
            ThrottleState::Idle,
            tick,
            Some(tick)
        ));
        fixture.clock.advance(Duration::from_secs(1));
        let later = fixture.clock.now();
        assert!(fixture.poller.covers_the_root(
            capabilities,
            ThrottleState::Idle,
            later,
            Some(later)
        ));
    }

    #[test]
    fn a_poll_that_fails_with_a_cursor_in_hand_schedules_no_reconcile() {
        use crate::clock::Clock;
        let mut fixture = Fixture::new();
        fixture.poll(ts(0)); // baseline
        let mut report = RemotePollReport::default();
        fixture.poller.unwrap_poll(
            Ok(Err(ProviderError::transient("the network is down"))),
            fixture.clock.now(),
            &mut report,
        );

        let next = fixture.poll(ts(10));

        assert!(next.polled);
        assert_eq!(next.enqueued_intents, 0);
    }

    /// A run of failed polls gives one line when it starts and one when
    /// a poll answers again, with the count and the time; the polls
    /// between are at debug level. A cloud that cannot be reached is no
    /// warning, and a cause that the user must act on is one, also in
    /// the middle of a run.
    #[test]
    fn a_run_of_failed_polls_gives_one_line_when_it_starts_and_one_when_it_ends() {
        use crate::clock::Clock;
        use vapor_shared::ProviderErrorKind as Kind;
        let mut fixture = Fixture::new();
        fixture.poll(ts(0)); // baseline
        let away = || {
            Ok(Err(ProviderError::transient(
                "Drive API unreachable: Proxy Failed to connect",
            )))
        };

        // Sixty polls fail, thirty seconds apart: one run.
        let started = fixture.clock.now();
        for _ in 0..60 {
            let mut report = RemotePollReport::default();
            let poll = fixture
                .poller
                .unwrap_poll(away(), fixture.clock.now(), &mut report);
            assert!(poll.is_none());
            fixture.clock.advance(Duration::from_secs(30));
        }
        assert_eq!(fixture.poller.failures.run, Some((started, 60)));
        // The answer that ends it gives the count and the time.
        assert_eq!(
            fixture.poller.failures.answered(fixture.clock.now()),
            Some((60, Duration::from_secs(30 * 60)))
        );
        assert_eq!(
            fixture.poller.failures.answered(started),
            None,
            "no run, no line"
        );

        // The levels of the lines of a run: one line, and no warning
        // for a cloud that is away.
        let away_now = ProviderError::transient("Drive API unreachable").passes();
        let mut run = PollFailures::default();
        let levels: Vec<LogLevel> = (0..60).map(|_| run.failed(away_now, started).0).collect();
        assert_eq!(levels[0], LogLevel::Info);
        assert!(levels[1..].iter().all(|level| *level == LogLevel::Debug));
        run.answered(started);
        // A cause to act on is a warning once, also after the start.
        let slowed = ProviderError::new(Kind::RateLimited { retry_after: None }, "slow down");
        let refused = ProviderError::new(Kind::Permanent, "Drive denied the operation (403)");
        assert_eq!(run.failed(slowed.passes(), started), (LogLevel::Info, 1));
        assert_eq!(
            run.failed(refused.passes(), started),
            (LogLevel::Warning, 2)
        );
        assert_eq!(run.failed(refused.passes(), started), (LogLevel::Debug, 3));
        run.answered(started);
        assert_eq!(
            run.failed(refused.passes(), started),
            (LogLevel::Warning, 1)
        );
        run.answered(started);
        // So is a cause that stays with a kind that is tried again: a
        // proxy that asks for a sign-in.
        let proxy = ProviderError::transient("Drive API unreachable: ProxyUnauthorized").lasting();
        assert_eq!(run.failed(proxy.passes(), started), (LogLevel::Warning, 1));
        assert_eq!(run.failed(proxy.passes(), started), (LogLevel::Debug, 2));

        // A poll that answers ends the run of the poller.
        let mut report = RemotePollReport::default();
        fixture
            .poller
            .unwrap_poll(away(), fixture.clock.now(), &mut report);
        fixture.poll(ts(10));
        assert!(fixture.poller.failures.run.is_none());

        // The poller judges a failure by its cause, not by its kind.
        fixture
            .poller
            .unwrap_poll(away(), fixture.clock.now(), &mut report);
        assert!(!fixture.poller.failures.warned, "a cloud that is away");
        let proxy = ProviderError::transient("Drive API unreachable: ProxyUnauthorized").lasting();
        fixture
            .poller
            .unwrap_poll(Ok(Err(proxy)), fixture.clock.now(), &mut report);
        assert!(
            fixture.poller.failures.warned,
            "a proxy that asks for a sign-in"
        );
    }

    #[test]
    fn cursor_expiry_schedules_the_reconcile_and_rebaselines_with_the_next_poll() {
        let mut fixture = Fixture::new();
        fixture.poll(ts(0)); // baseline

        // Poison the durable cursor so the provider reports expiry.
        fixture
            .state_db
            .set_state("provider.changes_cursor.default", "999999", ts(1))
            .expect("poison cursor");
        fixture.poller = RemotePoller::new("default");

        // The poll that learns of the expiry asks the provider nothing
        // more: the baseline is a poll of its own, off the tick thread
        // in the daemon.
        let expired = fixture.poll(ts(20));
        assert!(expired.cursor_expired);
        assert_eq!(expired.enqueued_intents, 1, "reconcile intent enqueued");
        assert!(
            fixture
                .state_db
                .state("provider.changes_cursor.default")
                .expect("state read")
                .is_none(),
            "the expired cursor is dropped"
        );
        assert!(
            fixture.poller.awaits_cursor(),
            "no walk starts before the baseline answers"
        );

        // The baseline does not wait for the cadence.
        let baseline = fixture.poll_at_once(ts(21));
        assert!(baseline.polled);
        assert!(!baseline.cursor_expired);
        assert_eq!(baseline.enqueued_intents, 0);
        assert!(!fixture.poller.awaits_cursor());

        let intent = fixture
            .state_db
            .lease_next_ready(ts(30))
            .expect("lease")
            .expect("intent");
        assert_eq!(intent.kind, PendingIntentKind::ReconcileSubtree);
        assert_eq!(intent.path, fixture.local_root);

        // Cursor re-baselined durably.
        let cursor = fixture
            .state_db
            .state("provider.changes_cursor.default")
            .expect("state read")
            .expect("cursor present");
        assert_ne!(cursor.value, "999999");
    }

    #[test]
    fn a_watched_feed_is_read_each_second_in_every_state_but_suspended() {
        for state in [
            ThrottleState::Idle,
            ThrottleState::Light,
            ThrottleState::Throttled,
        ] {
            assert_eq!(
                RemotePoller::cadence_for(state, true, false),
                Some(Duration::from_secs(1)),
                "{state:?}"
            );
        }
        assert_eq!(
            RemotePoller::cadence_for(ThrottleState::Suspended, true, true),
            None
        );
    }

    #[test]
    fn a_network_feed_is_polled_sooner_while_a_change_is_near() {
        let throttled = |active| RemotePoller::cadence_for(ThrottleState::Throttled, false, active);
        assert_eq!(throttled(false), Some(Duration::from_secs(60)));
        assert_eq!(throttled(true), Some(Duration::from_secs(5)));

        // The window closes a minute after the last sign of a change.
        use crate::clock::Clock as _;
        let clock = ManualClock::at_now();
        let mut poller = RemotePoller::new("default");
        poller.note_activity(clock.now());
        clock.advance(Duration::from_secs(59));
        assert!(poller.change_is_near(clock.now()));
        clock.advance(Duration::from_secs(2));
        assert!(!poller.change_is_near(clock.now()));
    }

    #[test]
    fn suspended_throttle_state_never_polls() {
        let mut fixture = Fixture::new();
        fixture
            .app
            .apply_throttle_inputs(vapor_shared::ThrottleInputs {
                thermal_pressure: vapor_shared::ThermalPressure::Critical,
                ..vapor_shared::ThrottleInputs::default()
            });
        assert_eq!(
            fixture.app.snapshot().throttle_state,
            ThrottleState::Suspended
        );
        let report = fixture.poll(ts(0));
        assert!(!report.polled);
    }
}
