//! What the daemon counts about its own work, and the file that keeps it.
//!
//! Three parts:
//!
//! - [`ProfileStatistics`] belongs to the runtime of one profile. It
//!   follows each change that the profile saw live, from the change to the
//!   end of its sync, and sorts the time into parts. It lives on the tick
//!   thread and only adds numbers in memory.
//! - [`DaemonStatistics`] does the same for what the daemon has once: the
//!   time it ran, the processor, and the memory.
//! - [`Statistics`] takes the numbers of both and writes them to one file, on
//!   a thread of its own, in a tick that runs anyway: each minute in which
//!   something happened, and one time in an hour in which nothing did.
//!
//! The file holds numbers and the ids of profiles, and nothing else. Sync
//! never waits for it: when it cannot be written, the numbers stay in memory
//! until it can, and the log says so one time.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::config::DbConfig;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use vapor_providers::RequestCount;
use vapor_shared::ThrottleInputs;
use vapor_shared::constants::{self, statistics as words};
use vapor_shared::runtime_paths;
use vapor_shared::statistics::{Counts, Part, Requests, Row, SlowCause};

use crate::event_intents::PendingIntentKind;
use crate::logging;
use crate::timeline::{FileAction, FileDirection, SyncedFile};

const SHORT_SPAN_MS: u64 = words::SHORT_SPAN_SECONDS * 1_000;
const HOUR_SPAN_MS: u64 = words::HOUR_SPAN_SECONDS * 1_000;
/// Each row holds a whole number of these.
const PART_MS: u64 = words::WRITE_SECONDS * 1_000;
/// The rows that wait in memory for a file that cannot be written: days of
/// them, for a few profiles.
const WAITING_ROWS: usize = 1_000;
/// The times in which nobody waited, as far back as a change can lie
/// before it is in the queue.
const REST_TIMES: usize = 32;
/// The clock of the calendar runs ahead of the other one by more than this:
/// the device slept, or somebody set the clock.
const SLEEP_FROM: Duration = Duration::from_secs(2);
/// How often the changes that nobody carries any more are looked for.
const LEFTOVERS_EVERY: Duration = Duration::from_secs(60);

/// What stands for the change of one path, on one side. The path itself is
/// not kept.
pub(crate) type ChangeKey = u64;

/// The key of the change that a piece of work carries.
pub(crate) fn change_key(path: &Path, kind: PendingIntentKind) -> ChangeKey {
    key_of(path, !kind.is_remote_sourced())
}

fn key_of(path: &Path, from_here: bool) -> ChangeKey {
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    from_here.hash(&mut hasher);
    hasher.finish()
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn epoch_ms(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map(millis).unwrap_or(0)
}

/// Where a piece of work is that the executor has in hand.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InHand {
    /// It waits for a place of the next kind.
    Waits,
    /// A limit stopped it between two steps.
    Halted,
    Checks,
    Moves,
}

impl InHand {
    fn part(self) -> Part {
        match self {
            Self::Waits => Part::Waiting,
            Self::Halted => Part::Slowed,
            Self::Checks => Part::Checking,
            Self::Moves => Part::Moving,
        }
    }
}

/// What holds for the profile from the end of one tick to the next one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Conditions {
    /// The user paused the profile. Nothing slows it down then.
    pub paused: bool,
    /// The profile does nothing until the user does something: a sign-in,
    /// an answer, a folder that is back.
    pub held: bool,
    /// The cloud does not answer.
    pub cloud_is_away: bool,
    pub slowed_by: Option<SlowCause>,
    /// New work would find a place.
    pub place_is_free: bool,
    pub has_work: bool,
}

impl Conditions {
    /// Nobody waits for Vapor now: it waits for the user.
    fn rests(&self) -> bool {
        self.paused || self.held
    }

    /// What slows the profile down, when there is something that it slows.
    /// A cloud that does not answer lets no work begin, so the profile cannot
    /// say whether some waits.
    fn slows_work(&self) -> Option<SlowCause> {
        self.slowed_by
            .filter(|cause| self.has_work || *cause == SlowCause::Connection)
    }
}

/// A moment in a tick.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Moment {
    /// The begin of the tick by both clocks. The two are read together, so
    /// a slow tick does not look like a sleep.
    pub calendar: SystemTime,
    pub began: Instant,
    pub now: Instant,
}

/// The tries that failed since the last look.
#[derive(Debug, Default)]
pub(crate) struct FailedTries {
    /// The work of each. It runs again later.
    pub work: Vec<ChangeKey>,
    /// How many of them the cloud refused, because it wants fewer requests.
    pub refused: u64,
    /// The queue rows of the ones that got no answer.
    pub unanswered: Vec<i64>,
}

/// What a tick did, for the counts.
#[derive(Debug, Default)]
pub(crate) struct TickEnd {
    pub conditions: Conditions,
    /// The work that left the queue, with a synced file or without one.
    pub ended: Vec<ChangeKey>,
    pub put_off: FailedTries,
    pub failed: usize,
    pub conflicts: usize,
}

/// How long the two conditions of a wait held so far. A wait takes the
/// readings at its begin and at its end, so no tick looks at the queue.
#[derive(Clone, Copy, Debug, Default)]
struct Clocks {
    /// Vapor waited for the user: a wait in it is no wait for Vapor.
    rest_ms: u64,
    slowed_ms: u64,
    /// The part of `slowed_ms` in which the cloud did not answer.
    away_ms: u64,
    /// A place was free, and nothing slowed the profile down.
    free_ms: u64,
}

