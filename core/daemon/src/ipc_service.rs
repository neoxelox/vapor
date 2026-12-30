//! Daemon-side `vapor_ipc::Service` implementation.
//!
//! Adapts the runtime's published snapshots into the wire shapes of
//! the current IPC schema: aggregate and per-profile status,
//! per-intent "why stuck" diagnostics, the bounded activity timeline,
//! and the control endpoints. The runtime publishes a fresh snapshot
//! when something observable changed; IPC handler threads never reach
//! into the runtime itself.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use vapor_ipc::{
    AckResponse, DiagnosticsResponse, MirrorCounts, ProfileStatus, ReconcileStatus,
    ResourcesStatus, Service, StateReason, StatsResponse, StatsRow, StatusResponse, TimelineEntry,
    TimelineResponse, WorkItem, WriterWait, daemon_supported_versions,
};
use vapor_shared::ThrottleState;
use vapor_shared::constants;

use crate::DaemonApp;
use crate::runtime_control::{ControlRequest, RuntimeControl};
use crate::statistics::Statistics;
use crate::timeline::TimelineBuffer;

/// Snapshot of the runtime's view that the IPC server hands out.
/// Updated by the runtime tick loop so IPC reflects the latest
/// decision. Every field defaults so single-profile composition tests
/// can publish the minimal shape.
#[derive(Clone, Debug)]
pub struct DaemonStatusSnapshot {
    pub run_state: String,
    pub run_reason: String,
    pub throttle_state: ThrottleState,
    pub provider: String,
    pub throttle_reason: String,
    pub queued: u64,
    pub failed: u64,
    pub blocked: u64,
    pub blocked_files: Vec<vapor_ipc::BlockedFile>,
    pub decisions: u64,
    pub suppressed_echoes: u64,
    pub reconcile: ReconcileStatus,
    pub mirror: MirrorCounts,
    pub waiting_for_writer: WriterWait,
    pub dropped_events: u64,
    pub profiles: Vec<ProfileStatus>,
    pub work_items: Vec<WorkItem>,
    pub diagnostics_truncated: bool,
    pub resources: Option<ResourcesStatus>,
    /// What the user paused is not saved, or could not be read.
    pub pause_problem: Option<String>,
    /// The profiles of the configuration that `profiles` does not show.
    pub profiles_with_no_row: Vec<String>,
    /// Set when a restart-required configuration key changed under the
    /// running daemon; names the keys and the command to run.
    pub restart_required: Option<String>,
    /// The daemon keeps the device awake now, because files move.
    pub keeps_awake: bool,
}

impl Default for DaemonStatusSnapshot {
    fn default() -> Self {
        Self {
            run_state: String::new(),
            run_reason: String::new(),
            throttle_state: ThrottleState::Light,
            provider: String::new(),
            throttle_reason: String::new(),
            queued: 0,
            failed: 0,
            blocked: 0,
            blocked_files: Vec::new(),
            decisions: 0,
            suppressed_echoes: 0,
            reconcile: ReconcileStatus {
                state: constants::reconcile_state::IDLE.to_string(),
                detail: String::new(),
            },
            mirror: MirrorCounts::default(),
            waiting_for_writer: WriterWait::default(),
            dropped_events: 0,
            profiles: Vec::new(),
            work_items: Vec::new(),
            diagnostics_truncated: false,
            resources: None,
            pause_problem: None,
            profiles_with_no_row: Vec::new(),
            restart_required: None,
            keeps_awake: false,
        }
    }
}

impl DaemonStatusSnapshot {
    pub fn from_app(app: &DaemonApp) -> Self {
        let snapshot = app.snapshot();
        let throttle_reason = app
            .throttle_decision()
            .map(|decision| decision.reason.clone())
            .unwrap_or_default();
        Self {
            run_state: snapshot.run_state.wire_name().to_string(),
            run_reason: snapshot.reason.clone(),
            throttle_state: snapshot.throttle_state,
            provider: app.provider_name().to_string(),
            throttle_reason,
            ..Self::default()
        }
    }
}

/// Receives the runtime's latest snapshot at the end of each tick.
pub trait StatusPublisher: Send + Sync {
    fn publish(&self, snapshot: DaemonStatusSnapshot);
}

