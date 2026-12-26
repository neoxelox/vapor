//! The requests of a run on Google Drive, minute by minute of each
//! phase: the quota units and the rate-limited answers of the daemon
//! and of the driver.
//!
//! The daemon's counts come from `vapor status --json`, read every
//! [`READ_EVERY`]. The driver counts its own requests as they go, and
//! the same reads put them in a minute. So the figure of a minute is
//! exact to one read on both sides: what was sent between two reads is
//! in the minute of the later one, and all that the check at the end of
//! a phase sends is in the last minute. Only the driver's figure decides
//! the violation.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use vapor_e2e::drive_quota;
use vapor_ipc::protocol::StatusResponse;
use vapor_providers::{RequestCount, RequestKind};

use crate::Failure;
use crate::model::Violation;

/// How often the driver reads the counts.
pub const READ_EVERY: Duration = Duration::from_secs(10);

/// The units in a minute above which the driver alone is a violation: a
/// quarter of what one user of the project may use. The daemon has no
/// cap.
pub const DRIVER_UNITS_PER_MINUTE: u64 = drive_quota::UNITS_PER_USER_PER_MINUTE / 4;

/// The requests of one side in one minute.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MinuteRequests {
    pub units: u64,
    /// The requests that Drive refused for its rate limit or its quota.
    pub rate_limited: u64,
    /// The requests sent, by kind.
    pub sent: BTreeMap<String, u64>,
}

impl MinuteRequests {
    fn add(&mut self, counts: &[RequestCount]) {
        self.units += drive_quota::units(counts);
        for count in counts {
            self.rate_limited += count.rate_limited;
            *self
                .sent
                .entry(count.kind.wire_name().to_string())
                .or_default() += count.sent;
        }
    }
}

/// One minute of a phase on Google Drive.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RequestMinute {
    /// From the start of the phase: 0 is its first minute. The last
    /// minute of a phase can be short.
    pub minute: u32,
    pub daemon: MinuteRequests,
    pub driver: MinuteRequests,
    /// The daemon started again in this minute: what its old process
    /// sent after its last read is not in `daemon`.
    pub daemon_lower_bound: bool,
    /// The route to Google was cut in this minute. A request that
    /// never reached Google counts as sent, and costs no quota.
    pub network_cut: bool,
}

/// What one read of the counts saw.
pub struct Read {
    pub at: Instant,
    /// The process of the daemon and its counts, or `None` when the
    /// daemon did not answer.
    pub daemon: Option<(u32, Vec<RequestCount>)>,
    pub driver: Vec<RequestCount>,
    /// The route to Google was cut at some time since the last read.
    pub network_cut: bool,
}

/// The reads of a run, and the minutes of the phase that runs.
#[derive(Default)]
pub struct RequestMinutes {
    daemon_last: Option<(u32, Vec<RequestCount>)>,
    driver_last: Vec<RequestCount>,
    phase: Option<(Instant, Vec<RequestMinute>)>,
    last_read: Option<Instant>,
}

impl RequestMinutes {
    /// Whether a read is due at `now`.
    pub fn due(&self, now: Instant) -> bool {
        self.phase.is_some()
            && self
                .last_read
                .is_none_or(|last| now.duration_since(last) >= READ_EVERY)
    }

    /// Starts the minutes of a phase. What was sent before `read` is in
    /// no minute.
    pub fn begin_phase(&mut self, read: Read) {
        let started = read.at;
        self.phase = None;
        self.take(read);
        self.phase = Some((started, Vec::new()));
    }

    /// Adds what was sent since the last read to the minute of the
    /// phase that holds `read.at`.
    pub fn read(&mut self, read: Read) {
        self.take(read);
    }

    /// Ends the minutes of the phase with a last read.
    pub fn end_phase(&mut self, read: Read) -> Vec<RequestMinute> {
        self.take(read);
        self.phase
            .take()
            .map(|(_, minutes)| minutes)
            .unwrap_or_default()
    }

