//! The numbers of a sync that takes its time: how many files it has, how
//! many are done, what is left, and whether it moves.
//!
//! The queue alone says none of that. It holds only what waits, and it
//! grows while a scan still finds files, so a first sync looked as if it
//! went backwards. A round lasts from the moment when a profile has work
//! until it had none for [`REST`]. Its files are all that came into the
//! queue since it began, a number that only grows, and a file is done when
//! it left the queue, whatever became of it.
//!
//! The first sync of a profile can take hours and go over restarts. Its
//! numbers come from the sync index, which knows each file that is done.

use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime};

use vapor_shared::constants;

use crate::queue_tally::{FirstSyncCount, QueueCount};

const REST: Duration = Duration::from_secs(constants::engine::SYNC_ROUND_REST_SECONDS);
const STANDS_STILL: Duration = Duration::from_secs(constants::engine::SYNC_STANDS_STILL_SECONDS);
/// A sync stays a long one for this time after its old work. The last files
/// of a scan have to come of age in it, and the look for old work comes only
/// every few seconds.
const STAYS_LONG: Duration = Duration::from_secs(constants::engine::LONG_SYNC_AFTER_SECONDS + 15);
/// The speed of now is the one of this time.
const SPEED_WINDOW: Duration = Duration::from_secs(300);
/// Less time than this gives no speed that means something.
const SPEED_AFTER: Duration = Duration::from_secs(60);
const SAMPLE_EVERY: Duration = Duration::from_secs(5);

/// What a profile has at one moment.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Work {
    pub queue: QueueCount,
    /// The work that Vapor stopped trying.
    pub failed: u64,
    /// How often the profile began anew with other folders.
    pub first_contacts: u64,
    /// A scan waits or runs, and it can still find files.
    pub scans: bool,
    /// The folders that the scan of now compared.
    pub folders_compared: u64,
    /// Work is left that came in a while ago
    /// ([`crate::state_db::DurableStateDb::has_old_work`]).
    pub old_work: bool,
    /// The bytes of the queued files, less what the transfers that run moved
    /// of theirs.
    pub bytes_left: u64,
    /// Every byte that moved since the daemon started.
    pub moved: u64,
    /// How far the first sync of the profile is, while it is not over.
    pub first: Option<FirstSyncCount>,
    /// The scan of [`Self::scans`] does not run: it was stopped, or it waits
    /// outside the queue. It finds nothing before it goes on.
    pub scan_stands: bool,
    /// Uploads or downloads wait for room that somebody has to make, so
    /// nobody knows when the sync ends.
    pub waits_for_room: bool,
    /// The first sync has more to do: its whole scan did not end, or a file
    /// that waited then had no turn yet.
    pub first_goes_on: bool,
}

impl Work {
    /// The files that go on by themselves.
    fn goes_on(&self) -> u64 {
        self.queue.waiting.saturating_sub(self.queue.blocked)
    }

    fn is_at_rest(&self) -> bool {
        self.goes_on() == 0 && !self.scans
    }
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    at: Instant,
    done: u64,
    moved: u64,
}

#[derive(Debug)]
struct Round {
    /// What came into the queue, and what had failed, before the round.
    files_before: u64,
    failed_before: u64,
    first_contacts: u64,
    rests_since: Option<Instant>,
    samples: VecDeque<Sample>,
    /// The most files that it had, and the most that were done.
    files: u64,
    done: u64,
    /// The last time that a file ended, a byte moved, or no file waited.
    moved_at: (Instant, SystemTime),
}

/// The round of one profile.
#[derive(Debug, Default)]
pub struct SyncRound {
    round: Option<Round>,
    /// The bytes that had moved, and the folders that the scan had compared,
    /// at the last look.
    seen: Option<(u64, u64)>,
    /// The last time that the sync got further.
    advanced_at: Option<Instant>,
    /// The last time that it was a long one.
    long_at: Option<Instant>,
    /// The first sync had more to do at the last look.
    first_goes_on: bool,
}

impl SyncRound {
    /// The profile has work, or it had some a moment ago.
    pub fn goes_on(&self) -> bool {
        self.round.is_some()
    }

    /// The profile rests long enough: the next look ends the round.
    pub fn is_over(&self, now: Instant) -> bool {
        let since = self.round.as_ref().and_then(|round| round.rests_since);
        since.is_some_and(|since| now.saturating_duration_since(since) >= REST)
    }