/// `vapor_ipc::Service` implementation that returns the latest
/// published snapshot plus the shared timeline buffer.
pub struct DaemonIpcService {
    snapshot: Mutex<DaemonStatusSnapshot>,
    control: Arc<RuntimeControl>,
    timeline: Option<Arc<TimelineBuffer>>,
    statistics: Option<Arc<Statistics>>,
}

impl std::fmt::Debug for DaemonIpcService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonIpcService").finish()
    }
}

impl DaemonIpcService {
    pub fn new(initial: DaemonStatusSnapshot, control: Arc<RuntimeControl>) -> Self {
        Self {
            snapshot: Mutex::new(initial),
            control,
            timeline: None,
            statistics: None,
        }
    }

    pub fn with_timeline(
        initial: DaemonStatusSnapshot,
        control: Arc<RuntimeControl>,
        timeline: Arc<TimelineBuffer>,
    ) -> Self {
        Self {
            snapshot: Mutex::new(initial),
            control,
            timeline: Some(timeline),
            statistics: None,
        }
    }

    pub fn with_statistics(mut self, statistics: Option<Arc<Statistics>>) -> Self {
        self.statistics = statistics;
        self
    }

    pub fn publish(&self, snapshot: DaemonStatusSnapshot) {
        *self
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot;
    }

    fn snapshot(&self) -> DaemonStatusSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Hands a control request to the runtime: for every profile, or
    /// for the one that `profile` names. A name the daemon has no
    /// profile for is not accepted, and the note lists the ones it has.
    fn control_request(
        &self,
        profile: Option<&str>,
        request: ControlRequest,
        note: &str,
    ) -> AckResponse {
        let Some(profile) = profile else {
            match request {
                ControlRequest::Pause => self.control.request_pause(),
                ControlRequest::Resume => self.control.request_resume(),
                ControlRequest::Reconcile => self.control.request_reconcile(),
                ControlRequest::SignInChanged => self.control.note_sign_in_change(),
            }
            return Self::ack(true, note);
        };
        let snapshot = self.snapshot();
        let profiles = snapshot.profiles;
        let Some(status) = profiles.iter().find(|status| status.id == profile) else {
            let is_of_a_pause = matches!(request, ControlRequest::Pause | ControlRequest::Resume);
            if is_of_a_pause && snapshot.profiles_with_no_row.iter().any(|id| id == profile) {
                self.control.request_for_profile(profile, request);
                return Self::ack(
                    true,
                    format!(
                        "profile '{profile}' does not run now; the request holds when it runs \
                         (`vapor profiles enable {profile}` starts one that is disabled)"
                    ),
                );
            }
            let listed = if profiles.is_empty() {
                "the daemon has no enabled profile".to_string()
            } else {
                let known: Vec<&str> = profiles.iter().map(|status| status.id.as_str()).collect();
                format!("the enabled profiles are: {}", known.join(", "))
            };
            return Self::ack(false, format!("no profile '{profile}'; {listed}"));
        };
        if status.suspended {
            // The profile does not run, so nothing scans now. A pause or a
            // resume is kept for the time it runs again. The news of the
            // sign-in is handed on: a profile that is held for the cloud
            // folder of a neighbour looks there with the one in memory.
            if request == ControlRequest::SignInChanged {
                self.control.request_for_profile(profile, request);
            }
            let later = match request {
                ControlRequest::Reconcile => Some("it scans when it runs again"),
                ControlRequest::SignInChanged => Some("it reads the sign-in when it runs again"),
                ControlRequest::Pause | ControlRequest::Resume => None,
            };
            if let Some(later) = later {
                return Self::ack(
                    false,
                    format!(
                        "profile '{profile}' does not run now ({}); {later}",
                        status.run.reason
                    ),
                );
            }
            self.control.request_for_profile(profile, request);
            return Self::ack(
                true,
                format!(
                    "profile '{profile}' does not run now ({}); the request holds when it runs again",
                    status.run.reason
                ),
            );
        }
        self.control.request_for_profile(profile, request);
        Self::ack(true, format!("profile '{profile}': {note}"))
    }

    /// The save of a pause comes with the tick after it.
    fn with_what_does_not_last(&self, mut answer: AckResponse) -> AckResponse {
        if answer.accepted
            && let Some(problem) = self
                .control
                .problem_of_the_pause(std::time::Duration::from_secs(2))
        {
            answer.note = format!("{}. {problem}", answer.note);
        }
        answer
    }

