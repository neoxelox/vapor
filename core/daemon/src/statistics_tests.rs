use tempfile::TempDir;

use super::*;

const BASE_MS: u64 = 1_700_000_100_000;

/// A runtime of one profile, reduced to what the statistics see of it.
struct Profile {
    _temp: TempDir,
    shared: Arc<Statistics>,
    statistics: ProfileStatistics,
    start: Instant,
    conditions: Conditions,
}

impl Profile {
    fn new() -> Self {
        let temp = TempDir::new().expect("temp dir");
        let shared = Statistics::new(temp.path(), false);
        let mut profile = Self {
            statistics: ProfileStatistics::new(shared.clone(), "default".to_string()),
            _temp: temp,
            shared,
            start: Instant::now(),
            conditions: Conditions {
                has_work: true,
                ..Conditions::default()
            },
        };
        profile.look(0, &[]);
        profile
    }

    fn at(&self, ms: u64) -> Instant {
        self.start + Duration::from_millis(ms)
    }

    fn moment(&self, ms: u64) -> Moment {
        moment(clock(ms), self.at(ms))
    }

    fn queue(&mut self, ms: u64, name: &str, reported_ms: u64) {
        let key = change_key(Path::new(name), PendingIntentKind::Upload);
        let moment = self.moment(ms);
        self.statistics.queued([(key, clock(reported_ms))], moment);
    }

    fn look(&mut self, ms: u64, in_hand: &[(&str, InHand)]) {
        self.look_after(ms, in_hand, TickEnd::default());
    }

    fn look_after(&mut self, ms: u64, in_hand: &[(&str, InHand)], tick: TickEnd) {
        let moment = self.moment(ms);
        let work = in_hand
            .iter()
            .map(|(name, place)| (Path::new(*name), PendingIntentKind::Upload, *place));
        let conditions = self.conditions;
        self.statistics
            .look(work, TickEnd { conditions, ..tick }, moment);
        self.statistics.saved(&[], moment.now);
    }

    /// The tick in which `file` is done.
    fn done(&mut self, ms: u64, file: SyncedFile) {
        let moment = self.moment(ms);
        let tick = TickEnd {
            conditions: self.conditions,
            ended: vec![change_key(&file.path, PendingIntentKind::Upload)],
            ..TickEnd::default()
        };
        self.statistics.look(std::iter::empty(), tick, moment);
        self.statistics.saved(&[file], moment.now);
    }

    fn counts(&self) -> Counts {
        self.shared.lock().part["default"].clone()
    }

    fn parts(&self) -> [u64; 7] {
        self.counts().up.times.parts_ms
    }
}

fn clock(ms: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(BASE_MS + ms)
}

/// A tick that takes no time.
fn moment(calendar: SystemTime, now: Instant) -> Moment {
    Moment {
        calendar,
        began: now,
        now,
    }
}

fn failed_try(name: &str) -> FailedTries {
    FailedTries {
        work: vec![change_key(Path::new(name), PendingIntentKind::Upload)],
        ..FailedTries::default()
    }
}

fn uploaded(name: &str) -> SyncedFile {
    SyncedFile::transferred(Path::new(name), FileDirection::Up, FileAction::Changed, 100)
}

#[test]
fn a_plain_save_is_split_into_the_parts_it_went_through() {
    let mut profile = Profile::new();
    // Written at 0.8 s, reported at 1 s, in the queue at 2.5 s.
    profile.queue(2_500, "a", 1_000);
    profile.look(2_500, &[("a", InHand::Checks)]);
    profile.look(3_000, &[("a", InHand::Moves)]);
    profile.done(5_000, uploaded("a").changed_at(Some(clock(800))));
    assert_eq!(profile.parts(), [1_700, 0, 0, 0, 0, 500, 2_000]);
    assert_eq!(profile.counts().up.times.slowest_ms, 4_200);
    assert!(profile.statistics.changes.is_empty());
}

#[test]
fn an_old_file_that_was_moved_here_counts_from_the_report() {
    let mut profile = Profile::new();
    profile.queue(200_000, "a", 199_000);
    // Nobody waited since then.
    profile.done(200_000, uploaded("a").changed_at(Some(clock(0))));
    assert_eq!(profile.counts().up.times.slowest_ms, 1_000);
}

/// The clock of the calendar runs on in a sleep, and the other one does not.
/// The lid closes a second after a save, and opens eight hours later.
#[test]
fn a_sleep_before_the_queue_is_no_part_of_a_time_either() {
    const NIGHT_MS: u64 = 8 * 3_600_000;
    let mut profile = Profile::new();
    let key = change_key(Path::new("a"), PendingIntentKind::Upload);
    let (awake, start) = (profile.start + Duration::from_millis(2_000), profile.start);
    let look = |profile: &mut Profile, calendar_ms: u64, now: Instant| {
        let work = std::iter::empty();
        profile
            .statistics
            .look(work, TickEnd::default(), moment(clock(calendar_ms), now));
    };
    look(&mut profile, 1_000, start + Duration::from_millis(1_000));
    profile
        .statistics
        .queued([(key, clock(500))], moment(clock(NIGHT_MS + 2_000), awake));
    look(&mut profile, NIGHT_MS + 2_000, awake);
    profile.statistics.saved(&[uploaded("a")], awake);
    assert_eq!(profile.parts(), [1_500, 0, 0, 0, 0, 0, 0]);
}

