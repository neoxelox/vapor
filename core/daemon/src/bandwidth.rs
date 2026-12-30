//! The bandwidth ceiling: a share of the link, and the measurement of
//! the link it is a share of.
//!
//! `resourceLimits.bandwidthPercent` is a share of what the link can
//! carry, so the daemon has to know that figure. It never assumes one.
//! Each direction starts from the speed the OS reports for the network
//! interface, which is an upper bound (a fast LAN can sit behind a slow
//! uplink). From the first transfer on the daemon measures. A step that
//! ran without the limiter moved its bytes at the speed of the link:
//! the highest rate such a step reached in the last minutes is the
//! capacity. A step that the limiter sized is short, and most of the
//! time of a short step is the round trip to the provider, so it reads
//! low: it can raise the estimate and never lowers it. So from time to
//! time one step runs without the limiter as a probe, sized to last
//! about a second on the link as it was last measured. A faster link
//! gives a higher rate with no setting to change.
//!
//! One slow moment gives a number that is far too low, and under a low
//! number every step is too small to show it. Two things end that. A
//! new number is checked again after half a minute, and only a number
//! that comes again waits longer for the next check. And small files,
//! which never measure the link alone, are measured together. Whatever
//! moves two times as fast as the number proves it wrong, and its rate is
//! the number until the next probe.
//!
//! Uploads and downloads have a token bucket each, because the two
//! directions of a link seldom carry the same.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vapor_providers::BandwidthShaper;
use vapor_shared::constants;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransferDirection {
    Upload,
    Download,
}

/// What the rate of one transfer step says about the link.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StepReading {
    /// The step ran without the limiter and did nothing but move bytes:
    /// its rate is the link's.
    Link,
    /// As `Link`, for the step that ran without the limiter to check the
    /// number.
    Probe,
    /// The step that checks the number also finished the transfer.
    ProbeAtLeast,
    /// The step read something else, such as the copy that the transfer
    /// replaces: it says nothing about the link.
    Nothing,
    /// The limiter sized the step, or the step also finished the
    /// transfer (a last request, a commit): its rate is a lower bound.
    AtLeast,
}

/// How a step that may run without the limiter checks the number.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Probe {
    /// The step is large enough to measure the link.
    Alone,
    /// The step is small and counts together with other small ones.
    Together,
}

const SHORTEST_SAMPLE: Duration =
    Duration::from_millis(constants::engine::LINK_CAPACITY_SAMPLE_MIN_MILLIS);

/// When the number of one direction is checked again: soon after a new
/// number, and later each time it comes again.
#[derive(Debug)]
struct NextCheck {
    last_at: Option<Instant>,
    wait: Duration,
}

impl Default for NextCheck {
    fn default() -> Self {
        Self {
            last_at: None,
            wait: Self::FIRST,
        }
    }
}

impl NextCheck {
    const FIRST: Duration =
        Duration::from_secs(constants::engine::LINK_CAPACITY_FIRST_CHECK_SECONDS);
    const LONGEST: Duration = Duration::from_secs(constants::engine::LINK_CAPACITY_WINDOW_SECONDS);

    fn take(&mut self, now: Instant) -> bool {
        let is_due = self
            .last_at
            .is_none_or(|at| now.saturating_duration_since(at) >= self.wait);
        if is_due {
            self.last_at = Some(now);
        }
        is_due
    }

    /// The check gave the same number.
    fn came_again(&mut self) {
        self.wait = (self.wait * 2).min(Self::LONGEST);
    }

    /// A number that is new since `now`.
    fn of_a_new_number(now: Instant) -> Self {
        Self {
            last_at: Some(now),
            wait: Self::FIRST,
        }
    }

    /// As if this check was the one that `other` made at `now`.
    fn follow(&mut self, other: &Self, now: Instant) {
        self.last_at = Some(now);
        self.wait = other.wait;
    }
}

/// What one direction of the link is known to carry.
#[derive(Debug, Default)]
struct DirectionEstimate {
    /// Rates of the steps large enough to measure, newest last, in
    /// bytes per second.
    samples: VecDeque<(Instant, u64)>,
    /// The last capacity the samples gave, kept after they age out.
    last_measured: Option<u64>,
    /// What the last probe read. The capacity can be higher: it is the
    /// highest rate of the window.
    last_probe: Option<u64>,
    next_probe: NextCheck,
    /// What old copies read since they last used a probe up.
    old_copies: u64,
    /// Small steps that run without the limiter, measured as one.
    together: Option<Together>,
    next_together: NextCheck,
    moved: Moved,
    /// The end of the last step, or of the last wait, that `moved` counts.
    moved_until: Option<Instant>,
}

#[derive(Debug)]
struct Together {
    /// Their time is all that passes from here to the end of the last one.
    /// A pause between two of them makes the rate lower, and a rate that is
    /// too low proves nothing.
    began: Instant,
    /// What the steps to come may move without the limiter.
    left: u64,
    moved: u64,
}

/// What moved in one direction since the start of the daemon.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Moved {
    pub bytes: u64,
    /// The time in which steps ran or waited for the limit. Steps next to
    /// each other count one time.
    pub time: Duration,
}

impl DirectionEstimate {
    fn count(&mut self, bytes: u64, elapsed: Duration, now: Instant) {
        let alone = self
            .moved_until
            .map_or(elapsed, |until| now.saturating_duration_since(until));
        self.moved.bytes += bytes;
        self.moved.time += elapsed.min(alone);
        self.moved_until = self.moved_until.max(Some(now));
    }