    fn ack(accepted: bool, note: impl Into<String>) -> AckResponse {
        let (current, _) = daemon_supported_versions();
        AckResponse {
            schema_version: current,
            accepted,
            note: note.into(),
        }
    }
}

impl StatusPublisher for DaemonIpcService {
    fn publish(&self, snapshot: DaemonStatusSnapshot) {
        DaemonIpcService::publish(self, snapshot);
    }
}

impl Service for DaemonIpcService {
    fn status(&self) -> StatusResponse {
        let (current, _min) = daemon_supported_versions();
        let snapshot = self.snapshot();
        StatusResponse {
            schema_version: current,
            daemon: format!("vapord/{}", crate::build_info::VERSION),
            provider: snapshot.provider.clone(),
            run: StateReason {
                state: snapshot.run_state.clone(),
                reason: snapshot.run_reason.clone(),
            },
            throttle: StateReason {
                state: snapshot.throttle_state.wire_name().to_string(),
                reason: snapshot.throttle_reason.clone(),
            },
            reconcile: snapshot.reconcile,
            queued: snapshot.queued,
            failed: snapshot.failed,
            blocked: snapshot.blocked,
            blocked_files: snapshot.blocked_files,
            decisions: snapshot.decisions,
            mirror: snapshot.mirror,
            waiting_for_writer: snapshot.waiting_for_writer,
            pause_problem: snapshot.pause_problem,
            restart_required: snapshot.restart_required,
            keeps_awake: snapshot.keeps_awake,
            resources: snapshot.resources,
            profiles: snapshot.profiles,
        }
    }

    fn pause(&self, profile: Option<&str>) -> AckResponse {
        let answer = self.control_request(
            profile,
            ControlRequest::Pause,
            "paused until you resume, also after a restart",
        );
        self.with_what_does_not_last(answer)
    }

    fn resume(&self, profile: Option<&str>) -> AckResponse {
        let answer = self.control_request(
            profile,
            ControlRequest::Resume,
            "resume requested; runtime will apply on next tick",
        );
        self.with_what_does_not_last(answer)
    }

    fn reconcile(&self, profile: Option<&str>) -> AckResponse {
        self.control_request(
            profile,
            ControlRequest::Reconcile,
            "reconcile requested; the scan runs under any throttle state but suspended and deferred work is released",
        )
    }

    fn sign_in_changed(&self, profile: Option<&str>) -> AckResponse {
        self.control_request(
            profile,
            ControlRequest::SignInChanged,
            "the sign-in in memory goes; the cloud is asked again on the next tick",
        )
    }

    fn diagnostics(&self) -> DiagnosticsResponse {
        let (current, _) = daemon_supported_versions();
        let snapshot = self.snapshot();
        DiagnosticsResponse {
            schema_version: current,
            items: snapshot.work_items,
            truncated: snapshot.diagnostics_truncated,
            dropped_events: snapshot.dropped_events,
            suppressed_echoes: snapshot.suppressed_echoes,
        }
    }

    fn timeline(&self, after: Option<&str>) -> TimelineResponse {
        let (current, _) = daemon_supported_versions();
        let answer = |after| {
            let snapshot = self
                .timeline
                .as_ref()
                .map(|timeline| timeline.read_after(after))
                .unwrap_or_default();
            answer_timeline(current, snapshot)
        };
        let response = answer(after);
        if response.continues && response.truncated {
            // Entries are missing between the ones of the reader and these.
            return answer(None);
        }
        response
    }

    fn stats(&self) -> StatsResponse {
        let (written, rows) = self
            .statistics
            .as_ref()
            .map(|statistics| statistics.not_written())
            .unwrap_or_default();
        StatsResponse {
            schema_version: daemon_supported_versions().0,
            written,
            rows: rows
                .into_iter()
                .map(|row| StatsRow {
                    profile_id: row.profile,
                    span_seconds: row.span_seconds,
                    began_ms: row.began_ms,
                    counts: row.counts,
                })
                .collect(),
        }
    }
}

/// The room that the events of a timeline response may take: half of one
/// IPC frame.
const TIMELINE_EVENTS_BUDGET_BYTES: usize = constants::ipc::MAX_PAYLOAD_BYTES / 2;

/// The room that the synced files of every profile may take together.
/// What the two budgets leave of the frame is for the envelope.
const TIMELINE_FILES_BUDGET_BYTES: usize = constants::ipc::MAX_PAYLOAD_BYTES / 8 * 3;

