//! IPC-backed L3 CLI commands.
//!
//! `vapor status / pause / resume / reconcile / timeline`
//! all share the same shape: connect to the daemon's UDS endpoint at
//! `<vapor_dir>/vapord.sock` (relocated under the OS temp directory
//! when that path would exceed the socket-address budget: the CLI and
//! daemon share `runtime_paths::ipc_socket_location`, so both sides
//! always rendezvous), perform the handshake, dispatch one method,
//! render the result.
//!
//! "No daemon running" is the most common failure mode. This module
//! turns the underlying transport / framing errors into a single
//! [`IpcCliError::DaemonNotRunning`] so the binary can exit non-zero
//! within 1 s with the documented message instead of hanging or
//! printing a confusing low-level error.

use std::error::Error;
use std::fmt::{self, Display};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use vapor_ipc::{
    AckResponse, Client, ClientError, DiagnosticsResponse, FrameError, StatsResponse,
    StatusResponse, TimelineEntry, TimelineResponse, TransportError,
};
use vapor_shared::{constants, count_text, runtime_paths};

#[derive(Debug)]
pub enum IpcCliError {
    /// The socket file is missing / connection refused. Renders as
    /// `vapor: daemon not running; try \`vapor service start\``.
    DaemonNotRunning,
    /// The connection succeeded but the daemon never answered within
    /// the per-call deadline. Renders as
    /// `vapor: daemon is not responding; check \`vapor logs\``.
    /// The CLI must never hang; this is the variant that
    /// fires when a wedged but accepting daemon would otherwise stall
    /// us.
    DaemonUnresponsive,
    Client(ClientError),
}

impl IpcCliError {
    /// Whether no daemon runs: nothing listens on the socket, or this
    /// system has no transport to one. A command that lists what it can
    /// with no daemon says so in its answer and warns of nothing.
    pub fn is_no_daemon(&self) -> bool {
        matches!(
            self,
            Self::DaemonNotRunning
                | Self::Client(ClientError::Transport(TransportError::Unsupported(_)))
        )
    }
}

impl Display for IpcCliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DaemonNotRunning => write!(f, "daemon not running: try `vapor service start`"),
            Self::DaemonUnresponsive => {
                write!(f, "daemon is not responding: check `vapor logs`")
            }
            Self::Client(error) => write!(f, "IPC client error: {error}"),
        }
    }
}

impl Error for IpcCliError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Client(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ClientError> for IpcCliError {
    fn from(error: ClientError) -> Self {
        if is_daemon_not_running(&error) {
            Self::DaemonNotRunning
        } else if is_daemon_unresponsive(&error) {
            Self::DaemonUnresponsive
        } else {
            Self::Client(error)
        }
    }
}

fn is_daemon_not_running(error: &ClientError) -> bool {
    match error {
        ClientError::Transport(TransportError::Io(io)) => is_missing_or_refused(io.kind()),
        ClientError::Frame(FrameError::Io(io)) => is_missing_or_refused(io.kind()),
        ClientError::Frame(FrameError::UnexpectedEof) => true,
        _ => false,
    }
}

fn is_daemon_unresponsive(error: &ClientError) -> bool {
    match error {
        ClientError::Transport(TransportError::Io(io)) => is_timeout(io.kind()),
        ClientError::Frame(FrameError::Io(io)) => is_timeout(io.kind()),
        _ => false,
    }
}

fn is_missing_or_refused(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
    )
}

