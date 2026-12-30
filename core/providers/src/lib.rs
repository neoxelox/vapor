#![forbid(unsafe_code)]

//! Provider trait surface + provider-neutral types.
//!
//! The engine talks to every cloud backend through [`Provider`]. The
//! trait is deliberately synchronous and chunk-oriented: long transfers
//! are performed through [`TransferSession`]s that the staged executor
//! steps under slice budgets, so throttle transitions and shutdown
//! requests interrupt work at bounded checkpoints instead of waiting for
//! whole files (`AGENTS.md §3`).

use std::error::Error;
use std::fmt::{self, Display};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use vapor_shared::{ProviderErrorKind, ThrottleState};

pub mod bandwidth;
mod deletion_checks;
pub mod filesystem;
pub mod folders;
pub mod gdrive;
pub mod http;
pub mod logging;
mod paths;
pub mod requests;
pub mod root_marker;
pub mod tags;
#[cfg_attr(not(any(test, feature = "scripted-transport")), allow(unreachable_pub))]
pub mod time;

pub use bandwidth::BandwidthShaper;
pub use paths::{RemotePath, RemotePathError};
pub use requests::{RequestCount, RequestCounter, RequestKind};

/// Typed provider failure carrying the provider-neutral taxonomy from
/// `core/shared`. The engine maps `kind.retry_classification`
/// onto the retry policy and keeps the full kind for diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderError {
    pub kind: ProviderErrorKind,
    pub message: String,
    /// The cause stays until someone acts on it (a proxy that asks for
    /// a sign-in, a cloud folder under a file), though the call is
    /// tried again as `kind` says. A check of the cloud root shows it
    /// as an error, not as a cloud that is away for now.
    pub lasting: bool,
    /// The cloud gave no answer. The statistics name the cause of a try
    /// that failed by it.
    pub unanswered: bool,
    /// The two names of a [`ProviderErrorKind::NameTaken`].
    pub taken: Option<Box<TakenName>>,
}

/// A name that the cloud folder does not take, because it holds an entry
/// under another spelling of it and cannot tell the two apart. Also a
/// folder that nothing goes into, because a file has exactly its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenName {
    /// The entry that has no place in the cloud folder: the object of
    /// the write, or the first folder on the way to it whose name is
    /// taken. So every write into one folder names that folder.
    pub path: RemotePath,
    /// The name that the entry in its place has.
    pub stored: String,
}

/// Whether `error` says that a volume has no room left, or that the quota
/// of the user there is used up.
pub(crate) fn has_no_room(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
    )
}

impl ProviderError {
    pub fn new(kind: ProviderErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            lasting: false,
            unanswered: false,
            taken: None,
        }
    }

    /// The same failure, with a cause that stays until someone acts.
    pub fn lasting(mut self) -> Self {
        self.lasting = true;
        self
    }

    /// Whether the cause goes away by itself: no route to the cloud, a
    /// rate limit, a server error.
    pub fn passes(&self) -> bool {
        !self.lasting
            && matches!(
                self.kind,
                ProviderErrorKind::Transient | ProviderErrorKind::RateLimited { .. }
            )
    }

    pub fn transient(message: impl Into<String>) -> Self {
        Self::new(ProviderErrorKind::Transient, message)
    }

    pub fn rate_limited(retry_after: Option<Duration>, message: impl Into<String>) -> Self {
        Self::new(ProviderErrorKind::RateLimited { retry_after }, message)
    }

    pub fn authentication(message: impl Into<String>) -> Self {
        Self::new(ProviderErrorKind::Authentication, message)
    }

    pub fn precondition_failed(message: impl Into<String>) -> Self {
        Self::new(ProviderErrorKind::PreconditionFailed, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ProviderErrorKind::NotFound, message)
    }

    pub fn cloud_root_unavailable(message: impl Into<String>) -> Self {
        Self::new(ProviderErrorKind::CloudRootUnavailable, message)
    }

    pub fn storage_full(message: impl Into<String>) -> Self {
        Self::new(ProviderErrorKind::StorageFull, message)
    }

    pub fn device_full(message: impl Into<String>) -> Self {
        Self::new(ProviderErrorKind::DeviceFull, message)
    }

    /// A failed `action` on the payload of a download, on this device.
    /// A volume with no room left, or a quota of the user that is used
    /// up, is this device being full: the download waits for room and
    /// spends no try. Any other failure is transient.
    pub fn download_write(action: &str, destination: &Path, error: &std::io::Error) -> Self {
        if has_no_room(error) {
            return Self::device_full(format!(
                "this device has no room to {action} the download payload {}: {error}",
                destination.display()
            ));
        }
        Self::transient(format!(
            "cannot {action} the download payload {}: {error}",
            destination.display()
        ))
    }

    /// The local file of an upload does not open. One that is not there is
    /// [`ProviderErrorKind::SourceChanged`] and never `NotFound`, which is a
    /// word about the cloud: a program can remove a file and make it again in
    /// one moment, so the engine looks at the path and decides.
    pub fn upload_source(source: &Path, error: &std::io::Error) -> Self {
        use std::io::ErrorKind::{NotADirectory, NotFound};
        if matches!(error.kind(), NotFound | NotADirectory) {
            return Self::new(
                ProviderErrorKind::SourceChanged,
                format!(
                    "{} was gone when its upload began; it is sent when it is there again",
                    source.display()
                ),
            );
        }
        Self::transient(format!(
            "cannot open upload source {}: {error}",
            source.display()
        ))
    }

    /// The refusal of a write to `path`: the cloud has no folder at
    /// `folder`, which the engine knows ([`UploadRequest::folder_known`]).
    pub fn folder_gone(folder: &RemotePath, path: &RemotePath) -> Self {
        Self::new(
            ProviderErrorKind::FolderGone,
            format!("the cloud has no folder {folder} any more; {path} is not written"),
        )
    }

    /// The refusal of a move: the object at `from` is not the one that the
    /// engine named ([`Provider::move_object`]).
    pub fn move_source_is_another(from: &RemotePath) -> Self {
        Self::not_found(format!(
            "the object to move is not at {from} any more; another one is there"
        ))
    }

    /// The refusal of a write to `path`: `taken` says which name on the
    /// way to it the cloud folder holds under another spelling.
    pub fn name_taken(taken: TakenName, path: &RemotePath) -> Self {
        Self {
            taken: Some(Box::new(taken.clone())),
            ..Self::new(
                ProviderErrorKind::NameTaken,
                format!(
                    "the cloud folder holds {} as \"{}\", and cannot hold both names; {path} is \
                     not written",
                    taken.path, taken.stored
                ),
            )
        }
    }

    /// The refusal of a write into `folder`: the name stands for a file in
    /// the cloud.
    pub fn a_file_has_the_name_of(folder: &RemotePath) -> Self {
        let stored = folder.file_name().unwrap_or_default().to_string();
        let path = folder.clone();
        Self {
            taken: Some(Box::new(TakenName { path, stored })),
            ..Self::new(
                ProviderErrorKind::NameTaken,
                format!(
                    "a file in the cloud has the name of the folder {folder}; nothing goes into it"
                ),
            )
        }
    }

    pub fn permanent(message: impl Into<String>) -> Self {
        Self::new(ProviderErrorKind::Permanent, message)
    }
}

impl Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} provider failure: {}",
            self.kind.label(),
            self.message
        )
    }
}

impl Error for ProviderError {}

/// Content-hash algorithm a provider reports and compares with. The
/// engine's hash stage must produce hashes with the provider's
/// algorithm so local/remote comparisons and the self-write-cache hash
/// fallback are meaningful.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HashAlgorithm {
    #[default]
    Sha256,
    /// Google Drive reports MD5 checksums in file metadata.
    Md5,
}

/// Finalized provider capability model. Capabilities gate
/// engine behavior; a provider must never advertise a capability its
/// implementation does not honor (enforced by the contract suite in
/// `tests/provider_contract.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCapabilities {
    /// Provider can produce an incremental remote-changes feed via
    /// [`Provider::poll_changes`]. Without it the engine falls back to
    /// periodic reconcile enumeration.
    pub supports_remote_changes_feed: bool,
    /// Provider can move a remote object to another path without a
    /// re-upload ([`Provider::move_object`]); the engine turns a
    /// detected local rename into one call when this is set.
    pub supports_server_side_move: bool,
    /// The changes feed is fed by a watcher on this device and a poll
    /// of it costs no request to a cloud: the engine reads it each
    /// second in every throttle state but `Suspended`, so a change is
    /// seen when it happens. A feed that is a network call is polled at
    /// the cadence of the throttle state.
    pub changes_feed_is_watched: bool,
    /// The commit of a transfer is one flush of a drive that the
    /// transfers of the same moment share, so many small transfers at
    /// a time cost the device about what one costs. The engine then
    /// runs small transfers in a lane of their own, wider than the
    /// transfer slots of the throttle state. A provider that pays for
    /// each transfer on its own (a request to a cloud API, which counts
    /// against a rate limit) leaves this off.
    pub small_transfers_share_a_commit: bool,
    /// Each request counts against a rate limit of the account that the
    /// provider signs in to, and the cloud answers with a rate limit
    /// when the account sends too many
    /// ([`Provider::rate_limit_moments`]). The engine then runs small
    /// transfers and the probes that plan them in lanes whose width it
    /// sets from those answers: the slots of the throttle state at the
    /// start, wider while the account gets no rate-limit answer, half
    /// as wide after each moment with one.
    pub paced_small_lanes: bool,
    /// The changes feed reports each change that can move the cloud
    /// root: the root or a folder above it gone, in the trash, renamed,
    /// or moved, and an object that takes the name and the place of
    /// one of them ([`RemoteChangesPage::root_changed`]). The engine
    /// then probes the root when the feed says so, and on a long timer
    /// for a report that never came, in place of the short cadence of
    /// the root check.
    pub changes_feed_reports_the_root: bool,
    /// The cloud folder is a folder of this device: a path on one of its
    /// disks names it. A surface lets the user choose it as it lets the
    /// user choose the local folder, with the folder panel of the
    /// system, which reaches every disk.
    pub cloud_on_device: bool,
}

impl ProviderCapabilities {
    pub const FILESYSTEM: Self = Self {
        supports_remote_changes_feed: true,
        supports_server_side_move: true,
        changes_feed_is_watched: true,
        small_transfers_share_a_commit: true,
        paced_small_lanes: false,
        // The watcher sees what is in the root, and not a rename of a
        // folder above it. A probe of this root is a look at a local
        // folder and costs no request.
        changes_feed_reports_the_root: false,
        cloud_on_device: true,
    };