/// The events and the synced files as one list, by sequence. A response
/// larger than a frame cannot be written at all: the session would close
/// and the client would see an end-of-file. So the oldest entries stay
/// out where they do not fit, the events and the files each within their
/// own room. What stays out, and what the buffer no longer holds, is
/// counted for each profile; what the reader has already is neither.
fn answer_timeline(
    schema_version: u32,
    snapshot: crate::timeline::TimelineSnapshot,
) -> TimelineResponse {
    let held_events = snapshot.events.len();
    let events = newest_that_fit(
        snapshot.events.into_iter().rev().map(event_entry),
        TIMELINE_EVENTS_BUDGET_BYTES,
    );
    let mut truncated = events.entries.len() < held_events;
    let mut entries = events.entries;
    let mut older_events = snapshot.events_recorded;
    for (profile_id, known) in snapshot.events_known {
        if let Some(count) = older_events.get_mut(&profile_id) {
            *count -= known;
        }
    }
    for entry in &entries {
        if let Some(count) = older_events.get_mut(&entry.profile_id) {
            *count -= 1;
        }
    }
    older_events.retain(|_, count| *count > 0);
    let mut older_files = BTreeMap::new();

    let mut lists: Vec<(Fitting, usize, u64, String)> = snapshot
        .files
        .into_iter()
        .map(|files| {
            let (held, recorded) = (files.rows.len(), files.recorded - files.known);
            let profile_id = files.profile_id;
            let rows = files.rows.into_iter().rev();
            let fitting = newest_that_fit(
                rows.map(|row| file_entry(row, &profile_id)),
                TIMELINE_FILES_BUDGET_BYTES,
            );
            (fitting, held, recorded, profile_id)
        })
        .collect();
    // The shortest list first: what it leaves of its share goes to the
    // others, so the files of a busy profile never push out those of a
    // quiet one.
    lists.sort_by_key(|(fitting, ..)| fitting.bytes);
    let mut room = TIMELINE_FILES_BUDGET_BYTES;
    let mut lists_left = lists.len();
    for (mut fitting, held, recorded, profile_id) in lists {
        fitting.cut_to(room / lists_left);
        lists_left -= 1;
        room -= fitting.bytes;
        truncated |= fitting.entries.len() < held;
        let older = recorded - fitting.entries.len() as u64;
        if older > 0 {
            older_files.insert(profile_id, older);
        }
        entries.append(&mut fitting.entries);
    }
    entries.sort_unstable_by_key(|entry| entry.sequence);
    TimelineResponse {
        schema_version,
        entries,
        truncated,
        older_events,
        older_files,
        cursor: snapshot.cursor,
        continues: snapshot.continues,
    }
}

/// The newest entries of one list that fit in their room, newest first,
/// with the bytes of JSON that they take.
struct Fitting {
    entries: Vec<TimelineEntry>,
    sizes: Vec<usize>,
    bytes: usize,
}

impl Fitting {
    /// Drops the oldest entries until the rest fit in `budget` bytes.
    fn cut_to(&mut self, budget: usize) {
        while self.bytes > budget
            && let Some(size) = self.sizes.pop()
        {
            self.entries.pop();
            self.bytes -= size;
        }
    }
}

fn newest_that_fit(newest_first: impl Iterator<Item = TimelineEntry>, budget: usize) -> Fitting {
    let mut fitting = Fitting {
        entries: Vec::new(),
        sizes: Vec::new(),
        bytes: 0,
    };
    for entry in newest_first {
        // The comma after it counts.
        let size = json_size(&entry) + 1;
        if fitting.bytes + size > budget {
            break;
        }
        fitting.entries.push(entry);
        fitting.sizes.push(size);
        fitting.bytes += size;
    }
    fitting
}

/// How many bytes of JSON an entry takes, escapes included.
fn json_size(entry: &TimelineEntry) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    match serde_json::to_writer(&mut count, entry) {
        Ok(()) => count.0,
        // An entry that cannot be written fits in no frame.
        Err(_) => usize::MAX / 2,
    }
}