/// One change that is on its way to the other side. From the queue on its
/// time comes from the clock that stands still while the device sleeps:
/// nobody waits for a file then.
#[derive(Debug)]
struct Change {
    /// When the watcher reported it.
    reported_at: SystemTime,
    /// From that moment until it was in the queue.
    before_the_queue_ms: u64,
    parts_ms: [u64; 7],
    free_wait_ms: u64,
    now_in: Part,
    since: Instant,
    clocks: Clocks,
    in_hand: bool,
    /// The last look that saw it in hand.
    seen_in_look: u64,
    /// The cloud or the connection let the last try fail: the wait for
    /// the next one is theirs.
    after_a_failure: bool,
    /// Whether it stands for a change that Vapor saw. The work of a scan has
    /// an entry only when the path changes meanwhile.
    is_timed: bool,
    /// The path changed again while the executor had it in hand.
    next: Option<Box<Change>>,
}

impl Change {
    fn new(
        reported_at: SystemTime,
        before_the_queue_ms: u64,
        now_inst: Instant,
        clocks: Clocks,
    ) -> Self {
        Self {
            reported_at,
            before_the_queue_ms,
            parts_ms: [0; 7],
            free_wait_ms: 0,
            now_in: Part::Waiting,
            since: now_inst,
            clocks,
            in_hand: false,
            seen_in_look: 0,
            after_a_failure: false,
            is_timed: true,
            next: None,
        }
    }

    /// The work of a scan that is in hand, with the change that came
    /// meanwhile behind it.
    fn behind_other_work(change: Self) -> Self {
        Self {
            in_hand: true,
            is_timed: false,
            next: Some(Box::new(change)),
            ..Self::new(UNIX_EPOCH, 0, Instant::now(), Clocks::default())
        }
    }

    /// Ends the part that runs, and begins `part`.
    fn enter(&mut self, part: Part, now: Instant, clocks: Clocks) {
        let elapsed = millis(now.saturating_duration_since(self.since));
        if self.now_in == Part::Waiting {
            let rest = (clocks.rest_ms - self.clocks.rest_ms).min(elapsed);
            let elapsed = elapsed - rest;
            if self.after_a_failure {
                // With no connection every file waits, also one with no try.
                let away = (clocks.away_ms - self.clocks.away_ms).min(elapsed);
                self.parts_ms[Part::Slowed as usize] += away;
                self.parts_ms[Part::Retrying as usize] += elapsed - away;
            } else {
                let slowed = (clocks.slowed_ms - self.clocks.slowed_ms).min(elapsed);
                let waited = elapsed - slowed;
                self.parts_ms[Part::Slowed as usize] += slowed;
                self.parts_ms[Part::Waiting as usize] += waited;
                if !self.in_hand {
                    self.free_wait_ms += (clocks.free_ms - self.clocks.free_ms).min(waited);
                }
            }
        } else {
            self.parts_ms[self.now_in as usize] += elapsed;
        }
        self.now_in = part;
        self.since = now;
        self.clocks = clocks;
    }

    /// The whole time by its parts, from the change on. The time before the
    /// queue is the quiet window of a change here, and the poll for one of
    /// the cloud.
    fn times(&self, file: &SyncedFile) -> [u64; 7] {
        let before_the_report = file
            .changed_at
            .and_then(|changed| self.reported_at.duration_since(changed).ok())
            .filter(|before| before.as_secs() < words::CHANGE_BEFORE_ITS_REPORT_SECONDS)
            .map_or(0, millis);
        let before_the_queue = match file.direction {
            FileDirection::Up => Part::Quiet,
            FileDirection::Down => Part::Poll,
        };
        let mut parts = self.parts_ms;
        parts[before_the_queue as usize] += before_the_report + self.before_the_queue_ms;
        parts
    }
}

/// Counts for the runtime of one profile.
pub(crate) struct ProfileStatistics {
    shared: Arc<Statistics>,
    profile_id: String,
    counts: Counts,
    changes: HashMap<ChangeKey, Change>,
    in_hand: Vec<ChangeKey>,
    /// The work in hand that no followed change belongs to.
    others_in_hand: HashSet<ChangeKey>,
    looks: u64,
    last_look: Option<Instant>,
    /// Both clocks at the last look, and the times by the calendar in which
    /// nobody waited: a sleep of the device, a pause, a hold.
    last_clocks: Option<(SystemTime, Instant)>,
    rest_times: VecDeque<(SystemTime, SystemTime)>,
    last_leftovers: Option<Instant>,
    ran: Duration,
    conditions: Conditions,
    clocks: Clocks,
    /// The followed files that waited at the last look: in the queue, or at
    /// a halt.
    files_waiting: u64,
    ended: Vec<ChangeKey>,
    /// The counters of the provider and of the watcher at the last read.
    /// They only go up while the runtime lives.
    requests: [Requests; 9],
    lost_events: u64,
    own_cost: Duration,
}

impl ProfileStatistics {
    pub fn new(shared: Arc<Statistics>, profile_id: String) -> Self {
        Self {
            shared,
            profile_id,
            counts: Counts::default(),
            changes: HashMap::new(),
            in_hand: Vec::new(),
            others_in_hand: HashSet::new(),
            looks: 0,
            last_look: None,
            last_clocks: None,
            rest_times: VecDeque::new(),
            last_leftovers: None,
            ran: Duration::ZERO,
            conditions: Conditions::default(),
            clocks: Clocks::default(),
            files_waiting: 0,
            ended: Vec::new(),
            requests: Default::default(),
            lost_events: 0,
            own_cost: Duration::ZERO,
        }
    }

    /// What slows the profile down now, for the count of the whole daemon.
    pub fn slowed_by(&self) -> Option<SlowCause> {
        self.conditions.slows_work()
    }

    pub fn is_paused(&self) -> bool {
        self.conditions.paused
    }