    pub const GDRIVE_MVP: Self = Self {
        supports_remote_changes_feed: true,
        supports_server_side_move: true,
        changes_feed_is_watched: false,
        small_transfers_share_a_commit: false,
        paced_small_lanes: true,
        changes_feed_reports_the_root: true,
        cloud_on_device: false,
    };

    /// The capabilities of a provider kind before a profile has one: what
    /// a surface needs to know to set a profile up. A provider can
    /// advertise less on a host that lacks a part of it. `None` for a
    /// kind that Vapor does not have.
    pub fn of_kind(kind: &str) -> Option<Self> {
        match kind {
            vapor_shared::constants::provider::FILESYSTEM => Some(Self::FILESYSTEM),
            vapor_shared::constants::provider::GDRIVE => Some(Self::GDRIVE_MVP),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteEntryKind {
    File,
    Directory,
}

/// One remote object as reported by enumeration or stat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteEntry {
    pub path: RemotePath,
    pub kind: RemoteEntryKind,
    pub size_bytes: u64,
    pub modified_at: SystemTime,
    /// Present when the provider reports hashes in metadata
    /// (`supports_content_hashes_in_metadata`); otherwise fetch via
    /// [`Provider::content_hash`].
    pub content_hash: Option<String>,
    /// The engine op-id tag if this object was written by Vapor and the
    /// provider supports tags.
    pub op_id: Option<String>,
    /// The tag was written by a move, which writes no content: it does not say who
    /// wrote what the object holds. `false` where a move writes no tag, and where
    /// the provider cannot tell.
    pub tag_is_of_a_move: bool,
    /// The id that the backend has for this object, when it has ids: a
    /// text that stays with the object when the object gets another
    /// name or another place, and that no other object under the root
    /// has, now or before. The engine stores it and never reads it. A
    /// backend gives one to every object, to every folder and no file
    /// (a cloud folder on a disk), or to none.
    pub id: Option<String>,
}

/// What [`Provider::look_for_removal`] found at a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemovalLook {
    /// The object is there, as [`Provider::stat`] reports it.
    Present(RemoteEntry),
    /// No object, or one that someone removed.
    Absent,
    /// An object that no one removed, under folders that are all
    /// there, which the backend keeps out of every listing and out of
    /// [`Provider::stat`]. It is no deletion.
    Hidden(RemoteEntry),
    /// The object that the caller knows is alive, and no path stands for it. The cloud holds
    /// two folders, or two files, of one name, and the path is the one of the other. Or no
    /// sync path can carry its name. It comes down nowhere then, so it is no deletion.
    Shadowed,
    /// The object that the caller knows is alive at this other path, which stands for it.
    Moved(RemotePath),
}

/// One id that the engine stored for a synced object, handed back to
/// the provider at a start ([`Provider::restore_remote_ids`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteIdentity {
    /// Where the object was when the engine last saw it.
    pub path: RemotePath,
    pub kind: RemoteEntryKind,
    pub id: String,
}

/// A name in a remote directory that cannot be a sync path, so the
/// object stays in the cloud only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsyncableRemoteName {
    /// The backend's own key for the object, as in [`UnlistedObject::id`].
    pub id: String,
    /// The name, as closely as text can show it.
    pub name: String,
    pub folder: bool,
    /// Why the sync path model cannot carry it, in words for the user.
    pub reason: String,
}

/// One of the objects of a remote directory that have one name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteTwin {
    /// The backend's own key for the object, as in [`UnlistedObject::id`].
    pub id: String,
    pub folder: bool,
    pub size_bytes: u64,
    pub modified_at: SystemTime,
    /// The hash of a file, as in [`RemoteEntry::content_hash`].
    pub content_hash: Option<String>,
}

/// The objects of a remote directory that have one name, the one that has the
/// path first. The others are on no path, and no entry of a listing shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteTwins {
    pub name: String,
    pub objects: Vec<RemoteTwin>,
}

impl RemoteTwins {
    /// Whether all of them are files with one content.
    pub fn are_equal(&self) -> bool {
        let content = |object: &RemoteTwin| match &object.content_hash {
            Some(hash) if !object.folder && !hash.is_empty() => {
                Some((hash.clone(), object.size_bytes))
            }
            _ => None,
        };
        let mut contents = self.objects.iter().map(content);
        let first = contents.next().flatten();
        first.is_some() && contents.all(|other| other == first)
    }

    /// The one that has the path, and the others.
    pub fn first_and_others(&self) -> Option<(&RemoteTwin, &[RemoteTwin])> {
        self.objects.split_first()
    }
}

/// What a backend says of a call to take the later ones of equal files out
/// ([`Provider::take_equal_twins_out`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EqualTwins {
    /// They go. The backend compares them one more time right before, and
    /// takes one back out of its trash when the first file left in that moment.
    Leave,
    /// They are not what the caller names any more: nothing goes.
    Changed,
    /// One of the later ones belongs to somebody else.
    OfSomebodyElse,
    /// One of the later ones is shared, and the first file is not: its link
    /// would die.
    Shared,
    /// The backend refused to take one of the later ones out not long ago.
    Refused,
}

/// Which files stay under their names from now on ([`Provider::leave_twins_alone`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TwinsLeftAlone {
    /// Those that the user chose to remove: no answer changes a name for a mirror.
    Chosen,
    /// All of them, equal files too: the profile only pulls.
    All,
}

/// What became of the choice of the user ([`Provider::keep_one_twin`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeptOne {
    /// The backend reported what it owes ([`Provider::take_follow_up_changes`]) and changed
    /// nothing yet. The caller stores that and calls again.
    Owed,
    /// The object that the user chose has the name alone.
    Done,
    /// One of the objects was not as the user saw it, or the chosen one left. What was in
    /// the trash by then for this choice is out of it again.
    Changed,
    /// The backend keeps one of the others where it is, such as a file of somebody else.
    Refused,
}

/// What one listing of a remote directory gives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteListing {
    pub entries: Vec<RemoteEntry>,
    pub unsyncable: Vec<UnsyncableRemoteName>,
    /// The names that more than one object has, with all of them.
    pub twins: Vec<RemoteTwins>,
}

/// What a backend left out of one listing of a remote directory
/// ([`Provider::enumerate_with_left_out`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeftOut {
    /// The names in the directory that the backend leaves out of sync
    /// at this moment ([`Provider::leaves_out`]). Such a name is no
    /// entry, and it is not a name that is gone: the engine compares
    /// nothing at or under it, on either side, and reads no removal
    /// from its absence.
    pub names: Vec<String>,
    /// The backend leaves the directory itself out of sync. The
    /// listing then holds no entry, and says nothing about what the
    /// directory holds.
    pub directory: bool,
    /// The directory holds two names that differ in case only as one
    /// name. A name of this device that differs from one of `names`
    /// in case only is then under it too. `false` for a directory
    /// that keeps the two apart, and when `names` is empty.
    pub folds_names: bool,
}

/// What a backend leaves out at or under a folder
/// ([`Provider::leaves_out_under`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeftOutUnder {
    /// Nothing at or under the folder is left out.
    Nothing,
    /// Something at or under the folder is left out.
    Something,
    /// The backend cannot read, at this moment, what it answers from.
    NotKnown,
}

/// Write guard for uploads (deterministic race resolution). A
/// failed guard surfaces as [`ProviderErrorKind::PreconditionFailed`],
/// which the engine treats as "re-plan against fresh remote state".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemotePrecondition {
    /// No guard: last write wins at the provider level.
    None,
    /// Target must not exist (fresh create).
    Absent,
    /// Target's current content hash must equal this value.
    HashEquals(String),
    /// Target must still be the object with this id, and hold this content.
    /// Another object with the same content fails the guard: it can be a file
    /// that another device put there. The engine asks for it when its look at the
    /// target gave an id, so a backend that gives a file no id never gets it.
    SameObject { id: String, content_hash: String },
}

/// The content hash that the engine read from a file before it asked
/// for the upload of that file, in the provider's [`HashAlgorithm`],
/// hex-encoded. It is never empty and holds hex digits only, so a hash
/// that is missing cannot compare as equal to one that is missing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedHash(String);

