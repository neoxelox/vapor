//! Tells an app that what it shows is old.
//!
//! Each status that the daemon publishes, and each new entry of the
//! timeline, is compared with the one before. A difference that a user
//! can see sends one message with no content, and the app reads then
//! (`vapor_platform::app_messages`). An idle daemon sends nothing.
//!
//! A figure that moves all the time counts for nothing: the load, the
//! rate, the requests, the seconds until a try. [`Seen::of`] names every
//! field of the status, so a new field does not compile until somebody
//! says what it is.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use vapor_platform::{AppMessages, Topic};
use vapor_shared::{RunState, ThrottleState, constants};

use crate::ipc_service::DaemonStatusSnapshot;
use crate::logging;

const GAP: Duration = Duration::from_millis(constants::engine::APP_MESSAGE_GAP_MILLIS);
/// A small file waits in the queue and is done in one moment. One message
/// says both, and the end does not wait for the gap after the start.
const PROGRESS_SETTLES: Duration =
    Duration::from_millis(constants::engine::STATUS_BUSY_REPUBLISH_MILLIS);
const WORK_SHOWS_AFTER: Duration =
    Duration::from_millis(constants::engine::WORK_SHOWS_AFTER_MILLIS);

/// What a text of the daemon says, without its figures and the unit after
/// each: "goes on in 2 min" and "goes on in 59 s" say the same.
fn words(text: &str) -> Vec<&str> {
    let mut follows_a_figure = false;
    text.split_whitespace()
        .filter(|word| {
            let has_a_figure = word.contains(|letter: char| letter.is_ascii_digit());
            let counts = !has_a_figure && !follows_a_figure;
            follows_a_figure = has_a_figure;
            counts
        })
        .collect()
}

/// What a status shows, as one number for each topic.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Seen {
    state: u64,
    progress: u64,
}

impl Seen {
    /// `settings` counts the changes of `vapor.json` that the daemon took.
    fn of(status: &DaemonStatusSnapshot, settings: u64) -> Self {
        let DaemonStatusSnapshot {
            run_state,
            run_reason,
            throttle_state,
            provider,
            pause_problem,
            restart_required,
            blocked_files,
            profiles,
            // Sums of what the profiles say.
            queued: _,
            failed: _,
            blocked: _,
            decisions: _,
            reconcile: _,
            mirror: _,
            waiting_for_writer: _,
            // `settings` tells of a change of these.
            profiles_with_no_row: _,
            // Its figures move with the load.
            throttle_reason: _,
            resources: _,
            // For a person who looks for a fault, and reads again.
            keeps_awake: _,
            suppressed_echoes: _,
            dropped_events: _,
            work_items: _,
            diagnostics_truncated: _,
        } = status;
        let (mut state, mut progress) = (DefaultHasher::new(), DefaultHasher::new());
        (
            settings,
            run_state,
            words(run_reason),
            // Any other pace shows only next to work (`send_due`).
            *throttle_state == ThrottleState::Suspended,
            provider,
            pause_problem,
            restart_required,
        )
            .hash(&mut state);
        throttle_state.wire_name().hash(&mut progress);
        for file in blocked_files {
            (&file.profile_id, &file.path, words(&file.reason)).hash(&mut progress);
            file.attempts.hash(&mut progress);
        }
        for profile in profiles {
            let vapor_ipc::ProfileStatus {
                id,
                name,
                provider,
                sync_mode,
                run,
                reconcile,
                queued,
                failed,
                blocked,
                decisions,
                decisions_revision,
                mirror,
                suspended,
                sign_in_required,
                local_root_unknown,
                local_root_full,
                unread_rules,
                cloud_unreachable,
                refused_folder,
                ignored_paths,
                other_volume_folder_count,
                other_volume_folders,
                waiting_for_writer,
                throttle,
                round,
                requests: _,
                small_lanes: _,
            } = profile;
            (id, name, provider, sync_mode).hash(&mut state);
            (&run.state, words(&run.reason)).hash(&mut state);
            (failed, blocked, decisions, decisions_revision).hash(&mut state);
            (suspended, sign_in_required, local_root_unknown).hash(&mut state);
            (local_root_full, unread_rules, cloud_unreachable).hash(&mut state);
            refused_folder.hash(&mut state);

            throttle
                .as_ref()
                .map(|pace| &pace.state)
                .hash(&mut progress);
            (id, queued, &reconcile.state, words(&reconcile.detail)).hash(&mut progress);
            (mirror.reverts, mirror.deletes, ignored_paths).hash(&mut progress);
            (other_volume_folder_count, other_volume_folders).hash(&mut progress);
            (waiting_for_writer.local, waiting_for_writer.cloud).hash(&mut progress);
            if let Some(round) = round {
                let vapor_ipc::SyncRoundStatus {
                    first,
                    files,
                    done,
                    counting,
                    still_since_ms,
                    still_reason,
                    full_speed,
                    bytes_left: _,
                    seconds_left: _,
                } = round;
                (first, files, done, counting, still_since_ms).hash(&mut progress);
                full_speed.hash(&mut progress);
                still_reason.as_deref().map(words).hash(&mut progress);
            }
        }
        Self {
            state: state.finish(),
            progress: progress.finish(),
        }
    }
}