    /// How many bytes one probe may move: a second on the link as it was
    /// last measured, so the round trip to the provider is a small part of
    /// what the probe times. A slow link gives the probe up to four
    /// seconds for the same reason. A link that is slower still pays with
    /// the least that measures it.
    fn probe_bytes(&mut self, os_reported: Option<u64>, now: Instant) -> u64 {
        use constants::engine::{LINK_CAPACITY_PROBE_BYTES, LINK_CAPACITY_PROBE_MIN_BYTES};
        self.last_probe
            .or_else(|| self.measured(now))
            .or(os_reported)
            .map_or(u64::MAX, |rate| {
                rate.saturating_mul(4)
                    .clamp(LINK_CAPACITY_PROBE_MIN_BYTES, LINK_CAPACITY_PROBE_BYTES)
                    .max(rate)
            })
    }

    fn measured(&mut self, now: Instant) -> Option<u64> {
        self.fresh_capacity(now).or(self.last_measured)
    }

    fn push(&mut self, rate: u64, now: Instant) {
        self.samples.push_back((now, rate));
        if self.samples.len() > constants::engine::LINK_CAPACITY_SAMPLES_MAX {
            self.samples.pop_front();
        }
        self.last_measured = self.fresh_capacity(now);
    }

    /// Whether `rate`, which the link carries at least, proves the number
    /// wrong. It is the number then, and the next step that can measures
    /// the link.
    fn is_proved_wrong_by(&mut self, rate: u64, now: Instant) -> bool {
        let is_wrong = self
            .measured(now)
            .is_some_and(|measured| rate >= measured.saturating_mul(2));
        if is_wrong {
            self.push(rate, now);
            self.last_probe = None;
            self.next_probe = NextCheck::default();
            self.next_together = NextCheck::of_a_new_number(now);
        }
        is_wrong
    }

    fn prune(&mut self, now: Instant) {
        let window = Duration::from_secs(constants::engine::LINK_CAPACITY_WINDOW_SECONDS);
        while self
            .samples
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) > window)
        {
            self.samples.pop_front();
        }
    }

    fn fresh_capacity(&mut self, now: Instant) -> Option<u64> {
        self.prune(now);
        self.samples.iter().map(|(_, rate)| *rate).max()
    }
}

#[derive(Debug, Default)]
struct LinkState {
    upload: DirectionEstimate,
    download: DirectionEstimate,
    /// Interface speed from the OS, in bytes per second.
    os_reported: Option<u64>,
    /// A capacity fixed from outside (the static throttle inputs of the
    /// test harnesses): nothing is measured and nothing is probed.
    pinned: Option<u64>,
    /// Bytes moved by recent steps in both directions, for the usage
    /// figure in the status.
    moved: VecDeque<(Instant, u64)>,
}

impl LinkState {
    fn direction(&mut self, direction: TransferDirection) -> &mut DirectionEstimate {
        match direction {
            TransferDirection::Upload => &mut self.upload,
            TransferDirection::Download => &mut self.download,
        }
    }
}

/// The daemon-wide bandwidth state every transfer step consults: the
/// two token buckets and the capacity estimate that sets their rates.
#[derive(Debug)]
pub struct TransferBandwidth {
    upload: Mutex<BandwidthShaper>,
    download: Mutex<BandwidthShaper>,
    link: Mutex<LinkState>,
}

impl Default for TransferBandwidth {
    fn default() -> Self {
        Self {
            upload: Mutex::new(BandwidthShaper::unlimited()),
            download: Mutex::new(BandwidthShaper::unlimited()),
            link: Mutex::new(LinkState::default()),
        }
    }
}

impl TransferBandwidth {
    pub fn shaper(
        &self,
        direction: TransferDirection,
    ) -> std::sync::MutexGuard<'_, BandwidthShaper> {
        let shaper = match direction {
            TransferDirection::Upload => &self.upload,
            TransferDirection::Download => &self.download,
        };
        shaper
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn link(&self) -> std::sync::MutexGuard<'_, LinkState> {
        self.link
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The interface speed the OS reports, or `None` when it reports
    /// none. Used until the first measurement of a direction.
    pub fn set_os_reported_kbps(&self, kbps: Option<u32>) {
        self.link().os_reported = kbps.map(kbps_to_bytes_per_second);
    }

    /// Fixes the capacity: no measurement, no probe. For harnesses
    /// that need the same rate on every host.
    pub fn pin_capacity_kbps(&self, kbps: u32) {
        self.link().pinned = Some(kbps_to_bytes_per_second(kbps));
    }

    /// What the link carries in `direction`, in bytes per second: the
    /// pinned figure, else the highest measured rate of the last
    /// minutes, else the last measurement, else the OS figure. `None`
    /// when nothing is known yet: the first transfer then runs with no
    /// limit and is the first measurement.
    pub fn capacity_bytes_per_second(
        &self,
        direction: TransferDirection,
        now: Instant,
    ) -> Option<u64> {
        let mut link = self.link();
        if let Some(pinned) = link.pinned {
            return Some(pinned);
        }
        let os_reported = link.os_reported;
        let estimate = link.direction(direction);
        if let Some(fresh) = estimate.fresh_capacity(now) {
            estimate.last_measured = Some(fresh);
        }
        estimate.last_measured.or(os_reported)
    }

    /// Sets each bucket to `percent` of its direction's capacity. A
    /// direction with no known capacity has no limit.
    pub fn apply_ceiling(&self, percent: u8, now: Instant) {
        for direction in [TransferDirection::Upload, TransferDirection::Download] {
            let rate = self
                .capacity_bytes_per_second(direction, now)
                .map(|capacity| (capacity * u64::from(percent) / 100).max(1));
            self.shaper(direction).set_rate(rate);
        }
    }