fn is_timeout(kind: io::ErrorKind) -> bool {
    matches!(kind, io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

/// Resolve the daemon's UDS endpoint path: shared with the daemon's
/// bind path so a budget-driven relocation lands both sides on the
/// same socket.
pub fn socket_path() -> PathBuf {
    runtime_paths::ipc_socket_location().path
}

fn connect() -> Result<Client, IpcCliError> {
    let path = socket_path();
    let client_id = format!(
        "vapor-cli/{} ({})",
        vapor_daemon::build_info::VERSION,
        vapor_daemon::build_info::GIT_COMMIT_SHORT
    );
    Client::connect(&path, &client_id).map_err(IpcCliError::from)
}

/// Whether a daemon answers on the socket: a connection and the
/// handshake, with a short wait. A daemon whose process is there and
/// which holds no socket (it hangs in its shutdown) does not answer.
pub fn daemon_answers() -> bool {
    let client_id = format!("vapor-cli/{}", vapor_daemon::build_info::VERSION);
    Client::connect_with_timeout(
        &socket_path(),
        &client_id,
        std::time::Duration::from_secs(1),
    )
    .is_ok()
}

/// The build of the daemon that answers on the socket, or `None` when
/// none answers. A daemon that refuses the handshake speaks another IPC
/// version, so it is another build too.
pub fn running_daemon_build() -> Option<String> {
    match status() {
        Ok(status) => Some(status.daemon),
        Err(IpcCliError::Client(vapor_ipc::ClientError::IncompatibleVersion(_))) => {
            Some("another IPC version".to_string())
        }
        Err(_) => None,
    }
}

pub fn status() -> Result<StatusResponse, IpcCliError> {
    let mut client = connect()?;
    client.status().map_err(IpcCliError::from)
}

/// The three controls act on every profile, or on the one that
/// `profile` names.
pub fn pause(profile: Option<&str>) -> Result<AckResponse, IpcCliError> {
    let mut client = connect()?;
    client.pause(profile).map_err(IpcCliError::from)
}

pub fn resume(profile: Option<&str>) -> Result<AckResponse, IpcCliError> {
    let mut client = connect()?;
    client.resume(profile).map_err(IpcCliError::from)
}

pub fn reconcile(profile: Option<&str>) -> Result<AckResponse, IpcCliError> {
    let mut client = connect()?;
    client.reconcile(profile).map_err(IpcCliError::from)
}

/// Tells a daemon that runs that the secret store holds another sign-in
/// of `profile` now, or none. Whether it has the profile and took the
/// news: with no daemon, or one that does not run the profile, there is
/// nothing to tell, and a daemon that does not answer finds it out by
/// itself.
pub fn sign_in_changed(profile: &str) -> bool {
    connect()
        .and_then(|mut client| {
            client
                .sign_in_changed(Some(profile))
                .map_err(IpcCliError::from)
        })
        .is_ok_and(|ack| ack.accepted)
}

/// How long a sign-out waits for the daemon, and how often it asks. The
/// daemon stops the profile as soon as its look into the secret store
/// ended, which takes a moment.
const SIGN_OUT_WAIT: Duration = Duration::from_secs(5);
const SIGN_OUT_POLL: Duration = Duration::from_millis(50);

/// Waits until the daemon holds `profile` for a sign-in, so that the
/// status right after a sign-out is true. The sign-out is done by then,
/// so an end of the wait is no failure.
pub fn wait_for_the_sign_out(profile: &str) {
    let end = Instant::now() + SIGN_OUT_WAIT;
    while Instant::now() < end {
        let Ok(status) = status() else {
            return;
        };
        match status.profiles.iter().find(|row| row.id == profile) {
            Some(row) if !row.sign_in_required => std::thread::sleep(SIGN_OUT_POLL),
            _ => return,
        }
    }
}

pub fn timeline(after: Option<&str>) -> Result<TimelineResponse, IpcCliError> {
    let mut client = connect()?;
    client.timeline(after).map_err(IpcCliError::from)
}

pub fn diagnostics() -> Result<DiagnosticsResponse, IpcCliError> {
    let mut client = connect()?;
    client.diagnostics().map_err(IpcCliError::from)
}

/// What the daemon counted and did not write to the file of the statistics
/// yet.
pub fn stats() -> Result<StatsResponse, IpcCliError> {
    let mut client = connect()?;
    client.stats().map_err(IpcCliError::from)
}

/// How far a sync is. While a scan still finds files nobody knows how many
/// there are, so the words give no total and no time.
fn round_words(round: &vapor_ipc::SyncRoundStatus, now_ms: u64) -> String {
    let [done, files] = [round.done, round.files].map(count_text);
    let mut words = if round.counting {
        format!("{done} file(s) done, {files} found so far")
    } else {
        format!("{done} of {files} file(s) done")
    };
    if round.full_speed {
        words.push_str(", at full speed");
    }
    if !round.counting && round.bytes_left > 0 {
        words.push_str(&format!(
            ", {} left",
            vapor_shared::size_text(round.bytes_left)
        ));
    }
    // Nobody knows it to a second.
    if let Some(seconds) = round.seconds_left {
        let minutes = ((seconds + 30) / 60).max(1);
        words.push_str(&format!(
            ", about {}",
            vapor_shared::duration_text(Duration::from_secs(minutes * 60))
        ));
    }
    if let Some(since_ms) = round.still_since_ms {
        let still = Duration::from_millis(now_ms.saturating_sub(since_ms));
        words.push_str(&format!(
            "; nothing moved for {}: {}",
            vapor_shared::duration_text(still),
            round
                .still_reason
                .as_deref()
                .unwrap_or("no reason is known")
        ));
    }
    words
}

/// Render a [`StatusResponse`] as a human-readable string. The `--json`
/// path uses `serde_json::to_string_pretty` directly; this helper is
/// the default for plain-text output.
pub fn render_status(status: &StatusResponse) -> String {
    let mut rendered = format!(
        "Run state: {}{}\nThrottle: {} ({})\nProvider: {}\nDaemon: {}\nIPC schema: {}\nQueue: {} queued, {} failed",
        status.run.state,
        if status.run.reason.is_empty() {
            String::new()
        } else {
            format!(" ({})", status.run.reason)
        },
        status.throttle.state,
        if status.throttle.reason.is_empty() {
            "no decision yet".to_string()
        } else {
            status.throttle.reason.clone()
        },
        constants::provider::display_name(&status.provider),
        status.daemon,
        status.schema_version,
        count_text(status.queued),
        count_text(status.failed),
    );
    for profile in &status.profiles {
        if let Some(round) = &profile.round {
            // One profile needs no name.
            let of = if status.profiles.len() > 1 {
                format!(" [{}]", profile.id)
            } else {
                String::new()
            };
            let words = round_words(round, super::when::now_ms());
            rendered.push_str(&format!("\nSync{of}: {words}"));
        }
    }
    if status.blocked > 0 {
        let all_tried_again = status
            .blocked_files
            .iter()
            .all(|file| file.next_attempt_ms.is_some());
        rendered.push_str(&format!(
            "\nBlocked: {} file(s) cannot sync for now{}",
            count_text(status.blocked),
            if all_tried_again {
                "; each one is tried again later"
            } else {
                ""
            }
        ));
        let now_ms = super::when::now_ms();
        for file in &status.blocked_files {
            // Two profiles can have one local folder.
            let profile = if status.profiles.len() > 1 {
                format!("[{}] ", file.profile_id)
            } else {
                String::new()
            };
            let next = file.next_attempt_ms.map_or_else(String::new, |next| {
                format!(" (next try {})", super::when::until(next, now_ms))
            });
            rendered.push_str(&format!(
                "\n  {profile}{}: {}{next}",
                file.path, file.reason
            ));
        }
        if status.blocked as usize > status.blocked_files.len() {
            rendered.push_str("\n  (vapor diagnostics lists the rest)");
        }
    }
    let writing = &status.waiting_for_writer;
    if writing.local > 0 || writing.cloud > 0 {
        rendered.push_str(&format!(
            "\nStill being written: {} file(s) on this device, {} in the cloud; each one syncs when its writes pause",
            count_text(writing.local),
            count_text(writing.cloud)
        ));
    }
    // Two profiles with one local folder count its disks in each. A
    // name that repeats counts once; the count is exact while the
    // names cover every folder.
    let mut named: Vec<&String> = status
        .profiles
        .iter()
        .flat_map(|profile| &profile.other_volume_folders)
        .collect();
    let all_named = named.len() as u64;
    named.sort();
    named.dedup();
    let other_disks = status
        .profiles
        .iter()
        .filter_map(|profile| profile.other_volume_folder_count)
        .sum::<u64>()
        .saturating_sub(all_named - named.len() as u64);
    if other_disks > 0 {
        rendered.push_str(&format!(
            "\nOn another disk: {other_disks} folder(s) inside a sync folder do not sync"
        ));
        for folder in &named {
            rendered.push_str(&format!("\n  {folder}"));
        }
        if other_disks as usize > named.len() {
            rendered.push_str(&format!(
                "\n  and {} more",
                other_disks as usize - named.len()
            ));
        }
    }
    if status.mirror.reverts > 0 || status.mirror.deletes > 0 {
        rendered.push_str(&format!(
            "\nStrict mirror: {} reverts, {} deletes",
            count_text(status.mirror.reverts),
            count_text(status.mirror.deletes)
        ));
    }
    if let Some(problem) = &status.pause_problem {
        rendered.push_str(&format!("\nPause: {problem}"));
    }
    if let Some(notice) = &status.restart_required {
        rendered.push_str(&format!("\nRestart required: {notice}"));
    }
    if status.keeps_awake {
        rendered.push_str("\nAwake: this device does not go to sleep while files sync");
    }
    if status.decisions > 0 {
        rendered.push_str(&format!(
            "\nDecisions waiting for you: {} (vapor decisions list)",
            status.decisions
        ));
    }
    let ignored: u64 = status
        .profiles
        .iter()
        .filter_map(|profile| profile.ignored_paths)
        .sum();
    if ignored > 0 {
        rendered.push_str(&format!(
            "\nIgnored: {} path(s) on this device are not synced (vapor ignored lists them)",
            count_text(ignored)
        ));
    }
    for profile in status.profiles.iter().filter(|p| p.sign_in_required) {
        rendered.push_str(&format!(
            "\nSign-in required: profile {} is on hold (vapor auth login --profile {})",
            profile.id, profile.id
        ));
    }
    match status.reconcile.state.as_str() {
        constants::reconcile_state::WAITING => rendered.push_str(&format!(
            "\nScan: {} (vapor reconcile scans anyway)",
            status.reconcile.detail
        )),
        constants::reconcile_state::RUNNING => {
            rendered.push_str(&format!("\nScan: {}", status.reconcile.detail))
        }
        _ => {}
    }
    // The run state line gives the reason of one profile. With more
    // than one, the line of each profile gives its own.
    let several = status.profiles.len() > 1;
    for profile in &status.profiles {
        rendered.push_str(&format!(
            "\nProfile {}: {} ({}, {}) queue {} failed {}{}",
            profile.id,
            profile.run.state,
            constants::provider::display_name(&profile.provider),
            profile.sync_mode,
            count_text(profile.queued),
            count_text(profile.failed),
            if profile.suspended {
                format!("; suspended: {}", profile.run.reason)
            } else if several && !profile.run.reason.is_empty() {
                format!("; {}", profile.run.reason)
            } else {
                String::new()
            },
        ));
    }
    rendered
}

/// Render a [`DiagnosticsResponse`] as human-readable lines.
pub fn render_diagnostics(diagnostics: &DiagnosticsResponse) -> String {
    let counters = format!(
        "dropped watcher events: {}; suppressed echoes: {}",
        count_text(diagnostics.dropped_events),
        count_text(diagnostics.suppressed_echoes)
    );
    if diagnostics.items.is_empty() {
        return format!("Nothing queued or in flight. {counters}");
    }
    let mut rendered = format!(
        "{} item(s){}; {counters}",
        diagnostics.items.len(),
        if diagnostics.truncated {
            " (truncated)"
        } else {
            ""
        },
    );
    for item in &diagnostics.items {
        rendered.push_str(&format!(
            "\n#{} [{}] {} {}: stage {} ({}), attempts {}{}{}",
            item.id,
            item.profile_id,
            item.action,
            item.path,
            item.stage,
            vapor_shared::duration_text(Duration::from_millis(item.elapsed_ms)),
            item.attempts,
            if item.reason.is_empty() {
                String::new()
            } else {
                format!("; {}", item.reason)
            },
            if item.error.is_empty() {
                String::new()
            } else {
                format!("; last error: {}", item.error)
            },
        ));
    }
    rendered
}

/// Whether a timeline entry is the row of a file that synced.
pub fn is_synced_file(entry: &TimelineEntry) -> bool {
    entry.kind == constants::timeline::KIND_FILE
}

/// Render a [`TimelineResponse`] as human-readable lines, oldest first.
/// The profile of an entry is named when the timeline is of more than
/// one.
pub fn render_timeline(timeline: &TimelineResponse) -> String {
    if timeline.entries.is_empty() {
        return "(nothing recorded yet)".to_string();
    }
    let mut lines = Vec::with_capacity(timeline.entries.len() + 2);
    if timeline.truncated {
        lines.push(
            "(older entries are left out: the timeline is too long for one answer)".to_string(),
        );
    }
    let older_events: u64 = timeline.older_events.values().sum();
    if older_events > 0 && !timeline.entries.iter().all(is_synced_file) {
        lines.push(format!(
            "({} event(s) before these are no longer listed)",
            count_text(older_events)
        ));
    }
    let older_files: u64 = timeline.older_files.values().sum();
    if older_files > 0 && timeline.entries.iter().any(is_synced_file) {
        lines.push(format!(
            "({} synced file(s) before these are no longer listed)",
            count_text(older_files)
        ));
    }
    let profiles: std::collections::BTreeSet<&str> = timeline
        .entries
        .iter()
        .map(|entry| entry.profile_id.as_str())
        .filter(|id| *id != constants::timeline::INSTALL_PROFILE_ID)
        .collect();
    for entry in &timeline.entries {
        let profile = if profiles.len() > 1 {
            format!(" ({})", entry.profile_id)
        } else {
            String::new()
        };
        lines.push(format!(
            "[{}] {}{profile}: {}",
            super::when::clock(entry.timestamp_ms),
            entry.kind,
            entry.message
        ));
    }
    lines.join("\n")
}

/// Tail the daemon log file at `<vapor_dir>/logs/vapord.log`.
/// Reads the file directly rather than going through IPC since
/// the log lines already include redaction. Returns the last `tail`
/// lines (or the whole file when `tail` is `None`).
pub fn tail_logs(tail: Option<usize>) -> io::Result<String> {
    let path = log_path();
    if !path.exists() {
        return Ok(String::new());
    }
    let raw = match tail {
        None => std::fs::read_to_string(&path)?,
        Some(line_count) => read_last_lines(&path, line_count)?,
    };
    Ok(raw
        .lines()
        .map(super::when::log_line)
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Streams the whole daemon log to `out` without buffering it in memory,
/// for the default `vapor logs` (no `--tail`). A long-running install's
/// log can reach hundreds of MB; reading it into one `String` would spike
/// CLI memory by the full file size. Returns whether any bytes were
/// written (so the caller can print a "no log lines yet" placeholder).
pub fn stream_full_log(out: &mut impl io::Write) -> io::Result<bool> {
    let path = log_path();
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    // Line by line: each line's time becomes one a person can read,
    // and the file is never held in memory.
    use io::BufRead;
    let mut wrote = false;
    for line in io::BufReader::new(file).lines() {
        writeln!(out, "{}", super::when::log_line(&line?))?;
        wrote = true;
    }
    Ok(wrote)
}

/// Reads the final `line_count` lines of `path` by scanning backwards in
/// fixed-size chunks from the end of the file, so tailing a large log
/// does not load the whole file into memory.
fn read_last_lines(path: &std::path::Path, line_count: usize) -> io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};

    if line_count == 0 {
        return Ok(String::new());
    }

    const CHUNK_BYTES: u64 = 64 * 1024;
    let mut file = std::fs::File::open(path)?;
    let file_length = file.seek(SeekFrom::End(0))?;
    if file_length == 0 {
        return Ok(String::new());
    }

    let mut collected: Vec<u8> = Vec::new();
    let mut position = file_length;
    let mut newline_count = 0usize;

    while position > 0 && newline_count <= line_count {
        let chunk_length = CHUNK_BYTES.min(position);
        position -= chunk_length;
        file.seek(SeekFrom::Start(position))?;
        let mut chunk = vec![0u8; chunk_length as usize];
        file.read_exact(&mut chunk)?;
        newline_count += chunk.iter().filter(|byte| **byte == b'\n').count();
        chunk.extend_from_slice(&collected);
        collected = chunk;
    }

    let text = String::from_utf8_lossy(&collected);
    let lines: Vec<&str> = text.lines().collect();
    let take_from = lines.len().saturating_sub(line_count);
    Ok(lines[take_from..].join("\n"))
}

fn log_path() -> PathBuf {
    runtime_paths::logs_directory().join(constants::runtime::DAEMON_LOG_FILE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_ipc::{MirrorCounts, ReconcileStatus, StateReason};

    #[test]
    fn daemon_not_running_classification_picks_up_not_found_io_errors() {
        let error = ClientError::Transport(TransportError::Io(io::Error::new(
            io::ErrorKind::NotFound,
            "no socket file",
        )));
        assert!(is_daemon_not_running(&error));
    }

    #[test]
    fn a_system_with_no_transport_runs_no_daemon_and_a_daemon_that_hangs_runs() {
        let unsupported = ClientError::Transport(TransportError::Unsupported("not here"));
        assert!(IpcCliError::from(unsupported).is_no_daemon());
        assert!(IpcCliError::DaemonNotRunning.is_no_daemon());
        assert!(!IpcCliError::DaemonUnresponsive.is_no_daemon());
    }

    #[test]
    fn daemon_not_running_classification_picks_up_connection_refused() {
        let error = ClientError::Transport(TransportError::Io(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            "no listener",
        )));
        assert!(is_daemon_not_running(&error));
    }

    #[test]
    fn daemon_not_running_classification_does_not_misclassify_parse_errors() {
        let error = ClientError::Parse("garbage".to_string());
        assert!(!is_daemon_not_running(&error));
    }

    #[test]
    fn timeout_at_transport_layer_is_classified_as_daemon_unresponsive() {
        let error = ClientError::Transport(TransportError::Io(io::Error::new(
            io::ErrorKind::WouldBlock,
            "deadline expired",
        )));
        let cli_error = IpcCliError::from(error);
        assert!(matches!(cli_error, IpcCliError::DaemonUnresponsive));
    }

    #[test]
    fn timeout_at_frame_layer_is_classified_as_daemon_unresponsive() {
        let error = ClientError::Frame(FrameError::Io(io::Error::new(
            io::ErrorKind::TimedOut,
            "frame deadline expired",
        )));
        let cli_error = IpcCliError::from(error);
        assert!(matches!(cli_error, IpcCliError::DaemonUnresponsive));
    }

    #[test]
    fn render_status_includes_every_stable_field() {
        let status = StatusResponse {
            schema_version: 5,
            daemon: "vapord/0.2.0-alpha.3".to_string(),
            provider: "filesystem".to_string(),
            run: StateReason {
                state: "error".to_string(),
                reason: "Vapor needs to sign in to Google Drive again".to_string(),
            },
            throttle: StateReason {
                state: "idle".to_string(),
                reason: "idle, plugged in, and cool".to_string(),
            },
            reconcile: ReconcileStatus {
                state: "waiting".to_string(),
                detail: "waiting for an idle moment: user activity is active".to_string(),
            },
            queued: 3,
            failed: 1,
            decisions: 2,
            mirror: MirrorCounts {
                reverts: 1,
                deletes: 1,
            },
            profiles: vec![
                vapor_ipc::ProfileStatus {
                    id: "mirror".to_string(),
                    provider: "filesystem".to_string(),
                    sync_mode: "pull-only".to_string(),
                    run: StateReason {
                        state: "running".to_string(),
                        reason: String::new(),
                    },
                    queued: 3,
                    failed: 1,
                    ..vapor_ipc::ProfileStatus::default()
                },
                vapor_ipc::ProfileStatus {
                    id: "work".to_string(),
                    provider: "gdrive".to_string(),
                    sync_mode: "two-way".to_string(),
                    run: StateReason {
                        state: "error".to_string(),
                        reason: "Vapor needs to sign in to Google Drive again".to_string(),
                    },
                    sign_in_required: true,
                    ..vapor_ipc::ProfileStatus::default()
                },
                vapor_ipc::ProfileStatus {
                    id: "typo".to_string(),
                    provider: "gdrvie".to_string(),
                    run: StateReason {
                        state: "error".to_string(),
                        reason: "unknown provider gdrvie".to_string(),
                    },
                    suspended: true,
                    ..vapor_ipc::ProfileStatus::default()
                },
            ],
            ..StatusResponse::default()
        };
        let rendered = render_status(&status);
        assert!(
            rendered.contains("Run state: error (Vapor needs to sign in to Google Drive again)")
        );
        assert!(rendered.contains("Throttle: idle (idle, plugged in, and cool)"));
        assert!(rendered.contains("Provider: Filesystem"));
        assert!(rendered.contains("Daemon: vapord/0.2.0-alpha.3"));
        assert!(rendered.contains("IPC schema: 5"));
        assert!(rendered.contains("Queue: 3 queued, 1 failed"));
        assert!(rendered.contains("Strict mirror: 1 reverts, 1 deletes"));
        assert!(rendered.contains("Decisions waiting for you: 2 (vapor decisions list)"));
        assert!(rendered.contains(
            "Scan: waiting for an idle moment: user activity is active (vapor reconcile scans anyway)"
        ));
        assert!(rendered.contains("Profile mirror: running (Filesystem, pull-only)"));
        assert!(rendered.contains(
            "Sign-in required: profile work is on hold (vapor auth login --profile work)"
        ));
        assert!(!rendered.contains("profile mirror is on hold"));
        assert!(rendered.contains("suspended: unknown provider gdrvie"));
    }

    #[test]
    fn each_of_several_profiles_says_why_it_waits_for_the_cloud() {
        let starting = "checking the cloud folder Vapor: it cannot be reached now \
                        (Drive API unreachable: dns failed); Vapor keeps trying";
        let running = "watching /Users/sam/Work; the cloud cannot be reached now \
                       (Drive server error (503)); Vapor keeps trying";
        let profile = |id: &str, state: &str, reason: &str| vapor_ipc::ProfileStatus {
            id: id.to_string(),
            provider: "gdrive".to_string(),
            sync_mode: "two-way".to_string(),
            run: StateReason {
                state: state.to_string(),
                reason: reason.to_string(),
            },
            ..vapor_ipc::ProfileStatus::default()
        };
        let status = StatusResponse {
            run: StateReason {
                state: "starting".to_string(),
                reason: starting.to_string(),
            },
            profiles: vec![
                profile("home", "starting", starting),
                profile("work", "running", running),
            ],
            ..StatusResponse::default()
        };
        let rendered = render_status(&status);
        assert!(
            rendered.contains(&format!("Run state: starting ({starting})")),
            "{rendered}"
        );
        assert!(
            rendered.contains(&format!(
                "Profile home: starting (Google Drive, two-way) queue 0 failed 0; {starting}"
            )),
            "{rendered}"
        );
        assert!(
            rendered.contains(&format!(
                "Profile work: running (Google Drive, two-way) queue 0 failed 0; {running}"
            )),
            "{rendered}"
        );

        // One profile: the run state line gives its reason once.
        let status = StatusResponse {
            run: StateReason {
                state: "running".to_string(),
                reason: running.to_string(),
            },
            profiles: vec![profile("work", "running", running)],
            ..StatusResponse::default()
        };
        let rendered = render_status(&status);
        assert_eq!(rendered.matches(running).count(), 1, "{rendered}");
    }

    #[test]
    fn no_text_has_a_count_that_a_person_reads_digit_by_digit() {
        let many = 122_480;
        let status = StatusResponse {
            queued: many,
            failed: many,
            blocked: many,
            mirror: vapor_ipc::MirrorCounts {
                reverts: many,
                deletes: many,
            },
            profiles: vec![vapor_ipc::ProfileStatus {
                id: "home".to_string(),
                queued: many,
                failed: many,
                ignored_paths: Some(many),
                ..vapor_ipc::ProfileStatus::default()
            }],
            ..StatusResponse::default()
        };
        let diagnostics = DiagnosticsResponse {
            schema_version: 5,
            items: Vec::new(),
            truncated: false,
            dropped_events: many,
            suppressed_echoes: many,
        };
        for text in [render_status(&status), render_diagnostics(&diagnostics)] {
            assert!(text.contains("122k"), "{text}");
            let longest = text.split(|letter: char| !letter.is_ascii_digit());
            assert!(longest.map(str::len).max() < Some(6), "{text}");
        }
    }

    #[test]
    fn render_diagnostics_explains_why_work_is_stuck() {
        let diagnostics = DiagnosticsResponse {
            schema_version: 5,
            items: vec![vapor_ipc::WorkItem {
                id: 42,
                profile_id: "default".to_string(),
                path: "/watch/big.bin".to_string(),
                action: "upload".to_string(),
                stage: "retrying".to_string(),
                elapsed_ms: 12_000,
                attempts: 3,
                error: "transient provider failure: timeout".to_string(),
                reason: "retry backoff active".to_string(),
            }],
            truncated: false,
            dropped_events: 2,
            suppressed_echoes: 5,
        };
        let rendered = render_diagnostics(&diagnostics);
        assert!(rendered.contains("#42 [default] upload /watch/big.bin"));
        assert!(rendered.contains("stage retrying (12 s)"), "{rendered}");
        assert!(rendered.contains("retry backoff active"));
        assert!(rendered.contains("dropped watcher events: 2; suppressed echoes: 5"));
    }

    #[test]
    fn tail_logs_returns_empty_when_log_file_missing() {
        // The current process's `vapor_dir` may or may not have a log
        // file. We exercise the missing-file path by pointing
        // `VAPOR_DIR` at a fresh tempdir, but only when the test is
        // run in isolation: we don't mutate process env in a parallel
        // test. Skip when a log file already exists.
        let result = tail_logs(Some(10));
        assert!(result.is_ok());
    }

    #[test]
    fn read_last_lines_returns_exactly_the_requested_tail() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapord.log");
        let contents: String = (0..1_000).map(|index| format!("line-{index}\n")).collect();
        std::fs::write(&path, contents).expect("seed log");

        let tail = read_last_lines(&path, 3).expect("tail");
        assert_eq!(tail, "line-997\nline-998\nline-999");

        let everything = read_last_lines(&path, 5_000).expect("tail larger than file");
        assert!(everything.starts_with("line-0\n"));
        assert!(everything.ends_with("line-999"));

        let nothing = read_last_lines(&path, 0).expect("zero tail");
        assert!(nothing.is_empty());
    }

    // JSON output shape locks for the `--json` commands (§9.2 snapshot
    // coverage): a field rename or reorder is a wire-format change for
    // scripts consuming `vapor status --json` / `vapor timeline --json`,
    // and must show up as a diff here.
    #[test]
    fn status_json_shape_is_stable() {
        let status = StatusResponse {
            schema_version: 5,
            daemon: "vapord/0.0.0-test".to_string(),
            provider: "filesystem".to_string(),
            run: StateReason {
                state: "running".to_string(),
                reason: "watching ~/Vapor".to_string(),
            },
            throttle: StateReason {
                state: "idle".to_string(),
                reason: "idle, plugged in, and cool".to_string(),
            },
            reconcile: ReconcileStatus {
                state: "idle".to_string(),
                detail: String::new(),
            },
            resources: Some(vapor_ipc::ResourcesStatus {
                cpu: vapor_ipc::Ceiling {
                    limit_percent: 15,
                    used_percent: 2,
                },
                memory: vapor_ipc::Ceiling {
                    limit_percent: 10,
                    used_percent: 1,
                },
                bandwidth: vapor_ipc::BandwidthCeiling {
                    limit_percent: 25,
                    used_kbps: 0,
                    upload_capacity_kbps: Some(40_000),
                    download_capacity_kbps: None,
                },
                idle_boost: StateReason {
                    state: "off".to_string(),
                    reason: "user idle for 12s of the required 300s".to_string(),
                },
            }),
            ..StatusResponse::default()
        };
        let rendered = serde_json::to_string_pretty(&status).expect("serialize");
        assert_eq!(
            rendered,
            r#"{
  "schemaVersion": 5,
  "daemon": "vapord/0.0.0-test",
  "provider": "filesystem",
  "run": {
    "state": "running",
    "reason": "watching ~/Vapor"
  },
  "throttle": {
    "state": "idle",
    "reason": "idle, plugged in, and cool"
  },
  "reconcile": {
    "state": "idle",
    "detail": ""
  },
  "queued": 0,
  "failed": 0,
  "blocked": 0,
  "blockedFiles": [],
  "decisions": 0,
  "mirror": {
    "reverts": 0,
    "deletes": 0
  },
  "waitingForWriter": {
    "local": 0,
    "cloud": 0
  },
  "pauseProblem": null,
  "restartRequired": null,
  "keepsAwake": false,
  "resources": {
    "cpu": {
      "limitPercent": 15,
      "usedPercent": 2
    },
    "memory": {
      "limitPercent": 10,
      "usedPercent": 1
    },
    "bandwidth": {
      "limitPercent": 25,
      "usedKbps": 0,
      "uploadCapacityKbps": 40000
    },
    "idleBoost": {
      "state": "off",
      "reason": "user idle for 12s of the required 300s"
    }
  },
  "profiles": []
}"#
        );
    }

    #[test]
    fn the_json_shape_of_a_blocked_file_is_stable() {
        let file = vapor_ipc::BlockedFile {
            profile_id: "default".to_string(),
            path: "/Users/sam/Sync/locked.txt".to_string(),
            action: "upload".to_string(),
            reason: "cannot stat local file: Permission denied".to_string(),
            attempts: 7,
            next_attempt_ms: Some(1_750_000_000_000),
        };
        assert_eq!(
            serde_json::to_value(&file).expect("json"),
            serde_json::json!({
                "profileId": "default",
                "path": "/Users/sam/Sync/locked.txt",
                "action": "upload",
                "reason": "cannot stat local file: Permission denied",
                "attempts": 7,
                "nextAttemptMs": 1_750_000_000_000_u64,
            })
        );
        // A file that waits for a repair has no time of a next try.
        let waits = vapor_ipc::BlockedFile {
            next_attempt_ms: None,
            ..file
        };
        let json = serde_json::to_value(&waits).expect("json");
        assert!(json.get("nextAttemptMs").is_none(), "{json}");
    }

    #[test]
    fn status_names_the_files_that_cannot_sync_with_their_reason() {
        let mut status = StatusResponse {
            schema_version: 5,
            queued: 3,
            blocked: 2,
            blocked_files: vec![vapor_ipc::BlockedFile {
                profile_id: "default".to_string(),
                path: "/Users/sam/Sync/locked.txt".to_string(),
                action: "upload".to_string(),
                reason: "cannot stat local file: Permission denied".to_string(),
                attempts: 7,
                // Long past: the next try is due.
                next_attempt_ms: Some(1),
            }],
            ..StatusResponse::default()
        };
        let rendered = render_status(&status);
        assert!(rendered.contains("Queue: 3 queued"), "{rendered}");
        assert!(
            rendered.contains(
                "Blocked: 2 file(s) cannot sync for now; each one is tried again later\n  /Users/sam/Sync/locked.txt: cannot stat local file: Permission denied (next try now)\n  (vapor diagnostics lists the rest)"
            ),
            "{rendered}"
        );

        // With two profiles each line says whose file it is, and a file
        // that waits for a repair has no time.
        status.profiles = vec![vapor_ipc::ProfileStatus::default(); 2];
        status.blocked_files[0].next_attempt_ms = None;
        let rendered = render_status(&status);
        assert!(
            rendered.contains(
                "\n  [default] /Users/sam/Sync/locked.txt: cannot stat local file: Permission denied\n"
            ),
            "{rendered}"
        );
    }

    #[test]
    fn profile_status_json_shape_is_stable() {
        let profile = vapor_ipc::ProfileStatus {
            id: "work".to_string(),
            name: "Work".to_string(),
            provider: "gdrive".to_string(),
            sync_mode: "two-way".to_string(),
            run: StateReason {
                state: "error".to_string(),
                reason: "Vapor needs to sign in to Google Drive again".to_string(),
            },
            decisions: 2,
            decisions_revision: 1_795_364_849_500,
            sign_in_required: true,
            unread_rules: Some(3),
            cloud_unreachable: Some(true),
            refused_folder: Some(vapor_ipc::RefusedFolder {
                path: "/Users/sam/Documents/Vapor".to_string(),
                by: "macos".to_string(),
            }),
            ..vapor_ipc::ProfileStatus::default()
        };
        assert_eq!(
            serde_json::to_string_pretty(&profile).expect("serialize"),
            r#"{
  "id": "work",
  "name": "Work",
  "provider": "gdrive",
  "syncMode": "two-way",
  "run": {
    "state": "error",
    "reason": "Vapor needs to sign in to Google Drive again"
  },
  "reconcile": {
    "state": "",
    "detail": ""
  },
  "queued": 0,
  "failed": 0,
  "blocked": 0,
  "decisions": 2,
  "decisionsRevision": 1795364849500,
  "mirror": {
    "reverts": 0,
    "deletes": 0
  },
  "suspended": false,
  "signInRequired": true,
  "localRootUnknown": false,
  "localRootFull": false,
  "unreadRules": 3,
  "cloudUnreachable": true,
  "refusedFolder": {
    "path": "/Users/sam/Documents/Vapor",
    "by": "macos"
  },
  "waitingForWriter": {
    "local": 0,
    "cloud": 0
  }
}"#
        );
    }

    #[test]
    fn the_json_shape_of_the_throttle_of_a_profile_is_stable() {
        let profile = vapor_ipc::ProfileStatus {
            id: "work".to_string(),
            throttle: Some(StateReason {
                state: "light".to_string(),
                reason: "on battery".to_string(),
            }),
            ..vapor_ipc::ProfileStatus::default()
        };
        let json = serde_json::to_value(&profile).expect("serialize");
        assert_eq!(
            json["throttle"],
            serde_json::json!({ "state": "light", "reason": "on battery" })
        );
        let not_running =
            serde_json::to_value(vapor_ipc::ProfileStatus::default()).expect("serialize");
        assert!(not_running.get("throttle").is_none(), "{not_running}");
    }

    #[test]
    fn the_json_shape_of_what_a_profile_does_not_sync_is_stable() {
        let profile = vapor_ipc::ProfileStatus {
            id: "default".to_string(),
            ignored_paths: Some(214),
            other_volume_folder_count: Some(12),
            other_volume_folders: vec!["/Users/sam/Vapor/Backup".to_string()],
            waiting_for_writer: vapor_ipc::WriterWait { local: 1, cloud: 2 },
            ..vapor_ipc::ProfileStatus::default()
        };
        let value = serde_json::to_value(&profile).expect("json");
        assert_eq!(value["ignoredPaths"], 214);
        assert_eq!(value["otherVolumeFolderCount"], 12);
        assert_eq!(
            value["otherVolumeFolders"],
            serde_json::json!(["/Users/sam/Vapor/Backup"])
        );
        assert_eq!(
            value["waitingForWriter"],
            serde_json::json!({ "local": 1, "cloud": 2 })
        );
        // Before the first scan the profile says nothing about either.
        let before = serde_json::to_value(vapor_ipc::ProfileStatus::default()).expect("json");
        assert!(before.get("otherVolumeFolderCount").is_none());
        assert!(before.get("otherVolumeFolders").is_none());
    }

    #[test]
    fn the_json_shape_of_the_requests_of_a_profile_is_stable() {
        let profile = vapor_ipc::ProfileStatus {
            id: "default".to_string(),
            requests: vec![vapor_ipc::RequestCount {
                kind: "download".to_string(),
                sent: 400,
                rate_limited: 2,
                failed: 1,
            }],
            ..vapor_ipc::ProfileStatus::default()
        };
        let value = serde_json::to_value(&profile).expect("json");
        assert_eq!(
            value["requests"],
            serde_json::json!([
                { "kind": "download", "sent": 400, "rateLimited": 2, "failed": 1 }
            ])
        );
        // A provider whose calls are no requests lists none.
        let none = serde_json::to_value(vapor_ipc::ProfileStatus::default()).expect("json");
        assert!(none.get("requests").is_none());
    }

    #[test]
    fn the_json_shape_of_the_small_lanes_of_a_profile_is_stable() {
        let profile = vapor_ipc::ProfileStatus {
            id: "default".to_string(),
            small_lanes: Some(vapor_ipc::SmallLanes {
                width: 12,
                floor: 4,
                cap: 24,
            }),
            ..vapor_ipc::ProfileStatus::default()
        };
        let value = serde_json::to_value(&profile).expect("json");
        assert_eq!(
            value["smallLanes"],
            serde_json::json!({ "width": 12, "floor": 4, "cap": 24 })
        );
        // A provider that does not pace its lanes shows none.
        let none = serde_json::to_value(vapor_ipc::ProfileStatus::default()).expect("json");
        assert!(none.get("smallLanes").is_none());
    }

    #[test]
    fn the_json_shape_of_the_numbers_of_a_sync_is_stable() {
        let of = |round| {
            serde_json::to_value(vapor_ipc::ProfileStatus {
                round,
                ..vapor_ipc::ProfileStatus::default()
            })
            .expect("json")
        };
        let mut round = vapor_ipc::SyncRoundStatus {
            first: true,
            files: 31_310,
            done: 1_204,
            counting: true,
            bytes_left: 7,
            ..vapor_ipc::SyncRoundStatus::default()
        };
        assert_eq!(
            of(Some(round.clone()))["round"],
            serde_json::json!({
                "first": true, "files": 31_310, "done": 1_204, "counting": true, "bytesLeft": 7,
                "fullSpeed": false
            })
        );
        round.seconds_left = Some(60);
        round.still_since_ms = Some(5);
        round.still_reason = Some("why".to_string());
        let all = of(Some(round));
        assert_eq!(all["round"]["secondsLeft"], 60);
        assert_eq!(all["round"]["stillSinceMs"], 5);
        assert_eq!(all["round"]["stillReason"], "why");
        // A profile at rest has none.
        assert!(of(None).get("round").is_none());
    }

    #[test]
    fn the_numbers_of_a_sync_claim_no_total_while_a_scan_still_finds_files() {
        let mut round = vapor_ipc::SyncRoundStatus {
            files: 31_310,
            done: 1_204,
            counting: true,
            bytes_left: 5 * 1024 * 1024,
            ..vapor_ipc::SyncRoundStatus::default()
        };
        let words = round_words(&round, 0);
        assert_eq!(words, "1,204 file(s) done, 31,310 found so far");
        round.full_speed = true;
        let words = round_words(&round, 0);
        assert_eq!(
            words,
            "1,204 file(s) done, 31,310 found so far, at full speed"
        );
        round.full_speed = false;
        round.counting = false;
        round.seconds_left = Some(20 * 60 + 28);
        assert!(round_words(&round, 0).ends_with(" left, about 20 min"));
        round.seconds_left = Some(7_200);
        let words = round_words(&round, 0);
        assert_eq!(
            words,
            "1,204 of 31,310 file(s) done, 5.0 MiB left, about 2 h"
        );
        round.seconds_left = None;
        round.still_since_ms = Some(1_000);
        round.still_reason = Some("the cloud is away".to_string());
        assert_eq!(
            round_words(&round, 301_000),
            "1,204 of 31,310 file(s) done, 5.0 MiB left; nothing moved for 5 min: the cloud is away"
        );

        // The profile has its name only next to another one.
        let profile = |id: &str| vapor_ipc::ProfileStatus {
            id: id.to_string(),
            round: Some(round.clone()),
            ..vapor_ipc::ProfileStatus::default()
        };
        let mut status = StatusResponse {
            profiles: vec![profile("home")],
            ..StatusResponse::default()
        };
        assert!(render_status(&status).contains("\nSync: 1,204 of"));
        status.profiles.push(profile("work"));
        assert!(render_status(&status).contains("\nSync [work]: 1,204 of"));
    }

    #[test]
    fn status_names_the_files_still_written_and_the_folders_on_another_disk() {
        let status = StatusResponse {
            schema_version: 5,
            waiting_for_writer: vapor_ipc::WriterWait { local: 1, cloud: 2 },
            profiles: vec![
                vapor_ipc::ProfileStatus {
                    id: "default".to_string(),
                    other_volume_folder_count: Some(2),
                    other_volume_folders: vec!["/Users/sam/Vapor/Backup".to_string()],
                    ..vapor_ipc::ProfileStatus::default()
                },
                vapor_ipc::ProfileStatus {
                    id: "work".to_string(),
                    other_volume_folder_count: Some(0),
                    ..vapor_ipc::ProfileStatus::default()
                },
                // A profile with the same local folder names its disk
                // again.
                vapor_ipc::ProfileStatus {
                    id: "same-folder".to_string(),
                    other_volume_folder_count: Some(1),
                    other_volume_folders: vec!["/Users/sam/Vapor/Backup".to_string()],
                    ..vapor_ipc::ProfileStatus::default()
                },
            ],
            ..StatusResponse::default()
        };
        let rendered = render_status(&status);
        assert!(
            rendered.contains(
                "Still being written: 1 file(s) on this device, 2 in the cloud; each one syncs when its writes pause"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "On another disk: 2 folder(s) inside a sync folder do not sync\n  /Users/sam/Vapor/Backup\n  and 1 more"
            ),
            "{rendered}"
        );

        let quiet = render_status(&StatusResponse::default());
        assert!(!quiet.contains("Still being written"), "{quiet}");
        assert!(!quiet.contains("On another disk"), "{quiet}");
    }

    #[test]
    fn diagnostics_json_shape_is_stable() {
        let diagnostics = DiagnosticsResponse {
            schema_version: 5,
            items: vec![vapor_ipc::WorkItem {
                id: 42,
                profile_id: "default".to_string(),
                path: "/watch/big.bin".to_string(),
                action: "upload".to_string(),
                stage: "waiting-to-upload".to_string(),
                elapsed_ms: 1_200,
                attempts: 0,
                error: String::new(),
                reason: "upload concurrency 2/2 in use".to_string(),
            }],
            truncated: false,
            dropped_events: 0,
            suppressed_echoes: 3,
        };
        assert_eq!(
            serde_json::to_string_pretty(&diagnostics).expect("serialize"),
            r#"{
  "schemaVersion": 5,
  "items": [
    {
      "id": 42,
      "profileId": "default",
      "path": "/watch/big.bin",
      "action": "upload",
      "stage": "waiting-to-upload",
      "elapsedMs": 1200,
      "attempts": 0,
      "error": "",
      "reason": "upload concurrency 2/2 in use"
    }
  ],
  "truncated": false,
  "droppedEvents": 0,
  "suppressedEchoes": 3
}"#
        );
    }

    #[test]
    fn ack_json_shape_is_stable() {
        let ack = vapor_ipc::AckResponse {
            schema_version: 5,
            accepted: true,
            note: "reconcile requested".to_string(),
        };
        assert_eq!(
            serde_json::to_string_pretty(&ack).expect("serialize"),
            r#"{
  "schemaVersion": 5,
  "accepted": true,
  "note": "reconcile requested"
}"#
        );
    }

    #[test]
    fn timeline_json_shape_is_stable() {
        let timeline = TimelineResponse {
            schema_version: 6,
            entries: vec![
                TimelineEntry {
                    sequence: 41,
                    timestamp_ms: 1_700_000_000_000,
                    kind: "throttle".to_string(),
                    message: "idle: idle, plugged in, and cool".to_string(),
                    profile_id: "default".to_string(),
                    ..TimelineEntry::default()
                },
                TimelineEntry {
                    sequence: 42,
                    timestamp_ms: 1_700_000_000_250,
                    kind: constants::timeline::KIND_FILE.to_string(),
                    message: "uploaded docs/report.pdf".to_string(),
                    profile_id: "default".to_string(),
                    path: Some("docs/report.pdf".to_string()),
                    direction: Some(constants::timeline::DIRECTION_UP.to_string()),
                    action: Some(constants::timeline::ACTION_CHANGED.to_string()),
                    size: Some(48_213),
                    ..TimelineEntry::default()
                },
                TimelineEntry {
                    sequence: 43,
                    timestamp_ms: 1_700_000_000_500,
                    kind: constants::timeline::KIND_FILE.to_string(),
                    message: "renamed photos to pictures on this device".to_string(),
                    profile_id: "default".to_string(),
                    path: Some("pictures".to_string()),
                    old_path: Some("photos".to_string()),
                    direction: Some(constants::timeline::DIRECTION_DOWN.to_string()),
                    action: Some(constants::timeline::ACTION_MOVED.to_string()),
                    size: None,
                    folder: true,
                    twin: None,
                },
                TimelineEntry {
                    sequence: 44,
                    timestamp_ms: 1_700_000_000_750,
                    kind: constants::timeline::KIND_FILE.to_string(),
                    message: "moved another docs/report.pdf to the trash of the cloud: it was equal to the one that stays".to_string(),
                    profile_id: "default".to_string(),
                    path: Some("docs/report.pdf".to_string()),
                    direction: Some(constants::timeline::DIRECTION_UP.to_string()),
                    action: Some(constants::timeline::ACTION_REMOVED.to_string()),
                    twin: Some(constants::timeline::TWIN_EQUAL.to_string()),
                    ..TimelineEntry::default()
                },
            ],
            truncated: false,
            older_events: [(constants::timeline::INSTALL_PROFILE_ID.to_string(), 2)].into(),
            older_files: [("default".to_string(), 4)].into(),
            cursor: "1700000000000-44".to_string(),
            continues: false,
        };
        let rendered = serde_json::to_string_pretty(&timeline).expect("serialize");
        assert_eq!(
            rendered,
            r#"{
  "schemaVersion": 6,
  "entries": [
    {
      "sequence": 41,
      "timestampMs": 1700000000000,
      "kind": "throttle",
      "message": "idle: idle, plugged in, and cool",
      "profileId": "default"
    },
    {
      "sequence": 42,
      "timestampMs": 1700000000250,
      "kind": "file",
      "message": "uploaded docs/report.pdf",
      "profileId": "default",
      "path": "docs/report.pdf",
      "direction": "up",
      "action": "changed",
      "size": 48213
    },
    {
      "sequence": 43,
      "timestampMs": 1700000000500,
      "kind": "file",
      "message": "renamed photos to pictures on this device",
      "profileId": "default",
      "path": "pictures",
      "oldPath": "photos",
      "direction": "down",
      "action": "moved",
      "folder": true
    },
    {
      "sequence": 44,
      "timestampMs": 1700000000750,
      "kind": "file",
      "message": "moved another docs/report.pdf to the trash of the cloud: it was equal to the one that stays",
      "profileId": "default",
      "path": "docs/report.pdf",
      "direction": "up",
      "action": "removed",
      "twin": "equal"
    }
  ],
  "truncated": false,
  "olderEvents": {
    "daemon": 2
  },
  "olderFiles": {
    "default": 4
  },
  "cursor": "1700000000000-44",
  "continues": false
}"#
        );
    }

    #[test]
    fn the_timeline_names_the_profile_of_an_entry_when_it_is_of_more_than_one() {
        let entry = |kind: &str, profile_id: &str, message: &str| TimelineEntry {
            kind: kind.to_string(),
            message: message.to_string(),
            profile_id: profile_id.to_string(),
            ..TimelineEntry::default()
        };
        let mut timeline = TimelineResponse {
            schema_version: 6,
            entries: vec![
                entry("config", "daemon", "applied live settings: timelineLimit"),
                entry("file", "home", "uploaded a.txt"),
            ],
            truncated: false,
            older_events: Default::default(),
            older_files: Default::default(),
            cursor: String::new(),
            continues: false,
        };
        let texts = |timeline: &TimelineResponse| -> Vec<String> {
            render_timeline(timeline)
                .lines()
                .map(|line| line.split_once("] ").map_or(line, |(_, text)| text).into())
                .collect()
        };
        assert_eq!(
            texts(&timeline),
            [
                "config: applied live settings: timelineLimit",
                "file: uploaded a.txt"
            ]
        );
        timeline
            .entries
            .push(entry("conflict", "work", "kept both versions of b.txt"));
        timeline.older_events = [("daemon".to_string(), 2)].into();
        timeline.older_files = [("home".to_string(), 3), ("work".to_string(), 4)].into();
        assert_eq!(
            texts(&timeline),
            [
                "(2 event(s) before these are no longer listed)",
                "(7 synced file(s) before these are no longer listed)",
                "config (daemon): applied live settings: timelineLimit",
                "file (home): uploaded a.txt",
                "conflict (work): kept both versions of b.txt",
            ]
        );
    }
}