impl PlannedHash {
    /// `None` for a text that is no hex digest: an empty one, or one
    /// with another character in it.
    pub fn new(hex: impl Into<String>) -> Option<Self> {
        let hex = hex.into();
        (!hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(Self(hex))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `sent` is this hash: the digest of the bytes that an
    /// upload is about to commit, hex-encoded.
    pub fn is(&self, sent: &str) -> bool {
        self.0.eq_ignore_ascii_case(sent)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadRequest {
    /// Absolute local file the provider reads from.
    pub local_source: PathBuf,
    /// Destination relative to the cloud sync root.
    pub remote_path: RemotePath,
    /// Opaque operation id the provider must attach to the written
    /// object when `supports_op_id_tags` (loop prevention).
    pub op_id: String,
    pub precondition: RemotePrecondition,
    /// The deepest folder above the object that the engine knows to be
    /// in the cloud. The provider makes the missing folders below it,
    /// and neither it nor a folder above it: when the cloud holds
    /// nothing at its path, the upload makes nothing, sends nothing, and
    /// fails with [`ProviderErrorKind::FolderGone`], at its begin or at a
    /// later step. A folder that another device renamed is then never
    /// made a second time under its old name. `None` when the engine
    /// knows no folder on the way: the provider makes each one that is
    /// missing.
    pub folder_known: Option<RemotePath>,
    /// What the file held when the engine planned the upload. The
    /// provider commits these bytes and no others: it hashes what it
    /// sends, and an upload whose bytes have another hash lands
    /// nothing and fails with [`ProviderErrorKind::SourceChanged`]. The
    /// file is read one time, by the upload; the check is of those
    /// bytes, not of a second read.
    pub planned_hash: PlannedHash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadRequest {
    /// Source relative to the cloud sync root.
    pub remote_path: RemotePath,
    /// Absolute local path the provider writes the payload to, in a
    /// folder that the engine made. The engine owns the atomic move
    /// into the sync root afterwards.
    pub destination: PathBuf,
}

/// Progress of one [`TransferSession::step`] call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferStep {
    Progressed { bytes_transferred: u64 },
    Completed(TransferOutcome),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferOutcome {
    /// The size of the object that the transfer wrote or read. After an
    /// upload it is the size that the store reports, when it reports
    /// one: the index row holds what the cloud holds.
    pub bytes_total: u64,
    /// Hash of the transferred content in the provider's
    /// [`HashAlgorithm`], hex-encoded.
    pub content_hash: String,
    /// The remote object's modification time as the provider reports
    /// it once the transfer has landed (for an upload, the time of the
    /// object just written; for a download, the time of the object
    /// read). The sync index records it so a later reconcile can tell
    /// a remote edit that kept the byte count from an untouched
    /// object. `None` when the provider cannot say.
    pub remote_modified_at: Option<SystemTime>,
    /// The id of the remote object that the transfer wrote or read
    /// ([`RemoteEntry::id`]). `None` on a backend without ids for files.
    pub remote_id: Option<String>,
    /// The folders above the object that the transfer used, from the
    /// top down, each with its id: the ones that it found or made on its
    /// way, and the folder that holds the object comes last. The root
    /// is never one of them. A walk that starts below the root, at a
    /// folder that a request confirmed a moment ago, names that folder
    /// and no folder above it: a folder that is not named can still be
    /// there. Empty on a backend without ids.
    pub folder_ids: Vec<(RemotePath, String)>,
    /// The object that an upload went over had another name or another folder when the
    /// content landed in it than when the upload began: somebody else moved it. `false`
    /// where the backend cannot say.
    pub left_its_name: bool,
}

/// A chunked upload or download in flight. Sessions hold whatever
/// provider-side state resuming needs (temp file, resumable upload URL)
/// and must clean up partial artifacts on [`TransferSession::abort`] or
/// drop.
pub trait TransferSession: Send {
    /// Advances by at most `max_bytes`. Callers keep invoking until
    /// [`TransferStep::Completed`]; a returned error ends the session
    /// (the engine's retry machinery re-plans from scratch).
    fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError>;

    /// The most bytes the session wants one step to move: the
    /// provider's chunk size, which only the provider can choose well
    /// (a resumable upload has its own granularity and its own view of
    /// the link). The engine checks its gates and the bandwidth bucket
    /// between steps, so this is also how soon a transfer can be held
    /// or cancelled.
    fn step_bytes(&self) -> u64 {
        vapor_shared::constants::provider::TRANSFER_STEP_BYTES
    }

    /// The most bytes the next step can move, when the session knows:
    /// what is left of a payload whose size is known, and never zero
    /// (the step that finds the end still has to run). The engine asks
    /// the bandwidth bucket for no more than this, so a small file does
    /// not take the whole bucket from every other transfer for the
    /// moment of its one step. `None` when the session cannot tell.
    fn remaining_bytes(&self) -> Option<u64> {
        None
    }

    /// Abandons the transfer and removes partial artifacts. Idempotent.
    fn abort(&mut self);
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoteChangeKind {
    CreatedOrModified,
    Removed,
    /// One object, a file or a folder, got another name or another
    /// place. The `path` of the change is where it is now, and `from`
    /// is where it was. For a folder this one entry stands for
    /// everything in it. For a file the change also carries what a
    /// `CreatedOrModified` carries, because a file can get a new name
    /// and new content in one step.
    ///
    /// A backend sends it only when it knows both places, and only
    /// when the object is the one that each of the two paths names.
    /// The engine then renames the same object on the device. A backend
    /// that cannot say where the object was sends `Removed` and
    /// `CreatedOrModified` for a file, and `FolderMoved` for a folder.
    Moved {
        from: RemotePath,
        entry_kind: RemoteEntryKind,
    },
    /// A folder got another name or another place, the feed says so
    /// with one entry for the folder and none that the engine can count
    /// on for the files in it (Google Drive), and the backend does not
    /// know both places (it would send [`Self::Moved`] then). `path` is
    /// a path of the folder: the one it has now, or the one it had. The
    /// engine walks the folder at that path with what is under it, and
    /// the walk finds what the change did. When the name can pair with
    /// another entry (the sync index knows `id` at another path, the
    /// device has the name in another spelling, or the change has no
    /// id), the walk first compares that name in the folder that holds
    /// it, and no other name there. `path` always names a folder: a
    /// backend that needs a file compared names the folder that holds
    /// it. With the root as its path it says that the place of
    /// something that changed could not be read, and the engine walks
    /// everything. A feed that reports each file under such a folder
    /// never sends this for a move. It sends it for a folder whose
    /// content it left out and has in sight again with no event for
    /// each file: a folder that a disk was mounted at, after the disk
    /// left, and a folder at a path that another one left as a whole.
    FolderMoved,
}

/// One entry of the remote changes feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteChange {
    pub path: RemotePath,
    pub kind: RemoteChangeKind,
    pub observed_at: SystemTime,
    /// When the object got its state, where the backend knows it better
    /// than `observed_at`: a backend that waits until a file is written
    /// reports it later. It is for the statistics alone. No decision about
    /// a file may read it.
    pub changed_at: Option<SystemTime>,
    /// Engine op-id tag when the changed object carries one (primary
    /// self-write correlator; `None` for removals).
    pub op_id: Option<String>,
    /// Content hash when available in feed metadata (fallback
    /// correlator).
    pub content_hash: Option<String>,
    /// The object's size as the feed reports it (`None` for removals
    /// and for feeds without metadata). Loop prevention checks it
    /// against the size the daemon wrote: an op-id tag survives an
    /// in-place edit, so the tag alone does not prove an echo.
    pub size_bytes: Option<u64>,
    /// The object's mtime as the feed reports it, the second half of
    /// that quick check.
    pub modified_at: Option<SystemTime>,
    /// The id of the changed object ([`RemoteEntry::id`]), from the same
    /// look that named the change: another object can have the path by
    /// now. `None` where the backend has none for it, and in a change that
    /// only asks for a walk.
    pub id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteChangesPage {
    pub changes: Vec<RemoteChange>,
    /// Opaque cursor for the next poll. The engine persists it durably
    /// only after every change in this page reached the durable queue
    /// (cursor advance on durable intent completion).
    pub next_cursor: String,
    /// An entry of this page can move the cloud root
    /// ([`ProviderCapabilities::changes_feed_reports_the_root`]): the
    /// engine probes the root at once. Always `false` from a provider
    /// without that capability.
    pub root_changed: bool,
    /// The provider holds more changes after `next_cursor` now: the
    /// engine reads the next page at once and not after its cadence.
    pub has_more: bool,
}

/// What [`Provider::delete`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// The object is gone from its path.
    Removed,
    /// The object at the path is not the one the caller saw: another
    /// object has its name, it holds other content, or a folder that
    /// was empty holds something. It is at its path, and nothing was
    /// removed. The caller reads the path again before it decides.
    NotAsSeen,
    /// The folder that the caller saw empty holds these objects, and
    /// no listing shows them: a Google Doc, a shortcut, a name that
    /// cannot be a sync path. The folder is at its path with them, and
    /// nothing was removed. Only the user can say that they go
    /// ([`Provider::remove_unlisted`]).
    KeptFor(Vec<UnlistedObject>),
}

/// An object in a cloud folder that no listing shows the engine, as a
/// deletion of the folder found it. The engine keeps it with the
/// question about the folder, and hands it back when the user says
/// that it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnlistedObject {
    /// The backend's own key for the object: an id where the backend
    /// has ids, else the bytes of the name, as hex.
    pub id: String,
    /// The name, as closely as text can show it.
    pub name: String,
    /// When the object last changed, in milliseconds since the epoch.
    /// For a folder this is the time of the folder itself, which a
    /// change deep inside it does not move.
    pub modified_at_ms: u64,
    /// The size in bytes of a file, where the backend gives one: a
    /// file on a disk has one, a Google Doc or a shortcut has none.
    pub size: Option<u64>,
    /// The object is a folder, and goes with all that it holds.
    pub folder: bool,
}

/// What [`Provider::remove_unlisted`] did with each object.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnlistedRemoval {
    /// Out of the folder: in the trash of the backend, or removed for
    /// good where the trash is off.
    pub removed: Vec<UnlistedObject>,
    /// Still in the folder, and not as the caller named it (another
    /// name, kind, size, or modification time): the object stays, as
    /// it is now.
    pub changed: Vec<UnlistedObject>,
    /// Not in the folder any more as an object that no listing shows:
    /// removed, in a trash, in another folder, or shown by a listing
    /// now, and not by this call.
    pub gone: Vec<UnlistedObject>,
    /// Still in the folder, as the caller named it, because the
    /// backend refuses to take it out, with the reason: no permission
    /// for it, or a disk mounted in it.
    pub refused: Vec<(UnlistedObject, String)>,
    /// Not touched: the caller stopped the call before it came to them.
    pub not_reached: Vec<UnlistedObject>,
}

/// Another name for one object of a cloud folder ([`Provider::rename_objects`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewName {
    /// The backend's own key for the object, as in [`UnlistedObject::id`].
    pub id: String,
    /// The name that it has to have still, as closely as text can show it.
    pub name: String,
    pub new_name: String,
}

/// What [`Provider::rename_objects`] did with one object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Renamed {
    /// It has this name now: the new one, or the same with a number when another
    /// object has that one.
    To(String),
    /// It has another name, is in another folder, or is gone. It was not touched.
    Elsewhere,
    /// The backend refuses the name for this object, with the reason.
    Refused(String),
    /// The caller stopped the call before it came to this object.
    NotReached,
}

/// Outcome of a changes poll.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangesPoll {
    Page(RemoteChangesPage),
    /// The supplied cursor is no longer replayable (daemon restart with
    /// an in-memory feed, ring overflow, provider-side expiry). The
    /// caller must schedule a whole-scope reconcile and re-baseline by
    /// polling with `cursor = None`.
    CursorExpired,
}

/// One entry of [`Provider::take_follow_up_changes`].
///
/// A follow-up is work that a provider still owes after a write, and
/// that must not be lost when the daemon stops: Google Drive reads the
/// versions of a file after a guarded overwrite of it landed. The
/// record is text that only the provider reads. The engine stores it
/// and hands it back at the next start. It holds no secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowUpChange {
    /// The provider owes this work from now on.
    Started(String),
    /// The work of this record ended: it is done, or it can never be
    /// done. The engine forgets the record.
    Finished(String),
}

/// What [`Provider::root_merge`] says of the adopted cloud root when
/// the root path names another folder now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootMerge {
    /// The backend did not merge the adopted root into that folder, and
    /// does not: the engine asks the user, as for any other folder at
    /// the path.
    None,
    /// The backend merges the adopted root into that folder and has not
    /// finished. The engine holds the profile with no question, and
    /// asks again. The answer is bounded: while the cloud answers, it
    /// turns into `Done` or `None` within a time that the backend
    /// states. A step that fails is an error, and not this answer.
    UnderWay,
    /// Everything that the adopted root held is in that folder, or in
    /// the trash of the backend with the adopted root. The engine takes
    /// that folder as the cloud root, with no question.
    Done,
}

/// One entry of [`Provider::take_trash_gifts`]: the oldest days of the
/// trash that a backend keeps for Vapor went to make room for an
/// upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashGift {
    pub days: usize,
    pub bytes: u64,
    /// Whether the upload fitted after the take, or the volume got back
    /// at least half of the room that the take was for. When neither,
    /// the trash gives no room for a while: something such as a
    /// snapshot keeps the blocks of what went.
    pub room_came: bool,
}