    fn take(&mut self, read: Read) {
        self.last_read = Some(read.at);
        let (daemon, restarted) = match (&self.daemon_last, &read.daemon) {
            (_, None) => (Vec::new(), false),
            (Some((last_pid, last)), Some((pid, now))) if last_pid == pid => {
                (difference(last, now), false)
            }
            // A new process counts from zero: all that it sent is new.
            (Some(_), Some((_, now))) => (now.clone(), true),
            (None, Some(_)) => (Vec::new(), false),
        };
        if read.daemon.is_some() {
            self.daemon_last = read.daemon;
        }
        let driver = difference(&self.driver_last, &read.driver);
        self.driver_last = read.driver;
        let Some((started, minutes)) = self.phase.as_mut() else {
            return;
        };
        let minute = (read.at.saturating_duration_since(*started).as_secs() / 60) as u32;
        if minutes.last().is_none_or(|last| last.minute < minute) {
            minutes.push(RequestMinute {
                minute,
                daemon: MinuteRequests::default(),
                driver: MinuteRequests::default(),
                daemon_lower_bound: false,
                network_cut: false,
            });
        }
        let row = minutes.last_mut().expect("a minute");
        row.daemon.add(&daemon);
        row.driver.add(&driver);
        row.daemon_lower_bound |= restarted;
        row.network_cut |= read.network_cut;
    }
}

/// What was sent between two reads of one process.
fn difference(before: &[RequestCount], now: &[RequestCount]) -> Vec<RequestCount> {
    now.iter()
        .map(|count| {
            let earlier = before.iter().find(|earlier| earlier.kind == count.kind);
            RequestCount {
                kind: count.kind,
                sent: count
                    .sent
                    .saturating_sub(earlier.map_or(0, |earlier| earlier.sent)),
                rate_limited: count
                    .rate_limited
                    .saturating_sub(earlier.map_or(0, |earlier| earlier.rate_limited)),
                failed: count
                    .failed
                    .saturating_sub(earlier.map_or(0, |earlier| earlier.failed)),
                unanswered: count
                    .unanswered
                    .saturating_sub(earlier.map_or(0, |earlier| earlier.unanswered)),
            }
        })
        .collect()
}

/// The counts of every profile in a status of the daemon, by kind.
pub fn daemon_counts(status: &StatusResponse) -> Result<Vec<RequestCount>, Failure> {
    let mut by_kind: BTreeMap<usize, RequestCount> = BTreeMap::new();
    for count in status.profiles.iter().flat_map(|profile| &profile.requests) {
        let kind = drive_quota::kind_named(&count.kind).ok_or_else(|| {
            Failure::new(format!(
                "vapor status names a kind of request that this tool does not know: {}",
                count.kind
            ))
        })?;
        let index = RequestKind::ALL
            .iter()
            .position(|known| *known == kind)
            .expect("a kind of ALL");
        let total = by_kind.entry(index).or_insert(RequestCount {
            kind,
            sent: 0,
            rate_limited: 0,
            failed: 0,
            // The status counts them among the failed ones.
            unanswered: 0,
        });
        total.sent += count.sent;
        total.rate_limited += count.rate_limited;
        total.failed += count.failed;
    }
    Ok(by_kind.into_values().collect())
}

/// The minutes in which the driver alone used more than
/// [`DRIVER_UNITS_PER_MINUTE`].
pub fn violations(minutes: &[RequestMinute]) -> Vec<Violation> {
    minutes
        .iter()
        .filter(|minute| minute.driver.units > DRIVER_UNITS_PER_MINUTE)
        .map(|minute| Violation {
            kind: "request-budget".to_string(),
            path: String::new(),
            detail: format!(
                "the driver used {} quota units in minute {} of the phase, more than {} \
                 (a quarter of the {} that one user may use in a minute)",
                minute.driver.units,
                minute.minute,
                DRIVER_UNITS_PER_MINUTE,
                drive_quota::UNITS_PER_USER_PER_MINUTE
            ),
        })
        .collect()
}

