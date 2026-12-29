//! What Vapor counts about its own work, and what the counts say.
//!
//! The daemon adds to [`Counts`] and keeps them in rows of time. A reader
//! adds the rows of a range up and asks here for the [`Summary`] that every
//! surface shows, and for the [`Detail`] behind it. Adding up rows in any
//! order gives the same counts, so a range can be cut at any row.
//!
//! No type here has room for a path, a name, or an account: each one holds
//! numbers and words of the fixed lists in
//! [`crate::constants::statistics`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::constants::{request_kind, statistics as words};

const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 24 * HOUR_MS;

/// A part of the time from a change on one side until it is on the other.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum Part {
    /// Until no program writes the file any more, for a moment.
    Quiet,
    /// Until the daemon asked the cloud what is new.
    Poll,
    /// In the queue, with no limit that explains it.
    Waiting,
    /// In the queue or at a halt, for one of the [`SlowCause`]s.
    Slowed,
    /// The wait for the next try, after one that failed.
    Retrying,
    /// The comparison of both sides, and the read of the content.
    Checking,
    /// The transfer.
    Moving,
}

impl Part {
    pub const ALL: [Part; 7] = [
        Part::Quiet,
        Part::Poll,
        Part::Waiting,
        Part::Slowed,
        Part::Retrying,
        Part::Checking,
        Part::Moving,
    ];

    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Quiet => "quiet",
            Self::Poll => "poll",
            Self::Waiting => "waiting",
            Self::Slowed => "slowed",
            Self::Retrying => "retrying",
            Self::Checking => "checking",
            Self::Moving => "moving",
        }
    }
}

/// What makes Vapor slower on purpose. A pause is not in it: the user asked
/// for it, and its time counts nowhere as slow.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum SlowCause {
    /// A person is at the device.
    InUse,
    Battery,
    LowPower,
    Heat,
    /// Other programs use the processor or the network.
    BusyDevice,
    /// Vapor reached the processor limit of the user.
    OwnLimit,
    /// Vapor reached the bandwidth limit of the user.
    Bandwidth,
    /// The cloud does not answer.
    Connection,
    /// The cloud asked for fewer requests.
    CloudLimit,
    /// The device or the cloud is full.
    NoRoom,
}

impl SlowCause {
    pub const ALL: [SlowCause; 10] = [
        SlowCause::InUse,
        SlowCause::Battery,
        SlowCause::LowPower,
        SlowCause::Heat,
        SlowCause::BusyDevice,
        SlowCause::OwnLimit,
        SlowCause::Bandwidth,
        SlowCause::Connection,
        SlowCause::CloudLimit,
        SlowCause::NoRoom,
    ];

    pub fn wire_name(self) -> &'static str {
        match self {
            Self::InUse => "in-use",
            Self::Battery => "battery",
            Self::LowPower => "low-power",
            Self::Heat => "heat",
            Self::BusyDevice => "busy-device",
            Self::OwnLimit => "own-limit",
            Self::Bandwidth => "bandwidth",
            Self::Connection => "connection",
            Self::CloudLimit => "cloud-limit",
            Self::NoRoom => "no-room",
        }
    }

    /// The end of a sentence that begins with "because".
    fn because(self) -> &'static str {
        match self {
            Self::InUse => "somebody was at the device",
            Self::Battery => "the device ran on its battery",
            Self::LowPower => "Low Power Mode was on",
            Self::Heat => "the device was hot",
            Self::BusyDevice => "other programs were busy",
            Self::OwnLimit => "it reached your processor limit",
            Self::Bandwidth => "it reached your bandwidth limit",
            Self::Connection => "the cloud did not answer",
            Self::CloudLimit => "the cloud asked for fewer requests",
            Self::NoRoom => "there was no room for them",
        }
    }

    /// Whether a setting of Vapor changes it.
    fn has_a_setting(self) -> bool {
        matches!(self, Self::InUse | Self::OwnLimit | Self::Bandwidth)
    }
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

fn add_each(into: &mut [u64], from: &[u64]) {
    for (into, from) in into.iter_mut().zip(from) {
        *into += from;
    }
}

/// How many times fell into each step of
/// [`words::STEP_ENDS_MILLIS`]. The steps are the same in every row, so
/// two histograms add up to the one of all their files.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Steps(Vec<u64>);

impl Steps {
    fn record(&mut self, millis: u64) {
        let step = words::STEP_ENDS_MILLIS.partition_point(|end| *end < millis);
        if self.0.len() <= step {
            self.0.resize(step + 1, 0);
        }
        self.0[step] += 1;
    }

    fn add(&mut self, other: &Self) {
        if self.0.len() < other.0.len() {
            self.0.resize(other.0.len(), 0);
        }
        add_each(&mut self.0, &other.0);
    }

    /// The time in milliseconds that `share` of the files needed at most.
    /// Between the ends of a step it goes by the place of the file in the
    /// step, and it is never over `slowest`.
    fn at_share(&self, share: f64, slowest: u64) -> Option<u64> {
        let files: u64 = self.0.iter().sum();
        if files == 0 {
            return None;
        }
        let wanted = (files as f64 * share).max(1.0);
        let mut before = 0u64;
        for (step, count) in self.0.iter().enumerate() {
            if *count > 0 && (before + count) as f64 >= wanted {
                let begin = match step {
                    0 => 0,
                    _ => words::STEP_ENDS_MILLIS[step - 1],
                };
                let end = words::STEP_ENDS_MILLIS
                    .get(step)
                    .copied()
                    .unwrap_or(slowest)
                    .max(begin);
                let inside = (wanted - before as f64) / *count as f64;
                let millis = begin + ((end - begin) as f64 * inside).round() as u64;
                return Some(millis.min(slowest.max(begin)));
            }
            before += count;
        }
        Some(slowest)
    }
}

/// The times of the files that Vapor saw change, in one direction.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Times {
    #[serde(rename = "h", skip_serializing_if = "is_default")]
    pub steps: Steps,
    #[serde(rename = "m", skip_serializing_if = "is_default")]
    pub slowest_ms: u64,
    /// The time of all files together, by [`Part`].
    #[serde(rename = "p", skip_serializing_if = "is_default")]
    pub parts_ms: [u64; 7],
    /// The share of [`Part::Waiting`] in which a place was free: nothing
    /// but Vapor itself let the file wait.
    #[serde(rename = "f", skip_serializing_if = "is_default")]
    pub free_wait_ms: u64,
    /// The steps again, by class of size
    /// ([`words::SIZE_ENDS_BYTES`]).
    #[serde(rename = "s", skip_serializing_if = "is_default")]
    pub by_size: [Steps; 3],
}

impl Times {
    pub fn record(&mut self, parts: [u64; 7], free_wait_ms: u64, size_bytes: Option<u64>) {
        let whole = parts.iter().sum();
        self.steps.record(whole);
        self.slowest_ms = self.slowest_ms.max(whole);
        add_each(&mut self.parts_ms, &parts);
        self.free_wait_ms += free_wait_ms.min(parts[Part::Waiting as usize]);
        if let Some(size) = size_bytes {
            let class = words::SIZE_ENDS_BYTES.partition_point(|end| *end < size);
            self.by_size[class].record(whole);
        }
    }

    pub fn files(&self) -> u64 {
        self.steps.0.iter().sum()
    }

    fn whole_ms(&self) -> u64 {
        self.parts_ms.iter().sum()
    }

    fn at_share(&self, share: f64) -> Option<u64> {
        self.steps.at_share(share, self.slowest_ms)
    }

    fn add(&mut self, other: &Self) {
        self.steps.add(&other.steps);
        self.slowest_ms = self.slowest_ms.max(other.slowest_ms);
        add_each(&mut self.parts_ms, &other.parts_ms);
        self.free_wait_ms += other.free_wait_ms;
        for (into, from) in self.by_size.iter_mut().zip(&other.by_size) {
            into.add(from);
        }
    }
}

/// The files that synced in one direction.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Files {
    #[serde(rename = "a", skip_serializing_if = "is_default")]
    pub added: u64,
    #[serde(rename = "c", skip_serializing_if = "is_default")]
    pub changed: u64,
    #[serde(rename = "v", skip_serializing_if = "is_default")]
    pub moved: u64,
    #[serde(rename = "r", skip_serializing_if = "is_default")]
    pub removed: u64,
    #[serde(rename = "b", skip_serializing_if = "is_default")]
    pub bytes: u64,
    #[serde(rename = "t", skip_serializing_if = "is_default")]
    pub times: Times,
}

impl Files {
    pub fn count(&self) -> u64 {
        self.added + self.changed + self.moved + self.removed
    }

    fn add(&mut self, other: &Self) {
        self.added += other.added;
        self.changed += other.changed;
        self.moved += other.moved;
        self.removed += other.removed;
        self.bytes += other.bytes;
        self.times.add(&other.times);
    }
}

/// The requests of one kind.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(from = "[u64; 4]", into = "[u64; 4]")]
pub struct Requests {
    pub sent: u64,
    /// The cloud refused them for its limit.
    pub refused: u64,
    /// They failed in another way, or got no answer.
    pub failed: u64,
    /// The ones of `failed` that got no answer.
    pub unanswered: u64,
}

impl From<[u64; 4]> for Requests {
    fn from([sent, refused, failed, unanswered]: [u64; 4]) -> Self {
        Self {
            sent,
            refused,
            failed,
            unanswered,
        }
    }
}

impl From<Requests> for [u64; 4] {
    fn from(requests: Requests) -> Self {
        [
            requests.sent,
            requests.refused,
            requests.failed,
            requests.unanswered,
        ]
    }
}

impl Requests {
    fn add(&mut self, other: &Self) {
        self.sent += other.sent;
        self.refused += other.refused;
        self.failed += other.failed;
        self.unanswered += other.unanswered;
    }
}