fn epoch_ms(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn event_entry(record: crate::timeline::TimelineEventRecord) -> TimelineEntry {
    TimelineEntry {
        sequence: record.sequence,
        timestamp_ms: epoch_ms(record.timestamp),
        kind: record.kind,
        message: record.message,
        profile_id: record.profile_id,
        path: record.path.map(|path| path.to_string()),
        ..TimelineEntry::default()
    }
}

fn file_entry(record: crate::timeline::FileRecord, profile_id: &str) -> TimelineEntry {
    TimelineEntry {
        sequence: record.sequence,
        timestamp_ms: epoch_ms(record.timestamp),
        kind: constants::timeline::KIND_FILE.to_string(),
        message: record.message(),
        profile_id: profile_id.to_string(),
        path: Some(record.path.to_string()),
        old_path: record.old_path.map(|path| path.to_string()),
        direction: Some(record.direction.wire_name().to_string()),
        action: Some(record.action.wire_name().to_string()),
        size: record.size_bytes,
        folder: record.is_folder,
        twin: record.twin.map(|twin| twin.wire_name().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::{FileAction, FileDirection, SyncedFile};

    fn snapshot(run_state: &str, throttle: ThrottleState, reason: &str) -> DaemonStatusSnapshot {
        DaemonStatusSnapshot {
            run_state: run_state.to_string(),
            throttle_state: throttle,
            provider: "filesystem".to_string(),
            throttle_reason: reason.to_string(),
            ..DaemonStatusSnapshot::default()
        }
    }

    #[test]
    fn a_control_request_for_a_profile_reaches_that_profile_or_is_not_accepted() {
        let control = Arc::new(RuntimeControl::new());
        let mut published = snapshot("running", ThrottleState::Idle, "idle");
        published.profiles = ["work", "home"]
            .into_iter()
            .map(|id| ProfileStatus {
                id: id.to_string(),
                ..ProfileStatus::default()
            })
            .collect();
        let service = DaemonIpcService::new(published, control.clone());

        let ack = service.pause(Some("work"));
        assert!(ack.accepted, "{}", ack.note);
        assert!(ack.note.contains("'work'"), "{}", ack.note);
        assert_eq!(
            control.take_profile_requests(),
            vec![("work".to_string(), ControlRequest::Pause)]
        );
        assert_eq!(
            control.take_pause_request(),
            None,
            "the other profiles got no request"
        );

        assert!(service.sign_in_changed(Some("home")).accepted);
        assert_eq!(
            control.take_profile_requests(),
            vec![("home".to_string(), ControlRequest::SignInChanged)]
        );
        assert!(!control.take_sign_in_change(), "work got no request");

        // A name with no profile behind it changes nothing, and the
        // note says which names there are.
        let ack = service.reconcile(Some("wrok"));
        assert!(!ack.accepted);
        assert!(ack.note.contains("work, home"), "{}", ack.note);
        assert!(control.take_profile_requests().is_empty());
        assert!(!control.take_reconcile_request());
    }

    #[test]
    fn a_request_for_a_profile_that_does_not_run_says_so() {
        let control = Arc::new(RuntimeControl::new());
        let mut published = snapshot("running", ThrottleState::Idle, "idle");
        published.profiles = vec![ProfileStatus {
            id: "work".to_string(),
            suspended: true,
            run: StateReason {
                state: "error".to_string(),
                reason: "its local folder overlaps the one of profile `home`".to_string(),
            },
            ..ProfileStatus::default()
        }];
        published.profiles_with_no_row = vec!["off".to_string()];
        let service = DaemonIpcService::new(published, control.clone());

        // One that is disabled has a pause too, and no scan.
        assert!(!service.reconcile(Some("off")).accepted);
        let ack = service.resume(Some("off"));
        assert!(
            ack.accepted && ack.note.contains("enable off"),
            "{}",
            ack.note
        );
        assert_eq!(
            control.take_profile_requests(),
            vec![("off".to_string(), ControlRequest::Resume)]
        );

        // Nothing can scan a profile that does not run.
        let ack = service.reconcile(Some("work"));
        assert!(!ack.accepted);
        assert!(ack.note.contains("does not run now"), "{}", ack.note);
        assert!(ack.note.contains("overlaps"), "{}", ack.note);
        assert!(control.take_profile_requests().is_empty());

        // Its sign-in changes nothing that a user sees, and what looks
        // into the cloud for it drops the one in memory.
        let ack = service.sign_in_changed(Some("work"));
        assert!(!ack.accepted);
        assert_eq!(
            control.take_profile_requests(),
            vec![("work".to_string(), ControlRequest::SignInChanged)]
        );

        // A pause is kept for the time the profile runs again.
        let ack = service.pause(Some("work"));
        assert!(ack.accepted, "{}", ack.note);
        assert!(ack.note.contains("does not run now"), "{}", ack.note);
        assert_eq!(
            control.take_profile_requests(),
            vec![("work".to_string(), ControlRequest::Pause)]
        );
    }

    #[test]
    fn status_response_uses_published_snapshot() {
        let service = DaemonIpcService::new(
            snapshot("running", ThrottleState::Idle, "idle, plugged in, and cool"),
            Arc::new(RuntimeControl::new()),
        );
        let status = service.status();
        assert_eq!(status.run.state, "running");
        assert_eq!(status.throttle.state, "idle");
        assert!(status.daemon.starts_with("vapord/"));
    }

    #[test]
    fn pause_records_pause_request_on_runtime_control() {
        let control = Arc::new(RuntimeControl::new());
        let service = DaemonIpcService::new(
            snapshot("running", ThrottleState::Idle, "idle"),
            control.clone(),
        );
        let ack = service.pause(None);
        assert!(ack.accepted);
        assert_eq!(control.take_pause_request(), Some(true));
    }

    #[test]
    fn resume_records_resume_request_on_runtime_control() {
        let control = Arc::new(RuntimeControl::new());
        let service = DaemonIpcService::new(
            snapshot("paused", ThrottleState::Idle, "user pause"),
            control.clone(),
        );
        let ack = service.resume(None);
        assert!(ack.accepted);
        assert_eq!(control.take_pause_request(), Some(false));
    }

    #[test]
    fn reconcile_sets_the_reconcile_flag() {
        let control = Arc::new(RuntimeControl::new());
        let service = DaemonIpcService::new(
            snapshot("running", ThrottleState::Idle, "idle"),
            control.clone(),
        );
        let _ = service.reconcile(None);
        assert!(control.take_reconcile_request());
    }

    /// Gives `profile_id` `count` synced files, each with a name of
    /// about `name_length` characters that JSON escapes.
    fn push_files(timeline: &TimelineBuffer, profile_id: &str, count: usize, name_length: usize) {
        let files: Vec<SyncedFile> = (0..count)
            .map(|index| {
                SyncedFile::transferred(
                    std::path::Path::new(&format!("{}{index}", "\"".repeat(name_length))),
                    FileDirection::Up,
                    FileAction::Added,
                    1,
                )
            })
            .collect();
        timeline.push_files(profile_id, None, &files, SystemTime::UNIX_EPOCH);
    }

    fn given_files(response: &TimelineResponse, profile_id: &str) -> usize {
        response
            .entries
            .iter()
            .filter(|entry| entry.kind == constants::timeline::KIND_FILE)
            .filter(|entry| entry.profile_id == profile_id)
            .count()
    }

    fn counts(of: &[(&str, u64)]) -> BTreeMap<String, u64> {
        of.iter()
            .map(|(id, count)| (id.to_string(), *count))
            .collect()
    }

    #[test]
    fn a_timeline_of_the_default_size_is_given_whole_and_counts_what_fell_off_for_each_profile() {
        let timeline = TimelineBuffer::new(constants::config::DEFAULT_TIMELINE_LIMIT as usize);
        for index in 0..1_000 {
            timeline.push(
                "decision",
                "home",
                format!("{index} {}", "x".repeat(200)),
                SystemTime::UNIX_EPOCH,
            );
        }
        for index in 0..3 {
            timeline.push(
                "config",
                constants::timeline::INSTALL_PROFILE_ID,
                format!("settings {index}"),
                SystemTime::UNIX_EPOCH,
            );
        }
        push_files(&timeline, "home", 1_004, 50);
        push_files(&timeline, "work", 10, 50);
        let response = answer_timeline(6, timeline.read());
        assert_eq!(response.entries.len(), 2_010);
        assert!(!response.truncated);
        assert_eq!(response.older_events, counts(&[("home", 3)]));
        assert_eq!(response.older_files, counts(&[("home", 4)]));
        assert!(
            response
                .entries
                .is_sorted_by(|one, next| one.sequence < next.sequence)
        );
    }

    #[test]
    fn a_timeline_that_would_not_fit_one_frame_keeps_the_newest_of_each_list() {
        let timeline = TimelineBuffer::new(constants::config::MAX_TIMELINE_LIMIT as usize);
        for index in 0..10_000 {
            timeline.push(
                "decision",
                "home",
                format!("{index} {}", "\"".repeat(400)),
                SystemTime::UNIX_EPOCH,
            );
        }
        push_files(&timeline, "quiet", 100, 100);
        push_files(&timeline, "busy", 10_000, 200);
        push_files(&timeline, "other", 10_000, 200);
        let response = answer_timeline(6, timeline.read());

        let frame = serde_json::to_vec(&response).expect("serialize");
        assert!(
            frame.len() < constants::ipc::MAX_PAYLOAD_BYTES - 64 * 1_024,
            "the response fits one frame: {} bytes",
            frame.len()
        );
        assert!(response.truncated);
        let mut events = response
            .entries
            .iter()
            .filter(|entry| entry.kind == "decision");
        let given_events = events.clone().count();
        assert!(given_events > 1_000);
        assert_eq!(
            response.older_events,
            counts(&[("home", 10_000 - given_events as u64)])
        );
        assert!(
            events
                .next_back()
                .is_some_and(|newest| newest.message.starts_with("9999 "))
        );
        // Two busy profiles share what the quiet one leaves.
        let (busy, other) = (
            given_files(&response, "busy"),
            given_files(&response, "other"),
        );
        assert_eq!(given_files(&response, "quiet"), 100);
        assert!(busy > 500 && busy.abs_diff(other) < 10, "{busy} {other}");
        assert_eq!(
            response.older_files,
            counts(&[
                ("busy", 10_000 - busy as u64),
                ("other", 10_000 - other as u64)
            ])
        );
        assert!(
            response
                .entries
                .iter()
                .rev()
                .find(|entry| entry.profile_id == "busy")
                .and_then(|entry| entry.path.as_deref())
                .is_some_and(|path| path.ends_with("9999"))
        );
    }

    #[test]
    fn timeline_serves_the_shared_buffer_in_order() {
        let timeline = TimelineBuffer::new(10);
        timeline.push(
            "run-state",
            "default",
            "running",
            SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1_000),
        );
        timeline.push_about(
            "conflict",
            "default",
            (None, std::path::Path::new("docs/a.txt")),
            |path| format!("kept both versions of {path}"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(2_000),
        );
        let service = DaemonIpcService::with_timeline(
            snapshot("running", ThrottleState::Idle, "idle"),
            Arc::new(RuntimeControl::new()),
            timeline,
        );
        let response = service.timeline(None);
        assert_eq!(response.entries.len(), 2);
        assert_eq!(response.entries[0].kind, "run-state");
        assert_eq!(response.entries[1].kind, "conflict");
        assert_eq!(response.entries[0].path, None);
        assert_eq!(response.entries[1].path.as_deref(), Some("docs/a.txt"));
        assert!(response.entries[0].timestamp_ms < response.entries[1].timestamp_ms);
        assert_eq!(response.entries[0].profile_id, "default");
    }

    /// What a reader holds after each answer is what an answer with
    /// everything gives, whatever the lists dropped in between.
    #[test]
    fn a_timeline_that_continues_gives_what_a_whole_one_does() {
        let timeline = TimelineBuffer::new(5);
        let service = DaemonIpcService::with_timeline(
            snapshot("running", ThrottleState::Idle, "idle"),
            Arc::new(RuntimeControl::new()),
            timeline.clone(),
        );
        let at = epoch();
        let push = |profile: &str, files: usize, events: usize| {
            let file = SyncedFile::removed(std::path::Path::new("a"), FileDirection::Up, "gone");
            timeline.push_files(profile, None, &vec![file; files], at);
            for _ in 0..events {
                timeline.push("run-state", profile, "running", at);
            }
        };
        push("home", 3, 1);
        push("work", 1, 0);

        let mut held = service.timeline(None);
        assert!(!held.continues);
        let mut continued = 0;
        for (profile, files, events) in [
            ("home", 0, 0),
            ("home", 1, 0),
            ("work", 0, 2),
            ("home", 4, 1),
            ("home", 5, 0),
            ("home", 6, 0),
            ("work", 2, 9),
            ("work", 1, 1),
        ] {
            push(profile, files, events);
            let whole = service.timeline(None);
            let next = service.timeline(Some(&held.cursor));
            let case = format!("{files} files and {events} events of {profile}");
            if next.continues {
                continued += 1;
                assert_eq!(next.entries.len(), files + events, "{case}");
                // The reader has counted every entry of a list, and the daemon
                // says how many of them it holds no more.
                let older = |answer: &TimelineResponse, id: &str, is_file| {
                    let older = if is_file {
                        &answer.older_files
                    } else {
                        &answer.older_events
                    };
                    older.get(id).copied().unwrap_or(0)
                };
                let mut entries = [held.entries.clone(), next.entries.clone()].concat();
                for (id, is_file) in [
                    ("home", false),
                    ("home", true),
                    ("work", false),
                    ("work", true),
                ] {
                    let of_the_list = |entry: &TimelineEntry| {
                        entry.profile_id == id && (entry.kind == "file") == is_file
                    };
                    let count = entries.iter().filter(|entry| of_the_list(entry)).count() as u64;
                    let ever = older(&held, id, is_file) + count;
                    let mut excess = count - (ever - older(&next, id, is_file));
                    entries.retain(|entry| {
                        let goes = excess > 0 && of_the_list(entry);
                        excess -= u64::from(goes);
                        !goes
                    });
                }
                held = TimelineResponse { entries, ..next };
            } else {
                held = next;
            }
            held.continues = false;
            assert_eq!(held, whole, "{case}");
        }
        assert!(continued >= 5, "{continued}");

        // A cursor of another run of the daemon, or one that is no cursor.
        let (run, sequence) = held.cursor.split_once('-').expect("a cursor");
        for other in [
            format!("1{run}-{sequence}"),
            format!("{run}-999"),
            "x".to_string(),
        ] {
            let answer = service.timeline(Some(&other));
            assert!(
                !answer.continues && answer.entries == held.entries,
                "{other}"
            );
        }
        // A profile that went took its rows with it.
        timeline.keep_files_of(|id| id == "work");
        assert!(!service.timeline(Some(&held.cursor)).continues);
    }

    /// The new entries alone are larger than a frame, so some between them
    /// and those of the reader are left out.
    #[test]
    fn a_timeline_that_does_not_fit_goes_on_from_nothing() {
        let timeline = TimelineBuffer::new(10_000);
        let service = DaemonIpcService::with_timeline(
            snapshot("running", ThrottleState::Idle, "idle"),
            Arc::new(RuntimeControl::new()),
            timeline.clone(),
        );
        let path = std::path::PathBuf::from("a".repeat(1_000));
        let file = SyncedFile::removed(&path, FileDirection::Up, "gone");
        let push = |files| timeline.push_files("home", None, &vec![file.clone(); files], epoch());
        push(5);
        let cursor = service.timeline(None).cursor;
        push(5_000);
        let answer = service.timeline(Some(&cursor));
        assert!(answer.truncated && !answer.continues);
        assert_eq!(answer, service.timeline(None));
    }

    fn epoch() -> SystemTime {
        SystemTime::UNIX_EPOCH
    }

    #[test]
    fn diagnostics_serves_the_published_work_items() {
        let mut published = snapshot("running", ThrottleState::Idle, "idle");
        published.work_items = vec![WorkItem {
            id: 7,
            profile_id: "default".to_string(),
            path: "/tmp/x.txt".to_string(),
            action: "upload".to_string(),
            stage: "retrying".to_string(),
            elapsed_ms: 1_500,
            attempts: 3,
            error: "transient provider failure".to_string(),
            reason: "retry backoff active".to_string(),
        }];
        published.dropped_events = 4;
        published.suppressed_echoes = 2;
        let service = DaemonIpcService::new(published, Arc::new(RuntimeControl::new()));
        let diagnostics = service.diagnostics();
        assert_eq!(diagnostics.items.len(), 1);
        assert_eq!(diagnostics.items[0].stage, "retrying");
        assert_eq!(diagnostics.dropped_events, 4);
        assert_eq!(diagnostics.suppressed_echoes, 2);
    }

    #[test]
    fn publish_updates_subsequent_status_calls() {
        let service = DaemonIpcService::new(
            snapshot("running", ThrottleState::Idle, "idle"),
            Arc::new(RuntimeControl::new()),
        );
        service.publish(snapshot(
            "paused",
            ThrottleState::Throttled,
            "user activity is active",
        ));
        let status = service.status();
        assert_eq!(status.run.state, "paused");
        assert_eq!(status.throttle.state, "throttled");
    }
}