/// The busiest minute of one side, for the console.
pub fn busiest(
    minutes: &[RequestMinute],
    side: impl Fn(&RequestMinute) -> &MinuteRequests,
) -> Option<&RequestMinute> {
    minutes.iter().max_by_key(|minute| side(minute).units)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(list: u64, download: u64, rate_limited: u64) -> Vec<RequestCount> {
        vec![
            RequestCount {
                kind: RequestKind::List,
                sent: list,
                rate_limited,
                failed: 0,
                unanswered: 0,
            },
            RequestCount {
                kind: RequestKind::Download,
                sent: download,
                rate_limited: 0,
                failed: 0,
                unanswered: 0,
            },
        ]
    }

    fn read(
        at: Instant,
        daemon: Option<(u32, Vec<RequestCount>)>,
        driver: Vec<RequestCount>,
    ) -> Read {
        Read {
            at,
            daemon,
            driver,
            network_cut: false,
        }
    }

    #[test]
    fn each_minute_holds_what_was_sent_since_the_read_before() {
        let start = Instant::now();
        let mut minutes = RequestMinutes::default();
        minutes.begin_phase(read(start, Some((7, counts(4, 0, 0))), counts(1, 0, 0)));
        minutes.read(read(
            start + Duration::from_secs(30),
            Some((7, counts(6, 1, 1))),
            counts(3, 0, 0),
        ));
        let at_70 = start + Duration::from_secs(70);
        minutes.read(read(at_70, Some((7, counts(7, 1, 1))), counts(3, 0, 0)));
        let rows = minutes.end_phase(read(
            at_70 + Duration::from_secs(5),
            Some((7, counts(7, 1, 1))),
            counts(5, 0, 0),
        ));

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].minute, 0);
        assert_eq!(rows[0].daemon.units, 2 * 100 + 200);
        assert_eq!(rows[0].daemon.rate_limited, 1);
        assert_eq!(rows[0].daemon.sent["list"], 2);
        assert_eq!(rows[0].driver.units, 200);
        assert_eq!(rows[1].minute, 1);
        assert_eq!(rows[1].daemon.units, 100);
        assert_eq!(rows[1].driver.units, 200);
        assert!(!rows[1].daemon_lower_bound);
    }

    #[test]
    fn a_new_daemon_counts_from_zero_and_marks_its_minute_a_lower_bound() {
        let start = Instant::now();
        let mut minutes = RequestMinutes::default();
        minutes.begin_phase(read(start, Some((7, counts(40, 0, 0))), Vec::new()));
        // The daemon crashed and did not answer, then a new one ran.
        minutes.read(read(start + Duration::from_secs(10), None, Vec::new()));
        let rows = minutes.end_phase(read(
            start + Duration::from_secs(20),
            Some((8, counts(3, 0, 0))),
            Vec::new(),
        ));

        assert_eq!(rows[0].daemon.units, 300);
        assert!(rows[0].daemon_lower_bound);
    }

    #[test]
    fn only_a_minute_of_the_driver_above_a_quarter_of_the_limit_is_a_violation() {
        let start = Instant::now();
        let lists = DRIVER_UNITS_PER_MINUTE / 100;
        let mut minutes = RequestMinutes::default();
        minutes.begin_phase(read(start, None, Vec::new()));
        // At the limit, and a daemon far above it: no violation.
        minutes.read(read(
            start + Duration::from_secs(10),
            Some((7, Vec::new())),
            counts(lists, 0, 0),
        ));
        minutes.read(read(
            start + Duration::from_secs(20),
            Some((7, counts(10_000, 0, 0))),
            counts(lists, 0, 0),
        ));
        // One request more in the next minute's read goes over.
        let rows = minutes.end_phase(read(
            start + Duration::from_secs(60),
            Some((7, counts(10_000, 0, 0))),
            counts(2 * lists + 1, 1, 0),
        ));

        assert_eq!(rows[0].driver.units, lists * 100);
        assert!(rows[0].daemon.units > DRIVER_UNITS_PER_MINUTE);
        let found = violations(&rows);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].detail.contains("minute 1"), "{}", found[0].detail);
    }
}