/// The calendar is read at the begin of a tick, and this tick took five
/// seconds.
#[test]
fn a_slow_tick_is_no_sleep() {
    let mut profile = Profile::new();
    let slow = Moment {
        now: profile.at(5_000),
        ..profile.moment(0)
    };
    profile
        .statistics
        .look(std::iter::empty(), TickEnd::default(), slow);
    let key = change_key(Path::new("a"), PendingIntentKind::Upload);
    let slow_too = Moment {
        now: profile.at(6_100),
        ..profile.moment(5_100)
    };
    profile.statistics.queued([(key, clock(1_000))], slow_too);
    profile.done(6_100, uploaded("a"));
    assert_eq!(profile.parts(), [5_100, 0, 0, 0, 0, 0, 0]);
}

/// The user ends the pause, and the change is in the queue in the same tick.
#[test]
fn a_pause_before_a_change_takes_nothing_from_its_time() {
    let mut profile = Profile::new();
    profile.conditions.paused = true;
    profile.look(0, &[]);
    profile.queue(10_000, "a", 8_000);
    profile.conditions.paused = false;
    profile.look(10_000, &[]);
    profile.done(13_000, uploaded("a"));
    assert_eq!(profile.parts(), [0, 0, 3_000, 0, 0, 0, 0]);
}

/// The clock of the calendar runs on in a sleep, and the other one does not.
#[test]
fn the_sleep_of_the_device_is_no_part_of_a_time() {
    let mut profile = Profile::new();
    profile.queue(1_000, "a", 0);
    profile.look(1_000, &[("a", InHand::Moves)]);
    // The device slept for hours here. What saves a tick has no calendar.
    profile.done(3_000, uploaded("a"));
    assert_eq!(profile.parts(), [1_000, 0, 0, 0, 0, 0, 2_000]);
}

#[test]
fn a_wait_belongs_to_what_slowed_vapor_down_or_to_vapor() {
    let mut profile = Profile::new();
    profile.queue(0, "a", 0);
    profile.conditions.slowed_by = Some(SlowCause::Battery);
    profile.look(0, &[]);
    // From here on nothing slows it, and every place is taken.
    profile.conditions.slowed_by = None;
    profile.look(3_000, &[]);
    // From here on a place is free, and the file still waits.
    profile.conditions.place_is_free = true;
    profile.look(5_000, &[]);
    profile.look(6_000, &[("a", InHand::Moves)]);
    profile.done(7_000, uploaded("a"));
    assert_eq!(profile.parts(), [0, 0, 3_000, 3_000, 0, 0, 1_000]);
    assert_eq!(profile.counts().up.times.free_wait_ms, 1_000);
    let battery = SlowCause::Battery as usize;
    assert_eq!(profile.counts().slowed_ms[battery], 3_000);
    assert_eq!(profile.counts().files_slowed_ms[battery], 3_000);
}

#[test]
fn a_wait_for_a_place_inside_the_executor_is_not_next_to_a_free_one() {
    let mut profile = Profile::new();
    profile.conditions.place_is_free = true;
    profile.queue(0, "a", 0);
    profile.look(0, &[("a", InHand::Waits)]);
    profile.look(4_000, &[("a", InHand::Moves)]);
    profile.done(5_000, uploaded("a"));
    assert_eq!(profile.parts(), [0, 0, 4_000, 0, 0, 0, 1_000]);
    assert_eq!(profile.counts().up.times.free_wait_ms, 0);
}

#[test]
fn the_wait_after_a_refusal_and_a_halt_for_the_bandwidth_are_no_fault_of_vapor() {
    let mut profile = Profile::new();
    profile.conditions.place_is_free = true;
    profile.queue(0, "a", 0);
    profile.look(0, &[("a", InHand::Moves)]);
    profile.look_after(
        1_000,
        &[],
        TickEnd {
            put_off: failed_try("a"),
            ..TickEnd::default()
        },
    );
    profile.look(31_000, &[("a", InHand::Moves)]);
    profile.look(32_000, &[("a", InHand::Halted)]);
    profile.look(34_000, &[("a", InHand::Moves)]);
    profile.done(35_000, uploaded("a"));
    assert_eq!(profile.parts(), [0, 0, 0, 2_000, 30_000, 0, 3_000]);
    assert_eq!(profile.counts().up.times.free_wait_ms, 0);
    assert_eq!(profile.counts().failed_tries, 1);
}

/// The network goes in the middle of an upload, and is back an hour later.
#[test]
fn an_hour_with_no_connection_is_no_wait_for_another_try() {
    let mut profile = Profile::new();
    profile.queue(0, "a", 0);
    profile.look(0, &[("a", InHand::Moves)]);
    let put_off = failed_try("a");
    profile.look_after(
        1_000,
        &[],
        TickEnd {
            put_off,
            ..TickEnd::default()
        },
    );
    // A check of the cloud folder finds it out three seconds later.
    profile.conditions.cloud_is_away = true;
    profile.conditions.slowed_by = Some(SlowCause::Connection);
    profile.look(4_000, &[]);
    profile.conditions.cloud_is_away = false;
    profile.conditions.slowed_by = None;
    profile.look(3_604_000, &[]);
    profile.look(3_605_000, &[("a", InHand::Moves)]);
    profile.done(3_606_000, uploaded("a"));
    assert_eq!(profile.parts(), [0, 0, 0, 3_600_000, 4_000, 0, 2_000]);
}