    /// Whether the next step in `direction`, of `step_bytes` at most, may
    /// run without the limiter to check the number, and how many bytes it
    /// may move then. A step that is too small to measure the link leaves
    /// the probe to one that can, and joins the small steps that are
    /// measured together.
    pub fn take_probe(
        &self,
        direction: TransferDirection,
        step_bytes: u64,
        now: Instant,
    ) -> Option<(Probe, u64)> {
        let mut link = self.link();
        if link.pinned.is_some() {
            return None;
        }
        let os_reported = link.os_reported;
        let estimate = link.direction(direction);
        if step_bytes >= constants::engine::LINK_CAPACITY_SAMPLE_MIN_BYTES {
            return estimate.next_probe.take(now).then(|| {
                let most = estimate.probe_bytes(os_reported, now);
                (Probe::Alone, step_bytes.min(most))
            });
        }
        // With no number there is nothing to prove wrong.
        estimate.measured(now)?;
        if estimate.next_together.take(now) {
            estimate.together = Some(Together {
                began: now,
                left: constants::engine::LINK_CAPACITY_SAMPLE_MIN_BYTES,
                moved: 0,
            });
        }
        let together = estimate.together.as_mut().filter(|all| all.left > 0)?;
        together.left = together.left.saturating_sub(step_bytes);
        Some((Probe::Together, step_bytes))
    }

    /// The end of a small step that [`Self::take_probe`] let run without
    /// the limiter. When enough of them moved, their common rate says
    /// whether the number is wrong. It says no more: most of the time of a
    /// small step is its request.
    pub fn record_together(
        &self,
        direction: TransferDirection,
        bytes: u64,
        started: Instant,
        now: Instant,
    ) {
        let mut link = self.link();
        let estimate = link.direction(direction);
        // A step that began before them is a slow one of the time before.
        let Some(together) = (estimate.together.as_mut()).filter(|all| all.began <= started) else {
            return;
        };
        together.moved += bytes;
        if together.moved < constants::engine::LINK_CAPACITY_SAMPLE_MIN_BYTES {
            return;
        }
        let elapsed = now.saturating_duration_since(together.began);
        let rate = rate_of(together.moved, elapsed.max(SHORTEST_SAMPLE));
        estimate.together = None;
        if !estimate.is_proved_wrong_by(rate, now) {
            estimate.next_together.came_again();
        }
    }

    /// The step that took the probe alone measured nothing, and the next one
    /// can have it. `of_an_old_copy` is what it read of a copy in the cloud
    /// that the transfer replaces. The bucket pays for such a read later. A
    /// large copy that was read with no limit to its end would leave a debt
    /// that stops every other transfer for minutes. So after some megabytes
    /// the probe is used up.
    pub fn give_back_probe(&self, direction: TransferDirection, of_an_old_copy: u64) {
        let mut link = self.link();
        let estimate = link.direction(direction);
        estimate.old_copies += of_an_old_copy;
        if estimate.old_copies >= constants::engine::LINK_CAPACITY_OLD_COPIES_BYTES {
            estimate.old_copies = 0;
        } else {
            estimate.next_probe.last_at = None;
        }
    }

    /// Records one finished transfer step. A step that moved enough
    /// bytes over enough time says something about the link: its rate
    /// is the link's, or a lower bound of it (see [`StepReading`]).
    pub fn record_step(
        &self,
        direction: TransferDirection,
        bytes: u64,
        elapsed: Duration,
        now: Instant,
        reading: StepReading,
    ) {
        let mut link = self.link();
        if bytes == 0 {
            return;
        }
        link.direction(direction).count(bytes, elapsed, now);
        link.moved.push_back((now, bytes));
        let usage_window = Duration::from_secs(constants::engine::BANDWIDTH_USAGE_WINDOW_SECONDS);
        while link
            .moved
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) > usage_window)
        {
            link.moved.pop_front();
        }
        if link.pinned.is_some() || bytes < constants::engine::LINK_CAPACITY_SAMPLE_MIN_BYTES {
            return;
        }
        let os_reported = link.os_reported;
        let estimate = link.direction(direction);
        let (rate, reading) = if elapsed >= SHORTEST_SAMPLE {
            (rate_of(bytes, elapsed), reading)
        } else {
            // Too short to measure. A probe still says that the link is no
            // slower than this, or a fast disk would keep a low number for
            // good. The bytes can be in the memory of the system and not on a
            // disk of the network, so it says no more than the OS does. With
            // nothing known, that is no number to begin with.
            let is_probe = matches!(reading, StepReading::Probe | StepReading::ProbeAtLeast);
            if !is_probe || estimate.measured(now).or(os_reported).is_none() {
                return;
            }
            let rate = rate_of(bytes, SHORTEST_SAMPLE);
            let rate = os_reported.map_or(rate, |most| rate.min(most));
            (rate, StepReading::ProbeAtLeast)
        };
        match reading {
            StepReading::Nothing => return,
            StepReading::Link => {}
            StepReading::Probe => {
                match estimate.last_probe.replace(rate) {
                    // Far more than the number that this probe was sized
                    // for: a larger one reads the link better.
                    Some(last) if last <= rate / 2 => estimate.next_probe = NextCheck::default(),
                    Some(last) if last / 2 < rate => estimate.next_probe.came_again(),
                    _ => estimate.next_probe = NextCheck::of_a_new_number(now),
                }
                // The tail of a large file is a small step. It does not
                // check again what the file itself just checked.
                estimate.next_together.follow(&estimate.next_probe, now);
            }
            StepReading::AtLeast | StepReading::ProbeAtLeast => {
                // A lower bound says something only when it is above what
                // is known. Kept otherwise, it would become the estimate
                // when the real measurements age out, and the ceiling, a
                // share of the estimate, would fall step by step.
                if estimate.is_proved_wrong_by(rate, now) {
                    return;
                }
                let measured = estimate.measured(now);
                if reading == StepReading::ProbeAtLeast && measured.is_some() {
                    estimate.next_probe.came_again();
                }
                if estimate.last_probe.is_some_and(|last| last <= rate / 2) {
                    // The last probe fell into a slow moment. Its reading must
                    // not be all that is left when the better ones are old.
                    estimate.last_probe = Some(rate);
                    estimate.push(rate, now);
                    return;
                }
                if measured.or(os_reported).is_some_and(|known| rate <= known) {
                    return;
                }
            }
        }
        estimate.push(rate, now);
    }

    /// A transfer in `direction` waits until its bucket has bytes again.
    /// The limit allows its rate over the steps and their waits together.
    pub fn record_wait(&self, direction: TransferDirection, wait: Duration, now: Instant) {
        self.link().direction(direction).count(0, wait, now + wait);
    }

    /// What moved in `direction` since the start of the daemon.
    pub fn moved(&self, direction: TransferDirection) -> Moved {
        self.link().direction(direction).moved
    }

    /// What the daemon moved over the last seconds, both directions
    /// together, in kbit/s.
    pub fn used_kbps(&self, now: Instant) -> u64 {
        let link = self.link();
        let window = Duration::from_secs(constants::engine::BANDWIDTH_USAGE_WINDOW_SECONDS);
        let bytes: u64 = link
            .moved
            .iter()
            .filter(|(at, _)| now.saturating_duration_since(*at) <= window)
            .map(|(_, bytes)| *bytes)
            .sum();
        bytes * 8 / 1_000 / window.as_secs().max(1)
    }
}