/// What the daemon as a whole used. Only its own rows hold it.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    /// How long the daemon ran, which is longer than one of its profiles.
    #[serde(rename = "r", skip_serializing_if = "is_default")]
    pub ran_ms: u64,
    #[serde(rename = "p", skip_serializing_if = "is_default")]
    pub processor_ms: u64,
    /// The time in which there was no work, and the processor time in it.
    #[serde(rename = "i", skip_serializing_if = "is_default")]
    pub idle_ms: u64,
    #[serde(rename = "j", skip_serializing_if = "is_default")]
    pub idle_processor_ms: u64,
    #[serde(rename = "n", skip_serializing_if = "is_default")]
    pub processor_samples: u64,
    /// The samples over the limit of the user in effect at that moment.
    #[serde(rename = "o", skip_serializing_if = "is_default")]
    pub processor_over: u64,
    #[serde(rename = "k", skip_serializing_if = "is_default")]
    pub memory_samples: u64,
    #[serde(rename = "s", skip_serializing_if = "is_default")]
    pub memory_sum_bytes: u64,
    #[serde(rename = "x", skip_serializing_if = "is_default")]
    pub memory_most_bytes: u64,
    #[serde(rename = "v", skip_serializing_if = "is_default")]
    pub memory_over: u64,
    /// The time in which bytes moved, what moved in it, and what the
    /// bandwidth limit allowed in it.
    #[serde(rename = "t", skip_serializing_if = "is_default")]
    pub moving_ms: u64,
    #[serde(rename = "b", skip_serializing_if = "is_default")]
    pub moved_bytes: u64,
    #[serde(rename = "l", skip_serializing_if = "is_default")]
    pub allowed_bytes: u64,
}

impl Usage {
    fn add(&mut self, other: &Self) {
        self.ran_ms += other.ran_ms;
        self.processor_ms += other.processor_ms;
        self.idle_ms += other.idle_ms;
        self.idle_processor_ms += other.idle_processor_ms;
        self.processor_samples += other.processor_samples;
        self.processor_over += other.processor_over;
        self.memory_samples += other.memory_samples;
        self.memory_sum_bytes += other.memory_sum_bytes;
        self.memory_most_bytes = self.memory_most_bytes.max(other.memory_most_bytes);
        self.memory_over += other.memory_over;
        self.moving_ms += other.moving_ms;
        self.moved_bytes += other.moved_bytes;
        self.allowed_bytes += other.allowed_bytes;
    }
}

/// Everything that is counted in one stretch of time, for one profile or
/// for the whole daemon. In JSON the keys are short and what is zero stays
/// out: a year of rows is read and written often.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Counts {
    /// How long the profile, or the daemon, ran.
    #[serde(rename = "r", skip_serializing_if = "is_default")]
    pub ran_ms: u64,
    /// How long of it there was work: files on their way, or a scan.
    #[serde(rename = "y", skip_serializing_if = "is_default")]
    pub worked_ms: u64,
    /// From this device to the cloud.
    #[serde(rename = "u", skip_serializing_if = "is_default")]
    pub up: Files,
    /// From the cloud to this device.
    #[serde(rename = "d", skip_serializing_if = "is_default")]
    pub down: Files,
    /// How long there was work that went slower on purpose, by
    /// [`SlowCause`].
    #[serde(rename = "s", skip_serializing_if = "is_default")]
    pub slowed_ms: [u64; 10],
    /// The same, times the files that waited meanwhile: which cause cost
    /// the files most.
    #[serde(rename = "w", skip_serializing_if = "is_default")]
    pub files_slowed_ms: [u64; 10],
    /// How long the user paused it.
    #[serde(rename = "n", skip_serializing_if = "is_default")]
    pub paused_ms: u64,
    /// The tries that failed and run again later.
    #[serde(rename = "x", skip_serializing_if = "is_default")]
    pub failed_tries: u64,
    /// How many of them the cloud refused, because it wants fewer requests.
    #[serde(rename = "f", skip_serializing_if = "is_default")]
    pub refused_tries: u64,
    /// How many of them got no answer.
    #[serde(rename = "a", skip_serializing_if = "is_default")]
    pub unanswered_tries: u64,
    /// The work that failed for good.
    #[serde(rename = "z", skip_serializing_if = "is_default")]
    pub failed: u64,
    #[serde(rename = "k", skip_serializing_if = "is_default")]
    pub conflicts: u64,
    /// The changes that the watcher reported and Vapor had no room for. A
    /// scan finds them.
    #[serde(rename = "e", skip_serializing_if = "is_default")]
    pub lost_events: u64,
    /// By the order of [`request_kind::ALL`].
    #[serde(rename = "q", skip_serializing_if = "is_default")]
    pub requests: [Requests; 9],
    #[serde(rename = "o", skip_serializing_if = "is_default")]
    pub starts: u64,
    /// The starts after an end that nobody asked for.
    #[serde(rename = "i", skip_serializing_if = "is_default")]
    pub stops: u64,
    #[serde(rename = "m", skip_serializing_if = "is_default")]
    pub usage: Usage,
    /// What the count itself took, in microseconds.
    #[serde(rename = "c", skip_serializing_if = "is_default")]
    pub own_cost_us: u64,
}

impl Counts {
    pub fn add(&mut self, other: &Self) {
        self.ran_ms += other.ran_ms;
        self.worked_ms += other.worked_ms;
        self.up.add(&other.up);
        self.down.add(&other.down);
        add_each(&mut self.slowed_ms, &other.slowed_ms);
        add_each(&mut self.files_slowed_ms, &other.files_slowed_ms);
        self.paused_ms += other.paused_ms;
        self.failed_tries += other.failed_tries;
        self.refused_tries += other.refused_tries;
        self.unanswered_tries += other.unanswered_tries;
        self.failed += other.failed;
        self.conflicts += other.conflicts;
        self.lost_events += other.lost_events;
        for (into, from) in self.requests.iter_mut().zip(&other.requests) {
            into.add(from);
        }
        self.starts += other.starts;
        self.stops += other.stops;
        self.usage.add(&other.usage);
        self.own_cost_us += other.own_cost_us;
    }

    /// Whether nothing happened that is worth a row of its own. The polls
    /// of an idle daemon, the ones that fail on a device with no network
    /// included, are told by the hour.
    pub fn is_quiet(&self) -> bool {
        self.up.count() == 0
            && self.down.count() == 0
            && self.failed_tries == 0
            && self.failed == 0
            && self.conflicts == 0
            && self.lost_events == 0
            && self.starts == 0
    }

    pub fn all_requests(&self) -> Requests {
        let mut all = Requests::default();
        for kind in &self.requests {
            all.add(kind);
        }
        all
    }

    /// What let most of the failed tries fail, when Vapor knows it.
    fn cause_of_the_failed_tries(&self) -> Option<SlowCause> {
        let most = |tries: u64| tries * 2 > self.failed_tries;
        if most(self.refused_tries) {
            Some(SlowCause::CloudLimit)
        } else if most(self.unanswered_tries) {
            Some(SlowCause::Connection)
        } else {
            None
        }
    }

    fn files(&self) -> u64 {
        self.up.count() + self.down.count()
    }

    /// How long Vapor ran. A profile can be younger than the range, or stand
    /// still while the daemon runs: Vapor ran all the same.
    fn ran_or_could(&self) -> u64 {
        self.ran_ms.max(self.usage.ran_ms)
    }

    fn timed(&self) -> u64 {
        self.up.times.files() + self.down.times.files()
    }

    fn file_time_ms(&self) -> u64 {
        self.up.times.whole_ms() + self.down.times.whole_ms()
    }

    fn part_ms(&self, part: Part) -> u64 {
        self.up.times.parts_ms[part as usize] + self.down.times.parts_ms[part as usize]
    }
}

/// The counts of one row of time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
    /// The id of the profile, or [`words::WHOLE_DAEMON`].
    pub profile: String,
    pub span_seconds: u64,
    /// The begin in milliseconds since the Unix epoch.
    pub began_ms: u64,
    pub counts: Counts,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Range {
    /// Since midnight.
    Today,
    /// The last 7 days, today included.
    Week,
    /// The last 30 days, today included.
    Month,
}

impl Range {
    pub const ALL: [Range; 3] = [Range::Today, Range::Week, Range::Month];

    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Today => words::RANGE_TODAY,
            Self::Week => words::RANGE_WEEK,
            Self::Month => words::RANGE_MONTH,
        }
    }

    fn days(self) -> u64 {
        match self {
            Self::Today => 1,
            Self::Week => 7,
            Self::Month => 30,
        }
    }

    /// The time between two points of an answer.
    fn step_ms(self) -> u64 {
        match self {
            Self::Today => HOUR_MS,
            Self::Week => 6 * HOUR_MS,
            Self::Month => DAY_MS,
        }
    }

    /// The time between two points of what is told by the day.
    fn long_step_ms(self) -> u64 {
        match self {
            Self::Today => HOUR_MS,
            Self::Week | Self::Month => DAY_MS,
        }
    }
}

/// What is not right at this moment, as the status of the daemon says it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Open {
    /// The files that cannot be synced.
    pub failures: u64,
    /// The profiles that sync nothing until the user does something.
    pub held_profiles: u64,
    /// Every profile is paused by the user.
    pub paused: bool,
    /// The work in the queue, and how long the oldest part of it is where
    /// it is.
    pub queued: u64,
    pub oldest_wait_seconds: Option<u64>,
}

/// What a reader knows next to the rows.
#[derive(Clone, Copy, Debug, Default)]
pub struct Now {
    pub now_ms: u64,
    /// Whether a daemon runs and answered.
    pub running: bool,
    /// The local time of the device less the UTC time.
    pub utc_offset_ms: i64,
    /// What is open at this moment.
    pub open: Open,
    pub cores: u64,
    pub processor_limit_percent: u8,
    /// `None` where the size of the memory is not known.
    pub memory_limit_bytes: Option<u64>,
}