#[test]
fn a_save_during_the_upload_of_the_one_before_has_a_time_of_its_own() {
    let mut profile = Profile::new();
    profile.queue(0, "a", 0);
    profile.look(0, &[("a", InHand::Moves)]);
    profile.queue(2_000, "a", 1_500);
    profile.look(2_000, &[("a", InHand::Moves)]);
    profile.done(3_000, uploaded("a"));
    assert_eq!(profile.parts(), [0, 0, 0, 0, 0, 0, 3_000]);
    profile.look(3_000, &[("a", InHand::Moves)]);
    profile.done(4_000, uploaded("a"));
    // 0.5 s until the queue, 1 s behind the first upload, 1 s of its own.
    assert_eq!(profile.parts(), [500, 0, 1_000, 0, 0, 0, 4_000]);
    assert_eq!(profile.counts().up.times.files(), 2);
}

#[test]
fn a_file_that_nobody_saw_change_has_no_time() {
    let mut profile = Profile::new();
    profile.look(1_000, &[("found by a scan", InHand::Moves)]);
    profile.done(2_000, uploaded("found by a scan"));
    let up = profile.counts().up;
    assert_eq!((up.changed, up.bytes, up.times.files()), (1, 100, 0));
}

/// A scan found the file and its upload runs. The save that comes meanwhile
/// has its own upload, and the time of that one.
#[test]
fn a_save_during_the_work_of_a_scan_takes_no_time_from_it() {
    let mut profile = Profile::new();
    profile.look(1_000, &[("a", InHand::Moves)]);
    profile.queue(2_000, "a", 1_500);
    profile.look(2_000, &[("a", InHand::Moves)]);
    profile.done(10_000, uploaded("a"));
    assert_eq!(profile.counts().up.times.files(), 0);
    profile.look(10_000, &[("a", InHand::Moves)]);
    profile.done(11_000, uploaded("a"));
    assert_eq!(profile.counts().up.times.files(), 1);
    assert_eq!(profile.parts(), [500, 0, 8_000, 0, 0, 0, 1_000]);
}

/// Some ways out of the queue tell nobody. An empty queue does.
#[test]
fn a_change_that_nobody_carries_is_forgotten() {
    let mut profile = Profile::new();
    profile.queue(0, "a", 0);
    profile.look(0, &[]);
    let at = |ms| profile.start + Duration::from_millis(ms);
    let (now, soon, later) = (at(1_000), at(2_000), at(62_000));
    assert!(!profile.statistics.may_have_leftovers(now), "there is work");
    profile.conditions.has_work = false;
    profile.look(1_000, &[]);
    assert!(profile.statistics.may_have_leftovers(now));
    profile.statistics.forget_leftovers(1, now);
    assert_eq!(profile.statistics.changes.len(), 1);
    assert!(!profile.statistics.may_have_leftovers(soon), "a moment ago");
    assert!(profile.statistics.may_have_leftovers(later));
    profile.statistics.forget_leftovers(0, later);
    assert!(profile.statistics.changes.is_empty());
}

/// A file can wait for days behind a full disk.
#[test]
fn an_old_change_goes_only_when_others_need_its_place() {
    let mut profile = Profile::new();
    profile.queue(0, "a", 0);
    profile.look(1_000, &[]);
    let later = profile.at((words::FOLLOWED_SECONDS + 1) * 1_000);
    profile.statistics.forget_leftovers(1, later);
    assert_eq!(profile.statistics.changes.len(), 1);
    for file in 1..words::FOLLOWED_CHANGES {
        profile.queue(1_000, &format!("file-{file}"), 0);
    }
    profile.statistics.forget_leftovers(1, later);
    assert!(profile.statistics.changes.is_empty());
}

#[test]
fn work_that_changed_nothing_leaves_nothing_behind() {
    let mut profile = Profile::new();
    profile.queue(0, "a", 0);
    profile.look(0, &[("a", InHand::Checks)]);
    let ended = vec![change_key(Path::new("a"), PendingIntentKind::Upload)];
    profile.look_after(
        1_000,
        &[],
        TickEnd {
            ended,
            ..TickEnd::default()
        },
    );
    assert!(profile.statistics.changes.is_empty());
    assert_eq!(profile.counts().up, Default::default());
}

#[test]
fn a_change_of_the_cloud_and_one_here_are_two_changes_of_one_path() {
    let path = Path::new("a");
    let up = change_key(path, PendingIntentKind::Upload);
    assert_eq!(up, change_key(path, PendingIntentKind::Delete));
    assert_ne!(up, change_key(path, PendingIntentKind::Download));
}

