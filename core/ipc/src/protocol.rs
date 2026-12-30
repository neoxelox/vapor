//! Wire-format types for the Vapor IPC channel.
//!
//! All payloads are JSON with camelCase keys and kebab-case values, the
//! same shape `vapor … --json` prints. The envelope is the exception:
//! its tags, the method names, and the error codes are the Rust variant
//! names (`Hello`, `Call`, `Status`, `Ok`, `MethodNotFound`). Top-level
//! types carry an explicit `schemaVersion` per
//! `docs/architecture/ipc-contracts.md`. We use
//! `serde(default)` on every optional field so peer N-1 can omit fields
//! peer N introduced without forcing a hard parse error: the "field
//! omission tolerance" rule from the contracts doc.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use vapor_shared::constants;

/// Convenience tuple returned by [`daemon_supported_versions`].
pub fn daemon_supported_versions() -> (u32, u32) {
    (
        constants::ipc::SCHEMA_VERSION_CURRENT,
        constants::ipc::SCHEMA_VERSION_MIN_SUPPORTED,
    )
}

/// First message every client sends. The server matches the version
/// against its own support window and responds with [`HelloAck`].
///
/// The handshake is what lets two builds find out they cannot talk, so
/// its frames also accept the snake_case keys schema 3 and earlier
/// sent: an older peer gets `IncompatibleVersion`, not a parse error.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    #[serde(alias = "schema_version")]
    pub schema_version: u32,
    #[serde(alias = "supported_min_version")]
    pub supported_min_version: u32,
    /// Free-form identifier, e.g. `"vapor-cli/0.2.0-alpha.3"`. Not
    /// part of the contract; logged on the server side for diagnostics.
    #[serde(default, alias = "client_id")]
    pub client_id: String,
}

/// Server's reply to [`Hello`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloAck {
    #[serde(alias = "schema_version")]
    pub schema_version: u32,
    #[serde(alias = "supported_min_version")]
    pub supported_min_version: u32,
    #[serde(default, alias = "server_id")]
    pub server_id: String,
}

/// Returned in lieu of [`HelloAck`] when the version skew exceeds the
/// supported window. Mirrors the `IncompatibleVersion` error in the
/// contracts doc.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncompatibleVersion {
    #[serde(alias = "peer_version")]
    pub peer_version: u32,
    #[serde(alias = "required_min")]
    pub required_min: u32,
    #[serde(alias = "local_version")]
    pub local_version: u32,
}

/// Methods exposed by the daemon. Each variant is the name that goes
/// on the wire. Unknown method names are rejected with
/// `ErrorBody::MethodNotFound`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Method {
    /// Read the current daemon snapshot.
    Status,
    /// Flip `RunState` to `Paused`: idempotent.
    Pause,
    /// Flip `RunState` back to `Running`: idempotent.
    Resume,
    /// The user's on-demand sync: a whole-scope reconcile admitted
    /// under any throttle state but `Suspended`, and deferred work
    /// released for a short window so what the scan finds moves at once.
    Reconcile,
    /// The sign-in of a profile changed in the secret store: the user
    /// signed out, or in again. The daemon drops the one that it holds in
    /// memory and asks the cloud again at once.
    SignInChanged,
    /// Read the bounded daemon activity timeline.
    Timeline,
    /// Per-intent "why stuck" diagnostics.
    Diagnostics,
    /// Read what the daemon counted about its own work and did not write
    /// to its file yet.
    Stats,
}