/// One entry of [`Provider::take_trashed_twins`]: a file that went to the
/// trash of the backend because another file has its name and stays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashedTwin {
    /// The path that both had, which the other one keeps.
    pub path: RemotePath,
    /// The user said which one stays. Else the two were equal.
    pub chosen: bool,
}

/// The provider trait every cloud backend implements.
///
/// Path vocabulary: all remote paths are [`RemotePath`]s; relative to
/// the configured cloud sync root, forward-slash separated, no
/// traversal. Scope safety is the provider's responsibility: an
/// implementation must refuse to touch anything outside its root.
pub trait Provider: Send + Sync {
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> ProviderCapabilities;

    fn content_hash_algorithm(&self) -> HashAlgorithm {
        HashAlgorithm::Sha256
    }

    fn poll_allowed(&self, throttle_state: ThrottleState) -> bool {
        let allowed = !matches!(throttle_state, ThrottleState::Suspended);
        if !allowed {
            logging::debug(
                "Blocked remote polling because throttle state is suspended",
                &[("throttle_state", format!("{:?}", throttle_state))],
            );
        }
        allowed
    }

    /// Ensures the cloud-side sync root exists, creating it when the
    /// backend allows. Required (no silent-Ok default): every
    /// provider must state explicitly whether it can honor this
    /// safety-relevant operation. A failure blocks regular sync work
    /// with an actionable configuration error.
    fn ensure_cloud_root(&self, cloud_root: &str) -> Result<(), ProviderError>;

    /// Has the provider work in the folder that is at `cloud_root` when
    /// that folder carries `identity`, and never makes one: `NotFound`
    /// when no folder is there. The call for a root that the profile
    /// adopted, which the user may have removed since it was last read:
    /// a folder made at that moment would stand, empty, where the user
    /// removed the root. Returns the identity of the folder at the
    /// path, as [`root_identity`](Self::root_identity) gives it, from
    /// the same read: a second read could find another folder. A folder
    /// with another identity is not taken, and the provider keeps the
    /// root that it works in: a call in flight, or one that starts
    /// before the profile holds, writes nothing in that folder. With
    /// `identity` `None` (a root known by its place alone) the folder
    /// at the path is taken. Required, as
    /// [`ensure_cloud_root`](Self::ensure_cloud_root) is.
    fn take_cloud_root(
        &self,
        cloud_root: &str,
        identity: Option<&str>,
    ) -> Result<Option<String>, ProviderError>;

    /// [`take_cloud_root`](Self::take_cloud_root) for a root on a disk that
    /// takes names as `names` says. A backend whose cloud is a folder on a
    /// disk compares its disk with `names` in the take, and from then on
    /// wherever it looks whether the folder at the path is still the root:
    /// the copy of a root carries its identity to another disk. A folder on
    /// a disk that takes names in another way is not the root that was taken
    /// ([`CloudRootUnavailable`](vapor_shared::ProviderErrorKind)), and a
    /// disk that does not answer fails the call for now. The default is for
    /// a backend with no such disk.
    fn take_cloud_root_on(
        &self,
        cloud_root: &str,
        identity: Option<&str>,
        names: &root_marker::DiskNames,
    ) -> Result<Option<String>, ProviderError> {
        let _ = names;
        self.take_cloud_root(cloud_root, identity)
    }

    /// Whether the cloud root paths `left` and `right` name one
    /// folder, also when no folder is there. A path that the user
    /// writes another way (through a link, with other capitals on a
    /// volume that folds case) is the root that the profile adopted,
    /// not a new place. Never makes a folder. The default compares the
    /// paths, for a backend where a folder has one spelling.
    fn same_cloud_place(&self, left: &str, right: &str) -> Result<bool, ProviderError> {
        Ok(std::path::Path::new(left) == std::path::Path::new(right))
    }

    /// A stable identity for the cloud root, so a folder that merely
    /// has the same path (a fresh mount, a re-created folder, an
    /// emptied share) is told apart from the one the profile adopted.
    /// Filesystem-backed roots read the `.vapor-root` marker
    /// [`adopt_root`](Self::adopt_root) wrote; Drive-style backends
    /// answer with the folder id. `Ok(None)` when the root exists but
    /// carries no identity (no marker yet, or a backend without one);
    /// `NotFound` when the root is missing. Never creates the root.
    fn root_identity(&self, cloud_root: &str) -> Result<Option<String>, ProviderError> {
        let _ = cloud_root;
        Ok(None)
    }

    /// The folder on this device that `cloud_root` names, for a backend
    /// whose cloud is a folder on a disk. The engine can then look at it
    /// as it looks at a local root. `None` for each other backend.
    fn root_on_this_device(&self, cloud_root: &str) -> Result<Option<PathBuf>, ProviderError> {
        let _ = cloud_root;
        Ok(None)
    }

    /// Adopts the current root as the profile's root: writes the
    /// marker where the backend needs one and returns the identity
    /// [`root_identity`](Self::root_identity) will report from then on
    /// (`None` for a backend without one). Called once, after
    /// [`ensure_cloud_root`](Self::ensure_cloud_root).
    fn adopt_root(
        &self,
        cloud_root: &str,
        device_id: &str,
    ) -> Result<Option<String>, ProviderError> {
        let _ = device_id;
        self.root_identity(cloud_root)
    }

    /// Whether the adopted cloud root, the folder `adopted`, goes into
    /// the folder `found` that the root path names now. A backend where
    /// two folders can have one name in one folder can see two devices
    /// make the same new cloud root at the same moment. The device of
    /// the folder made later moves what it put there into the folder
    /// made first, and puts its own folder in the trash.
    ///
    /// The probe of the root calls it on a worker. `may_act` is true
    /// when the engine holds the profile for this merge and no work of
    /// the profile is in flight: the backend may then move what the
    /// adopted root holds. With no leave, the backend moves nothing out
    /// of the adopted root, and puts neither it nor a folder that holds
    /// it in the trash.
    ///
    /// The default is for a backend whose folder can have one object
    /// under a name: another folder at the path is never a twin.
    fn root_merge(
        &self,
        adopted: &str,
        found: &str,
        may_act: bool,
    ) -> Result<RootMerge, ProviderError> {
        let _ = (adopted, found, may_act);
        Ok(RootMerge::None)
    }