    /// Follows changes that Vapor saw live and that are in the queue now.
    pub fn queued(
        &mut self,
        changes: impl IntoIterator<Item = (ChangeKey, SystemTime)>,
        moment: Moment,
    ) {
        let begun = Instant::now();
        self.pass(moment);
        let mut free_places = words::FOLLOWED_CHANGES.saturating_sub(self.changes.len());
        let in_this_tick = millis(moment.now.saturating_duration_since(moment.began));
        for (key, reported_at) in changes {
            let before = self.waited_since(reported_at, moment.calendar) + in_this_tick;
            let change = Change::new(reported_at, before, moment.now, self.clocks);
            match self.changes.get_mut(&key) {
                Some(known) if known.in_hand => known.next = Some(Box::new(change)),
                // A wait for an older state of the file is nobody's wait
                // any more.
                Some(known) => *known = change,
                None if free_places == 0 => {}
                None => {
                    free_places -= 1;
                    let change = if self.others_in_hand.contains(&key) {
                        Change::behind_other_work(change)
                    } else {
                        change
                    };
                    self.changes.insert(key, change);
                }
            }
        }
        self.own_cost += begun.elapsed();
    }

    /// Counts the time since the last call, by the conditions that held in
    /// it. A change that joins takes its readings after this.
    fn pass(&mut self, moment: Moment) {
        self.note_rest(moment.calendar, moment.began);
        let elapsed_ms = run_on(&mut self.last_look, &mut self.ran, moment.now);
        self.counts.ran_ms += elapsed_ms;
        if self.conditions.has_work {
            self.counts.worked_ms += elapsed_ms;
        }
        if let Some(cause) = self.conditions.slows_work() {
            self.counts.slowed_ms[cause as usize] += elapsed_ms;
        }
        if self.conditions.paused {
            self.counts.paused_ms += elapsed_ms;
        }
        if self.conditions.rests() {
            self.clocks.rest_ms += elapsed_ms;
        } else if let Some(cause) = self.conditions.slowed_by {
            self.counts.files_slowed_ms[cause as usize] += elapsed_ms * self.files_waiting;
            self.clocks.slowed_ms += elapsed_ms;
            if self.conditions.cloud_is_away {
                self.clocks.away_ms += elapsed_ms;
            }
        } else if self.conditions.place_is_free {
            self.clocks.free_ms += elapsed_ms;
        }
    }

    /// Notes the time since the last look by the calendar, when nobody waited
    /// in it.
    fn note_rest(&mut self, now: SystemTime, now_inst: Instant) {
        let Some((began, began_inst)) = self.last_clocks.replace((now, now_inst)) else {
            return;
        };
        let passed = now.duration_since(began).unwrap_or_default();
        let ran = now_inst.saturating_duration_since(began_inst);
        let slept = passed.saturating_sub(ran);
        let ended = if self.conditions.rests() {
            now
        } else if slept > SLEEP_FROM {
            began + slept
        } else {
            return;
        };
        match self.rest_times.back_mut() {
            Some((_, last)) if *last >= began => *last = ended,
            _ => {
                self.rest_times.push_back((began, ended));
                if self.rest_times.len() > REST_TIMES {
                    self.rest_times.pop_front();
                }
            }
        }
    }

    /// How long somebody waited from `since` to `now`, in milliseconds.
    fn waited_since(&self, since: SystemTime, now: SystemTime) -> u64 {
        let whole = now.duration_since(since).unwrap_or_default();
        let rest: Duration = self
            .rest_times
            .iter()
            .filter_map(|(began, ended)| (*ended).duration_since((*began).max(since)).ok())
            .sum();
        millis(whole.saturating_sub(rest))
    }

    /// Whether it is time to look at the queue for changes that nobody
    /// carries any more: a few ways out of the queue tell nobody.
    pub fn may_have_leftovers(&mut self, now: Instant) -> bool {
        if self.changes.is_empty() || self.conditions.has_work {
            return false;
        }
        let is_due = self
            .last_leftovers
            .is_none_or(|last| now.saturating_duration_since(last) >= LEFTOVERS_EVERY);
        if is_due {
            self.last_leftovers = Some(now);
        }
        is_due
    }

    /// The queue holds `queued` pieces of work. With none, no change is on
    /// its way. With some, an old one goes only when others need its place.
    pub fn forget_leftovers(&mut self, queued: usize, now: Instant) {
        let old = Duration::from_secs(words::FOLLOWED_SECONDS);
        let is_full = self.changes.len() >= words::FOLLOWED_CHANGES;
        self.changes.retain(|_, change| {
            let is_old = now.saturating_duration_since(change.since) >= old;
            change.seen_in_look == self.looks || (queued > 0 && !(is_full && is_old))
        });
    }

    /// Reads the counters that only go up, one time each second. While the
    /// cloud is known to be away, a request with no answer says that once
    /// more and nothing about the connection of the other hours.
    pub fn sample(&mut self, requests: &[RequestCount], lost_events: u64) {
        let begun = Instant::now();
        let is_away = self.conditions.cloud_is_away;
        for count in requests {
            let kind = count.kind as usize;
            let seen = Requests {
                sent: count.sent,
                refused: count.rate_limited,
                failed: count.failed,
                unanswered: count.unanswered,
            };
            let before = std::mem::replace(&mut self.requests[kind], seen);
            let unanswered = seen.unanswered.saturating_sub(before.unanswered);
            let left_out = if is_away { unanswered } else { 0 };
            let into = &mut self.counts.requests[kind];
            into.sent += seen
                .sent
                .saturating_sub(before.sent)
                .saturating_sub(left_out);
            into.refused += seen.refused.saturating_sub(before.refused);
            into.failed += seen
                .failed
                .saturating_sub(before.failed)
                .saturating_sub(left_out);
            into.unanswered += unanswered - left_out;
        }
        let before = std::mem::replace(&mut self.lost_events, lost_events);
        self.counts.lost_events += lost_events.saturating_sub(before);
        self.own_cost += begun.elapsed();
    }