#[test]
fn a_condition_slows_down_only_what_there_is_to_do() {
    let mut profile = Profile::new();
    let mut begin = 0;
    for (cause, slowed) in [(SlowCause::Connection, 1_000), (SlowCause::Battery, 0)] {
        profile.conditions = Conditions {
            slowed_by: Some(cause),
            ..Conditions::default()
        };
        profile.look(begin, &[]);
        begin += 1_000;
        profile.look(begin, &[]);
        assert_eq!(profile.counts().slowed_ms[cause as usize], slowed);
    }
}

/// The user asked for the pause, so nobody waited for Vapor in it.
#[test]
fn a_pause_is_no_part_of_a_time_and_slows_nothing_down() {
    let mut profile = Profile::new();
    profile.conditions.paused = true;
    profile.look(0, &[]);
    profile.queue(2_000, "a", 1_000);
    profile.look(60_000, &[]);
    profile.conditions.paused = false;
    profile.look(62_000, &[]);
    profile.look(63_000, &[("a", InHand::Moves)]);
    profile.done(64_000, uploaded("a"));
    // The second in the queue after it, and the transfer.
    assert_eq!(profile.parts(), [0, 0, 1_000, 0, 0, 0, 1_000]);
    let counts = profile.counts();
    assert_eq!(counts.paused_ms, 62_000);
    assert_eq!(counts.slowed_ms, [0; 10]);
}

/// A laptop with no network asks the cloud again and again. That says
/// nothing about the connection that it has the rest of the day.
#[test]
fn the_requests_of_an_offline_device_do_not_count_as_a_bad_connection() {
    let mut profile = Profile::new();
    let sent = |sent, unanswered| {
        [RequestCount {
            kind: vapor_providers::RequestKind::Changes,
            sent,
            rate_limited: 0,
            failed: unanswered,
            unanswered,
        }]
    };
    profile.statistics.sample(&sent(100, 2), 0);
    profile.conditions.cloud_is_away = true;
    profile.look(0, &[]);
    profile.statistics.sample(&sent(160, 62), 0);
    profile.conditions.cloud_is_away = false;
    profile.look(1_000, &[]);
    profile.statistics.sample(&sent(200, 63), 0);
    profile.look(2_000, &[]);
    let changes = vapor_providers::RequestKind::Changes as usize;
    assert_eq!(profile.counts().requests[changes], [140, 0, 3, 3].into());
}

/// One large file moves for an hour, and no file ends in it.
#[test]
fn an_hour_of_one_upload_is_no_idle_hour() {
    let temp = TempDir::new().expect("temp dir");
    let mut daemon = Daemon::start(temp.path(), an_hour());
    let works = Counts {
        worked_ms: 1_000,
        ..Counts::default()
    };
    for second in 0..=7_200 {
        if second > 3_600 {
            daemon.shared().add("default", &works);
        }
        daemon.look(second);
    }
    let hours = rows_of(temp.path(), words::HOUR_SPAN_SECONDS);
    let idle: Vec<u64> = hours
        .iter()
        .filter(|row| row.profile == words::WHOLE_DAEMON)
        .map(|row| row.counts.usage.idle_ms / 60_000)
        .collect();
    // The first minute has the start in it.
    assert_eq!(idle, [59, 0]);
}

#[test]
fn the_counters_of_a_provider_count_from_the_last_look() {
    let mut profile = Profile::new();
    let sent = |sent, rate_limited| {
        [RequestCount {
            kind: vapor_providers::RequestKind::Upload,
            sent,
            rate_limited,
            failed: 0,
            unanswered: 0,
        }]
    };
    profile.statistics.sample(&sent(10, 1), 0);
    profile.statistics.sample(&sent(15, 1), 2);
    profile.statistics.sample(&sent(15, 1), 2);
    profile.look(1_000, &[]);
    let counts = profile.counts();
    let uploads = constants::request_kind::ALL
        .iter()
        .position(|kind| *kind == constants::request_kind::UPLOAD)
        .expect("a kind");
    assert_eq!(counts.requests[uploads], [15, 1, 0, 0].into());
    assert_eq!(counts.lost_events, 2);
}

/// Ten thousand changes at one time, and an executor that is full for a
/// hundred ticks. The limit is far above what it takes: it finds a look
/// that walks over every change.
#[test]
fn a_burst_of_changes_costs_next_to_nothing() {
    let mut profile = Profile::new();
    let names: Vec<String> = (0..words::FOLLOWED_CHANGES + 500)
        .map(|file| format!("folder/file-{file}"))
        .collect();
    let begun = Instant::now();
    for name in &names {
        profile.queue(0, name, 0);
    }
    assert_eq!(profile.statistics.changes.len(), words::FOLLOWED_CHANGES);
    let in_hand: Vec<(&str, InHand)> = names[..64]
        .iter()
        .map(|name| (name.as_str(), InHand::Moves))
        .collect();
    for tick in 0..100 {
        profile.look(tick * 250, &in_hand);
    }
    for name in &names {
        profile.done(30_000, uploaded(name));
    }
    let took = begun.elapsed();
    assert!(took < Duration::from_secs(3), "{took:?}");
    let up = profile.counts().up;
    assert_eq!(up.changed as usize, names.len());
    assert_eq!(up.times.files() as usize, words::FOLLOWED_CHANGES);
}