    /// Lists the immediate children of `directory` (non-recursive, so
    /// reconcile walks stay slice-interruptible). `directory` may be
    /// [`RemotePath::root`].
    fn enumerate(&self, directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError>;

    /// The children of `directory` page by page, for a caller that looks
    /// for one entry and can stop. `each_page` gets the entries of a page
    /// and says whether to go on. Returns whether nothing was left to read
    /// when it ended.
    ///
    /// Every entry of [`Self::enumerate`] is in some page, unless the
    /// caller stopped. No order is promised, of the pages or in one. A page
    /// can be empty and not be the last, and an empty directory can give no
    /// page. A name that the store holds two times can come two times. An
    /// error can come after a page, and says nothing about the pages before
    /// it. The default gives one page, for a backend that reads a directory
    /// at once.
    fn enumerate_pages(
        &self,
        directory: &RemotePath,
        each_page: &mut dyn FnMut(Vec<RemoteEntry>) -> bool,
    ) -> Result<bool, ProviderError> {
        each_page(self.enumerate(directory)?);
        Ok(true)
    }

    /// The children of `directory` as [`Self::enumerate`] gives them,
    /// and with them the names in it that cannot be a sync path. Such a
    /// name is no entry: it never syncs. The engine asks the user about
    /// it, so a backend that leaves a name out of its listing says so
    /// here, at every listing, for as long as the name is there. The
    /// default is for a backend that can hold no such name.
    fn enumerate_with_unsyncable(
        &self,
        directory: &RemotePath,
    ) -> Result<RemoteListing, ProviderError> {
        Ok(RemoteListing {
            entries: self.enumerate(directory)?,
            unsyncable: Vec::new(),
            twins: Vec::new(),
        })
    }

    /// The listing that a walk of the engine asks for: what
    /// [`Self::enumerate_with_unsyncable`] gives, and with it what the
    /// backend left out of that same listing. The two are one answer,
    /// from one look at the directory, so a name that the backend
    /// leaves out is never read as a name that is gone.
    ///
    /// The default is for a backend that leaves nothing out.
    fn enumerate_with_left_out(
        &self,
        directory: &RemotePath,
    ) -> Result<(RemoteListing, LeftOut), ProviderError> {
        Ok((
            self.enumerate_with_unsyncable(directory)?,
            LeftOut::default(),
        ))
    }

    /// Whether the backend leaves `path` out of sync at this moment:
    /// the object at the path, and every object under it, is in no
    /// listing and no change, and no call reads or writes it. The
    /// filesystem provider says so for a path at or under a folder of
    /// the cloud folder that a disk is mounted at. What the disk holds
    /// does not sync, and what it hides is still there when the disk
    /// leaves.
    ///
    /// The engine asks before it plans an intent for the path, and
    /// ends the intent with no action. A listing names what it left
    /// out ([`Self::enumerate_with_left_out`]). A call for such a path
    /// that reaches the backend all the same fails as transient.
    ///
    /// The engine calls this on its tick thread: no request, no read
    /// of a file or of a folder.
    ///
    /// The default is for a backend that leaves nothing out.
    fn leaves_out(&self, path: &RemotePath) -> bool {
        let _ = path;
        false
    }

    /// Whether the backend leaves out `folder` or anything under it,
    /// at any depth, at this moment ([`Self::leaves_out`]). The engine
    /// asks before a mirror removes the folder of this device as a
    /// whole: the files under a name that the backend leaves out never
    /// synced, or have a copy that is out of sight, and the folder
    /// waits for as long as the answer is yes. The walk asks before it
    /// queues the removal of the cloud folder as a folder: a folder
    /// that holds what the backend leaves out cannot leave the cloud.
    /// A backend that cannot read what it answers from says
    /// [`LeftOutUnder::NotKnown`]: a removal takes that for yes, and
    /// the walk judges the name at a later walk.
    ///
    /// Called on the tick thread, as [`Self::leaves_out`] is: no
    /// request, no read of a file or of a folder. The answer is of
    /// this moment, never an older one.
    ///
    /// The default is for a backend that leaves nothing out.
    fn leaves_out_under(&self, folder: &RemotePath) -> LeftOutUnder {
        let _ = folder;
        LeftOutUnder::Nothing
    }

    /// The files of the cloud root that wait for their writer at this
    /// moment: each changed, and its feed holds it back until it stays
    /// the same, for longer than
    /// `constants::engine::MAX_DEBOUNCE_WINDOW_MILLIS`. `vapor status`
    /// counts them: such a file has no queue row, and one that never
    /// stays the same never comes down. The engine leaves out the paths
    /// that it would not sync, such as those its ignore rules hide.
    ///
    /// The engine calls this on its tick thread: memory only, no
    /// request, no read of a file or a folder, and no lock that such a
    /// read is made under. The list can be as old as the last poll.
    ///
    /// The default is for a backend whose feed reports only a version
    /// that its writer finished.
    fn files_waiting_for_writer(&self) -> Vec<RemotePath> {
        Vec::new()
    }

    /// The requests sent to the cloud since the provider was made, by
    /// kind, with the answers that were a rate limit or a failure: the
    /// kinds with a request, in the order of [`RequestKind::ALL`]. A
    /// request sent again after a refresh of the sign-in counts twice.
    ///
    /// Status reads this on the tick thread: memory only, no request
    /// and no lock that a request is made under.
    ///
    /// The default is for a backend whose calls are no requests to a
    /// cloud.
    fn request_counts(&self) -> Vec<RequestCount> {
        Vec::new()
    }

    /// A job of the engine begins on this thread. The requests of this thread
    /// are of that job until the next one begins. A backend with a rate limit
    /// tells by it which work was under way together
    /// ([`Self::rate_limit_moments`]). The default is for one with none.
    fn a_job_begins(&self) {}

    /// The moments in which the account of this provider got a rate-limit
    /// answer since the daemon started, from every provider in this process
    /// that signs in to that account: a `403` for the rate limit or the
    /// quota of the user, and a `429`. The answers to all jobs that were
    /// under way at the first one are one moment, whenever they come: only a
    /// job that began later begins another one ([`Self::a_job_begins`]). A
    /// request that no job sends is its own job. The count never goes down
    /// while the provider runs. The engine sets the width of its lanes of
    /// small work from it ([`ProviderCapabilities::paced_small_lanes`]).
    ///
    /// The engine reads it on the tick thread: memory only. The default
    /// is for a backend that reports no rate limit.
    fn rate_limit_moments(&self) -> u64 {
        0
    }

    /// The user signed out, or in again: the secret store holds another
    /// sign-in than the one in memory, or none. A request that asks for the
    /// sign-in after this call gets the one of the store, whatever ran at
    /// the moment of the call. The engine calls it on the tick thread, so
    /// it reads no store and waits for no request. The default is for a
    /// backend with no sign-in.
    fn sign_in_changed(&self) {}

    /// Metadata for a single remote path; `Ok(None)` when absent.
    fn stat(&self, path: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError>;

    /// Makes the folder at `path`, and each folder above it that is missing. The
    /// engine syncs files, and a folder comes with the first file in it. This one is
    /// for a folder that has to be there with no file, as `refs` in a `.git`. With
    /// the folder there it is `Ok`. The default makes none: it is for a double in a
    /// test that keeps no folders.
    fn make_folder(&self, _path: &RemotePath) -> Result<(), ProviderError> {
        Ok(())
    }

    /// Whether the object with the id `id` ([`RemoteEntry::id`]) is still in the cloud
    /// root, under any name and in any folder that a sync path can name. One that is in the
    /// trash, alone or with its folder, is not. The engine asks only for an id that the
    /// backend gave. The default is the answer that loses no text: the engine then keeps
    /// both versions.
    fn has_object(&self, _id: &str) -> Result<bool, ProviderError> {
        Ok(true)
    }

    /// Whether the object `id` is alive while no path stands for it
    /// ([`RemovalLook::Shadowed`]). The engine asks it when another object is at the
    /// path of a synced file. The default is for a backend that holds one object for each
    /// name.
    fn is_shadowed(&self, _id: &str) -> Result<bool, ProviderError> {
        Ok(false)
    }

    /// [`Self::stat`] for a caller that acts on "no object at `path`":
    /// the removal of a file on this device, or an upload that makes a
    /// new object where the sync index has one. An object that the
    /// backend hides with no removal behind it is
    /// [`RemovalLook::Hidden`], and acting on its absence would delete
    /// what no one deleted. The live object is asked for as
    /// [`Self::stat`] asks for it.
    ///
    /// `known` is the id of the object that the sync index has at `path`
    /// ([`RemoteEntry::id`]). A backend that can hold two objects of one name asks where
    /// that one is before it says that nothing is there ([`RemovalLook::Shadowed`]).
    ///
    /// The default is for a backend that hides nothing and holds one object for each name.
    fn look_for_removal(
        &self,
        path: &RemotePath,
        _known: Option<&str>,
    ) -> Result<RemovalLook, ProviderError> {
        Ok(match self.stat(path)? {
            Some(entry) => RemovalLook::Present(entry),
            None => RemovalLook::Absent,
        })
    }

    /// Brings back the object at `path` that [`Self::look_for_removal`]
    /// found [`RemovalLook::Hidden`], and gives the object as
    /// [`Self::stat`] gives it now. Only an engine that writes the cloud
    /// calls it. It fails as `Transient` when it cannot bring the object
    /// back now: the object is gone for good since the look, or its way
    /// back would bring back what a person removed. The next look says
    /// what the path holds then.
    ///
    /// The default refuses: a backend that hides nothing has nothing
    /// to bring back.
    fn restore_hidden(&self, path: &RemotePath) -> Result<RemoteEntry, ProviderError> {
        Err(ProviderError::permanent(format!(
            "{path}: this cloud hides no object to bring back"
        )))
    }

    /// Content hash of a remote file in the provider's algorithm.
    /// Potentially expensive (full read on filesystem-backed
    /// providers); callers keep it out of hot paths.
    fn content_hash(&self, path: &RemotePath) -> Result<String, ProviderError>;

    /// Whether a new file at `path` goes into a folder that this provider knows. An
    /// upload into any other folder looks for it first, and makes it when there is
    /// none, while the next uploads into it wait for that. The engine gives their
    /// places to files of other folders then. Sends no request.
    fn knows_the_folder_of(&self, _path: &RemotePath) -> bool {
        true
    }

    /// Starts the upload of `request.local_source`. A backend that cannot
    /// tell the name of the object, or of a folder on the way to it, from
    /// one that it stores under another spelling refuses with
    /// [`ProviderError::name_taken`] and writes nothing: a write through
    /// the other spelling would replace that object, or land in a folder
    /// that does not answer for the path.
    fn begin_upload(
        &self,
        request: UploadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError>;

    /// Starts the download of `request.remote_path`. The provider makes
    /// the file at `request.destination`, and never a folder on this
    /// device. A folder that is not there can have another name here by
    /// now, and one made again under the old name would split it in two
    /// on both sides. So a destination with no folder fails as a failed
    /// write of the payload ([`ProviderError::download_write`]), and
    /// the engine, which knows the index, decides what comes next.
    fn begin_download(
        &self,
        request: DownloadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError>;

    /// Removes the object at `path`: a file, or a folder that holds
    /// nothing. Removing an absent path reports
    /// [`ProviderErrorKind::NotFound`]; the engine treats that as
    /// convergence, not failure.
    ///
    /// `seen` is the object as the caller last read it
    /// ([`Self::stat`]). The backend removes that object and no other:
    /// it takes the object out of its name, compares what it took with
    /// `seen`, and puts back an object that is another one or holds
    /// other content ([`DeleteOutcome::NotAsSeen`]). A writer can
    /// replace the object between the caller's read and this call, and
    /// its version must not go with the deletion. A folder that was
    /// seen goes only when it holds no entry that a listing shows: the
    /// caller saw it empty, and an entry that came in since was never
    /// compared. A folder that holds only objects that no listing shows
    /// stays too, with all of them: [`DeleteOutcome::KeptFor`] names
    /// them.
    ///
    /// With `None` the path goes whatever it holds: a mirror removes
    /// what its source of truth does not hold, the objects that no
    /// listing shows included. A backend that removes no folder with
    /// what is in it answers [`DeleteOutcome::NotAsSeen`] for a folder
    /// that holds an entry a listing shows, and the caller removes the
    /// entries first.
    fn delete(
        &self,
        path: &RemotePath,
        op_id: &str,
        seen: Option<&RemoteEntry>,
    ) -> Result<DeleteOutcome, ProviderError>;

    /// Removes the objects `objects` from the folder `folder`, into the
    /// trash of the backend, after the user said that they go. Each
    /// object is one that [`DeleteOutcome::KeptFor`] named. An object
    /// goes only while it has that key, that name, that folder, that
    /// kind, that size, and that modification time, and while no
    /// listing shows it: one that changed since stays, and the answer
    /// gives it as it is now. Each object that goes leaves a record
    /// until the end of its comparison
    /// ([`Self::take_follow_up_changes`]), so an object that is not
    /// the one named comes back out of the trash also after a lost
    /// answer. A refusal for one object does not stop the others; a
    /// failure that can pass fails the call, and the caller tries it
    /// again.
    ///
    /// The call asks `go_on` before each object, and never between the
    /// request for an object and its record. When `go_on` says no, the
    /// call returns at once, and the objects that it did not come to
    /// are untouched ([`UnlistedRemoval::not_reached`]): the caller
    /// stops a removal whose answer it withdrew, and a daemon that
    /// stops waits for the object in work.
    ///
    /// The default is for a backend that never answers
    /// [`DeleteOutcome::KeptFor`].
    fn remove_unlisted(
        &self,
        folder: &RemotePath,
        objects: &[UnlistedObject],
        go_on: &dyn Fn() -> bool,
    ) -> Result<UnlistedRemoval, ProviderError> {
        let _ = (objects, go_on);
        Err(ProviderError::permanent(format!(
            "this backend keeps no object that a listing leaves out, so {folder} holds none"
        )))
    }

    /// Gives objects of the folder `folder` other names in it, each by its key,
    /// so a file keeps its versions, its shares, and its link. An object that
    /// is no longer as the caller names it is not touched, and no object is
    /// ever replaced: a new name that is taken gets a number. The answer has one
    /// entry for each of `names`, in their order. A call that failed can be made
    /// again: what it renamed before has another name by then.
    fn rename_objects(
        &self,
        folder: &RemotePath,
        names: &[NewName],
        go_on: &dyn Fn() -> bool,
    ) -> Result<Vec<Renamed>, ProviderError> {
        let _ = (names, go_on);
        Err(ProviderError::permanent(format!(
            "this backend gives no object of {folder} another name"
        )))
    }

    /// Takes the later ones of equal files of `folder` out, so that each name of
    /// `twins` has one object, the first of its list. They go to the trash of the
    /// backend, after a look that finds all of them as `twins` has them. The
    /// answer has one entry for each of `twins`, in their order.
    fn take_equal_twins_out(
        &self,
        folder: &RemotePath,
        twins: &[RemoteTwins],
    ) -> Result<Vec<EqualTwins>, ProviderError> {
        let _ = twins;
        Err(ProviderError::permanent(format!(
            "this backend holds one object for each name of {folder}"
        )))
    }

    /// Keeps the object `keep` of `twins`, which are in `folder`, and puts the
    /// others into the trash of the backend, only while all of them are as `twins`
    /// has them. The first call says [`KeptOne::Owed`], so the removal survives a stop
    /// at any moment. A call that failed can be made again.
    fn keep_one_twin(
        &self,
        folder: &RemotePath,
        twins: &RemoteTwins,
        keep: &str,
    ) -> Result<KeptOne, ProviderError> {
        let _ = (twins, keep);
        Err(ProviderError::permanent(format!(
            "this backend holds one object for each name of {folder}"
        )))
    }

    /// The profile is a mirror from now on. A removal that
    /// [`Self::take_equal_twins_out`] or [`Self::keep_one_twin`] left to a later
    /// poll, also one of an earlier run, does not start any more when it is one of
    /// `which`.
    fn leave_twins_alone(&self, which: TwinsLeftAlone) {
        let _ = which;
    }

    /// The identities of the folders on the way to the cloud root, the
    /// root itself last, as the last [`Self::root_identity`] or
    /// [`Self::ensure_cloud_root`] found them. Two cloud roots of one
    /// account are one folder, or one inside the other, when the last
    /// identity of one is in the list of the other. The engine reads
    /// this to refuse two profiles that would sync one local folder
    /// with such a pair. The call reads memory only.
    ///
    /// The default is empty: for a backend whose cloud root is a path
    /// that says where it is (a folder on a disk), and for a stand-in.
    fn root_ancestry(&self) -> Vec<String> {
        Vec::new()
    }

    /// The device is under load, or it is not any more. A backend that
    /// looks for changes itself looks less often then. The engine calls it
    /// before a poll. The default is for a backend that is told of its
    /// changes.
    fn set_under_load(&self, _under_load: bool) {}

    /// How long the backend keeps a file that [`Self::delete`] removes,
    /// where the backend has no trash of its own and keeps one for
    /// Vapor. `None` turns that trash off: a deletion then removes the
    /// file for good. The engine calls this with the `trash` settings
    /// of the user, at the start of a profile and when they change.
    ///
    /// The default is for a backend that needs no such trash: one with
    /// a trash of its own (Google Drive), or a stand-in.
    fn set_deleted_retention(&self, retention: Option<std::time::Duration>) {
        let _ = retention;
    }

    /// Removes what the trash that the backend keeps for Vapor holds
    /// past the retention of [`Self::set_deleted_retention`]: never an
    /// object whose deletion is still compared. Returns how many days
    /// went. The engine calls it on a worker,
    /// one time in `trash::PURGE_INTERVAL_SECONDS`, for each profile
    /// with a runtime, also a paused one.
    ///
    /// The default is for a backend that keeps no such trash.
    fn purge_trash(&self, now: SystemTime) -> usize {
        let _ = now;
        0
    }

    /// The files that went to the trash of the backend since the last
    /// call because another file has their name
    /// ([`Self::take_equal_twins_out`], [`Self::keep_one_twin`]), each
    /// one time and after its removal is certain. The engine calls it on
    /// its tick thread, so it reads memory only, and gives each one a row
    /// in the timeline.
    ///
    /// The default is for a backend that holds one object for each name.
    fn take_trashed_twins(&self) -> Vec<TrashedTwin> {
        Vec::new()
    }

    /// What the trash that the backend keeps for Vapor gave to uploads
    /// since the last call. The engine calls it on its tick thread, so
    /// it reads memory only, and logs each one with a timeline entry.
    ///
    /// The default is for a backend whose trash never gives room.
    fn take_trash_gifts(&self) -> Vec<TrashGift> {
        Vec::new()
    }

    /// Moves a remote file from `from` to `to` in one call, keeping its
    /// content and tagging it with `op_id`, when
    /// `supports_server_side_move`. A missing source reports
    /// `NotFound`; an occupied destination reports
    /// `PreconditionFailed` so the engine never overwrites by moving. A
    /// folder on the way that the backend holds under another spelling
    /// keeps its name, and the move reports `NameTaken`: only a move of
    /// the folder itself gives it another one.
    /// `folder_known` is the deepest folder above `to` that the engine
    /// knows, with the rule of [`UploadRequest::folder_known`].
    /// `seen` is the object at `from` as the engine last read it, as for
    /// [`Self::delete`]. The backend moves that object and no other.
    /// Another one can take the name at any moment, also after the engine
    /// looked: then nothing moves, and the answer is `NotFound`, as for a
    /// missing source. Where the backend has an id for the object, the id
    /// tells the two apart. A backend that cannot tell them apart moves what
    /// has the name.
    fn move_object(
        &self,
        from: &RemotePath,
        to: &RemotePath,
        op_id: &str,
        folder_known: Option<&RemotePath>,
        seen: Option<&RemoteEntry>,
    ) -> Result<(), ProviderError> {
        let _ = (from, to, op_id, folder_known, seen);
        Err(ProviderError::permanent(
            "this provider cannot move objects server-side",
        ))
    }

    /// Pulls the next page of remote changes after `cursor`.
    /// `cursor = None` baselines the feed: it returns an empty page
    /// whose `next_cursor` marks "now". Only meaningful when
    /// `supports_remote_changes_feed`.
    fn poll_changes(
        &self,
        cursor: Option<&str>,
        max_changes: usize,
    ) -> Result<ChangesPoll, ProviderError>;

    /// The follow-ups that started or ended since the last call, in
    /// the order they happened. The engine calls this on its tick
    /// thread and writes the answer to its state database, so the call
    /// reads memory only: no request, no file, no lock that a request
    /// is made under.
    ///
    /// The follow-up of a transfer is in this list before the step
    /// that ends the transfer returns, whether the step succeeds or
    /// fails. The engine then stores the record in the write that
    /// stores the outcome of the transfer, and a stop of the daemon
    /// between the two cannot lose it.
    ///
    /// The default is for a backend that owes nothing after a write.
    fn take_follow_up_changes(&self) -> Vec<FollowUpChange> {
        Vec::new()
    }

    /// Takes back the records that an earlier run of the daemon stored
    /// and that no run reported as finished. Called one time for a
    /// provider, before its first transfer, on the tick thread: it
    /// reads memory only. The answer holds the records the provider
    /// does not take (it cannot read them, or their work can no longer
    /// be done), and the engine forgets those at once. A record that
    /// the provider takes is reported as finished through
    /// [`Self::take_follow_up_changes`] when its work ends.
    ///
    /// The work of a record can have run in part before the stop, so
    /// the provider does it in a way that is safe to do twice.
    ///
    /// The default takes none, so a backend that owes nothing leaves
    /// no record of another backend in the database.
    fn resume_follow_ups(&self, records: Vec<String>) -> Vec<String> {
        records
    }

    /// Tells the provider about an upload of this device to `path`
    /// whose outcome the engine never recorded. The upload was to
    /// replace `base_hash` with `content_hash`, and it carried the tag
    /// `op_id`. The base is from the record of the upload, or from the
    /// sync index when there is none. A daemon stopped
    /// before it stored what became of it: the upload can have landed,
    /// and it can have landed nothing.
    ///
    /// `object_id` is the object that the upload went into, when the
    /// engine recorded it. It is not always the one that the index row
    /// names, or the one at `path` now: another device can have put
    /// another object there. `None` means the object at `path`.
    ///
    /// The engine knows such an upload in two ways:
    ///
    /// - From the record that it wrote down before the upload went
    ///   out. `sent_after` is the time when the engine recorded that
    ///   upload, on the clock of this device: the upload left after
    ///   it. The engine hands over
    ///   the newest upload of each record one time, at the first tick
    ///   of a run in which the cloud root is ready, whatever the object
    ///   holds and whatever tag it carries. Another device can have
    ///   written the object since, and a program that keeps the tag
    ///   can have put the content of the last sync back.
    /// - From the tag. The object at `path` carries `op_id`, and the
    ///   index row holds another tag: the upload landed. The call
    ///   comes when the engine looks at the object for an upload, and
    ///   when it has applied a download of it, whatever the local file
    ///   holds. `content_hash` is the hash from the record of the
    ///   upload, and `sent_after` the time when the engine recorded
    ///   it. With no record, `content_hash` is what the object holds,
    ///   and `sent_after` is `None`.
    ///
    /// The follow-up of that upload was never stored
    /// ([`Self::take_follow_up_changes`]). A backend that owes work
    /// after a write takes this call as that write: an overwrite of
    /// `base_hash` with `content_hash`, tagged `op_id`, whose outcome
    /// nobody recorded. It finds out itself whether the write landed.
    ///
    /// The call can come again for one upload until the index records
    /// the object, so a second call starts no second piece of work.
    /// The engine makes no call for a path whose index row is missing
    /// or holds no hash: with no base, nothing can have been replaced.
    /// A path with no row gets [`Self::note_unrecorded_create`].
    ///
    /// The engine calls this on its tick thread. The call reads and
    /// writes memory only: no request, no file. What needs a request
    /// waits for a worker. A follow-up that the call starts is in the
    /// answer of the next [`Self::take_follow_up_changes`], so the
    /// engine stores it in that tick.
    ///
    /// Both hashes are in [`Self::content_hash_algorithm`].
    ///
    /// The default is for a backend that owes nothing after a write.
    fn note_unrecorded_write(
        &self,
        path: &RemotePath,
        object_id: Option<&str>,
        base_hash: &str,
        content_hash: &str,
        op_id: &str,
        sent_after: Option<std::time::SystemTime>,
    ) {
        let _ = (path, object_id, base_hash, content_hash, op_id, sent_after);
    }

    /// Tells the provider about a deletion of this device that was out when the
    /// daemon stopped: a [`Self::delete`] of `seen`, tagged `op_id`. The request can
    /// have removed the object, or remove it later.
    ///
    /// The follow-up of that deletion can be missing
    /// ([`Self::take_follow_up_changes`]). A backend that compares after the request
    /// what it took out takes this call as that deletion. A second call for one
    /// deletion starts no second piece of work. `seen` has no modification time and no
    /// tag of its own.
    ///
    /// The engine calls this on its tick thread, as [`Self::note_unrecorded_write`]:
    /// memory only, no request, no file.
    ///
    /// The default is for a backend whose requests do not land after a stop, and that
    /// finds by itself what a stopped deletion took out.
    fn note_unrecorded_deletion(&self, seen: &RemoteEntry, op_id: &str) {
        let _ = (seen, op_id);
    }

    /// Tells the provider about a move of this device whose outcome nobody heard when
    /// the daemon stopped: a [`Self::move_object`] of the object `id` from `from` to `to`,
    /// tagged `op_id`. The request can have moved the object, or move it later, into a
    /// folder that is in the trash of the backend by then.
    ///
    /// As [`Self::note_unrecorded_deletion`]: the follow-up of the move can be missing,
    /// a second call starts no second piece of work, and the call costs no request.
    ///
    /// The default is for a backend whose requests do not land after a stop.
    fn note_unrecorded_move(&self, id: &str, from: &RemotePath, to: &RemotePath, op_id: &str) {
        let _ = (id, from, to, op_id);
    }

    /// Tells the provider about an upload of this device to `path`
    /// whose outcome the engine never recorded, for a path that has no
    /// index row: the upload was to make the object. The engine wrote
    /// `content_hash` and `op_id` down before the upload went out, and
    /// a daemon stopped before it stored an outcome. The upload can
    /// have made an object, and it can have made none.
    ///
    /// The object under `path` is not always that object. On a backend
    /// where two objects can have one name, the path can name the
    /// object that another device made first, and the object of this
    /// upload is then next to it. So the engine goes by its own
    /// record, and the call says nothing about what the path holds
    /// now.
    ///
    /// A backend that owes work after a create takes this call as that
    /// create ([`Self::take_follow_up_changes`]). The call comes when
    /// the engine looks at the path for an upload, and when it has
    /// applied a download of it, one time for each upload that the
    /// record of the path holds. It can come again for one upload
    /// until the index records the path, so a second call starts no
    /// second piece of work. An upload that made no object ends its
    /// work at the first look.
    ///
    /// The engine calls this on its tick thread, as it calls
    /// [`Self::note_unrecorded_write`]: memory only, no request, no
    /// file. `content_hash` is in [`Self::content_hash_algorithm`].
    ///
    /// The default is for a backend that owes nothing after a create.
    fn note_unrecorded_create(&self, path: &RemotePath, content_hash: &str, op_id: &str) {
        let _ = (path, content_hash, op_id);
    }

    /// The next transfer that the provider owes after a write: bytes
    /// it moves for a follow-up ([`Self::take_follow_up_changes`]),
    /// such as the copy of a version that the write replaced unseen.
    /// `None` when none is owed, or when the one transfer it gives at a
    /// time is out.
    ///
    /// The engine runs the session as one of its own transfers: on a
    /// worker, under an upload slot, while its throttle allows uploads
    /// and downloads, and inside the bandwidth ceiling of both
    /// directions, because the bytes come down and go up again. The
    /// call itself is on the tick thread and reads memory only.
    ///
    /// The session keeps the books of its work. A step that fails
    /// leaves the work owed, with the retry rules of the provider, and
    /// so does a session that is aborted or dropped before its end:
    /// the work comes back in a later answer. A completed step ends the
    /// piece, and the follow-up that it belongs to reports its end
    /// through [`Self::take_follow_up_changes`].
    ///
    /// The default is for a backend that owes no transfer.
    fn take_owed_transfer(self: std::sync::Arc<Self>) -> Option<Box<dyn TransferSession>> {
        None
    }

    /// Takes back the ids that the engine stored for the synced files
    /// and folders ([`RemoteEntry::id`]), each with the path it had
    /// when the engine last saw it. Called one time for a provider,
    /// before its first poll and its first transfer, on the tick
    /// thread: it reads memory only. The ids are those of one cloud
    /// root. The engine hands them over when that root is ready and
    /// is the folder that it adopted, and it stores none of them past
    /// the day another folder becomes the root. A backend that finds
    /// its root to be another folder drops what it knows of the folder
    /// before.
    ///
    /// A backend whose feed names a changed object by its id needs
    /// this to say which path the entry is about after a stop of the
    /// daemon: the old path of an object that got another name, the
    /// path of one that was removed. A path that comes back is what
    /// the engine believed at its last write. The object can be
    /// somewhere else by now, so the backend confirms it with a
    /// request before it writes through it, as it does for a path it
    /// cached itself.
    ///
    /// The default is for a backend without ids: it keeps nothing.
    fn restore_remote_ids(&self, known: Vec<RemoteIdentity>) {
        let _ = known;
    }

    /// Takes back the op-ids of the uploads that an earlier run sent
    /// and for which it stored no outcome. The cloud can carry one out
    /// after this start. Called one time for a provider, right after
    /// [`Self::restore_remote_ids`], and as that one it reads memory only.
    ///
    /// The default is for a backend that carries out nothing late.
    fn restore_uploads_with_no_answer(&self, op_ids: Vec<String>) {
        let _ = op_ids;
    }
}

pub use filesystem::FilesystemProvider;

pub use gdrive::GoogleDriveProvider;

/// Whether a file that Vapor removes in the cloud of the provider `kind`
/// stays in a trash. Google Drive has a trash of its own. A cloud folder
/// on a disk keeps one for Vapor, while the user has the trash on
/// ([`Provider::set_deleted_retention`]).
pub fn keeps_removed_files(kind: &str, trash_enabled: bool) -> bool {
    use vapor_shared::constants::provider;
    match kind.trim() {
        provider::GDRIVE => true,
        provider::FILESYSTEM => trash_enabled,
        _ => false,
    }
}

/// The web page of the folder that a provider knows by `identity`
/// ([`Provider::root_identity`]). `None` where the provider has no pages, as
/// a folder on a disk, and for an identity that is no id of a folder.
pub fn web_link(kind: &str, identity: &str) -> Option<String> {
    let is_an_id = |letter: char| letter.is_ascii_alphanumeric() || matches!(letter, '-' | '_');
    (kind.trim() == vapor_shared::constants::provider::GDRIVE
        && !identity.is_empty()
        && identity.chars().all(is_an_id))
    .then(|| format!("{}{identity}", gdrive::FOLDER_PAGE))
}

/// Resolves the configured `provider` value onto a provider instance
///. Unknown values are a configuration error the caller must
/// surface, never a silent fallback, because a wrong provider guess
/// could sync into the wrong place.
pub fn select_provider(kind: &str) -> Result<Box<dyn Provider>, ProviderError> {
    select_provider_for_profile(kind, vapor_shared::constants::profile::DEFAULT_PROFILE_ID)
}

/// Profile-aware provider selection: `gdrive` is now
/// selectable, constructed against the profile's namespaced
/// credentials. Missing credentials do not fail selection: they
/// surface as an actionable `Authentication` error when the engine
/// ensures the cloud root, which blocks sync until
/// `vapor auth login` runs.
pub fn select_provider_for_profile(
    kind: &str,
    profile_id: &str,
) -> Result<Box<dyn Provider>, ProviderError> {
    match kind.trim() {
        value if value == vapor_shared::constants::provider::FILESYSTEM => {
            Ok(Box::new(FilesystemProvider::for_profile(profile_id)))
        }
        value if value == vapor_shared::constants::provider::GDRIVE => {
            Ok(Box::new(GoogleDriveProvider::for_profile(profile_id)?))
        }
        other => Err(ProviderError::permanent(format!(
            "unknown provider '{other}'; accepted values: {}",
            vapor_shared::constants::provider::ALL.join(", ")
        ))),
    }
}

/// The provider of a profile that does not run: one the daemon
/// suspended, one whose configuration is not valid. The profile needs a
/// provider value and must never sync, so every call is refused. A
/// profile in this state does not tick; if a bug ever let it, a stand-in
/// that answered "the cloud is empty" would read as a cloud where
/// everything was deleted.
#[derive(Debug, Default)]
pub struct SuspendedProvider;

pub fn suspended_provider() -> Box<dyn Provider> {
    Box::new(SuspendedProvider)
}

impl SuspendedProvider {
    fn refuse<T>() -> Result<T, ProviderError> {
        Err(ProviderError::permanent(
            "this profile does not run, so it has no provider to call",
        ))
    }
}

impl Provider for SuspendedProvider {
    fn name(&self) -> &'static str {
        "suspended"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_remote_changes_feed: false,
            supports_server_side_move: false,
            changes_feed_is_watched: false,
            small_transfers_share_a_commit: false,
            paced_small_lanes: false,
            changes_feed_reports_the_root: false,
            cloud_on_device: false,
        }
    }

    fn ensure_cloud_root(&self, _cloud_root: &str) -> Result<(), ProviderError> {
        Self::refuse()
    }

    fn take_cloud_root(
        &self,
        _cloud_root: &str,
        _identity: Option<&str>,
    ) -> Result<Option<String>, ProviderError> {
        Self::refuse()
    }

    fn root_identity(&self, _cloud_root: &str) -> Result<Option<String>, ProviderError> {
        Self::refuse()
    }

    fn enumerate(&self, _directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
        Self::refuse()
    }

    fn stat(&self, _path: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
        Self::refuse()
    }

    fn make_folder(&self, _path: &RemotePath) -> Result<(), ProviderError> {
        Self::refuse()
    }

    fn content_hash(&self, _path: &RemotePath) -> Result<String, ProviderError> {
        Self::refuse()
    }

    fn begin_upload(
        &self,
        _request: UploadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        Self::refuse()
    }

    fn begin_download(
        &self,
        _request: DownloadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        Self::refuse()
    }

    fn delete(
        &self,
        _path: &RemotePath,
        _op_id: &str,
        _seen: Option<&RemoteEntry>,
    ) -> Result<DeleteOutcome, ProviderError> {
        Self::refuse()
    }

    fn poll_changes(
        &self,
        _cursor: Option<&str>,
        _max_changes: usize,
    ) -> Result<ChangesPoll, ProviderError> {
        Self::refuse()
    }

    /// The records stay where they are: this stand-in runs in place of
    /// the provider that owes their work, on the state database of the
    /// profile, and that provider takes them when the profile runs
    /// again.
    fn resume_follow_ups(&self, _records: Vec<String>) -> Vec<String> {
        Vec::new()
    }
}

/// Inert provider for engine composition tests: every mutation
/// completes as a successful no-op and every read reports nothing. Not
/// selectable through the `provider` config key, and never the provider
/// of a profile of the daemon; a profile that does not run gets
/// [`SuspendedProvider`].
#[derive(Debug, Default)]
pub struct FilesystemStubProvider;

pub fn inert_stub_provider() -> Box<dyn Provider> {
    Box::new(FilesystemStubProvider)
}

impl Provider for FilesystemStubProvider {
    fn name(&self) -> &'static str {
        "filesystem_stub"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_remote_changes_feed: false,
            supports_server_side_move: false,
            changes_feed_is_watched: false,
            small_transfers_share_a_commit: false,
            paced_small_lanes: false,
            changes_feed_reports_the_root: false,
            cloud_on_device: false,
        }
    }