    /// The end of the work of a tick: what the executor has in hand, and
    /// what happened.
    pub fn look<'a>(
        &mut self,
        in_hand: impl Iterator<Item = (&'a Path, PendingIntentKind, InHand)>,
        tick: TickEnd,
        moment: Moment,
    ) {
        let begun = Instant::now();
        let now = moment.now;
        self.pass(moment);
        self.conditions = tick.conditions;
        self.counts.failed_tries += tick.put_off.work.len() as u64;
        self.counts.refused_tries += tick.put_off.refused;
        self.counts.unanswered_tries += tick.put_off.unanswered.len() as u64;
        self.counts.failed += tick.failed as u64;
        self.counts.conflicts += tick.conflicts as u64;

        self.looks += 1;
        let mut halted = 0;
        let before = std::mem::take(&mut self.in_hand);
        self.others_in_hand.clear();
        for (path, kind, place) in in_hand {
            let key = change_key(path, kind);
            let Some(change) = self.changes.get_mut(&key) else {
                self.others_in_hand.insert(key);
                continue;
            };
            let part = place.part();
            if !change.in_hand || change.now_in != part {
                change.enter(part, now, self.clocks);
                change.in_hand = true;
                change.after_a_failure = false;
            }
            change.seen_in_look = self.looks;
            halted += u64::from(place == InHand::Halted);
            self.in_hand.push(key);
        }
        self.files_waiting = (self.changes.len() - self.in_hand.len()) as u64 + halted;
        for key in before {
            if let Some(change) = self.changes.get_mut(&key)
                && change.in_hand
                && change.seen_in_look != self.looks
            {
                change.enter(Part::Waiting, now, self.clocks);
                change.in_hand = false;
            }
        }
        for key in tick.put_off.work {
            if let Some(change) = self.changes.get_mut(&key) {
                change.after_a_failure = true;
            }
        }
        self.ended.extend(tick.ended);
        self.own_cost += begun.elapsed();
    }

    /// The tick is saved: counts the files that it synced, and hands
    /// everything over.
    pub fn saved(&mut self, files: &[SyncedFile], now: Instant) {
        let begun = Instant::now();
        let mut told = HashSet::new();
        for file in files {
            let from_here = file.direction == FileDirection::Up;
            let side = if from_here {
                &mut self.counts.up
            } else {
                &mut self.counts.down
            };
            match file.action {
                FileAction::Added => side.added += 1,
                FileAction::Changed => side.changed += 1,
                FileAction::Moved => side.moved += 1,
                FileAction::Removed => side.removed += 1,
            }
            side.bytes += file.size_bytes.unwrap_or(0);
            let key = key_of(&file.path, from_here);
            if told.insert(key)
                && let Some(mut change) = self.changes.remove(&key)
            {
                if change.is_timed {
                    change.enter(Part::Waiting, now, self.clocks);
                    side.times
                        .record(change.times(file), change.free_wait_ms, file.size_bytes);
                }
                if let Some(next) = change.next {
                    self.changes.insert(key, *next);
                }
            }
        }
        // Work that ended with no synced file: both sides held the same.
        for key in std::mem::take(&mut self.ended) {
            if !told.contains(&key)
                && let Some(change) = self.changes.remove(&key)
                && let Some(next) = change.next
            {
                self.changes.insert(key, *next);
            }
        }
        if self.changes.is_empty() && self.changes.capacity() > words::FOLLOWED_CHANGES / 10 {
            self.changes = HashMap::new();
        }
        self.own_cost += begun.elapsed();
        self.counts.own_cost_us = u64::try_from(self.own_cost.as_micros()).unwrap_or(0);
        self.own_cost -= Duration::from_micros(self.counts.own_cost_us);
        self.shared
            .add(&self.profile_id, &std::mem::take(&mut self.counts));
    }
}

/// The time since the last look in whole milliseconds. What is cut off
/// counts at a later look.
fn run_on(last: &mut Option<Instant>, ran: &mut Duration, now: Instant) -> u64 {
    let elapsed = last
        .replace(now)
        .map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
    let before = millis(*ran);
    *ran += elapsed;
    millis(*ran) - before
}

/// One reading of what the daemon uses.
pub(crate) struct Sample {
    pub inputs: ThrottleInputs,
    pub processor_limit_percent: u8,
    pub memory_limit_percent: u8,
    /// By direction: what moved since the start of the daemon, and how
    /// many bytes each second the limit allows now.
    pub moved: [(crate::bandwidth::Moved, Option<u64>); 2],
}

/// Counts what the daemon has once for all its profiles.
pub(crate) struct DaemonStatistics {
    shared: Arc<Statistics>,
    last_look: Option<Instant>,
    ran: Duration,
    slowed_by: Option<SlowCause>,
    paused: bool,
    last_sample: Option<Instant>,
    processor_ms: u64,
    moved: [crate::bandwidth::Moved; 2],
}

impl DaemonStatistics {
    pub fn new(shared: Arc<Statistics>) -> Self {
        Self {
            shared,
            last_look: None,
            ran: Duration::ZERO,
            slowed_by: None,
            paused: false,
            last_sample: None,
            processor_ms: 0,
            moved: Default::default(),
        }
    }