/// The daemon as a whole, with no profile.
struct Daemon {
    statistics: DaemonStatistics,
    start: Instant,
    began: SystemTime,
}

impl Daemon {
    fn start(directory: &Path, began: SystemTime) -> Self {
        let shared = Statistics::new(directory, false);
        shared.begin(began);
        Self {
            statistics: DaemonStatistics::new(shared),
            start: Instant::now(),
            began,
        }
    }

    fn look(&mut self, second: u64) {
        let since = Duration::from_secs(second);
        let sample = || {
            Some(Sample {
                inputs: ThrottleInputs {
                    vapor_cpu_time_millis: Some(second * 4),
                    vapor_memory_bytes: Some(50_000_000),
                    device_memory_bytes: Some(16_000_000_000),
                    ..ThrottleInputs::default()
                },
                processor_limit_percent: 15,
                memory_limit_percent: 10,
                moved: Default::default(),
            })
        };
        self.statistics
            .look(None, false, sample, self.began + since, self.start + since);
    }

    fn shared(&self) -> &Arc<Statistics> {
        &self.statistics.shared
    }
}

#[test]
fn a_file_that_cannot_be_written_costs_a_bounded_memory() {
    const ROWS: u64 = WAITING_ROWS as u64;
    let row = |began_ms, span_seconds| Row {
        profile: "default".to_string(),
        span_seconds,
        began_ms,
        counts: Counts::default(),
    };
    let short = |at| row(at, words::SHORT_SPAN_SECONDS);
    let hour = |at| row(at, words::HOUR_SPAN_SECONDS);
    let mut open = Open::default();
    open.waiting.extend((0..3).map(short));
    // A write has the first three in hand.
    assert_eq!(open.hand_over().len(), 3);
    open.waiting.extend((3..500).map(short));
    open.waiting.extend((500..700 + ROWS).map(hour));
    open.drop_what_is_too_much();
    let kept: Vec<u64> = open.waiting.iter().map(|row| row.began_ms).collect();
    let expected: Vec<u64> = (0..3).chain(700..700 + ROWS).collect();
    assert_eq!(kept, expected);
}

#[test]
fn a_write_that_broke_off_does_not_stop_the_next_one() {
    let mut open = Open {
        write: Some(std::thread::spawn(|| {})),
        writes_now: true,
        in_hand: 2,
        ..Open::default()
    };
    while open
        .write
        .as_ref()
        .is_some_and(|thread| !thread.is_finished())
    {
        std::thread::yield_now();
    }
    assert!(!open.is_written_now());
    assert_eq!(open.in_hand, 0);
}

fn an_hour() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_700_002_800)
}

fn rows_of(directory: &Path, span_seconds: u64) -> Vec<Row> {
    let history = read_history(directory).expect("history");
    history
        .rows
        .into_iter()
        .filter(|row| row.span_seconds == span_seconds)
        .collect()
}

#[test]
fn an_idle_hour_is_one_row_and_one_write() {
    let temp = TempDir::new().expect("temp dir");
    let mut daemon = Daemon::start(temp.path(), an_hour());
    // The start is something that happened: its span is written.
    for second in 0..=3_600 {
        daemon.look(second);
    }
    let writes = |directory: &Path| read_history(directory).expect("history").writes;
    let after_an_hour = writes(temp.path()).expect("writes");
    for second in 3_601..=7_200 {
        daemon.look(second);
    }
    assert_eq!(writes(temp.path()), Some(after_an_hour + 1));
    let hours = rows_of(temp.path(), words::HOUR_SPAN_SECONDS);
    assert_eq!(hours.len(), 2, "{hours:?}");
    let idle = &hours[1].counts;
    assert_eq!(idle.ran_ms, 3_600_000);
    assert_eq!(idle.usage.idle_ms, 3_600_000);
    assert_eq!(idle.usage.idle_processor_ms, 14_400);
    assert_eq!(idle.usage.memory_samples, 3_600);
    assert_eq!(rows_of(temp.path(), words::SHORT_SPAN_SECONDS).len(), 1);
}

/// A crash can come at any moment, and the minutes before it are the ones
/// that somebody asks about.
#[test]
fn a_minute_with_work_is_in_the_file_when_it_is_over() {
    let temp = TempDir::new().expect("temp dir");
    let mut daemon = Daemon::start(temp.path(), an_hour());
    for second in 0..=180 {
        if second < 120 {
            let one_file = Counts {
                up: vapor_shared::statistics::Files {
                    added: 1,
                    ..Default::default()
                },
                ..Counts::default()
            };
            daemon.shared().add("default", &one_file);
        }
        daemon.look(second);
        let written: u64 = rows_of(temp.path(), words::HOUR_SPAN_SECONDS)
            .iter()
            .map(|row| row.counts.up.added)
            .sum();
        // The work of a second comes before the look that ends a minute.
        let over = match second / 60 {
            0 => 0,
            1 => 61,
            _ => 120,
        };
        assert_eq!(written, over, "after {second} s");
    }
    // Three minutes, and one row for the five that they are in.
    let short = rows_of(temp.path(), words::SHORT_SPAN_SECONDS);
    let of_the_profile: Vec<&Row> = short
        .iter()
        .filter(|row| row.profile == "default")
        .collect();
    assert_eq!(of_the_profile.len(), 1, "{short:?}");
    assert_eq!(of_the_profile[0].counts.up.added, 120);
}