/// The rows of one range, added up for each step of it.
pub struct Period {
    range: Range,
    from_ms: u64,
    /// By step, up to the one that runs.
    steps: Vec<Counts>,
    total: Counts,
    now: Now,
    /// Over everything that the rows hold: what the first days of a new
    /// install are known by.
    counted_files: u64,
    counted_ms: u64,
}

impl Period {
    /// Adds up `rows`, for `profile` alone or for all. The rows of an hour
    /// are taken and no others. What only the daemon as a whole has (the
    /// processor, the restarts) is there for a profile too.
    pub fn of(range: Range, rows: &[Row], profile: Option<&str>, now: Now) -> Self {
        let local_ms = now.now_ms.saturating_add_signed(now.utc_offset_ms);
        let first_day = (local_ms - local_ms % DAY_MS).saturating_sub((range.days() - 1) * DAY_MS);
        let from_ms = first_day.saturating_add_signed(-now.utc_offset_ms);
        let step_ms = range.step_ms();
        let count = now.now_ms.saturating_sub(from_ms) / step_ms + 1;
        let mut period = Self {
            range,
            from_ms,
            steps: vec![Counts::default(); usize::try_from(count).unwrap_or(1)],
            total: Counts::default(),
            now,
            counted_files: 0,
            counted_ms: 0,
        };
        for row in rows {
            if row.span_seconds != words::HOUR_SPAN_SECONDS {
                continue;
            }
            let of_the_daemon = row.profile == words::WHOLE_DAEMON;
            let Some(counts) = the_part_to_count(&row.counts, of_the_daemon, profile, &row.profile)
            else {
                continue;
            };
            period.counted_files += counts.files();
            period.counted_ms += counts.ran_ms;
            // In a zone with a half hour, midnight is inside a row.
            if row.began_ms + HOUR_MS <= from_ms {
                continue;
            }
            let since = row.began_ms.saturating_sub(from_ms);
            let step = usize::try_from(since / step_ms).unwrap_or(usize::MAX);
            if let Some(into) = period.steps.get_mut(step) {
                into.add(&counts);
                period.total.add(&counts);
            }
        }
        period
    }

    fn points<T>(&self, value: impl Fn(&Counts) -> T) -> Vec<Point<T>> {
        points_of(&self.steps, self.from_ms, self.range.step_ms(), value)
    }

    /// The steps again, added up to the long ones.
    fn long_steps(&self) -> Vec<Counts> {
        let each = usize::try_from(self.range.long_step_ms() / self.range.step_ms()).unwrap_or(1);
        self.steps
            .chunks(each.max(1))
            .map(|steps| {
                let mut sum = Counts::default();
                steps.iter().for_each(|step| sum.add(step));
                sum
            })
            .collect()
    }

    fn rules_of(&self, counts: &Counts, open: Open, long_ms: u64) -> Vec<Rule> {
        rules(
            counts,
            open,
            long_ms,
            (self.counted_files, self.counted_ms),
            self.now.cores,
        )
    }

    pub fn rules(&self) -> Vec<Rule> {
        let long_ms = self.now.now_ms.saturating_sub(self.from_ms);
        self.rules_of(&self.total, self.now.open, long_ms)
    }

    pub fn summary(&self) -> Summary {
        let total = &self.total;
        let rules = self.rules();
        let long_steps = self.long_steps();
        let long_ms = self.range.long_step_ms();
        let long_points = |value: fn(&Counts) -> Number| {
            points_of(&long_steps, self.from_ms, long_ms, |counts| {
                Some(value(counts))
            })
        };
        let last = long_steps.len().saturating_sub(1);
        let states = long_steps
            .iter()
            .enumerate()
            .map(|(step, counts)| StatePoint {
                at: self.from_ms + step as u64 * long_ms,
                state: self.state_of(
                    counts,
                    if step == last {
                        self.now.open
                    } else {
                        Open::default()
                    },
                ),
            })
            .collect();
        Summary {
            schema_version: words::SCHEMA_VERSION,
            range: self.range.wire_name(),
            from: self.from_ms,
            to: self.now.now_ms,
            running: self.now.running,
            running_seconds: total.ran_ms / 1_000,
            files: FilesAnswer {
                value: total.files(),
                added: total.up.added + total.down.added,
                changed: total.up.changed + total.down.changed + total.up.moved + total.down.moved,
                removed: total.up.removed + total.down.removed,
                step_seconds: long_ms / 1_000,
                series: long_points(|counts| Number::Whole(counts.files())),
            },
            verdict: self.verdict(&rules, states),
            answers: self.answers(
                &rules,
                long_points(|counts| Number::Whole(counts.up.bytes + counts.down.bytes)),
            ),
        }
    }