    /// The end of a tick of every profile. `slowed_by` is what slows down
    /// the first profile that has work, and `paused` says that the user paused
    /// every one. `sample` is read one time each second.
    pub fn look(
        &mut self,
        slowed_by: Option<SlowCause>,
        paused: bool,
        sample: impl FnOnce() -> Option<Sample>,
        now: SystemTime,
        now_inst: Instant,
    ) {
        let begun = Instant::now();
        let mut counts = Counts {
            ran_ms: run_on(&mut self.last_look, &mut self.ran, now_inst),
            ..Counts::default()
        };
        if let Some(cause) = std::mem::replace(&mut self.slowed_by, slowed_by) {
            counts.slowed_ms[cause as usize] = counts.ran_ms;
        }
        if std::mem::replace(&mut self.paused, paused) {
            counts.paused_ms = counts.ran_ms;
        }
        counts.usage.ran_ms = counts.ran_ms;
        let interval = Duration::from_millis(constants::engine::THROTTLE_SAMPLE_INTERVAL_MILLIS);
        let due = self
            .last_sample
            .is_none_or(|last| now_inst.saturating_duration_since(last) >= interval);
        if due && let Some(sample) = sample() {
            self.last_sample = Some(now_inst);
            self.count(&sample, &mut counts);
        }
        counts.own_cost_us = u64::try_from(begun.elapsed().as_micros()).unwrap_or(0);
        self.shared.add(words::WHOLE_DAEMON, &counts);
        self.shared.roll(now);
    }

    fn count(&mut self, sample: &Sample, counts: &mut Counts) {
        let usage = &mut counts.usage;
        if let Some(total) = sample.inputs.vapor_cpu_time_millis {
            usage.processor_ms = total.saturating_sub(self.processor_ms);
            self.processor_ms = total;
            usage.processor_samples = 1;
            usage.processor_over =
                u64::from(sample.inputs.vapor_cpu_load_percent > sample.processor_limit_percent);
        }
        if let Some(resident) = sample.inputs.vapor_memory_bytes {
            let limit = sample
                .inputs
                .device_memory_bytes
                .map_or(u64::MAX, |device| {
                    device / 100 * u64::from(sample.memory_limit_percent)
                })
                .min(words::MEMORY_BYTES);
            usage.memory_samples = 1;
            usage.memory_sum_bytes = resident;
            usage.memory_most_bytes = resident;
            usage.memory_over = u64::from(resident > limit);
        }
        for (before, (moved, allowed)) in self.moved.iter_mut().zip(sample.moved) {
            let bytes = moved.bytes.saturating_sub(before.bytes);
            let moving = millis(moved.time) - millis(before.time);
            *before = moved;
            // With no limit known, nothing says what was possible.
            if let Some(allowed) = allowed {
                usage.moved_bytes += bytes;
                usage.moving_ms += moving;
                usage.allowed_bytes += allowed.saturating_mul(moving) / 1_000;
            }
        }
    }
}

/// The numbers that are not in the file yet, and the way into it.
pub struct Statistics {
    path: PathBuf,
    /// `false` writes on the thread of the caller, for a test.
    on_a_thread: bool,
    open: Mutex<Open>,
}

#[derive(Default)]
struct Open {
    /// The begin of the minute that is counted now.
    part_began_ms: u64,
    /// What it counted so far, by profile id.
    part: BTreeMap<String, Counts>,
    /// The minutes of this hour in which nothing happened. They go into the
    /// file with the next write.
    quiet: BTreeMap<String, Counts>,
    /// Rows for the file, the oldest first. The ones that a write has in
    /// hand come first, and they stay here until it is over.
    waiting: Vec<Row>,
    in_hand: usize,
    write: Option<JoinHandle<()>>,
    writes_now: bool,
    /// The file does not know of this run yet.
    begins: bool,
    /// The number of the last write that is in the file.
    written: Option<u64>,
    cannot_write: bool,
}

impl Open {
    /// Whether a write runs. One whose thread ended with a panic does not,
    /// and what it had in hand waits for the next one.
    fn is_written_now(&mut self) -> bool {
        if self.writes_now && self.write.as_ref().is_some_and(JoinHandle::is_finished) {
            self.writes_now = false;
            self.in_hand = 0;
        }
        self.writes_now
    }

    /// Ends the minute that is counted, and begins the one at `next_ms`.
    /// With `all` nothing stays behind for a later write.
    fn end_part(&mut self, next_ms: u64, all: bool) {
        let short_ms = self.part_began_ms - self.part_began_ms % SHORT_SPAN_MS;
        let hour_ms = self.part_began_ms - self.part_began_ms % HOUR_SPAN_MS;
        let mut part = std::mem::take(&mut self.part);
        let nothing_happened = part.values().all(Counts::is_quiet);
        // A long upload and a scan end no file for hours, and are no rest.
        let nothing_to_do = part.values().all(|counts| counts.worked_ms == 0);
        if nothing_happened
            && nothing_to_do
            && let Some(daemon) = part.get_mut(words::WHOLE_DAEMON)
        {
            daemon.usage.idle_ms = daemon.ran_ms;
            daemon.usage.idle_processor_ms = daemon.usage.processor_ms;
        }
        for (profile, counts) in part {
            self.quiet.entry(profile.clone()).or_default().add(&counts);
            if !nothing_happened {
                self.wait(Row {
                    profile,
                    span_seconds: words::SHORT_SPAN_SECONDS,
                    began_ms: short_ms,
                    counts,
                });
            }
        }
        let the_hour_ends = next_ms < hour_ms || next_ms >= hour_ms + HOUR_SPAN_MS;
        if !nothing_happened || the_hour_ends || all {
            for (profile, counts) in std::mem::take(&mut self.quiet) {
                self.wait(Row {
                    profile,
                    span_seconds: words::HOUR_SPAN_SECONDS,
                    began_ms: hour_ms,
                    counts,
                });
            }
        }
        self.part_began_ms = next_ms;
    }

    /// Keeps a row for the next write, in one with the row of the same time
    /// that waits already.
    fn wait(&mut self, row: Row) {
        if row.counts == Counts::default() {
            return;
        }
        let same = self.waiting[self.in_hand..].iter_mut().find(|known| {
            known.began_ms == row.began_ms
                && known.span_seconds == row.span_seconds
                && known.profile == row.profile
        });
        match same {
            Some(known) => known.counts.add(&row.counts),
            None => self.waiting.push(row),
        }
    }