#[test]
fn a_restart_goes_on_in_the_row_of_the_hour() {
    let temp = TempDir::new().expect("temp dir");
    for run in 0..2 {
        let mut daemon = Daemon::start(temp.path(), an_hour() + Duration::from_secs(run * 100));
        let files = Counts {
            up: vapor_shared::statistics::Files {
                added: 3,
                ..Default::default()
            },
            ..Counts::default()
        };
        daemon.shared().add("default", &files);
        daemon.look(0);
        daemon.look(50);
        daemon
            .shared()
            .end(an_hour() + Duration::from_secs(run * 100 + 50));
    }
    for span in [words::HOUR_SPAN_SECONDS, words::SHORT_SPAN_SECONDS] {
        let rows = rows_of(temp.path(), span);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].profile, words::WHOLE_DAEMON);
        assert_eq!((rows[0].counts.starts, rows[0].counts.stops), (2, 0));
        assert_eq!(rows[0].counts.ran_ms, 100_000);
        assert_eq!(rows[1].counts.up.added, 6);
    }
}

#[test]
fn an_end_that_nobody_asked_for_is_counted_and_one_with_the_device_is_not() {
    let temp = TempDir::new().expect("temp dir");
    let stops = || -> u64 {
        rows_of(temp.path(), words::HOUR_SPAN_SECONDS)
            .iter()
            .map(|row| row.counts.stops)
            .sum()
    };
    let now = SystemTime::now();
    // The device started after the last write of this run.
    drop(Daemon::start(temp.path(), an_hour()));
    drop(Daemon::start(temp.path(), now));
    if vapor_platform::device::started_at().is_some() {
        assert_eq!(stops(), 0);
    }
    let before = stops();
    drop(Daemon::start(temp.path(), now));
    assert_eq!(stops(), before + 1);
    Daemon::start(temp.path(), now).shared().end(now);
    assert_eq!(stops(), before + 2);
    drop(Daemon::start(temp.path(), now));
    assert_eq!(stops(), before + 2);
}

/// The disk is full at the start. The crash that comes later still counts.
#[test]
fn a_run_whose_first_write_failed_is_known_to_the_file_later() {
    let temp = TempDir::new().expect("temp dir");
    std::fs::create_dir(file_in(temp.path())).expect("in the way");
    let now = SystemTime::now();
    let mut daemon = Daemon::start(temp.path(), now);
    vapor_platform::fs_ops::remove_empty_folder(&file_in(temp.path())).expect("out of the way");
    for second in 0..=60 {
        daemon.look(second);
    }
    drop(daemon);
    drop(Daemon::start(temp.path(), now + Duration::from_secs(120)));
    let stops: u64 = rows_of(temp.path(), words::HOUR_SPAN_SECONDS)
        .iter()
        .map(|row| row.counts.stops)
        .sum();
    assert_eq!(stops, 1);
}

/// The writes of the daemon run next to its ticks. Whatever the order, each
/// file is there one time.
#[test]
fn a_write_next_to_the_ticks_loses_and_doubles_nothing() {
    let temp = TempDir::new().expect("temp dir");
    let shared = Statistics::new(temp.path(), true);
    shared.begin(an_hour());
    let mut statistics = DaemonStatistics::new(shared.clone());
    let start = Instant::now();
    let one_file = Counts {
        up: vapor_shared::statistics::Files {
            added: 1,
            ..Default::default()
        },
        ..Counts::default()
    };
    for second in 0..6_000 {
        shared.add("default", &one_file);
        let since = Duration::from_secs(second);
        statistics.look(None, false, || None, an_hour() + since, start + since);
    }
    shared.end(an_hour() + Duration::from_secs(6_000));
    let written: u64 = rows_of(temp.path(), words::HOUR_SPAN_SECONDS)
        .iter()
        .map(|row| row.counts.up.added)
        .sum();
    assert_eq!(written, 6_000);
    assert!(
        shared
            .not_written()
            .1
            .iter()
            .all(|row| row.counts.up.added == 0)
    );
}

#[test]
fn a_row_that_does_not_read_counts_as_nothing_and_the_others_stay() {
    let temp = TempDir::new().expect("temp dir");
    Daemon::start(temp.path(), an_hour())
        .shared()
        .end(an_hour());
    let connection = Connection::open(file_in(temp.path())).expect("the file");
    connection
        .execute(
            "INSERT INTO history VALUES ('default', 3600, 0, CAST(x'ff00' AS TEXT))",
            [],
        )
        .expect("a damaged row");
    let hours = rows_of(temp.path(), words::HOUR_SPAN_SECONDS);
    assert_eq!(hours.len(), 2);
    assert_eq!(hours[0].counts, Counts::default());
    assert_eq!(hours[1].counts.starts, 1);
}