    /// The state of one step of the range: the same rules, asked for the
    /// step alone.
    fn state_of(&self, counts: &Counts, open: Open) -> &'static str {
        // A step has no length to be too short for.
        match first_hit(&self.rules_of(counts, open, 0)) {
            Some(rule) if rule.state() == words::LOOK => words::LOOK,
            Some(rule) if rule.code == words::VERDICT_DID_NOT_RUN => words::NONE,
            _ => words::GOOD,
        }
    }

    fn answers(&self, rules: &[Rule], data: Vec<Point<Option<Number>>>) -> Vec<Answer> {
        let total = &self.total;
        let step_seconds = self.range.step_ms() / 1_000;
        let state = |answer: &str, measured: bool| {
            let look = rules
                .iter()
                .any(|rule| rule.hit && rule.proved && rule.answers().contains(&answer));
            match (look, measured) {
                (true, _) => words::LOOK,
                (false, true) => words::GOOD,
                (false, false) => words::NONE,
            }
        };
        let median = |times: &Times| times.at_share(0.5).map(seconds);
        let requests = total.all_requests();
        let mut slowed: Vec<PartValue> = SlowCause::ALL
            .into_iter()
            .map(|cause| PartValue {
                id: cause.wire_name(),
                value: Number::Whole(total.slowed_ms[cause as usize] / 1_000),
            })
            .filter(|part| part.value != Number::Whole(0))
            .collect();
        slowed.sort_by_key(|part| std::cmp::Reverse(part.value.whole()));
        // An answer adds up to its parts, also after the cut to seconds.
        let slowed_seconds = |counts: &Counts| {
            Number::Whole(counts.slowed_ms.iter().map(|millis| millis / 1_000).sum())
        };
        let failures = |counts: &Counts| counts.failed_tries + counts.failed;
        let troubles = |counts: &Counts| Number::Whole(failures(counts) + counts.stops);
        // The files that fail now can be older than the range.
        let open = self.now.open.failures;
        let answer = |id, state, value, unit, series| Answer {
            id,
            state,
            value,
            unit,
            limit: None,
            step_seconds,
            series,
            parts: None,
            second: None,
            slowest: None,
        };
        vec![
            Answer {
                parts: Some(speed_parts(&total.up.times)),
                second: Some(Second {
                    id: words::SECOND_CLOUD_TO_DEVICE,
                    value: median(&total.down.times),
                    unit: words::UNIT_SECONDS,
                    series: self.points(|counts| median(&counts.down.times)),
                }),
                slowest: Some(
                    (total.up.times.files() > 0).then(|| seconds(total.up.times.slowest_ms)),
                ),
                ..answer(
                    words::ANSWER_SPEED,
                    state(words::ANSWER_SPEED, total.timed() > 0),
                    median(&total.up.times),
                    words::UNIT_SECONDS,
                    self.points(|counts| median(&counts.up.times)),
                )
            },
            Answer {
                step_seconds: self.range.long_step_ms() / 1_000,
                parts: Some(vec![
                    PartValue {
                        id: words::PART_SENT,
                        value: Number::Whole(total.up.bytes),
                    },
                    PartValue {
                        id: words::PART_RECEIVED,
                        value: Number::Whole(total.down.bytes),
                    },
                ]),
                ..answer(
                    words::ANSWER_DATA,
                    state(words::ANSWER_DATA, total.ran_ms > 0),
                    Some(Number::Whole(total.up.bytes + total.down.bytes)),
                    words::UNIT_BYTES,
                    data,
                )
            },
            Answer {
                limit: Some(Number::Whole(u64::from(self.now.processor_limit_percent))),
                second: Some(Second {
                    id: words::SECOND_MEMORY,
                    value: memory(total),
                    unit: words::UNIT_BYTES,
                    series: self.points(memory),
                }),
                ..answer(
                    words::ANSWER_IMPACT,
                    state(words::ANSWER_IMPACT, total.usage.processor_samples > 0),
                    self.processor(total),
                    words::UNIT_PERCENT,
                    self.points(|counts| self.processor(counts)),
                )
            },
            Answer {
                parts: Some(slowed),
                ..answer(
                    words::ANSWER_SLOWED,
                    state(words::ANSWER_SLOWED, total.ran_ms > 0),
                    Some(slowed_seconds(total)),
                    words::UNIT_SECONDS,
                    self.points(|counts| Some(slowed_seconds(counts))),
                )
            },
            Answer {
                parts: Some(vec![
                    PartValue {
                        id: words::PART_FAILED_TRIES,
                        value: Number::Whole(failures(total)),
                    },
                    PartValue {
                        id: words::PART_OPEN,
                        value: Number::Whole(open),
                    },
                    PartValue {
                        id: words::PART_RESTARTS,
                        value: Number::Whole(total.stops),
                    },
                ]),
                ..answer(
                    words::ANSWER_TROUBLES,
                    state(words::ANSWER_TROUBLES, total.ran_ms > 0),
                    Some(troubles(total)),
                    words::UNIT_COUNT,
                    self.points(|counts| Some(troubles(counts))),
                )
            },
            if requests.sent == 0 {
                answer(
                    words::ANSWER_REQUESTS,
                    words::NONE,
                    None,
                    words::UNIT_COUNT,
                    Vec::new(),
                )
            } else {
                Answer {
                    second: Some(Second {
                        id: words::SECOND_REFUSED,
                        value: refused(total),
                        unit: words::UNIT_PERCENT,
                        series: self.points(refused),
                    }),
                    ..answer(
                        words::ANSWER_REQUESTS,
                        state(words::ANSWER_REQUESTS, true),
                        Some(Number::Whole(requests.sent)),
                        words::UNIT_COUNT,
                        self.points(|counts| Some(Number::Whole(counts.all_requests().sent))),
                    )
                }
            },
        ]
    }

    fn processor(&self, counts: &Counts) -> Option<Number> {
        (counts.usage.processor_samples > 0)
            .then(|| self.processor_share(counts))
            .map(tenths)
    }

    fn processor_share(&self, counts: &Counts) -> f64 {
        let usage = &counts.usage;
        processor_percent(usage.processor_ms, usage.ran_ms, self.now.cores)
    }

    fn verdict(&self, rules: &[Rule], series: Vec<StatePoint>) -> Verdict {
        let total = &self.total;
        let hit = first_hit(rules);
        let code = hit.map_or(words::VERDICT_ALL_WELL, |rule| rule.code);
        let (value, limit) = hit.map_or((0.0, 0.0), |rule| (rule.value, rule.limit));
        let mut values = BTreeMap::new();
        let mut say = |key: &'static str, value: Value| {
            values.insert(key, value);
        };
        let (text, action) = match code {
            words::VERDICT_DID_NOT_RUN => ("Vapor did not run in this time.".to_string(), None),
            words::VERDICT_PAUSED => ("You paused Vapor.".to_string(), None),
            words::VERDICT_RAN_LITTLE => {
                let ran = total.ran_or_could() / 1_000;
                say("seconds", ran.into());
                let time = crate::duration_text(std::time::Duration::from_secs(ran));
                let when = match self.range {
                    Range::Today => "today",
                    Range::Week => "in the last 7 days",
                    Range::Month => "in the last 30 days",
                };
                (format!("Vapor ran for {time} {when}."), None)
            }
            words::VERDICT_NEEDS_YOU => {
                let profiles = self.now.open.held_profiles;
                say("profiles", profiles.into());
                (
                    match profiles {
                        1 => "One profile waits for you.".to_string(),
                        _ => format!("{profiles} profiles wait for you."),
                    },
                    Some(words::ACTION_OPEN_STATUS),
                )
            }
            words::VERDICT_TOO_LITTLE => {
                say("files", self.counted_files.into());
                say("filesNeeded", words::ENOUGH_FILES.into());
                ("Vapor has just started to count.".to_string(), None)
            }
            words::VERDICT_STOPPED => {
                say("times", total.stops.into());
                (
                    format!(
                        "Vapor stopped by itself {} times and started again.",
                        total.stops
                    ),
                    Some(words::ACTION_SHARE),
                )
            }
            words::VERDICT_FILES_STUCK => {
                let files = self.now.open.failures;
                say("files", files.into());
                (
                    match files {
                        1 => "One file cannot be synced.".to_string(),
                        _ => format!("{} files cannot be synced.", crate::count_text(files)),
                    },
                    Some(words::ACTION_OPEN_FILES),
                )
            }
            words::VERDICT_CLOUD_REFUSES => {
                say("refusedPercent", one_decimal(value).into());
                if let Some((since, until)) = self.when_the_cloud_refused() {
                    say("since", since.into());
                    say("until", until.into());
                }
                (
                    format!(
                        "The cloud refused {} of 100 requests, so files took longer.",
                        value.round()
                    ),
                    Some(words::ACTION_WAIT),
                )
            }
            words::VERDICT_BAD_CONNECTION => {
                say("failedPercent", one_decimal(value).into());
                (
                    format!("{} of 100 requests got no answer.", value.round()),
                    Some(words::ACTION_CHECK_CONNECTION),
                )
            }
            words::VERDICT_MANY_RETRIES => {
                say("failedTries", total.failed_tries.into());
                let cause = total.cause_of_the_failed_tries();
                if let Some(cause) = cause {
                    say("cause", cause.wire_name().into());
                }
                let (why, action) = match cause {
                    Some(SlowCause::CloudLimit) => {
                        ("the cloud refused many tries", words::ACTION_WAIT)
                    }
                    Some(_) => (
                        "the cloud did not answer many tries",
                        words::ACTION_CHECK_CONNECTION,
                    ),
                    None => ("tries failed", words::ACTION_SHARE),
                };
                (
                    format!("Files took longer, mostly because {why}."),
                    Some(action),
                )
            }
            // Two rules have this code: the use of an idle Vapor, and the time
            // over the limit of the user.
            words::VERDICT_PROCESSOR if limit == words::IDLE_PROCESSOR_PERCENT => {
                say("idlePercent", value.into());
                say("idleLimit", limit.into());
                (
                    format!("Vapor used {value}% of the processor with nothing to do."),
                    Some(words::ACTION_SHARE),
                )
            }
            words::VERDICT_PROCESSOR => {
                say("timeOverPercent", value.into());
                say("limit", self.now.processor_limit_percent.into());
                (
                    format!("Vapor was over your processor limit in {value}% of the time."),
                    Some(words::ACTION_SHARE),
                )
            }
            words::VERDICT_MEMORY => {
                say("bytes", total.usage.memory_most_bytes.into());
                let limit = self
                    .now
                    .memory_limit_bytes
                    .map_or(words::MEMORY_BYTES, |limit| limit.min(words::MEMORY_BYTES));
                say("limitBytes", limit.into());
                (
                    "Vapor used more memory than it should.".to_string(),
                    Some(words::ACTION_SHARE),
                )
            }
            words::VERDICT_HELD_BACK => {
                let cause = most_of(&total.files_slowed_ms)
                    .or_else(|| most_of(&total.slowed_ms))
                    .unwrap_or(SlowCause::InUse);
                say("cause", cause.wire_name().into());
                say("seconds", (total.slowed_ms[cause as usize] / 1_000).into());
                (
                    format!(
                        "Vapor is doing well. Files took longer, mostly because {}.",
                        cause.because()
                    ),
                    cause.has_a_setting().then_some(words::ACTION_CHANGE_LIMITS),
                )
            }
            _ => ("Vapor is doing well.".to_string(), None),
        };
        Verdict {
            state: hit.map_or(words::HEALTHY, Rule::state),
            code,
            answer: hit.and_then(|rule| rule.answers().first().copied()),
            values,
            text,
            action: action.map(|code| Action {
                code,
                text: action_text(code),
            }),
            step_seconds: self.range.long_step_ms() / 1_000,
            series,
        }
    }

    /// From the first step in which the cloud refused more than it should
    /// to the end of the last one.
    fn when_the_cloud_refused(&self) -> Option<(u64, u64)> {
        let step_ms = self.range.step_ms();
        let refused_much = |counts: &Counts| {
            let requests = counts.all_requests();
            percent(requests.refused, requests.sent) > words::REFUSED_PERCENT
        };
        let first = self.steps.iter().position(refused_much)?;
        let last = self.steps.iter().rposition(refused_much)?;
        let at = |step: usize| self.from_ms + step as u64 * step_ms;
        Some((at(first), at(last + 1).min(self.now.now_ms)))
    }

    /// The numbers behind the summary.
    pub fn detail(&self) -> Detail {
        let total = &self.total;
        let usage = &total.usage;
        let rate =
            |bytes: u64| (usage.moving_ms > 0).then(|| bytes.saturating_mul(8) / usage.moving_ms);
        let timed = |times: &Times| TimesDetail {
            files: times.files(),
            median: times.at_share(0.5).map(seconds),
            nine_of_ten: times.at_share(0.9).map(seconds),
            slowest: (times.files() > 0).then(|| seconds(times.slowest_ms)),
            parts: average_parts(times),
        };
        Detail {
            range: self.range.wire_name(),
            files_synced: total.files(),
            files_timed: total.timed(),
            files_not_seen_live: total.files().saturating_sub(total.timed()),
            device_to_cloud: timed(&total.up.times),
            cloud_to_device: timed(&total.down.times),
            device_to_cloud_by_size: total
                .up
                .times
                .by_size
                .iter()
                .map(|steps| steps.at_share(0.5, total.up.times.slowest_ms).map(seconds))
                .collect(),
            moved_kbps: rate(usage.moved_bytes),
            allowed_kbps: (usage.allowed_bytes > 0)
                .then(|| rate(usage.allowed_bytes))
                .flatten(),
            processor_percent: self.processor(total),
            // An idle daemon uses a few hundredths of a percent.
            idle_processor_percent: (usage.idle_ms > 0 && usage.processor_samples > 0).then(|| {
                let used =
                    processor_percent(usage.idle_processor_ms, usage.idle_ms, self.now.cores);
                Number::Real((used * 100.0).round() / 100.0)
            }),
            memory_average_bytes: memory(total),
            memory_most_bytes: (usage.memory_samples > 0).then_some(usage.memory_most_bytes),
            failed_tries: total.failed_tries,
            refused_tries: total.refused_tries,
            unanswered_tries: total.unanswered_tries,
            failed_for_good: total.failed,
            open_failures: self.now.open.failures,
            held_profiles: self.now.open.held_profiles,
            queued: self.now.open.queued,
            oldest_wait_seconds: self.now.open.oldest_wait_seconds,
            conflicts: total.conflicts,
            lost_events: total.lost_events,
            paused_seconds: total.paused_ms / 1_000,
            starts: total.starts,
            stops: total.stops,
            requests: request_kind::ALL
                .into_iter()
                .zip(total.requests)
                .filter(|(_, requests)| requests.sent > 0)
                .map(|(kind, requests)| RequestsDetail {
                    kind,
                    sent: requests.sent,
                    refused: requests.refused,
                    failed: requests.failed,
                    unanswered: requests.unanswered,
                })
                .collect(),
            own_cost_millis: total.own_cost_us / 1_000,
            rules: self.rules(),
        }
    }
}