/// Top-level request envelope.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload")]
pub enum Request {
    Hello(Hello),
    Call {
        method: Method,
        /// The profile a control request is for (`Pause`, `Resume`,
        /// `Reconcile`, `SignInChanged`). Left out, the request is for every profile.
        /// The other methods take none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        /// `Timeline` only: the cursor of an earlier answer, for the
        /// entries after it. The other methods take none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
}

/// Successful response payloads, indexed by which method they answer.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload")]
#[allow(clippy::large_enum_variant)] // wire envelope; boxing would change the JSON shape reasoning for zero wins
pub enum ResponseBody {
    HelloAck(HelloAck),
    IncompatibleVersion(IncompatibleVersion),
    Status(StatusResponse),
    /// Generic acknowledgement for fire-and-forget control endpoints
    /// (Pause / Resume / Reconcile). The `accepted` flag
    /// reflects whether the request actually changed any state: the
    /// daemon currently always returns `true` once the request reaches
    /// the runtime, but
    /// future versions may return `false` for no-op cases (e.g.
    /// pausing an already-paused daemon).
    Ack(AckResponse),
    Timeline(TimelineResponse),
    Diagnostics(DiagnosticsResponse),
    Stats(StatsResponse),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AckResponse {
    pub schema_version: u32,
    pub accepted: bool,
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineEntry {
    /// Counts up over every entry of the daemon's run: the order of the
    /// entries, and what tells two of them apart.
    #[serde(default)]
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub kind: String,
    pub message: String,
    /// Profile the event belongs to.
    #[serde(default)]
    pub profile_id: String,
    /// The file that an entry of the kind `file`, `conflict`, or
    /// `failure` is about: relative to the profile's local folder, with
    /// `/` between the names. Only an entry of the kind `file` has the
    /// fields after this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Where a moved file was before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// The side that changed: one of `constants::timeline::DIRECTION_*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    /// What happened there: one of `constants::timeline::ACTION_*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// The size in bytes of a file whose content was sent or fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// The entry is a folder that moved or went as a whole.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub folder: bool,
    /// Another file with the name of `path` went, and the one at `path`
    /// is still there: one of `constants::timeline::TWIN_*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub twin: Option<String>,
}

/// One queued or in-flight piece of work with the reason it is not
/// moving yet: the rows of `vapor diagnostics`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItem {
    pub id: i64,
    #[serde(default)]
    pub profile_id: String,
    pub path: String,
    /// What the item does: one of `constants::intent::ACTION_*`.
    pub action: String,
    /// Where it is: one of `constants::intent::STAGE_*`.
    pub stage: String,
    /// How long it has been in `stage`.
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub attempts: u32,
    /// The last error, when an attempt failed.
    #[serde(default)]
    pub error: String,
    /// Why the item is not progressing right now.
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsResponse {
    pub schema_version: u32,
    #[serde(default)]
    pub items: Vec<WorkItem>,
    /// True when the daemon truncated the list to its per-response cap.
    #[serde(default)]
    pub truncated: bool,
    /// Events dropped at the bounded fs-event ingest boundary since
    /// startup (callback-vs-runtime backpressure signal).
    #[serde(default)]
    pub dropped_events: u64,
    /// The daemon's own writes seen again by the watcher or the cloud
    /// feed and skipped, since startup (loop prevention).
    #[serde(default)]
    pub suppressed_echoes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineResponse {
    pub schema_version: u32,
    #[serde(default)]
    pub entries: Vec<TimelineEntry>,
    /// True when the daemon left the oldest entries out so that the
    /// response fits one frame.
    #[serde(default)]
    pub truncated: bool,
    /// For each profile id, how many of its events are older than those
    /// of this response: the daemon counted them, and keeps them no more
    /// or had no room for them here. `daemon` counts the events of the
    /// whole install. A profile that lost none is not in it.
    #[serde(default)]
    pub older_events: BTreeMap<String, u64>,
    /// The same count for the synced files of each profile.
    #[serde(default)]
    pub older_files: BTreeMap<String, u64>,
    /// Names the end of this response. A request with it gets only what
    /// came after. It means nothing else, and it is empty in the answer
    /// of a daemon that cannot continue one.
    #[serde(default)]
    pub cursor: String,
    /// The entries come right after the cursor of the request, with none
    /// missing between the two. Entries that the reader has already are
    /// not in the older ones. `false` for a response with everything:
    /// the request had no cursor, or the daemon cannot go on from it.
    #[serde(default)]
    pub continues: bool,
}

/// The counts that are not in the file of the statistics. A reader adds
/// them to the rows of the file.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsResponse {
    pub schema_version: u32,
    /// The number of the last write that is in the file. When the file has
    /// a later one, it holds some of these rows too: ask again. `None`
    /// while the daemon wrote nothing.
    #[serde(default)]
    pub written: Option<u64>,
    #[serde(default)]
    pub rows: Vec<StatsRow>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsRow {
    /// Empty for the row of the whole daemon.
    #[serde(default)]
    pub profile_id: String,
    pub span_seconds: u64,
    pub began_ms: u64,
    #[serde(default)]
    pub counts: vapor_shared::statistics::Counts,
}

/// Wrapper response sent over the wire. Distinguishes success
/// (`Ok(body)`) from protocol-level failures (`Err(error)`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", content = "value")]
#[allow(clippy::large_enum_variant)] // short-lived wire envelope
pub enum Response {
    Ok(ResponseBody),
    Err(ErrorBody),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "code", content = "message")]
pub enum ErrorBody {
    /// The handshake hasn't completed yet (or failed) on this session.
    HandshakeRequired(String),
    /// The handshake found peers outside the supported skew window.
    IncompatibleVersion(IncompatibleVersion),
    /// Method name was unknown on the server side.
    MethodNotFound(String),
    /// The frame's declared length was over [`vapor_shared::constants::ipc::MAX_PAYLOAD_BYTES`].
    PayloadTooLarge(u32),
    /// Generic backend error while servicing a request.
    Backend(String),
}

/// A state and why it holds.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateReason {
    pub state: String,
    #[serde(default)]
    pub reason: String,
}

/// What the whole-scope scan is doing: `state` is one of
/// `constants::reconcile_state::*`; `detail` says what it waits for or
/// what it scans, and is empty when idle.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileStatus {
    pub state: String,
    #[serde(default)]
    pub detail: String,
}

/// What a one-way mirror changed to match its source, since startup.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorCounts {
    #[serde(default)]
    pub reverts: u64,
    #[serde(default)]
    pub deletes: u64,
}