fn rate_of(bytes: u64, elapsed: Duration) -> u64 {
    ((bytes as f64 / elapsed.as_secs_f64()) as u64).max(1)
}

fn kbps_to_bytes_per_second(kbps: u32) -> u64 {
    u64::from(kbps) * 1_000 / 8
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn steps_next_to_each_other_count_their_time_once() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        let step = |bytes, from_ms: u64, to_ms: u64| {
            bandwidth.record_step(
                TransferDirection::Upload,
                bytes,
                Duration::from_millis(to_ms - from_ms),
                t0 + Duration::from_millis(to_ms),
                StepReading::Link,
            );
        };
        step(100, 0, 1_000);
        step(100, 500, 1_500);
        // Nothing ran for a while.
        step(100, 9_000, 9_200);
        let moved = bandwidth.moved(TransferDirection::Upload);
        assert_eq!(moved.bytes, 300);
        assert_eq!(moved.time, Duration::from_millis(1_700));

        // A wait for the limit counts, and so does no step in it.
        bandwidth.record_wait(
            TransferDirection::Upload,
            Duration::from_millis(800),
            t0 + Duration::from_millis(9_200),
        );
        step(100, 9_300, 9_500);
        step(100, 10_000, 10_100);
        let moved = bandwidth.moved(TransferDirection::Upload);
        assert_eq!(moved.bytes, 500);
        assert_eq!(moved.time, Duration::from_millis(2_600));
        assert_eq!(
            bandwidth.moved(TransferDirection::Download),
            Moved::default()
        );
    }

    #[test]
    fn nothing_known_means_no_limit_and_the_first_step_measures() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        assert_eq!(
            bandwidth.capacity_bytes_per_second(TransferDirection::Upload, t0),
            None
        );
        bandwidth.apply_ceiling(25, t0);
        assert_eq!(bandwidth.shaper(TransferDirection::Upload).rate(), None);

        // 4 MiB in one second: the link carries 4 MiB each second.
        bandwidth.record_step(
            TransferDirection::Upload,
            4 * MIB,
            Duration::from_secs(1),
            t0,
            StepReading::Link,
        );
        assert_eq!(
            bandwidth.capacity_bytes_per_second(TransferDirection::Upload, t0),
            Some(4 * MIB)
        );
        bandwidth.apply_ceiling(25, t0);
        assert_eq!(
            bandwidth.shaper(TransferDirection::Upload).rate(),
            Some(MIB)
        );
        // The other direction was not measured and has no OS figure.
        assert_eq!(bandwidth.shaper(TransferDirection::Download).rate(), None);
    }

    #[test]
    fn the_os_figure_is_the_start_and_a_measurement_replaces_it() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        // 1 Gbit/s Ethernet behind a 20 Mbit/s uplink.
        bandwidth.set_os_reported_kbps(Some(1_000_000));
        assert_eq!(
            bandwidth.capacity_bytes_per_second(TransferDirection::Upload, t0),
            Some(125_000_000)
        );
        bandwidth.record_step(
            TransferDirection::Upload,
            5 * MIB,
            Duration::from_secs(2),
            t0,
            StepReading::Link,
        );
        assert_eq!(
            bandwidth.capacity_bytes_per_second(TransferDirection::Upload, t0),
            Some(5 * MIB / 2),
            "the measured uplink, not the interface speed"
        );
        assert_eq!(
            bandwidth.capacity_bytes_per_second(TransferDirection::Download, t0),
            Some(125_000_000),
            "an unmeasured direction keeps the OS figure"
        );
    }

    #[test]
    fn capacity_is_the_highest_rate_of_the_window_and_follows_a_faster_link() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        let window = Duration::from_secs(constants::engine::LINK_CAPACITY_WINDOW_SECONDS);
        for (offset, rate) in [(0, 2 * MIB), (10, 6 * MIB), (20, 3 * MIB)] {
            bandwidth.record_step(
                TransferDirection::Download,
                rate,
                Duration::from_secs(1),
                t0 + Duration::from_secs(offset),
                StepReading::Link,
            );
        }
        let at = t0 + Duration::from_secs(30);
        assert_eq!(
            bandwidth.capacity_bytes_per_second(TransferDirection::Download, at),
            Some(6 * MIB)
        );

        // The fast sample ages out; the device moved to a slower link.
        let later = t0 + Duration::from_secs(15) + window;
        assert_eq!(
            bandwidth.capacity_bytes_per_second(TransferDirection::Download, later),
            Some(3 * MIB)
        );
        // A faster link shows up with the next step.
        bandwidth.record_step(
            TransferDirection::Download,
            40 * MIB,
            Duration::from_secs(1),
            later,
            StepReading::Link,
        );
        assert_eq!(
            bandwidth.capacity_bytes_per_second(TransferDirection::Download, later),
            Some(40 * MIB)
        );
    }

    #[test]
    fn steps_too_small_or_too_short_are_not_measurements() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        bandwidth.record_step(
            TransferDirection::Upload,
            4_096,
            Duration::from_secs(1),
            t0,
            StepReading::Link,
        );
        bandwidth.record_step(
            TransferDirection::Upload,
            8 * MIB,
            Duration::from_micros(200),
            t0,
            StepReading::Link,
        );
        assert_eq!(
            bandwidth.capacity_bytes_per_second(TransferDirection::Upload, t0),
            None
        );
    }

    const LARGE: u64 = 8 * MIB;
    const SMALL: u64 = 7_000;

    fn probe_reads(bandwidth: &TransferBandwidth, rate: u64, now: Instant) {
        bandwidth.record_step(
            TransferDirection::Upload,
            10 * rate,
            Duration::from_secs(10),
            now,
            StepReading::Probe,
        );
    }

    /// The seconds after `t0` at which a step may check the number, when
    /// each check reads `rate`.
    fn checks_within(
        bandwidth: &TransferBandwidth,
        rate: u64,
        t0: Instant,
        seconds: std::ops::Range<u64>,
    ) -> Vec<u64> {
        seconds
            .filter(|second| {
                let now = t0 + Duration::from_secs(*second);
                let checks = bandwidth
                    .take_probe(TransferDirection::Upload, LARGE, now)
                    .is_some();
                if checks {
                    probe_reads(bandwidth, rate, now);
                }
                checks
            })
            .collect()
    }

    #[test]
    fn a_new_number_is_checked_soon_and_one_that_comes_again_later() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        assert_eq!(
            checks_within(&bandwidth, 2 * MIB, t0, 0..1_200),
            [0, 30, 90, 210, 450, 750, 1_050],
            "the wait doubles up to the window"
        );
        // Another network: the number is a new one again.
        assert_eq!(
            checks_within(&bandwidth, MIB / 4, t0, 1_200..1_700),
            [1_350, 1_380, 1_440, 1_560]
        );
        assert_eq!(
            checks_within(&bandwidth, 40 * MIB, t0, 1_700..2_000),
            [1_800, 1_801, 1_861, 1_981],
            "a number that is far higher is checked at once"
        );
    }

    #[test]
    fn one_step_checks_the_number_and_the_others_keep_to_the_bucket() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        let takes = |direction, now| bandwidth.take_probe(direction, LARGE, now).is_some();
        assert!(takes(TransferDirection::Upload, t0), "nothing measured yet");
        assert!(!takes(TransferDirection::Upload, t0));
        assert!(takes(TransferDirection::Download, t0));
    }

    #[test]
    fn a_step_too_small_to_measure_leaves_the_check_to_one_that_can() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        probe_reads(&bandwidth, 50_000, t0);
        let later = t0 + Duration::from_secs(60);
        for _ in 0..100 {
            let probe = bandwidth.take_probe(TransferDirection::Upload, SMALL, later);
            assert_ne!(probe.map(|(probe, _)| probe), Some(Probe::Alone));
        }
        assert_eq!(
            bandwidth.take_probe(TransferDirection::Upload, LARGE, later),
            Some((
                Probe::Alone,
                constants::engine::LINK_CAPACITY_PROBE_MIN_BYTES
            ))
        );
    }

    /// Sends `files` small files, each in `millis`, `next_to_each_other` at
    /// one time, and says how many of them went without the limiter.
    fn small_files(
        bandwidth: &TransferBandwidth,
        files: u32,
        next_to_each_other: u32,
        millis: u64,
        at: Instant,
    ) -> u32 {
        let elapsed = Duration::from_millis(millis);
        let mut free = 0;
        for round in 0..files / next_to_each_other {
            let now = at + elapsed * round;
            let probes: Vec<_> = (0..next_to_each_other)
                .filter_map(|_| bandwidth.take_probe(TransferDirection::Upload, SMALL, now))
                .collect();
            for probe in probes {
                assert_eq!(probe, (Probe::Together, SMALL));
                free += 1;
                bandwidth.record_together(TransferDirection::Upload, SMALL, now, now + elapsed);
            }
        }
        free
    }

    #[test]
    fn small_files_together_prove_a_low_number_wrong() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        let number = |now| bandwidth.capacity_bytes_per_second(TransferDirection::Upload, now);
        bandwidth.set_os_reported_kbps(Some(1_000_000));
        probe_reads(&bandwidth, 50_000, t0);

        // One alone moves 14 KB a second, ten next to each other 140 KB.
        let soon = t0 + Duration::from_secs(27);
        assert_eq!(small_files(&bandwidth, 40, 10, 500, soon), 0);
        let later = t0 + Duration::from_secs(31);
        assert_eq!(small_files(&bandwidth, 40, 1, 500, later), 19);
        assert_eq!(
            number(later),
            Some(50_000),
            "one after another prove nothing"
        );
        let later = later + Duration::from_secs(61);
        small_files(&bandwidth, 40, 10, 500, later);
        assert_eq!(number(later), Some(133_000), "what they moved in a second");
        assert!(
            bandwidth
                .take_probe(TransferDirection::Upload, LARGE, later)
                .is_some(),
            "the next large step measures the link"
        );
    }

    #[test]
    fn small_files_prove_only_what_they_moved_next_to_each_other() {
        let upload = TransferDirection::Upload;
        let at = |t0: Instant, seconds| t0 + Duration::from_secs(seconds);
        let half = constants::engine::LINK_CAPACITY_SAMPLE_MIN_BYTES / 2;
        let takes = |bandwidth: &TransferBandwidth, now| {
            bandwidth.take_probe(upload, half, now) == Some((Probe::Together, half))
        };

        // One short step in the middle of a long one: three seconds in all.
        let (bandwidth, t0) = (TransferBandwidth::default(), Instant::now());
        probe_reads(&bandwidth, 25_000, t0);
        assert!(takes(&bandwidth, at(t0, 40)) && takes(&bandwidth, at(t0, 41)));
        bandwidth.record_together(upload, half, at(t0, 41), at(t0, 42));
        bandwidth.record_together(upload, half, at(t0, 40), at(t0, 43));
        assert_eq!(
            bandwidth.capacity_bytes_per_second(upload, at(t0, 43)),
            Some(25_000)
        );

        // A step that is slower than the wait for the next check.
        let (bandwidth, t0) = (TransferBandwidth::default(), Instant::now());
        probe_reads(&bandwidth, 25_000, t0);
        assert!(takes(&bandwidth, at(t0, 40)) && takes(&bandwidth, at(t0, 80)));
        bandwidth.record_together(upload, half, at(t0, 40), at(t0, 81));
        bandwidth.record_together(upload, half, at(t0, 80), at(t0, 82));
        assert_eq!(
            bandwidth.capacity_bytes_per_second(upload, at(t0, 82)),
            Some(25_000)
        );

        // In no time at all: no more than what 10 ms would say.
        let (bandwidth, t0) = (TransferBandwidth::default(), Instant::now());
        probe_reads(&bandwidth, 25_000, t0);
        let now = at(t0, 40);
        assert!(takes(&bandwidth, now) && takes(&bandwidth, now) && !takes(&bandwidth, now));
        bandwidth.record_together(upload, half, now, now);
        bandwidth.record_together(upload, half, now, now);
        assert_eq!(
            bandwidth.capacity_bytes_per_second(upload, now),
            Some(200 * half)
        );
    }

    #[test]
    fn a_number_that_was_proved_wrong_is_checked_soon_again() {
        let upload = TransferDirection::Upload;
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        let at = |seconds| t0 + Duration::from_secs(seconds);
        let at_least = |rate: u64, seconds, reading| {
            bandwidth.record_step(upload, rate, Duration::from_secs(1), at(seconds), reading);
        };
        let checks = |seconds| bandwidth.take_probe(upload, LARGE, at(seconds)).is_some();

        // The first number, from a step that also ended its file.
        assert!(checks(0));
        at_least(200_000, 0, StepReading::ProbeAtLeast);
        assert!(!checks(29) && checks(30));
        at_least(200_000, 30, StepReading::ProbeAtLeast);
        assert!(!checks(89) && checks(90));
        at_least(MIB, 90, StepReading::ProbeAtLeast);
        assert!(checks(91), "five times as much: at once");
        at_least(MIB, 91, StepReading::ProbeAtLeast);
        assert!(!checks(150) && checks(151));

        // Small files that agreed two times wait for two minutes, and after
        // a proof for half a minute.
        let bandwidth = TransferBandwidth::default();
        probe_reads(&bandwidth, 50_000, t0);
        let slow = |seconds| small_files(&bandwidth, 20, 20, 3_000, at(seconds));
        assert!(slow(30) > 0 && slow(90) > 0 && slow(209) == 0);
        assert!(small_files(&bandwidth, 20, 20, 500, at(210)) > 0);
        assert_eq!(slow(239), 0);
        assert!(slow(241) > 0);
    }

    #[test]
    fn a_probe_on_a_link_that_became_slow_is_followed_by_a_small_one() {
        let upload = TransferDirection::Upload;
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        let may_move = |now| {
            let took = bandwidth.take_probe(upload, LARGE, now);
            took.map(|(_, may_move)| may_move)
        };
        probe_reads(&bandwidth, 4 * MIB, t0);
        let later = t0 + Duration::from_secs(30);
        assert_eq!(may_move(later), Some(4 * MIB));
        probe_reads(&bandwidth, 100_000, later);
        let number = bandwidth.capacity_bytes_per_second(upload, later);
        assert_eq!(number, Some(4 * MIB), "still the highest of the window");
        assert_eq!(may_move(later + Duration::from_secs(30)), Some(400_000));
    }

    #[test]
    fn a_probe_that_is_given_back_is_there_for_the_next_step() {
        let bandwidth = TransferBandwidth::default();
        let now = Instant::now();
        let takes = |direction| bandwidth.take_probe(direction, LARGE, now).is_some();
        assert!(takes(TransferDirection::Upload) && takes(TransferDirection::Download));
        bandwidth.give_back_probe(TransferDirection::Upload, 0);
        assert!(!takes(TransferDirection::Download));
        assert!(takes(TransferDirection::Upload) && !takes(TransferDirection::Upload));

        // A large copy that is read before it is replaced: eight steps of a
        // megabyte use the probe up, and then the count begins again.
        for _ in 0..2 {
            for _ in 0..7 {
                bandwidth.give_back_probe(TransferDirection::Upload, MIB);
                assert!(takes(TransferDirection::Upload));
            }
            bandwidth.give_back_probe(TransferDirection::Upload, MIB);
            assert!(!takes(TransferDirection::Upload));
            bandwidth.give_back_probe(TransferDirection::Upload, 0);
            assert!(takes(TransferDirection::Upload));
        }
    }

    #[test]
    fn a_slow_moment_does_not_come_back_when_the_good_reading_is_old() {
        let upload = TransferDirection::Upload;
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        let at = |seconds| t0 + Duration::from_secs(seconds);
        probe_reads(&bandwidth, 10 * MIB, t0);
        probe_reads(&bandwidth, 100_000, at(30));
        // Files that end in one step give lower bounds only.
        let second = Duration::from_secs(1);
        bandwidth.record_step(upload, 6 * MIB, second, at(60), StepReading::ProbeAtLeast);
        let number = |seconds| bandwidth.capacity_bytes_per_second(upload, at(seconds));
        assert_eq!(number(299), Some(10 * MIB));
        assert_eq!(number(301), Some(6 * MIB));
        assert_eq!(number(1_000), Some(6 * MIB));

        // The link comes back step by step, and the best reading stays.
        let bandwidth = TransferBandwidth::default();
        probe_reads(&bandwidth, 10 * MIB, t0);
        probe_reads(&bandwidth, 100_000, at(30));
        for (seconds, rate) in [(40, 400_000), (50, 2 * MIB), (60, 6 * MIB)] {
            bandwidth.record_step(upload, rate, second, at(seconds), StepReading::AtLeast);
        }
        assert_eq!(
            bandwidth.capacity_bytes_per_second(upload, at(301)),
            Some(6 * MIB)
        );
    }

    #[test]
    fn steps_too_short_to_time_do_not_put_the_check_of_the_first_number_off() {
        let upload = TransferDirection::Upload;
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        let probe = |seconds, millis| {
            let now = t0 + Duration::from_secs(seconds);
            let took = bandwidth.take_probe(upload, MIB, now).is_some();
            let elapsed = Duration::from_millis(millis);
            bandwidth.record_step(upload, MIB, elapsed, now, StepReading::ProbeAtLeast);
            took
        };
        assert!(probe(0, 1) && probe(30, 1) && probe(60, 1) && probe(90, 5_000));
        assert!(probe(120, 1));
    }

    #[test]
    fn a_probe_too_short_to_time_still_raises_a_low_number() {
        let upload = TransferDirection::Upload;
        for os_reported in [None, Some(1_000_000)] {
            let bandwidth = TransferBandwidth::default();
            let t0 = Instant::now();
            bandwidth.set_os_reported_kbps(os_reported);
            let probe = |now, bytes| {
                let took = bandwidth.take_probe(upload, bytes, now);
                assert_eq!(took, Some((Probe::Alone, bytes)));
                let elapsed = Duration::from_millis(1);
                bandwidth.record_step(upload, bytes, elapsed, now, StepReading::Probe);
                bandwidth.capacity_bytes_per_second(upload, now)
            };
            let before = bandwidth.capacity_bytes_per_second(upload, t0);
            assert_eq!(probe(t0, MIB), before, "no number to begin with");
            let later = t0 + Duration::from_secs(60);
            probe_reads(&bandwidth, 250_000, later);
            let later = later + Duration::from_secs(30);
            assert_eq!(probe(later, 1_000_000), Some(100_000_000), "1 MB in 10 ms");
            // The next one at once. It says no more than the OS.
            let most = os_reported.map_or(100 * LARGE, |_| 125_000_000);
            assert_eq!(probe(later, LARGE), Some(most));
            // A limited step that is so short says nothing.
            let before = bandwidth.capacity_bytes_per_second(upload, later);
            let elapsed = Duration::from_micros(10);
            bandwidth.record_step(upload, LARGE, elapsed, later, StepReading::AtLeast);
            assert_eq!(bandwidth.capacity_bytes_per_second(upload, later), before);
        }
    }

    #[test]
    fn a_number_that_is_right_is_checked_less_and_less_often() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        probe_reads(&bandwidth, 50_000, t0);
        let checks: Vec<u64> = (0..1_000)
            .filter(|second| {
                let at = t0 + Duration::from_secs(*second);
                small_files(&bandwidth, 20, 20, 3_000, at) > 0
            })
            .collect();
        assert_eq!(checks, [30, 90, 210, 450, 750]);
        // A probe that ended its file in the same step read a lower bound.
        // It counts as a check that gave the same number.
        let probes: Vec<u64> = (0..1_000)
            .filter(|second| {
                let now = t0 + Duration::from_secs(*second);
                let probe = bandwidth.take_probe(TransferDirection::Upload, LARGE, now);
                if probe.is_some() {
                    bandwidth.record_step(
                        TransferDirection::Upload,
                        400_000,
                        Duration::from_secs(10),
                        now,
                        StepReading::ProbeAtLeast,
                    );
                }
                probe.is_some()
            })
            .collect();
        assert_eq!(probes, [30, 90, 210, 450, 750]);
    }

    #[test]
    fn a_lower_bound_of_two_times_the_number_proves_it_wrong() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        bandwidth.set_os_reported_kbps(Some(1_000_000));
        let at_least = |rate| {
            probe_reads(&bandwidth, MIB, t0);
            bandwidth.record_step(
                TransferDirection::Upload,
                rate,
                Duration::from_secs(1),
                t0,
                StepReading::AtLeast,
            );
            bandwidth.capacity_bytes_per_second(TransferDirection::Upload, t0)
        };
        assert_eq!(at_least(MIB * 3 / 2), Some(MIB * 3 / 2));
        assert_eq!(at_least(4 * MIB), Some(4 * MIB), "and not the OS figure");
    }

    #[test]
    fn a_pinned_capacity_is_never_measured_or_probed() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        bandwidth.pin_capacity_kbps(100_000);
        bandwidth.record_step(
            TransferDirection::Upload,
            64 * MIB,
            Duration::from_secs(1),
            t0,
            StepReading::Link,
        );
        for step_bytes in [SMALL, LARGE] {
            assert_eq!(
                bandwidth.take_probe(TransferDirection::Upload, step_bytes, t0),
                None
            );
        }
        bandwidth.apply_ceiling(25, t0);
        for direction in [TransferDirection::Upload, TransferDirection::Download] {
            assert_eq!(bandwidth.shaper(direction).rate(), Some(3_125_000));
        }
    }

    #[test]
    fn usage_is_what_moved_over_the_last_seconds() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        let window = constants::engine::BANDWIDTH_USAGE_WINDOW_SECONDS;
        assert_eq!(bandwidth.used_kbps(t0), 0);
        bandwidth.record_step(
            TransferDirection::Upload,
            window * 125_000,
            Duration::from_millis(1),
            t0,
            StepReading::Link,
        );
        bandwidth.record_step(
            TransferDirection::Download,
            window * 125_000,
            Duration::from_millis(1),
            t0,
            StepReading::Link,
        );
        // 250 000 bytes each second over the window: 2 000 kbit/s.
        assert_eq!(bandwidth.used_kbps(t0), 2_000);
        assert_eq!(
            bandwidth.used_kbps(t0 + Duration::from_secs(window + 1)),
            0,
            "an idle daemon uses nothing"
        );
    }

    #[test]
    fn a_step_that_the_limiter_sized_raises_the_estimate_and_never_lowers_it() {
        let bandwidth = TransferBandwidth::default();
        let t0 = Instant::now();
        let window = Duration::from_secs(constants::engine::LINK_CAPACITY_WINDOW_SECONDS);
        // The probe: 8 MiB each second.
        bandwidth.record_step(
            TransferDirection::Upload,
            8 * MIB,
            Duration::from_secs(1),
            t0,
            StepReading::Link,
        );
        // Under a 25 % ceiling the steps are small, and the round trip
        // is most of their time: each reads far below the link.
        for second in 1..=(window.as_secs() + 60) {
            bandwidth.record_step(
                TransferDirection::Upload,
                MIB / 2,
                Duration::from_millis(400),
                t0 + Duration::from_secs(second),
                StepReading::AtLeast,
            );
        }
        let later = t0 + window + Duration::from_secs(61);
        assert_eq!(
            bandwidth.capacity_bytes_per_second(TransferDirection::Upload, later),
            Some(8 * MIB),
            "the low readings did not become the estimate when the probe aged out"
        );
        assert!(
            bandwidth
                .take_probe(TransferDirection::Upload, LARGE, later)
                .is_some(),
            "and they do not stand in for the next probe"
        );

        // A limited step that moved faster than the estimate: the link
        // carries at least that.
        bandwidth.record_step(
            TransferDirection::Upload,
            3 * MIB,
            Duration::from_millis(250),
            later,
            StepReading::AtLeast,
        );
        assert_eq!(
            bandwidth.capacity_bytes_per_second(TransferDirection::Upload, later),
            Some(12 * MIB)
        );

        // A probe that reads lower is a slower link, once the old
        // readings are out of the window.
        let much_later = later + window + Duration::from_secs(1);
        bandwidth.record_step(
            TransferDirection::Upload,
            2 * MIB,
            Duration::from_secs(1),
            much_later,
            StepReading::Link,
        );
        assert_eq!(
            bandwidth.capacity_bytes_per_second(TransferDirection::Upload, much_later),
            Some(2 * MIB)
        );
    }

    #[test]
    fn the_probe_lasts_about_a_second_on_the_link_as_last_measured() {
        let may_move = |rate: Option<u64>| {
            let bandwidth = TransferBandwidth::default();
            let t0 = Instant::now();
            if let Some(rate) = rate {
                bandwidth.record_step(
                    TransferDirection::Download,
                    rate,
                    Duration::from_secs(1),
                    t0,
                    StepReading::Link,
                );
            }
            bandwidth
                .take_probe(TransferDirection::Download, 100 * MIB, t0)
                .map(|(_, may_move)| may_move)
        };
        assert_eq!(
            may_move(None),
            Some(100 * MIB),
            "nothing known: the step's own size bounds it"
        );
        assert_eq!(may_move(Some(12 * MIB)), Some(12 * MIB));
        assert_eq!(may_move(Some(500_000)), Some(MIB), "about two seconds");
        assert_eq!(may_move(Some(150_000)), Some(600_000), "four seconds");
    }
}