/// What a row adds for the profile that is asked for. The row of the whole
/// daemon has the time that the daemon ran, and what slowed it, once, where
/// the profiles would count the same time each for itself.
fn the_part_to_count(
    counts: &Counts,
    of_the_daemon: bool,
    asked: Option<&str>,
    profile: &str,
) -> Option<Counts> {
    match (of_the_daemon, asked) {
        (true, None) => Some(counts.clone()),
        (true, Some(_)) | (false, None) => Some(Counts {
            ran_ms: 0,
            paused_ms: 0,
            slowed_ms: Default::default(),
            ..counts.clone()
        }),
        (false, Some(asked)) => (asked == profile).then(|| counts.clone()),
    }
}

/// One rule of the verdict, with the number that it saw.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub code: &'static str,
    pub value: f64,
    pub limit: f64,
    pub unit: &'static str,
    /// Whether there was enough to judge by.
    pub enough: bool,
    pub hit: bool,
    /// `false` for a limit that no measurement set yet. Such a rule is in
    /// the detail only and never gives the verdict.
    pub proved: bool,
}

impl Rule {
    fn over(code: &'static str, value: f64, limit: f64, unit: &'static str, enough: bool) -> Self {
        Self {
            code,
            value: one_decimal(value),
            limit,
            unit,
            enough,
            hit: enough && value > limit,
            proved: true,
        }
    }

    /// A rule leaves this together with a text of its own in
    /// [`Period::verdict`].
    fn not_proved_yet(self) -> Self {
        Self {
            proved: false,
            ..self
        }
    }

    fn state(&self) -> &'static str {
        match self.code {
            words::VERDICT_DID_NOT_RUN | words::VERDICT_PAUSED | words::VERDICT_RAN_LITTLE => {
                words::NONE
            }
            words::VERDICT_TOO_LITTLE => words::LEARNING,
            words::VERDICT_HELD_BACK => words::HEALTHY,
            _ => words::LOOK,
        }
    }

    /// The answers that the rule is about, the one that shows it first.
    /// Being slowed on purpose is no fault of an answer.
    fn answers(&self) -> &'static [&'static str] {
        match self.code {
            words::VERDICT_STOPPED | words::VERDICT_NEEDS_YOU | words::VERDICT_FILES_STUCK => {
                &[words::ANSWER_TROUBLES]
            }
            words::VERDICT_SLOWER_THAN_NEEDED => &[words::ANSWER_SPEED],
            words::VERDICT_CLOUD_REFUSES => &[
                words::ANSWER_REQUESTS,
                words::ANSWER_SPEED,
                words::ANSWER_SLOWED,
            ],
            words::VERDICT_BAD_CONNECTION => &[words::ANSWER_REQUESTS, words::ANSWER_SPEED],
            words::VERDICT_MANY_RETRIES => &[words::ANSWER_TROUBLES, words::ANSWER_SPEED],
            words::VERDICT_PROCESSOR | words::VERDICT_MEMORY => &[words::ANSWER_IMPACT],
            words::VERDICT_SLOW_BYTES => &[words::ANSWER_DATA],
            _ => &[],
        }
    }
}

/// Every rule in its order. The first one that hits gives the verdict. A
/// Vapor that crashes in its first minute has no time that it ran, so a
/// crash comes before "did not run".
/// `counted` is what the rows hold beyond the range: the synced files, and
/// how long Vapor ran. Each rule that sees a fault asks for enough numbers
/// itself, so the ones that say "too little to judge" come behind them all.
/// `long_ms` is the length of the range up to now.
fn rules(counts: &Counts, open: Open, long_ms: u64, counted: (u64, u64), cores: u64) -> Vec<Rule> {
    let (counted_files, counted_ms) = counted;
    let usage = &counts.usage;
    let ran_ms = counts.ran_or_could();
    let requests = counts.all_requests();
    let enough_requests = requests.sent >= words::ENOUGH_REQUESTS;
    let timed = counts.timed();
    let whole_ms = counts.file_time_ms();
    let free_wait_ms = counts.up.times.free_wait_ms + counts.down.times.free_wait_ms;
    let enough_files = timed >= words::ENOUGH_FILES;
    vec![
        Rule::over(
            words::VERDICT_STOPPED,
            counts.stops as f64,
            (words::STOPS_TO_LOOK_AT - 1) as f64,
            words::UNIT_COUNT,
            true,
        ),
        Rule::over(
            words::VERDICT_NEEDS_YOU,
            open.held_profiles as f64,
            0.0,
            words::UNIT_COUNT,
            true,
        ),
        Rule {
            code: words::VERDICT_DID_NOT_RUN,
            value: (ran_ms / 1_000) as f64,
            limit: 0.0,
            unit: words::UNIT_SECONDS,
            enough: true,
            hit: ran_ms == 0,
            proved: true,
        },
        Rule::over(
            words::VERDICT_FILES_STUCK,
            open.failures as f64,
            0.0,
            words::UNIT_COUNT,
            true,
        ),
        Rule::over(
            words::VERDICT_SLOWER_THAN_NEEDED,
            percent(free_wait_ms, whole_ms),
            words::FREE_WAIT_PERCENT,
            words::UNIT_PERCENT,
            enough_files && free_wait_ms > words::FREE_WAIT_MILLIS * timed,
        )
        .not_proved_yet(),
        Rule::over(
            words::VERDICT_CLOUD_REFUSES,
            percent(requests.refused, requests.sent),
            words::REFUSED_PERCENT,
            words::UNIT_PERCENT,
            enough_requests,
        ),
        Rule::over(
            words::VERDICT_BAD_CONNECTION,
            percent(requests.unanswered, requests.sent),
            words::UNANSWERED_PERCENT,
            words::UNIT_PERCENT,
            enough_requests,
        ),
        // One locked file has many tries and says nothing about the others.
        Rule::over(
            words::VERDICT_MANY_RETRIES,
            percent(counts.part_ms(Part::Retrying), whole_ms),
            words::RETRYING_PERCENT,
            words::UNIT_PERCENT,
            enough_files && counts.failed_tries >= timed,
        ),
        Rule::over(
            words::VERDICT_PROCESSOR,
            processor_percent(usage.idle_processor_ms, usage.idle_ms, cores),
            words::IDLE_PROCESSOR_PERCENT,
            words::UNIT_PERCENT,
            usage.idle_ms >= words::ENOUGH_SAMPLE_SECONDS * 1_000,
        ),
        Rule::over(
            words::VERDICT_PROCESSOR,
            percent(usage.processor_over, usage.processor_samples),
            words::PROCESSOR_SAMPLES_PERCENT,
            words::UNIT_PERCENT,
            usage.processor_samples >= words::ENOUGH_SAMPLE_SECONDS,
        ),
        Rule::over(
            words::VERDICT_MEMORY,
            percent(usage.memory_over, usage.memory_samples),
            words::MEMORY_SAMPLES_PERCENT,
            words::UNIT_PERCENT,
            usage.memory_samples >= words::ENOUGH_SAMPLE_SECONDS,
        ),
        // A rate below the limit is the fault here, so the rule looks at
        // the share that was left unused: none, with nothing to compare.
        Rule::over(
            words::VERDICT_SLOW_BYTES,
            percent(
                usage.allowed_bytes.saturating_sub(usage.moved_bytes),
                usage.allowed_bytes,
            ),
            100.0 - words::SLOW_BYTES_PERCENT,
            words::UNIT_PERCENT,
            usage.moved_bytes >= words::ENOUGH_MOVED_BYTES && usage.allowed_bytes > 0,
        )
        .not_proved_yet(),
        Rule::over(
            words::VERDICT_PAUSED,
            f64::from(u8::from(open.paused)),
            0.0,
            words::UNIT_COUNT,
            true,
        ),
        Rule {
            code: words::VERDICT_RAN_LITTLE,
            value: one_decimal(percent(ran_ms, long_ms)),
            limit: words::ENOUGH_OF_THE_RANGE_PERCENT,
            unit: words::UNIT_PERCENT,
            enough: long_ms > 0,
            hit: long_ms > 0 && percent(ran_ms, long_ms) < words::ENOUGH_OF_THE_RANGE_PERCENT,
            proved: true,
        },
        Rule {
            code: words::VERDICT_TOO_LITTLE,
            value: counted_files as f64,
            limit: words::ENOUGH_FILES as f64,
            unit: words::UNIT_COUNT,
            enough: true,
            hit: counted_files < words::ENOUGH_FILES
                && counted_ms < words::ENOUGH_RUN_SECONDS * 1_000,
            proved: true,
        },
        Rule::over(
            words::VERDICT_HELD_BACK,
            percent(counts.part_ms(Part::Slowed), whole_ms),
            words::HELD_BACK_PERCENT,
            words::UNIT_PERCENT,
            timed > 0 && counts.slowed_ms.iter().any(|millis| *millis > 0),
        ),
    ]
}

fn first_hit(rules: &[Rule]) -> Option<&Rule> {
    rules.iter().find(|rule| rule.hit && rule.proved)
}