/// The messages of one topic: at most one in each [`GAP`], and the last
/// change always goes out.
#[derive(Debug)]
struct Pending {
    topic: Topic,
    /// How long the first change waits for the ones right after it.
    settles: Duration,
    /// The first change that no message told yet.
    changed_at: Option<Instant>,
    sent_at: Option<Instant>,
}

impl Pending {
    fn new(topic: Topic, settles: Duration) -> Self {
        Self {
            topic,
            settles,
            changed_at: None,
            sent_at: None,
        }
    }

    fn note(&mut self, changed: bool, now: Instant) {
        if changed {
            self.changed_at.get_or_insert(now);
        }
    }

    /// When the message about the change goes out.
    fn due_at(&self) -> Option<Instant> {
        let settled = self.changed_at? + self.settles;
        Some(
            self.sent_at
                .map_or(settled, |sent_at| settled.max(sent_at + GAP)),
        )
    }
}

pub struct ChangeMessages {
    messages: Arc<dyn AppMessages>,
    seen: Option<Seen>,
    /// The last entry of the timeline.
    entry: u64,
    /// Since when each profile has work, by its id.
    works_since: BTreeMap<String, Instant>,
    /// The profiles whose work shows, and the pace of it. Work that ends
    /// sooner never shows, so that one saved file does not change the sign
    /// of an app twice.
    shown_work: Option<(Vec<String>, ThrottleState)>,
    pace: ThrottleState,
    state: Pending,
    progress: Pending,
    send_fails: bool,
}

impl ChangeMessages {
    pub fn new(messages: Arc<dyn AppMessages>) -> Self {
        Self {
            messages,
            seen: None,
            entry: 0,
            works_since: BTreeMap::new(),
            shown_work: None,
            pace: ThrottleState::Light,
            state: Pending::new(Topic::State, Duration::ZERO),
            progress: Pending::new(Topic::Progress, PROGRESS_SETTLES),
            send_fails: false,
        }
    }

    /// Compares a status with the one before. It sends nothing: an app
    /// would read the old one until the new one is published.
    pub fn look(&mut self, status: &DaemonStatusSnapshot, settings: u64, now: Instant) {
        let seen = Seen::of(status, settings);
        let before = self.seen.replace(seen);
        let state = before.map(|before| before.state) != Some(seen.state);
        self.state.note(state, now);
        let progress = before.map(|before| before.progress) != Some(seen.progress);
        self.progress.note(progress, now);

        self.pace = status.throttle_state;
        // A profile that is paused or held shows that, whatever waits in it.
        let works = |profile: &&vapor_ipc::ProfileStatus| {
            profile.run.state == RunState::Running.wire_name()
                && (profile.queued > 0
                    || profile.reconcile.state != constants::reconcile_state::IDLE)
        };
        self.works_since = status
            .profiles
            .iter()
            .filter(works)
            .map(|profile| {
                let since = self.works_since.get(&profile.id).copied();
                (profile.id.clone(), since.unwrap_or(now))
            })
            .collect();
    }