    /// The rows for a write that begins now.
    fn hand_over(&mut self) -> Vec<Row> {
        self.in_hand = self.waiting.len();
        self.waiting.clone()
    }

    /// Keeps the memory of a file that cannot be written within bounds:
    /// the hours stay longest.
    fn drop_what_is_too_much(&mut self) {
        if self.waiting.len() > WAITING_ROWS {
            let mut free = self.waiting.split_off(self.in_hand);
            free.retain(|row| row.span_seconds == words::HOUR_SPAN_SECONDS);
            free.drain(..free.len().saturating_sub(WAITING_ROWS));
            self.waiting.append(&mut free);
        }
    }
}

/// One write to the file.
struct Write {
    rows: Vec<Row>,
    now_ms: u64,
    begins: bool,
    ends: bool,
}

impl Statistics {
    pub fn new(state_directory: &Path, on_a_thread: bool) -> Arc<Self> {
        Arc::new(Self {
            path: file_in(state_directory),
            on_a_thread,
            open: Mutex::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Open> {
        self.open
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn add(&self, profile: &str, counts: &Counts) {
        let mut open = self.lock();
        match open.part.get_mut(profile) {
            Some(into) => into.add(counts),
            None => {
                open.part.insert(profile.to_string(), counts.clone());
            }
        }
    }

    /// The start of the daemon. The file says whether the last run ended in
    /// order.
    pub fn begin(self: &Arc<Self>, now: SystemTime) {
        let now_ms = epoch_ms(now);
        {
            let mut open = self.lock();
            open.part_began_ms = now_ms - now_ms % PART_MS;
            open.begins = true;
        }
        self.add(
            words::WHOLE_DAEMON,
            &Counts {
                starts: 1,
                ..Counts::default()
            },
        );
        self.start_write(Write {
            rows: Vec::new(),
            now_ms,
            begins: true,
            ends: false,
        });
    }

    /// Begins the next minute when the last one is over, and writes what
    /// there is to write.
    fn roll(self: &Arc<Self>, now: SystemTime) {
        let now_ms = epoch_ms(now);
        let next_ms = now_ms - now_ms % PART_MS;
        let write = {
            let mut open = self.lock();
            if open.part_began_ms == next_ms {
                return;
            }
            open.end_part(next_ms, false);
            open.drop_what_is_too_much();
            if open.is_written_now() || (open.waiting.is_empty() && !open.begins) {
                return;
            }
            Write {
                rows: open.hand_over(),
                now_ms,
                begins: open.begins,
                ends: false,
            }
        };
        self.start_write(write);
    }

    fn start_write(self: &Arc<Self>, write: Write) {
        {
            let mut open = self.lock();
            open.writes_now = true;
            // The thread of the write before is over.
            open.write = None;
        }
        if !self.on_a_thread {
            self.write(&write);
            return;
        }
        let this = self.clone();
        let started = std::thread::Builder::new()
            .name("vapor-statistics".to_string())
            .spawn(move || this.write(&write));
        let mut open = self.lock();
        match started {
            Ok(thread) => open.write = Some(thread),
            // The rows wait for the next write.
            Err(_) => {
                open.writes_now = false;
                open.in_hand = 0;
            }
        }
    }

    fn write(&self, write: &Write) {
        let begun = Instant::now();
        let outcome = add_to_the_file(&self.path, write);
        let mut open = self.lock();
        open.writes_now = false;
        open.in_hand = 0;
        if let Ok(number) = &outcome {
            open.waiting.drain(..write.rows.len());
            open.written = Some(*number);
            open.begins &= !write.begins;
        }
        let could_not = std::mem::replace(&mut open.cannot_write, outcome.is_err());
        open.part
            .entry(words::WHOLE_DAEMON.to_string())
            .or_default()
            .own_cost_us += u64::try_from(begun.elapsed().as_micros()).unwrap_or(0);
        // A line of the log goes to a disk too, and a tick can wait for this
        // lock.
        drop(open);
        match outcome {
            Ok(_) if could_not => logging::info("The statistics are written again", &[]),
            Err(error) if !could_not => logging::info(
                "Cannot write the statistics; sync goes on, and they are tried again each minute",
                &[("error", error.to_string())],
            ),
            Ok(_) | Err(_) => {}
        }
    }

    /// The end of the daemon, in order: writes everything, on this thread.
    pub fn end(&self, now: SystemTime) {
        let under_way = self.lock().write.take();
        if let Some(thread) = under_way {
            let _ = thread.join();
        }
        let now_ms = epoch_ms(now);
        let write = {
            let mut open = self.lock();
            open.end_part(now_ms - now_ms % PART_MS, true);
            open.writes_now = true;
            Write {
                rows: open.hand_over(),
                now_ms,
                begins: open.begins,
                ends: true,
            }
        };
        self.write(&write);
    }

    /// Whether a write holds copies of rows. The rows of a profile that is
    /// deleted from the file now could come back with them.
    pub fn is_writing(&self) -> bool {
        self.lock().is_written_now()
    }

    /// Drops what is counted for a profile that is removed.
    pub fn forget(&self, profile_id: &str) {
        let mut open = self.lock();
        open.part.remove(profile_id);
        open.quiet.remove(profile_id);
        // A write that runs has the first rows in hand and counts them, so
        // a row of the profile stays in its place with nothing in it.
        for row in &mut open.waiting {
            if row.profile == profile_id {
                row.counts = Counts::default();
            }
        }
    }

    /// The counts that are not in the file, as rows, and the number of the
    /// last write that is in it. A reader whose file has a later write read
    /// some of the rows two times, and asks again.
    pub fn not_written(&self) -> (Option<u64>, Vec<Row>) {
        let open = self.lock();
        let mut rows = open.waiting.clone();
        let hour_ms = open.part_began_ms - open.part_began_ms % HOUR_SPAN_MS;
        for (profile, counts) in open.quiet.iter().chain(&open.part) {
            rows.push(Row {
                profile: profile.clone(),
                span_seconds: words::HOUR_SPAN_SECONDS,
                began_ms: hour_ms,
                counts: counts.clone(),
            });
        }
        (open.written, rows)
    }
}

fn file_in(state_directory: &Path) -> PathBuf {
    state_directory.join(constants::runtime::STATISTICS_DATABASE_FILE_NAME)
}

#[derive(Debug)]
pub enum StatisticsError {
    Io(std::io::Error),
    Sql(rusqlite::Error),
    /// Another version of Vapor wrote the file.
    OtherVersion(i64),
}

impl StatisticsError {
    /// Whether the file can never serve, and no later try helps.
    fn is_for_good(&self) -> bool {
        match self {
            Self::OtherVersion(_) => true,
            Self::Sql(rusqlite::Error::SqliteFailure(failure, _)) => matches!(
                failure.code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
            ),
            // The columns of the file are not the ones of this version.
            Self::Sql(
                rusqlite::Error::InvalidColumnType(..)
                | rusqlite::Error::FromSqlConversionFailure(..),
            ) => true,
            Self::Sql(_) | Self::Io(_) => false,
        }
    }
}

impl fmt::Display for StatisticsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Sql(error) => write!(f, "{error}"),
            Self::OtherVersion(version) => {
                write!(f, "the file has the version {version} of another Vapor")
            }
        }
    }
}

impl std::error::Error for StatisticsError {}

impl From<std::io::Error> for StatisticsError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for StatisticsError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

/// Writes the rows, each one added to what the file has for its time. A file
/// that can never serve goes aside, and the count begins again.
fn add_to_the_file(path: &Path, write: &Write) -> Result<u64, StatisticsError> {
    match try_to_add(path, write) {
        Err(error) if error.is_for_good() => {
            let named = |end: &str| {
                let mut name = path.as_os_str().to_owned();
                name.push(end);
                PathBuf::from(name)
            };
            let aside = |part: &str| named(&format!("{}{part}", words::SET_ASIDE_SUFFIX));
            // The log of a file that went aside before.
            for part in ["-wal", "-shm"] {
                let _ = std::fs::remove_file(aside(part));
            }
            // With its log, which can hold its last rows. The file goes first:
            // SQLite removes a log that it finds next to an empty file.
            for part in ["", "-wal", "-shm"] {
                match std::fs::rename(named(part), aside(part)) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    moved => moved?,
                }
            }
            logging::info(
                "Set the file of the statistics aside; the count begins again",
                &[("reason", error.to_string())],
            );
            try_to_add(path, write)
        }
        outcome => outcome,
    }
}