/// Files that change with no pause long enough for Vapor to take them:
/// each has waited longer than the longest quiet window for its writer
/// to stop. `local` counts the files of this device, which wait in the
/// debounce; `cloud` the files of the cloud folder, which wait in the
/// changes feed of the provider. Neither has a queue row.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriterWait {
    #[serde(default)]
    pub local: u64,
    #[serde(default)]
    pub cloud: u64,
}

/// `Status` method response: the daemon as a whole, then one row per
/// profile. The daemon-wide run state is the most severe profile's.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusResponse {
    pub schema_version: u32,
    /// Which daemon build answered (`vapord/<version>`).
    #[serde(default)]
    pub daemon: String,
    /// The provider of the profile the daemon-wide state comes from
    /// (`filesystem`, `gdrive`); `none` when no profile is enabled.
    pub provider: String,
    /// `state` is one of `constants::run_state::*`; `reason` is the
    /// profile's own explanation (a suspension first, otherwise the
    /// first profile in that state that gives one).
    pub run: StateReason,
    /// `state` is one of `constants::throttle_state::*`.
    pub throttle: StateReason,
    #[serde(default)]
    pub reconcile: ReconcileStatus,
    /// Work waiting in the durable queue, across profiles.
    #[serde(default)]
    pub queued: u64,
    /// Work that failed for good, across profiles.
    #[serde(default)]
    pub failed: u64,
    /// Files that cannot be synced for now, across profiles: each one
    /// failed several times in a row and is tried again minutes apart, or
    /// it waits until Vapor can read the ignore rules of its folder. They
    /// are not part of `queued`.
    #[serde(default)]
    pub blocked: u64,
    /// The first blocked files, each with its reason.
    #[serde(default)]
    pub blocked_files: Vec<BlockedFile>,
    /// Open decisions across profiles (`vapor decisions list`),
    /// conflicts included.
    #[serde(default)]
    pub decisions: u64,
    #[serde(default)]
    pub mirror: MirrorCounts,
    /// Files that wait for their writer, across profiles.
    #[serde(default)]
    pub waiting_for_writer: WriterWait,
    /// What the user paused is not saved, so it does not last over a
    /// restart, or the pause of before could not be read, so every profile is
    /// paused until they resume.
    #[serde(default)]
    pub pause_problem: Option<String>,
    /// Set when a restart-required key of `vapor.json` changed under the
    /// running daemon; names the keys and the command to run.
    #[serde(default)]
    pub restart_required: Option<String>,
    /// Vapor keeps the device awake now: files move, it is plugged in, and
    /// `keepAwake` is on.
    #[serde(default)]
    pub keeps_awake: bool,
    /// Ceilings, measured use, and idle boost. `None` until the daemon
    /// has sampled once.
    #[serde(default)]
    pub resources: Option<ResourcesStatus>,
    #[serde(default)]
    pub profiles: Vec<ProfileStatus>,
}