    /// Sends what is due. `entry` is the last sequence of the timeline.
    pub fn send_due(&mut self, entry: u64, now: Instant) {
        self.progress.note(entry != self.entry, now);
        self.entry = entry;

        let shown: Vec<String> = self
            .works_since
            .iter()
            .filter(|(_, since)| **since + WORK_SHOWS_AFTER <= now)
            .map(|(id, _)| id.clone())
            .collect();
        let shown_work = (!shown.is_empty()).then_some((shown, self.pace));
        self.state.note(shown_work != self.shown_work, now);
        self.shown_work = shown_work;

        for pending in [&mut self.state, &mut self.progress] {
            if pending.due_at().is_some_and(|due_at| due_at <= now) {
                pending.changed_at = None;
                pending.sent_at = Some(now);
                let result = self.messages.send(pending.topic);
                note_a_send(&result, &mut self.send_fails);
            }
        }
    }

    /// How long nothing is due.
    pub fn rest(&self, now: Instant) -> Option<Duration> {
        let work = self
            .works_since
            .values()
            .map(|since| *since + WORK_SHOWS_AFTER)
            .filter(|shows_at| *shows_at > now);
        [self.state.due_at(), self.progress.due_at()]
            .into_iter()
            .flatten()
            .chain(work)
            .min()
            .map(|due_at| due_at.saturating_duration_since(now))
    }
}