fn action_text(code: &str) -> &'static str {
    match code {
        words::ACTION_WAIT => {
            "There is nothing to do. When this comes every day, use fewer apps with this cloud at the same time."
        }
        words::ACTION_OPEN_STATUS => "Look at the status of Vapor.",
        words::ACTION_OPEN_FILES => "Look at the files that could not be synced.",
        words::ACTION_CHECK_CONNECTION => "Look at your connection.",
        words::ACTION_CHANGE_LIMITS => {
            "There is nothing to do. You can change the limits in the settings."
        }
        _ => "Share the statistics: this can be a fault of Vapor.",
    }
}

fn most_of(slowed_ms: &[u64; 10]) -> Option<SlowCause> {
    SlowCause::ALL
        .into_iter()
        .filter(|cause| slowed_ms[*cause as usize] > 0)
        .max_by_key(|cause| slowed_ms[*cause as usize])
}

fn percent(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        return 0.0;
    }
    part as f64 * 100.0 / whole as f64
}

/// The share of the processor of the device, all its cores together, as
/// the limit of the user counts it.
fn processor_percent(processor_ms: u64, ran_ms: u64, cores: u64) -> f64 {
    percent(processor_ms, ran_ms.saturating_mul(cores.max(1)))
}

fn one_decimal(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn tenths(value: f64) -> Number {
    Number::Real(one_decimal(value))
}

fn seconds(millis: u64) -> Number {
    tenths(millis as f64 / 1_000.0)
}

fn refused(counts: &Counts) -> Option<Number> {
    let requests = counts.all_requests();
    (requests.sent > 0).then(|| tenths(percent(requests.refused, requests.sent)))
}

fn memory(counts: &Counts) -> Option<Number> {
    counts
        .usage
        .memory_sum_bytes
        .checked_div(counts.usage.memory_samples)
        .map(Number::Whole)
}

/// The median, cut by the share of each part in the whole time, so that
/// the parts add up to the number on the page. `poll` belongs to the other
/// direction.
fn speed_parts(times: &Times) -> Vec<PartValue> {
    let (Some(median), whole) = (times.at_share(0.5), times.whole_ms()) else {
        return Vec::new();
    };
    if whole == 0 {
        return Vec::new();
    }
    let median = (median as f64 / 100.0).round() as u64;
    let mut parts: Vec<(Part, u64)> = Part::ALL
        .into_iter()
        .filter(|part| *part != Part::Poll)
        .map(|part| {
            let share = times.parts_ms[part as usize] as f64 / whole as f64;
            (part, (median as f64 * share).floor() as u64)
        })
        .collect();
    let left = median.saturating_sub(parts.iter().map(|(_, tenths)| tenths).sum());
    if let Some((_, largest)) = parts.iter_mut().max_by_key(|(_, tenths)| *tenths) {
        *largest += left;
    }
    parts
        .into_iter()
        .map(|(part, value)| PartValue {
            id: part.wire_name(),
            value: Number::Real(value as f64 / 10.0),
        })
        .collect()
}

/// The time of each part for one file on average.
fn average_parts(times: &Times) -> Vec<PartValue> {
    let files = times.files();
    if files == 0 {
        return Vec::new();
    }
    let mut parts: Vec<PartValue> = Part::ALL
        .into_iter()
        .map(|part| PartValue {
            id: part.wire_name(),
            value: seconds(times.parts_ms[part as usize] / files),
        })
        .collect();
    parts.push(PartValue {
        id: words::PART_FREE_WAIT,
        value: seconds(times.free_wait_ms / files),
    });
    parts
}

fn points_of<T>(
    steps: &[Counts],
    from_ms: u64,
    step_ms: u64,
    value: impl Fn(&Counts) -> T,
) -> Vec<Point<T>> {
    steps
        .iter()
        .enumerate()
        .map(|(step, counts)| Point {
            at: from_ms + step as u64 * step_ms,
            value: value(counts),
        })
        .collect()
}

/// A number as JSON shows it: a count and a size with no decimals.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Number {
    Whole(u64),
    Real(f64),
}

impl Number {
    fn whole(self) -> u64 {
        match self {
            Self::Whole(value) => value,
            Self::Real(value) => value as u64,
        }
    }