/// A file that cannot be synced for now, as `vapor status` names it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BlockedFile {
    #[serde(default)]
    pub profile_id: String,
    pub path: String,
    /// What Vapor tries to do with it: one of
    /// `constants::intent::ACTION_*`.
    #[serde(default)]
    pub action: String,
    /// Why the last try failed, or what the file waits for.
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub attempts: u32,
    /// When the next try is due, in milliseconds since the Unix epoch.
    /// Absent for a file that waits until Vapor can read the ignore rules
    /// of its folder: it goes on when they can be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_ms: Option<u64>,
}

/// A sync folder that the system does not let Vapor read.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefusedFolder {
    pub path: String,
    /// `macos` for a privacy rule, which a person changes in System Settings,
    /// or `permissions` for the ones of the folder.
    pub by: String,
}

/// One profile's row inside [`StatusResponse`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProfileStatus {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub provider: String,
    /// `two-way` / `pull-only` / `push-only`.
    #[serde(default)]
    pub sync_mode: String,
    /// What is watched, what blocks sync, or which decision it waits on.
    #[serde(default)]
    pub run: StateReason,
    #[serde(default)]
    pub reconcile: ReconcileStatus,
    #[serde(default)]
    pub queued: u64,
    #[serde(default)]
    pub failed: u64,
    /// Files of this profile that cannot be synced for now.
    #[serde(default)]
    pub blocked: u64,
    #[serde(default)]
    pub decisions: u64,
    /// A number that goes up at each change of a question of this
    /// profile: one that comes, is answered, opens again, gets other
    /// words, or ends. Compare it only for equality. It covers what the
    /// state database holds of the questions, not the `loss` or the
    /// `mark` that `vapor decisions list` derives at the read.
    #[serde(default)]
    pub decisions_revision: u64,
    #[serde(default)]
    pub mirror: MirrorCounts,
    /// The profile was stopped by its configuration or by repeated
    /// failures; `run.reason` says why. The other profiles keep syncing.
    #[serde(default)]
    pub suspended: bool,
    /// The provider refused this profile's sign-in (expired, revoked, or
    /// never stored). Sync is on hold until the user runs
    /// `vapor auth login --profile <id>`; queued work is kept.
    #[serde(default)]
    pub sign_in_required: bool,
    /// The local folder takes no root marker, and nothing else tells it
    /// from another folder: sync waits until it takes the marker.
    /// `run.reason` says why in words.
    #[serde(default)]
    pub local_root_unknown: bool,
    /// The cause of `local_root_unknown` is a disk with no room for the
    /// marker: sync waits until the disk has room.
    #[serde(default)]
    pub local_root_full: bool,
    /// How many folders wait until Vapor can read their ignore rules:
    /// nothing in them syncs, and nobody knows how many files they hold.
    /// The local folder itself counts as one, and then the whole profile
    /// waits. `vapor ignored` names each one. Absent while it is not
    /// known: before the first read of the ignore files after a start, for
    /// a profile that does not run, and from a daemon of an older build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_rules: Option<u64>,
    /// The last look at the cloud folder could not reach the cloud.
    /// `run.state` can still be `running`: Vapor keeps trying, and
    /// `run.reason` gives the cause. Absent for a profile that does not
    /// run, and from a daemon of an older build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_unreachable: Option<bool>,
    /// The local folder, or a cloud folder on a disk, that the system does not
    /// let Vapor read. Sync waits until it can, and `run.reason` says what to
    /// do. Absent for a profile that can read both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_folder: Option<RefusedFolder>,
    /// How many entries on this device the ignore rules keep out of
    /// sync, as the last whole-scope scan counted them: a file, or a
    /// folder with everything under it, is one. Absent until a scan
    /// has finished. `vapor ignored` lists them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignored_paths: Option<u64>,
    /// How many folders the scans left out because they are on another
    /// volume than their sync folder: a disk mounted inside the local
    /// folder, or inside a cloud folder on a disk. A folder stands for
    /// everything under it. Absent until a whole-scope scan has
    /// finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_volume_folder_count: Option<u64>,
    /// The first of those folders by path, at most
    /// `constants::state::STATUS_OTHER_VOLUME_FOLDERS_MAX`, so that the
    /// status stays small: the count above is the whole number. A
    /// folder of this device is named by its path here, a folder of the
    /// cloud side by its path under the cloud folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_volume_folders: Vec<String>,
    /// Files of this profile that wait for their writer.
    #[serde(default)]
    pub waiting_for_writer: WriterWait,
    /// The requests that the provider of this profile sent to its
    /// cloud since the daemon started, by kind: only the kinds with a
    /// request. Empty for a provider whose calls are no requests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requests: Vec<RequestCount>,
    /// The width of the lanes of small work in effect, for a provider
    /// that paces them by the rate-limit answers of its account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub small_lanes: Option<SmallLanes>,
    /// The throttle state of this profile and its reason. Each profile
    /// has its own controller, so its state can differ from the one at
    /// the top. The ceilings are one budget for every profile, in
    /// `resources` at the top. Absent for a profile that does not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throttle: Option<StateReason>,
    /// The numbers of the sync that goes on. Absent at rest, for a profile
    /// that does not run, and from a daemon of an older build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<SyncRoundStatus>,
}