fn try_to_add(path: &Path, write: &Write) -> Result<u64, StatisticsError> {
    runtime_paths::ensure_private_file(path)?;
    let mut connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_millis(words::FILE_WAIT_MILLIS))?;
    // A write goes into the log, and only the first one into an empty log waits
    // for the disk. A loss of power can cost the last counts and never the file.
    connection.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    // SQLite would move the log into the file at each write once it has 1,000
    // pages, and never begin it again, because no connection stays open.
    connection.execute_batch("PRAGMA wal_autocheckpoint = 0;")?;
    // This waits for the disk, and so does the first write into the empty log.
    // A daemon that ends leaves both to the next one.
    let log = std::fs::metadata(log_of(path)).map_or(0, |log| log.len());
    if !write.ends && log > words::FILE_LOG_MOST_BYTES {
        // An error stops no write. The next one tries this again.
        let _ = connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    match version_of(&transaction)? {
        words::FILE_VERSION => {}
        // A new file.
        0 => transaction.execute_batch(&format!(
            "CREATE TABLE history (
                 profile TEXT NOT NULL,
                 span INTEGER NOT NULL,
                 began INTEGER NOT NULL,
                 counts TEXT NOT NULL,
                 PRIMARY KEY (profile, span, began)
             ) WITHOUT ROWID;
             CREATE TABLE marks (name TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
             PRAGMA user_version = {};",
            words::FILE_VERSION
        ))?,
        other => return Err(StatisticsError::OtherVersion(other)),
    }
    if write.begins && the_last_run_stopped_by_itself(&transaction)? {
        let stopped = Counts {
            stops: 1,
            ..Counts::default()
        };
        for span_seconds in [words::SHORT_SPAN_SECONDS, words::HOUR_SPAN_SECONDS] {
            add_row(
                &transaction,
                &Row {
                    profile: words::WHOLE_DAEMON.to_string(),
                    span_seconds,
                    began_ms: write.now_ms - write.now_ms % (span_seconds * 1_000),
                    counts: stopped.clone(),
                },
            )?;
        }
    }
    for row in &write.rows {
        if row.counts != Counts::default() {
            add_row(&transaction, row)?;
        }
    }
    for (span_seconds, days) in words::KEPT_DAYS {
        let oldest_ms = write.now_ms.saturating_sub(days * 24 * HOUR_SPAN_MS);
        transaction.execute(
            "DELETE FROM history WHERE span = ? AND began < ?",
            params![to_sql(span_seconds), to_sql(oldest_ms)],
        )?;
    }
    if write.begins || write.ends {
        set_mark(&transaction, MARK_RUNS, u64::from(!write.ends))?;
    }
    set_mark(&transaction, MARK_SEEN, write.now_ms)?;
    let number = mark(&transaction, MARK_WRITES)?.unwrap_or(0) + 1;
    set_mark(&transaction, MARK_WRITES, number)?;
    transaction.commit()?;
    Ok(number)
}

fn log_of(path: &Path) -> PathBuf {
    let mut log = path.as_os_str().to_owned();
    log.push("-wal");
    PathBuf::from(log)
}

