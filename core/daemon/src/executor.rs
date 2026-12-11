//! Provider-driven staged executor.
//!
//! Every stage performs real work against the local filesystem and
//! the injected [`Provider`].
//! Stage transitions happen on work completion, never on synthetic
//! timers. Local work (hashing) is chunked so one advance call never
//! exceeds its per-tick byte budget; provider work (remote probes,
//! transfer sessions, deletes) is dispatched to the provider-job pool
//! and runs off the tick thread, with outcomes harvested on later
//! ticks: the slice-budget interruptibility discipline (`AGENTS.md
//! §3`) applied without letting provider RTT stall the runtime.
//!
//! Pipeline routes by intent kind:
//! - `Upload` / `Rename` → Planner (probe) → Hash → Upload session job
//! - `Delete` → Planner (probe) → Upload slot (remote-delete job)
//! - `Download` → Planner (probe) → Download session job → atomic local
//!   apply (temp file + rename + op-id tag + self-write record)
//! - `ApplyRemoteDelete` → Planner (probe; local delete + self-write
//!   record)
//!
//! Loop prevention: every completed provider write records into the
//! remote echo cache; every completed local apply records into the
//! local echo cache.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest, Sha256};
use vapor_platform::fs_ops;
use vapor_providers::tags::OpIdTagStore;
use vapor_providers::{
    DownloadRequest, PlannedHash, ProviderError, RemotePath, RemotePrecondition, TransferSession,
    UploadRequest,
};
use vapor_shared::constants;

use crate::clock::{Clock, SystemClock};
use crate::event_intents::PendingIntentKind;
use crate::local_hash::{DisplacedFileCheck, LocalFileHash, LocalHashes, TouchedFileCheck};
use crate::provider_jobs::{
    HiddenObject, JobContext, LocalWorkError, MoveSource, ProbeHash, ProbeRequest, ProbeResult,
    ProviderJobKind, ProviderJobOutcome, TransferDirection, TransferPhase,
};
use crate::retry::RetryFailureKind;
use crate::self_write_cache::SelfWriteCache;
use crate::state_db::{DurableIntentRecord, DurableStateDb, StateDbError};
use crate::workgate::WorkgateSnapshot;
use crate::{DaemonApp, workgate::WorkClass};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionStage {
    Planner,
    WaitingForHash,
    Hash,
    WaitingForUpload,
    Upload,
    WaitingForDownload,
    Download,
}

impl ExecutionStage {
    /// The stage name `vapor diagnostics` prints.
    pub fn wire_name(self) -> &'static str {
        use vapor_shared::constants::intent;
        match self {
            Self::Planner => intent::STAGE_PLANNING,
            Self::WaitingForHash => intent::STAGE_WAITING_TO_HASH,
            Self::Hash => intent::STAGE_HASHING,
            Self::WaitingForUpload => intent::STAGE_WAITING_TO_UPLOAD,
            Self::Upload => intent::STAGE_UPLOADING,
            Self::WaitingForDownload => intent::STAGE_WAITING_TO_DOWNLOAD,
            Self::Download => intent::STAGE_DOWNLOADING,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StagedExecutorSnapshot {
    pub active_total: usize,
    pub planner_running: usize,
    pub waiting_for_hash: usize,
    pub hash_running: usize,
    pub waiting_for_upload: usize,
    pub upload_running: usize,
    pub waiting_for_download: usize,
    pub download_running: usize,
    /// A transfer that the provider owes after a write runs or waits
    /// for its gates or its bucket.
    pub owed_transfer: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StagedExecutorReport {
    pub started: usize,
    pub completed: usize,
    pub retried: usize,
    pub failed: usize,
    /// Strict-mirror local removals performed this advance (pull-only
    /// restore path found no remote counterpart).
    pub mirror_deletes: usize,
    /// `push-only` uploads that landed this advance over what the cloud
    /// held and this device did not last sync.
    pub mirror_reverts: usize,
    /// The files this advance kept both versions of: one path for each
    /// conflict copy it created.
    pub conflict_paths: Vec<PathBuf>,
    /// Renames carried out as server-side moves instead of re-uploads.
    pub moves: usize,
    /// What this advance removed from the cloud, each with the cause.
    pub cloud_deletes: Vec<(PathBuf, &'static str)>,
    /// The downloads that left the queue in this advance: done, ended
    /// by the planner, or failed for good. The record of cloud sizes
    /// forgets their paths.
    pub downloads_ended: Vec<PathBuf>,
    /// A deletion found the local root to be another folder than the
    /// one the profile adopted, and went back to the queue. The runtime
    /// checks the root at once.
    pub local_root_suspect: bool,
    /// A cloud deletion found the cloud root to be another folder than
    /// the one the profile adopted (or found no root, or could not
    /// ask), and went back to the queue before it removed a local
    /// file. The runtime checks the root at once.
    pub cloud_root_suspect: bool,
    /// Files whose name cannot be carried to the cloud, found when an
    /// intent for one was planned. The runtime asks about each one time.
    pub unsyncable_names: Vec<crate::unsyncable::UnsyncableName>,
    /// Files here that took the name of a cloud folder that holds a
    /// file that the index cannot vouch for, each with the files that
    /// the planner saw. The runtime asks about each one time.
    pub files_against_folders: Vec<crate::type_mismatch::Met>,
    /// Cloud folders that a deletion from this device kept, because
    /// they hold files that no listing shows. Each one is on this
    /// device again, empty; the runtime asks what becomes of the files.
    pub kept_cloud_folders: Vec<crate::cloud_only_files::Asked>,
    /// The provider's message when the cloud had no room for an upload
    /// during this advance. The upload went back to the queue to be
    /// tried later; the runtime tells the user.
    pub cloud_storage_full: Option<String>,
    /// The reason and the payload size of the smallest download that
    /// found no room on this device during this advance. The download
    /// went back to the queue with no try spent; the runtime tells the
    /// user and reads the room until it holds the payload. The size is
    /// `None` when only writes found no room: a read of the room cannot
    /// tell when those fit.
    pub device_full: Option<(String, Option<u64>)>,
    /// Provider calls that failed because the cloud sync root itself is
    /// gone. The runtime reacts by blocking admission and re-ensuring
    /// the root (self-healing), so these intents retry rather than fail.
    pub cloud_root_unavailable: usize,
    /// The provider's message when it refused the sign-in during this
    /// advance. The runtime holds the profile until the user signs in
    /// again; the intents involved went back to the queue.
    pub authentication_required: Option<String>,
    /// An intent waits for the changes feed to say where a cloud
    /// object went. The runtime polls the feed at once.
    pub remote_change_expected: bool,
}

/// What the queue says about renames in flight, read at most once a
/// tick. A deletion asks whether a queued transfer could be the new
/// name of its file; a folder renamed with ten thousand files plans
/// ten thousand deletions, and each one reading and checking the queue
/// again would cost the tick thread a quadratic amount of stats.
#[derive(Default)]
pub struct MoveHints {
    /// Sizes of the local files that queued uploads name and the sync
    /// index has no row for: a rename's new name looks like that.
    upload_sizes: Option<std::collections::HashSet<u64>>,
    /// The same local files, each by its name and its size: a folder
    /// that moved on this device has its files queued under their
    /// names.
    upload_names: Option<std::collections::HashSet<(std::ffi::OsString, u64)>>,
    /// Queued downloads whose target is not on this device and has no
    /// index row: a cloud-side rename's new name looks like that.
    download_targets: Option<Vec<PathBuf>>,
    /// For each folder asked about: the folder on the way to it that
    /// the sync index holds under another spelling, when there is one.
    folder_respellings: std::collections::HashMap<PathBuf, Option<Respelling>>,
}

/// A local entry whose name goes to the cloud as one move of the cloud
/// object: the sync index still holds its rows under `old`, and the
/// device stores it as `new`.
///
/// Two cases give one. The name changed only in spelling since its
/// last sync (`Folder` to `FOLDER` on a volume that folds case), which
/// the index shows by itself. Or a row of `name_carries` says so: both
/// sides gave the entry another name, or the cloud gave it one that
/// this profile does not keep.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Respelling {
    old: PathBuf,
    new: PathBuf,
    /// The local path that mirrors where the cloud object is, when a
    /// row of `name_carries` gave this move. `None` when the object is
    /// at the mirror of `old`.
    owed_from: Option<PathBuf>,
}

impl Respelling {
    /// Whether only this device gave the entry another name or place:
    /// the cloud object is still where the index rows are. Such a move
    /// is recorded for a folder that this device renamed.
    fn only_this_device_renamed(&self) -> bool {
        self.old != self.new && self.owed_from.as_ref() == Some(&self.old)
    }

    /// Whether the move expects the cloud object where the index rows
    /// are: only this device gave the entry another name or place, or
    /// other capitals.
    fn cloud_object_is_at_the_old_name(&self) -> bool {
        self.old != self.new && self.owed_from.as_ref().is_none_or(|from| *from == self.old)
    }
}

impl MoveHints {
    /// The local files that a queued upload or rename names and the
    /// sync index has no row for: the path and the size of each.
    fn new_files_in_the_queue(state_db: &DurableStateDb) -> impl Iterator<Item = (PathBuf, u64)> {
        [PendingIntentKind::Upload, PendingIntentKind::Rename]
            .into_iter()
            .flat_map(|kind| state_db.queued_paths_of_kind(kind).unwrap_or_default())
            .filter(|path| state_db.sync_index(path).ok().flatten().is_none())
            .filter_map(|path| {
                let metadata = fs::symlink_metadata(&path).ok()?;
                (metadata.is_file() && crate::name_collision::exactly_present(&path))
                    .then_some((path, metadata.len()))
            })
    }

    fn upload_of_size_is_queued(&mut self, state_db: &DurableStateDb, size_bytes: u64) -> bool {
        self.upload_sizes
            .get_or_insert_with(|| {
                Self::new_files_in_the_queue(state_db)
                    .map(|(_, size)| size)
                    .collect()
            })
            .contains(&size_bytes)
    }

    /// Whether a queued upload could be the new place of one of the
    /// synced files that `rows` reads: a new file with the name and the
    /// size of the row. The rows are then those of a folder that may
    /// have moved on this device. They are read only when the queue
    /// holds a new file.
    fn upload_could_be_one_of(
        &mut self,
        state_db: &DurableStateDb,
        rows: impl FnOnce() -> Result<Vec<crate::state_db::SyncIndexEntry>, StateDbError>,
    ) -> Result<bool, StateDbError> {
        let queued = self.upload_names.get_or_insert_with(|| {
            Self::new_files_in_the_queue(state_db)
                .filter_map(|(path, size)| Some((path.file_name()?.to_os_string(), size)))
                .collect()
        });
        if queued.is_empty() {
            return Ok(false);
        }
        Ok(rows()?.iter().any(|row| {
            row.path
                .file_name()
                .is_some_and(|name| queued.contains(&(name.to_os_string(), row.size_bytes)))
        }))
    }

    /// The respelled folder on the way from the root down to `folder`,
    /// `folder` included. The first folder that has no row under its
    /// own spelling decides: it has rows under another spelling, or
    /// nothing below it ever synced.
    fn folder_respelling(
        &mut self,
        state_db: &DurableStateDb,
        local_root: &Path,
        folder: &Path,
    ) -> Option<Respelling> {
        if let Some(known) = self.folder_respellings.get(folder) {
            return known.clone();
        }
        let mut found = None;
        if let Ok(below) = folder.strip_prefix(local_root) {
            let mut prefix = local_root.to_path_buf();
            for name in below.components() {
                prefix.push(name);
                if state_db.sync_index_has_rows_under(&prefix).unwrap_or(true) {
                    continue;
                }
                found = respelling_of(state_db, &prefix);
                break;
            }
        }
        self.folder_respellings
            .insert(folder.to_path_buf(), found.clone());
        found
    }

    /// Whether a queued download could be the new name of the synced
    /// file at `except`, of `size_bytes`: a download to a name with no
    /// file and no index row here, of that size or of a size that is
    /// not known.
    fn download_could_be_a_move(
        &mut self,
        state_db: &DurableStateDb,
        except: &Path,
        size_bytes: u64,
        cloud_sizes: &crate::remote_sync::CloudSizes,
    ) -> bool {
        self.download_targets
            .get_or_insert_with(|| {
                state_db
                    .queued_paths_of_kind(PendingIntentKind::Download)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|path| {
                        !crate::name_collision::exactly_present(path)
                            && state_db.sync_index(path).ok().flatten().is_none()
                    })
                    .collect()
            })
            .iter()
            .any(|path| path != except && cloud_sizes.could_be(path, size_bytes))
    }
}

/// Everything stage work needs beyond the app + durable queue. The
/// runtime assembles one per tick; tests assemble their own.
pub struct ExecutionEnv<'a> {
    /// Canonical local sync root; `None` means no local scope is
    /// configured and every local-touching intent fails permanent.
    pub local_root: Option<&'a Path>,
    /// The cloud root as the profile configures it. A worker reads its
    /// identity before a cloud deletion removes a local file; `None`
    /// (a fixture with no runtime around it) asks for no such read.
    pub cloud_root: Option<&'a str>,
    /// Sync direction for the scope. Direction gates live in
    /// the planner so no intent kind can bypass them; intents enqueued
    /// before a mode change complete as logged no-ops, which is what
    /// makes a mid-run mode change converge deterministically.
    pub sync_mode: vapor_shared::SyncMode,
    /// Stable device identifier: the conflict-suffix component
    /// and the op-id prefix.
    pub device_id: &'a str,
    /// The profile this executor works for. Each profile numbers its
    /// intents from one, so two profiles of one daemon on one cloud
    /// folder would write under the same op-id without it: one would
    /// take the other's upload for its own echo, and both would stage
    /// their bytes in the same temp file.
    pub profile_id: &'a str,
    /// The provider's content-hash algorithm. Every local hash compared
    /// against an index/outcome/echo hash must use this algorithm: the
    /// index and transfer outcomes carry provider-algorithm hashes (MD5
    /// for Google Drive), so hashing local files with a hard-coded
    /// SHA-256 would never match.
    pub hash_algorithm: vapor_providers::HashAlgorithm,
    /// Daemon-wide bandwidth state: every transfer step asks its
    /// direction's bucket for a byte grant, and a dry bucket holds the
    /// session at its checkpoint until tokens refill.
    pub bandwidth: &'a Arc<crate::bandwidth::TransferBandwidth>,
    /// The tick's view of renames in flight.
    pub move_hints: &'a mut MoveHints,
    /// Op-id tag store for the local side (downloads tag the applied
    /// file so watcher echoes correlate).
    pub tags: &'a OpIdTagStore,
    /// Echo cache keyed by local path (suppresses watcher echoes).
    pub local_echoes: &'a mut SelfWriteCache,
    /// Echo cache keyed by remote path (suppresses feed echoes).
    pub remote_echoes: &'a mut SelfWriteCache,
    /// Where a file Vapor removes on this device goes; `None` unlinks
    /// (the harness fixtures that have no runtime around them). Shared,
    /// because a discard that needs a copy runs on a worker.
    pub trash: Option<&'a Arc<crate::trash::LocalTrash>>,
    /// Room on this device, shared by the downloads of every profile;
    /// `None` checks no room before a download (the harness fixtures
    /// that have no runtime around them).
    pub device_room: Option<&'a Arc<crate::device_room::DeviceRoom>>,
    /// Changes on this device that are not in the durable queue yet
    /// (events inside their quiet window). The create half of a rename
    /// may be among them, so a deletion waits for it.
    pub local_changes_pending: bool,
    /// A reconcile walk of this profile runs. It has not queued every
    /// change yet, so the other half of a rename that it found gone
    /// may still come.
    pub walk_running: bool,
    /// The entries whose change to the cloud's spelling waits for work
    /// under them. Other work under them waits for the rename.
    pub spelling_waits: &'a crate::spelling_waits::SpellingWaits,
    /// How long a deletion that the cloud made waits before it is
    /// looked at again, because the cloud may still be removing (the
    /// changes feed reported a removal a moment ago, or an answer of
    /// the feed is on its way). `None` when the feed says that the
    /// cloud stopped, and for a provider with no feed.
    pub cloud_removals_settle_in: Option<Duration>,
    /// When this run took each removal of the cloud from the changes
    /// feed, by local path. The longest wait of the deletion counts
    /// from here.
    pub cloud_removals_taken: &'a std::collections::HashMap<PathBuf, SystemTime>,
    /// The cloud size of each file that a queued download brings, where
    /// the changes feed or a scan said it.
    pub cloud_sizes: &'a crate::remote_sync::CloudSizes,
    /// How far the reads of the changes feed came.
    pub feed_reads: crate::remote_sync::FeedReads,
    /// When this profile last started to sync: its start, or the end of
    /// a time when its changes feed was not read (a pause, a hold,
    /// `Suspended`). The longest wait of a deletion that was in the
    /// queue before counts from here.
    pub syncing_since: SystemTime,
    /// The ignore rules of the scope. An intent that the executor
    /// queues by itself (the upload of a file that a removal kept)
    /// asks them first: an ignored name never syncs. `None` in a
    /// fixture with no rules.
    pub path_filter: Option<&'a crate::fs_events::SharedEventPathFilter>,
    /// Which paths are on the volume of the local root. An intent for
    /// a path on another volume (a disk mounted inside the root) does
    /// nothing. `None` in a fixture with no runtime around it.
    pub volumes: Option<&'a crate::volumes::VolumeBoundary>,
}

/// One row of [`StagedExecutor::active_stages`].
pub type ActiveStageDiagnostic = (
    i64,
    PathBuf,
    PendingIntentKind,
    ExecutionStage,
    u64,
    u32,
    String,
);

pub struct StagedExecutor {
    active: BTreeMap<i64, ActiveExecution>,
    /// The paths in work, each by its [`path_in_work_key`].
    active_paths: BTreeSet<String>,
    clock: Arc<dyn Clock>,
    /// Runs every blocking provider call (probes, begin/step/delete)
    /// off the tick thread. Inline (synchronous) by default for
    /// deterministic tests; the daemon bootstrap switches it to worker
    /// threads.
    jobs: crate::provider_jobs::ProviderJobPool,
    /// The renames whose move in the cloud is in flight, each as the
    /// path that the index rows are under and the path that they go
    /// to: one intent carries each, the others wait.
    respells_running: BTreeMap<PathBuf, PathBuf>,
    /// What the look for a folder that this device renamed found so
    /// far, so that the files of one folder do not ask one by one.
    folder_pairs: crate::remote_move::FolderPairs,
    /// The moves of folders that wait for the changes feed, each by the
    /// path on this device. Memory only: a daemon that starts again
    /// tries the move again, and gives the feed the same waits.
    folder_moves_waiting: BTreeMap<PathBuf, FolderMoveWait>,
    /// The reads of the cloud root's identity, shared by the workers.
    root_identity: Arc<crate::provider_jobs::RootIdentityReads>,
    /// The transfer that the provider owes after a write and that runs
    /// now (`Provider::take_owed_transfer`). One at a time.
    owed_transfer: Option<OwedTransfer>,
    /// Whether a new owed transfer may start: not while the profile
    /// leases no new work. One that runs goes on.
    owed_transfers_may_start: bool,
    /// The owed transfers that failed in a row, and the time before
    /// which no new one starts. A transfer that failed waits as an
    /// intent does, by the retry policy: the provider gives the same
    /// piece back at once.
    owed_transfer_failures: u32,
    owed_transfer_waits_until: Option<Instant>,
    /// The local files that lost a race of uploads and wait for the
    /// save of the tick that planned their conflict copy, while the
    /// runtime holds its tick ([`Self::hold_until_saved`]). `None`
    /// while nothing is held: the rename runs at once.
    held_conflict_renames: Option<Vec<ConflictRename>>,
    /// An owed transfer found the cloud full, and none ended since: the
    /// provider still owes it. A failure of another kind keeps it.
    owed_transfer_waits_for_cloud_room: bool,
    /// The names that a question about a file against a folder is open
    /// for, read at most once in a pass: no question opens inside one.
    questions_not_applied: Option<std::collections::HashSet<PathBuf>>,
}

/// The job id of the owed transfer. The ids of intents are row ids of
/// the queue, which are never below one.
const OWED_TRANSFER_JOB: i64 = -1;

/// How long the next owed transfer waits after `failures` in a row
/// that failed as `failure`.
fn owed_transfer_wait(failures: u32, failure: RetryFailureKind, now: SystemTime) -> Duration {
    crate::retry::RetryPolicy::default()
        .decide(OWED_TRANSFER_JOB, failures, failure, now)
        .delay
        .unwrap_or(Duration::from_millis(
            constants::engine::RETRY_BASE_DELAY_MILLIS,
        ))
}

/// Where the owed transfer is. It holds an upload permit, as an upload
/// does: its bytes go up and come down inside the slots and the
/// ceilings of the profile.
enum OwedTransfer {
    Running {
        permit: crate::workgate::WorkPermit,
    },
    /// Handed back at its checkpoint: a gate closed, or a bandwidth
    /// bucket ran dry.
    Held {
        permit: crate::workgate::WorkPermit,
        session: Box<dyn TransferSession>,
        resume_at: Option<Instant>,
    },
}

/// The move of a folder that only this device renamed, refused because
/// the cloud has no folder under the old name. Another device may have
/// given the folder another name that the changes feed has not said
/// yet: a rename that the feed reports takes the move there.
///
/// Also the move of a folder that the index knows by the ids of its
/// files, refused because the cloud folder does not hold one of them:
/// another device may have removed or renamed that file, and the feed
/// not said so yet.
struct FolderMoveWait {
    respelling: Respelling,
    /// When the move is tried again.
    until: SystemTime,
    /// The refusals so far.
    waits: u32,
    /// Set when the wait follows a look at the files of the folder that
    /// refused: how many reads of the feed had started then. The next
    /// look waits for a read that started after it, and leaves out each
    /// file whose removal from the cloud the feed reported. A second
    /// refusal is final.
    refused_look: Option<u64>,
}

/// What is in work at the two names of a folder whose move in the
/// cloud is about to be sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InTheWay {
    Nothing,
    /// A probe, a hash, a deletion, a download: it ends by itself, and
    /// the move is sent after it.
    WorkThatEnds,
    /// A file goes to the new name right now, so the cloud has a
    /// folder of that name when the move arrives.
    AnUploadToTheNewName,
}

/// Why `try_start` declined an intent. Path-busy is per-path: the
/// runtime keeps admitting the rest of its lease batch, while the
/// capacity variants are global and end the batch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartDecision {
    Started,
    /// Another execution is in flight for the same path (per-path
    /// serialization); only this intent must wait.
    PathBusy,
    /// The executor or planner permits are exhausted; no further intent
    /// can start this tick.
    AtCapacity,
}

impl std::fmt::Debug for StagedExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedExecutor")
            .field("active_count", &self.active.len())
            .finish()
    }
}

struct ActiveExecution {
    intent: DurableIntentRecord,
    stage: ActiveStage,
    stage_started_inst: Instant,
}

/// Post-planner route for work that still needs stages.
#[derive(Debug)]
struct TransferPlan {
    remote_path: RemotePath,
    op_id: String,
    local_path: PathBuf,
    /// Download staging file inside the local root (hidden from the
    /// ingest path filter by its `.vapor-tmp-` prefix).
    staging_path: Option<PathBuf>,
    /// Filled by the hash stage for uploads.
    content_hash: Option<String>,
    /// Write guard chosen by the planner (two-way conflict safety).
    precondition: RemotePrecondition,
    /// Two-way upload whose remote may have changed since the last
    /// sync: compare content hashes at the upload gate. Identical
    /// content converges silently; with `last_synced_hash` known, a
    /// local copy still equal to it means the change is remote-only
    /// (download instead), a remote copy still equal to it means the
    /// change is local-only (guarded overwrite); anything else is a
    /// conflict.
    verify_remote_before_upload: bool,
    /// The content hash the sync index recorded at the last transfer,
    /// when the path has one. After a guard of this upload failed, the
    /// hash that the upload was to replace: the one base that the
    /// second look of the upload gate compares both sides with. For a
    /// deletion, the row that its plan compared the cloud object with.
    last_synced_hash: Option<String>,
    /// The planner found no remote object where the index says one was
    /// synced. A local copy still equal to `last_synced_hash` then
    /// means the cloud deleted the file and this device has not
    /// touched it: the deletion applies here, nothing is re-uploaded.
    /// A changed local copy is a modification, which wins.
    remote_gone_since_sync: bool,
    /// The planner found the object still carrying this device's tag,
    /// size, and time, and had no hash to guard an overwrite with (the
    /// index recorded none). The object is what this device wrote: the
    /// upload gate reads its hash and guards the overwrite with that.
    remote_unchanged_since_sync: bool,
    /// (size, mtime) captured when the hash stage opened the file. Lets
    /// the post-upload index write detect a mid-transfer edit and decline
    /// to record a stale mtime.
    hashed_local_state: Option<(u64, Option<SystemTime>)>,
    /// For a download, the op-id tag on the remote object being fetched
    /// (the id of whichever device wrote it). Recorded as the sync
    /// index's `last_op_id` so a later upload of this path can correlate
    /// by op-id instead of falling back to a full-remote-read hash
    /// comparison. `None` for uploads (they record their own op-id).
    remote_op_id: Option<String>,
    /// For a download, the size of the remote object as the planner's
    /// probe saw it. It decides whether the download is a small one.
    remote_size: Option<u64>,
    /// For an upload, the cloud object at its path as the planner's
    /// probe saw it. An upload that sends no bytes records its time and
    /// its tag, so the quick check of the next look passes.
    seen_object: Option<SeenObject>,
    /// A `push-only` upload that puts the file of this device over what
    /// the cloud holds and this device did not last sync: an object
    /// that another writer changed or removed, or an object with other
    /// bytes that the index has no row for. The upload counts one
    /// mirror revert when it lands; one that sends nothing counts none.
    reverts_the_cloud: bool,
    /// A guard of this upload failed one time, and the upload gate
    /// looked at the cloud object again. A second guard that fails is
    /// a conflict.
    a_guard_failed: bool,
    /// For a two-way deletion in the cloud, the object as the planner's
    /// probe read it. The provider removes that object only: time
    /// passes between the probe and the request, and an object that
    /// another device wrote in that time stays. `None` for a mirror,
    /// which removes whatever the path holds.
    delete_only: Option<Box<vapor_providers::RemoteEntry>>,
    /// For a deletion in the cloud, when the planner's probe was sent.
    /// The rows under a path that left both sides go only when they
    /// were written before that.
    probed_at: Option<SystemTime>,
}

/// A cloud object as a probe of the planner saw it.
#[derive(Clone, Debug)]
struct SeenObject {
    modified_at: SystemTime,
    op_id: Option<String>,
    /// What the object holds, when the stat, a hash, or an index row
    /// that still describes it says so.
    content_hash: Option<String>,
}

/// A probe of the planner, ready to go: what it asks, what the plan
/// does with the answer, and when it was planned. An answer is never
/// taken for newer than `asked_at`.
struct ProbeToSend {
    request: Box<ProbeRequest>,
    pending: PendingPlan,
    asked_at: SystemTime,
}

enum ActiveStage {
    Planner {
        permit: crate::workgate::WorkPermit,
    },
    /// Remote probe job in flight; the planner permit is held so
    /// planner concurrency bounds in-flight probes exactly as it
    /// bounded inline stats.
    PlannerProbe {
        permit: crate::workgate::WorkPermit,
        pending: PendingPlan,
        /// The wall time at which the probe was sent. Its answer is
        /// no newer than this, and a removal compares it with what the
        /// index recorded since.
        asked_at: SystemTime,
    },
    /// A probe that reads content, planned on a place in the lane of
    /// small work, waits for a planner place
    /// ([`StagedExecutor::send_waiting_probes`]). It keeps its place in
    /// the lane, so the lane bounds how many probes wait.
    WaitingForProbePlace {
        lane: crate::workgate::WorkPermit,
        probe: ProbeToSend,
    },
    WaitingForHash {
        plan: TransferPlan,
    },
    /// The local file is being hashed on a provider-job worker (hash
    /// permit held).
    HashRunning {
        permit: crate::workgate::WorkPermit,
        plan: TransferPlan,
    },
    /// Hashing handed back at a step boundary because the throttle
    /// stopped it; dispatched again when hashing is allowed.
    HashHeld {
        permit: crate::workgate::WorkPermit,
        plan: TransferPlan,
        hasher: StreamingFileHash,
    },
    WaitingForUpload {
        plan: TransferPlan,
    },
    /// Upload-gate content-hash verification job in flight (upload
    /// permit held).
    UploadPreflight {
        permit: crate::workgate::WorkPermit,
        plan: TransferPlan,
    },
    /// Upload session or remote delete running on a provider-job
    /// worker (upload permit held).
    UploadRunning {
        permit: crate::workgate::WorkPermit,
        plan: TransferPlan,
    },
    /// A server-side move standing in for the upload of a file that
    /// vanished at `source` and reappeared at the plan's path with the
    /// same content (upload permit held). Falls back to the upload when
    /// the source is gone or the destination is taken. No other work
    /// starts at the old place of the object until the move lands.
    MoveRunning {
        permit: crate::workgate::WorkPermit,
        plan: TransferPlan,
        source: crate::state_db::SyncIndexEntry,
        /// The cloud path that the move takes the object from.
        from: RemotePath,
        /// The path on this device whose mirror is `from`. A name
        /// alias makes it another path than the source's.
        from_here: Option<PathBuf>,
    },
    /// Upload session handed back at its checkpoint (throttle gate
    /// closed or bandwidth dry); re-dispatched when the gate reopens,
    /// and not before `resume_at` when the bandwidth bucket set one.
    UploadHeld {
        permit: crate::workgate::WorkPermit,
        plan: TransferPlan,
        session: Box<dyn TransferSession>,
        resume_at: Option<Instant>,
    },
    /// The move in the cloud of an entry whose name changed only in
    /// spelling on this device (planner permit held). The intent that
    /// found it is planned again when the move is back.
    RespellRunning {
        permit: crate::workgate::WorkPermit,
        respelling: Respelling,
        to: RemotePath,
        op_id: String,
        /// Whether the worker looked at the files of the folder by
        /// their ids before the move.
        looked_at_its_files: bool,
    },
    /// A worker copies a discarded item to the trash on another
    /// volume. `mirror_delete` says whether the removal counts as one
    /// of a strict mirror, and `cloud_folder_waits` that the cloud
    /// holds a folder under the name, to be compared once the item is
    /// gone.
    DiscardRunning {
        mirror_delete: bool,
        cloud_folder_waits: bool,
    },
    WaitingForDownload {
        plan: TransferPlan,
    },
    DownloadRunning {
        permit: crate::workgate::WorkPermit,
        plan: TransferPlan,
    },
    DownloadHeld {
        permit: crate::workgate::WorkPermit,
        plan: TransferPlan,
        held: HeldDownload,
    },
}

/// What a download waits with, and for what.
enum HeldDownload {
    /// A transfer that the throttle or the bandwidth stopped between
    /// steps: it goes on when downloads are allowed and its wait ends.
    Transfer {
        session: Box<dyn TransferSession>,
        resume_at: Option<Instant>,
    },
    /// A finished transfer whose payload is staged. Only the content of
    /// the local file that it displaces can say how it lands, and the
    /// throttle allows no hashing: it lands once a worker may read that
    /// file.
    Landing {
        outcome: vapor_providers::TransferOutcome,
        check: Box<crate::local_hash::DisplacedFileCheck>,
    },
}

/// Planner continuation state carried across a remote probe: which
/// decision tree resumes when the probe result arrives.
enum PendingPlan {
    /// Two-way upload guard: waiting on the remote stat (+ conditional
    /// hash) to pick the write precondition.
    Upload {
        plan: TransferPlan,
        index: Option<crate::state_db::SyncIndexEntry>,
    },
    /// `push-only` upload: waiting on the remote stat (+ conditional
    /// hash) to learn what the cloud object holds.
    MirrorUpload {
        plan: TransferPlan,
        index: Option<crate::state_db::SyncIndexEntry>,
    },
    /// Two-way delete guard: waiting on the remote stat to decide
    /// delete vs preserve-and-download.
    Delete {
        plan: TransferPlan,
        index: Option<crate::state_db::SyncIndexEntry>,
        /// The intents queued under the path when the probe was asked
        /// for. A listing of a folder taken while they run can still
        /// show what they removed since, with no index row.
        queued_below: usize,
    },
    /// Download planning: best-effort stat for the remote writer's
    /// op-id.
    Download { plan: TransferPlan },
    /// A download whose remote object looks like a synced local file
    /// that moved: waiting on the remote hash to confirm before the
    /// local file is renamed instead of the object downloaded.
    DownloadMoveCheck {
        plan: TransferPlan,
        candidate: crate::state_db::MoveCandidate,
    },
    /// A download whose remote object has the size of the content last
    /// synced at this path, while the local file is here: waiting on
    /// the remote hash, because an object that still holds that content
    /// was touched and not changed, and there is nothing to download.
    DownloadUnchangedCheck {
        plan: TransferPlan,
        index: crate::state_db::SyncIndexEntry,
    },
    /// A download whose remote object carries a tag of an upload of
    /// this device that no index row holds: waiting on the remote hash,
    /// because an object that holds what that upload sent is older than
    /// the local file, which then goes up instead.
    DownloadOwnWriteCheck {
        plan: TransferPlan,
        index: Option<crate::state_db::SyncIndexEntry>,
    },
    /// Two-way remote-delete apply: stat decides whether the deletion
    /// is stale (remote recreated) before the local guard runs.
    ApplyRemoteDelete,
    /// One-way remote-delete apply: the mirror removes the local file
    /// once the cloud root is known to be the adopted one.
    MirrorRemoteDelete,
    /// A download under the file here `file`: waiting on the stat of
    /// its cloud file, which the question about the two shows.
    UnderAFile { file: PathBuf },
}

/// Outcome of the planner stage.
enum PlanOutcome {
    /// Nothing to do (file vanished, directory event, already
    /// converged). Completes the intent successfully.
    Noop(&'static str),
    /// Upload route (Upload / Rename intents): hash first.
    Upload(TransferPlan),
    /// Remote delete route (Delete intents): straight to the upload
    /// slot for the provider call.
    RemoteDelete(TransferPlan),
    /// Download route (Download intents).
    Download(TransferPlan),
    /// A deletion on this device found nothing at the path in the
    /// cloud: the path left both sides. Completes the intent, and the
    /// index forgets the path with what was under it.
    LeftBothSides(TransferPlan),
    /// ApplyRemoteDelete completed inline (local deletes are cheap).
    AppliedLocally,
    /// A cloud-side rename applied as a local rename: the synced file
    /// at `source` became the plan's local path, no bytes moved.
    MovedLocally,
    /// The path has a name the remote path model refuses. Nothing can
    /// be done with the intent: it completes, and the user is asked
    /// about the name one time.
    Unsyncable(crate::unsyncable::UnsyncableName),
    /// A file here has the name of a cloud folder that holds files that
    /// the index cannot vouch for (one or more; the first is the reason
    /// that the question gives). Nothing is removed: the intent
    /// completes, and the user is asked about the file and the folder
    /// one time.
    FileAgainstFolder(crate::type_mismatch::Met),
    /// Not now: the intent goes back to the queue for `delay` without
    /// counting as an attempt (a deletion waiting for the create it may
    /// be the other half of).
    Defer {
        delay: Duration,
        reason: &'static str,
    },
    /// Not now, for a reason that ends by itself in a known time (the
    /// cloud may still be removing): the intent goes back to the queue
    /// for `delay`, and neither a try nor a wait is counted.
    Hold {
        delay: Duration,
        reason: &'static str,
    },
    /// The local removal that a cloud deletion asked for needs a copy:
    /// the volume of the item has no trash folder, so the item goes to
    /// the trash of the runtime directory on another volume. A copy
    /// reads the file, so a worker makes it. `cloud_folder_waits` says
    /// that the cloud holds a folder under the name: its files come
    /// down when the name is free here.
    DiscardOnWorker { cloud_folder_waits: bool },
    /// A cloud deletion is about to remove a local file, and the cloud
    /// root is not known to be the folder the profile adopted. The
    /// intent goes back to the queue, and the runtime checks the root
    /// at once.
    CloudRootSuspect,
    /// The intent is about to move or remove something in the local
    /// root, and the folder there is not known to be the one the
    /// profile adopted. The intent goes back to the queue, and the
    /// runtime checks the root at once.
    LocalRootSuspect,
    /// A keep-both conflict was detected and resolved during planning:
    /// the local loser moved to its conflict-copy path, the follow-up
    /// intents are durably enqueued, and the original intent completes.
    ConflictResolved,
    /// Planning needs remote information; dispatch the probe and resume
    /// with the matching [`PendingPlan`] when it completes.
    Probe {
        /// Boxed: a request carries the index rows of the local files
        /// its worker reads, and this is the largest outcome by far.
        request: Box<crate::provider_jobs::ProbeRequest>,
        pending: PendingPlan,
    },
    Fail {
        failure: RetryFailureKind,
        message: String,
    },
}

impl StagedExecutor {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock))
    }

    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            active: BTreeMap::new(),
            active_paths: BTreeSet::new(),
            clock,
            jobs: crate::provider_jobs::ProviderJobPool::inline(),
            respells_running: BTreeMap::new(),
            folder_pairs: crate::remote_move::FolderPairs::default(),
            folder_moves_waiting: BTreeMap::new(),
            root_identity: Arc::default(),
            owed_transfer: None,
            owed_transfers_may_start: true,
            owed_transfer_failures: 0,
            owed_transfer_waits_until: None,
            held_conflict_renames: None,
            owed_transfer_waits_for_cloud_room: false,
            questions_not_applied: None,
        }
    }

    /// Switches provider I/O onto worker threads (production mode).
    /// `waker` is notified on every job completion so the tick loop
    /// harvests promptly. Must be called before any intent starts.
    pub fn enable_worker_threads(&mut self, waker: Option<Arc<crate::runtime::TickWaker>>) {
        debug_assert!(self.active.is_empty());
        // Twice the Idle tier so upload + download can both run at
        // full width, bounded so a many-core machine cannot spawn an
        // unreasonable thread count (threads are lazy + parked anyway).
        let worker_cap = (2
            * crate::throttle::idle_concurrency()
            * (1 + constants::engine::SMALL_TRANSFERS_PER_SLOT))
            .clamp(
                constants::engine::PROVIDER_JOB_WORKERS_MIN,
                constants::engine::PROVIDER_JOB_WORKERS_MAX,
            );
        self.jobs = crate::provider_jobs::ProviderJobPool::threaded(worker_cap, waker);
    }

    /// Holds two kinds of work until [`Self::release_after_save`]: the
    /// uploads dispatched from now on stay away from the worker
    /// threads, and a local file that lost a race of uploads keeps its
    /// name. The runtime holds them until the writes of its tick are
    /// saved: the record of each upload, and the removal of the index
    /// row of each file that goes to a conflict name. Work for a path
    /// that a held rename moves from or to waits.
    pub fn hold_until_saved(&mut self) {
        self.jobs.hold_uploads();
        self.held_conflict_renames.get_or_insert_with(Vec::new);
    }

    /// Runs what [`Self::hold_until_saved`] held, once the writes of
    /// the tick are saved. The local root is checked again before a
    /// held rename: the rest of the tick ran since its plan, and in a
    /// root that is another folder now the file is no file of the
    /// profile. It stays, and the download that waits for its name
    /// keeps both versions once the root is back.
    pub fn release_after_save(
        &mut self,
        state_db: &DurableStateDb,
        local_root: Option<&Path>,
        local_echoes: &mut SelfWriteCache,
        tags: &OpIdTagStore,
    ) {
        let renames = self.held_conflict_renames.take().unwrap_or_default();
        let root_in_doubt = !renames.is_empty()
            && local_root
                .is_some_and(|root| !crate::root_identity::local_root_is_adopted(state_db, root));
        for rename in renames {
            if root_in_doubt {
                crate::logging::info(
                    "The local root is not the folder of the profile; a file that lost a race of uploads keeps its name",
                    &[("path", rename.from.display().to_string())],
                );
                continue;
            }
            rename_to_the_conflict_name(&rename, local_echoes, tags);
        }
        self.jobs.release_uploads();
    }

    /// Drops what [`Self::hold_until_saved`] held: the writes of the
    /// tick are lost, so nothing that they planned may happen.
    pub fn discard_held(&mut self) {
        self.held_conflict_renames = None;
        self.jobs.discard_held_uploads();
    }

    /// For the stop of the runtime: no compared deletion starts from
    /// now on.
    pub fn stop_compared_deletions(&self) {
        self.jobs.stop_compared_deletions();
    }

    /// For the stop of the runtime: how many compared deletions still
    /// run after a wait until `deadline` at most.
    pub fn wait_for_compared_deletions(&self, deadline: std::time::Instant) -> usize {
        self.jobs.wait_for_compared_deletions(deadline)
    }

    /// The compared deletions and the jobs of the workers, for a wait
    /// that outlasts this executor.
    pub(crate) fn work_in_flight(&self) -> crate::provider_jobs::WorkInFlight {
        self.jobs.work_in_flight()
    }

    /// Whether a held conflict rename moves a file from or to the path
    /// with this [`path_in_work_key`].
    fn a_held_rename_names(&self, path_key: &str) -> bool {
        self.held_conflict_renames.iter().flatten().any(|rename| {
            path_in_work_key(&rename.from) == path_key || path_in_work_key(&rename.to) == path_key
        })
    }

    /// Lets a new transfer that the provider owes start, or holds it,
    /// as the profile leases new work or does not.
    pub(crate) fn let_owed_transfers_start(&mut self, may: bool) {
        self.owed_transfers_may_start = may;
    }

    pub fn snapshot(&self) -> StagedExecutorSnapshot {
        let mut snapshot = StagedExecutorSnapshot::default();
        for execution in self.active.values() {
            snapshot.active_total += 1;
            match execution.stage_name() {
                ExecutionStage::Planner => snapshot.planner_running += 1,
                ExecutionStage::WaitingForHash => snapshot.waiting_for_hash += 1,
                ExecutionStage::Hash => snapshot.hash_running += 1,
                ExecutionStage::WaitingForUpload => snapshot.waiting_for_upload += 1,
                ExecutionStage::Upload => snapshot.upload_running += 1,
                ExecutionStage::WaitingForDownload => snapshot.waiting_for_download += 1,
                ExecutionStage::Download => snapshot.download_running += 1,
            }
        }
        snapshot.owed_transfer = self.owed_transfer.is_some();
        snapshot
    }

    /// Intent ids of every execution currently held in-process. The
    /// runtime renews their leases before the stale-lease sweep so a long
    /// transfer (or a Suspended stall past the lease timeout) is not
    /// reclaimed out from under a live execution.
    pub fn active_intent_ids(&self) -> Vec<i64> {
        self.active.keys().copied().collect()
    }

    /// Diagnostic view of every active execution: (intent id, path,
    /// kind, stage, elapsed-in-stage, attempt count, last error).
    /// Consumed by the IPC diagnostics surface.
    pub fn active_stages(&self) -> Vec<ActiveStageDiagnostic> {
        let now_inst = self.clock.now();
        self.active
            .values()
            .map(|execution| {
                (
                    execution.intent.id,
                    execution.intent.path.clone(),
                    execution.intent.kind,
                    execution.stage_name(),
                    now_inst
                        .saturating_duration_since(execution.stage_started_inst)
                        .as_millis() as u64,
                    execution.intent.tries(),
                    execution.intent.last_error.clone().unwrap_or_default(),
                )
            })
            .collect()
    }

    pub fn try_start(
        &mut self,
        app: &mut DaemonApp,
        intent: DurableIntentRecord,
        _now: SystemTime,
    ) -> StartDecision {
        if self.active.len() >= max_in_flight_items(app.workgate_snapshot(), small_lanes_open(app))
        {
            return StartDecision::AtCapacity;
        }
        // Per-path serialization: two intents on the same path must not
        // run concurrently (a local upload racing its own remote apply
        // would corrupt the loop-prevention bookkeeping). The blocked
        // intent requeues and runs after the active one finishes.
        let path_key = path_in_work_key(&intent.path);
        if self.active_paths.contains(&path_key)
            || self.a_move_takes_from(&intent.path, None)
            || self.a_held_rename_names(&path_key)
        {
            return StartDecision::PathBusy;
        }

        let Some(permit) = acquire_planning_place(app, !self.a_probe_waits()) else {
            return StartDecision::AtCapacity;
        };

        self.active_paths.insert(path_key);
        let stage_started_inst = self.clock.now();
        self.active.insert(
            intent.id,
            ActiveExecution {
                intent,
                stage: ActiveStage::Planner { permit },
                stage_started_inst,
            },
        );
        StartDecision::Started
    }

    pub fn advance(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        now: SystemTime,
    ) -> Result<StagedExecutorReport, StateDbError> {
        let mut report = StagedExecutorReport::default();
        let intent_ids: Vec<i64> = self.active.keys().copied().collect();
        self.advance_intents(app, state_db, env, now, &intent_ids, &mut report)?;
        Ok(report)
    }

    /// Advances the given executions (ids that are no longer active are
    /// skipped) and harvests provider-job outcomes before and after, so
    /// chained transitions land in the same call. The runtime also calls
    /// this after queue admission so a freshly-leased intent starts
    /// planning within its lease tick instead of waiting a full tick.
    pub(crate) fn advance_intents(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        now: SystemTime,
        intent_ids: &[i64],
        report: &mut StagedExecutorReport,
    ) -> Result<(), StateDbError> {
        // Push the current throttle gates to the workers so in-flight
        // transfer loops observe Suspended/allow flips between steps.
        let caps = app.workgate_snapshot().caps;
        self.jobs
            .update_gates(caps.allow_uploads, caps.allow_downloads, caps.allow_hashing);
        self.folder_pairs.forget_what_a_tick_read();
        self.questions_not_applied = None;

        self.harvest_jobs(app, state_db, env, now, report)?;

        let now_inst = self.clock.now();
        for intent_id in intent_ids {
            let Some(execution) = self.active.remove(intent_id) else {
                continue;
            };
            let path_key = path_in_work_key(&execution.intent.path);
            let next = self.advance_one(app, state_db, env, execution, now, now_inst, report)?;
            match next {
                Some(execution) => {
                    self.active.insert(*intent_id, execution);
                }
                None => {
                    self.active_paths.remove(&path_key);
                }
            }
        }
        self.advance_owed_transfer(app, env);

        self.harvest_jobs(app, state_db, env, now, report)?;
        Ok(())
    }

    /// Starts the transfer that the provider owes when none runs, or
    /// sends a held one on when its gates and its bucket allow it. The
    /// session comes first and the permit second: taking a permit
    /// refreshes the caps, and nothing is owed on most ticks.
    fn advance_owed_transfer(&mut self, app: &mut DaemonApp, env: &ExecutionEnv<'_>) {
        let caps = app.workgate_snapshot().caps;
        let open = caps.allow_uploads && caps.allow_downloads;
        let (permit, session) = match self.owed_transfer.take() {
            Some(OwedTransfer::Held {
                permit,
                session,
                resume_at,
            }) => {
                if !open || resume_at.is_some_and(|at| self.clock.now() < at) {
                    self.owed_transfer = Some(OwedTransfer::Held {
                        permit,
                        session,
                        resume_at,
                    });
                    return;
                }
                (permit, session)
            }
            Some(running) => {
                self.owed_transfer = Some(running);
                return;
            }
            None => {
                let waits = self
                    .owed_transfer_waits_until
                    .is_some_and(|until| self.clock.now() < until);
                if !open || !self.owed_transfers_may_start || waits {
                    return;
                }
                let Some(session) = app.provider_arc().take_owed_transfer() else {
                    // Nothing is owed any more, so nothing waits for room.
                    self.owed_transfer_waits_for_cloud_room = false;
                    return;
                };
                // With no slot free, the dropped session goes back to
                // the provider, and a later tick takes it again.
                let Ok(permit) = app.try_acquire_work(WorkClass::Upload) else {
                    return;
                };
                (permit, session)
            }
        };
        self.jobs.dispatch(
            OWED_TRANSFER_JOB,
            job_context(app, env, &self.clock, &self.root_identity),
            ProviderJobKind::OwedTransfer(session),
        );
        self.owed_transfer = Some(OwedTransfer::Running { permit });
    }

    /// Applies what the job of the owed transfer answered. The session
    /// keeps the books of its work with the provider: the executor
    /// gives back the permit, and holds a session that waits. A failure
    /// reports what an upload reports, and the next owed transfer
    /// waits. True when the transfer ended.
    fn apply_owed_transfer_outcome(
        &mut self,
        app: &mut DaemonApp,
        outcome: ProviderJobOutcome,
        now: SystemTime,
        report: &mut StagedExecutorReport,
    ) -> bool {
        let Some(OwedTransfer::Running { permit }) = self.owed_transfer.take() else {
            abort_outcome_session(outcome);
            return false;
        };
        let ended = matches!(outcome, ProviderJobOutcome::TransferCompleted { .. });
        match outcome {
            ProviderJobOutcome::TransferHeld {
                session,
                resume_after,
            } => {
                self.owed_transfer = Some(OwedTransfer::Held {
                    permit,
                    session,
                    resume_at: resume_after.map(|wait| self.clock.now() + wait),
                });
                return false;
            }
            ProviderJobOutcome::TransferFailed { error, .. } => {
                match error.kind {
                    vapor_shared::ProviderErrorKind::Authentication => {
                        report
                            .authentication_required
                            .get_or_insert_with(|| error.message.clone());
                    }
                    vapor_shared::ProviderErrorKind::StorageFull => {
                        report
                            .cloud_storage_full
                            .get_or_insert_with(|| error.message.clone());
                    }
                    vapor_shared::ProviderErrorKind::CloudRootUnavailable => {
                        report.cloud_root_unavailable += 1;
                    }
                    _ => {}
                }
                let wait = self.owed_transfer_failed(&error.kind, now);
                crate::logging::debug(
                    "A transfer that the provider owes after a write failed; the provider tries it again",
                    &[
                        ("error", error.message),
                        ("wait_ms", wait.as_millis().to_string()),
                    ],
                );
            }
            ProviderJobOutcome::Panicked(message) => {
                self.owed_transfer_failed(&vapor_shared::ProviderErrorKind::Transient, now);
                crate::logging::error(
                    "A transfer that the provider owes after a write panicked",
                    &[("panic", message)],
                );
            }
            _ => {}
        }
        if ended {
            self.owed_transfer_failures = 0;
            self.owed_transfer_waits_until = None;
            self.owed_transfer_waits_for_cloud_room = false;
        }
        app.release_work(permit);
        ended
    }

    /// Whether a transfer that the provider owes waits for room in the
    /// cloud: it has no queue row that says so.
    pub fn owed_transfer_waits_for_cloud_room(&self) -> bool {
        self.owed_transfer_waits_for_cloud_room
    }

    /// Ends the wait of an owed transfer that waits for room in the
    /// cloud, so the next tick tries it: the user asked for a sync.
    /// Returns whether one waited.
    pub fn try_owed_transfer_for_room_now(&mut self) -> bool {
        if self.owed_transfer_waits_for_cloud_room {
            self.owed_transfer_waits_until = None;
        }
        self.owed_transfer_waits_for_cloud_room
    }

    /// Counts a failed owed transfer and returns how long the next one
    /// waits: a full cloud as long as an upload waits for room, any
    /// other failure by the retry policy.
    fn owed_transfer_failed(
        &mut self,
        kind: &vapor_shared::ProviderErrorKind,
        now: SystemTime,
    ) -> Duration {
        self.owed_transfer_failures = self.owed_transfer_failures.saturating_add(1);
        if matches!(kind, vapor_shared::ProviderErrorKind::StorageFull) {
            self.owed_transfer_waits_for_cloud_room = true;
        }
        let wait = match kind {
            vapor_shared::ProviderErrorKind::StorageFull => {
                Duration::from_secs(constants::engine::CLOUD_FULL_RETRY_SECONDS)
            }
            vapor_shared::ProviderErrorKind::RateLimited { retry_after } => owed_transfer_wait(
                self.owed_transfer_failures,
                RetryFailureKind::RateLimited {
                    retry_after: *retry_after,
                },
                now,
            ),
            _ => owed_transfer_wait(
                self.owed_transfer_failures,
                RetryFailureKind::Transient,
                now,
            ),
        };
        self.owed_transfer_waits_until = Some(self.clock.now() + wait);
        wait
    }

    /// Drains completed provider jobs and applies their outcomes.
    /// Applying an outcome can dispatch a follow-up job; with the
    /// inline (test) pool that follow-up completes immediately, so the
    /// drain loops until no outcome is ready.
    fn harvest_jobs(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        now: SystemTime,
        report: &mut StagedExecutorReport,
    ) -> Result<(), StateDbError> {
        loop {
            let completed = self.jobs.harvest();
            if completed.is_empty() {
                return Ok(());
            }
            let now_inst = self.clock.now();
            for job in completed {
                if a_job_that_sent_requests_ended(&job.outcome) {
                    app.note_a_job_that_sent_requests();
                }
                if job.intent_id == OWED_TRANSFER_JOB {
                    // The next one the provider owes starts in the same
                    // harvest, so a run of them does not go at the
                    // cadence of an idle tick.
                    if self.apply_owed_transfer_outcome(app, job.outcome, now, report) {
                        self.advance_owed_transfer(app, env);
                    }
                    continue;
                }
                let Some(execution) = self.active.remove(&job.intent_id) else {
                    // The execution was dropped while its job ran; the
                    // durable row is requeued or re-leased elsewhere.
                    abort_outcome_session(job.outcome);
                    continue;
                };
                let path_key = path_in_work_key(&execution.intent.path);
                let next = self.apply_job_outcome(
                    app,
                    state_db,
                    env,
                    execution,
                    job.outcome,
                    now,
                    now_inst,
                    report,
                )?;
                match next {
                    Some(execution) => {
                        self.active.insert(execution.intent.id, execution);
                    }
                    None => {
                        self.active_paths.remove(&path_key);
                    }
                }
            }
        }
    }

    /// Advances one execution. Stages waiting on an in-flight provider
    /// job pass through unchanged; held sessions re-dispatch when their
    /// gate reopens; local stages perform at most one budgeted unit of
    /// work, chaining through zero-cost transitions (permit acquisition,
    /// job dispatch) in the same call.
    /// Returns `None` when the execution finished (completed, retried,
    /// or failed terminally: the durable queue owns it again).
    #[allow(clippy::too_many_arguments)]
    fn advance_one(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        execution: ActiveExecution,
        now: SystemTime,
        now_inst: Instant,
        report: &mut StagedExecutorReport,
    ) -> Result<Option<ActiveExecution>, StateDbError> {
        let ActiveExecution {
            intent,
            stage,
            stage_started_inst,
        } = execution;
        match stage {
            ActiveStage::Planner { permit } => {
                // A path on a disk that is mounted inside the root takes
                // part in no step of the planner: no rename by spelling
                // in the cloud, and no wait for one. `plan_intent` ends
                // the intent with no action.
                let path_here = PathOnThisDevice::read(env, &intent.path);
                let outside = path_here.outside;
                if !outside {
                    // The deletion of a folder that has a new name next
                    // to its old one owes the cloud a move. It is found
                    // here, so this intent makes the move below.
                    self.pair_deleted_folder_with_its_new_name(app, state_db, env, &intent, now)?;
                }
                if !outside
                    && let Some((respelling, from, to)) =
                        respelling_to_carry(app, state_db, env, &intent, &path_here)
                {
                    if self.respells_running.contains_key(&respelling.old) {
                        // Another intent carries this rename right now.
                        app.release_work(permit);
                        state_db.requeue_leased(
                            intent.id,
                            now + RESPELL_WAIT,
                            Some("waiting for the rename of its folder to reach the cloud"),
                        )?;
                        report.retried += 1;
                        return Ok(None);
                    }
                    if let Some(until) = self.folder_move_waits_until(&respelling, now) {
                        app.release_work(permit);
                        state_db.requeue_leased(
                            intent.id,
                            until,
                            Some(FOLDER_MOVE_WAITS_FOR_THE_FEED),
                        )?;
                        report.retried += 1;
                        return Ok(None);
                    }
                    // The index rows follow the entry when its move is
                    // back. Work that is under way at one of the two
                    // names was planned on the rows as they are, and
                    // records its outcome by its own path. A deletion
                    // that lands around the move would leave its row
                    // behind under the new name, as evidence for a
                    // deletion that nobody made. An upload would leave
                    // its row and its echo under the old name, and
                    // what the cloud then says of the file under the
                    // new name would read as the write of another
                    // device. So that work ends first, for a change of
                    // capitals as for any other name.
                    let in_the_way = self.in_the_way_of(&respelling);
                    if in_the_way != InTheWay::Nothing {
                        app.release_work(permit);
                        if in_the_way == InTheWay::AnUploadToTheNewName
                            && respelling.only_this_device_renamed()
                        {
                            self.give_up_folder_move(
                                state_db,
                                &respelling,
                                "a file is on its way to the new name in the cloud",
                                false,
                                now,
                            )?;
                        }
                        crate::logging::debug(
                            "The move of a renamed entry to the cloud waits for the work under its name",
                            &[
                                ("from", respelling.old.display().to_string()),
                                ("to", respelling.new.display().to_string()),
                            ],
                        );
                        state_db.requeue_leased(
                            intent.id,
                            now + RESPELL_WAIT,
                            Some("waiting for the work under its folder to end"),
                        )?;
                        report.retried += 1;
                        return Ok(None);
                    }
                    if respelling.only_this_device_renamed()
                        && !folder_is_still_the_renamed_one(state_db, &respelling)?
                    {
                        // Something came back under the old name since
                        // the two folders were paired (a download that
                        // was on its way), or the new folder changed.
                        // The rows of the old name would follow the
                        // folder and describe files that are not under
                        // the new name.
                        app.release_work(permit);
                        self.give_up_folder_move(
                            state_db,
                            &respelling,
                            "the folder under the new name is no longer what the index describes",
                            false,
                            now,
                        )?;
                        state_db.requeue_leased(intent.id, now, None)?;
                        report.retried += 1;
                        return Ok(None);
                    }
                    // The second look needs what the feed said after the
                    // refusal: a read that started after it, and answered.
                    // A read that fails costs one more settle window, up
                    // to the waits that a move has.
                    if let Some((waits, reads_started)) = self.refused_look(&respelling)
                        && env.feed_reads.answered <= reads_started
                        && waits < constants::engine::MOVE_SETTLE_MAX_DEFERRALS
                    {
                        app.release_work(permit);
                        let until =
                            now + Duration::from_secs(constants::engine::MOVE_SETTLE_DELAY_SECONDS);
                        self.wait_for_the_feed(
                            state_db,
                            respelling,
                            until,
                            waits + 1,
                            Some(reads_started),
                        );
                        state_db.defer_leased(intent.id, until, FOLDER_MOVE_WAITS_FOR_THE_FEED)?;
                        report.retried += 1;
                        report.remote_change_expected = true;
                        return Ok(None);
                    }
                    let after_the_feed = self.waited_after_a_look_at_its_files(&respelling);
                    let Some(source) =
                        what_the_index_holds_for(state_db, env, &respelling, after_the_feed)?
                    else {
                        // Too many of the files that the look reads left
                        // the cloud folder: as a second refusal of the
                        // cloud, this one is final.
                        app.release_work(permit);
                        self.folder_moves_waiting.remove(&respelling.new);
                        let refusal = ProviderError::precondition_failed(
                            "too few of the files of the folder are left under the old name to tell the folder",
                        );
                        if respelling.only_this_device_renamed() {
                            self.give_up_folder_move(
                                state_db,
                                &respelling,
                                &refusal.message,
                                false,
                                now,
                            )?;
                        } else {
                            abandon_respelling(state_db, &respelling, &refusal, now)?;
                        }
                        state_db.requeue_leased(intent.id, now, None)?;
                        report.retried += 1;
                        return Ok(None);
                    };
                    let looked_at_its_files = matches!(source, MoveSource::Files(_));
                    self.respells_running
                        .insert(respelling.old.clone(), respelling.new.clone());
                    let op_id = allocate_op_id(env, &intent, now);
                    self.jobs.dispatch(
                        intent.id,
                        job_context(app, env, &self.clock, &self.root_identity),
                        ProviderJobKind::Move {
                            from,
                            to: to.clone(),
                            op_id: op_id.clone(),
                            cloud_root_if_missing: env.cloud_root.map(str::to_string),
                            source,
                        },
                    );
                    return Ok(Some(ActiveExecution {
                        intent,
                        stage: ActiveStage::RespellRunning {
                            permit,
                            respelling,
                            to,
                            op_id,
                            looked_at_its_files,
                        },
                        stage_started_inst: now_inst,
                    }));
                }
                if !outside
                    && self.respells_running.iter().any(|(old, new)| {
                        is_at_under_or_above(&intent.path, old)
                            || is_at_under_or_above(&intent.path, new)
                    })
                {
                    // The index rows at this path are about to follow
                    // their folder to another name, or the path holds
                    // one of the two names. A plan made now would be a
                    // plan on rows, and on a cloud, that are different
                    // when its outcome is recorded.
                    app.release_work(permit);
                    state_db.requeue_leased(
                        intent.id,
                        now + RESPELL_WAIT,
                        Some("waiting for the move of its folder in the cloud"),
                    )?;
                    report.retried += 1;
                    return Ok(None);
                }
                if !outside && cloud_place_is_about_to_move(state_db, env, app, &intent) {
                    app.release_work(permit);
                    state_db.defer_leased(
                        intent.id,
                        now + RESPELL_WAIT,
                        "waiting for the move of its folder in the cloud",
                    )?;
                    report.retried += 1;
                    return Ok(None);
                }
                let outcome = plan_intent(env, state_db, &intent, &path_here, now);
                if let PlanOutcome::Probe { request, pending } = outcome {
                    let probe = ProbeToSend {
                        request,
                        pending,
                        asked_at: now,
                    };
                    let stage = self.send_probe(app, env, intent.id, permit, probe);
                    return Ok(Some(ActiveExecution {
                        intent,
                        stage,
                        stage_started_inst: now_inst,
                    }));
                }
                app.release_work(permit);
                self.apply_plan_outcome(app, state_db, env, intent, outcome, now, now_inst, report)
            }

            // Waiting on an in-flight provider job: nothing to do until
            // the harvest applies its outcome. A probe that waits for a
            // planner place gets it after the admission of the tick.
            stage @ (ActiveStage::PlannerProbe { .. }
            | ActiveStage::WaitingForProbePlace { .. }
            | ActiveStage::HashRunning { .. }
            | ActiveStage::UploadPreflight { .. }
            | ActiveStage::UploadRunning { .. }
            | ActiveStage::MoveRunning { .. }
            | ActiveStage::RespellRunning { .. }
            | ActiveStage::DiscardRunning { .. }
            | ActiveStage::DownloadRunning { .. }) => Ok(Some(ActiveExecution {
                intent,
                stage,
                stage_started_inst,
            })),

            ActiveStage::WaitingForHash { plan } => self.step_waiting_for_hash(
                app,
                state_db,
                env,
                intent,
                plan,
                stage_started_inst,
                now,
                now_inst,
                report,
            ),

            ActiveStage::HashHeld {
                permit,
                plan,
                hasher,
            } => Ok(Some(self.dispatch_hash(
                app,
                env,
                intent,
                permit,
                plan,
                hasher,
                stage_started_inst,
            ))),

            ActiveStage::WaitingForUpload { plan } => self.step_waiting_for_upload(
                app,
                state_db,
                env,
                intent,
                plan,
                stage_started_inst,
                now,
                now_inst,
                report,
            ),

            ActiveStage::WaitingForDownload { plan } => self.step_waiting_for_download(
                app,
                state_db,
                env,
                intent,
                plan,
                stage_started_inst,
                now_inst,
            ),

            ActiveStage::UploadHeld {
                permit,
                plan,
                session,
                resume_at,
            } => {
                if !app.workgate_snapshot().caps.allow_uploads
                    || resume_at.is_some_and(|at| now_inst < at)
                {
                    return Ok(Some(ActiveExecution {
                        intent,
                        stage: ActiveStage::UploadHeld {
                            permit,
                            plan,
                            session,
                            resume_at,
                        },
                        stage_started_inst,
                    }));
                }
                self.jobs.dispatch(
                    intent.id,
                    job_context(app, env, &self.clock, &self.root_identity),
                    ProviderJobKind::ResumeTransfer {
                        session,
                        direction: TransferDirection::Upload,
                        displaced: None,
                    },
                );
                Ok(Some(ActiveExecution {
                    intent,
                    stage: ActiveStage::UploadRunning { permit, plan },
                    stage_started_inst,
                }))
            }

            ActiveStage::DownloadHeld {
                permit,
                plan,
                held: HeldDownload::Landing { outcome, check },
            } => {
                if !app.workgate_snapshot().caps.allow_hashing {
                    return Ok(Some(ActiveExecution {
                        intent,
                        stage: ActiveStage::DownloadHeld {
                            permit,
                            plan,
                            held: HeldDownload::Landing { outcome, check },
                        },
                        stage_started_inst,
                    }));
                }
                self.jobs.dispatch(
                    intent.id,
                    job_context(app, env, &self.clock, &self.root_identity),
                    ProviderJobKind::DisplacedRead {
                        outcome,
                        check: *check,
                    },
                );
                Ok(Some(ActiveExecution {
                    intent,
                    stage: ActiveStage::DownloadRunning { permit, plan },
                    stage_started_inst,
                }))
            }

            ActiveStage::DownloadHeld {
                permit,
                plan,
                held: HeldDownload::Transfer { session, resume_at },
            } => {
                if !app.workgate_snapshot().caps.allow_downloads
                    || resume_at.is_some_and(|at| now_inst < at)
                {
                    return Ok(Some(ActiveExecution {
                        intent,
                        stage: ActiveStage::DownloadHeld {
                            permit,
                            plan,
                            held: HeldDownload::Transfer { session, resume_at },
                        },
                        stage_started_inst,
                    }));
                }
                self.jobs.dispatch(
                    intent.id,
                    job_context(app, env, &self.clock, &self.root_identity),
                    ProviderJobKind::ResumeTransfer {
                        session,
                        direction: TransferDirection::Download,
                        displaced: displaced_file_check(env, state_db, &plan),
                    },
                );
                Ok(Some(ActiveExecution {
                    intent,
                    stage: ActiveStage::DownloadRunning { permit, plan },
                    stage_started_inst,
                }))
            }
        }
    }

    /// Routes a planner outcome (from the local planner or a probe
    /// continuation) into the pipeline, chaining straight into the next
    /// stage's admission so zero-cost transitions do not cost a tick.
    #[allow(clippy::too_many_arguments)]
    fn apply_plan_outcome(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        intent: DurableIntentRecord,
        outcome: PlanOutcome,
        now: SystemTime,
        now_inst: Instant,
        report: &mut StagedExecutorReport,
    ) -> Result<Option<ActiveExecution>, StateDbError> {
        match outcome {
            PlanOutcome::Noop(reason) => {
                crate::logging::debug(
                    "Intent completed as a no-op during planning",
                    &[
                        ("intent_id", intent.id.to_string()),
                        ("reason", reason.to_string()),
                    ],
                );
                self.complete(state_db, &intent, report)?;
                Ok(None)
            }
            PlanOutcome::LeftBothSides(plan) => {
                // The id of a folder goes with the rows under it: while
                // they stay, it pairs the cloud's rename of the folder.
                forget_deleted_entry(state_db, &plan.local_path, false);
                forget_rows_under_a_path_that_left_both_sides(state_db, env, &plan);
                self.complete(state_db, &intent, report)?;
                Ok(None)
            }
            PlanOutcome::AppliedLocally => {
                self.complete(state_db, &intent, report)?;
                Ok(None)
            }
            PlanOutcome::MovedLocally => {
                report.moves += 1;
                self.complete(state_db, &intent, report)?;
                Ok(None)
            }
            PlanOutcome::Unsyncable(name) => {
                report.unsyncable_names.push(name);
                self.complete(state_db, &intent, report)?;
                Ok(None)
            }
            PlanOutcome::FileAgainstFolder(met) => {
                report.files_against_folders.push(met);
                self.complete(state_db, &intent, report)?;
                Ok(None)
            }
            PlanOutcome::Defer { delay, reason } => {
                note_wait_for_a_disk(&intent, reason);
                let delay = stretched_wait(delay, intent.wait_count);
                crate::logging::debug(
                    "Intent deferred during planning",
                    &[
                        ("path", intent.path.display().to_string()),
                        ("reason", reason.to_string()),
                        ("delay_ms", delay.as_millis().to_string()),
                    ],
                );
                state_db.defer_leased(intent.id, now + delay, reason)?;
                report.retried += 1;
                Ok(None)
            }
            PlanOutcome::Hold { delay, reason } => {
                state_db.requeue_leased(intent.id, now + delay, Some(reason))?;
                report.retried += 1;
                Ok(None)
            }
            PlanOutcome::DiscardOnWorker { cloud_folder_waits } => {
                if self.discard_copy_must_wait(app, state_db, &intent, now, report)? {
                    return Ok(None);
                }
                self.dispatch_discard(
                    app,
                    state_db,
                    env,
                    intent,
                    false,
                    cloud_folder_waits,
                    now_inst,
                )
            }
            PlanOutcome::CloudRootSuspect => {
                self.hold_for_cloud_root(state_db, &intent, now, report)?;
                Ok(None)
            }
            PlanOutcome::LocalRootSuspect => {
                self.hold_for_local_root(state_db, &intent, now, report)?;
                Ok(None)
            }
            PlanOutcome::ConflictResolved => {
                report.conflict_paths.push(intent.path.clone());
                self.complete(state_db, &intent, report)?;
                Ok(None)
            }
            PlanOutcome::Upload(plan) => self.step_waiting_for_hash(
                app, state_db, env, intent, plan, now_inst, now, now_inst, report,
            ),
            PlanOutcome::RemoteDelete(plan) => {
                // The last moment before the cloud copy goes. The file
                // is gone from this device, and that is the user's
                // deletion only while the root is still the folder this
                // profile adopted. In a root that was swapped, every
                // file is "gone".
                if local_root_is_in_doubt(env, state_db) {
                    self.hold_for_local_root(state_db, &intent, now, report)?;
                    return Ok(None);
                }
                self.step_waiting_for_upload(
                    app, state_db, env, intent, plan, now_inst, now, now_inst, report,
                )
            }
            PlanOutcome::Download(plan) => {
                self.step_waiting_for_download(app, state_db, env, intent, plan, now_inst, now_inst)
            }
            PlanOutcome::Probe { .. } => {
                // Continuations carry every remote fact the planner asked
                // for; asking again would loop.
                self.fail_internal(
                    app,
                    state_db,
                    &intent,
                    "probe continuation requested another probe",
                    now,
                    report,
                )
            }
            PlanOutcome::Fail { failure, message } => {
                self.resolve_failure(app, state_db, &intent, failure, &message, now, report)?;
                Ok(None)
            }
        }
    }

    /// Applies a harvested provider-job outcome to its execution.
    #[allow(clippy::too_many_arguments)]
    fn apply_job_outcome(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        execution: ActiveExecution,
        outcome: ProviderJobOutcome,
        now: SystemTime,
        now_inst: Instant,
        report: &mut StagedExecutorReport,
    ) -> Result<Option<ActiveExecution>, StateDbError> {
        let ActiveExecution {
            intent,
            stage,
            stage_started_inst,
        } = execution;
        match stage {
            ActiveStage::HashRunning { permit, plan } => self.apply_hash_outcome(
                app,
                state_db,
                env,
                intent,
                permit,
                plan,
                outcome,
                stage_started_inst,
                now,
                now_inst,
                report,
            ),
            ActiveStage::PlannerProbe {
                permit,
                pending,
                asked_at,
            } => {
                let ProviderJobOutcome::Probe(probe) = outcome else {
                    app.release_work(permit);
                    return self.fail_unexpected_outcome(
                        app, state_db, &intent, outcome, "probing", now, report,
                    );
                };
                // Probe results carry raw provider errors whose kind the
                // continuations collapse into a retry classification:
                // surface root-unavailability before it is lost.
                if probe_saw_cloud_root_unavailable(&probe) {
                    report.cloud_root_unavailable += 1;
                }
                let plan_outcome = match pending {
                    // A disk was mounted at the path while the probe
                    // ran: nothing is written to it or recorded for it.
                    _ if is_on_another_volume(env, &intent.path) => {
                        PlanOutcome::Noop(ON_ANOTHER_VOLUME)
                    }
                    PendingPlan::Upload { plan, index } => {
                        continue_plan_upload(state_db, plan, index, &probe, now)
                    }
                    PendingPlan::MirrorUpload { plan, index } => {
                        continue_plan_mirror_upload(state_db, plan, index, &probe, now)
                    }
                    // The question about the name opened again while the
                    // look ran: the answer plans no more, and a folder
                    // does not expand.
                    PendingPlan::Delete { .. } if !self.answer_holds(state_db, &intent)? => {
                        PlanOutcome::Noop(AN_ANSWER_THAT_NO_LONGER_HOLDS)
                    }
                    PendingPlan::Delete { queued_below, .. }
                        if queued_below > 0 && probe_found_a_folder(&probe) =>
                    {
                        folder_delete_wait(queued_below)
                    }
                    PendingPlan::Delete {
                        mut plan, index, ..
                    } => {
                        plan.probed_at = Some(asked_at);
                        continue_plan_delete(state_db, env, &intent, plan, index, &probe, now)
                    }
                    PendingPlan::Download { plan } => {
                        continue_plan_download(env, state_db, plan, &probe, intent.approved, now)
                    }
                    PendingPlan::DownloadMoveCheck { plan, candidate } => {
                        continue_download_move_check(env, state_db, plan, candidate, &probe, now)
                    }
                    PendingPlan::DownloadUnchangedCheck { plan, index } => {
                        continue_download_unchanged_check(state_db, plan, index, &probe, now)
                    }
                    PendingPlan::DownloadOwnWriteCheck { plan, index } => {
                        continue_download_own_write_check(state_db, plan, index, &probe, now)
                    }
                    PendingPlan::ApplyRemoteDelete => {
                        continue_apply_remote_delete(env, state_db, &intent, &probe, asked_at, now)
                    }
                    PendingPlan::MirrorRemoteDelete => {
                        continue_mirror_remote_delete(env, state_db, &intent, &probe, asked_at, now)
                    }
                    PendingPlan::UnderAFile { file } => {
                        continue_plan_under_a_file(state_db, file, &intent.path, &probe, now)
                    }
                };
                // One continuation may ask for one more fact: a download
                // hashes the remote object after the stat found a local
                // file it may be the moved copy of, the content it may
                // still hold, or an upload of this device it may hold.
                // The permit stays held across it; the check stage
                // itself never asks again.
                if let PlanOutcome::Probe {
                    request,
                    pending:
                        pending @ (PendingPlan::DownloadMoveCheck { .. }
                        | PendingPlan::DownloadUnchangedCheck { .. }
                        | PendingPlan::DownloadOwnWriteCheck { .. }),
                } = plan_outcome
                {
                    let probe = ProbeToSend {
                        request,
                        pending,
                        asked_at,
                    };
                    let stage = self.send_probe(app, env, intent.id, permit, probe);
                    return Ok(Some(ActiveExecution {
                        intent,
                        stage,
                        stage_started_inst: now_inst,
                    }));
                }
                app.release_work(permit);
                self.apply_plan_outcome(
                    app,
                    state_db,
                    env,
                    intent,
                    plan_outcome,
                    now,
                    now_inst,
                    report,
                )
            }

            ActiveStage::UploadPreflight { permit, plan } => match outcome {
                ProviderJobOutcome::Probe(probe) => {
                    if let Some(Ok(Some(entry))) = &probe.stat
                        && entry.kind == vapor_providers::RemoteEntryKind::Directory
                    {
                        // A folder took the place of the object since
                        // the plan, or while the upload was on its way.
                        // A folder has no hash to judge, and the
                        // planner has the rule for a file against a
                        // folder.
                        app.release_work(permit);
                        let outcome = compare_folder_of_a_type_clash(
                            state_db,
                            &plan.local_path,
                            now,
                            "the cloud holds a folder under this name; its folder is compared",
                        );
                        return self.apply_plan_outcome(
                            app, state_db, env, intent, outcome, now, now_inst, report,
                        );
                    }
                    let cloud_op_id = probe
                        .stat
                        .as_ref()
                        .and_then(|stat| stat.as_ref().ok())
                        .and_then(|entry| entry.as_ref())
                        .and_then(|entry| entry.op_id.as_deref());
                    // Whatever the local file holds now: the object
                    // may be an upload of this device that no index
                    // row records.
                    if let Some(Ok(remote_hash)) = &probe.content_hash {
                        note_own_write_the_index_does_not_know(
                            app,
                            state_db,
                            env,
                            &plan,
                            remote_hash,
                            cloud_op_id,
                        );
                        note_creates_the_index_does_not_know(app, state_db, &plan);
                    }
                    let unrecorded_upload_of_this_install = match &probe.content_hash {
                        Some(Ok(remote_hash)) => {
                            state_db.synced_row(&plan.local_path).is_ok_and(|index| {
                                holds_an_unrecorded_upload_of_this_install(
                                    state_db,
                                    &plan.local_path,
                                    index.as_ref(),
                                    cloud_op_id,
                                    remote_hash,
                                )
                            })
                        }
                        _ => false,
                    };
                    match probe.content_hash {
                        Some(Ok(remote_hash))
                            if Some(&remote_hash) == plan.content_hash.as_ref() =>
                        {
                            // Identical content converges silently.
                            app.release_work(permit);
                            let remote_entry = probe
                                .stat
                                .as_ref()
                                .and_then(|stat| stat.as_ref().ok())
                                .and_then(|entry| entry.as_ref());
                            // Nothing was written, so the row takes the
                            // tag that the object carries.
                            let op_id = op_id_of_an_object_left_as_it_is(
                                state_db,
                                &plan,
                                remote_entry.map(|entry| entry.op_id.as_deref()),
                            );
                            // The row takes the size of the bytes that
                            // were hashed, which the object holds too. The
                            // local file can be another size by now (a
                            // save since the hash), and the stat can be
                            // older than the hash or carry no size.
                            record_upload_index(
                                state_db,
                                &plan,
                                &remote_hash,
                                plan.hashed_local_state
                                    .map_or_else(|| local_size(&plan.local_path), |(size, _)| size),
                                remote_entry.map(|entry| entry.modified_at),
                                &op_id,
                                now,
                            );
                            self.complete(state_db, &intent, report)?;
                            Ok(None)
                        }
                        Some(Ok(remote_hash)) if unrecorded_upload_of_this_install => {
                            // The cloud holds what an upload of this
                            // device sent, and the daemon stopped
                            // before it recorded the outcome. That
                            // upload read the local file, so what the
                            // file holds now was saved later, also
                            // when it is the content of the last sync:
                            // it goes over the object, guarded. Only
                            // another writer makes a conflict.
                            crate::logging::info(
                                "The cloud holds an earlier upload of this device that the index did not record; the newer local save goes over it",
                                &[("path", intent.path.display().to_string())],
                            );
                            let mut plan = plan;
                            plan.precondition = RemotePrecondition::HashEquals(remote_hash);
                            self.dispatch_upload(
                                app, state_db, env, intent, permit, plan, now, now_inst, report,
                            )
                        }
                        Some(Ok(remote_hash)) if plan.remote_unchanged_since_sync => {
                            // The object is what this device last wrote (its
                            // tag, size, and time say so), and the index had
                            // no hash to guard with. The hash the object has
                            // now is that guard.
                            let mut plan = plan;
                            plan.precondition = RemotePrecondition::HashEquals(remote_hash);
                            self.dispatch_upload(
                                app, state_db, env, intent, permit, plan, now, now_inst, report,
                            )
                        }
                        Some(Ok(remote_hash))
                            if plan.last_synced_hash.is_some()
                                && plan.content_hash == plan.last_synced_hash =>
                        {
                            // The local copy is exactly what was last synced,
                            // so the change is remote-only: fetch it. Never
                            // a conflict copy of an unchanged file.
                            app.release_work(permit);
                            crate::logging::info(
                                "Remote changed while the local copy stayed at the last sync; downloading instead of uploading",
                                &[
                                    ("path", intent.path.display().to_string()),
                                    ("remote_hash", remote_hash),
                                ],
                            );
                            state_db.enqueue_intent(
                                &intent.path,
                                PendingIntentKind::Download,
                                now,
                            )?;
                            self.complete(state_db, &intent, report)?;
                            Ok(None)
                        }
                        Some(Ok(remote_hash))
                            if plan.last_synced_hash.is_some()
                                && Some(&remote_hash) == plan.last_synced_hash.as_ref() =>
                        {
                            // The remote is exactly what was last synced, so
                            // the change is local-only: a guarded overwrite.
                            // After a guard that failed, the remote is what
                            // that upload was to replace: the guard holds
                            // again, and the upload goes one more time.
                            let mut plan = plan;
                            plan.precondition = RemotePrecondition::HashEquals(remote_hash);
                            self.dispatch_upload(
                                app, state_db, env, intent, permit, plan, now, now_inst, report,
                            )
                        }
                        Some(Ok(_)) => {
                            // Both copies moved away from the last sync (or
                            // there was none): a genuine conflict.
                            app.release_work(permit);
                            self.finish_as_conflict(app, state_db, env, &intent, now, report)?;
                            Ok(None)
                        }
                        Some(Err(error))
                            if error.kind == vapor_shared::ProviderErrorKind::NotFound =>
                        {
                            // Remote vanished since planning: proceed as a
                            // fresh create, guarded as such so a concurrent
                            // re-creation is caught rather than overwritten.
                            let mut plan = plan;
                            plan.precondition = RemotePrecondition::Absent;
                            self.dispatch_upload(
                                app, state_db, env, intent, permit, plan, now, now_inst, report,
                            )
                        }
                        Some(Err(error)) => {
                            app.release_work(permit);
                            self.resolve_provider_failure(
                                app, state_db, &intent, error, now, report,
                            )?;
                            Ok(None)
                        }
                        None => {
                            app.release_work(permit);
                            self.fail_internal(
                                app,
                                state_db,
                                &intent,
                                "upload preflight probe returned no content hash",
                                now,
                                report,
                            )
                        }
                    }
                }
                other => {
                    app.release_work(permit);
                    self.fail_unexpected_outcome(
                        app,
                        state_db,
                        &intent,
                        other,
                        "preflight",
                        now,
                        report,
                    )
                }
            },

            ActiveStage::MoveRunning {
                permit,
                plan,
                source,
                from,
                ..
            } => match outcome {
                ProviderJobOutcome::Move(Ok(())) => {
                    app.release_work(permit);
                    env.remote_echoes.record_delete(from.as_str(), now);
                    env.remote_echoes.record_write(
                        plan.remote_path.as_str(),
                        Some(plan.op_id.clone()),
                        Some(source.content_hash.clone()),
                        Some(source.size_bytes),
                        source.remote_modified_at,
                        now,
                    );
                    // The object is the same one: its remote mtime and
                    // content carry over. The local mtime is the new
                    // file's own, while the file is as it was when its
                    // hash paired it with the object.
                    write_sync_index_entry(
                        state_db,
                        &plan,
                        &source.content_hash,
                        source.size_bytes,
                        local_time_of_the_hashed_file(&plan),
                        source.remote_modified_at,
                        &plan.op_id,
                        now,
                    );
                    forget_deleted_path(state_db, &source.path);
                    // The move took the object from the old name: the
                    // deletion of that name that waits in the queue
                    // has nothing left to remove, and would only ask.
                    crate::type_mismatch::withdraw_deletions_after_a_move(
                        state_db,
                        &source.path,
                        false,
                    )?;
                    // The object is the same one, so its id is too.
                    record_remote_id(state_db, &plan.local_path, source.remote_id.as_deref());
                    crate::logging::info(
                        "Moved the cloud object instead of re-uploading a renamed file",
                        &[
                            ("from", source.path.display().to_string()),
                            ("to", plan.local_path.display().to_string()),
                            ("bytes", source.size_bytes.to_string()),
                        ],
                    );
                    report.moves += 1;
                    self.complete(state_db, &intent, report)?;
                    Ok(None)
                }
                ProviderJobOutcome::Move(Err(error))
                    if error.kind == vapor_shared::ProviderErrorKind::NotFound
                        && source.remote_id.is_some()
                        && intent.tries() < constants::engine::MOVE_SETTLE_MAX_DEFERRALS =>
                {
                    // The cloud has no object under the old name, and
                    // the provider knows its objects by id: the object
                    // may have another name there that the changes
                    // feed has not said yet. An upload now would put
                    // this device's name in the cloud as a second
                    // object. The feed is read at once, and what it
                    // says pairs the two names.
                    app.release_work(permit);
                    state_db.defer_leased(
                        intent.id,
                        now + Duration::from_secs(constants::engine::MOVE_SETTLE_DELAY_SECONDS),
                        "the cloud object of the old name is not where the index holds it; waiting for the changes feed",
                    )?;
                    report.retried += 1;
                    report.remote_change_expected = true;
                    Ok(None)
                }
                ProviderJobOutcome::Move(Err(error))
                    if matches!(
                        error.kind,
                        vapor_shared::ProviderErrorKind::NotFound
                            | vapor_shared::ProviderErrorKind::PreconditionFailed
                            | vapor_shared::ProviderErrorKind::Permanent
                    ) =>
                {
                    // The source is already gone, the destination is
                    // taken, or the backend cannot move: the plain
                    // upload is always correct.
                    crate::logging::debug(
                        "Server-side move not possible; uploading instead",
                        &[
                            ("path", plan.local_path.display().to_string()),
                            ("error", error.message),
                        ],
                    );
                    self.dispatch_upload(
                        app, state_db, env, intent, permit, plan, now, now_inst, report,
                    )
                }
                ProviderJobOutcome::Move(Err(error)) => {
                    app.release_work(permit);
                    self.resolve_provider_failure(app, state_db, &intent, error, now, report)?;
                    Ok(None)
                }
                other => {
                    app.release_work(permit);
                    self.fail_unexpected_outcome(app, state_db, &intent, other, "move", now, report)
                }
            },

            ActiveStage::RespellRunning {
                permit,
                respelling,
                to,
                op_id,
                looked_at_its_files,
            } => {
                app.release_work(permit);
                self.respells_running.remove(&respelling.old);
                let waits = self
                    .folder_moves_waiting
                    .get(&respelling.new)
                    .filter(|wait| wait.respelling == respelling)
                    .map_or(0, |wait| wait.waits);
                let the_feed_was_read_for_its_files =
                    self.waited_after_a_look_at_its_files(&respelling);
                let (result, op_id) = match outcome {
                    ProviderJobOutcome::Move(result) => (result, op_id),
                    ProviderJobOutcome::MoveMadeEarlier { op_id: tagged } => {
                        // A daemon that stopped before it stored the
                        // answer, or another device, made this move.
                        // The id of the folder says that it is the
                        // folder of the index: the rows follow it, and
                        // no file under it is compared again.
                        crate::logging::info(
                            "The cloud holds the folder under its new name already: the move was made before",
                            &[
                                ("from", respelling.old.display().to_string()),
                                ("to", respelling.new.display().to_string()),
                            ],
                        );
                        (Ok(()), tagged.unwrap_or(op_id))
                    }
                    ProviderJobOutcome::MoveSourceMissing {
                        error,
                        cloud_root_identity,
                    } => {
                        // "No object under the old name" is the word of
                        // whatever folder is at the cloud root now. A
                        // root that is away or swapped holds none of the
                        // files: the index rows stay, and the rename
                        // waits for the root. Dropped rows would leave
                        // the next walk with two spellings and nothing
                        // that says which side changed, and it would
                        // take the cloud's, which undoes the rename.
                        if !cloud_root_is_adopted(state_db, Some(&cloud_root_identity)) {
                            crate::logging::info(
                                "Held a rename by spelling: the cloud root is not confirmed as the folder this profile adopted",
                                &[("path", intent.path.display().to_string())],
                            );
                            state_db.defer_leased(
                                intent.id,
                                now + wait_for_a_root(&intent),
                                "the cloud root is not confirmed as the folder this profile adopted",
                            )?;
                            report.retried += 1;
                            report.cloud_root_suspect = true;
                            return Ok(None);
                        }
                        (Err(error), op_id)
                    }
                    other => {
                        return self.fail_unexpected_outcome(
                            app, state_db, &intent, other, "renaming", now, report,
                        );
                    }
                };
                // A rename in the cloud, read while the request was out,
                // can have taken the move to another cloud place, or
                // ended it. A refusal is then the answer to a move that
                // is no longer owed, and says nothing of the one that is.
                let refused_a_move_no_longer_owed = matches!(
                    &result,
                    Err(error) if matches!(
                        error.kind,
                        vapor_shared::ProviderErrorKind::NotFound
                            | vapor_shared::ProviderErrorKind::PreconditionFailed
                            | vapor_shared::ProviderErrorKind::Permanent
                    )
                ) && !move_is_still_owed(state_db, &respelling);
                match result {
                    Ok(()) => {
                        self.folder_moves_waiting.remove(&respelling.new);
                        let comparison_replaces_uploads =
                            finish_respelling(env, state_db, &respelling, &to, &op_id, now)?;
                        report.moves += 1;
                        let made_for_the_move = respelling.owed_from.is_some()
                            && intent.kind == PendingIntentKind::Rename
                            && intent.path == respelling.new;
                        // The upload that carried the move is one of
                        // the uploads that the comparison of the
                        // folder stands for. Planned again, it would
                        // cost one more look at its cloud object.
                        let replaced_by_the_comparison = comparison_replaces_uploads
                            && matches!(
                                intent.kind,
                                PendingIntentKind::Upload | PendingIntentKind::Rename
                            )
                            && !intent.approved
                            && intent.remote_path.is_none();
                        // And a deletion under the old name has
                        // nothing left to delete: the cloud holds the
                        // folder under the new one.
                        let nothing_left_to_delete = comparison_replaces_uploads
                            && intent.kind == PendingIntentKind::Delete
                            && intent.path.starts_with(&respelling.old);
                        if made_for_the_move || replaced_by_the_comparison || nothing_left_to_delete
                        {
                            // This intent was queued to make the move,
                            // and the move is made.
                            self.complete(state_db, &intent, report)?;
                            return Ok(None);
                        }
                    }
                    Err(error) if refused_a_move_no_longer_owed => {
                        crate::logging::info(
                            "The cloud refused a move that is no longer owed as it was sent; the move is planned again",
                            &[
                                ("from", respelling.old.display().to_string()),
                                ("to", respelling.new.display().to_string()),
                                ("error", error.message),
                            ],
                        );
                    }
                    Err(error)
                        if error.kind == vapor_shared::ProviderErrorKind::NotFound
                            && respelling.cloud_object_is_at_the_old_name()
                            && app.provider().capabilities().supports_remote_changes_feed
                            && waits < constants::engine::MOVE_SETTLE_MAX_DEFERRALS =>
                    {
                        // The cloud has no folder under the old name. The
                        // folder may have another name there that the
                        // changes feed has not said yet, and the files of
                        // this device would then make a second folder.
                        // The feed is read at once, and the rename that
                        // it reports takes the move to the new place.
                        let until =
                            now + Duration::from_secs(constants::engine::MOVE_SETTLE_DELAY_SECONDS);
                        self.wait_for_the_feed(state_db, respelling, until, waits + 1, None);
                        state_db.defer_leased(intent.id, until, FOLDER_MOVE_WAITS_FOR_THE_FEED)?;
                        report.retried += 1;
                        report.remote_change_expected = true;
                        return Ok(None);
                    }
                    Err(error)
                        if error.kind == vapor_shared::ProviderErrorKind::PreconditionFailed
                            && looked_at_its_files
                            && !the_feed_was_read_for_its_files
                            && app.provider().capabilities().supports_remote_changes_feed =>
                    {
                        // The cloud folder under the old name does not
                        // hold a file of the index by its id. Another
                        // device may have removed or renamed that file,
                        // and the feed not said so yet. The feed is read
                        // at once, and the files that it reports as
                        // removed are left out of one more look.
                        let until =
                            now + Duration::from_secs(constants::engine::MOVE_SETTLE_DELAY_SECONDS);
                        let refused_look = Some(env.feed_reads.started);
                        self.wait_for_the_feed(
                            state_db,
                            respelling,
                            until,
                            waits + 1,
                            refused_look,
                        );
                        state_db.defer_leased(intent.id, until, FOLDER_MOVE_WAITS_FOR_THE_FEED)?;
                        report.retried += 1;
                        report.remote_change_expected = true;
                        return Ok(None);
                    }
                    Err(error)
                        if matches!(
                            error.kind,
                            vapor_shared::ProviderErrorKind::NotFound
                                | vapor_shared::ProviderErrorKind::PreconditionFailed
                                | vapor_shared::ProviderErrorKind::Permanent
                        ) && respelling.only_this_device_renamed() =>
                    {
                        // The cloud has no folder under the old name
                        // any more, or has the new name already. The
                        // index rows stay where they are: they are what
                        // pairs each file with its cloud object, and
                        // what pairs the folder when the cloud gave it
                        // another name too.
                        self.folder_moves_waiting.remove(&respelling.new);
                        self.give_up_folder_move(
                            state_db,
                            &respelling,
                            &error.message,
                            error.kind == vapor_shared::ProviderErrorKind::NotFound,
                            now,
                        )?;
                    }
                    Err(error)
                        if matches!(
                            error.kind,
                            vapor_shared::ProviderErrorKind::NotFound
                                | vapor_shared::ProviderErrorKind::PreconditionFailed
                                | vapor_shared::ProviderErrorKind::Permanent
                        ) =>
                    {
                        self.folder_moves_waiting.remove(&respelling.new);
                        abandon_respelling(state_db, &respelling, &error, now)?;
                    }
                    Err(error) => {
                        self.resolve_provider_failure(app, state_db, &intent, error, now, report)?;
                        return Ok(None);
                    }
                }
                // The rows are where the planner looks for them now.
                state_db.requeue_leased(intent.id, now, None)?;
                report.retried += 1;
                Ok(None)
            }

            ActiveStage::DiscardRunning {
                mirror_delete,
                cloud_folder_waits,
            } => match outcome {
                ProviderJobOutcome::LocalWork(Ok(())) => {
                    // What an inline discard does after the move.
                    let _ = env.tags.remove(&intent.path);
                    env.local_echoes.record_delete(path_key(&intent.path), now);
                    forget_deleted_path(state_db, &intent.path);
                    ask_about_emptied_folder(env, state_db, &intent.path, now);
                    if cloud_folder_waits {
                        state_db.enqueue_intents_coalesced(
                            &[(
                                intent.path.clone(),
                                PendingIntentKind::ReconcileSubtree,
                                now,
                            )],
                            crate::safeguards::IntentSource::Fresh,
                        )?;
                    }
                    if mirror_delete {
                        report.mirror_deletes += 1;
                    }
                    self.complete(state_db, &intent, report)?;
                    Ok(None)
                }
                ProviderJobOutcome::LocalWork(Err(LocalWorkError::OnAnotherVolume)) => {
                    // A disk mounted at the item or in it since the
                    // planner looked: the removal waits for it, as the
                    // planner makes it wait.
                    note_wait_for_a_disk(&intent, WAITS_FOR_A_DISK);
                    let delay = stretched_wait(
                        Duration::from_secs(constants::engine::FOLDER_DELETE_WAIT_SECONDS),
                        intent.wait_count,
                    );
                    state_db.defer_leased(intent.id, now + delay, WAITS_FOR_A_DISK)?;
                    report.retried += 1;
                    Ok(None)
                }
                ProviderJobOutcome::LocalWork(Err(LocalWorkError::NotTheAdoptedRoot)) => {
                    self.hold_for_local_root(state_db, &intent, now, report)?;
                    Ok(None)
                }
                // What stays at the path is planned again from its
                // state then: in `two-way` a file that changed wins over
                // the deletion, and a mirror moves it to an entry of its
                // own.
                ProviderJobOutcome::LocalWork(Err(LocalWorkError::ChangedWhileCopied(message))) => {
                    wait_for_the_file_to_stay(state_db, &intent, &message, now)?;
                    report.retried += 1;
                    Ok(None)
                }
                ProviderJobOutcome::LocalWork(Err(LocalWorkError::MovedInPart)) => {
                    state_db.requeue_leased(intent.id, now, None)?;
                    report.retried += 1;
                    Ok(None)
                }
                ProviderJobOutcome::LocalWork(Err(LocalWorkError::Failed(message))) => {
                    self.resolve_failure(
                        app,
                        state_db,
                        &intent,
                        RetryFailureKind::Transient,
                        &message,
                        now,
                        report,
                    )?;
                    Ok(None)
                }
                other => self.fail_unexpected_outcome(
                    app,
                    state_db,
                    &intent,
                    other,
                    "discarding",
                    now,
                    report,
                ),
            },

            ActiveStage::UploadRunning { permit, plan } => match outcome {
                ProviderJobOutcome::RemoteDelete(result) => {
                    app.release_work(permit);
                    match result {
                        Ok(vapor_providers::DeleteOutcome::NotAsSeen) => {
                            // The object changed after the probe of
                            // this deletion read it, and the provider
                            // removed nothing. The index row stays, and
                            // the deletion is planned again on a new
                            // look: an object that another device wrote
                            // is then kept by the rule for a changed
                            // survivor.
                            let reason = "the cloud object changed while its deletion waited";
                            let delay = stretched_wait(
                                Duration::from_secs(constants::engine::FOLDER_DELETE_WAIT_SECONDS),
                                intent.wait_count,
                            );
                            crate::logging::info(
                                "Held a cloud deletion: the object is not the one that was compared",
                                &[
                                    ("path", plan.local_path.display().to_string()),
                                    ("remote_path", plan.remote_path.as_str().to_string()),
                                ],
                            );
                            state_db.defer_leased(intent.id, now + delay, reason)?;
                            report.retried += 1;
                            Ok(None)
                        }
                        Ok(vapor_providers::DeleteOutcome::KeptFor(objects)) => {
                            // The folder holds files that no listing
                            // shows, and no deletion compared them:
                            // they stay in the cloud, and so does the
                            // folder. It comes back here, empty, so
                            // both sides hold it, and the user says
                            // what becomes of the files. A file that
                            // took its name here stays. The index
                            // keeps its rows.
                            if local_root_is_in_doubt(env, state_db) {
                                self.hold_for_local_root(state_db, &intent, now, report)?;
                                return Ok(None);
                            }
                            if let Err(error) =
                                make_kept_folder_again(env.local_root, &plan.local_path)
                            {
                                crate::logging::warning(
                                    "Could not make a folder again that the cloud kept",
                                    &[
                                        ("path", plan.local_path.display().to_string()),
                                        ("error", error),
                                    ],
                                );
                            }
                            crate::logging::info(
                                "Kept a cloud folder: it holds files that do not sync",
                                &[
                                    ("path", plan.local_path.display().to_string()),
                                    ("remote_path", plan.remote_path.as_str().to_string()),
                                    ("files", objects.len().to_string()),
                                ],
                            );
                            // The question is written before the intent
                            // completes: a stop between the two leaves
                            // the question.
                            let asked = crate::cloud_only_files::ask(
                                state_db,
                                &plan.local_path,
                                &plan.remote_path,
                                &objects,
                                now,
                            )?;
                            report.kept_cloud_folders.push(asked);
                            self.complete(state_db, &intent, report)?;
                            Ok(None)
                        }
                        Ok(vapor_providers::DeleteOutcome::Removed) => {
                            env.remote_echoes
                                .record_delete(plan.remote_path.as_str(), now);
                            forget_deleted_path(state_db, &plan.local_path);
                            forget_rows_under_a_path_that_left_both_sides(state_db, env, &plan);
                            reconcile_local_directory_left_behind(state_db, &plan.local_path, now);
                            let cause = cloud_delete_cause(&intent, env.sync_mode);
                            crate::logging::info(
                                "Removed from the cloud",
                                &[
                                    ("path", plan.local_path.display().to_string()),
                                    ("remote_path", plan.remote_path.as_str().to_string()),
                                    ("cause", cause.to_string()),
                                ],
                            );
                            report.cloud_deletes.push((plan.local_path.clone(), cause));
                            self.complete(state_db, &intent, report)?;
                            Ok(None)
                        }
                        Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                            // Deleting something already gone is convergence.
                            env.remote_echoes
                                .record_delete(plan.remote_path.as_str(), now);
                            forget_deleted_path(state_db, &plan.local_path);
                            forget_rows_under_a_path_that_left_both_sides(state_db, env, &plan);
                            reconcile_local_directory_left_behind(state_db, &plan.local_path, now);
                            self.complete(state_db, &intent, report)?;
                            Ok(None)
                        }
                        Err(error) => {
                            self.resolve_provider_failure(
                                app, state_db, &intent, error, now, report,
                            )?;
                            Ok(None)
                        }
                    }
                }
                ProviderJobOutcome::TransferCompleted { outcome, .. } => {
                    app.release_work(permit);
                    env.remote_echoes.record_write(
                        plan.remote_path.as_str(),
                        Some(plan.op_id.clone()),
                        Some(outcome.content_hash.clone()),
                        Some(outcome.bytes_total),
                        outcome.remote_modified_at,
                        now,
                    );
                    if plan
                        .content_hash
                        .as_deref()
                        .is_some_and(|planned| !planned.eq_ignore_ascii_case(&outcome.content_hash))
                    {
                        // A provider commits only the planned bytes,
                        // so this is a fault of the provider or of the
                        // cloud. The row holds what the cloud reports,
                        // with no time of the local file: no look at
                        // the size and the time takes the file for
                        // synced, and the upload that follows compares
                        // the bytes. The record of the upload goes with
                        // the row and proves nothing for this object.
                        crate::logging::error(
                            "The cloud stored other bytes than the upload was planned to send; the file is sent again",
                            &[
                                ("path", plan.local_path.display().to_string()),
                                (
                                    "planned_hash",
                                    plan.content_hash.clone().unwrap_or_default(),
                                ),
                                ("stored_hash", outcome.content_hash.clone()),
                            ],
                        );
                        write_sync_index_entry(
                            state_db,
                            &plan,
                            &outcome.content_hash,
                            outcome.bytes_total,
                            None,
                            outcome.remote_modified_at,
                            &plan.op_id,
                            now,
                        );
                        record_remote_id(state_db, &plan.local_path, outcome.remote_id.as_deref());
                        record_folder_ids(
                            state_db,
                            env.local_root,
                            &plan.local_path,
                            &outcome.folder_ids,
                            now,
                        );
                        self.resolve_failure(
                            app,
                            state_db,
                            &intent,
                            RetryFailureKind::Transient,
                            "the cloud stored other bytes than the upload was planned to send",
                            now,
                            report,
                        )?;
                        return Ok(None);
                    }
                    // An upload records its own op-id: the tag that it
                    // just put on the object.
                    record_upload_index(
                        state_db,
                        &plan,
                        &outcome.content_hash,
                        outcome.bytes_total,
                        outcome.remote_modified_at,
                        &plan.op_id,
                        now,
                    );
                    record_remote_id(state_db, &plan.local_path, outcome.remote_id.as_deref());
                    record_folder_ids(
                        state_db,
                        env.local_root,
                        &plan.local_path,
                        &outcome.folder_ids,
                        now,
                    );
                    if plan.reverts_the_cloud {
                        report.mirror_reverts += 1;
                    }
                    self.complete(state_db, &intent, report)?;
                    Ok(None)
                }
                ProviderJobOutcome::TransferHeld {
                    session,
                    resume_after,
                } => {
                    // Hold at the checkpoint; advance re-dispatches when
                    // the gate reopens. The stage timer keeps the original
                    // upload start so diagnostics show total elapsed.
                    Ok(Some(ActiveExecution {
                        intent,
                        stage: ActiveStage::UploadHeld {
                            permit,
                            plan,
                            session,
                            resume_at: resume_after.map(|wait| now_inst + wait),
                        },
                        stage_started_inst,
                    }))
                }
                ProviderJobOutcome::TransferFailed { error, phase } => {
                    let a_guard_failed = phase == TransferPhase::Step
                        && error.kind == vapor_shared::ProviderErrorKind::PreconditionFailed
                        && env.sync_mode == vapor_shared::SyncMode::TwoWay;
                    if error.kind == vapor_shared::ProviderErrorKind::SourceChanged
                        || a_guard_failed
                    {
                        // The try landed nothing, so its op-id proves
                        // nothing. Without it, the record keeps its room
                        // for an earlier upload of the path.
                        forget_upload_try(state_db, &plan.local_path, &plan.op_id);
                    }
                    if a_guard_failed && !plan.a_guard_failed {
                        // The cloud object changed underneath the
                        // guarded upload. The refusal does not say what
                        // the object holds now, and it can hold the
                        // bytes of this upload: another device sent the
                        // same edit. One look at the object, on a
                        // worker, and the upload gate judges it. What
                        // the planner knew of the object is out of
                        // date. The one base that is left is what this
                        // upload was to replace. The index row is not
                        // that base when the upload went over an upload
                        // that no row recorded.
                        crate::logging::info(
                            "The cloud object changed while this device sent its version; reading what it holds now",
                            &[("path", plan.local_path.display().to_string())],
                        );
                        let mut plan = plan;
                        plan.a_guard_failed = true;
                        plan.remote_unchanged_since_sync = false;
                        plan.last_synced_hash = match &plan.precondition {
                            RemotePrecondition::HashEquals(replaced) => Some(replaced.clone()),
                            _ => None,
                        };
                        return Ok(Some(self.dispatch_upload_preflight(
                            app, env, intent, permit, plan, now_inst,
                        )));
                    }
                    app.release_work(permit);
                    if a_guard_failed {
                        // The object changed a second time while this
                        // device sent its version: keep both.
                        self.finish_as_conflict(app, state_db, env, &intent, now, report)?;
                        return Ok(None);
                    }
                    if intent.kind != PendingIntentKind::Delete
                        && error.kind == vapor_shared::ProviderErrorKind::NotFound
                        && fs::symlink_metadata(&intent.path).is_err()
                    {
                        // The local source went away between planning
                        // and the transfer (a save followed by a rename or
                        // delete). The watcher has already reported the
                        // new state of that path; this upload has nothing
                        // left to carry.
                        crate::logging::debug(
                            "Local file vanished before its upload could start; completing as a no-op",
                            &[("path", intent.path.display().to_string())],
                        );
                        self.complete(state_db, &intent, report)?;
                        return Ok(None);
                    }
                    self.resolve_provider_failure(app, state_db, &intent, error, now, report)?;
                    Ok(None)
                }
                other => {
                    app.release_work(permit);
                    self.fail_unexpected_outcome(
                        app, state_db, &intent, other, "upload", now, report,
                    )
                }
            },

            ActiveStage::DownloadRunning { permit, plan } => match outcome {
                ProviderJobOutcome::TransferCompleted { outcome, displaced } => {
                    app.release_work(permit);
                    // The transfer can take minutes, and the root was
                    // looked at before it began. In a root that is
                    // another folder now, the landing would make
                    // folders, set a file of that folder aside, or
                    // remove an empty folder of it. Nothing is touched
                    // there, the staging file included: a scan removes
                    // one that is old.
                    if local_root_is_in_doubt(env, state_db) {
                        self.hold_for_local_root(state_db, &intent, now, report)?;
                        return Ok(None);
                    }
                    // The path was checked when the download was
                    // planned. A link put on the way since then takes
                    // the landing out of the sync root. The staging
                    // file is not touched: its path goes through the
                    // link too.
                    if let Some(root) = env.local_root
                        && let Err(reason) = verify_within_local_root(root, &plan.local_path)
                    {
                        self.resolve_failure(
                            app,
                            state_db,
                            &intent,
                            RetryFailureKind::Permanent,
                            &reason,
                            now,
                            report,
                        )?;
                        return Ok(None);
                    }
                    // Last line of defence for name collisions: between
                    // planning and apply another download may have
                    // landed a differently-cased sibling this filesystem
                    // cannot hold next to the target. Applying would
                    // rewrite that sibling's file and, through its next
                    // upload, the cloud object it came from.
                    if let Some(existing) =
                        crate::name_collision::colliding_local_path(&plan.local_path)
                    {
                        if let Some(staging) = &plan.staging_path {
                            let _ = fs::remove_file(staging);
                        }
                        // The walk over the folder has both listings and
                        // settles it: one file under two spellings, or
                        // two cloud objects this filesystem cannot hold.
                        // The walk names a collision that it finds; until
                        // then there may be none.
                        if let Some(parent) = plan.local_path.parent() {
                            state_db.enqueue_intents_coalesced(
                                &[(
                                    parent.to_path_buf(),
                                    PendingIntentKind::ReconcileSubtree,
                                    now,
                                )],
                                crate::safeguards::IntentSource::Fresh,
                            )?;
                        }
                        crate::logging::info(
                            "Downloaded object would alias a differently-cased local file; discarding the payload",
                            &[
                                ("path", plan.local_path.display().to_string()),
                                ("existing", existing.display().to_string()),
                            ],
                        );
                        self.complete(state_db, &intent, report)?;
                        return Ok(None);
                    }
                    // Two-way keep-both must not lose a local edit that
                    // lands while the download applies. The apply
                    // captures the current local bytes (rename aside)
                    // before renaming the payload in, then decides
                    // divergence on the displaced file itself: a hash
                    // the download worker read counts only while that
                    // file has the size and the time the worker saw.
                    let mut reverts_this_device = false;
                    let apply_result = if env.sync_mode == vapor_shared::SyncMode::TwoWay {
                        apply_downloaded_payload_keep_both(
                            env,
                            state_db,
                            &intent,
                            &plan,
                            &outcome.content_hash,
                            displaced.as_ref(),
                            now,
                        )
                    } else {
                        // What the mirror replaces is judged before the
                        // payload goes over it.
                        reverts_this_device = env.sync_mode == vapor_shared::SyncMode::PullOnly
                            && mirror_replaces_other_bytes(
                                state_db
                                    .sync_index(&plan.local_path)
                                    .ok()
                                    .flatten()
                                    .as_ref(),
                                &plan.local_path,
                                &outcome.content_hash,
                                displaced.as_ref(),
                            );
                        apply_downloaded_payload(env, &plan)
                            .map(|()| DownloadApply::Applied)
                            .map_err(|error| {
                                format!("local apply of downloaded payload failed: {error}")
                            })
                    };
                    match apply_result {
                        Ok(DownloadApply::RemoteUnchanged(index)) => {
                            // The payload is the content last synced:
                            // the object was only touched. The local
                            // file stays, and its edit goes up.
                            match record_unchanged_remote(
                                state_db,
                                &plan.local_path,
                                &index,
                                outcome.remote_modified_at.unwrap_or(now),
                                plan.remote_op_id.as_deref(),
                                now,
                            ) {
                                Ok(()) => self.complete(state_db, &intent, report)?,
                                Err(message) => self.resolve_failure(
                                    app,
                                    state_db,
                                    &intent,
                                    RetryFailureKind::Transient,
                                    &message,
                                    now,
                                    report,
                                )?,
                            }
                            Ok(None)
                        }
                        Ok(applied) => {
                            if applied == DownloadApply::KeptBoth {
                                report.conflict_paths.push(plan.local_path.clone());
                            }
                            if reverts_this_device {
                                report.mirror_reverts += 1;
                            }
                            note_own_write_the_index_does_not_know(
                                app,
                                state_db,
                                env,
                                &plan,
                                &outcome.content_hash,
                                plan.remote_op_id.as_deref(),
                            );
                            note_creates_the_index_does_not_know(app, state_db, &plan);
                            // The size and the modification time of the
                            // file as applied: what the watcher's event
                            // for this write is checked against.
                            env.local_echoes.record_write(
                                path_key(&plan.local_path),
                                Some(plan.op_id.clone()),
                                Some(outcome.content_hash.clone()),
                                Some(outcome.bytes_total),
                                fs::symlink_metadata(&plan.local_path)
                                    .and_then(|metadata| metadata.modified())
                                    .ok(),
                                now,
                            );
                            record_download_index(
                                state_db,
                                &plan,
                                &outcome.content_hash,
                                outcome.bytes_total,
                                outcome.remote_modified_at,
                                now,
                            );
                            record_remote_id(
                                state_db,
                                &plan.local_path,
                                outcome.remote_id.as_deref(),
                            );
                            record_folder_ids(
                                state_db,
                                env.local_root,
                                &plan.local_path,
                                &outcome.folder_ids,
                                now,
                            );
                            self.complete(state_db, &intent, report)?;
                            Ok(None)
                        }
                        Err(message) => {
                            discard_staged_payload(&plan);
                            self.resolve_failure(
                                app,
                                state_db,
                                &intent,
                                RetryFailureKind::Transient,
                                &message,
                                now,
                                report,
                            )?;
                            Ok(None)
                        }
                    }
                }
                ProviderJobOutcome::TransferHeld {
                    session,
                    resume_after,
                } => Ok(Some(ActiveExecution {
                    intent,
                    stage: ActiveStage::DownloadHeld {
                        permit,
                        plan,
                        held: HeldDownload::Transfer {
                            session,
                            resume_at: resume_after.map(|wait| now_inst + wait),
                        },
                    },
                    stage_started_inst,
                })),
                ProviderJobOutcome::LandingHeld { outcome, check } => Ok(Some(ActiveExecution {
                    intent,
                    stage: ActiveStage::DownloadHeld {
                        permit,
                        plan,
                        held: HeldDownload::Landing {
                            outcome,
                            check: Box::new(check),
                        },
                    },
                    stage_started_inst,
                })),
                ProviderJobOutcome::DownloadSourceMissing {
                    cloud_root_identity,
                } => {
                    app.release_work(permit);
                    // "No object" is the word of whatever folder is at
                    // the cloud root now, and a swapped root holds none
                    // of the files.
                    if !cloud_root_is_adopted(state_db, Some(&cloud_root_identity)) {
                        self.hold_for_cloud_root(state_db, &intent, now, report)?;
                        return Ok(None);
                    }
                    // A root that is on its way out loses this object
                    // before it goes itself.
                    if let Some(delay) = cloud_removal_wait(env, &intent, now) {
                        state_db.requeue_leased(
                            intent.id,
                            now + delay,
                            Some(constants::engine::CLOUD_REMOVAL_WAIT_REASON),
                        )?;
                        report.retried += 1;
                        return Ok(None);
                    }
                    self.remove_local_only_content(app, state_db, env, &intent, now, report)
                }
                ProviderJobOutcome::NoRoom(no_room) => {
                    app.release_work(permit);
                    let message = no_room.describe(&shown_in_root(env, &plan.local_path));
                    wait_for_device_room(
                        state_db,
                        &intent,
                        message,
                        no_room.size.unwrap_or(0),
                        now,
                        report,
                    )?;
                    Ok(None)
                }
                ProviderJobOutcome::TransferFailed { error, .. }
                    if error.kind == vapor_shared::ProviderErrorKind::DeviceFull =>
                {
                    // The read of the room said that the payload fits, and
                    // the write found no room: another program took it,
                    // a quota holds the folder, or the payload had no
                    // known size.
                    app.release_work(permit);
                    discard_staged_payload(&plan);
                    let message = format!(
                        "{}: {}",
                        shown_in_root(env, &plan.local_path),
                        error.message
                    );
                    wait_after_a_write_with_no_room(state_db, &intent, message, now, report)?;
                    Ok(None)
                }
                ProviderJobOutcome::TransferFailed { error, phase }
                    if error.kind == vapor_shared::ProviderErrorKind::NotFound =>
                {
                    app.release_work(permit);
                    discard_staged_payload(&plan);
                    if phase == TransferPhase::Begin
                        && env.sync_mode == vapor_shared::SyncMode::PullOnly
                    {
                        return self
                            .remove_local_only_content(app, state_db, env, &intent, now, report);
                    }
                    // Otherwise the remote object vanished between the
                    // feed event and now; the Removed change follows.
                    // The staging file may have been all that kept its
                    // folder here when the cloud removed the folder: a
                    // removal keeps a folder that holds a file with no
                    // row. With the staging file gone, the folder gets
                    // the question that a cloud removal gives a folder.
                    ask_about_emptied_folder(env, state_db, &plan.local_path, now);
                    self.complete(state_db, &intent, report)?;
                    Ok(None)
                }
                ProviderJobOutcome::TransferFailed { error, .. } => {
                    app.release_work(permit);
                    discard_staged_payload(&plan);
                    self.resolve_provider_failure(app, state_db, &intent, error, now, report)?;
                    Ok(None)
                }
                other => {
                    app.release_work(permit);
                    discard_staged_payload(&plan);
                    self.fail_unexpected_outcome(
                        app, state_db, &intent, other, "download", now, report,
                    )
                }
            },

            // No provider job is in flight for these stages; an outcome
            // arriving for them is a logic error. Drop the outcome and
            // keep the execution untouched.
            stage => {
                abort_outcome_session(outcome);
                crate::logging::warning(
                    "Dropped a provider-job outcome for an execution not waiting on one",
                    &[("intent_id", intent.id.to_string())],
                );
                Ok(Some(ActiveExecution {
                    intent,
                    stage,
                    stage_started_inst,
                }))
            }
        }
    }

    /// Strict mirror: a pull-only restore that finds no remote
    /// counterpart means the local file is local-only content, and the
    /// mirror removes it.
    fn remove_local_only_content(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        intent: &DurableIntentRecord,
        now: SystemTime,
        report: &mut StagedExecutorReport,
    ) -> Result<Option<ActiveExecution>, StateDbError> {
        match apply_remote_delete_locally(env, state_db, &intent.path, &LocalHashes::default(), now)
        {
            PlanOutcome::AppliedLocally => report.mirror_deletes += 1,
            PlanOutcome::DiscardOnWorker { cloud_folder_waits } => {
                if self.discard_copy_must_wait(app, state_db, intent, now, report)? {
                    return Ok(None);
                }
                let now_inst = self.clock.now();
                return self.dispatch_discard(
                    app,
                    state_db,
                    env,
                    intent.clone(),
                    true,
                    cloud_folder_waits,
                    now_inst,
                );
            }
            PlanOutcome::LocalRootSuspect => {
                self.hold_for_local_root(state_db, intent, now, report)?;
                return Ok(None);
            }
            PlanOutcome::Noop(_) => {}
            PlanOutcome::Fail { failure, message } => {
                self.resolve_failure(app, state_db, intent, failure, &message, now, report)?;
                return Ok(None);
            }
            // The folder holds a disk: the removal waits for it to
            // leave.
            PlanOutcome::Defer { delay, reason } => {
                note_wait_for_a_disk(intent, reason);
                let delay = stretched_wait(delay, intent.wait_count);
                state_db.defer_leased(intent.id, now + delay, reason)?;
                report.retried += 1;
                return Ok(None);
            }
            _ => unreachable!("local delete apply has no other outcomes"),
        }
        self.complete(state_db, intent, report)?;
        Ok(None)
    }

    /// Puts back the removal of a local file that a cloud state asked
    /// for, while the cloud root is not known to be the folder the
    /// profile adopted. The runtime checks the root at once, and holds
    /// the profile if the root is missing or was replaced.
    fn hold_for_cloud_root(
        &mut self,
        state_db: &mut DurableStateDb,
        intent: &DurableIntentRecord,
        now: SystemTime,
        report: &mut StagedExecutorReport,
    ) -> Result<(), StateDbError> {
        let reason = "the cloud root is not confirmed as the folder this profile adopted";
        crate::logging::info(
            "Held a local removal: the cloud root is not confirmed as the folder this profile adopted",
            &[("path", intent.path.display().to_string())],
        );
        state_db.defer_leased(intent.id, now + wait_for_a_root(intent), reason)?;
        report.retried += 1;
        report.cloud_root_suspect = true;
        Ok(())
    }

    /// Puts back an intent that was about to move or remove something
    /// in the local root, or to remove a cloud copy because its file is
    /// gone from there, while the folder at the root is not known to be
    /// the one the profile adopted. No attempt is spent. The runtime
    /// checks the root at once, and holds the profile if the root is
    /// missing or was replaced: that hold has the log line that a user
    /// reads, so each intent says it at debug level only.
    fn hold_for_local_root(
        &mut self,
        state_db: &mut DurableStateDb,
        intent: &DurableIntentRecord,
        now: SystemTime,
        report: &mut StagedExecutorReport,
    ) -> Result<(), StateDbError> {
        crate::logging::debug(
            "Held an intent: the local root is not the folder this profile adopted",
            &[("path", intent.path.display().to_string())],
        );
        state_db.defer_leased(
            intent.id,
            now + wait_for_a_root(intent),
            crate::root_identity::LOCAL_ROOT_NOT_ADOPTED,
        )?;
        report.retried += 1;
        report.local_root_suspect = true;
        Ok(())
    }

    /// An internal state-machine mismatch (never provider behavior).
    /// Requeue transiently so the intent replans from scratch instead of
    /// wedging.
    /// An outcome the waiting stage cannot apply. A panic inside the
    /// provider call fails the intent permanently with the panic message
    /// (the worker already survived it); anything else is a stage/outcome
    /// mismatch, which is an engine bug.
    #[allow(clippy::too_many_arguments)]
    fn fail_unexpected_outcome(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        intent: &DurableIntentRecord,
        outcome: ProviderJobOutcome,
        stage: &str,
        now: SystemTime,
        report: &mut StagedExecutorReport,
    ) -> Result<Option<ActiveExecution>, StateDbError> {
        match outcome {
            ProviderJobOutcome::Panicked(message) => {
                self.resolve_failure(
                    app,
                    state_db,
                    intent,
                    RetryFailureKind::Permanent,
                    &format!("provider call panicked during the {stage} stage: {message}"),
                    now,
                    report,
                )?;
                Ok(None)
            }
            other => {
                abort_outcome_session(other);
                self.fail_internal(
                    app,
                    state_db,
                    intent,
                    &format!("provider-job outcome did not match the {stage} stage"),
                    now,
                    report,
                )
            }
        }
    }

    fn fail_internal(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        intent: &DurableIntentRecord,
        message: &str,
        now: SystemTime,
        report: &mut StagedExecutorReport,
    ) -> Result<Option<ActiveExecution>, StateDbError> {
        debug_assert!(false, "executor internal error: {message}");
        self.resolve_failure(
            app,
            state_db,
            intent,
            RetryFailureKind::Transient,
            &format!("internal error: {message}"),
            now,
            report,
        )?;
        Ok(None)
    }

    /// WaitingForHash admission: acquire a hash permit, open the file,
    /// and hand the hashing to a provider-job worker.
    #[allow(clippy::too_many_arguments)]
    fn step_waiting_for_hash(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        intent: DurableIntentRecord,
        mut plan: TransferPlan,
        stage_started_inst: Instant,
        now: SystemTime,
        now_inst: Instant,
        report: &mut StagedExecutorReport,
    ) -> Result<Option<ActiveExecution>, StateDbError> {
        // Capture (size, mtime) as the hash begins so a mid-transfer
        // edit can be detected at index-write time (a same-length edit
        // would otherwise pair a post-edit mtime with the pre-edit
        // content hash and let the mtime fast-path skip a needed
        // re-hash). Read before the file is opened: a file replaced
        // between the two reads as changed when its row is written. The
        // size also picks the place of the hash.
        let metadata = fs::symlink_metadata(&plan.local_path).ok();
        let small = metadata
            .as_ref()
            .is_some_and(|metadata| metadata.len() <= constants::engine::SMALL_TRANSFER_MAX_BYTES);
        let Ok(permit) = acquire_hash(app, small) else {
            return Ok(Some(ActiveExecution {
                intent,
                stage: ActiveStage::WaitingForHash { plan },
                stage_started_inst,
            }));
        };
        match StreamingFileHash::open(&plan.local_path, env.hash_algorithm) {
            Ok(hasher) => {
                plan.hashed_local_state =
                    metadata.map(|metadata| (metadata.len(), metadata.modified().ok()));
                Ok(Some(self.dispatch_hash(
                    app, env, intent, permit, plan, hasher, now_inst,
                )))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // The file vanished after planning: the pending
                // Delete intent (or reconcile) owns convergence.
                app.release_work(permit);
                self.complete(state_db, &intent, report)?;
                Ok(None)
            }
            Err(error) => {
                app.release_work(permit);
                self.resolve_failure(
                    app,
                    state_db,
                    &intent,
                    RetryFailureKind::Transient,
                    &format!("cannot open local file for hashing: {error}"),
                    now,
                    report,
                )?;
                Ok(None)
            }
        }
    }

    /// Sends a probe of the planner, and gives the stage it leaves the
    /// execution in. The place to plan stays held across the probe, so
    /// the places bound the probes in flight. A probe that reads
    /// content needs a planner place: one planned on a place in the
    /// lane of small work waits for one.
    fn send_probe(
        &mut self,
        app: &DaemonApp,
        env: &ExecutionEnv<'_>,
        intent_id: i64,
        place: crate::workgate::WorkPermit,
        probe: ProbeToSend,
    ) -> ActiveStage {
        if place.class == WorkClass::SmallProbe && !probe_reads_no_content(&probe.request) {
            return ActiveStage::WaitingForProbePlace { lane: place, probe };
        }
        self.dispatch_probe(app, env, intent_id, place, probe)
    }

    fn dispatch_probe(
        &mut self,
        app: &DaemonApp,
        env: &ExecutionEnv<'_>,
        intent_id: i64,
        permit: crate::workgate::WorkPermit,
        probe: ProbeToSend,
    ) -> ActiveStage {
        self.jobs.dispatch(
            intent_id,
            job_context(app, env, &self.clock, &self.root_identity),
            ProviderJobKind::Probe(*probe.request),
        );
        ActiveStage::PlannerProbe {
            permit,
            pending: probe.pending,
            asked_at: probe.asked_at,
        }
    }

    /// Gives the free planner places to the probes that wait for one,
    /// in the order of their intents. Each gives its place in the lane
    /// back. The runtime calls it after the admission of the tick: a
    /// scan gets a free planner place first, and no new plan takes one
    /// while a probe waits, so in a long burst each waiting probe gets
    /// its turn.
    pub fn send_waiting_probes(&mut self, app: &mut DaemonApp, env: &ExecutionEnv<'_>) {
        let waiting: Vec<i64> = self
            .active
            .iter()
            .filter(|(_, execution)| {
                matches!(execution.stage, ActiveStage::WaitingForProbePlace { .. })
            })
            .map(|(id, _)| *id)
            .collect();
        let now_inst = self.clock.now();
        for id in waiting {
            let Ok(permit) = app.try_acquire_work(WorkClass::Planner) else {
                return;
            };
            let Some(mut execution) = self.active.remove(&id) else {
                app.release_work(permit);
                continue;
            };
            execution.stage = match execution.stage {
                ActiveStage::WaitingForProbePlace { lane, probe } => {
                    app.release_work(lane);
                    execution.stage_started_inst = now_inst;
                    self.dispatch_probe(app, env, id, permit, probe)
                }
                stage => {
                    app.release_work(permit);
                    stage
                }
            };
            self.active.insert(id, execution);
        }
    }

    /// Sends the hashing to a worker, or holds it while the throttle
    /// allows no hashing (under Suspended no new bytes are read).
    #[allow(clippy::too_many_arguments)]
    fn dispatch_hash(
        &mut self,
        app: &mut DaemonApp,
        env: &mut ExecutionEnv<'_>,
        intent: DurableIntentRecord,
        permit: crate::workgate::WorkPermit,
        plan: TransferPlan,
        hasher: StreamingFileHash,
        stage_started_inst: Instant,
    ) -> ActiveExecution {
        if !app.workgate_snapshot().caps.allow_hashing {
            return ActiveExecution {
                intent,
                stage: ActiveStage::HashHeld {
                    permit,
                    plan,
                    hasher,
                },
                stage_started_inst,
            };
        }
        self.jobs.dispatch(
            intent.id,
            job_context(app, env, &self.clock, &self.root_identity),
            ProviderJobKind::Hash(hasher),
        );
        ActiveExecution {
            intent,
            stage: ActiveStage::HashRunning { permit, plan },
            stage_started_inst,
        }
    }

    /// The worker's answer for a hash: on success the execution chains
    /// straight into the upload slot.
    #[allow(clippy::too_many_arguments)]
    fn apply_hash_outcome(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        intent: DurableIntentRecord,
        permit: crate::workgate::WorkPermit,
        mut plan: TransferPlan,
        outcome: ProviderJobOutcome,
        stage_started_inst: Instant,
        now: SystemTime,
        now_inst: Instant,
        report: &mut StagedExecutorReport,
    ) -> Result<Option<ActiveExecution>, StateDbError> {
        match outcome {
            ProviderJobOutcome::Hashed(Ok(content_hash)) => {
                app.release_work(permit);
                plan.content_hash = Some(content_hash);
                self.step_waiting_for_upload(
                    app, state_db, env, intent, plan, now_inst, now, now_inst, report,
                )
            }
            ProviderJobOutcome::HashHeld(hasher) => Ok(Some(ActiveExecution {
                intent,
                stage: ActiveStage::HashHeld {
                    permit,
                    plan,
                    hasher,
                },
                stage_started_inst,
            })),
            ProviderJobOutcome::Hashed(Err(error)) => {
                app.release_work(permit);
                if error.kind() == std::io::ErrorKind::NotFound {
                    // The file vanished: the pending Delete intent (or
                    // reconcile) owns convergence.
                    self.complete(state_db, &intent, report)?;
                } else {
                    self.resolve_failure(
                        app,
                        state_db,
                        &intent,
                        RetryFailureKind::Transient,
                        &format!("hash stage failed: {error}"),
                        now,
                        report,
                    )?;
                }
                Ok(None)
            }
            other => {
                app.release_work(permit);
                self.fail_unexpected_outcome(app, state_db, &intent, other, "hashing", now, report)
            }
        }
    }

    /// Upload-slot admission: acquire the permit and dispatch the
    /// provider job (remote delete, preflight verification, or the
    /// upload session) in the same call.
    #[allow(clippy::too_many_arguments)]
    fn step_waiting_for_upload(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        intent: DurableIntentRecord,
        plan: TransferPlan,
        stage_started_inst: Instant,
        now: SystemTime,
        now_inst: Instant,
        report: &mut StagedExecutorReport,
    ) -> Result<Option<ActiveExecution>, StateDbError> {
        if waits_for_new_capitals(state_db, env, &intent, now, report)? {
            return Ok(None);
        }
        if intent.kind == PendingIntentKind::Delete {
            // A provider that knows its objects by id finds the object
            // under the path, then removes it by its id. A move that
            // takes the object from the path in that time would give
            // the deletion the file under its new name. The deletion
            // waits for the move, and when the row that its plan
            // compared is no longer the row of the path, it is planned
            // again: the move took the object, or another write came.
            if self.a_move_takes_from(&intent.path, Some(&plan.remote_path)) {
                return Ok(Some(ActiveExecution {
                    intent,
                    stage: ActiveStage::WaitingForUpload { plan },
                    stage_started_inst,
                }));
            }
            let row = row_for_a_deletion(state_db, &intent)?;
            if row.map(|row| row.content_hash) != plan.last_synced_hash {
                state_db.requeue_leased(
                    intent.id,
                    now,
                    Some("the index row of the path changed while the deletion waited"),
                )?;
                report.retried += 1;
                return Ok(None);
            }
            // The last check before the request, in the same pass: only
            // a deletion whose request is out ends its file after the
            // question about its name opens again.
            if !self.answer_holds(state_db, &intent)? {
                crate::logging::debug(
                    "Intent completed with no request",
                    &[
                        ("intent_id", intent.id.to_string()),
                        ("reason", AN_ANSWER_THAT_NO_LONGER_HOLDS.to_string()),
                    ],
                );
                self.complete(state_db, &intent, report)?;
                return Ok(None);
            }
        }
        // A deletion in the cloud moves no bytes.
        let small = intent.kind == PendingIntentKind::Delete
            || plan
                .hashed_local_state
                .is_some_and(|(size, _)| size <= constants::engine::SMALL_TRANSFER_MAX_BYTES);
        let Ok(permit) = acquire_transfer(app, WorkClass::Upload, small) else {
            return Ok(Some(ActiveExecution {
                intent,
                stage: ActiveStage::WaitingForUpload { plan },
                stage_started_inst,
            }));
        };
        if intent.kind == PendingIntentKind::Delete {
            self.jobs.dispatch(
                intent.id,
                job_context(app, env, &self.clock, &self.root_identity),
                ProviderJobKind::RemoteDelete {
                    remote_path: plan.remote_path.clone(),
                    op_id: plan.op_id.clone(),
                    seen: plan.delete_only.clone(),
                },
            );
            return Ok(Some(ActiveExecution {
                intent,
                stage: ActiveStage::UploadRunning { permit, plan },
                stage_started_inst: now_inst,
            }));
        }
        if plan.remote_gone_since_sync
            && !intent.approved
            && env.sync_mode == vapor_shared::SyncMode::TwoWay
            && plan.content_hash.is_some()
            && plan.content_hash == plan.last_synced_hash
        {
            // The cloud removed a file this device has not changed
            // since the last sync (a second event for an already
            // synced file arrived just as the cloud deleted it). That
            // is a deletion to apply here, through the two-way deletion
            // guard and into the trash, never a re-upload that would
            // undo it. An approved upload is the user's own merge and
            // goes through.
            app.release_work(permit);
            crate::logging::info(
                "Cloud copy is gone and the local copy is unchanged since the last sync; applying the deletion here instead of re-uploading",
                &[("path", plan.local_path.display().to_string())],
            );
            state_db.enqueue_intents_coalesced(
                &[(
                    plan.local_path.clone(),
                    PendingIntentKind::ApplyRemoteDelete,
                    now,
                )],
                crate::safeguards::IntentSource::Fresh,
            )?;
            self.complete(state_db, &intent, report)?;
            return Ok(None);
        }
        // What the cloud holds, as the planner learned it: the guard of
        // a two-way overwrite, or what a mirror's probe read. A two-way
        // upload whose guard is still open compares at its preflight.
        let the_cloud_holds = match &plan.precondition {
            RemotePrecondition::HashEquals(expected) => Some(expected.clone()),
            _ if env.sync_mode == vapor_shared::SyncMode::PushOnly => plan
                .seen_object
                .as_ref()
                .and_then(|seen| seen.content_hash.clone()),
            _ => None,
        };
        if let Some(hash) = the_cloud_holds
            && plan.content_hash.as_deref() == Some(hash.as_str())
        {
            // The local bytes are exactly what the cloud holds (a
            // rewrite with the same content, a second event for a file
            // a move just placed): nothing to transfer. The index
            // keeps the current local mtime so the quick check stays
            // cheap, and the time and the tag of the object as the
            // planner saw it, so the quick check of the cloud passes
            // too.
            app.release_work(permit);
            let remote_modified_at = match &plan.seen_object {
                Some(seen) => Some(seen.modified_at),
                None => state_db
                    .sync_index(&plan.local_path)
                    .ok()
                    .flatten()
                    .and_then(|index| index.remote_modified_at),
            };
            let op_id = op_id_of_an_object_left_as_it_is(
                state_db,
                &plan,
                plan.seen_object.as_ref().map(|seen| seen.op_id.as_deref()),
            );
            record_upload_index(
                state_db,
                &plan,
                &hash,
                local_size(&plan.local_path),
                remote_modified_at,
                &op_id,
                now,
            );
            crate::logging::debug(
                "Upload skipped: the cloud already holds these bytes",
                &[("path", plan.local_path.display().to_string())],
            );
            self.complete(state_db, &intent, report)?;
            return Ok(None);
        }
        if self.folder_move_is_owed(app, state_db, env, &intent, &plan, now)? {
            app.release_work(permit);
            state_db.requeue_leased(
                intent.id,
                now,
                Some("waiting for the rename of its folder to reach the cloud"),
            )?;
            report.retried += 1;
            return Ok(None);
        }
        // The deletion of an old path, once it is on its way, takes
        // whatever object it finds there: with ids, also the object
        // that a move gave another name in that time. Such a source is
        // passed over. With no other source, the file goes as an
        // upload, and the deletion removes the old object.
        let source = move_source_for(state_db, env, app, &intent, &plan, |source, from| {
            let deletion_on_its_way = self.deletion_is_on_its_way(&source.path, from);
            if deletion_on_its_way {
                crate::logging::info(
                    "A renamed file does not take the cloud object of its old name: the deletion of that name is on its way",
                    &[
                        ("path", plan.local_path.display().to_string()),
                        ("from", source.path.display().to_string()),
                    ],
                );
            }
            !deletion_on_its_way
        });
        if let Some((source, from)) = source {
            // The same bytes were synced under a path that is gone
            // now: a rename or move. One provider call instead of a
            // re-upload. The deletion of the old path that waits in
            // the queue goes when the move lands, and one that waits
            // for a slot waits for the move.
            let from_here = env.local_root.map(|root| from.to_local(root));
            self.jobs.dispatch(
                intent.id,
                job_context(app, env, &self.clock, &self.root_identity),
                ProviderJobKind::Move {
                    from: from.clone(),
                    to: plan.remote_path.clone(),
                    op_id: plan.op_id.clone(),
                    // A source that is gone only means a plain upload.
                    cloud_root_if_missing: None,
                    source: source
                        .remote_id
                        .clone()
                        .map_or(MoveSource::NoId, MoveSource::Id),
                },
            );
            return Ok(Some(ActiveExecution {
                intent,
                stage: ActiveStage::MoveRunning {
                    permit,
                    plan,
                    source,
                    from,
                    from_here,
                },
                stage_started_inst: now_inst,
            }));
        }
        if plan.verify_remote_before_upload {
            // Two-way upload onto an unindexed remote object:
            // identical content is silent convergence; divergent
            // content is a genuine conflict (deterministic resolution
            // for first-sync overlaps and index loss).
            return Ok(Some(self.dispatch_upload_preflight(
                app, env, intent, permit, plan, now_inst,
            )));
        }
        self.dispatch_upload(
            app, state_db, env, intent, permit, plan, now, now_inst, report,
        )
    }

    /// Sends the look at the cloud object of an upload that the upload
    /// gate judges: what the object holds, read on a worker.
    fn dispatch_upload_preflight(
        &mut self,
        app: &DaemonApp,
        env: &ExecutionEnv<'_>,
        intent: DurableIntentRecord,
        permit: crate::workgate::WorkPermit,
        plan: TransferPlan,
        now_inst: Instant,
    ) -> ActiveExecution {
        self.jobs.dispatch(
            intent.id,
            job_context(app, env, &self.clock, &self.root_identity),
            ProviderJobKind::Probe(crate::provider_jobs::ProbeRequest {
                remote_path: plan.remote_path.clone(),
                // The stat carries the remote mtime the index records
                // when the content turns out to be identical.
                want_stat: true,
                hidden: HiddenObject::Unasked,
                hash: crate::provider_jobs::ProbeHash::Always,
                want_subtree_listing: false,
                stat_also: None,
                local_hashes_if_absent: None,
                cloud_root_identity_of: None,
            }),
        );
        ActiveExecution {
            intent,
            stage: ActiveStage::UploadPreflight { permit, plan },
            stage_started_inst: now_inst,
        }
    }

    /// A copy to the trash reads and writes the whole item. Under
    /// `Suspended` nothing that costs runs, so the intent waits; `true`
    /// says that it was put back.
    fn discard_copy_must_wait(
        &mut self,
        app: &DaemonApp,
        state_db: &mut DurableStateDb,
        intent: &DurableIntentRecord,
        now: SystemTime,
        report: &mut StagedExecutorReport,
    ) -> Result<bool, StateDbError> {
        if app.snapshot().throttle_state != vapor_shared::ThrottleState::Suspended {
            return Ok(false);
        }
        state_db.defer_leased(
            intent.id,
            now + Duration::from_secs(constants::engine::SUSPENDED_COPY_WAIT_SECONDS),
            "the copy to the trash waits while sync is suspended",
        )?;
        report.retried += 1;
        Ok(true)
    }

    /// Hands the discard of the intent's path to a worker, which may
    /// copy it to the trash of another volume, or remove it when there
    /// is no trash. The worker gets the identity that the profile
    /// adopted for the local root, and reads the marker of the root
    /// itself before it moves or removes: the job can wait for a
    /// worker, and the root can be another folder by then.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_discard(
        &mut self,
        app: &mut DaemonApp,
        state_db: &DurableStateDb,
        env: &ExecutionEnv<'_>,
        intent: DurableIntentRecord,
        mirror_delete: bool,
        cloud_folder_waits: bool,
        now_inst: Instant,
    ) -> Result<Option<ActiveExecution>, StateDbError> {
        let adopted = match env.local_root {
            Some(root) => crate::root_identity::AdoptedLocalRoot::recorded(state_db, root)?,
            None => None,
        };
        let trash = env.trash.cloned();
        let path = intent.path.clone();
        // The planner judged the file as it is now. The worker may get
        // to it later, and a save in between is a file nobody judged:
        // the worker looks again and leaves such a file alone.
        let judged = file_size_and_time(&path);
        let reason = if env.sync_mode == vapor_shared::SyncMode::TwoWay {
            constants::trash::REASON_CLOUD_DELETE
        } else {
            constants::trash::REASON_MIRROR_DELETE
        };
        let at = self.clock.now_system();
        self.jobs.dispatch(
            intent.id,
            job_context(app, env, &self.clock, &self.root_identity),
            ProviderJobKind::LocalWork(Box::new(move || {
                discard_on_worker(
                    trash.as_deref(),
                    &path,
                    judged,
                    reason,
                    at,
                    adopted.as_ref(),
                )
            })),
        );
        Ok(Some(ActiveExecution {
            intent,
            stage: ActiveStage::DiscardRunning {
                mirror_delete,
                cloud_folder_waits,
            },
            stage_started_inst: now_inst,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_upload(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        intent: DurableIntentRecord,
        permit: crate::workgate::WorkPermit,
        plan: TransferPlan,
        now: SystemTime,
        now_inst: Instant,
        report: &mut StagedExecutorReport,
    ) -> Result<Option<ActiveExecution>, StateDbError> {
        // The look at the object, or the move that the cloud refused,
        // took its time since the gate let the upload go.
        if waits_for_new_capitals(state_db, env, &intent, now, report)? {
            app.release_work(permit);
            return Ok(None);
        }
        // A provider commits only bytes with the hash that the plan
        // read. Every upload comes here through the hash of its file,
        // so a plan with no hash is a fault of the engine: nothing
        // goes out.
        let Some(planned_hash) = plan.content_hash.as_deref().and_then(PlannedHash::new) else {
            app.release_work(permit);
            return self.fail_internal(
                app,
                state_db,
                &intent,
                "an upload was planned with no hash of its file",
                now,
                report,
            );
        };
        // The file has another size or another time than when its hash
        // was read: the provider would refuse its bytes at the end of
        // the transfer. This look saves that transfer, and the record
        // of an upload that lands nothing. It decides nothing: a save
        // that keeps the size and the time goes on, and the provider
        // refuses it by the hash.
        if let Some(hashed) = plan.hashed_local_state
            && let Ok(current) = fs::symlink_metadata(&plan.local_path)
            && (current.len(), current.modified().ok()) != hashed
        {
            app.release_work(permit);
            let changed = ProviderError::new(
                vapor_shared::ProviderErrorKind::SourceChanged,
                format!(
                    "{} changed on this device after its upload was planned; it is sent again \
                     when it stays the same",
                    plan.remote_path.as_str()
                ),
            );
            self.resolve_provider_failure(app, state_db, &intent, changed, now, report)?;
            return Ok(None);
        }
        // Only `two-way` asks whether the cloud holds an upload of this
        // install with no recorded outcome.
        if env.sync_mode == vapor_shared::SyncMode::TwoWay
            && let Some(content_hash) = &plan.content_hash
            && let Err(error) =
                record_upload(state_db, &plan.local_path, &plan.op_id, content_hash, now)
        {
            // The record only helps: with none, a stop after the commit
            // keeps both versions, and the upload goes all the same.
            crate::logging::warning(
                "Could not record an upload before it went out",
                &[
                    ("path", plan.local_path.display().to_string()),
                    ("error", error.to_string()),
                ],
            );
        }
        let request = UploadRequest {
            local_source: plan.local_path.clone(),
            remote_path: plan.remote_path.clone(),
            op_id: plan.op_id.clone(),
            precondition: plan.precondition.clone(),
            planned_hash,
        };
        self.jobs.dispatch(
            intent.id,
            job_context(app, env, &self.clock, &self.root_identity),
            ProviderJobKind::Upload(request),
        );
        Ok(Some(ActiveExecution {
            intent,
            stage: ActiveStage::UploadRunning { permit, plan },
            stage_started_inst: now_inst,
        }))
    }

    /// Download-slot admission: acquire the permit and dispatch the
    /// download job (begin + step loop) in the same call.
    #[allow(clippy::too_many_arguments)]
    fn step_waiting_for_download(
        &mut self,
        app: &mut DaemonApp,
        state_db: &DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        intent: DurableIntentRecord,
        plan: TransferPlan,
        stage_started_inst: Instant,
        now_inst: Instant,
    ) -> Result<Option<ActiveExecution>, StateDbError> {
        let small = plan
            .remote_size
            .is_some_and(|size| size <= constants::engine::SMALL_TRANSFER_MAX_BYTES);
        let Ok(permit) = acquire_transfer(app, WorkClass::Download, small) else {
            return Ok(Some(ActiveExecution {
                intent,
                stage: ActiveStage::WaitingForDownload { plan },
                stage_started_inst,
            }));
        };
        let staging = plan
            .staging_path
            .clone()
            .expect("download plans always carry a staging path");
        self.jobs.dispatch(
            intent.id,
            job_context(app, env, &self.clock, &self.root_identity),
            ProviderJobKind::Download {
                request: DownloadRequest {
                    remote_path: plan.remote_path.clone(),
                    destination: staging,
                },
                size: plan.remote_size,
                displaced: displaced_file_check(env, state_db, &plan),
                cloud_root_if_missing: (env.sync_mode == vapor_shared::SyncMode::PullOnly)
                    .then(|| env.cloud_root.map(str::to_owned))
                    .flatten(),
            },
        );
        Ok(Some(ActiveExecution {
            intent,
            stage: ActiveStage::DownloadRunning { permit, plan },
            stage_started_inst: now_inst,
        }))
    }

    /// Whether the answer that queued the deletion `intent` still
    /// holds: no question about a file against a folder is open at its
    /// path or above it, and no answer to one waits to act. A question
    /// that opens again ends the answer before it. Any other intent
    /// holds.
    fn answer_holds(
        &mut self,
        state_db: &DurableStateDb,
        intent: &DurableIntentRecord,
    ) -> Result<bool, StateDbError> {
        if intent.kind != PendingIntentKind::Delete || !intent.approved {
            return Ok(true);
        }
        let open = match &mut self.questions_not_applied {
            Some(open) => open,
            None => self
                .questions_not_applied
                .insert(state_db.paths_not_applied(crate::type_mismatch::DECISION_KIND)?),
        };
        Ok(!intent.path.ancestors().any(|name| open.contains(name)))
    }

    fn complete(
        &mut self,
        state_db: &mut DurableStateDb,
        intent: &DurableIntentRecord,
        report: &mut StagedExecutorReport,
    ) -> Result<(), StateDbError> {
        if !state_db.complete_leased(intent.id)? {
            // The row is gone or no longer leased: a recovered-elsewhere
            // or externally-mutated intent. Dropping this one execution is
            // safe (at-least-once semantics); killing the whole daemon
            // over one inconsistent row is not.
            crate::logging::warning(
                "Dropped staged execution whose durable intent was no longer leased",
                &[("intent_id", intent.id.to_string())],
            );
            return Ok(());
        }
        note_download_ended(intent, report);
        end_of_a_deletion(state_db, intent)?;
        // The intent that a move was queued for ends when the move is
        // made or no longer owed. A count of waits that stayed would
        // be read by a later move of the same names.
        if self
            .folder_moves_waiting
            .get(&intent.path)
            .is_some_and(|wait| !move_is_still_owed(state_db, &wait.respelling))
        {
            self.folder_moves_waiting.remove(&intent.path);
        }
        report.completed += 1;
        // An intent that completed can have written the sync index
        // rows of its path. Last: the row is gone, so a read that
        // fails leaves the count and the waits of this intent right.
        self.folder_pairs
            .forget_answers_about(state_db, &intent.path)
    }

    /// Whether a deletion of the old place of a move is past its plan:
    /// its look at the cloud, its wait for a slot, its request, or the
    /// rename that it carries. A deletion counts by its path, and by
    /// the cloud path that its plan removes: a name alias gives one
    /// cloud path two paths on this device.
    fn deletion_is_on_its_way(&self, path: &Path, from: &RemotePath) -> bool {
        self.active.values().any(|execution| {
            execution.intent.kind == PendingIntentKind::Delete
                && !matches!(execution.stage, ActiveStage::Planner { .. })
                && (execution.intent.path == path
                    || cloud_path_of_a_deletion(&execution.stage) == Some(from))
        })
    }

    /// Whether a move in the cloud takes its object from `path` on this
    /// device, or from the cloud path `remote`, now.
    fn a_move_takes_from(&self, path: &Path, remote: Option<&RemotePath>) -> bool {
        self.active
            .values()
            .any(|execution| match &execution.stage {
                ActiveStage::MoveRunning {
                    source,
                    from,
                    from_here,
                    ..
                } => {
                    source.path == path
                        || from_here.as_deref() == Some(path)
                        || remote == Some(from)
                }
                _ => false,
            })
    }

    /// What is in work at, under, or above the two names of an entry
    /// that this device renamed. Work counts when the executor has it
    /// in hand past its plan, also while it waits for a worker or the
    /// throttle holds it: it ends under the name that it was planned
    /// with. An intent that waits in the queue for its next try holds
    /// no move. An intent that was leased and not planned yet has done
    /// nothing, and waits for the move when it is planned.
    ///
    /// The move of a single file counts by the path it takes its cloud
    /// object from too: a copy of a file of the folder, made somewhere
    /// else, can be on its way as a move of the object that the folder
    /// still holds. And work on a folder above one of the names counts:
    /// the removal of a folder that the cloud deleted was planned
    /// before the move puts a folder into it.
    ///
    /// Where the volume folds names, work counts under any spelling of
    /// the two names. Work that was planned under a spelling that both
    /// sides have left (`docs`, for a move from `Docs` to `DOCS`)
    /// records its outcome under that spelling. Only work under the
    /// exact new name is on its way to it. Where the volume keeps the
    /// spellings apart, `DOCS` is another folder, and its work is not
    /// in the way.
    fn in_the_way_of(&self, respelling: &Respelling) -> InTheWay {
        let mut in_the_way = InTheWay::Nothing;
        let folds = respelling
            .new
            .parent()
            .is_some_and(crate::name_collision::folds_case_at);
        let name_of = |path: &Path| {
            if folds {
                crate::name_collision::folded_path(path)
            } else {
                path.to_path_buf()
            }
        };
        let (old, new) = (name_of(&respelling.old), name_of(&respelling.new));
        let touches = |path: &Path| {
            let path = name_of(path);
            is_at_under_or_above(&path, &old) || is_at_under_or_above(&path, &new)
        };
        for execution in self.active.values() {
            let path = &execution.intent.path;
            let under_new = path.starts_with(&respelling.new);
            let takes_from_the_folder = matches!(
                &execution.stage,
                ActiveStage::MoveRunning { source, .. } if touches(&source.path)
            );
            if !touches(path) && !takes_from_the_folder {
                continue;
            }
            match execution.stage {
                ActiveStage::Planner { .. } => {}
                ActiveStage::MoveRunning { .. } if under_new => {
                    return InTheWay::AnUploadToTheNewName;
                }
                ActiveStage::UploadRunning { .. } | ActiveStage::UploadHeld { .. }
                    if under_new && execution.intent.kind != PendingIntentKind::Delete =>
                {
                    return InTheWay::AnUploadToTheNewName;
                }
                _ => in_the_way = InTheWay::WorkThatEnds,
            }
        }
        in_the_way
    }

    /// When the move of `respelling` waits for the changes feed, the
    /// time at which it is tried again.
    fn folder_move_waits_until(
        &self,
        respelling: &Respelling,
        now: SystemTime,
    ) -> Option<SystemTime> {
        self.folder_moves_waiting
            .get(&respelling.new)
            .filter(|wait| wait.respelling == *respelling && wait.until > now)
            .map(|wait| wait.until)
    }

    /// Holds the move of `respelling` until `until`. A wait whose move
    /// is no longer owed as it was (the feed took it to another place,
    /// or its record went, or the two spellings are one again) is
    /// dropped here, so the waits are never more than the moves that
    /// are owed.
    fn wait_for_the_feed(
        &mut self,
        state_db: &DurableStateDb,
        respelling: Respelling,
        until: SystemTime,
        waits: u32,
        refused_look: Option<u64>,
    ) {
        self.folder_moves_waiting
            .retain(|_, wait| move_is_still_owed(state_db, &wait.respelling));
        self.folder_moves_waiting.insert(
            respelling.new.clone(),
            FolderMoveWait {
                respelling,
                until,
                waits,
                refused_look,
            },
        );
    }

    /// Whether the move of `respelling` waited for the feed after a look
    /// at the files of its folder refused it.
    fn waited_after_a_look_at_its_files(&self, respelling: &Respelling) -> bool {
        self.refused_look(respelling).is_some()
    }

    /// The wait of the move of `respelling` after a look at the files
    /// of its folder refused it: the waits so far, and how many reads
    /// of the feed had started at the refusal.
    fn refused_look(&self, respelling: &Respelling) -> Option<(u32, u64)> {
        self.folder_moves_waiting
            .get(&respelling.new)
            .filter(|wait| wait.respelling == *respelling)
            .and_then(|wait| Some((wait.waits, wait.refused_look?)))
    }

    /// A folder that this device renamed does not go to the cloud as
    /// one move. The record of the move goes, and the index rows stay
    /// under the old name, so each file is still paired with its cloud
    /// object and goes as a move of its own.
    ///
    /// `old_name_is_gone_in_the_cloud` says that the cloud has no
    /// folder under the old name. The folders that hold the two names
    /// are compared then. That scan has both listings: it finds the
    /// files of a move that the cloud made and this daemon never
    /// recorded, the folder that the cloud gave another name too, and
    /// the rows of a name that neither side holds any more. A row that
    /// stays for a name that is gone would later read as a deletion of
    /// a file that comes back under it.
    fn give_up_folder_move(
        &mut self,
        state_db: &mut DurableStateDb,
        respelling: &Respelling,
        reason: &str,
        old_name_is_gone_in_the_cloud: bool,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        state_db.remove_name_carry(&respelling.new)?;
        self.folder_pairs.give_up(&respelling.old, &respelling.new);
        if old_name_is_gone_in_the_cloud {
            let mut folders: Vec<PathBuf> = [&respelling.new, &respelling.old]
                .into_iter()
                .filter_map(|path| path.parent().map(Path::to_path_buf))
                .collect();
            folders.dedup();
            for folder in folders {
                state_db.enqueue_intents_coalesced(
                    &[(folder, PendingIntentKind::ReconcileSubtree, now)],
                    crate::safeguards::IntentSource::Fresh,
                )?;
            }
        }
        crate::logging::info(
            "A folder renamed on this device does not go to the cloud as one move; its files go one by one",
            &[
                ("from", respelling.old.display().to_string()),
                ("to", respelling.new.display().to_string()),
                ("reason", reason.to_string()),
            ],
        );
        Ok(())
    }

    /// Looks whether the folder that this deletion is about is on this
    /// device under another name, next to where it was: the user
    /// renamed it. The cloud is then owed one move of the folder, and
    /// the deletion removes nothing.
    ///
    /// The deletion of the old name is the first intent of a rename
    /// that is planned: it needs no hash and no answer of the cloud.
    /// Paired here, the folder moves before a file under either name
    /// is looked at one by one.
    fn pair_deleted_folder_with_its_new_name(
        &mut self,
        app: &DaemonApp,
        state_db: &mut DurableStateDb,
        env: &ExecutionEnv<'_>,
        intent: &DurableIntentRecord,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let Some(local_root) = env.local_root else {
            return Ok(());
        };
        let gone = intent.path.as_path();
        // A deletion that the user answered a decision with is a
        // deletion, whatever is next to the path.
        if intent.kind != PendingIntentKind::Delete
            || intent.approved
            || intent.remote_path.is_some()
            || !env.sync_mode.allows_local_to_remote()
            || !app.provider().capabilities().supports_server_side_move
            || gone == local_root
            || !gone.starts_with(local_root)
            || self.folder_pairs.found_no_new_name_next_to(gone)
            || fs::symlink_metadata(gone).is_ok()
            || state_db.sync_index(gone)?.is_some()
            || !state_db.sync_index_has_unhidden_rows_under(gone)?
        {
            return Ok(());
        }
        let left_out = |folder: &Path| folder_is_out_of_sync(env, folder);
        let Some(new) =
            self.folder_pairs
                .new_name_next_to(state_db, env.volumes, gone, &left_out)?
        else {
            return Ok(());
        };
        owe_the_move_of_a_renamed_folder(state_db, local_root, gone, &new, now)?;
        Ok(())
    }

    /// The look of the upload gate for a folder that this device
    /// renamed or moved, made for a file that the index has no row
    /// for. `true` when the cloud is owed one move of a folder above
    /// the file: the file goes back to the queue and waits for it.
    ///
    /// The look comes before the first upload under a new name, because
    /// an upload makes the folder in the cloud, and a name that is
    /// taken there cannot be the target of a move.
    fn folder_move_is_owed(
        &mut self,
        app: &DaemonApp,
        state_db: &mut DurableStateDb,
        env: &ExecutionEnv<'_>,
        intent: &DurableIntentRecord,
        plan: &TransferPlan,
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        let Some(local_root) = env.local_root else {
            return Ok(false);
        };
        if !matches!(
            intent.kind,
            PendingIntentKind::Upload | PendingIntentKind::Rename
        ) || intent.remote_path.is_some()
            || !env.sync_mode.allows_local_to_remote()
            || !app.provider().capabilities().supports_server_side_move
        {
            return Ok(false);
        }
        // Another file of the folder found the rename already. The file
        // waits only for a move that an intent can make: a record whose
        // names the cloud cannot hold is no reason to wait.
        if owed_move_to_make(state_db, local_root, &plan.local_path).is_some() {
            return Ok(true);
        }
        // The planner of `two-way` saw an object at the path: the cloud
        // has the new name already, and a move to it would be refused.
        if env.sync_mode == vapor_shared::SyncMode::TwoWay
            && plan.precondition != RemotePrecondition::Absent
        {
            return Ok(false);
        }
        let (Some(content_hash), Some((size_bytes, _))) =
            (plan.content_hash.as_deref(), plan.hashed_local_state)
        else {
            return Ok(false);
        };
        if state_db.sync_index(&plan.local_path)?.is_some() {
            return Ok(false);
        }
        let left_out = |folder: &Path| folder_is_out_of_sync(env, folder);
        let found = match crate::remote_move::folder_renamed_on_this_device(
            state_db,
            local_root,
            &plan.local_path,
            content_hash,
            size_bytes,
            &left_out,
            &mut self.folder_pairs,
        )? {
            Some(pair) => Some(pair),
            // A new file pairs nothing by its content. Sent first, it
            // would make the folder in the cloud, and the move of the
            // folder to that name would be refused.
            None => crate::remote_move::folder_moved_to_a_place_of_new_files(
                state_db,
                local_root,
                &plan.local_path,
                &left_out,
                &mut self.folder_pairs,
            )?,
        };
        let Some((old, new)) = found else {
            return Ok(false);
        };
        owe_the_move_of_a_renamed_folder(state_db, local_root, &old, &new, now)
    }

    fn resolve_provider_failure(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        intent: &DurableIntentRecord,
        error: ProviderError,
        now: SystemTime,
        report: &mut StagedExecutorReport,
    ) -> Result<(), StateDbError> {
        if error.kind == vapor_shared::ProviderErrorKind::CloudRootUnavailable {
            report.cloud_root_unavailable += 1;
        }
        if error.kind == vapor_shared::ProviderErrorKind::StorageFull {
            if gives_way_to_a_queued_twin(state_db, intent, report)? {
                return Ok(());
            }
            // Nothing is wrong with the file, and no retry helps until
            // someone frees space: the upload waits with no attempt
            // spent, and comes back on its own.
            if report.cloud_storage_full.is_none() {
                report.cloud_storage_full = Some(error.message.clone());
            }
            state_db.requeue_leased(
                intent.id,
                now + Duration::from_secs(constants::engine::CLOUD_FULL_RETRY_SECONDS),
                Some(&format!(
                    "{}{}",
                    constants::engine::CLOUD_FULL_WAIT_PREFIX,
                    vapor_shared::logging::sanitize_diagnostic_text(&error.message)
                )),
            )?;
            report.retried += 1;
            return Ok(());
        }
        if error.kind == vapor_shared::ProviderErrorKind::SourceChanged {
            wait_for_the_file_to_stay(state_db, intent, &error.message, now)?;
            report.retried += 1;
            return Ok(());
        }
        let failure = error.kind.retry_classification();
        self.resolve_failure(app, state_db, intent, failure, &error.message, now, report)
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_failure(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        intent: &DurableIntentRecord,
        failure: RetryFailureKind,
        message: &str,
        now: SystemTime,
        report: &mut StagedExecutorReport,
    ) -> Result<(), StateDbError> {
        match failure {
            // The provider refused the sign-in. No retry fixes that and
            // the intent did not cause it: the runtime holds the profile
            // until the user signs in again, and the intent goes back to
            // the queue without spending an attempt.
            RetryFailureKind::Authentication => {
                if report.authentication_required.is_none() {
                    report.authentication_required = Some(message.to_string());
                }
                if !state_db.requeue_leased(intent.id, now, Some(message))? {
                    crate::logging::warning(
                        "Durable intent was not leased when its sign-in failed; dropping it",
                        &[("intent_id", intent.id.to_string())],
                    );
                }
                report.retried += 1;
            }
            // Retry budget exhausted: finalize as a permanent failure
            // rather than calling schedule_retry (which refuses past the
            // cap) and letting the stale-lease sweep re-pend it forever.
            RetryFailureKind::Transient | RetryFailureKind::RateLimited { .. }
                if intent.attempt_count >= constants::state::MAX_ATTEMPT_COUNT =>
            {
                let message = format!(
                    "{message} (retry budget exhausted after {} attempts)",
                    intent.attempt_count
                );
                app.finalize_failure(
                    state_db,
                    intent.id,
                    RetryFailureKind::Permanent,
                    &message,
                    now,
                )?;
                end_of_a_deletion(state_db, intent)?;
                note_download_ended(intent, report);
                report.failed += 1;
                crate::logging::error(
                    "Intent failed terminally after exhausting its retry budget",
                    &[
                        ("intent_id", intent.id.to_string()),
                        ("path", intent.path.display().to_string()),
                        ("attempts", intent.attempt_count.to_string()),
                    ],
                );
            }
            RetryFailureKind::Transient | RetryFailureKind::RateLimited { .. } => {
                app.schedule_retry(state_db, intent.id, failure, message, now)?;
                report.retried += 1;
                if intent.attempt_count + 1 == constants::state::BLOCKED_AFTER_ATTEMPTS
                    && let Some(folder) = intent.path.parent()
                {
                    // The same failure, several times: the file is
                    // blocked. One comparison of its folder, with both
                    // listings, finds what an intent alone cannot see
                    // (a name that is a folder on the other side, a
                    // file that is gone), and asks the user when it is
                    // a question.
                    state_db.enqueue_intents_coalesced(
                        &[(
                            folder.to_path_buf(),
                            PendingIntentKind::ReconcileSubtree,
                            now,
                        )],
                        crate::safeguards::IntentSource::ReconcileBacklog,
                    )?;
                }
            }
            RetryFailureKind::Permanent => {
                app.finalize_failure(state_db, intent.id, failure, message, now)?;
                end_of_a_deletion(state_db, intent)?;
                note_download_ended(intent, report);
                report.failed += 1;
                crate::logging::error(
                    "Intent failed terminally",
                    &[
                        ("intent_id", intent.id.to_string()),
                        ("path", intent.path.display().to_string()),
                        ("failure", failure.label().to_string()),
                        ("error", message.to_string()),
                    ],
                );
            }
        }
        Ok(())
    }

    /// How many intents the runtime may lease for this executor now:
    /// no more than it has room for, and no more than it has places to
    /// plan them.
    pub fn admission_capacity(&self, app: &DaemonApp) -> usize {
        let workgate = app.workgate_snapshot();
        let lanes = small_lanes_open(app);
        let planner = if self.a_probe_waits() {
            0
        } else {
            workgate.available_planner_workers()
        };
        let places = planner
            + if lanes {
                app.available_small_probes()
            } else {
                0
            };
        max_in_flight_items(workgate, lanes)
            .saturating_sub(self.active.len())
            .min(places)
    }

    /// Whether a probe waits for a planner place. While one does, a
    /// new plan takes no planner place.
    fn a_probe_waits(&self) -> bool {
        self.active
            .values()
            .any(|execution| matches!(execution.stage, ActiveStage::WaitingForProbePlace { .. }))
    }

    /// Drops every in-flight execution: it releases the shared-workgate
    /// permit, aborts any transfer session (held here or running on a
    /// provider-job worker), and removes the payload that a download
    /// staged. The leased durable rows stay leased and are recovered by
    /// the stale-lease sweep. A suspended or aborted profile thus leaks
    /// no daemon-wide concurrency slot to healthy profiles, and leaves
    /// no copy of a file in the user's folder.
    pub fn abort_all(&mut self, app: &mut DaemonApp) {
        // Invalidate in-flight jobs: workers abort their sessions at the
        // next step boundary and the stale outcomes are dropped by the
        // pool's generation filter.
        self.jobs.abort_in_flight();
        for job in self.jobs.harvest() {
            abort_outcome_session(job.outcome);
        }
        match self.owed_transfer.take() {
            Some(OwedTransfer::Running { permit }) => {
                app.release_work(permit);
            }
            Some(OwedTransfer::Held {
                permit,
                mut session,
                ..
            }) => {
                session.abort();
                app.release_work(permit);
            }
            None => {}
        }
        let active = std::mem::take(&mut self.active);
        self.active_paths.clear();
        self.respells_running.clear();
        for (_id, execution) in active {
            match execution.stage {
                ActiveStage::Planner { permit }
                | ActiveStage::PlannerProbe { permit, .. }
                | ActiveStage::WaitingForProbePlace { lane: permit, .. }
                | ActiveStage::HashRunning { permit, .. }
                | ActiveStage::HashHeld { permit, .. }
                | ActiveStage::UploadPreflight { permit, .. }
                | ActiveStage::UploadRunning { permit, .. }
                | ActiveStage::MoveRunning { permit, .. }
                | ActiveStage::RespellRunning { permit, .. } => {
                    app.release_work(permit);
                }
                ActiveStage::UploadHeld {
                    permit,
                    mut session,
                    ..
                }
                | ActiveStage::DownloadHeld {
                    permit,
                    held: HeldDownload::Transfer { mut session, .. },
                    ..
                } => {
                    session.abort();
                    app.release_work(permit);
                }
                // A download that moved its last byte, or whose landing
                // waits for its read, has no session that would remove the
                // staged payload, a full copy of the file in the user's
                // folder: it goes here. A session that still runs writes
                // through the file it holds open, and aborts at its next
                // step.
                ActiveStage::DownloadRunning { permit, plan }
                | ActiveStage::DownloadHeld {
                    permit,
                    plan,
                    held: HeldDownload::Landing { .. },
                } => {
                    discard_staged_payload(&plan);
                    app.release_work(permit);
                }
                // Waiting stages hold a plan but no permit.
                ActiveStage::WaitingForHash { .. }
                | ActiveStage::WaitingForUpload { .. }
                | ActiveStage::DiscardRunning { .. }
                | ActiveStage::WaitingForDownload { .. } => {}
            }
        }
    }
}

impl Default for StagedExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl ActiveExecution {
    fn stage_name(&self) -> ExecutionStage {
        match self.stage {
            ActiveStage::Planner { .. }
            | ActiveStage::PlannerProbe { .. }
            | ActiveStage::WaitingForProbePlace { .. }
            | ActiveStage::RespellRunning { .. }
            | ActiveStage::DiscardRunning { .. } => ExecutionStage::Planner,
            ActiveStage::WaitingForHash { .. } => ExecutionStage::WaitingForHash,
            ActiveStage::HashRunning { .. } | ActiveStage::HashHeld { .. } => ExecutionStage::Hash,
            ActiveStage::WaitingForUpload { .. } | ActiveStage::UploadPreflight { .. } => {
                ExecutionStage::WaitingForUpload
            }
            ActiveStage::UploadRunning { .. }
            | ActiveStage::MoveRunning { .. }
            | ActiveStage::UploadHeld { .. } => ExecutionStage::Upload,
            ActiveStage::WaitingForDownload { .. } => ExecutionStage::WaitingForDownload,
            ActiveStage::DownloadRunning { .. } | ActiveStage::DownloadHeld { .. } => {
                ExecutionStage::Download
            }
        }
    }
}

/// Whether small work has lanes of its own: the provider commits the
/// transfers of a moment together, so many small ones cost the device
/// about what one costs, or it paces the lanes by the rate-limit
/// answers of its account ([`DaemonApp::small_lane_width`]).
fn small_lanes_open(app: &DaemonApp) -> bool {
    let capabilities = app.provider().capabilities();
    capabilities.small_transfers_share_a_commit || capabilities.paced_small_lanes
}

/// Whether the job that gave `outcome` sent requests to the cloud and
/// ended: the paced lanes grow from these. A transfer that is held
/// goes on later, and counts when it ends.
fn a_job_that_sent_requests_ended(outcome: &ProviderJobOutcome) -> bool {
    matches!(
        outcome,
        ProviderJobOutcome::Probe(_)
            | ProviderJobOutcome::RemoteDelete(_)
            | ProviderJobOutcome::Move(_)
            | ProviderJobOutcome::MoveMadeEarlier { .. }
            | ProviderJobOutcome::MoveSourceMissing { .. }
            | ProviderJobOutcome::TransferCompleted { .. }
            | ProviderJobOutcome::LandingHeld { .. }
            | ProviderJobOutcome::DownloadSourceMissing { .. }
            | ProviderJobOutcome::TransferFailed { .. }
    )
}

/// Whether the hashes of small files have a lane: only where the
/// transfers share a commit. A paced lane is for work that sends
/// requests, and a hash sends none.
fn small_hashes_open(app: &DaemonApp) -> bool {
    app.provider().capabilities().small_transfers_share_a_commit
}

/// A place to plan an intent: where small work has lanes, a place in
/// the lane of probes, else a planner place when `planner_place` allows
/// one. Which probe a plan needs is known once it is made, and a probe
/// that reads content waits in the lane for a planner place
/// ([`StagedExecutor::send_waiting_probes`]). The lane comes first, so
/// the planner places stay free for those probes and for a scan.
fn acquire_planning_place(
    app: &mut DaemonApp,
    planner_place: bool,
) -> Option<crate::workgate::WorkPermit> {
    if small_lanes_open(app)
        && let Ok(permit) = app.try_acquire_work(WorkClass::SmallProbe)
    {
        return Some(permit);
    }
    if !planner_place {
        return None;
    }
    app.try_acquire_work(WorkClass::Planner).ok()
}

/// A probe that reads no content: no hash, no listing of a folder, no
/// hash of a local file. It costs one look at an entry whatever its
/// size, so it may go in the lane of small work.
fn probe_reads_no_content(request: &ProbeRequest) -> bool {
    matches!(request.hash, ProbeHash::Never)
        && !request.want_subtree_listing
        && request.local_hashes_if_absent.is_none()
}

/// A permit for a hash. A small file, where small hashes have a lane
/// ([`small_hashes_open`]), takes a place in it; when the lane is full
/// or closed it takes a hash place like any other.
fn acquire_hash(
    app: &mut DaemonApp,
    small: bool,
) -> Result<crate::workgate::WorkPermit, crate::workgate::WorkPermitDenied> {
    if small
        && small_hashes_open(app)
        && let Ok(permit) = app.try_acquire_work(WorkClass::SmallHash)
    {
        return Ok(permit);
    }
    app.try_acquire_work(WorkClass::Hash)
}

/// A permit for a transfer. A small one, where small work has lanes
/// ([`small_lanes_open`]), takes a place in the lane of small
/// transfers; when the lane is full or closed it takes a transfer slot
/// like any other.
fn acquire_transfer(
    app: &mut DaemonApp,
    class: WorkClass,
    small: bool,
) -> Result<crate::workgate::WorkPermit, crate::workgate::WorkPermitDenied> {
    if small && small_lanes_open(app) {
        let lane = match class {
            WorkClass::Download => WorkClass::SmallDownload,
            _ => WorkClass::SmallUpload,
        };
        if let Ok(permit) = app.try_acquire_work(lane) {
            return Ok(permit);
        }
    }
    app.try_acquire_work(class)
}

/// How long an intent waits for the move that another intent carries
/// to the cloud for the folder it is in.
const RESPELL_WAIT: Duration = Duration::from_secs(1);

/// The respelling that `path` shows: the index holds a row for another
/// spelling of it, or rows under another spelling of it, and that
/// other spelling is not on this device. The entry of the first name
/// where the two differ is the one that was renamed.
fn respelling_of(state_db: &DurableStateDb, path: &Path) -> Option<Respelling> {
    let other = state_db
        .sync_index_row_spelled_otherwise(path)
        .ok()
        .flatten()?;
    let (mut old, mut new) = (PathBuf::new(), PathBuf::new());
    let mut differ = false;
    for (theirs, ours) in other.components().zip(path.components()) {
        old.push(theirs);
        new.push(ours);
        if theirs != ours {
            differ = true;
            break;
        }
    }
    // A spelling is a rename only where the volume folds names. Where
    // it does not, `Notes` and `notes` are two folders: one that is
    // gone and one that is new, and each is synced as what it is.
    let folds = new
        .parent()
        .is_some_and(crate::name_collision::folds_case_at);
    (differ && folds && !crate::name_collision::exactly_present(&old)).then_some(Respelling {
        old,
        new,
        owed_from: None,
    })
}

/// The key of a path in work. Every spelling of a name has the same
/// key, so a volume that folds names never has two intents in work on
/// one file: each would record its outcome by its own spelling, and
/// the second one to land would find the first as a change that it did
/// not make. On a volume that keeps the spellings apart they are two
/// files, which go one after the other.
fn path_in_work_key(path: &Path) -> String {
    crate::name_collision::fold(&path.to_string_lossy())
}

/// Whether `path` is `name`, lies under it, or is a folder above it.
fn is_at_under_or_above(path: &Path, name: &Path) -> bool {
    path.starts_with(name) || name.starts_with(path)
}

/// The move that the cloud is owed for `path`: a row of `name_carries`
/// for the path, or for a folder above it.
///
/// A folder that only this device renamed has its cloud object, and
/// its index rows, under the old name until the move is made. A path
/// under that old name is owed the same move: what an intent would
/// find there now is not what it finds afterwards. So an intent under
/// either name makes the move, whichever is planned first. With the
/// move left to the intents under the new name, a long queue of
/// deletions under the old one could keep them from their turn.
fn owed_cloud_move(state_db: &DurableStateDb, path: &Path) -> Option<Respelling> {
    state_db
        .name_carries()
        .ok()?
        .into_iter()
        .map(|carry| Respelling {
            old: carry.rows_at,
            new: carry.new,
            owed_from: Some(carry.cloud_at),
        })
        .find(|owed| {
            path.starts_with(&owed.new)
                || (owed.only_this_device_renamed() && path.starts_with(&owed.old))
        })
}

/// Whether `respelling` is still the move that the cloud is owed: the
/// record of an owed move is still the same, or, for other capitals,
/// no record is there and the index still holds the old spelling. A
/// read that fails says no.
fn move_is_still_owed(state_db: &DurableStateDb, respelling: &Respelling) -> bool {
    match &respelling.owed_from {
        Some(cloud_at) => state_db.name_carries().is_ok_and(|carries| {
            carries.iter().any(|carry| {
                carry.new == respelling.new
                    && carry.rows_at == respelling.old
                    && carry.cloud_at == *cloud_at
            })
        }),
        None => {
            owed_cloud_move(state_db, &respelling.new).is_none()
                && respelling_of(state_db, &respelling.new).as_ref() == Some(respelling)
        }
    }
}

/// The move that the cloud is owed for `path`, with the two cloud paths
/// of the request that makes it. `None` also when one of the two is a
/// path that the cloud cannot hold: no intent can make that move, and
/// none waits for it.
fn owed_move_to_make(
    state_db: &DurableStateDb,
    local_root: &Path,
    path: &Path,
) -> Option<(Respelling, RemotePath, RemotePath)> {
    let owed = owed_cloud_move(state_db, path)?;
    let from = RemotePath::from_local(local_root, owed.owed_from.as_deref()?)?;
    let to = RemotePath::from_local(local_root, &owed.new)?;
    Some((owed, from, to))
}

/// Records that the cloud is owed one move of the folder that this
/// device holds as `new` and the index as `old`. `false` when no record
/// is made ([`crate::remote_move::owe_cloud_move`] says when).
fn owe_the_move_of_a_renamed_folder(
    state_db: &mut DurableStateDb,
    local_root: &Path,
    old: &Path,
    new: &Path,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let owed = crate::state_db::NameCarry {
        new: new.to_path_buf(),
        rows_at: old.to_path_buf(),
        cloud_at: old.to_path_buf(),
    };
    if !crate::remote_move::owe_cloud_move(state_db, local_root, owed, None, now)? {
        return Ok(false);
    }
    crate::logging::info(
        "A folder was renamed on this device; the cloud folder is moved to the new name",
        &[
            ("from", old.display().to_string()),
            ("to", new.display().to_string()),
        ],
    );
    Ok(true)
}

/// Whether `path` is at or under the place of a cloud object that is
/// about to move to the name this device has for it. An intent for
/// such a path waits a moment: what it would do there (a download into
/// a folder that this device holds under another name) is settled by
/// the comparison that follows the move.
fn cloud_place_is_about_to_move(
    state_db: &DurableStateDb,
    env: &ExecutionEnv<'_>,
    app: &DaemonApp,
    intent: &DurableIntentRecord,
) -> bool {
    intent.kind != PendingIntentKind::ReconcileSubtree
        && intent.tries() < constants::engine::MOVE_SETTLE_MAX_DEFERRALS
        && env.sync_mode.allows_local_to_remote()
        && app.provider().capabilities().supports_server_side_move
        && state_db.name_carries().is_ok_and(|carries| {
            carries.iter().any(|carry| {
                carry.cloud_at != carry.new
                    && intent.path.starts_with(&carry.cloud_at)
                    && !intent.path.starts_with(&carry.new)
            })
        })
}

/// What the sync index holds for the cloud object that `respelling`
/// moves: the id of the file or the folder, or, for a folder that has
/// no id there, the ids of its first files at their cloud paths. A file
/// that this device holds under another name than its cloud name has
/// no cloud path under its own name, so it is left out.
///
/// `after_the_feed`: the feed was read after a look at these files
/// refused the move. A file whose removal from the cloud it reported
/// is left out then: the removal reaches this device after the move.
/// The files left must be the share of them that the pairing of a
/// renamed folder asks to be unchanged: with fewer, the files say too
/// little about which folder is under the old name, and the answer is
/// `None`, a refusal.
fn what_the_index_holds_for(
    state_db: &DurableStateDb,
    env: &ExecutionEnv<'_>,
    respelling: &Respelling,
    after_the_feed: bool,
) -> Result<Option<MoveSource>, StateDbError> {
    let rows_at = &respelling.old;
    if let Some(row) = state_db.sync_index(rows_at)? {
        return Ok(Some(row.remote_id.map_or(MoveSource::NoId, MoveSource::Id)));
    }
    if let Some(id) = state_db.synced_folder_id(rows_at)? {
        return Ok(Some(MoveSource::Id(id)));
    }
    let cloud_at = respelling.owed_from.as_deref().unwrap_or(rows_at);
    let mut files: Vec<(RemotePath, String)> = Vec::new();
    let mut looked_at = 0;
    for row in state_db
        .sync_index_first_rows_under(rows_at, constants::engine::SAME_FOLDER_EVIDENCE_ENTRIES)?
    {
        if state_db.alias_remote_for_local(&row.path)?.is_some() {
            continue;
        }
        let Some(id) = row.remote_id else {
            continue;
        };
        let Ok(under) = row.path.strip_prefix(rows_at) else {
            continue;
        };
        let at_the_cloud_path = cloud_at.join(under);
        looked_at += 1;
        if after_the_feed {
            let mut removed_in_the_cloud = false;
            for path in [&row.path, &at_the_cloud_path] {
                removed_in_the_cloud |= state_db
                    .queued_kinds_at(path)?
                    .contains(&PendingIntentKind::ApplyRemoteDelete);
            }
            if removed_in_the_cloud {
                continue;
            }
        }
        if let Some(path) = env
            .local_root
            .and_then(|root| RemotePath::from_local(root, &at_the_cloud_path))
        {
            files.push((path, id));
        }
    }
    if files.len() < crate::remote_move::unchanged_rows_needed(looked_at) {
        return Ok(None);
    }
    Ok(Some(if files.is_empty() {
        MoveSource::NoId
    } else {
        MoveSource::Files(files)
    }))
}

/// Whether the folder of a move that only this device made is still
/// what the pairing saw: nothing is on this device under the old name,
/// and the folder under the new name is new to the index and holds
/// what the index rows of the old name describe. Asked one time, when
/// the move is about to be sent.
fn folder_is_still_the_renamed_one(
    state_db: &DurableStateDb,
    respelling: &Respelling,
) -> Result<bool, StateDbError> {
    Ok(fs::symlink_metadata(&respelling.old).is_err()
        && crate::remote_move::holds_what_the_index_describes(
            state_db,
            &respelling.new,
            &respelling.old,
            true,
        )?)
}

/// A rename that changed only the spelling of a name on this device,
/// found by the intent that is about to be planned, with the two cloud
/// paths of the move that carries it. While the index holds the rows
/// under the old spelling, no intent for the new one has a row to be
/// decided by: an edit would upload as a new file, a deletion would
/// find nothing to delete, and a change from the cloud would download
/// over the local file. So the rename goes first, as one move of the
/// file or the folder, and the rows follow it.
///
/// Only where local changes go to the cloud, and only on a backend
/// that can move an object. `None` for a path whose own row is there.
fn respelling_to_carry(
    app: &DaemonApp,
    state_db: &DurableStateDb,
    env: &mut ExecutionEnv<'_>,
    intent: &DurableIntentRecord,
    path_here: &PathOnThisDevice<'_>,
) -> Option<(Respelling, RemotePath, RemotePath)> {
    let local_root = env.local_root?;
    if intent.kind == PendingIntentKind::ReconcileSubtree
        || intent.remote_path.is_some()
        || !env.sync_mode.allows_local_to_remote()
        || !app.provider().capabilities().supports_server_side_move
        || !intent.path.starts_with(local_root)
    {
        return None;
    }
    // The intent may name the entry by the spelling it had.
    let stored = match path_here.spelling() {
        crate::name_collision::LocalSpelling::Other(stored) => stored.clone(),
        _ => intent.path.clone(),
    };
    // A move that the cloud is owed goes before everything else at the
    // path, also when the path has a row of its own: the row is right,
    // and the cloud object is somewhere else.
    if owed_cloud_move(state_db, &stored).is_some() {
        return owed_move_to_make(state_db, local_root, &stored);
    }
    if state_db.sync_index(&stored).ok()?.is_some() {
        return None;
    }
    let respelling = stored
        .parent()
        .and_then(|folder| {
            env.move_hints
                .folder_respelling(state_db, local_root, folder)
        })
        .or_else(|| respelling_of(state_db, &stored))?;
    let from = RemotePath::from_local(local_root, &respelling.old)?;
    let to = RemotePath::from_local(local_root, &respelling.new)?;
    Some((respelling, from, to))
}

/// The cloud holds the entry under its new spelling: the index rows
/// follow, the file's row takes the op-id the move wrote, and what the
/// feed says about the move is this daemon's own change.
///
/// `true` when the comparison of the folder that this queues does the
/// work of the uploads under it: they were withdrawn.
fn finish_respelling(
    env: &mut ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    respelling: &Respelling,
    to: &RemotePath,
    op_id: &str,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let mut comparison_replaces_uploads = false;
    state_db.rekey_sync_index_under(&respelling.old, &respelling.new)?;
    state_db.rekey_sync_index(&respelling.old, &respelling.new)?;
    crate::type_mismatch::after_rows_moved(state_db, &respelling.old, &respelling.new)?;
    if respelling.owed_from.is_some() {
        state_db.remove_name_carry(&respelling.new)?;
        // The two sides are under one name again. What changed inside
        // while the names differed is found by a comparison now, and
        // not at the next scan of everything: the folder is walked,
        // and a file gets the comparison of an upload. In `two-way`
        // that comparison sends what this device changed, fetches what
        // the cloud changed, and moves no bytes for a file that both
        // sides left as it was. In `push-only` it puts back what the
        // cloud changed and moves no bytes for a file that the cloud
        // holds as this device does.
        let follow_up = match fs::symlink_metadata(&respelling.new) {
            Ok(metadata) if metadata.is_dir() => Some(PendingIntentKind::ReconcileSubtree),
            Ok(metadata) if metadata.is_file() && env.sync_mode.allows_local_to_remote() => {
                Some(PendingIntentKind::Upload)
            }
            _ => None,
        };
        if let Some(kind) = follow_up {
            state_db.enqueue_intents_coalesced(
                &[(respelling.new.clone(), kind, now)],
                crate::safeguards::IntentSource::Fresh,
            )?;
        }
        if respelling.only_this_device_renamed()
            && follow_up == Some(PendingIntentKind::ReconcileSubtree)
        {
            // The rename reached the queue file by file: a deletion
            // for each path under the old name, and an upload for each
            // file under the new one. The cloud has nothing under the
            // old name now, and the comparison of the folder, queued
            // above in the same write, finds what differs under the
            // new one. What still waits is withdrawn, so a folder of
            // many files costs one move and its listings, and not one
            // request for each file.
            let deletions = crate::type_mismatch::withdraw_deletions_after_a_move(
                state_db,
                &respelling.old,
                true,
            )?;
            let uploads = state_db.withdraw_waiting_uploads_under(&respelling.new)?;
            comparison_replaces_uploads = true;
            crate::logging::debug(
                "Withdrew the intents that the move of a folder made needless",
                &[
                    ("folder", respelling.new.display().to_string()),
                    ("deletions", deletions.to_string()),
                    ("uploads", uploads.to_string()),
                ],
            );
        }
    }
    let cloud_was_at = respelling.owed_from.as_ref().unwrap_or(&respelling.old);
    if let Some(from) = env
        .local_root
        .and_then(|root| RemotePath::from_local(root, cloud_was_at))
    {
        state_db.rekey_name_aliases_under(
            &respelling.old,
            &respelling.new,
            from.as_str(),
            to.as_str(),
        )?;
        env.remote_echoes.record_delete(from.as_str(), now);
    }
    if let Some(row) = state_db.sync_index(&respelling.new)? {
        if let Some(remote_modified_at) = row.remote_modified_at {
            state_db.set_sync_index_remote_state(&respelling.new, remote_modified_at, op_id)?;
        }
        env.remote_echoes.record_write(
            to.as_str(),
            Some(op_id.to_string()),
            known_hash(&row.content_hash).map(str::to_string),
            Some(row.size_bytes),
            row.remote_modified_at,
            now,
        );
    }
    crate::logging::info(
        "Moved the cloud object to the name that this device has for it",
        &[
            ("from", cloud_was_at.display().to_string()),
            ("to", respelling.new.display().to_string()),
        ],
    );
    Ok(comparison_replaces_uploads)
}

/// The cloud has nothing under the old spelling, or has something
/// under the new one already: the rows of the old spelling describe
/// no object that can be found. They go, so every path under the new
/// spelling is compared as a path that never synced, which keeps the
/// data of both sides, and the walk of the folder settles the names.
fn abandon_respelling(
    state_db: &mut DurableStateDb,
    respelling: &Respelling,
    error: &ProviderError,
    now: SystemTime,
) -> Result<(), StateDbError> {
    if respelling.owed_from.is_some() {
        state_db.remove_name_carry(&respelling.new)?;
    }
    // Rows under the path of this device describe what this device
    // holds: they stay, and the comparison reads the cloud against
    // them.
    let forgotten = if respelling.old == respelling.new {
        0
    } else {
        state_db.remove_sync_index_tree(&respelling.old)?
    };
    if let Some(folder) = respelling.new.parent() {
        state_db.enqueue_intents_coalesced(
            &[(
                folder.to_path_buf(),
                PendingIntentKind::ReconcileSubtree,
                now,
            )],
            crate::safeguards::IntentSource::Fresh,
        )?;
    }
    crate::logging::info(
        "A name of this device could not be carried to the cloud as a move; comparing the folder instead",
        &[
            ("from", respelling.old.display().to_string()),
            ("to", respelling.new.display().to_string()),
            ("rows_forgotten", forgotten.to_string()),
            ("error", error.message.clone()),
        ],
    );
    Ok(())
}

const ON_ANOTHER_VOLUME: &str = "the path is on another volume than the sync root";

const AN_ANSWER_THAT_NO_LONGER_HOLDS: &str = "the question about the name is open again; the answer that queued the deletion no longer holds";

/// What the planner reads of the path of one intent on this device:
/// whether a disk keeps it out of sync, and the spelling under which
/// the entry is stored. Each costs calls to the OS on the tick thread,
/// so each is read once for the whole planning of the intent.
struct PathOnThisDevice<'a> {
    path: &'a Path,
    outside: bool,
    spelling: std::cell::OnceCell<crate::name_collision::LocalSpelling>,
}

impl<'a> PathOnThisDevice<'a> {
    fn read(env: &ExecutionEnv<'_>, path: &'a Path) -> Self {
        Self {
            path,
            outside: is_on_another_volume(env, path),
            spelling: std::cell::OnceCell::new(),
        }
    }

    /// Read at the first question: the planning of some intents never
    /// asks.
    fn spelling(&self) -> &crate::name_collision::LocalSpelling {
        self.spelling
            .get_or_init(|| crate::name_collision::local_spelling(self.path))
    }
}

/// Whether `path` is on a disk that is mounted inside the local root.
/// Such a path syncs in no direction.
fn is_on_another_volume(env: &ExecutionEnv<'_>, path: &Path) -> bool {
    env.volumes
        .is_some_and(|volumes| volumes.look().path_is_outside(path))
}

/// Whether an ignore rule hides the folder `folder`, or a disk that is
/// mounted inside the local root holds it. Such a folder takes part in
/// no move of a folder in the cloud.
fn folder_is_out_of_sync(env: &ExecutionEnv<'_>, folder: &Path) -> bool {
    is_on_another_volume(env, folder)
        || env
            .path_filter
            .is_some_and(|filter| filter.should_ignore_kind(folder, true))
}

/// Plans one leased intent into its execution route. Cheap by design:
/// a stat, a path derivation, an op-id allocation, and sync-index
/// reads, never a provider call. When the decision needs remote
/// facts it returns [`PlanOutcome::Probe`] and the matching
/// continuation resumes once the probe job completes.
fn plan_intent(
    env: &mut ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    intent: &DurableIntentRecord,
    path_here: &PathOnThisDevice<'_>,
    now: SystemTime,
) -> PlanOutcome {
    let Some(local_root) = env.local_root else {
        return PlanOutcome::Fail {
            failure: RetryFailureKind::Permanent,
            message: "no local root configured".to_string(),
        };
    };
    // The cloud gave a folder above this path other capitals, and its
    // rename here waits for other work under it. A cloud that matches
    // names exactly has nothing at this path until then: the work waits
    // for the rename, and asks the cloud nothing.
    if let Some(delay) = env.spelling_waits.hold(&intent.path, now) {
        return PlanOutcome::Hold {
            delay,
            reason: constants::engine::SPELLING_WAIT_REASON,
        };
    }
    // The cloud object of a local file normally lives at the mirror of
    // its path. An intent that names its remote path explicitly (a
    // download from a colliding name), or a local file that is the
    // alias of a colliding remote name, points elsewhere.
    let aliased = match intent.remote_path.clone() {
        Some(text) => Some(text),
        None => match state_db.alias_remote_for_local(&intent.path) {
            Ok(alias) => alias,
            Err(error) => {
                return PlanOutcome::Fail {
                    failure: RetryFailureKind::Transient,
                    message: format!("cannot read the name aliases: {error}"),
                };
            }
        },
    };
    let remote_path = match aliased {
        Some(text) => match RemotePath::new(text) {
            Ok(path) => path,
            Err(error) => {
                return PlanOutcome::Fail {
                    failure: RetryFailureKind::Permanent,
                    message: format!("intent names an invalid remote path: {error}"),
                };
            }
        },
        None => match RemotePath::from_local(local_root, &intent.path) {
            Some(path) => path,
            // Inside the root, and still no remote path: a name the path
            // model refuses. That is not a failure of the file, and no
            // retry changes it.
            None if intent
                .path
                .strip_prefix(local_root)
                .is_ok_and(|relative| relative.to_string_lossy().contains('\\')) =>
            {
                return PlanOutcome::Unsyncable(crate::unsyncable::UnsyncableName::backslash(
                    &intent.path,
                ));
            }
            None => {
                return PlanOutcome::Fail {
                    failure: RetryFailureKind::Permanent,
                    message: format!(
                        "intent path {} is not inside the local sync root",
                        intent.path.display()
                    ),
                };
            }
        },
    };
    let op_id = allocate_op_id(env, intent, now);

    // A path on a disk that is mounted inside the root syncs in no
    // direction. An index row for it would read as a deletion on this
    // device the day the disk is away.
    if matches!(
        intent.kind,
        PendingIntentKind::Upload
            | PendingIntentKind::Rename
            | PendingIntentKind::Delete
            | PendingIntentKind::Download
            | PendingIntentKind::ApplyRemoteDelete
    ) && path_here.outside
    {
        return PlanOutcome::Noop(ON_ANOTHER_VOLUME);
    }

    // Direction gates: a one-way mode drops intents of
    // the gated direction as logged no-ops. This also absorbs stale
    // intents that were durably enqueued before a mode change.
    if matches!(
        intent.kind,
        PendingIntentKind::Upload | PendingIntentKind::Rename | PendingIntentKind::Delete
    ) && !env.sync_mode.allows_local_to_remote()
    {
        return PlanOutcome::Noop("local-to-remote propagation is gated off in pull-only mode");
    }
    if matches!(
        intent.kind,
        PendingIntentKind::Download | PendingIntentKind::ApplyRemoteDelete
    ) && !env.sync_mode.allows_remote_to_local()
    {
        return PlanOutcome::Noop("remote-to-local propagation is gated off in push-only mode");
    }

    match intent.kind {
        PendingIntentKind::Upload | PendingIntentKind::Rename => {
            if let crate::name_collision::LocalSpelling::Other(_) = path_here.spelling() {
                // The file is stored under another spelling now; that
                // name has its own intent. Uploading through this one
                // would write the old name back to the cloud.
                return PlanOutcome::Noop("local file is stored under another spelling now");
            }
            match fs::symlink_metadata(&intent.path) {
                Ok(metadata) if metadata.is_dir() => {
                    PlanOutcome::Noop("directories materialize through their children")
                }
                Ok(metadata) if !metadata.is_file() => {
                    // Symlinks, FIFOs, sockets, device nodes. Must be
                    // refused at planning: opening a FIFO for hashing
                    // blocks until a writer appears, and the intent
                    // otherwise sits in the queue forever (observed as
                    // a permanently-WaitingForHash row).
                    PlanOutcome::Noop("symlinks and special files are outside the sync contract")
                }
                Ok(_) => match a_question_above(state_db, local_root, &intent.path) {
                    Ok(false) => plan_upload(env, state_db, intent, remote_path, op_id),
                    // The user is asked about a folder here that has a
                    // file in the cloud: nothing goes up under it until
                    // the answer, which walks the folder again.
                    Ok(true) => PlanOutcome::Noop(WAITS_FOR_THE_ANSWER_ABOVE),
                    Err(error) => PlanOutcome::Fail {
                        failure: RetryFailureKind::Transient,
                        message: format!("cannot read the open questions: {error}"),
                    },
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    PlanOutcome::Noop("local file vanished before upload")
                }
                Err(error) => PlanOutcome::Fail {
                    failure: RetryFailureKind::Transient,
                    message: format!("cannot stat local file: {error}"),
                },
            }
        }
        PendingIntentKind::Delete => plan_delete(env, state_db, intent, remote_path, op_id, now),
        PendingIntentKind::Download => {
            if let Err(reason) = verify_within_local_root(local_root, &intent.path) {
                return PlanOutcome::Fail {
                    failure: RetryFailureKind::Permanent,
                    message: reason,
                };
            }
            if let Some(file) = a_file_above(local_root, &intent.path) {
                return wait_for_the_file_above(
                    state_db,
                    env.sync_mode,
                    file,
                    &intent.path,
                    remote_path,
                    now,
                );
            }
            // One staging name for the intent, whatever the attempt: a
            // retry writes over the payload of the try before it. A
            // name for each attempt left a full copy behind for each
            // one that failed, in the user's folder.
            let staging_name = format!(
                "{}dl-{}-op{}",
                constants::provider::TEMP_FILE_PREFIX,
                sanitize_for_file_name(env.device_id),
                intent.id
            );
            let staging_path = intent
                .path
                .parent()
                .unwrap_or(local_root)
                .join(staging_name);
            let plan = TransferPlan {
                remote_path,
                op_id,
                local_path: intent.path.clone(),
                staging_path: Some(staging_path),
                content_hash: None,
                precondition: RemotePrecondition::None,
                verify_remote_before_upload: false,
                last_synced_hash: None,
                remote_gone_since_sync: false,
                remote_unchanged_since_sync: false,
                hashed_local_state: None,
                remote_op_id: None,
                remote_size: None,
                seen_object: None,
                reverts_the_cloud: false,
                a_guard_failed: false,
                delete_only: None,
                probed_at: None,
            };
            // Best-effort: probe the remote object's op-id so the sync
            // index records the writer's id, not this device's download
            // id. A stat failure just leaves the op-id correlator
            // disabled for this path (the hash comparison still
            // converges).
            PlanOutcome::Probe {
                request: Box::new(ProbeRequest {
                    remote_path: plan.remote_path.clone(),
                    want_stat: true,
                    // A mirror removes the file here when the cloud has
                    // no object to send.
                    hidden: if env.sync_mode == vapor_shared::SyncMode::PullOnly {
                        HiddenObject::Report
                    } else {
                        HiddenObject::Unasked
                    },
                    hash: ProbeHash::Never,
                    want_subtree_listing: false,
                    stat_also: None,
                    local_hashes_if_absent: None,
                    cloud_root_identity_of: None,
                }),
                pending: PendingPlan::Download { plan },
            }
        }
        PendingIntentKind::ApplyRemoteDelete => {
            if let Err(reason) = verify_within_local_root(local_root, &intent.path) {
                return PlanOutcome::Fail {
                    failure: RetryFailureKind::Permanent,
                    message: reason,
                };
            }
            if let crate::name_collision::LocalSpelling::Other(_) = path_here.spelling() {
                // The cloud removed a name; what this device stores
                // under another spelling of it is a different entry.
                return PlanOutcome::Noop(
                    "this device stores the entry under another spelling; nothing to remove",
                );
            }
            // The cloud is asked only when it stopped removing: a
            // root that is removed loses its entries before it goes
            // itself, and a look in that time finds a file gone from a
            // root that is still there.
            if let Some(delay) = cloud_removal_wait(env, intent, now) {
                return PlanOutcome::Hold {
                    delay,
                    reason: constants::engine::CLOUD_REMOVAL_WAIT_REASON,
                };
            }
            // A synced file the cloud removed may be the other half of
            // a cloud-side rename; the download's move detection needs
            // the local file still here. A walk that runs has not
            // listed every cloud folder yet and can still find the file
            // at a new place, so the removal waits for it, a few
            // minutes at most. The wait for a quiet cloud above ends
            // when the feed has handed over what the cloud did until
            // then, so a create that came with the removal is a queued
            // download by now: the removal also waits while one of the
            // same size or of a size that nothing said could be the new
            // name. A large file can wait that long behind others for
            // its transfer.
            if let Ok(Some(row)) = state_db.sync_index(&intent.path)
                && fs::symlink_metadata(&intent.path).is_ok()
                && rename_half_can_wait(env, intent, now)
            {
                // A removal that the user answered a decision with is
                // a removal: a walk finds no new name that changes it.
                // In `pull-only` only the id of the object pairs it with
                // a new place, since a download finds a move only in
                // `two-way`: with no id, a wait would only delay it.
                let a_walk_can_find_the_move =
                    env.sync_mode != vapor_shared::SyncMode::PullOnly || row.remote_id.is_some();
                if env.walk_running && !intent.approved && a_walk_can_find_the_move {
                    return rename_half_hold(
                        env,
                        intent,
                        now,
                        constants::engine::RENAME_HALF_SCAN_WAIT_REASON,
                    );
                }
                if env.sync_mode == vapor_shared::SyncMode::TwoWay
                    && env.move_hints.download_could_be_a_move(
                        state_db,
                        &intent.path,
                        row.size_bytes,
                        env.cloud_sizes,
                    )
                {
                    return rename_half_hold(
                        env,
                        intent,
                        now,
                        constants::engine::RENAME_HALF_WAIT_REASON,
                    );
                }
            }
            // Two-way deletion guard: "data preservation wins
            // over deletion". A remote deletion only applies when the
            // local copy is exactly what was last synced AND the sync
            // happened before the deletion was observed. A modified (or
            // unknown-provenance) local file survives; the pending
            // upload restores it remotely. One-way pull mirrors delete
            // unconditionally, that is their contract.
            if env.sync_mode == vapor_shared::SyncMode::TwoWay {
                // The Removed event may be stale: another device (or our
                // own re-upload) could have recreated the remote object
                // after the deletion was observed. Probe the remote
                // before the local guard runs.
                return PlanOutcome::Probe {
                    request: Box::new(ProbeRequest {
                        remote_path,
                        want_stat: true,
                        hidden: HiddenObject::Restore,
                        hash: ProbeHash::Never,
                        want_subtree_listing: false,
                        stat_also: None,
                        local_hashes_if_absent: Some(touched_file_check(
                            state_db,
                            &intent.path,
                            env.hash_algorithm,
                        )),
                        cloud_root_identity_of: env.cloud_root.map(str::to_owned),
                    }),
                    pending: PendingPlan::ApplyRemoteDelete,
                };
            }
            // A mirror removes whatever the cloud removed, but only on
            // the word of the folder it adopted. A folder goes with
            // everything in it, and the removal was queued on an older
            // answer: the cloud is asked whether it holds the folder
            // now. When the cloud holds a file again, its download is in
            // the queue behind this removal. The look also finds an
            // object that the cloud hides with no removal behind it,
            // which no one removed.
            PlanOutcome::Probe {
                request: Box::new(ProbeRequest {
                    remote_path,
                    want_stat: true,
                    hidden: HiddenObject::Report,
                    hash: ProbeHash::Never,
                    want_subtree_listing: false,
                    stat_also: None,
                    local_hashes_if_absent: None,
                    cloud_root_identity_of: env.cloud_root.map(str::to_owned),
                }),
                pending: PendingPlan::MirrorRemoteDelete,
            }
        }
        PendingIntentKind::ReconcileSubtree => PlanOutcome::Fail {
            failure: RetryFailureKind::Permanent,
            message: "reconcile intents are routed to the reconcile controller, not the executor"
                .to_string(),
        },
    }
}

/// The index row that the deletion `intent` compares the cloud object
/// with. The row of the look of an answer holds while a deletion that
/// the answer queued waits or is in work at the path or above it. Then
/// `intent` removes what that deletion removes, also when no answer
/// queued `intent` itself: one that waited since before the answer, or
/// that a walk queued next to the one in work. With none there, the
/// answer is done with the path: a file that the user put there since,
/// and removed again, never synced with the cloud file there.
fn row_for_a_deletion(
    state_db: &DurableStateDb,
    intent: &DurableIntentRecord,
) -> Result<Option<crate::state_db::SyncIndexEntry>, StateDbError> {
    Ok(match state_db.sync_index(&intent.path)? {
        Some(row)
            if !intent.approved
                && state_db.is_row_of_a_look(&row)?
                && !state_db.deletion_of_an_answer_covers(&intent.path)? =>
        {
            None
        }
        row => row,
    })
}

/// Plans a remote delete with the two-way "modification wins over
/// deletion" guard: two-way mode probes the remote first (the decision
/// tree continues in [`continue_plan_delete`]); one-way push mirrors
/// delete whatever the cloud holds, which is its contract.
fn plan_delete(
    env: &mut ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    intent: &DurableIntentRecord,
    remote_path: RemotePath,
    op_id: String,
    now: SystemTime,
) -> PlanOutcome {
    let sync_mode = env.sync_mode;
    let mut plan = TransferPlan {
        remote_path,
        op_id,
        local_path: intent.path.clone(),
        staging_path: None,
        content_hash: None,
        precondition: RemotePrecondition::None,
        verify_remote_before_upload: false,
        last_synced_hash: None,
        remote_gone_since_sync: false,
        remote_unchanged_since_sync: false,
        hashed_local_state: None,
        remote_op_id: None,
        remote_size: None,
        seen_object: None,
        reverts_the_cloud: false,
        a_guard_failed: false,
        delete_only: None,
        probed_at: None,
    };
    // Every mode probes first: the stat tells a directory (which
    // expands into per-entry deletes, since no provider deletes a tree
    // in one call) from a file, and push-only still needs the listing
    // even though it never refuses a delete.
    let index = match row_for_a_deletion(state_db, intent) {
        Ok(index) => index,
        Err(error) => {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: format!("cannot read sync index before delete: {error}"),
            };
        }
    };
    // The row that the deletion compares the cloud object with. The
    // last look before its request sees whether the row is still the
    // row of the path.
    plan.last_synced_hash = index.as_ref().map(|row| row.content_hash.clone());
    // A synced file that vanished may be the other half of a rename.
    // The upload's move detection needs the cloud object still there,
    // so the deletion waits while the create may still come: on its
    // first planning while local events sit in their quiet window (the
    // create of a rename is seen at the same moment as its delete, so
    // it is there or in the queue), and, a few minutes at most, while
    // a walk runs, which has not queued every change on this device
    // yet, or while an upload of the same size waits, which can be the
    // file under its new name. With none of them, nothing can turn this
    // deletion into a move, and waiting only costs the user time.
    //
    // A file that this device sent with no recorded outcome waits too:
    // the record of its upload is the evidence for its deletion. The
    // record has no size, so only the quiet window holds it.
    let a_record_vouches = index.is_none() && upload_record(state_db, &intent.path).is_some();
    if (index.is_some() || a_record_vouches) && intent.tries() == 0 && env.local_changes_pending {
        return PlanOutcome::Defer {
            delay: Duration::from_secs(constants::engine::MOVE_SETTLE_DELAY_SECONDS),
            reason: "waiting in case a queued upload is this file renamed",
        };
    }
    if let Some(index) = &index
        && rename_half_can_wait(env, intent, now)
    {
        // A deletion that the user answered a decision with is a
        // deletion: a walk finds no new name that changes it.
        if env.walk_running && !intent.approved {
            return rename_half_hold(
                env,
                intent,
                now,
                constants::engine::RENAME_HALF_SCAN_WAIT_REASON,
            );
        }
        if env
            .move_hints
            .upload_of_size_is_queued(state_db, index.size_bytes)
        {
            return rename_half_hold(env, intent, now, constants::engine::RENAME_HALF_WAIT_REASON);
        }
    }
    // Only a two-way deletion compares the object with its row, or
    // with the record of an upload whose outcome was never recorded: a
    // mirror removes the object whatever it holds.
    let hash = match &index {
        _ if sync_mode != vapor_shared::SyncMode::TwoWay => ProbeHash::Never,
        // Such a row has no hash to compare the object's with.
        Some(index) if holds_no_hash_and_no_tag(index) => ProbeHash::Never,
        Some(index) => probe_hash_for(index),
        None if a_record_vouches => hash_of_any_object(),
        None => ProbeHash::Never,
    };
    let queued_below = match state_db.intents_under(&intent.path, intent.id) {
        Ok(count) => count,
        Err(error) => {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: format!("cannot inspect queued work under a deleted path: {error}"),
            };
        }
    };
    PlanOutcome::Probe {
        request: Box::new(ProbeRequest {
            remote_path: plan.remote_path.clone(),
            want_stat: true,
            hidden: HiddenObject::Unasked,
            hash,
            // A deleted local directory arrives as one Delete intent;
            // the remote subtree tells the continuation what to expand.
            want_subtree_listing: true,
            stat_also: None,
            local_hashes_if_absent: None,
            cloud_root_identity_of: None,
        }),
        pending: PendingPlan::Delete {
            plan,
            index,
            queued_below,
        },
    }
}

/// A `Delete` intent says the path left this device. Seconds pass
/// between the event and the delete (the debounce, the settle window,
/// the probe), and the file can be back by then: the user undid the
/// removal, an app replaced the file with a delete and a slow create,
/// or the watcher reported a rename the daemon made itself. A file
/// that is here was not deleted, so the cloud file stays, and an
/// upload is queued, which compares the two and converges or
/// transfers. A local entry of another kind (a folder where the cloud
/// holds a file) does not count: there the file did go.
/// Returns `None` when the deletion may go on.
fn keep_cloud_file_of_present_path(
    state_db: &mut DurableStateDb,
    local_path: &Path,
    now: SystemTime,
) -> Option<PlanOutcome> {
    match fs::symlink_metadata(local_path) {
        // A file stored under another spelling is not this file.
        Ok(metadata)
            if metadata.is_file() && crate::name_collision::exactly_present(local_path) => {}
        Ok(_) => return None,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return None;
        }
        // An unreadable parent proves nothing about the file.
        Err(error) => {
            return Some(PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: format!("cannot tell whether the local path is gone: {error}"),
            });
        }
    }
    if let Err(error) = state_db.enqueue_intents_coalesced(
        &[(local_path.to_path_buf(), PendingIntentKind::Upload, now)],
        crate::safeguards::IntentSource::Fresh,
    ) {
        return Some(PlanOutcome::Fail {
            failure: RetryFailureKind::Transient,
            message: format!("cannot enqueue the upload of a file that came back: {error}"),
        });
    }
    crate::logging::info(
        "Dropped a deletion: the file is on this device again",
        &[("path", local_path.display().to_string())],
    );
    Some(PlanOutcome::Noop(
        "the file is on this device again; nothing to delete",
    ))
}

/// Why Vapor removes an object from the cloud, in words a user reads
/// in the log and the timeline.
fn cloud_delete_cause(
    intent: &DurableIntentRecord,
    sync_mode: vapor_shared::SyncMode,
) -> &'static str {
    if intent.approved {
        "you answered a decision with this deletion"
    } else if sync_mode == vapor_shared::SyncMode::PushOnly {
        "push-only mirror: it is not on this device"
    } else {
        "it was deleted on this device"
    }
}

/// Continuation of [`plan_delete`] once the remote probe returns. In
/// two-way mode a local delete only propagates when the remote is
/// still exactly what we last synced (op-id or content hash matches
/// the sync index). If another writer changed the remote since our
/// last sync, or the index has no row to compare against, the delete
/// is refused and a Download is enqueued to bring the remote content
/// back locally, mirroring the upload guard so a version this device
/// never saw is never destroyed. Push-only is a strict mirror: the
/// local side is the source of truth, so the delete goes through
/// whatever the remote holds.
fn continue_plan_delete(
    state_db: &mut DurableStateDb,
    env: &ExecutionEnv<'_>,
    intent: &DurableIntentRecord,
    mut plan: TransferPlan,
    index: Option<crate::state_db::SyncIndexEntry>,
    probe: &ProbeResult,
    now: SystemTime,
) -> PlanOutcome {
    let (sync_mode, local_root) = (env.sync_mode, env.local_root);
    let Some(stat) = probe.stat.as_ref() else {
        return PlanOutcome::Fail {
            failure: RetryFailureKind::Transient,
            message: "internal error: delete probe carried no remote stat".to_string(),
        };
    };
    if let Ok(Some(remote_entry)) = stat {
        if sync_mode == vapor_shared::SyncMode::TwoWay {
            plan.delete_only = Some(Box::new(remote_entry.clone()));
        }
        if remote_entry.kind == vapor_providers::RemoteEntryKind::Directory {
            return continue_plan_directory_delete(
                state_db, sync_mode, local_root, intent, plan, probe, now,
            );
        }
        if let Some(outcome) = keep_cloud_file_of_present_path(state_db, &plan.local_path, now) {
            return outcome;
        }
    }
    match stat {
        // Remote already gone: the deletion converged.
        Ok(None) => PlanOutcome::LeftBothSides(plan),
        Ok(Some(_)) if sync_mode != vapor_shared::SyncMode::TwoWay => {
            PlanOutcome::RemoteDelete(plan)
        }
        Ok(Some(remote_entry)) => {
            // A row that was out of sight (an ignore rule, a disk
            // mounted over the folder) says nothing about what this
            // device did to the file in that time. A row that cannot
            // be read is taken the same way.
            let out_of_sight = index.is_some()
                && state_db
                    .sync_index_was_hidden(&plan.local_path)
                    .unwrap_or(true);
            // A hash read that failed for now decides nothing: the
            // object may be exactly what this device saw. The deletion
            // asks again, and keeps its index row and its record.
            if remote_entry.content_hash.is_none()
                && let Some(Err(error)) = &probe.content_hash
                && !matches!(
                    error.kind.retry_classification(),
                    RetryFailureKind::Permanent
                )
            {
                return PlanOutcome::Fail {
                    failure: error.kind.retry_classification(),
                    message: format!(
                        "cannot read the hash of the remote file before delete: {}",
                        error.message
                    ),
                };
            }
            let remote_hash = remote_entry
                .content_hash
                .clone()
                .or_else(|| probe.content_hash_ok());
            // An upload of this device that landed while its outcome was
            // never recorded: the object is exactly what it sent, its
            // op-id and its hash, so the deletion is of this content.
            let sent_by_an_unrecorded_upload = !out_of_sight
                && remote_hash.as_deref().is_some_and(|remote_hash| {
                    holds_an_unrecorded_upload_of_this_install(
                        state_db,
                        &plan.local_path,
                        index.as_ref(),
                        remote_entry.op_id.as_deref(),
                        remote_hash,
                    )
                });
            if sent_by_an_unrecorded_upload {
                crate::logging::info(
                    "Deleting a cloud file that an upload of this device sent and never recorded",
                    &[("path", plan.local_path.display().to_string())],
                );
                return PlanOutcome::RemoteDelete(plan);
            }
            let unchanged = match &index {
                Some(_) if out_of_sight => false,
                Some(index) => {
                    // The op-id tag alone is not proof (an in-place write
                    // keeps it); the size-and-mtime quick check has to
                    // agree, else the hash decides.
                    is_the_recorded_object(index, remote_entry)
                        || is_the_object_that_the_look_read(index, remote_entry)
                        || {
                            let compared = known_hash(&index.content_hash).is_some()
                                && remote_hash.as_deref() == Some(index.content_hash.as_str());
                            if compared
                                && index.remote_modified_at.is_none()
                                && let Err(error) = state_db.set_sync_index_remote_state(
                                    &plan.local_path,
                                    remote_entry.modified_at,
                                    remote_entry.op_id.as_deref().unwrap_or(""),
                                )
                            {
                                // The comparison gives the row the time of
                                // its object, so a retry of the deletion
                                // need not read it again. Without it, the
                                // retry reads it again.
                                crate::logging::warning(
                                    "Could not record the time of a cloud object that a deletion compared",
                                    &[("error", error.to_string())],
                                );
                            }
                            compared
                        }
                }
                // No row: this device never compared the cloud object
                // with anything, so it cannot know that the deletion
                // was of this content. The object stays.
                None => false,
            };
            if unchanged {
                return PlanOutcome::RemoteDelete(plan);
            }
            // The cloud holds something this device did not delete:
            // another writer changed it since the last sync, or it was
            // never synced here. Keeping data wins over the deletion.
            // Refuse the delete and pull the cloud content back.
            if let Err(error) = state_db.enqueue_intents_coalesced(
                &[(plan.local_path.clone(), PendingIntentKind::Download, now)],
                crate::safeguards::IntentSource::Fresh,
            ) {
                return PlanOutcome::Fail {
                    failure: RetryFailureKind::Transient,
                    message: format!("cannot enqueue delete-preservation download: {error}"),
                };
            }
            if let Err(error) = state_db.remove_sync_index(&plan.local_path) {
                crate::logging::warning(
                    "Could not clear stale sync index after refusing a remote delete",
                    &[("error", error.to_string())],
                );
            }
            // A file here took the name of a folder above: the download
            // waits for it, and the user is asked at once. Only this
            // refusal still knows whether the cloud file synced and
            // changed.
            // So does a folder here that an answer of the user keeps
            // over the cloud file at its name.
            let since = if index.is_some() && !out_of_sight {
                crate::type_mismatch::Since::LastSync
            } else {
                crate::type_mismatch::Since::NeverSynced
            };
            let name = if sync_mode != vapor_shared::SyncMode::TwoWay {
                None
            } else if let Some(file) =
                local_root.and_then(|root| a_file_above(root, &plan.local_path))
            {
                Some(file)
            } else if intent.approved
                && fs::symlink_metadata(&plan.local_path).is_ok_and(|metadata| metadata.is_dir())
            {
                Some(plan.local_path.clone())
            } else {
                None
            };
            if let Some(name) = name {
                return PlanOutcome::FileAgainstFolder(crate::type_mismatch::Met {
                    name,
                    shown: vec![crate::type_mismatch::Unvouched {
                        path: plan.local_path.clone(),
                        since,
                        version: crate::type_mismatch::Version::of(remote_entry),
                    }],
                    kept_by_a_deletion: true,
                });
            }
            if out_of_sight {
                crate::logging::info(
                    "Kept a cloud file whose index row was out of sight when the file went away; downloading it again",
                    &[("path", plan.local_path.display().to_string())],
                );
                PlanOutcome::Noop(
                    "the file went away while it was out of sight; the cloud file is kept",
                )
            } else if index.is_some() {
                crate::logging::warning(
                    "Remote changed since last sync; preserving it over a local deletion",
                    &[("path", plan.local_path.display().to_string())],
                );
                PlanOutcome::Noop("remote changed since last sync; modification wins over deletion")
            } else {
                crate::logging::info(
                    "Kept a cloud file that this device never compared; downloading it again",
                    &[("path", plan.local_path.display().to_string())],
                );
                PlanOutcome::Noop("the cloud file was never compared on this device; kept")
            }
        }
        Err(error) => PlanOutcome::Fail {
            failure: error.kind.retry_classification(),
            message: format!("cannot stat remote before delete: {}", error.message),
        },
    }
}

/// The wait of the deletion of a folder while `queued_below` intents
/// under it are still being deleted (or preserved through a download):
/// it comes back once they have settled. This is a wait and not a
/// failure: counted as tries, a large folder would read as a file that
/// cannot sync while its removal is under way. Each look lists the
/// folder in the cloud, so the wait grows with what is left.
fn folder_delete_wait(queued_below: usize) -> PlanOutcome {
    let delay = match queued_below {
        0..=99 => constants::engine::FOLDER_DELETE_WAIT_SECONDS,
        100..=1_999 => 5 * constants::engine::FOLDER_DELETE_WAIT_SECONDS,
        _ => 15 * constants::engine::FOLDER_DELETE_WAIT_SECONDS,
    };
    PlanOutcome::Defer {
        delay: Duration::from_secs(delay),
        reason: "waiting for the entries under a deleted folder to leave",
    }
}

/// The probe of a deletion found a folder at the path in the cloud.
fn probe_found_a_folder(probe: &ProbeResult) -> bool {
    matches!(
        probe.stat.as_ref(),
        Some(Ok(Some(entry))) if entry.kind == vapor_providers::RemoteEntryKind::Directory
    )
}

/// A local directory was deleted and the remote still holds a
/// directory at that path. The provider never deletes a directory
/// recursively: that would destroy children the engine never compared
/// against the index. Instead the deletion expands into one guarded
/// Delete intent per remote entry, deepest first, so every file goes
/// through the same "refused when the remote changed since the last
/// sync" rule, and the directory itself is re-enqueued last. A later
/// pass that still finds children waits while any of them has queued
/// work, and keeps the directory once the children that remain are the
/// ones the rules preserved.
fn continue_plan_directory_delete(
    state_db: &mut DurableStateDb,
    sync_mode: vapor_shared::SyncMode,
    local_root: Option<&Path>,
    intent: &DurableIntentRecord,
    plan: TransferPlan,
    probe: &ProbeResult,
    now: SystemTime,
) -> PlanOutcome {
    // A folder that is on this device again was not deleted: its
    // children that are gone still expand below, the folder stays.
    let local_folder_present = fs::symlink_metadata(&plan.local_path)
        .is_ok_and(|metadata| metadata.is_dir())
        && crate::name_collision::exactly_present(&plan.local_path);
    let subtree = match probe.subtree.as_ref() {
        Some(Ok(crate::provider_jobs::SubtreeListing::Settled(entries))) => entries,
        Some(Ok(crate::provider_jobs::SubtreeListing::Unsettled)) => {
            // Other work renamed or removed folders while the listing
            // ran. What it saw decides nothing, so look again. A wait
            // and not a failure, as below.
            return PlanOutcome::Defer {
                delay: Duration::from_secs(constants::engine::FOLDER_DELETE_WAIT_SECONDS),
                reason: "the folder changed while it was listed",
            };
        }
        Some(Err(error)) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
            // The directory went between the stat and the listing (a
            // sibling delete or move emptied and removed it): the
            // deletion converged. The listing says `NotFound` only for
            // the directory itself, never for an entry below it.
            return PlanOutcome::LeftBothSides(plan);
        }
        Some(Err(error)) => {
            return PlanOutcome::Fail {
                failure: error.kind.retry_classification(),
                message: format!(
                    "cannot list remote directory before delete: {}",
                    error.message
                ),
            };
        }
        None => {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: "internal error: directory delete probe carried no listing".to_string(),
            };
        }
    };
    if subtree.is_empty() {
        if local_folder_present {
            return PlanOutcome::Noop("the folder is on this device again; nothing to delete");
        }
        // Nothing underneath: the provider removes the empty directory.
        return PlanOutcome::RemoteDelete(plan);
    }
    let queued_below = match state_db.intents_under(&plan.local_path, intent.id) {
        Ok(count) => count,
        Err(error) => {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: format!("cannot inspect queued work under a deleted directory: {error}"),
            };
        }
    };
    if queued_below > 0 {
        return folder_delete_wait(queued_below);
    }
    // A file here took the name of the folder. The swap goes on with
    // no question only while the index vouches for each file in the
    // cloud folder: any other file is what another device put there or
    // changed, and this device never compared it. An answer of the
    // user that removes the folder wrote the rows of what its look
    // read, so a file that changed since, or one that the look did not
    // list, is asked about again. With no other work under the folder,
    // what the listing holds is what this deletion has not removed yet;
    // what it removed before was as synced and gone here, and that
    // stands whatever the user answers. A folder under the name goes
    // by the same rule: a file that it keeps can come down only after
    // the answer, so an expansion would only ask for it again. A
    // mirror asks nothing.
    let name = if sync_mode != vapor_shared::SyncMode::TwoWay {
        None
    } else if fs::symlink_metadata(&plan.local_path).is_ok_and(|metadata| !metadata.is_dir())
        && crate::name_collision::exactly_present(&plan.local_path)
    {
        Some(intent.path.clone())
    } else {
        local_root.and_then(|root| a_file_above(root, &plan.local_path))
    };
    if let Some(name) = name {
        match files_the_index_cannot_vouch_for(
            state_db,
            &plan.local_path,
            &plan.remote_path,
            subtree,
        ) {
            Ok(unvouched) if unvouched.is_empty() => {}
            Ok(shown) => {
                return PlanOutcome::FileAgainstFolder(crate::type_mismatch::Met {
                    name,
                    shown,
                    kept_by_a_deletion: true,
                });
            }
            Err(error) => {
                return PlanOutcome::Fail {
                    failure: RetryFailureKind::Transient,
                    message: format!(
                        "cannot read the index of a folder that a file replaced: {error}"
                    ),
                };
            }
        }
    }
    // Only entries that are gone locally are deletions. An entry whose
    // local counterpart exists (restored by a refused delete, or
    // recreated by the user) is content to keep, never to expand into
    // another delete; that is also what stops an expansion loop.
    // Deepest entries first so the FIFO deletes files before their
    // directories and inner directories before outer ones. By name
    // within a depth: a listing comes in the order of its file system,
    // and the queue takes one order on every system.
    let mut entries: Vec<&vapor_providers::RemoteEntry> = subtree.iter().collect();
    entries.sort_by(|a, b| {
        let depth = |entry: &vapor_providers::RemoteEntry| entry.path.as_str().matches('/').count();
        depth(b)
            .cmp(&depth(a))
            .then_with(|| a.path.as_str().cmp(b.path.as_str()))
    });
    let mut batch: Vec<(PathBuf, PendingIntentKind, SystemTime)> =
        Vec::with_capacity(entries.len() + 1);
    let mut kept = 0usize;
    for entry in entries {
        let Some(local) = path_here_under(&plan.local_path, &plan.remote_path, &entry.path) else {
            continue;
        };
        if crate::name_collision::exactly_present(&local) {
            kept += 1;
            continue;
        }
        batch.push((local, PendingIntentKind::Delete, now));
    }
    if batch.is_empty() {
        crate::logging::info(
            "Keeping a remote directory: every remaining child exists locally",
            &[
                ("path", plan.local_path.display().to_string()),
                ("children", kept.to_string()),
            ],
        );
        return PlanOutcome::Noop("remote directory kept: its remaining children exist locally");
    }
    if !local_folder_present {
        batch.push((plan.local_path.clone(), PendingIntentKind::Delete, now));
    }
    // The children of a deletion the user answered a decision with
    // carry that answer.
    let approval = if intent.approved {
        crate::state_db::Approval::Guards
    } else {
        crate::state_db::Approval::None
    };
    // The deletions of the entries keep the place in the queue that
    // the deletion of the folder had. A folder that a scan found gone
    // is queued behind the changes of the moment, next to the uploads
    // of that scan. As fresh work its entries would be planned before
    // those uploads for as long as one of them is due, and a file
    // under a new name would lose the cloud object that it is a move
    // of before its upload is looked at.
    let source = if intent.priority_rank >= crate::safeguards::BACKLOG_INTENT_PRIORITY_RANK {
        crate::safeguards::IntentSource::ReconcileBacklog
    } else {
        crate::safeguards::IntentSource::Fresh
    };
    let enqueued = match state_db.enqueue_intents_coalesced_with(&batch, source, approval) {
        Ok(count) => count,
        Err(error) => {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: format!("cannot expand a directory delete: {error}"),
            };
        }
    };
    crate::logging::info(
        "Expanded a directory delete into per-entry deletes",
        &[
            ("path", plan.local_path.display().to_string()),
            ("entries", subtree.len().to_string()),
            ("kept", kept.to_string()),
            ("enqueued", enqueued.to_string()),
        ],
    );
    PlanOutcome::Noop("directory delete expanded into per-entry deletes")
}

/// A deletion left the queue: the rows that the look of an answer
/// wrote for it, and that no other deletion uses, go.
fn end_of_a_deletion(
    state_db: &mut DurableStateDb,
    intent: &DurableIntentRecord,
) -> Result<(), StateDbError> {
    if intent.kind == PendingIntentKind::Delete && intent.approved {
        crate::type_mismatch::after_a_deletion_of_an_answer(state_db, &intent.path)?;
    }
    Ok(())
}

/// The path here of the cloud entry `remote` under the cloud folder
/// `remote_folder`, whose path here is `local_folder`. `None` for the
/// folder itself.
pub(crate) fn path_here_under(
    local_folder: &Path,
    remote_folder: &RemotePath,
    remote: &RemotePath,
) -> Option<PathBuf> {
    let relative = remote
        .as_str()
        .strip_prefix(remote_folder.as_str())
        .map(|rest| rest.trim_start_matches('/'))?;
    if relative.is_empty() {
        return None;
    }
    let mut local = local_folder.to_path_buf();
    for segment in relative.split('/') {
        local.push(segment);
    }
    Some(local)
}

/// The files of the cloud folder `subtree` that the index does not
/// vouch for, in the order of the listing: each one with no row, with
/// the mark of an ignored name, or that fails the quick check and the
/// hash of its row. A folder counts by the files that it holds: the
/// index has no row for each folder that this device synced, and an
/// empty folder holds no data. Empty when the index vouches for each
/// file. The quick check is enough here: the deletion of each entry
/// compares the object by its tag or its hash before it removes it,
/// and a refusal leaves the entry with no row, which a later look asks
/// about. Two reads of the index and one pass over the listing, with
/// no read of a file.
pub(crate) fn files_the_index_cannot_vouch_for(
    state_db: &DurableStateDb,
    local_folder: &Path,
    remote_folder: &RemotePath,
    subtree: &[vapor_providers::RemoteEntry],
) -> Result<Vec<crate::type_mismatch::Unvouched>, crate::state_db::StateDbError> {
    let hidden = state_db.sync_index_hidden_paths_under(local_folder)?;
    let rows: std::collections::BTreeMap<PathBuf, crate::state_db::SyncIndexEntry> = state_db
        .sync_index_rows_under(local_folder)?
        .into_iter()
        .filter(|row| !hidden.contains(&row.path))
        .map(|row| (row.path.clone(), row))
        .collect();
    let mut unvouched = Vec::new();
    for entry in subtree {
        if entry.kind != vapor_providers::RemoteEntryKind::File {
            continue;
        }
        let Some(local) = path_here_under(local_folder, remote_folder, &entry.path) else {
            continue;
        };
        let since = match rows.get(&local) {
            None => crate::type_mismatch::Since::NeverSynced,
            Some(row)
                if row.matches_remote(entry.size_bytes, entry.modified_at)
                    || entry
                        .content_hash
                        .as_deref()
                        .is_some_and(|hash| known_hash(&row.content_hash) == Some(hash)) =>
            {
                continue;
            }
            Some(_) => crate::type_mismatch::Since::LastSync,
        };
        unvouched.push(crate::type_mismatch::Unvouched {
            path: local,
            since,
            version: crate::type_mismatch::Version::of(entry),
        });
    }
    Ok(unvouched)
}

/// Plans an upload. Two-way mode probes the remote for its conflict
/// guard (continuing in [`continue_plan_upload`]). A `push-only` mirror
/// probes it to send only what the cloud does not hold already
/// (continuing in [`continue_plan_mirror_upload`]), and overwrites with
/// no guard: strict mirror overwrites by design.
fn plan_upload(
    env: &ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    intent: &DurableIntentRecord,
    remote_path: RemotePath,
    op_id: String,
) -> PlanOutcome {
    let plan = TransferPlan {
        remote_path,
        op_id,
        local_path: intent.path.clone(),
        staging_path: None,
        content_hash: None,
        precondition: RemotePrecondition::None,
        verify_remote_before_upload: false,
        last_synced_hash: None,
        remote_gone_since_sync: false,
        remote_unchanged_since_sync: false,
        hashed_local_state: None,
        remote_op_id: None,
        remote_size: None,
        seen_object: None,
        reverts_the_cloud: false,
        a_guard_failed: false,
        delete_only: None,
        probed_at: None,
    };
    let mirror = match env.sync_mode {
        vapor_shared::SyncMode::TwoWay => false,
        vapor_shared::SyncMode::PushOnly => true,
        vapor_shared::SyncMode::PullOnly => return PlanOutcome::Upload(plan),
    };

    let index = match state_db.synced_row(&intent.path) {
        Ok(index) => index,
        Err(error) => {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: format!("cannot read sync index: {error}"),
            };
        }
    };
    let hash = match &index {
        Some(index) if mirror && index.remote_modified_at.is_some() => {
            ProbeHash::IfMirrorDivergedFrom {
                index_op_id: index.last_op_id.clone(),
            }
        }
        Some(index) => probe_hash_for(index),
        // With no row, the mirror needs the content of any object that
        // is there.
        None if mirror => hash_of_any_object(),
        None => ProbeHash::Never,
    };
    let request = Box::new(ProbeRequest {
        remote_path: plan.remote_path.clone(),
        want_stat: true,
        // With a row, "no object" removes an untouched file on this
        // device, or makes a second object for an edited one.
        hidden: if index.is_some() {
            HiddenObject::Restore
        } else {
            HiddenObject::Unasked
        },
        hash,
        want_subtree_listing: false,
        stat_also: None,
        local_hashes_if_absent: None,
        cloud_root_identity_of: None,
    });
    let pending = if mirror {
        PendingPlan::MirrorUpload { plan, index }
    } else {
        PendingPlan::Upload { plan, index }
    };
    PlanOutcome::Probe { request, pending }
}

/// Continuation of [`plan_upload`] for a `push-only` mirror. The upload
/// gate compares the local hash with what the planner learned of the
/// cloud object, and sends only when the two differ or the object's
/// content is not known. An absent object gets the guard of a fresh
/// create, so the gate can make the upload one move of the object of a
/// renamed file.
fn continue_plan_mirror_upload(
    state_db: &mut DurableStateDb,
    mut plan: TransferPlan,
    index: Option<crate::state_db::SyncIndexEntry>,
    probe: &ProbeResult,
    now: SystemTime,
) -> PlanOutcome {
    let Some(stat) = probe.stat.as_ref() else {
        return PlanOutcome::Fail {
            failure: RetryFailureKind::Transient,
            message: "internal error: upload probe carried no remote stat".to_string(),
        };
    };
    match stat {
        Ok(None) => {
            plan.precondition = RemotePrecondition::Absent;
            // The cloud removed a file that this device synced.
            plan.reverts_the_cloud = index.is_some();
            PlanOutcome::Upload(plan)
        }
        Ok(Some(remote_entry))
            if remote_entry.kind == vapor_providers::RemoteEntryKind::Directory =>
        {
            // A file here, a folder in the cloud. The walk that found
            // them queued the removal of the folder next to this
            // upload, and the upload waits for it. Asking for the walk
            // again would make it queue both again, a loop with no
            // pause for as long as the folder stays.
            match state_db.queued_kinds_at(&plan.local_path) {
                Ok(kinds) if kinds.contains(&PendingIntentKind::Delete) => PlanOutcome::Defer {
                    delay: Duration::from_secs(constants::engine::TYPE_CLASH_WAIT_SECONDS),
                    reason: "waiting for the mirror to remove the cloud folder under this name",
                },
                Ok(_) => compare_folder_of_a_type_clash(
                    state_db,
                    &plan.local_path,
                    now,
                    "the cloud holds a folder under this name; its folder is compared",
                ),
                Err(error) => PlanOutcome::Fail {
                    failure: RetryFailureKind::Transient,
                    message: format!("cannot read the queue at a file and folder clash: {error}"),
                },
            }
        }
        Ok(Some(remote_entry)) => {
            // The row says what the object holds only while the object
            // is the one the row recorded: its tag, its size, and its
            // time. A row with no remote time cannot say it. An object
            // with no tag is the one of a row that recorded none when
            // its size and its time agree: the probe read no hash of
            // it, and the mirror sends when they do not agree.
            let the_row = index.as_ref().filter(|row| {
                remote_entry.op_id.as_deref().unwrap_or("") == row.last_op_id
                    && row.matches_remote(remote_entry.size_bytes, remote_entry.modified_at)
            });
            let read_hash = remote_entry
                .content_hash
                .clone()
                .or_else(|| probe.content_hash_ok());
            // What the upload replaces, when it sends: with a row, an
            // object that is not the one the row recorded, unless its
            // bytes are; with none, an object whose bytes are known,
            // since the gate sends nothing over the same bytes.
            plan.reverts_the_cloud = match &index {
                Some(row) => {
                    the_row.is_none()
                        && (read_hash.is_none()
                            || read_hash.as_deref() != known_hash(&row.content_hash))
                }
                None => read_hash.is_some(),
            };
            plan.seen_object = Some(SeenObject {
                modified_at: remote_entry.modified_at,
                op_id: remote_entry.op_id.clone(),
                content_hash: read_hash.or_else(|| {
                    the_row.and_then(|row| known_hash(&row.content_hash).map(str::to_string))
                }),
            });
            PlanOutcome::Upload(plan)
        }
        Err(error) => PlanOutcome::Fail {
            failure: error.kind.retry_classification(),
            message: format!("cannot stat remote before upload: {}", error.message),
        },
    }
}

/// Continuation of [`plan_upload`] once the remote probe returns. The
/// sync index distinguishes "remote unchanged since our last sync"
/// (safe overwrite, hash-guarded) from "remote changed by another
/// writer" (keep both).
fn continue_plan_upload(
    state_db: &mut DurableStateDb,
    mut plan: TransferPlan,
    index: Option<crate::state_db::SyncIndexEntry>,
    probe: &ProbeResult,
    now: SystemTime,
) -> PlanOutcome {
    let Some(stat) = probe.stat.as_ref() else {
        return PlanOutcome::Fail {
            failure: RetryFailureKind::Transient,
            message: "internal error: upload probe carried no remote stat".to_string(),
        };
    };
    if let Ok(Some(remote_entry)) = stat
        && remote_entry.kind == vapor_providers::RemoteEntryKind::Directory
    {
        // A file here, a folder in the cloud. An upload cannot settle
        // that, and a retry would fail the same way for good. The walk
        // of the folder has both listings: it removes the cloud folder
        // when this device replaced it with the file, or asks.
        return compare_folder_of_a_type_clash(
            state_db,
            &plan.local_path,
            now,
            "the cloud holds a folder under this name; its folder is compared",
        );
    }
    if let Ok(Some(remote_entry)) = stat {
        plan.seen_object = Some(SeenObject {
            modified_at: remote_entry.modified_at,
            op_id: remote_entry.op_id.clone(),
            content_hash: remote_entry
                .content_hash
                .clone()
                .or_else(|| probe.content_hash_ok()),
        });
    }
    match stat {
        Ok(None) => {
            // Remote absent. With an index this is either a cloud
            // deletion of a file this device has not touched, which the
            // upload gate recognises once the local hash is known and
            // applies here, or a delete/modify race, where the
            // modification wins (data preservation). Either way the
            // upload, if it happens, is a guarded fresh create.
            plan.precondition = RemotePrecondition::Absent;
            if let Some(index) = index {
                plan.last_synced_hash = Some(index.content_hash);
                plan.remote_gone_since_sync = true;
            }
            PlanOutcome::Upload(plan)
        }
        Ok(Some(remote_entry)) => match index {
            Some(index) if is_the_recorded_object(&index, remote_entry) => {
                // Remote unchanged since our last sync: overwrite,
                // guarded against the tiny window between the probe and
                // the upload landing. The op-id alone is not proof: an
                // in-place edit on a filesystem keeps the tag, so the
                // size-and-mtime quick check has to agree.
                //
                // The guard needs a hash to compare. An index row with
                // none recorded (an upload whose provider reported no
                // hash) says nothing: the object's own hash stands in,
                // which is the hash of what this device wrote. With no
                // hash from either, the upload gate decides.
                match known_hash(&index.content_hash)
                    .map(str::to_string)
                    .or_else(|| remote_entry.content_hash.clone())
                    .or_else(|| probe.content_hash_ok())
                    .filter(|hash| !hash.is_empty())
                {
                    Some(hash) => plan.precondition = RemotePrecondition::HashEquals(hash),
                    None => {
                        plan.verify_remote_before_upload = true;
                        plan.remote_unchanged_since_sync = true;
                    }
                }
                PlanOutcome::Upload(plan)
            }
            Some(index) => {
                // An op-id mismatch is not yet divergence: the tag is
                // absent on any externally-written remote file (which we
                // may have already synced *from*), and provider-side
                // copies can strip tags. The content hash is the ground
                // truth: an equal hash means the remote is
                // byte-identical to our last sync, so the upload is a
                // safe guarded overwrite. Without this check, editing a
                // file whose last change arrived from an untagged
                // external write manufactured a keep-both conflict on
                // every upload (and could revert a just-resolved one).
                let remote_hash = remote_entry
                    .content_hash
                    .clone()
                    .or_else(|| probe.content_hash_ok());
                if known_hash(&index.content_hash).is_some()
                    && remote_hash.as_deref() == Some(index.content_hash.as_str())
                {
                    plan.precondition = RemotePrecondition::HashEquals(index.content_hash);
                    PlanOutcome::Upload(plan)
                } else {
                    // The remote no longer matches our last sync, or
                    // cannot be shown to. This is usually a concurrent
                    // writer, but it is also the crash-replay case: an
                    // upload that committed at the provider but crashed
                    // before the durable index write leaves the remote
                    // holding *our own* new content under a fresh op-id,
                    // with the index still on the old hash. And it is
                    // the offline cloud edit found by the reconcile
                    // walk, where the local copy has not changed at all.
                    // Defer to the upload gate, which knows the local
                    // hash and the last synced one.
                    plan.verify_remote_before_upload = true;
                    plan.last_synced_hash = known_hash(&index.content_hash).map(str::to_string);
                    PlanOutcome::Upload(plan)
                }
            }
            None => {
                // Remote exists but this path has never synced (first
                // sync overlap or index loss). Defer the decision to the
                // upload gate, where the local hash is known: identical
                // content converges, divergent content conflicts.
                plan.verify_remote_before_upload = true;
                PlanOutcome::Upload(plan)
            }
        },
        Err(error) => PlanOutcome::Fail {
            failure: error.kind.retry_classification(),
            message: format!("cannot stat remote before upload: {}", error.message),
        },
    }
}

/// A name that is a file on one side and a folder on the other stops
/// the intent that met it. The walk over the parent folder decides: it
/// carries out a swap that one side made, and opens the question when
/// both sides made the name. Asking for the walk now, in place of a
/// retry that fails for good, is what makes the answer come in seconds
/// and not at the next daily scan. While the user is asked about the
/// name, the answer decides, and a save on either side walks nothing.
fn compare_folder_of_a_type_clash(
    state_db: &mut DurableStateDb,
    local_path: &Path,
    now: SystemTime,
    reason: &'static str,
) -> PlanOutcome {
    match state_db.open_decision_question(crate::type_mismatch::DECISION_KIND, local_path) {
        Ok(Some(_)) => {
            return PlanOutcome::Noop(
                "the user is asked about a file against a folder under this name; the answer decides",
            );
        }
        Ok(None) => {}
        Err(error) => {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: format!("cannot read the open questions: {error}"),
            };
        }
    }
    let folder = local_path.parent().unwrap_or(local_path).to_path_buf();
    match state_db.enqueue_intents_coalesced(
        &[(folder, PendingIntentKind::ReconcileSubtree, now)],
        crate::safeguards::IntentSource::Fresh,
    ) {
        Ok(_) => PlanOutcome::Noop(reason),
        Err(error) => PlanOutcome::Fail {
            failure: RetryFailureKind::Transient,
            message: format!("cannot schedule the walk for a file and folder clash: {error}"),
        },
    }
}

/// The file, or the link, here that stands at the name of a folder
/// above `path` inside `local_root`, so that a download to `path` has
/// no folder to land in: the nearest folder above that exists is not a
/// folder. One stat when the parent is a folder.
fn a_file_above(local_root: &Path, path: &Path) -> Option<PathBuf> {
    for ancestor in path
        .ancestors()
        .skip(1)
        .take_while(|ancestor| *ancestor != local_root && ancestor.starts_with(local_root))
    {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata.is_dir() => return None,
            Ok(_) => return Some(ancestor.to_path_buf()),
            // Not there yet, or under a file: the folder above says.
            Err(_) => {}
        }
    }
    None
}

/// A download to `path` under the file here `file`, which holds the
/// name of a cloud folder. Nothing comes down while the file is there.
/// In `two-way`, a file that never synced over an entry that never
/// synced is a question for the user, with that entry as the reason;
/// the answer brings the folder down or keeps it in the cloud. The
/// question shows the cloud file as a stat on a worker reads it. While
/// a question shows a cloud file, or its answer is still to act, the
/// answer decides, and the download asks the cloud nothing. Any other
/// case goes to the walk, which compares the file with the folder: a
/// side that is as synced gives way, and a mirror replaces one side.
fn wait_for_the_file_above(
    state_db: &mut DurableStateDb,
    sync_mode: vapor_shared::SyncMode,
    file: PathBuf,
    path: &Path,
    remote_path: RemotePath,
    now: SystemTime,
) -> PlanOutcome {
    let read_failed = |error: StateDbError| PlanOutcome::Fail {
        failure: RetryFailureKind::Transient,
        message: format!("cannot read the index of a file and a folder: {error}"),
    };
    if sync_mode == vapor_shared::SyncMode::TwoWay {
        match (state_db.sync_index(&file), state_db.sync_index(path)) {
            (Ok(None), Ok(None)) => {
                return match state_db
                    .open_decision_question(crate::type_mismatch::DECISION_KIND, &file)
                {
                    Ok(Some(open))
                        if open.answered
                            || crate::type_mismatch::shows_a_file(&file, &open.question) =>
                    {
                        PlanOutcome::Noop(
                            "the user is asked about a file against a folder under this name; the answer decides",
                        )
                    }
                    Ok(_) => PlanOutcome::Probe {
                        request: Box::new(ProbeRequest {
                            remote_path,
                            want_stat: true,
                            hidden: HiddenObject::Unasked,
                            hash: ProbeHash::Never,
                            want_subtree_listing: false,
                            stat_also: None,
                            local_hashes_if_absent: None,
                            cloud_root_identity_of: None,
                        }),
                        pending: PendingPlan::UnderAFile { file },
                    },
                    Err(error) => read_failed(error),
                };
            }
            (Err(error), _) | (_, Err(error)) => return read_failed(error),
            _ => {}
        }
    }
    compare_folder_of_a_type_clash(
        state_db,
        &file,
        now,
        "a file here holds the name of a folder above; the walk compares them",
    )
}

/// Continuation of [`wait_for_the_file_above`] once the stat of the
/// cloud file under the file here returns: the question shows that
/// cloud file as the stat read it.
fn continue_plan_under_a_file(
    state_db: &mut DurableStateDb,
    file: PathBuf,
    path: &Path,
    probe: &ProbeResult,
    now: SystemTime,
) -> PlanOutcome {
    match probe.stat.as_ref() {
        Some(Ok(Some(entry))) if entry.kind == vapor_providers::RemoteEntryKind::File => {
            PlanOutcome::FileAgainstFolder(crate::type_mismatch::Met {
                name: file,
                shown: vec![crate::type_mismatch::Unvouched {
                    path: path.to_path_buf(),
                    since: crate::type_mismatch::Since::NeverSynced,
                    version: crate::type_mismatch::Version::of(entry),
                }],
                kept_by_a_deletion: false,
            })
        }
        Some(Ok(Some(_))) => compare_folder_of_a_type_clash(
            state_db,
            &file,
            now,
            "a file here holds the name of a folder above; the walk compares them",
        ),
        Some(Ok(None)) => PlanOutcome::Noop("the cloud file under a file here is gone"),
        Some(Err(error)) => PlanOutcome::Fail {
            failure: error.kind.retry_classification(),
            message: format!(
                "cannot stat the cloud file under a file here: {}",
                error.message
            ),
        },
        None => PlanOutcome::Fail {
            failure: RetryFailureKind::Transient,
            message: "internal error: the probe under a file here carried no stat".to_string(),
        },
    }
}

/// A content hash that the sync index recorded, or `None` for an empty
/// one. An empty hash is "not known": it is never a value to compare,
/// since no object's hash equals it and every guard built on it fails.
fn known_hash(hash: &str) -> Option<&str> {
    (!hash.is_empty()).then_some(hash)
}

/// Whether the cloud object is the one the index row recorded: its
/// tag, and the size and the time the row has for it. The tag alone is
/// no proof, since a program that keeps the tag can have written since,
/// and a row with no time of its object cannot vouch for one. The
/// probe of such a row reads the hash ([`probe_hash_for`]), and the
/// content decides.
fn is_the_recorded_object(
    index: &crate::state_db::SyncIndexEntry,
    remote_entry: &vapor_providers::RemoteEntry,
) -> bool {
    remote_entry.op_id.as_deref() == Some(index.last_op_id.as_str())
        && index.matches_remote(remote_entry.size_bytes, remote_entry.modified_at)
}

/// Whether `index` holds neither a hash nor a tag. Only the look at the
/// answer of a question writes such a row, for a cloud file whose
/// listing had neither.
fn holds_no_hash_and_no_tag(index: &crate::state_db::SyncIndexEntry) -> bool {
    known_hash(&index.content_hash).is_none() && index.last_op_id.is_empty()
}

/// Whether the cloud object is the one that a row with no hash and no
/// tag recorded: a file with no tag, the size and the time of the row,
/// and its id where both have one. The look that writes such a row
/// reads no content, so the row has nothing else to compare. Only a
/// deletion uses this: a write that keeps the size and the time is not
/// seen, and the object goes to the trash of the provider.
fn is_the_object_that_the_look_read(
    index: &crate::state_db::SyncIndexEntry,
    remote_entry: &vapor_providers::RemoteEntry,
) -> bool {
    holds_no_hash_and_no_tag(index)
        && remote_entry.kind == vapor_providers::RemoteEntryKind::File
        && remote_entry.op_id.as_deref().is_none_or(str::is_empty)
        && match (index.remote_id.as_deref(), remote_entry.id.as_deref()) {
            (Some(recorded), Some(id)) => recorded == id,
            _ => true,
        }
        && index.matches_remote(remote_entry.size_bytes, remote_entry.modified_at)
}

/// The hash that a planner's probe reads for a path with `index`: the
/// hash of an object whose tag is not the row's, and of any object when
/// the row has no time of its object. A stat that carries the hash
/// answers for it, with no request of its own.
fn probe_hash_for(index: &crate::state_db::SyncIndexEntry) -> ProbeHash {
    if index.remote_modified_at.is_none() {
        hash_of_any_object()
    } else {
        ProbeHash::IfDivergedFrom {
            index_op_id: index.last_op_id.clone(),
        }
    }
}

/// A probe that reads the hash of whatever object is at the path, when
/// its stat carries none: no object carries an empty tag, so every
/// object diverges from it.
fn hash_of_any_object() -> ProbeHash {
    ProbeHash::IfDivergedFrom {
        index_op_id: String::new(),
    }
}

/// Continuation of the Download planner probe: record the remote
/// writer's op-id (best-effort: a failed stat only disables the op-id
/// correlator for this path).
/// `approved`: an answer of the user, or the merge after an answer
/// about a root, asked for the download. It restores a file that this
/// device removed.
fn continue_plan_download(
    env: &mut ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    mut plan: TransferPlan,
    probe: &ProbeResult,
    approved: bool,
    now: SystemTime,
) -> PlanOutcome {
    if probe.found_hidden {
        // No one removed the object, and the mirror does not write the
        // cloud to bring it back. The file here stays as it is.
        return PlanOutcome::Noop("the cloud hides the object, and no one removed it");
    }
    let remote_entry = probe
        .stat
        .as_ref()
        .and_then(|stat| stat.as_ref().ok())
        .and_then(|entry| entry.as_ref());
    if remote_entry.is_some_and(|entry| entry.kind == vapor_providers::RemoteEntryKind::Directory) {
        // A directory has no payload to download. The path reached the
        // queue as a file (a pull-only restore of a folder this device
        // removed, a watcher event on a folder): the walk over its
        // parent materializes the children, or raises the type
        // mismatch when a local file stands at the name.
        let scope = plan
            .local_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| plan.local_path.clone());
        if let Err(error) = state_db.enqueue_intents_coalesced(
            &[(scope, PendingIntentKind::ReconcileSubtree, now)],
            crate::safeguards::IntentSource::Fresh,
        ) {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: format!("cannot schedule the walk for a remote directory: {error}"),
            };
        }
        return PlanOutcome::Noop(
            "remote object is a directory; its subtree is reconciled instead",
        );
    }
    if remote_entry.is_some()
        && env.sync_mode == vapor_shared::SyncMode::TwoWay
        && fs::symlink_metadata(&plan.local_path).is_ok_and(|metadata| metadata.is_dir())
        && !is_empty_folder(&plan.local_path)
    {
        // A file in the cloud, a folder with content here: the payload
        // has no place to land. When the folder was synced, the walk
        // already read the swap and queued the removal of its files,
        // and this download waits for them to leave. Asking for the
        // walk again would make it queue this download again, a loop
        // with no pause for as long as one file stays.
        if state_db
            .sync_index_has_rows_under(&plan.local_path)
            .unwrap_or(false)
        {
            return PlanOutcome::Defer {
                delay: Duration::from_secs(constants::engine::TYPE_CLASH_WAIT_SECONDS),
                reason: "waiting for the files of the folder that the cloud replaced to leave",
            };
        }
        // A folder that never synced: only the walk can say what it is.
        return compare_folder_of_a_type_clash(
            state_db,
            &plan.local_path,
            now,
            "this device holds a folder under this name; its folder is compared",
        );
    }
    plan.remote_op_id = remote_entry.and_then(|entry| entry.op_id.clone());
    plan.remote_size = remote_entry.map(|entry| entry.size_bytes);
    // An object that an upload of this install wrote, with no record of
    // the outcome: a local file at the path was saved after that upload
    // read it, or was removed since, so nothing comes down. Its hash
    // says whether the object still holds what the upload sent.
    if let Some(remote) = remote_entry
        && env.sync_mode == vapor_shared::SyncMode::TwoWay
        && let Some(index) =
            may_hold_an_unrecorded_upload(state_db, &plan.local_path, remote, !approved)
    {
        match remote.content_hash.as_deref() {
            Some(hash)
                if holds_an_unrecorded_upload_of_this_install(
                    state_db,
                    &plan.local_path,
                    index.as_ref(),
                    remote.op_id.as_deref(),
                    hash,
                ) =>
            {
                return send_the_local_save_instead(state_db, &plan.local_path, now);
            }
            Some(_) => {}
            None => {
                return PlanOutcome::Probe {
                    request: Box::new(ProbeRequest {
                        remote_path: plan.remote_path.clone(),
                        want_stat: true,
                        hidden: HiddenObject::Unasked,
                        hash: ProbeHash::Always,
                        want_subtree_listing: false,
                        stat_also: None,
                        local_hashes_if_absent: None,
                        cloud_root_identity_of: None,
                    }),
                    pending: PendingPlan::DownloadOwnWriteCheck { plan, index },
                };
            }
        }
    }
    // An object with the size of the content last synced here, while
    // the local file is here: the object may have been touched and not
    // changed (a `touch`, a rewrite with the same bytes). Its content
    // says so, and then there is nothing to download. A local edit
    // that waits for its upload must not become a conflict over it.
    // With the local file gone, the same content says that the file
    // was removed here: a change of the feed that came late (an echo
    // of an earlier upload) must not bring it back.
    if let Some(remote) = remote_entry
        && env.sync_mode == vapor_shared::SyncMode::TwoWay
        && let Some(index) =
            last_sync_the_remote_may_still_hold(state_db, &plan.local_path, remote, !approved)
    {
        return match remote.content_hash.as_deref() {
            Some(hash) if hash == index.content_hash => {
                keep_local_file_of_unchanged_remote(state_db, &plan, &index, remote, now)
            }
            Some(_) => PlanOutcome::Download(plan),
            None => PlanOutcome::Probe {
                request: Box::new(ProbeRequest {
                    remote_path: plan.remote_path.clone(),
                    want_stat: true,
                    hidden: HiddenObject::Unasked,
                    hash: ProbeHash::Always,
                    want_subtree_listing: false,
                    stat_also: None,
                    local_hashes_if_absent: None,
                    cloud_root_identity_of: None,
                }),
                pending: PendingPlan::DownloadUnchangedCheck { plan, index },
            },
        };
    }
    // A remote object with the size and mtime of a file this device
    // synced, while that file is still here untouched and the download
    // target is not: a cloud-side rename, most likely. The content is
    // confirmed (by the hash the backend reports, or a hash probe)
    // before anything is renamed.
    if let Some(remote) = remote_entry
        && env.sync_mode == vapor_shared::SyncMode::TwoWay
        && !crate::name_collision::exactly_present(&plan.local_path)
        && let Some(candidate) = local_move_candidate(state_db, &plan.local_path, remote)
        && let Some(old_name) = remote_path_of(state_db, env.local_root, &candidate.entry.path)
    {
        // The object is a moved one only when the candidate's own
        // object is gone. A copy that kept the time (`cp -p`, a Finder
        // duplicate) looks the same from here, and both names must end
        // up on this device then.
        return PlanOutcome::Probe {
            request: Box::new(ProbeRequest {
                remote_path: plan.remote_path.clone(),
                want_stat: true,
                hidden: HiddenObject::Unasked,
                hash: if remote.content_hash.is_some() {
                    ProbeHash::Never
                } else {
                    ProbeHash::Always
                },
                want_subtree_listing: false,
                stat_also: Some(old_name),
                local_hashes_if_absent: None,
                cloud_root_identity_of: None,
            }),
            pending: PendingPlan::DownloadMoveCheck { plan, candidate },
        };
    }
    PlanOutcome::Download(plan)
}

/// The index row of a download target whose cloud object may still
/// hold the content of the last sync: the row has a hash to compare,
/// the object has the size of that content, and the target is one that
/// a download may leave as it is.
fn last_sync_the_remote_may_still_hold(
    state_db: &DurableStateDb,
    target: &Path,
    remote: &vapor_providers::RemoteEntry,
    a_removal_counts: bool,
) -> Option<crate::state_db::SyncIndexEntry> {
    let index = state_db.synced_row(target).ok().flatten()?;
    (known_hash(&index.content_hash).is_some()
        && index.size_bytes == remote.size_bytes
        && a_download_may_leave(state_db, target, a_removal_counts))
    .then_some(index)
}

/// A regular file is at the target, or nothing at all when
/// `a_removal_counts`: the file was removed on this device then, and a
/// scan of its folder decides what the removal does. A row that an
/// ignore rule hid says nothing about a removal.
fn a_download_may_leave(state_db: &DurableStateDb, target: &Path, a_removal_counts: bool) -> bool {
    match fs::symlink_metadata(target) {
        Ok(metadata) => metadata.is_file() && crate::name_collision::exactly_present(target),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            a_removal_counts && !state_db.sync_index_was_hidden(target).unwrap_or(true)
        }
        Err(_) => false,
    }
}

/// Continuation of the unchanged check: the remote hash says whether
/// the object still holds the content last synced.
fn continue_download_unchanged_check(
    state_db: &mut DurableStateDb,
    mut plan: TransferPlan,
    index: crate::state_db::SyncIndexEntry,
    probe: &ProbeResult,
    now: SystemTime,
) -> PlanOutcome {
    let remote = probe
        .stat
        .as_ref()
        .and_then(|stat| stat.as_ref().ok())
        .and_then(|entry| entry.as_ref());
    let Some(remote) = remote else {
        return PlanOutcome::Download(plan);
    };
    plan.remote_op_id = remote.op_id.clone();
    plan.remote_size = Some(remote.size_bytes);
    if remote.size_bytes == index.size_bytes
        && probe.content_hash_ok().as_deref() == Some(index.content_hash.as_str())
    {
        keep_local_file_of_unchanged_remote(state_db, &plan, &index, remote, now)
    } else {
        PlanOutcome::Download(plan)
    }
}

/// The index row, or none, of a download target whose cloud object
/// carries the op-id of a recorded upload of this path that no row
/// holds, while the target is one that a download may leave as it is.
/// Whether the object still holds what that upload sent is for its
/// hash to say.
fn may_hold_an_unrecorded_upload(
    state_db: &DurableStateDb,
    target: &Path,
    remote: &vapor_providers::RemoteEntry,
    a_removal_counts: bool,
) -> Option<Option<crate::state_db::SyncIndexEntry>> {
    let op_id = remote.op_id.as_deref()?;
    let record = upload_record(state_db, target)?;
    let index = state_db.synced_row(target).ok()?;
    (record.uploads.iter().any(|(recorded, _)| recorded == op_id)
        && index.as_ref().is_none_or(|index| index.last_op_id != op_id)
        && a_download_may_leave(state_db, target, a_removal_counts))
    .then_some(index)
}

/// Continuation of the check for an upload of this install: the hash
/// of the object says whether it holds what that upload sent. When it
/// does not, the check of an untouched object follows, as the planner
/// makes it.
fn continue_download_own_write_check(
    state_db: &mut DurableStateDb,
    mut plan: TransferPlan,
    index: Option<crate::state_db::SyncIndexEntry>,
    probe: &ProbeResult,
    now: SystemTime,
) -> PlanOutcome {
    let Some(remote) = probe
        .stat
        .as_ref()
        .and_then(|stat| stat.as_ref().ok())
        .and_then(|entry| entry.as_ref())
    else {
        return PlanOutcome::Download(plan);
    };
    plan.remote_op_id = remote.op_id.clone();
    plan.remote_size = Some(remote.size_bytes);
    let Some(hash) = remote
        .content_hash
        .clone()
        .or_else(|| probe.content_hash_ok())
    else {
        return PlanOutcome::Download(plan);
    };
    if holds_an_unrecorded_upload_of_this_install(
        state_db,
        &plan.local_path,
        index.as_ref(),
        remote.op_id.as_deref(),
        &hash,
    ) {
        return send_the_local_save_instead(state_db, &plan.local_path, now);
    }
    match index {
        Some(index)
            if remote.size_bytes == index.size_bytes
                && known_hash(&index.content_hash) == Some(hash.as_str()) =>
        {
            keep_local_file_of_unchanged_remote(state_db, &plan, &index, remote, now)
        }
        _ => PlanOutcome::Download(plan),
    }
}

/// The cloud object holds an upload of this device that the index did
/// not record, and the local file was saved after it: the download
/// ends with nothing fetched, and the upload of the local file is
/// queued. The upload gate sends the file over the object, guarded, or
/// records the pair when the file still holds those bytes. A local
/// file that was removed since gets a scan of its folder instead.
fn send_the_local_save_instead(
    state_db: &mut DurableStateDb,
    local_path: &Path,
    now: SystemTime,
) -> PlanOutcome {
    if fs::symlink_metadata(local_path)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return match a_scan_decides_the_removal(state_db, local_path, now) {
            Ok(()) => PlanOutcome::Noop("the file was removed on this device"),
            Err(message) => PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message,
            },
        };
    }
    match state_db.enqueue_intents_coalesced(
        &[(local_path.to_path_buf(), PendingIntentKind::Upload, now)],
        crate::safeguards::IntentSource::Fresh,
    ) {
        Ok(_) => {
            crate::logging::info(
                "The cloud holds an earlier upload of this device that the index did not record; the local file goes up instead of a download",
                &[("path", local_path.display().to_string())],
            );
            PlanOutcome::Noop("the cloud holds an earlier upload of this device")
        }
        Err(error) => PlanOutcome::Fail {
            failure: RetryFailureKind::Transient,
            message: format!("cannot queue the upload of the local file: {error}"),
        },
    }
}

/// The cloud object of a download holds the content last synced: it
/// was touched, not changed. Nothing is downloaded and the local file
/// is not rewritten. The index takes the object's new time, so the
/// quick check passes again, and a local file that changed since the
/// last sync is the one change there is: its upload is queued.
fn keep_local_file_of_unchanged_remote(
    state_db: &mut DurableStateDb,
    plan: &TransferPlan,
    index: &crate::state_db::SyncIndexEntry,
    remote: &vapor_providers::RemoteEntry,
    now: SystemTime,
) -> PlanOutcome {
    match record_unchanged_remote(
        state_db,
        &plan.local_path,
        index,
        remote.modified_at,
        remote.op_id.as_deref(),
        now,
    ) {
        Ok(()) => PlanOutcome::Noop("the cloud copy holds the content last synced"),
        Err(message) => PlanOutcome::Fail {
            failure: RetryFailureKind::Transient,
            message,
        },
    }
}

fn record_unchanged_remote(
    state_db: &mut DurableStateDb,
    local_path: &Path,
    index: &crate::state_db::SyncIndexEntry,
    remote_modified_at: SystemTime,
    remote_op_id: Option<&str>,
    now: SystemTime,
) -> Result<(), String> {
    state_db
        .set_sync_index_remote_state(local_path, remote_modified_at, remote_op_id.unwrap_or(""))
        .map_err(|error| format!("cannot record the state of an unchanged cloud copy: {error}"))?;
    let local = fs::symlink_metadata(local_path);
    if local
        .as_ref()
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return a_scan_decides_the_removal(state_db, local_path, now);
    }
    let local_changed = local.is_ok_and(|metadata| {
        metadata.is_file() && !index.matches_local(metadata.len(), metadata.modified().ok())
    });
    if local_changed {
        state_db
            .enqueue_intents_coalesced(
                &[(local_path.to_path_buf(), PendingIntentKind::Upload, now)],
                crate::safeguards::IntentSource::Fresh,
            )
            .map_err(|error| format!("cannot queue the upload of the local edit: {error}"))?;
    }
    crate::logging::info(
        "The cloud copy holds the content last synced; nothing to download",
        &[
            ("path", local_path.display().to_string()),
            ("local_edit_queued", local_changed.to_string()),
        ],
    );
    Ok(())
}

/// A download found the file removed on this device and the cloud copy
/// as this device last synced or sent it: nothing comes down. A scan of
/// its folder decides what the removal does, as for a file removed
/// while no daemon watched. The watcher may never have reported it, and
/// a download is no place to decide a deletion.
fn a_scan_decides_the_removal(
    state_db: &mut DurableStateDb,
    local_path: &Path,
    now: SystemTime,
) -> Result<(), String> {
    let folder = local_path.parent().unwrap_or(local_path).to_path_buf();
    state_db
        .enqueue_intents_coalesced(
            &[(folder, PendingIntentKind::ReconcileSubtree, now)],
            crate::safeguards::IntentSource::Fresh,
        )
        .map_err(|error| format!("cannot schedule the scan of a file removed here: {error}"))?;
    crate::logging::info(
        "The file was removed on this device and the cloud copy holds what this device last synced or sent; nothing to download, a scan of its folder takes the removal to the cloud",
        &[("path", local_path.display().to_string())],
    );
    Ok(())
}

/// A synced local file the remote object could be the moved copy of:
/// same size, the remote mtime the index recorded, the local copy still
/// exactly what was last synced. The likeliest one, in the order of
/// [`DurableStateDb::move_candidates`]: the check that follows asks the
/// cloud about this one candidate only.
fn local_move_candidate(
    state_db: &DurableStateDb,
    target: &Path,
    remote: &vapor_providers::RemoteEntry,
) -> Option<crate::state_db::MoveCandidate> {
    let candidates = state_db
        .move_candidates(
            remote.size_bytes,
            remote.modified_at,
            remote.id.as_deref(),
            target.file_name().and_then(|name| name.to_str()),
        )
        .ok()?;
    candidates.into_iter().find(|candidate| {
        let entry = &candidate.entry;
        entry.path != target
            && crate::name_collision::exactly_present(&entry.path)
            && fs::symlink_metadata(&entry.path).is_ok_and(|metadata| {
                metadata.is_file() && entry.matches_local(metadata.len(), metadata.modified().ok())
            })
    })
}

/// Continuation of the move check: the remote hash confirms (or not)
/// that the object is the candidate's content.
fn continue_download_move_check(
    env: &mut ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    mut plan: TransferPlan,
    candidate: crate::state_db::MoveCandidate,
    probe: &ProbeResult,
    now: SystemTime,
) -> PlanOutcome {
    let crate::state_db::MoveCandidate {
        entry: candidate,
        chosen_by,
    } = candidate;
    let Some(remote) = probe
        .stat
        .as_ref()
        .and_then(|stat| stat.as_ref().ok())
        .and_then(|entry| entry.as_ref())
    else {
        return PlanOutcome::Download(plan);
    };
    plan.remote_op_id = remote.op_id.clone();
    plan.remote_size = Some(remote.size_bytes);
    // Only "no object" under the old name makes this a move. An object
    // there, or no answer, leaves a copy: the download brings it.
    let old_name_is_gone = matches!(probe.also_stat, Some(Ok(None)));
    let remote_hash = remote
        .content_hash
        .clone()
        .or_else(|| probe.content_hash_ok());
    let same_content = remote_hash.as_deref() == Some(candidate.content_hash.as_str());
    crate::logging::debug(
        "Checked whether a new cloud object is a synced file under another name",
        &[
            ("path", plan.local_path.display().to_string()),
            ("candidate", candidate.path.display().to_string()),
            ("chosen_by", chosen_by.label().to_string()),
            ("old_name_in_the_cloud", (!old_name_is_gone).to_string()),
            ("same_content", same_content.to_string()),
        ],
    );
    if old_name_is_gone && same_content {
        apply_local_move(env, state_db, plan, &candidate, remote, now)
    } else {
        PlanOutcome::Download(plan)
    }
}

/// The cloud object of a local file: the mirror of its path, or the
/// colliding name it is the alias of.
pub(crate) fn remote_path_of(
    state_db: &DurableStateDb,
    local_root: Option<&Path>,
    local_path: &Path,
) -> Option<RemotePath> {
    match state_db.alias_remote_for_local(local_path).ok()? {
        Some(text) => RemotePath::new(text).ok(),
        None => RemotePath::from_local(local_root?, local_path),
    }
}

/// Renames the synced local file into the download's target path and
/// re-keys its index row, so the cloud-side rename costs no transfer.
/// A rename that fails falls back to the download; the source's own
/// stale `ApplyRemoteDelete` finds nothing to remove when it runs.
fn apply_local_move(
    env: &mut ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    plan: TransferPlan,
    source: &crate::state_db::SyncIndexEntry,
    remote: &vapor_providers::RemoteEntry,
    now: SystemTime,
) -> PlanOutcome {
    // The candidate was chosen before the cloud was asked for the
    // hash. A file at its path in another root is no file of the
    // profile.
    if local_root_is_in_doubt(env, state_db) {
        return PlanOutcome::LocalRootSuspect;
    }
    // Links are no part of the sync, and the cloud was asked since the
    // paths were checked. With a link above the new path the rename
    // would put the file into another folder: the download is refused,
    // as the planner refuses it. With a link above the old path the
    // file is one of another folder: it stays, and the download brings
    // the object.
    if let Some(root) = env.local_root {
        if let Err(reason) = verify_within_local_root(root, &plan.local_path) {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Permanent,
                message: reason,
            };
        }
        if verify_within_local_root(root, &source.path).is_err() {
            return PlanOutcome::Download(plan);
        }
    }
    if let Some(parent) = plan.local_path.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return PlanOutcome::Download(plan);
    }
    // A hash probe may have run since the candidate was chosen. A
    // source that changed in that time is not the cloud object any
    // more, and a file that appeared at the target must not be
    // replaced: the download takes over, and it keeps both.
    let source_untouched = fs::symlink_metadata(&source.path).is_ok_and(|metadata| {
        metadata.is_file() && source.matches_local(metadata.len(), metadata.modified().ok())
    });
    if !source_untouched
        || vapor_platform::fs_ops::atomic_noclobber_rename(&source.path, &plan.local_path).is_err()
    {
        return PlanOutcome::Download(plan);
    }
    let _ = env.tags.remove(&source.path);
    let _ = vapor_platform::fs_ops::with_owner_write(&plan.local_path, || {
        env.tags.write_op_id(
            &plan.local_path,
            plan.remote_op_id.as_deref().unwrap_or(&plan.op_id),
        )
    });
    // The watcher reports the rename as a delete and a create; both
    // are this daemon's own writes.
    env.local_echoes.record_delete(path_key(&source.path), now);
    let local_modified_at = fs::symlink_metadata(&plan.local_path)
        .and_then(|metadata| metadata.modified())
        .ok();
    env.local_echoes.record_write(
        path_key(&plan.local_path),
        plan.remote_op_id.clone(),
        Some(source.content_hash.clone()),
        Some(source.size_bytes),
        local_modified_at,
        now,
    );
    write_sync_index_entry(
        state_db,
        &plan,
        &source.content_hash,
        source.size_bytes,
        local_modified_at,
        Some(remote.modified_at),
        plan.remote_op_id.as_deref().unwrap_or(""),
        now,
    );
    forget_deleted_path(state_db, &source.path);
    // The candidate can be another object with the same content: the
    // row takes the id of the object at its name.
    record_remote_id(
        state_db,
        &plan.local_path,
        remote.id.as_deref().or(source.remote_id.as_deref()),
    );
    ask_about_emptied_folder(env, state_db, &source.path, now);
    crate::logging::info(
        "Renamed the local file instead of downloading a moved cloud object",
        &[
            ("from", source.path.display().to_string()),
            ("to", plan.local_path.display().to_string()),
            ("bytes", source.size_bytes.to_string()),
        ],
    );
    PlanOutcome::MovedLocally
}

/// Continuation of the two-way ApplyRemoteDelete probe: a remote that
/// exists again makes the deletion stale; otherwise the local
/// preservation guard decides and the delete applies locally.
fn continue_apply_remote_delete(
    env: &mut ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    intent: &DurableIntentRecord,
    probe: &ProbeResult,
    asked_at: SystemTime,
    now: SystemTime,
) -> PlanOutcome {
    // Only a stat that answers "no object" confirms the deletion. An
    // error is not an answer: a vanished cloud root makes every probe
    // fail, and finishing deletions on that evidence would mirror a
    // missing root as the loss of every file under it.
    match probe.stat.as_ref() {
        Some(Ok(None)) => {}
        // A folder in the cloud where this device holds a file: the
        // file is gone there all the same, and a folder took its name.
        Some(Ok(Some(entry)))
            if entry.kind == vapor_providers::RemoteEntryKind::Directory
                && fs::symlink_metadata(&intent.path).is_ok_and(|metadata| metadata.is_file()) => {}
        Some(Ok(Some(_))) => {
            // The remote object was recreated after the deletion was
            // observed; completing the delete would remove a file that
            // is present remotely.
            return PlanOutcome::Noop("remote object exists again; deletion is stale");
        }
        Some(Err(error)) => {
            return PlanOutcome::Fail {
                failure: error.kind.retry_classification(),
                message: format!(
                    "cannot confirm the cloud deletion before removing the local copy: {}",
                    error.message
                ),
            };
        }
        None => {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: "internal error: remote-delete probe carried no remote stat".to_string(),
            };
        }
    }
    if let Some(outcome) = removal_must_not_go_on(env, state_db, intent, probe, asked_at, now) {
        return outcome;
    }
    if probe.local_hashes.cut_short() {
        // Not every touched file was read. Deciding now would keep a
        // file only because nobody looked at it.
        return PlanOutcome::Fail {
            failure: RetryFailureKind::Transient,
            message: "the check of the local files stopped while hashing is on hold".to_string(),
        };
    }
    match deletion_loses_to_local_state(state_db, intent, &probe.local_hashes) {
        Ok(Some(reason)) => return PlanOutcome::Noop(reason),
        Ok(None) => {}
        Err(message) => {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message,
            };
        }
    }
    let cloud_holds_a_folder = the_probe_found_a_cloud_folder(probe);
    let outcome =
        match apply_remote_delete_locally(env, state_db, &intent.path, &probe.local_hashes, now) {
            PlanOutcome::DiscardOnWorker { .. } => PlanOutcome::DiscardOnWorker {
                cloud_folder_waits: cloud_holds_a_folder,
            },
            other => other,
        };
    if matches!(outcome, PlanOutcome::AppliedLocally) {
        forget_deleted_path(state_db, &intent.path);
        ask_about_emptied_folder(env, state_db, &intent.path, now);
        if cloud_holds_a_folder {
            walk_the_cloud_folder_that_took_the_name(state_db, &intent.path, now);
        }
    }
    outcome
}

/// Whether the probe of a removal found a folder in the cloud at the
/// path, so that its walk follows the removal here.
fn the_probe_found_a_cloud_folder(probe: &ProbeResult) -> bool {
    matches!(
        probe.stat.as_ref(),
        Some(Ok(Some(entry))) if entry.kind == vapor_providers::RemoteEntryKind::Directory
    )
}

/// The cloud holds a folder under the name that a file had here: its
/// files come down now that the name is free here.
fn walk_the_cloud_folder_that_took_the_name(
    state_db: &mut DurableStateDb,
    path: &Path,
    now: SystemTime,
) {
    if let Err(error) = state_db.enqueue_intents_coalesced(
        &[(path.to_path_buf(), PendingIntentKind::ReconcileSubtree, now)],
        crate::safeguards::IntentSource::Fresh,
    ) {
        crate::logging::warning(
            "Could not queue the walk of a cloud folder that replaced a file",
            &[
                ("path", path.display().to_string()),
                ("error", error.to_string()),
            ],
        );
    }
}

fn is_empty_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
        && fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

/// Whether `path` is a file with one of the names that an OS writes
/// into a folder by itself (`.DS_Store` and the like).
fn is_os_folder_file(path: &Path, metadata: &fs::Metadata) -> bool {
    metadata.is_file()
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(constants::filtering::is_os_folder_file)
}

/// Whether the folder at `path` holds nothing that a user put there:
/// it is empty, or every entry in it is a file that an OS writes into
/// a folder by itself. A folder with any other entry (an ignored
/// build tree, a file that is not synced yet, a link) holds something.
pub(crate) fn holds_nothing_of_the_user(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
        && fs::read_dir(path).is_ok_and(|entries| {
            entries.into_iter().all(|entry| {
                entry.is_ok_and(|entry| {
                    fs::symlink_metadata(entry.path())
                        .is_ok_and(|metadata| is_os_folder_file(&entry.path(), &metadata))
                })
            })
        })
}

/// Makes the folder at `local_path` again, empty, after the cloud kept
/// it. Only inside a local root that is there: a missing root is never
/// made again here, and a folder that cannot be made stays out until
/// the next walk. A file or a link that took the name of the folder,
/// or of a folder on the way, stays as it is, and no folder is made.
fn make_kept_folder_again(local_root: Option<&Path>, local_path: &Path) -> Result<(), String> {
    let Some(root) = local_root.filter(|root| root.is_dir()) else {
        return Err("the local root is not there".to_string());
    };
    let taken = local_path
        .ancestors()
        .take_while(|path| *path != root)
        .any(|path| fs::symlink_metadata(path).is_ok_and(|metadata| !metadata.is_dir()));
    if taken {
        return Ok(());
    }
    verify_within_local_root(root, local_path)?;
    fs::create_dir_all(local_path).map_err(|error| error.to_string())
}

/// A cloud-side move or removal just took `gone` out of its folder, or
/// a download of `gone` whose cloud object is gone took its staging
/// file out. If that left nothing of the user in the folder, the folder
/// may be gone from the cloud too (it was renamed there, or removed
/// with what it held), and the file-only engine has no event of its own
/// for that.
/// The folder gets the question every cloud deletion gets: the planner
/// asks the cloud, and removes the folder only when the cloud has none
/// and nothing in it is unsynced. A folder the cloud still has stays,
/// and so does one the user put a file into in the meantime.
///
/// A folder that holds only files which an OS writes into a folder by
/// itself is asked about like an empty one, and those files go to the
/// trash with it. A folder with any other entry is not asked about:
/// what is left in it is the user's, and it stays as it is.
fn ask_about_emptied_folder(
    env: &ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    gone: &Path,
    now: SystemTime,
) {
    ask_about_folder_that_lost(state_db, env.local_root, env.sync_mode, gone, now);
}

/// [`ask_about_emptied_folder`] for a caller with no execution
/// environment: the rename of an entry that got another place in the
/// cloud takes it out of its folder too.
pub(crate) fn ask_about_folder_that_lost(
    state_db: &mut DurableStateDb,
    local_root: Option<&Path>,
    sync_mode: vapor_shared::SyncMode,
    gone: &Path,
    now: SystemTime,
) {
    if sync_mode != vapor_shared::SyncMode::TwoWay {
        return;
    }
    let (Some(folder), Some(root)) = (gone.parent(), local_root) else {
        return;
    };
    if folder == root || !folder.starts_with(root) || !holds_nothing_of_the_user(folder) {
        return;
    }
    if let Err(error) = state_db.enqueue_intents_coalesced(
        &[(
            folder.to_path_buf(),
            PendingIntentKind::ApplyRemoteDelete,
            now,
        )],
        crate::safeguards::IntentSource::Fresh,
    ) {
        crate::logging::warning(
            "Could not queue the check of a folder that a cloud change emptied",
            &[
                ("path", folder.display().to_string()),
                ("error", error.to_string()),
            ],
        );
    }
}

/// Continuation of the one-way ApplyRemoteDelete probe: the mirror
/// removes the local entry, whatever it holds, once the cloud root is
/// known to be the folder the profile adopted. A folder or a file that
/// the cloud holds again is compared and not removed.
fn continue_mirror_remote_delete(
    env: &mut ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    intent: &DurableIntentRecord,
    probe: &ProbeResult,
    asked_at: SystemTime,
    now: SystemTime,
) -> PlanOutcome {
    match probe.stat.as_ref() {
        // No one removed the object: the cloud hides it, and the mirror
        // does not write the cloud to bring it back. A walk of a hidden
        // folder would read it as empty, so nothing is compared.
        Some(Ok(Some(_))) if probe.found_hidden => {
            return PlanOutcome::Noop("the cloud hides the object, and no one removed it");
        }
        // A folder in the cloud where this device holds a file: the
        // file goes, and the folder comes down once the name is free.
        Some(Ok(Some(entry)))
            if entry.kind == vapor_providers::RemoteEntryKind::Directory
                && fs::symlink_metadata(&intent.path).is_ok_and(|metadata| metadata.is_file()) => {}
        // The cloud holds the folder again. What is in it there is not
        // removed here: a walk compares the two folders, and removes
        // what only this device holds.
        Some(Ok(Some(entry))) if entry.kind == vapor_providers::RemoteEntryKind::Directory => {
            if let Err(error) = state_db.enqueue_intents_coalesced(
                &[(
                    intent.path.clone(),
                    PendingIntentKind::ReconcileSubtree,
                    now,
                )],
                crate::safeguards::IntentSource::Fresh,
            ) {
                return PlanOutcome::Fail {
                    failure: RetryFailureKind::Transient,
                    message: format!("cannot queue the walk of a folder that is back: {error}"),
                };
            }
            return PlanOutcome::Noop("the cloud holds the folder again; it is compared instead");
        }
        // The cloud holds a file at the path again, or it took a mark
        // off one with no change in the feed. Its download compares it
        // with the file here. A folder here goes, below: a file has no
        // place in it.
        Some(Ok(Some(_)))
            if !fs::symlink_metadata(&intent.path).is_ok_and(|meta| meta.is_dir()) =>
        {
            if let Err(error) = state_db.enqueue_intents_coalesced(
                &[(intent.path.clone(), PendingIntentKind::Download, now)],
                crate::safeguards::IntentSource::Fresh,
            ) {
                return PlanOutcome::Fail {
                    failure: RetryFailureKind::Transient,
                    message: format!("cannot queue the download of a file that is back: {error}"),
                };
            }
            return PlanOutcome::Noop("the cloud holds the file; its download compares it instead");
        }
        // An error is no answer, as for a two-way removal.
        Some(Err(error)) => {
            return PlanOutcome::Fail {
                failure: error.kind.retry_classification(),
                message: format!(
                    "cannot confirm the cloud deletion before removing the local folder: {}",
                    error.message
                ),
            };
        }
        // No object, or a file where this device holds a folder: its
        // download is in the queue behind this removal.
        Some(Ok(_)) | None => {}
    }
    if let Some(outcome) = removal_must_not_go_on(env, state_db, intent, probe, asked_at, now) {
        return outcome;
    }
    // A file in the cloud where this device holds a folder is no folder
    // to walk: its download is in the queue.
    let cloud_holds_a_folder = the_probe_found_a_cloud_folder(probe);
    let outcome = match apply_remote_delete_locally(
        env,
        state_db,
        &intent.path,
        &LocalHashes::default(),
        now,
    ) {
        PlanOutcome::DiscardOnWorker { .. } => PlanOutcome::DiscardOnWorker {
            cloud_folder_waits: cloud_holds_a_folder,
        },
        other => other,
    };
    if matches!(outcome, PlanOutcome::AppliedLocally) {
        forget_deleted_path(state_db, &intent.path);
        if cloud_holds_a_folder {
            walk_the_cloud_folder_that_took_the_name(state_db, &intent.path, now);
        }
    }
    outcome
}

/// What stops the local removal that a cloud deletion asked for, once
/// its probe is back: the deletion was withdrawn, the provider refused
/// the read of the cloud root for a reason of its own, the cloud root
/// is not known to be the folder the profile adopted, the cloud
/// removed something while the probe ran, or the index changed under
/// the path after the probe was sent at `asked_at`.
fn removal_must_not_go_on(
    env: &ExecutionEnv<'_>,
    state_db: &DurableStateDb,
    intent: &DurableIntentRecord,
    probe: &ProbeResult,
    asked_at: SystemTime,
    now: SystemTime,
) -> Option<PlanOutcome> {
    // A root recovery drops queued deletions while this one may be in
    // flight; the dropped row is the answer.
    match state_db.intent_is_queued(intent.id) {
        Ok(true) => {}
        Ok(false) => return Some(PlanOutcome::Noop("deletion withdrawn while its probe ran")),
        Err(error) => {
            return Some(PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: format!("cannot re-read the deletion intent: {error}"),
            });
        }
    }
    // A rate limit or a refused sign-in says nothing about the root.
    // It takes the path of every other provider call, with the
    // slowdown or the sign-in hold that belongs to it.
    if let Some(Err(error)) = probe.cloud_root_identity.as_ref()
        && matches!(
            error.kind,
            vapor_shared::ProviderErrorKind::RateLimited { .. }
                | vapor_shared::ProviderErrorKind::Authentication
        )
    {
        return Some(PlanOutcome::Fail {
            failure: error.kind.retry_classification(),
            message: format!(
                "cannot confirm the cloud folder before removing the local copy: {}",
                error.message
            ),
        });
    }
    // "No object" came from whatever folder is at the cloud root now.
    // In a root that was swapped, every file is "gone".
    if !cloud_root_is_adopted(state_db, probe.cloud_root_identity.as_ref()) {
        return Some(PlanOutcome::CloudRootSuspect);
    }
    // The feed reported a removal while the cloud was asked: the
    // answer may be the first sign of a root that is on its way out.
    if let Some(delay) = cloud_removal_wait(env, intent, now) {
        return Some(PlanOutcome::Hold {
            delay,
            reason: constants::engine::CLOUD_REMOVAL_WAIT_REASON,
        });
    }
    // The answer of the cloud is as old as the question. A row at or
    // under the path that was written since (an upload of this device
    // that completed, a file that was moved in) describes content that
    // the cloud got after it answered, and the removal would take a
    // file that the cloud holds. The cloud is asked again.
    match state_db.sync_index_written_since(&intent.path, asked_at) {
        Ok(false) => None,
        Ok(true) => Some(PlanOutcome::Defer {
            delay: Duration::from_secs(constants::engine::FOLDER_DELETE_WAIT_SECONDS),
            reason: "the index changed under the path while the cloud was asked",
        }),
        Err(error) => Some(PlanOutcome::Fail {
            failure: RetryFailureKind::Transient,
            message: format!("cannot read the sync index before a removal: {error}"),
        }),
    }
}

/// A download that leaves the queue says so, and the record of cloud
/// sizes then holds the queued downloads only.
fn note_download_ended(intent: &DurableIntentRecord, report: &mut StagedExecutorReport) {
    if intent.kind == PendingIntentKind::Download {
        report.downloads_ended.push(intent.path.clone());
    }
}

/// How long the deletion of a synced file has waited for a transfer
/// of its size or for a walk, either of which can find the same file
/// under a new name. The wait counts from the later of two moments:
/// the deletion was queued, or this run started to sync.
fn rename_half_age(
    env: &ExecutionEnv<'_>,
    intent: &DurableIntentRecord,
    now: SystemTime,
) -> Duration {
    now.duration_since(intent.enqueued_at.max(env.syncing_since))
        .unwrap_or_default()
}

/// Whether the deletion of a synced file may still wait for a transfer
/// of its size or for a walk.
fn rename_half_can_wait(
    env: &ExecutionEnv<'_>,
    intent: &DurableIntentRecord,
    now: SystemTime,
) -> bool {
    rename_half_age(env, intent, now)
        < Duration::from_secs(constants::engine::RENAME_HALF_WAIT_MAX_SECONDS)
}

/// The wait of a deletion for a transfer of its size, or for a walk
/// that runs. It ends by itself, so it counts as no try and no wait.
fn rename_half_hold(
    env: &ExecutionEnv<'_>,
    intent: &DurableIntentRecord,
    now: SystemTime,
    reason: &'static str,
) -> PlanOutcome {
    PlanOutcome::Hold {
        delay: rename_half_delay(rename_half_age(env, intent, now)),
        reason,
    }
}

/// When a deletion that waits for a transfer of its size is planned
/// again: after as long as it has waited, from the settle window up to
/// the longest delay, and never after the end of its wait. So it goes
/// at most the longest delay after the transfer left the queue.
fn rename_half_delay(age: Duration) -> Duration {
    let first = Duration::from_secs(constants::engine::MOVE_SETTLE_DELAY_SECONDS);
    let longest = Duration::from_secs(constants::engine::RENAME_HALF_WAIT_LONGEST_DELAY_SECONDS);
    let end = Duration::from_secs(constants::engine::RENAME_HALF_WAIT_MAX_SECONDS);
    age.clamp(first, longest).min(end.saturating_sub(age))
}

/// Puts the work `intent` back when the cloud gave a folder at or above
/// its path other capitals after its plan: a cloud that matches names
/// exactly would make a second folder for an upload. The work waits for
/// the rename, as work planned now does. `true` says that it was put
/// back.
fn waits_for_new_capitals(
    state_db: &mut DurableStateDb,
    env: &ExecutionEnv<'_>,
    intent: &DurableIntentRecord,
    now: SystemTime,
    report: &mut StagedExecutorReport,
) -> Result<bool, StateDbError> {
    let Some(delay) = env.spelling_waits.hold(&intent.path, now) else {
        return Ok(false);
    };
    state_db.requeue_leased(
        intent.id,
        now + delay,
        Some(constants::engine::SPELLING_WAIT_REASON),
    )?;
    report.retried += 1;
    Ok(true)
}

/// How long the removal on this device that a cloud deletion asked for
/// waits before it is looked at again, or `None` when it goes on now.
/// It waits while the deletion is younger than the quiet, and while
/// the changes feed says that the cloud may still be removing. The
/// wait has an end: after `CLOUD_REMOVAL_SETTLE_MAX_SECONDS`, the
/// removal goes on with the look of that moment. The time counts from
/// the latest of the time of the change, the time this run took it
/// from the feed, and the time the profile last started to sync. The
/// time of the change alone can be older than the wait when it arrives.
fn cloud_removal_wait(
    env: &ExecutionEnv<'_>,
    intent: &DurableIntentRecord,
    now: SystemTime,
) -> Option<Duration> {
    let taken = env
        .cloud_removals_taken
        .get(&intent.path)
        .copied()
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let waited = now
        .duration_since(intent.enqueued_at.max(env.syncing_since).max(taken))
        .unwrap_or_default();
    if waited >= Duration::from_secs(constants::engine::CLOUD_REMOVAL_SETTLE_MAX_SECONDS) {
        return None;
    }
    let age = now.duration_since(intent.enqueued_at).unwrap_or_default();
    let young = Duration::from_secs(constants::engine::CLOUD_REMOVAL_SETTLE_SECONDS)
        .checked_sub(age)
        .filter(|left| !left.is_zero());
    env.cloud_removals_settle_in.max(young)
}

/// Whether the cloud root is the folder the profile adopted, from the
/// identity a worker read after the call that found an object gone.
/// `None` means nothing was read because no cloud root is configured
/// (a fixture). A profile that adopted no root has nothing to compare.
/// Anything else that is not the recorded identity (another folder, no
/// folder, no answer) vouches for nothing: the removal waits.
pub(crate) fn cloud_root_is_adopted(
    state_db: &DurableStateDb,
    identity: Option<&crate::provider_jobs::CloudRootIdentity>,
) -> bool {
    use crate::root_identity::{RootSide, RootStatus, classify_cloud_probe, recorded_identity};
    let Some(identity) = identity else {
        return true;
    };
    match recorded_identity(state_db, RootSide::Cloud) {
        Ok(None) => true,
        Ok(Some(recorded)) => matches!(
            classify_cloud_probe(&recorded, identity.clone()),
            RootStatus::Ready
        ),
        Err(_) => false,
    }
}

/// A local file that lost a race of uploads, on its way to its
/// conflict name.
struct ConflictRename {
    from: PathBuf,
    to: PathBuf,
    at: SystemTime,
}

impl StagedExecutor {
    /// Keep-both resolution when the local side lost an upload race: the
    /// local loser goes to its conflict-copy path, an upload for the
    /// copy and a download of the cloud version are queued, and the
    /// index row and the upload record of the path go. Deterministic:
    /// the conflict path derives from the device id and the intent's
    /// durable event time.
    ///
    /// The file keeps its name until the writes of the tick are saved
    /// ([`Self::hold_until_saved`]). A name that is empty while its row
    /// is still on disk reads as a removal made on this device, and the
    /// next walk would delete the cloud version. A crash before the save
    /// loses the writes and the rename together, and the upload runs
    /// again. A crash after it leaves the file at its name with no row,
    /// and the download that waits keeps both versions.
    fn resolve_upload_conflict(
        &mut self,
        env: &mut ExecutionEnv<'_>,
        state_db: &mut DurableStateDb,
        intent: &DurableIntentRecord,
        now: SystemTime,
    ) -> PlanOutcome {
        match fs::symlink_metadata(&intent.path) {
            Ok(_) => {}
            // The local loser vanished mid-conflict: nothing to keep.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return PlanOutcome::Noop("local file vanished during conflict resolution");
            }
            Err(error) => {
                return PlanOutcome::Fail {
                    failure: RetryFailureKind::Transient,
                    message: format!("cannot read the local file of a conflict: {error}"),
                };
            }
        }
        let timestamp_ms = intent
            .enqueued_at
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0);
        let conflict_local = crate::conflict::conflict_copy_path(
            &intent.path,
            env.device_id,
            timestamp_ms,
            |candidate: &Path| {
                candidate.exists() || self.a_held_rename_names(&path_in_work_key(candidate))
            },
        );
        if let Err(error) = state_db.enqueue_intents_coalesced(
            &[(intent.path.clone(), PendingIntentKind::Download, now)],
            crate::safeguards::IntentSource::Fresh,
        ) {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: format!("cannot enqueue conflict canonical-restore download: {error}"),
            };
        }
        // The index entry described the pre-conflict canonical; it no
        // longer holds for either path. While it stays, the file keeps
        // its name.
        if let Err(error) = state_db.remove_sync_index(&intent.path) {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: format!("cannot clear the sync index entry of a conflict: {error}"),
            };
        }
        forget_upload_record(state_db, &intent.path);
        if let Err(error) = state_db.enqueue_intents_coalesced(
            &[(conflict_local.clone(), PendingIntentKind::Upload, now)],
            crate::safeguards::IntentSource::Fresh,
        ) {
            return PlanOutcome::Fail {
                failure: RetryFailureKind::Transient,
                message: format!("cannot enqueue conflict-copy upload: {error}"),
            };
        }
        let rename = ConflictRename {
            from: intent.path.clone(),
            to: conflict_local,
            at: now,
        };
        match &mut self.held_conflict_renames {
            Some(held) => held.push(rename),
            None => rename_to_the_conflict_name(&rename, env.local_echoes, env.tags),
        }
        PlanOutcome::ConflictResolved
    }
}

/// Moves a local file that lost a race of uploads to its conflict name.
/// Its index row is gone, and a download of the cloud version waits:
/// when the rename fails, the file stays at its name with no row, and
/// that download keeps both versions.
fn rename_to_the_conflict_name(
    rename: &ConflictRename,
    local_echoes: &mut SelfWriteCache,
    tags: &OpIdTagStore,
) {
    if let Err(error) = fs_ops::atomic_noclobber_rename(&rename.from, &rename.to) {
        crate::logging::warning(
            "Could not move a local file to its conflict name; the download of the cloud version keeps both",
            &[
                ("path", rename.from.display().to_string()),
                ("conflict_copy", rename.to.display().to_string()),
                ("error", error.to_string()),
            ],
        );
        return;
    }
    // The rename emits Removed(original): an echo of our own write.
    local_echoes.record_delete(path_key(&rename.from), rename.at);
    let _ = tags.relocate_side_file(&rename.from, &rename.to);
    crate::logging::warning(
        "Resolved concurrent divergence by keeping both versions",
        &[
            ("canonical", rename.from.display().to_string()),
            ("conflict_copy", rename.to.display().to_string()),
        ],
    );
}

/// Deletion guard: returns the preservation reason when a remote
/// deletion must NOT apply to the local file, `None` when the deletion
/// may proceed.
fn deletion_loses_to_local_state(
    state_db: &mut DurableStateDb,
    intent: &DurableIntentRecord,
    local_hashes: &LocalHashes,
) -> Result<Option<&'static str>, String> {
    let metadata = match fs::symlink_metadata(&intent.path) {
        Ok(metadata) if metadata.is_file() => metadata,
        // Directories and absent paths have no unsynced content to
        // preserve; the apply path handles them.
        _ => return Ok(None),
    };
    let Some(index) = state_db
        .synced_row(&intent.path)
        .map_err(|error| format!("cannot read sync index: {error}"))?
    else {
        return Ok(Some(
            "preserving local file of unknown provenance over a remote deletion",
        ));
    };
    if index.updated_at > intent.enqueued_at {
        return Ok(Some(
            "remote deletion is older than the last sync of this path",
        ));
    }
    if differs_from_indexed_content(&intent.path, &metadata, &index, local_hashes) {
        return Ok(Some(
            "local file was modified after the last sync; modification wins over deletion",
        ));
    }
    Ok(None)
}

/// Whether a local file holds other content than the index recorded.
/// The size and the quick check answer for most files. A file with the
/// indexed size and another modification time is decided by its
/// content, which only the probe's worker reads. With no hash from it
/// for the file as it is now (a large file, a file that changed after
/// the worker read it, a file it could not read) the file counts as
/// changed, which is the side that keeps data: the file survives and an
/// upload compares it off the thread.
fn differs_from_indexed_content(
    path: &Path,
    metadata: &fs::Metadata,
    index: &crate::state_db::SyncIndexEntry,
    local_hashes: &LocalHashes,
) -> bool {
    let (size_bytes, modified_at) = (metadata.len(), metadata.modified().ok());
    if size_bytes != index.size_bytes {
        return true;
    }
    if index.matches_local(size_bytes, modified_at) {
        return false;
    }
    local_hashes.hash_of(path, size_bytes, modified_at) != Some(index.content_hash.as_str())
}

/// The index rows a cloud deletion of `path` is checked against: the
/// row of a file, every row under a folder. The probe's worker reads
/// the files among them that only their content can clear.
fn touched_file_check(
    state_db: &DurableStateDb,
    path: &Path,
    algorithm: vapor_providers::HashAlgorithm,
) -> TouchedFileCheck {
    // A row that cannot be read leaves its file unread, and an unread
    // file is kept.
    let rows = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            state_db.sync_index_rows_under(path).unwrap_or_default()
        }
        Ok(metadata) if metadata.is_file() => state_db
            .sync_index(path)
            .ok()
            .flatten()
            .into_iter()
            .collect(),
        _ => Vec::new(),
    };
    TouchedFileCheck { rows, algorithm }
}

/// What a download worker needs to compare the local file its payload
/// displaces. A two-way apply keeps both when the bytes differ; a
/// `pull-only` mirror overwrites and counts a revert. A `push-only`
/// profile downloads nothing.
fn displaced_file_check(
    env: &ExecutionEnv<'_>,
    state_db: &DurableStateDb,
    plan: &TransferPlan,
) -> Option<DisplacedFileCheck> {
    (env.sync_mode != vapor_shared::SyncMode::PushOnly).then(|| DisplacedFileCheck {
        local_path: plan.local_path.clone(),
        index: state_db.synced_row(&plan.local_path).ok().flatten(),
        algorithm: env.hash_algorithm,
    })
}

/// Tells the provider about a write of this device whose outcome the
/// index never got. The cloud object at the path of `plan` holds
/// `content_hash` and carries `cloud_op_id`, a tag that this device
/// gave out for this profile, and the index row of the path records
/// another tag and another hash: the upload landed in a daemon that
/// stopped before it stored the outcome. A provider that owes work
/// after a write owes it for that one
/// (`Provider::note_unrecorded_write`).
///
/// The tag alone decides, so the call comes whatever the local file
/// holds now. Bytes that another device put in the cloud carry the
/// tag of that device, and bytes from a program that sets no tag carry
/// none: no call (the same checkout on two devices is such a case). A
/// row whose object was left as it was holds the tag of that object,
/// so a later write of a program that keeps the tag gives no call
/// either.
///
/// The call names the content that the upload sent, which is not
/// always what the object holds: a program that keeps the tag can have
/// written the object again before this start. The record of the
/// upload holds the hash that it sent, and the provider looks for that
/// write. With no record of that upload, the hash of the object stands
/// for it.
///
/// With no row, or a row with no hash, there is no base that a write
/// could have replaced: no call. Until the row records the object, a
/// plan that runs again makes the call again; the provider starts no
/// second piece of work for one write.
fn note_own_write_the_index_does_not_know(
    app: &DaemonApp,
    state_db: &DurableStateDb,
    env: &ExecutionEnv<'_>,
    plan: &TransferPlan,
    content_hash: &str,
    cloud_op_id: Option<&str>,
) {
    let Some(cloud_op_id) = cloud_op_id
        .filter(|op_id| op_id.starts_with(&own_op_id_prefix(env.device_id, env.profile_id)))
    else {
        return;
    };
    let Ok(Some(index)) = state_db.synced_row(&plan.local_path) else {
        return;
    };
    if index.last_op_id == cloud_op_id {
        return;
    }
    let Some(base_hash) = known_hash(&index.content_hash) else {
        return;
    };
    if base_hash == content_hash {
        return;
    }
    let (sent_hash, sent_after) = upload_record(state_db, &plan.local_path)
        .and_then(|record| {
            let sent_after = record.left_after(cloud_op_id);
            record
                .uploads
                .into_iter()
                .find(|(op_id, _)| op_id == cloud_op_id)
                .map(|(_, sent_hash)| (Some(sent_hash), sent_after))
        })
        .unwrap_or_default();
    crate::logging::debug(
        "The cloud holds a write of this device that the sync index did not record; telling the provider",
        &[("path", plan.local_path.display().to_string())],
    );
    app.provider().note_unrecorded_write(
        &plan.remote_path,
        base_hash,
        sent_hash.as_deref().unwrap_or(content_hash),
        cloud_op_id,
        sent_after,
    );
}

/// Tells the provider of the uploads of this device that were to make
/// the object at the path of `plan`, and whose outcome no run recorded
/// (`Provider::note_unrecorded_create`). The path has an object and no
/// index row, and this device wrote each upload down before it went
/// out: a daemon stopped before it stored what became of them.
///
/// The record decides, and not the object that the path names. On a
/// backend where two objects can have one name, the path can name the
/// object that another device made first, with the object of this
/// device next to it, so the call comes for every upload in the record
/// and whatever tag the object carries.
///
/// The row that follows the look takes the record with it. Until then
/// a look that runs again makes the calls again; the provider starts no
/// second piece of work for one upload.
fn note_creates_the_index_does_not_know(
    app: &DaemonApp,
    state_db: &DurableStateDb,
    plan: &TransferPlan,
) {
    if !matches!(state_db.synced_row(&plan.local_path), Ok(None)) {
        return;
    }
    let Some(record) = upload_record(state_db, &plan.local_path) else {
        return;
    };
    for (op_id, content_hash) in &record.uploads {
        app.provider()
            .note_unrecorded_create(&plan.remote_path, content_hash, op_id);
    }
}

/// Records the post-upload sync-index entry; failures are logged, not
/// fatal (the next transfer overwrites the entry, and a stale index
/// resolves through the conflict-verification path).
fn record_upload_index(
    state_db: &mut DurableStateDb,
    plan: &TransferPlan,
    content_hash: &str,
    size_bytes: u64,
    remote_modified_at: Option<SystemTime>,
    last_op_id: &str,
    now: SystemTime,
) {
    write_sync_index_entry(
        state_db,
        plan,
        content_hash,
        size_bytes,
        local_time_of_the_hashed_file(plan),
        remote_modified_at,
        last_op_id,
        now,
    );
}

/// The local modification time for an index row that holds the hash
/// which `plan` read: the time of the file now, when the file is as it
/// was at that read. A file that changed since (a save during the
/// transfer) gets no time. With the time of the save next to the hash
/// from before it, the quick check would pass on the row, and the save
/// would stay on this device. A row with no time makes the next look
/// read the file.
fn local_time_of_the_hashed_file(plan: &TransferPlan) -> Option<SystemTime> {
    let current = fs::symlink_metadata(&plan.local_path).ok();
    let current_mtime = current
        .as_ref()
        .and_then(|metadata| metadata.modified().ok());
    let current_size = current.as_ref().map(fs::Metadata::len);
    match plan.hashed_local_state {
        Some((hashed_size, hashed_mtime))
            if current_size == Some(hashed_size) && current_mtime == hashed_mtime =>
        {
            current_mtime
        }
        Some(_) => None,
        None => current_mtime,
    }
}

/// The op-id for the index row of a file whose cloud object this
/// intent did not write: the content was there already. `seen` is the
/// tag that a lookup of this intent found on the object (`Some(None)`
/// for an object with no tag). With no lookup the row keeps the tag it
/// has. The op-id of the intent itself is on no object, and a row that
/// held it would never match the object again.
fn op_id_of_an_object_left_as_it_is(
    state_db: &DurableStateDb,
    plan: &TransferPlan,
    seen: Option<Option<&str>>,
) -> String {
    match seen {
        Some(tag) => tag.unwrap_or("").to_string(),
        None => state_db
            .sync_index(&plan.local_path)
            .ok()
            .flatten()
            .map(|row| row.last_op_id)
            .unwrap_or_default(),
    }
}

fn record_download_index(
    state_db: &mut DurableStateDb,
    plan: &TransferPlan,
    content_hash: &str,
    size_bytes: u64,
    remote_modified_at: Option<SystemTime>,
    now: SystemTime,
) {
    // We just wrote this file; its current mtime describes exactly the
    // content we applied, so the mtime fast-path is safe to record.
    let local_modified_at = fs::symlink_metadata(&plan.local_path)
        .and_then(|metadata| metadata.modified())
        .ok();
    // Record the REMOTE object's op-id (whoever wrote it), not this
    // device's download id, so a later upload of this path correlates by
    // op-id. An untagged remote records an empty id (never matches), which
    // correctly falls through to the hash comparison.
    let last_op_id = plan.remote_op_id.as_deref().unwrap_or("");
    write_sync_index_entry(
        state_db,
        plan,
        content_hash,
        size_bytes,
        local_modified_at,
        remote_modified_at,
        last_op_id,
        now,
    );
}

#[allow(clippy::too_many_arguments)]
fn write_sync_index_entry(
    state_db: &mut DurableStateDb,
    plan: &TransferPlan,
    content_hash: &str,
    size_bytes: u64,
    local_modified_at: Option<SystemTime>,
    remote_modified_at: Option<SystemTime>,
    last_op_id: &str,
    now: SystemTime,
) {
    if let Err(error) = state_db.set_sync_index(
        &plan.local_path,
        content_hash,
        size_bytes,
        local_modified_at,
        remote_modified_at,
        last_op_id,
        now,
    ) {
        crate::logging::warning(
            "Could not record post-transfer sync index entry",
            &[("error", error.to_string())],
        );
    }
    forget_upload_record(state_db, &plan.local_path);
}

/// Records the id that the provider has for the cloud object of the
/// synced file `local_path`, when it has one. A failure is logged and
/// not fatal: the next scan that lists the file writes the id.
fn record_remote_id(state_db: &mut DurableStateDb, local_path: &Path, remote_id: Option<&str>) {
    let Some(remote_id) = remote_id else {
        return;
    };
    if let Err(error) = state_db.set_sync_index_remote_id(local_path, remote_id) {
        crate::logging::warning(
            "Could not record the id of a cloud object in the sync index",
            &[("error", error.to_string())],
        );
    }
}

/// Records the id of each folder that the transfer of `transferred`
/// went through, for a folder that the index knows nothing of: no id,
/// and no row under it but the one of the transferred file. That is the
/// first transfer into the folder, so the folder holds what the rows
/// under it say. A folder that has rows and no id keeps them to compare
/// with, and gets its id from the next scan that sees it on both sides.
fn record_folder_ids(
    state_db: &mut DurableStateDb,
    local_root: Option<&Path>,
    transferred: &Path,
    folders: &[(RemotePath, String)],
    now: SystemTime,
) {
    let Some(local_root) = local_root else {
        return;
    };
    for (folder, id) in folders {
        let local = folder.to_local(local_root);
        if local == transferred || !transferred.starts_with(&local) {
            continue;
        }
        let recorded = state_db.synced_folder_id(&local).and_then(|known| {
            if known.is_some()
                || state_db
                    .sync_index_first_rows_under(&local, 2)?
                    .iter()
                    .any(|row| row.path != transferred)
            {
                return Ok(());
            }
            state_db.record_synced_folder(&local, id, now)
        });
        if let Err(error) = recorded {
            crate::logging::warning(
                "Could not record the id of a cloud folder in the sync index",
                &[("error", error.to_string())],
            );
        }
    }
}

/// The synced file this upload is a rename of, when there is one: an
/// index row with the same content whose local path is gone, on a
/// backend that can move objects. Only for a path with no index row
/// of its own (an edit is never a move) and a fresh create (the remote
/// destination is absent). Never for a conflict copy: the daemon made
/// that file itself while the canonical path is being restored, so
/// moving the cloud canonical under the copy's name would destroy the
/// other side's version. The same holds for any candidate whose path
/// has a restore queued. Each candidate comes with the cloud path that
/// a move takes its object from, and the first that `usable` accepts
/// is the source.
fn move_source_for(
    state_db: &DurableStateDb,
    env: &ExecutionEnv<'_>,
    app: &DaemonApp,
    intent: &DurableIntentRecord,
    plan: &TransferPlan,
    mut usable: impl FnMut(&crate::state_db::SyncIndexEntry, &RemotePath) -> bool,
) -> Option<(crate::state_db::SyncIndexEntry, RemotePath)> {
    // The watcher reports a rename's destination as a `Rename` intent
    // and a copy's as an `Upload`; both travel the upload route.
    if !matches!(
        intent.kind,
        PendingIntentKind::Upload | PendingIntentKind::Rename
    ) || plan.precondition != RemotePrecondition::Absent
        || !app.provider().capabilities().supports_server_side_move
    {
        return None;
    }
    if intent
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| crate::conflict::parse_conflict_copy_name(name).is_some())
    {
        return None;
    }
    let content_hash = plan.content_hash.as_deref()?;
    let (size_bytes, _) = plan.hashed_local_state?;
    if state_db.sync_index(&intent.path).ok().flatten().is_some() {
        return None;
    }
    // The rows of a folder that is owed a move in the cloud follow the
    // folder when the move is made. A file that takes the cloud object
    // of one of them in that time (a copy of a file of the folder, made
    // somewhere else) would leave a row that follows the folder with no
    // object behind it.
    let owed = state_db.name_carries().ok()?;
    state_db
        .sync_index_by_content(content_hash, size_bytes)
        .ok()?
        .into_iter()
        .filter(|entry| {
            entry.path != intent.path
                && !owed
                    .iter()
                    .any(|carry| entry.path.starts_with(&carry.rows_at))
                && !crate::name_collision::exactly_present(&entry.path)
                && !state_db
                    .queued_kinds_at(&entry.path)
                    .unwrap_or_default()
                    .iter()
                    .any(|kind| {
                        matches!(
                            kind,
                            PendingIntentKind::Download | PendingIntentKind::ApplyRemoteDelete
                        )
                    })
        })
        .find_map(|entry| {
            let from = state_db
                .alias_remote_for_local(&entry.path)
                .ok()
                .flatten()
                .and_then(|text| RemotePath::new(text).ok())
                .or_else(|| RemotePath::from_local(env.local_root?, &entry.path))?;
            usable(&entry, &from).then_some((entry, from))
        })
}

/// The cloud path that a deletion in work removes, once it has a plan.
fn cloud_path_of_a_deletion(stage: &ActiveStage) -> Option<&RemotePath> {
    match stage {
        ActiveStage::PlannerProbe {
            pending: PendingPlan::Delete { plan, .. },
            ..
        }
        | ActiveStage::WaitingForUpload { plan }
        | ActiveStage::UploadRunning { plan, .. } => Some(&plan.remote_path),
        _ => None,
    }
}

/// A remote delete that completed while a directory stands at the
/// local path (a type-mismatch answered in favour of the local folder)
/// leaves that folder's content to upload; a subtree reconcile picks
/// it up now that the remote name is free.
fn reconcile_local_directory_left_behind(
    state_db: &mut DurableStateDb,
    local_path: &Path,
    now: SystemTime,
) {
    let Ok(metadata) = fs::symlink_metadata(local_path) else {
        return;
    };
    if metadata.is_file() {
        // The mirror case: the cloud folder is gone and a local file
        // has its name. The name is free for the file now.
        if let Err(error) = state_db.enqueue_intents_coalesced(
            &[(local_path.to_path_buf(), PendingIntentKind::Upload, now)],
            crate::safeguards::IntentSource::Fresh,
        ) {
            crate::logging::warning(
                "Could not queue the upload of a file after a remote delete",
                &[
                    ("path", local_path.display().to_string()),
                    ("error", error.to_string()),
                ],
            );
        }
        return;
    }
    if !metadata.is_dir() {
        return;
    }
    if let Err(error) = state_db.enqueue_intents_coalesced(
        &[(
            local_path.to_path_buf(),
            PendingIntentKind::ReconcileSubtree,
            now,
        )],
        crate::safeguards::IntentSource::Fresh,
    ) {
        crate::logging::warning(
            "Could not schedule the subtree reconcile after a remote delete",
            &[
                ("path", local_path.display().to_string()),
                ("error", error.to_string()),
            ],
        );
    }
}

fn forget_deleted_path(state_db: &mut DurableStateDb, local_path: &Path) {
    forget_deleted_entry(state_db, local_path, true);
}

/// [`forget_deleted_path`], with the id of a folder at the path kept
/// when `with_folder_id` is `false`.
fn forget_deleted_entry(state_db: &mut DurableStateDb, local_path: &Path, with_folder_id: bool) {
    let removed = if with_folder_id {
        state_db.remove_sync_index(local_path)
    } else {
        state_db.remove_sync_index_of_file(local_path)
    };
    if let Err(error) = removed {
        crate::logging::warning(
            "Could not clear sync index entry after delete",
            &[("error", error.to_string())],
        );
    }
    // A deleted file that stood in for a colliding cloud name releases
    // the alias with it, whichever side deleted.
    if let Err(error) = state_db.remove_name_alias_for_local(local_path) {
        crate::logging::warning(
            "Could not release the name alias after a delete",
            &[("error", error.to_string())],
        );
    }
    forget_upload_record(state_db, local_path);
}

/// The path of the deletion `plan` left this device, and the cloud
/// holds nothing at it. When the path was a folder, the index rows
/// under it describe files that neither side holds. They go: a file
/// that came back under the path with the content of its row would
/// read as a file that the cloud deleted, and would go to the trash of
/// this device. A row written since the cloud was asked stays, because
/// its file came in after the answer. Nothing goes while something is
/// at the path on this device, and nothing goes while the provider
/// leaves something out of sync under the path.
///
/// The rows of a folder that may have another name or place on this
/// device stay too: they are what pairs the two names, and they follow
/// the folder. That is a folder with a move owed to the cloud, a
/// folder whose files are next to it under another name, and a folder
/// with a file whose name and size a queued upload of a new file has.
/// While changes of this device are not in the queue yet, no folder is
/// judged. Rows that stay go with a later scan that finds their names
/// on neither side. The row of the folder at the path is one of them,
/// and it stays while this device has a folder at the path again: a
/// rename in the cloud pairs with that folder only when it holds one
/// of their files unchanged, or when no row of a file is left.
fn forget_rows_under_a_path_that_left_both_sides(
    state_db: &mut DurableStateDb,
    env: &mut ExecutionEnv<'_>,
    plan: &TransferPlan,
) {
    let Some(asked_at) = plan.probed_at else {
        return;
    };
    let path = &plan.local_path;
    if fs::symlink_metadata(path).is_ok() || env.local_changes_pending {
        return;
    }
    // A disk that is mounted in the cloud folder hides what is under
    // it from every listing. The cloud holds those files, and their
    // rows are the evidence for them when the disk leaves. A provider
    // that cannot say what it leaves out keeps the rows too.
    if env
        .volumes
        .map(crate::volumes::VolumeBoundary::look)
        .is_some_and(|volumes| {
            volumes.cloud_folder_holds_what_is_left_out(path)
                != vapor_providers::LeftOutUnder::Nothing
        })
    {
        return;
    }
    // A folder above the path that is gone too is the one that was
    // renamed or removed: its new name is next to it, not next to the
    // path.
    let mut gone = path.as_path();
    while let Some(above) = gone.parent()
        && env
            .local_root
            .is_none_or(|root| above != root && above.starts_with(root))
        && fs::symlink_metadata(above).is_err()
    {
        gone = above;
    }
    let may_have_moved = (|| {
        Ok::<_, StateDbError>(
            rows_may_have_moved(state_db, env.move_hints, path)?
                || crate::remote_move::renamed_in_its_folder(state_db, env.volumes, gone, true)?
                    .is_some(),
        )
    })();
    // Rows that cannot be judged stay.
    if !matches!(may_have_moved, Ok(false)) {
        return;
    }
    match state_db.remove_sync_index_tree_written_before(path, asked_at) {
        Ok(0) => {}
        Ok(rows) => crate::logging::info(
            "Forgot the sync index rows under a folder that left both sides",
            &[
                ("path", path.display().to_string()),
                ("rows", rows.to_string()),
            ],
        ),
        Err(error) => crate::logging::warning(
            "Could not clear the sync index rows under a deleted folder",
            &[("error", error.to_string())],
        ),
    }
}

/// Whether the index rows at or under `path`, a name that left both
/// sides, can be those of an entry that this device moved: a move that
/// is owed to the cloud holds them, or a queued upload of a new file
/// could be one of their files at its new place. Such rows are what
/// pairs the two names, and they follow the entry.
pub(crate) fn rows_may_have_moved(
    state_db: &DurableStateDb,
    hints: &mut MoveHints,
    path: &Path,
) -> Result<bool, StateDbError> {
    if state_db
        .name_carries()?
        .iter()
        .any(|carry| is_at_under_or_above(&carry.rows_at, path))
    {
        return Ok(true);
    }
    hints.upload_could_be_one_of(state_db, || {
        let mut rows = state_db.sync_index_rows_under(path)?;
        rows.extend(state_db.sync_index(path)?);
        Ok(rows)
    })
}

/// The size and the modification time of the file at `path`; `None`
/// for a folder and for a path with nothing at it.
fn file_size_and_time(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let metadata = fs::symlink_metadata(path).ok()?;
    metadata
        .is_file()
        .then(|| (metadata.len(), metadata.modified().ok()))
}

fn local_size(path: &Path) -> u64 {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

/// Verifies that a change at `target` cannot leave the local sync root
/// through a link on the way. `RemotePath` validation is purely
/// lexical, so a link in a folder above (`root/link -> /elsewhere`)
/// would otherwise let a cloud path `link/x` write into `/elsewhere`,
/// or move or remove something there. A path is checked when its work
/// is planned, and again right before a step that a link made since
/// then would take out of the root.
pub(crate) fn verify_within_local_root(local_root: &Path, target: &Path) -> Result<(), String> {
    match vapor_shared::paths::leaves_through_a_link(local_root, target) {
        Ok(false) => Ok(()),
        Ok(true) => Err(format!(
            "refusing to act on {}: a link on the way leads out of the sync root",
            target.display()
        )),
        Err(error) => Err(format!(
            "cannot verify that {} stays in the sync root: {error}",
            target.display()
        )),
    }
}

/// Method-form conflict finisher shared by the upload gate and the
/// precondition-failure arm.
impl StagedExecutor {
    fn finish_as_conflict(
        &mut self,
        app: &mut DaemonApp,
        state_db: &mut DurableStateDb,
        env: &mut ExecutionEnv<'_>,
        intent: &DurableIntentRecord,
        now: SystemTime,
        report: &mut StagedExecutorReport,
    ) -> Result<(), StateDbError> {
        // The copy is a rename of a file in the local root.
        if local_root_is_in_doubt(env, state_db) {
            return self.hold_for_local_root(state_db, intent, now, report);
        }
        match self.resolve_upload_conflict(env, state_db, intent, now) {
            PlanOutcome::ConflictResolved => {
                report.conflict_paths.push(intent.path.clone());
                self.complete(state_db, intent, report)
            }
            PlanOutcome::Noop(_) => self.complete(state_db, intent, report),
            PlanOutcome::Fail { failure, message } => {
                self.resolve_failure(app, state_db, intent, failure, &message, now, report)
            }
            _ => unreachable!("conflict resolution has no other outcomes"),
        }
    }
}

/// Whether the tick thread cannot vouch for the local root right
/// before it moves or removes something there: the marker file is not
/// the one that a worker read ([`crate::root_identity::local_root_is_adopted`]).
/// It reads the size and the time of one file, and no content.
fn local_root_is_in_doubt(env: &ExecutionEnv<'_>, state_db: &DurableStateDb) -> bool {
    env.local_root
        .is_some_and(|root| !crate::root_identity::local_root_is_adopted(state_db, root))
}

/// What a worker does for the discard of `path`: the move to the
/// trash, or the removal when there is no trash. A file that changed
/// since the planner judged it (`judged`) stays, and waits for the file
/// to stay the same. The answer says when a disk is in the way, so that
/// the removal waits for it and spends no attempt.
///
/// `root` is the local root as the profile adopted it. The worker
/// reads its marker before the first look at the item and before each
/// step that moves or removes. In a root that is another folder now
/// (a disk that left, and another one mounted at its path) the item is
/// missing or is another item, and neither is the one that the planner
/// judged: nothing moves, and the removal waits for the root.
fn discard_on_worker(
    trash: Option<&crate::trash::LocalTrash>,
    path: &Path,
    judged: Option<(u64, Option<SystemTime>)>,
    reason: &str,
    at: SystemTime,
    root: Option<&crate::root_identity::AdoptedLocalRoot>,
) -> Result<(), LocalWorkError> {
    let root_is_there = || root.is_none_or(crate::root_identity::AdoptedLocalRoot::is_there);
    if !root_is_there() {
        return Err(LocalWorkError::NotTheAdoptedRoot);
    }
    let (done, failed) = match trash {
        Some(_) if judged.is_some() && file_size_and_time(path) != judged => {
            return Err(LocalWorkError::ChangedWhileCopied(format!(
                "{} changed while its removal waited for a worker",
                path.display()
            )));
        }
        Some(trash) => (
            trash.discard(path, reason, at, &root_is_there).map(|_| ()),
            "cannot move to the trash",
        ),
        // No trash: the removal itself, which never enters a disk
        // mounted in the folder.
        None => (fs_ops::remove_on_one_volume(path), "cannot remove"),
    };
    match done {
        Ok(()) => Ok(()),
        Err(error) if crate::root_identity::is_not_the_adopted_root(&error) => {
            Err(LocalWorkError::NotTheAdoptedRoot)
        }
        Err(error) if crate::trash::why_it_stays(&error) == Some(crate::trash::Stays::TooMany) => {
            Err(LocalWorkError::MovedInPart)
        }
        Err(error)
            if matches!(
                crate::trash::why_it_stays(&error),
                Some(crate::trash::Stays::Changed | crate::trash::Stays::EntryKept)
            ) =>
        {
            Err(LocalWorkError::ChangedWhileCopied(error.to_string()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(path) {
                // Gone in the meantime: nothing is left to discard.
                Err(gone) if gone.kind() == std::io::ErrorKind::NotFound => Ok(()),
                // Something in the item, or the folder of the trash, went
                // away during the copy. The item is still there.
                _ => Err(LocalWorkError::ChangedWhileCopied(format!(
                    "{failed} {}: {error}",
                    path.display()
                ))),
            }
        }
        Err(error) if fs_ops::is_on_another_volume(&error) => Err(LocalWorkError::OnAnotherVolume),
        Err(error) => Err(LocalWorkError::Failed(format!(
            "{failed} {}: {error}",
            path.display()
        ))),
    }
}

/// Why an intent waits while the move of its folder waits for the
/// changes feed. `vapor status` shows it with the intent.
pub(crate) const FOLDER_MOVE_WAITS_FOR_THE_FEED: &str =
    "the cloud has no folder under the old name; the move waits for the changes feed";

/// Why an upload ends with nothing sent: a `type-mismatch` question
/// is open about a folder above the file.
const WAITS_FOR_THE_ANSWER_ABOVE: &str =
    "a question about a file against a folder is open above this file; it goes up after the answer";

/// Whether a `type-mismatch` question is open about a folder above
/// `path`.
fn a_question_above(
    state_db: &DurableStateDb,
    local_root: &Path,
    path: &Path,
) -> Result<bool, crate::state_db::StateDbError> {
    let Some(folder) = path.parent() else {
        return Ok(false);
    };
    Ok(state_db
        .open_decision_at_or_above(crate::type_mismatch::DECISION_KIND, folder, local_root)?
        .is_some())
}

/// Why a removal waits: a disk is mounted inside the folder it
/// removes. `vapor status` shows it with the intent.
const WAITS_FOR_A_DISK: &str =
    "the folder holds a disk that is mounted inside it; it is removed when the disk is away";

fn waits_for_a_disk() -> PlanOutcome {
    PlanOutcome::Defer {
        delay: Duration::from_secs(constants::engine::FOLDER_DELETE_WAIT_SECONDS),
        reason: WAITS_FOR_A_DISK,
    }
}

/// Says that a removal waits for a disk, one time: at the first wait
/// of the intent. A wait is no failure and spends no attempt.
fn note_wait_for_a_disk(intent: &DurableIntentRecord, reason: &str) {
    if reason == WAITS_FOR_A_DISK && intent.wait_count == 0 {
        crate::logging::info(
            "A folder that Vapor removes holds a disk mounted inside it; the removal waits for the disk to leave",
            &[("path", intent.path.display().to_string())],
        );
    }
}

/// ApplyRemoteDelete happens inline in the planner: local deletion is a
/// metadata operation, and splitting it into more stages would only add
/// latency to the remote→local pipeline.
///
/// Directory deletions are the delicate case. In two-way mode a remote
/// folder deletion arrives as one `Removed(dir)` change, but the local
/// subtree may hold unsynced or locally-modified files (data preservation
/// wins over deletion). Rather than `remove_dir_all` the whole tree, the
/// two-way path walks it and removes only synced-and-unchanged files,
/// preserving (and re-uploading) the rest. One-way pull is a strict
/// mirror and removes the tree unconditionally.
fn apply_remote_delete_locally(
    env: &mut ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    path: &Path,
    local_hashes: &LocalHashes,
    now: SystemTime,
) -> PlanOutcome {
    // Before the first look at the path. The answer of the cloud that
    // asks for this removal can be seconds old, and the root was
    // looked at before the cloud was asked. In a root that is another
    // folder now, the path is missing or names another item.
    if local_root_is_in_doubt(env, state_db) {
        return PlanOutcome::LocalRootSuspect;
    }
    match fs::symlink_metadata(path) {
        // A file where a folder of the path was ("not a directory" on
        // Unix, "not found" on Windows): nothing is at the path here.
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            PlanOutcome::Noop("local file already gone")
        }
        Err(error) => PlanOutcome::Fail {
            failure: RetryFailureKind::Transient,
            message: format!("cannot stat local file for remote-delete apply: {error}"),
        },
        Ok(metadata) => {
            if metadata.is_dir() {
                if env.sync_mode == vapor_shared::SyncMode::TwoWay {
                    return guarded_remove_dir(env, state_db, path, local_hashes, now);
                }
                // A mirror removes a folder as a whole, with everything
                // in it. With a disk mounted somewhere inside it, that
                // would take the files of the disk to the trash, or
                // remove them. The folder waits for the disk to leave.
                if env
                    .volumes
                    .is_some_and(|volumes| volumes.look().folder_holds_another_volume(path))
                {
                    return waits_for_a_disk();
                }
                // The move of a folder runs on a worker: it walks the
                // folder, and it reads the mounts again after the move,
                // for a disk mounted in the folder since this look.
                return PlanOutcome::DiscardOnWorker {
                    cloud_folder_waits: false,
                };
            }
            match discard_local(env, path, now) {
                Ok(()) => {
                    let _ = env.tags.remove(path);
                    env.local_echoes.record_delete(path_key(path), now);
                    PlanOutcome::AppliedLocally
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    PlanOutcome::Noop("local file already gone")
                }
                // A file of a disk mounted since the look at the path.
                Err(error) if fs_ops::is_on_another_volume(&error) => waits_for_a_disk(),
                Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
                    PlanOutcome::DiscardOnWorker {
                        cloud_folder_waits: false,
                    }
                }
                Err(error) => PlanOutcome::Fail {
                    failure: RetryFailureKind::Transient,
                    message: format!("cannot delete local file for remote-delete apply: {error}"),
                },
            }
        }
    }
}

/// Removes a local file or directory the way the configuration asks:
/// into the trash when there is one, else by unlinking. A `pull-only`
/// mirror removal and a cloud deletion applied in `two-way` are the
/// two reasons, and the trash entry records which.
fn discard_local(env: &ExecutionEnv<'_>, path: &Path, now: SystemTime) -> std::io::Result<()> {
    let Some(trash) = env.trash else {
        // A file, unlinked through its folder. A folder never comes
        // here: its removal walks it, on a worker.
        return fs_ops::remove_on_one_volume(path);
    };
    let reason = if env.sync_mode == vapor_shared::SyncMode::TwoWay {
        constants::trash::REASON_CLOUD_DELETE
    } else {
        constants::trash::REASON_MIRROR_DELETE
    };
    // Never a copy here: this is the tick thread, and a copy reads
    // the file. `CrossesDevices` tells the caller to use a worker.
    match trash.discard_without_copy(path, reason, now)? {
        crate::trash::Disposition::Managed(id) => crate::logging::info(
            "Moved a file Vapor removed on this device to the trash",
            &[
                ("path", path.display().to_string()),
                ("trash_entry", id),
                ("reason", reason.to_string()),
            ],
        ),
        crate::trash::Disposition::System(landed) => crate::logging::info(
            "Moved a file Vapor removed on this device to the user's trash",
            &[
                ("path", path.display().to_string()),
                ("landed", landed.display().to_string()),
                ("reason", reason.to_string()),
            ],
        ),
        crate::trash::Disposition::Removed => {}
    }
    Ok(())
}

/// Two-way guarded recursive delete of a remotely-removed directory.
/// Returns `AppliedLocally` when the whole subtree (including the root
/// directory) was removed, or a `Noop` describing the preservation when
/// at least one entry was kept.
fn guarded_remove_dir(
    env: &mut ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    dir: &Path,
    local_hashes: &LocalHashes,
    now: SystemTime,
) -> PlanOutcome {
    match remove_dir_preserving_unsynced(env, state_db, dir, local_hashes, now) {
        Ok(true) => match fs::remove_dir(dir) {
            Ok(()) => {
                let _ = env.tags.remove(dir);
                env.local_echoes.record_delete(path_key(dir), now);
                PlanOutcome::AppliedLocally
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                PlanOutcome::Noop("local directory already gone")
            }
            // Something reappeared under the directory between the walk and
            // this rmdir: leave it, the next reconcile converges.
            Err(_) => PlanOutcome::Noop(
                "preserved local content that reappeared under a deleted directory",
            ),
        },
        Ok(false) => {
            PlanOutcome::Noop("preserved unsynced local content under a remotely-deleted directory")
        }
        Err(message) => PlanOutcome::Fail {
            failure: RetryFailureKind::Transient,
            message,
        },
    }
}

/// Depth-first guarded delete. Returns `true` when everything inside the
/// directory was removed, `false` when at least one entry was preserved.
/// A synced-and-unchanged file is removed; an unsynced, locally-modified,
/// or unknown-provenance file (or any symlink/special node) is preserved
/// and its Upload re-enqueued so the remote is restored.
fn remove_dir_preserving_unsynced(
    env: &mut ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    dir: &Path,
    local_hashes: &LocalHashes,
    now: SystemTime,
) -> Result<bool, String> {
    let entries = fs::read_dir(dir)
        .map_err(|error| format!("cannot read directory for remote-delete apply: {error}"))?;
    let mut all_removed = true;
    // The files that an OS wrote into this folder by itself. They are
    // not synced, so no index row vouches for them, and they are no
    // content of the user either: they go with the folder, to the
    // trash, when nothing else stays in it.
    let mut os_files = Vec::new();
    let volumes = env.volumes.map(crate::volumes::VolumeBoundary::look);
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read directory entry: {error}"))?;
        let child = entry.path();
        let metadata = match fs::symlink_metadata(&child) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("cannot stat {}: {error}", child.display())),
        };
        // A disk that is mounted here is no content of the folder that
        // the cloud removed. It is not entered, and the folder stays.
        if volumes
            .as_ref()
            .is_some_and(|volumes| volumes.entry_is_outside(&child, &metadata))
        {
            all_removed = false;
            continue;
        }
        if is_os_folder_file(&child, &metadata) && matches!(state_db.sync_index(&child), Ok(None)) {
            os_files.push(child);
            continue;
        }
        if metadata.is_dir() {
            if remove_dir_preserving_unsynced(env, state_db, &child, local_hashes, now)? {
                match fs::remove_dir(&child) {
                    Ok(()) => {
                        let _ = env.tags.remove(&child);
                        env.local_echoes.record_delete(path_key(&child), now);
                        forget_deleted_path(state_db, &child);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => all_removed = false,
                }
            } else {
                all_removed = false;
            }
        } else if metadata.is_file() {
            if child_delete_is_safe(state_db, &child, &metadata, local_hashes)? {
                match discard_local(env, &child, now) {
                    Ok(()) => {
                        let _ = env.tags.remove(&child);
                        env.local_echoes.record_delete(path_key(&child), now);
                        forget_deleted_path(state_db, &child);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    // A file of a disk mounted here since the look at
                    // the entry: it is no content of the folder.
                    Err(error) if fs_ops::is_on_another_volume(&error) => all_removed = false,
                    Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
                        // This file needs a copy to reach the trash. It
                        // gets a removal of its own, which a worker
                        // carries out; the folder goes when it is empty.
                        all_removed = false;
                        if let Err(error) = state_db.enqueue_intents_coalesced(
                            &[(child.clone(), PendingIntentKind::ApplyRemoteDelete, now)],
                            crate::safeguards::IntentSource::Fresh,
                        ) {
                            return Err(format!(
                                "cannot queue the removal of {}: {error}",
                                child.display()
                            ));
                        }
                    }
                    Err(error) => {
                        return Err(format!("cannot delete {}: {error}", child.display()));
                    }
                }
            } else if env
                .path_filter
                .is_some_and(|filter| filter.should_ignore_kind(&child, false))
            {
                // A file that an ignore rule hides is kept, and it is
                // not sent: an ignored name never syncs. An upload of
                // it would put the folder back in the cloud.
                all_removed = false;
            } else {
                all_removed = false;
                if let Err(error) = state_db.enqueue_intents_coalesced(
                    &[(child.clone(), PendingIntentKind::Upload, now)],
                    crate::safeguards::IntentSource::Fresh,
                ) {
                    crate::logging::warning(
                        "Could not enqueue re-upload for preserved file under deleted directory",
                        &[
                            ("path", child.display().to_string()),
                            ("error", error.to_string()),
                        ],
                    );
                }
            }
        } else {
            // Symlinks and special files are outside the sync contract;
            // never follow or delete them.
            all_removed = false;
        }
    }
    if !all_removed {
        // Something else stays, so the folder stays as it is.
        return Ok(false);
    }
    for os_file in os_files {
        match discard_local(env, &os_file, now) {
            Ok(()) => env.local_echoes.record_delete(path_key(&os_file), now),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            // The trash is on another volume and takes a copy, which a
            // worker makes: the file stays for now, and the folder
            // with it.
            Err(_) => all_removed = false,
        }
    }
    Ok(all_removed)
}

/// Whether a file under a remotely-deleted directory is safe to remove:
/// only when the sync index proves it is exactly what was last synced.
/// Unknown provenance or any divergence fails safe to `false`
/// (preserve).
fn child_delete_is_safe(
    state_db: &mut DurableStateDb,
    path: &Path,
    metadata: &fs::Metadata,
    local_hashes: &LocalHashes,
) -> Result<bool, String> {
    let Some(index) = state_db
        .synced_row(path)
        .map_err(|error| format!("cannot read sync index for {}: {error}", path.display()))?
    else {
        return Ok(false);
    };
    Ok(!differs_from_indexed_content(
        path,
        metadata,
        &index,
        local_hashes,
    ))
}

/// Removes what a download left in its staging file when the attempt
/// ends without an apply. The payload is a full copy of the file, and
/// it sits in the user's folder.
fn discard_staged_payload(plan: &TransferPlan) {
    if let Some(staging) = &plan.staging_path {
        let _ = fs::remove_file(staging);
    }
}

/// What the apply of a downloaded payload did.
#[derive(Debug, PartialEq)]
enum DownloadApply {
    /// The payload is at the path now.
    Applied,
    /// The payload is at the path, and the local file it displaced is
    /// next to it as a conflict copy.
    KeptBoth,
    /// Nothing was applied: the payload is the content last synced, as
    /// this index row has it, and a local file is at the path.
    RemoteUnchanged(crate::state_db::SyncIndexEntry),
}

/// Whether a `pull-only` download replaces other bytes of this device
/// than the payload: a revert of the mirror. A missing file that the
/// index knows was removed here. A file that the quick check clears
/// holds the bytes of the last sync, so the cloud changed. Otherwise
/// the content decides, and a touched file that holds the payload or
/// the last sync reverts nothing. The tick thread reads no file: the
/// content is the hash that the download worker read, for the file
/// that still has the size and the time that the worker saw. A file
/// with no such hash (another size, larger than one hash step, written
/// after the read) counts: nobody compared its bytes.
fn mirror_replaces_other_bytes(
    index: Option<&crate::state_db::SyncIndexEntry>,
    local_path: &Path,
    incoming_hash: &str,
    displaced_hash: Option<&LocalFileHash>,
) -> bool {
    let Ok(metadata) = fs::symlink_metadata(local_path) else {
        return index.is_some();
    };
    if !metadata.is_file() {
        return true;
    }
    let (size_bytes, modified_at) = (metadata.len(), metadata.modified().ok());
    if index.is_some_and(|index| index.matches_local(size_bytes, modified_at)) {
        return false;
    }
    match displaced_hash.and_then(|hash| hash.of_file_with(size_bytes, modified_at)) {
        Some(hash) => {
            hash != incoming_hash
                && index.is_none_or(|index| known_hash(&index.content_hash) != Some(hash))
        }
        None => true,
    }
}

/// Moves a fully-downloaded staging payload into place atomically and
/// tags it with the operation id so the watcher echo correlates.
fn apply_downloaded_payload(
    env: &mut ExecutionEnv<'_>,
    plan: &TransferPlan,
) -> std::io::Result<()> {
    let staging = plan
        .staging_path
        .as_ref()
        .expect("download plans always carry a staging path");
    if let Some(parent) = plan.local_path.parent() {
        fs::create_dir_all(parent)?;
    }
    if is_empty_folder(&plan.local_path) {
        // The cloud put a file where a folder was, and the folder's
        // files are gone already. An empty folder holds nothing to
        // lose; `remove_dir` refuses one that holds anything.
        let _ = fs::remove_dir(&plan.local_path);
    }
    fs::rename(staging, &plan.local_path)?;
    // Tag after the rename: the side-file fallback must name the final
    // path, and the echo cache carries hash + size for the window
    // between rename and tag landing. A payload that came down
    // read-only refuses the tag as it is, and the fallback would put a
    // side file next to it in the user's folder (inside a `.git`, that
    // is a file git calls garbage), so its owner may write it for the
    // moment of the tag.
    let tagged = vapor_platform::fs_ops::with_owner_write(&plan.local_path, || {
        env.tags.write_op_id(&plan.local_path, &plan.op_id)
    });
    if let Err(error) = tagged {
        crate::logging::warning(
            "Applied downloaded payload but could not record its op-id tag",
            &[
                ("path", plan.local_path.display().to_string()),
                ("error", error.to_string()),
            ],
        );
    }
    Ok(())
}

/// Two-way download apply that closes the check-then-act window. The
/// existing local file (if any) is renamed aside first: atomically
/// capturing whatever bytes are present, then the canonical payload is
/// renamed in, then the displaced bytes are examined and either dropped
/// (they matched the sync index or the incoming payload) or promoted to a
/// keep-both conflict copy (they diverged). The divergence decision runs
/// on the displaced file as it is after the rename: its size and
/// modification time against the sync index, and against the file
/// `displaced_hash` was read from by the download worker. A local edit
/// present at apply time changes one of the two, so it is never
/// silently overwritten.
///
/// A payload that is the content last synced displaces nothing: the
/// cloud object was touched and not changed, so a local file that
/// differs holds the one change there is, and replacing it with the
/// payload would turn that edit into a conflict copy under old bytes.
fn apply_downloaded_payload_keep_both(
    env: &mut ExecutionEnv<'_>,
    state_db: &mut DurableStateDb,
    intent: &DurableIntentRecord,
    plan: &TransferPlan,
    incoming_hash: &str,
    displaced_hash: Option<&LocalFileHash>,
    now: SystemTime,
) -> Result<DownloadApply, String> {
    // A crash between the two renames below leaves the user's bytes
    // under this name; the next walk gives them back as a conflict copy.
    let aside = crate::conflict::aside_path(&plan.local_path, &plan.op_id);

    // Read the pre-apply index before renaming; it still keys off the
    // canonical path and describes the bytes we are about to displace.
    let index = state_db
        .synced_row(&plan.local_path)
        .map_err(|error| format!("cannot read sync index: {error}"))?;

    if let Some(index) = &index
        && known_hash(&index.content_hash) == Some(incoming_hash)
        && fs::symlink_metadata(&plan.local_path).is_ok_and(|metadata| metadata.is_file())
    {
        if let Some(staging) = &plan.staging_path {
            let _ = fs::remove_file(staging);
        }
        return Ok(DownloadApply::RemoteUnchanged(index.clone()));
    }

    // The size and mtime of the file once it is set aside describe the
    // displaced bytes: an edit that landed before the rename shows in
    // them. With the index they answer "unchanged since the last sync"
    // without a hash for the common case.
    let displaced = match fs::symlink_metadata(&plan.local_path) {
        Ok(metadata) if metadata.is_file() => match fs::rename(&plan.local_path, &aside) {
            Ok(()) => Some(match fs::symlink_metadata(&aside) {
                Ok(aside_metadata) => (aside_metadata.len(), aside_metadata.modified().ok()),
                // No time to compare: the file counts as diverged.
                Err(_) => (metadata.len(), None),
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(format!("cannot set aside local file before apply: {error}"));
            }
        },
        // Directory or special node at the path: apply_downloaded_payload's
        // rename will surface an appropriate error. Nothing to preserve.
        _ => None,
    };

    if let Err(error) = apply_downloaded_payload(env, plan) {
        // Restore the displaced file so a failed apply loses nothing.
        if displaced.is_some() {
            let _ = fs::rename(&aside, &plan.local_path);
        }
        return Err(format!("local apply of downloaded payload failed: {error}"));
    }

    let Some((aside_size, aside_modified_at)) = displaced else {
        return Ok(DownloadApply::Applied);
    };

    // The displaced bytes are unchanged when the quick check says they
    // were not touched since the last sync, or when their content is
    // the incoming payload or the indexed content. The tick thread
    // reads no file: the content is the hash the download worker read,
    // and it counts only for the file that has the size and the time
    // the worker saw. With no such hash (a large file, a file written
    // after the worker read it) the file counts as diverged and is kept
    // as a copy.
    let quick_unchanged = index
        .as_ref()
        .is_some_and(|index| index.matches_local(aside_size, aside_modified_at));
    let unchanged = quick_unchanged
        || displaced_hash
            .and_then(|hash| hash.of_file_with(aside_size, aside_modified_at))
            .is_some_and(|aside_hash| {
                aside_hash == incoming_hash
                    || index
                        .as_ref()
                        .is_some_and(|index| aside_hash == index.content_hash)
            });
    if unchanged {
        let _ = fs::remove_file(&aside);
        let _ = env.tags.remove(&aside);
        return Ok(DownloadApply::Applied);
    }

    // The displaced bytes diverged from both the last sync and the
    // incoming payload: keep both.
    let timestamp_ms = intent
        .enqueued_at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let conflict_local = crate::conflict::conflict_copy_path(
        &plan.local_path,
        env.device_id,
        timestamp_ms,
        |candidate: &Path| candidate.exists(),
    );
    if let Err(error) = fs::rename(&aside, &conflict_local) {
        return Err(format!(
            "cannot stage conflict copy from displaced file: {error}"
        ));
    }
    let _ = env.tags.relocate_side_file(&aside, &conflict_local);
    if let Err(error) = state_db.enqueue_intents_coalesced(
        &[(conflict_local.clone(), PendingIntentKind::Upload, now)],
        crate::safeguards::IntentSource::Fresh,
    ) {
        return Err(format!("cannot enqueue conflict-copy upload: {error}"));
    }
    crate::logging::warning(
        "Kept both versions on download-apply (local edit diverged from the incoming payload)",
        &[
            ("canonical", plan.local_path.display().to_string()),
            ("conflict_copy", conflict_local.display().to_string()),
        ],
    );
    Ok(DownloadApply::KeptBoth)
}

/// How long a wait of the planner lasts at its `waits`-th look. The
/// first looks keep the delay the planner asked for. A wait that goes
/// on is looked at half as often for each further
/// `PLANNER_WAIT_STRETCH_AFTER` looks, up to one look in
/// `PLANNER_WAIT_MAX_SECONDS`: a wait that cannot end (a file that
/// refuses to leave its folder) then costs a look each few minutes,
/// which for a cloud API is a request, and not one each few seconds
/// for as long as it lasts.
/// The wait of an intent for a sync root that is in doubt: the cadence
/// of the root check, stretched as any wait that goes on. A root that
/// stays out of reach without being held (a cloud that answers with an
/// error) then costs one look in minutes, not one in seconds.
fn wait_for_a_root(intent: &DurableIntentRecord) -> Duration {
    stretched_wait(
        Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS),
        intent.wait_count,
    )
}

/// Puts back a leased intent whose file changed while it was read, or
/// that a program still writes. It waits with no try spent, so a file
/// that is written often never fails for good. The event of the file
/// when it stays the same makes it due at once. With no event it is
/// tried again one quiet window later at the earliest, and each wait
/// doubles: one read of the file at each step while the writer goes on.
fn wait_for_the_file_to_stay(
    state_db: &mut DurableStateDb,
    intent: &DurableIntentRecord,
    message: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let step = next_wait_step(
        intent.last_error.as_deref(),
        constants::engine::SOURCE_CHANGED_WAIT_PREFIX,
    );
    let doubling = crate::retry::RetryPolicy::default()
        .decide(intent.id, step, RetryFailureKind::Transient, now)
        .available_at
        .unwrap_or(now);
    let quiet = now + Duration::from_millis(constants::engine::DEFAULT_DEBOUNCE_WINDOW_MILLIS);
    // The message holds the path, and a redaction of the whole reason
    // would take the prefix that marks the wait with it.
    state_db.defer_leased(
        intent.id,
        doubling.max(quiet),
        &format!(
            "{}({step}) {}",
            constants::engine::SOURCE_CHANGED_WAIT_PREFIX,
            vapor_shared::logging::sanitize_diagnostic_text(message)
        ),
    )?;
    Ok(())
}

/// The step of a wait that doubles: one more than the step that the
/// stored reason of the last wait of the same kind (`prefix`) names, or
/// the first. The waits of the planner count in the same `wait_count`,
/// so the step is kept apart, in the reason that marks the wait.
fn next_wait_step(last_error: Option<&str>, prefix: &str) -> u32 {
    last_error
        .and_then(|text| text.strip_prefix(prefix))
        .and_then(|rest| rest.strip_prefix('('))
        .and_then(|rest| rest.split_once(')'))
        .and_then(|(step, _)| step.parse::<u32>().ok())
        .map_or(1, |step| step.saturating_add(1))
}

fn stretched_wait(delay: Duration, waits: u32) -> Duration {
    let doublings = (waits / constants::engine::PLANNER_WAIT_STRETCH_AFTER).min(16);
    let longest = Duration::from_secs(constants::engine::PLANNER_WAIT_MAX_SECONDS).max(delay);
    delay.saturating_mul(1 << doublings).min(longest)
}

fn allocate_op_id(env: &ExecutionEnv<'_>, intent: &DurableIntentRecord, now: SystemTime) -> String {
    op_id_for(
        env.device_id,
        env.profile_id,
        intent.id,
        intent.tries(),
        now,
    )
}

fn op_id_for(
    device_id: &str,
    profile_id: &str,
    intent_id: i64,
    tries: u32,
    now: SystemTime,
) -> String {
    let now_ms = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    format!(
        "{}{intent_id}-a{tries}-t{now_ms}",
        own_op_id_prefix(device_id, profile_id),
    )
}

/// What every op-id that this device gives out for this profile starts
/// with, and no op-id of another device or another profile does.
pub(crate) fn own_op_id_prefix(device_id: &str, profile_id: &str) -> String {
    format!("{device_id}-{}-op", profile_tag(profile_id))
}

/// The uploads that this install sent for `local_path` and whose
/// outcome no index row records yet; `None` when there is no record of
/// this path.
fn upload_record(
    state_db: &DurableStateDb,
    local_path: &Path,
) -> Option<crate::state_db::UploadRecord> {
    state_db.upload_record(local_path).ok().flatten()
}

/// Records an upload of `local_path` before it goes out: its op-id and
/// the content hash of what it sends. The tick that dispatches the
/// upload writes the record, and the upload leaves once that tick is
/// saved, so the record is on disk before the provider commits. The
/// uploads of a path that no outcome recorded stay in the record, up
/// to a few: a later upload that failed before its commit does not
/// hide an earlier one that landed.
/// A path that a record cannot hold (a line break in it, or too long)
/// goes with no record, and a stop after its commit keeps both
/// versions.
fn record_upload(
    state_db: &mut DurableStateDb,
    local_path: &Path,
    op_id: &str,
    content_hash: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let mut uploads = vec![(op_id.to_string(), content_hash.to_string())];
    if let Some(earlier) = upload_record(state_db, local_path) {
        // The entry has one time, the one of its last upload. Uploads
        // recorded before the index row was written prove nothing, and
        // the time of this upload must not give them back their weight.
        let row_is_newer = state_db
            .sync_index(local_path)
            .ok()
            .flatten()
            .is_some_and(|row| row.updated_at > earlier.recorded_at);
        if !row_is_newer {
            uploads.extend(earlier.uploads);
        }
    }
    state_db.set_upload_record(local_path, &uploads, now)?;
    Ok(())
}

/// The outcome of `local_path` is in its index row now, or the row is
/// gone: what the record of its uploads proved is known or moot.
fn forget_upload_record(state_db: &mut DurableStateDb, local_path: &Path) {
    if let Err(error) = state_db.forget_upload_record(local_path) {
        // Harmless: a record older than the row of its path proves
        // nothing.
        crate::logging::warning(
            "Could not remove the record of an upload",
            &[("error", error.to_string())],
        );
    }
}

/// The upload `op_id` of `local_path` landed nothing: it leaves the
/// record of the uploads of the path, and the other uploads stay.
fn forget_upload_try(state_db: &mut DurableStateDb, local_path: &Path, op_id: &str) {
    if let Err(error) = state_db.forget_upload_of_record(local_path, op_id) {
        // Harmless: the op-id stays in the record, and an op-id that no
        // object carries proves nothing.
        crate::logging::warning(
            "Could not remove a try that landed nothing from the record of an upload",
            &[("error", error.to_string())],
        );
    }
}

/// Whether the cloud object at `local_path` holds an upload of this
/// install that no index row recorded. This install recorded the
/// upload before it went out: the object carries its op-id and holds
/// the bytes that it sent. With an index row, the row holds another
/// op-id and was not written since the record. With none, the path had
/// no row since the record, the first upload of a new file: whatever
/// removes or moves a row removes or moves the record of its path with
/// it. A daemon stopped between the commit of that upload and the
/// record of its outcome. Every save of the local file after that
/// upload is newer than what the cloud holds, since the upload read
/// the file.
///
/// A tag of another device, another install, or another path, content
/// that a program which keeps the tag wrote later, an older object that
/// came back with its old tag, and an upload with no record are none
/// of this.
fn holds_an_unrecorded_upload_of_this_install(
    state_db: &DurableStateDb,
    local_path: &Path,
    index: Option<&crate::state_db::SyncIndexEntry>,
    cloud_op_id: Option<&str>,
    cloud_hash: &str,
) -> bool {
    let Some(cloud_op_id) = cloud_op_id else {
        return false;
    };
    if index.is_some_and(|index| index.last_op_id == cloud_op_id) {
        return false;
    }
    let Some(record) = upload_record(state_db, local_path) else {
        return false;
    };
    index.is_none_or(|index| record.recorded_at >= index.updated_at)
        && record
            .uploads
            .iter()
            .any(|(op_id, hash)| op_id == cloud_op_id && hash == cloud_hash)
}

/// A profile id as it goes into an op-id: short and of a fixed length,
/// because a provider limits how long a tag may be (Google Drive: 124
/// bytes for the name and the value together).
fn profile_tag(profile_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(profile_id.as_bytes());
    format!(
        "p{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

fn sanitize_for_file_name(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Assembles the by-value context a provider job carries to its worker.
fn job_context(
    app: &DaemonApp,
    env: &ExecutionEnv<'_>,
    clock: &Arc<dyn Clock>,
    root_identity: &Arc<crate::provider_jobs::RootIdentityReads>,
) -> JobContext {
    JobContext {
        provider: app.provider_arc(),
        bandwidth: env.bandwidth.clone(),
        clock: clock.clone(),
        root_identity: root_identity.clone(),
        device_room: env.device_room.cloned(),
        profile_id: env.profile_id.to_string(),
    }
}

fn probe_saw_cloud_root_unavailable(probe: &ProbeResult) -> bool {
    let unavailable = |result: &Result<_, ProviderError>| {
        result.as_ref().err().is_some_and(|error| {
            error.kind == vapor_shared::ProviderErrorKind::CloudRootUnavailable
        })
    };
    probe.stat.as_ref().is_some_and(|stat| {
        stat.as_ref().err().is_some_and(|error| {
            error.kind == vapor_shared::ProviderErrorKind::CloudRootUnavailable
        })
    }) || probe.content_hash.as_ref().is_some_and(unavailable)
}

/// One intent of a path waits for room, in the cloud or on this device,
/// never two. A leased intent takes no event, so an event that came
/// while this try ran queued another intent of the same path and cloud
/// path: an upload or a rename for an upload, which both send the file
/// at the path, or a download for a download. That one reads the file
/// as it is now, which can be a smaller version, and the wake of a
/// later event reaches it and not this one. When the queue holds one,
/// this try ends and that intent carries on
/// ([`DurableStateDb::hand_over_leased_to_queued`]). Returns whether
/// this try ended.
fn gives_way_to_a_queued_twin(
    state_db: &mut DurableStateDb,
    intent: &DurableIntentRecord,
    report: &mut StagedExecutorReport,
) -> Result<bool, StateDbError> {
    if !state_db.hand_over_leased_to_queued(intent.id)? {
        return Ok(false);
    }
    crate::logging::debug(
        "A transfer that found no room ends; a newer intent of its path is queued",
        &[
            ("intent_id", intent.id.to_string()),
            ("kind", format!("{:?}", intent.kind)),
        ],
    );
    report.retried += 1;
    Ok(true)
}

/// A download that this device has no room for waits in the queue with
/// no try spent, and does not count as blocked: nothing is wrong with
/// the file. `size` is its payload; the runtime reads the room until it
/// holds the smallest one that waits.
fn wait_for_device_room(
    state_db: &mut DurableStateDb,
    intent: &DurableIntentRecord,
    message: String,
    size: u64,
    now: SystemTime,
    report: &mut StagedExecutorReport,
) -> Result<(), StateDbError> {
    if gives_way_to_a_queued_twin(state_db, intent, report)? {
        return Ok(());
    }
    state_db.requeue_leased(
        intent.id,
        now + Duration::from_secs(constants::engine::DEVICE_FULL_RETRY_SECONDS),
        Some(&format!(
            "{}{}",
            constants::engine::DEVICE_FULL_WAIT_PREFIX,
            vapor_shared::logging::sanitize_diagnostic_text(&message)
        )),
    )?;
    if report
        .device_full
        .as_ref()
        .is_none_or(|(_, smallest)| smallest.is_none_or(|smallest| size < smallest))
    {
        report.device_full = Some((message, Some(size)));
    }
    report.retried += 1;
    Ok(())
}

/// A download whose write found no room though the read of the room
/// said it fits. The next read can say the same, so no read ends this
/// wait: it doubles from one check of the roots up to the longest retry
/// delay, and a scan, an event of the path, or a request for sync makes
/// the download due at once. No try is spent.
fn wait_after_a_write_with_no_room(
    state_db: &mut DurableStateDb,
    intent: &DurableIntentRecord,
    message: String,
    now: SystemTime,
    report: &mut StagedExecutorReport,
) -> Result<(), StateDbError> {
    if gives_way_to_a_queued_twin(state_db, intent, report)? {
        return Ok(());
    }
    let prefix = constants::engine::DEVICE_FULL_WRITE_WAIT_PREFIX;
    let step = next_wait_step(intent.last_error.as_deref(), prefix);
    let doubling = crate::retry::RetryPolicy::default()
        .decide(intent.id, step, RetryFailureKind::Transient, now)
        .available_at
        .unwrap_or(now);
    let check = now + Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS);
    // The message holds the path, and a redaction of the whole reason
    // would take the prefix that marks the wait with it.
    state_db.requeue_leased(
        intent.id,
        doubling.max(check),
        Some(&format!(
            "{prefix}({step}) {}",
            vapor_shared::logging::sanitize_diagnostic_text(&message)
        )),
    )?;
    if report.device_full.is_none() {
        report.device_full = Some((message, None));
    }
    report.retried += 1;
    Ok(())
}

/// `path` as the status names it: relative to the local root.
fn shown_in_root(env: &ExecutionEnv<'_>, path: &Path) -> String {
    env.local_root
        .and_then(|root| path.strip_prefix(root).ok())
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// Aborts the session inside an outcome that will not be applied
/// (mismatched stage, aborted execution). Other outcomes carry no
/// live resources.
fn abort_outcome_session(outcome: ProviderJobOutcome) {
    if let ProviderJobOutcome::TransferHeld { mut session, .. } = outcome {
        session.abort();
    }
}

pub(crate) fn path_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The executions that may be in flight at once: one for each place of
/// each stage, and where small work has lanes, one for each place in
/// them. A cap below the places leaves some of them empty.
fn max_in_flight_items(workgate: WorkgateSnapshot, small_lanes: bool) -> usize {
    let places = workgate.caps.planner_workers
        + workgate.caps.hash_workers
        + workgate.caps.upload_concurrency
        + workgate.caps.download_concurrency;
    if small_lanes {
        places * (1 + workgate.small_transfers_per_slot)
    } else {
        places
    }
}

/// Chunked content hash of a local file in the provider's algorithm:
/// at most `max_bytes` read per step, so a worker that hashes a large
/// file checks the throttle between two steps.
pub(crate) struct StreamingFileHash {
    file: fs::File,
    hasher: HashState,
    /// Reused across steps; hashing a large file takes many and must
    /// not allocate 64 KiB on each.
    buffer: Vec<u8>,
}

enum HashState {
    Sha256(Sha256),
    Md5(md5::Md5),
}

impl HashState {
    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha256(hasher) => hasher.update(bytes),
            Self::Md5(hasher) => hasher.update(bytes),
        }
    }

    fn finalize_hex(&mut self) -> String {
        let digest: Vec<u8> = match self {
            Self::Sha256(hasher) => std::mem::take(hasher).finalize().to_vec(),
            Self::Md5(hasher) => std::mem::take(hasher).finalize().to_vec(),
        };
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            hex.push_str(&format!("{byte:02x}"));
        }
        hex
    }
}

impl StreamingFileHash {
    fn open(path: &Path, algorithm: vapor_providers::HashAlgorithm) -> std::io::Result<Self> {
        Ok(Self {
            file: fs::File::open(path)?,
            hasher: match algorithm {
                vapor_providers::HashAlgorithm::Sha256 => HashState::Sha256(Sha256::new()),
                vapor_providers::HashAlgorithm::Md5 => HashState::Md5(md5::Md5::new()),
            },
            buffer: vec![0_u8; 64 * 1024],
        })
    }

    /// Returns `Some(hex)` once the file is fully hashed.
    pub(crate) fn step(&mut self, max_bytes: u64) -> std::io::Result<Option<String>> {
        crate::local_hash::note_content_read();
        let mut remaining = max_bytes;
        while remaining > 0 {
            let chunk = self.buffer.len().min(remaining as usize);
            let read = self.file.read(&mut self.buffer[..chunk])?;
            if read == 0 {
                return Ok(Some(self.hasher.finalize_hex()));
            }
            self.hasher.update(&self.buffer[..read]);
            remaining -= read as u64;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::event_intents::PendingIntentKind;
    use crate::throttle::ThrottleInputs;
    use std::time::Duration;
    use vapor_platform::fs_caps::NativeFilesystemCapabilities;
    use vapor_providers::FilesystemProvider;
    use vapor_providers::filesystem::hash_hex_of_bytes;

    struct Fixture {
        _temp: tempfile::TempDir,
        local_root: PathBuf,
        cloud_root: PathBuf,
        /// The cloud root as a profile configures it; set by the tests
        /// that adopt the root.
        cloud_root_text: Option<String>,
        sync_mode: vapor_shared::SyncMode,
        bandwidth: Arc<crate::bandwidth::TransferBandwidth>,
        app: DaemonApp,
        state_db: DurableStateDb,
        executor: StagedExecutor,
        tags: OpIdTagStore,
        local_echoes: SelfWriteCache,
        remote_echoes: SelfWriteCache,
        clock: Arc<ManualClock>,
        /// The wall clock of the work that the fixture drives on worker
        /// threads. A test moves it on past a wait.
        now: SystemTime,
        /// What the runtime would say about local events that are not
        /// in the queue yet.
        local_changes_pending: bool,
        /// What the runtime would say about a walk of the profile.
        walk_running: bool,
        /// The changes of spelling that wait, as the runtime holds them.
        spelling_waits: crate::spelling_waits::SpellingWaits,
        /// What the runtime would say about removals in the cloud.
        cloud_removals_settle_in: Option<Duration>,
        /// What the changes feed and the scans said of the sizes of
        /// the files that queued downloads bring.
        cloud_sizes: crate::remote_sync::CloudSizes,
        /// How far the reads of the changes feed came.
        feed_reads: crate::remote_sync::FeedReads,
        /// When the profile last started to sync.
        syncing_since: SystemTime,
        /// The trash of the profile, for the tests that have one.
        trash: Option<Arc<crate::trash::LocalTrash>>,
        /// What the runtime would know of disks at the two roots.
        volumes: Option<crate::volumes::VolumeBoundary>,
        /// The ignore rules of the profile, for the tests that have them.
        path_filter: Option<Arc<crate::fs_events::SharedEventPathFilter>>,
        device_id: &'static str,
        profile_id: &'static str,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_provider(|cloud_root| {
                Box::new(FilesystemProvider::with_root(cloud_root).expect("provider"))
            })
        }

        /// A fixture whose provider is built by `make` over the cloud
        /// root, for tests that wrap the filesystem provider.
        fn with_provider(make: impl FnOnce(&Path) -> Box<dyn vapor_providers::Provider>) -> Self {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let local_root = temp.path().join("local");
            let cloud_root = temp.path().join("cloud");
            std::fs::create_dir_all(&local_root).expect("local root");
            std::fs::create_dir_all(&cloud_root).expect("cloud root");
            let clock = Arc::new(ManualClock::at_now());
            let provider = make(&cloud_root);
            let app = DaemonApp::new_with_clock(provider, clock.clone());
            let state_db = DurableStateDb::open(temp.path().join("state/vapor.sqlite"))
                .expect("open state db");
            Self {
                local_root,
                cloud_root,
                cloud_root_text: None,
                sync_mode: vapor_shared::SyncMode::TwoWay,
                bandwidth: Arc::default(),
                _temp: temp,
                app,
                state_db,
                executor: StagedExecutor::with_clock(clock.clone()),
                tags: OpIdTagStore::new(Arc::new(NativeFilesystemCapabilities::for_current_host())),
                local_echoes: SelfWriteCache::new(),
                remote_echoes: SelfWriteCache::new(),
                clock,
                now: fixture_now(),
                local_changes_pending: false,
                walk_running: false,
                spelling_waits: Default::default(),
                cloud_removals_settle_in: None,
                cloud_sizes: crate::remote_sync::CloudSizes::default(),
                feed_reads: crate::remote_sync::FeedReads::default(),
                syncing_since: timestamp_ms(0),
                trash: None,
                volumes: None,
                path_filter: None,
                device_id: "testdev",
                profile_id: "default",
            }
        }

        /// Enqueues and leases one intent. A deletion comes back as
        /// one that has already waited out its move-settle window (its
        /// first planning would otherwise only defer), so the tests
        /// exercise the deletion itself.
        fn enqueue_and_lease(
            &mut self,
            path: &Path,
            kind: PendingIntentKind,
        ) -> DurableIntentRecord {
            self.state_db
                .enqueue_intent(path, kind, timestamp_ms(0))
                .expect("enqueue intent");
            let leased = self
                .state_db
                .lease_next_ready(fixture_now())
                .expect("lease next ready")
                .expect("leased intent");
            if !matches!(
                kind,
                PendingIntentKind::Delete | PendingIntentKind::ApplyRemoteDelete
            ) {
                return leased;
            }
            self.state_db
                .defer_leased(leased.id, timestamp_ms(0), "settled")
                .expect("defer");
            self.state_db
                .lease_next_ready(fixture_now())
                .expect("lease next ready")
                .expect("leased intent")
        }

        /// Drives the executor until the given intent completes or the
        /// tick budget runs out. Returns the accumulated report.
        fn run_to_quiescence(&mut self, max_ticks: usize) -> StagedExecutorReport {
            self.run_to_quiescence_at(fixture_now(), max_ticks)
        }

        /// [`Self::run_to_quiescence`] with the wall clock at `now`.
        fn run_to_quiescence_at(
            &mut self,
            now: SystemTime,
            max_ticks: usize,
        ) -> StagedExecutorReport {
            let mut total = StagedExecutorReport::default();
            for _ in 0..max_ticks {
                let report = self.tick_at(now, |_| {});
                total.completed += report.completed;
                total.retried += report.retried;
                total.failed += report.failed;
                total.mirror_deletes += report.mirror_deletes;
                total.mirror_reverts += report.mirror_reverts;
                total.cloud_root_suspect |= report.cloud_root_suspect;
                total.local_root_suspect |= report.local_root_suspect;
                total.kept_cloud_folders.extend(report.kept_cloud_folders);
                let snapshot = self.executor.snapshot();
                if snapshot.active_total == 0 && !snapshot.owed_transfer {
                    break;
                }
            }
            total
        }

        /// One tick as the runtime runs it: the pass of the executor,
        /// then the admission (`admit`), then the probes that wait get
        /// the free planner places.
        fn tick_at(
            &mut self,
            now: SystemTime,
            admit: impl FnOnce(&mut DaemonApp),
        ) -> StagedExecutorReport {
            self.clock.advance(Duration::from_millis(250));
            let hash_algorithm = self.app.provider().content_hash_algorithm();
            let mut env = ExecutionEnv {
                local_root: Some(&self.local_root),
                cloud_root: self.cloud_root_text.as_deref(),
                sync_mode: self.sync_mode,
                device_id: self.device_id,
                profile_id: self.profile_id,
                hash_algorithm,
                bandwidth: &self.bandwidth,
                move_hints: &mut MoveHints::default(),
                tags: &self.tags,
                local_echoes: &mut self.local_echoes,
                remote_echoes: &mut self.remote_echoes,
                trash: self.trash.as_ref(),
                device_room: None,
                local_changes_pending: self.local_changes_pending,
                walk_running: self.walk_running,
                spelling_waits: &self.spelling_waits,
                cloud_removals_settle_in: self.cloud_removals_settle_in,
                cloud_removals_taken: &std::collections::HashMap::new(),
                cloud_sizes: &self.cloud_sizes,
                feed_reads: self.feed_reads,
                syncing_since: self.syncing_since,
                path_filter: self.path_filter.as_deref(),
                volumes: self.volumes.as_ref(),
            };
            // Wall time sits past the move-settle window, so a delete
            // under test is never mistaken for a rename in flight; move
            // tests seed their own timing.
            let report = self
                .executor
                .advance(&mut self.app, &mut self.state_db, &mut env, now)
                .expect("advance");
            admit(&mut self.app);
            self.executor.send_waiting_probes(&mut self.app, &env);
            report
        }

        /// Adopts the local root as a profile does at its first contact:
        /// the marker is written, and the profile records its identity
        /// and the reading of its file.
        fn adopt_local_root(&mut self) {
            assert_eq!(
                crate::root_identity::check_local_root(
                    &mut self.state_db,
                    &self.local_root,
                    self.device_id,
                    timestamp_ms(0),
                )
                .expect("adopt"),
                crate::root_identity::RootStatus::Ready
            );
        }

        /// Adopts the cloud root as a profile does at its first contact:
        /// the provider writes its marker and the profile records the
        /// identity.
        fn adopt_cloud_root(&mut self) {
            let text = self.cloud_root.to_string_lossy().into_owned();
            let identity = self
                .app
                .provider()
                .adopt_root(&text, "testdev")
                .expect("adopt")
                .expect("the filesystem provider has an identity");
            crate::root_identity::record_identity(
                &mut self.state_db,
                crate::root_identity::RootSide::Cloud,
                &identity,
                timestamp_ms(0),
            )
            .expect("record identity");
            self.cloud_root_text = Some(text);
        }

        /// Puts an empty folder where the cloud root was: a volume that
        /// went away with a folder left at its mount point.
        fn swap_cloud_root(&self) {
            let parked = self.cloud_root.with_file_name("cloud-that-went-away");
            std::fs::rename(&self.cloud_root, parked).expect("park the root");
            std::fs::create_dir(&self.cloud_root).expect("empty folder in its place");
        }
    }

    impl Fixture {
        /// Drives the executor over its worker threads until nothing is
        /// active (the test turned them on).
        fn run_on_worker_threads(&mut self) -> StagedExecutorReport {
            self.run_on_worker_threads_until(|fixture| {
                fixture.executor.snapshot().active_total == 0
            })
        }

        /// Drives the executor over its worker threads until `done`
        /// says so, asked after each advance.
        fn run_on_worker_threads_until(
            &mut self,
            done: impl Fn(&Self) -> bool,
        ) -> StagedExecutorReport {
            let mut total = StagedExecutorReport::default();
            crate::test_wait::until("the state that the test waits for", || {
                let hash_algorithm = self.app.provider().content_hash_algorithm();
                let mut env = ExecutionEnv {
                    local_root: Some(&self.local_root),
                    cloud_root: self.cloud_root_text.as_deref(),
                    sync_mode: self.sync_mode,
                    device_id: self.device_id,
                    profile_id: self.profile_id,
                    hash_algorithm,
                    bandwidth: &self.bandwidth,
                    move_hints: &mut MoveHints::default(),
                    tags: &self.tags,
                    local_echoes: &mut self.local_echoes,
                    remote_echoes: &mut self.remote_echoes,
                    trash: None,
                    device_room: None,
                    local_changes_pending: false,
                    walk_running: false,
                    spelling_waits: &self.spelling_waits,
                    cloud_removals_settle_in: self.cloud_removals_settle_in,
                    cloud_removals_taken: &std::collections::HashMap::new(),
                    cloud_sizes: &self.cloud_sizes,
                    feed_reads: self.feed_reads,
                    syncing_since: self.syncing_since,
                    path_filter: self.path_filter.as_deref(),
                    volumes: self.volumes.as_ref(),
                };
                let report = self
                    .executor
                    .advance(&mut self.app, &mut self.state_db, &mut env, self.now)
                    .expect("advance");
                self.executor.send_waiting_probes(&mut self.app, &env);
                total.completed += report.completed;
                total.failed += report.failed;
                total.mirror_reverts += report.mirror_reverts;
                total.conflict_paths.extend(report.conflict_paths);
                total.downloads_ended.extend(report.downloads_ended);
                done(self)
            });
            total
        }

        /// The conflict copies of `name` in the local root.
        fn conflict_copies_of(&self, stem: &str) -> Vec<PathBuf> {
            std::fs::read_dir(&self.local_root)
                .expect("read local root")
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(&format!("{stem}~conflict-")))
                })
                .collect()
        }
    }

    /// The fixture's wall clock: past the move-settle window, so a
    /// delete under test is never mistaken for a rename in flight.
    #[test]
    fn a_wait_that_goes_on_is_looked_at_less_often_up_to_a_longest_delay() {
        let asked = Duration::from_secs(3);
        let run = constants::engine::PLANNER_WAIT_STRETCH_AFTER;
        let longest = Duration::from_secs(constants::engine::PLANNER_WAIT_MAX_SECONDS);
        assert_eq!(stretched_wait(asked, 0), asked);
        assert_eq!(stretched_wait(asked, run - 1), asked);
        assert_eq!(stretched_wait(asked, run), asked * 2);
        assert_eq!(stretched_wait(asked, run * 3), asked * 8);
        assert_eq!(stretched_wait(asked, u32::MAX), longest);
        // A delay that is longer than the longest stretch is kept.
        assert_eq!(stretched_wait(longest * 2, u32::MAX), longest * 2);
    }

    #[test]
    fn a_small_transfer_takes_the_lane_only_where_commits_are_shared() {
        // The filesystem provider flushes one drive for the transfers
        // of a moment: its small transfers have a lane.
        let mut shared = DaemonApp::new(Box::new(FilesystemProvider::new()));
        shared.apply_throttle_inputs(ThrottleInputs::default());
        let slots = shared.workgate_snapshot().caps.upload_concurrency;
        let lane = slots * constants::engine::SMALL_TRANSFERS_PER_SLOT;
        let small: Vec<_> = (0..lane + slots)
            .map(|_| acquire_transfer(&mut shared, WorkClass::Upload, true).expect("a permit"))
            .collect();
        assert_eq!(
            small
                .iter()
                .filter(|permit| permit.class == WorkClass::SmallUpload)
                .count(),
            lane,
            "the lane fills first, and the slots take what is left"
        );
        assert!(acquire_transfer(&mut shared, WorkClass::Upload, true).is_err());
        assert_eq!(
            acquire_transfer(&mut shared, WorkClass::Download, true)
                .expect("the other direction")
                .class,
            WorkClass::SmallDownload
        );
        // A transfer that is not small never takes a place in the lane.
        assert_eq!(
            acquire_transfer(&mut shared, WorkClass::Download, false)
                .expect("a slot")
                .class,
            WorkClass::Download
        );

        // A provider that pays for each transfer on its own has none.
        let mut alone = DaemonApp::default();
        alone.apply_throttle_inputs(ThrottleInputs::default());
        assert_eq!(
            acquire_transfer(&mut alone, WorkClass::Upload, true)
                .expect("a slot")
                .class,
            WorkClass::Upload
        );
    }

    /// A provider whose requests count against a rate limit of its
    /// account: it paces its lanes, and a test sets its answers.
    struct PacedProvider {
        answers: Arc<std::sync::atomic::AtomicU64>,
    }

    impl vapor_providers::Provider for PacedProvider {
        fn name(&self) -> &'static str {
            "paced"
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            vapor_providers::ProviderCapabilities {
                small_transfers_share_a_commit: false,
                paced_small_lanes: true,
                ..vapor_providers::ProviderCapabilities::GDRIVE_MVP
            }
        }
        fn rate_limit_answers(&self) -> u64 {
            self.answers.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn ensure_cloud_root(&self, _dir: &str) -> Result<(), ProviderError> {
            Ok(())
        }
        fn take_cloud_root(
            &self,
            _dir: &str,
            _identity: Option<&str>,
        ) -> Result<Option<String>, ProviderError> {
            Ok(None)
        }
        fn enumerate(
            &self,
            _dir: &RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, ProviderError> {
            Ok(Vec::new())
        }
        fn stat(
            &self,
            _path: &RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, ProviderError> {
            Ok(None)
        }
        fn content_hash(&self, _path: &RemotePath) -> Result<String, ProviderError> {
            Ok("hash".to_string())
        }
        fn begin_upload(
            &self,
            _request: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, ProviderError> {
            Err(ProviderError::permanent("no transfers"))
        }
        fn begin_download(
            &self,
            _request: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, ProviderError> {
            Err(ProviderError::permanent("no transfers"))
        }
        fn delete(
            &self,
            _path: &RemotePath,
            _op_id: &str,
            _seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
            Ok(vapor_providers::DeleteOutcome::Removed)
        }
        fn poll_changes(
            &self,
            _cursor: Option<&str>,
            _max: usize,
        ) -> Result<vapor_providers::ChangesPoll, ProviderError> {
            Err(ProviderError::permanent("no feed"))
        }
    }

    fn paced_app() -> (DaemonApp, Arc<std::sync::atomic::AtomicU64>, usize) {
        let answers = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut app = DaemonApp::new_with_clock(
            Box::new(PacedProvider {
                answers: answers.clone(),
            }),
            Arc::new(crate::clock::ManualClock::at_now()),
        );
        app.apply_throttle_inputs(ThrottleInputs::default());
        let slots = app.workgate_snapshot().caps.upload_concurrency;
        (app, answers, slots)
    }

    #[test]
    fn a_paced_lane_starts_at_the_slots_grows_with_each_job_and_halves_at_a_rate_limit_answer() {
        let (mut app, answers, slots) = paced_app();
        let cap = slots * (1 + constants::engine::SMALL_TRANSFERS_PER_SLOT);
        assert_eq!(
            app.small_lane_width(),
            Some(crate::lane_pace::LaneWidth {
                width: slots,
                floor: slots,
                cap,
            })
        );
        assert_eq!(
            acquire_transfer(&mut app, WorkClass::Upload, true)
                .expect("a slot")
                .class,
            WorkClass::Upload,
            "the lane is closed at the start"
        );
        assert_eq!(app.available_small_probes(), 0);

        // A place given back is no job that sent requests: a plan can
        // end with none.
        for _ in 0..3 {
            let permit = app.try_acquire_work(WorkClass::Planner).expect("a place");
            assert!(app.release_work(permit));
        }
        let hash = app.try_acquire_work(WorkClass::Hash).expect("a hash slot");
        assert!(app.release_work(hash));
        assert_eq!(app.small_lane_width().map(|lanes| lanes.width), Some(slots));

        // Three jobs end with no rate-limit answer: three places.
        for _ in 0..3 {
            app.note_a_job_that_sent_requests();
        }
        let small: Vec<_> = (0..3)
            .map(|_| {
                app.try_acquire_work(WorkClass::SmallUpload)
                    .expect("a place")
            })
            .collect();
        assert!(app.try_acquire_work(WorkClass::SmallUpload).is_err());
        assert_eq!(app.available_small_probes(), 3);
        assert_eq!(
            app.small_lane_width().map(|lanes| lanes.width),
            Some(slots + 3)
        );
        assert_eq!(app.take_lane_narrowing(), None);

        // The next permit reads an answer of the account: it halves the
        // width, which here is the floor, and the runtime gets it one
        // time for its log. A hash sends no request and ends no job of
        // the lane.
        answers.store(1, std::sync::atomic::Ordering::SeqCst);
        let hash = app.try_acquire_work(WorkClass::Hash).expect("a hash slot");
        assert!(app.release_work(hash));
        let halved = crate::lane_pace::LaneWidth {
            width: ((slots + 3) / 2).max(slots),
            floor: slots,
            cap,
        };
        assert_eq!(app.take_lane_narrowing(), Some(halved));
        assert_eq!(app.take_lane_narrowing(), None);
        assert_eq!(app.small_lane_width(), Some(halved));
        for permit in small {
            assert!(app.release_work(permit));
        }
        assert_eq!(
            acquire_transfer(&mut app, WorkClass::Upload, true)
                .expect("a slot")
                .class,
            WorkClass::Upload,
            "the lane is closed again"
        );
    }

    #[test]
    fn a_paced_provider_has_no_lane_for_the_hashes_of_small_files() {
        let (mut app, _, _) = paced_app();
        for _ in 0..10 {
            app.note_a_job_that_sent_requests();
        }
        assert_eq!(
            acquire_transfer(&mut app, WorkClass::Upload, true)
                .expect("a place")
                .class,
            WorkClass::SmallUpload,
            "the lane is open"
        );
        assert_eq!(
            acquire_hash(&mut app, true).expect("a hash place").class,
            WorkClass::Hash,
            "a hash sends no request"
        );
    }

    #[test]
    fn the_status_gives_the_lane_in_effect_and_no_lane_while_a_ceiling_closes_it() {
        let (mut app, _, slots) = paced_app();
        for _ in 0..3 {
            app.note_a_job_that_sent_requests();
        }
        let hash = app.try_acquire_work(WorkClass::Hash).expect("a hash slot");
        assert!(app.release_work(hash));
        assert_eq!(
            app.small_lane_width().map(|lanes| lanes.width),
            Some(slots + 3)
        );
        // A ceiling of the user on transfers closes the lanes of small
        // work, and lowers the slots.
        app.set_concurrent_transfers(Some(1));
        let lanes = app.small_lane_width().expect("a paced provider");
        assert_eq!((lanes.width, lanes.cap), (lanes.floor, lanes.floor));
        assert!(lanes.floor <= 1, "the ceiling holds: {lanes:?}");
    }

    /// The filesystem provider, with the lanes of a provider whose
    /// requests count against a rate limit of its account.
    struct PacedFilesystem(FilesystemProvider);

    impl vapor_providers::Provider for PacedFilesystem {
        fn name(&self) -> &'static str {
            self.0.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            vapor_providers::ProviderCapabilities {
                small_transfers_share_a_commit: false,
                paced_small_lanes: true,
                ..self.0.capabilities()
            }
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), ProviderError> {
            self.0.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, ProviderError> {
            self.0.take_cloud_root(dir, identity)
        }
        fn enumerate(
            &self,
            directory: &RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, ProviderError> {
            self.0.enumerate(directory)
        }
        fn stat(
            &self,
            path: &RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, ProviderError> {
            self.0.stat(path)
        }
        fn content_hash(&self, path: &RemotePath) -> Result<String, ProviderError> {
            self.0.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: UploadRequest,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            self.0.begin_upload(request)
        }
        fn begin_download(
            &self,
            request: DownloadRequest,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            self.0.begin_download(request)
        }
        fn delete(
            &self,
            path: &RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
            self.0.delete(path, op_id, seen)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, ProviderError> {
            self.0.poll_changes(cursor, max)
        }
    }

    #[test]
    fn a_paced_lane_grows_by_the_jobs_of_an_upload_that_sent_requests() {
        let mut fixture = Fixture::with_provider(|cloud_root| {
            Box::new(PacedFilesystem(
                FilesystemProvider::with_root(cloud_root).expect("provider"),
            ))
        });
        let slots = fixture.app.workgate_snapshot().caps.upload_concurrency;
        std::fs::write(fixture.local_root.join("a.txt"), b"one").expect("seed");

        let report = run_one(&mut fixture, "a.txt", PendingIntentKind::Upload);

        assert_eq!((report.completed, report.failed), (1, 0));
        let hash = fixture
            .app
            .try_acquire_work(WorkClass::Hash)
            .expect("a hash slot");
        assert!(fixture.app.release_work(hash));
        assert_eq!(
            fixture.app.small_lane_width().map(|lanes| lanes.width),
            Some(slots + 2),
            "the probe and the transfer"
        );
    }

    fn fixture_now() -> SystemTime {
        timestamp_ms(constants::engine::MOVE_SETTLE_DELAY_SECONDS * 1_000 + 1_000)
    }

    fn timestamp_ms(milliseconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(milliseconds)
    }

    #[test]
    fn upload_intent_copies_real_bytes_to_the_provider() {
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("docs/report.md");
        std::fs::create_dir_all(local_file.parent().unwrap()).expect("dirs");
        std::fs::write(&local_file, b"real payload").expect("seed local");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(16);

        assert_eq!(report.completed, 1);
        assert_eq!(report.failed, 0);
        let uploaded = fixture.cloud_root.join("docs/report.md");
        assert_eq!(std::fs::read(&uploaded).expect("uploaded"), b"real payload");
        // The remote echo cache carries the op-id + hash of our write.
        assert!(
            fixture
                .remote_echoes
                .has_write_record("docs/report.md", timestamp_ms(1))
        );
        assert_eq!(
            fixture.state_db.queue_depth().expect("queue depth"),
            0,
            "intent must complete durably"
        );
    }

    /// Records `body` as the content last synced at `local_file`.
    fn seed_synced_index(fixture: &mut Fixture, local_file: &Path, body: &[u8]) {
        fixture
            .state_db
            .set_sync_index(
                local_file,
                &hash_hex_of_bytes(body),
                body.len() as u64,
                None,
                None,
                "op-mine",
                timestamp_ms(0),
            )
            .expect("seed index");
    }

    #[test]
    fn delete_intent_removes_the_remote_object() {
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("a.txt");
        std::fs::write(fixture.cloud_root.join("a.txt"), b"remote copy").expect("seed remote");
        seed_synced_index(&mut fixture, &local_file, b"remote copy");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(report.completed, 1);
        assert!(!fixture.cloud_root.join("a.txt").exists());
    }

    /// Leases a fresh deletion of a synced file, as its first planning
    /// meets it.
    fn start_first_planning_of_a_deletion(fixture: &mut Fixture) -> PathBuf {
        let local = fixture.local_root.join("gone.txt");
        std::fs::write(fixture.cloud_root.join("gone.txt"), b"synced").expect("remote");
        seed_synced_index(fixture, &local, b"synced");
        fixture
            .state_db
            .enqueue_intent(&local, PendingIntentKind::Delete, timestamp_ms(0))
            .expect("enqueue");
        let intent = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("intent");
        assert_eq!(intent.attempt_count, 0);
        fixture
            .executor
            .try_start(&mut fixture.app, intent, timestamp_ms(0));
        fixture.cloud_root.join("gone.txt")
    }

    #[test]
    fn a_deletion_does_not_wait_when_no_create_can_follow() {
        let mut fixture = Fixture::new();
        let cloud = start_first_planning_of_a_deletion(&mut fixture);

        let report = fixture.run_to_quiescence(8);

        assert_eq!((report.completed, report.retried), (1, 0));
        assert!(!cloud.exists(), "the deletion reached the cloud at once");
    }

    #[test]
    fn a_deletion_waits_while_local_events_are_still_in_their_quiet_window() {
        let mut fixture = Fixture::new();
        fixture.local_changes_pending = true;
        let cloud = start_first_planning_of_a_deletion(&mut fixture);

        let report = fixture.run_to_quiescence(8);

        assert_eq!((report.completed, report.retried), (0, 1));
        assert!(cloud.exists(), "the create half of a rename may still come");
    }

    /// Plans the queued deletion of `path` once at `at`: the row it
    /// leaves in the queue, or `None` when it ended.
    fn plan_deletion_at(
        fixture: &mut Fixture,
        path: &Path,
        at: SystemTime,
    ) -> Option<DurableIntentRecord> {
        let leased = fixture
            .state_db
            .lease_next_ready(at)
            .expect("lease")
            .expect("the deletion is due");
        assert_eq!(leased.path, path);
        assert_eq!(
            fixture.executor.try_start(&mut fixture.app, leased, at),
            StartDecision::Started
        );
        fixture.run_to_quiescence_at(at, 8);
        fixture
            .state_db
            .list_queue_intents(100)
            .expect("queue")
            .into_iter()
            .find(|intent| intent.path == path)
    }

    /// A synced `old.txt` that this device no longer has, with its
    /// deletion queued at 0, and a new `new.txt` of `body` whose upload
    /// waits in the queue.
    fn deletion_with_an_upload_in_the_queue(fixture: &mut Fixture, body: &[u8]) -> PathBuf {
        let old = fixture.local_root.join("old.txt");
        std::fs::write(fixture.cloud_root.join("old.txt"), b"synced").expect("remote");
        seed_synced_index(fixture, &old, b"synced");
        fixture
            .state_db
            .enqueue_intent(&old, PendingIntentKind::Delete, timestamp_ms(0))
            .expect("enqueue the deletion");
        let new = fixture.local_root.join("new.txt");
        std::fs::write(&new, body).expect("the new file");
        fixture
            .state_db
            .enqueue_intent(&new, PendingIntentKind::Upload, timestamp_ms(1_000_000))
            .expect("enqueue the upload");
        old
    }

    #[test]
    fn a_deletion_waits_while_an_upload_of_its_size_waits_and_goes_at_the_longest_wait() {
        let mut fixture = Fixture::new();
        let old = deletion_with_an_upload_in_the_queue(&mut fixture, b"SYNCED");
        let longest = constants::engine::RENAME_HALF_WAIT_MAX_SECONDS * 1_000;

        // The upload can be the file under its new name: the deletion
        // waits, past the 9 seconds of before, as no try and no failure.
        for at in [4_000, 20_000, longest - 1_000] {
            let waiting =
                plan_deletion_at(&mut fixture, &old, timestamp_ms(at)).expect("the deletion waits");
            assert_eq!(
                waiting.last_error.as_deref(),
                Some(constants::engine::RENAME_HALF_WAIT_REASON)
            );
            assert_eq!(waiting.tries(), 0, "the wait counts no try at {at} ms");
            assert!(fixture.cloud_root.join("old.txt").exists());
        }
        assert_eq!(fixture.state_db.blocked_depth().expect("blocked"), 0);

        // The longest wait is over: the deletion goes.
        assert!(plan_deletion_at(&mut fixture, &old, timestamp_ms(longest + 3_000)).is_none());
        assert!(!fixture.cloud_root.join("old.txt").exists());
    }

    #[test]
    fn a_waiting_deletion_is_planned_again_after_as_long_as_it_waited_within_bounds() {
        let secs = Duration::from_secs;
        let first = constants::engine::MOVE_SETTLE_DELAY_SECONDS;
        let longest = constants::engine::RENAME_HALF_WAIT_LONGEST_DELAY_SECONDS;
        let end = constants::engine::RENAME_HALF_WAIT_MAX_SECONDS;
        let between = (first + longest) / 2;

        assert_eq!(rename_half_delay(Duration::ZERO), secs(first));
        assert_eq!(rename_half_delay(secs(between)), secs(between));
        assert_eq!(rename_half_delay(secs(longest)), secs(longest));
        assert_eq!(rename_half_delay(secs(end / 2)), secs(longest));
        // The last delay ends with the wait, not after it.
        let last = secs(end - longest / 2);
        assert_eq!(rename_half_delay(last), secs(end) - last);
    }

    #[test]
    fn a_deletion_that_waits_its_whole_wait_is_planned_a_few_times_and_goes_at_its_end() {
        let mut fixture = Fixture::new();
        let old = deletion_with_an_upload_in_the_queue(&mut fixture, b"SYNCED");
        let end = timestamp_ms(constants::engine::RENAME_HALF_WAIT_MAX_SECONDS * 1_000);

        // Each planning takes a lease and a planner place, so a wait of
        // minutes is planned a dozen times or so, not each settle window.
        let mut at = timestamp_ms(0);
        let mut holds = 0;
        while let Some(waiting) = plan_deletion_at(&mut fixture, &old, at) {
            holds += 1;
            assert!(holds <= 16, "the deletion was planned {holds} times");
            at = waiting.available_at;
        }

        assert_eq!(at, end, "the deletion goes at the end of its wait");
        assert!(!fixture.cloud_root.join("old.txt").exists());
    }

    #[test]
    fn a_deletion_with_no_upload_of_its_size_goes_at_once() {
        let mut fixture = Fixture::new();
        let old = deletion_with_an_upload_in_the_queue(&mut fixture, b"another size");

        assert!(plan_deletion_at(&mut fixture, &old, fixture_now()).is_none());
        assert!(!fixture.cloud_root.join("old.txt").exists());
    }

    /// A synced `old.txt` that this device no longer has, with its
    /// deletion queued at 0 and nothing else in the queue.
    fn deletion_of_a_synced_file(fixture: &mut Fixture) -> PathBuf {
        let old = fixture.local_root.join("old.txt");
        std::fs::write(fixture.cloud_root.join("old.txt"), b"synced").expect("remote");
        seed_synced_index(fixture, &old, b"synced");
        fixture
            .state_db
            .enqueue_intent(&old, PendingIntentKind::Delete, timestamp_ms(0))
            .expect("enqueue the deletion");
        old
    }

    #[test]
    fn a_deletion_waits_while_a_walk_runs_and_goes_at_the_longest_wait() {
        let mut fixture = Fixture::new();
        fixture.walk_running = true;
        let old = deletion_of_a_synced_file(&mut fixture);
        let longest = constants::engine::RENAME_HALF_WAIT_MAX_SECONDS * 1_000;

        // The walk can still find the file at a new place: the deletion
        // waits, as no try and no failure, and says what it waits for.
        for at in [4_000, 20_000, longest - 1_000] {
            let waiting = plan_deletion_at(&mut fixture, &old, timestamp_ms(at))
                .expect("the deletion waits for the walk");
            assert_eq!(
                waiting.last_error.as_deref(),
                Some(constants::engine::RENAME_HALF_SCAN_WAIT_REASON)
            );
            assert_eq!(waiting.tries(), 0, "the wait counts no try at {at} ms");
            assert!(fixture.cloud_root.join("old.txt").exists());
        }
        assert_eq!(fixture.state_db.blocked_depth().expect("blocked"), 0);

        // The walk still runs, and the longest wait is over: the
        // deletion goes.
        assert!(plan_deletion_at(&mut fixture, &old, timestamp_ms(longest + 3_000)).is_none());
        assert!(!fixture.cloud_root.join("old.txt").exists());
    }

    #[test]
    fn a_deletion_waits_for_no_walk_when_none_runs() {
        let mut fixture = Fixture::new();
        let old = deletion_of_a_synced_file(&mut fixture);

        assert!(plan_deletion_at(&mut fixture, &old, timestamp_ms(4_000)).is_none());
        assert!(!fixture.cloud_root.join("old.txt").exists());
    }

    #[test]
    fn a_deletion_that_an_answer_queued_waits_for_no_walk() {
        let mut fixture = Fixture::new();
        fixture.walk_running = true;
        let old = fixture.local_root.join("old.txt");
        std::fs::write(fixture.cloud_root.join("old.txt"), b"synced").expect("remote");
        seed_synced_index(&mut fixture, &old, b"synced");
        fixture
            .state_db
            .enqueue_intents_coalesced_with(
                &[(old.clone(), PendingIntentKind::Delete, timestamp_ms(0))],
                crate::safeguards::IntentSource::Fresh,
                crate::state_db::Approval::Guards,
            )
            .expect("enqueue the deletion that the answer asked for");

        assert!(plan_deletion_at(&mut fixture, &old, timestamp_ms(4_000)).is_none());
        assert!(!fixture.cloud_root.join("old.txt").exists());
    }

    /// A synced `old.txt` that the cloud removed, with its removal on
    /// this device queued at 0, and a download of `new.txt` in the
    /// queue, a name with no file and no index row here.
    fn cloud_removal_with_a_download_in_the_queue(fixture: &mut Fixture) -> (PathBuf, PathBuf) {
        let old = fixture.local_root.join("old.txt");
        std::fs::write(&old, b"synced").expect("local");
        seed_synced_index(fixture, &old, b"synced");
        fixture
            .state_db
            .enqueue_intent(&old, PendingIntentKind::ApplyRemoteDelete, timestamp_ms(0))
            .expect("enqueue the removal");
        let new = fixture.local_root.join("new.txt");
        fixture
            .state_db
            .enqueue_intent(&new, PendingIntentKind::Download, timestamp_ms(1_000_000))
            .expect("enqueue the download");
        (old, new)
    }

    #[test]
    fn a_cloud_removal_waits_for_a_download_of_its_size_or_of_a_size_that_nothing_said() {
        let past_the_quiet = constants::engine::CLOUD_REMOVAL_SETTLE_SECONDS * 1_000 + 1_000;
        for (said, waits) in [(None, true), (Some(6), true), (Some(7), false)] {
            let mut fixture = Fixture::new();
            let (old, new) = cloud_removal_with_a_download_in_the_queue(&mut fixture);
            fixture.cloud_sizes.note(&new, said);

            let left = plan_deletion_at(&mut fixture, &old, timestamp_ms(past_the_quiet));

            assert_eq!(left.is_some(), waits, "size {said:?}");
            assert_eq!(old.exists(), waits, "size {said:?}");
            if let Some(waiting) = left {
                assert_eq!(
                    waiting.last_error.as_deref(),
                    Some(constants::engine::RENAME_HALF_WAIT_REASON)
                );
                assert_eq!(waiting.tries(), 0);
            }
        }
    }

    #[test]
    fn after_a_start_a_cloud_removal_waits_for_a_download_of_any_size_at_most_the_longest_wait() {
        let mut fixture = Fixture::new();
        let (old, _) = cloud_removal_with_a_download_in_the_queue(&mut fixture);
        // The daemon started at 100 s with no size in memory. The wait
        // counts from the start, not from the queue.
        let started = 100_000;
        fixture.syncing_since = timestamp_ms(started);
        let longest = constants::engine::RENAME_HALF_WAIT_MAX_SECONDS * 1_000;

        let waiting = plan_deletion_at(&mut fixture, &old, timestamp_ms(started + longest - 1_000))
            .expect("the removal waits");
        assert_eq!(
            waiting.last_error.as_deref(),
            Some(constants::engine::RENAME_HALF_WAIT_REASON)
        );
        assert!(old.exists());

        assert!(
            plan_deletion_at(&mut fixture, &old, timestamp_ms(started + longest + 3_000)).is_none()
        );
        assert!(!old.exists(), "the removal went at the longest wait");
    }

    /// A synced `old.txt` that the cloud removed, with its removal on
    /// this device queued at 0 with `approval`, and nothing else in
    /// the queue.
    fn cloud_removal_of_a_synced_file(
        fixture: &mut Fixture,
        approval: crate::state_db::Approval,
    ) -> PathBuf {
        let old = fixture.local_root.join("old.txt");
        std::fs::write(&old, b"synced").expect("local");
        seed_synced_index(fixture, &old, b"synced");
        fixture
            .state_db
            .enqueue_intents_coalesced_with(
                &[(
                    old.clone(),
                    PendingIntentKind::ApplyRemoteDelete,
                    timestamp_ms(0),
                )],
                crate::safeguards::IntentSource::Fresh,
                approval,
            )
            .expect("enqueue the removal");
        old
    }

    #[test]
    fn a_cloud_removal_waits_while_a_walk_runs_and_goes_at_the_longest_wait() {
        // In `two-way` a download finds the move with no id. In
        // `pull-only` only a walk does, by the id of the object.
        for (sync_mode, id) in [
            (vapor_shared::SyncMode::TwoWay, None),
            (vapor_shared::SyncMode::TwoWay, Some("id-old")),
            (vapor_shared::SyncMode::PullOnly, Some("id-old")),
        ] {
            let mut fixture = Fixture::new();
            fixture.sync_mode = sync_mode;
            fixture.walk_running = true;
            let old = cloud_removal_of_a_synced_file(&mut fixture, crate::state_db::Approval::None);
            if let Some(id) = id {
                fixture
                    .state_db
                    .set_sync_index_remote_id(&old, id)
                    .expect("id");
            }
            let past_the_quiet = constants::engine::CLOUD_REMOVAL_SETTLE_SECONDS * 1_000 + 1_000;
            let longest = constants::engine::RENAME_HALF_WAIT_MAX_SECONDS * 1_000;

            // The walk can still find the file at a new place in the
            // cloud: the removal waits, as no try and no failure, and
            // says what it waits for.
            for at in [past_the_quiet, 20_000, longest - 1_000] {
                let waiting = plan_deletion_at(&mut fixture, &old, timestamp_ms(at))
                    .expect("the removal waits for the walk");
                assert_eq!(
                    waiting.last_error.as_deref(),
                    Some(constants::engine::RENAME_HALF_SCAN_WAIT_REASON),
                    "{sync_mode:?}, {id:?}"
                );
                assert_eq!(waiting.tries(), 0, "{sync_mode:?}, {id:?} at {at} ms");
                assert!(old.exists(), "{sync_mode:?}, {id:?} at {at} ms");
            }
            assert_eq!(fixture.state_db.blocked_depth().expect("blocked"), 0);

            // The walk still runs, and the longest wait is over: the
            // removal goes.
            assert!(
                plan_deletion_at(&mut fixture, &old, timestamp_ms(longest + 3_000)).is_none(),
                "{sync_mode:?}, {id:?}"
            );
            assert!(!old.exists(), "{sync_mode:?}, {id:?}");
        }
    }

    #[test]
    fn a_mirror_removal_with_no_id_waits_for_no_walk() {
        // In `pull-only`, a walk pairs a file with a new place by its
        // id only, and a download finds no move: with no id, nothing
        // can turn the removal into a move.
        let past_the_quiet = constants::engine::CLOUD_REMOVAL_SETTLE_SECONDS * 1_000 + 1_000;
        let mut fixture = Fixture::new();
        fixture.sync_mode = vapor_shared::SyncMode::PullOnly;
        fixture.walk_running = true;
        let old = cloud_removal_of_a_synced_file(&mut fixture, crate::state_db::Approval::None);

        assert!(plan_deletion_at(&mut fixture, &old, timestamp_ms(past_the_quiet)).is_none());
        assert!(!old.exists());
    }

    #[test]
    fn a_cloud_removal_waits_for_no_walk_when_none_runs_or_when_an_answer_queued_it() {
        let past_the_quiet = constants::engine::CLOUD_REMOVAL_SETTLE_SECONDS * 1_000 + 1_000;
        for (walk_running, approval) in [
            (false, crate::state_db::Approval::None),
            (true, crate::state_db::Approval::Guards),
        ] {
            let mut fixture = Fixture::new();
            fixture.walk_running = walk_running;
            let old = cloud_removal_of_a_synced_file(&mut fixture, approval);

            assert!(
                plan_deletion_at(&mut fixture, &old, timestamp_ms(past_the_quiet)).is_none(),
                "{approval:?}"
            );
            assert!(!old.exists(), "{approval:?}");
        }
    }

    #[test]
    fn a_delete_with_no_index_row_keeps_the_cloud_file_and_downloads_it() {
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("a.txt");
        std::fs::write(fixture.cloud_root.join("a.txt"), b"never compared here")
            .expect("seed remote");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(report.completed, 1);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("a.txt")).expect("cloud file kept"),
            b"never compared here"
        );
        let restored = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("a download brings the file back");
        assert_eq!(restored.kind, PendingIntentKind::Download);
        assert_eq!(restored.path, local_file);
    }

    #[test]
    fn a_delete_under_a_spelling_that_its_folder_left_removes_nothing_and_brings_nothing_down() {
        let mut fixture = Fixture::new();
        if !crate::name_collision::folds_case_at(&fixture.local_root) {
            // Two spellings are two folders on this volume.
            return;
        }
        // The folder took the capitals of the cloud, with its rows. The
        // removal of one of its files was queued under its old spelling
        // before that.
        let folder = fixture.local_root.join("Docs");
        std::fs::create_dir_all(&folder).expect("folder");
        std::fs::create_dir_all(fixture.cloud_root.join("Docs")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("Docs/c.txt"), b"removed here").expect("remote");
        seed_synced_index(&mut fixture, &folder.join("c.txt"), b"removed here");
        let old = fixture.local_root.join("docs/c.txt");
        fixture
            .state_db
            .enqueue_intent(&old, PendingIntentKind::Delete, timestamp_ms(0))
            .expect("enqueue the deletion");

        // The rows of the old spelling moved, and the cloud answers by
        // the exact name: it has nothing at the old path. The walk of
        // the folder decides, and this deletion removes nothing and
        // brings nothing down.
        assert!(plan_deletion_at(&mut fixture, &old, timestamp_ms(4_000)).is_none());
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Docs/c.txt")).expect("the cloud file stays"),
            b"removed here"
        );
        assert!(
            fixture
                .state_db
                .list_queue_intents(8)
                .expect("queue")
                .is_empty(),
            "no download is queued"
        );
        assert!(!folder.join("c.txt").exists());
    }

    #[test]
    fn a_delete_of_a_file_that_is_back_keeps_the_cloud_file_and_queues_an_upload() {
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("a.txt");
        std::fs::write(fixture.cloud_root.join("a.txt"), b"synced body").expect("seed remote");
        seed_synced_index(&mut fixture, &local_file, b"synced body");
        // The removal was undone before the delete ran.
        std::fs::write(&local_file, b"synced body").expect("file is back");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(report.completed, 1);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("a.txt")).expect("cloud file kept"),
            b"synced body"
        );
        let queued = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("an upload compares the file that came back");
        assert_eq!(queued.kind, PendingIntentKind::Upload);
        assert_eq!(queued.path, local_file);
    }

    #[test]
    fn a_folder_that_is_back_is_not_removed_from_the_cloud() {
        let mut fixture = Fixture::new();
        let dir = fixture.local_root.join("album");
        std::fs::create_dir_all(&dir).expect("local folder is back");
        std::fs::create_dir_all(fixture.cloud_root.join("album")).expect("empty cloud folder");

        let intent = fixture.enqueue_and_lease(&dir, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(report.completed, 1);
        assert!(fixture.cloud_root.join("album").is_dir());
        assert_eq!(fixture.state_db.queue_depth().expect("queue depth"), 0);
    }

    #[test]
    fn delete_of_already_missing_remote_completes_as_convergence() {
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("never-uploaded.txt");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(report.completed, 1);
        assert_eq!(report.failed, 0);
    }

    #[test]
    fn local_delete_refused_when_remote_diverged_and_enqueues_download() {
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("shared.txt");
        // We last synced this path (op-id "op-mine", content "v1").
        fixture
            .state_db
            .set_sync_index(
                &local_file,
                &hash_hex_of_bytes(b"v1"),
                2,
                None,
                None,
                "op-mine",
                timestamp_ms(0),
            )
            .expect("seed index");
        // Another device modified the remote since our last sync.
        std::fs::write(
            fixture.cloud_root.join("shared.txt"),
            b"v2-from-other-device",
        )
        .expect("seed remote");
        // The user deleted the file locally (hence the Delete intent).
        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(report.completed, 1);
        // The newer remote content is preserved, not destroyed.
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("shared.txt")).expect("remote intact"),
            b"v2-from-other-device"
        );
        // A Download was enqueued to restore the newer remote locally.
        let restored = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("download intent enqueued");
        assert_eq!(restored.kind, PendingIntentKind::Download);
        assert_eq!(restored.path, local_file);
    }

    /// A synced file that this device removed, while the cloud object
    /// still holds `body`, the content that the last sync saw.
    fn fixture_with_a_removed_synced_file(body: &[u8]) -> (Fixture, PathBuf) {
        let mut fixture = Fixture::new();
        std::fs::create_dir_all(fixture.local_root.join("notes")).expect("local folder");
        std::fs::create_dir_all(fixture.cloud_root.join("notes")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("notes/first.txt"), body).expect("seed remote");
        let local_file = fixture.local_root.join("notes/first.txt");
        seed_synced_index(&mut fixture, &local_file, body);
        (fixture, local_file)
    }

    fn run_alone(fixture: &mut Fixture, intent: DurableIntentRecord) {
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(16);
        assert_eq!((report.completed, report.failed), (1, 0));
    }

    #[test]
    fn a_late_download_of_a_file_removed_here_brings_nothing_and_asks_for_a_scan() {
        // The row and the cloud object are the last upload of the file.
        // A change of the feed from before that upload asks for a
        // download, and the user removed the file in that time. The
        // deletion that the watcher reported waits in the queue, or a
        // scan found the removal and there is none yet. The stat of the
        // provider carries the hash, or the planner reads it.
        for hashes_in_stat in [false, true] {
            for a_deletion_waits in [false, true] {
                let case = format!(
                    "hashes in the stat: {hashes_in_stat}, a deletion waits: {a_deletion_waits}"
                );
                let (mut fixture, noted, local) = fixture_with_the_same_content_on_both_sides(None);
                noted
                    .hashes_in_stat
                    .store(hashes_in_stat, std::sync::atomic::Ordering::SeqCst);
                seed_synced_index(&mut fixture, &local, b"our edit");
                std::fs::remove_file(&local).expect("the user removes the file");
                let download = fixture.enqueue_and_lease(&local, PendingIntentKind::Download);
                if a_deletion_waits {
                    fixture
                        .state_db
                        .enqueue_intent(&local, PendingIntentKind::Delete, timestamp_ms(0))
                        .expect("the deletion that the watcher reported");
                }

                run_alone(&mut fixture, download);

                assert!(
                    !local.exists(),
                    "{case}: the download brought the file back"
                );
                let row = fixture.state_db.sync_index(&local).expect("index");
                assert!(
                    row.is_some_and(|row| row.remote_modified_at.is_some()),
                    "{case}: the row takes the time of the object"
                );
                assert_eq!(
                    queued_kinds(&fixture),
                    the_scan_of_the_root_and(&fixture, a_deletion_waits),
                    "{case}: a scan of the folder decides the removal"
                );
            }
        }
    }

    /// The kinds and paths of the intents in the queue, in one order.
    fn queued_kinds(fixture: &Fixture) -> Vec<(PendingIntentKind, PathBuf)> {
        let mut queued: Vec<_> = fixture
            .state_db
            .list_queue_intents(16)
            .expect("queue")
            .into_iter()
            .map(|intent| (intent.kind, intent.path))
            .collect();
        queued.sort_by_key(|(kind, path)| (format!("{kind:?}"), path.clone()));
        queued
    }

    /// A scan of the local root, and the deletion of `doc.txt` that the
    /// watcher queued when `with_a_deletion`. No deletion comes from the
    /// download itself.
    fn the_scan_of_the_root_and(
        fixture: &Fixture,
        with_a_deletion: bool,
    ) -> Vec<(PendingIntentKind, PathBuf)> {
        let mut expected = vec![(
            PendingIntentKind::ReconcileSubtree,
            fixture.local_root.clone(),
        )];
        if with_a_deletion {
            expected.push((
                PendingIntentKind::Delete,
                fixture.local_root.join("doc.txt"),
            ));
        }
        expected.sort_by_key(|(kind, path)| (format!("{kind:?}"), path.clone()));
        expected
    }

    #[test]
    fn a_pull_only_download_brings_back_a_file_removed_here() {
        let (mut fixture, local_file) = fixture_with_a_removed_synced_file(b"the source of truth");
        fixture.sync_mode = vapor_shared::SyncMode::PullOnly;
        let download = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Download);
        run_alone(&mut fixture, download);
        assert_eq!(
            std::fs::read(&local_file).expect("the file is back"),
            b"the source of truth"
        );
    }

    #[test]
    fn an_approved_download_brings_back_a_file_removed_here() {
        let (mut fixture, local_file) = fixture_with_a_removed_synced_file(b"merged");
        // The merge after an answer about a root queues its downloads
        // with an approval.
        fixture
            .state_db
            .enqueue_intents_coalesced_with(
                &[(
                    local_file.clone(),
                    PendingIntentKind::Download,
                    timestamp_ms(0),
                )],
                crate::safeguards::IntentSource::ReconcileBacklog,
                crate::state_db::Approval::Guards,
            )
            .expect("enqueue");
        let download = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("the download");
        run_alone(&mut fixture, download);
        assert_eq!(
            std::fs::read(&local_file).expect("the file is back"),
            b"merged"
        );
    }

    #[test]
    fn a_download_brings_back_a_file_removed_while_an_ignore_rule_hid_it() {
        let (mut fixture, local_file) = fixture_with_a_removed_synced_file(b"hidden body");
        fixture
            .state_db
            .mark_sync_index_hidden(&local_file, timestamp_ms(0))
            .expect("mark");
        let download = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Download);
        run_alone(&mut fixture, download);
        assert_eq!(
            std::fs::read(&local_file).expect("the file is back"),
            b"hidden body"
        );
    }

    #[test]
    fn a_download_brings_back_a_file_removed_here_when_the_cloud_copy_changed() {
        // Another size, and the same size with other bytes.
        for cloud in [&b"a longer body from another device"[..], b"synced bodY"] {
            let (mut fixture, local_file) = fixture_with_a_removed_synced_file(b"synced body");
            std::fs::write(fixture.cloud_root.join("notes/first.txt"), cloud)
                .expect("the other device");
            let download = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Download);
            run_alone(&mut fixture, download);
            assert_eq!(std::fs::read(&local_file).expect("the file is back"), cloud);
        }
    }

    /// Wraps the filesystem provider, and plays another device that
    /// writes the cloud file of a deletion after the probe of the
    /// deletion read it: right before the request reaches the
    /// provider, for as many deletions as `writes_left` says.
    struct WriterBeforeDelete {
        inner: FilesystemProvider,
        cloud_root: PathBuf,
        writes_left: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl vapor_providers::Provider for WriterBeforeDelete {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), vapor_providers::ProviderError> {
            self.inner.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.take_cloud_root(dir, identity)
        }
        fn enumerate(
            &self,
            directory: &RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.inner.enumerate(directory)
        }
        fn stat(
            &self,
            path: &RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.inner.stat(path)
        }
        fn content_hash(
            &self,
            path: &RemotePath,
        ) -> Result<String, vapor_providers::ProviderError> {
            self.inner.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: UploadRequest,
        ) -> Result<Box<dyn TransferSession>, vapor_providers::ProviderError> {
            self.inner.begin_upload(request)
        }
        fn begin_download(
            &self,
            request: DownloadRequest,
        ) -> Result<Box<dyn TransferSession>, vapor_providers::ProviderError> {
            self.inner.begin_download(request)
        }
        fn delete(
            &self,
            path: &RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, vapor_providers::ProviderError> {
            use std::sync::atomic::Ordering;
            // One thread runs the test, so the look and the count agree.
            if self.writes_left.load(Ordering::SeqCst) > 0 {
                self.writes_left.fetch_sub(1, Ordering::SeqCst);
                std::fs::write(
                    self.cloud_root.join(path.as_str()),
                    b"written by another device",
                )
                .expect("the other device writes");
            }
            self.inner.delete(path, op_id, seen)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            self.inner.poll_changes(cursor, max)
        }
    }

    /// Wraps the filesystem provider, and hides the paths in `hidden`
    /// the way a cloud hides an object that no one removed: no stat
    /// and no listing shows it, and the look for a removal finds it.
    struct HidingProvider {
        inner: FilesystemProvider,
        hidden: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
        restores: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl HidingProvider {
        fn hides(&self, path: &RemotePath) -> bool {
            self.hidden.lock().expect("hidden").contains(path.as_str())
        }
    }

    impl vapor_providers::Provider for HidingProvider {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), vapor_providers::ProviderError> {
            self.inner.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.take_cloud_root(dir, identity)
        }
        fn enumerate(
            &self,
            directory: &RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            let mut entries = self.inner.enumerate(directory)?;
            entries.retain(|entry| !self.hides(&entry.path));
            Ok(entries)
        }
        fn stat(
            &self,
            path: &RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            if self.hides(path) {
                return Ok(None);
            }
            self.inner.stat(path)
        }
        fn look_for_removal(
            &self,
            path: &RemotePath,
        ) -> Result<vapor_providers::RemovalLook, vapor_providers::ProviderError> {
            let entry = self.inner.stat(path)?;
            Ok(match entry {
                Some(entry) if self.hides(path) => vapor_providers::RemovalLook::Hidden(entry),
                Some(entry) => vapor_providers::RemovalLook::Present(entry),
                None => vapor_providers::RemovalLook::Absent,
            })
        }
        fn restore_hidden(
            &self,
            path: &RemotePath,
        ) -> Result<vapor_providers::RemoteEntry, vapor_providers::ProviderError> {
            self.restores
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.hidden.lock().expect("hidden").remove(path.as_str());
            self.inner
                .stat(path)?
                .ok_or_else(|| vapor_providers::ProviderError::not_found("nothing to bring back"))
        }
        fn content_hash(
            &self,
            path: &RemotePath,
        ) -> Result<String, vapor_providers::ProviderError> {
            self.inner.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: UploadRequest,
        ) -> Result<Box<dyn TransferSession>, vapor_providers::ProviderError> {
            self.inner.begin_upload(request)
        }
        fn begin_download(
            &self,
            request: DownloadRequest,
        ) -> Result<Box<dyn TransferSession>, vapor_providers::ProviderError> {
            if self.hides(&request.remote_path) {
                return Err(vapor_providers::ProviderError::not_found("no such object"));
            }
            self.inner.begin_download(request)
        }
        fn delete(
            &self,
            path: &RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, vapor_providers::ProviderError> {
            self.inner.delete(path, op_id, seen)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            self.inner.poll_changes(cursor, max)
        }
    }

    /// A fixture whose cloud hides `shared.txt`, which holds `synced`
    /// as the sync index recorded it. It gives the count of restores.
    fn fixture_with_a_hidden_cloud_file(
        sync_mode: vapor_shared::SyncMode,
    ) -> (Fixture, Arc<std::sync::atomic::AtomicUsize>) {
        let restores = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&restores);
        let mut fixture = Fixture::with_provider(move |cloud_root| {
            Box::new(HidingProvider {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                hidden: Arc::new(std::sync::Mutex::new(
                    std::iter::once("shared.txt".to_string()).collect(),
                )),
                restores: counted,
            })
        });
        fixture.sync_mode = sync_mode;
        std::fs::write(fixture.cloud_root.join("shared.txt"), b"synced").expect("cloud file");
        let local_file = fixture.local_root.join("shared.txt");
        seed_synced_index(&mut fixture, &local_file, b"synced");
        (fixture, restores)
    }

    fn run_one(fixture: &mut Fixture, file: &str, kind: PendingIntentKind) -> StagedExecutorReport {
        let path = fixture.local_root.join(file);
        let intent = fixture.enqueue_and_lease(&path, kind);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_to_quiescence(8)
    }

    #[test]
    fn a_two_way_removal_brings_back_a_cloud_file_that_no_one_removed_and_keeps_the_local_one() {
        let (mut fixture, restores) =
            fixture_with_a_hidden_cloud_file(vapor_shared::SyncMode::TwoWay);
        let local_file = fixture.local_root.join("shared.txt");
        std::fs::write(&local_file, b"synced").expect("local file");

        let report = run_one(
            &mut fixture,
            "shared.txt",
            PendingIntentKind::ApplyRemoteDelete,
        );

        assert_eq!((report.completed, report.failed), (1, 0));
        assert_eq!(std::fs::read(&local_file).expect("kept"), b"synced");
        assert_eq!(restores.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn a_pull_only_removal_keeps_a_file_that_the_cloud_hides_and_writes_nothing() {
        let (mut fixture, restores) =
            fixture_with_a_hidden_cloud_file(vapor_shared::SyncMode::PullOnly);
        let local_file = fixture.local_root.join("shared.txt");
        std::fs::write(&local_file, b"synced").expect("local file");

        let report = run_one(
            &mut fixture,
            "shared.txt",
            PendingIntentKind::ApplyRemoteDelete,
        );

        assert_eq!((report.completed, report.failed), (1, 0));
        assert_eq!(std::fs::read(&local_file).expect("kept"), b"synced");
        assert_eq!(
            restores.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a mirror of the cloud never writes the cloud"
        );
    }

    #[test]
    fn a_pull_only_revert_keeps_a_file_that_the_cloud_hides_and_writes_nothing() {
        let (mut fixture, restores) =
            fixture_with_a_hidden_cloud_file(vapor_shared::SyncMode::PullOnly);
        let local_file = fixture.local_root.join("shared.txt");
        std::fs::write(&local_file, b"edited here").expect("local edit");

        let report = run_one(&mut fixture, "shared.txt", PendingIntentKind::Download);

        assert_eq!((report.completed, report.failed), (1, 0));
        assert_eq!(report.mirror_deletes, 0);
        assert_eq!(
            std::fs::read(&local_file).expect("kept"),
            b"edited here",
            "the cloud has nothing to send, and no one removed its object"
        );
        assert_eq!(restores.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn a_pull_only_removal_keeps_a_file_that_the_cloud_holds_and_queues_its_download() {
        // The feed said that the file went, and the cloud holds it when
        // the removal runs: a mark that Drive took off sends no change.
        let mut fixture = Fixture::new();
        fixture.sync_mode = vapor_shared::SyncMode::PullOnly;
        std::fs::write(fixture.cloud_root.join("shared.txt"), b"synced").expect("cloud file");
        let local_file = fixture.local_root.join("shared.txt");
        std::fs::write(&local_file, b"synced").expect("local file");
        seed_synced_index(&mut fixture, &local_file, b"synced");

        let report = run_one(
            &mut fixture,
            "shared.txt",
            PendingIntentKind::ApplyRemoteDelete,
        );

        assert_eq!((report.completed, report.failed), (1, 0));
        assert_eq!(report.mirror_deletes, 0);
        assert_eq!(std::fs::read(&local_file).expect("kept"), b"synced");
        assert_eq!(
            fixture
                .state_db
                .queued_kinds_at(&local_file)
                .expect("queue"),
            vec![PendingIntentKind::Download],
            "the download compares the file with the cloud"
        );
    }

    #[test]
    fn a_two_way_edit_goes_to_the_cloud_object_that_was_hidden_and_makes_no_second_one() {
        let (mut fixture, restores) =
            fixture_with_a_hidden_cloud_file(vapor_shared::SyncMode::TwoWay);
        let local_file = fixture.local_root.join("shared.txt");
        std::fs::write(&local_file, b"edited here").expect("local edit");

        let report = run_one(&mut fixture, "shared.txt", PendingIntentKind::Upload);

        assert_eq!((report.completed, report.failed), (1, 0));
        assert_eq!(restores.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("shared.txt")).expect("cloud file"),
            b"edited here"
        );
        let names: Vec<_> = std::fs::read_dir(&fixture.local_root)
            .expect("local root")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(names, vec!["shared.txt"], "no conflict copy");
    }

    #[test]
    fn a_push_only_upload_goes_to_the_cloud_object_that_was_hidden() {
        let (mut fixture, restores) =
            fixture_with_a_hidden_cloud_file(vapor_shared::SyncMode::PushOnly);
        std::fs::write(fixture.local_root.join("shared.txt"), b"the source").expect("local");

        let report = run_one(&mut fixture, "shared.txt", PendingIntentKind::Upload);

        assert_eq!((report.completed, report.failed), (1, 0));
        assert_eq!(restores.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("shared.txt")).expect("cloud file"),
            b"the source"
        );
    }

    /// A fixture where another device writes the cloud file of the
    /// first `writes` deletions between their probe and their request.
    fn fixture_with_a_writer_before_delete(writes: usize) -> Fixture {
        Fixture::with_provider(move |cloud_root| {
            Box::new(WriterBeforeDelete {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                cloud_root: cloud_root.to_path_buf(),
                writes_left: Arc::new(std::sync::atomic::AtomicUsize::new(writes)),
            })
        })
    }

    #[test]
    fn a_cloud_file_written_after_the_probe_of_its_deletion_is_kept() {
        let mut fixture = fixture_with_a_writer_before_delete(1);
        let local_file = fixture.local_root.join("shared.txt");
        let cloud_file = fixture.cloud_root.join("shared.txt");
        std::fs::write(&cloud_file, b"synced").expect("seed remote");
        seed_synced_index(&mut fixture, &local_file, b"synced");

        // The user deleted the file on this device. The probe reads
        // the object that the index describes, and the other device
        // writes before the request lands.
        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(
            std::fs::read(&cloud_file).expect("the write of the other device"),
            b"written by another device",
            "the deletion compared another object, so this one stays"
        );
        assert_eq!(report.completed, 0, "the deletion looks again");
        assert_eq!(report.failed, 0);
        assert!(
            fixture
                .state_db
                .sync_index(&local_file)
                .expect("index")
                .is_some(),
            "the row stays for the next look"
        );
        let waiting = fixture
            .state_db
            .list_queue_intents(10)
            .expect("queue rows")
            .remove(0);
        assert_eq!(waiting.kind, PendingIntentKind::Delete);
        assert_eq!(waiting.attempt_count, 0, "a wait, and no failed try");

        // The next look finds an object that is not what was synced:
        // keeping data wins, and the file comes down.
        let later = fixture_now() + Duration::from_secs(600);
        run_due_intent_at(&mut fixture, later);
        assert_eq!(
            std::fs::read(&cloud_file).expect("still there"),
            b"written by another device"
        );
        run_due_intent_at(&mut fixture, later);
        assert_eq!(
            std::fs::read(&local_file).expect("downloaded"),
            b"written by another device"
        );
        assert_eq!(fixture.state_db.queue_depth().expect("queue depth"), 0);
    }

    #[test]
    fn a_cloud_folder_that_got_a_file_after_its_listing_is_kept() {
        let mut fixture = Fixture::new();
        let dir = fixture.local_root.join("album");
        let cloud_dir = fixture.cloud_root.join("album");
        std::fs::create_dir_all(&cloud_dir).expect("empty cloud folder");

        // The deletion of the folder got its look: an empty folder.
        let intent = fixture.enqueue_and_lease(&dir, PendingIntentKind::Delete);
        // The upload slots are taken, so the request waits after the look.
        let held: Vec<_> =
            std::iter::from_fn(|| acquire_transfer(&mut fixture.app, WorkClass::Upload, true).ok())
                .collect();
        assert!(!held.is_empty());
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_to_quiescence(2);
        assert!(cloud_dir.is_dir(), "the request waits for a slot");

        // Another device puts a file into the folder, and a slot is free.
        std::fs::write(cloud_dir.join("new.txt"), b"arrived after the look").expect("new file");
        for permit in held {
            fixture.app.release_work(permit);
        }
        let report = fixture.run_to_quiescence(8);

        assert_eq!(
            std::fs::read(cloud_dir.join("new.txt")).expect("kept"),
            b"arrived after the look"
        );
        assert_eq!(report.failed, 0);
        assert_eq!(report.completed, 0, "the deletion looks again");
        let waiting = fixture
            .state_db
            .list_queue_intents(10)
            .expect("queue rows")
            .remove(0);
        assert_eq!(waiting.attempt_count, 0, "a wait, and no failed try");
    }

    /// Records `files` as synced under the fixture's local root, each
    /// with the content of its own path, at the time `at`.
    fn seed_rows(fixture: &mut Fixture, files: &[&str], at: SystemTime) {
        for file in files {
            let path = fixture.local_root.join(file);
            fixture
                .state_db
                .set_sync_index(
                    &path,
                    &hash_hex_of_bytes(file.as_bytes()),
                    file.len() as u64,
                    None,
                    None,
                    "op-mine",
                    at,
                )
                .expect("seed index");
        }
    }

    fn has_row(fixture: &Fixture, file: &str) -> bool {
        fixture
            .state_db
            .sync_index(&fixture.local_root.join(file))
            .expect("index")
            .is_some()
    }

    /// Plans the deletion of the local folder `album`, which is gone
    /// from this device, to its end.
    fn delete_the_album(fixture: &mut Fixture) -> StagedExecutorReport {
        let album = fixture.local_root.join("album");
        let intent = fixture.enqueue_and_lease(&album, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_to_quiescence(8)
    }

    #[test]
    fn the_deletion_of_a_folder_that_left_both_sides_forgets_the_rows_under_it() {
        let mut fixture = Fixture::new();
        seed_rows(
            &mut fixture,
            &["album/a.txt", "album/sub/b.txt", "album.txt", "other/c.txt"],
            timestamp_ms(0),
        );
        // A file that came in after the cloud was asked: its row is
        // newer than the answer.
        seed_rows(&mut fixture, &["album/late.txt"], fixture_now());

        let report = delete_the_album(&mut fixture);

        assert_eq!((report.completed, report.failed), (1, 0));
        assert!(
            !has_row(&fixture, "album/a.txt") && !has_row(&fixture, "album/sub/b.txt"),
            "a file that comes back under the folder must not read as deleted in the cloud"
        );
        assert!(has_row(&fixture, "album/late.txt"));
        assert!(has_row(&fixture, "album.txt") && has_row(&fixture, "other/c.txt"));
    }

    #[test]
    fn the_removal_of_an_empty_cloud_folder_forgets_the_rows_under_it() {
        let mut fixture = Fixture::new();
        // The cloud lost the files of the folder before, and holds the
        // empty folder.
        std::fs::create_dir_all(fixture.cloud_root.join("album")).expect("cloud folder");
        seed_rows(&mut fixture, &["album/a.txt"], timestamp_ms(0));

        let report = delete_the_album(&mut fixture);

        assert_eq!((report.completed, report.failed), (1, 0));
        assert!(!fixture.cloud_root.join("album").exists());
        assert!(!has_row(&fixture, "album/a.txt"));
    }

    /// A provider that leaves something out of sync at or under the
    /// cloud folder `0`, as the filesystem provider does for a disk
    /// that is mounted there.
    struct DiskInTheCloudFolder(&'static str);

    impl vapor_providers::Provider for DiskInTheCloudFolder {
        fn name(&self) -> &'static str {
            "disk-in-the-cloud-folder"
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            vapor_providers::ProviderCapabilities::FILESYSTEM
        }
        fn ensure_cloud_root(&self, _dir: &str) -> Result<(), vapor_providers::ProviderError> {
            Ok(())
        }
        fn take_cloud_root(
            &self,
            _dir: &str,
            _identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            Ok(None)
        }
        fn enumerate(
            &self,
            _directory: &RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            Ok(Vec::new())
        }
        fn stat(
            &self,
            _path: &RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            Ok(None)
        }
        fn content_hash(
            &self,
            path: &RemotePath,
        ) -> Result<String, vapor_providers::ProviderError> {
            Err(vapor_providers::ProviderError::not_found(format!(
                "no object at {path}"
            )))
        }
        fn begin_upload(
            &self,
            request: UploadRequest,
        ) -> Result<Box<dyn TransferSession>, vapor_providers::ProviderError> {
            Err(vapor_providers::ProviderError::permanent(format!(
                "no upload of {}",
                request.remote_path
            )))
        }
        fn begin_download(
            &self,
            request: DownloadRequest,
        ) -> Result<Box<dyn TransferSession>, vapor_providers::ProviderError> {
            Err(vapor_providers::ProviderError::not_found(format!(
                "no object at {}",
                request.remote_path
            )))
        }
        fn delete(
            &self,
            path: &RemotePath,
            _op_id: &str,
            _seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, vapor_providers::ProviderError> {
            Err(vapor_providers::ProviderError::not_found(format!(
                "no object at {path}"
            )))
        }
        fn poll_changes(
            &self,
            _cursor: Option<&str>,
            _max: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            Err(vapor_providers::ProviderError::permanent("no changes feed"))
        }
        fn leaves_out_under(&self, folder: &RemotePath) -> vapor_providers::LeftOutUnder {
            if folder.as_str() == self.0 {
                vapor_providers::LeftOutUnder::Something
            } else {
                vapor_providers::LeftOutUnder::Nothing
            }
        }
    }

    #[test]
    fn the_rows_under_a_cloud_folder_that_a_disk_keeps_stay() {
        // A disk is mounted in the cloud folder, over a synced file.
        // The provider leaves that place out of sync, so no listing
        // shows the file, and the cloud holds it. Its row is the
        // evidence for its deletion when the disk leaves.
        let mut fixture = Fixture::new();
        fixture.volumes = Some(
            crate::volumes::VolumeBoundary::new(&fixture.local_root)
                .with_provider(Arc::new(DiskInTheCloudFolder("album"))),
        );
        seed_rows(&mut fixture, &["album/disk/hidden.txt"], timestamp_ms(0));

        let report = delete_the_album(&mut fixture);

        assert_eq!((report.completed, report.failed), (1, 0));
        assert!(
            has_row(&fixture, "album/disk/hidden.txt"),
            "the cloud holds the file under the disk"
        );
    }

    #[test]
    fn the_rows_under_a_folder_that_may_have_moved_on_this_device_stay() {
        // The folder is on this device under another name, next to the
        // old one.
        let mut fixture = Fixture::new();
        let moved = fixture.local_root.join("pictures/a.txt");
        std::fs::create_dir_all(moved.parent().unwrap()).expect("folder");
        std::fs::write(&moved, b"photo").expect("file");
        let modified = std::fs::metadata(&moved)
            .and_then(|metadata| metadata.modified())
            .ok();
        fixture
            .state_db
            .set_sync_index(
                &fixture.local_root.join("album/a.txt"),
                &hash_hex_of_bytes(b"photo"),
                5,
                modified,
                None,
                "op-mine",
                timestamp_ms(0),
            )
            .expect("seed index");
        delete_the_album(&mut fixture);
        assert!(has_row(&fixture, "album/a.txt"), "the rows pair the names");

        // The folder is in another place, and the upload of one of its
        // files waits in the queue.
        let mut fixture = Fixture::new();
        let moved = fixture.local_root.join("archive/2026/album/a.txt");
        std::fs::create_dir_all(moved.parent().unwrap()).expect("folder");
        std::fs::write(&moved, b"album/a.txt").expect("file");
        seed_rows(&mut fixture, &["album/a.txt"], timestamp_ms(0));
        fixture
            .state_db
            .enqueue_intent(&moved, PendingIntentKind::Upload, fixture_now())
            .expect("the upload of the moved file");
        delete_the_album(&mut fixture);
        assert!(has_row(&fixture, "album/a.txt"), "the upload may pair them");

        // Changes of this device are on their way to the queue.
        let mut fixture = Fixture::new();
        fixture.local_changes_pending = true;
        seed_rows(&mut fixture, &["album/a.txt"], timestamp_ms(0));
        // The deletion waited out its first planning already.
        delete_the_album(&mut fixture);
        assert!(has_row(&fixture, "album/a.txt"));
    }

    #[test]
    fn pull_only_compares_a_folder_that_the_cloud_holds_again_and_does_not_remove_it() {
        let mut fixture = Fixture::new();
        fixture.sync_mode = vapor_shared::SyncMode::PullOnly;
        let album = fixture.local_root.join("album");
        std::fs::create_dir_all(&album).expect("local folder");
        std::fs::write(album.join("old.txt"), b"old").expect("local file");
        // The cloud removed the folder, and holds it again with a file
        // by the time the removal is planned.
        std::fs::create_dir_all(fixture.cloud_root.join("album")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("album/new.txt"), b"new").expect("cloud file");

        let intent = fixture.enqueue_and_lease(&album, PendingIntentKind::ApplyRemoteDelete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!((report.completed, report.failed), (1, 0));
        assert!(album.is_dir(), "the folder is in the cloud: it stays");
        let walk = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("the folder is compared");
        assert_eq!(walk.kind, PendingIntentKind::ReconcileSubtree);
        assert_eq!(walk.path, album);
    }

    #[test]
    fn pull_only_removes_a_folder_that_the_cloud_does_not_hold_as_a_folder() {
        for cloud_holds_a_file in [false, true] {
            let mut fixture = Fixture::new();
            fixture.sync_mode = vapor_shared::SyncMode::PullOnly;
            let album = fixture.local_root.join("album");
            std::fs::create_dir_all(&album).expect("local folder");
            std::fs::write(album.join("old.txt"), b"old").expect("local file");
            if cloud_holds_a_file {
                std::fs::write(fixture.cloud_root.join("album"), b"a file").expect("cloud file");
            }

            let intent = fixture.enqueue_and_lease(&album, PendingIntentKind::ApplyRemoteDelete);
            assert_eq!(
                fixture
                    .executor
                    .try_start(&mut fixture.app, intent, timestamp_ms(0)),
                StartDecision::Started
            );
            let report = fixture.run_to_quiescence(8);

            assert_eq!((report.completed, report.failed), (1, 0));
            assert!(!album.exists(), "a mirror removes the folder as a whole");
            assert!(
                fixture
                    .state_db
                    .lease_next_ready(fixture_now())
                    .expect("lease")
                    .is_none(),
                "no walk of the name: the cloud holds no folder there \
                 (a cloud file: {cloud_holds_a_file})"
            );
        }
    }

    #[test]
    fn two_way_remote_dir_delete_preserves_unsynced_child() {
        let mut fixture = Fixture::new();
        let dir = fixture.local_root.join("project");
        std::fs::create_dir_all(&dir).expect("dir");
        let synced = dir.join("synced.txt");
        let unsynced = dir.join("unsynced.txt");
        std::fs::write(&synced, b"synced body").expect("synced");
        std::fs::write(&unsynced, b"brand new local file").expect("unsynced");
        // Only the synced child has an index entry matching its content.
        let mtime = std::fs::symlink_metadata(&synced)
            .and_then(|m| m.modified())
            .ok();
        fixture
            .state_db
            .set_sync_index(
                &synced,
                &hash_hex_of_bytes(b"synced body"),
                11,
                mtime,
                None,
                "op-synced",
                timestamp_ms(0),
            )
            .expect("seed index");

        let intent = fixture.enqueue_and_lease(&dir, PendingIntentKind::ApplyRemoteDelete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(report.completed, 1);
        // The synced-and-unchanged child was removed; the unsynced child
        // (and thus the directory) survived.
        assert!(!synced.exists());
        assert!(unsynced.exists());
        assert!(dir.exists());
        // The preserved child has an Upload re-enqueued to restore it.
        let restore = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("upload intent enqueued");
        assert_eq!(restore.kind, PendingIntentKind::Upload);
        assert_eq!(restore.path, unsynced);
    }

    #[test]
    fn local_directory_delete_expands_into_per_entry_deletes_deepest_first() {
        // A deleted local directory still holds files remotely. The
        // provider never deletes recursively; the planner expands the
        // delete into one guarded Delete per remote entry (files and
        // inner directories before outer ones) and re-enqueues the
        // directory itself last.
        let mut fixture = Fixture::new();
        let dir = fixture.local_root.join("folder");
        let remote_dir = fixture.cloud_root.join("folder");
        std::fs::create_dir_all(remote_dir.join("sub")).expect("remote dirs");
        std::fs::write(remote_dir.join("a.txt"), b"a").expect("a");
        std::fs::write(remote_dir.join("sub/b.txt"), b"b").expect("b");
        // The local directory is gone (the user renamed or removed it).
        assert!(!dir.exists());

        let intent = fixture.enqueue_and_lease(&dir, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);
        assert_eq!(
            report.completed, 1,
            "the directory delete completes as an expansion"
        );

        let mut queued = Vec::new();
        while let Some(next) = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
        {
            queued.push((next.path.clone(), next.kind));
        }
        let expected: Vec<(PathBuf, PendingIntentKind)> = vec![
            (dir.join("sub/b.txt"), PendingIntentKind::Delete),
            (dir.join("a.txt"), PendingIntentKind::Delete),
            (dir.join("sub"), PendingIntentKind::Delete),
            (dir.clone(), PendingIntentKind::Delete),
        ];
        // Order within one depth is the listing order; assert the depth
        // discipline and the full set rather than the exact interleave.
        assert_eq!(queued.len(), expected.len(), "queued: {queued:?}");
        for entry in &expected {
            assert!(queued.contains(entry), "missing {entry:?} in {queued:?}");
        }
        let position = |path: &PathBuf| queued.iter().position(|(p, _)| p == path).expect("queued");
        assert!(position(&dir.join("sub/b.txt")) < position(&dir.join("sub")));
        assert!(position(&dir.join("sub")) < position(&dir));
        assert!(position(&dir.join("a.txt")) < position(&dir));
        // Nothing was removed remotely by the expansion itself.
        assert!(remote_dir.join("a.txt").exists());
        assert!(remote_dir.join("sub/b.txt").exists());
    }

    #[test]
    fn push_only_delete_of_a_cloud_only_directory_expands_and_removes_it() {
        // The local side is the source of truth. A folder that exists
        // only in the cloud (another device made it there) is a mirror
        // delete of a directory. The planner expands it the way
        // two-way does and removes the emptied folder last: a provider
        // may keep a folder that holds something.
        let mut fixture = Fixture::new();
        fixture.sync_mode = vapor_shared::SyncMode::PushOnly;
        let dir = fixture.local_root.join("folder");
        let remote_dir = fixture.cloud_root.join("folder");
        std::fs::create_dir_all(remote_dir.join("sub")).expect("remote dirs");
        std::fs::write(remote_dir.join("a.txt"), b"a").expect("a");
        std::fs::write(remote_dir.join("sub/b.txt"), b"b").expect("b");
        assert!(!dir.exists());

        let intent = fixture.enqueue_and_lease(&dir, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);
        assert_eq!(
            report.completed, 1,
            "the directory delete completes as an expansion"
        );
        assert!(
            remote_dir.join("a.txt").exists(),
            "the expansion itself removes nothing"
        );

        // Work the expansion in queue order until nothing is left.
        let mut worked = 0u64;
        while let Some(next) = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
        {
            worked += 1;
            assert!(worked <= 8, "the expansion must converge, not loop");
            fixture
                .executor
                .try_start(&mut fixture.app, next, timestamp_ms(worked));
            let report = fixture.run_to_quiescence(8);
            assert_eq!(report.failed, 0, "no delete may fail on the way down");
        }
        assert!(!remote_dir.exists(), "the cloud-only folder is gone");
        assert_eq!(fixture.state_db.queue_depth().expect("depth"), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_kept_cloud_folder_has_its_question_when_its_deletion_completes() {
        // The question is in the state database when the intent
        // completes, so a stop right after keeps the removal of the
        // user as a question.
        let mut fixture = Fixture::new();
        let dir = fixture.local_root.join("plans");
        let remote_dir = fixture.cloud_root.join("plans");
        std::fs::create_dir_all(&remote_dir).expect("cloud folder");
        let odd = remote_dir.join("odd\\name");
        std::fs::write(&odd, b"cloud only").expect("a file that does not sync");

        let intent = fixture.enqueue_and_lease(&dir, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);
        assert_eq!(report.completed, 1, "{report:?}");
        assert_eq!(report.kept_cloud_folders.len(), 1);
        assert_eq!(
            report.kept_cloud_folders[0].asking,
            crate::cloud_only_files::Asking::New
        );

        let open: Vec<_> = fixture
            .state_db
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .filter(|decision| decision.kind == crate::cloud_only_files::DECISION_KIND)
            .collect();
        assert_eq!(open.len(), 1, "{open:?}");
        assert_eq!(open[0].path.as_deref(), Some(dir.as_path()));
        assert_eq!(open[0].evidence["objects"][0]["name"], "odd\\name");
        assert_eq!(std::fs::read(&odd).expect("kept"), b"cloud only");
        assert!(dir.is_dir(), "the folder is back here");
    }

    #[test]
    fn a_kept_cloud_folder_is_not_made_where_a_file_has_a_name_on_its_way() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("root");
        let file = root.join("plans");
        std::fs::write(&file, b"a file now").expect("file");

        for path in [&file, &file.join("inner")] {
            assert_eq!(
                make_kept_folder_again(Some(&root), path),
                Ok(()),
                "{path:?}"
            );
        }
        assert_eq!(std::fs::read(&file).expect("untouched"), b"a file now");

        let gone = root.join("gone").join("inner");
        assert_eq!(make_kept_folder_again(Some(&root), &gone), Ok(()));
        assert!(
            gone.is_dir(),
            "a folder with nothing at its path comes back"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_kept_cloud_folder_is_not_made_where_a_link_has_a_name_on_its_way() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let outside = tempfile::TempDir::new().expect("temp dir");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("root");
        let link = root.join("linked");
        std::os::unix::fs::symlink(outside.path(), &link).expect("link");

        for path in [&link, &link.join("inner")] {
            assert_eq!(
                make_kept_folder_again(Some(&root), path),
                Ok(()),
                "{path:?}"
            );
        }
        assert!(link.is_symlink());
        assert!(
            std::fs::read_dir(outside.path())
                .expect("outside")
                .next()
                .is_none()
        );
    }

    #[test]
    fn conflict_copy_upload_never_moves_the_cloud_canonical() {
        // Keep-both renamed the local loser to a conflict copy and
        // queued a Download to restore the canonical. The copy holds
        // the bytes the index last synced under the canonical name,
        // and that name is gone locally: the exact shape of a rename.
        // It is not one. Moving the cloud canonical under the copy's
        // name would destroy the other side's version before the
        // restore could fetch it.
        let mut fixture = Fixture::new();
        let canonical = fixture.local_root.join("doc.txt");
        fixture
            .state_db
            .set_sync_index(
                &canonical,
                &hash_hex_of_bytes(b"ours"),
                4,
                None,
                None,
                "op-ours",
                timestamp_ms(0),
            )
            .expect("seed index");
        std::fs::write(fixture.cloud_root.join("doc.txt"), b"theirs").expect("cloud edit");
        let conflict =
            crate::conflict::conflict_copy_path(&canonical, "testdev", 1_700_000_000_000, |_| {
                false
            });
        std::fs::write(&conflict, b"ours").expect("conflict copy");
        assert!(!canonical.exists());

        let intent = fixture.enqueue_and_lease(&conflict, PendingIntentKind::Upload);
        fixture
            .state_db
            .enqueue_intent(&canonical, PendingIntentKind::Download, timestamp_ms(0))
            .expect("queue the restore");
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(16);
        assert_eq!(report.completed, 1);
        assert_eq!(report.failed, 0);

        assert_eq!(
            std::fs::read(fixture.cloud_root.join("doc.txt")).expect("cloud canonical"),
            b"theirs",
            "the other side's version must stay at the canonical name"
        );
        let remote_copy = fixture
            .cloud_root
            .join(conflict.file_name().expect("conflict name"));
        assert_eq!(
            std::fs::read(&remote_copy).expect("uploaded conflict copy"),
            b"ours",
            "the conflict copy is uploaded, not moved into place"
        );
    }

    #[test]
    fn directory_delete_removes_an_empty_remote_directory_and_keeps_a_preserved_child() {
        let mut fixture = Fixture::new();
        // Empty remote directory: deleted outright.
        let empty = fixture.local_root.join("empty");
        std::fs::create_dir_all(fixture.cloud_root.join("empty")).expect("remote empty dir");
        let intent = fixture.enqueue_and_lease(&empty, PendingIntentKind::Delete);
        fixture
            .executor
            .try_start(&mut fixture.app, intent, timestamp_ms(0));
        let report = fixture.run_to_quiescence(8);
        assert_eq!(report.completed, 1);
        assert!(
            !fixture.cloud_root.join("empty").exists(),
            "empty remote directory removed"
        );

        // A directory whose only child has no queued work left is kept:
        // the child is content the rules preserved.
        let kept = fixture.local_root.join("kept");
        std::fs::create_dir_all(fixture.cloud_root.join("kept")).expect("remote kept dir");
        std::fs::write(fixture.cloud_root.join("kept/child.txt"), b"preserved").expect("child");
        // First pass expands (child delete + directory re-enqueued).
        let intent = fixture.enqueue_and_lease(&kept, PendingIntentKind::Delete);
        fixture
            .executor
            .try_start(&mut fixture.app, intent, timestamp_ms(1));
        fixture.run_to_quiescence(8);
        // The child delete was refused and the child restored locally
        // (what a preservation download does): drop the child delete
        // from the queue and put the file back.
        let child = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("child delete");
        assert_eq!(child.path, kept.join("child.txt"));
        fixture
            .state_db
            .complete_leased(child.id)
            .expect("complete child");
        std::fs::create_dir_all(&kept).expect("local dir");
        std::fs::write(kept.join("child.txt"), b"preserved").expect("restored child");
        // Second pass: the directory delete finds a child that exists
        // locally, has nothing to expand, and keeps the directory.
        let again = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("directory delete re-enqueued");
        assert_eq!(again.path, kept);
        fixture
            .executor
            .try_start(&mut fixture.app, again, timestamp_ms(2));
        let report = fixture.run_to_quiescence(8);
        assert_eq!(report.completed, 1);
        assert!(fixture.cloud_root.join("kept/child.txt").exists());
        assert_eq!(fixture.state_db.queue_depth().expect("depth"), 0);
    }

    #[test]
    fn download_apply_keeps_both_when_local_diverged() {
        let mut fixture = Fixture::new();
        std::fs::write(fixture.cloud_root.join("doc.txt"), b"remote version").expect("remote");
        let local = fixture.local_root.join("doc.txt");
        // A locally-edited file that never matched the incoming payload and
        // has no index (unknown provenance -> keep both).
        std::fs::write(&local, b"local edit").expect("local");

        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(16);

        assert_eq!(report.completed, 1);
        // Canonical payload applied.
        assert_eq!(std::fs::read(&local).expect("applied"), b"remote version");
        // The diverged local edit was kept as a conflict copy, not lost.
        // Skip internal side-files: on a filesystem without xattr support
        // (Windows), the applied payload's op-id tag lands as a
        // `doc.txt.vapor-meta.json` side-file, which also starts with
        // "doc": the conflict copy is the non-internal `doc~conflict-…`.
        let conflict = std::fs::read_dir(&fixture.local_root)
            .expect("read local root")
            .filter_map(|e| e.ok())
            .find(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with("doc")
                    && name != "doc.txt"
                    && !vapor_providers::filesystem::is_internal_file_name(&name)
            });
        let conflict = conflict.expect("a conflict copy was created");
        assert_eq!(
            std::fs::read(conflict.path()).expect("conflict body"),
            b"local edit"
        );
    }

    /// A file synced from an object that no Vapor wrote (no op-id), the
    /// local copy then edited and not uploaded yet.
    fn fixture_with_a_waiting_local_edit(remote_body: &[u8]) -> (Fixture, PathBuf, PathBuf) {
        let mut fixture = Fixture::new();
        let remote = fixture.cloud_root.join("doc.txt");
        let local = fixture.local_root.join("doc.txt");
        std::fs::write(&remote, remote_body).expect("remote");
        std::fs::write(&local, remote_body).expect("local");
        let remote_modified_at = std::fs::metadata(&remote)
            .and_then(|metadata| metadata.modified())
            .expect("remote mtime");
        fixture
            .state_db
            .set_sync_index(
                &local,
                &hash_hex_of_bytes(remote_body),
                remote_body.len() as u64,
                std::fs::metadata(&local)
                    .and_then(|metadata| metadata.modified())
                    .ok(),
                Some(remote_modified_at),
                "",
                timestamp_ms(0),
            )
            .expect("seed index");
        std::fs::write(&local, b"the local edit that waits for its upload").expect("edit");
        (fixture, local, remote)
    }

    fn touch(path: &Path, modified_at: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(modified_at))
            .expect("touch");
    }

    #[test]
    fn a_touch_in_the_cloud_never_turns_a_waiting_local_edit_into_a_conflict() {
        let (mut fixture, local, remote) = fixture_with_a_waiting_local_edit(b"synced bytes");
        // The object is touched: a new time, the same bytes.
        let touched_at = SystemTime::now() + Duration::from_secs(120);
        touch(&remote, touched_at);

        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(16);

        assert_eq!(report.completed, 1);
        assert_eq!(
            std::fs::read(&local).expect("local"),
            b"the local edit that waits for its upload",
            "the edit keeps the name"
        );
        assert!(
            fixture.conflict_copies_of("doc").is_empty(),
            "no conflict copy: only one side changed"
        );
        // The edit goes up, and the index knows the object's new time.
        assert_eq!(
            fixture.state_db.queued_kinds_at(&local).expect("queued"),
            vec![PendingIntentKind::Upload]
        );
        let index = fixture
            .state_db
            .sync_index(&local)
            .expect("index")
            .expect("row");
        assert!(index.matches_remote(b"synced bytes".len() as u64, touched_at));
        assert_eq!(index.content_hash, hash_hex_of_bytes(b"synced bytes"));
    }

    #[test]
    fn a_touch_in_the_cloud_does_not_rewrite_an_untouched_local_file() {
        let mut fixture = Fixture::new();
        let remote = fixture.cloud_root.join("doc.txt");
        let local = fixture.local_root.join("doc.txt");
        std::fs::write(&remote, b"synced bytes").expect("remote");
        std::fs::write(&local, b"synced bytes").expect("local");
        let local_modified_before = std::fs::metadata(&local)
            .and_then(|metadata| metadata.modified())
            .expect("mtime");
        fixture
            .state_db
            .set_sync_index(
                &local,
                &hash_hex_of_bytes(b"synced bytes"),
                b"synced bytes".len() as u64,
                Some(local_modified_before),
                std::fs::metadata(&remote)
                    .and_then(|metadata| metadata.modified())
                    .ok(),
                "op-mine",
                timestamp_ms(0),
            )
            .expect("seed index");
        touch(&remote, SystemTime::now() + Duration::from_secs(120));

        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Download);
        fixture
            .executor
            .try_start(&mut fixture.app, intent, timestamp_ms(0));
        let report = fixture.run_to_quiescence(16);

        assert_eq!(report.completed, 1);
        assert_eq!(
            std::fs::metadata(&local)
                .and_then(|metadata| metadata.modified())
                .expect("mtime"),
            local_modified_before,
            "the local file was not written again"
        );
        assert!(
            fixture
                .state_db
                .queued_kinds_at(&local)
                .expect("queued")
                .is_empty(),
            "nothing changed on either side: nothing to upload"
        );
    }

    #[test]
    fn a_same_size_edit_in_the_cloud_still_downloads_and_keeps_both() {
        let (mut fixture, local, remote) = fixture_with_a_waiting_local_edit(b"synced bytes");
        // Another writer changed the object and kept its size.
        std::fs::write(&remote, b"SYNCED BYTES").expect("remote edit");

        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Download);
        fixture
            .executor
            .try_start(&mut fixture.app, intent, timestamp_ms(0));
        let report = fixture.run_to_quiescence(16);

        assert_eq!(report.completed, 1);
        assert_eq!(std::fs::read(&local).expect("local"), b"SYNCED BYTES");
        let copies = fixture.conflict_copies_of("doc");
        assert_eq!(copies.len(), 1, "both sides changed: keep both");
        assert_eq!(
            std::fs::read(&copies[0]).expect("copy"),
            b"the local edit that waits for its upload"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_file_from_the_cloud_gets_no_side_file_next_to_it() {
        use std::os::unix::fs::PermissionsExt;
        let mut fixture = Fixture::new();
        // Where the volume takes no extended attribute, the side file
        // is the tag, for every file.
        let probe = fixture.local_root.join("probe");
        std::fs::write(&probe, b"x").expect("probe");
        let has_xattrs = matches!(
            fixture.tags.write_op_id(&probe, "op-probe"),
            Ok(vapor_providers::tags::OpIdTagLocation::Xattr)
        );
        std::fs::remove_file(&probe).expect("probe");
        if !has_xattrs {
            return;
        }
        // Git writes its objects read-only.
        let remote = fixture.cloud_root.join("object");
        std::fs::write(&remote, b"packed").expect("remote");
        std::fs::set_permissions(&remote, std::fs::Permissions::from_mode(0o444)).expect("mode");
        let local = fixture.local_root.join("object");

        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Download);
        fixture
            .executor
            .try_start(&mut fixture.app, intent, timestamp_ms(0));
        let report = fixture.run_to_quiescence(16);

        assert_eq!(report.completed, 1);
        assert_eq!(std::fs::read(&local).expect("local"), b"packed");
        assert_eq!(
            std::fs::metadata(&local)
                .expect("stat")
                .permissions()
                .mode()
                & 0o777,
            0o444,
            "the file keeps the mode it came with"
        );
        assert!(
            !OpIdTagStore::side_file_path(&local).exists(),
            "no side file next to a read-only file"
        );
        assert!(
            fixture.tags.read_op_id(&local).is_some(),
            "the file is tagged"
        );
    }

    #[test]
    fn conflict_copy_lookup_excludes_op_id_side_files() {
        // The keep-both path on a filesystem with no xattr. Without xattr
        // support the applied payload's op-id tag lands as a
        // `doc.txt.vapor-meta.json` side-file next to the canonical file,
        // which also starts with "doc" and is not "doc.txt". A conflict-copy
        // search must exclude internal side-files (order-independently) and
        // resolve to the real `doc~conflict-…` copy, else it can read the
        // side-file's JSON instead of the preserved local bytes.
        let dir = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        std::fs::write(root.join("doc.txt"), b"remote version").expect("canonical");
        std::fs::write(root.join("doc.txt.vapor-meta.json"), br#"{"opId":"x"}"#)
            .expect("side-file");
        std::fs::write(
            root.join("doc~conflict-devA-1750000000000.txt"),
            b"local edit",
        )
        .expect("conflict copy");

        let matches: Vec<_> = std::fs::read_dir(root)
            .expect("read root")
            .filter_map(|e| e.ok())
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with("doc")
                    && name != "doc.txt"
                    && !vapor_providers::filesystem::is_internal_file_name(&name)
            })
            .collect();

        assert_eq!(
            matches.len(),
            1,
            "exactly the conflict copy must match; the side-file must be excluded: {:?}",
            matches.iter().map(|e| e.file_name()).collect::<Vec<_>>()
        );
        assert_eq!(
            std::fs::read(matches[0].path()).expect("conflict body"),
            b"local edit"
        );
    }

    #[cfg(unix)]
    #[test]
    fn remote_download_through_symlinked_parent_is_refused() {
        use std::os::unix::fs::symlink;
        let mut fixture = Fixture::new();
        // A directory outside the sync root, reachable via a symlink inside
        // it: an attacker-controlled cloud path `link/x` must not write
        // there.
        let outside = fixture._temp.path().join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        symlink(&outside, fixture.local_root.join("link")).expect("symlink");

        let target = fixture.local_root.join("link/payload.txt");
        std::fs::write(fixture.cloud_root.join("link/payload.txt"), b"x").ok();
        let intent = fixture.enqueue_and_lease(&target, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(report.failed, 1);
        // Nothing was written outside the sync root.
        assert!(!outside.join("payload.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_download_through_a_link_that_leads_nowhere_is_refused_when_it_is_planned() {
        use std::os::unix::fs::symlink;
        let mut fixture = Fixture::new();
        symlink(
            fixture._temp.path().join("not-there"),
            fixture.local_root.join("link"),
        )
        .expect("symlink");
        std::fs::create_dir_all(fixture.cloud_root.join("link")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("link/payload.txt"), b"x").expect("cloud file");

        let target = fixture.local_root.join("link/payload.txt");
        let intent = fixture.enqueue_and_lease(&target, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        // One refusal with its reason: no transfer starts, and nothing
        // is tried again.
        assert_eq!((report.failed, report.retried), (1, 0));
        let reasons = fixture.state_db.failed_summaries();
        assert!(
            reasons
                .iter()
                .any(|reason| reason.contains("a link on the way leads out of the sync root")),
            "{reasons:?}"
        );
        assert!(!fixture._temp.path().join("not-there").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_download_lands_nothing_through_a_link_that_was_made_while_it_ran() {
        // The folder of the file is a folder when the download is
        // planned. While the transfer runs, the user moves the folder
        // out of the root and leaves a link to it.
        let local_root: Arc<std::sync::Mutex<Option<PathBuf>>> = Arc::default();
        let seen = local_root.clone();
        let mut fixture = Fixture::with_provider(move |cloud_root| {
            Box::new(MeddlingProvider {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                at: MeddleAt::DownloadBegun,
                meddle: Arc::new(move || {
                    let Some(root) = seen.lock().expect("root").clone() else {
                        return;
                    };
                    let moved = root.with_file_name("moved-out");
                    if moved.exists() {
                        return;
                    }
                    std::fs::rename(root.join("sub"), &moved).expect("the folder leaves the root");
                    std::os::unix::fs::symlink(&moved, root.join("sub"))
                        .expect("a link in its place");
                }),
                identity_refusal: Arc::default(),
            })
        });
        *local_root.lock().expect("root") = Some(fixture.local_root.clone());
        std::fs::create_dir_all(fixture.cloud_root.join("sub")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("sub/new.txt"), b"from the cloud")
            .expect("cloud file");
        std::fs::create_dir_all(fixture.local_root.join("sub")).expect("local folder");
        let target = fixture.local_root.join("sub/new.txt");
        let intent = fixture.enqueue_and_lease(&target, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );

        let report = fixture.run_to_quiescence(12);

        let moved = fixture.local_root.with_file_name("moved-out");
        assert!(moved.is_dir(), "the link was made while the download ran");
        assert!(
            !moved.join("new.txt").exists(),
            "the download landed outside the sync root"
        );
        assert_eq!((report.completed, report.failed), (0, 1));
    }

    #[test]
    fn download_records_the_remote_objects_op_id_in_the_sync_index() {
        let mut fixture = Fixture::new();
        std::fs::create_dir_all(fixture.cloud_root.join("docs")).expect("dirs");
        let cloud_path = fixture.cloud_root.join("docs/new.txt");
        std::fs::write(&cloud_path, b"from the cloud").expect("seed remote");
        // The remote object was written by another device; tag it so.
        fixture
            .tags
            .write_op_id(&cloud_path, "remote-writer-op")
            .expect("tag remote object");

        let local_target = fixture.local_root.join("docs/new.txt");
        let intent = fixture.enqueue_and_lease(&local_target, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(16);
        assert_eq!(report.completed, 1);

        let index = fixture
            .state_db
            .sync_index(&local_target)
            .expect("read index")
            .expect("index present after download");
        assert_eq!(
            index.last_op_id, "remote-writer-op",
            "the sync index must record the remote writer's op-id, not this device's download id"
        );
    }

    #[test]
    fn download_intent_applies_remote_content_atomically_with_op_id_tag() {
        let mut fixture = Fixture::new();
        std::fs::create_dir_all(fixture.cloud_root.join("docs")).expect("dirs");
        std::fs::write(fixture.cloud_root.join("docs/new.txt"), b"from the cloud")
            .expect("seed remote");
        let local_target = fixture.local_root.join("docs/new.txt");

        let intent = fixture.enqueue_and_lease(&local_target, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(16);

        assert_eq!(report.completed, 1);
        assert_eq!(
            std::fs::read(&local_target).expect("applied payload"),
            b"from the cloud"
        );
        // Op-id tagged for watcher-echo correlation.
        assert!(fixture.tags.read_op_id(&local_target).is_some());
        // Local echo cache carries the write (hash matches content),
        // keyed by the spelling the durable queue handed the executor.
        let stored: PathBuf = local_target.components().collect();
        assert!(fixture.local_echoes.matches_write(
            &stored.to_string_lossy(),
            fixture.tags.read_op_id(&local_target).as_deref(),
            None,
            timestamp_ms(1),
        ));
        assert!(fixture.local_echoes.matches_write(
            &stored.to_string_lossy(),
            None,
            Some(&hash_hex_of_bytes(b"from the cloud")),
            timestamp_ms(1),
        ));
        // No staging temp file survives.
        let staging_leftovers: Vec<_> = std::fs::read_dir(fixture.local_root.join("docs"))
            .expect("read docs")
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(constants::provider::TEMP_FILE_PREFIX)
            })
            .collect();
        assert!(staging_leftovers.is_empty());
    }

    #[test]
    fn apply_remote_delete_removes_local_file_and_records_echo() {
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("gone.txt");
        std::fs::write(&local_file, b"stale").expect("seed local");
        // The file was previously synced: the index matches its current
        // content, so the preservation guard lets the deletion
        // proceed.
        let mtime = std::fs::symlink_metadata(&local_file)
            .and_then(|m| m.modified())
            .ok();
        fixture
            .state_db
            .set_sync_index(
                &local_file,
                &hash_hex_of_bytes(b"stale"),
                5,
                mtime,
                None,
                "op-past",
                timestamp_ms(0),
            )
            .expect("seed sync index");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::ApplyRemoteDelete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(report.completed, 1);
        assert!(!local_file.exists());
        assert!(
            fixture
                .local_echoes
                .matches_delete(&local_file.to_string_lossy(), timestamp_ms(1))
        );
    }

    /// The user kept the file `Top` of this device, and the look of the
    /// answer read `Top/a.txt` in the cloud, with `body` in it. Returns
    /// both paths here. The cloud file is there, and nothing is here.
    fn an_answer_whose_look_read(fixture: &mut Fixture, body: &[u8]) -> (PathBuf, PathBuf) {
        let name = fixture.local_root.join("Top");
        let file = name.join("a.txt");
        std::fs::create_dir(fixture.cloud_root.join("Top")).expect("the cloud folder");
        std::fs::write(fixture.cloud_root.join("Top/a.txt"), body).expect("the cloud file");
        crate::type_mismatch::an_answer_kept_the_side_here(
            &mut fixture.state_db,
            &name,
            &[crate::type_mismatch::Read {
                path: file.clone(),
                body,
                id: None,
            }],
            timestamp_ms(0),
        );
        (name, file)
    }

    #[test]
    fn a_download_keeps_a_file_that_holds_what_a_look_read() {
        // A file with the bytes that the look read is at the path now,
        // and another device saves the cloud file. The file here never
        // synced, so it is no earlier version of the new one: both
        // stay.
        let mut fixture = Fixture::new();
        let (name, file) = an_answer_whose_look_read(&mut fixture, b"bytes");
        std::fs::create_dir(&name).expect("the folder of the user");
        std::fs::write(&file, b"bytes").expect("the file of the user");
        std::fs::write(fixture.cloud_root.join("Top/a.txt"), b"saved elsewhere")
            .expect("the save of another device");

        let intent = fixture.enqueue_and_lease(&file, PendingIntentKind::Download);
        run_alone(&mut fixture, intent);

        assert_eq!(
            std::fs::read(&file).expect("the new file"),
            b"saved elsewhere"
        );
        let copies: Vec<_> = names_in(&name)
            .into_iter()
            .filter(|file| file.starts_with("a~conflict-"))
            .collect();
        assert_eq!(copies.len(), 1, "{:?}", names_in(&name));
        assert_eq!(
            std::fs::read(name.join(&copies[0])).expect("the copy"),
            b"bytes"
        );
    }

    #[test]
    fn a_deletion_goes_by_the_row_of_a_look_while_a_deletion_of_the_answer_covers_it() {
        // The user put a folder at the name with a file `a.txt` in it,
        // and removed that file again.
        struct Case {
            what: &'static str,
            /// Where a deletion that the answer queued waits.
            answers_deletion: Option<&'static str>,
            goes: bool,
        }
        for case in [
            Case {
                what: "the answer is done with the file",
                answers_deletion: None,
                goes: false,
            },
            Case {
                what: "another name has a deletion of an answer",
                answers_deletion: Some("Top/a.txt.bak"),
                goes: false,
            },
            Case {
                what: "a twin of the deletion of the file",
                answers_deletion: Some("Top/a.txt"),
                goes: true,
            },
            Case {
                what: "the removal of the folder is not expanded yet",
                answers_deletion: Some("Top"),
                goes: true,
            },
        ] {
            let what = case.what;
            let mut fixture = Fixture::new();
            let (name, file) = an_answer_whose_look_read(&mut fixture, b"bytes");
            std::fs::create_dir(&name).expect("the folder of the user");
            let intent = fixture.enqueue_and_lease(&file, PendingIntentKind::Delete);
            assert!(!intent.approved, "{what}");
            if let Some(at) = case.answers_deletion {
                let at = fixture.local_root.join(at);
                fixture
                    .state_db
                    .enqueue_intents_coalesced_with(
                        &[(at, PendingIntentKind::Delete, timestamp_ms(0))],
                        crate::safeguards::IntentSource::Fresh,
                        crate::state_db::Approval::Guards,
                    )
                    .expect("the deletion of the answer");
            }
            run_alone(&mut fixture, intent);

            assert_eq!(
                fixture.cloud_root.join("Top/a.txt").exists(),
                !case.goes,
                "{what}"
            );
            let queued = fixture.state_db.queued_kinds_at(&file).expect("queue");
            assert_eq!(
                queued.contains(&PendingIntentKind::Download),
                !case.goes,
                "{what}: {queued:?}"
            );
            if case.answers_deletion.is_none() {
                let download = fixture
                    .state_db
                    .lease_next_ready(fixture_now())
                    .expect("lease")
                    .expect("the download");
                run_alone(&mut fixture, download);
                assert_eq!(
                    std::fs::read(&file).expect("the cloud file came down"),
                    b"bytes",
                    "{what}"
                );
            }
        }
    }

    #[test]
    fn a_deletion_that_the_answer_covers_keeps_a_cloud_file_that_changed_after_the_look() {
        // No answer queued this deletion, and it goes by the row of the
        // look. Another device saved the cloud file since: the row
        // describes another version, so the file stays and comes down.
        let mut fixture = Fixture::new();
        let (name, file) = an_answer_whose_look_read(&mut fixture, b"bytes");
        std::fs::create_dir(&name).expect("the folder of the user");
        std::fs::write(fixture.cloud_root.join("Top/a.txt"), b"saved elsewhere")
            .expect("the save of another device");
        let intent = fixture.enqueue_and_lease(&file, PendingIntentKind::Delete);
        fixture
            .state_db
            .enqueue_intents_coalesced_with(
                &[(name, PendingIntentKind::Delete, timestamp_ms(0))],
                crate::safeguards::IntentSource::Fresh,
                crate::state_db::Approval::Guards,
            )
            .expect("the deletion of the answer");
        run_alone(&mut fixture, intent);

        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Top/a.txt")).expect("the cloud file stays"),
            b"saved elsewhere"
        );
        assert_eq!(
            fixture.state_db.queued_kinds_at(&file).expect("queue"),
            vec![PendingIntentKind::Download]
        );
    }

    #[test]
    fn the_deletion_that_an_answer_queued_goes_by_the_row_of_its_look() {
        let mut fixture = Fixture::new();
        let (_, file) = an_answer_whose_look_read(&mut fixture, b"bytes");
        fixture
            .state_db
            .enqueue_intents_coalesced_with(
                &[(file.clone(), PendingIntentKind::Delete, timestamp_ms(0))],
                crate::safeguards::IntentSource::Fresh,
                crate::state_db::Approval::Guards,
            )
            .expect("the deletion of the answer");
        let intent = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("the deletion");
        run_alone(&mut fixture, intent);

        assert!(!fixture.cloud_root.join("Top/a.txt").exists());
        assert!(fixture.state_db.sync_index(&file).expect("read").is_none());
    }

    #[test]
    fn a_move_that_takes_the_place_of_the_last_deletion_of_an_answer_ends_its_look() {
        // `Top/old.txt` synced, and the answer removes it with the
        // cloud folder. A new file here has its bytes: the cloud object
        // goes to the new name, and nothing is left to remove.
        let mut fixture = Fixture::new();
        let (name, file) = an_answer_whose_look_read(&mut fixture, b"bytes");
        std::fs::write(&name, b"kept here").expect("the file kept");
        let (old, new) = (name.join("old.txt"), fixture.local_root.join("new.txt"));
        std::fs::write(fixture.cloud_root.join("Top/old.txt"), b"synced").expect("cloud file");
        fixture
            .state_db
            .set_sync_index(
                &old,
                &hash_hex_of_bytes(b"synced"),
                6,
                Some(timestamp_ms(0)),
                None,
                "op-mine",
                timestamp_ms(0),
            )
            .expect("the row of the synced file");
        std::fs::write(&new, b"synced").expect("a new file");
        let upload = fixture.enqueue_and_lease(&new, PendingIntentKind::Upload);
        fixture
            .state_db
            .enqueue_intents_coalesced_with(
                &[(old.clone(), PendingIntentKind::Delete, timestamp_ms(0))],
                crate::safeguards::IntentSource::Fresh,
                crate::state_db::Approval::Guards,
            )
            .expect("the deletion of the answer");
        run_alone(&mut fixture, upload);

        assert!(!fixture.cloud_root.join("Top/old.txt").exists(), "it moved");
        assert!(fixture.cloud_root.join("new.txt").exists());
        assert!(
            fixture
                .state_db
                .queued_kinds_at(&old)
                .expect("queue")
                .is_empty()
        );
        assert!(
            fixture.state_db.sync_index(&file).expect("read").is_none(),
            "the row of the look went with the last deletion"
        );
    }

    #[test]
    fn a_new_file_takes_no_cloud_object_by_the_row_of_a_look() {
        // The cloud file that the look read has the bytes of a new file
        // of this device. It is no earlier name of that file: it stays
        // until the deletion that the answer queued removes it.
        let mut fixture = Fixture::new();
        an_answer_whose_look_read(&mut fixture, b"bytes");
        std::fs::write(fixture.local_root.join("Top"), b"kept here").expect("the file kept");
        let new = fixture.local_root.join("new.txt");
        std::fs::write(&new, b"bytes").expect("a new file");

        let intent = fixture.enqueue_and_lease(&new, PendingIntentKind::Upload);
        run_alone(&mut fixture, intent);

        for held in ["new.txt", "Top/a.txt"] {
            assert_eq!(
                std::fs::read(fixture.cloud_root.join(held)).expect(held),
                b"bytes"
            );
        }
    }

    #[test]
    fn a_cloud_deletion_takes_no_file_on_the_row_of_a_look() {
        // The user kept the file `Top` of this device, and the look of
        // that answer wrote the row of `Top/a.txt`. Then the user put a
        // folder at the name, with an `a.txt` of the same bytes, and
        // another device removes the cloud file, or the cloud folder.
        // The file here never synced: it stays.
        for whole_folder in [false, true] {
            let mut fixture = Fixture::new();
            let (name, file) = an_answer_whose_look_read(&mut fixture, b"bytes");
            let removed = if whole_folder { &name } else { &file };
            std::fs::create_dir(&name).expect("the folder of the user");
            std::fs::write(&file, b"bytes").expect("the file of the user");
            std::fs::remove_dir_all(fixture.cloud_root.join("Top")).expect("removed there");

            let intent = fixture.enqueue_and_lease(removed, PendingIntentKind::ApplyRemoteDelete);
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0));
            let report = fixture.run_to_quiescence(8);
            assert_eq!(report.failed, 0, "{}", removed.display());
            assert_eq!(
                std::fs::read(&file).expect("the file stays"),
                b"bytes",
                "{}",
                removed.display()
            );
        }
    }

    #[test]
    fn a_cloud_deletion_whose_discard_needs_a_copy_is_carried_out_by_a_worker() {
        let mut fixture = Fixture::new();
        let trash_root = fixture.local_root.with_file_name("trash");
        let mut trash = crate::trash::LocalTrash::new(
            "default",
            trash_root,
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        // The trash is on another volume than the file.
        trash.rename_crosses_devices = true;
        fixture.trash = Some(Arc::new(trash));
        let local = fixture.local_root.join("gone-in-the-cloud.txt");
        std::fs::write(&local, b"synced").expect("local");
        fixture
            .state_db
            .set_sync_index(
                &local,
                &hash_hex_of_bytes(b"synced"),
                6,
                std::fs::metadata(&local).and_then(|m| m.modified()).ok(),
                None,
                "op-past",
                timestamp_ms(0),
            )
            .expect("seed index");

        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::ApplyRemoteDelete);
        fixture
            .executor
            .try_start(&mut fixture.app, intent, timestamp_ms(0));
        let report = fixture.run_to_quiescence(8);

        assert_eq!((report.completed, report.failed, report.retried), (1, 0, 0));
        assert!(!local.exists(), "the file left its folder");
        let entries = fixture.trash.as_ref().expect("trash").list();
        assert_eq!(entries.len(), 1, "and is whole in the trash");
        assert!(
            fixture
                .state_db
                .sync_index(&local)
                .expect("index")
                .is_none(),
            "its index row goes with it"
        );
    }

    /// A mirror removes a folder that the cloud removed by a copy to the
    /// trash of another volume. A program saves a file that the copy
    /// already read: the saved file stays at its path, and the entry
    /// holds what the copy read. The work waits with no try spent, and
    /// the next plan moves the saved file to an entry of its own, so the
    /// trash holds both versions.
    #[test]
    fn a_mirror_removal_whose_file_is_saved_during_the_copy_keeps_both_versions() {
        let mut fixture = Fixture::new();
        fixture.sync_mode = vapor_shared::SyncMode::PullOnly;
        keep_vapor_files_out(&mut fixture);
        let trash_root = fixture.local_root.with_file_name("trash");
        let mut trash = crate::trash::LocalTrash::new(
            "default",
            trash_root,
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        trash.rename_crosses_devices = true;
        fixture.trash = Some(Arc::new(trash));
        let inbox = fixture.local_root.join("Inbox");
        std::fs::create_dir_all(&inbox).expect("local folder");
        for name in ["a.txt", "b.txt"] {
            std::fs::write(inbox.join(name), b"synced").expect("local file");
            seed_synced_index(&mut fixture, &inbox.join(name), b"synced");
        }
        let saved = std::rc::Rc::new(std::cell::RefCell::new(None));
        let _hook = {
            let (inbox, saved) = (inbox.clone(), saved.clone());
            let saving = fixture.local_root.with_file_name("saving");
            vapor_platform::fs_ops::copy_hook::set(move |destination| {
                let Some(copy) = destination.parent() else {
                    return;
                };
                // Before the second file: the copy read the first one.
                let read = ["a.txt", "b.txt"]
                    .into_iter()
                    .find(|name| copy.join(name).is_file());
                if let Some(name) = read
                    && saved.borrow().is_none()
                {
                    std::fs::write(&saving, b"saved during the copy").expect("save");
                    std::fs::rename(&saving, inbox.join(name)).expect("an atomic save");
                    *saved.borrow_mut() = Some(name);
                }
            })
        };

        let removal = fixture.enqueue_and_lease(&inbox, PendingIntentKind::ApplyRemoteDelete);
        start(&mut fixture, removal);
        let report = fixture.run_to_quiescence(16);

        let saved = saved.borrow().expect("a file was saved during the copy");
        assert_eq!((report.completed, report.failed, report.retried), (0, 0, 1));
        assert_eq!(
            names_in(&inbox),
            vec![saved.to_string()],
            "the save stays alone"
        );
        assert_eq!(
            std::fs::read(inbox.join(saved)).expect("the save"),
            b"saved during the copy"
        );
        let trash = fixture.trash.clone().expect("trash");
        assert_eq!(trash.list().len(), 1, "the entry holds what the copy read");
        let waiting = fixture.state_db.list_queue_intents(4).expect("queue");
        assert_eq!(waiting.len(), 1, "{waiting:?}");
        assert_eq!(waiting[0].attempt_count, 0, "no attempt is spent");

        // Past the wait for the file to stay the same.
        run_the_queue_at(&mut fixture, fixture_now() + Duration::from_secs(60));
        assert!(!inbox.exists(), "the mirror removes the rest");
        let mut versions: Vec<Vec<u8>> = trash
            .list()
            .iter()
            .filter_map(|entry| {
                std::fs::read(trash.root().join(&entry.id).join("Inbox").join(saved)).ok()
            })
            .collect();
        versions.sort();
        assert_eq!(
            versions,
            vec![b"saved during the copy".to_vec(), b"synced".to_vec()],
            "the trash holds both versions of the saved file"
        );
        assert_eq!(fixture.state_db.failed_depth().expect("failed"), 0);
    }

    /// A mirror removes a folder of more entries than one copy to the
    /// trash of another volume reads. Each pass moves a part, and the
    /// work goes on in the next pass with no attempt spent, until the
    /// folder is gone and the trash holds each file.
    #[test]
    fn a_mirror_removal_that_moves_in_parts_spends_no_attempt() {
        let mut fixture = Fixture::new();
        fixture.sync_mode = vapor_shared::SyncMode::PullOnly;
        keep_vapor_files_out(&mut fixture);
        let mut trash = crate::trash::LocalTrash::new(
            "default",
            fixture.local_root.with_file_name("trash"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        trash.rename_crosses_devices = true;
        // The folder and one file in each copy.
        trash.copy_room = Some(2);
        fixture.trash = Some(Arc::new(trash));
        let inbox = fixture.local_root.join("Inbox");
        std::fs::create_dir_all(&inbox).expect("local folder");
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(inbox.join(name), name).expect("local file");
            seed_synced_index(&mut fixture, &inbox.join(name), name.as_bytes());
        }

        let removal = fixture.enqueue_and_lease(&inbox, PendingIntentKind::ApplyRemoteDelete);
        start(&mut fixture, removal);
        let report = fixture.run_to_quiescence(16);

        assert_eq!((report.completed, report.failed, report.retried), (0, 0, 1));
        assert_eq!(names_in(&inbox).len(), 2, "one file moved");
        let waiting = fixture.state_db.list_queue_intents(4).expect("queue");
        assert_eq!(waiting.len(), 1, "{waiting:?}");
        assert_eq!(waiting[0].attempt_count, 0, "no attempt is spent");

        run_the_queue(&mut fixture);
        assert!(!inbox.exists(), "the mirror removes the rest");
        let trash = fixture.trash.clone().expect("trash");
        let mut moved: Vec<String> = trash
            .list()
            .iter()
            .flat_map(|entry| names_in(&trash.root().join(&entry.id).join("Inbox")))
            .collect();
        moved.sort();
        assert_eq!(moved, vec!["a.txt", "b.txt", "c.txt"]);
        assert_eq!(fixture.state_db.failed_depth().expect("failed"), 0);
    }

    /// Only a disk in the way makes the discard of a worker wait. Any
    /// other failure is a failure, whatever the folder holds when the
    /// answer is read.
    #[test]
    fn a_worker_discard_says_when_a_disk_is_in_the_way() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = vapor_shared::paths::canonicalize(temp.path())
            .expect("temp")
            .join("root");
        std::fs::create_dir_all(root.join("folder/sub")).expect("folders");
        std::fs::write(root.join("folder/sub/a.txt"), b"a").expect("file");
        std::fs::write(root.join("other.txt"), b"other").expect("file");
        let mounts = Arc::new(vapor_platform::InMemoryMountTable::new([PathBuf::from(
            "/",
        )]));
        let trash_at = |trash_root: PathBuf| {
            crate::trash::LocalTrash::new(
                "default",
                trash_root,
                crate::trash::TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            )
            .with_sync_root(Some(root.clone()))
            .with_mounts(mounts.clone())
        };
        let trash = trash_at(temp.path().join("trash"));
        let at = SystemTime::UNIX_EPOCH;

        mounts.mount(root.join("folder/sub"));
        assert_eq!(
            discard_on_worker(Some(&trash), &root.join("folder"), None, "test", at, None),
            Err(LocalWorkError::OnAnotherVolume)
        );
        assert!(root.join("folder/sub/a.txt").is_file());

        // A trash that cannot take the item, and a file that changed
        // since the planner judged it.
        let blocked = trash_at(root.join("other.txt").join("trash"));
        assert!(matches!(
            discard_on_worker(
                Some(&blocked),
                &root.join("other.txt"),
                None,
                "test",
                at,
                None
            ),
            Err(LocalWorkError::Failed(_))
        ));
        assert!(matches!(
            discard_on_worker(
                Some(&trash),
                &root.join("other.txt"),
                Some((99, None)),
                "test",
                at,
                None,
            ),
            Err(LocalWorkError::ChangedWhileCopied(_))
        ));
        assert!(root.join("other.txt").is_file());

        mounts.unmount(&root.join("folder/sub"));
        assert_eq!(
            discard_on_worker(Some(&trash), &root.join("folder"), None, "test", at, None),
            Ok(())
        );
        assert!(!root.join("folder").exists());
        assert_eq!(
            discard_on_worker(Some(&trash), &root.join("folder"), None, "test", at, None),
            Ok(()),
            "gone: nothing is left to discard"
        );
    }

    /// A file of a folder that goes away while the folder is copied to
    /// a trash on another volume says nothing about the folder, which is
    /// still there: the removal waits, and does not end.
    #[test]
    fn a_folder_that_loses_a_file_during_its_copy_is_not_taken_for_gone() {
        let temp = tempfile::TempDir::new().expect("temp");
        let folder = temp.path().join("root/folder");
        std::fs::create_dir_all(&folder).expect("folder");
        for name in ["a.txt", "b.txt"] {
            std::fs::write(folder.join(name), name).expect("file");
        }
        let mut trash = crate::trash::LocalTrash::new(
            "default",
            temp.path().join("trash"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        )
        .with_sync_root(Some(temp.path().join("root")));
        trash.rename_crosses_devices = true;
        let hook = {
            let folder = folder.clone();
            vapor_platform::fs_ops::copy_hook::set(move |destination| {
                if destination.ends_with("b.txt") {
                    std::fs::remove_file(folder.join("b.txt")).expect("a program removes it");
                }
            })
        };
        let at = SystemTime::UNIX_EPOCH;

        let waits = discard_on_worker(Some(&trash), &folder, None, "test", at, None);
        drop(hook);
        assert!(
            matches!(waits, Err(LocalWorkError::ChangedWhileCopied(_))),
            "{waits:?}"
        );
        assert!(folder.join("a.txt").is_file());
        assert_eq!(
            discard_on_worker(Some(&trash), &folder, None, "test", at, None),
            Ok(())
        );
        assert!(!folder.exists());
    }

    #[test]
    fn a_remote_delete_is_not_applied_when_the_cloud_root_is_gone() {
        // The cloud root vanishes; the feed reports every file under
        // it removed. The probe cannot answer "no object", it fails
        // with the root missing, and the local copy has to stay.
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("kept.txt");
        std::fs::write(&local_file, b"kept").expect("seed local");
        let mtime = std::fs::symlink_metadata(&local_file)
            .and_then(|m| m.modified())
            .ok();
        fixture
            .state_db
            .set_sync_index(
                &local_file,
                &hash_hex_of_bytes(b"kept"),
                4,
                mtime,
                None,
                "op-past",
                timestamp_ms(0),
            )
            .expect("seed sync index");
        std::fs::remove_dir_all(&fixture.cloud_root).expect("cloud root gone");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::ApplyRemoteDelete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(report.completed, 0, "{report:?}");
        assert!(
            local_file.exists(),
            "a missing root is never mirrored as deletions"
        );
        let last_error = fixture
            .state_db
            .list_queue_intents(8)
            .expect("queue")
            .into_iter()
            .find(|record| record.path == local_file)
            .and_then(|record| record.last_error)
            .unwrap_or_default();
        assert!(
            last_error.contains("cannot confirm the cloud deletion"),
            "{last_error}"
        );
    }

    #[test]
    fn upload_over_untagged_remote_matching_the_index_overwrites_without_conflict() {
        // The remote was last written externally (no op-id tag) and we
        // synced *from* it, so the index holds its exact hash. A local
        // edit must upload as a guarded overwrite: the op-id mismatch
        // alone is not divergence. The old behavior manufactured a
        // keep-both copy here on every such upload (and could revert a
        // freshly resolved conflict, the S15 e2e flake).
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("doc.txt");
        std::fs::write(&local_file, b"local edit v2").expect("seed local");
        std::fs::write(fixture.cloud_root.join("doc.txt"), b"external content")
            .expect("seed remote externally");
        let mtime = std::fs::symlink_metadata(&local_file)
            .and_then(|m| m.modified())
            .ok();
        fixture
            .state_db
            .set_sync_index(
                &local_file,
                &hash_hex_of_bytes(b"external content"),
                16,
                mtime,
                None,
                "op-of-the-download",
                timestamp_ms(0),
            )
            .expect("seed sync index");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(32);

        assert_eq!(report.completed, 1);
        assert!(
            report.conflict_paths.is_empty(),
            "no keep-both copy may be created"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("doc.txt")).expect("remote bytes"),
            b"local edit v2"
        );
        for root in [&fixture.local_root, &fixture.cloud_root] {
            let conflicts: Vec<_> = std::fs::read_dir(root)
                .expect("read root")
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().contains("~conflict-"))
                .collect();
            assert!(
                conflicts.is_empty(),
                "spurious conflict copies: {conflicts:?}"
            );
        }
    }

    #[test]
    fn upload_of_an_untouched_local_over_a_changed_remote_becomes_a_download() {
        // The reconcile walk found the pair diverged, but the local copy
        // still hashes to what the index recorded: the change is
        // remote-only (an offline cloud edit). Uploading would overwrite
        // it; a conflict copy would duplicate an unchanged file. The
        // planner turns the intent into a download.
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("doc.txt");
        std::fs::write(&local_file, b"last synced").expect("seed local");
        std::fs::write(fixture.cloud_root.join("doc.txt"), b"edited in the cloud")
            .expect("seed remote");
        fixture
            .state_db
            .set_sync_index(
                &local_file,
                &hash_hex_of_bytes(b"last synced"),
                11,
                None,
                None,
                "op-old",
                timestamp_ms(0),
            )
            .expect("seed sync index");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(32);
        assert_eq!(report.completed, 1);
        assert!(report.conflict_paths.is_empty());
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("doc.txt")).expect("remote bytes"),
            b"edited in the cloud",
            "the remote edit must survive"
        );
        let queued = fixture.state_db.list_queue_intents(4).expect("queue");
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].kind, PendingIntentKind::Download);
        assert_eq!(queued[0].path, local_file);
    }

    #[test]
    fn local_delete_is_refused_when_the_remote_was_edited_in_place_keeping_its_tag() {
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("doc.txt");
        let cloud_file = fixture.cloud_root.join("doc.txt");
        std::fs::write(&cloud_file, b"last synced").expect("seed remote");
        fixture
            .state_db
            .set_sync_index(
                &local_file,
                &hash_hex_of_bytes(b"last synced"),
                11,
                None,
                Some(timestamp_ms(1_000)),
                "op-ours",
                timestamp_ms(0),
            )
            .expect("seed sync index");
        std::fs::write(&cloud_file, b"cloud  edit").expect("edit remote in place");
        let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
            Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
        vapor_providers::tags::OpIdTagStore::new(caps)
            .write_op_id(&cloud_file, "op-ours")
            .expect("tag");

        // The local file is gone; its Delete must not take the tag's word.
        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(32);
        assert_eq!(report.completed, 1);
        assert_eq!(
            std::fs::read(&cloud_file).expect("remote bytes"),
            b"cloud  edit",
            "the edited remote survives the stale delete"
        );
        let queued = fixture.state_db.list_queue_intents(4).expect("queue");
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].kind, PendingIntentKind::Download);
    }

    /// A synced `doc.txt` whose cloud object holds `in_the_cloud` and
    /// carries the tag of the row, and whose row has no time of its
    /// object: a row written before the provider reported one.
    fn fixture_with_a_row_with_no_time(in_the_cloud: &[u8]) -> (Fixture, PathBuf, PathBuf) {
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("doc.txt");
        let cloud_file = fixture.cloud_root.join("doc.txt");
        std::fs::write(&cloud_file, in_the_cloud).expect("the object");
        fixture
            .tags
            .write_op_id(&cloud_file, "op-ours")
            .expect("the tag of the row");
        fixture
            .state_db
            .set_sync_index(
                &local_file,
                &hash_hex_of_bytes(b"last synced"),
                11,
                None,
                None,
                "op-ours",
                timestamp_ms(0),
            )
            .expect("seed sync index");
        (fixture, local_file, cloud_file)
    }

    #[test]
    fn a_deletion_compares_the_content_of_an_object_whose_row_has_no_time() {
        // A program that keeps the tag wrote the object in place, and
        // the user removed the file on this device. The row has no time
        // of its object, so the tag is all that says the object did not
        // change: the content decides, and the edit stays.
        let (mut fixture, local_file, cloud_file) = fixture_with_a_row_with_no_time(b"cloud  edit");
        run_intent(&mut fixture, &local_file, PendingIntentKind::Delete);
        assert_eq!(
            std::fs::read(&cloud_file).expect("remote bytes"),
            b"cloud  edit",
            "an edit that kept the tag is not deleted unseen"
        );
        let queued = fixture.state_db.list_queue_intents(4).expect("queue");
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].kind, PendingIntentKind::Download);

        // The object that the row describes is deleted, after the
        // comparison of its content.
        let (mut fixture, local_file, cloud_file) = fixture_with_a_row_with_no_time(b"last synced");
        run_intent(&mut fixture, &local_file, PendingIntentKind::Delete);
        assert!(
            !cloud_file.exists(),
            "the deletion of the synced content goes on"
        );
    }

    #[test]
    fn a_deletion_that_compared_an_object_gives_its_row_the_time_of_the_object() {
        // A row with no time of its object: the deletion reads the hash
        // of the object and records the time it saw, so a try that
        // comes after a failed one needs no second read.
        let (mut fixture, noted, local) =
            fixture_with_the_same_content_on_both_sides(Some("op-ours"));
        fixture
            .state_db
            .set_sync_index(
                &local,
                &hash_hex_of_bytes(b"our edit"),
                8,
                None,
                None,
                "op-ours",
                timestamp_ms(0),
            )
            .expect("seed index");
        std::fs::remove_file(&local).expect("the user removes the file");
        noted
            .deletions_fail
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        assert_eq!(fixture.run_to_quiescence(32).retried, 1);

        let row = fixture
            .state_db
            .sync_index(&local)
            .expect("read")
            .expect("a row");
        assert!(row.matches_remote(8, time_of_the_object(&fixture, "doc.txt")));
    }

    #[test]
    fn an_upload_over_an_object_whose_row_has_neither_hash_nor_time_keeps_both() {
        // The tag is the one thing that says the object is what this
        // device last synced, and the tag alone is no proof: the local
        // edit and the content of the cloud are both kept.
        let (mut fixture, local_file, cloud_file) = fixture_with_a_row_with_no_time(b"cloud  edit");
        fixture
            .state_db
            .set_sync_index(&local_file, "", 11, None, None, "op-ours", timestamp_ms(0))
            .expect("a row with no hash");
        std::fs::write(&local_file, b"a local edit").expect("local edit");

        run_intent(&mut fixture, &local_file, PendingIntentKind::Upload);

        assert_eq!(
            std::fs::read(&cloud_file).expect("remote bytes"),
            b"cloud  edit"
        );
        let copies = fixture.conflict_copies_of("doc");
        assert_eq!(copies.len(), 1);
        assert_eq!(std::fs::read(&copies[0]).expect("copy"), b"a local edit");
    }

    /// A name that is empty while its index row is on disk reads as a
    /// removal made on this device. So the file that lost the race keeps
    /// its name until the writes of the tick are saved, and the work
    /// queued for its two names waits for the rename.
    #[test]
    fn a_conflict_copy_waits_for_the_save_of_its_tick() {
        #[derive(Debug)]
        enum After {
            Saved,
            NotSaved,
            SavedWithAnotherRoot,
        }
        for after in [After::Saved, After::NotSaved, After::SavedWithAnotherRoot] {
            let (mut fixture, local_file, cloud_file) =
                fixture_with_a_row_with_no_time(b"cloud  edit");
            fixture.adopt_local_root();
            fixture
                .state_db
                .set_sync_index(&local_file, "", 11, None, None, "op-ours", timestamp_ms(0))
                .expect("a row with no hash");
            std::fs::write(&local_file, b"a local edit").expect("local edit");
            fixture.executor.hold_until_saved();

            run_intent(&mut fixture, &local_file, PendingIntentKind::Upload);

            assert_eq!(
                std::fs::read(&local_file).expect("the file keeps its name"),
                b"a local edit"
            );
            assert!(fixture.conflict_copies_of("doc").is_empty());
            assert!(
                fixture
                    .state_db
                    .sync_index(&local_file)
                    .expect("read")
                    .is_none(),
                "the row goes in the writes of the tick"
            );
            let queued = fixture
                .state_db
                .lease_ready_batch(
                    fixture_now() + Duration::from_secs(3_600),
                    10,
                    fixture_now(),
                )
                .expect("lease");
            let mut kinds: Vec<_> = queued.iter().map(|intent| intent.kind).collect();
            kinds.sort_by_key(|kind| format!("{kind:?}"));
            assert_eq!(
                kinds,
                vec![PendingIntentKind::Download, PendingIntentKind::Upload],
                "the cloud version comes down and the copy goes up"
            );
            for intent in queued {
                assert_eq!(
                    fixture
                        .executor
                        .try_start(&mut fixture.app, intent, timestamp_ms(0)),
                    StartDecision::PathBusy,
                    "work at both names waits for the rename"
                );
            }

            match after {
                After::Saved => {
                    fixture.executor.release_after_save(
                        &fixture.state_db,
                        Some(&fixture.local_root),
                        &mut fixture.local_echoes,
                        &fixture.tags,
                    );
                    assert!(!local_file.exists());
                    let copies = fixture.conflict_copies_of("doc");
                    assert_eq!(copies.len(), 1, "{copies:?}");
                    assert_eq!(std::fs::read(&copies[0]).expect("copy"), b"a local edit");
                }
                After::NotSaved => {
                    fixture.executor.discard_held();
                    assert_eq!(
                        std::fs::read(&local_file).expect("unsaved: nothing moves"),
                        b"a local edit"
                    );
                    assert!(fixture.conflict_copies_of("doc").is_empty());
                }
                After::SavedWithAnotherRoot => {
                    swap_the_local_root(&fixture.local_root, &["doc.txt"]);
                    fixture.executor.release_after_save(
                        &fixture.state_db,
                        Some(&fixture.local_root),
                        &mut fixture.local_echoes,
                        &fixture.tags,
                    );
                    assert_eq!(
                        std::fs::read(&local_file).expect("the file of the other folder stays"),
                        b"a local edit"
                    );
                    assert!(fixture.conflict_copies_of("doc").is_empty(), "{after:?}");
                    let parked = where_the_root_went(&fixture.local_root);
                    assert_eq!(
                        std::fs::read(parked.join("doc.txt")).expect("the file of the root stays"),
                        b"a local edit"
                    );
                }
            }
            assert_eq!(std::fs::read(&cloud_file).expect("cloud"), b"cloud  edit");
        }
    }

    #[test]
    fn upload_with_a_tag_preserving_in_place_remote_edit_is_not_a_blind_overwrite() {
        // The remote still carries our op-id tag (an in-place write on
        // a filesystem keeps xattrs) but its size-and-mtime moved from
        // what the index recorded. The tag alone would select a
        // guarded overwrite that fails its precondition and falls into
        // keep-both; with the local copy untouched, this is a download.
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("doc.txt");
        std::fs::write(&local_file, b"last synced").expect("seed local");
        let cloud_file = fixture.cloud_root.join("doc.txt");
        std::fs::write(&cloud_file, b"last synced").expect("seed remote");
        let stale_remote_mtime = Some(timestamp_ms(1_000));
        fixture
            .state_db
            .set_sync_index(
                &local_file,
                &hash_hex_of_bytes(b"last synced"),
                11,
                None,
                stale_remote_mtime,
                "op-ours",
                timestamp_ms(0),
            )
            .expect("seed sync index");
        // The remote is rewritten with the same length and keeps the
        // tag the index expects.
        std::fs::write(&cloud_file, b"cloud  edit").expect("edit remote in place");
        let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
            Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
        vapor_providers::tags::OpIdTagStore::new(caps)
            .write_op_id(&cloud_file, "op-ours")
            .expect("tag the remote like our own upload would");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(32);
        assert_eq!(report.completed, 1);
        assert!(report.conflict_paths.is_empty());
        assert_eq!(
            std::fs::read(&cloud_file).expect("remote bytes"),
            b"cloud  edit",
            "the remote edit must survive"
        );
        let queued = fixture.state_db.list_queue_intents(4).expect("queue");
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].kind, PendingIntentKind::Download);
    }

    #[test]
    fn a_row_with_no_hash_and_no_tag_vouches_for_an_untagged_file_of_its_size_and_time() {
        let at = timestamp_ms(5_000);
        let row = crate::state_db::SyncIndexEntry {
            path: PathBuf::from("/sync/Top/new.txt"),
            content_hash: String::new(),
            size_bytes: 7,
            local_modified_at: None,
            remote_modified_at: Some(at),
            last_op_id: String::new(),
            updated_at: at,
            remote_id: Some("id-1".to_string()),
        };
        let object = vapor_providers::RemoteEntry {
            path: RemotePath::new("Top/new.txt").expect("cloud path"),
            kind: vapor_providers::RemoteEntryKind::File,
            size_bytes: 7,
            modified_at: at,
            content_hash: None,
            op_id: None,
            id: Some("id-1".to_string()),
        };
        assert!(is_the_object_that_the_look_read(&row, &object));
        assert!(
            is_the_object_that_the_look_read(
                &row,
                &vapor_providers::RemoteEntry {
                    id: None,
                    ..object.clone()
                }
            ),
            "with no id on one side, the size and the time decide"
        );
        for (case, other) in [
            (
                "another size",
                vapor_providers::RemoteEntry {
                    size_bytes: 8,
                    ..object.clone()
                },
            ),
            (
                "another time",
                vapor_providers::RemoteEntry {
                    modified_at: timestamp_ms(6_000),
                    ..object.clone()
                },
            ),
            (
                "a tag",
                vapor_providers::RemoteEntry {
                    op_id: Some("op-elsewhere".to_string()),
                    ..object.clone()
                },
            ),
            (
                "another id",
                vapor_providers::RemoteEntry {
                    id: Some("id-2".to_string()),
                    ..object.clone()
                },
            ),
            (
                "a folder",
                vapor_providers::RemoteEntry {
                    kind: vapor_providers::RemoteEntryKind::Directory,
                    ..object.clone()
                },
            ),
        ] {
            assert!(!is_the_object_that_the_look_read(&row, &other), "{case}");
        }
        // A row with a hash or a tag compares as any other row.
        for other_row in [
            crate::state_db::SyncIndexEntry {
                content_hash: "abc".to_string(),
                ..row.clone()
            },
            crate::state_db::SyncIndexEntry {
                last_op_id: "op-1".to_string(),
                ..row.clone()
            },
        ] {
            assert!(!is_the_object_that_the_look_read(&other_row, &object));
        }
    }

    #[test]
    fn the_upload_guard_does_not_take_the_row_of_a_look_for_the_object_it_read() {
        // A row with no hash and no tag holds what a look read of an
        // untagged cloud file. An upload of another file at the path
        // does not write over the cloud file on that row: the content
        // decides, and both versions stay.
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("notes.txt");
        let cloud_file = fixture.cloud_root.join("notes.txt");
        std::fs::write(&cloud_file, b"the cloud's bytes").expect("cloud file");
        let object_time = std::fs::metadata(&cloud_file)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        fixture
            .state_db
            .set_sync_index_from_a_look(
                &local_file,
                17,
                object_time,
                None,
                None,
                None,
                timestamp_ms(0),
            )
            .expect("the row of the look");
        std::fs::write(&local_file, b"the bytes of here").expect("local file");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_to_quiescence(32);
        assert_eq!(
            std::fs::read(&cloud_file).expect("the cloud file"),
            b"the cloud's bytes",
            "the cloud file stays as it is"
        );
        let here: Vec<Vec<u8>> = std::fs::read_dir(&fixture.local_root)
            .expect("local folder")
            .filter_map(Result::ok)
            .filter_map(|entry| std::fs::read(entry.path()).ok())
            .collect();
        assert!(
            here.contains(&b"the bytes of here".to_vec()),
            "the file here is kept: {here:?}"
        );
    }

    #[test]
    fn a_new_file_with_the_content_of_a_row_of_a_look_takes_its_cloud_object_by_one_move() {
        // A look that read a hash (a cloud that lists hashes) wrote the
        // row of `Top/new.txt`, which the answer removes. A new file
        // with that content here pairs with the row: the cloud object
        // moves to the new name, and nothing is replaced or lost.
        let mut fixture = Fixture::new();
        std::fs::create_dir(fixture.cloud_root.join("Top")).expect("cloud folder");
        let cloud_file = fixture.cloud_root.join("Top/new.txt");
        std::fs::write(&cloud_file, b"added elsewhere").expect("cloud file");
        std::fs::write(fixture.local_root.join("Top"), b"a file here").expect("file here");
        let object_time = std::fs::metadata(&cloud_file)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        fixture
            .state_db
            .set_sync_index_from_a_look(
                &fixture.local_root.join("Top").join("new.txt"),
                15,
                object_time,
                Some(&hash_hex_of_bytes(b"added elsewhere")),
                None,
                None,
                timestamp_ms(0),
            )
            .expect("the row of the look");
        let moved = fixture.local_root.join("moved.txt");
        std::fs::write(&moved, b"added elsewhere").expect("the new file");

        let intent = fixture.enqueue_and_lease(&moved, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_to_quiescence(32);
        assert!(!cloud_file.exists(), "the object left its old name");
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("moved.txt")).expect("the new name"),
            b"added elsewhere"
        );
        assert_eq!(
            fixture
                .state_db
                .sync_index(&fixture.local_root.join("Top").join("new.txt"))
                .expect("read"),
            None,
            "the row of the look went with the object"
        );
        assert_eq!(
            std::fs::read(fixture.local_root.join("Top")).expect("the file here"),
            b"a file here"
        );
    }

    #[test]
    fn an_edit_uploads_when_the_index_recorded_no_hash_for_the_last_sync() {
        // What an upload leaves when its provider reported no hash: a
        // row with an empty one. The next edit of the file must still
        // go up. A guard that compares the object's hash with "" fails
        // on every try.
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("big.bin");
        let cloud_file = fixture.cloud_root.join("big.bin");
        std::fs::write(&cloud_file, b"first version").expect("seed remote");
        let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
            Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
        vapor_providers::tags::OpIdTagStore::new(caps)
            .write_op_id(&cloud_file, "op-ours")
            .expect("tag the remote like our own upload did");
        // The upload recorded the time of its object, as every upload
        // does: with no hash, the tag and the time are what say that the
        // object is the one it wrote.
        let object_time = std::fs::metadata(&cloud_file)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        fixture
            .state_db
            .set_sync_index(
                &local_file,
                "",
                13,
                None,
                Some(object_time),
                "op-ours",
                timestamp_ms(0),
            )
            .expect("seed a sync index row with no hash");
        std::fs::write(&local_file, b"the second version").expect("local edit");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(32);
        assert_eq!(report.completed, 1, "{report:?}");
        assert_eq!(
            std::fs::read(&cloud_file).expect("remote bytes"),
            b"the second version"
        );
        assert_eq!(
            std::fs::read(&local_file).expect("local bytes"),
            b"the second version",
            "a local edit is not a conflict: the file keeps its name"
        );
        let index = fixture
            .state_db
            .sync_index(&local_file)
            .expect("read")
            .expect("row");
        assert_eq!(index.content_hash, hash_hex_of_bytes(b"the second version"));
    }

    #[cfg(unix)]
    #[test]
    fn upload_of_a_fifo_completes_as_noop_instead_of_wedging() {
        // Special files are outside the sync contract and must be
        // refused at planning: hashing a FIFO blocks until a writer
        // appears, and before this guard the intent sat in the queue
        // forever as a permanently-WaitingForHash row.
        let mut fixture = Fixture::new();
        let fifo = fixture.local_root.join("pipe.fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(status.success(), "mkfifo must succeed");

        let intent = fixture.enqueue_and_lease(&fifo, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(report.completed, 1, "the intent must complete, not wedge");
        assert_eq!(report.failed, 0);
        assert!(
            !fixture.cloud_root.join("pipe.fifo").exists(),
            "no remote object may be created for a special file"
        );
    }

    #[test]
    fn upload_of_vanished_local_file_completes_as_noop() {
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("ephemeral.txt");
        // Never created on disk: mimics a file deleted between event and
        // lease.

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        assert_eq!(report.completed, 1);
        assert_eq!(report.failed, 0);
        assert!(!fixture.cloud_root.join("ephemeral.txt").exists());
    }

    /// Wraps the filesystem provider and removes the upload source the
    /// moment the transfer opens it: the exact window between planning
    /// and the transfer that a save-then-rename hits.
    struct VanishingSourceProvider {
        inner: FilesystemProvider,
    }

    impl vapor_providers::Provider for VanishingSourceProvider {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), vapor_providers::ProviderError> {
            self.inner.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.take_cloud_root(dir, identity)
        }
        fn enumerate(
            &self,
            directory: &RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.inner.enumerate(directory)
        }
        fn stat(
            &self,
            path: &RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.inner.stat(path)
        }
        fn content_hash(
            &self,
            path: &RemotePath,
        ) -> Result<String, vapor_providers::ProviderError> {
            self.inner.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            let _ = std::fs::remove_file(&request.local_source);
            self.inner.begin_upload(request)
        }
        fn begin_download(
            &self,
            request: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.inner.begin_download(request)
        }
        fn delete(
            &self,
            path: &RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, vapor_providers::ProviderError> {
            self.inner.delete(path, op_id, seen)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            self.inner.poll_changes(cursor, max)
        }
    }

    #[test]
    fn upload_whose_source_vanishes_after_planning_completes_as_noop() {
        // A save followed by a rename: the file exists through planning
        // and hashing and is gone when the transfer opens it. That is a
        // race the watcher has already reported (the rename produced
        // its own intents), never a terminal failure.
        let mut fixture = Fixture::with_provider(|cloud_root| {
            Box::new(VanishingSourceProvider {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
            })
        });
        let local_file = fixture.local_root.join("moving.txt");
        std::fs::write(&local_file, b"about to be renamed").expect("seed");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);
        assert_eq!(
            report.failed, 0,
            "a vanished source must not fail the intent"
        );
        assert_eq!(report.completed, 1);
        assert_eq!(fixture.state_db.failed_depth().expect("failed"), 0);
        assert!(!fixture.cloud_root.join("moving.txt").exists());
    }

    #[test]
    fn download_failure_is_scheduled_for_retry_with_transient_classification() {
        let mut fixture = Fixture::new();
        // Remote object exists at plan time and disappears before the
        // session starts? NotFound completes as noop, so instead break
        // the transfer at its start: a folder standing at the name of
        // the staging file makes its create fail.
        std::fs::write(fixture.cloud_root.join("inner.txt"), b"payload").expect("remote");
        let local_target = fixture.local_root.join("inner.txt");

        let intent = fixture.enqueue_and_lease(&local_target, PendingIntentKind::Download);
        std::fs::create_dir(fixture.local_root.join(format!(
            "{}dl-{}-op{}",
            constants::provider::TEMP_FILE_PREFIX,
            sanitize_for_file_name(fixture.device_id),
            intent.id
        )))
        .expect("a folder at the staging name");
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);

        // A destination that cannot be created yields a transient
        // error → retry, not terminal failure.
        assert_eq!(report.failed, 0);
        assert_eq!(report.retried, 1);
        assert_eq!(fixture.state_db.queue_depth().expect("depth"), 1);
    }

    #[test]
    fn a_download_that_cannot_be_applied_leaves_no_staging_file_behind() {
        let mut fixture = Fixture::new();
        // A mirror: the cloud holds a file where this device holds a
        // folder with content, so the payload comes down and cannot
        // take the name. (In two-way the planner sees the clash before
        // any transfer and asks for the walk of the folder.)
        fixture.sync_mode = vapor_shared::SyncMode::PullOnly;
        std::fs::write(fixture.cloud_root.join("thing"), b"a file named thing").expect("remote");
        std::fs::create_dir_all(fixture.local_root.join("thing")).expect("local folder");
        std::fs::write(fixture.local_root.join("thing/inner.txt"), b"x").expect("inner");
        let target = fixture.local_root.join("thing");

        fixture
            .state_db
            .enqueue_intent(&target, PendingIntentKind::Download, timestamp_ms(0))
            .expect("enqueue");
        // Three attempts of the one intent.
        for attempt in 0..3u64 {
            let due = fixture_now() + Duration::from_secs(3_600 * (attempt + 1));
            let intent = fixture
                .state_db
                .lease_next_ready(due)
                .expect("lease")
                .expect("the intent is due again");
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0));
            let report = fixture.run_to_quiescence(8);
            assert_eq!((report.failed, report.retried), (0, 1));
        }

        let left: Vec<String> = std::fs::read_dir(&fixture.local_root)
            .expect("read local root")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(constants::provider::TEMP_FILE_PREFIX))
            .collect();
        assert!(left.is_empty(), "staging files left behind: {left:?}");
    }

    #[test]
    fn same_path_intents_are_serialized() {
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("contended.txt");
        std::fs::write(&local_file, b"payload").expect("seed");

        fixture.app.apply_throttle_inputs(ThrottleInputs::default());
        let first = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Upload);
        fixture
            .state_db
            .enqueue_intent(&local_file, PendingIntentKind::Delete, timestamp_ms(0))
            .expect("enqueue second");
        let second = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("second intent");

        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, first, timestamp_ms(0)),
            StartDecision::Started
        );
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, second, timestamp_ms(0)),
            StartDecision::PathBusy,
            "second intent on the same path must not start concurrently"
        );
    }

    #[test]
    fn another_spelling_of_a_path_in_work_waits_for_its_turn() {
        // One file on a volume that folds names. On a volume that does
        // not, two files that go one after the other.
        let mut fixture = Fixture::new();
        let folder = fixture.local_root.join("docs");
        std::fs::create_dir_all(&folder).expect("folder");
        std::fs::write(folder.join("big.bin"), b"payload").expect("seed");

        fixture.app.apply_throttle_inputs(ThrottleInputs::default());
        let first = fixture.enqueue_and_lease(&folder.join("big.bin"), PendingIntentKind::Upload);
        let other_file =
            fixture.enqueue_and_lease(&folder.join("Big.bin"), PendingIntentKind::Upload);
        let other_folder = fixture.enqueue_and_lease(
            &fixture.local_root.join("Docs/big.bin"),
            PendingIntentKind::Upload,
        );

        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, first, timestamp_ms(0)),
            StartDecision::Started
        );
        for other in [other_file, other_folder] {
            let path = other.path.clone();
            assert_eq!(
                fixture
                    .executor
                    .try_start(&mut fixture.app, other, timestamp_ms(0)),
                StartDecision::PathBusy,
                "{} must not start while another spelling of it is in work",
                path.display()
            );
        }

        // The first one ends, and the next spelling has its turn.
        let report = fixture.run_to_quiescence(8);
        assert_eq!(report.completed, 1);
        let next = fixture.enqueue_and_lease(
            &fixture.local_root.join("DOCS/big.bin"),
            PendingIntentKind::Upload,
        );
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, next, timestamp_ms(0)),
            StartDecision::Started
        );
    }

    #[test]
    fn staged_executor_respects_workgate_caps() {
        let mut fixture = Fixture::new();
        // User activity drives the throttle to `Throttled`: one planner
        // place, and next to it the lane of small work, which the
        // filesystem provider has.
        fixture.app.apply_throttle_inputs(ThrottleInputs {
            user_active: true,
            ..ThrottleInputs::default()
        });
        let gate = fixture.app.workgate_snapshot();
        assert_eq!(gate.caps.planner_workers, 1);
        let places = 1 + gate.small_transfers_per_slot;

        for index in 0..=places {
            let path = fixture.local_root.join(format!("file-{index}.txt"));
            std::fs::write(&path, b"x").expect("seed");
            fixture
                .state_db
                .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(0))
                .expect("enqueue intent");
        }
        let lease = |fixture: &mut Fixture| {
            fixture
                .state_db
                .lease_next_ready(fixture_now())
                .expect("lease")
                .expect("an intent")
        };
        for _ in 0..places {
            let intent = lease(&mut fixture);
            assert_eq!(
                fixture
                    .executor
                    .try_start(&mut fixture.app, intent, timestamp_ms(0)),
                StartDecision::Started
            );
        }
        let last = lease(&mut fixture);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, last, timestamp_ms(0)),
            StartDecision::AtCapacity,
            "throttled state must cap planner admission at its places"
        );
        assert_eq!(fixture.executor.snapshot().planner_running, places);
    }

    #[test]
    fn suspended_throttle_holds_in_flight_transfers_at_slice_checkpoints() {
        let mut fixture = Fixture::new();
        // Cap bandwidth at one transfer step per second: with the manual
        // clock frozen inside an advance, the shaper grants at most one
        // step before the session holds: pinning the transfer mid-flight
        // so the suspension below catches it between checkpoints.
        *fixture.bandwidth.shaper(TransferDirection::Upload) =
            vapor_providers::BandwidthShaper::with_rate(constants::provider::TRANSFER_STEP_BYTES);
        let local_file = fixture.local_root.join("held.bin");
        let payload = vec![7_u8; (constants::provider::TRANSFER_STEP_BYTES * 3) as usize];
        std::fs::write(&local_file, &payload).expect("seed large");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );

        // Drive into the transfer, then suspend.
        let _ = fixture.run_to_quiescence(4);
        assert!(
            fixture.executor.snapshot().active_total == 1,
            "large upload must still be in flight"
        );
        fixture.app.apply_throttle_inputs(ThrottleInputs {
            thermal_pressure: crate::throttle::ThermalPressure::Critical,
            ..ThrottleInputs::default()
        });
        assert_eq!(
            fixture.app.snapshot().throttle_state,
            vapor_shared::ThrottleState::Suspended
        );

        // Suspended: many ticks pass, nothing completes, nothing fails;
        // the transfer holds at its slice checkpoint with progress kept.
        let held = fixture.run_to_quiescence(6);
        assert_eq!(held.completed, 0);
        assert_eq!(held.failed, 0);
        assert_eq!(fixture.executor.snapshot().active_total, 1);

        // Relax the throttle: the held transfer resumes and completes.
        // (Suspended has a 1s min dwell; advance the clock past it.)
        fixture.clock.advance(Duration::from_secs(2));
        fixture.app.apply_throttle_inputs(ThrottleInputs::default());
        let resumed = fixture.run_to_quiescence(16);
        assert_eq!(resumed.completed, 1);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("held.bin"))
                .expect("uploaded")
                .len(),
            payload.len()
        );
    }

    #[test]
    fn hashing_stops_while_sync_is_suspended_and_resumes_after() {
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("large.bin");
        // Larger than one hash step, so the worker checks the throttle
        // at least once between two steps.
        let payload = vec![42_u8; (constants::engine::HASH_STAGE_STEP_BYTES + 1024) as usize];
        std::fs::write(&local_file, &payload).expect("seed large");

        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        // The device is about to overheat before the hash starts.
        fixture.app.apply_throttle_inputs(ThrottleInputs {
            thermal_pressure: crate::throttle::ThermalPressure::Critical,
            ..ThrottleInputs::default()
        });
        let held = fixture.run_to_quiescence(4);
        assert_eq!(held.completed, 0, "nothing is hashed or uploaded");
        assert_eq!(fixture.executor.snapshot().active_total, 1);
        assert!(!fixture.cloud_root.join("large.bin").exists());

        // The dwell of Suspended passes and the pressure is gone.
        fixture.clock.advance(Duration::from_secs(2));
        fixture.app.apply_throttle_inputs(ThrottleInputs::default());
        let report = fixture.run_to_quiescence(32);
        assert_eq!(report.completed, 1);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("large.bin"))
                .expect("uploaded")
                .len(),
            payload.len()
        );
    }

    #[test]
    fn worker_thread_pool_completes_uploads_off_the_tick_thread() {
        // Production mode: provider jobs run on worker threads and the
        // advance loop harvests their outcomes.
        let mut fixture = Fixture::new();
        fixture.executor.enable_worker_threads(None);
        let local_file = fixture.local_root.join("threaded.txt");
        std::fs::write(&local_file, b"threaded payload").expect("seed");

        let reads_before = crate::local_hash::content_reads_on_this_thread();
        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );

        let total = fixture.run_on_worker_threads();

        assert_eq!(total.completed, 1);
        assert_eq!(total.failed, 0);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("threaded.txt")).expect("uploaded"),
            b"threaded payload"
        );
        assert_eq!(
            crate::local_hash::content_reads_on_this_thread(),
            reads_before,
            "the tick thread hashed nothing"
        );
    }

    /// A synced local file whose cloud copy is gone, with the deletion
    /// leased and started.
    /// A synced local file, and the cloud object that another device
    /// renamed it to: the download of the new name can be a local move.
    /// Returns the local file and the download target.
    fn start_download_of_a_file_renamed_in_the_cloud(fixture: &mut Fixture) -> (PathBuf, PathBuf) {
        let body = b"the synced body of the file";
        let source = fixture.local_root.join("old-name.txt");
        std::fs::write(&source, body).expect("seed local");
        let cloud_object = fixture.cloud_root.join("new-name.txt");
        std::fs::write(&cloud_object, body).expect("seed cloud");
        let modified_at = |path: &Path| {
            std::fs::symlink_metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok()
        };
        fixture
            .state_db
            .set_sync_index(
                &source,
                &hash_hex_of_bytes(body),
                body.len() as u64,
                modified_at(&source),
                modified_at(&cloud_object),
                "op-past",
                timestamp_ms(0),
            )
            .expect("seed sync index");
        let target = fixture.local_root.join("new-name.txt");
        let intent = fixture.enqueue_and_lease(&target, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        (source, target)
    }

    /// Whether some file under `root` holds exactly `bytes`.
    fn some_file_holds(root: &Path, bytes: &[u8]) -> bool {
        std::fs::read_dir(root)
            .expect("read root")
            .flatten()
            .any(|entry| std::fs::read(entry.path()).is_ok_and(|found| found == bytes))
    }

    #[test]
    fn a_file_renamed_in_the_cloud_is_moved_locally() {
        let mut fixture = Fixture::new();
        let (source, target) = start_download_of_a_file_renamed_in_the_cloud(&mut fixture);

        let report = fixture.run_to_quiescence(12);

        assert_eq!((report.completed, report.failed), (1, 0));
        assert!(!source.exists(), "the file moved, it was not downloaded");
        assert!(target.is_file());
    }

    #[test]
    fn a_copy_made_in_the_cloud_that_keeps_the_time_is_downloaded_and_the_original_stays() {
        let mut fixture = Fixture::new();
        let body = b"the synced body of the file";
        let original = fixture.local_root.join("original.bin");
        std::fs::write(&original, body).expect("seed local");
        let cloud_original = fixture.cloud_root.join("original.bin");
        std::fs::write(&cloud_original, body).expect("seed cloud");
        let modified_at = |path: &Path| {
            std::fs::symlink_metadata(path)
                .and_then(|metadata| metadata.modified())
                .expect("mtime")
        };
        fixture
            .state_db
            .set_sync_index(
                &original,
                &hash_hex_of_bytes(body),
                body.len() as u64,
                Some(modified_at(&original)),
                Some(modified_at(&cloud_original)),
                "op-past",
                timestamp_ms(0),
            )
            .expect("seed sync index");
        // `cp -p original.bin copy.bin` in the cloud folder: the same
        // bytes, the same time, and the original still there.
        let cloud_copy = fixture.cloud_root.join("copy.bin");
        std::fs::write(&cloud_copy, body).expect("copy");
        touch(&cloud_copy, modified_at(&cloud_original));

        let copy = fixture.local_root.join("copy.bin");
        let intent = fixture.enqueue_and_lease(&copy, PendingIntentKind::Download);
        fixture
            .executor
            .try_start(&mut fixture.app, intent, timestamp_ms(0));
        let report = fixture.run_to_quiescence(16);

        assert_eq!((report.completed, report.failed), (1, 0));
        assert_eq!(std::fs::read(&original).expect("original"), body);
        assert_eq!(std::fs::read(&copy).expect("copy"), body);
        assert!(
            fixture
                .state_db
                .sync_index(&original)
                .expect("index")
                .is_some(),
            "the original keeps its index row"
        );
    }

    /// The call of a [`MeddlingProvider`] that runs its `meddle`.
    #[derive(Clone, Copy, PartialEq)]
    enum MeddleAt {
        /// While the hash of a cloud object is read: the window between
        /// the choice of a local file to move and the move itself.
        Hash,
        /// While the cloud is asked what a path holds, or which folder
        /// its root is.
        CloudAsked,
        /// When a download has its staging file, before the first byte.
        DownloadBegun,
        /// When a download moved its last byte, before the tick thread
        /// lands it. The session of the provider is gone by then, with
        /// its staging file closed: Windows renames no folder that
        /// holds an open file.
        DownloadEnded,
    }

    /// Wraps the filesystem provider and runs `meddle` in the call that
    /// `at` names.
    struct MeddlingProvider {
        inner: FilesystemProvider,
        at: MeddleAt,
        meddle: Arc<dyn Fn() + Send + Sync>,
        /// When set, the read of the cloud root's identity fails so.
        identity_refusal: Arc<std::sync::Mutex<Option<ProviderError>>>,
    }

    impl vapor_providers::Provider for MeddlingProvider {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), vapor_providers::ProviderError> {
            self.inner.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.take_cloud_root(dir, identity)
        }
        fn enumerate(
            &self,
            directory: &RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.inner.enumerate(directory)
        }
        fn stat(
            &self,
            path: &RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            let answer = self.inner.stat(path);
            if self.at == MeddleAt::CloudAsked {
                (self.meddle)();
            }
            answer
        }
        fn content_hash(
            &self,
            path: &RemotePath,
        ) -> Result<String, vapor_providers::ProviderError> {
            if self.at == MeddleAt::Hash {
                (self.meddle)();
            }
            self.inner.content_hash(path)
        }
        fn root_identity(
            &self,
            cloud_root: &str,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            let answer = match self.identity_refusal.lock().expect("refusal").clone() {
                Some(error) => Err(error),
                None => self.inner.root_identity(cloud_root),
            };
            if self.at == MeddleAt::CloudAsked {
                (self.meddle)();
            }
            answer
        }
        fn adopt_root(
            &self,
            cloud_root: &str,
            device_id: &str,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.adopt_root(cloud_root, device_id)
        }
        fn begin_upload(
            &self,
            request: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.inner.begin_upload(request)
        }
        fn begin_download(
            &self,
            request: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            let session = self.inner.begin_download(request)?;
            if self.at == MeddleAt::DownloadBegun {
                (self.meddle)();
            }
            if self.at == MeddleAt::DownloadEnded {
                return Ok(Box::new(MeddledAtItsEnd {
                    inner: Some(session),
                    meddle: self.meddle.clone(),
                }));
            }
            Ok(session)
        }
        fn delete(
            &self,
            path: &RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, vapor_providers::ProviderError> {
            self.inner.delete(path, op_id, seen)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            self.inner.poll_changes(cursor, max)
        }
    }

    /// A download that runs `meddle` when its last step ended and the
    /// session of the provider is dropped.
    struct MeddledAtItsEnd {
        inner: Option<Box<dyn vapor_providers::TransferSession>>,
        meddle: Arc<dyn Fn() + Send + Sync>,
    }

    impl vapor_providers::TransferSession for MeddledAtItsEnd {
        fn step(
            &mut self,
            max_bytes: u64,
        ) -> Result<vapor_providers::TransferStep, vapor_providers::ProviderError> {
            let step = self
                .inner
                .as_mut()
                .expect("a step after the last one")
                .step(max_bytes)?;
            if matches!(step, vapor_providers::TransferStep::Completed(_)) {
                self.inner = None;
                (self.meddle)();
            }
            Ok(step)
        }
        fn step_bytes(&self) -> u64 {
            self.inner
                .as_ref()
                .map_or(0, |session| session.step_bytes())
        }
        fn remaining_bytes(&self) -> Option<u64> {
            self.inner
                .as_ref()
                .and_then(|session| session.remaining_bytes())
        }
        fn abort(&mut self) {
            if let Some(session) = self.inner.as_mut() {
                session.abort();
            }
        }
    }

    /// Where the local root went when another folder took its path.
    fn where_the_root_went(root: &Path) -> PathBuf {
        root.with_file_name("local-that-went-away")
    }

    /// Puts another folder where the local root is, one time: the disk
    /// of the root leaves, and another disk comes at its path. The
    /// other folder holds a copy of each file of `copies`, with the
    /// bytes and the modification time that the file has in the root,
    /// as a disk does that holds an older copy of the folder. It has no
    /// marker of the root.
    fn swap_the_local_root(root: &Path, copies: &[&str]) {
        let parked = where_the_root_went(root);
        if parked.exists() {
            return;
        }
        std::fs::rename(root, &parked).expect("the root leaves");
        std::fs::create_dir(root).expect("another folder at its path");
        for name in copies {
            let original = parked.join(name);
            let copy = root.join(name);
            std::fs::create_dir_all(copy.parent().expect("parent")).expect("folders");
            std::fs::write(&copy, std::fs::read(&original).expect("read")).expect("copy");
            let modified = std::fs::metadata(&original)
                .and_then(|metadata| metadata.modified())
                .expect("time");
            std::fs::File::options()
                .write(true)
                .open(&copy)
                .and_then(|file| file.set_modified(modified))
                .expect("the time of the original");
        }
    }

    /// A fixture with an adopted local root that another folder
    /// replaces while the provider is in the call `at`. The other
    /// folder holds a copy of each file of `copies`.
    fn fixture_whose_local_root_is_swapped(
        at: MeddleAt,
        copies: &'static [&'static str],
    ) -> Fixture {
        let local_root: Arc<std::sync::Mutex<Option<PathBuf>>> = Arc::default();
        let seen = local_root.clone();
        let mut fixture = Fixture::with_provider(move |cloud_root| {
            Box::new(MeddlingProvider {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                at,
                meddle: Arc::new(move || {
                    if let Some(root) = seen.lock().expect("root").as_ref() {
                        swap_the_local_root(root, copies);
                    }
                }),
                identity_refusal: Arc::default(),
            })
        });
        // Both roots are adopted, as in a profile that syncs: a mirror
        // asks the cloud which folder its root is before it removes.
        fixture.adopt_local_root();
        fixture.adopt_cloud_root();
        *local_root.lock().expect("root") = Some(fixture.local_root.clone());
        fixture
    }

    /// The intent waits for the local root: it did not fail, it spent
    /// no attempt, and the runtime is told to check the root.
    fn assert_waits_for_the_local_root(
        fixture: &Fixture,
        report: &StagedExecutorReport,
        case: &str,
    ) {
        assert_eq!((report.completed, report.failed), (0, 0), "{case}");
        assert!(report.local_root_suspect, "{case}: the runtime is told");
        let queued = fixture.state_db.list_queue_intents(4).expect("queue");
        assert_eq!(queued.len(), 1, "{case}: {queued:?}");
        assert_eq!(
            queued[0].last_error.as_deref(),
            Some(crate::root_identity::LOCAL_ROOT_NOT_ADOPTED),
            "{case}"
        );
        assert_eq!(queued[0].attempt_count, 0, "{case}: no attempt is spent");
        assert_eq!(
            fixture.state_db.failed_depth().expect("failed"),
            0,
            "{case}"
        );
    }

    #[test]
    fn a_cloud_deletion_removes_nothing_in_a_local_root_that_was_swapped_while_the_cloud_was_asked()
    {
        // The planner saw the file in the adopted root. The answer of
        // the cloud comes back to a root that is another folder, with a
        // file at the same path that is what the index row holds. It is
        // no file of the profile.
        for mode in [
            vapor_shared::SyncMode::TwoWay,
            vapor_shared::SyncMode::PullOnly,
        ] {
            let mut fixture =
                fixture_whose_local_root_is_swapped(MeddleAt::CloudAsked, &["report.txt"]);
            fixture.sync_mode = mode;
            let local_file = start_cloud_deletion_of_a_synced_file(&mut fixture);

            let report = fixture.run_to_quiescence(8);

            let case = format!("{mode:?}");
            assert!(
                local_file.is_file(),
                "{case}: a file of another folder at the path of the root was removed"
            );
            assert!(
                where_the_root_went(&fixture.local_root)
                    .join("report.txt")
                    .is_file(),
                "{case}: the file of the adopted root is where it was"
            );
            assert_waits_for_the_local_root(&fixture, &report, &case);
        }
    }

    #[test]
    fn a_worker_discard_moves_nothing_in_a_local_root_that_was_swapped() {
        // The trash is on another volume than the file, so the discard
        // goes to a worker. The worker looked at the file. Then another
        // disk comes at the path of the root: right before the move to
        // the trash of the user (the first case), or right before the
        // move to the trash of Vapor (the second).
        for swap_at_the_look in [1, 2] {
            let mut fixture = Fixture::new();
            fixture.adopt_local_root();
            let root = fixture.local_root.clone();
            let mounts = Arc::new(vapor_platform::InMemoryMountTable::new([PathBuf::from(
                "/",
            )]));
            let mut trash = crate::trash::LocalTrash::new(
                "default",
                root.with_file_name("trash"),
                crate::trash::TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            )
            .with_sync_root(Some(root.clone()))
            .with_mounts(mounts.clone());
            trash.rename_crosses_devices = true;
            let looks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let (counted, swapped_root, mounted) = (looks.clone(), root.clone(), mounts.clone());
            trash.before_move = Some(Arc::new(move || {
                let look = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if look == swap_at_the_look {
                    swap_the_local_root(&swapped_root, &["gone-in-the-cloud.txt"]);
                    mounted.mount(swapped_root.clone());
                }
            }));
            fixture.trash = Some(Arc::new(trash));
            let local = root.join("gone-in-the-cloud.txt");
            std::fs::write(&local, b"synced").expect("local");
            fixture
                .state_db
                .set_sync_index(
                    &local,
                    &hash_hex_of_bytes(b"synced"),
                    6,
                    std::fs::metadata(&local).and_then(|m| m.modified()).ok(),
                    None,
                    "op-past",
                    timestamp_ms(0),
                )
                .expect("seed index");

            let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::ApplyRemoteDelete);
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0));
            let report = fixture.run_to_quiescence(8);

            let case = format!("swapped at look {swap_at_the_look}");
            assert!(
                local.is_file(),
                "{case}: the file of the other disk went to the trash"
            );
            assert!(
                where_the_root_went(&root)
                    .join("gone-in-the-cloud.txt")
                    .is_file(),
                "{case}: the file of the adopted root is where it was"
            );
            let trash = fixture.trash.as_ref().expect("trash");
            assert!(trash.list().is_empty(), "{case}: no entry describes a file");
            assert_eq!(
                looks.load(std::sync::atomic::Ordering::SeqCst),
                swap_at_the_look,
                "{case}: the discard went on after the swap"
            );
            assert_waits_for_the_local_root(&fixture, &report, &case);
        }
    }

    #[test]
    fn a_worker_reads_the_root_before_it_removes_with_no_trash() {
        let mut fixture = Fixture::new();
        fixture.adopt_local_root();
        let root = fixture.local_root.clone();
        let file = root.join("folder/a.txt");
        std::fs::create_dir_all(file.parent().expect("parent")).expect("folder");
        std::fs::write(&file, b"a").expect("file");
        let adopted = crate::root_identity::AdoptedLocalRoot::recorded(&fixture.state_db, &root)
            .expect("read")
            .expect("an identity to compare");
        let at = SystemTime::UNIX_EPOCH;

        swap_the_local_root(&root, &["folder/a.txt"]);
        assert_eq!(
            discard_on_worker(None, &root.join("folder"), None, "test", at, Some(&adopted)),
            Err(LocalWorkError::NotTheAdoptedRoot)
        );
        assert!(file.is_file(), "the folder of the other disk stays");
        // A path that the other folder does not hold is not "gone
        // already": the removal is still owed in the adopted root.
        assert_eq!(
            discard_on_worker(
                None,
                &root.join("missing"),
                None,
                "test",
                at,
                Some(&adopted)
            ),
            Err(LocalWorkError::NotTheAdoptedRoot)
        );

        // The adopted root is back.
        std::fs::remove_dir_all(&root).expect("the other disk leaves");
        std::fs::rename(where_the_root_went(&root), &root).expect("the root is back");
        assert_eq!(
            discard_on_worker(None, &root.join("folder"), None, "test", at, Some(&adopted)),
            Ok(())
        );
        assert!(!root.join("folder").exists());
    }

    #[test]
    fn a_download_lands_nothing_in_a_local_root_that_was_swapped_while_it_ran() {
        for mode in [
            vapor_shared::SyncMode::TwoWay,
            vapor_shared::SyncMode::PullOnly,
        ] {
            let mut fixture = fixture_whose_local_root_is_swapped(MeddleAt::DownloadEnded, &[]);
            fixture.sync_mode = mode;
            std::fs::create_dir_all(fixture.cloud_root.join("sub")).expect("cloud folder");
            std::fs::write(fixture.cloud_root.join("sub/new.txt"), b"from the cloud")
                .expect("cloud file");
            let target = fixture.local_root.join("sub/new.txt");
            let intent = fixture.enqueue_and_lease(&target, PendingIntentKind::Download);
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0));

            let report = fixture.run_to_quiescence(12);

            let case = format!("{mode:?}");
            assert!(
                where_the_root_went(&fixture.local_root).exists(),
                "{case}: the root was swapped while the download ran"
            );
            assert_eq!(
                std::fs::read_dir(&fixture.local_root)
                    .expect("read")
                    .flatten()
                    .map(|entry| entry.file_name())
                    .collect::<Vec<_>>(),
                Vec::<std::ffi::OsString>::new(),
                "{case}: the landing made something in a folder that is not the root"
            );
            assert_waits_for_the_local_root(&fixture, &report, &case);
        }
    }

    #[test]
    fn a_local_move_moves_nothing_in_a_local_root_that_was_swapped_while_the_cloud_was_asked() {
        let mut fixture = fixture_whose_local_root_is_swapped(MeddleAt::Hash, &["old-name.txt"]);
        let (source, target) = start_download_of_a_file_renamed_in_the_cloud(&mut fixture);

        let report = fixture.run_to_quiescence(24);

        assert!(
            where_the_root_went(&fixture.local_root).exists(),
            "the root was swapped while the hash was read"
        );
        assert!(
            source.is_file() && !target.exists(),
            "a file of another folder at the path of the root got another name"
        );
        assert_waits_for_the_local_root(&fixture, &report, "the move");
    }

    #[test]
    fn a_conflict_copy_renames_nothing_in_a_local_root_that_was_swapped_while_the_cloud_was_asked()
    {
        // Both sides changed the file since the last sync, so the file
        // of this device gets the name of a conflict copy. The answer
        // of the cloud comes back to a root that is another folder,
        // with a file at the same path. It is no file of the profile.
        let mut fixture = fixture_whose_local_root_is_swapped(MeddleAt::Hash, &["doc.txt"]);
        let path = fixture.local_root.join("doc.txt");
        std::fs::write(&path, b"edited on this device").expect("local edit");
        fixture
            .state_db
            .set_sync_index(
                &path,
                &hash_hex_of_bytes(b"synced"),
                6,
                None,
                None,
                "op-synced",
                timestamp_ms(0),
            )
            .expect("seed index");
        std::fs::write(fixture.cloud_root.join("doc.txt"), b"edited in the cloud")
            .expect("cloud edit");
        let intent = fixture.enqueue_and_lease(&path, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );

        let report = fixture.run_to_quiescence(24);

        assert!(
            where_the_root_went(&fixture.local_root).exists(),
            "the root was swapped while the hash was read"
        );
        let names: Vec<String> = std::fs::read_dir(&fixture.local_root)
            .expect("the folder at the path of the root")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            names,
            ["doc.txt"],
            "a file of another folder at the path of the root got the name of a conflict copy"
        );
        assert_waits_for_the_local_root(&fixture, &report, "the conflict copy");
    }

    /// A fixture whose provider writes `bytes` to `name` in the local
    /// root while the hash of a cloud object is read.
    fn fixture_with_a_user_write_during_the_hash(
        name: &'static str,
        bytes: &'static [u8],
    ) -> Fixture {
        let local_root: Arc<std::sync::Mutex<Option<PathBuf>>> = Arc::default();
        let seen = local_root.clone();
        let fixture = Fixture::with_provider(move |cloud_root| {
            Box::new(MeddlingProvider {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                at: MeddleAt::Hash,
                meddle: Arc::new(move || {
                    if let Some(root) = seen.lock().expect("root").as_ref() {
                        std::fs::write(root.join(name), bytes).expect("user write");
                    }
                }),
                identity_refusal: Arc::default(),
            })
        });
        *local_root.lock().expect("root") = Some(fixture.local_root.clone());
        fixture
    }

    #[cfg(unix)]
    #[test]
    fn a_local_move_takes_no_file_from_behind_a_link() {
        let mut fixture = Fixture::new();
        let body = b"the synced body of the file";
        let source = fixture.local_root.join("Albums/old-name.txt");
        std::fs::create_dir_all(fixture.local_root.join("Albums")).expect("folder");
        std::fs::write(&source, body).expect("seed local");
        let cloud_object = fixture.cloud_root.join("new-name.txt");
        std::fs::write(&cloud_object, body).expect("seed cloud");
        let modified_at = |path: &Path| {
            std::fs::symlink_metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok()
        };
        fixture
            .state_db
            .set_sync_index(
                &source,
                &hash_hex_of_bytes(body),
                body.len() as u64,
                modified_at(&source),
                modified_at(&cloud_object),
                "op-past",
                timestamp_ms(0),
            )
            .expect("seed sync index");
        // The user moved the folder out of the root, and left a link
        // to it. The index row names the file through the link.
        let outside = fixture.local_root.with_file_name("moved-out");
        std::fs::rename(fixture.local_root.join("Albums"), &outside).expect("out of the root");
        std::os::unix::fs::symlink(&outside, fixture.local_root.join("Albums"))
            .expect("a link in its place");
        let target = fixture.local_root.join("new-name.txt");
        let intent = fixture.enqueue_and_lease(&target, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );

        let report = fixture.run_to_quiescence(24);

        assert_eq!((report.completed, report.failed), (1, 0));
        assert!(
            outside.join("old-name.txt").is_file(),
            "a file of a folder outside the sync root was moved into it"
        );
        assert_eq!(std::fs::read(&target).expect("the download"), body);
    }

    #[cfg(unix)]
    #[test]
    fn a_local_move_puts_no_file_behind_a_link_that_was_made_while_the_cloud_was_asked() {
        // The folder of the new name is a folder when the download is
        // planned. While the hash of the cloud object is read, the user
        // moves the folder out of the root and leaves a link to it.
        let local_root: Arc<std::sync::Mutex<Option<PathBuf>>> = Arc::default();
        let seen = local_root.clone();
        let mut fixture = Fixture::with_provider(move |cloud_root| {
            Box::new(MeddlingProvider {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                at: MeddleAt::Hash,
                meddle: Arc::new(move || {
                    let Some(root) = seen.lock().expect("root").clone() else {
                        return;
                    };
                    let moved = root.with_file_name("moved-out");
                    if moved.exists() {
                        return;
                    }
                    std::fs::rename(root.join("Pictures"), &moved)
                        .expect("the folder leaves the root");
                    std::os::unix::fs::symlink(&moved, root.join("Pictures"))
                        .expect("a link in its place");
                }),
                identity_refusal: Arc::default(),
            })
        });
        *local_root.lock().expect("root") = Some(fixture.local_root.clone());
        let body = b"the synced body of the file";
        let source = fixture.local_root.join("old-name.txt");
        std::fs::write(&source, body).expect("seed local");
        std::fs::create_dir_all(fixture.local_root.join("Pictures")).expect("local folder");
        std::fs::create_dir_all(fixture.cloud_root.join("Pictures")).expect("cloud folder");
        let cloud_object = fixture.cloud_root.join("Pictures/new-name.txt");
        std::fs::write(&cloud_object, body).expect("seed cloud");
        let modified_at = |path: &Path| {
            std::fs::symlink_metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok()
        };
        fixture
            .state_db
            .set_sync_index(
                &source,
                &hash_hex_of_bytes(body),
                body.len() as u64,
                modified_at(&source),
                modified_at(&cloud_object),
                "op-past",
                timestamp_ms(0),
            )
            .expect("seed sync index");
        let target = fixture.local_root.join("Pictures/new-name.txt");
        let intent = fixture.enqueue_and_lease(&target, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );

        let report = fixture.run_to_quiescence(24);

        let moved = fixture.local_root.with_file_name("moved-out");
        assert!(
            moved.is_dir(),
            "the link was made while the cloud was asked"
        );
        assert!(
            source.is_file(),
            "the synced file left the sync root through the link"
        );
        assert_eq!(
            std::fs::read_dir(&moved).expect("the folder").count(),
            0,
            "something was put into a folder outside the sync root"
        );
        assert_eq!((report.completed, report.failed), (0, 1));
    }

    #[test]
    fn a_file_that_appears_at_the_target_of_a_local_move_is_never_replaced() {
        let user_bytes = b"written by the user at the target";
        let mut fixture = fixture_with_a_user_write_during_the_hash("new-name.txt", user_bytes);
        let (source, _target) = start_download_of_a_file_renamed_in_the_cloud(&mut fixture);

        let report = fixture.run_to_quiescence(24);

        assert_eq!(report.failed, 0);
        assert!(
            some_file_holds(&fixture.local_root, user_bytes),
            "the move replaced the file the user wrote at its target"
        );
        assert!(source.is_file(), "nothing moved; the download took over");
    }

    #[test]
    fn a_source_that_changes_before_a_local_move_is_not_moved() {
        let edited = b"an edit that never reached the cloud, longer than the body";
        let mut fixture = fixture_with_a_user_write_during_the_hash("old-name.txt", edited);
        let (source, target) = start_download_of_a_file_renamed_in_the_cloud(&mut fixture);

        let report = fixture.run_to_quiescence(24);

        assert_eq!((report.completed, report.failed), (1, 0));
        assert_eq!(std::fs::read(&source).expect("source"), edited);
        // The cloud object came down by itself, and the index records
        // what it holds.
        let body = std::fs::read(&target).expect("target");
        assert_ne!(body, edited);
        let row = fixture
            .state_db
            .sync_index(&target)
            .expect("index")
            .expect("row");
        assert_eq!(row.content_hash, hash_hex_of_bytes(&body));
    }

    fn start_cloud_deletion_of_a_synced_file(fixture: &mut Fixture) -> PathBuf {
        let local_file = fixture.local_root.join("report.txt");
        std::fs::write(&local_file, b"synced body").expect("seed local");
        let modified_at = std::fs::symlink_metadata(&local_file)
            .and_then(|metadata| metadata.modified())
            .ok();
        fixture
            .state_db
            .set_sync_index(
                &local_file,
                &hash_hex_of_bytes(b"synced body"),
                11,
                modified_at,
                None,
                "op-past",
                timestamp_ms(0),
            )
            .expect("seed sync index");
        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::ApplyRemoteDelete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        local_file
    }

    #[test]
    fn a_cloud_deletion_removes_the_local_file_when_the_cloud_root_is_the_adopted_one() {
        for mode in [
            vapor_shared::SyncMode::TwoWay,
            vapor_shared::SyncMode::PullOnly,
        ] {
            let mut fixture = Fixture::new();
            fixture.sync_mode = mode;
            fixture.adopt_cloud_root();
            let local_file = start_cloud_deletion_of_a_synced_file(&mut fixture);

            let report = fixture.run_to_quiescence(8);

            assert_eq!(report.completed, 1, "{mode:?}");
            assert!(!report.cloud_root_suspect, "{mode:?}");
            assert!(!local_file.exists(), "{mode:?}");
        }
    }

    #[test]
    fn a_cloud_deletion_removes_nothing_under_a_cloud_root_that_was_swapped() {
        for mode in [
            vapor_shared::SyncMode::TwoWay,
            vapor_shared::SyncMode::PullOnly,
        ] {
            let mut fixture = Fixture::new();
            fixture.sync_mode = mode;
            fixture.adopt_cloud_root();
            // An empty folder is where the root was, so the cloud copy
            // of every file is "gone".
            fixture.swap_cloud_root();
            let local_file = start_cloud_deletion_of_a_synced_file(&mut fixture);

            let report = fixture.run_to_quiescence(8);

            assert!(local_file.exists(), "{mode:?}: the file stays");
            assert_eq!((report.completed, report.failed), (0, 0), "{mode:?}");
            assert!(report.cloud_root_suspect, "{mode:?}: the runtime is told");
            // The deletion waits in the queue; it did not fail.
            let queued = fixture.state_db.list_queue_intents(4).expect("queue");
            assert_eq!(queued.len(), 1, "{mode:?}: {queued:?}");
            assert_eq!(
                fixture.state_db.failed_depth().expect("failed"),
                0,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn a_cloud_deletion_removes_nothing_while_the_cloud_root_cannot_be_read() {
        use vapor_shared::ProviderErrorKind;
        let cases = [
            (ProviderError::transient("the network is down"), true),
            (
                ProviderError::new(ProviderErrorKind::NotFound, "no such folder"),
                true,
            ),
            // A rate limit says nothing about the root: the intent
            // takes the retry path of every other provider call.
            (
                ProviderError::new(
                    ProviderErrorKind::RateLimited { retry_after: None },
                    "slow down",
                ),
                false,
            ),
        ];
        for (error, root_is_in_doubt) in cases {
            for mode in [
                vapor_shared::SyncMode::TwoWay,
                vapor_shared::SyncMode::PullOnly,
            ] {
                let refusal: Arc<std::sync::Mutex<Option<ProviderError>>> = Arc::default();
                let handle = refusal.clone();
                let mut fixture = Fixture::with_provider(move |cloud_root| {
                    Box::new(MeddlingProvider {
                        inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                        at: MeddleAt::Hash,
                        meddle: Arc::new(|| {}),
                        identity_refusal: refusal,
                    })
                });
                fixture.sync_mode = mode;
                fixture.adopt_cloud_root();
                let local_file = start_cloud_deletion_of_a_synced_file(&mut fixture);
                *handle.lock().expect("refusal") = Some(error.clone());

                let report = fixture.run_to_quiescence(8);

                let case = format!("{mode:?}, {}", error.message);
                assert!(local_file.exists(), "{case}: the file stays");
                assert_eq!((report.completed, report.failed), (0, 0), "{case}");
                assert_eq!(report.cloud_root_suspect, root_is_in_doubt, "{case}");
                assert_eq!(
                    fixture.state_db.list_queue_intents(4).expect("queue").len(),
                    1,
                    "{case}: the deletion waits in the queue"
                );
            }
        }
    }

    #[test]
    fn a_mirror_keeps_local_only_content_under_a_cloud_root_that_was_swapped() {
        for swapped in [false, true] {
            let mut fixture = Fixture::new();
            fixture.sync_mode = vapor_shared::SyncMode::PullOnly;
            fixture.adopt_cloud_root();
            if swapped {
                fixture.swap_cloud_root();
            }
            // A local file with no cloud copy: the restore finds nothing
            // to fetch.
            let local_file = fixture.local_root.join("only-here.txt");
            std::fs::write(&local_file, b"local only").expect("seed local");
            let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Download);
            assert_eq!(
                fixture
                    .executor
                    .try_start(&mut fixture.app, intent, timestamp_ms(0)),
                StartDecision::Started
            );

            let report = fixture.run_to_quiescence(16);

            assert_eq!(local_file.exists(), swapped, "swapped: {swapped}");
            assert_eq!(report.cloud_root_suspect, swapped);
            assert_eq!(report.mirror_deletes, usize::from(!swapped));
        }
    }

    #[test]
    fn a_mirror_keeps_local_only_content_while_the_cloud_may_still_remove() {
        let mut fixture = Fixture::new();
        fixture.sync_mode = vapor_shared::SyncMode::PullOnly;
        fixture.adopt_cloud_root();
        fixture.cloud_removals_settle_in = Some(Duration::from_secs(3));
        // A local file whose cloud copy just went: the restore finds
        // nothing to fetch, in a root that is still the adopted one.
        let local_file = fixture.local_root.join("only-here.txt");
        std::fs::write(&local_file, b"local only").expect("seed local");
        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::Download);
        let tries = intent.tries();
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(16);

        assert!(
            local_file.exists(),
            "the removal waits for the cloud to stop"
        );
        assert_eq!((report.completed, report.mirror_deletes), (0, 0));
        let waiting = fixture
            .state_db
            .list_queue_intents(4)
            .expect("queue")
            .pop()
            .expect("the restore waits in the queue");
        assert_eq!(
            waiting.last_error.as_deref(),
            Some(constants::engine::CLOUD_REMOVAL_WAIT_REASON)
        );
        assert_eq!(waiting.tries(), tries);
    }

    #[test]
    fn a_cloud_deletion_reads_a_touched_file_on_a_worker_and_removes_it() {
        let mut fixture = Fixture::new();
        fixture.executor.enable_worker_threads(None);
        let local_file = fixture.local_root.join("touched.txt");
        std::fs::write(&local_file, b"synced body").expect("seed local");
        // The index has the size and the content and no modification
        // time: only the content can say that the file is unchanged.
        seed_synced_index(&mut fixture, &local_file, b"synced body");

        let reads_before = crate::local_hash::content_reads_on_this_thread();
        let intent = fixture.enqueue_and_lease(&local_file, PendingIntentKind::ApplyRemoteDelete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_on_worker_threads();

        assert_eq!(report.completed, 1);
        assert!(
            !local_file.exists(),
            "unchanged content: the deletion applies"
        );
        assert_eq!(
            crate::local_hash::content_reads_on_this_thread(),
            reads_before,
            "the tick thread read no file"
        );
    }

    #[test]
    fn a_cloud_folder_deletion_decides_touched_children_by_hashes_read_on_a_worker() {
        let mut fixture = Fixture::new();
        fixture.executor.enable_worker_threads(None);
        let dir = fixture.local_root.join("project");
        std::fs::create_dir_all(dir.join("deep")).expect("dirs");
        let same = dir.join("deep/same.txt");
        let edited = dir.join("edited.txt");
        std::fs::write(&same, b"synced body").expect("same");
        // Other bytes of the size that was synced.
        std::fs::write(&edited, b"edited body").expect("edited");
        seed_synced_index(&mut fixture, &same, b"synced body");
        seed_synced_index(&mut fixture, &edited, b"synced body");

        let reads_before = crate::local_hash::content_reads_on_this_thread();
        let intent = fixture.enqueue_and_lease(&dir, PendingIntentKind::ApplyRemoteDelete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_on_worker_threads();

        assert_eq!(report.completed, 1);
        assert!(!same.exists(), "the unchanged child went with the folder");
        assert!(!dir.join("deep").exists());
        assert_eq!(
            std::fs::read(&edited).expect("kept"),
            b"edited body",
            "the changed child stays"
        );
        let restore = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("upload intent enqueued");
        assert_eq!(
            (restore.kind, restore.path),
            (PendingIntentKind::Upload, edited)
        );
        assert_eq!(
            crate::local_hash::content_reads_on_this_thread(),
            reads_before,
            "the tick thread read no file"
        );
    }

    /// The ignore rules of a profile with no rule of its own: Vapor's
    /// own files are left out, as the daemon leaves them out.
    fn keep_vapor_files_out(fixture: &mut Fixture) {
        fixture.path_filter = Some(Arc::new(crate::fs_events::SharedEventPathFilter::new(
            &fixture.local_root,
            crate::path_filter::EventPathFilterOptions::default(),
        )));
    }

    /// The staging file that the plan of `download` names.
    fn staging_of(fixture: &Fixture, download: &DurableIntentRecord) -> PathBuf {
        download.path.with_file_name(format!(
            "{}dl-{}-op{}",
            constants::provider::TEMP_FILE_PREFIX,
            sanitize_for_file_name(fixture.device_id),
            download.id
        ))
    }

    /// A folder `Inbox` with one synced file on both sides, and a new
    /// file in the cloud folder to download. Returns the local folder
    /// and its synced file.
    fn seed_a_synced_inbox(fixture: &mut Fixture) -> (PathBuf, PathBuf) {
        let inbox = fixture.local_root.join("Inbox");
        std::fs::create_dir_all(&inbox).expect("local folder");
        std::fs::create_dir_all(fixture.cloud_root.join("Inbox")).expect("cloud folder");
        let synced = inbox.join("kept.txt");
        std::fs::write(&synced, b"synced body").expect("local file");
        std::fs::write(fixture.cloud_root.join("Inbox/kept.txt"), b"synced body")
            .expect("cloud file");
        seed_synced_index(fixture, &synced, b"synced body");
        std::fs::write(
            fixture.cloud_root.join("Inbox/new.txt"),
            b"new in the cloud",
        )
        .expect("new file");
        (inbox, synced)
    }

    fn names_in(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .expect("read folder")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Leases and runs each intent in the queue, also the ones that the
    /// runs add, one at a time. The clock is past the wait of a young
    /// cloud removal.
    fn run_the_queue(fixture: &mut Fixture) {
        run_the_queue_at(
            fixture,
            fixture_now() + Duration::from_secs(constants::engine::CLOUD_REMOVAL_SETTLE_SECONDS),
        );
    }

    /// Leases and runs each intent that is due at `later`, also the ones
    /// that the runs add, one at a time.
    fn run_the_queue_at(fixture: &mut Fixture, later: SystemTime) {
        for _ in 0..8 {
            let Some(intent) = fixture.state_db.lease_next_ready(later).expect("lease") else {
                return;
            };
            start(fixture, intent);
            fixture.run_to_quiescence_at(later, 16);
        }
        panic!("the queue does not empty");
    }

    #[test]
    fn a_folder_that_the_cloud_removed_goes_when_a_download_that_a_crash_cut_ends() {
        let mut fixture = Fixture::new();
        keep_vapor_files_out(&mut fixture);
        let (inbox, synced) = seed_a_synced_inbox(&mut fixture);
        // The download of the new file stopped in a crash, and its
        // staging file stayed.
        let download =
            fixture.enqueue_and_lease(&inbox.join("new.txt"), PendingIntentKind::Download);
        let staging = staging_of(&fixture, &download);
        std::fs::write(&staging, b"new in").expect("left by the crash");
        // The cloud removes the folder, and the removal here runs
        // before the download runs again.
        std::fs::remove_dir_all(fixture.cloud_root.join("Inbox")).expect("cloud removal");
        let removal = fixture.enqueue_and_lease(&inbox, PendingIntentKind::ApplyRemoteDelete);
        start(&mut fixture, removal);
        fixture.run_to_quiescence(16);
        assert!(!synced.exists(), "the synced file goes with the folder");
        assert_eq!(
            names_in(&inbox),
            vec![staging_name(&staging)],
            "the staging file alone keeps the folder"
        );

        start(&mut fixture, download);
        fixture.run_to_quiescence(16);
        assert!(!staging.exists(), "the download takes its staging file out");
        run_the_queue(&mut fixture);

        assert!(
            !inbox.exists(),
            "the folder that the cloud removed is gone here too"
        );
        assert_eq!(fixture.state_db.failed_depth().expect("failed"), 0);
    }

    fn staging_name(staging: &Path) -> String {
        staging
            .file_name()
            .expect("a name")
            .to_string_lossy()
            .into_owned()
    }

    /// Wraps the filesystem provider. Its download makes the staging
    /// file and moves its bytes from memory, so it never holds the
    /// cloud file open, and a test can remove the cloud folder under a
    /// download in flight on every host. Once the test says that the
    /// object is gone, the next step answers `NotFound`, as a cloud
    /// with ids does.
    struct CloudThatLosesTheObject {
        inner: FilesystemProvider,
        gone: Arc<std::sync::atomic::AtomicBool>,
    }

    struct StepsUntilTheObjectIsGone {
        _staging: std::fs::File,
        remote_path: RemotePath,
        gone: Arc<std::sync::atomic::AtomicBool>,
    }

    impl TransferSession for StepsUntilTheObjectIsGone {
        fn step(&mut self, max_bytes: u64) -> Result<vapor_providers::TransferStep, ProviderError> {
            if self.gone.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(ProviderError::not_found(format!(
                    "{} is gone",
                    self.remote_path
                )));
            }
            // The whole grant, so the bandwidth bucket holds the
            // session between two steps.
            Ok(vapor_providers::TransferStep::Progressed {
                bytes_transferred: max_bytes,
            })
        }
        fn abort(&mut self) {}
    }

    impl vapor_providers::Provider for CloudThatLosesTheObject {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), ProviderError> {
            self.inner.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, ProviderError> {
            self.inner.take_cloud_root(dir, identity)
        }
        fn enumerate(
            &self,
            directory: &RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, ProviderError> {
            self.inner.enumerate(directory)
        }
        fn stat(
            &self,
            path: &RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, ProviderError> {
            self.inner.stat(path)
        }
        fn content_hash(&self, path: &RemotePath) -> Result<String, ProviderError> {
            self.inner.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: UploadRequest,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            self.inner.begin_upload(request)
        }
        fn begin_download(
            &self,
            request: DownloadRequest,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            if self.inner.stat(&request.remote_path)?.is_none() {
                return Err(ProviderError::not_found(format!(
                    "{} is gone",
                    request.remote_path
                )));
            }
            let staging = std::fs::File::create(&request.destination)
                .map_err(|error| ProviderError::transient(error.to_string()))?;
            Ok(Box::new(StepsUntilTheObjectIsGone {
                _staging: staging,
                remote_path: request.remote_path,
                gone: self.gone.clone(),
            }))
        }
        fn delete(
            &self,
            path: &RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
            self.inner.delete(path, op_id, seen)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, ProviderError> {
            self.inner.poll_changes(cursor, max)
        }
    }

    #[test]
    fn a_folder_that_the_cloud_removed_goes_when_a_download_in_flight_into_it_ends() {
        let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let for_provider = gone.clone();
        let mut fixture = Fixture::with_provider(move |cloud_root| {
            Box::new(CloudThatLosesTheObject {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                gone: for_provider,
            })
        });
        keep_vapor_files_out(&mut fixture);
        // One step for each second of the manual clock: the download
        // stays in flight, with its staging file, while ticks run.
        *fixture.bandwidth.shaper(TransferDirection::Download) =
            vapor_providers::BandwidthShaper::with_rate(constants::provider::TRANSFER_STEP_BYTES);
        let (inbox, synced) = seed_a_synced_inbox(&mut fixture);
        let download =
            fixture.enqueue_and_lease(&inbox.join("new.txt"), PendingIntentKind::Download);
        let (download_id, staging) = (download.id, staging_of(&fixture, &download));
        start(&mut fixture, download);
        fixture.run_to_quiescence(4);
        assert!(staging.exists(), "the download is in flight");

        // The cloud removes the folder. Its removal here starts while
        // the download into it runs: only two intents on one path wait
        // for each other.
        std::fs::remove_dir_all(fixture.cloud_root.join("Inbox")).expect("cloud removal");
        let removal = fixture.enqueue_and_lease(&inbox, PendingIntentKind::ApplyRemoteDelete);
        let removal_id = removal.id;
        start(&mut fixture, removal);
        for _ in 0..16 {
            if !fixture.executor.active_intent_ids().contains(&removal_id) {
                break;
            }
            fixture.tick_at(fixture_now(), |_| {});
        }
        let in_work = fixture.executor.active_intent_ids();
        assert!(!in_work.contains(&removal_id), "the removal ended");
        assert!(in_work.contains(&download_id), "the download still runs");
        assert!(!synced.exists(), "the synced file goes with the folder");
        assert_eq!(
            names_in(&inbox),
            vec![staging_name(&staging)],
            "the staging file alone keeps the folder"
        );

        // The next step of the download finds no object in the cloud.
        gone.store(true, std::sync::atomic::Ordering::SeqCst);
        fixture.run_to_quiescence(32);
        assert!(!staging.exists(), "the download takes its staging file out");
        run_the_queue(&mut fixture);

        assert!(
            !inbox.exists(),
            "the folder that the cloud removed is gone here too"
        );
        assert_eq!(fixture.state_db.failed_depth().expect("failed"), 0);
    }

    #[test]
    fn a_download_whose_object_is_gone_keeps_a_folder_with_something_in_it_or_in_the_cloud() {
        for case in [
            "a file set aside",
            "a file of the user",
            "a folder in the cloud",
        ] {
            let mut fixture = Fixture::new();
            keep_vapor_files_out(&mut fixture);
            let inbox = fixture.local_root.join("Inbox");
            std::fs::create_dir_all(&inbox).expect("local folder");
            let kept = match case {
                "a file set aside" => {
                    // A two-way download set the file of the user
                    // aside, and a crash came before it went back.
                    let aside = crate::conflict::aside_path(&inbox.join("report.md"), "op-1");
                    std::fs::write(&aside, b"the bytes of the user").expect("set aside");
                    Some(aside)
                }
                "a file of the user" => {
                    let notes = inbox.join("notes.txt");
                    std::fs::write(&notes, b"not synced yet").expect("file of the user");
                    Some(notes)
                }
                _ => {
                    std::fs::create_dir_all(fixture.cloud_root.join("Inbox"))
                        .expect("cloud folder");
                    None
                }
            };
            let download =
                fixture.enqueue_and_lease(&inbox.join("new.txt"), PendingIntentKind::Download);
            start(&mut fixture, download);
            fixture.run_to_quiescence(16);
            // Only a folder with nothing of the user in it gets the
            // question, and the cloud answers it.
            let asked = usize::from(kept.is_none());
            assert_eq!(
                fixture.state_db.queue_depth().expect("depth"),
                asked,
                "{case}"
            );
            run_the_queue(&mut fixture);

            assert!(inbox.is_dir(), "{case}: the folder stays");
            if let Some(kept) = kept {
                assert!(kept.exists(), "{case}: what it holds stays");
            }
            assert_eq!(
                fixture.state_db.failed_depth().expect("failed"),
                0,
                "{case}"
            );
        }
    }

    #[test]
    fn a_download_over_identical_local_bytes_makes_no_copy_and_reads_them_on_a_worker() {
        let mut fixture = Fixture::new();
        fixture.executor.enable_worker_threads(None);
        std::fs::write(fixture.cloud_root.join("doc.txt"), b"same bytes").expect("remote");
        let local = fixture.local_root.join("doc.txt");
        // No index row: only the content can say that the two are equal.
        std::fs::write(&local, b"same bytes").expect("local");

        let reads_before = crate::local_hash::content_reads_on_this_thread();
        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_on_worker_threads();

        assert_eq!(report.completed, 1);
        assert!(report.conflict_paths.is_empty());
        assert_eq!(std::fs::read(&local).expect("applied"), b"same bytes");
        assert!(fixture.conflict_copies_of("doc").is_empty());
        assert_eq!(
            crate::local_hash::content_reads_on_this_thread(),
            reads_before,
            "the tick thread read no file"
        );
    }

    #[test]
    fn a_download_over_other_local_bytes_of_the_same_size_keeps_both() {
        let mut fixture = Fixture::new();
        std::fs::write(fixture.cloud_root.join("doc.txt"), b"cloud bytes").expect("remote");
        let local = fixture.local_root.join("doc.txt");
        std::fs::write(&local, b"local bytes").expect("local");

        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(16);

        assert_eq!(report.completed, 1);
        assert_eq!(std::fs::read(&local).expect("applied"), b"cloud bytes");
        let copies = fixture.conflict_copies_of("doc");
        assert_eq!(copies.len(), 1);
        assert_eq!(std::fs::read(&copies[0]).expect("copy"), b"local bytes");
    }

    #[test]
    fn an_edit_made_after_the_worker_read_the_displaced_file_is_kept_as_a_copy() {
        let mut fixture = Fixture::new();
        let local = fixture.local_root.join("doc.txt");
        std::fs::write(&local, b"same bytes").expect("local");
        // What the download worker reads once the payload is staged:
        // the local file equals the payload.
        let displaced = DisplacedFileCheck {
            local_path: local.clone(),
            index: None,
            algorithm: vapor_providers::HashAlgorithm::Sha256,
        }
        .run(10, &|| true)
        .expect("hashing is allowed")
        .expect("the worker read the file");
        // Before the apply, the user saves other bytes of that size.
        std::fs::write(&local, b"user edit!").expect("edit");
        std::fs::File::options()
            .write(true)
            .open(&local)
            .and_then(|file| file.set_modified(SystemTime::now() + Duration::from_secs(5)))
            .expect("later mtime");
        let staging = fixture.local_root.join(".vapor-tmp-staged-doc");
        std::fs::write(&staging, b"same bytes").expect("staged payload");

        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Download);
        let plan = TransferPlan {
            remote_path: RemotePath::new("doc.txt").expect("remote path"),
            op_id: "testdev-op1-a0-t0".to_string(),
            local_path: local.clone(),
            staging_path: Some(staging),
            content_hash: None,
            precondition: RemotePrecondition::None,
            verify_remote_before_upload: false,
            last_synced_hash: None,
            remote_gone_since_sync: false,
            remote_unchanged_since_sync: false,
            hashed_local_state: None,
            remote_op_id: None,
            remote_size: None,
            seen_object: None,
            reverts_the_cloud: false,
            a_guard_failed: false,
            delete_only: None,
            probed_at: None,
        };
        let mut env = ExecutionEnv {
            local_root: Some(&fixture.local_root),
            cloud_root: None,
            sync_mode: fixture.sync_mode,
            device_id: "testdev",
            profile_id: "default",
            hash_algorithm: vapor_providers::HashAlgorithm::Sha256,
            bandwidth: &fixture.bandwidth,
            move_hints: &mut MoveHints::default(),
            tags: &fixture.tags,
            local_echoes: &mut fixture.local_echoes,
            remote_echoes: &mut fixture.remote_echoes,
            trash: None,
            device_room: None,
            local_changes_pending: false,
            walk_running: false,
            spelling_waits: &crate::spelling_waits::SpellingWaits::default(),
            cloud_removals_settle_in: None,
            cloud_removals_taken: &std::collections::HashMap::new(),
            cloud_sizes: &crate::remote_sync::CloudSizes::default(),
            feed_reads: crate::remote_sync::FeedReads::default(),
            syncing_since: timestamp_ms(0),
            path_filter: None,
            volumes: None,
        };
        let made_copy = apply_downloaded_payload_keep_both(
            &mut env,
            &mut fixture.state_db,
            &intent,
            &plan,
            &hash_hex_of_bytes(b"same bytes"),
            Some(&displaced),
            fixture_now(),
        )
        .expect("apply");

        assert_eq!(
            made_copy,
            DownloadApply::KeptBoth,
            "the hash describes a file that is gone"
        );
        assert_eq!(std::fs::read(&local).expect("applied"), b"same bytes");
        let copies = fixture.conflict_copies_of("doc");
        assert_eq!(copies.len(), 1);
        assert_eq!(std::fs::read(&copies[0]).expect("copy"), b"user edit!");
    }

    /// What a test sees of a [`NotingProvider`]: each write with no
    /// recorded outcome that the engine told it about, as the path,
    /// the base, the content, and the tag; and how many uploads it was
    /// asked to start.
    #[derive(Clone, Default)]
    struct Noted {
        writes: Arc<std::sync::Mutex<Vec<[String; 4]>>>,
        /// The time after which each told write left, in the order of
        /// `writes`.
        sent_after: Arc<std::sync::Mutex<Vec<Option<SystemTime>>>>,
        /// The creates that the engine told of: the path, the content,
        /// and the tag of each one.
        creates: Arc<std::sync::Mutex<Vec<[String; 3]>>>,
        uploads: Arc<std::sync::atomic::AtomicUsize>,
        /// How many times the engine asked for the hash of an object.
        hash_requests: Arc<std::sync::atomic::AtomicUsize>,
        /// A stat that carries the hash of the object, as a listing of
        /// Google Drive does.
        hashes_in_stat: Arc<std::sync::atomic::AtomicBool>,
        /// Bytes that another program writes into a file in place just
        /// before the next upload starts: into the cloud object, which
        /// keeps its tag, or into the local file, after the engine read
        /// its hash.
        written_before_the_next_upload: Arc<std::sync::Mutex<Option<InPlaceWrite>>>,
        /// Bytes that a program writes into the local file while the
        /// engine reads the hash of the cloud object, and the number of
        /// that read. The first read is the planner's. The second one
        /// comes after the hash of the local file, before its upload
        /// is asked for.
        written_at_a_hash_request: Arc<std::sync::Mutex<Option<(usize, InPlaceWrite)>>>,
        /// The next upload lands, and the cloud then holds these bytes
        /// in its object: the outcome reports their hash.
        the_next_upload_stores: Arc<std::sync::Mutex<Option<InPlaceWrite>>>,
        /// The next upload lands, and its answer is lost: what a daemon
        /// that stops between the commit and its record leaves.
        answer_of_the_next_upload_lost: Arc<std::sync::atomic::AtomicBool>,
        /// Every deletion fails, as when the cloud does not answer.
        deletions_fail: Arc<std::sync::atomic::AtomicBool>,
        /// Every read of a hash fails, as when the cloud does not answer.
        hash_reads_fail: Arc<std::sync::atomic::AtomicBool>,
        /// The next uploads land nothing, as when a program writes their
        /// file while it is read.
        source_changes_left: Arc<std::sync::atomic::AtomicUsize>,
        /// The copies that the provider owes after a write
        /// ([`OwedCopy`]), how many of them the engine took, and how
        /// many ended.
        copies_owed: Arc<std::sync::atomic::AtomicUsize>,
        copies_taken: Arc<std::sync::atomic::AtomicUsize>,
        copies_done: Arc<std::sync::atomic::AtomicUsize>,
        /// Each step of a copy fails, and the copy is owed again.
        copies_fail: Arc<std::sync::atomic::AtomicBool>,
    }

    /// The length of each [`OwedCopy`].
    const OWED_COPY_BYTES: u64 = 12_000;

    /// A copy that a provider owes after a write. One that stops before
    /// its end is owed again, as the books of a provider keep it.
    struct OwedCopy {
        noted: Noted,
        moved: u64,
        ended: bool,
    }

    impl vapor_providers::TransferSession for OwedCopy {
        fn step(
            &mut self,
            max_bytes: u64,
        ) -> Result<vapor_providers::TransferStep, vapor_providers::ProviderError> {
            if self
                .noted
                .copies_fail
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                vapor_providers::TransferSession::abort(self);
                return Err(vapor_providers::ProviderError::transient("the copy failed"));
            }
            let moved = max_bytes.min(OWED_COPY_BYTES - self.moved);
            self.moved += moved;
            if self.moved < OWED_COPY_BYTES {
                return Ok(vapor_providers::TransferStep::Progressed {
                    bytes_transferred: moved,
                });
            }
            self.ended = true;
            self.noted
                .copies_done
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(vapor_providers::TransferStep::Completed(
                vapor_providers::TransferOutcome {
                    bytes_total: OWED_COPY_BYTES,
                    content_hash: String::new(),
                    remote_modified_at: None,
                    remote_id: None,
                    folder_ids: Vec::new(),
                },
            ))
        }
        fn step_bytes(&self) -> u64 {
            OWED_COPY_BYTES
        }
        fn remaining_bytes(&self) -> Option<u64> {
            Some((OWED_COPY_BYTES - self.moved).max(1))
        }
        fn abort(&mut self) {
            if !self.ended {
                self.ended = true;
                self.noted
                    .copies_owed
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }

    impl Drop for OwedCopy {
        fn drop(&mut self) {
            vapor_providers::TransferSession::abort(self);
        }
    }

    /// An upload that lands and whose answer does not come.
    struct LostAnswer(Box<dyn vapor_providers::TransferSession>);

    impl vapor_providers::TransferSession for LostAnswer {
        fn step(
            &mut self,
            max_bytes: u64,
        ) -> Result<vapor_providers::TransferStep, vapor_providers::ProviderError> {
            match self.0.step(max_bytes)? {
                vapor_providers::TransferStep::Completed(_) => Err(
                    vapor_providers::ProviderError::transient("the answer of the commit was lost"),
                ),
                step => Ok(step),
            }
        }
        fn step_bytes(&self) -> u64 {
            self.0.step_bytes()
        }
        fn remaining_bytes(&self) -> Option<u64> {
            self.0.remaining_bytes()
        }
        fn abort(&mut self) {
            self.0.abort();
        }
    }

    /// The file that another program writes, and its bytes.
    type InPlaceWrite = (PathBuf, Vec<u8>);

    fn write_in_place((file, bytes): InPlaceWrite) {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&file)
            .and_then(|mut file| file.write_all(&bytes))
            .expect("the write of the other program");
    }

    /// An upload after which the cloud holds other bytes than it was
    /// sent, and says so: the outcome holds the hash, the size, and the
    /// time of the object as the cloud has it.
    struct StoresOtherBytes(Box<dyn vapor_providers::TransferSession>, InPlaceWrite);

    impl vapor_providers::TransferSession for StoresOtherBytes {
        fn step(
            &mut self,
            max_bytes: u64,
        ) -> Result<vapor_providers::TransferStep, vapor_providers::ProviderError> {
            match self.0.step(max_bytes)? {
                vapor_providers::TransferStep::Completed(mut outcome) => {
                    write_in_place(self.1.clone());
                    outcome.content_hash = hash_hex_of_bytes(&self.1.1);
                    outcome.bytes_total = self.1.1.len() as u64;
                    outcome.remote_modified_at = std::fs::metadata(&self.1.0)
                        .and_then(|metadata| metadata.modified())
                        .ok();
                    Ok(vapor_providers::TransferStep::Completed(outcome))
                }
                step => Ok(step),
            }
        }
        fn step_bytes(&self) -> u64 {
            self.0.step_bytes()
        }
        fn remaining_bytes(&self) -> Option<u64> {
            self.0.remaining_bytes()
        }
        fn abort(&mut self) {
            self.0.abort();
        }
    }

    impl Noted {
        fn writes(&self) -> Vec<[String; 4]> {
            self.writes.lock().expect("noted").clone()
        }

        fn sent_after(&self) -> Vec<Option<SystemTime>> {
            self.sent_after.lock().expect("noted").clone()
        }

        fn uploads(&self) -> usize {
            self.uploads.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn creates(&self) -> Vec<[String; 3]> {
            self.creates.lock().expect("noted").clone()
        }

        fn hash_requests(&self) -> usize {
            self.hash_requests.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn copies(&self) -> [usize; 3] {
            [&self.copies_owed, &self.copies_taken, &self.copies_done]
                .map(|count| count.load(std::sync::atomic::Ordering::SeqCst))
        }
    }

    /// The filesystem provider, keeping what the engine tells it.
    struct NotingProvider {
        inner: FilesystemProvider,
        noted: Noted,
    }

    impl vapor_providers::Provider for NotingProvider {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), vapor_providers::ProviderError> {
            self.inner.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, vapor_providers::ProviderError> {
            self.inner.take_cloud_root(dir, identity)
        }
        fn enumerate(
            &self,
            directory: &RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            self.inner.enumerate(directory)
        }
        fn stat(
            &self,
            path: &RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, vapor_providers::ProviderError> {
            let mut entry = self.inner.stat(path)?;
            if self
                .noted
                .hashes_in_stat
                .load(std::sync::atomic::Ordering::SeqCst)
                && let Some(entry) = entry
                    .as_mut()
                    .filter(|entry| entry.kind == vapor_providers::RemoteEntryKind::File)
            {
                entry.content_hash = Some(self.inner.content_hash(path)?);
            }
            Ok(entry)
        }
        fn content_hash(
            &self,
            path: &RemotePath,
        ) -> Result<String, vapor_providers::ProviderError> {
            let request = self
                .noted
                .hash_requests
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            let mut at_a_request = self.noted.written_at_a_hash_request.lock().expect("noted");
            if at_a_request
                .as_ref()
                .is_some_and(|(number, _)| *number == request)
                && let Some((_, write)) = at_a_request.take()
            {
                write_in_place(write);
            }
            drop(at_a_request);
            if self
                .noted
                .hash_reads_fail
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(vapor_providers::ProviderError::transient(
                    "the cloud did not answer",
                ));
            }
            self.inner.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.noted
                .uploads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self
                .noted
                .source_changes_left
                .try_update(
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                    |left| left.checked_sub(1),
                )
                .is_ok()
            {
                return Err(vapor_providers::ProviderError::new(
                    vapor_shared::ProviderErrorKind::SourceChanged,
                    "the file changed while it was read",
                ));
            }
            if let Some(write) = self
                .noted
                .written_before_the_next_upload
                .lock()
                .expect("noted")
                .take()
            {
                write_in_place(write);
            }
            let session = self.inner.begin_upload(request)?;
            if let Some(stored) = self
                .noted
                .the_next_upload_stores
                .lock()
                .expect("noted")
                .take()
            {
                return Ok(Box::new(StoresOtherBytes(session, stored)));
            }
            if self
                .noted
                .answer_of_the_next_upload_lost
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Ok(Box::new(LostAnswer(session)));
            }
            Ok(session)
        }
        fn begin_download(
            &self,
            request: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, vapor_providers::ProviderError>
        {
            self.inner.begin_download(request)
        }
        fn delete(
            &self,
            path: &RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, vapor_providers::ProviderError> {
            if self
                .noted
                .deletions_fail
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(vapor_providers::ProviderError::transient(
                    "the cloud did not answer",
                ));
            }
            self.inner.delete(path, op_id, seen)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, vapor_providers::ProviderError> {
            self.inner.poll_changes(cursor, max)
        }
        fn note_unrecorded_write(
            &self,
            path: &RemotePath,
            base_hash: &str,
            content_hash: &str,
            op_id: &str,
            sent_after: Option<SystemTime>,
        ) {
            self.noted.writes.lock().expect("noted").push([
                path.as_str().to_string(),
                base_hash.to_string(),
                content_hash.to_string(),
                op_id.to_string(),
            ]);
            self.noted
                .sent_after
                .lock()
                .expect("noted")
                .push(sent_after);
        }
        fn note_unrecorded_create(&self, path: &RemotePath, content_hash: &str, op_id: &str) {
            self.noted.creates.lock().expect("noted").push([
                path.as_str().to_string(),
                content_hash.to_string(),
                op_id.to_string(),
            ]);
        }
        fn take_owed_transfer(
            self: Arc<Self>,
        ) -> Option<Box<dyn vapor_providers::TransferSession>> {
            self.noted
                .copies_owed
                .try_update(
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                    |left| left.checked_sub(1),
                )
                .ok()?;
            self.noted
                .copies_taken
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(Box::new(OwedCopy {
                noted: self.noted.clone(),
                moved: 0,
                ended: false,
            }))
        }
    }

    /// A fixture whose provider owes `copies` transfers after a write.
    fn fixture_that_owes_copies(copies: usize) -> (Fixture, Noted) {
        let noted = Noted::default();
        noted
            .copies_owed
            .store(copies, std::sync::atomic::Ordering::SeqCst);
        let handle = noted.clone();
        let fixture = Fixture::with_provider(move |cloud_root| {
            Box::new(NotingProvider {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                noted,
            })
        });
        (fixture, handle)
    }

    #[test]
    fn a_transfer_that_the_provider_owes_runs_in_an_upload_slot_while_both_directions_may_run() {
        let (mut fixture, noted) = fixture_that_owes_copies(2);

        fixture.executor.let_owed_transfers_start(false);
        fixture.run_to_quiescence(3);
        assert_eq!(noted.copies(), [2, 0, 0], "paused: nothing is taken");
        fixture.executor.let_owed_transfers_start(true);

        fixture.app.apply_throttle_inputs(ThrottleInputs {
            thermal_pressure: crate::throttle::ThermalPressure::Critical,
            ..ThrottleInputs::default()
        });
        fixture.run_to_quiescence(3);
        assert_eq!(noted.copies(), [2, 0, 0], "suspended: nothing is taken");

        fixture.clock.advance(Duration::from_secs(2));
        fixture.app.apply_throttle_inputs(ThrottleInputs::default());
        let mut slots = Vec::new();
        while let Ok(permit) = fixture.app.try_acquire_work(WorkClass::Upload) {
            slots.push(permit);
        }
        fixture.run_to_quiescence(3);
        let [owed, _, done] = noted.copies();
        assert_eq!(
            (owed, done),
            (2, 0),
            "with no upload slot free, the copy stays with the provider"
        );

        for permit in slots {
            fixture.app.release_work(permit);
        }
        fixture.run_to_quiescence(1);
        // Three takes: the one with no slot free went back.
        assert_eq!(
            noted.copies(),
            [0, 3, 2],
            "the second copy starts when the first ends, in the same tick"
        );
        assert_eq!(
            fixture.app.workgate_snapshot().active_uploads,
            0,
            "the slot is free again"
        );
    }

    #[test]
    fn a_transfer_that_the_provider_owes_waits_for_the_download_bucket_and_goes_on_where_it_held() {
        let (mut fixture, noted) = fixture_that_owes_copies(1);
        // No probe of the link: the two buckets alone decide.
        fixture.bandwidth.pin_capacity_kbps(1_000_000);
        *fixture.bandwidth.shaper(TransferDirection::Upload) =
            vapor_providers::BandwidthShaper::unlimited();
        *fixture.bandwidth.shaper(TransferDirection::Download) =
            vapor_providers::BandwidthShaper::with_rate(4_000);

        fixture.run_to_quiescence(1);
        assert_eq!(
            noted.copies(),
            [0, 1, 0],
            "the copy holds for the download bucket"
        );
        assert_eq!(fixture.app.workgate_snapshot().active_uploads, 1);

        // A quarter of a second of rate for each tick: 4 000 bytes
        // first, then 1 000 for each tick.
        fixture.run_to_quiescence(12);
        assert_eq!(
            noted.copies(),
            [0, 1, 1],
            "the held copy goes on, and the provider was asked once"
        );
        assert_eq!(fixture.app.workgate_snapshot().active_uploads, 0);
    }

    #[test]
    fn a_transfer_that_the_provider_owes_and_that_failed_waits_for_the_retry_policy() {
        let (mut fixture, noted) = fixture_that_owes_copies(1);
        noted
            .copies_fail
            .store(true, std::sync::atomic::Ordering::SeqCst);
        fixture.run_to_quiescence(1);
        assert_eq!(
            noted.copies(),
            [1, 1, 0],
            "one try, and the provider owes the copy again"
        );

        // Each tick of the fixture is a quarter of a second.
        let wait = owed_transfer_wait(1, RetryFailureKind::Transient, fixture_now());
        let ticks = usize::try_from(wait.as_millis() / 250).expect("ticks");
        for _ in 1..ticks {
            fixture.run_to_quiescence(1);
        }
        assert_eq!(
            noted.copies(),
            [1, 1, 0],
            "no try before the wait of the retry policy"
        );

        noted
            .copies_fail
            .store(false, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..2 {
            fixture.run_to_quiescence(1);
        }
        assert_eq!(noted.copies(), [0, 2, 1], "the next try, after the wait");
        assert_eq!(fixture.app.workgate_snapshot().active_uploads, 0);
    }

    /// A tag as this device gives it out for the profile of the
    /// fixture: the one of an upload whose outcome was never stored.
    fn lost_op_id() -> String {
        format!("{}7-a0-t1", own_op_id_prefix("testdev", "default"))
    }

    /// A fixture whose two sides hold `doc.txt` with the same content,
    /// and whose cloud object carries `tag`. With [`lost_op_id`] that
    /// is the state after an upload that landed in a daemon that
    /// stopped before it stored the outcome.
    fn fixture_with_the_same_content_on_both_sides(tag: Option<&str>) -> (Fixture, Noted, PathBuf) {
        let noted = Noted::default();
        let handle = noted.clone();
        let fixture = Fixture::with_provider(move |cloud_root| {
            Box::new(NotingProvider {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                noted,
            })
        });
        let local = fixture.local_root.join("doc.txt");
        std::fs::write(&local, b"our edit").expect("local");
        let object = fixture.cloud_root.join("doc.txt");
        std::fs::write(&object, b"our edit").expect("remote");
        if let Some(tag) = tag {
            fixture.tags.write_op_id(&object, tag).expect("tag");
        }
        (fixture, handle, local)
    }

    /// Runs one intent of `kind` for `path` to its end.
    fn run_intent(
        fixture: &mut Fixture,
        path: &Path,
        kind: PendingIntentKind,
    ) -> StagedExecutorReport {
        let intent = fixture.enqueue_and_lease(path, kind);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(16);
        assert_eq!(report.completed, 1);
        assert_eq!(report.failed, 0);
        report
    }

    fn indexed_hash(fixture: &Fixture, path: &Path) -> String {
        fixture
            .state_db
            .sync_index(path)
            .expect("index")
            .expect("an index row")
            .content_hash
    }

    fn indexed_op_id(fixture: &Fixture, path: &Path) -> String {
        fixture
            .state_db
            .sync_index(path)
            .expect("index")
            .expect("an index row")
            .last_op_id
    }

    /// The one call that a test of a lost write expects.
    fn the_lost_write() -> Vec<[String; 4]> {
        vec![[
            "doc.txt".to_string(),
            hash_hex_of_bytes(b"base"),
            hash_hex_of_bytes(b"our edit"),
            lost_op_id(),
        ]]
    }

    #[test]
    fn an_upload_that_finds_its_own_unrecorded_write_in_the_cloud_tells_the_provider() {
        let (mut fixture, noted, local) =
            fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
        // The index still holds what was synced before the edit.
        seed_synced_index(&mut fixture, &local, b"base");

        run_intent(&mut fixture, &local, PendingIntentKind::Upload);

        assert_eq!(
            noted.writes(),
            the_lost_write(),
            "the provider gets the path, the base of the index, the content, and the tag"
        );
        assert_eq!(noted.uploads(), 0, "no bytes are sent");
        assert_eq!(
            indexed_hash(&fixture, &local),
            hash_hex_of_bytes(b"our edit"),
            "the file is recorded as in sync"
        );
        assert!(fixture.conflict_copies_of("doc").is_empty());
        assert_eq!(
            indexed_op_id(&fixture, &local),
            lost_op_id(),
            "the row takes the tag that the object carries"
        );

        // The index knows the write now: one more upload intent for
        // the same file tells the provider nothing.
        run_intent(&mut fixture, &local, PendingIntentKind::Upload);
        assert_eq!(noted.writes().len(), 1);
        assert_eq!(noted.uploads(), 0);
    }

    #[test]
    fn a_row_keeps_the_tag_of_its_object_when_no_bytes_are_sent() {
        // The outcome of the upload with this tag was recorded.
        let (mut fixture, noted, local) =
            fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
        fixture
            .state_db
            .set_sync_index(
                &local,
                &hash_hex_of_bytes(b"our edit"),
                8,
                None,
                None,
                &lost_op_id(),
                timestamp_ms(0),
            )
            .expect("seed index");

        // The file is saved again with the same bytes: nothing is
        // sent, and the row must not take the op-id of an upload that
        // never ran.
        run_intent(&mut fixture, &local, PendingIntentKind::Upload);
        assert_eq!(noted.uploads(), 0);
        assert_eq!(indexed_op_id(&fixture, &local), lost_op_id());

        // A program that keeps the tag writes other content, and this
        // device takes it. With a row that held another op-id, this
        // would read as a write of this device with no recorded
        // outcome.
        std::fs::write(fixture.cloud_root.join("doc.txt"), b"their edit").expect("remote");
        run_intent(&mut fixture, &local, PendingIntentKind::Download);
        assert!(noted.writes().is_empty(), "{:?}", noted.writes());
        assert_eq!(std::fs::read(&local).expect("applied"), b"their edit");
    }

    #[test]
    fn its_own_unrecorded_write_is_told_when_the_local_file_changed_again() {
        // The user saved the file once more while no daemon ran, and no
        // record says that this install sent the write that landed (a
        // kill before the tick of its dispatch was saved, an upload of
        // an older build). The two sides differ, so both are kept, and
        // the write that landed still gets its check: what it replaced
        // unseen is on no device.
        for kind in [PendingIntentKind::Upload, PendingIntentKind::Download] {
            let (mut fixture, noted, local) =
                fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
            seed_synced_index(&mut fixture, &local, b"base");
            std::fs::write(&local, b"a later edit").expect("local");

            run_intent(&mut fixture, &local, kind);

            let told = noted.writes();
            assert!(!told.is_empty(), "{kind:?}: the provider is told");
            assert!(
                told.iter().all(|write| the_lost_write().contains(write)),
                "{kind:?}: {told:?}"
            );
            // The later edit stays on the device, in the file or in a
            // copy next to it, and the write that landed is not
            // replaced in the cloud.
            let mut on_the_device: Vec<Vec<u8>> = fixture
                .conflict_copies_of("doc")
                .iter()
                .filter_map(|copy| std::fs::read(copy).ok())
                .collect();
            on_the_device.extend(std::fs::read(&local).ok());
            assert!(
                on_the_device.contains(&b"a later edit".to_vec()),
                "{kind:?}: the later edit is on the device"
            );
            assert_eq!(
                std::fs::read(fixture.cloud_root.join("doc.txt")).expect("the object"),
                b"our edit",
                "{kind:?}: the cloud keeps the write that landed"
            );
        }
    }

    #[test]
    fn content_from_another_writer_tells_the_provider_nothing() {
        // The same bytes came to both sides by another route: a
        // checkout of one branch on two devices. The object carries
        // the tag of the device that uploaded it, the tag of another
        // profile of this device, or none. Nothing of this profile
        // replaced anything, so no check is owed, for an upload and
        // for a download alike.
        let of_another_device = "otherdev-p00000000-op7-a0-t1".to_string();
        let of_another_profile = format!("{}7-a0-t1", own_op_id_prefix("testdev", "second"));
        for tag in [Some(of_another_device), Some(of_another_profile), None] {
            for kind in [PendingIntentKind::Upload, PendingIntentKind::Download] {
                let (mut fixture, noted, local) =
                    fixture_with_the_same_content_on_both_sides(tag.as_deref());
                seed_synced_index(&mut fixture, &local, b"base");
                run_intent(&mut fixture, &local, kind);
                assert!(noted.writes().is_empty(), "{tag:?}: {:?}", noted.writes());
                assert_eq!(noted.uploads(), 0);
                assert_eq!(
                    indexed_hash(&fixture, &local),
                    hash_hex_of_bytes(b"our edit"),
                    "{tag:?}: the file is recorded as in sync"
                );
                assert!(fixture.conflict_copies_of("doc").is_empty());
            }

            // An edit of the other writer that this device takes.
            let (mut fixture, noted, local) =
                fixture_with_the_same_content_on_both_sides(tag.as_deref());
            seed_synced_index(&mut fixture, &local, b"our edit");
            std::fs::write(fixture.cloud_root.join("doc.txt"), b"their edit").expect("remote");
            run_intent(&mut fixture, &local, PendingIntentKind::Download);
            assert!(noted.writes().is_empty(), "{tag:?}: {:?}", noted.writes());
            assert_eq!(std::fs::read(&local).expect("applied"), b"their edit");
        }
    }

    #[test]
    fn its_own_write_in_the_cloud_with_no_base_tells_the_provider_nothing() {
        for kind in [PendingIntentKind::Upload, PendingIntentKind::Download] {
            // No index row: there is no base, and nothing can have
            // been replaced.
            let (mut fixture, noted, local) =
                fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
            run_intent(&mut fixture, &local, kind);
            assert!(noted.writes().is_empty(), "{kind:?}");
            assert_eq!(noted.uploads(), 0);
            assert_eq!(
                indexed_hash(&fixture, &local),
                hash_hex_of_bytes(b"our edit")
            );
            assert!(fixture.conflict_copies_of("doc").is_empty());

            // A row that holds no hash is no base either.
            let (mut fixture, noted, local) =
                fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
            fixture
                .state_db
                .set_sync_index(&local, "", 4, None, None, "op-mine", timestamp_ms(0))
                .expect("seed index");
            run_intent(&mut fixture, &local, kind);
            assert!(noted.writes().is_empty(), "{kind:?}");
            assert_eq!(noted.uploads(), 0);

            // A row that already holds the content: the index knows it.
            let (mut fixture, noted, local) =
                fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
            seed_synced_index(&mut fixture, &local, b"our edit");
            run_intent(&mut fixture, &local, kind);
            assert!(noted.writes().is_empty(), "{kind:?}");
            assert_eq!(noted.uploads(), 0);

            // A row that holds the tag of the object: the outcome of
            // the write with that tag was recorded. The content came
            // later, from a program that keeps the tag when it writes.
            let (mut fixture, noted, local) =
                fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
            let base = hash_hex_of_bytes(b"base");
            fixture
                .state_db
                .set_sync_index(&local, &base, 4, None, None, &lost_op_id(), timestamp_ms(0))
                .expect("seed index");
            run_intent(&mut fixture, &local, kind);
            assert!(noted.writes().is_empty(), "{kind:?}");
        }
    }

    #[test]
    fn a_download_of_its_own_unrecorded_write_tells_the_provider() {
        // The change of the cloud reaches the device before the upload
        // runs again: the download finds its payload at the path.
        let (mut fixture, noted, local) =
            fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
        seed_synced_index(&mut fixture, &local, b"base");

        run_intent(&mut fixture, &local, PendingIntentKind::Download);

        assert_eq!(noted.writes(), the_lost_write());
        assert_eq!(std::fs::read(&local).expect("applied"), b"our edit");
        assert!(fixture.conflict_copies_of("doc").is_empty());
        assert_eq!(
            indexed_hash(&fixture, &local),
            hash_hex_of_bytes(b"our edit")
        );
    }

    #[test]
    fn a_lost_upload_that_a_program_wrote_over_is_told_with_the_content_that_it_sent() {
        // The upload of "our edit" landed in a daemon that stopped
        // before it stored the outcome. Before the next start, a
        // program that keeps the tag of an object wrote "their edit"
        // over it: the object carries the tag of the lost upload, and
        // not its content. The record of the upload names what it
        // sent, and the provider owes its work for that write.
        for kind in [PendingIntentKind::Upload, PendingIntentKind::Download] {
            let (mut fixture, noted, local) = fixture_after_an_unrecorded_upload(b"our edit");
            std::fs::write(fixture.cloud_root.join("doc.txt"), b"their edit").expect("the program");

            run_intent_and_what_it_queued(&mut fixture, &local, kind);

            let told = noted.writes();
            assert!(!told.is_empty(), "{kind:?}: the provider is told");
            assert!(
                told.iter().all(|write| the_lost_write().contains(write)),
                "{kind:?}: the content of the lost upload, not of the object: {told:?}"
            );
        }
    }

    #[test]
    fn a_lost_upload_is_told_with_the_time_when_it_was_recorded() {
        // Each upload of a record keeps the time when it was recorded,
        // and the provider gets that time: the upload left after it.
        let told = |later: Option<bool>| {
            let (mut fixture, noted, local) = fixture_after_an_unrecorded_upload(b"our edit");
            std::fs::write(&local, b"our edit").expect("the file as sent");
            if let Some(failed_before_its_commit) = later {
                record_the_upload(
                    &mut fixture,
                    &local,
                    "a-later-try",
                    b"a later edit",
                    timestamp_ms(2),
                );
                if failed_before_its_commit {
                    fixture
                        .state_db
                        .forget_upload_of_record(&local, "a-later-try")
                        .expect("forget the try");
                }
            }
            run_intent(&mut fixture, &local, PendingIntentKind::Upload);
            assert_eq!(noted.writes(), the_lost_write());
            noted.sent_after()
        };
        assert_eq!(told(None), vec![Some(timestamp_ms(1))]);
        // A later upload of the same path does not change that time,
        // and a later try that landed nothing leaves it too.
        assert_eq!(told(Some(false)), vec![Some(timestamp_ms(1))]);
        assert_eq!(told(Some(true)), vec![Some(timestamp_ms(1))]);
    }

    /// Writes the record of an upload of `path` that sent `body` with
    /// the tag `op_id`, as the tick that dispatched it does.
    fn record_the_upload(
        fixture: &mut Fixture,
        path: &Path,
        op_id: &str,
        body: &[u8],
        at: SystemTime,
    ) {
        record_upload(
            &mut fixture.state_db,
            path,
            op_id,
            &hash_hex_of_bytes(body),
            at,
        )
        .expect("record the upload");
    }

    /// The state after such a stop: the cloud holds the upload of "our
    /// edit" with the tag [`lost_op_id`], the record of that upload is
    /// there, the index still holds "base", and the local file was
    /// saved again with `local`.
    fn fixture_after_an_unrecorded_upload(local: &[u8]) -> (Fixture, Noted, PathBuf) {
        let (mut fixture, noted, path) =
            fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
        seed_synced_index(&mut fixture, &path, b"base");
        record_the_upload(
            &mut fixture,
            &path,
            &lost_op_id(),
            b"our edit",
            timestamp_ms(1),
        );
        std::fs::write(&path, local).expect("the later save");
        (fixture, noted, path)
    }

    /// Runs `kind` for `path`, and then each intent that it queued,
    /// until the queue is empty.
    fn run_intent_and_what_it_queued(fixture: &mut Fixture, path: &Path, kind: PendingIntentKind) {
        run_intent(fixture, path, kind);
        for _ in 0..8 {
            let Some(next) = fixture
                .state_db
                .lease_next_ready(fixture_now())
                .expect("lease")
            else {
                return;
            };
            assert_eq!(
                fixture
                    .executor
                    .try_start(&mut fixture.app, next, timestamp_ms(0)),
                StartDecision::Started
            );
            fixture.run_to_quiescence(16);
        }
        panic!("the intents did not come to an end");
    }

    /// The versions of `doc.txt` on the device: the file and its copies.
    fn versions_on_the_device(fixture: &Fixture, local: &Path) -> Vec<Vec<u8>> {
        let mut versions: Vec<Vec<u8>> = fixture
            .conflict_copies_of("doc")
            .iter()
            .filter_map(|copy| std::fs::read(copy).ok())
            .collect();
        versions.extend(std::fs::read(local).ok());
        versions.sort();
        versions
    }

    #[test]
    fn a_save_after_an_unrecorded_upload_of_this_install_goes_over_it_with_no_copy() {
        // The save came while no daemon ran (the scan of the start
        // queues an upload), or in the seconds after the start (the
        // feed reports the write that landed, and a download is
        // queued). On a provider whose stat has no hash the download
        // reads one; on one whose stat has it, it reads nothing.
        for hashes_in_stat in [false, true] {
            for kind in [PendingIntentKind::Upload, PendingIntentKind::Download] {
                let (mut fixture, noted, local) =
                    fixture_after_an_unrecorded_upload(b"a later edit");
                noted
                    .hashes_in_stat
                    .store(hashes_in_stat, std::sync::atomic::Ordering::SeqCst);

                run_intent_and_what_it_queued(&mut fixture, &local, kind);

                let case = format!("{kind:?}, hashes in the stat: {hashes_in_stat}");
                assert!(fixture.conflict_copies_of("doc").is_empty(), "{case}");
                assert_eq!(std::fs::read(&local).expect("the file"), b"a later edit");
                assert_eq!(
                    std::fs::read(fixture.cloud_root.join("doc.txt")).expect("the object"),
                    b"a later edit",
                    "{case}: the newest save holds the name in the cloud"
                );
                assert_eq!(noted.uploads(), 1, "{case}");
                assert_eq!(
                    noted.writes(),
                    the_lost_write(),
                    "{case}: the write that landed still gets its check"
                );
                assert_eq!(
                    indexed_hash(&fixture, &local),
                    hash_hex_of_bytes(b"a later edit")
                );
                let tag = fixture
                    .tags
                    .read_op_id(&fixture.cloud_root.join("doc.txt"))
                    .expect("a tag");
                assert_eq!(indexed_op_id(&fixture, &local), tag);
                assert!(
                    upload_record(&fixture.state_db, &local).is_none(),
                    "{case}: the outcome is recorded, and the record of the uploads goes"
                );
            }
        }
    }

    #[test]
    fn a_save_goes_over_an_unrecorded_upload_after_more_tries_that_landed_nothing_than_a_record_holds()
     {
        // An upload landed and its outcome was lost. The next save is
        // read while a program still writes it, more times than a record
        // holds uploads, and each of those tries lands nothing. The
        // record still proves the upload that landed, and the save goes
        // over it with no copy.
        let (mut fixture, noted, local) = fixture_after_an_unrecorded_upload(b"a later edit");
        let tries = constants::state::UPLOAD_RECORDS_PER_PATH + 1;
        noted
            .source_changes_left
            .store(tries, std::sync::atomic::Ordering::SeqCst);
        fixture
            .state_db
            .enqueue_intent(&local, PendingIntentKind::Upload, fixture_now())
            .expect("enqueue");
        let mut at = fixture_now();
        for _ in 0..=tries {
            let Some(due) = upload_rows(&fixture, &local)
                .first()
                .map(|row| row.available_at)
            else {
                break;
            };
            at = at.max(due);
            run_due_intent_at(&mut fixture, at);
        }

        assert!(
            fixture.conflict_copies_of("doc").is_empty(),
            "{:?}",
            fixture.conflict_copies_of("doc")
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("doc.txt")).expect("the object"),
            b"a later edit"
        );
        assert_eq!(noted.uploads(), tries + 1);
        assert!(upload_rows(&fixture, &local).is_empty());
        assert!(
            upload_record(&fixture.state_db, &local).is_none(),
            "the outcome is recorded, and the record of the uploads goes"
        );
    }

    #[test]
    fn the_lost_first_upload_of_a_new_file_is_proved_and_the_next_save_goes_over_it() {
        // A new file: no index row. Its first upload lands and its
        // answer never comes. The record of the dispatch is the proof,
        // and the next save goes over the write that landed, with no
        // copy, whether an upload or a download looks first.
        for hashes_in_stat in [false, true] {
            for kind in [PendingIntentKind::Upload, PendingIntentKind::Download] {
                let (mut fixture, noted, local) = fixture_with_the_same_content_on_both_sides(None);
                noted
                    .hashes_in_stat
                    .store(hashes_in_stat, std::sync::atomic::Ordering::SeqCst);
                let object = fixture.cloud_root.join("doc.txt");
                std::fs::remove_file(&object).expect("a new file");
                noted
                    .answer_of_the_next_upload_lost
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Upload);
                fixture
                    .executor
                    .try_start(&mut fixture.app, intent, timestamp_ms(0));
                let report = fixture.run_to_quiescence(16);
                assert_eq!((report.completed, report.retried), (0, 1));
                assert_eq!(std::fs::read(&object).expect("landed"), b"our edit");
                assert!(fixture.state_db.sync_index(&local).expect("read").is_none());
                let retried = fixture
                    .state_db
                    .lease_next_ready(fixture_now() + Duration::from_secs(3_600))
                    .expect("lease")
                    .expect("the retried upload");
                fixture
                    .state_db
                    .complete_leased(retried.id)
                    .expect("a new start");

                std::fs::write(&local, b"a later edit").expect("the later save");
                run_intent_and_what_it_queued(&mut fixture, &local, kind);

                let case = format!("{kind:?}, hashes in the stat: {hashes_in_stat}");
                assert!(fixture.conflict_copies_of("doc").is_empty(), "{case}");
                assert_eq!(
                    std::fs::read(&object).expect("the object"),
                    b"a later edit",
                    "{case}"
                );
                assert_eq!(noted.uploads(), 2, "{case}");
                assert!(noted.writes().is_empty(), "{case}: no row, no base");
                assert_eq!(
                    indexed_hash(&fixture, &local),
                    hash_hex_of_bytes(b"a later edit")
                );
                assert!(upload_record(&fixture.state_db, &local).is_none(), "{case}");
            }
        }
    }

    /// A fixture with the new file `doc.txt` on this device, which holds
    /// "our edit", and nothing in the cloud.
    fn fixture_with_a_new_file() -> (Fixture, Noted, PathBuf, PathBuf) {
        let (fixture, noted, local) = fixture_with_the_same_content_on_both_sides(None);
        let object = fixture.cloud_root.join("doc.txt");
        std::fs::remove_file(&object).expect("a new file");
        (fixture, noted, local, object)
    }

    /// Queues an upload of `local` and runs it one time.
    fn run_a_new_upload(fixture: &mut Fixture, local: &Path) {
        fixture
            .state_db
            .enqueue_intent(local, PendingIntentKind::Upload, fixture_now())
            .expect("enqueue");
        run_due_intent_at(fixture, fixture_now());
    }

    /// Runs the upload of `local` that waits in the queue, when it is due.
    fn run_the_upload_that_waits(fixture: &mut Fixture, local: &Path) {
        let due = upload_rows(fixture, local)
            .first()
            .map(|row| row.available_at)
            .expect("an upload waits");
        run_due_intent_at(fixture, due.max(fixture_now()));
    }

    #[test]
    fn a_file_saved_between_its_hash_and_its_upload_gives_one_writer_no_copy() {
        // A program saves the file after the engine read its hash and
        // before the upload reads its bytes. The answer of that upload
        // never comes, and the program saves again before the next
        // try. An upload that lands the save in between leaves an
        // object that the record of the upload does not describe, and
        // the next look takes it for the write of another device.
        let (mut fixture, noted, local, object) = fixture_with_a_new_file();
        *noted.written_before_the_next_upload.lock().expect("noted") =
            Some((local.clone(), b"a save in between".to_vec()));
        noted
            .answer_of_the_next_upload_lost
            .store(true, std::sync::atomic::Ordering::SeqCst);

        run_a_new_upload(&mut fixture, &local);
        let landed_in_between = std::fs::read(&object).ok();
        let recorded_in_between = upload_record(&fixture.state_db, &local);
        let waiting = upload_rows(&fixture, &local);
        std::fs::write(&local, b"the last save").expect("the next save");
        run_the_upload_that_waits(&mut fixture, &local);

        assert!(
            fixture.conflict_copies_of("doc").is_empty(),
            "one writer gets no copy: {:?}",
            fixture.conflict_copies_of("doc")
        );
        assert_eq!(
            landed_in_between, None,
            "bytes that the engine did not plan to send must not land"
        );
        assert!(
            recorded_in_between.is_none(),
            "an upload that landed nothing leaves no try in the record"
        );
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].attempt_count, 0, "no attempt is spent");
        assert_eq!(std::fs::read(&local).expect("the file"), b"the last save");
        assert_eq!(
            std::fs::read(&object).expect("the object"),
            b"the last save"
        );
        assert_eq!(
            indexed_hash(&fixture, &local),
            hash_hex_of_bytes(b"the last save")
        );
        assert_eq!(noted.uploads(), 2);
        assert!(upload_rows(&fixture, &local).is_empty());
        assert!(upload_record(&fixture.state_db, &local).is_none());
    }

    #[test]
    fn an_upload_whose_file_changed_since_its_hash_asks_no_provider_and_spends_no_attempt() {
        // The look of the engine at the size and the time of the file,
        // before it asks the provider. The upload of "a later edit"
        // goes over an upload of this install that no row records, so
        // the engine reads the hash of the cloud object first, and the
        // program saves the file again at that moment.
        let (mut fixture, noted, local) = fixture_after_an_unrecorded_upload(b"a later edit");
        *noted.written_at_a_hash_request.lock().expect("noted") =
            Some((2, (local.clone(), b"a still later edit".to_vec())));

        run_a_new_upload(&mut fixture, &local);

        assert_eq!(
            noted.uploads(),
            0,
            "the provider is not asked for an upload that it would refuse"
        );
        let record = upload_record(&fixture.state_db, &local).expect("the upload that landed");
        assert_eq!(
            record.uploads,
            vec![(lost_op_id(), hash_hex_of_bytes(b"our edit"))],
            "the upload that did not go out is in no record"
        );
        let waiting = upload_rows(&fixture, &local);
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].attempt_count, 0, "no attempt is spent");
        assert!(
            waiting[0].last_error.as_deref().is_some_and(
                |reason| reason.starts_with(constants::engine::SOURCE_CHANGED_WAIT_PREFIX)
            ),
            "{:?}",
            waiting[0].last_error
        );

        // The file stays the same, and the upload that comes back goes
        // over the object with no copy.
        run_the_upload_that_waits(&mut fixture, &local);
        assert!(fixture.conflict_copies_of("doc").is_empty());
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("doc.txt")).expect("the object"),
            b"a still later edit"
        );
        assert_eq!(noted.uploads(), 1);
    }

    #[test]
    fn an_upload_that_the_cloud_stored_with_other_bytes_is_recorded_as_stored_and_sent_again() {
        // A provider commits only the planned bytes, so the hash that
        // it reports is the planned one. This is what the engine does
        // when it is not.
        let (mut fixture, noted, local, object) = fixture_with_a_new_file();
        *noted.the_next_upload_stores.lock().expect("noted") =
            Some((object.clone(), b"not the bytes".to_vec()));

        run_a_new_upload(&mut fixture, &local);

        let row = fixture
            .state_db
            .sync_index(&local)
            .expect("index")
            .expect("the row of what the cloud holds");
        assert_eq!(row.content_hash, hash_hex_of_bytes(b"not the bytes"));
        assert!(
            row.matches_remote(
                b"not the bytes".len() as u64,
                time_of_the_object(&fixture, "doc.txt")
            ),
            "the row holds the size and the time of what the cloud holds: {row:?}"
        );
        assert_eq!(
            row.local_modified_at, None,
            "no look at the size and the time takes the file for synced"
        );
        assert!(
            upload_record(&fixture.state_db, &local).is_none(),
            "the record proves nothing for an object that it does not describe"
        );
        let waiting = upload_rows(&fixture, &local);
        assert_eq!(waiting.len(), 1, "the file is sent again");
        assert_eq!(
            waiting[0].attempt_count, 1,
            "as after a failure of the cloud"
        );

        // The next plan reads the file, finds the object as the row
        // holds it, and sends the file over it: no copy for one writer.
        run_the_upload_that_waits(&mut fixture, &local);
        assert!(fixture.conflict_copies_of("doc").is_empty());
        assert_eq!(std::fs::read(&object).expect("the object"), b"our edit");
        assert_eq!(std::fs::read(&local).expect("the file"), b"our edit");
        let row = fixture
            .state_db
            .sync_index(&local)
            .expect("index")
            .expect("a row");
        assert_eq!(row.content_hash, hash_hex_of_bytes(b"our edit"));
        assert!(row.local_modified_at.is_some());
        assert_eq!(noted.uploads(), 2);
        assert!(upload_rows(&fixture, &local).is_empty());
    }

    #[test]
    fn the_uploads_of_a_new_file_that_no_run_recorded_are_told_to_the_provider() {
        // A daemon stopped in the tick of the first upload of a file,
        // two times. The path has no row, and the record holds both
        // uploads. The cloud object under the path carries the tag of
        // another device: on a backend where two objects can have one
        // name, the object of this device can be next to it. So the
        // provider hears of each upload, whatever the path holds.
        let earlier_op_id = format!("{}6-a0-t1", own_op_id_prefix("testdev", "default"));
        for kind in [PendingIntentKind::Upload, PendingIntentKind::Download] {
            let (mut fixture, noted, local) =
                fixture_with_the_same_content_on_both_sides(Some("otherdev-pffffffff-op3-a0-t1"));
            record_the_upload(
                &mut fixture,
                &local,
                &earlier_op_id,
                b"an earlier save",
                timestamp_ms(1),
            );
            record_the_upload(
                &mut fixture,
                &local,
                &lost_op_id(),
                b"our edit",
                timestamp_ms(2),
            );

            run_intent_and_what_it_queued(&mut fixture, &local, kind);

            let mut told = noted.creates();
            told.sort();
            let mut expected = vec![
                [
                    "doc.txt".to_string(),
                    hash_hex_of_bytes(b"an earlier save"),
                    earlier_op_id.clone(),
                ],
                [
                    "doc.txt".to_string(),
                    hash_hex_of_bytes(b"our edit"),
                    lost_op_id(),
                ],
            ];
            expected.sort();
            assert_eq!(told, expected, "{kind:?}: each upload one time");
            assert!(noted.writes().is_empty(), "{kind:?}: no row, no base");
            assert_eq!(noted.uploads(), 0, "{kind:?}: the cloud holds the bytes");
            assert_eq!(
                indexed_hash(&fixture, &local),
                hash_hex_of_bytes(b"our edit")
            );
            assert!(
                upload_record(&fixture.state_db, &local).is_none(),
                "{kind:?}: the record goes with the row"
            );

            // The row records the path: the next look tells nothing.
            run_intent_and_what_it_queued(&mut fixture, &local, kind);
            assert_eq!(noted.creates().len(), 2, "{kind:?}");
        }
    }

    #[test]
    fn a_path_with_a_row_or_with_no_record_gives_no_note_of_a_create() {
        // With a row, the upload was no create: the note of a write
        // covers it. With no record, this device sent nothing.
        let (mut fixture, noted, local) = fixture_after_an_unrecorded_upload(b"a later edit");
        run_intent_and_what_it_queued(&mut fixture, &local, PendingIntentKind::Upload);
        assert!(noted.creates().is_empty());
        assert_eq!(noted.writes().len(), 1);

        let (mut fixture, noted, local) =
            fixture_with_the_same_content_on_both_sides(Some("otherdev-pffffffff-op3-a0-t1"));
        run_intent_and_what_it_queued(&mut fixture, &local, PendingIntentKind::Upload);
        assert!(noted.creates().is_empty());
    }

    /// The scripted transport of the Google Drive tests, and a program
    /// that saves a file while one request is on its way.
    #[derive(Default)]
    struct DriveScript {
        answers: vapor_providers::http::ScriptedHttpTransport,
        saved_at_a_request: std::sync::Mutex<Option<(usize, InPlaceWrite)>>,
    }

    impl vapor_providers::http::HttpTransport for DriveScript {
        fn execute(
            &self,
            request: vapor_providers::http::HttpRequest,
        ) -> Result<vapor_providers::http::HttpResponse, vapor_providers::http::HttpTransportError>
        {
            let number = self.answers.recorded_requests().len() + 1;
            let mut save = self.saved_at_a_request.lock().expect("script");
            if save.as_ref().is_some_and(|(at, _)| *at == number)
                && let Some((_, write)) = save.take()
            {
                write_in_place(write);
            }
            drop(save);
            self.answers.execute(request)
        }
    }

    impl DriveScript {
        fn answer(&self, body: impl Into<Vec<u8>>) {
            self.answers.push_response(200, body);
        }

        /// The method and the address of each request from the
        /// `from`-th on.
        fn requests_from(&self, from: usize) -> Vec<String> {
            self.answers
                .recorded_requests()
                .iter()
                .skip(from)
                .map(|request| format!("{} {}", request.method, request.url))
                .collect()
        }
    }

    /// A fixture on the Google Drive provider, which talks to a
    /// scripted transport: each request gets the next answer that the
    /// test gave. The cloud root is the folder `root-folder`.
    fn drive_fixture() -> (Fixture, Arc<DriveScript>) {
        let script = Arc::new(DriveScript::default());
        let config = vapor_providers::gdrive::GdriveConfig {
            client_id: "client".to_string(),
            client_secret: None,
            profile_id: "default".to_string(),
        };
        let secrets = vapor_platform::InMemorySecretStore::new();
        vapor_platform::SecretStore::set(
            &secrets,
            &config.token_secret_name(),
            &format!(
                r#"{{"accessToken":"ya29.test","refreshToken":"1//rt","expiresAtMs":{}}}"#,
                u64::MAX / 2
            ),
        )
        .expect("the tokens");
        let provider =
            vapor_providers::GoogleDriveProvider::new(config, Arc::new(secrets), script.clone());
        script.answer(
            r#"{"files":[{"id":"root-folder","name":"Vapor","mimeType":"application/vnd.google-apps.folder"}]}"#,
        );
        vapor_providers::Provider::ensure_cloud_root(&provider, "/Vapor").expect("the cloud root");
        (Fixture::with_provider(move |_| Box::new(provider)), script)
    }

    const NO_DRIVE_FILE: &str = r#"{"files":[]}"#;

    /// A file named `n.txt` in the cloud root, as a listing of Google
    /// Drive shows it.
    fn drive_file(id: &str, content: &[u8], op_id: &str, made: SystemTime) -> String {
        let made = vapor_platform::time::utc_time(made);
        format!(
            r#"{{"id":"{id}","name":"n.txt","mimeType":"text/plain","size":"{}","md5Checksum":"{}",
                "parents":["root-folder"],"appProperties":{{"vaporOpId":"{op_id}"}},
                "createdTime":"{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z"}}"#,
            content.len(),
            vapor_providers::gdrive::md5_hex_of_bytes(content),
            made.year,
            made.month,
            made.day,
            made.hour,
            made.minute,
            made.second
        )
    }

    fn drive_listing(files: &[String]) -> String {
        format!(r#"{{"files":[{}]}}"#, files.join(","))
    }

    fn holds(bytes: &[u8], part: &[u8]) -> bool {
        bytes.windows(part.len()).any(|window| window == part)
    }

    #[test]
    fn a_drive_upload_of_a_file_saved_after_its_hash_sends_no_byte_and_goes_again() {
        let (mut fixture, script) = drive_fixture();
        let local = fixture.local_root.join("note.txt");
        std::fs::write(&local, b"the planned bytes").expect("the file");
        let last_save = b"another save, and a longer one";
        // The planner finds the name free, and so does the upload. A
        // program saves the file while that second answer is on its
        // way: after the engine read the hash and looked at the file
        // again, and before the upload reads a byte.
        script.answer(NO_DRIVE_FILE);
        script.answer(NO_DRIVE_FILE);
        *script.saved_at_a_request.lock().expect("script") =
            Some((3, (local.clone(), last_save.to_vec())));

        run_a_new_upload(&mut fixture, &local);

        let sent = script.answers.recorded_requests();
        assert_eq!(sent.len(), 3, "{:#?}", script.requests_from(0));
        assert!(
            sent.iter().all(|request| request.method == "GET"),
            "no request carries a byte of the file: {:#?}",
            script.requests_from(0)
        );
        let waiting = upload_rows(&fixture, &local);
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].attempt_count, 0, "no attempt is spent");
        assert!(
            waiting[0].last_error.as_deref().is_some_and(
                |reason| reason.starts_with(constants::engine::SOURCE_CHANGED_WAIT_PREFIX)
            ),
            "{:?}",
            waiting[0].last_error
        );
        assert!(
            upload_record(&fixture.state_db, &local).is_none(),
            "an upload that sent nothing leaves no try in the record"
        );

        // The file stays the same now. The next plan reads it again,
        // and the upload carries the bytes of the last save only.
        script.answer(NO_DRIVE_FILE);
        script.answer(NO_DRIVE_FILE);
        script.answer(format!(
            r#"{{"id":"note-id","md5Checksum":"{}"}}"#,
            vapor_providers::gdrive::md5_hex_of_bytes(last_save)
        ));
        run_the_upload_that_waits(&mut fixture, &local);

        let sent = script.answers.recorded_requests();
        assert_eq!(sent.len(), 6, "{:#?}", script.requests_from(3));
        let upload = sent.last().expect("the upload");
        assert_eq!(upload.method, "POST");
        assert!(holds(&upload.body, last_save));
        assert!(!holds(&upload.body, b"the planned bytes"));
        assert_eq!(
            indexed_hash(&fixture, &local),
            vapor_providers::gdrive::md5_hex_of_bytes(last_save)
        );
        assert!(upload_rows(&fixture, &local).is_empty());
    }

    #[test]
    fn a_drive_create_whose_record_a_kill_lost_is_told_at_the_look_and_checked_at_the_next_poll() {
        // Two devices made `n.txt` at one moment, and Google Drive
        // holds an object for each. The daemon of this device was
        // killed in the tick of its create: the record of its upload
        // is in the database, the index has no row, and the provider
        // kept no check of the new name.
        let (mut fixture, script) = drive_fixture();
        let local = fixture.local_root.join("n.txt");
        std::fs::write(&local, b"same bytes").expect("the file");
        let content_md5 = vapor_providers::gdrive::md5_hex_of_bytes(b"same bytes");
        record_upload(
            &mut fixture.state_db,
            &local,
            &lost_op_id(),
            &content_md5,
            timestamp_ms(1),
        )
        .expect("the record of the upload");
        let now = SystemTime::now();
        let own = drive_file(
            "x-own",
            b"same bytes",
            &lost_op_id(),
            now - Duration::from_secs(60),
        );
        let theirs = drive_file(
            "a-theirs",
            b"same bytes",
            "otherdev-pffffffff-op3-a0-t1",
            now - Duration::from_secs(120),
        );
        let both = drive_listing(&[own.clone(), theirs.clone()]);

        // The start finds a file with no row and looks at its path. The
        // planner reads the name, and then the object that keeps it,
        // which is the one that Drive made first. The look before the
        // upload reads that object again.
        for answer in [&both, &theirs, &theirs] {
            script.answer(answer.clone());
        }
        run_a_new_upload(&mut fixture, &local);

        assert_eq!(
            script.requests_from(1).len(),
            3,
            "{:#?}",
            script.requests_from(1)
        );
        assert!(
            script
                .answers
                .recorded_requests()
                .iter()
                .all(|request| request.method == "GET"),
            "the cloud holds the bytes, so nothing is sent: {:#?}",
            script.requests_from(1)
        );
        assert_eq!(indexed_hash(&fixture, &local), content_md5);
        assert!(upload_record(&fixture.state_db, &local).is_none());
        let owed = fixture.app.provider().take_follow_up_changes();
        let [vapor_providers::FollowUpChange::Started(record)] = owed.as_slice() else {
            panic!("the engine tells of the create, and the provider owes its check: {owed:?}");
        };
        assert!(record.contains(&lost_op_id()), "{record}");
        assert!(
            !record.contains("ya29") && !record.contains("1//rt"),
            "no token in what the daemon stores: {record}"
        );

        // The next poll of the feed runs the check: it reads the name,
        // puts the later object in the trash, which is the one of this
        // device, and reads the name again.
        let before = script.answers.recorded_requests().len();
        script.answer(both);
        script.answer(own.replace(
            r#""appProperties":{"#,
            r#""trashed":true,"appProperties":{"vaporTwin":"a-theirs","#,
        ));
        script.answer(drive_listing(&[theirs]));
        script.answer(r#"{"newStartPageToken":"next","changes":[]}"#);
        let poll = fixture
            .app
            .provider()
            .poll_changes(Some("token"), 100)
            .expect("the poll");

        let sent = script.answers.recorded_requests().split_off(before);
        assert_eq!(sent.len(), 4, "{:#?}", script.requests_from(before));
        assert_eq!(sent[1].method, "PATCH");
        assert!(sent[1].url.contains("/files/x-own?"), "{}", sent[1].url);
        let patch: serde_json::Value = serde_json::from_slice(&sent[1].body).expect("a JSON body");
        assert_eq!(patch["trashed"], true, "{patch}");
        let vapor_providers::ChangesPoll::Page(page) = poll else {
            panic!("expected a page, got {poll:?}");
        };
        assert_eq!(
            page.changes
                .iter()
                .map(|change| change.path.as_str())
                .collect::<Vec<_>>(),
            [""],
            "the engine looks at the name again, in the folder that holds it"
        );
        // The provider learned the id of its object, so its record
        // changed on the way. None is left for the daemon to keep.
        let mut kept = vec![record.clone()];
        for change in fixture.app.provider().take_follow_up_changes() {
            match change {
                vapor_providers::FollowUpChange::Started(record) => kept.push(record),
                vapor_providers::FollowUpChange::Finished(record) => {
                    kept.retain(|held| held != &record);
                }
            }
        }
        assert!(kept.is_empty(), "the check ended: {kept:?}");
    }

    #[test]
    fn an_unrecorded_upload_in_a_folder_renamed_before_the_next_start_is_proved_at_its_new_path() {
        // The upload of photos/doc.txt landed with no recorded outcome.
        // Before the next start the folder got another name, here and
        // in the cloud, and its rows moved with it. The record moved
        // too, so the save of the file at its new path goes over the
        // write that landed, with no copy.
        let (mut fixture, noted, root_file) =
            fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
        std::fs::remove_file(&root_file).expect("local");
        std::fs::remove_file(fixture.cloud_root.join("doc.txt")).expect("remote");
        let (old, new) = (
            fixture.local_root.join("photos/doc.txt"),
            fixture.local_root.join("Archive/doc.txt"),
        );
        seed_synced_index(&mut fixture, &old, b"base");
        record_the_upload(
            &mut fixture,
            &old,
            &lost_op_id(),
            b"our edit",
            timestamp_ms(1),
        );
        std::fs::create_dir_all(new.parent().expect("folder")).expect("local folder");
        std::fs::write(&new, b"a later edit").expect("the later save");
        let object = fixture.cloud_root.join("Archive/doc.txt");
        std::fs::create_dir_all(object.parent().expect("folder")).expect("cloud folder");
        std::fs::write(&object, b"our edit").expect("the write that landed");
        fixture
            .tags
            .write_op_id(&object, &lost_op_id())
            .expect("its tag");
        fixture
            .state_db
            .rekey_sync_index_under(
                &fixture.local_root.join("photos"),
                &fixture.local_root.join("Archive"),
            )
            .expect("the rows move");

        run_intent_and_what_it_queued(&mut fixture, &new, PendingIntentKind::Upload);

        assert!(fixture.conflict_copies_of("doc").is_empty());
        assert_eq!(std::fs::read(&object).expect("the object"), b"a later edit");
        assert_eq!(noted.uploads(), 1);
        assert!(upload_record(&fixture.state_db, &new).is_none());
    }

    #[test]
    fn the_old_content_put_back_after_an_unrecorded_upload_goes_up_and_nothing_comes_down() {
        // After the upload of "our edit" landed, the user put the content
        // of the last sync back. That save is the newest one.
        for kind in [PendingIntentKind::Upload, PendingIntentKind::Download] {
            let (mut fixture, noted, local) = fixture_after_an_unrecorded_upload(b"base");

            run_intent_and_what_it_queued(&mut fixture, &local, kind);

            assert!(fixture.conflict_copies_of("doc").is_empty(), "{kind:?}");
            assert_eq!(
                std::fs::read(&local).expect("the file"),
                b"base",
                "{kind:?}: nothing came down"
            );
            assert_eq!(
                std::fs::read(fixture.cloud_root.join("doc.txt")).expect("the object"),
                b"base",
                "{kind:?}"
            );
            assert_eq!(noted.uploads(), 1, "{kind:?}");
        }
    }

    /// How the object that a second writer left came to be.
    #[derive(Clone, Copy, Debug)]
    enum SecondWriter {
        /// Another device wrote after the upload of this one: its tag
        /// replaced the tag of this device.
        AnotherDevice,
        /// A program that keeps the tag wrote other bytes.
        AProgramThatKeepsTheTag,
        /// No record says that this install sent the upload: a kill
        /// before the tick of its dispatch was saved, an older build.
        NoRecord,
        /// Neither an index row nor a record: a state database that was
        /// set aside.
        NoIndexRow,
        /// A program moved the object of another file of this install
        /// here, and its tag came with it.
        AnotherPath,
        /// An older object came back with its tag (a restore), after the
        /// index row recorded a later sync.
        AnOlderObjectCameBack,
    }

    #[test]
    fn a_second_writer_after_an_unrecorded_upload_keeps_both_versions() {
        let their_tag = format!("{}9-a0-t1", own_op_id_prefix("otherdev", "default"));
        for writer in [
            SecondWriter::AnotherDevice,
            SecondWriter::AProgramThatKeepsTheTag,
            SecondWriter::NoRecord,
            SecondWriter::NoIndexRow,
            SecondWriter::AnotherPath,
            SecondWriter::AnOlderObjectCameBack,
        ] {
            for hashes_in_stat in [false, true] {
                for kind in [PendingIntentKind::Upload, PendingIntentKind::Download] {
                    let in_the_cloud: &[u8] = match writer {
                        SecondWriter::AnotherDevice | SecondWriter::AProgramThatKeepsTheTag => {
                            b"their edit"
                        }
                        _ => b"our edit",
                    };
                    let tag = match writer {
                        SecondWriter::AnotherDevice => their_tag.clone(),
                        _ => lost_op_id(),
                    };
                    let (mut fixture, noted, local) =
                        fixture_with_the_same_content_on_both_sides(Some(&tag));
                    noted
                        .hashes_in_stat
                        .store(hashes_in_stat, std::sync::atomic::Ordering::SeqCst);
                    let object = fixture.cloud_root.join("doc.txt");
                    std::fs::write(&object, in_the_cloud).expect("the cloud content");
                    let row_written_at = match writer {
                        SecondWriter::AnOlderObjectCameBack => timestamp_ms(10),
                        _ => timestamp_ms(0),
                    };
                    if !matches!(writer, SecondWriter::NoIndexRow) {
                        fixture
                            .state_db
                            .set_sync_index(
                                &local,
                                &hash_hex_of_bytes(b"base"),
                                4,
                                None,
                                None,
                                "op-mine",
                                row_written_at,
                            )
                            .expect("seed index");
                    }
                    match writer {
                        SecondWriter::NoRecord | SecondWriter::NoIndexRow => {}
                        SecondWriter::AnotherPath => record_the_upload(
                            &mut fixture,
                            &local.with_file_name("other.txt"),
                            &lost_op_id(),
                            b"our edit",
                            timestamp_ms(1),
                        ),
                        _ => record_the_upload(
                            &mut fixture,
                            &local,
                            &lost_op_id(),
                            b"our edit",
                            timestamp_ms(1),
                        ),
                    }
                    std::fs::write(&local, b"a later edit").expect("the later save");

                    run_intent_and_what_it_queued(&mut fixture, &local, kind);

                    let case =
                        format!("{writer:?}, {kind:?}, hashes in the stat: {hashes_in_stat}");
                    let mut both = vec![b"a later edit".to_vec(), in_the_cloud.to_vec()];
                    both.sort();
                    assert_eq!(
                        versions_on_the_device(&fixture, &local),
                        both,
                        "{case}: both versions are kept"
                    );
                    assert_eq!(
                        std::fs::read(&object).expect("the object"),
                        in_the_cloud,
                        "{case}: what the cloud holds is not replaced"
                    );
                }
            }
        }
    }

    #[test]
    fn a_tag_that_landed_without_its_content_proves_nothing() {
        // A provider wrote the tag of an upload in a step of its own and
        // stopped before the content: the object carries the recorded
        // op-id and still holds the content of the last sync. It is no
        // upload of this install, and no other writer either: the save
        // goes up over it, guarded by its hash, with no copy.
        for kind in [PendingIntentKind::Upload, PendingIntentKind::Download] {
            let (mut fixture, noted, local) = fixture_after_an_unrecorded_upload(b"a later edit");
            std::fs::write(fixture.cloud_root.join("doc.txt"), b"base").expect("old content");

            run_intent_and_what_it_queued(&mut fixture, &local, kind);

            assert!(fixture.conflict_copies_of("doc").is_empty(), "{kind:?}");
            assert_eq!(
                std::fs::read(fixture.cloud_root.join("doc.txt")).expect("the object"),
                b"a later edit",
                "{kind:?}"
            );
            assert!(noted.writes().is_empty(), "{kind:?}: nothing was replaced");
        }
    }

    #[test]
    fn a_deletion_after_an_unrecorded_upload_of_this_install_reaches_the_cloud() {
        // A save went up, the daemon stopped before it stored the
        // outcome, and the user deleted the file. The object holds what
        // the record says that upload sent: the deletion is of this
        // content, and goes to the cloud as every deletion does. With
        // no index row, the save was the first one of the file.
        for with_a_row in [true, false] {
            let (mut fixture, _noted, local) =
                fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
            if with_a_row {
                seed_synced_index(&mut fixture, &local, b"base");
            }
            record_the_upload(
                &mut fixture,
                &local,
                &lost_op_id(),
                b"our edit",
                timestamp_ms(1),
            );
            std::fs::remove_file(&local).expect("the user deletes the file");

            run_intent_and_what_it_queued(&mut fixture, &local, PendingIntentKind::Delete);

            let case = format!("an index row: {with_a_row}");
            assert!(!local.exists(), "{case}: the file stays deleted");
            assert!(
                !fixture.cloud_root.join("doc.txt").exists(),
                "{case}: the deletion reaches the cloud"
            );
            assert!(fixture.conflict_copies_of("doc").is_empty(), "{case}");
            assert!(
                fixture
                    .state_db
                    .sync_index(&local)
                    .expect("index")
                    .is_none(),
                "{case}"
            );
            assert!(upload_record(&fixture.state_db, &local).is_none(), "{case}");
        }
    }

    #[test]
    fn a_deletion_with_only_the_record_of_an_upload_waits_for_an_atomic_save() {
        // The first save of the file went up, and the daemon stopped
        // before it stored the outcome: no index row, only the record
        // of the upload. A program then saves the file again: it
        // removes the file and writes the new one. The deletion comes
        // while the events of that save are in their quiet window.
        let (mut fixture, _noted, local) =
            fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
        record_the_upload(
            &mut fixture,
            &local,
            &lost_op_id(),
            b"our edit",
            timestamp_ms(1),
        );
        std::fs::remove_file(&local).expect("the program removes the file");
        fixture.local_changes_pending = true;
        fixture
            .state_db
            .enqueue_intent(&local, PendingIntentKind::Delete, timestamp_ms(0))
            .expect("enqueue");
        let intent = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("the deletion");
        assert_eq!(intent.tries(), 0, "its first planning");
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);
        assert_eq!(
            (report.completed, report.retried),
            (0, 1),
            "the deletion waits"
        );
        let cloud = fixture.cloud_root.join("doc.txt");
        assert!(cloud.exists(), "the new file may still come");

        // The new file lands, and the deletion that waited keeps the
        // cloud object for the upload of the new file.
        std::fs::write(&local, b"the new save").expect("the program writes the new file");
        fixture.local_changes_pending = false;
        let later =
            fixture_now() + Duration::from_secs(2 * constants::engine::MOVE_SETTLE_DELAY_SECONDS);
        let intent = fixture
            .state_db
            .lease_next_ready(later)
            .expect("lease")
            .expect("the deletion that waited");
        assert_eq!(intent.kind, PendingIntentKind::Delete);
        assert_eq!(
            fixture.executor.try_start(&mut fixture.app, intent, later),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(8);
        assert_eq!((report.completed, report.failed), (1, 0));
        assert_eq!(
            std::fs::read(&cloud).ok().as_deref(),
            Some(&b"our edit"[..]),
            "the cloud object stays"
        );
    }

    #[test]
    fn a_late_download_after_an_unrecorded_upload_of_a_file_removed_here_brings_nothing() {
        // A save went up, the daemon stopped before it stored the
        // outcome, and the user removed the file. A change of the feed
        // for that upload asks for a download. The object holds what the
        // record says that upload sent: nothing comes down, and a scan
        // of the folder decides the removal.
        for hashes_in_stat in [false, true] {
            for with_a_row in [true, false] {
                let case =
                    format!("hashes in the stat: {hashes_in_stat}, an index row: {with_a_row}");
                let (mut fixture, noted, local) =
                    fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
                noted
                    .hashes_in_stat
                    .store(hashes_in_stat, std::sync::atomic::Ordering::SeqCst);
                if with_a_row {
                    seed_synced_index(&mut fixture, &local, b"base");
                }
                record_the_upload(
                    &mut fixture,
                    &local,
                    &lost_op_id(),
                    b"our edit",
                    timestamp_ms(1),
                );
                std::fs::remove_file(&local).expect("the user removes the file");

                run_intent(&mut fixture, &local, PendingIntentKind::Download);

                assert!(
                    !local.exists(),
                    "{case}: the download brought the file back"
                );
                assert!(
                    fixture.cloud_root.join("doc.txt").exists(),
                    "{case}: a download deletes nothing"
                );
                assert_eq!(
                    queued_kinds(&fixture),
                    the_scan_of_the_root_and(&fixture, false),
                    "{case}: a scan of the folder decides the removal"
                );
                assert!(fixture.conflict_copies_of("doc").is_empty(), "{case}");
            }
        }
    }

    #[test]
    fn a_hash_that_cannot_be_read_now_keeps_a_deletion_waiting() {
        // The hash of the object says whether the deletion is of the
        // content that this device saw. A read that fails for now says
        // nothing: the deletion tries again, nothing comes down, and
        // the index row and the record of the upload stay.
        let (mut fixture, noted, local) =
            fixture_with_the_same_content_on_both_sides(Some(&lost_op_id()));
        seed_synced_index(&mut fixture, &local, b"base");
        record_the_upload(
            &mut fixture,
            &local,
            &lost_op_id(),
            b"our edit",
            timestamp_ms(1),
        );
        std::fs::remove_file(&local).expect("the user deletes the file");
        noted
            .hash_reads_fail
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        assert_eq!(fixture.run_to_quiescence(32).retried, 1);
        assert!(fixture.cloud_root.join("doc.txt").exists());
        assert!(!local.exists(), "nothing comes down");
        assert!(
            fixture
                .state_db
                .sync_index(&local)
                .expect("index")
                .is_some()
        );
        assert!(upload_record(&fixture.state_db, &local).is_some());
    }

    #[test]
    fn a_deletion_keeps_a_cloud_file_that_is_not_what_an_unrecorded_upload_sent() {
        let their_tag = format!("{}9-a0-t1", own_op_id_prefix("otherdev", "default"));
        for writer in [
            SecondWriter::AnotherDevice,
            SecondWriter::AProgramThatKeepsTheTag,
            SecondWriter::NoRecord,
            SecondWriter::AnotherPath,
            SecondWriter::AnOlderObjectCameBack,
        ] {
            for with_a_row in [true, false] {
                if matches!(writer, SecondWriter::AnOlderObjectCameBack) && !with_a_row {
                    continue;
                }
                let in_the_cloud: &[u8] = match writer {
                    SecondWriter::AnotherDevice | SecondWriter::AProgramThatKeepsTheTag => {
                        b"their edit"
                    }
                    _ => b"our edit",
                };
                let tag = match writer {
                    SecondWriter::AnotherDevice => their_tag.clone(),
                    _ => lost_op_id(),
                };
                let (mut fixture, _noted, local) =
                    fixture_with_the_same_content_on_both_sides(Some(&tag));
                let object = fixture.cloud_root.join("doc.txt");
                std::fs::write(&object, in_the_cloud).expect("the cloud content");
                if with_a_row {
                    let row_written_at = match writer {
                        SecondWriter::AnOlderObjectCameBack => timestamp_ms(10),
                        _ => timestamp_ms(0),
                    };
                    fixture
                        .state_db
                        .set_sync_index(
                            &local,
                            &hash_hex_of_bytes(b"base"),
                            4,
                            None,
                            None,
                            "op-mine",
                            row_written_at,
                        )
                        .expect("seed index");
                }
                match writer {
                    SecondWriter::NoRecord => {}
                    SecondWriter::AnotherPath => record_the_upload(
                        &mut fixture,
                        &local.with_file_name("other.txt"),
                        &lost_op_id(),
                        b"our edit",
                        timestamp_ms(1),
                    ),
                    _ => record_the_upload(
                        &mut fixture,
                        &local,
                        &lost_op_id(),
                        b"our edit",
                        timestamp_ms(1),
                    ),
                }
                std::fs::remove_file(&local).expect("the user deletes the file");

                run_intent_and_what_it_queued(&mut fixture, &local, PendingIntentKind::Delete);

                let case = format!("{writer:?}, an index row: {with_a_row}");
                assert_eq!(
                    std::fs::read(&object).expect("the object"),
                    in_the_cloud,
                    "{case}: the cloud file stays"
                );
                assert_eq!(
                    std::fs::read(&local).expect("the file"),
                    in_the_cloud,
                    "{case}: and comes back to the device"
                );
            }
        }
    }

    #[test]
    fn uploads_recorded_before_the_row_do_not_come_back_with_a_later_upload() {
        // A row written after the record (a rename moved it here, a
        // removal of the record failed) makes the uploads of the record
        // stale. The next upload of the path keeps only itself, so its
        // time is no new time for the stale ones.
        let (mut fixture, _noted, local) = fixture_with_the_same_content_on_both_sides(None);
        record_the_upload(
            &mut fixture,
            &local,
            &lost_op_id(),
            b"our edit",
            timestamp_ms(1),
        );
        fixture
            .state_db
            .set_sync_index(
                &local,
                &hash_hex_of_bytes(b"base"),
                4,
                None,
                None,
                "op-mine",
                timestamp_ms(5),
            )
            .expect("a row written after the record");
        record_the_upload(
            &mut fixture,
            &local,
            "op-later",
            b"a later edit",
            timestamp_ms(6),
        );

        let uploads = upload_record(&fixture.state_db, &local)
            .expect("a record")
            .uploads;
        assert_eq!(
            uploads,
            vec![("op-later".to_string(), hash_hex_of_bytes(b"a later edit"))]
        );
        let row = fixture
            .state_db
            .sync_index(&local)
            .expect("read")
            .expect("a row");
        assert!(
            !holds_an_unrecorded_upload_of_this_install(
                &fixture.state_db,
                &local,
                Some(&row),
                Some(&lost_op_id()),
                &hash_hex_of_bytes(b"our edit"),
            ),
            "the object of the stale upload proves nothing"
        );
    }

    #[test]
    fn a_profile_that_takes_another_folder_forgets_the_records_of_its_uploads() {
        let (mut fixture, _noted, local) = fixture_with_the_same_content_on_both_sides(None);
        record_the_upload(
            &mut fixture,
            &local,
            &lost_op_id(),
            b"lost",
            timestamp_ms(1),
        );
        fixture.state_db.forget_the_sync_index().expect("forget");
        assert!(upload_record(&fixture.state_db, &local).is_none());
    }

    #[test]
    fn a_path_with_a_line_break_gets_no_record() {
        let (mut fixture, _noted, _local) = fixture_with_the_same_content_on_both_sides(None);
        let path = fixture.local_root.join("two\nlines.txt");
        record_the_upload(
            &mut fixture,
            &path,
            &lost_op_id(),
            b"bytes",
            timestamp_ms(1),
        );
        assert!(upload_record(&fixture.state_db, &path).is_none());
        assert_eq!(
            fixture
                .state_db
                .count_states_with_prefix(constants::state::UPLOAD_RECORD_KEY_PREFIX)
                .expect("count"),
            0,
            "no entry is written for it"
        );
    }

    #[test]
    fn a_writer_between_the_check_and_the_overwrite_is_not_replaced() {
        // The planner found the upload of this install in the cloud.
        // Another program writes the object in place, keeping its tag,
        // just before the newer save goes over it: the guard catches
        // it, and both versions are kept.
        let (mut fixture, noted, local) = fixture_after_an_unrecorded_upload(b"a later edit");
        let object = fixture.cloud_root.join("doc.txt");
        *noted.written_before_the_next_upload.lock().expect("noted") =
            Some((object.clone(), b"their late edit".to_vec()));

        run_intent_and_what_it_queued(&mut fixture, &local, PendingIntentKind::Upload);

        assert_eq!(
            noted.uploads(),
            2,
            "the overwrite, and the upload of the copy"
        );
        let mut both = vec![b"a later edit".to_vec(), b"their late edit".to_vec()];
        both.sort();
        assert_eq!(versions_on_the_device(&fixture, &local), both);
        assert_eq!(
            std::fs::read(&object).expect("the object"),
            b"their late edit"
        );
    }

    #[test]
    fn an_upload_whose_answer_was_lost_is_proved_by_its_record_and_the_next_save_goes_over_it() {
        // The upload lands and its answer never comes, as when the
        // daemon stops between the commit and its record. The record
        // that the dispatch wrote stays, and so does the index row of
        // the save before. The user saves again, and the upload of that
        // save sends it over the write that landed, with no copy.
        let (mut fixture, noted, local) =
            fixture_with_the_same_content_on_both_sides(Some("op-mine"));
        seed_synced_index(&mut fixture, &local, b"our edit");
        std::fs::write(&local, b"a first save").expect("save");
        noted
            .answer_of_the_next_upload_lost
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(16);
        assert_eq!((report.completed, report.retried), (0, 1));
        let object = fixture.cloud_root.join("doc.txt");
        assert_eq!(std::fs::read(&object).expect("landed"), b"a first save");
        let tag = fixture.tags.read_op_id(&object).expect("its tag");
        let uploads = upload_record(&fixture.state_db, &local)
            .expect("the record stays")
            .uploads;
        assert_eq!(uploads, vec![(tag, hash_hex_of_bytes(b"a first save"))]);
        assert_eq!(
            indexed_hash(&fixture, &local),
            hash_hex_of_bytes(b"our edit")
        );

        std::fs::write(&local, b"a second save").expect("save again");
        let retried = fixture
            .state_db
            .lease_next_ready(fixture_now() + Duration::from_secs(3_600))
            .expect("lease")
            .expect("the retried upload");
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, retried, timestamp_ms(0)),
            StartDecision::Started
        );
        assert_eq!(fixture.run_to_quiescence(16).completed, 1);

        assert!(fixture.conflict_copies_of("doc").is_empty());
        assert_eq!(std::fs::read(&object).expect("object"), b"a second save");
        assert_eq!(noted.uploads(), 2);
        assert!(upload_record(&fixture.state_db, &local).is_none());
    }

    #[test]
    fn the_record_of_an_upload_leaves_with_the_next_outcome_of_its_path() {
        // A record whose upload never had an outcome (a kill) stays
        // until its path gets one: a transfer, or a deletion.
        let (mut fixture, _noted, local) = fixture_with_the_same_content_on_both_sides(None);
        seed_synced_index(&mut fixture, &local, b"base");
        record_the_upload(
            &mut fixture,
            &local,
            &lost_op_id(),
            b"lost",
            timestamp_ms(1),
        );
        run_intent(&mut fixture, &local, PendingIntentKind::Upload);
        assert!(
            upload_record(&fixture.state_db, &local).is_none(),
            "an upload"
        );

        record_the_upload(
            &mut fixture,
            &local,
            &lost_op_id(),
            b"lost",
            timestamp_ms(1),
        );
        std::fs::remove_file(&local).expect("remove");
        run_intent(&mut fixture, &local, PendingIntentKind::Delete);
        assert!(!fixture.cloud_root.join("doc.txt").exists());
        assert!(
            upload_record(&fixture.state_db, &local).is_none(),
            "a deletion"
        );

        // An entry keeps a few uploads of its path, newest first.
        for number in 0..6 {
            record_the_upload(
                &mut fixture,
                &local,
                &format!("op-{number}"),
                b"x",
                timestamp_ms(2),
            );
        }
        let uploads = upload_record(&fixture.state_db, &local)
            .expect("a record")
            .uploads;
        let op_ids: Vec<&str> = uploads.iter().map(|(op_id, _)| op_id.as_str()).collect();
        assert_eq!(op_ids, ["op-5", "op-4", "op-3", "op-2"]);
    }

    /// The time that the cloud object at `name` has.
    fn time_of_the_object(fixture: &Fixture, name: &str) -> SystemTime {
        std::fs::metadata(fixture.cloud_root.join(name))
            .and_then(|metadata| metadata.modified())
            .expect("the object")
    }

    #[test]
    fn a_mirror_sends_a_file_only_when_the_cloud_object_differs() {
        for hashes_in_stat in [false, true] {
            // Another device sent the same file to the cloud folder.
            let (mut fixture, noted, local) =
                fixture_with_the_same_content_on_both_sides(Some("otherdev-p00000000-op7-a0-t1"));
            fixture.sync_mode = vapor_shared::SyncMode::PushOnly;
            noted
                .hashes_in_stat
                .store(hashes_in_stat, std::sync::atomic::Ordering::SeqCst);
            let object = fixture.cloud_root.join("doc.txt");
            let case = format!("hashes in the stat: {hashes_in_stat}");

            // No row, and the cloud holds the same bytes: nothing is
            // sent, and the row describes the object.
            run_intent(&mut fixture, &local, PendingIntentKind::Upload);
            assert_eq!(noted.uploads(), 0, "{case}");
            let row = fixture
                .state_db
                .sync_index(&local)
                .expect("read")
                .expect("a row");
            assert_eq!(row.content_hash, hash_hex_of_bytes(b"our edit"));
            assert!(row.matches_remote(8, time_of_the_object(&fixture, "doc.txt")));

            // A save with the same bytes: the row still describes the
            // object, so nothing is sent.
            std::fs::write(&local, b"our edit").expect("the same bytes");
            run_intent(&mut fixture, &local, PendingIntentKind::Upload);
            assert_eq!(noted.uploads(), 0, "{case}");

            // An edit of this device goes up.
            std::fs::write(&local, b"a later edit").expect("edit");
            run_intent(&mut fixture, &local, PendingIntentKind::Upload);
            assert_eq!(noted.uploads(), 1, "{case}");
            assert_eq!(std::fs::read(&object).expect("object"), b"a later edit");

            // Another writer changes the object in place and keeps its
            // tag: the mirror puts the content of this device back.
            std::fs::write(&object, b"their edit, a longer one").expect("their edit");
            run_intent(&mut fixture, &local, PendingIntentKind::Upload);
            assert_eq!(noted.uploads(), 2, "{case}");
            assert_eq!(std::fs::read(&object).expect("object"), b"a later edit");

            // No row, and the cloud holds other bytes: they are replaced.
            fixture
                .state_db
                .remove_sync_index(&local)
                .expect("forget the row");
            std::fs::write(&object, b"their edit, a longer one").expect("their edit");
            run_intent(&mut fixture, &local, PendingIntentKind::Upload);
            assert_eq!(noted.uploads(), 3, "{case}");
            assert_eq!(std::fs::read(&object).expect("object"), b"a later edit");
            assert!(fixture.conflict_copies_of("doc").is_empty());
            assert!(noted.writes().is_empty(), "{case}: a mirror owes no check");

            // A provider whose stat carries the hash is asked for none.
            // Without one, the object of a path with no row is read.
            assert_eq!(
                noted.hash_requests(),
                if hashes_in_stat { 0 } else { 2 },
                "{case}"
            );
        }
    }

    #[test]
    fn a_mirror_counts_a_revert_only_for_an_upload_that_replaced_what_the_cloud_held() {
        for hashes_in_stat in [false, true] {
            let (mut fixture, noted, local) =
                fixture_with_the_same_content_on_both_sides(Some("otherdev-p00000000-op7-a0-t1"));
            fixture.sync_mode = vapor_shared::SyncMode::PushOnly;
            noted
                .hashes_in_stat
                .store(hashes_in_stat, std::sync::atomic::Ordering::SeqCst);
            let object = fixture.cloud_root.join("doc.txt");
            let case = format!("hashes in the stat: {hashes_in_stat}");
            let reverts = |fixture: &mut Fixture, path: &Path| {
                run_intent(fixture, path, PendingIntentKind::Upload).mirror_reverts
            };

            // The cloud holds the same bytes: nothing goes up.
            assert_eq!(reverts(&mut fixture, &local), 0, "{case}");
            assert_eq!(noted.uploads(), 0, "{case}");

            // An edit of this device replaces what it last synced.
            std::fs::write(&local, b"a later edit").expect("edit");
            assert_eq!(reverts(&mut fixture, &local), 0, "{case}");

            // Another writer changes the object in place.
            std::fs::write(&object, b"their edit, a longer one").expect("their edit");
            assert_eq!(reverts(&mut fixture, &local), 1, "{case}");

            // The cloud removes the object.
            std::fs::remove_file(&object).expect("their removal");
            assert_eq!(reverts(&mut fixture, &local), 1, "{case}");

            // No row, and the cloud holds other bytes.
            fixture
                .state_db
                .remove_sync_index(&local)
                .expect("forget the row");
            std::fs::write(&object, b"their edit, a longer one").expect("their edit");
            assert_eq!(reverts(&mut fixture, &local), 1, "{case}");

            // A new file of this device: no row, and no object.
            let new = fixture.local_root.join("new.txt");
            std::fs::write(&new, b"new").expect("a new file");
            assert_eq!(reverts(&mut fixture, &new), 0, "{case}");

            assert_eq!(noted.uploads(), 5, "{case}");
            assert_eq!(std::fs::read(&object).expect("object"), b"a later edit");
        }
    }

    #[test]
    fn a_pull_only_mirror_counts_a_revert_only_for_a_download_that_replaced_other_bytes() {
        let mut fixture = Fixture::new();
        fixture.sync_mode = vapor_shared::SyncMode::PullOnly;
        let local = fixture.local_root.join("doc.txt");
        let object = fixture.cloud_root.join("doc.txt");
        let reverts = |fixture: &mut Fixture| {
            run_intent(fixture, &local, PendingIntentKind::Download).mirror_reverts
        };
        let touch = |path: &Path| {
            let later = std::fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .expect("time")
                + Duration::from_secs(60);
            std::fs::File::options()
                .write(true)
                .open(path)
                .and_then(|file| file.set_modified(later))
                .expect("touch");
        };

        // A new cloud file: nothing of this device was there.
        std::fs::write(&object, b"canonical").expect("object");
        assert_eq!(reverts(&mut fixture), 0, "a new file");

        // A cloud change, while the file here is the last sync.
        std::fs::write(&object, b"a cloud change").expect("their edit");
        assert_eq!(reverts(&mut fixture), 0, "a cloud change");

        // This device removed the file: the mirror brings it back.
        std::fs::remove_file(&local).expect("removal");
        assert_eq!(reverts(&mut fixture), 1, "a removal");

        // An edit of another size than the last sync and the payload.
        std::fs::write(&local, b"an edit").expect("edit");
        assert_eq!(reverts(&mut fixture), 1, "an edit of another size");

        // A touch: the bytes of the payload with a new time.
        touch(&local);
        assert_eq!(reverts(&mut fixture), 0, "a touch");

        // A touch of the file that holds the last sync, while the cloud
        // changed to bytes of the same size.
        touch(&local);
        std::fs::write(&object, b"A CLOUD CHANGE").expect("their edit");
        assert_eq!(reverts(&mut fixture), 0, "the last sync, touched");

        // This device made the cloud's change too: the bytes of the
        // payload, not of the last sync. Each write of the same size
        // gets a time of its own, so the quick check cannot clear it.
        std::fs::write(&object, b"B CLOUD CHANGE").expect("their edit");
        std::fs::write(&local, b"B CLOUD CHANGE").expect("the same edit");
        touch(&local);
        assert_eq!(reverts(&mut fixture), 0, "the payload, written here");

        // An edit of the same size: other bytes than both.
        std::fs::write(&local, b"an edit, same!").expect("edit");
        touch(&local);
        assert_eq!(reverts(&mut fixture), 1, "an edit of the same size");

        assert_eq!(std::fs::read(&local).expect("local"), b"B CLOUD CHANGE");
    }

    #[test]
    fn a_file_written_after_the_worker_read_it_counts_as_replaced() {
        let mut fixture = Fixture::new();
        fixture.sync_mode = vapor_shared::SyncMode::PullOnly;
        let local = fixture.local_root.join("doc.txt");
        std::fs::write(fixture.cloud_root.join("doc.txt"), b"canonical").expect("object");
        run_intent(&mut fixture, &local, PendingIntentKind::Download);
        let index = fixture
            .state_db
            .sync_index(&local)
            .expect("index")
            .expect("a row");
        // A touch, which the worker reads as the bytes of the payload.
        let later = std::fs::metadata(&local)
            .and_then(|metadata| metadata.modified())
            .expect("time")
            + Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&local)
            .and_then(|file| file.set_modified(later))
            .expect("touch");
        let check = DisplacedFileCheck {
            local_path: local.clone(),
            index: Some(index.clone()),
            algorithm: fixture.app.provider().content_hash_algorithm(),
        };
        let read = check.run(9, &|| true).expect("hashing is allowed");
        assert!(read.is_some(), "the worker reads a touched file");
        assert!(!mirror_replaces_other_bytes(
            Some(&index),
            &local,
            &index.content_hash,
            read.as_ref()
        ));
        // A write after the read: nobody compared these bytes. Its time
        // is neither the time of the row nor the time that the worker
        // saw, as on a filesystem whose clock steps in milliseconds.
        std::fs::write(&local, b"Canonical").expect("a write");
        std::fs::File::options()
            .write(true)
            .open(&local)
            .and_then(|file| file.set_modified(later + Duration::from_secs(60)))
            .expect("a time of its own");
        assert!(mirror_replaces_other_bytes(
            Some(&index),
            &local,
            &index.content_hash,
            read.as_ref()
        ));
    }

    /// The payloads that wait, staged, in the local root.
    fn staged_payloads(fixture: &Fixture) -> Vec<Vec<u8>> {
        std::fs::read_dir(&fixture.local_root)
            .expect("read local root")
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(constants::provider::TEMP_FILE_PREFIX)
            })
            .map(|entry| std::fs::read(entry.path()).expect("staged"))
            .collect()
    }

    /// A fixture in `mode` whose download of `doc.txt`, over a local
    /// file that was only touched since the last sync, moved its last
    /// byte: its worker waits on the hold before it asks to read the
    /// local file. Returns the fixture, the hold, the report of the
    /// advances, and the time of the touch.
    fn a_download_at_its_last_byte(
        mode: vapor_shared::SyncMode,
    ) -> (Fixture, HeldWork, StagedExecutorReport, SystemTime) {
        let held = Arc::new(Held::default());
        held.state.lock().expect("held").hold = true;
        let at_the_end = held.clone();
        let held = HeldWork(held);
        let mut fixture = Fixture::with_provider(move |cloud_root| {
            Box::new(MeddlingProvider {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                at: MeddleAt::DownloadEnded,
                meddle: Arc::new(move || at_the_end.wait_while_held()),
                identity_refusal: Arc::default(),
            })
        });
        fixture.sync_mode = mode;
        fixture.executor.enable_worker_threads(None);
        let local = fixture.local_root.join("doc.txt");
        let object = fixture.cloud_root.join("doc.txt");
        std::fs::write(&local, b"the last sync").expect("local");
        std::fs::write(&object, b"the last sync").expect("object");
        let synced_at = std::fs::metadata(&local)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        fixture
            .state_db
            .set_sync_index(
                &local,
                &hash_hex_of_bytes(b"the last sync"),
                b"the last sync".len() as u64,
                Some(synced_at),
                None,
                "op-mine",
                timestamp_ms(0),
            )
            .expect("seed index");
        // This device touches the file, and the cloud changes it.
        let touched_at = synced_at + Duration::from_secs(60);
        touch(&local, touched_at);
        std::fs::write(&object, b"their change").expect("their change");

        let intent = fixture.enqueue_and_lease(&local, PendingIntentKind::Download);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_on_worker_threads_until(|_| held.waiting() == 1);
        (fixture, held, report, touched_at)
    }

    /// [`a_download_at_its_last_byte`], with the throttle suspended
    /// before the worker asks whether it may read the local file. Only
    /// the content of that file can say how the payload lands, and no
    /// worker may read it. Returns the fixture, the report of each
    /// advance, and the time of the touch.
    fn a_download_held_at_its_landing(
        mode: vapor_shared::SyncMode,
    ) -> (Fixture, Vec<StagedExecutorReport>, SystemTime) {
        let (mut fixture, held, report, touched_at) = a_download_at_its_last_byte(mode);
        let mut reports = vec![report];
        fixture.app.apply_throttle_inputs(ThrottleInputs {
            thermal_pressure: crate::throttle::ThermalPressure::Critical,
            ..ThrottleInputs::default()
        });
        assert_eq!(
            fixture.app.snapshot().throttle_state,
            vapor_shared::ThrottleState::Suspended
        );
        // An advance gives the workers the gates of that state.
        reports.push(fixture.run_on_worker_threads_until(|_| true));
        held.release();
        reports.push(
            fixture.run_on_worker_threads_until(|fixture| fixture.executor.jobs.in_flight() == 0),
        );
        for _ in 0..3 {
            reports.push(fixture.run_on_worker_threads_until(|_| true));
        }
        (fixture, reports, touched_at)
    }

    #[test]
    fn a_download_lands_only_once_a_worker_may_read_the_file_that_it_replaces() {
        for mode in [
            vapor_shared::SyncMode::TwoWay,
            vapor_shared::SyncMode::PullOnly,
        ] {
            let case = format!("{mode:?}");
            let (mut fixture, while_held, touched_at) = a_download_held_at_its_landing(mode);
            let local = fixture.local_root.join("doc.txt");

            // Nothing landed, and nothing was decided without the bytes.
            for report in &while_held {
                assert_eq!(
                    (report.completed, report.failed, report.mirror_reverts),
                    (0, 0, 0),
                    "{case}"
                );
                assert!(report.conflict_paths.is_empty(), "{case}");
            }
            assert_eq!(fixture.executor.snapshot().active_total, 1, "{case}");
            assert_eq!(
                std::fs::read(&local).expect("local"),
                b"the last sync",
                "{case}"
            );
            assert_eq!(
                std::fs::metadata(&local)
                    .and_then(|metadata| metadata.modified())
                    .expect("time"),
                touched_at,
                "{case}"
            );
            assert!(fixture.conflict_copies_of("doc").is_empty(), "{case}");
            assert_eq!(
                staged_payloads(&fixture),
                vec![b"their change".to_vec()],
                "{case}"
            );

            // Hashing is allowed again: the payload lands once, over a
            // file that was only touched.
            fixture.clock.advance(Duration::from_secs(2));
            fixture.app.apply_throttle_inputs(ThrottleInputs::default());
            let landed = fixture.run_on_worker_threads();
            assert_eq!((landed.completed, landed.failed), (1, 0), "{case}");
            assert!(landed.conflict_paths.is_empty(), "{case}");
            assert_eq!(landed.mirror_reverts, 0, "{case}");
            assert_eq!(
                std::fs::read(&local).expect("local"),
                b"their change",
                "{case}"
            );
            assert!(fixture.conflict_copies_of("doc").is_empty(), "{case}");
            assert!(staged_payloads(&fixture).is_empty(), "{case}");
        }
    }

    #[test]
    fn a_download_that_the_executor_drops_after_its_last_byte_leaves_no_staged_payload() {
        let (mut fixture, held, _, _) = a_download_at_its_last_byte(vapor_shared::SyncMode::TwoWay);
        assert_eq!(staged_payloads(&fixture), vec![b"their change".to_vec()]);

        // The worker owns no session any more, and its answer is dropped
        // as one of an older generation.
        fixture.executor.abort_all(&mut fixture.app);
        held.release();
        fixture.run_on_worker_threads_until(|fixture| fixture.executor.jobs.in_flight() == 0);

        assert!(staged_payloads(&fixture).is_empty());
        assert_eq!(fixture.executor.snapshot().active_total, 0);
        assert_eq!(
            std::fs::read(fixture.local_root.join("doc.txt")).expect("local"),
            b"the last sync"
        );
    }

    #[test]
    fn a_held_landing_that_the_executor_drops_leaves_no_staged_payload() {
        let (mut fixture, _, _) = a_download_held_at_its_landing(vapor_shared::SyncMode::TwoWay);
        assert_eq!(staged_payloads(&fixture).len(), 1);

        fixture.executor.abort_all(&mut fixture.app);

        assert!(staged_payloads(&fixture).is_empty());
        assert_eq!(fixture.executor.snapshot().active_total, 0);
        assert_eq!(
            std::fs::read(fixture.local_root.join("doc.txt")).expect("local"),
            b"the last sync"
        );
    }

    #[test]
    fn a_mirror_reads_the_hash_of_an_untagged_object_once() {
        // The cloud folder held the file before the mirror reached it,
        // with no tag of any device.
        let (mut fixture, noted, local) = fixture_with_the_same_content_on_both_sides(None);
        fixture.sync_mode = vapor_shared::SyncMode::PushOnly;
        let object = fixture.cloud_root.join("doc.txt");
        run_intent(&mut fixture, &local, PendingIntentKind::Upload);
        assert_eq!(noted.uploads(), 0);
        assert_eq!(noted.hash_requests(), 1, "the first look reads the hash");

        // A save of the same bytes: the row describes the object by its
        // size and its time.
        std::fs::write(&local, b"our edit").expect("the same bytes");
        run_intent(&mut fixture, &local, PendingIntentKind::Upload);
        assert_eq!(noted.uploads(), 0);
        assert_eq!(noted.hash_requests(), 1, "the second look reads none");

        // Another writer puts other bytes of the same size at another
        // time: the quick check fails, and the mirror puts the content
        // of this device back.
        let later = time_of_the_object(&fixture, "doc.txt") + Duration::from_secs(5);
        std::fs::write(&object, b"their ed").expect("their edit");
        std::fs::File::options()
            .write(true)
            .open(&object)
            .and_then(|file| file.set_modified(later))
            .expect("another time");
        run_intent(&mut fixture, &local, PendingIntentKind::Upload);
        assert_eq!(noted.uploads(), 1);
        assert_eq!(std::fs::read(&object).expect("object"), b"our edit");
    }

    #[test]
    fn a_mirror_deletion_reads_no_hash_of_the_object_it_removes() {
        let (mut fixture, noted, local) = fixture_with_the_same_content_on_both_sides(None);
        fixture.sync_mode = vapor_shared::SyncMode::PushOnly;
        run_intent(&mut fixture, &local, PendingIntentKind::Upload);
        assert_eq!(noted.hash_requests(), 1);
        // Another program writes the object in place, so the row no
        // longer describes it.
        let object = fixture.cloud_root.join("doc.txt");
        std::fs::write(&object, b"their edit, a longer one").expect("their edit");
        std::fs::remove_file(&local).expect("the user deletes the file");
        run_intent(&mut fixture, &local, PendingIntentKind::Delete);
        assert!(!object.exists(), "the mirror removes the object");
        assert_eq!(noted.hash_requests(), 1, "a mirror deletion reads no hash");
    }

    #[test]
    fn a_mirror_upload_waits_for_the_removal_of_a_cloud_folder_under_its_name() {
        // A file here, a folder in the cloud under its name: the walk
        // queues the removal of the folder and the upload of the file.
        // The upload waits for the removal. A walk that it asked for
        // would queue both again, with no pause while the folder stays.
        let mut fixture = Fixture::new();
        fixture.sync_mode = vapor_shared::SyncMode::PushOnly;
        let local = fixture.local_root.join("doc.txt");
        std::fs::write(&local, b"our file").expect("the file");
        let folder = fixture.cloud_root.join("doc.txt");
        std::fs::create_dir_all(folder.join("sub")).expect("the cloud folder");
        std::fs::write(folder.join("sub/inner.txt"), b"theirs").expect("a child");

        let upload = fixture.enqueue_and_lease(&local, PendingIntentKind::Upload);
        fixture
            .state_db
            .enqueue_intent(&local, PendingIntentKind::Delete, timestamp_ms(0))
            .expect("the removal of the folder");
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, upload, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_to_quiescence(16);
        assert_eq!(report.completed, 0, "the upload is not done");
        assert_eq!(report.retried, 1, "the upload waits");
        assert!(
            !fixture
                .state_db
                .queued_kinds_at(&fixture.local_root)
                .expect("queue")
                .contains(&PendingIntentKind::ReconcileSubtree),
            "no walk is asked for"
        );

        // Once the folder is gone, the upload that waited goes up.
        std::fs::remove_dir_all(&folder).expect("the removal finished");
        let mut worked = 0u64;
        while let Some(next) = fixture
            .state_db
            .lease_next_ready(fixture_now() + Duration::from_secs(3_600))
            .expect("lease")
        {
            worked += 1;
            assert!(worked <= 4, "the queue must come to an end");
            fixture
                .executor
                .try_start(&mut fixture.app, next, timestamp_ms(worked));
            assert_eq!(fixture.run_to_quiescence(16).failed, 0);
        }
        assert_eq!(std::fs::read(&folder).expect("a file"), b"our file");
        assert_eq!(fixture.state_db.queue_depth().expect("depth"), 0);
    }

    #[test]
    fn an_upload_that_sends_nothing_records_the_time_of_the_object_it_saw() {
        // A row with no time of its object, written before the provider
        // reported one or by an upload that sent nothing. The look that
        // finds the same bytes on both sides gives it the time.
        let (mut fixture, noted, local) = fixture_with_the_same_content_on_both_sides(None);
        fixture
            .state_db
            .set_sync_index(
                &local,
                &hash_hex_of_bytes(b"our edit"),
                8,
                None,
                None,
                "",
                timestamp_ms(0),
            )
            .expect("seed index");

        run_intent(&mut fixture, &local, PendingIntentKind::Upload);

        assert_eq!(noted.uploads(), 0);
        let row = fixture
            .state_db
            .sync_index(&local)
            .expect("read")
            .expect("a row");
        assert!(
            row.matches_remote(8, time_of_the_object(&fixture, "doc.txt")),
            "the quick check of the cloud can pass from now on"
        );
    }

    /// What a [`HoldingProvider`] shares with its test.
    #[derive(Default)]
    struct Held {
        state: std::sync::Mutex<HeldState>,
        let_go: std::sync::Condvar,
    }

    #[derive(Default)]
    struct HeldState {
        hold: bool,
        /// Whether a move waits too. The test can let the moves go
        /// before the rest of the work ([`Held::release_moves`]).
        hold_moves: bool,
        /// Whether each upload fails before it begins, in a way that a
        /// later try can repair.
        refuse_uploads: bool,
        /// Whether the answer of a `stat` waits after the cloud was
        /// read: an answer that is on its way while the cloud changes.
        hold_answers: bool,
        /// Whether a deletion takes the object that its path held when
        /// the request came, also when a move gave the object another
        /// name while the request waited: a provider that knows its
        /// objects by id finds the object by its path, then removes it
        /// by its id.
        delete_by_id: bool,
        /// Whether the next move fails as a request that never reached
        /// the cloud.
        refuse_next_move: bool,
        waiting: usize,
        /// The moves that were asked for, made or not.
        move_tries: usize,
        moves: Vec<(String, String)>,
        /// The path of each `stat`, in order.
        stats: Vec<String>,
        /// The id that `stat` reports for the object at a cloud path:
        /// a backend that knows its objects by id. A path with no id
        /// here reports none.
        ids: std::collections::BTreeMap<String, String>,
    }

    impl Held {
        fn wait_while_held(&self) {
            self.wait_while(|state| state.hold);
        }

        fn wait_while(&self, held: impl Fn(&HeldState) -> bool) {
            let mut state = self.state.lock().expect("held");
            state.waiting += 1;
            while held(&state) {
                state = self.let_go.wait(state).expect("held");
            }
            state.waiting -= 1;
        }

        fn release(&self) {
            // A test that failed with the lock in its hands must still
            // let the workers go.
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.hold = false;
            state.hold_moves = false;
            drop(state);
            self.let_go.notify_all();
        }

        fn release_moves(&self) {
            self.state.lock().expect("held").hold_moves = false;
            self.let_go.notify_all();
        }

        fn stats(&self) -> Vec<String> {
            self.state.lock().expect("held").stats.clone()
        }

        fn waiting(&self) -> usize {
            self.state.lock().expect("held").waiting
        }

        fn moves(&self) -> Vec<(String, String)> {
            self.state.lock().expect("held").moves.clone()
        }
    }

    /// Wraps the filesystem provider, holds each deletion and each
    /// upload in the cloud until the test lets it go, and keeps the
    /// moves that were made and the paths of the stats: work that is
    /// in flight while ticks run.
    struct HoldingProvider {
        inner: FilesystemProvider,
        held: Arc<Held>,
    }

    impl vapor_providers::Provider for HoldingProvider {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), ProviderError> {
            self.inner.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, ProviderError> {
            self.inner.take_cloud_root(dir, identity)
        }
        fn enumerate(
            &self,
            directory: &RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, ProviderError> {
            self.inner.enumerate(directory)
        }
        fn stat(
            &self,
            path: &RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, ProviderError> {
            let mut answer = self.inner.stat(path);
            let mut state = self.held.state.lock().expect("held");
            state.stats.push(path.as_str().to_string());
            if let Ok(Some(entry)) = &mut answer {
                entry.id = state.ids.get(path.as_str()).cloned();
            }
            let hold_answers = state.hold_answers;
            drop(state);
            if hold_answers {
                self.held.wait_while_held();
            }
            answer
        }
        fn content_hash(&self, path: &RemotePath) -> Result<String, ProviderError> {
            self.inner.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: UploadRequest,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            self.held.wait_while_held();
            let folder_ids = {
                let state = self.held.state.lock().expect("held");
                if state.refuse_uploads {
                    return Err(ProviderError::transient("the cloud took no upload"));
                }
                let mut folders = Vec::new();
                let mut folder = request.remote_path.parent();
                while let Some(above) = folder.filter(|above| !above.is_root()) {
                    if let Some(id) = state.ids.get(above.as_str()) {
                        folders.insert(0, (above.clone(), id.clone()));
                    }
                    folder = above.parent();
                }
                folders
            };
            Ok(Box::new(NamingSession {
                inner: self.inner.begin_upload(request)?,
                folder_ids,
            }))
        }
        fn begin_download(
            &self,
            request: DownloadRequest,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            self.inner.begin_download(request)
        }
        fn delete(
            &self,
            path: &RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
            let moves_before = self.held.moves().len();
            self.held.wait_while_held();
            let state = self.held.state.lock().expect("held");
            let mut target = path.clone();
            if state.delete_by_id {
                for (from, to) in &state.moves[moves_before..] {
                    if from == target.as_str() {
                        target = RemotePath::new(to.clone()).expect("a cloud path");
                    }
                }
            }
            drop(state);
            self.inner.delete(&target, op_id, seen)
        }
        fn move_object(
            &self,
            from: &RemotePath,
            to: &RemotePath,
            op_id: &str,
        ) -> Result<(), ProviderError> {
            self.held.wait_while(|state| state.hold_moves);
            let refused = {
                let mut state = self.held.state.lock().expect("held");
                state.move_tries += 1;
                std::mem::take(&mut state.refuse_next_move)
            };
            if refused {
                return Err(ProviderError::transient("the cloud did not answer"));
            }
            self.inner.move_object(from, to, op_id)?;
            self.held
                .state
                .lock()
                .expect("held")
                .moves
                .push((from.as_str().to_string(), to.as_str().to_string()));
            Ok(())
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, ProviderError> {
            self.inner.poll_changes(cursor, max)
        }
    }

    /// A transfer of a [`HoldingProvider`] that names the folders that
    /// have an id there ([`HeldState::ids`]), as a backend with ids does.
    struct NamingSession {
        inner: Box<dyn TransferSession>,
        folder_ids: Vec<(RemotePath, String)>,
    }

    impl TransferSession for NamingSession {
        fn step(&mut self, max_bytes: u64) -> Result<vapor_providers::TransferStep, ProviderError> {
            Ok(match self.inner.step(max_bytes)? {
                vapor_providers::TransferStep::Completed(mut outcome) => {
                    outcome.folder_ids = self.folder_ids.clone();
                    vapor_providers::TransferStep::Completed(outcome)
                }
                step => step,
            })
        }
        fn step_bytes(&self) -> u64 {
            self.inner.step_bytes()
        }
        fn remaining_bytes(&self) -> Option<u64> {
            self.inner.remaining_bytes()
        }
        fn abort(&mut self) {
            self.inner.abort();
        }
    }

    /// The hold of a test on the work of its provider. It lets the work
    /// go when the test ends, also when an assertion failed: a worker
    /// that is still held would keep the test from its end, and a
    /// failure would show as a test that never returns.
    struct HeldWork(Arc<Held>);

    impl std::ops::Deref for HeldWork {
        type Target = Held;
        fn deref(&self) -> &Held {
            &self.0
        }
    }

    impl Drop for HeldWork {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    /// A fixture on worker threads with a folder `Photos` of `files`
    /// synced files, and a provider that holds deletions and uploads.
    /// The provider has a changes feed on every host, also one with no
    /// native watcher yet, so the move of a folder waits for the feed
    /// as it does where the daemon ships. The hold is the second value,
    /// so it ends before the fixture does.
    fn fixture_with_a_synced_folder_and_held_work(files: usize) -> (Fixture, HeldWork) {
        let held = Arc::new(Held::default());
        held.state.lock().expect("held").hold = true;
        let for_provider = held.clone();
        let mut fixture = Fixture::with_provider(move |cloud_root| {
            let (inner, _feed) = FilesystemProvider::with_manual_feed(
                cloud_root,
                Arc::new(NativeFilesystemCapabilities::for_current_host()),
            )
            .expect("provider");
            Box::new(HoldingProvider {
                inner,
                held: for_provider,
            })
        });
        fixture.executor.enable_worker_threads(None);
        std::fs::create_dir_all(fixture.local_root.join("Photos")).expect("local folder");
        std::fs::create_dir_all(fixture.cloud_root.join("Photos")).expect("cloud folder");
        for number in 0..files {
            let name = format!("Photos/f{number:02}.txt");
            let body = format!("file number {number}").into_bytes();
            let local = fixture.local_root.join(&name);
            std::fs::write(&local, &body).expect("seed local");
            std::fs::write(fixture.cloud_root.join(&name), &body).expect("seed cloud");
            let modified = std::fs::metadata(&local)
                .and_then(|metadata| metadata.modified())
                .ok();
            fixture
                .state_db
                .set_sync_index(
                    &local,
                    &hash_hex_of_bytes(&body),
                    body.len() as u64,
                    modified,
                    None,
                    "op-mine",
                    timestamp_ms(0),
                )
                .expect("seed index");
        }
        (fixture, HeldWork(held))
    }

    /// Records that the cloud object at `cloud_at` goes to `new`, with
    /// its rows at `rows_at`.
    fn owe_the_move(fixture: &mut Fixture, new: &Path, rows_at: &Path, cloud_at: &Path) {
        let owed = crate::state_db::NameCarry {
            new: new.to_path_buf(),
            rows_at: rows_at.to_path_buf(),
            cloud_at: cloud_at.to_path_buf(),
        };
        assert!(
            crate::remote_move::owe_cloud_move(
                &mut fixture.state_db,
                &fixture.local_root,
                owed,
                None,
                timestamp_ms(0),
            )
            .expect("owe the move"),
            "the move is owed"
        );
    }

    /// Records the move that the cloud is owed for the folder of the
    /// fixture, which this device holds as `Pics` now, and starts the
    /// intent that makes the move.
    fn start_the_move_of_the_renamed_folder(fixture: &mut Fixture) -> DurableIntentRecord {
        start_the_move_of_the_folder_to(fixture, "Pics")
    }

    /// [`start_the_move_of_the_renamed_folder`], for a folder that this
    /// device holds at `new` now.
    fn start_the_move_of_the_folder_to(fixture: &mut Fixture, new: &str) -> DurableIntentRecord {
        let (photos, pics) = (
            fixture.local_root.join("Photos"),
            fixture.local_root.join(new),
        );
        owe_the_move(fixture, &pics, &photos, &photos);
        let carrier = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("the intent that makes the move");
        assert_eq!(carrier.path, pics);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, carrier.clone(), timestamp_ms(0)),
            StartDecision::Started
        );
        carrier
    }

    #[test]
    fn the_planning_of_an_upload_reads_the_spelling_and_the_disk_of_its_path_once() {
        let held = Arc::new(Held::default());
        {
            let mut state = held.state.lock().expect("held");
            state.hold = true;
            state.hold_answers = true;
        }
        let for_provider = held.clone();
        let mut fixture = Fixture::with_provider(move |cloud_root| {
            Box::new(HoldingProvider {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                held: for_provider,
            })
        });
        // Made after the fixture, so the hold ends before the fixture.
        let held = HeldWork(held);
        fixture.executor.enable_worker_threads(None);
        fixture.volumes = Some(crate::volumes::VolumeBoundary::new(&fixture.local_root));
        let file = fixture.local_root.join("notes.txt");
        std::fs::write(&file, b"a new file").expect("new file");
        let upload = fixture.enqueue_and_lease(&file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, upload, timestamp_ms(0)),
            StartDecision::Started
        );
        let spellings = crate::name_collision::spelling_reads_of_this_thread();
        let looks = crate::volumes::looks_of_this_thread();

        // The planner sends its probe, and the answer waits: what the
        // tick thread read until then is the planning of the upload.
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        assert_eq!(
            crate::name_collision::spelling_reads_of_this_thread() - spellings,
            1,
            "the spelling of the path"
        );
        assert_eq!(
            crate::volumes::looks_of_this_thread() - looks,
            1,
            "the disk of the path"
        );
    }

    #[test]
    fn only_a_full_cloud_makes_the_owed_transfer_wait_for_room() {
        let mut executor = StagedExecutor::new();
        let now = std::time::UNIX_EPOCH + Duration::from_secs(1_000);
        executor.owed_transfer_failed(&vapor_shared::ProviderErrorKind::Transient, now);
        assert!(!executor.owed_transfer_waits_for_cloud_room());
        executor.owed_transfer_failed(&vapor_shared::ProviderErrorKind::StorageFull, now);
        assert!(executor.owed_transfer_waits_for_cloud_room());
        // A failure of another kind says nothing of the room.
        executor.owed_transfer_failed(&vapor_shared::ProviderErrorKind::Transient, now);
        assert!(executor.owed_transfer_waits_for_cloud_room());
        assert!(executor.owed_transfer_waits_until.is_some());
        assert!(executor.try_owed_transfer_for_room_now());
        assert!(executor.owed_transfer_waits_until.is_none());
    }

    #[test]
    fn the_planner_has_a_lane_of_small_work_only_where_the_provider_shares_its_commits() {
        let executor = StagedExecutor::new();
        let temp = tempfile::TempDir::new().expect("temp dir");
        let per_slot = vapor_shared::constants::engine::SMALL_TRANSFERS_PER_SLOT;
        for state in [
            vapor_shared::ThrottleState::Idle,
            vapor_shared::ThrottleState::Light,
            vapor_shared::ThrottleState::Throttled,
            vapor_shared::ThrottleState::Suspended,
        ] {
            let mut shared = DaemonApp::new(Box::new(
                FilesystemProvider::with_root(temp.path()).expect("provider"),
            ));
            let mut own = DaemonApp::default();
            shared.set_throttle_state(state, "a test");
            own.set_throttle_state(state, "a test");
            let planners = shared.workgate_snapshot().caps.planner_workers;
            assert_eq!(
                executor.admission_capacity(&shared),
                planners * (1 + per_slot),
                "{state:?}"
            );
            assert_eq!(executor.admission_capacity(&own), planners, "{state:?}");
        }
    }

    /// A fixture with two synced files edited on this device, in
    /// `Throttled`, with the one planner place held by the test: the
    /// probe of each edit reads content.
    fn fixture_with_two_edits_and_the_planner_place_taken()
    -> (Fixture, crate::workgate::WorkPermit, [PathBuf; 2]) {
        let mut fixture = Fixture::new();
        let edits = ["first.txt", "second.txt"].map(|name| fixture.local_root.join(name));
        for path in &edits {
            std::fs::write(path, b"synced").expect("file");
            run_intent(&mut fixture, path, PendingIntentKind::Upload);
            std::fs::write(path, b"edited here").expect("edit");
        }
        fixture
            .app
            .set_throttle_state(vapor_shared::ThrottleState::Throttled, "a test");
        assert_eq!(fixture.app.workgate_snapshot().caps.planner_workers, 1);
        let busy = fixture
            .app
            .try_acquire_work(WorkClass::Planner)
            .expect("the planner place");
        (fixture, busy, edits)
    }

    fn waits_for_a_planner_place(fixture: &Fixture, id: i64) -> bool {
        matches!(
            fixture
                .executor
                .active
                .get(&id)
                .map(|execution| &execution.stage),
            Some(ActiveStage::WaitingForProbePlace { .. })
        )
    }

    #[test]
    fn a_probe_that_reads_content_waits_for_a_planner_place_in_its_place_of_the_lane() {
        let (mut fixture, busy, [edited, _]) = fixture_with_two_edits_and_the_planner_place_taken();
        let edit = fixture.enqueue_and_lease(&edited, PendingIntentKind::Upload);
        let edit_id = edit.id;
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, edit, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_to_quiescence(1);
        assert!(waits_for_a_planner_place(&fixture, edit_id));
        assert_eq!(
            fixture.app.workgate_snapshot().active_small_probes,
            1,
            "it keeps its place in the lane"
        );

        // A new file: its probe reads no content, and it goes to the
        // cloud while the planner place is taken.
        let new_file = fixture.local_root.join("new.txt");
        std::fs::write(&new_file, b"new").expect("new file");
        let upload = fixture.enqueue_and_lease(&new_file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, upload, timestamp_ms(0)),
            StartDecision::Started
        );
        assert_eq!(fixture.run_to_quiescence(16).completed, 1);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("new.txt")).expect("in the cloud"),
            b"new"
        );
        assert!(waits_for_a_planner_place(&fixture, edit_id));

        // An abort gives the place of the lane back.
        fixture.executor.abort_all(&mut fixture.app);
        let gate = fixture.app.workgate_snapshot();
        assert_eq!(gate.active_small_probes, 0);
        assert_eq!(gate.active_planner_workers, 1, "the place of the test");
        assert!(fixture.app.release_work(busy));
    }

    #[test]
    fn a_probe_that_waits_for_a_planner_place_gets_one_after_the_scan_and_before_new_plans() {
        let (mut fixture, busy, edits) = fixture_with_two_edits_and_the_planner_place_taken();
        let mut ids = Vec::new();
        for path in &edits {
            let edit = fixture.enqueue_and_lease(path, PendingIntentKind::Upload);
            ids.push(edit.id);
            assert_eq!(
                fixture
                    .executor
                    .try_start(&mut fixture.app, edit, timestamp_ms(0)),
                StartDecision::Started
            );
        }
        let mut total = fixture.run_to_quiescence(1);
        assert!(
            ids.iter()
                .all(|id| waits_for_a_planner_place(&fixture, *id))
        );

        // New files take the rest of the lane.
        let lane = fixture.app.workgate_snapshot().small_transfers_per_slot;
        for index in 0..lane - ids.len() {
            let path = fixture.local_root.join(format!("new-{index}.txt"));
            std::fs::write(&path, b"new").expect("new file");
            let upload = fixture.enqueue_and_lease(&path, PendingIntentKind::Upload);
            assert_eq!(
                fixture
                    .executor
                    .try_start(&mut fixture.app, upload, timestamp_ms(0)),
                StartDecision::Started
            );
        }

        // The planner place is free, and probes wait: no new intent
        // takes it.
        assert!(fixture.app.release_work(busy));
        assert_eq!(fixture.executor.admission_capacity(&fixture.app), 0);
        let extra = fixture.local_root.join("extra.txt");
        std::fs::write(&extra, b"new").expect("new file");
        let extra = fixture.enqueue_and_lease(&extra, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, extra, timestamp_ms(0)),
            StartDecision::AtCapacity
        );

        // The pass of the tick leaves the place free, so the scan that
        // the admission starts gets it.
        let mut scan = None;
        total.completed += fixture
            .tick_at(fixture_now(), |app| {
                scan = app.try_acquire_work(WorkClass::Reconcile).ok();
            })
            .completed;
        let scan = scan.expect("the scan gets the free planner place");
        assert!(
            ids.iter()
                .all(|id| waits_for_a_planner_place(&fixture, *id))
        );

        // When the scan lets it go, the probe of the older intent gets
        // the place, and the other waits for the next one.
        assert!(fixture.app.release_work(scan));
        total.completed += fixture.tick_at(fixture_now(), |_| {}).completed;
        assert!(!waits_for_a_planner_place(&fixture, ids[0]));
        assert!(waits_for_a_planner_place(&fixture, ids[1]));

        total.completed += fixture.run_to_quiescence(32).completed;
        assert_eq!(total.completed, lane);
        assert!(fixture.executor.active.is_empty());
        for path in &edits {
            let name = path.file_name().expect("name");
            assert_eq!(
                std::fs::read(fixture.cloud_root.join(name)).expect("in the cloud"),
                b"edited here"
            );
        }
    }

    #[test]
    fn a_small_file_is_hashed_in_the_lane_while_the_hash_places_are_taken() {
        let mut fixture = Fixture::new();
        fixture
            .app
            .set_throttle_state(vapor_shared::ThrottleState::Throttled, "a test");
        let mut hashes = Vec::new();
        while let Ok(permit) = fixture.app.try_acquire_work(WorkClass::Hash) {
            hashes.push(permit);
        }
        assert!(!hashes.is_empty());
        let small = fixture.local_root.join("small.txt");
        std::fs::write(&small, b"small").expect("small file");
        let large = fixture.local_root.join("large.bin");
        let large_len = constants::engine::SMALL_TRANSFER_MAX_BYTES as usize + 1;
        std::fs::write(&large, vec![7u8; large_len]).expect("large file");
        for path in [&small, &large] {
            let upload = fixture.enqueue_and_lease(path, PendingIntentKind::Upload);
            assert_eq!(
                fixture
                    .executor
                    .try_start(&mut fixture.app, upload, timestamp_ms(0)),
                StartDecision::Started
            );
        }

        // The small file needs no hash place and no read token. The
        // large one waits for a hash place.
        assert_eq!(fixture.run_to_quiescence(16).completed, 1);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("small.txt")).expect("in the cloud"),
            b"small"
        );
        assert_eq!(fixture.executor.snapshot().waiting_for_hash, 1);

        for permit in hashes {
            assert!(fixture.app.release_work(permit));
        }
        assert_eq!(fixture.run_to_quiescence(16).completed, 1);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("large.bin"))
                .expect("in the cloud")
                .len(),
            large_len
        );
    }

    #[test]
    fn an_upload_planned_before_its_folder_got_other_capitals_waits_at_the_gate() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(1);
        held.state.lock().expect("held").hold_answers = true;
        let file = fixture.local_root.join("Photos/f00.txt");
        std::fs::write(&file, b"an edit").expect("edit");
        let upload = fixture.enqueue_and_lease(&file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, upload, timestamp_ms(0)),
            StartDecision::Started
        );
        // The planner asks the cloud, and the answer is on its way.
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        the_upload_waits_for_the_new_capitals(&mut fixture, &held, &file);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Photos/f00.txt")).expect("cloud file"),
            b"file number 0",
            "the upload sends nothing"
        );
    }

    #[test]
    fn an_upload_whose_folder_got_other_capitals_during_its_preflight_waits() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(1);
        held.state.lock().expect("held").hold_answers = true;
        // Both sides hold a file that the index does not know, so the
        // upload looks at the cloud object once more before it goes.
        let file = fixture.local_root.join("Photos/new.txt");
        let cloud_file = fixture.cloud_root.join("Photos/new.txt");
        std::fs::write(&file, b"written here").expect("local");
        std::fs::write(&cloud_file, b"written there").expect("cloud");
        let upload = fixture.enqueue_and_lease(&file, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, upload, timestamp_ms(0)),
            StartDecision::Started
        );
        // The planner gets its answer, and the one of the preflight is
        // on its way.
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);
        held.release();
        crate::test_wait::until("the answer to the planner", || held.waiting() == 0);
        held.state.lock().expect("held").hold = true;
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);
        assert!(
            fixture
                .executor
                .active
                .values()
                .all(|execution| matches!(execution.stage, ActiveStage::UploadPreflight { .. }))
        );

        // The folder got other capitals: a cloud that matches names
        // exactly has nothing at the old path now.
        std::fs::remove_file(&cloud_file).expect("gone from the old path");
        the_upload_waits_for_the_new_capitals(&mut fixture, &held, &file);
        assert!(!cloud_file.exists(), "the upload sends nothing");
    }

    /// The cloud gives `Photos` other capitals while the upload of
    /// `file` waits for an answer, and its rename here waits for a walk.
    /// The answer comes, and the upload goes back to the queue.
    fn the_upload_waits_for_the_new_capitals(fixture: &mut Fixture, held: &Held, file: &Path) {
        let photos = fixture.local_root.join("PHOTOS");
        fixture
            .spelling_waits
            .left_to_a_walk(&photos, 1, fixture_now());
        held.release();
        let report = fixture.run_on_worker_threads();

        assert_eq!(report.completed, 0);
        assert_eq!(report.failed, 0);
        let waiting = fixture
            .state_db
            .lease_next_ready(fixture_now() + Duration::from_secs(600))
            .expect("lease")
            .expect("the upload waits");
        assert_eq!(waiting.path, file);
        assert_eq!(
            waiting.last_error.as_deref(),
            Some(constants::engine::SPELLING_WAIT_REASON)
        );
        assert_eq!(waiting.tries(), 0, "a wait, and no failed try");
    }

    #[test]
    fn a_local_folder_is_not_removed_on_an_answer_older_than_an_upload_into_it() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        held.state.lock().expect("held").hold_answers = true;
        let photos = fixture.local_root.join("Photos");
        // The cloud removed the folder with what it held.
        std::fs::remove_dir_all(fixture.cloud_root.join("Photos")).expect("removed in the cloud");
        let removal = fixture.enqueue_and_lease(&photos, PendingIntentKind::ApplyRemoteDelete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, removal, timestamp_ms(0)),
            StartDecision::Started
        );
        // The cloud answered "no folder", and the answer is on its way.
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        // An upload of this device completes in that time: the cloud
        // holds the folder again with the new file, and the index has
        // the row of the file.
        let new_file = photos.join("new.txt");
        std::fs::write(&new_file, b"a new file").expect("new file");
        std::fs::create_dir_all(fixture.cloud_root.join("Photos")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("Photos/new.txt"), b"a new file")
            .expect("the upload landed");
        let modified = std::fs::metadata(&new_file)
            .and_then(|metadata| metadata.modified())
            .ok();
        fixture
            .state_db
            .set_sync_index(
                &new_file,
                &hash_hex_of_bytes(b"a new file"),
                10,
                modified,
                None,
                "op-mine",
                fixture_now(),
            )
            .expect("the row of the upload");

        held.release();
        let report = fixture.run_on_worker_threads();

        assert!(
            new_file.exists(),
            "the cloud holds the file: the answer was older than its upload"
        );
        assert!(photos.join("f00.txt").exists(), "nothing was removed");
        assert_eq!(report.completed, 0, "the cloud is asked again");
        assert_eq!(report.failed, 0);

        // The next look finds the folder in the cloud: the removal is
        // out of date, and the folder stays.
        held.state.lock().expect("held").hold_answers = false;
        let again = fixture
            .state_db
            .lease_next_ready(fixture_now() + Duration::from_secs(600))
            .expect("lease")
            .expect("the removal asks again");
        assert_eq!(again.kind, PendingIntentKind::ApplyRemoteDelete);
        assert_eq!(again.attempt_count, 0, "a wait, and no failed try");
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, again, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_on_worker_threads();
        assert_eq!(report.completed, 1);
        assert!(new_file.exists() && photos.join("f00.txt").exists());
    }

    /// The one queued removal that a cloud deletion asked for.
    fn queued_cloud_deletion(fixture: &Fixture) -> DurableIntentRecord {
        fixture
            .state_db
            .list_queue_intents(100)
            .expect("queue")
            .into_iter()
            .find(|intent| intent.kind == PendingIntentKind::ApplyRemoteDelete)
            .expect("the removal is in the queue")
    }

    #[test]
    fn a_cloud_deletion_asks_nothing_while_the_cloud_may_still_remove() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        held.state.lock().expect("held").hold_answers = true;
        let photos = fixture.local_root.join("Photos");
        std::fs::remove_dir_all(fixture.cloud_root.join("Photos")).expect("removed in the cloud");
        fixture.cloud_removals_settle_in = Some(Duration::from_secs(2));
        let removal = fixture.enqueue_and_lease(&photos, PendingIntentKind::ApplyRemoteDelete);
        let tries = removal.tries();
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, removal, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_on_worker_threads();

        assert_eq!(held.waiting(), 0, "the cloud is not asked");
        assert_eq!((report.completed, report.failed), (0, 0));
        assert!(photos.join("f00.txt").exists());
        let waiting = queued_cloud_deletion(&fixture);
        assert_eq!(
            waiting.last_error.as_deref(),
            Some(constants::engine::CLOUD_REMOVAL_WAIT_REASON)
        );
        assert_eq!(waiting.available_at, fixture_now() + Duration::from_secs(2));
        assert_eq!(
            waiting.tries(),
            tries,
            "the wait is no try and no counted wait"
        );
    }

    #[test]
    fn a_removal_that_the_feed_reports_while_the_cloud_is_asked_holds_the_local_removal() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        held.state.lock().expect("held").hold_answers = true;
        let photos = fixture.local_root.join("Photos");
        std::fs::remove_dir_all(fixture.cloud_root.join("Photos")).expect("removed in the cloud");
        let removal = fixture.enqueue_and_lease(&photos, PendingIntentKind::ApplyRemoteDelete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, removal, timestamp_ms(0)),
            StartDecision::Started
        );
        // The cloud answered "no folder", and the answer is on its way
        // when the feed reports that the cloud removes.
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);
        fixture.cloud_removals_settle_in = Some(Duration::from_secs(3));
        held.release();
        let report = fixture.run_on_worker_threads();

        assert_eq!((report.completed, report.failed), (0, 0));
        assert!(photos.join("f00.txt").exists() && photos.join("f01.txt").exists());
        assert_eq!(
            queued_cloud_deletion(&fixture).last_error.as_deref(),
            Some(constants::engine::CLOUD_REMOVAL_WAIT_REASON)
        );

        // The cloud stopped, and the folder is gone from it: the
        // deletion is carried out.
        fixture.cloud_removals_settle_in = None;
        held.state.lock().expect("held").hold_answers = false;
        let again = fixture
            .state_db
            .lease_next_ready(fixture_now() + Duration::from_secs(3))
            .expect("lease")
            .expect("the removal looks again");
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, again, timestamp_ms(0)),
            StartDecision::Started
        );
        let report = fixture.run_on_worker_threads();
        assert_eq!(report.completed, 1);
        assert!(!photos.exists());
    }

    #[test]
    fn the_move_of_a_renamed_folder_waits_for_a_deletion_in_work_under_its_old_name() {
        // Seventeen files: the last one is past the files that the
        // evidence for a renamed folder reads.
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(17);
        let removed = fixture.local_root.join("Photos/f16.txt");
        std::fs::remove_file(&removed).expect("removed here");
        let deletion = fixture.enqueue_and_lease(&removed, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, deletion, timestamp_ms(0)),
            StartDecision::Started
        );
        // The deletion is at the provider, and has not come back.
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        std::fs::rename(
            fixture.local_root.join("Photos"),
            fixture.local_root.join("Pics"),
        )
        .expect("local rename");
        let carrier = start_the_move_of_the_renamed_folder(&mut fixture);
        fixture
            .run_on_worker_threads_until(|fixture| fixture.executor.snapshot().active_total == 1);

        assert!(held.moves().is_empty(), "the move is not sent");
        assert_eq!(fixture.state_db.name_carries().expect("read").len(), 1);
        let photos = fixture.local_root.join("Photos");
        assert!(
            fixture
                .state_db
                .sync_index(&photos.join("f16.txt"))
                .expect("read")
                .is_some(),
            "the row of the deletion in work is where it was"
        );

        // The deletion ends, and takes its row with it.
        held.release();
        fixture.run_on_worker_threads();
        assert!(!fixture.cloud_root.join("Photos/f16.txt").exists());

        // The move is sent now. No row follows the folder for the file
        // that is gone: such a row would say that the cloud deleted a
        // file of the new name.
        run_the_move_that_waited(&mut fixture, &carrier);

        assert_eq!(
            held.moves(),
            vec![("Photos".to_string(), "Pics".to_string())]
        );
        let pics = fixture.local_root.join("Pics");
        let row = |path: PathBuf| fixture.state_db.sync_index(&path).expect("read");
        assert!(row(pics.join("f00.txt")).is_some() && row(pics.join("f15.txt")).is_some());
        assert!(row(pics.join("f16.txt")).is_none());
        assert!(
            !fixture
                .state_db
                .sync_index_has_rows_under(&photos)
                .expect("read")
        );
        assert!(fixture.state_db.name_carries().expect("read").is_empty());
    }

    #[test]
    fn an_upload_in_work_under_the_new_name_leaves_the_folder_to_its_files() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        let pics = fixture.local_root.join("Pics");
        let photos = fixture.local_root.join("Photos");
        // A file that is new goes to the cloud under the new name of
        // the folder before anything paired the two names.
        std::fs::rename(&photos, &pics).expect("local rename");
        std::fs::write(pics.join("new.txt"), b"a new file").expect("new file");
        let upload = fixture.enqueue_and_lease(&pics.join("new.txt"), PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, upload, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        start_the_move_of_the_renamed_folder(&mut fixture);
        fixture
            .run_on_worker_threads_until(|fixture| fixture.executor.snapshot().active_total == 1);

        // The upload makes the folder in the cloud, so a move to that
        // name would be refused: it is not asked for, and not waited
        // for either.
        assert!(held.moves().is_empty());
        assert!(fixture.state_db.name_carries().expect("read").is_empty());
        held.release();
        fixture.run_on_worker_threads();
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Pics/new.txt")).expect("uploaded"),
            b"a new file"
        );
        // The rows stay under the old name: each file is still paired
        // with its cloud object.
        assert!(
            fixture
                .state_db
                .sync_index(&photos.join("f00.txt"))
                .expect("read")
                .is_some()
        );
        assert!(fixture.cloud_root.join("Photos/f00.txt").exists());
    }

    /// Starts the intent that the queue holds for the move of the
    /// folder again, after its wait, and runs it to its end.
    fn run_the_move_that_waited(fixture: &mut Fixture, carrier: &DurableIntentRecord) {
        // Other work can be in the queue by now (the comparison of a
        // folder that a removal left on this device): it is leased and
        // left alone.
        let again = loop {
            let next = fixture
                .state_db
                .lease_next_ready(fixture_now() + Duration::from_secs(60))
                .expect("lease")
                .expect("the move waits in the queue");
            if next.id == carrier.id {
                break next;
            }
        };
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, again, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads();
    }

    #[test]
    fn the_move_of_a_renamed_folder_waits_for_a_file_move_that_takes_from_it() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        held.state.lock().expect("held").hold_moves = true;
        let (photos, pics) = (
            fixture.local_root.join("Photos"),
            fixture.local_root.join("Pics"),
        );
        std::fs::rename(&photos, &pics).expect("local rename");
        // A copy of a file of the folder, made somewhere else. Nothing
        // paired the folder yet, so the copy takes the cloud object of
        // the file as its own: a move of that object, on its way.
        let copy = fixture.local_root.join("Other/copy.txt");
        std::fs::create_dir_all(copy.parent().expect("parent")).expect("folder");
        std::fs::write(&copy, b"file number 0").expect("copy");
        let upload = fixture.enqueue_and_lease(&copy, PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, upload, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        let carrier = start_the_move_of_the_renamed_folder(&mut fixture);
        fixture
            .run_on_worker_threads_until(|fixture| fixture.executor.snapshot().active_total == 1);
        // One request is at the provider: the move of the file. A move
        // of the folder that was sent would wait there too.
        assert_eq!(held.waiting(), 1);
        assert!(
            held.moves().is_empty(),
            "the move of the folder is not sent"
        );

        held.release();
        fixture.run_on_worker_threads();
        run_the_move_that_waited(&mut fixture, &carrier);

        assert_eq!(
            held.moves(),
            vec![
                ("Photos/f00.txt".to_string(), "Other/copy.txt".to_string()),
                ("Photos".to_string(), "Pics".to_string()),
            ]
        );
        // The row of the file that left the folder did not follow the
        // folder: with no object behind it, it would say that the cloud
        // deleted the file of this device under the new name.
        let row = |path: PathBuf| fixture.state_db.sync_index(&path).expect("read");
        assert!(row(pics.join("f00.txt")).is_none());
        assert!(row(pics.join("f01.txt")).is_some() && row(copy).is_some());
        assert!(pics.join("f00.txt").exists());
    }

    #[test]
    fn a_copy_takes_no_cloud_object_from_a_folder_that_is_owed_a_move() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        held.release();
        let (photos, pics) = (
            fixture.local_root.join("Photos"),
            fixture.local_root.join("Pics"),
        );
        std::fs::rename(&photos, &pics).expect("local rename");
        owe_the_move(&mut fixture, &pics, &photos, &photos);
        let copy = fixture.local_root.join("Other/copy.txt");
        std::fs::create_dir_all(copy.parent().expect("parent")).expect("folder");
        std::fs::write(&copy, b"file number 0").expect("copy");
        fixture
            .state_db
            .enqueue_intent(&copy, PendingIntentKind::Upload, timestamp_ms(0))
            .expect("enqueue");
        let upload = fixture
            .state_db
            .list_queue_intents(8)
            .expect("queue")
            .into_iter()
            .find(|intent| intent.path == copy)
            .expect("the upload of the copy");
        let leased = loop {
            let next = fixture
                .state_db
                .lease_next_ready(fixture_now())
                .expect("lease")
                .expect("an intent");
            if next.id == upload.id {
                break next;
            }
        };
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, leased, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads();

        // The copy is sent as a file of its own. The object of the
        // folder stays where the index rows say it is.
        assert!(held.moves().is_empty(), "{:?}", held.moves());
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Other/copy.txt")).expect("uploaded"),
            b"file number 0"
        );
        assert!(fixture.cloud_root.join("Photos/f00.txt").exists());
        assert!(
            fixture
                .state_db
                .sync_index(&photos.join("f00.txt"))
                .expect("read")
                .is_some()
        );
    }

    /// Gives each of the `files` synced files of
    /// [`fixture_with_a_synced_folder_and_held_work`] an id, the same in
    /// the index and in the cloud: `id-f00`, `id-f01`, and on.
    fn give_the_synced_files_ids(fixture: &mut Fixture, held: &Held, files: usize) {
        let mut state = held.state.lock().expect("held");
        for number in 0..files {
            let name = format!("Photos/f{number:02}.txt");
            let id = format!("id-f{number:02}");
            fixture
                .state_db
                .set_sync_index_remote_id(&fixture.local_root.join(&name), &id)
                .expect("record the id");
            state.ids.insert(name, id);
        }
    }

    #[test]
    fn a_transfer_gives_the_index_the_id_of_a_folder_only_where_it_knows_nothing_of_it() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(1);
        held.release();
        let root = fixture.local_root.clone();
        let folder = |path: &str, id: &str| (RemotePath::new(path).expect("path"), id.to_string());
        let id_of = |fixture: &Fixture, path: &str| {
            fixture
                .state_db
                .synced_folder_id(&root.join(path))
                .expect("read")
        };

        // A folder that holds the rows of other files: they can be the
        // files of a folder that the cloud replaced since.
        let new_file = root.join("Photos/new.txt");
        record_folder_ids(
            &mut fixture.state_db,
            Some(&root),
            &new_file,
            &[folder("Photos", "id-other")],
            timestamp_ms(0),
        );
        assert_eq!(id_of(&fixture, "Photos"), None);

        // The first transfer into new folders: the row of its own file
        // is the only one under them.
        let deep = root.join("New/Deep/one.txt");
        fixture
            .state_db
            .set_sync_index(&deep, "hash", 3, None, None, "op-mine", timestamp_ms(0))
            .expect("the row of the transfer");
        record_folder_ids(
            &mut fixture.state_db,
            Some(&root),
            &deep,
            &[folder("New", "id-new"), folder("New/Deep", "id-deep")],
            timestamp_ms(0),
        );
        assert_eq!(id_of(&fixture, "New").as_deref(), Some("id-new"));
        assert_eq!(id_of(&fixture, "New/Deep").as_deref(), Some("id-deep"));

        // An id that the index holds stays, and a folder that is not
        // above the file of the transfer gets nothing.
        record_folder_ids(
            &mut fixture.state_db,
            Some(&root),
            &deep,
            &[
                folder("New", "id-another"),
                folder("Elsewhere", "id-elsewhere"),
            ],
            timestamp_ms(0),
        );
        assert_eq!(id_of(&fixture, "New").as_deref(), Some("id-new"));
        assert_eq!(id_of(&fixture, "Elsewhere"), None);
    }

    #[test]
    fn an_owed_folder_move_moves_the_cloud_folder_whose_files_the_index_holds() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        held.release();
        give_the_synced_files_ids(&mut fixture, &held, 2);
        std::fs::rename(
            fixture.local_root.join("Photos"),
            fixture.local_root.join("Pics"),
        )
        .expect("local rename");

        start_the_move_of_the_renamed_folder(&mut fixture);
        fixture.run_on_worker_threads();

        assert_eq!(
            held.moves(),
            vec![("Photos".to_string(), "Pics".to_string())]
        );
    }

    #[test]
    fn an_owed_folder_move_leaves_alone_another_cloud_object_under_the_old_name() {
        // The cloud removed the folder and made another one under its
        // name. The index knows the folder by its own id, or by the ids
        // of its files, and one file that is another object is enough.
        // A look at the files waits for the feed one time first: the
        // feed may say that the file left.
        for folder_id in [true, false] {
            let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
            held.release();
            give_the_synced_files_ids(&mut fixture, &held, 2);
            let photos = fixture.local_root.join("Photos");
            {
                let mut state = held.state.lock().expect("held");
                if folder_id {
                    state
                        .ids
                        .insert("Photos".to_string(), "id-another".to_string());
                } else {
                    state
                        .ids
                        .insert("Photos/f01.txt".to_string(), "id-another".to_string());
                }
            }
            if folder_id {
                fixture
                    .state_db
                    .record_synced_folder(&photos, "id-photos", timestamp_ms(0))
                    .expect("record the folder");
            }
            std::fs::rename(&photos, fixture.local_root.join("Pics")).expect("local rename");

            let carrier = start_the_move_of_the_renamed_folder(&mut fixture);
            fixture.run_on_worker_threads();
            if !folder_id {
                assert_eq!(
                    fixture.state_db.name_carries().expect("read").len(),
                    1,
                    "the move waits for the feed"
                );
                the_feed_answers(&mut fixture);
                after_a_window(&mut fixture, &carrier);
            }

            assert!(held.moves().is_empty(), "{:?}", held.moves());
            assert!(fixture.cloud_root.join("Photos/f01.txt").exists());
            // The files go one by one: the rows stay where the index
            // had them, and nothing is owed as one move any more.
            assert!(fixture.state_db.name_carries().expect("read").is_empty());
            assert!(
                fixture
                    .state_db
                    .sync_index(&photos.join("f00.txt"))
                    .expect("read")
                    .is_some()
            );
        }
    }

    /// A folder of `files` synced files that the index knows by their
    /// ids, of which the cloud removed the first `removed`, renamed to
    /// `Pics` on this device. The first look at the files refuses, and
    /// the move waits for the feed. With `queued`, the removals that the
    /// feed reported wait in the queue.
    fn second_look_at_a_folder_that_the_cloud_took_files_from(
        files: usize,
        removed: usize,
        queued: bool,
    ) -> (Fixture, HeldWork, DurableIntentRecord) {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(files);
        held.release();
        give_the_synced_files_ids(&mut fixture, &held, files);
        let photos = fixture.local_root.join("Photos");
        for number in 0..removed {
            let name = format!("Photos/f{number:02}.txt");
            std::fs::remove_file(fixture.cloud_root.join(&name)).expect("cloud removal");
            held.state.lock().expect("held").ids.remove(&name);
        }
        std::fs::rename(&photos, fixture.local_root.join("Pics")).expect("local rename");

        let carrier = start_the_move_of_the_renamed_folder(&mut fixture);
        if queued {
            for number in 0..removed {
                // Not ready before the end of the test: it waits in the
                // queue.
                fixture
                    .state_db
                    .enqueue_intent(
                        &photos.join(format!("f{number:02}.txt")),
                        PendingIntentKind::ApplyRemoteDelete,
                        fixture_now() + Duration::from_secs(3_600),
                    )
                    .expect("the removal from the feed");
            }
        }
        fixture.run_on_worker_threads();
        assert!(held.moves().is_empty(), "{:?}", held.moves());
        assert_eq!(
            move_waits_for_the_feed(&fixture, &carrier),
            Some(FOLDER_MOVE_WAITS_FOR_THE_FEED)
        );
        (fixture, held, carrier)
    }

    /// Why the move of the folder waits in the queue, or `None` when it
    /// waits no more.
    fn move_waits_for_the_feed(
        fixture: &Fixture,
        carrier: &DurableIntentRecord,
    ) -> Option<&'static str> {
        let carried = !fixture.state_db.name_carries().expect("read").is_empty();
        let waits = fixture
            .state_db
            .list_queue_intents(64)
            .expect("queue")
            .iter()
            .any(|intent| {
                intent.id == carrier.id
                    && intent.last_error.as_deref() == Some(FOLDER_MOVE_WAITS_FOR_THE_FEED)
            });
        (carried && waits).then_some(FOLDER_MOVE_WAITS_FOR_THE_FEED)
    }

    /// A read of the feed that started after the refusal answers.
    fn the_feed_answers(fixture: &mut Fixture) {
        fixture.feed_reads.started += 1;
        fixture.feed_reads.answered = fixture.feed_reads.started;
    }

    /// Runs the move of the folder again after one settle window.
    fn after_a_window(fixture: &mut Fixture, carrier: &DurableIntentRecord) {
        fixture.now += Duration::from_secs(constants::engine::MOVE_SETTLE_DELAY_SECONDS);
        run_the_move_that_waited(fixture, carrier);
    }

    #[test]
    fn a_file_that_the_feed_says_the_cloud_removed_leaves_only_the_second_look_at_a_folder() {
        // The removal from the feed is in the queue, and the first look
        // asks for the file all the same. The look after the wait for
        // the feed leaves it out.
        let (mut fixture, held, carrier) =
            second_look_at_a_folder_that_the_cloud_took_files_from(4, 1, true);

        the_feed_answers(&mut fixture);
        after_a_window(&mut fixture, &carrier);
        assert_eq!(
            held.moves(),
            vec![("Photos".to_string(), "Pics".to_string())]
        );
        assert!(fixture.cloud_root.join("Pics/f01.txt").exists());
    }

    #[test]
    fn the_second_look_at_a_folder_moves_it_with_the_share_of_files_that_a_pairing_needs() {
        // 3 of 4 files are left, and 12 of 16.
        for (files, removed) in [(4, 1), (16, 4)] {
            let (mut fixture, held, carrier) =
                second_look_at_a_folder_that_the_cloud_took_files_from(files, removed, true);

            the_feed_answers(&mut fixture);
            after_a_window(&mut fixture, &carrier);
            assert_eq!(
                held.moves(),
                vec![("Photos".to_string(), "Pics".to_string())],
                "{removed} of {files} removed"
            );
        }
    }

    #[test]
    fn the_second_look_at_a_folder_refuses_for_good_with_fewer_files_left() {
        for (files, removed) in [(2, 1), (4, 2), (16, 5)] {
            let (mut fixture, held, carrier) =
                second_look_at_a_folder_that_the_cloud_took_files_from(files, removed, true);

            the_feed_answers(&mut fixture);
            after_a_window(&mut fixture, &carrier);
            assert!(held.moves().is_empty(), "{removed} of {files} removed");
            // The files go one by one: the rows stay where the index
            // had them, and nothing is owed as one move any more.
            assert_eq!(move_waits_for_the_feed(&fixture, &carrier), None);
            assert!(fixture.state_db.name_carries().expect("read").is_empty());
            let left = format!("Photos/f{removed:02}.txt");
            assert!(
                fixture
                    .state_db
                    .sync_index(&fixture.local_root.join(&left))
                    .expect("read")
                    .is_some()
            );
            assert!(fixture.cloud_root.join(&left).exists());
        }
    }

    #[test]
    fn the_second_look_at_a_folder_with_none_of_its_files_left_refuses() {
        // The folder under the old name has no id here, as a folder
        // that another device made there may have. A look with no file
        // to compare would take it.
        let (mut fixture, held, carrier) =
            second_look_at_a_folder_that_the_cloud_took_files_from(2, 2, true);

        the_feed_answers(&mut fixture);
        after_a_window(&mut fixture, &carrier);
        assert!(held.moves().is_empty(), "{:?}", held.moves());
        assert!(fixture.state_db.name_carries().expect("read").is_empty());
        assert!(fixture.cloud_root.join("Photos").exists());
    }

    #[test]
    fn the_second_look_at_a_folder_waits_one_more_window_when_a_read_of_the_feed_failed() {
        let (mut fixture, held, carrier) =
            second_look_at_a_folder_that_the_cloud_took_files_from(4, 1, true);

        // No read answered since the refusal: what the feed said is not
        // known yet.
        after_a_window(&mut fixture, &carrier);
        assert!(held.moves().is_empty(), "{:?}", held.moves());
        assert_eq!(
            move_waits_for_the_feed(&fixture, &carrier),
            Some(FOLDER_MOVE_WAITS_FOR_THE_FEED)
        );

        the_feed_answers(&mut fixture);
        after_a_window(&mut fixture, &carrier);
        assert_eq!(
            held.moves(),
            vec![("Photos".to_string(), "Pics".to_string())]
        );
    }

    #[test]
    fn the_second_look_at_a_folder_comes_after_the_last_window_when_no_read_answers() {
        // The feed never says that the file left.
        let (mut fixture, held, carrier) =
            second_look_at_a_folder_that_the_cloud_took_files_from(4, 1, false);

        for window in 1..constants::engine::MOVE_SETTLE_MAX_DEFERRALS {
            after_a_window(&mut fixture, &carrier);
            assert_eq!(
                move_waits_for_the_feed(&fixture, &carrier),
                Some(FOLDER_MOVE_WAITS_FOR_THE_FEED),
                "window {window}"
            );
        }
        after_a_window(&mut fixture, &carrier);
        assert!(held.moves().is_empty(), "{:?}", held.moves());
        assert_eq!(
            move_waits_for_the_feed(&fixture, &carrier),
            None,
            "the refusal of the second look is final"
        );
        assert!(fixture.state_db.name_carries().expect("read").is_empty());
    }

    #[test]
    fn an_upload_into_a_folder_that_the_cloud_made_again_leaves_the_index_its_folder_id() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        held.release();
        give_the_synced_files_ids(&mut fixture, &held, 2);
        let photos = fixture.local_root.join("Photos");
        fixture
            .state_db
            .record_synced_folder(&photos, "id-photos", timestamp_ms(0))
            .expect("record the folder");
        // The cloud removed the folder and made another one under its
        // name, which a new file of this device goes up into.
        held.state
            .lock()
            .expect("held")
            .ids
            .insert("Photos".to_string(), "id-another".to_string());
        let new_file = photos.join("new.txt");
        std::fs::write(&new_file, b"a new note").expect("a new file");
        let upload = fixture.enqueue_and_lease(&new_file, PendingIntentKind::Upload);
        start(&mut fixture, upload);
        fixture.run_on_worker_threads();
        assert!(fixture.cloud_root.join("Photos/new.txt").exists());
        assert_eq!(
            fixture
                .state_db
                .synced_folder_id(&photos)
                .expect("read")
                .as_deref(),
            Some("id-photos"),
            "the index keeps the id of the folder that its rows are the files of"
        );

        // A rename of the folder here moves no cloud folder: the files
        // go one by one.
        std::fs::rename(&photos, fixture.local_root.join("Pics")).expect("local rename");
        start_the_move_of_the_renamed_folder(&mut fixture);
        fixture.run_on_worker_threads();
        assert!(held.moves().is_empty(), "{:?}", held.moves());
        assert!(fixture.state_db.name_carries().expect("read").is_empty());
    }

    #[test]
    fn an_owed_folder_move_needs_ids_in_the_index_where_the_cloud_has_ids() {
        // The rows of the folder hold no id, and the cloud knows its
        // objects by id: nothing says that the folder there is the one
        // that this device synced.
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        held.release();
        held.state
            .lock()
            .expect("held")
            .ids
            .insert("Photos".to_string(), "id-photos".to_string());
        std::fs::rename(
            fixture.local_root.join("Photos"),
            fixture.local_root.join("Pics"),
        )
        .expect("local rename");

        start_the_move_of_the_renamed_folder(&mut fixture);
        fixture.run_on_worker_threads();

        assert!(held.moves().is_empty(), "{:?}", held.moves());
        assert!(fixture.state_db.name_carries().expect("read").is_empty());
    }

    #[test]
    fn an_owed_folder_move_leaves_out_the_files_that_this_device_holds_under_another_name() {
        // The cloud holds each file under a name in other capitals, so
        // a look under the name of this device finds another object or
        // none. The other files tell the folder; with none left, the
        // index holds no id for the move, and only a cloud folder with
        // no id moves.
        for (aliased, folder_id, moves) in [
            (vec![1], false, true),
            (vec![0, 1], false, true),
            (vec![0, 1], true, false),
        ] {
            let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
            held.release();
            give_the_synced_files_ids(&mut fixture, &held, 2);
            for number in &aliased {
                let (local, cloud) = (
                    format!("Photos/f{number:02}.txt"),
                    format!("Photos/F{number:02}.txt"),
                );
                fixture
                    .state_db
                    .record_name_alias(
                        &cloud,
                        &fixture.local_root.join(&local),
                        "hash",
                        timestamp_ms(0),
                    )
                    .expect("record the alias");
                let mut state = held.state.lock().expect("held");
                let id = state.ids.remove(&local).expect("an id");
                state.ids.insert(cloud, id);
            }
            if folder_id {
                held.state
                    .lock()
                    .expect("held")
                    .ids
                    .insert("Photos".to_string(), "id-photos".to_string());
            }
            std::fs::rename(
                fixture.local_root.join("Photos"),
                fixture.local_root.join("Pics"),
            )
            .expect("local rename");

            start_the_move_of_the_renamed_folder(&mut fixture);
            fixture.run_on_worker_threads();

            let expected = if moves {
                vec![("Photos".to_string(), "Pics".to_string())]
            } else {
                Vec::new()
            };
            assert_eq!(held.moves(), expected, "aliased {aliased:?}");
        }
    }

    #[test]
    fn a_renamed_file_is_uploaded_when_another_object_has_its_old_name() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(1);
        held.release();
        give_the_synced_files_ids(&mut fixture, &held, 1);
        held.state
            .lock()
            .expect("held")
            .ids
            .insert("Photos/f00.txt".to_string(), "id-another".to_string());
        let new = fixture.local_root.join("Photos/g00.txt");
        std::fs::rename(fixture.local_root.join("Photos/f00.txt"), &new).expect("local rename");

        let upload = fixture.enqueue_and_lease(&new, PendingIntentKind::Upload);
        start(&mut fixture, upload);
        fixture.run_on_worker_threads();

        assert!(held.moves().is_empty(), "{:?}", held.moves());
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Photos/g00.txt")).expect("the new name"),
            b"file number 0"
        );
        assert!(fixture.cloud_root.join("Photos/f00.txt").exists());
    }

    /// The fixture of [`fixture_with_a_synced_folder_and_held_work`]
    /// with one file, renamed on this device from `Photos/f00.txt` to
    /// `Photos/g00.txt`, and a provider that removes by id.
    fn fixture_with_a_renamed_file_and_deletion_by_id() -> (Fixture, HeldWork, PathBuf, PathBuf) {
        let (fixture, held) = fixture_with_a_synced_folder_and_held_work(1);
        held.state.lock().expect("held").delete_by_id = true;
        let (old, new) = (
            fixture.local_root.join("Photos/f00.txt"),
            fixture.local_root.join("Photos/g00.txt"),
        );
        std::fs::rename(&old, &new).expect("local rename");
        (fixture, held, old, new)
    }

    /// Leases the deletion of `path` with its waits for the create of
    /// a rename spent: it looks at the cloud when it is planned, also
    /// while an upload of its size waits.
    fn lease_the_deletion_that_waited(fixture: &mut Fixture, path: &Path) -> DurableIntentRecord {
        fixture.now = fixture.now.max(timestamp_ms(
            constants::engine::RENAME_HALF_WAIT_MAX_SECONDS * 1_000,
        ));
        let mut leased = fixture.enqueue_and_lease(path, PendingIntentKind::Delete);
        while leased.tries() < constants::engine::MOVE_SETTLE_MAX_DEFERRALS {
            fixture
                .state_db
                .defer_leased(leased.id, timestamp_ms(0), "settled")
                .expect("defer");
            leased = fixture
                .state_db
                .lease_next_ready(fixture_now())
                .expect("lease")
                .expect("the deletion");
        }
        leased
    }

    fn start(fixture: &mut Fixture, intent: DurableIntentRecord) {
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, intent, timestamp_ms(0)),
            StartDecision::Started
        );
    }

    #[test]
    fn a_renamed_file_is_uploaded_when_the_deletion_of_its_old_name_is_on_its_way() {
        let (mut fixture, held, old, new) = fixture_with_a_renamed_file_and_deletion_by_id();
        // The deletion of the old name compared the cloud object, and
        // its request is at the provider.
        let deletion = lease_the_deletion_that_waited(&mut fixture, &old);
        start(&mut fixture, deletion);
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        let upload = fixture.enqueue_and_lease(&new, PendingIntentKind::Upload);
        start(&mut fixture, upload);
        // The file under the new name is sent as an upload, which waits
        // at the provider too. A move would land at once.
        fixture.run_on_worker_threads_until(|fixture| {
            held.waiting() == 2
                || (!held.moves().is_empty() && fixture.executor.snapshot().active_total == 1)
        });
        held.release();
        fixture.run_on_worker_threads();

        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Photos/g00.txt")).expect("the new name"),
            b"file number 0"
        );
        assert!(!fixture.cloud_root.join("Photos/f00.txt").exists());
        assert!(held.moves().is_empty(), "{:?}", held.moves());
    }

    #[test]
    fn the_deletion_of_an_old_name_waits_for_the_move_that_takes_its_object() {
        let (mut fixture, held, old, new) = fixture_with_a_renamed_file_and_deletion_by_id();
        held.state.lock().expect("held").hold_moves = true;
        // The upload of the new name waits for a slot.
        let mut slots = Vec::new();
        for class in [WorkClass::Upload, WorkClass::SmallUpload] {
            while let Ok(permit) = fixture.app.try_acquire_work(class) {
                slots.push(permit);
            }
        }
        let upload = fixture.enqueue_and_lease(&new, PendingIntentKind::Upload);
        start(&mut fixture, upload);
        fixture.run_on_worker_threads_until(|fixture| {
            fixture.executor.snapshot().waiting_for_upload == 1
        });

        // The deletion of the old name starts before the move, and is
        // planned after it: it compares the object, which is still
        // there, while the move is at the provider.
        let deletion = lease_the_deletion_that_waited(&mut fixture, &old);
        start(&mut fixture, deletion);
        for permit in slots {
            fixture.app.release_work(permit);
        }
        fixture.run_on_worker_threads_until(|fixture| {
            held.waiting() == 2
                || (held.waiting() == 1 && fixture.executor.snapshot().waiting_for_upload == 1)
        });
        held.release_moves();
        fixture.run_on_worker_threads_until(|fixture| {
            held.moves().len() == 1 && fixture.executor.snapshot().upload_running <= 1
        });
        held.release();
        fixture.run_on_worker_threads();
        // The deletion went back to the queue when the move took the
        // row of its path. Its new plan finds nothing to remove.
        while let Some(next) = fixture
            .state_db
            .lease_next_ready(fixture.now + Duration::from_secs(60))
            .expect("lease")
        {
            start(&mut fixture, next);
            fixture.run_on_worker_threads();
        }

        assert_eq!(
            held.moves(),
            vec![("Photos/f00.txt".to_string(), "Photos/g00.txt".to_string())]
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Photos/g00.txt")).expect("the new name"),
            b"file number 0"
        );
        assert!(!fixture.cloud_root.join("Photos/f00.txt").exists());
    }

    #[test]
    fn a_move_withdraws_the_deletion_of_the_old_name_that_waits_in_the_queue() {
        let (mut fixture, held, old, new) = fixture_with_a_renamed_file_and_deletion_by_id();
        held.release();
        let upload = fixture.enqueue_and_lease(&new, PendingIntentKind::Upload);
        start(&mut fixture, upload);
        fixture
            .state_db
            .enqueue_intent(&old, PendingIntentKind::Delete, timestamp_ms(0))
            .expect("enqueue the deletion");
        fixture.run_on_worker_threads();
        assert_eq!(held.moves().len(), 1);
        // The move looked at its object first.
        let looks_of_the_move = held.stats().len();
        while let Some(next) = fixture
            .state_db
            .lease_next_ready(fixture_now() + Duration::from_secs(60))
            .expect("lease")
        {
            start(&mut fixture, next);
            fixture.run_on_worker_threads();
        }

        // The deletion had nothing left to remove, and asked nothing.
        assert!(
            !held.stats()[looks_of_the_move..].contains(&"Photos/f00.txt".to_string()),
            "{:?}",
            held.stats()
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Photos/g00.txt")).expect("the new name"),
            b"file number 0"
        );
    }

    /// [`fixture_with_a_renamed_file_and_deletion_by_id`], with the old
    /// name the alias of the cloud name `Photos/x00.txt`, as after a
    /// clash of two names that differ in case. Returns the path on this
    /// device whose mirror is that cloud name too.
    fn fixture_with_a_renamed_alias() -> (Fixture, HeldWork, PathBuf, PathBuf, PathBuf) {
        let (mut fixture, held, old, new) = fixture_with_a_renamed_file_and_deletion_by_id();
        std::fs::rename(
            fixture.cloud_root.join("Photos/f00.txt"),
            fixture.cloud_root.join("Photos/x00.txt"),
        )
        .expect("cloud rename");
        fixture
            .state_db
            .record_name_alias(
                "Photos/x00.txt",
                &old,
                &hash_hex_of_bytes(b"file number 0"),
                timestamp_ms(0),
            )
            .expect("alias");
        let mirror = fixture.local_root.join("Photos/x00.txt");
        (fixture, held, old, new, mirror)
    }

    #[test]
    fn a_renamed_alias_is_uploaded_when_the_deletion_of_its_cloud_name_is_on_its_way() {
        let (mut fixture, held, _old, new, mirror) = fixture_with_a_renamed_alias();
        // An answer of the user named the cloud name for removal. Its
        // deletion goes by the mirror path, on the row of what the look
        // at the answer read, and its request is at the provider.
        let remote = RemotePath::from_local(&fixture.local_root, &mirror).expect("cloud path");
        let looked = fixture
            .app
            .provider()
            .stat(&remote)
            .expect("the look")
            .expect("the cloud name");
        fixture
            .state_db
            .set_sync_index_from_a_look(
                &mirror,
                looked.size_bytes,
                looked.modified_at,
                looked.content_hash.as_deref(),
                looked.op_id.as_deref(),
                looked.id.as_deref(),
                timestamp_ms(0),
            )
            .expect("the row of the look");
        fixture
            .state_db
            .enqueue_intents_coalesced_with(
                &[(mirror, PendingIntentKind::Delete, timestamp_ms(0))],
                crate::safeguards::IntentSource::Fresh,
                crate::state_db::Approval::Guards,
            )
            .expect("enqueue the deletion");
        let deletion = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("the deletion");
        start(&mut fixture, deletion);
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        let upload = fixture.enqueue_and_lease(&new, PendingIntentKind::Upload);
        start(&mut fixture, upload);
        fixture.run_on_worker_threads_until(|fixture| {
            held.waiting() == 2
                || (!held.moves().is_empty() && fixture.executor.snapshot().active_total == 1)
        });
        held.release();
        fixture.run_on_worker_threads();

        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Photos/g00.txt")).expect("the new name"),
            b"file number 0"
        );
        assert!(!fixture.cloud_root.join("Photos/x00.txt").exists());
        assert!(held.moves().is_empty(), "{:?}", held.moves());
    }

    #[test]
    fn a_move_holds_both_old_names_of_its_object_until_it_lands() {
        let (mut fixture, held, old, new, mirror) = fixture_with_a_renamed_alias();
        held.state.lock().expect("held").hold_moves = true;
        let upload = fixture.enqueue_and_lease(&new, PendingIntentKind::Upload);
        let leased = upload.clone();
        start(&mut fixture, upload);
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        // A deletion of the old name, or of the mirror of its cloud
        // name, does not start while the move runs.
        for path in [old, mirror] {
            let deletion = DurableIntentRecord {
                id: leased.id + 1,
                path,
                kind: PendingIntentKind::Delete,
                ..leased.clone()
            };
            assert_eq!(
                fixture
                    .executor
                    .try_start(&mut fixture.app, deletion, timestamp_ms(0)),
                StartDecision::PathBusy
            );
        }
        held.release();
        fixture.run_on_worker_threads();
        assert_eq!(
            held.moves(),
            vec![("Photos/x00.txt".to_string(), "Photos/g00.txt".to_string())]
        );
    }

    #[test]
    fn the_landing_of_a_move_withdraws_the_deletion_of_the_old_name_only() {
        let (mut fixture, held, old, new) = fixture_with_a_renamed_file_and_deletion_by_id();
        {
            let mut state = held.state.lock().expect("held");
            state.hold = false;
            state.hold_moves = true;
        }
        let upload = fixture.enqueue_and_lease(&new, PendingIntentKind::Upload);
        start(&mut fixture, upload);
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);
        // A deletion of the old name, and one of a path under it, wait
        // in the queue while the move runs.
        let under = old.join("inner.txt");
        for path in [&old, &under] {
            fixture
                .state_db
                .enqueue_intent(path, PendingIntentKind::Delete, timestamp_ms(0))
                .expect("enqueue");
        }
        held.release_moves();
        fixture.run_on_worker_threads();

        assert_eq!(held.moves().len(), 1);
        assert!(
            fixture
                .state_db
                .queued_kinds_at(&old)
                .expect("read")
                .is_empty()
        );
        assert_eq!(
            fixture.state_db.queued_kinds_at(&under).expect("read"),
            vec![PendingIntentKind::Delete]
        );
    }

    #[test]
    fn a_renamed_file_takes_another_old_name_when_the_deletion_of_the_first_is_on_its_way() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        held.state.lock().expect("held").delete_by_id = true;
        // Two synced files with one content leave this device, and a
        // third name gets that content.
        let (first, second, new) = (
            fixture.local_root.join("Photos/f00.txt"),
            fixture.local_root.join("Photos/f01.txt"),
            fixture.local_root.join("Photos/g00.txt"),
        );
        let body = b"file number 0";
        std::fs::write(&second, body).expect("local copy");
        std::fs::write(fixture.cloud_root.join("Photos/f01.txt"), body).expect("cloud copy");
        let modified = std::fs::metadata(&second)
            .and_then(|metadata| metadata.modified())
            .ok();
        fixture
            .state_db
            .set_sync_index(
                &second,
                &hash_hex_of_bytes(body),
                body.len() as u64,
                modified,
                None,
                "op-mine",
                timestamp_ms(0),
            )
            .expect("seed index");
        std::fs::rename(&first, &new).expect("local rename");
        std::fs::remove_file(&second).expect("local removal");
        // The deletion of the first name compared its object, and its
        // request is at the provider.
        let deletion = lease_the_deletion_that_waited(&mut fixture, &first);
        start(&mut fixture, deletion);
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        let upload = fixture.enqueue_and_lease(&new, PendingIntentKind::Upload);
        start(&mut fixture, upload);
        fixture.run_on_worker_threads_until(|fixture| {
            held.waiting() == 2
                || (!held.moves().is_empty() && fixture.executor.snapshot().active_total == 1)
        });
        held.release();
        fixture.run_on_worker_threads();

        assert_eq!(
            held.moves(),
            vec![("Photos/f01.txt".to_string(), "Photos/g00.txt".to_string())]
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Photos/g00.txt")).expect("the new name"),
            body
        );
        assert!(!fixture.cloud_root.join("Photos/f00.txt").exists());
    }

    #[test]
    fn a_save_during_the_move_of_a_renamed_file_goes_up_at_the_next_reconcile() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(1);
        held.state.lock().expect("held").hold_moves = true;
        let (old, new) = (
            fixture.local_root.join("Photos/f00.txt"),
            fixture.local_root.join("Photos/notes.txt"),
        );
        // The row vouches for both copies, as after a transfer.
        let synced_at = std::fs::metadata(&old)
            .and_then(|metadata| metadata.modified())
            .expect("the time of the file");
        fixture
            .state_db
            .set_sync_index(
                &old,
                &hash_hex_of_bytes(b"file number 0"),
                13,
                Some(synced_at),
                Some(time_of_the_object(&fixture, "Photos/f00.txt")),
                "op-mine",
                timestamp_ms(0),
            )
            .expect("seed index");
        std::fs::rename(&old, &new).expect("local rename");
        let rename = fixture.enqueue_and_lease(&new, PendingIntentKind::Rename);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, rename, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        // The hash of the file paired it with its cloud object, and the
        // move is at the provider. A program saves the file now, with
        // the same count of bytes, and no event of the save comes.
        std::fs::write(&new, b"FILE NUMBER 0").expect("the save");
        std::fs::File::options()
            .write(true)
            .open(&new)
            .and_then(|file| file.set_modified(synced_at + Duration::from_secs(2)))
            .expect("the time of the save");
        held.release();
        fixture.run_on_worker_threads();
        assert_eq!(
            held.moves(),
            vec![("Photos/f00.txt".to_string(), "Photos/notes.txt".to_string())]
        );

        // The row of the new name holds the hash from before the save.
        // It must not hold the time of the save: the quick check would
        // pass, and the save would stay on this device.
        let mut walker = crate::reconcile_walk::ReconcileWalker::new(
            &fixture.local_root,
            &fixture.local_root,
            None,
        );
        for _ in 0..64 {
            let done = walker
                .process(
                    fixture.app.provider_arc(),
                    &crate::provider_jobs::ProviderCallMode::Inline,
                    vapor_shared::SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    fixture_now(),
                    &|| true,
                )
                .expect("walk step");
            if done {
                break;
            }
        }
        let upload = fixture
            .state_db
            .lease_next_ready(fixture_now() + Duration::from_secs(60))
            .expect("lease")
            .expect("the reconcile queued the file");
        assert_eq!(
            (upload.path.clone(), upload.kind),
            (new.clone(), PendingIntentKind::Upload)
        );
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, upload, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads();
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("Photos/notes.txt")).expect("the object"),
            b"FILE NUMBER 0"
        );
    }

    #[test]
    fn a_refusal_of_a_move_that_the_cloud_took_elsewhere_meanwhile_keeps_the_move_owed() {
        // Both sides renamed the folder: this device to `Pics`, the
        // cloud to `Pictures`. The move from `Pictures` is at the
        // provider when the cloud renames the folder again, to `Images`,
        // and the report of that takes the owed move there. The refusal
        // that comes back answers a move that is no longer owed.
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        held.state.lock().expect("held").hold_moves = true;
        let (photos, pics) = (
            fixture.local_root.join("Photos"),
            fixture.local_root.join("Pics"),
        );
        std::fs::rename(&photos, &pics).expect("local rename");
        std::fs::rename(
            fixture.cloud_root.join("Photos"),
            fixture.cloud_root.join("Pictures"),
        )
        .expect("cloud rename");
        let sent = crate::state_db::NameCarry {
            new: pics.clone(),
            rows_at: photos.clone(),
            cloud_at: fixture.local_root.join("Pictures"),
        };
        owe_the_move(&mut fixture, &sent.new, &sent.rows_at, &sent.cloud_at);
        let carrier = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("the intent that makes the move");
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, carrier.clone(), timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        std::fs::rename(
            fixture.cloud_root.join("Pictures"),
            fixture.cloud_root.join("Images"),
        )
        .expect("cloud rename");
        let taken = crate::state_db::NameCarry {
            cloud_at: fixture.local_root.join("Images"),
            ..sent.clone()
        };
        assert!(
            crate::remote_move::owe_cloud_move(
                &mut fixture.state_db,
                &fixture.local_root,
                taken.clone(),
                Some(&sent),
                timestamp_ms(0),
            )
            .expect("owe")
        );
        held.release();
        fixture.run_on_worker_threads();

        assert_eq!(
            fixture.state_db.name_carries().expect("read"),
            vec![taken],
            "the move is still owed, from its new place"
        );
        assert!(
            fixture
                .state_db
                .sync_index(&photos.join("f00.txt"))
                .expect("read")
                .is_some(),
            "the rows wait for the move"
        );
        run_the_move_that_waited(&mut fixture, &carrier);
        assert_eq!(
            held.moves(),
            vec![("Images".to_string(), "Pics".to_string())]
        );
        assert!(fixture.cloud_root.join("Pics/f00.txt").exists());
        assert!(fixture.state_db.name_carries().expect("read").is_empty());
    }

    #[test]
    fn a_failure_that_passes_between_the_waits_of_a_folder_move_spends_none_of_them() {
        // This device renamed the folder, and the cloud has none under
        // the old name: the move waits for the changes feed, a set count
        // of times. A request that never reached the cloud is no answer
        // of the cloud, and the count stays as it was.
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        held.release();
        std::fs::rename(
            fixture.local_root.join("Photos"),
            fixture.local_root.join("Pics"),
        )
        .expect("local rename");
        std::fs::remove_dir_all(fixture.cloud_root.join("Photos")).expect("removed in the cloud");
        start_the_move_of_the_renamed_folder(&mut fixture);
        fixture.run_on_worker_threads();
        assert_eq!(held.state.lock().expect("held").move_tries, 1);
        held.state.lock().expect("held").refuse_next_move = true;

        run_the_queue_to_its_end(&mut fixture);

        // Each wait, the failure, and the try after the last wait.
        assert_eq!(
            held.state.lock().expect("held").move_tries,
            constants::engine::MOVE_SETTLE_MAX_DEFERRALS as usize + 2
        );
        assert!(
            fixture.state_db.name_carries().expect("read").is_empty(),
            "the move is given up"
        );
    }

    #[test]
    fn the_move_of_a_renamed_folder_waits_for_work_on_a_folder_above_its_new_name() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        // The cloud holds an empty folder that this device no longer
        // has, and its removal is at the provider.
        let other = fixture.local_root.join("Other");
        std::fs::create_dir(fixture.cloud_root.join("Other")).expect("cloud folder");
        let removal = fixture.enqueue_and_lease(&other, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, removal, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        // The user makes that folder again and moves the synced folder
        // into it.
        std::fs::create_dir(&other).expect("local folder");
        std::fs::rename(fixture.local_root.join("Photos"), other.join("Pics")).expect("local move");
        let carrier = start_the_move_of_the_folder_to(&mut fixture, "Other/Pics");
        fixture
            .run_on_worker_threads_until(|fixture| fixture.executor.snapshot().active_total == 1);
        assert!(
            held.moves().is_empty(),
            "the move waits for the work on the folder that it goes into"
        );

        held.release();
        fixture.run_on_worker_threads();
        run_the_move_that_waited(&mut fixture, &carrier);
        assert_eq!(
            held.moves(),
            vec![("Photos".to_string(), "Other/Pics".to_string())]
        );
        assert!(fixture.cloud_root.join("Other/Pics/f00.txt").exists());
    }

    #[test]
    fn the_deletion_of_the_old_name_leaves_the_record_of_a_rename_of_both_sides() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        held.release();
        let (photos, pics, pictures) = (
            fixture.local_root.join("Photos"),
            fixture.local_root.join("Pics"),
            fixture.local_root.join("Pictures"),
        );
        // Both sides gave the folder another name, and the report of
        // the cloud is in: the cloud object is under `Pictures`.
        std::fs::rename(&photos, &pics).expect("local rename");
        std::fs::rename(
            fixture.cloud_root.join("Photos"),
            fixture.cloud_root.join("Pictures"),
        )
        .expect("cloud rename");
        let both_renamed = crate::state_db::NameCarry {
            new: pics.clone(),
            rows_at: photos.clone(),
            cloud_at: pictures,
        };
        owe_the_move(
            &mut fixture,
            &both_renamed.new,
            &both_renamed.rows_at,
            &both_renamed.cloud_at,
        );
        let carrier = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("the intent that makes the move");

        // The deletion of the old name is planned before that intent.
        // The folder next to it holds what its index rows describe.
        let deletion = fixture.enqueue_and_lease(&photos, PendingIntentKind::Delete);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, deletion, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads();
        assert_eq!(
            fixture.state_db.name_carries().expect("read"),
            vec![both_renamed],
            "the record still says where the cloud object is"
        );
        assert!(held.moves().is_empty());

        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, carrier, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads();
        assert_eq!(
            held.moves(),
            vec![("Pictures".to_string(), "Pics".to_string())]
        );
        assert!(
            fixture
                .state_db
                .sync_index(&pics.join("f00.txt"))
                .expect("read")
                .is_some()
        );
    }

    /// The names in `directory` as the volume stores them, without the
    /// files that Vapor keeps there for itself: where a volume has no
    /// extended attributes, the tag of an object is a file next to it.
    fn stored_names_in(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .expect("read the folder")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !vapor_providers::filesystem::is_internal_file_name(name))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_change_of_capitals_waits_for_an_upload_in_work_under_the_old_name() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        if !crate::name_collision::folds_case_at(&fixture.local_root) {
            // Two names on this volume: a folder that is gone and a
            // folder that is new, with no name to carry.
            return;
        }
        let (old, new) = (
            fixture.local_root.join("Photos"),
            fixture.local_root.join("photos"),
        );
        // A new file of the folder is on its way to the cloud.
        std::fs::write(old.join("big.bin"), b"a large file").expect("new file");
        let upload = fixture.enqueue_and_lease(&old.join("big.bin"), PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, upload, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        // The folder gets other capitals, and the watcher reports a
        // file under the new spelling.
        std::fs::rename(&old, &new).expect("local rename");
        let carrier = fixture.enqueue_and_lease(&new.join("f00.txt"), PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, carrier.clone(), timestamp_ms(0)),
            StartDecision::Started
        );
        fixture
            .run_on_worker_threads_until(|fixture| fixture.executor.snapshot().active_total == 1);

        // The upload was planned under the old spelling, and records
        // its row and its echo there when it ends. The rows must be
        // there until then.
        assert!(
            held.moves().is_empty(),
            "the move is not sent while the upload runs"
        );
        let row =
            |fixture: &Fixture, path: PathBuf| fixture.state_db.sync_index(&path).expect("read");
        assert!(row(&fixture, old.join("f00.txt")).is_some());

        held.release();
        fixture.run_on_worker_threads();
        assert_eq!(stored_names_in(&fixture.cloud_root), vec!["Photos"]);
        assert!(row(&fixture, old.join("big.bin")).is_some());

        // The move is sent now, and every row follows the folder.
        run_the_move_that_waited(&mut fixture, &carrier);
        assert_eq!(
            held.moves(),
            vec![("Photos".to_string(), "photos".to_string())]
        );
        assert_eq!(stored_names_in(&fixture.cloud_root), vec!["photos"]);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("photos/big.bin")).expect("uploaded"),
            b"a large file"
        );
        for file in ["big.bin", "f00.txt", "f01.txt"] {
            assert!(row(&fixture, new.join(file)).is_some(), "{file}");
            assert!(row(&fixture, old.join(file)).is_none(), "{file}");
        }
    }

    #[test]
    fn a_change_of_capitals_waits_for_work_under_a_spelling_that_both_sides_left() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        if !crate::name_collision::folds_case_at(&fixture.local_root) {
            // Three names are three folders on this volume.
            return;
        }
        let (first, rows_at, here) = (
            fixture.local_root.join("Photos"),
            fixture.local_root.join("photos"),
            fixture.local_root.join("PHOTOS"),
        );
        // A new file of the folder is on its way to the cloud, planned
        // under the first spelling.
        std::fs::write(first.join("big.bin"), b"a large file").expect("new file");
        let upload = fixture.enqueue_and_lease(&first.join("big.bin"), PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, upload, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        // The cloud gives the folder other capitals, and the rows
        // follow it. This device gives it a third spelling, and the
        // watcher reports a file under it.
        std::fs::rename(
            fixture.cloud_root.join("Photos"),
            fixture.cloud_root.join("photos"),
        )
        .expect("cloud rename");
        fixture
            .state_db
            .rekey_sync_index_under(&first, &rows_at)
            .expect("rekey");
        std::fs::rename(&first, &here).expect("local rename");
        let carrier = fixture.enqueue_and_lease(&here.join("f00.txt"), PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, carrier.clone(), timestamp_ms(0)),
            StartDecision::Started
        );
        fixture
            .run_on_worker_threads_until(|fixture| fixture.executor.snapshot().active_total == 1);

        // The upload is under neither name of the move, only under
        // another spelling of them, and it ends in the same folder.
        assert!(
            held.moves().is_empty(),
            "the move is not sent while the upload runs"
        );

        held.release();
        fixture.run_on_worker_threads();
        run_the_move_that_waited(&mut fixture, &carrier);
        assert_eq!(
            held.moves(),
            vec![("photos".to_string(), "PHOTOS".to_string())]
        );
        assert_eq!(stored_names_in(&fixture.cloud_root), vec!["PHOTOS"]);
        for file in ["f00.txt", "f01.txt"] {
            let row = |path: PathBuf| fixture.state_db.sync_index(&path).expect("read");
            assert!(row(here.join(file)).is_some(), "{file}");
            assert!(row(rows_at.join(file)).is_none(), "{file}");
        }
    }

    #[test]
    fn a_move_to_other_capitals_does_not_wait_for_a_third_folder_where_the_volume_keeps_them_apart()
    {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        if crate::name_collision::folds_case_at(&fixture.local_root) {
            // The three spellings are one folder on this volume.
            return;
        }
        let (photos, lower, upper) = (
            fixture.local_root.join("Photos"),
            fixture.local_root.join("photos"),
            fixture.local_root.join("PHOTOS"),
        );
        // A file of another folder, whose name is a third spelling of
        // the two, is on its way to the cloud.
        std::fs::create_dir_all(&upper).expect("third folder");
        std::fs::write(upper.join("big.bin"), b"a large file").expect("new file");
        let upload = fixture.enqueue_and_lease(&upper.join("big.bin"), PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, upload, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads_until(|_| held.waiting() == 1);

        std::fs::rename(&photos, &lower).expect("local rename");
        start_the_move_of_the_folder_to(&mut fixture, "photos");
        fixture
            .run_on_worker_threads_until(|fixture| fixture.executor.snapshot().active_total == 1);

        // The move went while the upload waits at the provider.
        assert_eq!(held.waiting(), 1);
        assert_eq!(
            held.moves(),
            vec![("Photos".to_string(), "photos".to_string())]
        );
        for file in ["f00.txt", "f01.txt"] {
            let row = |path: PathBuf| fixture.state_db.sync_index(&path).expect("read");
            assert!(row(lower.join(file)).is_some(), "{file}");
            assert!(row(photos.join(file)).is_none(), "{file}");
        }
    }

    #[test]
    fn a_change_of_capitals_does_not_wait_for_an_upload_that_fails_each_time() {
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        if !crate::name_collision::folds_case_at(&fixture.local_root) {
            // Two names are two folders on this volume: there is no
            // change of capitals to carry.
            return;
        }
        {
            let mut state = held.state.lock().expect("held");
            state.hold = false;
            state.refuse_uploads = true;
        }
        let (old, new) = (
            fixture.local_root.join("Photos"),
            fixture.local_root.join("photos"),
        );
        // An upload under the folder fails, and waits in the queue for
        // its next try.
        std::fs::write(old.join("refused.bin"), b"never sent").expect("new file");
        let refused =
            fixture.enqueue_and_lease(&old.join("refused.bin"), PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, refused, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads();
        assert_eq!(fixture.state_db.queue_depth().expect("depth"), 1);

        std::fs::rename(&old, &new).expect("local rename");
        let carrier = fixture.enqueue_and_lease(&new.join("f00.txt"), PendingIntentKind::Upload);
        assert_eq!(
            fixture
                .executor
                .try_start(&mut fixture.app, carrier, timestamp_ms(0)),
            StartDecision::Started
        );
        fixture.run_on_worker_threads();

        // Work that waits in the queue holds no move: only work that
        // runs can end under the old spelling.
        assert_eq!(
            held.moves(),
            vec![("Photos".to_string(), "photos".to_string())]
        );
        assert_eq!(stored_names_in(&fixture.cloud_root), vec!["photos"]);
        assert!(
            fixture
                .state_db
                .list_queue_intents(16)
                .expect("queue")
                .iter()
                .any(|intent| intent.path.ends_with("refused.bin")),
            "the upload that fails is still in the queue"
        );
    }

    /// Leases each intent that is in the queue or comes into it, in
    /// its order, and runs it to its end. A comparison of a folder
    /// stays in the queue: no walk runs in these tests.
    fn run_the_queue_to_its_end(fixture: &mut Fixture) {
        let later = |fixture: &Fixture| fixture.now + Duration::from_secs(60);
        let mut walks = Vec::new();
        // An intent that waits is leased again at once here, with the
        // clock past a wait of the move of a folder. Work that never
        // ends must fail the test, not hold it.
        let mut leases_left = 64;
        while let Some(intent) = fixture
            .state_db
            .lease_next_ready(later(fixture))
            .expect("lease")
        {
            fixture.now += Duration::from_secs(constants::engine::MOVE_SETTLE_DELAY_SECONDS + 1);
            leases_left -= 1;
            assert!(leases_left > 0, "the queue does not come to an end");
            if intent.kind == PendingIntentKind::ReconcileSubtree {
                walks.push(intent);
                continue;
            }
            assert_eq!(
                fixture
                    .executor
                    .try_start(&mut fixture.app, intent, timestamp_ms(0)),
                StartDecision::Started
            );
            fixture.run_on_worker_threads();
        }
        for walk in walks {
            fixture
                .state_db
                .requeue_leased(walk.id, later(fixture), Some("no walk in this test"))
                .expect("back in the queue");
        }
    }

    #[test]
    fn work_that_waited_under_the_old_capitals_sends_nothing_under_them() {
        // What the queue holds when the folder gets other capitals
        // before an upload under it started. A daemon that starts
        // again in the middle is in the same state: nothing is in
        // work, and each intent is planned from its start.
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        if !crate::name_collision::folds_case_at(&fixture.local_root) {
            // Two names are two folders on this volume: there is no
            // change of capitals to carry.
            return;
        }
        held.release();
        let (old, new) = (
            fixture.local_root.join("Photos"),
            fixture.local_root.join("photos"),
        );
        std::fs::write(old.join("big.bin"), b"a large file").expect("new file");
        fixture
            .state_db
            .enqueue_intent(
                &old.join("big.bin"),
                PendingIntentKind::Upload,
                timestamp_ms(0),
            )
            .expect("enqueue under the old spelling");
        std::fs::rename(&old, &new).expect("local rename");
        fixture
            .state_db
            .enqueue_intent(
                &new.join("big.bin"),
                PendingIntentKind::Upload,
                timestamp_ms(0),
            )
            .expect("enqueue under the new spelling");

        run_the_queue_to_its_end(&mut fixture);

        // One move of the folder, made by the first intent, which then
        // sent nothing: its file is under another spelling. The second
        // intent sent the file.
        assert_eq!(
            held.moves(),
            vec![("Photos".to_string(), "photos".to_string())]
        );
        assert_eq!(stored_names_in(&fixture.cloud_root), vec!["photos"]);
        assert_eq!(
            stored_names_in(&fixture.cloud_root.join("photos")),
            vec!["big.bin", "f00.txt", "f01.txt"]
        );
        let row = |path: PathBuf| fixture.state_db.sync_index(&path).expect("read");
        for file in ["big.bin", "f00.txt", "f01.txt"] {
            assert!(row(new.join(file)).is_some(), "{file}");
            assert!(row(old.join(file)).is_none(), "{file}");
        }
    }

    #[test]
    fn a_move_that_the_cloud_made_before_a_stop_leaves_no_row_under_the_old_capitals() {
        // The daemon stopped after the cloud moved the folder and
        // before the index rows followed.
        let (mut fixture, held) = fixture_with_a_synced_folder_and_held_work(2);
        if !crate::name_collision::folds_case_at(&fixture.local_root) {
            // Two names are two folders on this volume: there is no
            // change of capitals to carry.
            return;
        }
        held.release();
        let (old, new) = (
            fixture.local_root.join("Photos"),
            fixture.local_root.join("photos"),
        );
        std::fs::rename(&old, &new).expect("local rename");
        std::fs::rename(
            fixture.cloud_root.join("Photos"),
            fixture.cloud_root.join("photos"),
        )
        .expect("the move that the cloud made");
        fixture
            .state_db
            .enqueue_intent(
                &new.join("f00.txt"),
                PendingIntentKind::Upload,
                timestamp_ms(0),
            )
            .expect("enqueue");

        run_the_queue_to_its_end(&mut fixture);

        // The cloud has no folder under the old spelling to move. The
        // rows are forgotten, which removes nothing on either side,
        // and a comparison of the folder above writes them again.
        assert!(held.moves().is_empty());
        assert!(
            !fixture
                .state_db
                .sync_index_has_rows_under(&old)
                .expect("read")
        );
        assert!(
            fixture
                .state_db
                .list_queue_intents(16)
                .expect("queue")
                .iter()
                .any(|intent| intent.kind == PendingIntentKind::ReconcileSubtree
                    && intent.path == fixture.local_root),
            "a comparison of the folder above is in the queue"
        );
        for root in [&fixture.local_root, &fixture.cloud_root] {
            assert_eq!(stored_names_in(root), vec!["photos"]);
            assert_eq!(
                stored_names_in(&root.join("photos")),
                vec!["f00.txt", "f01.txt"]
            );
        }
    }

    /// What a [`WriterDuringUpload`] does: it gets the number of the
    /// upload, from 1, the local file that the upload reads, and the
    /// cloud object that it writes.
    type WriteDuringUpload = dyn Fn(usize, &Path, &Path) + Send + Sync;

    /// Wraps the filesystem provider, and plays a writer that acts
    /// while an upload is on its way: right after the upload began.
    struct WriterDuringUpload {
        inner: FilesystemProvider,
        cloud_root: PathBuf,
        begins: Arc<std::sync::atomic::AtomicUsize>,
        writes: Box<WriteDuringUpload>,
    }

    impl vapor_providers::Provider for WriterDuringUpload {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn ensure_cloud_root(&self, dir: &str) -> Result<(), ProviderError> {
            self.inner.ensure_cloud_root(dir)
        }
        fn take_cloud_root(
            &self,
            dir: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, ProviderError> {
            self.inner.take_cloud_root(dir, identity)
        }
        fn enumerate(
            &self,
            directory: &RemotePath,
        ) -> Result<Vec<vapor_providers::RemoteEntry>, ProviderError> {
            self.inner.enumerate(directory)
        }
        fn stat(
            &self,
            path: &RemotePath,
        ) -> Result<Option<vapor_providers::RemoteEntry>, ProviderError> {
            self.inner.stat(path)
        }
        fn content_hash(&self, path: &RemotePath) -> Result<String, ProviderError> {
            self.inner.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: UploadRequest,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            use std::sync::atomic::Ordering;
            // One thread runs the test, so the count is the number of
            // this upload.
            let upload = self.begins.fetch_add(1, Ordering::SeqCst) + 1;
            let source = request.local_source.clone();
            let object = self.cloud_root.join(request.remote_path.as_str());
            let session = self.inner.begin_upload(request)?;
            (self.writes)(upload, &source, &object);
            Ok(session)
        }
        fn begin_download(
            &self,
            request: DownloadRequest,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            self.inner.begin_download(request)
        }
        fn delete(
            &self,
            path: &RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
            self.inner.delete(path, op_id, seen)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, ProviderError> {
            self.inner.poll_changes(cursor, max)
        }
    }

    /// A fixture whose uploads meet a program that writes their file,
    /// `writes` times; and its count of uploads begun.
    fn fixture_with_a_writer(writes: usize) -> (Fixture, Arc<std::sync::atomic::AtomicUsize>) {
        fixture_with_a_writer_that(move |upload, source, _| {
            use std::io::Write;
            if upload <= writes {
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(source)
                    .expect("the program opens its file")
                    .write_all(&[9_u8; 1024])
                    .expect("the program writes");
            }
        })
    }

    /// A fixture whose uploads meet `writes` right after each one
    /// began ([`WriterDuringUpload`]); and its count of uploads begun.
    fn fixture_with_a_writer_that(
        writes: impl Fn(usize, &Path, &Path) + Send + Sync + 'static,
    ) -> (Fixture, Arc<std::sync::atomic::AtomicUsize>) {
        let begins = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = begins.clone();
        let fixture = Fixture::with_provider(move |cloud_root| {
            Box::new(WriterDuringUpload {
                inner: FilesystemProvider::with_root(cloud_root).expect("provider"),
                cloud_root: cloud_root.to_path_buf(),
                begins: counted,
                writes: Box::new(writes),
            })
        });
        (fixture, begins)
    }

    /// The queue rows of the uploads of `path`.
    fn upload_rows(fixture: &Fixture, path: &Path) -> Vec<DurableIntentRecord> {
        fixture
            .state_db
            .list_queue_intents(100)
            .expect("queue rows")
            .into_iter()
            .filter(|row| row.path == path && row.kind == PendingIntentKind::Upload)
            .collect()
    }

    /// Leases the next intent that is due at `at` and runs it to its end.
    fn run_due_intent_at(fixture: &mut Fixture, at: SystemTime) {
        let intent = fixture
            .state_db
            .lease_next_ready(at)
            .expect("lease")
            .expect("an intent is due");
        assert_eq!(
            fixture.executor.try_start(&mut fixture.app, intent, at),
            StartDecision::Started
        );
        fixture.run_to_quiescence_at(at, 16);
    }

    #[test]
    fn an_upload_whose_file_changed_is_due_with_the_event_of_the_file_that_follows() {
        let (mut fixture, _) = fixture_with_a_writer(5);
        let local = fixture.local_root.join("notes.log");
        std::fs::write(&local, vec![1_u8; 64 * 1024]).expect("file");
        fixture
            .state_db
            .enqueue_intent(&local, PendingIntentKind::Upload, fixture_now())
            .expect("enqueue");
        // Five tries, and at each one the program writes while the file
        // is read.
        let mut at = fixture_now();
        for _ in 0..5 {
            at = at.max(upload_rows(&fixture, &local)[0].available_at);
            run_due_intent_at(&mut fixture, at);
        }
        let row = upload_rows(&fixture, &local).remove(0);
        assert_eq!(
            row.attempt_count, 0,
            "a file that changed spends no try: {row:?}"
        );
        assert!(
            row.available_at > at + Duration::from_secs(20),
            "the wait grew while the program wrote: {row:?}"
        );

        // The program stopped during the last try. The event of the file
        // that stays the same comes three seconds after it, inside the
        // grace in which an event is taken for the trace of a failed try.
        let event = at + Duration::from_secs(3);
        fixture
            .state_db
            .enqueue_intents_coalesced(
                &[(local.clone(), PendingIntentKind::Upload, event)],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("the event of the file");
        let rows = upload_rows(&fixture, &local);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(
            rows[0].available_at <= event,
            "the upload is due with the event, not at the end of its wait: {rows:?}"
        );
        run_due_intent_at(&mut fixture, event);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("notes.log")).expect("cloud copy"),
            std::fs::read(&local).expect("local copy")
        );
    }

    #[test]
    fn an_upload_whose_file_stayed_the_same_before_its_failure_is_due_within_one_quiet_window() {
        let (mut fixture, _) = fixture_with_a_writer(1);
        let local = fixture.local_root.join("notes.log");
        std::fs::write(&local, vec![1_u8; 64 * 1024]).expect("file");
        fixture
            .state_db
            .enqueue_intent(&local, PendingIntentKind::Upload, fixture_now())
            .expect("enqueue");
        let at = fixture_now();
        let intent = fixture
            .state_db
            .lease_next_ready(at)
            .expect("lease")
            .expect("due");
        assert_eq!(
            fixture.executor.try_start(&mut fixture.app, intent, at),
            StartDecision::Started
        );
        // The event of the file that stays the same reaches the queue
        // while the upload is still in work: no event comes after the
        // failure.
        fixture
            .state_db
            .enqueue_intents_coalesced(
                &[(
                    local.clone(),
                    PendingIntentKind::Upload,
                    at + Duration::from_secs(1),
                )],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("the event of the file");
        fixture.run_to_quiescence_at(at, 16);

        // The event made a row of its own, as the first one was not
        // pending, and that row is due with the event: the failed try
        // does not hold it back.
        let rows = upload_rows(&fixture, &local);
        assert_eq!(rows.len(), 2, "{rows:?}");
        let from_the_event = rows
            .iter()
            .find(|row| row.wait_count == 0)
            .expect("the row of the event");
        assert!(
            from_the_event.available_at <= at + Duration::from_secs(1),
            "{rows:?}"
        );
    }

    #[test]
    fn a_file_that_a_program_writes_with_no_pause_is_read_one_time_for_each_step_of_its_wait() {
        let (mut fixture, begins) = fixture_with_a_writer(usize::MAX);
        let local = fixture.local_root.join("notes.log");
        std::fs::write(&local, vec![1_u8; 64 * 1024]).expect("file");
        fixture
            .state_db
            .enqueue_intent(&local, PendingIntentKind::Upload, fixture_now())
            .expect("enqueue");
        let end = fixture_now() + Duration::from_secs(120);
        let mut at = fixture_now();
        loop {
            let row = upload_rows(&fixture, &local).remove(0);
            if row.available_at > end {
                assert_eq!(row.attempt_count, 0, "{row:?}");
                break;
            }
            at = at.max(row.available_at);
            run_due_intent_at(&mut fixture, at);
        }
        // Waits of one quiet window (4 s) at the least, each one about
        // twice the one before: seven tries fit in two minutes, with the
        // jitter of the retry policy.
        let tries = begins.load(std::sync::atomic::Ordering::SeqCst);
        assert!(tries <= 7, "{tries} uploads began in two minutes");
        assert_eq!(
            fixture.state_db.blocked_depth().expect("blocked rows"),
            0,
            "a file that a program writes is not a file that cannot sync"
        );
    }

    #[test]
    fn the_first_wait_for_a_changed_file_is_one_quiet_window_after_waits_of_the_planner() {
        let (mut fixture, _) = fixture_with_a_writer(1);
        let local = fixture.local_root.join("notes.log");
        std::fs::write(&local, vec![1_u8; 64 * 1024]).expect("file");
        fixture
            .state_db
            .enqueue_intent(&local, PendingIntentKind::Upload, fixture_now())
            .expect("enqueue");
        // The planner put the upload off eight times for something else.
        let at = fixture_now();
        for _ in 0..8 {
            let leased = fixture
                .state_db
                .lease_next_ready(at)
                .expect("lease")
                .expect("due");
            fixture
                .state_db
                .defer_leased(leased.id, at, "waits for the planner")
                .expect("defer");
        }
        run_due_intent_at(&mut fixture, at);
        let row = upload_rows(&fixture, &local).remove(0);
        assert!(
            row.available_at
                <= at + Duration::from_millis(constants::engine::DEFAULT_DEBOUNCE_WINDOW_MILLIS),
            "the waits of the planner do not stretch the wait for the file: {row:?}"
        );
    }

    #[test]
    fn a_scan_that_asks_for_a_file_that_waits_makes_its_transfer_due() {
        let (mut fixture, _) = fixture_with_a_writer(5);
        let local = fixture.local_root.join("notes.log");
        std::fs::write(&local, vec![1_u8; 64 * 1024]).expect("file");
        fixture
            .state_db
            .enqueue_intent(&local, PendingIntentKind::Upload, fixture_now())
            .expect("enqueue");
        let mut at = fixture_now();
        for _ in 0..5 {
            at = at.max(upload_rows(&fixture, &local)[0].available_at);
            run_due_intent_at(&mut fixture, at);
        }
        // A daemon that starts again gets no event for a file that stays
        // the same: its scan asks for the file.
        let scan = at + Duration::from_secs(2);
        fixture
            .state_db
            .enqueue_intents_coalesced(
                &[(local.clone(), PendingIntentKind::Upload, scan)],
                crate::safeguards::IntentSource::ReconcileBacklog,
            )
            .expect("the scan");
        let rows = upload_rows(&fixture, &local);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].available_at <= scan, "{rows:?}");
    }

    #[test]
    fn the_wait_for_a_changed_file_keeps_its_mark_when_the_path_looks_like_a_secret() {
        let (mut fixture, _) = fixture_with_a_writer(1);
        let local = fixture.local_root.join("bearer notes.log");
        std::fs::write(&local, vec![1_u8; 64 * 1024]).expect("file");
        fixture
            .state_db
            .enqueue_intent(&local, PendingIntentKind::Upload, fixture_now())
            .expect("enqueue");
        run_due_intent_at(&mut fixture, fixture_now());
        let row = upload_rows(&fixture, &local).remove(0);
        let reason = row.last_error.clone().unwrap_or_default();
        assert!(
            reason.starts_with(constants::engine::SOURCE_CHANGED_WAIT_PREFIX),
            "the mark of the wait survives the redaction of the path: {reason:?}"
        );
        assert!(!reason.contains("bearer"), "{reason:?}");
    }

    /// A fixture with `doc.txt` that this device edited to `edit`, and
    /// another device that acts on the cloud object right after each
    /// upload of this device began: `other_device` gets the number of
    /// the upload, from 1, and the object. With `synced`, the file was
    /// synced with that content before the edit. With none, it is new
    /// and the cloud has no object. The second value is the count of
    /// uploads begun.
    fn fixture_with_another_device_during_the_upload(
        synced: Option<&[u8]>,
        edit: &[u8],
        other_device: impl Fn(usize, &Path) + Send + Sync + 'static,
    ) -> (Fixture, Arc<std::sync::atomic::AtomicUsize>, PathBuf) {
        let (mut fixture, begins) =
            fixture_with_a_writer_that(move |upload, _, object| other_device(upload, object));
        let local = fixture.local_root.join("doc.txt");
        if let Some(synced) = synced {
            std::fs::write(fixture.cloud_root.join("doc.txt"), synced).expect("cloud");
            seed_synced_index(&mut fixture, &local, synced);
        }
        std::fs::write(&local, edit).expect("local");
        (fixture, begins, local)
    }

    /// Another device sends the bytes that this device sends, while the
    /// upload of this device is on its way. The guard of the upload
    /// fails, and nobody has two versions.
    fn a_guard_that_fails_over_the_same_bytes_ends_with_one_file(synced: Option<&[u8]>) {
        let edit = b"the same edit on two devices";
        let (mut fixture, begins, local) =
            fixture_with_another_device_during_the_upload(synced, edit, |_, object| {
                std::fs::write(object, b"the same edit on two devices")
                    .expect("the other device writes");
            });

        run_intent(&mut fixture, &local, PendingIntentKind::Upload);

        assert_eq!(
            fixture.conflict_copies_of("doc"),
            Vec::<PathBuf>::new(),
            "the same bytes on both sides are no conflict"
        );
        assert_eq!(std::fs::read(&local).expect("local"), edit);
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("doc.txt")).expect("cloud"),
            edit
        );
        assert_eq!(
            begins.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "nothing is sent a second time"
        );
        let row = fixture
            .state_db
            .sync_index(&local)
            .expect("read")
            .expect("a row");
        assert_eq!(row.content_hash, hash_hex_of_bytes(edit));
        assert!(
            row.matches_remote(edit.len() as u64, time_of_the_object(&fixture, "doc.txt")),
            "the quick check of the cloud can pass from now on"
        );
        assert_eq!(
            fixture.state_db.list_queue_intents(100).expect("queue"),
            vec![],
            "nothing is left to do for the file"
        );
    }

    #[test]
    fn a_guard_that_fails_over_the_same_bytes_makes_no_conflict_copy_of_a_synced_file() {
        a_guard_that_fails_over_the_same_bytes_ends_with_one_file(Some(b"the synced version"));
    }

    #[test]
    fn a_guard_that_fails_over_the_same_bytes_makes_no_conflict_copy_of_a_new_file() {
        a_guard_that_fails_over_the_same_bytes_ends_with_one_file(None);
    }

    #[test]
    fn a_guard_that_fails_over_other_bytes_keeps_both_versions() {
        let (mut fixture, begins, local) = fixture_with_another_device_during_the_upload(
            Some(b"the synced version"),
            b"the edit of this device",
            |_, object| {
                std::fs::write(object, b"the edit of another device")
                    .expect("the other device writes");
            },
        );

        run_intent(&mut fixture, &local, PendingIntentKind::Upload);

        let copies = fixture.conflict_copies_of("doc");
        assert_eq!(copies.len(), 1, "{copies:?}");
        assert_eq!(
            std::fs::read(&copies[0]).expect("copy"),
            b"the edit of this device"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("doc.txt")).expect("cloud"),
            b"the edit of another device"
        );
        assert_eq!(begins.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn a_guard_that_fails_a_second_time_keeps_both_versions() {
        // The other device removes the file while the first upload is
        // on its way, and writes it again while the second one is.
        let (mut fixture, begins, local) = fixture_with_another_device_during_the_upload(
            Some(b"the synced version"),
            b"the edit of this device",
            |upload, object| match upload {
                1 => std::fs::remove_file(object).expect("the other device removes"),
                _ => std::fs::write(object, b"the file of another device")
                    .expect("the other device writes"),
            },
        );

        run_intent(&mut fixture, &local, PendingIntentKind::Upload);

        assert_eq!(
            begins.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the upload is sent again one time, and no third time"
        );
        let copies = fixture.conflict_copies_of("doc");
        assert_eq!(copies.len(), 1, "{copies:?}");
        assert_eq!(
            std::fs::read(&copies[0]).expect("copy"),
            b"the edit of this device"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("doc.txt")).expect("cloud"),
            b"the file of another device"
        );
    }

    #[test]
    fn a_guard_that_fails_over_an_unrecorded_upload_keeps_both_versions() {
        // The index holds "base". The cloud holds "our edit", an upload
        // of this install that no row recorded, and the newer save of
        // this device goes over it. Another device writes while that
        // upload is on its way. The index row is no base for the two
        // versions: not when the user put "base" back on this device,
        // and not when the other device put it back in the cloud.
        for (saved, their_write) in [
            (&b"base"[..], &b"their edit"[..]),
            (&b"a later edit"[..], &b"base"[..]),
        ] {
            let (mut fixture, _, local) = fixture_with_another_device_during_the_upload(
                Some(b"base"),
                saved,
                move |upload, object| {
                    if upload == 1 {
                        std::fs::write(object, their_write).expect("the other device writes");
                    }
                },
            );
            let object = fixture.cloud_root.join("doc.txt");
            std::fs::write(&object, b"our edit").expect("the upload that landed");
            fixture
                .tags
                .write_op_id(&object, &lost_op_id())
                .expect("tag");
            record_the_upload(
                &mut fixture,
                &local,
                &lost_op_id(),
                b"our edit",
                timestamp_ms(1),
            );

            run_intent_and_what_it_queued(&mut fixture, &local, PendingIntentKind::Upload);

            let case = format!("this device saved {:?}", String::from_utf8_lossy(saved));
            let mut both = vec![saved.to_vec(), their_write.to_vec()];
            both.sort();
            assert_eq!(
                versions_on_the_device(&fixture, &local),
                both,
                "{case}: both versions are kept"
            );
            assert_eq!(
                std::fs::read(&object).expect("the object"),
                their_write,
                "{case}: what the other device wrote is not replaced"
            );
        }
    }

    #[test]
    fn a_guard_that_fails_over_what_the_upload_replaces_sends_the_upload_again() {
        // A program writes the synced bytes into the object again while
        // the upload is on its way: another time, the same content. The
        // guard fails, and the object still holds what the upload was
        // to replace. That is no second version.
        let edit = b"the edit of this device";
        let (mut fixture, begins, local) = fixture_with_another_device_during_the_upload(
            Some(b"the synced version"),
            edit,
            |upload, object| {
                if upload == 1 {
                    std::fs::write(object, b"the synced version").expect("the program writes");
                    std::fs::File::options()
                        .write(true)
                        .open(object)
                        .expect("the object")
                        .set_modified(timestamp_ms(86_400_000))
                        .expect("another time");
                }
            },
        );

        run_intent(&mut fixture, &local, PendingIntentKind::Upload);

        assert_eq!(
            fixture.conflict_copies_of("doc"),
            Vec::<PathBuf>::new(),
            "one writer of new bytes is no conflict"
        );
        assert_eq!(
            std::fs::read(fixture.cloud_root.join("doc.txt")).expect("cloud"),
            edit
        );
        assert_eq!(
            begins.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the upload is sent again one time"
        );
        let row = fixture
            .state_db
            .sync_index(&local)
            .expect("read")
            .expect("a row");
        assert_eq!(row.content_hash, hash_hex_of_bytes(edit));
        assert_eq!(
            fixture.state_db.list_queue_intents(100).expect("queue"),
            vec![],
            "nothing is left to do for the file"
        );
    }

    #[test]
    fn a_folder_that_takes_the_place_of_the_object_during_the_upload_gets_its_folder_compared() {
        // The file goes to another name first: a volume can keep the
        // name of a removed file while the upload has it open.
        let (mut fixture, begins, local) = fixture_with_another_device_during_the_upload(
            Some(b"the synced version"),
            b"the edit of this device",
            |_, object| {
                let aside = object.with_file_name("doc-of-before.txt");
                std::fs::rename(object, &aside).expect("the other device moves the file");
                std::fs::create_dir(object).expect("the other device makes a folder");
            },
        );

        run_intent(&mut fixture, &local, PendingIntentKind::Upload);

        assert_eq!(begins.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(fixture.conflict_copies_of("doc"), Vec::<PathBuf>::new());
        assert_eq!(
            std::fs::read(&local).expect("local"),
            b"the edit of this device"
        );
        assert!(fixture.cloud_root.join("doc.txt").is_dir());
        let queue: Vec<(PathBuf, PendingIntentKind)> = fixture
            .state_db
            .list_queue_intents(100)
            .expect("queue")
            .into_iter()
            .map(|row| (row.path, row.kind))
            .collect();
        assert_eq!(
            queue,
            vec![(
                fixture.local_root.clone(),
                PendingIntentKind::ReconcileSubtree
            )],
            "the walk of the folder decides between the file and the folder"
        );
    }

    #[test]
    fn the_row_for_the_same_bytes_takes_the_size_of_the_object_after_a_local_save() {
        // Another device lands the edit of this device first, and the
        // user saves the file again while the upload is on its way.
        let edit = b"the same edit on two devices";
        let (mut fixture, begins) = fixture_with_a_writer_that(|upload, source, object| {
            use std::io::Write;
            if upload == 1 {
                std::fs::write(object, b"the same edit on two devices")
                    .expect("the other device writes");
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(source)
                    .expect("the program opens its file")
                    .write_all(b", and one more line")
                    .expect("the user saves again");
            }
        });
        let local = fixture.local_root.join("doc.txt");
        std::fs::write(fixture.cloud_root.join("doc.txt"), b"the synced version").expect("cloud");
        seed_synced_index(&mut fixture, &local, b"the synced version");
        std::fs::write(&local, edit).expect("local");

        run_intent(&mut fixture, &local, PendingIntentKind::Upload);

        assert_eq!(begins.load(std::sync::atomic::Ordering::SeqCst), 1);
        let row = fixture
            .state_db
            .sync_index(&local)
            .expect("read")
            .expect("a row");
        assert_eq!(row.content_hash, hash_hex_of_bytes(edit));
        assert!(
            row.matches_remote(edit.len() as u64, time_of_the_object(&fixture, "doc.txt")),
            "the row holds the object as it is: its event starts no download"
        );
        let saved = std::fs::metadata(&local).expect("local");
        assert!(
            !row.matches_local(saved.len(), saved.modified().ok()),
            "the later save is not what the row holds: the next look reads the file"
        );
    }

    #[test]
    fn the_files_the_index_cannot_vouch_for_have_no_row_or_another_content() {
        let mut fixture = Fixture::new();
        let top = fixture.local_root.join("Top");
        let remote_top = RemotePath::new("Top").expect("remote");
        let synced_at = timestamp_ms(5_000);
        let body = b"as synced";
        for name in ["Top/kept.txt", "Top/sub/inner.txt", "Top/hidden.txt"] {
            fixture
                .state_db
                .set_sync_index(
                    &fixture.local_root.join(name),
                    &hash_hex_of_bytes(body),
                    body.len() as u64,
                    None,
                    Some(synced_at),
                    "op-mine",
                    timestamp_ms(0),
                )
                .expect("row");
        }
        fixture
            .state_db
            .record_synced_folder(&top.join("named"), "folder-id", timestamp_ms(0))
            .expect("folder row");
        fixture
            .state_db
            .mark_sync_index_hidden(&top.join("hidden.txt"), timestamp_ms(1))
            .expect("mark");
        let entry =
            |path: &str, kind, size: usize, at, hash: Option<&[u8]>| vapor_providers::RemoteEntry {
                path: RemotePath::new(path).expect("remote"),
                kind,
                size_bytes: size as u64,
                modified_at: at,
                content_hash: hash.map(hash_hex_of_bytes),
                op_id: None,
                id: None,
            };
        let file = vapor_providers::RemoteEntryKind::File;
        let folder = vapor_providers::RemoteEntryKind::Directory;
        let first_unseen = |fixture: &Fixture, subtree: &[vapor_providers::RemoteEntry]| {
            let unseen =
                files_the_index_cannot_vouch_for(&fixture.state_db, &top, &remote_top, subtree)
                    .expect("read");
            assert!(unseen.len() <= 1, "{unseen:?}");
            unseen.first().map(|file| {
                (
                    file.path
                        .strip_prefix(&fixture.local_root)
                        .expect("under")
                        .to_path_buf(),
                    file.since == crate::type_mismatch::Since::LastSync,
                )
            })
        };
        let seen = vec![
            // The quick check, with no tag.
            entry("Top/kept.txt", file, body.len(), synced_at, None),
            // A folder counts by its files: one with a synced file, one
            // with a row of its own, and an empty one with no row.
            entry("Top/sub", folder, 0, synced_at, None),
            entry("Top/sub/inner.txt", file, body.len(), synced_at, None),
            entry("Top/named", folder, 0, synced_at, None),
            entry("Top/empty", folder, 0, synced_at, None),
        ];
        assert_eq!(first_unseen(&fixture, &seen), None);

        // A touched object with the content of the row.
        let touched = [entry(
            "Top/kept.txt",
            file,
            body.len(),
            timestamp_ms(9_000),
            Some(body),
        )];
        assert_eq!(first_unseen(&fixture, &touched), None);

        for (case, subtree, unseen, changed) in [
            (
                "another time, no hash",
                vec![entry(
                    "Top/kept.txt",
                    file,
                    body.len(),
                    timestamp_ms(9_000),
                    None,
                )],
                "Top/kept.txt",
                true,
            ),
            (
                "another content",
                vec![entry(
                    "Top/kept.txt",
                    file,
                    body.len(),
                    timestamp_ms(9_000),
                    Some(b"rewritten"),
                )],
                "Top/kept.txt",
                true,
            ),
            (
                "no row",
                vec![entry("Top/new.txt", file, 1, synced_at, None)],
                "Top/new.txt",
                false,
            ),
            (
                "a hidden row",
                vec![entry(
                    "Top/hidden.txt",
                    file,
                    body.len(),
                    synced_at,
                    Some(body),
                )],
                "Top/hidden.txt",
                false,
            ),
            (
                "no row, in a folder whose name starts like a synced one",
                vec![
                    entry("Top/su", folder, 0, synced_at, None),
                    entry("Top/su/inner.txt", file, body.len(), synced_at, None),
                ],
                "Top/su/inner.txt",
                false,
            ),
        ] {
            assert_eq!(
                first_unseen(&fixture, &subtree),
                Some((PathBuf::from(unseen), changed)),
                "{case}"
            );
        }

        // Each such file, in the order of the listing, with what the
        // listing gave of it: the evidence of the question.
        let new = entry("Top/new.txt", file, 1, synced_at, Some(b"n"));
        let all = files_the_index_cannot_vouch_for(
            &fixture.state_db,
            &top,
            &remote_top,
            &[
                entry(
                    "Top/kept.txt",
                    file,
                    body.len(),
                    timestamp_ms(9_000),
                    Some(b"rewritten"),
                ),
                entry("Top/sub/inner.txt", file, body.len(), synced_at, None),
                new.clone(),
            ],
        )
        .expect("read");
        use crate::type_mismatch::{Since, Version};
        assert_eq!(
            all.iter()
                .map(|file| (file.path.clone(), file.since))
                .collect::<Vec<_>>(),
            vec![
                (top.join("kept.txt"), Since::LastSync),
                (top.join("new.txt"), Since::NeverSynced)
            ]
        );
        assert_eq!(all[1].version, Version::of(&new));
    }

    #[test]
    fn an_answer_holds_while_no_question_about_its_name_waits() {
        let mut fixture = Fixture::new();
        let name = fixture.local_root.join("Top");
        let leased =
            fixture.enqueue_and_lease(&name.join("f2").join("05.txt"), PendingIntentKind::Delete);
        let answered = DurableIntentRecord {
            approved: true,
            ..leased.clone()
        };
        let elsewhere = DurableIntentRecord {
            path: fixture.local_root.join("Other").join("f2").join("05.txt"),
            ..answered.clone()
        };
        let holds = |fixture: &mut Fixture, intent: &DurableIntentRecord| {
            // Each check is in a pass of its own.
            fixture.executor.questions_not_applied = None;
            fixture
                .executor
                .answer_holds(&fixture.state_db, intent)
                .expect("read")
        };
        assert!(holds(&mut fixture, &answered));

        // The question opens again two levels above the path.
        let id = fixture
            .state_db
            .create_decision(
                crate::type_mismatch::DECISION_KIND,
                crate::state_db::DecisionScope::Path,
                Some(&name),
                "a file against a folder",
                &crate::type_mismatch::options(false, true),
                &serde_json::Value::Null,
                timestamp_ms(0),
            )
            .expect("question");
        assert!(!holds(&mut fixture, &answered));
        assert!(holds(&mut fixture, &leased), "no answer queued it");
        assert!(holds(&mut fixture, &elsewhere), "another name");

        // An answer that is written and not applied yet holds the name
        // as the open question did.
        fixture
            .state_db
            .resolve_decision(id, crate::type_mismatch::OPTION_KEEP_BOTH, timestamp_ms(1))
            .expect("answer");
        assert!(!holds(&mut fixture, &answered));
        fixture
            .state_db
            .mark_decision_applied(id, timestamp_ms(2))
            .expect("applied");
        assert!(holds(&mut fixture, &answered));
    }

    #[test]
    fn a_deletion_that_waits_for_a_slot_sends_no_request_once_the_question_opens_again() {
        let mut fixture = Fixture::new();
        let name = fixture.local_root.join("Top");
        let local = name.join("a.txt");
        std::fs::create_dir_all(fixture.cloud_root.join("Top")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("Top/a.txt"), b"synced").expect("cloud file");
        seed_synced_index(&mut fixture, &local, b"synced");
        let mut slots = Vec::new();
        for class in [WorkClass::SmallUpload, WorkClass::Upload] {
            while let Ok(permit) = fixture.app.try_acquire_work(class) {
                slots.push(permit);
            }
        }
        let leased = fixture.enqueue_and_lease(&local, PendingIntentKind::Delete);
        start(
            &mut fixture,
            DurableIntentRecord {
                approved: true,
                ..leased
            },
        );
        fixture.run_to_quiescence(4);
        assert!(
            fixture
                .executor
                .active_stages()
                .iter()
                .any(|stage| matches!(stage.3, ExecutionStage::WaitingForUpload)),
            "the deletion compared the cloud file and waits for a slot"
        );

        fixture
            .state_db
            .create_decision(
                crate::type_mismatch::DECISION_KIND,
                crate::state_db::DecisionScope::Path,
                Some(&name),
                "a file against a folder",
                &crate::type_mismatch::options(false, true),
                &serde_json::Value::Null,
                timestamp_ms(0),
            )
            .expect("the question opens again");
        for permit in slots {
            fixture.app.release_work(permit);
        }
        let report = fixture.run_to_quiescence(4);
        assert_eq!(report.completed, 1);
        assert_eq!(report.failed, 0);
        assert!(
            fixture.cloud_root.join("Top/a.txt").exists(),
            "no request went out"
        );
        assert_eq!(fixture.state_db.queue_depth().expect("queue"), 0);
    }

    #[test]
    fn a_row_of_a_look_is_no_file_that_a_cloud_object_can_be_the_moved_copy_of() {
        // The row of a look has no local time, so no file here is ever
        // exactly what it holds, also a file at its path with its size.
        let mut fixture = Fixture::new();
        let seen = fixture.local_root.join("seen.txt");
        std::fs::write(&seen, b"added elsewhere").expect("a file at the path");
        let at = timestamp_ms(5_000);
        fixture
            .state_db
            .set_sync_index_from_a_look(
                &seen,
                15,
                at,
                Some(&hash_hex_of_bytes(b"added elsewhere")),
                None,
                Some("id-1"),
                timestamp_ms(0),
            )
            .expect("the row of the look");
        let object = vapor_providers::RemoteEntry {
            path: RemotePath::new("moved.txt").expect("cloud path"),
            kind: vapor_providers::RemoteEntryKind::File,
            size_bytes: 15,
            modified_at: at,
            content_hash: None,
            op_id: None,
            id: Some("id-1".to_string()),
        };
        let candidates = fixture
            .state_db
            .move_candidates(15, at, Some("id-1"), Some("moved.txt"))
            .expect("candidates");
        assert_eq!(candidates.len(), 1, "the index offers the row");
        assert!(
            local_move_candidate(
                &fixture.state_db,
                &fixture.local_root.join("moved.txt"),
                &object
            )
            .is_none()
        );
    }

    #[test]
    fn a_folder_listed_while_work_under_it_waited_is_listed_again() {
        // The deletion of the cloud folder `Top/sub` lists it while the
        // deletion of `Top/sub/b.txt` waits in the queue. That deletion
        // ends before the listing is read, and its row goes with it:
        // the listing shows b.txt with no row, as a file never synced.
        // The folder lists again, and nothing is asked.
        let mut fixture = Fixture::new();
        let top = fixture.local_root.join("Top");
        let file = top.join("sub").join("b.txt");
        std::fs::create_dir_all(fixture.cloud_root.join("Top/sub")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("Top/sub/b.txt"), b"synced").expect("cloud file");
        seed_synced_index(&mut fixture, &file, b"synced");
        std::fs::write(&top, b"a file here").expect("a file at the name");
        let folder = fixture.enqueue_and_lease(&top.join("sub"), PendingIntentKind::Delete);
        fixture
            .state_db
            .enqueue_intent(&file, PendingIntentKind::Delete, timestamp_ms(0))
            .expect("the deletion of the file waits");
        start(
            &mut fixture,
            DurableIntentRecord {
                approved: true,
                ..folder
            },
        );
        let listed = fixture.tick_at(fixture_now(), |_| {});
        assert!(listed.files_against_folders.is_empty());

        // The deletion of the file ends, as a worker of its own would.
        let ended = fixture
            .state_db
            .lease_next_ready(fixture_now())
            .expect("lease")
            .expect("the deletion of the file");
        assert_eq!(ended.path, file);
        std::fs::remove_file(fixture.cloud_root.join("Top/sub/b.txt")).expect("removed");
        fixture
            .state_db
            .remove_sync_index(&file)
            .expect("its row goes");
        fixture.state_db.complete_leased(ended.id).expect("it ends");

        let mut asked = Vec::new();
        let mut now = fixture_now();
        let wait = Duration::from_secs(constants::engine::FOLDER_DELETE_WAIT_SECONDS + 1);
        for _ in 0..8 {
            now += wait;
            fixture.clock.advance(wait);
            let report = fixture.tick_at(now, |_| {});
            asked.extend(report.files_against_folders);
            if fixture.state_db.queue_depth().expect("queue") == 0
                && fixture.executor.snapshot().active_total == 0
            {
                break;
            }
            let ready = fixture.state_db.lease_next_ready(now).expect("lease");
            if let Some(again) = ready {
                start(&mut fixture, again);
            }
        }
        assert!(asked.is_empty(), "{asked:?}");
        assert!(
            !fixture.cloud_root.join("Top/sub").exists(),
            "the empty folder went"
        );
    }

    #[test]
    fn a_file_above_is_the_nearest_name_above_a_path_that_is_not_a_folder() {
        let fixture = Fixture::new();
        let root = &fixture.local_root;
        std::fs::create_dir_all(root.join("dir/sub")).expect("folders");
        std::fs::write(root.join("Top"), b"a file").expect("file");
        for (path, file) in [
            ("Top/new.txt", Some("Top")),
            ("Top/deep/new.txt", Some("Top")),
            ("dir/sub/new.txt", None),
            ("dir/new/deeper/new.txt", None),
            ("new.txt", None),
        ] {
            let path = path
                .split('/')
                .fold(root.clone(), |path, name| path.join(name));
            assert_eq!(
                a_file_above(root, &path),
                file.map(|name| root.join(name)),
                "{}",
                path.display()
            );
        }
    }
}