/// How far a sync is. It counts from the moment when the profile had work
/// until it rests, so its numbers do not go back while a scan still finds
/// files.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncRoundStatus {
    /// It is the first sync of the profile. Its numbers are those of the
    /// whole folder and go on after a restart of the daemon.
    #[serde(default)]
    pub first: bool,
    /// The files that the sync has, as far as they are known. A file that
    /// changes again counts again.
    #[serde(default)]
    pub files: u64,
    /// The files of them that are done. The rest waits, runs, or cannot
    /// sync.
    #[serde(default)]
    pub done: u64,
    /// A scan still finds files, so `files` is not all of them.
    #[serde(default)]
    pub counting: bool,
    /// The bytes that are left of the files whose size is known.
    #[serde(default)]
    pub bytes_left: u64,
    /// The time that is left at the speed of the last minutes. Absent while
    /// `counting`, in the first minute, and while nothing moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds_left: Option<u64>,
    /// Since when no file ended and no byte moved, with files that wait.
    /// Absent until that lasts for some minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still_since_ms: Option<u64>,
    /// Why nothing moves, with `stillSinceMs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still_reason: Option<String>,
    /// This first sync runs at full speed now. It is `false` while something
    /// slows it down (heat, the battery, Low Power Mode, a busy device), and
    /// when the user answered no in the setup.
    #[serde(default)]
    pub full_speed: bool,
}

/// The width of each lane of small work of a profile, in places: the
/// transfer slots of the throttle state (`floor`), wider while the
/// cloud account gets no rate-limit answer, and never wider than `cap`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SmallLanes {
    pub width: u64,
    pub floor: u64,
    pub cap: u64,
}

/// The requests of one kind (`constants::request_kind`) that the
/// provider of a profile sent, with the answers that were a rate limit
/// of the cloud or another failure. `sent` counts all of them.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RequestCount {
    pub kind: String,
    #[serde(default)]
    pub sent: u64,
    #[serde(default)]
    pub rate_limited: u64,
    #[serde(default)]
    pub failed: u64,
}

/// A resource ceiling and how much of it is in use.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Ceiling {
    #[serde(default)]
    pub limit_percent: u8,
    #[serde(default)]
    pub used_percent: u8,
}

/// The bandwidth ceiling. `limitPercent` is a share of the link
/// capacity, which the daemon measures for each direction; `usedKbps`
/// is what it moved over the last seconds, both directions together.
/// A capacity is absent while nothing is known about that direction,
/// and then that direction has no limit.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BandwidthCeiling {
    #[serde(default)]
    pub limit_percent: u8,
    #[serde(default)]
    pub used_kbps: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_capacity_kbps: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_capacity_kbps: Option<u64>,
}