    /// The sync goes on and got further in the last minutes: a file ended, or
    /// a byte moved. In a first sync a folder that a scan compared counts
    /// too. It can take many minutes until such a scan finds the next file.
    /// With no round, the file that moves is one that failed before and is
    /// tried again. It counts while it moves.
    pub fn advances(&self, now: Instant) -> bool {
        let counts_for = if self.goes_on() && !self.is_over(now) {
            STANDS_STILL
        } else {
            REST
        };
        self.advanced_at
            .is_some_and(|at| now.saturating_duration_since(at) < counts_for)
    }

    /// A long sync gets further, and it would stand still while the device
    /// sleeps. The scan of a first sync is long from its first moment.
    pub fn is_worth_staying_awake(&self, now: Instant) -> bool {
        let is_long = self
            .long_at
            .is_some_and(|at| now.saturating_duration_since(at) <= STAYS_LONG);
        is_long && self.advances(now)
    }

    /// The first sync has more to do, and it gets further. One that stands
    /// still gets no more of the device than any other sync.
    pub fn is_a_first_sync_that_advances(&self, now: Instant) -> bool {
        self.first_goes_on && self.advances(now)
    }

    /// The numbers of now, `None` at rest and for a scan that found nothing
    /// to sync. `reason` says why nothing moves, and it is asked only then.
    pub fn look(
        &mut self,
        work: &Work,
        reason: impl FnOnce() -> String,
        now: Instant,
        at: SystemTime,
    ) -> Option<vapor_ipc::SyncRoundStatus> {
        let now_seen = (work.moved, work.folders_compared);
        if self
            .seen
            .replace(now_seen)
            .is_some_and(|(moved, compared)| {
                work.moved != moved || (work.first.is_some() && work.folders_compared > compared)
            })
        {
            self.advanced_at = Some(now);
        }
        self.first_goes_on = work.first_goes_on;
        if work.old_work || (work.first.is_some() && work.scans) {
            self.long_at = Some(now);
        }
        // Nothing of the files before is in the other folder.
        if (self.round.as_ref()).is_some_and(|round| round.first_contacts != work.first_contacts) {
            self.round = None;
        }
        if self.round.is_none() && work.is_at_rest() {
            return None;
        }
        let round = self.round.get_or_insert_with(|| Round {
            files_before: work.queue.files.saturating_sub(work.queue.waiting),
            failed_before: work.failed,
            first_contacts: work.first_contacts,
            rests_since: None,
            samples: VecDeque::new(),
            files: 0,
            done: 0,
            moved_at: (now, at),
        });
        if work.is_at_rest() {
            round.rests_since.get_or_insert(now);
        } else {
            round.rests_since = None;
        }
        if self.is_over(now) {
            self.round = None;
            return None;
        }
        let round = self.round.as_mut()?;

        let failed = work.failed.saturating_sub(round.failed_before);
        let (files, done) = if let Some(first) = work.first {
            // Each file that is done has a row in the index, and each other
            // one waits with none or failed.
            let files = first.synced + first.waiting + work.failed;
            (files, first.synced)
        } else {
            let files = work.queue.files.saturating_sub(round.files_before);
            (files, files.saturating_sub(work.queue.waiting + failed))
        };
        // A file that the user removes meanwhile takes no number back.
        round.files = round.files.max(files);
        round.done = round.done.max(done);
        let (files, done) = (round.files, round.done);

        let last = round.samples.back();
        if last.is_some_and(|last| last.done != done) {
            self.advanced_at = Some(now);
        }
        let moved = last.is_none_or(|last| last.done != done || last.moved != work.moved);
        // A scan that runs does not stand still, also with no file to sync.
        let waits = work.goes_on() > 0 || work.scan_stands;
        if moved || !waits {
            round.moved_at = (now, at);
        }
        round.sample(Sample {
            at: now,
            done,
            moved: work.moved,
        });
        let seconds_left = if work.scans || work.waits_for_room {
            None
        } else {
            round.seconds_left(work.goes_on(), work.bytes_left)
        };
        let stands_still = waits && now.saturating_duration_since(round.moved_at.0) >= STANDS_STILL;
        // The first sync has numbers from its first moment.
        (files > 0 || work.first.is_some()).then(|| vapor_ipc::SyncRoundStatus {
            first: work.first.is_some(),
            files,
            done,
            counting: work.scans,
            bytes_left: work.bytes_left,
            seconds_left,
            still_since_ms: stands_still.then(|| epoch_ms(round.moved_at.1)),
            still_reason: stands_still.then(reason),
            // The caller knows the pace of the daemon.
            full_speed: false,
        })
    }
}