#[test]
fn old_rows_go_and_the_hours_stay_longer() {
    let temp = TempDir::new().expect("temp dir");
    let at = |days: u64| an_hour() + Duration::from_secs(days * 86_400);
    for days in [0, 1, 4] {
        Daemon::start(temp.path(), at(days)).shared().end(at(days));
    }
    assert_eq!(rows_of(temp.path(), words::SHORT_SPAN_SECONDS).len(), 1);
    assert_eq!(rows_of(temp.path(), words::HOUR_SPAN_SECONDS).len(), 3);
    Daemon::start(temp.path(), at(40)).shared().end(at(40));
    assert_eq!(rows_of(temp.path(), words::HOUR_SPAN_SECONDS).len(), 1);
}

#[test]
fn a_file_that_can_never_serve_goes_aside_and_the_count_begins_again() {
    for damage in ["text", "version"] {
        let temp = TempDir::new().expect("temp dir");
        let file = file_in(temp.path());
        if damage == "text" {
            std::fs::write(&file, "this is no database, and it is long enough to tell")
                .expect("a damaged file");
        } else {
            let connection = Connection::open(&file).expect("a database");
            connection
                .execute_batch("CREATE TABLE history (x); PRAGMA user_version = 99;")
                .expect("another version");
            assert!(matches!(
                read_history(temp.path()),
                Err(StatisticsError::OtherVersion(99))
            ));
        }
        Daemon::start(temp.path(), an_hour())
            .shared()
            .end(an_hour());
        assert_eq!(rows_of(temp.path(), words::HOUR_SPAN_SECONDS).len(), 1);
        let aside = temp.path().join(format!(
            "{}{}",
            constants::runtime::STATISTICS_DATABASE_FILE_NAME,
            words::SET_ASIDE_SUFFIX
        ));
        assert!(aside.exists(), "{damage}");
    }
}

/// The daemon runs for weeks and writes each minute.
#[test]
fn the_log_of_the_file_stays_small_after_many_writes() {
    let temp = TempDir::new().expect("temp dir");
    let file = file_in(temp.path());
    let log = log_of(&file);
    let write = |turn: u64, ends: bool| {
        let rows = (0..8)
            .map(|profile| Row {
                profile: format!("{profile}-{}", "x".repeat(3_000)),
                span_seconds: words::HOUR_SPAN_SECONDS,
                began_ms: BASE_MS + turn % 24 * 3_600_000,
                counts: Counts {
                    starts: 1,
                    ..Counts::default()
                },
            })
            .collect();
        let write = Write {
            rows,
            now_ms: BASE_MS + turn * 60_000,
            begins: false,
            ends,
        };
        add_to_the_file(&file, &write).expect("written");
    };
    let size = || std::fs::metadata(&log).expect("the log").len();
    let mut most = 0;
    for turn in 0..130 {
        write(turn, false);
        most = most.max(size());
    }
    // The log of one write with these long names is far below the rest.
    assert!(most < 2 * words::FILE_LOG_MOST_BYTES, "{most} bytes");

    // The write at the end of a daemon moves nothing, however long the log is.
    let before = std::fs::read(&file).expect("the file");
    for turn in 130..260 {
        write(turn, true);
    }
    assert!(size() > 3_000_000, "{} bytes after 130 ends", size());
    assert!(
        before == std::fs::read(&file).expect("the file"),
        "it moved"
    );
    write(260, false);
    // The next run moves it, and its first write is in the new log. So the
    // last write of that run is not the one that waits for the disk.
    assert!(size() > 0 && size() < words::FILE_LOG_MOST_BYTES);
}

/// Without its log a file that went aside misses its last rows.
#[test]
fn a_file_that_goes_aside_takes_its_log_along() {
    let temp = TempDir::new().expect("temp dir");
    let file = file_in(temp.path());
    let connection = Connection::open(&file).expect("a database");
    connection
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE history (x); PRAGMA user_version = 99;",
        )
        .expect("another version");
    connection
        .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .expect("the log stays");
    drop(connection);
    let log = std::fs::read(log_of(&file)).expect("the log");
    assert!(!log.is_empty());

    Daemon::start(temp.path(), an_hour())
        .shared()
        .end(an_hour());
    let rows = rows_of(temp.path(), words::HOUR_SPAN_SECONDS);
    assert_eq!(rows.iter().map(|row| row.counts.starts).sum::<u64>(), 1);
    let aside = temp.path().join(format!(
        "{}{}",
        constants::runtime::STATISTICS_DATABASE_FILE_NAME,
        words::SET_ASIDE_SUFFIX
    ));
    let aside_log = log_of(&aside);
    assert_eq!(std::fs::read(&aside_log).expect("its log"), log);
    let version: i64 = Connection::open(&aside)
        .expect("open")
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("it reads with its log");
    assert_eq!(version, 99);

    // The next one has no log, and does not get the one of the file before.
    for end in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(file.with_extension(format!("sqlite{end}")));
    }
    std::fs::write(&aside_log, &log).expect("the log of the file before");
    std::fs::write(&file, "no database".repeat(20)).expect("damage");
    Daemon::start(temp.path(), an_hour())
        .shared()
        .end(an_hour());
    assert!(!aside_log.exists());
}