/// The effective ceilings (raised by idle boost while it is active),
/// what the daemon uses of them, and idle boost's state.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ResourcesStatus {
    #[serde(default)]
    pub cpu: Ceiling,
    #[serde(default)]
    pub memory: Ceiling,
    #[serde(default)]
    pub bandwidth: BandwidthCeiling,
    /// `state` is one of `constants::idle_boost_state::*`.
    #[serde(default)]
    pub idle_boost: StateReason,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_round_trips_through_serde_with_optional_client_id() {
        let hello = Hello {
            schema_version: 1,
            supported_min_version: 1,
            client_id: "vapor-cli/test".to_string(),
        };
        let bytes = serde_json::to_vec(&hello).expect("serialize");
        let decoded: Hello = serde_json::from_slice(&bytes).expect("deserialize");
        assert_eq!(decoded, hello);
    }

    #[test]
    fn hello_tolerates_missing_client_id_field() {
        let raw = r#"{"schemaVersion":3,"supportedMinVersion":3}"#;
        let decoded: Hello = serde_json::from_str(raw).expect("deserialize without client_id");
        assert_eq!(decoded.client_id, "");
    }

    #[test]
    fn unknown_field_in_hello_payload_is_ignored_not_rejected() {
        // Forward compatibility: a future field appended by peer N+1
        // must not break peer N's parser.
        let raw = r#"{
            "schemaVersion": 3,
            "supportedMinVersion": 3,
            "clientId": "vapor-cli/test",
            "futureField": ["data", 42]
        }"#;
        let decoded: Hello = serde_json::from_str(raw).expect("deserialize with future field");
        assert_eq!(decoded.schema_version, 3);
    }

    #[test]
    fn request_envelope_round_trips_status_call() {
        let req = Request::Call {
            method: Method::Status,
            profile: None,
            after: None,
        };
        let bytes = serde_json::to_vec(&req).expect("serialize");
        let decoded: Request = serde_json::from_slice(&bytes).expect("deserialize");
        assert_eq!(decoded, req);
    }

    #[test]
    fn a_call_names_a_profile_only_when_it_is_for_one() {
        // A call for every profile has the shape it always had, so a
        // peer that knows no profile argument reads and writes it.
        let for_all = Request::Call {
            method: Method::Pause,
            profile: None,
            after: None,
        };
        assert_eq!(
            serde_json::to_string(&for_all).expect("serialize"),
            r#"{"kind":"Call","payload":{"method":"Pause"}}"#
        );
        let decoded: Request =
            serde_json::from_str(r#"{"kind":"Call","payload":{"method":"Pause"}}"#)
                .expect("deserialize");
        assert_eq!(decoded, for_all);

        let for_one = Request::Call {
            method: Method::Pause,
            profile: Some("work".to_string()),
            after: None,
        };
        assert_eq!(
            serde_json::to_string(&for_one).expect("serialize"),
            r#"{"kind":"Call","payload":{"method":"Pause","profile":"work"}}"#
        );
    }

    #[test]
    fn response_envelope_round_trips_ok_and_err_variants() {
        let ok = Response::Ok(ResponseBody::Status(StatusResponse {
            schema_version: 1,
            daemon: "vapord/test".to_string(),
            provider: "Filesystem (stub)".to_string(),
            run: StateReason {
                state: "running".to_string(),
                reason: String::new(),
            },
            throttle: StateReason {
                state: "idle".to_string(),
                reason: "idle, plugged in, and cool".to_string(),
            },
            ..StatusResponse::default()
        }));
        let err = Response::Err(ErrorBody::PayloadTooLarge(8_388_608));

        let ok_bytes = serde_json::to_vec(&ok).expect("serialize");
        let err_bytes = serde_json::to_vec(&err).expect("serialize");
        assert_eq!(
            serde_json::from_slice::<Response>(&ok_bytes).expect("ok"),
            ok
        );
        assert_eq!(
            serde_json::from_slice::<Response>(&err_bytes).expect("err"),
            err
        );
    }

    #[test]
    fn status_payload_missing_later_fields_parses_with_defaults() {
        // Field-omission tolerance: a peer that omits fields added later
        // is read with defaults instead of failing.
        let raw = r#"{
            "schemaVersion": 5,
            "provider": "filesystem",
            "run": {"state": "running"},
            "throttle": {"state": "idle", "reason": "idle"}
        }"#;
        let decoded: StatusResponse = serde_json::from_str(raw).expect("payload parses");
        assert_eq!(decoded.run.state, "running");
        assert_eq!(decoded.queued, 0);
        assert!(decoded.profiles.is_empty());
        assert!(decoded.resources.is_none());
    }

    #[test]
    fn daemon_supported_versions_pulls_from_shared_constants() {
        let (current, min) = daemon_supported_versions();
        assert_eq!(current, constants::ipc::SCHEMA_VERSION_CURRENT);
        assert_eq!(min, constants::ipc::SCHEMA_VERSION_MIN_SUPPORTED);
    }
}