    fn ensure_cloud_root(&self, cloud_root: &str) -> Result<(), ProviderError> {
        // Inert stub: it has no cloud side, so "ensuring" is a logged
        // no-op by design (not a silent trait default).
        logging::info(
            "Filesystem stub provider treats the cloud root as always present",
            &[("cloud_root", cloud_root.to_string())],
        );
        Ok(())
    }

    fn take_cloud_root(
        &self,
        _cloud_root: &str,
        _identity: Option<&str>,
    ) -> Result<Option<String>, ProviderError> {
        Ok(None)
    }

    fn root_identity(&self, _cloud_root: &str) -> Result<Option<String>, ProviderError> {
        // Always present, never identified: the stub has no cloud side
        // to tell apart from another.
        Ok(None)
    }

    fn enumerate(&self, _directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
        Ok(Vec::new())
    }

    fn stat(&self, _path: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
        Ok(None)
    }

    fn content_hash(&self, path: &RemotePath) -> Result<String, ProviderError> {
        Err(ProviderError::not_found(format!(
            "stub provider has no remote object at {path}"
        )))
    }

    fn begin_upload(
        &self,
        _request: UploadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        Ok(Box::new(NoopTransferSession))
    }

    fn begin_download(
        &self,
        request: DownloadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        Err(ProviderError::not_found(format!(
            "stub provider has no remote object at {}",
            request.remote_path
        )))
    }