/// The daemon runs: only an end in order clears it.
const MARK_RUNS: &str = "runs";
/// When the daemon wrote last, in milliseconds since the Unix epoch.
const MARK_SEEN: &str = "seen";
/// How many writes the file took.
const MARK_WRITES: &str = "writes";

/// Whether the last run ended while the device ran on. A device that lost
/// its power or that crashed took the daemon with it, and that says nothing
/// about Vapor.
fn the_last_run_stopped_by_itself(connection: &Connection) -> Result<bool, StatisticsError> {
    if mark(connection, MARK_RUNS)? != Some(1) {
        return Ok(false);
    }
    let seen = mark(connection, MARK_SEEN)?.unwrap_or(0);
    Ok(vapor_platform::device::started_at().is_none_or(|started| epoch_ms(started) <= seen))
}

fn version_of(connection: &Connection) -> Result<i64, StatisticsError> {
    Ok(connection.query_row("PRAGMA user_version", [], |row| row.get(0))?)
}

fn mark(connection: &Connection, name: &str) -> Result<Option<u64>, StatisticsError> {
    Ok(connection
        .query_row("SELECT value FROM marks WHERE name = ?", [name], |row| {
            row.get::<_, i64>(0)
        })
        .optional()?
        .map(from_sql))
}

fn set_mark(connection: &Connection, name: &str, value: u64) -> Result<(), StatisticsError> {
    connection.execute(
        "INSERT INTO marks (name, value) VALUES (?1, ?2)
         ON CONFLICT (name) DO UPDATE SET value = ?2",
        params![name, to_sql(value)],
    )?;
    Ok(())
}

fn add_row(connection: &Connection, row: &Row) -> Result<(), StatisticsError> {
    let (span, began) = (to_sql(row.span_seconds), to_sql(row.began_ms));
    let known: Option<Counts> = connection
        .prepare_cached("SELECT counts FROM history WHERE profile = ? AND span = ? AND began = ?")?
        .query_row(params![row.profile, span, began], |row| {
            Ok(counts_from(row.get_ref(0)?))
        })
        .optional()?;
    let mut counts = known.unwrap_or_default();
    counts.add(&row.counts);
    let text = serde_json::to_string(&counts).unwrap_or_default();
    connection
        .prepare_cached(
            "INSERT INTO history (profile, span, began, counts) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (profile, span, began) DO UPDATE SET counts = ?4",
        )?
        .execute(params![row.profile, span, began, text])?;
    Ok(())
}

/// The counts of a row. One that does not read counts as nothing: it is one
/// hour of numbers, and the others stay right.
fn counts_from(value: ValueRef<'_>) -> Counts {
    value
        .as_bytes()
        .ok()
        .and_then(|text| serde_json::from_slice(text).ok())
        .unwrap_or_default()
}

fn to_sql(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn from_sql(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// What the file holds.
#[derive(Debug, Default)]
pub struct History {
    pub rows: Vec<Row>,
    /// The number of the last write.
    pub writes: Option<u64>,
}

/// Reads the file, next to a daemon that writes it or with none. No file
/// gives an empty history.
pub fn read_history(state_directory: &Path) -> Result<History, StatisticsError> {
    let path = file_in(state_directory);
    let Some(connection) = open_existing(&path)? else {
        return Ok(History::default());
    };
    // One read for the rows and their number.
    connection.execute_batch("BEGIN")?;
    match version_of(&connection)? {
        words::FILE_VERSION => {}
        0 => return Ok(History::default()),
        other => return Err(StatisticsError::OtherVersion(other)),
    }
    let mut statement = connection
        .prepare("SELECT profile, span, began, counts FROM history ORDER BY began, profile")?;
    let rows = statement
        .query_map([], |row| {
            Ok(Row {
                profile: String::from_utf8_lossy(row.get_ref(0)?.as_bytes().unwrap_or_default())
                    .into_owned(),
                span_seconds: from_sql(row.get(1)?),
                began_ms: from_sql(row.get(2)?),
                counts: counts_from(row.get_ref(3)?),
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(History {
        rows,
        writes: mark(&connection, MARK_WRITES)?,
    })
}

/// Deletes the rows of a profile that is removed.
pub fn forget_in_the_file(state_directory: &Path, profile_id: &str) -> Result<(), StatisticsError> {
    let Some(connection) = open_existing(&file_in(state_directory))? else {
        return Ok(());
    };
    if version_of(&connection)? == words::FILE_VERSION {
        connection.execute("DELETE FROM history WHERE profile = ?", [profile_id])?;
        // What is removed leaves the file now, and not with a later write.
        let _ = connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }
    Ok(())
}

/// The file for a caller that never makes it. It may write, because the
/// journal of a write that stopped in the middle has to be undone first.
fn open_existing(path: &Path) -> Result<Option<Connection>, StatisticsError> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let flags = OpenFlags::default().difference(OpenFlags::SQLITE_OPEN_CREATE);
    let connection = Connection::open_with_flags(path, flags)?;
    connection.busy_timeout(Duration::from_millis(words::FILE_WAIT_MILLIS))?;
    // The daemon has the file open for its writes only, so a reader is mostly
    // the last one to close it. That close would move the log and wait.
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    Ok(Some(connection))
}

/// A file with a second of each of `profiles`.
#[cfg(test)]
pub(crate) fn seed_history(state_directory: &Path, profiles: &[&str]) {
    let statistics = Statistics::new(state_directory, false);
    statistics.begin(SystemTime::now());
    for profile in profiles {
        statistics.add(
            profile,
            &Counts {
                ran_ms: 1_000,
                ..Counts::default()
            },
        );
    }
    statistics.end(SystemTime::now());
}

#[cfg(test)]
#[path = "statistics_tests.rs"]
mod tests;