/// A host that refuses the messages refuses each one, so one line says so.
/// The timer of an app still finds every change.
fn note_a_send(result: &std::io::Result<()>, fails: &mut bool) {
    if result.is_err() == *fails {
        return;
    }
    *fails = result.is_err();
    match result {
        Ok(()) => logging::info("The messages to the app work again", &[]),
        Err(error) => logging::warning(
            "The app gets no message about a change; it shows each one within half a minute",
            &[("error", error.to_string())],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_ipc::{ProfileStatus, StateReason};
    use vapor_platform::InMemoryAppMessages;

    fn status() -> DaemonStatusSnapshot {
        DaemonStatusSnapshot {
            run_state: "running".to_string(),
            profiles: vec![ProfileStatus {
                id: "home".to_string(),
                run: StateReason {
                    state: "running".to_string(),
                    reason: String::new(),
                },
                reconcile: vapor_ipc::ReconcileStatus {
                    state: constants::reconcile_state::IDLE.to_string(),
                    detail: String::new(),
                },
                throttle: Some(StateReason::default()),
                ..ProfileStatus::default()
            }],
            ..DaemonStatusSnapshot::default()
        }
    }

    struct Fixture {
        messages: ChangeMessages,
        sent: InMemoryAppMessages,
        now: Instant,
    }

    impl Fixture {
        /// After the first messages, long enough ago for the next ones.
        fn at_rest() -> Self {
            let sent = InMemoryAppMessages::for_install("test");
            let mut fixture = Self {
                messages: ChangeMessages::new(Arc::new(sent.clone())),
                sent,
                now: Instant::now(),
            };
            assert_eq!(fixture.settle(&status()), (1, 1), "the first answer");
            fixture.pass(60_000);
            assert_eq!(fixture.messages.rest(fixture.now), None);
            fixture
        }

        /// The messages that the status gives at this moment: how many of
        /// the state, and how many of the progress.
        fn show(&mut self, status: &DaemonStatusSnapshot) -> (usize, usize) {
            self.messages.look(status, 0, self.now);
            self.pass(0)
        }

        /// The same, and those that come once the change settled.
        fn settle(&mut self, status: &DaemonStatusSnapshot) -> (usize, usize) {
            let at_once = self.show(status);
            let later = self.pass(PROGRESS_SETTLES.as_millis() as u64);
            (at_once.0 + later.0, at_once.1 + later.1)
        }

        fn pass(&mut self, millis: u64) -> (usize, usize) {
            let count = |sent: &InMemoryAppMessages| {
                (sent.count(Topic::State), sent.count(Topic::Progress))
            };
            let before = count(&self.sent);
            self.now += Duration::from_millis(millis);
            self.messages.send_due(self.messages.entry, self.now);
            let after = count(&self.sent);
            (after.0 - before.0, after.1 - before.1)
        }
    }

    #[test]
    fn what_a_user_sees_sends_a_message_and_a_figure_that_always_moves_sends_none() {
        type Change = fn(&mut DaemonStatusSnapshot);
        let of_the_state: &[(&str, Change)] = &[
            ("run state", |s| s.run_state = "error".to_string()),
            ("reason", |s| s.run_reason = "why".to_string()),
            ("no pace", |s| s.throttle_state = ThrottleState::Suspended),
            ("restart", |s| {
                s.restart_required = Some("restart".to_string())
            }),
            ("a profile", |s| s.profiles.push(ProfileStatus::default())),
            ("name", |s| s.profiles[0].name = "Home".to_string()),
            ("mode", |s| {
                s.profiles[0].sync_mode = "pull-only".to_string()
            }),
            ("run", |s| s.profiles[0].run.state = "paused".to_string()),
            ("why", |s| s.profiles[0].run.reason = "why".to_string()),
            ("failed", |s| s.profiles[0].failed = 1),
            ("blocked", |s| s.profiles[0].blocked = 1),
            ("question", |s| s.profiles[0].decisions = 1),
            ("words", |s| s.profiles[0].decisions_revision = 1),
            ("held", |s| s.profiles[0].suspended = true),
            ("sign-in", |s| s.profiles[0].sign_in_required = true),
            ("folder", |s| s.profiles[0].local_root_unknown = true),
            ("disk", |s| s.profiles[0].local_root_full = true),
            ("rules", |s| s.profiles[0].unread_rules = Some(1)),
            ("cloud", |s| s.profiles[0].cloud_unreachable = Some(true)),
            ("refused", |s| {
                s.profiles[0].refused_folder = Some(vapor_ipc::RefusedFolder::default())
            }),
        ];
        let of_the_progress: &[(&str, Change)] = &[
            ("pace", |s| s.throttle_state = ThrottleState::Idle),
            ("its pace", |s| {
                s.profiles[0].throttle = Some(StateReason {
                    state: "idle".to_string(),
                    reason: String::new(),
                })
            }),
            ("queue", |s| s.profiles[0].queued = 1),
            ("scan", |s| {
                s.profiles[0].reconcile.state = "running".to_string()
            }),
            ("what it scans", |s| {
                s.profiles[0].reconcile.detail = "a".to_string()
            }),
            ("mirror", |s| s.profiles[0].mirror.reverts = 1),
            ("ignored", |s| s.profiles[0].ignored_paths = Some(1)),
            ("disks", |s| {
                s.profiles[0].other_volume_folder_count = Some(1)
            }),
            ("written", |s| s.profiles[0].waiting_for_writer.local = 1),
            ("a try", |s| {
                s.blocked_files.push(vapor_ipc::BlockedFile::default())
            }),
            ("a sync", |s| s.profiles[0].round = Some(Default::default())),
            ("a file that is done", |s| {
                s.profiles[0].round = Some(vapor_ipc::SyncRoundStatus {
                    done: 1,
                    ..Default::default()
                })
            }),
            ("a sync that stands still", |s| {
                s.profiles[0].round = Some(vapor_ipc::SyncRoundStatus {
                    still_since_ms: Some(1),
                    ..Default::default()
                })
            }),
        ];
        let of_nothing: &[(&str, Change)] = &[
            ("load", |s| s.throttle_reason = "load 71%".to_string()),
            ("the load of a profile", |s| {
                s.profiles[0].throttle = Some(StateReason {
                    state: String::new(),
                    reason: "load 71%".to_string(),
                })
            }),
            ("use", |s| s.resources = Some(Default::default())),
            ("requests", |s| {
                s.profiles[0].requests.push(Default::default())
            }),
            ("lanes", |s| {
                s.profiles[0].small_lanes = Some(Default::default())
            }),
            ("echoes", |s| s.suppressed_echoes = 1),
        ];
        for (changes, expected) in [
            (of_the_state, (1, 0)),
            (of_the_progress, (0, 1)),
            (of_nothing, (0, 0)),
        ] {
            for (what, change) in changes {
                let mut fixture = Fixture::at_rest();
                let mut status = status();
                change(&mut status);
                let (state, progress) = fixture.settle(&status);
                // A profile that comes has numbers too.
                let seen = if state > 0 { (state, 0) } else { (0, progress) };
                assert_eq!(seen, expected, "{what}");
                assert_eq!(fixture.settle(&status), (0, 0), "{what}: one time");
            }
        }
    }

    #[test]
    fn a_change_goes_out_at_once_and_the_ones_after_it_as_one_with_the_last_never_lost() {
        let mut fixture = Fixture::at_rest();
        let mut status = status();
        let mut sent = 0;
        for count in 1..=20 {
            status.profiles[0].failed = count;
            sent += fixture.show(&status).0;
            assert_eq!(sent, 1, "only the first one, at once");
            fixture.now += Duration::from_millis(50);
        }
        let rest = fixture.messages.rest(fixture.now).expect("one waits");
        assert_eq!(rest, GAP - Duration::from_millis(20 * 50));
        assert_eq!(
            fixture.pass(rest.as_millis() as u64),
            (1, 0),
            "the last one"
        );
        assert_eq!(fixture.messages.rest(fixture.now), None);
    }

    /// An app that read between the two would show the first one for good.
    #[test]
    fn a_change_that_goes_back_is_told_too() {
        let mut fixture = Fixture::at_rest();
        let mut changed = status();
        changed.profiles[0].failed = 1;
        assert_eq!(fixture.show(&changed), (1, 0));
        changed.profiles[0].failed = 2;
        assert_eq!(fixture.show(&changed), (0, 0));
        changed.profiles[0].failed = 1;
        assert_eq!(fixture.show(&changed), (0, 0));
        assert_eq!(fixture.pass(GAP.as_millis() as u64), (1, 0));
    }

    #[test]
    fn work_changes_the_sign_of_an_app_only_when_it_lasts() {
        let works = |works: bool| {
            let mut status = status();
            status.profiles[0].queued = works.into();
            status
        };
        let mut fixture = Fixture::at_rest();
        assert_eq!(fixture.show(&works(true)).0, 0);
        fixture.now += Duration::from_millis(1_900);
        assert_eq!(fixture.show(&works(false)).0, 0, "a saved file");
        assert_eq!(fixture.pass(10_000).0, 0);

        assert_eq!(fixture.settle(&works(true)).0, 0);
        let rest = fixture
            .messages
            .rest(fixture.now)
            .expect("the work can last");
        assert_eq!(rest, WORK_SHOWS_AFTER - PROGRESS_SETTLES);
        assert_eq!(fixture.pass(rest.as_millis() as u64).0, 1, "it shows");
        assert_eq!(fixture.pass(600_000).0, 0, "one time");
        let mut slower = works(true);
        slower.throttle_state = ThrottleState::Throttled;
        assert_eq!(fixture.show(&slower).0, 1, "with its pace");
        fixture.now += GAP;
        assert_eq!(fixture.show(&works(false)).0, 1, "and its end does");
        fixture.now += GAP;
        let mut rests = works(false);
        rests.throttle_state = ThrottleState::Throttled;
        assert_eq!(
            fixture.show(&rests).0,
            0,
            "the pace of no work shows nowhere"
        );
    }

    #[test]
    fn work_that_a_pause_holds_shows_no_pace() {
        let mut fixture = Fixture::at_rest();
        let mut paused = status();
        paused.profiles[0].queued = 1;
        paused.profiles[0].run.state = "paused".to_string();
        assert_eq!(fixture.show(&paused).0, 1, "the pause");
        fixture.pass(60_000);
        for pace in [ThrottleState::Idle, ThrottleState::Throttled] {
            paused.throttle_state = pace;
            assert_eq!(fixture.show(&paused).0, 0);
            assert_eq!(fixture.pass(60_000).0, 0);
        }
    }

    /// Ten minutes of each text that has a figure in it, as the daemon
    /// writes it.
    #[test]
    fn a_figure_that_counts_in_a_text_sends_nothing_and_another_cause_does() {
        let left = |second: u64| vapor_shared::duration_text(Duration::from_secs(600 - second));
        let free = |second: u64| vapor_shared::size_text(900_000_000 + second * 7_000_000);
        type Texts<'a> = &'a dyn Fn(u64, &mut DaemonStatusSnapshot);
        let texts: [(&str, Texts); 5] = [
            ("a scan that stopped", &|second, status| {
                status.profiles[0].reconcile.detail = format!(
                    "waiting: Drive rate limit exceeded (429); goes on in {}",
                    left(second)
                );
            }),
            ("a scan that the load holds", &|second, status| {
                status.profiles[0].reconcile.detail = format!(
                    "waiting: the CPU load outside Vapor was {}%, at or above 60%",
                    60 + second % 40
                );
            }),
            ("a large file that moves", &|second, status| {
                status.profiles[0].round = Some(vapor_ipc::SyncRoundStatus {
                    files: 1,
                    bytes_left: 1_000_000 - second,
                    seconds_left: Some(600 - second.min(600)),
                    ..Default::default()
                });
            }),
            ("downloads that wait for room", &|second, status| {
                let reason = format!(
                    "downloads wait: a.mov needs 3.0 GiB; {} is free, and 1.0 GiB stays free",
                    free(second)
                );
                status.profiles[0].run.reason.clone_from(&reason);
                status.run_reason = reason;
            }),
            ("a file that is tried again", &|second, status| {
                status.blocked_files = vec![vapor_ipc::BlockedFile {
                    reason: format!("the cloud gave no answer; next try in {}", left(second)),
                    ..Default::default()
                }];
            }),
        ];
        for (what, text) in texts {
            let mut fixture = Fixture::at_rest();
            let mut status = status();
            text(0, &mut status);
            let first = fixture.settle(&status);
            assert_eq!(first.0 + first.1, 1, "{what}: the text comes");
            fixture.pass(60_000);
            for second in 1..600 {
                fixture.now += Duration::from_secs(1);
                text(second, &mut status);
                assert_eq!(fixture.show(&status), (0, 0), "{what}, second {second}");
            }
            fixture.pass(60_000);
            status.profiles[0].reconcile.detail = "waiting: another cause".to_string();
            assert_eq!(fixture.settle(&status), (0, 1), "{what}: another cause");
        }
    }

    #[test]
    fn an_entry_of_the_timeline_is_told_to_the_one_who_looks() {
        let mut fixture = Fixture::at_rest();
        fixture.messages.send_due(7, fixture.now);
        assert_eq!(fixture.pass(1_000), (0, 1));
        assert_eq!(fixture.pass(600_000), (0, 0));
    }

    /// The end of the file would wait for the gap after its start.
    #[test]
    fn a_file_that_is_done_in_a_moment_gives_one_message() {
        let mut fixture = Fixture::at_rest();
        let mut queued = status();
        queued.profiles[0].queued = 1;
        assert_eq!(fixture.show(&queued), (0, 0));
        fixture.now += Duration::from_millis(20);
        fixture.messages.look(&status(), 0, fixture.now);
        fixture.messages.send_due(7, fixture.now);
        let rest = fixture.messages.rest(fixture.now).expect("one waits");
        assert_eq!(rest, PROGRESS_SETTLES - Duration::from_millis(20));
        assert_eq!(fixture.pass(rest.as_millis() as u64), (0, 1));
        assert_eq!(fixture.pass(600_000), (0, 0));
    }
}