impl Round {
    /// Keeps the newest reading, and one for each [`SAMPLE_EVERY`] of the
    /// [`SPEED_WINDOW`] before it.
    fn sample(&mut self, sample: Sample) {
        let mut newest = self.samples.iter().rev();
        if let (Some(last), Some(before)) = (newest.next(), newest.next())
            && last.at.saturating_duration_since(before.at) < SAMPLE_EVERY
        {
            self.samples.pop_back();
        }
        self.samples.push_back(sample);
        while self.samples.len() > 2
            && sample.at.saturating_duration_since(self.samples[1].at) >= SPEED_WINDOW
        {
            self.samples.pop_front();
        }
    }

    /// The time that is left at the speed of now: small files are held up
    /// by their number, and large ones by their bytes.
    fn seconds_left(&self, files: u64, bytes: u64) -> Option<u64> {
        let (first, last) = (self.samples.front()?, self.samples.back()?);
        let span = last.at.saturating_duration_since(first.at);
        if span < SPEED_AFTER {
            return None;
        }
        let at_the_speed_of = |left: u64, moved: u64| {
            (moved > 0).then(|| (left as f64 / moved as f64 * span.as_secs_f64()).ceil() as u64)
        };
        let by_files = at_the_speed_of(files, last.done.saturating_sub(first.done));
        let by_bytes = at_the_speed_of(bytes, last.moved.saturating_sub(first.moved));
        by_files.max(by_bytes)
    }
}