    fn delete(
        &self,
        _path: &RemotePath,
        _op_id: &str,
        _seen: Option<&RemoteEntry>,
    ) -> Result<DeleteOutcome, ProviderError> {
        Ok(DeleteOutcome::Removed)
    }

    fn poll_changes(
        &self,
        _cursor: Option<&str>,
        _max_changes: usize,
    ) -> Result<ChangesPoll, ProviderError> {
        Ok(ChangesPoll::Page(RemoteChangesPage {
            changes: Vec::new(),
            next_cursor: "0".to_string(),
            root_changed: false,
            has_more: false,
        }))
    }
}

/// Upload session of the stub provider: completes immediately without
/// side effects. The zero-length hash keeps outcomes well-formed for
/// composition tests.
struct NoopTransferSession;

impl TransferSession for NoopTransferSession {
    fn step(&mut self, _max_bytes: u64) -> Result<TransferStep, ProviderError> {
        Ok(TransferStep::Completed(TransferOutcome {
            bytes_total: 0,
            content_hash: filesystem::hash_hex_of_bytes(b""),
            remote_modified_at: None,
            remote_id: None,
            folder_ids: Vec::new(),
            left_its_name: false,
        }))
    }

    fn abort(&mut self) {}
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// What each [`Provider::enumerate_pages`] does. `directory` holds two
    /// entries or more, and no directory is at `gone`.
    pub(crate) fn contract_of_pages(
        provider: &dyn Provider,
        directory: &RemotePath,
        gone: &RemotePath,
    ) {
        use std::collections::BTreeSet;
        let paths = |entries: Vec<RemoteEntry>| -> BTreeSet<String> {
            let path = |entry: RemoteEntry| entry.path.as_str().to_string();
            entries.into_iter().map(path).collect()
        };
        let listed = paths(provider.enumerate(directory).expect("list"));
        assert!(listed.len() > 1, "{listed:?}");
        let mut all = BTreeSet::new();
        let ended = provider.enumerate_pages(directory, &mut |page| {
            all.extend(paths(page));
            true
        });
        assert_eq!((ended, all), (Ok(true), listed));

        let mut found = false;
        provider
            .enumerate_pages(directory, &mut |page| {
                assert!(!found, "a page after the caller stopped");
                found = !page.is_empty();
                !found
            })
            .expect("pages");
        assert!(found);

        let no_page = &mut |_| panic!("a page of a directory that is gone");
        let error = provider.enumerate_pages(gone, no_page).expect_err("gone");
        assert_eq!(error.kind, ProviderErrorKind::NotFound, "{error}");
    }