    pub fn as_f64(self) -> f64 {
        match self {
            Self::Whole(value) => value as f64,
            Self::Real(value) => value,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Point<T> {
    /// The begin of the step, in milliseconds since the Unix epoch.
    pub at: u64,
    pub value: T,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StatePoint {
    pub at: u64,
    pub state: &'static str,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PartValue {
    pub id: &'static str,
    pub value: Number,
}

/// What a page of statistics shows for one range.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub schema_version: u32,
    pub range: &'static str,
    pub from: u64,
    pub to: u64,
    /// Whether Vapor runs now.
    pub running: bool,
    pub running_seconds: u64,
    pub files: FilesAnswer,
    pub verdict: Verdict,
    pub answers: Vec<Answer>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesAnswer {
    pub value: u64,
    pub added: u64,
    /// The files that moved are in it.
    pub changed: u64,
    pub removed: u64,
    pub step_seconds: u64,
    pub series: Vec<Point<Option<Number>>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Verdict {
    pub state: &'static str,
    pub code: &'static str,
    /// The answer that the verdict is about.
    pub answer: Option<&'static str>,
    pub values: BTreeMap<&'static str, Value>,
    /// For a surface with no words of its own.
    pub text: String,
    pub action: Option<Action>,
    pub step_seconds: u64,
    pub series: Vec<StatePoint>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Action {
    pub code: &'static str,
    pub text: &'static str,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    pub id: &'static str,
    pub state: &'static str,
    pub value: Option<Number>,
    pub unit: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<Number>,
    pub step_seconds: u64,
    /// A point with no value: nothing was measured then.
    pub series: Vec<Point<Option<Number>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parts: Option<Vec<PartValue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub second: Option<Second>,
    /// The slowest file, where the answer has one: `null` with no file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slowest: Option<Option<Number>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Second {
    pub id: &'static str,
    pub value: Option<Number>,
    pub unit: &'static str,
    pub series: Vec<Point<Option<Number>>>,
}

/// The numbers behind a [`Summary`].
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Detail {
    pub range: &'static str,
    pub files_synced: u64,
    pub files_timed: u64,
    /// The files with no time: a scan found them, or they changed while
    /// Vapor did not run.
    pub files_not_seen_live: u64,
    pub device_to_cloud: TimesDetail,
    pub cloud_to_device: TimesDetail,
    /// The median by class of size.
    pub device_to_cloud_by_size: Vec<Option<Number>>,
    pub moved_kbps: Option<u64>,
    pub allowed_kbps: Option<u64>,
    pub processor_percent: Option<Number>,
    pub idle_processor_percent: Option<Number>,
    pub memory_average_bytes: Option<Number>,
    pub memory_most_bytes: Option<u64>,
    pub failed_tries: u64,
    pub refused_tries: u64,
    pub unanswered_tries: u64,
    pub failed_for_good: u64,
    pub open_failures: u64,
    pub held_profiles: u64,
    pub queued: u64,
    /// How long the oldest piece of work is where it is.
    pub oldest_wait_seconds: Option<u64>,
    pub conflicts: u64,
    pub lost_events: u64,
    pub paused_seconds: u64,
    pub starts: u64,
    pub stops: u64,
    pub requests: Vec<RequestsDetail>,
    /// What the count itself took.
    pub own_cost_millis: u64,
    pub rules: Vec<Rule>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimesDetail {
    pub files: u64,
    pub median: Option<Number>,
    pub nine_of_ten: Option<Number>,
    pub slowest: Option<Number>,
    /// For one file on average.
    pub parts: Vec<PartValue>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RequestsDetail {
    pub kind: &'static str,
    pub sent: u64,
    pub refused: u64,
    pub failed: u64,
    pub unanswered: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOON: u64 = 20_000 * DAY_MS + 12 * HOUR_MS;

    fn now() -> Now {
        Now {
            now_ms: NOON + 10 * 60_000,
            cores: 10,
            processor_limit_percent: 15,
            memory_limit_bytes: Some(4_000_000_000),
            ..Now::default()
        }
    }

    fn row(profile: &str, began_ms: u64, counts: Counts) -> Row {
        Row {
            profile: profile.to_string(),
            span_seconds: words::HOUR_SPAN_SECONDS,
            began_ms,
            counts,
        }
    }

    /// The parts of a file that took `seconds`, all of it in `part`.
    fn all_in(part: Part, millis: u64) -> [u64; 7] {
        let mut parts = [0; 7];
        parts[part as usize] = millis;
        parts
    }

    /// An hour in which nothing is wrong: `files` files of three seconds,
    /// each with a kilobyte.
    fn good_hour(files: u64) -> Counts {
        let mut counts = Counts {
            ran_ms: HOUR_MS,
            ..Counts::default()
        };
        counts.up.added = files;
        counts.up.bytes = files * 1_000;
        for _ in 0..files {
            counts
                .up
                .times
                .record([1_000, 0, 200, 0, 0, 800, 1_000], 0, Some(1_000));
        }
        counts
    }

    /// The verdict over one profile and the daemon, each with one hour.
    fn verdict_of(counts: Counts, now: Now) -> Verdict {
        let daemon = Counts {
            ran_ms: counts.ran_ms,
            slowed_ms: counts.slowed_ms,
            usage: Usage {
                ran_ms: counts.ran_ms,
                ..counts.usage.clone()
            },
            stops: counts.stops,
            ..Counts::default()
        };
        let profile = Counts {
            usage: Usage::default(),
            stops: 0,
            ..counts
        };
        let rows = [
            row("default", NOON, profile),
            row(words::WHOLE_DAEMON, NOON, daemon),
        ];
        Period::of(Range::Today, &rows, None, now).summary().verdict
    }

    #[test]
    fn a_good_day_is_well_and_the_first_minutes_say_nothing_yet() {
        let verdict = verdict_of(good_hour(words::ENOUGH_FILES), now());
        assert_eq!((verdict.state, verdict.code), ("healthy", "all-well"));

        let verdict = verdict_of(good_hour(words::ENOUGH_FILES - 1), now());
        assert_eq!((verdict.state, verdict.code), ("learning", "too-little"));
        assert_eq!(verdict.values["files"], words::ENOUGH_FILES - 1);

        // A day of work says enough, also with few files.
        let mut quiet = good_hour(1);
        quiet.ran_ms = words::ENOUGH_RUN_SECONDS * 1_000;
        assert_eq!(verdict_of(quiet, now()).code, "all-well");
    }

    #[test]
    fn each_rule_hits_right_above_its_limit_and_not_at_it() {
        type Change = fn(&mut Counts, &mut Now);
        let cases: [(&str, Change, Change); 8] = [
            (
                "stopped-by-itself",
                |counts, _| counts.stops = 1,
                |counts, _| counts.stops = 2,
            ),
            (
                "files-stuck",
                |_, now| now.open.failures = 0,
                |_, now| now.open.failures = 1,
            ),
            (
                "cloud-refuses",
                |counts, _| counts.requests[0] = [1_000, 50, 0, 0].into(),
                |counts, _| counts.requests[0] = [1_000, 51, 0, 0].into(),
            ),
            (
                "bad-connection",
                |counts, _| counts.requests[3] = [1_000, 0, 50, 50].into(),
                |counts, _| counts.requests[3] = [1_000, 0, 51, 51].into(),
            ),
            (
                "too-much-processor",
                |counts, _| {
                    counts.usage.idle_ms = HOUR_MS;
                    counts.usage.idle_processor_ms = HOUR_MS / 10;
                },
                |counts, _| {
                    counts.usage.idle_ms = HOUR_MS;
                    counts.usage.idle_processor_ms = HOUR_MS / 10 + 100;
                },
            ),
            (
                "too-much-processor",
                |counts, _| {
                    counts.usage.processor_samples = 10_000;
                    counts.usage.processor_over = 1_000;
                },
                |counts, _| {
                    counts.usage.processor_samples = 10_000;
                    counts.usage.processor_over = 1_001;
                },
            ),
            (
                "too-much-memory",
                |counts, _| {
                    counts.usage.memory_samples = 10_000;
                    counts.usage.memory_over = 500;
                },
                |counts, _| {
                    counts.usage.memory_samples = 10_000;
                    counts.usage.memory_over = 501;
                },
            ),
            (
                "held-back",
                |counts, _| {
                    counts.slowed_ms[SlowCause::Battery as usize] = 60_000;
                    counts.up.times = Times::default();
                    for _ in 0..20 {
                        counts.up.times.record([500, 0, 0, 500, 0, 0, 0], 0, None);
                    }
                },
                |counts, _| {
                    counts.slowed_ms[SlowCause::Battery as usize] = 60_000;
                    counts.up.times = Times::default();
                    for _ in 0..20 {
                        counts.up.times.record([499, 0, 0, 501, 0, 0, 0], 0, None);
                    }
                },
            ),
        ];
        for (code, at_the_limit, above) in cases {
            let (mut counts, mut at) = (good_hour(100), now());
            at_the_limit(&mut counts, &mut at);
            assert_eq!(verdict_of(counts, at).code, "all-well", "{code}");

            let (mut counts, mut at) = (good_hour(100), now());
            above(&mut counts, &mut at);
            let verdict = verdict_of(counts, at);
            assert_eq!(verdict.code, code);
            assert_ne!(verdict.text, "Vapor is doing well.", "{code}");
            // A battery has no setting.
            assert_eq!(verdict.action.is_some(), code != "held-back", "{code}");
            let state = if code == "held-back" {
                "healthy"
            } else {
                "look"
            };
            assert_eq!(verdict.state, state, "{code}");
        }
    }

    #[test]
    fn a_file_that_fails_since_last_week_is_open_today() {
        let counts = good_hour(30);
        let open = |tries: u64, open_failures| {
            let counts = Counts {
                failed_tries: tries,
                ..counts.clone()
            };
            let mut now = now();
            now.open.failures = open_failures;
            let rows = [
                row("default", NOON, counts),
                row(words::WHOLE_DAEMON, NOON, good_hour(0)),
            ];
            let troubles = Period::of(Range::Today, &rows, None, now)
                .summary()
                .answers
                .swap_remove(4);
            let parts = troubles.parts.expect("parts");
            let parts: Vec<u64> = parts.iter().map(|part| part.value.whole()).collect();
            (troubles.state, troubles.value, parts)
        };
        assert_eq!(open(4, 0), ("good", Some(Number::Whole(4)), vec![4, 0, 0]));
        assert_eq!(open(4, 1), ("look", Some(Number::Whole(4)), vec![4, 1, 0]));
        assert_eq!(open(0, 1), ("look", Some(Number::Whole(0)), vec![0, 1, 0]));
    }

    /// Other programs were busy for hours with nothing to sync, and the cloud
    /// held twenty files for a minute.
    #[test]
    fn the_cause_is_the_one_that_the_files_waited_for() {
        let mut counts = good_hour(0);
        counts.up.added = 20;
        for _ in 0..20 {
            counts
                .up
                .times
                .record(all_in(Part::Slowed, 50_000), 0, None);
        }
        counts.slowed_ms[SlowCause::BusyDevice as usize] = 7_200_000;
        counts.slowed_ms[SlowCause::CloudLimit as usize] = 60_000;
        counts.files_slowed_ms[SlowCause::CloudLimit as usize] = 1_000_000;
        counts.files_slowed_ms[SlowCause::BusyDevice as usize] = 5_000;
        let verdict = verdict_of(counts.clone(), now());
        assert_eq!(verdict.values["cause"], "cloud-limit");
        assert_eq!(verdict.values["seconds"], 60);
        assert!(
            verdict
                .text
                .ends_with("because the cloud asked for fewer requests.")
        );

        counts.files_slowed_ms = Default::default();
        let verdict = verdict_of(counts, now());
        assert_eq!(verdict.values["cause"], "busy-device");
    }

    #[test]
    fn a_time_with_nothing_to_judge_is_neither_good_nor_bad() {
        // Vapor stopped yesterday.
        let rows = [
            row(words::WHOLE_DAEMON, NOON - DAY_MS, good_hour(0)),
            row("default", NOON - DAY_MS, good_hour(50)),
        ];
        let summary = Period::of(Range::Today, &rows, None, now()).summary();
        assert_eq!(
            (summary.verdict.state, summary.verdict.code, summary.running),
            ("none", "did-not-run", false)
        );

        // An hour of a week does not speak for the week.
        let summary = Period::of(Range::Week, &rows, None, now()).summary();
        assert_eq!(
            (summary.verdict.state, summary.verdict.code),
            ("none", "ran-little")
        );
        assert_eq!(
            summary.verdict.text,
            "Vapor ran for 1 h in the last 7 days."
        );

        // A pause is what the user asked for.
        let mut paused = now();
        paused.open.paused = true;
        let verdict = verdict_of(good_hour(50), paused);
        assert_eq!((verdict.state, verdict.code), ("none", "paused"));
    }

    #[test]
    fn a_fault_of_the_first_hour_is_no_beginning() {
        let mut counts = good_hour(2);
        counts.stops = 10;
        assert_eq!(verdict_of(counts, now()).code, "stopped-by-itself");
        let mut held = now();
        held.open.held_profiles = 1;
        let verdict = verdict_of(good_hour(2), held);
        assert_eq!((verdict.state, verdict.code), ("look", "needs-you"));
        assert_eq!(verdict.text, "One profile waits for you.");
        // A first sync has no file with a time, and is no beginning either.
        let mut first_sync = good_hour(0);
        first_sync.up.added = 10_000;
        assert_eq!(verdict_of(first_sync, now()).code, "all-well");
    }

    /// Each run ends before its first minute is over, so no time that it ran
    /// is in the file.
    #[test]
    fn a_crash_loop_in_the_first_minute_is_no_day_without_a_run() {
        let counts = Counts {
            stops: 4,
            starts: 5,
            ..Counts::default()
        };
        let rows = [row(words::WHOLE_DAEMON, NOON, counts)];
        let verdict = Period::of(Range::Today, &rows, None, now())
            .summary()
            .verdict;
        assert_eq!((verdict.state, verdict.code), ("look", "stopped-by-itself"));
        assert_eq!(verdict.series.last().map(|point| point.state), Some("look"));
    }

    /// The daemon runs, and one profile stands still or is new.
    #[test]
    fn a_profile_that_stands_still_is_no_vapor_that_did_not_run() {
        let mut daemon = good_hour(0);
        daemon.usage.ran_ms = HOUR_MS;
        let rows = [row(words::WHOLE_DAEMON, NOON, daemon)];
        let mut held = now();
        held.open.held_profiles = 1;
        let of = |range, now| {
            Period::of(range, &rows, Some("work"), now)
                .summary()
                .verdict
        };
        assert_eq!(of(Range::Today, held).code, "needs-you");
        assert_ne!(of(Range::Today, now()).code, "did-not-run");
    }

    #[test]
    fn a_range_is_judged_from_two_percent_of_it_on() {
        let long_ms = now().now_ms - 20_000 * DAY_MS;
        for (ran_ms, code) in [
            (long_ms / 50 - 1_000, "ran-little"),
            (long_ms / 50 + 1_000, "all-well"),
        ] {
            let mut counts = good_hour(30);
            counts.ran_ms = ran_ms;
            assert_eq!(verdict_of(counts, now()).code, code);
        }
    }

    /// The sentence names the cause of most tries, when Vapor knows it.
    #[test]
    fn many_tries_that_failed_are_told_and_one_locked_file_is_not() {
        let mut counts = good_hour(0);
        counts.up.added = 40;
        for _ in 0..40 {
            counts
                .up
                .times
                .record(all_in(Part::Retrying, 300_000), 0, None);
        }
        counts.failed_tries = 100;
        for (refused, unanswered, cause, action) in [
            (50, 50, None, "share"),
            (51, 49, Some("cloud-limit"), "wait"),
            (0, 51, Some("connection"), "check-connection"),
        ] {
            counts.refused_tries = refused;
            counts.unanswered_tries = unanswered;
            let verdict = verdict_of(counts.clone(), now());
            assert_eq!((verdict.state, verdict.code), ("look", "many-retries"));
            assert_eq!(verdict.values.get("cause").and_then(Value::as_str), cause);
            assert_eq!(verdict.action.map(|action| action.code), Some(action));
        }

        let mut locked = good_hour(30);
        locked
            .up
            .times
            .record(all_in(Part::Retrying, 1_200_000), 0, None);
        locked.failed_tries = 10;
        assert_eq!(verdict_of(locked, now()).code, "all-well");
    }

    /// In India midnight is at 18:30 UTC, inside a row.
    #[test]
    fn the_first_half_hour_of_a_day_is_not_empty_in_a_zone_with_a_half_hour() {
        let offset = 5 * HOUR_MS + HOUR_MS / 2;
        let midnight = 20_000 * DAY_MS - offset;
        let now = Now {
            now_ms: midnight + 10 * 60_000,
            utc_offset_ms: offset as i64,
            ..now()
        };
        let row = row(words::WHOLE_DAEMON, midnight - HOUR_MS / 2, good_hour(0));
        let summary = Period::of(Range::Today, &[row], None, now).summary();
        assert_eq!(summary.from, midnight);
        assert_ne!(summary.verdict.code, "did-not-run");
    }

    #[test]
    fn one_hour_alone_can_show_a_fault() {
        let mut counts = good_hour(30);
        counts.usage.memory_samples = 3_500;
        counts.usage.memory_over = 3_000;
        let verdict = verdict_of(counts, now());
        assert_eq!(verdict.code, "too-much-memory");
        assert_eq!(verdict.series.last().map(|point| point.state), Some("look"));
    }

    #[test]
    fn a_share_of_few_requests_says_nothing() {
        let mut counts = good_hour(100);
        counts.requests[0] = [words::ENOUGH_REQUESTS - 1, 100, 0, 0].into();
        assert_eq!(verdict_of(counts, now()).code, "all-well");
    }

    #[test]
    fn the_rule_that_matters_most_gives_the_verdict() {
        let mut counts = good_hour(100);
        counts.requests[0] = [1_000, 500, 0, 0].into();
        counts.stops = 2;
        assert_eq!(verdict_of(counts.clone(), now()).code, "stopped-by-itself");
        counts.stops = 0;
        let mut now = now();
        now.open.failures = 3;
        assert_eq!(verdict_of(counts, now).code, "files-stuck");
    }

    #[test]
    fn a_rule_whose_limit_is_not_proved_is_in_the_detail_only() {
        let mut counts = good_hour(0);
        counts.up.added = 100;
        for _ in 0..100 {
            counts
                .up
                .times
                .record(all_in(Part::Waiting, 60_000), 60_000, None);
        }
        counts.usage.moving_ms = 1_000_000;
        counts.usage.moved_bytes = words::ENOUGH_MOVED_BYTES;
        counts.usage.allowed_bytes = words::ENOUGH_MOVED_BYTES * 4;
        let rows = [row("default", NOON, counts.clone())];
        let period = Period::of(Range::Today, &rows, Some("default"), now());
        assert_eq!(period.summary().verdict.code, "all-well");

        let rows = [
            row(words::WHOLE_DAEMON, NOON, counts.clone()),
            row("default", NOON, Counts::default()),
        ];
        let period = Period::of(Range::Today, &rows, None, now());
        assert_eq!(period.summary().verdict.code, "all-well");
        let detail = period.detail();
        for code in ["slower-than-needed", "slow-bytes"] {
            let rule = detail.rules.iter().find(|rule| rule.code == code);
            let rule = rule.expect("the rule is told");
            assert!(rule.hit && !rule.proved, "{rule:?}");
        }
    }

    #[test]
    fn a_day_begins_at_midnight_of_the_device() {
        // Two hours before UTC: the day began at 22:00 UTC.
        let now = Now {
            utc_offset_ms: 2 * HOUR_MS as i64,
            ..now()
        };
        let midnight = 20_000 * DAY_MS - 2 * HOUR_MS;
        let rows = [
            row("default", midnight - HOUR_MS, good_hour(5)),
            row("default", midnight, good_hour(7)),
            row("default", NOON, good_hour(11)),
        ];
        let summary = Period::of(Range::Today, &rows, None, now).summary();
        assert_eq!(summary.from, midnight);
        assert_eq!(summary.files.value, 18);
        // One point for each hour, up to the one that runs: 00:00 to 14:00.
        assert_eq!(summary.files.series.len(), 15);
        assert_eq!(summary.files.series[0].value, Some(Number::Whole(7)));
        assert_eq!(summary.files.series[14].value, Some(Number::Whole(11)));
    }

    #[test]
    fn a_week_has_a_point_for_each_quarter_and_the_day_for_what_adds_up() {
        let rows: Vec<Row> = (0..40)
            .map(|day| row("default", NOON - day * DAY_MS, good_hour(30)))
            .collect();
        let summary = Period::of(Range::Week, &rows, None, now()).summary();
        assert_eq!(summary.files.value, 7 * 30);
        assert_eq!(summary.files.series.len(), 7);
        assert_eq!(summary.verdict.series.len(), 7);
        let points: Vec<(&str, usize, u64)> = summary
            .answers
            .iter()
            .map(|answer| (answer.id, answer.series.len(), answer.step_seconds))
            .collect();
        // Noon is in the third quarter of the day.
        assert_eq!(
            points,
            [
                ("speed", 27, 21_600),
                ("data", 7, 86_400),
                ("impact", 27, 21_600),
                ("slowed", 27, 21_600),
                ("troubles", 27, 21_600),
                ("requests", 0, 21_600),
            ]
        );
        let summary = Period::of(Range::Month, &rows, None, now()).summary();
        assert_eq!(summary.files.value, 30 * 30);
        assert_eq!(summary.answers[0].series.len(), 30);
    }

    #[test]
    fn an_hour_in_which_vapor_did_not_run_has_no_state() {
        let rows = [
            row(words::WHOLE_DAEMON, NOON, good_hour(0)),
            row(words::WHOLE_DAEMON, NOON - 2 * HOUR_MS, {
                let mut counts = good_hour(0);
                counts.stops = 2;
                counts
            }),
        ];
        let many = row("default", NOON - 5 * DAY_MS, good_hour(30));
        let with_history: Vec<Row> = rows.iter().cloned().chain([many]).collect();
        let summary = Period::of(Range::Today, &with_history, None, now()).summary();
        let series = summary.verdict.series;
        assert_eq!(
            series[10..].iter().map(|p| p.state).collect::<Vec<_>>(),
            ["look", "none", "good"]
        );
    }

    #[test]
    fn a_profile_alone_has_its_own_files_and_the_processor_of_the_daemon() {
        let mut daemon = good_hour(0);
        daemon.usage.processor_samples = 3_600;
        daemon.usage.processor_ms = HOUR_MS / 2;
        daemon.usage.ran_ms = HOUR_MS;
        daemon.slowed_ms[SlowCause::InUse as usize] = 9_000;
        // Somebody turned the profile on in the middle of the hour.
        let mut one = good_hour(30);
        one.ran_ms = HOUR_MS / 2;
        one.slowed_ms[SlowCause::CloudLimit as usize] = 4_000;
        let rows = [
            row(words::WHOLE_DAEMON, NOON, daemon),
            row("one", NOON, one),
            row("two", NOON, good_hour(50)),
        ];
        let of = |profile| Period::of(Range::Today, &rows, profile, now()).summary();
        let all = of(None);
        assert_eq!((all.files.value, all.running_seconds), (80, 3_600));
        assert_eq!(all.answers[3].value, Some(Number::Whole(9)));
        let one = of(Some("one"));
        assert_eq!((one.files.value, one.running_seconds), (30, 1_800));
        assert_eq!(one.answers[3].value, Some(Number::Whole(4)));
        // Half of one core of ten.
        assert_eq!(one.answers[2].value, Some(Number::Real(5.0)));
    }

    #[test]
    fn the_parts_of_the_speed_add_up_to_it() {
        let mut counts = good_hour(0);
        for millis in [700, 1_300, 2_900, 3_100, 41_000] {
            let third = millis / 3;
            counts
                .up
                .times
                .record([third, 0, third, 7, 0, 0, millis - 2 * third - 7], 0, None);
        }
        let rows = [row("default", NOON, counts)];
        let speed = Period::of(Range::Today, &rows, None, now())
            .summary()
            .answers
            .swap_remove(0);
        let sum: f64 = speed
            .parts
            .expect("parts")
            .iter()
            .map(|part| part.value.as_f64())
            .sum();
        let median = speed.value.expect("a median").as_f64();
        assert!((sum - median).abs() < 0.001, "{sum} {median}");
        // The third of five files, in the step from 2 to 3 seconds.
        assert!((2.0..=3.0).contains(&median), "{median}");
        assert_eq!(speed.slowest, Some(Some(Number::Real(41.0))));
    }

    #[test]
    fn a_row_holds_only_what_is_not_zero() {
        assert_eq!(
            serde_json::to_string(&Counts::default()).expect("json"),
            "{}"
        );
        let counts = good_hour(3);
        let text = serde_json::to_string(&counts).expect("json");
        assert!(text.len() < 200, "{text}");
        let read: Counts = serde_json::from_str(&text).expect("counts");
        assert_eq!(read, counts);
    }
}