fn epoch_ms(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        round: SyncRound,
        work: Work,
        now: Instant,
        at: SystemTime,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                round: SyncRound::default(),
                work: Work::default(),
                now: Instant::now(),
                at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000),
            }
        }

        fn comes(&mut self, files: u64, bytes: u64) {
            self.work.queue.files += files;
            self.work.queue.waiting += files;
            self.work.bytes_left += files * bytes;
            if let Some(first) = &mut self.work.first {
                first.waiting += files;
            }
        }

        fn ends(&mut self, files: u64, bytes: u64) {
            self.work.queue.waiting -= files;
            if let Some(first) = &mut self.work.first {
                first.synced += files;
                first.waiting -= files;
            }
            self.work.bytes_left -= files * bytes;
            self.work.moved += files * bytes;
        }

        fn after(&mut self, seconds: u64) -> Option<vapor_ipc::SyncRoundStatus> {
            self.now += Duration::from_secs(seconds);
            self.at += Duration::from_secs(seconds);
            let reason = || "the cloud is away".to_string();
            self.round.look(&self.work, reason, self.now, self.at)
        }

        fn numbers(&mut self) -> (u64, u64) {
            let status = self.after(0).expect("a round");
            (status.done, status.files)
        }
    }

    #[test]
    fn no_number_goes_back_while_a_scan_still_finds_files() {
        for is_first in [false, true] {
            let mut fixture = Fixture::new();
            assert_eq!(fixture.after(0), None, "at rest");
            fixture.work.first = is_first.then(FirstSyncCount::default);
            fixture.work.scans = true;
            fixture.after(0);
            let mut last = (0, 0);
            for step in 0..50 {
                fixture.comes(100, 10);
                fixture.ends(if step % 3 == 0 { 40 } else { 7 }, 10);
                let status = fixture.after(10).expect("a round");
                assert!(status.counting && status.seconds_left.is_none());
                assert!((status.done, status.files) > last, "{last:?}, {status:?}");
                assert!(status.done >= last.0 && status.files >= last.1);
                last = (status.done, status.files);
            }
            assert_eq!(last.1, 5_000);
            fixture.work.scans = false;
            let status = fixture.after(10).expect("a round");
            assert!(!status.counting);
            assert_eq!((status.done, status.files), last);
            assert!(status.seconds_left.is_some());
            // All of it, and then a rest.
            fixture.ends(5_000 - last.0, 10);
            assert_eq!(fixture.numbers(), (5_000, 5_000));
            assert!(fixture.after(9).is_some());
            assert_eq!(fixture.after(1), None);
        }
    }

    #[test]
    fn the_first_sync_goes_on_after_a_restart_and_another_round_begins_new() {
        let mut fixture = Fixture::new();
        fixture.work.first = Some(FirstSyncCount::default());
        fixture.comes(100, 1);
        fixture.ends(40, 1);
        assert_eq!(fixture.numbers(), (40, 100));

        // The daemon starts again: the queue counts from what waits.
        fixture.round = SyncRound::default();
        fixture.work.queue.files = 60;
        assert_eq!(fixture.numbers(), (40, 100));
        fixture.round = SyncRound::default();
        fixture.work.first = None;
        assert_eq!(fixture.numbers(), (0, 60));
    }

    #[test]
    fn a_file_that_cannot_sync_is_not_done_and_holds_no_round_open() {
        let mut fixture = Fixture::new();
        fixture.comes(10, 1);
        assert_eq!(fixture.numbers(), (0, 10));
        fixture.work.queue.blocked = 2;
        fixture.ends(8, 1);
        assert_eq!(fixture.numbers(), (8, 10));
        assert!(fixture.after(9).is_some());
        assert_eq!(fixture.after(1), None);

        // One that failed for good left the queue.
        fixture.comes(3, 1);
        fixture.numbers();
        fixture.ends(1, 1);
        fixture.work.failed = 1;
        let (done, files) = fixture.numbers();
        assert_eq!(
            files - done,
            5,
            "two that wait, two that cannot, one that failed"
        );
    }

    #[test]
    fn the_time_left_follows_the_number_of_small_files_and_the_bytes_of_large_ones() {
        // 1 000 small files, ten a second.
        let mut fixture = Fixture::new();
        fixture.comes(2_000, 1);
        fixture.after(0);
        for second in 1..=100 {
            fixture.ends(10, 1);
            let status = fixture.after(1).expect("a round");
            assert_eq!(status.seconds_left.is_some(), second >= 60, "{second}");
        }
        assert_eq!(
            fixture.after(0).and_then(|status| status.seconds_left),
            Some(100)
        );

        // One large file at 1 MB a second, of which 300 MB are left.
        let mut fixture = Fixture::new();
        fixture.comes(1, 400_000_000);
        fixture.after(0);
        for _ in 0..100 {
            fixture.work.moved += 1_000_000;
            fixture.work.bytes_left -= 1_000_000;
            fixture.after(1);
        }
        let status = fixture.after(0).expect("a round");
        assert_eq!(status.bytes_left, 300_000_000);
        assert_eq!(status.seconds_left, Some(300));
        assert_eq!(status.still_since_ms, None, "its bytes move");
    }

    /// The files that are left cannot sync, and the scan was stopped.
    #[test]
    fn a_scan_that_does_not_run_stands_still_and_one_that_runs_does_not() {
        for scan_stands in [false, true] {
            let mut fixture = Fixture::new();
            fixture.comes(60, 1);
            fixture.ends(20, 1);
            fixture.work.queue.blocked = 40;
            fixture.work.scans = true;
            fixture.work.scan_stands = scan_stands;
            fixture.after(0);
            assert!(
                fixture
                    .after(179)
                    .is_some_and(|status| status.still_since_ms.is_none())
            );
            let status = fixture.after(1).expect("a round");
            assert_eq!(status.still_since_ms.is_some(), scan_stands);
            assert!(status.counting);
        }
    }

    #[test]
    fn there_is_no_time_left_while_files_wait_for_room() {
        let mut fixture = Fixture::new();
        fixture.comes(2_000, 1);
        fixture.after(0);
        for _ in 0..100 {
            fixture.ends(10, 1);
            fixture.after(1);
        }
        fixture.work.waits_for_room = true;
        let full = fixture.after(1).expect("a round");
        assert_eq!((full.seconds_left, full.bytes_left), (None, 1_000));
        // Somebody made room.
        fixture.work.waits_for_room = false;
        let status = fixture.after(1).expect("a round");
        assert!(status.seconds_left.is_some());
    }

    /// An hour of a slow speed is not the speed of now.
    #[test]
    fn the_speed_is_the_one_of_the_last_minutes() {
        let mut fixture = Fixture::new();
        fixture.comes(100_000, 0);
        fixture.after(0);
        for _ in 0..3_600 {
            fixture.ends(1, 0);
            fixture.after(1);
        }
        for _ in 0..320 {
            fixture.ends(10, 0);
            fixture.after(1);
        }
        let left = fixture.work.queue.waiting;
        let status = fixture.after(0).expect("a round");
        assert_eq!(status.seconds_left, Some(left.div_ceil(10)));
        let samples = fixture
            .round
            .round
            .as_ref()
            .map_or(0, |round| round.samples.len());
        assert!(samples <= 64, "{samples}");
    }

    #[test]
    fn a_sync_that_stands_still_says_since_when_and_why_until_something_moves() {
        let mut fixture = Fixture::new();
        fixture.comes(10, 5);
        fixture.after(0);
        fixture.ends(1, 5);
        fixture.after(10);
        let stopped_ms = 1_010_000;
        assert_eq!(fixture.after(179).and_then(|s| s.still_since_ms), None);
        let status = fixture.after(1).expect("a round");
        assert_eq!(status.still_since_ms, Some(stopped_ms));
        assert_eq!(status.still_reason.as_deref(), Some("the cloud is away"));
        let status = fixture.after(600).expect("a round");
        assert_eq!(
            status.still_since_ms,
            Some(stopped_ms),
            "since the same moment"
        );

        fixture.work.moved += 1;
        assert_eq!(fixture.after(1).and_then(|s| s.still_since_ms), None);

        // A scan of a large tree is no sync that stands still, and one that
        // found nothing to sync is no sync.
        let mut fixture = Fixture::new();
        fixture.work.scans = true;
        assert_eq!(fixture.after(0), None);
        assert!(fixture.round.goes_on(), "the scan can still find files");
        fixture.comes(1, 1);
        fixture.after(0);
        fixture.ends(1, 1);
        fixture.after(0);
        assert_eq!(fixture.after(3_600).and_then(|s| s.still_since_ms), None);
        // The file that comes then has just begun to wait.
        fixture.comes(1, 1);
        for _ in 0..179 {
            assert_eq!(fixture.after(1).and_then(|s| s.still_since_ms), None);
        }
        assert!(fixture.after(1).is_some_and(|s| s.still_since_ms.is_some()));
    }

    #[test]
    fn a_sync_gets_further_while_files_end_or_bytes_move_and_for_three_minutes_after() {
        let mut fixture = Fixture::new();
        let advances = |fixture: &Fixture| fixture.round.advances(fixture.now);
        fixture.comes(10, 5);
        fixture.after(0);
        fixture.after(10);
        assert!(!advances(&fixture), "files only wait: the cloud is away");
        fixture.work.moved += 1;
        fixture.after(1);
        assert!(advances(&fixture), "a byte moved");
        fixture.after(179);
        assert!(advances(&fixture));
        fixture.after(1);
        assert!(!advances(&fixture), "it stands still");
        // Files that come make a sync that stands still no better.
        fixture.comes(5, 5);
        fixture.after(1);
        assert!(!advances(&fixture));
        fixture.ends(15, 5);
        fixture.after(1);
        assert!(advances(&fixture), "files ended");
        fixture.after(9);
        assert!(advances(&fixture));
        fixture.after(1);
        assert!(!advances(&fixture), "the sync is over");
        // A file that cannot sync for now holds no round open. While it is
        // tried again, its bytes move.
        fixture.comes(1, 0);
        fixture.work.queue.blocked = 1;
        fixture.after(60);
        assert!(!advances(&fixture));
        for _ in 0..100 {
            fixture.work.moved += 1_000;
            assert_eq!(fixture.after(2), None);
            assert!(advances(&fixture));
        }
        fixture.after(9);
        assert!(advances(&fixture));
        fixture.after(1);
        assert!(!advances(&fixture), "the try ended");
    }

    /// A scan of a large folder in the cloud can take many minutes and find
    /// no file.
    #[test]
    fn a_scan_gets_a_first_sync_further_while_it_compares_folders_and_no_other_sync() {
        for is_first in [false, true] {
            let mut fixture = Fixture::new();
            fixture.work.first = is_first.then(FirstSyncCount::default);
            fixture.work.scans = true;
            fixture.after(0);
            assert!(!fixture.round.advances(fixture.now));
            for _ in 0..20 {
                fixture.work.folders_compared += 3;
                fixture.after(170);
                assert_eq!(fixture.round.advances(fixture.now), is_first);
            }
            fixture.after(179);
            assert_eq!(fixture.round.advances(fixture.now), is_first);
            fixture.after(1);
            assert!(
                !fixture.round.advances(fixture.now),
                "the scan stands still"
            );
            // Another scan counts from its own first folder.
            fixture.work.folders_compared = 0;
            fixture.after(1);
            assert!(!fixture.round.advances(fixture.now));
            fixture.work.folders_compared = 1;
            fixture.after(1);
            assert_eq!(fixture.round.advances(fixture.now), is_first);
        }
    }

    /// A program that saves a file every few seconds makes a sync that never
    /// rests, and each of its files is done in a moment.
    #[test]
    fn only_a_long_sync_is_worth_staying_awake() {
        let mut fixture = Fixture::new();
        let awake = |fixture: &Fixture| fixture.round.is_worth_staying_awake(fixture.now);
        let save = |fixture: &mut Fixture| {
            fixture.comes(1, 5);
            fixture.after(1);
            fixture.ends(1, 5);
            fixture.after(4);
        };
        for _ in 0..100 {
            save(&mut fixture);
            assert!(fixture.round.advances(fixture.now) && !awake(&fixture));
        }

        fixture.comes(100, 5);
        fixture.work.old_work = true;
        fixture.after(1);
        fixture.ends(99, 5);
        fixture.after(1);
        assert!(awake(&fixture), "a long one, and it gets further");
        // The last file came in late: the sync stays a long one for so long
        // that the file is old work then.
        fixture.work.old_work = false;
        for _ in 0..9 {
            save(&mut fixture);
            assert!(awake(&fixture));
        }
        save(&mut fixture);
        assert!(!awake(&fixture), "what comes now is done in a moment");

        // Old work that stands still, and its end.
        fixture.work.old_work = true;
        fixture.after(300);
        assert!(!awake(&fixture));
        fixture.work.moved += 1;
        fixture.after(1);
        assert!(awake(&fixture));
        fixture.work.old_work = false;
        fixture.ends(1, 5);
        fixture.after(0);
        fixture.after(9);
        assert!(awake(&fixture));
        fixture.after(1);
        assert!(!awake(&fixture), "the sync is over");

        // One large file that nobody changes, 1 MB a second.
        let mut fixture = Fixture::new();
        fixture.comes(1, 600_000_000);
        for second in 0..600_u64 {
            fixture.work.moved += 1_000_000;
            fixture.work.old_work = second >= 30;
            fixture.after(1);
            assert_eq!(awake(&fixture), second >= 30, "{second}");
        }
        fixture.work.bytes_left = 0;
        fixture.work.old_work = false;
        fixture.ends(1, 0);
        fixture.after(0);
        fixture.after(9);
        assert!(awake(&fixture));
        fixture.after(1);
        assert!(!awake(&fixture), "it is up");

        // The scan of a first sync has no file yet.
        let mut fixture = Fixture::new();
        fixture.work.scans = true;
        fixture.work.first = Some(FirstSyncCount::default());
        fixture.after(0);
        fixture.work.folders_compared = 1;
        fixture.after(1);
        assert!(awake(&fixture));
    }

    /// The folders of an answer are other ones, and nothing is done in them.
    #[test]
    fn an_answer_about_a_folder_starts_the_numbers_again() {
        let mut fixture = Fixture::new();
        fixture.work.first = Some(FirstSyncCount::default());
        fixture.comes(100, 1);
        fixture.ends(60, 1);
        assert_eq!(fixture.numbers(), (60, 100));
        fixture.work.first_contacts += 1;
        fixture.work.first = Some(FirstSyncCount {
            synced: 0,
            waiting: 40,
        });
        assert_eq!(fixture.numbers(), (0, 40));
    }

    /// A file that synced and changed again waits, and it is no new one.
    #[test]
    fn a_file_that_changes_during_the_first_sync_is_still_one_file() {
        let mut fixture = Fixture::new();
        fixture.work.first = Some(FirstSyncCount::default());
        fixture.comes(100, 1);
        fixture.ends(50, 1);
        assert_eq!(fixture.numbers(), (50, 100));
        fixture.work.queue.files += 1;
        fixture.work.queue.waiting += 1;
        assert_eq!(fixture.numbers(), (50, 100));

        // One that the user removes, and one that Vapor stopped trying.
        if let Some(first) = &mut fixture.work.first {
            first.waiting -= 1;
        }
        assert_eq!(fixture.numbers(), (50, 100), "no number goes back");
        fixture.work.failed = 1;
        assert_eq!(fixture.numbers(), (50, 100));
    }
}