    #[test]
    fn a_folder_on_a_disk_keeps_the_contract_of_pages() {
        let folder = tempfile::tempdir().expect("tempdir");
        for name in ["a.txt", "b.txt"] {
            std::fs::write(folder.path().join(name), name).expect("file");
        }
        let provider = filesystem::FilesystemProvider::with_root(folder.path()).expect("provider");
        let gone = RemotePath::new("gone").expect("path");
        contract_of_pages(&provider, &RemotePath::root(), &gone);
    }

    #[test]
    fn a_payload_write_with_no_room_is_a_full_device_and_any_other_is_transient() {
        let payload = Path::new("/sync/docs/.vapor-tmp-dl-a-op1");
        for no_room in [
            std::io::Error::from(std::io::ErrorKind::StorageFull),
            std::io::Error::from(std::io::ErrorKind::QuotaExceeded),
        ] {
            let error = ProviderError::download_write("write", payload, &no_room);
            assert_eq!(error.kind, ProviderErrorKind::DeviceFull, "{error}");
            assert_eq!(
                error.kind.retry_classification(),
                vapor_shared::RetryFailureKind::Transient
            );
        }
        // The error of the OS, as a write gets it.
        #[cfg(unix)]
        {
            const ENOSPC: i32 = 28;
            let error = ProviderError::download_write(
                "write",
                payload,
                &std::io::Error::from_raw_os_error(ENOSPC),
            );
            assert_eq!(error.kind, ProviderErrorKind::DeviceFull, "{error}");
        }
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let error = ProviderError::download_write("create", payload, &denied);
        assert_eq!(error.kind, ProviderErrorKind::Transient, "{error}");
    }

    #[test]
    fn inert_stub_provider_is_the_filesystem_stub() {
        let provider = inert_stub_provider();
        assert_eq!(provider.name(), "filesystem_stub");
    }

    #[test]
    fn poll_is_blocked_when_throttle_is_suspended() {
        let provider = FilesystemStubProvider;
        assert!(provider.poll_allowed(ThrottleState::Light));
        assert!(!provider.poll_allowed(ThrottleState::Suspended));
    }

    #[test]
    fn the_provider_of_a_profile_that_does_not_run_refuses_every_call() {
        let provider = SuspendedProvider;
        let path = RemotePath::new("notes/a.txt").expect("path");
        // A stand-in that answered would describe a cloud that is empty,
        // which reads as "everything was deleted".
        assert!(provider.ensure_cloud_root("/Vapor").is_err());
        assert!(provider.enumerate(&RemotePath::root()).is_err());
        assert!(provider.stat(&path).is_err());
        assert!(provider.delete(&path, "op", None).is_err());
        assert!(provider.poll_changes(None, 10).is_err());
        assert!(
            provider
                .begin_upload(UploadRequest {
                    folder_known: None,
                    local_source: std::path::PathBuf::from("/tmp/vapor-test-source"),
                    remote_path: path.clone(),
                    op_id: "op".to_string(),
                    precondition: RemotePrecondition::None,
                    planned_hash: PlannedHash::new("00").expect("a hash"),
                })
                .is_err()
        );
        assert!(!provider.capabilities().supports_remote_changes_feed);
    }

    #[test]
    fn filesystem_stub_upload_completes_as_noop() {
        let provider = FilesystemStubProvider;
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                local_source: PathBuf::from("/tmp/source.txt"),
                remote_path: RemotePath::new("docs/source.txt").expect("remote path"),
                op_id: "op-1".to_string(),
                precondition: RemotePrecondition::None,
                planned_hash: PlannedHash::new("00").expect("a hash"),
            })
            .expect("stub upload session");
        match session.step(1024).expect("step") {
            TransferStep::Completed(outcome) => assert_eq!(outcome.bytes_total, 0),
            other => panic!("expected immediate completion, got {other:?}"),
        }
    }

    #[test]
    fn a_planned_hash_is_never_empty_and_never_equal_to_a_missing_one() {
        assert!(PlannedHash::new("").is_none(), "an empty text is no hash");
        assert!(PlannedHash::new("not hex").is_none());
        let planned = PlannedHash::new("00AbcDef").expect("a hash");
        assert!(
            planned.is("00abcdef"),
            "the case of a digit is no difference"
        );
        assert!(!planned.is(""), "a digest that is missing is not this hash");
        assert!(!planned.is("00abcde"));
    }

    #[test]
    fn provider_error_maps_taxonomy_to_retry_classification() {
        let error = ProviderError::precondition_failed("etag mismatch");
        assert_eq!(
            error.kind.retry_classification(),
            vapor_shared::RetryFailureKind::Transient
        );
        let not_found = ProviderError::not_found("gone");
        assert_eq!(
            not_found.kind.retry_classification(),
            vapor_shared::RetryFailureKind::Permanent
        );
    }

    /// A profile can change its provider, and its state database then
    /// holds what the provider before it owed. A provider never takes
    /// the record of another kind: it would act on ids, paths, or a
    /// folder of another cloud.
    #[test]
    fn no_provider_takes_a_follow_up_record_of_another_kind() {
        let now_ms = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("a time after the epoch")
            .as_millis() as u64;
        let folder = tempfile::tempdir().expect("tempdir");
        let caps = std::sync::Arc::new(
            vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host(),
        );
        let disk = || {
            filesystem::FilesystemProvider::with_manual_feed(folder.path(), caps.clone())
                .expect("provider")
                .0
        };
        let drive = || {
            gdrive::GoogleDriveProvider::new(
                gdrive::GdriveConfig {
                    client_id: "client".to_string(),
                    client_secret: None,
                    profile_id: "default".to_string(),
                },
                std::sync::Arc::new(vapor_platform::InMemorySecretStore::new()),
                std::sync::Arc::new(http::ScriptedHttpTransport::new()),
            )
        };
        let disk_records = filesystem::follow_up_records_of_each_kind(folder.path(), now_ms);
        let drive_records = gdrive::follow_up_records_of_each_kind(now_ms);
        assert_eq!(disk_records.len(), 2);
        assert_eq!(drive_records.len(), 8);

        // Each provider takes all of its own, so each sample is a
        // record that its provider reads.
        assert_eq!(
            disk().resume_follow_ups(disk_records.clone()),
            Vec::<String>::new()
        );
        assert_eq!(
            drive().resume_follow_ups(drive_records.clone()),
            Vec::<String>::new()
        );

        assert_eq!(
            drive().resume_follow_ups(disk_records.clone()),
            disk_records
        );
        assert_eq!(
            disk().resume_follow_ups(drive_records.clone()),
            drive_records
        );
    }
}