/// The process of the daemon ends, and no write of it waited for the disk.
#[test]
fn a_write_leaves_the_log_where_it_is() {
    let temp = TempDir::new().expect("temp dir");
    let file = file_in(temp.path());
    Daemon::start(temp.path(), an_hour())
        .shared()
        .end(an_hour());
    let alone = temp.path().join("alone.sqlite");
    std::fs::copy(&file, &alone).expect("a copy of the file with no log");
    Connection::open(&alone)
        .expect("open")
        .query_row("SELECT count(*) FROM history", [], |row| {
            row.get::<_, i64>(0)
        })
        .expect_err("the log went into the file");
}

/// `1.0.0-alpha.2` wrote the file with a rollback journal. This version keeps
/// its numbers, and a user can go back.
#[test]
fn a_file_of_the_first_published_version_keeps_its_numbers_both_ways() {
    let temp = TempDir::new().expect("temp dir");
    let file = file_in(temp.path());
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/published/1.0.0-alpha.2/vapor-dir/state/statistics.sqlite"
        ),
        &file,
    )
    .expect("the published file");
    let written = |path: &std::path::Path| -> Vec<(String, i64, i64, String)> {
        let connection = Connection::open(path).expect("open");
        let mut statement = connection
            .prepare("SELECT profile, span, began, counts FROM history ORDER BY 1, 2, 3")
            .expect("read");
        let rows = statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .expect("rows");
        rows.map(|row| row.expect("a row")).collect()
    };
    let before = written(&file);
    assert!(before.len() > 4, "{before:?}");
    // The day after the file was written, so no row is too old.
    let newest = before.iter().map(|row| row.2).max().expect("a row");
    let next_day = SystemTime::UNIX_EPOCH
        + Duration::from_millis(u64::try_from(newest).expect("a time") + 86_400_000);
    Daemon::start(temp.path(), next_day).shared().end(next_day);
    let after = written(&file);
    for row in &before {
        assert!(after.contains(row), "{row:?} is gone: {after:?}");
    }
    assert!(after.len() > before.len(), "nothing was added");

    // As that version opens it, with no setting of its own, while the rows are
    // still in the log.
    Daemon::start(temp.path(), next_day).shared().end(next_day);
    assert!(std::fs::metadata(log_of(&file)).expect("the log").len() > 0);
    let mut older = Connection::open(&file).expect("open");
    let transaction = older
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .expect("begin");
    transaction
        .execute(
            "INSERT INTO history (profile, span, began, counts) VALUES ('older', 300, 0, '{}')",
            [],
        )
        .expect("add");
    transaction.commit().expect("commit");
    drop(older);
    assert_eq!(written(&file).len(), after.len() + 1);
}

#[test]
fn a_file_that_cannot_be_written_now_gets_everything_later() {
    let temp = TempDir::new().expect("temp dir");
    // A folder in the place of the file: every open fails.
    std::fs::create_dir(file_in(temp.path())).expect("in the way");
    let mut daemon = Daemon::start(temp.path(), an_hour());
    let one_file = Counts {
        up: vapor_shared::statistics::Files {
            added: 1,
            ..Default::default()
        },
        ..Counts::default()
    };
    for second in 0..=1_200 {
        if second % 300 == 10 {
            daemon.shared().add("default", &one_file);
        }
        daemon.look(second);
    }
    let kept: u64 = daemon
        .shared()
        .not_written()
        .1
        .iter()
        .filter(|row| row.span_seconds == words::HOUR_SPAN_SECONDS)
        .map(|row| row.counts.up.added)
        .sum();
    assert_eq!(kept, 4);
    vapor_platform::fs_ops::remove_empty_folder(&file_in(temp.path())).expect("out of the way");
    for second in 1_201..=1_500 {
        daemon.look(second);
    }
    let written: u64 = rows_of(temp.path(), words::HOUR_SPAN_SECONDS)
        .iter()
        .map(|row| row.counts.up.added)
        .sum();
    assert_eq!(written, 4);
    // What is written is not told a second time.
    let (number, rows) = daemon.shared().not_written();
    assert_eq!(number, read_history(temp.path()).expect("history").writes);
    assert!(rows.iter().all(|row| row.counts.up.added == 0), "{rows:?}");
}

#[test]
fn a_removed_profile_takes_its_rows_along() {
    let temp = TempDir::new().expect("temp dir");
    let daemon = Daemon::start(temp.path(), an_hour());
    let ran = Counts {
        ran_ms: 1_000,
        ..Counts::default()
    };
    daemon.shared().add("one", &ran);
    daemon.shared().add("two", &ran);
    daemon.shared().end(an_hour());
    daemon.shared().add("one", &ran);
    daemon.shared().forget("one");
    forget_in_the_file(temp.path(), "one").expect("the rows go");
    daemon.shared().end(an_hour());
    let rows = rows_of(temp.path(), words::HOUR_SPAN_SECONDS);
    let profiles: Vec<&str> = rows.iter().map(|row| row.profile.as_str()).collect();
    assert_eq!(profiles, [words::WHOLE_DAEMON, "two"]);
    // With no file there is nothing to do, and none is made.
    let empty = TempDir::new().expect("temp dir");
    forget_in_the_file(empty.path(), "one").expect("nothing to do");
    assert!(!file_in(empty.path()).exists());
}
