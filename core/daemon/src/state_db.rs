use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use vapor_shared::{constants, logging::sanitize_diagnostic_text, runtime_paths};

use crate::decision_loss::Loss;
use crate::event_intents::PendingIntentKind;
use crate::local_version::LocalVersion;
use crate::retry::{RetryDecision, RetryFailureKind, RetryPolicy};
use crate::state_migrations::{self, Schema};

const CURRENT_SCHEMA_VERSION: i64 = Schema::SHIPPED.version;

/// The newest queued deletions, each with its path when the path has no
/// sync index row (the deletion of a folder) and with none when it has
/// one. `kind = 'delete'` is spelled as in the predicate of
/// `idx_queue_intents_deletions`, and nothing else filters the queue,
/// so the read stays on that index and takes its order from it, with no
/// sort on any version of SQLite: a filter on the state would take the
/// index of the lease order and sort the whole queue, and an outer
/// query over a bounded inner read made SQLite 3.46 sort that read.
/// Every row of the table is pending or leased; an intent that ends
/// leaves it.
const QUEUED_FOLDER_DELETIONS_QUERY: &str = "SELECT CASE WHEN EXISTS (
             SELECT 1 FROM sync_index WHERE sync_index.path_text = queue_intents.path_text
         ) THEN NULL ELSE path_text END
     FROM queue_intents
     WHERE kind = 'delete'
     ORDER BY id DESC LIMIT ?1";
/// Whether a path, or a path under it, has a deletion that an answer
/// queued. Read at each end of such a deletion, while the uploads of a
/// folder that took the name can wait under it. The predicate is spelled
/// as in `idx_queue_intents_answer_deletions`, and the query names that
/// index, since SQLite takes the index of all paths by itself. With an
/// `OR` in place of the two halves, SQLite reads that index from its
/// start. So the read is two seeks and passes over no other intent.
const DELETIONS_OF_ANSWERS_QUERY: &str = "SELECT 1
     FROM queue_intents INDEXED BY idx_queue_intents_answer_deletions
     WHERE kind = 'delete' AND approved != 0 AND path_text = ?1
     UNION ALL
     SELECT 1
     FROM queue_intents INDEXED BY idx_queue_intents_answer_deletions
     WHERE kind = 'delete' AND approved != 0 AND path_text >= ?2 AND path_text < ?3
     LIMIT 1";
/// Whether a path itself has such a deletion.
const DELETION_OF_AN_ANSWER_AT_QUERY: &str = "SELECT 1
     FROM queue_intents INDEXED BY idx_queue_intents_answer_deletions
     WHERE kind = 'delete' AND approved != 0 AND path_text = ?1
     LIMIT 1";
/// How long a database that was set aside (corrupt, or of another
/// schema version) stays on disk for inspection.
const QUARANTINE_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const STATE_PENDING: &str = "pending";
const STATE_LEASED: &str = "leased";
/// Candidate conflict copies: the marker match is what the partial
/// indexes cover; the strict name grammar is applied in Rust so a user
/// file that merely contains the marker text is not counted. The
/// `LIKE` pattern is inlined (not bound) because the planner only uses
/// a partial index when the query's predicate is the index's own.
const UNRESOLVED_CONFLICT_COPY_QUERY: &str =
    "SELECT path_text FROM sync_index WHERE path_text LIKE '%~conflict-%'
     UNION
     SELECT path_text FROM queue_intents
     WHERE path_text LIKE '%~conflict-%' AND kind IN ('upload', 'rename')";

#[derive(Debug)]
pub enum StateDbError {
    Io(std::io::Error),
    Sql(rusqlite::Error),
    SchemaVersionMismatch {
        found: i64,
        expected: i64,
    },
    MissingSchemaVersion,
    InvalidSchemaVersion(i64),
    /// The page check of SQLite found damage: its first finding.
    Damaged(String),
    InvalidTimestampMillis(i64),
    InvalidAttemptCount(i64),
    InvalidStateValue(String),
    /// No open question has the number that an answer names.
    QuestionClosed(String),
    /// The question of this number is not the one that was answered.
    QuestionChanged(i64),
    InvalidIntentKind(String),
    InvalidIntentState(String),
    TimeBeforeUnixEpoch,
    MissingIntentRecord(i64),
    NonUtf8Path(String),
    /// A rollback journal is next to the database: a write is in progress,
    /// or it stopped in the middle and only a connection that may write
    /// takes it back.
    UnfinishedWrite,
}

impl fmt::Display for StateDbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::Sql(error) => write!(f, "SQLite error: {error}"),
            Self::SchemaVersionMismatch { found, expected } if found < expected => write!(
                f,
                "the database is of an older version of Vapor (schema {found}, and this one has \
                 {expected}); the daemon carries it over when it starts"
            ),
            Self::SchemaVersionMismatch { found, expected } => {
                write!(f, "unsupported schema version {found}; expected {expected}")
            }
            Self::Damaged(finding) => write!(f, "the database is damaged: {finding}"),
            Self::MissingSchemaVersion => write!(f, "missing schema version row"),
            Self::InvalidSchemaVersion(version) => {
                write!(f, "invalid schema version value {version}")
            }
            Self::InvalidTimestampMillis(millis) => {
                write!(f, "invalid timestamp millis value {millis}")
            }
            Self::InvalidAttemptCount(value) => write!(f, "invalid attempt count value {value}"),
            Self::InvalidStateValue(message) => write!(f, "invalid state value: {message}"),
            Self::QuestionClosed(message) => write!(f, "{message}"),
            Self::QuestionChanged(id) => write!(
                f,
                "decision {id} changed since it was read; nothing was done, read it with `vapor \
                 decisions show {id}` and answer again"
            ),
            Self::InvalidIntentKind(kind) => write!(f, "invalid intent kind '{kind}'"),
            Self::InvalidIntentState(state) => write!(f, "invalid intent state '{state}'"),
            Self::TimeBeforeUnixEpoch => write!(f, "time before UNIX epoch is unsupported"),
            Self::MissingIntentRecord(id) => write!(f, "missing durable intent record {id}"),
            Self::NonUtf8Path(display) => {
                write!(f, "non-UTF-8 path is not storable: {display}")
            }
            Self::UnfinishedWrite => write!(
                f,
                "a write is in progress or stopped in the middle; try again, and if this \
                 stays, the daemon takes the write back at its next start"
            ),
        }
    }
}

impl Error for StateDbError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sql(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for StateDbError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for StateDbError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

/// What a decision of the user allows an intent to do.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Approval {
    #[default]
    None,
    /// The upload gate lets the intent pass: the upload of a file
    /// whose cloud copy is gone is the user's own merge, not a cloud
    /// deletion to apply here. Nothing else changes: a deletion still
    /// needs its sync index row.
    Guards,
}

impl Approval {
    /// The value of the `approved` column. Any value other than 0
    /// reads as [`Approval::Guards`].
    fn stored(self) -> i64 {
        match self {
            Approval::None => 0,
            Approval::Guards => 1,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DurableIntentRecord {
    pub id: i64,
    pub path: PathBuf,
    pub kind: PendingIntentKind,
    /// Durable lease-order class (lower leases first); see
    /// [`crate::safeguards::durable_intent_priority_rank`].
    pub priority_rank: u8,
    pub enqueued_at: SystemTime,
    pub available_at: SystemTime,
    pub leased_at: Option<SystemTime>,
    /// How many times the intent failed and was put back for a retry.
    pub attempt_count: u32,
    /// How many times the planner put the intent back to wait for
    /// something else (a rename that may still pair, the entries of a
    /// folder that have to leave first). A wait is no failure: it has
    /// its own count, so a wait that goes on for days uses none of the
    /// retries of the intent.
    pub wait_count: u32,
    pub last_error: Option<String>,
    /// For a download whose remote object does not live at the local
    /// path's mirror (a name that collides on this filesystem,
    /// materialized as a conflict copy): the remote path to fetch.
    pub remote_path: Option<String>,
    /// The user approved this intent through a decision
    /// ([`Approval`]).
    pub approved: bool,
}

impl DurableIntentRecord {
    /// How many times the intent was put back so far, for a failure, for a
    /// wait, or for a rate limit of the cloud.
    pub fn tries(&self) -> u32 {
        self.looks().saturating_add(self.refusals())
    }

    /// How many times the intent was put back so far for what it found: a
    /// failure, or something to wait for. A refusal for a rate limit found
    /// nothing.
    pub(crate) fn looks(&self) -> u32 {
        self.attempt_count.saturating_add(self.wait_count)
    }

    /// How many times in a row the cloud refused the intent for a rate
    /// limit so far. The stored error says it, so each other failure and each
    /// other wait ends the count.
    fn refusals(&self) -> u32 {
        let refused = (self.last_error.as_deref())
            .and_then(|error| error.strip_prefix(constants::engine::RATE_LIMIT_WAIT_PREFIX));
        refused.map_or(0, |rest| {
            let times = rest.split_once(" times: ").map(|(times, _)| times.trim());
            times.and_then(|times| times.parse().ok()).unwrap_or(1)
        })
    }
}

/// Whether a stored error says that the cloud refused the work for a rate limit.
pub(crate) fn is_a_refusal(last_error: &str) -> bool {
    last_error.starts_with(constants::engine::RATE_LIMIT_WAIT_PREFIX)
}

/// The stored error of work that the cloud refused so many times in a row
/// ([`DurableIntentRecord::refusals`]).
fn refused_error(refusals: u32, error: &str) -> String {
    let prefix = constants::engine::RATE_LIMIT_WAIT_PREFIX;
    let error = sanitize_persisted_error(error);
    match refusals {
        1 => format!("{prefix}: {error}"),
        _ => format!("{prefix} {refusals} times: {error}"),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StateEntry {
    pub key: String,
    pub value: String,
    pub updated_at: SystemTime,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduledRetryRecord {
    pub intent: DurableIntentRecord,
    pub decision: RetryDecision,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DurableFailedIntentRecord {
    pub id: i64,
    pub path: PathBuf,
    pub kind: PendingIntentKind,
    pub failure_kind: RetryFailureKind,
    pub enqueued_at: SystemTime,
    pub failed_at: SystemTime,
    pub attempt_count: u32,
    pub last_error: String,
}

/// A file that cannot sync: a queued row that is blocked, or a row that
/// failed for good.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CannotSync {
    pub id: i64,
    /// The row failed for good; else it is blocked and tried again.
    pub failed: bool,
    pub path: PathBuf,
    pub kind: PendingIntentKind,
    pub tries: u32,
    pub reason: String,
    /// When the next try of a blocked row is due, or when a failed row
    /// failed. A row that [`Self::waits_for_a_repair`] has no next try
    /// that a time says.
    pub at: SystemTime,
}

impl CannotSync {
    /// Whether the row waits until Vapor can read the ignore rules of its
    /// folder. It is no try that failed, and it goes on when the user
    /// repaired what stops the read.
    pub fn waits_for_a_repair(&self) -> bool {
        is_unknown_rules_mark(&self.reason)
    }
}

/// What [`DurableStateDb::files_that_cannot_sync`] read.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CannotSyncList {
    pub files: Vec<CannotSync>,
    pub blocked: usize,
    pub failed: usize,
}

/// What [`DurableStateDb::forget_the_local_folder`] removed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ForgottenFolder {
    pub index_rows: usize,
    pub queued: usize,
    pub failed: usize,
}

#[derive(Debug)]
pub struct DurableStateDb {
    path: PathBuf,
    connection: Connection,
    /// A batch is open ([`Self::begin_batch`]): every write since then
    /// is part of one transaction, which [`Self::commit_batch`] ends.
    batch_open: bool,
    /// What the commit hook of the connection reads: a batch is open, so
    /// a commit before its own means that an error ended its
    /// transaction. Such a commit is refused, so no later write of the
    /// batch lands on its own.
    batch_guard: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// A part of the open batch failed and could not be taken back
    /// alone ([`Self::in_one_write`]): the commit of the batch refuses,
    /// so nothing of it lands.
    batch_poisoned: bool,
    /// Opened by [`Self::open_read_only`]: the end of the connection
    /// follows the rule of its `Drop`.
    reads_only: bool,
    /// What wrote or moved a row since [`Self::take_rows_written`].
    rows_written: Vec<RowsWritten>,
    /// See [`Self::note_a_move`].
    moves_made: crate::moves_made::MovesMade,
    /// The folders whose scan was asked for while a row for it waited in the
    /// queue, since [`Self::take_scans_asked_again`].
    scans_asked_again: std::collections::BTreeSet<PathBuf>,
    /// The folders that a scan was asked for, also one with a row of its own.
    scans_asked_for: std::collections::BTreeSet<PathBuf>,
    /// The volume of the local root keeps the number of each file, so the rows
    /// hold them ([`Self::keep_the_numbers_of_files`]).
    keeps_file_numbers: bool,
    /// The same for the time of the last change of each file
    /// ([`Self::keep_the_change_times_of_files`]).
    keeps_change_times: bool,
    /// What came into the queue since the open.
    tally: crate::queue_tally::QueueTally,
    /// How often the profile began anew with an empty index since the open.
    first_contacts: u64,
    /// How often the rows of the look of an answer were looked for
    /// under a whole folder ([`Self::remove_rows_of_a_look`]).
    #[cfg(test)]
    pub searches_for_rows_of_a_look: usize,
}

/// The size of a file, and its modification time in milliseconds.
pub type SizeAndTime = (u64, i64);

/// Rows of the sync index that got their path, or their word on a sync, just
/// now. No pass over the rows saw them under the ignore rules.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RowsWritten {
    File(PathBuf),
    /// All rows under a folder that moved here.
    Under(PathBuf),
}

/// One write of several statements that lands whole or not at all: a
/// transaction of its own, or a savepoint inside the batch that is
/// open. Dropped without a commit, it is taken back.
enum Atomic<'connection> {
    Transaction(rusqlite::Transaction<'connection>),
    Savepoint(rusqlite::Savepoint<'connection>),
}

impl<'connection> Atomic<'connection> {
    fn begin(connection: &'connection mut Connection, in_batch: bool) -> rusqlite::Result<Self> {
        if in_batch {
            connection.savepoint().map(Self::Savepoint)
        } else {
            connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map(Self::Transaction)
        }
    }

    fn commit(self) -> rusqlite::Result<()> {
        match self {
            Self::Transaction(transaction) => transaction.commit(),
            Self::Savepoint(savepoint) => savepoint.commit(),
        }
    }
}

impl std::ops::Deref for Atomic<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match self {
            Self::Transaction(transaction) => transaction,
            Self::Savepoint(savepoint) => savepoint,
        }
    }
}

/// The prepared statements a connection keeps. Each statement that a
/// tick runs for every file is prepared once and kept: to parse it at
/// each call took a fifth of the tick thread in a burst of small
/// files. The cache drops the statement used least recently, so it
/// holds more than the statements that a tick runs.
const STATEMENT_CACHE_CAPACITY: usize = 64;

#[cfg(test)]
thread_local! {
    static DISCARDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread withdrew the work under a folder so far.
#[cfg(test)]
pub(crate) fn discards_of_this_thread() -> usize {
    DISCARDS.with(std::cell::Cell::get)
}

/// A row of the queue in a git repository.
pub(crate) struct IntentInARepository {
    pub id: i64,
    pub path: PathBuf,
    /// It waits; one that is not pending is in work.
    pub is_pending: bool,
    /// It failed so often that it counts as blocked.
    pub is_blocked: bool,
    /// The stored reason, when it waits for something.
    pub waits_for: Option<String>,
    pub available_at: SystemTime,
}

/// Where the folders of this device were before, as far as the index knows it.
/// Each folder is asked about one time: for the reports of one tick.
pub(crate) struct PlacesBefore<'a> {
    local_root: &'a Path,
    of_folders: std::collections::HashMap<PathBuf, Vec<PathBuf>>,
}

impl<'a> PlacesBefore<'a> {
    pub(crate) fn new(local_root: &'a Path) -> Self {
        Self {
            local_root,
            of_folders: Default::default(),
        }
    }
}

/// The files that run now.
#[derive(Default)]
struct RunningFiles {
    rows: std::collections::HashSet<i64>,
    /// The rows more that there are for one of these files.
    more: u64,
    /// The files that could not sync before and are tried again.
    tried_again: u64,
}

/// The scans of folders in the queue.
struct QueuedScans {
    all: u64,
    blocked: u64,
    /// The ones that run or are due, and are not blocked.
    go_on: u64,
}

impl DurableStateDb {
    pub fn open_default() -> Result<Self, StateDbError> {
        Self::open(runtime_paths::sqlite_database_path())
    }

    /// The daemon's open. A database of an older version of Vapor is
    /// carried over to the schema of this one, with everything in it.
    ///
    /// A file that cannot serve as the state database is set aside next
    /// to itself and a fresh database takes its place: a file that is
    /// not a readable SQLite database or fails the page check
    /// (`vapor.sqlite.corrupt-<ms>`), and a database that a newer
    /// version wrote, or one from before the first published version
    /// (`vapor.sqlite.schema-v<n>-<ms>`). The startup whole-scope
    /// reconcile rebuilds the index, and with no index row nothing is
    /// deleted on either side. Files set aside stay for the retention
    /// window, then go.
    pub fn open_with_corruption_recovery(
        path: impl AsRef<Path>,
        now: SystemTime,
    ) -> Result<Self, StateDbError> {
        Self::open_for_the_daemon(path.as_ref(), now, &Schema::SHIPPED)
    }

    pub(crate) fn open_for_the_daemon(
        path: &Path,
        now: SystemTime,
        schema: &Schema,
    ) -> Result<Self, StateDbError> {
        let path = path.to_path_buf();
        prune_quarantined(&path, now);
        state_migrations::remove_unfinished_copy(&path);
        // Only a file that can never serve may be set aside. Transient
        // failures (disk full, I/O errors, busy locks, permissions)
        // must not replace a healthy database full of pending intent
        // state; they surface as ordinary startup failures so the
        // crash-loop guard retries instead.
        let reason = match Self::open_carried_over(&path, now, schema) {
            Ok(database) => {
                // It reads the whole file, and a start waits for it.
                crate::logging::debug("Checking each page of the state DB", &[]);
                match finding_of_the_page_check(&database.connection) {
                    Ok(None) => return Ok(database),
                    Ok(Some(finding)) => QuarantineReason::Corrupt(finding),
                    Err(StateDbError::Sql(error)) if is_corruption_error(&error) => {
                        QuarantineReason::Corrupt(error.to_string())
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(StateDbError::Sql(error)) if is_corruption_error(&error) => {
                QuarantineReason::Corrupt(error.to_string())
            }
            Err(StateDbError::Damaged(finding)) => QuarantineReason::Corrupt(finding),
            Err(StateDbError::SchemaVersionMismatch { found, .. }) => {
                QuarantineReason::OtherSchema(found)
            }
            Err(error) => return Err(error),
        };
        let now_ms = system_time_to_millis(now).unwrap_or(0);
        let quarantine = match &reason {
            QuarantineReason::Corrupt(_) => path.with_extension(format!("sqlite.corrupt-{now_ms}")),
            QuarantineReason::OtherSchema(found) => {
                path.with_extension(format!("sqlite.schema-v{found}-{now_ms}"))
            }
        };
        let metadata = [
            ("database_path", path.display().to_string()),
            ("quarantine_path", quarantine.display().to_string()),
        ];
        match &reason {
            QuarantineReason::Corrupt(finding) => crate::logging::error(
                "Durable state DB is corrupt; setting it aside and starting fresh",
                &[
                    metadata[0].clone(),
                    metadata[1].clone(),
                    ("error", finding.clone()),
                ],
            ),
            QuarantineReason::OtherSchema(found) => crate::logging::info(
                "Durable state DB has another schema version; setting it aside and rebuilding from a whole-scope reconcile",
                &[
                    metadata[0].clone(),
                    metadata[1].clone(),
                    ("found", found.to_string()),
                    ("expected", schema.version.to_string()),
                ],
            ),
        }
        std::fs::rename(&path, &quarantine)?;
        // WAL/SHM siblings belong to the database that was set aside.
        for suffix in ["-wal", "-shm"] {
            let mut sibling = path.clone().into_os_string();
            sibling.push(suffix);
            let _ = std::fs::remove_file(std::path::PathBuf::from(sibling));
        }
        Self::open_as(&path, schema.version)
    }

    /// Opens the database at the version of `schema`. One of an older
    /// version is carried over first, when `schema` has a way from it.
    pub(crate) fn open_carried_over(
        path: &Path,
        now: SystemTime,
        schema: &Schema,
    ) -> Result<Self, StateDbError> {
        let (found, steps) = match Self::open_as(path, schema.version) {
            Err(StateDbError::SchemaVersionMismatch { found, expected }) => {
                match schema.way_from(found) {
                    Some(steps) => (found, steps),
                    None => return Err(StateDbError::SchemaVersionMismatch { found, expected }),
                }
            }
            opened => return opened,
        };
        let began = Instant::now();
        let copy = state_migrations::carry_over(path, found, steps, schema, now)?;
        crate::logging::info(
            "Carried the durable state DB of an older version over to this one",
            &[
                ("database_path", path.display().to_string()),
                ("found", found.to_string()),
                ("now", schema.version.to_string()),
                (
                    "copy_of_the_old_one",
                    copy.map_or("none".to_string(), |copy| copy.display().to_string()),
                ),
                ("milliseconds", began.elapsed().as_millis().to_string()),
            ],
        );
        Self::open_as(path, schema.version)
    }

    /// Opens the database for a caller that does not own it (the CLI).
    /// A database of another schema version is an error here: only the
    /// daemon carries it over or sets it aside, since the daemon of the
    /// version before can still use it.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StateDbError> {
        Self::open_as(path.as_ref(), CURRENT_SCHEMA_VERSION)
    }

    pub(crate) fn open_as(path: &Path, version: i64) -> Result<Self, StateDbError> {
        runtime_paths::ensure_private_file(path)?;

        let connection = Connection::open(path)?;
        runtime_paths::ensure_private_file(path)?;
        Self::over(path.to_path_buf(), connection, version)
    }

    /// [`Self::open`] for a caller that writes in the database of a
    /// profile: `None` when it has no database. The file is never made,
    /// also when a removal of the profile deletes it at the same moment.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Option<Self>, StateDbError> {
        let path = path.as_ref().to_path_buf();
        let flags = OpenFlags::default().difference(OpenFlags::SQLITE_OPEN_CREATE);
        let opened = Connection::open_with_flags(&path, flags)
            .map_err(StateDbError::from)
            .and_then(|connection| Self::over(path.clone(), connection, CURRENT_SCHEMA_VERSION));
        match opened {
            Ok(database) => Ok(Some(database)),
            Err(_) if matches!(path.try_exists(), Ok(false)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Opens the database of a profile to read it only, for a caller that
    /// does not run the profile. `None` when there is no database: no
    /// file, also when a removal of the profile deletes it during the
    /// open, or a file with no schema yet, which the daemon makes at that
    /// moment. A database of another schema version is an error, and it
    /// stays as it is.
    ///
    /// The connection cannot change the database. Before its first read,
    /// `query_only` makes SQLite refuse every statement that writes, and
    /// the connection is set to end with no checkpoint of the log into
    /// the database. It sets no journal mode, no schema, and no commit
    /// hook, so it takes no lock that a write waits for: it does not wait
    /// for the daemon and does not hold it up.
    ///
    /// A rollback journal next to the database is an error, because the
    /// first read would replay the journal of a write that stopped in the
    /// middle. SQLite also makes one for the first write of a new
    /// database, before the daemon sets the WAL mode, so the error can be
    /// gone a moment later.
    ///
    /// The flags are read-write because the SQLite of macOS refuses a
    /// read-only open of a WAL database whose `-wal` file is gone. When the
    /// log is empty, the connection ends as any connection does, so a read
    /// leaves no file that a plain connection would not leave, and that end
    /// has nothing to write into the database. A log with content stays as it
    /// is, and the read can leave a `-shm` next to it, after a daemon that
    /// ended or was killed; the daemon takes them over at its next start. The one
    /// window: a writer that starts, writes, and dies between the look at the
    /// log and the end of the read. The end then checkpoints the frames that
    /// the writer committed, which is safe.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Option<Self>, StateDbError> {
        let path = path.as_ref();
        match Self::read_only(path, CURRENT_SCHEMA_VERSION) {
            Err(_) if matches!(path.try_exists(), Ok(false)) => Ok(None),
            answer => answer,
        }
    }

    /// Whether an older version than `version` wrote the database at `path`: the
    /// number that it has then. The look changes no row and makes no database.
    /// `None` also for one that cannot be read now.
    pub(crate) fn older_version_at(path: &Path, version: i64) -> Option<i64> {
        match Self::read_only(path, version) {
            Err(StateDbError::SchemaVersionMismatch { found, .. }) if found < version => {
                Some(found)
            }
            _ => None,
        }
    }

    fn read_only(path: &Path, version: i64) -> Result<Option<Self>, StateDbError> {
        let mut journal = path.as_os_str().to_owned();
        journal.push("-journal");
        if PathBuf::from(journal).try_exists()? {
            return Err(StateDbError::UnfinishedWrite);
        }
        let flags = OpenFlags::default().difference(OpenFlags::SQLITE_OPEN_CREATE);
        let connection = Connection::open_with_flags(path, flags)?;
        connection.execute_batch("PRAGMA query_only = ON;")?;
        connection.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )?;
        // Every way out from here ends the connection by the rule of `Drop`.
        let mut database =
            Self::from_parts(path.to_path_buf(), connection, Default::default(), true);
        configure_every_connection(&mut database.connection)?;
        if !has_schema_meta(&database.connection)? {
            return Ok(None);
        }
        match read_schema_version(&database.connection)? {
            None => return Ok(None),
            Some(found) if found != version => {
                return Err(StateDbError::SchemaVersionMismatch {
                    found,
                    expected: version,
                });
            }
            Some(_) => {}
        }
        Ok(Some(database))
    }

    fn over(path: PathBuf, mut connection: Connection, version: i64) -> Result<Self, StateDbError> {
        configure_connection(&mut connection)?;
        ensure_schema(&mut connection, version)?;
        Self::with_connection(path, connection)
    }

    fn with_connection(path: PathBuf, mut connection: Connection) -> Result<Self, StateDbError> {
        let batch_guard = guard_the_batch(&mut connection)?;
        let mut state_db = Self::from_parts(path, connection, batch_guard, false);
        let rows = state_db.queue_depth()? as u64;
        let scans = state_db.queued_scans(SystemTime::UNIX_EPOCH)?.all;
        state_db.tally = crate::queue_tally::QueueTally::starting_with(rows - scans, rows);
        Ok(state_db)
    }

    fn from_parts(
        path: PathBuf,
        connection: Connection,
        batch_guard: std::sync::Arc<std::sync::atomic::AtomicBool>,
        reads_only: bool,
    ) -> Self {
        Self {
            path,
            connection,
            batch_open: false,
            batch_guard,
            batch_poisoned: false,
            reads_only,
            rows_written: Vec::new(),
            moves_made: crate::moves_made::MovesMade::default(),
            scans_asked_again: std::collections::BTreeSet::new(),
            scans_asked_for: std::collections::BTreeSet::new(),
            keeps_file_numbers: false,
            keeps_change_times: false,
            tally: crate::queue_tally::QueueTally::default(),
            first_contacts: 0,
            #[cfg(test)]
            searches_for_rows_of_a_look: 0,
        }
    }

    /// A private, process-local database: the inert runtime a parked
    /// profile is composed with when its own state DB cannot be read.
    pub fn open_in_memory() -> Result<Self, StateDbError> {
        let mut connection = Connection::open_in_memory()?;
        configure_connection(&mut connection)?;
        ensure_schema(&mut connection, CURRENT_SCHEMA_VERSION)?;
        Self::with_connection(PathBuf::from(":memory:"), connection)
    }

    /// Starts a batch: every write until [`Self::commit_batch`] is one
    /// transaction, and so one write to the log of the database. The
    /// runtime opens one for each tick. A burst of small files costs
    /// about three writes for each file; each on its own was a write to
    /// the log, which on macOS waits behind the flush of the drive that
    /// the transfers of the same moment ask for.
    ///
    /// A daemon that is killed inside a batch loses the writes of that
    /// batch and nothing else: the intents of that tick are leased or
    /// pending again at the next start, and each one is planned against
    /// what the two sides hold then.
    pub fn begin_batch(&mut self) -> Result<(), StateDbError> {
        if !self.batch_open {
            self.connection.execute_batch("BEGIN IMMEDIATE")?;
            self.set_batch_open(true);
        }
        Ok(())
    }

    /// Ends the batch that is open, when there is one. A commit that
    /// fails leaves no transaction behind: what it held is rolled back,
    /// and the error says that the writes of the batch are gone.
    pub fn commit_batch(&mut self) -> Result<(), StateDbError> {
        if self.batch_open {
            self.set_batch_open(false);
            if std::mem::take(&mut self.batch_poisoned) {
                let _ = self.connection.execute_batch("ROLLBACK");
                return Err(StateDbError::InvalidStateValue(
                    "a part of the batch could not be taken back, so none of it was saved"
                        .to_string(),
                ));
            }
            if let Err(error) = self.connection.execute_batch("COMMIT") {
                if !self.connection.is_autocommit() {
                    let _ = self.connection.execute_batch("ROLLBACK");
                }
                return Err(error.into());
            }
        }
        Ok(())
    }

    fn set_batch_open(&mut self, open: bool) {
        self.batch_open = open;
        self.batch_guard
            .store(open, std::sync::atomic::Ordering::SeqCst);
    }

    /// Runs `writes` as one write: all of them land, or none. Inside the
    /// batch that is open it is a part of that batch that can be taken
    /// back alone. With no batch open it is a transaction of its own.
    pub fn in_one_write<T>(
        &mut self,
        writes: impl FnOnce(&mut Self) -> Result<T, StateDbError>,
    ) -> Result<T, StateDbError> {
        let in_batch = self.batch_open;
        self.connection.execute_batch(if in_batch {
            "SAVEPOINT one_write"
        } else {
            "BEGIN IMMEDIATE"
        })?;
        // The writes inside take the open transaction for a batch, so
        // none of them starts one of its own.
        self.set_batch_open(true);
        // A panic in the writes must not leave half of them behind: the
        // tick that catches it commits its batch.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| writes(self)));
        self.set_batch_open(in_batch);
        // A write inside that could not be taken back alone marks the
        // batch. With no batch open, this write is the batch.
        let poisoned = !in_batch && std::mem::take(&mut self.batch_poisoned);
        let landed = matches!(outcome, Ok(Ok(_))) && !poisoned;
        let end = match (landed, in_batch) {
            (true, true) => "RELEASE one_write",
            (true, false) => "COMMIT",
            (false, true) => "ROLLBACK TO one_write; RELEASE one_write",
            (false, false) => "ROLLBACK",
        };
        let ended = self.connection.execute_batch(end);
        if ended.is_err() {
            if in_batch {
                // The writes could not be taken back alone, so the
                // batch must not land with them: its commit fails.
                self.batch_poisoned = true;
                // An error that ended the transaction of the batch (a
                // full drive) leaves the connection in autocommit, and
                // the later writes of the batch would land one by one.
                // They go into a new transaction, which the commit of
                // the batch takes back.
                if self.connection.is_autocommit() {
                    let _ = self.connection.execute_batch("BEGIN IMMEDIATE");
                }
            } else if !self.connection.is_autocommit() {
                let _ = self.connection.execute_batch("ROLLBACK");
            }
        }
        match outcome {
            Err(panic) => std::panic::resume_unwind(panic),
            Ok(outcome) => match ended {
                Ok(()) if poisoned => outcome.and(Err(StateDbError::InvalidStateValue(
                    "a part of the write could not be taken back alone, so none of it was saved"
                        .to_string(),
                ))),
                Ok(()) => outcome,
                Err(error) => outcome.and(Err(error.into())),
            },
        }
    }

    /// Makes the commit of the next batch that writes the state `key` fail,
    /// as [`Self::fail_the_commit_of_the_open_batch`] does.
    #[cfg(test)]
    pub(crate) fn fail_the_commit_that_writes(&mut self, key: &str) {
        self.connection
            .execute_batch(&format!(
                "CREATE TEMP TABLE commit_fault_parent (id INTEGER PRIMARY KEY);
                 CREATE TEMP TABLE commit_fault_child (
                     parent INTEGER REFERENCES commit_fault_parent(id)
                         DEFERRABLE INITIALLY DEFERRED
                 );
                 CREATE TEMP TRIGGER commit_fault AFTER INSERT ON main.state_entries
                 WHEN NEW.key = '{key}'
                 BEGIN INSERT INTO commit_fault_child (parent) VALUES (1); END;"
            ))
            .expect("a trigger that fails the commit");
    }

    /// Makes the commit of the batch that is open fail, as a full drive
    /// does: a row that breaks a rule which is checked at the commit.
    #[cfg(test)]
    pub(crate) fn fail_the_commit_of_the_open_batch(&mut self) {
        assert!(self.batch_open, "a batch is open");
        self.connection
            .execute_batch(
                "CREATE TEMP TABLE commit_fault_parent (id INTEGER PRIMARY KEY);
                 CREATE TEMP TABLE commit_fault_child (
                     parent INTEGER REFERENCES commit_fault_parent(id)
                         DEFERRABLE INITIALLY DEFERRED
                 );
                 INSERT INTO commit_fault_child (parent) VALUES (1);",
            )
            .expect("a row that fails the commit");
    }

    /// Makes each `event` (`INSERT` or `UPDATE`) on `table` that meets
    /// `condition` fail, as a full drive fails one write, until
    /// [`Self::clear_write_faults`]. `condition` is SQL on the row, as
    /// `NEW.key = 'x'`.
    #[cfg(test)]
    pub(crate) fn fail_writes(&mut self, event: &str, table: &str, condition: &str) {
        self.add_write_fault(event, table, condition, "ABORT");
    }

    /// [`Self::fail_writes`], with a failure that also ends the open
    /// transaction, as SQLite does for a full drive.
    #[cfg(test)]
    pub(crate) fn fail_writes_and_end_the_transaction(
        &mut self,
        event: &str,
        table: &str,
        condition: &str,
    ) {
        self.add_write_fault(event, table, condition, "ROLLBACK");
    }

    #[cfg(test)]
    fn add_write_fault(&mut self, event: &str, table: &str, condition: &str, raise: &str) {
        let name = format!(
            "test_fault_{}_{table}_{}",
            event.to_lowercase(),
            raise.to_lowercase()
        );
        self.connection
            .execute_batch(&format!(
                "CREATE TEMP TRIGGER {name} BEFORE {event} ON main.{table}
                 WHEN {condition}
                 BEGIN SELECT RAISE({raise}, 'a write that the test makes fail'); END;"
            ))
            .expect("a trigger that fails the write");
    }

    /// Counts the steps of the database engine from now on. A test that says how much a look
    /// reads takes this count and no time, because a busy machine changes every time.
    #[cfg(test)]
    pub(crate) fn count_the_steps(&mut self) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
        let steps = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&steps);
        let count = move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            false
        };
        (self.connection)
            .progress_handler(1, Some(count))
            .expect("count the steps");
        steps
    }

    #[cfg(test)]
    pub(crate) fn clear_write_faults(&mut self) {
        let names: Vec<String> = self
            .connection
            .prepare("SELECT name FROM temp.sqlite_master WHERE type = 'trigger' AND name LIKE 'test_fault_%'")
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()
            })
            .expect("the faults");
        for name in names {
            self.connection
                .execute_batch(&format!("DROP TRIGGER temp.{name}"))
                .expect("drop a fault");
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn schema_version(&self) -> Result<i64, StateDbError> {
        read_schema_version(&self.connection)?.ok_or(StateDbError::MissingSchemaVersion)
    }

    /// The first `limit` queue rows (pending and leased) in lease order,
    /// so the diagnostics surface shows the queue the way the executor
    /// will drain it.
    pub fn list_queue_intents(
        &self,
        limit: usize,
    ) -> Result<Vec<DurableIntentRecord>, StateDbError> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT {INTENT_COLUMNS}
             FROM queue_intents
             ORDER BY priority_rank ASC, available_at_ms ASC, id ASC
             LIMIT ?"
        ))?;
        let rows = statement.query_map(
            params![i64::try_from(limit).unwrap_or(i64::MAX)],
            intent_from_row,
        )?;
        let mut records = Vec::new();
        for row in rows {
            records.push(raw_intent_to_record(row?)?);
        }
        Ok(records)
    }

    /// Intents waiting to be worked (pending or leased).
    pub fn queue_depth(&self) -> Result<usize, StateDbError> {
        count_intents(&self.connection, None)
    }

    pub fn pending_depth(&self) -> Result<usize, StateDbError> {
        count_intents(&self.connection, Some(STATE_PENDING))
    }

    pub fn leased_depth(&self) -> Result<usize, StateDbError> {
        count_intents(&self.connection, Some(STATE_LEASED))
    }

    /// The paths whose work waits in the queue for `reason`.
    pub fn queued_paths_that_wait_for(&self, reason: &str) -> Result<Vec<PathBuf>, StateDbError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text FROM queue_intents WHERE state = ? AND last_error = ?",
        )?;
        let rows = statement.query_map(
            params![STATE_PENDING, sanitize_persisted_error(reason)],
            |row| row.get::<_, String>(0),
        )?;
        rows.map(|row| Ok(path_from_text(row?))).collect()
    }

    /// Paths of the queued intents (pending or leased) of `kind`.
    pub fn queued_paths_of_kind(
        &self,
        kind: PendingIntentKind,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        let mut statement = self.connection.prepare_cached(
            // The newest rows: the create half of a rename is queued
            // within moments of the deletion that asks.
            "SELECT path_text FROM queue_intents WHERE kind = ? AND state IN (?, ?)
             ORDER BY id DESC LIMIT 256",
        )?;
        let rows = statement.query_map(
            params![intent_kind_label(kind), STATE_PENDING, STATE_LEASED],
            |row| row.get::<_, String>(0),
        )?;
        let mut paths = Vec::new();
        for row in rows {
            paths.push(path_from_text(row?));
        }
        Ok(paths)
    }

    /// Whether the deletion of `path` is in the queue: the user removed
    /// it here, and the cloud does not know it yet.
    pub fn deletion_is_queued(&self, path: &Path) -> Result<bool, StateDbError> {
        Ok(self
            .connection
            .prepare_cached(
                "SELECT 1 FROM queue_intents
                 WHERE path_text = ?1 AND kind = ?2 AND state IN (?3, ?4) LIMIT 1",
            )?
            .exists(params![
                path_to_text(path)?,
                intent_kind_label(PendingIntentKind::Delete),
                STATE_PENDING,
                STATE_LEASED
            ])?)
    }

    /// When the deletion of `path` that waits in the queue was queued, and the
    /// one that is in work. The next deletion joins the first and not the
    /// second.
    pub fn deletion_queued_at(
        &self,
        path: &Path,
    ) -> Result<(Option<SystemTime>, Option<SystemTime>), StateDbError> {
        let path = path_to_text(path)?;
        let queued_at = |state: &str| {
            self.connection
                .prepare_cached(
                    "SELECT enqueued_at_ms FROM queue_intents
                     WHERE path_text = ?1 AND kind = ?2 AND state = ?3 LIMIT 1",
                )?
                .query_row(
                    params![path, intent_kind_label(PendingIntentKind::Delete), state],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .map(millis_to_system_time)
                .transpose()
        };
        Ok((queued_at(STATE_PENDING)?, queued_at(STATE_LEASED)?))
    }

    /// The paths of the newest queued deletions that have no sync
    /// index row of their own: the deletions of folders, newest first.
    /// At most `QUEUED_DELETIONS_READ` deletions are read, and at most
    /// `QUEUED_FOLDER_DELETIONS_KEPT` folders kept. With none queued
    /// nothing is read: a partial index holds them.
    pub fn queued_folder_deletions(&self) -> Result<Vec<PathBuf>, StateDbError> {
        let mut statement = self
            .connection
            .prepare_cached(QUEUED_FOLDER_DELETIONS_QUERY)?;
        read_folder_deletions(&mut statement)
    }

    /// Kinds of the queued intents (pending or leased) at exactly
    /// `path`. The move detector reads it: a path with a restore
    /// queued is being put back, not renamed away.
    pub fn queued_kinds_at(&self, path: &Path) -> Result<Vec<PendingIntentKind>, StateDbError> {
        let mut statement = self
            .connection
            .prepare("SELECT kind FROM queue_intents WHERE path_text = ? AND state IN (?, ?)")?;
        let rows = statement.query_map(
            params![path_to_text(path)?, STATE_PENDING, STATE_LEASED],
            |row| row.get::<_, String>(0),
        )?;
        let mut kinds = Vec::new();
        for row in rows {
            kinds.push(intent_kind_from_label(&row?)?);
        }
        Ok(kinds)
    }

    /// Whether the queue holds work, waiting or under way, about a file with
    /// the name `copy` of a conflict copy, in any spelling that a volume can
    /// take for it. Its rows have a partial index, and the device and the time
    /// in the name leave few of them.
    pub(crate) fn has_work_at_a_copy_name(&self, copy: &Path) -> Result<bool, StateDbError> {
        let path_text = path_to_text(copy)?;
        let marker = constants::conflict::COPY_MARKER;
        let Some((_, after_the_marker)) = path_text.rsplit_once(marker) else {
            return Ok(false);
        };
        let of_the_same_moment = after_the_marker.split('.').next().unwrap_or_default();
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text FROM queue_intents
             WHERE path_text LIKE '%~conflict-%' AND instr(path_text, ?1) > 0",
        )?;
        let queued = statement
            .query_map(params![format!("{marker}{of_the_same_moment}")], |row| {
                row.get::<_, String>(0)
            })?;
        let key = crate::name_collision::widest_fold(&path_text);
        for queued in queued {
            if crate::name_collision::widest_fold(&queued?) == key {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the queue holds work, waiting or under way, for a name next to `path` that
    /// some volume takes for the one of `path`. A folder with very much work says yes.
    pub(crate) fn has_work_at_a_spelling_of(&self, path: &Path) -> Result<bool, StateDbError> {
        const MOST: usize = 1_000;
        let Some(folder) = path.parent() else {
            return Ok(false);
        };
        let (lower, upper) = rows_under_bounds(folder)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text FROM queue_intents
             WHERE path_text >= ?1 AND path_text < ?2 LIMIT ?3",
        )?;
        let queued = statement.query_map(params![lower, upper, MOST as i64], |row| {
            row.get::<_, String>(0)
        })?;
        let key = crate::name_collision::widest_fold(&path_to_text(path)?);
        let mut read = 0;
        for queued in queued {
            read += 1;
            if crate::name_collision::widest_fold(&queued?) == key {
                return Ok(true);
            }
        }
        Ok(read == MOST)
    }

    /// The paths of the questions that wait for their answer. `None` while one is
    /// about the whole profile.
    pub(crate) fn paths_asked_about(
        &self,
    ) -> Result<Option<std::collections::HashSet<PathBuf>>, StateDbError> {
        self.connection
            .prepare_cached(
                "SELECT CASE scope WHEN 'profile' THEN NULL ELSE path_text END
                 FROM pending_decisions WHERE applied_at_ms IS NULL",
            )?
            .query_map([], |row| {
                Ok(row.get::<_, Option<String>>(0)?.map(path_from_text))
            })?
            .collect::<Result<_, _>>()
            .map_err(StateDbError::from)
    }

    /// Whether nothing in the database but its row, and the questions
    /// ([`Self::paths_asked_about`]), tells of the file of `row`, in the folder
    /// `root`. Work that waits or runs there does, and so does work that removes
    /// or moves a folder above it, a failure, and an upload whose outcome nobody
    /// recorded. A row that a rule or a disk hid, or that is of another entry than
    /// the one there, is no evidence. While the cloud is owed a move in a folder
    /// above, a plan of the file is what finds that the folder left there.
    pub(crate) fn only_its_row_is_known(
        &self,
        row: &SyncIndexEntry,
        root: &Path,
    ) -> Result<bool, StateDbError> {
        let path = &row.path;
        let mut work = self.connection.prepare_cached(
            "SELECT 1 FROM queue_intents
             WHERE path_text = ?1 AND (?2 OR kind IN (?3, ?4, ?5))",
        )?;
        let removes_or_moves = [
            PendingIntentKind::Delete,
            PendingIntentKind::ApplyRemoteDelete,
            PendingIntentKind::Rename,
        ];
        let [delete, removal, rename] = removes_or_moves.map(intent_kind_label);
        for at in path.ancestors().take_while(|at| at.starts_with(root)) {
            let text = path_to_text(at)?;
            if work.exists(params![text, at == path, delete, removal, rename])? {
                return Ok(false);
            }
        }
        let has_a_move_next_to_it = (self.name_carries()?.iter())
            .flat_map(|carry| [&carry.new, &carry.rows_at])
            .any(|moved| (moved.parent()).is_some_and(|folder| path.starts_with(folder)));
        let failed = (self.connection)
            .prepare_cached("SELECT 1 FROM failed_intents WHERE path_text = ?1")?
            .exists(params![path_to_text(path)?])?;
        let is_out = |record: UploadRecord| record.recorded_at >= row.updated_at;
        Ok(!failed
            && !has_a_move_next_to_it
            && !self.upload_record(path)?.is_some_and(is_out)
            && !self.sync_index_was_hidden(path)?
            && !self.is_displaced(path)?
            && self.row_behind_a_cloud_removal(path)?.is_some())
    }

    /// Number of queued intents (pending or leased) whose path lies
    /// strictly under `directory`, excluding `except_id`. A directory
    /// delete uses it to tell "children still being worked on" from
    /// "children kept on purpose".
    pub fn intents_under(&self, directory: &Path, except_id: i64) -> Result<usize, StateDbError> {
        let mut prefix = path_to_text(directory)?;
        if !prefix.ends_with(std::path::MAIN_SEPARATOR) {
            prefix.push(std::path::MAIN_SEPARATOR);
        }
        // LIKE would treat `_` and `%` in the prefix as wildcards; a
        // range comparison on the text column is exact.
        let upper = after_every_path_under(&prefix);
        let count = self.connection.query_row(
            "SELECT COUNT(*) FROM queue_intents
             WHERE path_text > ? AND path_text < ? AND id != ?",
            params![prefix, upper, except_id],
            |row| row.get::<_, i64>(0),
        )?;
        Ok(count as usize)
    }

    /// The first intent of `kind` in the git repository of `git_folder` whose path
    /// comes after `after` (the folder itself is before all of them), waiting or in work,
    /// and queued in the time `queued`. Of two rows with one path the one that waits comes
    /// first. The removal of a folder that waits for files in it is none: their rows count. The
    /// caller names the path after which the next one is looked for, so it can pass a
    /// folder of thousands of rows in one step.
    pub(crate) fn next_in_a_repository(
        &self,
        git_folder: &Path,
        after: &Path,
        kind: PendingIntentKind,
        queued: &std::ops::RangeInclusive<SystemTime>,
    ) -> Result<Option<IntentInARepository>, StateDbError> {
        let (lower, upper) = rows_under_bounds(git_folder)?;
        let found = self
            .connection
            .prepare_cached(
                "SELECT id, path_text, state = ?6, attempt_count, last_error, available_at_ms
                 FROM queue_intents INDEXED BY idx_queue_intents_repository
                 WHERE path_text LIKE '%.git%' AND kind = ?1
                   AND path_text > ?2 AND path_text < ?3 AND path_text >= ?7
                   AND enqueued_at_ms BETWEEN ?4 AND ?5 AND last_error IS NOT ?8
                 ORDER BY path_text, state DESC LIMIT 1",
            )?
            .query_row(
                params![
                    intent_kind_label(kind),
                    path_to_text(after)?,
                    upper,
                    system_time_to_millis(*queued.start())?,
                    system_time_to_millis(*queued.end())?,
                    STATE_PENDING,
                    lower,
                    constants::engine::FOLDER_DELETE_WAIT_REASON,
                ],
                |row| {
                    let attempts: u32 = row.get(3)?;
                    let found = IntentInARepository {
                        id: row.get(0)?,
                        path: PathBuf::from(row.get::<_, String>(1)?),
                        is_pending: row.get(2)?,
                        is_blocked: attempts >= constants::state::BLOCKED_AFTER_ATTEMPTS,
                        waits_for: row.get(4)?,
                        available_at: SystemTime::UNIX_EPOCH,
                    };
                    Ok((found, row.get(5)?))
                },
            )
            .optional()?;
        found
            .map(|(found, available_at)| {
                Ok(IntentInARepository {
                    available_at: millis_to_system_time(available_at)?,
                    ..found
                })
            })
            .transpose()
    }

    /// Makes the waiting intents `ids` due at `at`, with `reason` as what they wait for.
    pub(crate) fn make_due_at(
        &mut self,
        ids: &[i64],
        at: SystemTime,
        reason: Option<&str>,
    ) -> Result<(), StateDbError> {
        let at = system_time_to_millis(at)?;
        let reason = reason.map(sanitize_persisted_error);
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        {
            let mut make_due = transaction.prepare_cached(
                "UPDATE queue_intents SET available_at_ms = ?1, last_error = ?2
                 WHERE id = ?3 AND state = ?4",
            )?;
            for id in ids {
                make_due.execute(params![at, reason, id, STATE_PENDING])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Shows `see` each intent under `folder` that failed for good.
    pub(crate) fn each_failure_under(
        &self,
        folder: &Path,
        see: &mut dyn FnMut(&Path, PendingIntentKind),
    ) -> Result<(), StateDbError> {
        let (lower, upper) = rows_under_bounds(folder)?;
        let mut rows = self.connection.prepare_cached(
            "SELECT path_text, kind FROM failed_intents WHERE path_text >= ?1 AND path_text < ?2",
        )?;
        let mut rows = rows.query(params![lower, upper])?;
        while let Some(row) = rows.next()? {
            let kind = intent_kind_from_label(row.get_ref(1)?.as_str().unwrap_or_default())?;
            see(
                Path::new(row.get_ref(0)?.as_str().unwrap_or_default()),
                kind,
            );
        }
        Ok(())
    }

    /// Whether a scan of `folder` waits in the queue.
    pub(crate) fn a_scan_waits_at(&self, folder: &Path) -> Result<bool, StateDbError> {
        let scan = intent_kind_label(PendingIntentKind::ReconcileSubtree);
        let mut at = self.connection.prepare_cached(
            "SELECT 1 FROM queue_intents WHERE path_text = ?1 AND kind = ?2 AND state = ?3",
        )?;
        Ok(at.exists(params![path_to_text(folder)?, scan, STATE_PENDING])?)
    }

    /// Whether a removal by the word of the cloud is queued or in work under `directory`, other
    /// than the intent `except_id`.
    pub(crate) fn a_removal_is_queued_under(
        &self,
        directory: &Path,
        except_id: i64,
    ) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        let queued = "SELECT 1 FROM queue_intents
             WHERE kind = ?1 AND path_text >= ?2 AND path_text < ?3 AND id <> ?4 LIMIT 1";
        let kind = intent_kind_label(PendingIntentKind::ApplyRemoteDelete);
        let found = params![kind, lower, upper, except_id];
        Ok((self.connection.prepare_cached(queued)?).exists(found)?)
    }

    /// Whether the deletion of `path`, or of something under it, failed for
    /// good since `since`.
    pub fn a_deletion_failed_at_or_under(
        &self,
        path: &Path,
        since: SystemTime,
    ) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        Ok(self
            .connection
            .prepare_cached(
                "SELECT 1 FROM failed_intents
                 WHERE kind = ?1 AND failed_at_ms >= ?5
                   AND (path_text = ?2 OR (path_text >= ?3 AND path_text < ?4))
                 LIMIT 1",
            )?
            .exists(params![
                intent_kind_label(PendingIntentKind::Delete),
                path_to_text(path)?,
                lower,
                upper,
                system_time_to_millis(since)?
            ])?)
    }

    /// Whether a download of a file under `folder` is in work. One that waits is not.
    pub(crate) fn a_download_runs_under(&self, folder: &Path) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(folder)?;
        let download = intent_kind_label(PendingIntentKind::Download);
        let in_work = "SELECT 1 FROM queue_intents
             WHERE state = ?1 AND kind = ?2 AND path_text >= ?3 AND path_text < ?4 LIMIT 1";
        let found = params![STATE_LEASED, download, lower, upper];
        Ok((self.connection.prepare_cached(in_work)?).exists(found)?)
    }

    /// Whether work at `path`, or at something under it, failed for good.
    pub fn a_failure_is_at_or_under(&self, path: &Path) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        let found = params![path_to_text(path)?, lower, upper];
        Ok(self
            .connection
            .prepare_cached(
                "SELECT 1 FROM failed_intents
                 WHERE path_text = ?1 OR (path_text >= ?2 AND path_text < ?3) LIMIT 1",
            )?
            .exists(found)?)
    }

    /// Whether the deletion of `path` failed for good since `since`: no try of
    /// its own comes after that.
    pub fn deletion_failed_since(
        &self,
        path: &Path,
        since: SystemTime,
    ) -> Result<bool, StateDbError> {
        Ok(self
            .connection
            .prepare_cached(
                "SELECT 1 FROM failed_intents
                 WHERE path_text = ?1 AND kind = ?2 AND failed_at_ms >= ?3 LIMIT 1",
            )?
            .exists(params![
                path_to_text(path)?,
                intent_kind_label(PendingIntentKind::Delete),
                system_time_to_millis(since)?
            ])?)
    }

    /// The downloads in the queue whose path lies strictly under
    /// `directory`, those in work included.
    pub fn queued_downloads_under(
        &self,
        directory: &Path,
    ) -> Result<Vec<DurableIntentRecord>, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {INTENT_COLUMNS} FROM queue_intents
             WHERE path_text >= ?1 AND path_text < ?2 AND kind = ?3
             ORDER BY id"
        ))?;
        let rows = statement.query_map(
            params![lower, upper, intent_kind_label(PendingIntentKind::Download)],
            intent_from_row,
        )?;
        rows.map(|row| raw_intent_to_record(row?)).collect()
    }

    /// The kinds of the intents strictly under `directory`, each one time.
    pub(crate) fn queued_kinds_under(
        &self,
        directory: &Path,
    ) -> Result<Vec<PendingIntentKind>, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT DISTINCT kind FROM queue_intents WHERE path_text >= ?1 AND path_text < ?2",
        )?;
        let mut kinds = Vec::new();
        let mut rows = statement.query(params![lower, upper])?;
        while let Some(row) = rows.next()? {
            kinds.push(intent_kind_from_label(
                row.get_ref(0)?.as_str().unwrap_or_default(),
            )?);
        }
        Ok(kinds)
    }

    /// The paths of the downloads strictly under `directory` that wait
    /// because their folder is not on this device, or for another file of
    /// their git repository, which can wait for the folder or fail for good:
    /// one for each row, so
    /// a path with two rows is here two times. One in work has ended
    /// its wait.
    pub fn downloads_waiting_for_their_folder_under(
        &self,
        directory: &Path,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT path_text FROM queue_intents
             WHERE path_text >= ?1 AND path_text < ?2 AND kind = ?3 AND state = ?4
               AND (last_error IN (?5, ?6) OR {})",
            is_blocked_by_its_reason()
        ))?;
        let rows = statement.query_map(
            params![
                lower,
                upper,
                intent_kind_label(PendingIntentKind::Download),
                STATE_PENDING,
                sanitize_persisted_error(constants::engine::DOWNLOAD_FOLDER_WAIT_REASON),
                sanitize_persisted_error(constants::engine::REPOSITORY_ORDER_WAIT_REASON),
            ],
            |row| row.get(0).map(path_from_text),
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn failed_depth(&self) -> Result<usize, StateDbError> {
        let count =
            self.connection
                .query_row("SELECT COUNT(*) FROM failed_intents", [], |row| {
                    row.get::<_, i64>(0)
                })?;
        Ok(count as usize)
    }

    pub fn enqueue_intent(
        &mut self,
        path: &Path,
        kind: PendingIntentKind,
        now: SystemTime,
    ) -> Result<DurableIntentRecord, StateDbError> {
        self.enqueue_intent_with_available_at(path, kind, now, now)
    }

    pub fn enqueue_startup_reconcile_intent(
        &mut self,
        path: &Path,
        now: SystemTime,
    ) -> Result<DurableIntentRecord, StateDbError> {
        self.scans_asked_for.insert(path.to_path_buf());
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let path_text = path_to_text(path)?;
        let existing = transaction
            .query_row(
                "SELECT id, state
                 FROM queue_intents
                 WHERE path_text = ? AND kind = ? AND state IN (?, ?)
                 ORDER BY available_at_ms ASC, id ASC
                 LIMIT 1",
                params![
                    path_text,
                    intent_kind_label(PendingIntentKind::ReconcileSubtree),
                    STATE_PENDING,
                    STATE_LEASED
                ],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;

        let intent = if let Some((existing_id, state)) = existing {
            if state == STATE_PENDING {
                transaction.execute(
                    "UPDATE queue_intents
                     SET available_at_ms = ?, last_error = NULL
                     WHERE id = ? AND state = ?",
                    params![0_i64, existing_id, STATE_PENDING],
                )?;
            }
            fetch_intent(&transaction, existing_id)?
                .ok_or(StateDbError::MissingIntentRecord(existing_id))?
        } else {
            let id = insert_intent(
                &transaction,
                path,
                PendingIntentKind::ReconcileSubtree,
                now,
                UNIX_EPOCH,
                crate::safeguards::IntentSource::Fresh,
            )?;
            fetch_intent(&transaction, id)?.ok_or(StateDbError::MissingIntentRecord(id))?
        };

        transaction.commit()?;
        Ok(intent)
    }

    pub fn intent_record(&self, id: i64) -> Result<Option<DurableIntentRecord>, StateDbError> {
        fetch_intent(&self.connection, id)
    }

    pub fn failed_record(
        &self,
        id: i64,
    ) -> Result<Option<DurableFailedIntentRecord>, StateDbError> {
        fetch_failed_intent(&self.connection, id)
    }

    /// One line for each failed intent (kind, path, error), for the
    /// message of a test that expects none.
    #[cfg(test)]
    pub fn failed_summaries(&self) -> Vec<String> {
        let Ok(mut statement) = self
            .connection
            .prepare("SELECT id FROM failed_intents ORDER BY id")
        else {
            return Vec::new();
        };
        let ids: Vec<i64> = statement
            .query_map([], |row| row.get(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default();
        ids.into_iter()
            .filter_map(|id| self.failed_record(id).ok().flatten())
            .map(|record| format!("{record:?}"))
            .collect()
    }

    /// One line for each queued intent (kind, path, attempts, last
    /// error), for the message of a test that expects an empty queue.
    #[cfg(test)]
    pub fn queued_summaries(&self) -> Vec<String> {
        let Ok(mut statement) = self
            .connection
            .prepare("SELECT id FROM queue_intents ORDER BY id")
        else {
            return Vec::new();
        };
        let ids: Vec<i64> = statement
            .query_map([], |row| row.get(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default();
        ids.into_iter()
            .filter_map(|id| self.intent_record(id).ok().flatten())
            .map(|record| {
                format!(
                    "{:?} {} attempts={} last_error={:?}",
                    record.kind,
                    record.path.display(),
                    record.attempt_count,
                    record.last_error
                )
            })
            .collect()
    }

    /// Leases the next due intent. The wait of a deletion for a transfer
    /// of its size counts from its queue time.
    pub fn lease_next_ready(
        &mut self,
        now: SystemTime,
    ) -> Result<Option<DurableIntentRecord>, StateDbError> {
        Ok(self
            .lease_due(now, 1, SystemTime::UNIX_EPOCH, true)?
            .into_iter()
            .next())
    }

    pub fn peek_next_ready_kind(
        &self,
        now: SystemTime,
    ) -> Result<Option<PendingIntentKind>, StateDbError> {
        let now_ms = system_time_to_millis(now)?;
        let raw_kind = self
            .connection
            .prepare_cached(
                "SELECT kind
             FROM queue_intents
             WHERE state = ? AND available_at_ms <= ?
             ORDER BY priority_rank ASC, available_at_ms ASC, id ASC
             LIMIT 1",
            )?
            .query_row(params![STATE_PENDING, now_ms], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;

        raw_kind
            .map(|kind| intent_kind_from_label(&kind))
            .transpose()
    }

    /// Leases the scan that is due first. With `of_the_walk`, only that
    /// row: a walk is in memory, and every other scan waits for its end.
    pub fn lease_scan(
        &mut self,
        now: SystemTime,
        of_the_walk: Option<i64>,
    ) -> Result<Option<DurableIntentRecord>, StateDbError> {
        // The rank is that of every scan. With it, the index finds the
        // scans among the many rows that can be due.
        let row = self
            .connection
            .prepare_cached(&format!(
                "UPDATE queue_intents SET state = ?1, leased_at_ms = ?2
                 WHERE id = (SELECT id FROM queue_intents
                             WHERE state = ?3 AND priority_rank = ?4 AND kind = ?5
                               AND available_at_ms <= ?2 AND (?6 IS NULL OR id = ?6)
                             ORDER BY available_at_ms ASC, id ASC
                             LIMIT 1)
                 RETURNING {INTENT_COLUMNS}"
            ))?
            .query_row(
                params![
                    STATE_LEASED,
                    system_time_to_millis(now)?,
                    STATE_PENDING,
                    i64::from(crate::safeguards::RECONCILE_INTENT_PRIORITY_RANK),
                    intent_kind_label(PendingIntentKind::ReconcileSubtree),
                    of_the_walk,
                ],
                intent_from_row,
            )
            .optional()?;
        row.map(raw_intent_to_record).transpose()
    }

    /// Ends the scans that wait in the queue and that `goes` names.
    /// Returns how many.
    pub fn end_waiting_scans(
        &mut self,
        goes: impl Fn(&Path) -> bool,
    ) -> Result<usize, StateDbError> {
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let waiting: Vec<(i64, String)> = transaction
            .prepare_cached(
                "SELECT id, path_text FROM queue_intents
                 WHERE state = ?1 AND priority_rank = ?2 AND kind = ?3",
            )?
            .query_map(
                params![
                    STATE_PENDING,
                    i64::from(crate::safeguards::RECONCILE_INTENT_PRIORITY_RANK),
                    intent_kind_label(PendingIntentKind::ReconcileSubtree),
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?
            .collect::<Result<_, _>>()?;
        let mut ended = 0;
        for (id, path_text) in waiting {
            if goes(&path_from_text(path_text)) {
                ended += transaction
                    .prepare_cached("DELETE FROM queue_intents WHERE id = ?1")?
                    .execute(params![id])?;
            }
        }
        transaction.commit()?;
        Ok(ended)
    }

    /// Leases up to `limit` due intents that are no scan
    /// ([`Self::lease_scan`]) in lease order: rank, then
    /// readiness, then id. A deletion that waits for a transfer of its
    /// size, or for a walk that runs, takes only the places that the
    /// other due intents leave, until its wait ends. Each planning of it holds it again, and with
    /// one planner place a few hundred of them would keep the transfers
    /// that they wait for from their planning. The wait counts from the
    /// later of the queue time and `syncing_since`, when this run
    /// started to sync, as its planning counts it.
    ///
    /// A download that waits for its folder takes such a place too: the
    /// deletion and the uploads that pair the rename of that folder end
    /// its wait, and they go first. So does work that waits for a folder
    /// that the cloud has under another name: the queue can hold a save
    /// of every file in it. One that is due for as long as its longest
    /// wait takes a normal place, so other work does not keep it back
    /// without end.
    pub fn lease_ready_batch(
        &mut self,
        now: SystemTime,
        limit: usize,
        syncing_since: SystemTime,
    ) -> Result<Vec<DurableIntentRecord>, StateDbError> {
        self.lease_due(now, limit, syncing_since, false)
    }

    fn lease_due(
        &mut self,
        now: SystemTime,
        limit: usize,
        syncing_since: SystemTime,
        scans_too: bool,
    ) -> Result<Vec<DurableIntentRecord>, StateDbError> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        let now_ms = system_time_to_millis(now)?;
        let wait_ms =
            i64::try_from(constants::engine::RENAME_HALF_WAIT_MAX_SECONDS.saturating_mul(1_000))
                .unwrap_or(i64::MAX);
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        // One walk of the due rows in lease order. It ends when the rows
        // that do not wait fill the batch; a waiting row that it passes
        // is kept for a place that they leave.
        let mut ids = Vec::with_capacity(limit);
        let mut waiting = Vec::new();
        {
            let mut statement = transaction.prepare_cached(
                "SELECT id,
                        (kind IN (?3, ?4) AND (last_error IS ?5 OR last_error IS ?8)
                         AND MAX(enqueued_at_ms, ?6) > ?7)
                        OR (COALESCE(last_error, '') IN (?9, ?10, ?11) AND available_at_ms > ?7)
                 FROM queue_intents
                 WHERE state = ?1 AND available_at_ms <= ?2 AND (?12 OR kind <> ?13)
                 ORDER BY priority_rank ASC, available_at_ms ASC, id ASC",
            )?;
            let mut rows = statement.query(params![
                STATE_PENDING,
                now_ms,
                intent_kind_label(PendingIntentKind::Delete),
                intent_kind_label(PendingIntentKind::ApplyRemoteDelete),
                sanitize_persisted_error(constants::engine::RENAME_HALF_WAIT_REASON),
                system_time_to_millis(syncing_since)?,
                now_ms.saturating_sub(wait_ms),
                sanitize_persisted_error(constants::engine::RENAME_HALF_SCAN_WAIT_REASON),
                sanitize_persisted_error(constants::engine::DOWNLOAD_FOLDER_WAIT_REASON),
                sanitize_persisted_error(constants::engine::FOLDER_NEWS_WAIT_REASON),
                sanitize_persisted_error(constants::engine::FOLDER_RENAME_WAIT_REASON),
                scans_too,
                intent_kind_label(PendingIntentKind::ReconcileSubtree),
            ])?;
            while ids.len() < limit
                && let Some(row) = rows.next()?
            {
                let id: i64 = row.get(0)?;
                if row.get::<_, bool>(1)? {
                    if waiting.len() < limit {
                        waiting.push(id);
                    }
                } else {
                    ids.push(id);
                }
            }
        }
        let left = limit - ids.len();
        ids.extend(waiting.into_iter().take(left));
        let mut leased_intents = Vec::with_capacity(ids.len());
        {
            let mut statement = transaction.prepare_cached(&format!(
                "UPDATE queue_intents SET state = ?1, leased_at_ms = ?2
                 WHERE id = ?3
                 RETURNING {INTENT_COLUMNS}"
            ))?;
            for id in ids {
                let row =
                    statement.query_row(params![STATE_LEASED, now_ms, id], intent_from_row)?;
                leased_intents.push(raw_intent_to_record(row)?);
            }
        }
        transaction.commit()?;
        for intent in &leased_intents {
            self.tally.runs(intent.id, intent.kind, &intent.path);
        }
        Ok(leased_intents)
    }

    pub fn complete_leased(&mut self, id: i64) -> Result<bool, StateDbError> {
        let changed = self
            .connection
            .prepare_cached("DELETE FROM queue_intents WHERE id = ? AND state = ?")?
            .execute(params![id, STATE_LEASED])?;
        if changed > 0 {
            self.tally.went(id);
        }
        Ok(changed > 0)
    }

    /// Offers the sizes of files that the caller queues next, and queues
    /// them in `queue`. A size that belongs to no new row counts nowhere.
    pub(crate) fn with_sizes<T>(
        &mut self,
        sizes: impl IntoIterator<Item = (PathBuf, u64)>,
        queue: impl FnOnce(&mut Self) -> Result<T, StateDbError>,
    ) -> Result<T, StateDbError> {
        self.tally.offer(sizes);
        let result = queue(self);
        self.tally.end_the_offer();
        result
    }

    /// What came into the queue since the open, and what waits there now.
    /// `depth` and `blocked` are those of all the rows, which the status has
    /// already ([`Self::queue_depth`], [`Self::blocked_depth`]). A scan that
    /// is due after `soon` finds no file now.
    pub fn queue_count(
        &mut self,
        depth: u64,
        blocked: u64,
        soon: SystemTime,
    ) -> Result<crate::queue_tally::QueueCount, StateDbError> {
        let scans = self.queued_scans(soon)?;
        let running = self.files_that_run()?;
        self.tally.only_these_run(&running.rows);
        if self.tally.misses_rows(depth) {
            let rows = self
                .connection
                .prepare_cached("SELECT id FROM queue_intents")?
                .query_map([], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            self.tally.keep_only(&rows);
        }
        Ok(crate::queue_tally::QueueCount {
            files: self.tally.files(),
            waiting: depth.saturating_sub(scans.all + running.more),
            blocked: blocked.saturating_sub(scans.blocked) + running.tried_again,
            scans: scans.go_on,
            bytes: self.tally.bytes(),
        })
    }

    /// The size that is known of a queued file, 0 when none is.
    pub fn queued_size(&self, id: i64) -> u64 {
        self.tally.size_of(id)
    }

    fn files_that_run(&self) -> Result<RunningFiles, StateDbError> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT id, path_text, {}, (SELECT COUNT(*) FROM queue_intents AS waits
                 WHERE waits.path_text = runs.path_text AND waits.state = ?1 AND waits.kind <> ?3)
             FROM queue_intents AS runs WHERE state = ?2 AND kind <> ?3",
            cannot_sync()
        ))?;
        let mut rows = statement.query(params![
            STATE_PENDING,
            STATE_LEASED,
            intent_kind_label(PendingIntentKind::ReconcileSubtree)
        ])?;
        let mut running = RunningFiles::default();
        let mut files = std::collections::HashSet::new();
        while let Some(row) = rows.next()? {
            running.rows.insert(row.get(0)?);
            if files.insert(row.get::<_, String>(1)?) {
                running.tried_again += u64::from(row.get::<_, Option<bool>>(2)? == Some(true));
                running.more += row.get::<_, i64>(3)?.unsigned_abs();
            } else {
                running.more += 1;
            }
        }
        Ok(running)
    }

    /// The scans of folders in the queue. They have a rank of their own.
    fn queued_scans(&self, soon: SystemTime) -> Result<QueuedScans, StateDbError> {
        self.connection
            .prepare_cached(&format!(
                "SELECT COUNT(*),
                     COUNT(CASE WHEN state = ?1 AND {0} THEN 1 END),
                     COUNT(CASE WHEN ({0}) IS NOT TRUE
                         AND (state = ?2 OR available_at_ms <= ?4) THEN 1 END)
                 FROM queue_intents WHERE state IN (?1, ?2) AND priority_rank = ?3",
                cannot_sync()
            ))?
            .query_row(
                params![
                    STATE_PENDING,
                    STATE_LEASED,
                    i64::from(crate::safeguards::RECONCILE_INTENT_PRIORITY_RANK),
                    system_time_to_millis(soon)?,
                ],
                |row| {
                    let count = |place| row.get::<_, i64>(place).map(i64::unsigned_abs);
                    Ok(QueuedScans {
                        all: count(0)?,
                        blocked: count(1)?,
                        go_on: count(2)?,
                    })
                },
            )
            .map_err(StateDbError::from)
    }

    /// How often the profile began anew with an empty index since the open.
    pub fn first_contacts(&self) -> u64 {
        self.first_contacts
    }

    /// The error that most of the files that wait have, of the first of them. How
    /// often the cloud refused one of them for a rate limit is left out.
    pub fn most_common_error(&self) -> Result<Option<String>, StateDbError> {
        Ok(self
            .connection
            .prepare_cached(&format!(
                "SELECT error FROM (
                     SELECT iif({}, last_error, '{}' || substr(last_error, instr(last_error, ': ')))
                         AS error
                     FROM queue_intents
                     WHERE state = ?1 AND kind <> ?2 AND ({}) IS NOT TRUE LIMIT 1000)
                 WHERE error IS NOT NULL
                 GROUP BY error ORDER BY COUNT(*) DESC, error LIMIT 1",
                without_prefix(constants::engine::RATE_LIMIT_WAIT_PREFIX),
                constants::engine::RATE_LIMIT_WAIT_PREFIX,
                cannot_sync()
            ))?
            .query_row(
                params![
                    STATE_PENDING,
                    intent_kind_label(PendingIntentKind::ReconcileSubtree)
                ],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// How far the first sync is. A look at each queued file, so the caller
    /// asks now and then, and not at each tick.
    pub fn first_sync_count(&self) -> Result<crate::queue_tally::FirstSyncCount, StateDbError> {
        let waiting: i64 = self
            .connection
            .prepare_cached(
                "SELECT COUNT(DISTINCT path_text) FROM queue_intents
                 WHERE kind <> ?1 AND NOT EXISTS (
                     SELECT 1 FROM sync_index WHERE sync_index.path_text = queue_intents.path_text)",
            )?
            .query_row(
                params![intent_kind_label(PendingIntentKind::ReconcileSubtree)],
                |row| row.get(0),
            )?;
        Ok(crate::queue_tally::FirstSyncCount {
            synced: self.sync_index_count()? as u64,
            waiting: waiting.unsigned_abs(),
        })
    }

    /// Whether work that came in by `came_in_by` runs, or is due at `now` and
    /// waits for nothing else: for room, for other work, or for the rules of
    /// its folder. A file that a program changed during its last try is no
    /// such work, also while it runs. The program can write for days, and
    /// each try sends the same bytes again.
    pub fn has_old_work(
        &self,
        came_in_by: SystemTime,
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        self.has_work_with_fewer_tries(u32::MAX, came_in_by, now)
    }

    /// The same without the files that cannot sync: each is tried again for
    /// days.
    pub fn has_old_work_that_can_sync(
        &self,
        came_in_by: SystemTime,
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        self.has_work_with_fewer_tries(constants::state::BLOCKED_AFTER_ATTEMPTS, came_in_by, now)
    }

    fn has_work_with_fewer_tries(
        &self,
        tries: u32,
        came_in_by: SystemTime,
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        self.connection
            .prepare_cached(&old_work_query())?
            .query_row(
                params![
                    intent_kind_label(PendingIntentKind::ReconcileSubtree),
                    system_time_to_millis(came_in_by)?,
                    system_time_to_millis(now)?,
                    tries,
                ],
                |row| row.get(0),
            )
            .map_err(StateDbError::from)
    }

    /// Whether the first sync of the profile goes on: from its first contact
    /// until it came to rest one time. A database of a version that did not
    /// store it cannot say whether its first scan ended. With rows of synced
    /// files that is not known, and [`Self::look_at_an_older_first_sync`] says
    /// it. After an answer about a root, which leaves a mark until its scan
    /// ends, it goes on.
    pub fn first_sync_goes_on(&mut self, now: SystemTime) -> Result<bool, StateDbError> {
        let key = constants::state::FIRST_SYNC_KEY;
        if let Some(entry) = self.state(key)? {
            return Ok(entry.value == constants::state::FIRST_SYNC_OPEN
                || entry.value == constants::state::FIRST_SYNC_SCANNED);
        }
        let is_not_known = self.sync_index_count()? > 0
            && self
                .state(constants::state::MERGE_WITHOUT_DELETIONS_KEY)?
                .is_none();
        let value = if is_not_known {
            constants::state::FIRST_SYNC_NOT_KNOWN
        } else {
            constants::state::FIRST_SYNC_OPEN
        };
        self.set_state(key, value, now)?;
        Ok(!is_not_known)
    }

    /// A version before stored nothing about the first sync: it goes on when a
    /// good part of all files never synced. A profile that was in sync has only
    /// the few that came since. Says whether it goes on.
    pub fn look_at_an_older_first_sync(&mut self, now: SystemTime) -> Result<bool, StateDbError> {
        let key = constants::state::FIRST_SYNC_KEY;
        let entry = self.state(key)?;
        if !entry.is_some_and(|entry| entry.value == constants::state::FIRST_SYNC_NOT_KNOWN) {
            return Ok(false);
        }
        let count = self.first_sync_count()?;
        let goes_on = count.waiting >= constants::state::FIRST_SYNC_LEFT_MIN_FILES
            && count.waiting * 100
                >= (count.synced + count.waiting) * constants::state::FIRST_SYNC_LEFT_MIN_PERCENT;
        if goes_on {
            self.set_state(key, constants::state::FIRST_SYNC_OPEN, now)?;
        }
        Ok(goes_on)
    }

    /// A whole scan ended. The first sync has only the files left that wait.
    pub fn a_whole_scan_ended(&mut self, now: SystemTime) -> Result<(), StateDbError> {
        if !self.first_sync_goes_on(now)? && !self.look_at_an_older_first_sync(now)? {
            return self.the_first_sync_ended();
        }
        self.first_scan_ends_at(now, constants::state::FIRST_SYNC_OPEN)
    }

    /// Its pace was asked for this one first sync, and goes with it.
    fn the_first_sync_ended(&mut self) -> Result<(), StateDbError> {
        self.connection.execute(
            "UPDATE state_entries SET value = ?1 WHERE key = ?2 AND value <> ?1",
            params![
                constants::state::FIRST_SYNC_ENDED,
                constants::state::FIRST_SYNC_KEY
            ],
        )?;
        self.delete_state(constants::state::FIRST_SYNC_AT_THE_USUAL_PACE_KEY)?;
        Ok(())
    }

    /// The answer of the user for the first sync that goes on, or that comes:
    /// at full speed, or at the pace of every other sync.
    pub fn run_the_first_sync(
        &mut self,
        at_full_speed: bool,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let key = constants::state::FIRST_SYNC_AT_THE_USUAL_PACE_KEY;
        if at_full_speed {
            self.delete_state(key)?;
        } else {
            let whose = if self.sync_index_count()? > 0 {
                constants::state::USUAL_PACE_OF_THE_NEXT_FIRST_SYNC
            } else {
                constants::state::USUAL_PACE_OF_THIS_FIRST_SYNC
            };
            self.set_state(key, whose, now)?;
        }
        Ok(())
    }

    pub fn first_sync_takes_full_speed(&self) -> Result<bool, StateDbError> {
        let key = constants::state::FIRST_SYNC_AT_THE_USUAL_PACE_KEY;
        Ok(self.state(key)?.is_none())
    }

    /// A folder that the first scan could not list was compared now: what it
    /// found belongs to the first sync too.
    pub fn first_scan_got_further(&mut self, now: SystemTime) -> Result<(), StateDbError> {
        self.first_scan_ends_at(now, constants::state::FIRST_SYNC_SCANNED)
    }

    fn first_scan_ends_at(&mut self, now: SystemTime, before: &str) -> Result<(), StateDbError> {
        self.connection.execute(
            "UPDATE state_entries SET value = ?1, updated_at_ms = ?2
             WHERE key = ?3 AND value = ?4",
            params![
                constants::state::FIRST_SYNC_SCANNED,
                system_time_to_millis(now)?,
                constants::state::FIRST_SYNC_KEY,
                before,
            ],
        )?;
        Ok(())
    }

    /// When the first scan of a first sync that goes on ended. The files that
    /// waited then are the ones that this sync still has to do. A later scan
    /// does not move it, and neither does a restart.
    pub fn first_scan_ended(&self) -> Result<Option<SystemTime>, StateDbError> {
        let entry = self.state(constants::state::FIRST_SYNC_KEY)?;
        let entry = entry.filter(|entry| entry.value == constants::state::FIRST_SYNC_SCANNED);
        Ok(entry.map(|entry| entry.updated_at))
    }

    /// Nothing waits that goes on by itself. That is the end of a first sync
    /// whose whole scan ended.
    pub fn nothing_goes_on(&mut self) -> Result<(), StateDbError> {
        if self.first_scan_ended()?.is_some() {
            self.the_first_sync_ended()?;
        }
        Ok(())
    }

    /// Puts the uploads of `path` that wait off until `until`.
    #[cfg(test)]
    pub(crate) fn put_off_uploads_of(&mut self, path: &Path, until: SystemTime) {
        self.connection
            .execute(
                "UPDATE queue_intents SET available_at_ms = MAX(available_at_ms, ?1)
                 WHERE path_text = ?2 AND kind IN (?3, ?4) AND state = ?5",
                params![
                    system_time_to_millis(until).expect("a time"),
                    path_to_text(path).expect("a path"),
                    intent_kind_label(PendingIntentKind::Upload),
                    intent_kind_label(PendingIntentKind::Rename),
                    STATE_PENDING,
                ],
            )
            .expect("put the uploads off");
    }

    /// Ends the leased intent `id` when the queue holds another intent
    /// of the same path and cloud path that does the same work: the one
    /// that an event queued while this one was in work, since a leased
    /// intent takes no event. An upload and a rename of a path are both
    /// an upload of the file at the path; a download matches a download
    /// only. That intent carries on with the higher approval and the
    /// higher priority of the two, and with the wait for room in the
    /// cloud of this one when it has no wait of its own: uploads wait
    /// until one of them lands. Returns whether `id` ended. One
    /// transaction, so the path is never left with neither intent.
    pub fn hand_over_leased_to_queued(&mut self, id: i64) -> Result<bool, StateDbError> {
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let twins: Option<(i64, Option<String>, Option<String>)> = transaction
            .prepare_cached(&format!(
                "SELECT queued.id, queued.last_error, leased.last_error
                 FROM queue_intents AS leased
                 JOIN queue_intents AS queued
                   ON queued.path_text = leased.path_text
                  AND {}
                  AND queued.remote_path_text IS leased.remote_path_text
                  AND queued.state = ?2
                 WHERE leased.id = ?1 AND leased.state = ?3
                 ORDER BY queued.id
                 LIMIT 1",
                same_kind_of_work("leased.kind", "queued.kind")
            ))?
            .query_row(params![id, STATE_PENDING, STATE_LEASED], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()?;
        let Some((queued, queued_error, leased_error)) = twins else {
            return Ok(false);
        };
        let carried_wait = leased_error
            .filter(|error| error.starts_with(constants::engine::CLOUD_FULL_WAIT_PREFIX))
            .filter(|_| !queued_error.as_deref().is_some_and(is_wait_mark));
        transaction.execute(
            "UPDATE queue_intents
             SET approved = MAX(approved, (SELECT approved FROM queue_intents WHERE id = ?2)),
                 priority_rank =
                     MIN(priority_rank, (SELECT priority_rank FROM queue_intents WHERE id = ?2)),
                 last_error = COALESCE(?3, last_error)
             WHERE id = ?1",
            params![queued, id, carried_wait],
        )?;
        transaction.execute(
            "DELETE FROM queue_intents WHERE id = ? AND state = ?",
            params![id, STATE_LEASED],
        )?;
        transaction.commit()?;
        self.tally.handed_over(id, queued);
        Ok(true)
    }

    /// The download of the older version of the file at `path` ended, so the upload that
    /// waits for it is due.
    pub(crate) fn end_the_wait_for_the_older_version(
        &mut self,
        path: &Path,
    ) -> Result<(), StateDbError> {
        self.connection
            .prepare_cached(
                "UPDATE queue_intents SET available_at_ms = MIN(available_at_ms, enqueued_at_ms)
                 WHERE path_text = ?1 AND state = ?2 AND last_error = ?3",
            )?
            .execute(params![
                path_to_text(path)?,
                STATE_PENDING,
                constants::conflict::OLDER_VERSION_WAIT_REASON
            ])?;
        Ok(())
    }

    /// Whether something stops the download of the file at `path`: it is blocked, or this
    /// device has no room for it since `then` or longer. One that waits for its turn is not.
    pub(crate) fn a_download_is_stopped(
        &self,
        path: &Path,
        then: SystemTime,
    ) -> Result<bool, StateDbError> {
        let download = intent_kind_label(PendingIntentKind::Download);
        let no_room = ROOM_WAIT_PREFIXES.map(|prefix| format!("NOT ({})", without_prefix(prefix)));
        let mut at = self.connection.prepare_cached(&format!(
            "SELECT 1 FROM queue_intents WHERE path_text = ?1 AND kind = ?2
               AND ({} OR ({}) AND enqueued_at_ms <= ?3)",
            cannot_sync(),
            no_room.join(" OR ")
        ))?;
        let then = system_time_to_millis(then)?;
        Ok(at.exists(params![path_to_text(path)?, download, then])?)
    }

    /// Puts a leased intent back for `available_at` because the
    /// planner chose to wait (a deletion that may be half of a rename),
    /// counting the wait apart from the failed tries and recording the
    /// reason where diagnostics show it.
    pub fn defer_leased(
        &mut self,
        id: i64,
        available_at: SystemTime,
        reason: &str,
    ) -> Result<bool, StateDbError> {
        let available_at_ms = system_time_to_millis(available_at)?;
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let changed = transaction.execute(
            "UPDATE queue_intents
             SET state = ?, available_at_ms = ?, leased_at_ms = NULL,
                 wait_count = wait_count + 1, last_error = ?
             WHERE id = ? AND state = ?",
            params![
                STATE_PENDING,
                available_at_ms,
                sanitize_persisted_error(reason),
                id,
                STATE_LEASED
            ],
        )?;
        let taken_in = take_in_what_was_asked_meanwhile(&transaction, id, None)?;
        transaction.commit()?;
        self.tally.all_went(taken_in);
        if changed > 0 && is_unknown_rules_mark(reason) {
            self.tally.failed(id);
        }
        Ok(changed > 0)
    }

    /// Starts the count of tries of a leased intent again, waits
    /// included: its work went on since the last failure.
    pub fn restart_try_count(&mut self, id: i64) -> Result<bool, StateDbError> {
        let changed = self.connection.execute(
            &format!(
                "UPDATE queue_intents SET attempt_count = 0, wait_count = 0,
                     last_error = iif({}, last_error, NULL)
                 WHERE id = ?1 AND state = ?2",
                without_prefix(constants::engine::RATE_LIMIT_WAIT_PREFIX)
            ),
            params![id, STATE_LEASED],
        )?;
        Ok(changed > 0)
    }

    /// Makes the pending intents of `kind` at `path`, and not under it,
    /// due now.
    pub fn make_due_now(
        &mut self,
        path: &Path,
        kind: PendingIntentKind,
        now: SystemTime,
    ) -> Result<usize, StateDbError> {
        let now_ms = system_time_to_millis(now)?;
        Ok(self.connection.execute(
            "UPDATE queue_intents SET available_at_ms = ?1
             WHERE path_text = ?2 AND kind = ?3 AND state = ?4 AND available_at_ms > ?1",
            params![
                now_ms,
                path_to_text(path)?,
                intent_kind_label(kind),
                STATE_PENDING
            ],
        )?)
    }

    /// Puts the waiting scan of `folder` off until `at` when the scan of
    /// another folder is due by then. That one waited while `folder` was
    /// scanned, and is due again a moment after it. A folder that changes all
    /// the time asks for a scan in each of its scans, and would never let
    /// another one have its turn.
    pub(crate) fn let_other_scans_go_first(
        &mut self,
        folder: &Path,
        at: SystemTime,
    ) -> Result<(), StateDbError> {
        self.connection
            .prepare_cached(
                "UPDATE queue_intents SET available_at_ms = ?1, last_error = ?5
                 WHERE path_text = ?2 AND kind = ?3 AND state = ?4 AND available_at_ms < ?1
                   AND EXISTS (SELECT 1 FROM queue_intents AS other
                               WHERE other.kind = ?3 AND other.state = ?4
                                 AND other.path_text <> ?2 AND other.available_at_ms <= ?1)",
            )?
            .execute(params![
                system_time_to_millis(at)?,
                path_to_text(folder)?,
                intent_kind_label(PendingIntentKind::ReconcileSubtree),
                STATE_PENDING,
                sanitize_persisted_error(constants::engine::SCAN_TURN_WAIT_REASON)
            ])?;
        Ok(())
    }

    /// Makes every retry at `path` or under it due now: the user gave
    /// an answer about that path, and the work it stopped goes on.
    pub fn wake_retries_under(
        &mut self,
        path: &Path,
        now: SystemTime,
    ) -> Result<usize, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        Ok(self.connection.execute(
            &format!(
                "UPDATE queue_intents SET available_at_ms = ?1
                 WHERE (path_text = ?2 OR (path_text >= ?3 AND path_text < ?4)) AND {}",
                waiting_retry_predicate()
            ),
            params![
                system_time_to_millis(now)?,
                path_to_text(path)?,
                lower,
                upper
            ],
        )?)
    }

    /// Makes each edit at `path` or under it due now that waits for its name in the cloud.
    /// Other work there keeps its wait: a removal can wait until the rows of a folder that
    /// moved are at its place again, and it finds none before that.
    pub(crate) fn wake_what_waits_for_a_name_under(
        &mut self,
        path: &Path,
        now: SystemTime,
    ) -> Result<usize, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        // The `+` keeps SQLite off the index by state, which has every row that waits.
        Ok(self.connection.execute(
            "UPDATE queue_intents SET available_at_ms = ?1
             WHERE (path_text = ?2 OR (path_text >= ?3 AND path_text < ?4))
               AND +state = ?5 AND available_at_ms > ?1 AND last_error = ?6",
            params![
                system_time_to_millis(now)?,
                path_to_text(path)?,
                lower,
                upper,
                STATE_PENDING,
                sanitize_persisted_error(constants::engine::CLOUD_NAME_WAIT_REASON)
            ],
        )?)
    }

    /// Takes the last try of a queue row back and makes the row due: the try
    /// failed because the cloud was away, and that says nothing of the file.
    /// The tries from before stay.
    pub fn take_back_a_try(&mut self, id: i64, now: SystemTime) -> Result<(), StateDbError> {
        self.connection.execute(
            &format!(
                "UPDATE queue_intents
                 SET attempt_count = MAX(attempt_count - 1, 0),
                     available_at_ms = MIN(available_at_ms, ?1)
                 WHERE id = ?2 AND state = '{STATE_PENDING}'"
            ),
            params![system_time_to_millis(now)?, id],
        )?;
        Ok(())
    }

    /// Makes every retry due now: the user asked for a sync.
    pub fn wake_all_retries(&mut self, now: SystemTime) -> Result<usize, StateDbError> {
        Ok(self.connection.execute(
            &format!(
                "UPDATE queue_intents SET available_at_ms = ?1 WHERE {}",
                waiting_retry_predicate()
            ),
            params![system_time_to_millis(now)?],
        )?)
    }

    /// Queued intents that keep failing, with at least
    /// `BLOCKED_AFTER_ATTEMPTS` tries, and those in a folder whose ignore
    /// rules are not known, from the first moment. They are not work in
    /// progress, and the status counts them apart.
    pub fn blocked_depth(&self) -> Result<usize, StateDbError> {
        let count: i64 = self.connection.query_row(
            &format!(
                "SELECT COUNT(*) FROM queue_intents WHERE {}",
                blocked_predicate()
            ),
            [],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// The folders that wait until their ignore rules can be read: each
    /// has one walk in the queue with that reason.
    pub fn folders_waiting_for_rules(&self) -> Result<usize, StateDbError> {
        let count: i64 = self.connection.query_row(
            &format!(
                "SELECT COUNT(*) FROM queue_intents
                 WHERE state = '{STATE_PENDING}' AND kind = ? AND {}",
                waits_for_unknown_rules()
            ),
            params![intent_kind_label(PendingIntentKind::ReconcileSubtree)],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// The first `limit` blocked intents, oldest first.
    pub fn blocked_intents(&self, limit: usize) -> Result<Vec<DurableIntentRecord>, StateDbError> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT id FROM queue_intents WHERE {} ORDER BY id LIMIT ?",
            blocked_predicate()
        ))?;
        let ids: Vec<i64> = statement
            .query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
                row.get(0)
            })?
            .collect::<Result<_, _>>()?;
        let mut records = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(record) = self.intent_record(id)? {
                records.push(record);
            }
        }
        Ok(records)
    }

    /// The files that cannot sync, with one statement: the blocked rows
    /// of the queue, oldest first, then the rows that failed for good,
    /// newest first, at most `limit` of them, and the count of each.
    pub fn files_that_cannot_sync(&self, limit: usize) -> Result<CannotSyncList, StateDbError> {
        let blocked = blocked_predicate();
        let mut statement = self.connection.prepare(&format!(
            "SELECT failed, id, path_text, kind, tries, last_error, at_ms,
                    (SELECT COUNT(*) FROM queue_intents WHERE {blocked}),
                    (SELECT COUNT(*) FROM failed_intents)
             FROM (
                 SELECT 0 AS failed, id, path_text, kind,
                        attempt_count + wait_count AS tries, last_error,
                        available_at_ms AS at_ms
                 FROM queue_intents WHERE {blocked}
                 UNION ALL
                 SELECT 1, id, path_text, kind, attempt_count, last_error, failed_at_ms
                 FROM failed_intents
             )
             ORDER BY failed, CASE failed WHEN 0 THEN id ELSE -at_ms END, id DESC
             LIMIT ?"
        ))?;
        // One row more than none, so that the counts come also when
        // there is no room for a row.
        let wanted = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let raw = statement
            .query_map(params![wanted], |row| {
                Ok((
                    row.get::<_, i64>(0)? != 0,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut list = CannotSyncList::default();
        if let Some(first) = raw.first() {
            list.blocked = usize::try_from(first.7).unwrap_or(0);
            list.failed = usize::try_from(first.8).unwrap_or(0);
        }
        for (failed, id, path_text, kind, tries, last_error, at_ms, _, _) in
            raw.into_iter().take(limit)
        {
            list.files.push(CannotSync {
                id,
                failed,
                path: path_from_text(path_text),
                kind: intent_kind_from_label(&kind)?,
                tries: u32::try_from(tries).unwrap_or(u32::MAX),
                reason: sanitize_persisted_error(&last_error.unwrap_or_default()),
                at: millis_to_system_time(at_ms)?,
            });
        }
        Ok(list)
    }

    /// Ends the wait of every upload that waits for room in the cloud:
    /// each one that is due later than `now` is due now. Returns how
    /// many were waiting. The stored error is what marks such a row,
    /// so a row that failed for another reason since keeps its wait.
    pub fn end_wait_for_cloud_room(&mut self, now: SystemTime) -> Result<usize, StateDbError> {
        self.end_wait_with_prefix(constants::engine::CLOUD_FULL_WAIT_PREFIX, now)
    }

    /// The profile takes another cloud folder, and what its work waited for in
    /// the one before is over: each upload that waits for room there, and all
    /// work that waits for its next try, is due at `now`. A row no longer says
    /// that the cloud is full, or that it refused the work for a rate limit. Its
    /// other tries stay. A folder with no room either says so at the first
    /// upload.
    pub(crate) fn end_the_waits_for_the_cloud_before(
        &mut self,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let prefix = constants::engine::CLOUD_FULL_WAIT_PREFIX;
        self.end_wait_for_cloud_room(now)?;
        self.connection.execute(
            "UPDATE queue_intents SET last_error = NULL WHERE substr(last_error, 1, ?) = ?",
            params![prefix.len() as i64, prefix],
        )?;
        self.wake_all_retries(now)?;
        self.connection.execute(
            &format!(
                "UPDATE queue_intents SET last_error = NULL WHERE NOT ({})",
                without_prefix(constants::engine::RATE_LIMIT_WAIT_PREFIX)
            ),
            [],
        )?;
        Ok(())
    }

    /// Ends the wait of every download that found no room on this
    /// device before it wrote: each one that is due later than `now` is
    /// due now. A read of the room that holds them calls it. A download
    /// whose write found no room keeps its wait: that read did not see
    /// the shortage. Returns how many were waiting.
    pub fn end_wait_for_device_room(&mut self, now: SystemTime) -> Result<usize, StateDbError> {
        self.end_wait_with_prefix(constants::engine::DEVICE_FULL_WAIT_PREFIX, now)
    }

    /// Ends the wait of every download that waits for room on this
    /// device, the ones whose write found no room too: a request for
    /// sync, and a daemon that starts. Returns how many were waiting.
    pub fn end_every_wait_for_device_room(
        &mut self,
        now: SystemTime,
    ) -> Result<usize, StateDbError> {
        Ok(self.end_wait_for_device_room(now)?
            + self.end_wait_with_prefix(constants::engine::DEVICE_FULL_WRITE_WAIT_PREFIX, now)?)
    }

    fn end_wait_with_prefix(
        &mut self,
        prefix: &str,
        now: SystemTime,
    ) -> Result<usize, StateDbError> {
        let now_ms = system_time_to_millis(now)?;
        Ok(self.connection.execute(
            "UPDATE queue_intents SET available_at_ms = ?
             WHERE state = ? AND available_at_ms > ?
               AND substr(last_error, 1, ?) = ?",
            params![now_ms, STATE_PENDING, now_ms, prefix.len() as i64, prefix],
        )?)
    }

    /// What the queue says of the downloads that wait for room on this
    /// device: of one that needs the user, when there is one, and else of
    /// one that gets its room from the trash later. A download that is
    /// leased waits no more: the wait ends when the last one is leased.
    pub fn wait_for_device_room(&self) -> Result<Option<DeviceRoomWait>, StateDbError> {
        let row = match self.room_wait_message(false)? {
            Some(message) => Some(message),
            None => self.room_wait_message(true)?,
        };
        Ok(row.map(|message| DeviceRoomWait {
            trash_gives_later: message
                .starts_with(constants::engine::DEVICE_ROOM_FROM_THE_TRASH_LATER),
            message,
        }))
    }

    /// Whether a download waits in the queue for room on this device.
    pub fn downloads_wait_for_device_room(&self) -> Result<bool, StateDbError> {
        Ok(self.room_wait_message(true)?.is_some())
    }

    /// The reason of the first download that waits for room on this
    /// device, with or without the ones that the trash helps later.
    fn room_wait_message(&self, also_from_the_trash: bool) -> Result<Option<String>, StateDbError> {
        let before_write = constants::engine::DEVICE_FULL_WAIT_PREFIX;
        let after_write = constants::engine::DEVICE_FULL_WRITE_WAIT_PREFIX;
        let later = format!(
            "{before_write}{}",
            constants::engine::DEVICE_ROOM_FROM_THE_TRASH_LATER
        );
        let row: Option<String> = self
            .connection
            .query_row(
                "SELECT last_error FROM queue_intents
                 WHERE state = ?
                   AND (substr(last_error, 1, ?) = ? OR substr(last_error, 1, ?) = ?)
                   AND (? OR substr(last_error, 1, ?) <> ?)
                 ORDER BY id LIMIT 1",
                params![
                    STATE_PENDING,
                    before_write.len() as i64,
                    before_write,
                    after_write.len() as i64,
                    after_write,
                    also_from_the_trash,
                    later.len() as i64,
                    later
                ],
                |row| row.get(0),
            )
            .optional()?;
        Ok(row.map(|text| {
            match text.strip_prefix(after_write) {
                // The count of the waits goes in front: `(2) photo.jpg: …`.
                Some(rest) => rest
                    .split_once(") ")
                    .map_or(rest, |(_, reason)| reason)
                    .to_string(),
                None => text[before_write.len()..].to_string(),
            }
        }))
    }

    /// Whether an upload waits for room in the cloud: a row with the
    /// mark of that wait that is queued, or that is leased for its next
    /// try.
    pub fn uploads_wait_for_cloud_room(&self) -> Result<bool, StateDbError> {
        let prefix = constants::engine::CLOUD_FULL_WAIT_PREFIX;
        Ok(self
            .connection
            .query_row(
                "SELECT 1 FROM queue_intents
                 WHERE state IN (?, ?) AND substr(last_error, 1, ?) = ?
                 LIMIT 1",
                params![STATE_PENDING, STATE_LEASED, prefix.len() as i64, prefix],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// The provider's message of one upload that waits for room in the
    /// cloud, when there is one: a daemon that starts reads from the
    /// queue that the cloud was full.
    pub fn wait_for_cloud_room_message(&self) -> Result<Option<String>, StateDbError> {
        let prefix = constants::engine::CLOUD_FULL_WAIT_PREFIX;
        let row: Option<String> = self
            .connection
            .query_row(
                "SELECT last_error FROM queue_intents
                 WHERE state = ? AND substr(last_error, 1, ?) = ?
                 ORDER BY id LIMIT 1",
                params![STATE_PENDING, prefix.len() as i64, prefix],
                |row| row.get(0),
            )
            .optional()?;
        Ok(row.map(|text| text[prefix.len()..].to_string()))
    }

    pub fn requeue_leased(
        &mut self,
        id: i64,
        available_at: SystemTime,
        last_error: Option<&str>,
    ) -> Result<bool, StateDbError> {
        let available_at_ms = system_time_to_millis(available_at)?;
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let changed = transaction
            .prepare_cached(
                "UPDATE queue_intents
             SET state = ?, available_at_ms = ?, leased_at_ms = NULL, last_error = ?
             WHERE id = ? AND state = ?",
            )?
            .execute(params![
                STATE_PENDING,
                available_at_ms,
                last_error.map(sanitize_persisted_error),
                id,
                STATE_LEASED
            ])?;
        let taken_in = take_in_what_was_asked_meanwhile(&transaction, id, None)?;
        transaction.commit()?;
        self.tally.all_went(taken_in);
        Ok(changed > 0)
    }

    pub fn schedule_retry(
        &mut self,
        id: i64,
        failure_kind: RetryFailureKind,
        last_error: &str,
        now: SystemTime,
    ) -> Result<Option<ScheduledRetryRecord>, StateDbError> {
        self.schedule_retry_unless(id, failure_kind, last_error, now, |_, _| false)
    }

    /// [`Self::schedule_retry`]. `is_one_refusal` gets the kind of the work and
    /// the number of this try, and says whether the provider refused it only
    /// because the requests of the moment were too many
    /// ([`RetryPolicy::after_one_refusal`]).
    ///
    /// A refusal for a rate limit costs no attempt. Its number of tries is that
    /// of the refusals in a row.
    pub fn schedule_retry_unless(
        &mut self,
        id: i64,
        failure_kind: RetryFailureKind,
        last_error: &str,
        now: SystemTime,
        is_one_refusal: impl FnOnce(PendingIntentKind, u32) -> bool,
    ) -> Result<Option<ScheduledRetryRecord>, StateDbError> {
        let leased_intent = self
            .intent_record(id)?
            .ok_or(StateDbError::MissingIntentRecord(id))?;
        if leased_intent.attempt_count >= constants::state::MAX_ATTEMPT_COUNT {
            return Err(StateDbError::InvalidIntentState(format!(
                "intent {id} reached MAX_ATTEMPT_COUNT {}; caller must finalize as terminal failure",
                constants::state::MAX_ATTEMPT_COUNT
            )));
        }
        let is_refused = matches!(failure_kind, RetryFailureKind::RateLimited { .. });
        let (tries, attempts, stored_error) = if is_refused {
            let refusals = leased_intent.refusals().saturating_add(1);
            let error = refused_error(refusals, last_error);
            (refusals, leased_intent.attempt_count, error)
        } else {
            let attempts = leased_intent.attempt_count.saturating_add(1);
            (attempts, attempts, last_error.to_string())
        };
        let policy = RetryPolicy::default();
        let decision = match is_one_refusal(leased_intent.kind, tries) {
            true => policy.after_one_refusal(leased_intent.id, tries, now),
            false => policy.decide(leased_intent.id, tries, failure_kind, now),
        };
        if !decision.retryable {
            return Err(StateDbError::InvalidIntentState(format!(
                "non-retryable '{}' failure must be finalized separately",
                failure_kind.label()
            )));
        }

        let available_at = decision
            .available_at
            .ok_or(StateDbError::InvalidIntentState(
                "retryable decision missing available_at".to_string(),
            ))?;
        let available_at_ms = system_time_to_millis(available_at)?;

        // One atomic transaction over the requeue and the slowdown marker:
        // a crash between the two must never persist the retried intent
        // while dropping the durable rate-limit slowdown (which would let
        // other work resume at full speed against a provider that just
        // rate-limited us).
        let slowdown_value = if let Some(slowdown_until) = decision.slowdown_until {
            let persisted = self
                .retry_slowdown_until()?
                .map(|existing| existing.max(slowdown_until))
                .unwrap_or(slowdown_until);
            Some(system_time_to_millis(persisted)?)
        } else {
            None
        };

        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let changed = transaction.execute(
            "UPDATE queue_intents
             SET state = ?,
                 available_at_ms = ?,
                 leased_at_ms = NULL,
                 last_error = ?,
                 attempt_count = ?,
                 last_attempt_at_ms = ?
             WHERE id = ? AND state = ?",
            params![
                STATE_PENDING,
                available_at_ms,
                Some(sanitize_persisted_error(&stored_error)),
                attempts,
                system_time_to_millis(now)?,
                id,
                STATE_LEASED
            ],
        )?;
        if changed == 0 {
            return Err(StateDbError::InvalidIntentState(format!(
                "intent {id} is not currently leased"
            )));
        }
        // What was asked for meanwhile ends no pause that the provider wants.
        let not_before = if is_refused {
            available_at
        } else {
            now + Duration::from_millis(constants::state::RETRY_WAKE_GRACE_MILLIS)
        };
        let taken_in = take_in_what_was_asked_meanwhile(&transaction, id, Some(not_before))?;
        if let Some(slowdown_ms) = slowdown_value {
            let key = constants::state::RETRY_SLOWDOWN_UNTIL_KEY;
            validate_state_key(key)?;
            let value = slowdown_ms.to_string();
            validate_state_value(&value)?;
            transaction.execute(
                "INSERT INTO state_entries (key, value, updated_at_ms)
                 VALUES (?, ?, ?)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at_ms = excluded.updated_at_ms",
                params![key, value, system_time_to_millis(now)?],
            )?;
        }
        transaction.commit()?;
        self.tally.all_went(taken_in);
        self.tally.failed(id);

        let intent = self
            .intent_record(id)?
            .ok_or(StateDbError::MissingIntentRecord(id))?;
        Ok(Some(ScheduledRetryRecord { intent, decision }))
    }

    pub fn finalize_leased_failure(
        &mut self,
        id: i64,
        failure_kind: RetryFailureKind,
        last_error: &str,
        failed_at: SystemTime,
    ) -> Result<DurableFailedIntentRecord, StateDbError> {
        let Some(failure_label) = terminal_failure_label(failure_kind) else {
            return Err(StateDbError::InvalidIntentState(format!(
                "retryable '{}' failures must be requeued instead of finalized",
                failure_kind.label()
            )));
        };
        let failed_at_ms = system_time_to_millis(failed_at)?;
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        // A path has one failure: the newest.
        transaction.execute(
            "DELETE FROM failed_intents WHERE path_text =
                 (SELECT path_text FROM queue_intents WHERE id = ?1 AND state = ?2)",
            params![id, STATE_LEASED],
        )?;
        let inserted = transaction.execute(
            "INSERT INTO failed_intents (
                 id,
                 path_text,
                 kind,
                 failure_kind,
                 enqueued_at_ms,
                 failed_at_ms,
                 attempt_count,
                 last_error
             )
             SELECT
                 id,
                 path_text,
                 kind,
                 ?,
                 enqueued_at_ms,
                 ?,
                 attempt_count,
                 ?
             FROM queue_intents
             WHERE id = ? AND state = ?",
            params![
                failure_label,
                failed_at_ms,
                sanitize_persisted_error(last_error),
                id,
                STATE_LEASED
            ],
        )?;
        if inserted == 0 {
            return Err(StateDbError::InvalidIntentState(format!(
                "intent {id} is not currently leased"
            )));
        }
        transaction.execute(
            "DELETE FROM queue_intents WHERE id = ? AND state = ?",
            params![id, STATE_LEASED],
        )?;
        let failed_record =
            fetch_failed_intent(&transaction, id)?.ok_or(StateDbError::MissingIntentRecord(id))?;
        transaction.commit()?;
        self.tally.went(id);
        Ok(failed_record)
    }

    /// Startup recovery: every lease belongs to a dead process, so all of
    /// them are returned to `pending`. Stale leases (older than
    /// [`constants::engine::LEASE_TIMEOUT_MILLIS`]) additionally reset
    /// `attempt_count`: documented in `data-flow.md` §Local to remote,
    /// while fresh leases keep their retry history.
    pub fn recover_leased(&mut self, now: SystemTime) -> Result<usize, StateDbError> {
        // Startup: stale leases reset their retry history (a lost process
        // owned them long enough that the backoff should restart).
        let stale_leases_count = self.recover_stale_leases_inner(now, true)?;
        let now_ms = system_time_to_millis(now)?;
        let fresh_leases_count = self.connection.execute(
            "UPDATE queue_intents
             SET state = ?, available_at_ms = ?, leased_at_ms = NULL
             WHERE state = ?",
            params![STATE_PENDING, now_ms, STATE_LEASED],
        )?;
        self.join_the_rows_of_one_path()?;
        Ok(stale_leases_count + fresh_leases_count)
    }

    /// Joins the waiting rows of each path that do the same work, when many rows wait
    /// again at one time. The one with the most tries takes the others in: its reason is
    /// the one to show. An older version could leave two rows for one file.
    fn join_the_rows_of_one_path(&mut self) -> Result<(), StateDbError> {
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let ids: Vec<i64> = transaction
            .prepare_cached(
                "SELECT id FROM queue_intents
                 WHERE state = ?1 AND path_text IN (
                     SELECT path_text FROM queue_intents WHERE state = ?1
                     GROUP BY path_text HAVING COUNT(*) > 1
                 )
                 ORDER BY attempt_count DESC, wait_count DESC, id",
            )?
            .query_map(params![STATE_PENDING], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut taken_in = Vec::new();
        for id in ids {
            taken_in.extend(take_in_what_was_asked_meanwhile(&transaction, id, None)?);
        }
        transaction.commit()?;
        self.tally.all_went(taken_in);
        Ok(())
    }

    /// In-run recovery sweep: returns leases older than the lease timeout
    /// to `pending`. Only genuinely orphaned leases (a lost execution)
    /// should reach this: the executor renews the lease of every intent
    /// it still holds via [`renew_leases`], so a long transfer or a
    /// Suspended stall no longer trips the sweep. Retry history is kept
    /// (an in-run recovery is not a fresh start).
    pub fn recover_stale_leases(&mut self, now: SystemTime) -> Result<usize, StateDbError> {
        let recovered = self.recover_stale_leases_inner(now, false)?;
        if recovered > 0 {
            self.join_the_rows_of_one_path()?;
        }
        Ok(recovered)
    }

    fn recover_stale_leases_inner(
        &mut self,
        now: SystemTime,
        reset_attempt_count: bool,
    ) -> Result<usize, StateDbError> {
        let now_ms = system_time_to_millis(now)?;
        let stale_lease_cutoff_ms = now_ms
            .saturating_sub(i64::try_from(constants::engine::LEASE_TIMEOUT_MILLIS).unwrap_or(0));
        let attempt_clause = if reset_attempt_count {
            "attempt_count = 0, wait_count = 0,"
        } else {
            ""
        };
        let stale_leases_count = self.connection.execute(
            &format!(
                "UPDATE queue_intents
                 SET state = ?,
                     available_at_ms = ?,
                     leased_at_ms = NULL,
                     {attempt_clause}
                     last_error = ?
                 WHERE state = ?
                   AND leased_at_ms IS NOT NULL
                   AND leased_at_ms <= ?"
            ),
            params![
                STATE_PENDING,
                now_ms,
                sanitize_persisted_error("lease recovered after exceeding LEASE_TIMEOUT_MILLIS"),
                STATE_LEASED,
                stale_lease_cutoff_ms
            ],
        )?;
        Ok(stale_leases_count)
    }

    /// Renews the lease timestamp of the given leased intents so the
    /// in-run stale-lease sweep does not reclaim work still executing.
    /// No-op for ids that are no longer leased.
    pub fn renew_leases(&mut self, ids: &[i64], now: SystemTime) -> Result<(), StateDbError> {
        if ids.is_empty() {
            return Ok(());
        }
        let now_ms = system_time_to_millis(now)?;
        let placeholders = std::iter::repeat_n("?", ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let mut sql_params: Vec<Box<dyn rusqlite::ToSql>> = Vec::with_capacity(ids.len() + 2);
        sql_params.push(Box::new(now_ms));
        sql_params.push(Box::new(STATE_LEASED));
        for id in ids {
            sql_params.push(Box::new(*id));
        }
        let param_refs: Vec<&dyn rusqlite::ToSql> = sql_params.iter().map(AsRef::as_ref).collect();
        self.connection.execute(
            &format!(
                "UPDATE queue_intents SET leased_at_ms = ?
                 WHERE state = ? AND id IN ({placeholders})"
            ),
            param_refs.as_slice(),
        )?;
        Ok(())
    }

    pub fn take_active_retry_slowdown_until(
        &mut self,
        now: SystemTime,
    ) -> Result<Option<SystemTime>, StateDbError> {
        let Some(slowdown_until) = self.retry_slowdown_until()? else {
            return Ok(None);
        };
        if slowdown_until > now {
            return Ok(Some(slowdown_until));
        }

        self.delete_state(constants::state::RETRY_SLOWDOWN_UNTIL_KEY)?;
        Ok(None)
    }

    pub fn set_state(
        &mut self,
        key: &str,
        value: &str,
        updated_at: SystemTime,
    ) -> Result<StateEntry, StateDbError> {
        let updated_at_ms = system_time_to_millis(updated_at)?;
        validate_state_key(key)?;
        validate_state_value(value)?;
        self.connection
            .prepare_cached(
                "INSERT INTO state_entries (key, value, updated_at_ms)
                 VALUES (?, ?, ?)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at_ms = excluded.updated_at_ms",
            )?
            .execute(params![key, value, updated_at_ms])?;
        Ok(StateEntry {
            key: key.to_string(),
            value: value.to_string(),
            updated_at,
        })
    }

    pub fn state(&self, key: &str) -> Result<Option<StateEntry>, StateDbError> {
        let raw_entry = self
            .connection
            .prepare_cached("SELECT key, value, updated_at_ms FROM state_entries WHERE key = ?")?
            .query_row(params![key], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .optional()?;

        raw_entry
            .map(|(entry_key, value, updated_at_ms)| {
                validate_state_key(&entry_key)?;
                validate_state_value(&value)?;
                Ok(StateEntry {
                    key: entry_key,
                    value,
                    updated_at: millis_to_system_time(updated_at_ms)?,
                })
            })
            .transpose()
    }

    /// The entries whose key starts with `prefix`, oldest first.
    pub fn states_with_prefix(&self, prefix: &str) -> Result<Vec<StateEntry>, StateDbError> {
        let mut statement = self.connection.prepare(
            "SELECT key, value, updated_at_ms FROM state_entries
             WHERE key >= ?1 AND key < ?2
             ORDER BY updated_at_ms, key",
        )?;
        let rows = statement.query_map(params![prefix, key_after_prefix(prefix)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut entries = Vec::new();
        for row in rows {
            let (key, value, updated_at_ms) = row?;
            validate_state_key(&key)?;
            validate_state_value(&value)?;
            entries.push(StateEntry {
                key,
                value,
                updated_at: millis_to_system_time(updated_at_ms)?,
            });
        }
        Ok(entries)
    }

    /// How many entries have a key that starts with `prefix`.
    pub fn count_states_with_prefix(&self, prefix: &str) -> Result<usize, StateDbError> {
        let count: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM state_entries WHERE key >= ?1 AND key < ?2",
            params![prefix, key_after_prefix(prefix)],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    pub fn retry_slowdown_until(&self) -> Result<Option<SystemTime>, StateDbError> {
        let Some(entry) = self.state(constants::state::RETRY_SLOWDOWN_UNTIL_KEY)? else {
            return Ok(None);
        };
        let millis = entry.value.parse::<i64>().map_err(|_| {
            StateDbError::InvalidStateValue(format!(
                "{}={} is not a millis timestamp",
                constants::state::RETRY_SLOWDOWN_UNTIL_KEY,
                entry.value
            ))
        })?;
        Ok(Some(millis_to_system_time(millis)?))
    }

    pub fn delete_state(&mut self, key: &str) -> Result<bool, StateDbError> {
        let changed = self
            .connection
            .execute("DELETE FROM state_entries WHERE key = ?", params![key])?;
        Ok(changed > 0)
    }

    /// The record of the uploads that this install sent for `path` and
    /// whose outcome no index row records yet. `None` when `path` has no
    /// record.
    /// The record lives next to the row of its path: whatever removes
    /// or moves that row removes or moves the record with it.
    pub fn upload_record(&self, path: &Path) -> Result<Option<UploadRecord>, StateDbError> {
        let Some(record) = upload_record_of(&self.connection, &path_to_text(path)?)? else {
            return Ok(None);
        };
        let uploads = constants::state::parse_upload_record(&record.value)
            .map(|(_, uploads)| uploads)
            .unwrap_or_default();
        Ok(Some(UploadRecord::from_stored(
            uploads,
            millis_to_system_time(record.updated_at_ms)?,
        )?))
    }

    /// Every upload record, with its path: the uploads whose outcome no
    /// run stored. One read of a range of the primary key. A record
    /// ends when the outcome of its path is stored, so the table holds
    /// only the uploads that were in flight.
    pub fn upload_records(&self) -> Result<Vec<(PathBuf, UploadRecord)>, StateDbError> {
        let mut records = Vec::new();
        for entry in self.states_with_prefix(constants::state::UPLOAD_RECORD_KEY_PREFIX)? {
            let Some((path, uploads)) = constants::state::parse_upload_record(&entry.value) else {
                continue;
            };
            records.push((
                path_from_text(path.to_string()),
                UploadRecord::from_stored(uploads, entry.updated_at)?,
            ));
        }
        Ok(records)
    }

    /// Writes the record of `path` with `uploads`, newest first, keeping
    /// as many of them as an entry holds. An upload that the record
    /// holds already keeps the time when it was recorded; the others are
    /// recorded at `now`. Writes nothing and returns `false` for a path
    /// that a record cannot hold: one with a line break (the value keeps
    /// the path on its first line), and one too long for an entry.
    pub fn set_upload_record(
        &mut self,
        path: &Path,
        uploads: &[(String, String)],
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        let path_text = path_to_text(path)?;
        if path_text.contains('\n') {
            return Ok(false);
        }
        let now_ms = system_time_to_millis(now)?;
        let stored = upload_record_of(&self.connection, &path_text)?;
        let recorded_at = |op_id: &str| {
            stored
                .as_ref()
                .and_then(|record| constants::state::parse_upload_record(&record.value))
                .and_then(|(_, stored)| {
                    stored
                        .into_iter()
                        .find(|(stored_op_id, _, _)| *stored_op_id == op_id)
                        .map(|(_, _, at_ms)| at_ms)
                })
                .unwrap_or(now_ms)
        };
        let mut uploads: Vec<(String, String, i64)> = uploads
            .iter()
            .map(|(op_id, hash)| (op_id.clone(), hash.clone(), recorded_at(op_id)))
            .collect();
        let stored = (stored.as_ref())
            .and_then(|record| constants::state::parse_upload_record(&record.value));
        let landed = (stored.into_iter().flat_map(|(_, stored)| stored))
            .filter(|(op_id, _, _)| op_id.is_empty())
            .max_by_key(|(_, _, at_ms)| *at_ms);
        uploads.truncate(constants::state::UPLOAD_RECORDS_PER_PATH);
        // What landed last has a place of its own: no number of tries pushes it out.
        uploads.extend(landed.map(|(_, hash, at_ms)| (String::new(), hash.to_string(), at_ms)));
        let mut value = constants::state::upload_record_value(&path_text, &uploads);
        while value.len() > constants::state::MAX_STATE_VALUE_LENGTH && uploads.len() > 1 {
            uploads.pop();
            value = constants::state::upload_record_value(&path_text, &uploads);
        }
        if value.len() > constants::state::MAX_STATE_VALUE_LENGTH {
            return Ok(false);
        }
        self.set_state(
            &constants::state::upload_record_key(&path_text),
            &value,
            now,
        )?;
        Ok(true)
    }

    /// Removes the upload `op_id` from the record of `path`: a try that
    /// landed nothing proves nothing. The other uploads of the record
    /// and their times stay, and a record with no upload left goes.
    pub fn forget_upload_of_record(
        &mut self,
        path: &Path,
        op_id: &str,
    ) -> Result<(), StateDbError> {
        self.end_upload_of_record(path, op_id, false)
    }

    /// The upload `op_id` of `path` landed, and its folder left the cloud after that.
    /// The record keeps only what it sent, with no op-id: its outcome is known, so it is
    /// no evidence for a removal, and the provider has nothing to look for.
    pub fn keep_what_an_upload_sent(
        &mut self,
        path: &Path,
        op_id: &str,
    ) -> Result<(), StateDbError> {
        self.end_upload_of_record(path, op_id, true)
    }

    /// Ends what [`Self::keep_what_an_upload_sent`] kept.
    pub fn forget_what_landed(&mut self, path: &Path) -> Result<(), StateDbError> {
        self.end_upload_of_record(path, "", false)
    }

    fn end_upload_of_record(
        &mut self,
        path: &Path,
        op_id: &str,
        keeps_the_hash: bool,
    ) -> Result<(), StateDbError> {
        let Some(record) = upload_record_of(&self.connection, &path_to_text(path)?)? else {
            return Ok(());
        };
        let Some((_, uploads)) = constants::state::parse_upload_record(&record.value) else {
            return Ok(());
        };
        if !uploads.iter().any(|(recorded, _, _)| *recorded == op_id) {
            return Ok(());
        }
        let kept: Vec<(String, String, i64)> = (uploads.iter())
            .filter(|(recorded, _, _)| keeps_the_hash || *recorded != op_id)
            .map(|(recorded, hash, at_ms)| {
                let op_id = if *recorded == op_id { "" } else { recorded };
                (op_id.to_string(), hash.to_string(), *at_ms)
            })
            .collect();
        if kept.is_empty() {
            return delete_upload_records(&self.connection, std::slice::from_ref(&record));
        }
        self.connection.execute(
            "UPDATE state_entries SET value = ?1 WHERE key = ?2",
            params![
                constants::state::upload_record_value(&record.path, &kept),
                record.key
            ],
        )?;
        Ok(())
    }

    /// Removes the record of `path`.
    pub fn forget_upload_record(&mut self, path: &Path) -> Result<(), StateDbError> {
        let record = upload_record_of(&self.connection, &path_to_text(path)?)?;
        delete_upload_records(&self.connection, record.as_slice())
    }

    /// Records that this device asks for the cloud object `id` by a move with the
    /// tag `op_id`: the file at `to` takes it from the one at `from`. The moves of
    /// the object that were recorded before stay, up to a few.
    pub fn record_move_asked(
        &mut self,
        id: &str,
        op_id: &str,
        (from, to): (&Path, &Path),
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let asked = AskedMove {
            op_id: op_id.to_string(),
            from: path_to_text(from)?,
            to: path_to_text(to)?,
            is_folder: false,
            is_elsewhere: false,
        };
        self.put_on_record(id, asked, now)
    }

    /// The same for the move of the folder `id`. No file loses its object by it, so
    /// the record is only for a stop while the request is out
    /// ([`Self::moves_that_a_stop_cut_off`]).
    pub fn record_folder_move_asked(
        &mut self,
        id: &str,
        op_id: &str,
        (from, to): (&Path, &Path),
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let asked = AskedMove {
            op_id: op_id.to_string(),
            from: path_to_text(from)?,
            to: path_to_text(to)?,
            is_folder: true,
            is_elsewhere: false,
        };
        self.put_on_record(id, asked, now)
    }

    /// The moves that were out when the daemon stopped, the oldest first. They count as
    /// back from now on, so the caller tells the provider of them in the same write.
    pub fn moves_that_a_stop_cut_off(
        &mut self,
        now: SystemTime,
    ) -> Result<Vec<MoveCutOff>, StateDbError> {
        let mut cut_off = Vec::new();
        for (_, record) in self.entries_before::<AskedMove>(None)? {
            let Some(record) = record else {
                continue;
            };
            let is_told = |sent: &&Sent<AskedMove>| sent.is_out && !sent.request.is_elsewhere;
            for sent in record.requests.iter().rev().filter(is_told) {
                cut_off.push(MoveCutOff {
                    id: record.id.clone(),
                    op_id: sent.request.op_id.clone(),
                    from: PathBuf::from(&sent.request.from),
                    to: PathBuf::from(&sent.request.to),
                });
            }
            self.came_back::<AskedMove>(&record.id, None, now)?;
        }
        Ok(cut_off)
    }

    /// The moves by which this device asked for the cloud object `id`, and whose
    /// outcome nobody knows. A value that does not read as a record is none.
    pub fn move_asked(&self, id: &str) -> Result<Option<MoveAsked>, StateDbError> {
        self.on_record(id)
    }

    /// The outcome of the move `op_id` of the cloud object `id` is known. An
    /// earlier move of the object, whose answer was lost, stays on record.
    pub fn end_move_asked(&mut self, id: &str, op_id: &str) -> Result<(), StateDbError> {
        self.end_on_record::<AskedMove>(id, op_id)
    }

    /// Whether an open move of this device took the cloud object of the file at
    /// `path` for another file. `id` is the one in the row of the file. A row has
    /// none when the row of the other file has the object by now: then the path
    /// that the file had at the move says it. A file that went up again has a new
    /// object, and no move on record is for that one.
    pub fn an_open_move_took_from(
        &self,
        path: &Path,
        id: Option<&str>,
    ) -> Result<bool, StateDbError> {
        let path = path_to_text(path)?;
        let entries = self.entries_before::<AskedMove>(None)?;
        Ok(entries
            .iter()
            .filter_map(|(_, asked)| asked.as_ref())
            .any(|asked| {
                id.is_none_or(|id| id == asked.id)
                    && asked
                        .requests
                        .iter()
                        .map(|sent| &sent.request)
                        .filter(|tried| !tried.is_folder)
                        .any(|tried| tried.to != path && (id.is_some() || tried.from == path))
            }))
    }

    /// Whether a move of any object has a record ([`Self::move_asked`]). With
    /// none, a scan asks about no object.
    pub fn any_move_asked(&self) -> Result<bool, StateDbError> {
        self.any_on_record::<AskedMove>()
    }

    /// Records that this device asks the cloud to remove the object `id`, by the
    /// request `op_id`, and what it saw of the object. The requests that were recorded
    /// before stay, up to a few.
    pub fn record_removal_asked(
        &mut self,
        id: &str,
        op_id: &str,
        seen: SeenObject,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let is_folder = seen.is_folder;
        let asked = |seen| AskedRemoval {
            op_id: op_id.to_string(),
            seen,
        };
        match self.put_on_record(id, asked(Some(seen)), now) {
            // An entry has a longest length, and a path can be longer. What was seen
            // only helps after a stop, and the rest keeps a file here in any case.
            Err(StateDbError::InvalidStateValue(_)) if !is_folder => {
                self.put_on_record(id, asked(None), now)
            }
            recorded => recorded,
        }
    }

    /// The removals that were out when the daemon stopped, the oldest first: the id of
    /// the object, the tag of the request, and what this device saw of the object. They
    /// count as back from now on, so the caller tells the provider of them in the same
    /// write.
    pub fn removals_that_a_stop_cut_off(
        &mut self,
        now: SystemTime,
    ) -> Result<Vec<(String, String, SeenObject)>, StateDbError> {
        let mut cut_off = Vec::new();
        for (_, record) in self.entries_before::<AskedRemoval>(None)? {
            let Some(record) = record else {
                continue;
            };
            for sent in record.requests.iter().rev().filter(|sent| sent.is_out) {
                if let Some(seen) = sent.request.seen.clone() {
                    cut_off.push((record.id.clone(), sent.request.op_id.clone(), seen));
                }
            }
            self.came_back::<AskedRemoval>(&record.id, None, now)?;
        }
        Ok(cut_off)
    }

    /// The profile takes another cloud folder, and what this device saw of an object is
    /// about the one before: the provider hears of no removal and of no move there. A
    /// request for a file whose job still runs stays out, and nothing asks for the one
    /// of a folder.
    pub fn forget_what_was_out_in_the_folder_before(&mut self) -> Result<(), StateDbError> {
        self.keep_on_record(AskedMove::keeps_a_file_of_another_folder)?;
        self.keep_on_record(AskedRemoval::keeps_a_file_without_its_look)
    }

    /// Keeps the requests of one kind that `keeps` says yes to, with the time of their
    /// entries. An entry that would get longer than an entry can be stays as it is.
    fn keep_on_record<R: Request>(
        &mut self,
        keeps: impl Fn(&mut R) -> bool,
    ) -> Result<(), StateDbError> {
        for (_, record) in self.entries_before::<R>(None)? {
            let Some(record) = record else {
                continue;
            };
            if let Some((mut record, at)) = self.entry_on_record::<R>(&record.id)? {
                (record.requests).retain_mut(|sent| keeps(&mut sent.request));
                match self.write_on_record(&record, at) {
                    Err(StateDbError::InvalidStateValue(_)) => {}
                    written => written?,
                }
            }
        }
        Ok(())
    }

    /// Whether this device asked the cloud to remove the object `id`, and nobody
    /// knows the outcome. The object can be gone by that request then.
    pub fn removal_is_asked(&self, id: &str) -> Result<bool, StateDbError> {
        Ok(self.on_record::<AskedRemoval>(id)?.is_some())
    }

    /// Whether the removal of any object has a record
    /// ([`Self::removal_is_asked`]). With none, a scan asks about no file.
    pub fn any_removal_asked(&self) -> Result<bool, StateDbError> {
        self.any_on_record::<AskedRemoval>()
    }

    /// The request `op_id` for the removal of the object `id` removed nothing. An
    /// earlier request, whose answer was lost, stays on record.
    pub fn end_removal_asked(&mut self, id: &str, op_id: &str) -> Result<(), StateDbError> {
        self.end_on_record::<AskedRemoval>(id, op_id)
    }

    /// The object `id` is gone, and no file here waits for word of it.
    pub fn forget_removal_asked(&mut self, id: &str) -> Result<(), StateDbError> {
        self.forget_on_record::<AskedRemoval>(id)
    }

    /// A listing that was asked for at `listed_at` shows the cloud object `id` at
    /// `here`. The cloud carries out no request that is a day older than that, so an
    /// old request for the object did not remove it, and does not move it any more.
    /// Each old request ends. One that is still out is not old. All of them stay while
    /// something can still need the record: the object is not where its row is, or
    /// work waits at a path of a request.
    pub fn end_requests_that_an_object_outlived(
        &mut self,
        id: &str,
        here: &Path,
        listed_at: SystemTime,
    ) -> Result<(), StateDbError> {
        self.end_outlived::<AskedMove>(id, here, listed_at)?;
        self.end_outlived::<AskedRemoval>(id, here, listed_at)
    }

    fn end_outlived<R: Request>(
        &mut self,
        id: &str,
        here: &Path,
        listed_at: SystemTime,
    ) -> Result<(), StateDbError> {
        let Some((record, at)) = self.entry_on_record::<R>(id)? else {
            return Ok(());
        };
        let has_its_row = (self.path_of_remote_id(id)?).is_none_or(|(path, _)| path == here);
        if !has_its_row || self.a_file_needs(&record, Some(here))? {
            return Ok(());
        }
        self.end_the_old(record, at, listed_at)
    }

    /// Ends each request of `record` that the cloud carries out no more at the time of
    /// a listing. One that is still out stays.
    fn end_the_old<R: Request>(
        &mut self,
        mut record: OnRecord<R>,
        at: SystemTime,
        listed_at: SystemTime,
    ) -> Result<(), StateDbError> {
        let lands_within = constants::state::REQUEST_LANDS_WITHIN_MILLIS.cast_signed();
        let old = system_time_to_millis(listed_at)?.saturating_sub(lands_within);
        let all = record.requests.len();
        (record.requests).retain(|sent| sent.is_out || sent.at_ms >= old);
        match record.requests.len() < all {
            true => self.write_on_record(&record, at),
            false => Ok(()),
        }
    }

    /// Whether only `record` tells what became of the object of a file here: work
    /// waits at a path that its requests name, or at `here`, or such a path has a row
    /// that names no object.
    fn a_file_needs<R: Request>(
        &self,
        record: &OnRecord<R>,
        here: Option<&Path>,
    ) -> Result<bool, StateDbError> {
        let mut waits = self.connection.prepare_cached(
            "SELECT 1 FROM queue_intents WHERE path_text = ?1
             UNION ALL
             SELECT 1 FROM sync_index WHERE path_text = ?1 AND remote_id IS NULL
             LIMIT 1",
        )?;
        let here = here.map(path_to_text).transpose()?;
        let named = (record.requests.iter()).flat_map(|sent| sent.request.paths());
        for path in named.chain(here.as_deref()) {
            if waits.exists(params![path])? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The job of the request `op_id` for the object `id` ended at `now`, and nobody
    /// heard the outcome. The request went out before that, or not at all, so the day
    /// in which the cloud carries it out ends a day from now at the latest.
    pub fn request_came_back(
        &mut self,
        id: &str,
        op_id: &str,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        self.came_back::<AskedMove>(id, Some(op_id), now)?;
        self.came_back::<AskedUpload>(id, Some(op_id), now)?;
        self.came_back::<AskedRemoval>(id, Some(op_id), now)
    }

    /// The same for each upload that was out when the daemon stopped. Asked at the
    /// start, before any job runs. The provider hears of a move and of a removal first
    /// ([`Self::moves_that_a_stop_cut_off`], [`Self::removals_that_a_stop_cut_off`]).
    pub fn uploads_came_back_at_a_start(&mut self, now: SystemTime) -> Result<(), StateDbError> {
        for (_, record) in self.entries_before::<AskedUpload>(None)? {
            if let Some(record) = record {
                self.came_back::<AskedUpload>(&record.id, None, now)?;
            }
        }
        Ok(())
    }

    /// The request `op_id` for the object `id`, or each one that is out, is out no
    /// more.
    fn came_back<R: Request>(
        &mut self,
        id: &str,
        op_id: Option<&str>,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let Some((mut record, _)) = self.entry_on_record::<R>(id)? else {
            return Ok(());
        };
        let at_ms = system_time_to_millis(now)?;
        let mut any = false;
        record.requests.retain_mut(|sent| {
            if !sent.is_out || op_id.is_some_and(|op_id| op_id != sent.request.op_id()) {
                return true;
            }
            (sent.is_out, sent.at_ms, any) = (false, at_ms, true);
            sent.request.comes_back()
        });
        match any {
            true => self.write_on_record(&record, now),
            false => Ok(()),
        }
    }

    /// Records that this device asks to write into the cloud object `id` by the
    /// upload `op_id`, which sends the content with the hash `content_hash` over the one
    /// with the hash `base_hash`.
    pub fn record_upload_asked(
        &mut self,
        id: &str,
        op_id: &str,
        base_hash: &str,
        content_hash: &str,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let asked = AskedUpload {
            op_id: op_id.to_string(),
            base_hash: Some(base_hash.to_string()),
            content_hash: content_hash.to_string(),
            landed_elsewhere: None,
            saved_at: None,
            back_from: None,
            sent_after_ms: system_time_to_millis(now)?,
        };
        self.put_on_record(id, asked, now)
    }

    /// The upload `op_id` into the cloud object `id`, when nobody knows its outcome.
    /// The object can get its content at any moment then, also after a newer upload.
    /// One that landed under another name has the answer too, with no `content_hash`.
    pub fn upload_asked(&self, id: &str, op_id: &str) -> Result<Option<AskedUpload>, StateDbError> {
        let asked = self.on_record::<AskedUpload>(id)?;
        let uploads = asked.into_iter().flat_map(|asked| asked.requests);
        let uploads = uploads.map(|sent| sent.request);
        Ok(uploads.into_iter().find(|asked| asked.op_id == op_id))
    }

    /// The upload `op_id` and the cloud object that it asked to write into, when nobody
    /// knows its outcome, or when it landed there under another name. An upload that makes
    /// a new object is not on record here.
    pub fn upload_asked_anywhere(
        &self,
        op_id: &str,
    ) -> Result<Option<(String, AskedUpload)>, StateDbError> {
        let entries = self.entries_before::<AskedUpload>(None)?;
        let asked = entries.into_iter().filter_map(|(_, asked)| asked);
        let mut asked = asked.flat_map(|on| {
            let requests = on.requests.into_iter().map(|sent| sent.request);
            requests.map(move |upload| (on.id.clone(), upload))
        });
        Ok(asked.find(|(_, upload)| upload.op_id == op_id))
    }

    /// Whether the upload `op_id` asked to write into another cloud object than `id`, and
    /// nobody knows its outcome.
    pub fn upload_went_into_another(&self, op_id: &str, id: &str) -> Result<bool, StateDbError> {
        let asked = self.upload_asked_anywhere(op_id)?;
        Ok(asked.is_some_and(|(asked, _)| asked != id))
    }

    /// The last upload with no known outcome that sent the content with the hash
    /// `content_hash` into the cloud object `id`.
    pub fn upload_asked_that_sent(
        &self,
        id: &str,
        content_hash: &str,
    ) -> Result<Option<AskedUpload>, StateDbError> {
        let asked = self.on_record::<AskedUpload>(id)?;
        let uploads = asked.into_iter().flat_map(|asked| asked.requests);
        let uploads = uploads.map(|sent| sent.request);
        Ok(uploads
            .into_iter()
            .find(|asked| asked.content_hash == content_hash))
    }

    /// Whether an upload of another text than the one of `row` asked to write into its
    /// object, and nobody knows the outcome. The same when the text of `row` landed there
    /// under another name ([`Self::keep_upload_that_left_its_name`]).
    pub(crate) fn another_text_is_asked(&self, row: &SyncIndexEntry) -> Result<bool, StateDbError> {
        let Some(id) = row.remote_id.as_deref() else {
            return Ok(false);
        };
        let asked = self.on_record::<AskedUpload>(id)?;
        Ok(asked.is_some_and(|asked| {
            (asked.requests.iter()).any(|sent| match &sent.request.landed_elsewhere {
                Some(landed) => *landed == row.content_hash,
                None => sent.request.content_hash != row.content_hash,
            })
        }))
    }

    /// Whether any upload has a record ([`Self::upload_asked`]).
    pub fn any_upload_asked(&self) -> Result<bool, StateDbError> {
        self.any_on_record::<AskedUpload>()
    }

    /// The op-id of each upload that has a record ([`Self::upload_asked`]).
    pub fn uploads_asked(&self) -> Result<Vec<String>, StateDbError> {
        let entries = self.entries_before::<AskedUpload>(None)?.into_iter();
        let requests = entries
            .flat_map(|(_, record)| record)
            .flat_map(|on| on.requests)
            .filter(|sent| sent.request.landed_elsewhere.is_none());
        Ok(requests.map(|sent| sent.request.op_id).collect())
    }

    /// A listing that was asked for at `listed_at` shows the cloud object `id` with
    /// the content of its row, so no late upload is in it. The cloud makes no upload
    /// that is a day older than that, so the record of such uploads ends.
    pub fn end_uploads_that_are_not_in(
        &mut self,
        id: &str,
        listed_at: SystemTime,
    ) -> Result<(), StateDbError> {
        match self.entry_on_record::<AskedUpload>(id)? {
            Some((record, at)) => self.end_the_old(record, at, listed_at),
            None => Ok(()),
        }
    }

    /// The outcome of the upload `op_id` into the cloud object `id` is known. An
    /// earlier one, whose answer was lost, stays on record.
    pub fn end_upload_asked(&mut self, id: &str, op_id: &str) -> Result<(), StateDbError> {
        self.end_on_record::<AskedUpload>(id, op_id)
    }

    /// The upload `op_id` of the file at `saved_at` landed in the cloud object `id` at
    /// `now`, and the object had another name by then. That can be the new name of the
    /// file, or the backup of a program that goes some seconds later, and the save with it.
    /// So the upload stays on record with what it brought. Nothing of it can land late, and
    /// it ends as the others.
    pub fn keep_upload_that_left_its_name(
        &mut self,
        id: &str,
        op_id: &str,
        saved_at: &Path,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let Some((mut record, _)) = self.entry_on_record::<AskedUpload>(id)? else {
            return Ok(());
        };
        let its_own = |(_, sent): &(usize, &mut Sent<AskedUpload>)| sent.request.op_id == op_id;
        if let Some((later_ones, sent)) = record.requests.iter_mut().enumerate().find(its_own) {
            (sent.at_ms, sent.is_out) = (system_time_to_millis(now)?, false);
            sent.request.landed_elsewhere = Some(std::mem::take(&mut sent.request.content_hash));
            // A later upload into the object can have brought another text.
            sent.request.saved_at = match later_ones {
                0 => Some(path_to_text(saved_at)?),
                _ => None,
            };
        }
        self.write_with_its_paths(record, now)
    }

    /// Where the user saved the text of `row`, when that text landed in its object under
    /// another name. A later upload into the object ends that ([`Request::is_followed`]).
    pub(crate) fn where_it_was_saved(
        &self,
        row: &SyncIndexEntry,
    ) -> Result<Option<PathBuf>, StateDbError> {
        let Some(id) = row.remote_id.as_deref() else {
            return Ok(None);
        };
        let asked = self.on_record::<AskedUpload>(id)?;
        let uploads = asked.into_iter().flat_map(|asked| asked.requests);
        let mut uploads = uploads.map(|sent| sent.request);
        let landed = uploads.find(|sent| sent.landed_elsewhere.as_ref() == Some(&row.content_hash));
        Ok(landed.and_then(|sent| sent.saved_at).map(path_from_text))
    }

    /// The object `id` went, and the file at `path` goes up again with the save that landed
    /// there ([`Self::keep_upload_that_left_its_name`]).
    pub(crate) fn note_that_a_save_comes_back(
        &mut self,
        id: &str,
        path: &Path,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let Some((mut record, _)) = self.entry_on_record::<AskedUpload>(id)? else {
            return Ok(());
        };
        let path = path_to_text(path)?;
        let with_a_place = |sent: &&mut Sent<AskedUpload>| {
            (sent.request.saved_at.as_ref()).is_some_and(|saved_at| *saved_at != path)
        };
        let Some(sent) = record.requests.iter_mut().find(with_a_place) else {
            return Ok(());
        };
        sent.request.back_from = Some(path.clone());
        self.write_with_its_paths(record, now)
    }

    /// Where the user saved the content with the hash `content_hash`, when the file at `path`
    /// goes up again with it ([`Self::note_that_a_save_comes_back`]). The answer comes one
    /// time.
    pub(crate) fn take_where_it_was_saved(
        &mut self,
        path: &Path,
        content_hash: &str,
        now: SystemTime,
    ) -> Result<Option<PathBuf>, StateDbError> {
        let path = path_to_text(path)?;
        for (_, record) in self.entries_before::<AskedUpload>(None)? {
            let Some(mut record) = record else { continue };
            let comes_from_there =
                |sent: &&mut Sent<AskedUpload>| sent.request.back_from.as_ref() == Some(&path);
            let Some(sent) = record.requests.iter_mut().find(comes_from_there) else {
                continue;
            };
            let is_the_save = sent.request.landed_elsewhere.as_deref() == Some(content_hash);
            let saved_at = sent.request.saved_at.clone().filter(|_| is_the_save);
            sent.request.forget_the_paths();
            self.write_on_record(&record, now)?;
            return Ok(saved_at.map(path_from_text));
        }
        Ok(None)
    }

    /// An entry has a longest length. One whose paths do not fit goes without them: the file
    /// comes back under the name that it has.
    fn write_with_its_paths(
        &mut self,
        mut record: OnRecord<AskedUpload>,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let length = serde_json::to_string(&record).map_or(0, |value| value.len());
        if length > constants::state::MAX_STATE_VALUE_LENGTH {
            for sent in &mut record.requests {
                sent.request.forget_the_paths();
            }
        }
        self.write_on_record(&record, now)
    }

    /// Puts a request for the cloud object `id` on record, before it goes out. The
    /// earlier ones of its kind stay, up to a few. An entry goes when it is old, no
    /// row names its object, and no file needs it: no file here can lose the object.
    fn put_on_record<R: Request>(
        &mut self,
        id: &str,
        request: R,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let mut requests = vec![Sent {
            request,
            at_ms: system_time_to_millis(now)?,
            is_out: true,
        }];
        if let Some(mut earlier) = self.on_record::<R>(id)? {
            (earlier.requests.iter_mut()).for_each(|sent| sent.request.is_followed());
            requests.extend(earlier.requests);
        }
        requests.truncate(R::PER_OBJECT);
        let kept = Duration::from_millis(constants::state::REQUEST_WITH_NO_ROW_KEPT_MILLIS);
        let old = now.checked_sub(kept).unwrap_or(SystemTime::UNIX_EPOCH);
        for (key, record) in self.entries_before::<R>(Some(old.max(SystemTime::UNIX_EPOCH)))? {
            let is_needed = match record {
                Some(record) => {
                    self.path_of_remote_id(&record.id)?.is_some()
                        || self.a_file_needs(&record, None)?
                }
                None => false,
            };
            if !is_needed {
                self.delete_state(&key)?;
            }
        }
        let id = id.to_string();
        self.write_on_record(&OnRecord { id, requests }, now)
    }

    /// The requests of one kind for the cloud object `id` whose outcome nobody
    /// knows. A value that does not read as a record is none.
    fn on_record<R: Request>(&self, id: &str) -> Result<Option<OnRecord<R>>, StateDbError> {
        Ok(self.entry_on_record(id)?.map(|(record, _)| record))
    }

    fn entry_on_record<R: Request>(
        &self,
        id: &str,
    ) -> Result<Option<(OnRecord<R>, SystemTime)>, StateDbError> {
        let key = constants::state::request_on_record_key(R::KEY_PREFIX, id);
        Ok(self.state(&key)?.and_then(|entry| {
            let record = serde_json::from_str::<OnRecord<R>>(&entry.value).ok()?;
            // Two ids can share a key.
            (record.id == id).then_some((record, entry.updated_at))
        }))
    }

    /// The outcome of the request `op_id` for the cloud object `id` is known. An
    /// earlier one, whose answer was lost, stays on record, and so does the time of
    /// the entry.
    fn end_on_record<R: Request>(&mut self, id: &str, op_id: &str) -> Result<(), StateDbError> {
        let Some((mut record, at)) = self.entry_on_record::<R>(id)? else {
            return Ok(());
        };
        if record.has_the_tag(op_id) {
            (record.requests).retain(|sent| sent.request.op_id() != op_id);
            self.write_on_record(&record, at)?;
        }
        Ok(())
    }

    fn forget_on_record<R: Request>(&mut self, id: &str) -> Result<(), StateDbError> {
        self.delete_state(&constants::state::request_on_record_key(R::KEY_PREFIX, id))?;
        Ok(())
    }

    fn write_on_record<R: Request>(
        &mut self,
        record: &OnRecord<R>,
        at: SystemTime,
    ) -> Result<(), StateDbError> {
        if record.requests.is_empty() {
            return self.forget_on_record::<R>(&record.id);
        }
        let key = constants::state::request_on_record_key(R::KEY_PREFIX, &record.id);
        let value = serde_json::to_string(record).expect("a record serializes");
        self.set_state(&key, &value, at)?;
        Ok(())
    }

    fn any_on_record<R: Request>(&self) -> Result<bool, StateDbError> {
        Ok(self
            .connection
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM state_entries WHERE key >= ?1 AND key < ?2)",
            )?
            .query_row(
                params![R::KEY_PREFIX, key_after_prefix(R::KEY_PREFIX)],
                |row| row.get(0),
            )?)
    }

    /// The entries of a kind, or those that were written before `before`: the key, and the
    /// record when the value reads as one. There are only as many as requests that got
    /// no answer in the last days.
    fn entries_before<R: Request>(
        &self,
        before: Option<SystemTime>,
    ) -> Result<Vec<Entry<R>>, StateDbError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT key, value FROM state_entries
             WHERE key >= ?1 AND key < ?2 AND updated_at_ms < ?3",
        )?;
        let before = before.map_or(Ok(i64::MAX), system_time_to_millis)?;
        let range = params![R::KEY_PREFIX, key_after_prefix(R::KEY_PREFIX), before];
        let rows = statement.query_map(range, |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut entries = Vec::new();
        for row in rows {
            let (key, value) = row?;
            entries.push((key, serde_json::from_str(&value).ok()));
        }
        Ok(entries)
    }

    fn enqueue_intent_with_available_at(
        &mut self,
        path: &Path,
        kind: PendingIntentKind,
        enqueued_at: SystemTime,
        available_at: SystemTime,
    ) -> Result<DurableIntentRecord, StateDbError> {
        let id = insert_intent(
            &self.connection,
            path,
            kind,
            enqueued_at,
            available_at,
            crate::safeguards::IntentSource::Fresh,
        )?;
        self.tally.came(id, kind, path, true);
        if kind == PendingIntentKind::ReconcileSubtree {
            self.scans_asked_for.insert(path.to_path_buf());
        }
        self.intent_record(id)?
            .ok_or(StateDbError::MissingIntentRecord(id))
    }

    /// Enqueues a batch of intents in one transaction, coalescing each
    /// against an existing **pending** row of the same path that does the
    /// same work ([`same_kind_of_work`]):
    /// a path that is already queued (including one waiting out a retry
    /// backoff) does not grow a duplicate row. Leased rows do not
    /// coalesce: work already in flight may have read stale content, so
    /// a fresh pending row is the correct "run again after" signal. When
    /// that work ends with no result, the two rows become one
    /// ([`take_in_what_was_asked_meanwhile`]).
    ///
    /// `source` sets the durable lease priority: reconcile-walk backlog
    /// ranks below fresh work. Coalescing keeps the better (lower) rank,
    /// so a fresh edit landing on a path already queued by a reconcile
    /// promotes that row out of the backlog class instead of inheriting
    /// its starvation.
    ///
    /// Returns the number of rows actually inserted.
    pub fn enqueue_intents_coalesced(
        &mut self,
        intents: &[(PathBuf, PendingIntentKind, SystemTime)],
        source: crate::safeguards::IntentSource,
    ) -> Result<usize, StateDbError> {
        self.enqueue_intents_coalesced_with(intents, source, Approval::None)
    }

    /// Like [`Self::enqueue_intents_coalesced`], with the approval set
    /// on every row it inserts: the intent carries out a decision the
    /// user made (the merge after a root answer, the side of a clash
    /// the user chose to remove). A pending row that the intent joins
    /// takes the approval too, when it is the higher one: an approval
    /// is added to a row, never taken from it. Without that, the answer
    /// would run as the work that waited before it, which no answer
    /// approved.
    pub fn enqueue_intents_coalesced_with(
        &mut self,
        intents: &[(PathBuf, PendingIntentKind, SystemTime)],
        source: crate::safeguards::IntentSource,
        approval: Approval,
    ) -> Result<usize, StateDbError> {
        if intents.is_empty() {
            return Ok(0);
        }

        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let mut inserted = 0usize;
        for (path, kind, observed_at) in intents {
            if *kind == PendingIntentKind::ReconcileSubtree {
                self.scans_asked_for.insert(path.clone());
            }
            let path_text = path_to_text(path)?;
            let existing_pending = transaction
                .prepare_cached(&format!(
                    "SELECT id, priority_rank, kind = ?2 FROM queue_intents
                     WHERE path_text = ?1 AND {} AND state = ?3
                     LIMIT 1",
                    same_kind_of_work("?2", "kind")
                ))?
                .query_row(
                    params![path_text, intent_kind_label(*kind), STATE_PENDING],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, bool>(2)?,
                        ))
                    },
                )
                .optional()?;
            // A scan that asks for the path finds the file as it is now:
            // a transfer that waits for its file is worth one more try.
            wake_waits_for_a_quiet_file(&transaction, &path_text, *observed_at)?;
            // A download whose write found no room has a wait that no
            // read of the room ends, and so has an upload that the cloud
            // had no room for: a scan or an event of the path does. The
            // file may be a smaller one now.
            for prefix in [
                constants::engine::DEVICE_FULL_WRITE_WAIT_PREFIX,
                constants::engine::CLOUD_FULL_WAIT_PREFIX,
                constants::conflict::OLDER_VERSION_WAIT_REASON,
            ] {
                wake_waits_with_prefix(&transaction, &path_text, *observed_at, prefix)?;
            }
            if let Some((existing_id, existing_rank, is_the_kind)) = existing_pending {
                self.tally.came(existing_id, *kind, path, false);
                if *kind == PendingIntentKind::ReconcileSubtree {
                    self.scans_asked_again.insert(path.clone());
                }
                if source == crate::safeguards::IntentSource::Fresh {
                    wake_retries_of(&transaction, &path_text, *observed_at)?;
                    if !is_the_kind {
                        wake_an_upload_of_a_save(&transaction, existing_id, *observed_at)?;
                    }
                }
                let new_rank = i64::from(crate::safeguards::durable_intent_priority_rank(
                    path, *kind, source,
                ));
                if new_rank < existing_rank {
                    transaction.execute(
                        "UPDATE queue_intents SET priority_rank = ? WHERE id = ?",
                        params![new_rank, existing_id],
                    )?;
                }
                if approval != Approval::None {
                    transaction.execute(
                        "UPDATE queue_intents SET approved = MAX(approved, ?) WHERE id = ?",
                        params![approval.stored(), existing_id],
                    )?;
                }
                continue;
            }
            if source == crate::safeguards::IntentSource::Fresh {
                wake_retries_of(&transaction, &path_text, *observed_at)?;
            }
            // A scan that is in the middle of a step began before this request.
            let scan = PendingIntentKind::ReconcileSubtree;
            let runs = "SELECT 1 FROM queue_intents
                 WHERE path_text = ?1 AND kind = ?2 AND state = ?3";
            if *kind == scan
                && (transaction.prepare_cached(runs)?).exists(params![
                    path_text,
                    intent_kind_label(scan),
                    STATE_LEASED
                ])?
            {
                self.scans_asked_again.insert(path.clone());
            }
            let id = insert_intent(
                &transaction,
                path,
                *kind,
                *observed_at,
                *observed_at,
                source,
            )?;
            self.tally.came(id, *kind, path, true);
            if approval != Approval::None {
                transaction.execute(
                    "UPDATE queue_intents SET approved = ? WHERE id = ?",
                    params![approval.stored(), id],
                )?;
            }
            inserted += 1;
        }
        transaction.commit()?;
        Ok(inserted)
    }
}

/// A synced file that a cloud object can be the moved copy of
/// ([`DurableStateDb::move_candidates`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MoveCandidate {
    pub entry: SyncIndexEntry,
    pub chosen_by: MoveCandidateBy,
}

/// What puts a move candidate before the others.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MoveCandidateBy {
    /// Its row holds the id of the cloud object.
    Id,
    /// Its path waits for a removal from the cloud: the other half of
    /// a rename.
    QueuedCloudRemoval,
    /// Neither, and its file has the name of the new object: a folder
    /// that got another name keeps the names of its files.
    SameName,
    /// None of these: the order in which the rows were first written.
    OrderOfWriting,
}

impl MoveCandidateBy {
    /// Its name in the log.
    pub fn label(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::QueuedCloudRemoval => "queued-cloud-removal",
            Self::SameName => "same-name",
            Self::OrderOfWriting => "order-of-writing",
        }
    }
}

/// The rows that [`DurableStateDb::mark_hidden_rows`] marks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HiddenRows {
    /// The row of the path, which is the row of a file.
    At,
    /// The rows of the files under the path.
    Under,
    AtAndUnder,
}

/// What keeps a file of this device out of sight.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HiddenBy {
    /// The user leaves the file out of sync: for the sync it does not
    /// exist, on either side.
    IgnoreRule,
    /// A disk that is mounted over it. Nobody chose to leave the file
    /// out, and the disk hides nothing of what the cloud did.
    MountedDisk,
}

/// Per-path last-synced state. One row per path that has
/// completed a transfer in either direction; the conflict machinery
/// compares current local/remote state against it to distinguish
/// "unchanged since last sync" from "concurrently modified".
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncIndexEntry {
    pub path: PathBuf,
    pub content_hash: String,
    pub size_bytes: u64,
    /// Local mtime at the moment the transfer completed; the cheap
    /// pre-filter for local-divergence checks (rsync-style quick check).
    pub local_modified_at: Option<SystemTime>,
    /// The number of the file with that time ([`LocalVersion::number`]). It
    /// can stay when a report took the time off the row. `None` when the row
    /// has none yet, and on a volume that keeps no numbers: it says nothing
    /// then.
    pub local_number: Option<u64>,
    /// The time of the last change of that file ([`LocalVersion::changed_at`]).
    /// `None` like the number: the row has none yet, or the volume keeps none.
    pub local_changed_at: Option<SystemTime>,
    /// Whether a transfer or a comparison gave the row that time
    /// ([`DurableStateDb::note_as_not_compared`]). `false` for a row with no time.
    pub was_compared: bool,
    /// The remote object's mtime as the provider reported it when the
    /// transfer completed; the same quick check for the cloud side.
    pub remote_modified_at: Option<SystemTime>,
    pub last_op_id: String,
    pub updated_at: SystemTime,
    /// The id that the provider has for the cloud object of this file,
    /// when the provider has ids. It stays with the object when the
    /// object gets another name or place, so it says which synced file
    /// a cloud entry under another path is.
    pub remote_id: Option<String>,
}

/// What the queue says of the downloads that wait for room on this
/// device.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeviceRoomWait {
    pub message: String,
    /// The trash gives each of them its room once the other downloads
    /// end, so the user has nothing to do.
    pub trash_gives_later: bool,
}

/// A request of this device for one cloud object. Its answer can be lost, and the
/// cloud can have carried it out, or carry it out later.
pub trait Request: serde::Serialize + serde::de::DeserializeOwned {
    /// The entries of this kind in `state_entries`.
    const KEY_PREFIX: &'static str;
    /// How many requests for one object an entry keeps.
    const PER_OBJECT: usize = constants::state::REQUESTS_ON_RECORD_PER_OBJECT;

    fn op_id(&self) -> &str;

    /// The paths of the files that the request names. An entry stays while something
    /// waits at one of them.
    fn paths(&self) -> Vec<&str> {
        Vec::new()
    }

    /// The job of the request ended, and nobody heard the outcome. The request drops
    /// what only one that is out needs. Whether the rest stays on record.
    fn comes_back(&mut self) -> bool {
        true
    }

    /// Another request for the object goes on record. This one drops what only the last
    /// one needs.
    fn is_followed(&mut self) {}
}

/// The key of an entry, and its record when the value reads as one.
type Entry<R> = (String, Option<OnRecord<R>>);

/// The requests of one kind for one cloud object whose outcome nobody knows, and the
/// uploads that landed in it after it got another name.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OnRecord<R> {
    id: String,
    /// Newest first.
    requests: Vec<Sent<R>>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
struct Sent<R> {
    #[serde(flatten)]
    request: R,
    /// When it was put on record, and after that when its job ended.
    at_ms: i64,
    /// Its job did not end yet, so the request can still go out. The device can sleep
    /// for some days in that time. Only the word that it is out is written: an entry
    /// has a longest length, and it must not grow when the request comes back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    is_out: bool,
}

impl<R: Request> OnRecord<R> {
    /// Whether one of the requests has the tag `op_id`.
    pub fn has_the_tag(&self, op_id: &str) -> bool {
        (self.requests.iter()).any(|sent| sent.request.op_id() == op_id)
    }
}

/// The moves by which this device asked for one cloud object.
pub type MoveAsked = OnRecord<AskedMove>;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AskedMove {
    op_id: String,
    /// The path of the file that had the object.
    from: String,
    /// The path of the file that asked for it.
    to: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    is_folder: bool,
    /// The move was in the cloud folder that the profile had before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    is_elsewhere: bool,
}

impl AskedMove {
    fn keeps_a_file_of_another_folder(&mut self) -> bool {
        self.is_elsewhere = true;
        !self.is_folder
    }
}

/// A move that was out when the daemon stopped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MoveCutOff {
    /// The cloud object.
    pub id: String,
    pub op_id: String,
    pub from: PathBuf,
    pub to: PathBuf,
}

impl Request for AskedMove {
    const KEY_PREFIX: &'static str = constants::state::MOVE_ASKED_KEY_PREFIX;

    fn op_id(&self) -> &str {
        &self.op_id
    }

    fn paths(&self) -> Vec<&str> {
        vec![&self.from, &self.to]
    }

    /// The provider has a record of its own by now, and this one keeps a file here.
    fn comes_back(&mut self) -> bool {
        !self.is_folder
    }
}

impl MoveAsked {
    /// The path of the file that had the object when the move `op_id` went out.
    pub fn taken_from(&self, op_id: &str) -> Option<&Path> {
        let mut moves = self.requests.iter().map(|sent| &sent.request);
        let tried = moves.find(|tried| tried.op_id == op_id)?;
        Some(Path::new(&tried.from))
    }

    /// Whether a move asked for another file than the one at `path`.
    pub fn is_for_another_file_than(&self, path: &Path) -> bool {
        path_to_text(path).map_or(true, |path| {
            (self.requests.iter()).any(|sent| sent.request.to != path)
        })
    }
}

/// What this device saw of a cloud object when it asked for the removal.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SeenObject {
    /// The sync path in the cloud.
    pub path: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_folder: bool,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
}

#[cfg(test)]
impl SeenObject {
    pub(crate) fn file(path: &str) -> Self {
        Self {
            path: path.to_string(),
            is_folder: false,
            size: 3,
            content_hash: Some("a hash".to_string()),
        }
    }
}

impl From<&vapor_providers::RemoteEntry> for SeenObject {
    fn from(seen: &vapor_providers::RemoteEntry) -> Self {
        Self {
            path: seen.path.as_str().to_string(),
            is_folder: seen.kind == vapor_providers::RemoteEntryKind::Directory,
            size: seen.size_bytes,
            content_hash: seen.content_hash.clone(),
        }
    }
}

/// A request to remove a cloud object.
#[derive(serde::Serialize, serde::Deserialize)]
struct AskedRemoval {
    op_id: String,
    /// Kept while the request is out. The record that the provider keeps of a removal
    /// is on the disk only a tick after the request, and a crash can come before that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen: Option<SeenObject>,
}

impl Request for AskedRemoval {
    const KEY_PREFIX: &'static str = constants::state::REMOVAL_ASKED_KEY_PREFIX;

    fn op_id(&self) -> &str {
        &self.op_id
    }

    /// The provider has a record of its own by now. This one keeps a file here, and no
    /// folder needs that: a folder goes when nothing is left in it.
    fn comes_back(&mut self) -> bool {
        self.keeps_a_file_without_its_look()
    }
}

impl AskedRemoval {
    /// Drops what was seen of the object. Whether the rest can keep a file here.
    fn keeps_a_file_without_its_look(&mut self) -> bool {
        self.seen.take().is_none_or(|seen| !seen.is_folder)
    }
}

/// An upload that writes into a cloud object.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AskedUpload {
    op_id: String,
    /// The hash of the content that it goes over. The row can hold an older one: an
    /// upload also goes over an earlier one whose outcome no row holds. Only the last
    /// upload into an object has it, because an entry has a longest length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_hash: Option<String>,
    /// The hash of the content that it sends.
    #[serde(rename = "sent")]
    pub content_hash: String,
    /// The same, once it landed in the object under another name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    landed_elsewhere: Option<String>,
    /// The path at which the user saved what landed elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_at: Option<String>,
    /// The path from which the file with it goes up again, because its object went.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    back_from: Option<String>,
    sent_after_ms: i64,
}

impl Request for AskedUpload {
    const KEY_PREFIX: &'static str = constants::state::UPLOAD_ASKED_KEY_PREFIX;
    const PER_OBJECT: usize = constants::state::UPLOADS_ON_RECORD_PER_OBJECT;

    fn op_id(&self) -> &str {
        &self.op_id
    }

    fn is_followed(&mut self) {
        self.base_hash = None;
        self.forget_the_paths();
    }
}

impl AskedUpload {
    /// Whether it held one.
    fn forget_the_paths(&mut self) -> bool {
        self.saved_at.take().is_some() | self.back_from.take().is_some()
    }

    /// The upload left after this moment.
    pub fn sent_after(&self) -> Option<SystemTime> {
        millis_to_system_time(self.sent_after_ms).ok()
    }
}

/// The uploads that this install sent for one path and whose outcome no
/// index row records yet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UploadRecord {
    /// Newest first: the op-id of each upload and the content hash of
    /// what it sent.
    pub uploads: Vec<(String, String)>,
    /// The content hash of each upload that landed in a folder which left the cloud after
    /// that ([`DurableStateDb::keep_what_an_upload_sent`]).
    pub landed: Vec<String>,
    /// When the last of them was recorded.
    pub recorded_at: SystemTime,
    /// When each upload was recorded, in the order of `uploads`.
    recorded_times: Vec<SystemTime>,
}

impl UploadRecord {
    fn from_stored(
        uploads: Vec<(&str, &str, i64)>,
        recorded_at: SystemTime,
    ) -> Result<Self, StateDbError> {
        let mut record = Self {
            uploads: Vec::with_capacity(uploads.len()),
            landed: Vec::new(),
            recorded_at,
            recorded_times: Vec::with_capacity(uploads.len()),
        };
        for (op_id, hash, at_ms) in uploads {
            if op_id.is_empty() {
                record.landed.push(hash.to_string());
                continue;
            }
            record.uploads.push((op_id.to_string(), hash.to_string()));
            record.recorded_times.push(millis_to_system_time(at_ms)?);
        }
        Ok(record)
    }

    /// When the upload `op_id` was recorded: it left after that time.
    /// The tick that records an upload is saved before it leaves.
    pub fn left_after(&self, op_id: &str) -> Option<SystemTime> {
        self.uploads
            .iter()
            .position(|(recorded, _)| recorded == op_id)
            .and_then(|index| self.recorded_times.get(index).copied())
    }
}

/// A name of this device that still has to go to the cloud as one move
/// of the cloud object: both sides gave the entry another name or
/// place, or the cloud gave it one that this profile does not keep.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NameCarry {
    /// The path on this device. The cloud object gets it.
    pub new: PathBuf,
    /// The path that the sync index holds the rows of the entry under.
    pub rows_at: PathBuf,
    /// The local path that mirrors the place of the cloud object now.
    pub cloud_at: PathBuf,
}

impl SyncIndexEntry {
    /// rsync-style quick check: the local file still has the size and
    /// the mtime the index recorded at the last transfer, so its content
    /// has not been touched since. Mtimes compare at the millisecond the
    /// index stores; a filesystem mtime carries nanoseconds, and a plain
    /// equality on the raw value never matched, which silently turned
    /// every quick check into a full hash. An index row without an mtime
    /// never matches, so the caller falls through to hashing.
    ///
    /// Another file with the same size and time does not match either, and
    /// neither does the same file after something changed it. Only its number
    /// and the time of its last change tell it, and only its content says
    /// whether it changed anything.
    pub fn is_the_version(&self, size_bytes: u64, version: Option<LocalVersion>) -> bool {
        self.has_the_size_and_the_time(size_bytes, version)
            && !self.is_of_another_file(version)
            && !self.was_changed_since(version)
    }

    /// [`Self::is_the_version`] for a look at a file.
    pub fn is_the_file(&self, metadata: &std::fs::Metadata) -> bool {
        self.is_the_version(metadata.len(), LocalVersion::of(metadata))
    }

    /// Whether nothing touched the file since it synced: not its content, not its
    /// name, not its mode. Only the time of its last change says that, which no
    /// program can set back. `false` where the volume keeps none, and where nobody
    /// compared the file since its row took that time.
    pub fn is_untouched(&self, metadata: &std::fs::Metadata) -> bool {
        let version = LocalVersion::of(metadata);
        self.is_the_version(metadata.len(), version)
            && self.has_the_number_of(version)
            && self.was_compared
            && self.local_changed_at == version.and_then(|version| version.changed_at)
    }

    /// Whether the file is the one of this row, with its size and its time.
    /// Something can have changed it since: a file that got another name says
    /// here which one it is, and [`Self::is_the_file`] whether its content needs
    /// a look.
    pub fn is_the_same_file(&self, size_bytes: u64, version: Option<LocalVersion>) -> bool {
        self.has_the_size_and_the_time(size_bytes, version) && !self.is_of_another_file(version)
    }

    /// Whether this is the row of the file by its number alone. Something can have
    /// changed the file since, or a report of that took the time off the row
    /// ([`DurableStateDb::compare_the_content_of`]). The number says nothing about the
    /// content, so only a caller that compared it asks here.
    pub fn has_the_number_of(&self, version: Option<LocalVersion>) -> bool {
        self.local_number.is_some()
            && self.local_number == version.and_then(|version| version.number)
    }

    /// Whether only its content says if the file is as it was synced. It has the
    /// size and the time of this row, and it is another file, or something
    /// changed it since.
    pub fn only_the_content_tells(&self, size_bytes: u64, version: Option<LocalVersion>) -> bool {
        self.has_the_size_and_the_time(size_bytes, version)
            && (self.is_of_another_file(version) || self.was_changed_since(version))
    }

    pub(crate) fn has_the_size_and_the_time(
        &self,
        size_bytes: u64,
        version: Option<LocalVersion>,
    ) -> bool {
        is_the_same_version(
            self.local_modified_at,
            self.size_bytes,
            size_bytes,
            version.map(|version| version.modified_at),
        )
    }

    fn is_of_another_file(&self, version: Option<LocalVersion>) -> bool {
        let number = version.and_then(|version| version.number);
        self.local_number
            .zip(number)
            .is_some_and(|(known, found)| known != found)
    }

    fn was_changed_since(&self, version: Option<LocalVersion>) -> bool {
        let changed_at = version.and_then(|version| version.changed_at);
        self.local_changed_at
            .zip(changed_at)
            .is_some_and(|(known, found)| known != found)
    }

    /// [`Self::is_the_version`] for a test that has no number at hand.
    #[cfg(test)]
    pub fn matches_local(&self, size_bytes: u64, modified_at: Option<SystemTime>) -> bool {
        self.is_the_version(
            size_bytes,
            modified_at.map(|modified_at| LocalVersion {
                modified_at,
                number: None,
                changed_at: None,
            }),
        )
    }

    /// The same quick check against the remote object: its size and
    /// mtime are what the index recorded at the last transfer, so the
    /// cloud copy has not been touched since. An index row without a
    /// remote mtime (written before the provider reported one) never
    /// matches, so the caller falls through to hashing.
    pub fn matches_remote(&self, size_bytes: u64, modified_at: SystemTime) -> bool {
        is_the_same_version(
            self.remote_modified_at,
            self.size_bytes,
            size_bytes,
            Some(modified_at),
        )
    }

    /// Whether another Vapor wrote the cloud object with the tag `op_id`: the
    /// tag is not the one of the object that the row recorded. An object
    /// with no tag says nothing.
    pub fn has_the_tag_of_another_write(&self, op_id: Option<&str>) -> bool {
        op_id.is_some_and(|tag| !tag.is_empty() && tag != self.last_op_id)
    }
}

/// Whether a file with this size and this time is the version that the index
/// holds.
pub(crate) fn is_the_same_version(
    indexed: Option<SystemTime>,
    indexed_size: u64,
    size_bytes: u64,
    modified_at: Option<SystemTime>,
) -> bool {
    let Some(indexed) = indexed else {
        return false;
    };
    let Some(observed) = modified_at else {
        return false;
    };
    indexed_size == size_bytes
        && system_time_to_millis(observed).ok() == system_time_to_millis(indexed).ok()
}

impl DurableStateDb {
    /// The folders whose request for a scan joined a row that waited. The row
    /// can be the one of a scan that paused and goes on from its place, past
    /// the change that the request is about.
    pub(crate) fn take_scans_asked_again(&mut self) -> std::collections::BTreeSet<PathBuf> {
        std::mem::take(&mut self.scans_asked_again)
    }

    /// The folders that a scan was asked for since the last call.
    pub(crate) fn take_scans_asked_for(&mut self) -> std::collections::BTreeSet<PathBuf> {
        std::mem::take(&mut self.scans_asked_for)
    }

    /// The rows that were written or moved since the last call. The row that
    /// the look of an answer writes is none of them: it is no word on a sync.
    pub fn take_rows_written(&mut self) -> Vec<RowsWritten> {
        std::mem::take(&mut self.rows_written)
    }

    /// The entry at `from` is at `to` now, on this device and in the cloud. A list of
    /// the cloud that was asked for before can show it at `from` all the same.
    pub(crate) fn note_a_move(&mut self, from: &Path, to: &Path) {
        let known = crate::provider_jobs::order_ticket();
        self.moves_made.note(from, to, known);
    }

    /// What moved while a question to the cloud was under way.
    pub(crate) fn moves_made(&self) -> &crate::moves_made::MovesMade {
        &self.moves_made
    }

    /// `oldest` is the order ticket of the oldest question to the cloud that is under
    /// way, or none. No answer is older than a move before it.
    pub(crate) fn forget_moves_before(&mut self, oldest: Option<u64>) {
        self.moves_made.forget_before(oldest);
    }

    /// [`Self::record_synced_version`] for a test that has no number at hand.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn set_sync_index(
        &mut self,
        path: &Path,
        content_hash: &str,
        size_bytes: u64,
        local_modified_at: Option<SystemTime>,
        remote_modified_at: Option<SystemTime>,
        last_op_id: &str,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        self.record_synced_version(
            path,
            content_hash,
            size_bytes,
            local_modified_at.map(|modified_at| LocalVersion {
                modified_at,
                number: None,
                changed_at: None,
            }),
            remote_modified_at,
            last_op_id,
            now,
        )
    }

    /// Records that `path` synced with this content. `local` is the version of
    /// the file here that has it, from one look. With none, the next look
    /// reads the file.
    #[allow(clippy::too_many_arguments)]
    pub fn record_synced_version(
        &mut self,
        path: &Path,
        content_hash: &str,
        size_bytes: u64,
        local: Option<LocalVersion>,
        remote_modified_at: Option<SystemTime>,
        last_op_id: &str,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        self.write_sync_index(
            path,
            content_hash,
            size_bytes,
            local,
            remote_modified_at,
            last_op_id,
            now,
        )?;
        self.rows_written
            .push(RowsWritten::File(path.to_path_buf()));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn write_sync_index(
        &mut self,
        path: &Path,
        content_hash: &str,
        size_bytes: u64,
        local: Option<LocalVersion>,
        remote_modified_at: Option<SystemTime>,
        last_op_id: &str,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let local_modified_at_ms = local
            .map(|local| system_time_to_millis(local.modified_at))
            .transpose()?;
        let remote_modified_at_ms = remote_modified_at.map(system_time_to_millis).transpose()?;
        let path_text = path_to_text(path)?;
        if let Some(folder) = path.parent() {
            note_index_folder(&self.connection, folder)?;
        }
        self.connection
            .prepare_cached(
                "INSERT INTO sync_index
                     (path_text, fold_key, content_hash, size_bytes, local_modified_at_ms,
                      local_number, local_changed_at_ns, remote_modified_at_ms, last_op_id,
                      updated_at_ms)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(path_text) DO UPDATE SET
                     content_hash = excluded.content_hash,
                     size_bytes = excluded.size_bytes,
                     local_modified_at_ms = excluded.local_modified_at_ms,
                     local_number = excluded.local_number,
                     local_changed_at_ns = excluded.local_changed_at_ns,
                     remote_modified_at_ms = excluded.remote_modified_at_ms,
                     last_op_id = excluded.last_op_id,
                     updated_at_ms = excluded.updated_at_ms,
                     remote_id = CASE WHEN hidden_by_rule = 2 THEN NULL ELSE remote_id END,
                     displaced_id = NULL,
                     hidden_since_ms = NULL,
                     hidden_by_rule = 0",
            )?
            .execute(params![
                path_text,
                vapor_shared::paths::fold_name(&path_text),
                content_hash,
                i64::try_from(size_bytes).unwrap_or(i64::MAX),
                local_modified_at_ms,
                self.number_to_keep(local),
                self.change_time_to_keep(local),
                remote_modified_at_ms,
                last_op_id,
                system_time_to_millis(now)?
            ])?;
        Ok(())
    }

    /// Records what the cloud object of `path` looks like now, for a row
    /// whose content did not change: the object was touched, or written
    /// again with the same bytes. The content, the local side, and the
    /// time of the last sync stay as they are.
    pub fn set_sync_index_remote_state(
        &mut self,
        path: &Path,
        remote_modified_at: SystemTime,
        last_op_id: &str,
    ) -> Result<(), StateDbError> {
        self.connection.execute(
            "UPDATE sync_index SET remote_modified_at_ms = ?, last_op_id = ?, displaced_id = NULL
             WHERE path_text = ?",
            params![
                system_time_to_millis(remote_modified_at)?,
                last_op_id,
                path_to_text(path)?
            ],
        )?;
        Ok(())
    }

    /// Records the version of the file here at `path`, for a row whose
    /// content did not change: a worker read the bytes of the row in
    /// the file with this version, or the row has no number yet. The rest of
    /// the row stays as it is.
    pub fn set_sync_index_local_version(
        &mut self,
        path: &Path,
        local: LocalVersion,
    ) -> Result<(), StateDbError> {
        self.connection
            .prepare_cached(
                "UPDATE sync_index
                 SET local_modified_at_ms = ?, local_number = ?, local_changed_at_ns = ?
                 WHERE path_text = ?",
            )?
            .execute(params![
                system_time_to_millis(local.modified_at)?,
                self.number_to_keep(Some(local)),
                self.change_time_to_keep(Some(local)),
                path_to_text(path)?
            ])?;
        Ok(())
    }

    /// Takes the row of `path` from one time of the last change of its file to
    /// the next one, after Vapor gave the file another name. A row with another
    /// time than `before` stays as it is: something changed the file before the
    /// rename, and only its content tells what.
    pub(crate) fn note_the_rename_of(
        &mut self,
        path: &Path,
        before: LocalVersion,
        after: LocalVersion,
    ) -> Result<(), StateDbError> {
        if before.changed_at.is_none() || after.changed_at.is_none() {
            return Ok(());
        }
        let [before, after] = [before, after].map(|local| self.change_time_to_keep(Some(local)));
        self.connection
            .prepare_cached(
                "UPDATE sync_index SET local_changed_at_ns =
                     CASE WHEN local_changed_at_ns < 0 THEN -?1 ELSE ?1 END
                 WHERE path_text = ?2 AND ABS(local_changed_at_ns) = ?3",
            )?
            .execute(params![after, path_to_text(path)?, before])?;
        Ok(())
    }

    /// The number of `local` as a row holds it: a signed integer with the same
    /// bits.
    fn number_to_keep(&self, local: Option<LocalVersion>) -> Option<i64> {
        let number = local.filter(|_| self.keeps_file_numbers)?.number?;
        Some(i64::from_ne_bytes(number.to_ne_bytes()))
    }

    /// The time of the last change of `local` as a row holds it, in
    /// nanoseconds: two writes can be less than a millisecond apart. 0 is the time
    /// of no file. It is for a file whose content was not on this disk, so nobody
    /// knows its time: the first look after the content is back finds another one,
    /// and the content decides.
    fn change_time_to_keep(&self, local: Option<LocalVersion>) -> Option<i64> {
        let local = local.filter(|_| self.keeps_change_times)?;
        let Some(changed_at) = local.changed_at else {
            return local.number.map(|_| 0);
        };
        let since = changed_at.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        i64::try_from(since.as_nanos()).ok()
    }

    /// When `file` changed last, by [`vapor_platform::fs_ops::change_time`] where
    /// the volume keeps that time, else by the modification time.
    pub(crate) fn last_change_of(&self, file: &std::fs::Metadata) -> Option<SystemTime> {
        if self.keeps_change_times {
            return vapor_platform::fs_ops::change_time(file);
        }
        file.modified().ok()
    }

    /// Whether `row` can take the number of `local`, which has its size and its
    /// time, and the time of its last change with it: it holds none yet, and the
    /// volume keeps numbers.
    pub fn lacks_the_number_of(&self, row: &SyncIndexEntry, local: Option<LocalVersion>) -> bool {
        row.local_number.is_none() && self.number_to_keep(local).is_some()
    }

    /// Whether the rows hold the number of each file from here on: only on a
    /// volume that keeps them. FAT32 and exFAT make them up at each mount, and
    /// a share has those of its server.
    pub fn keep_the_numbers_of_files(&mut self, keep: bool) {
        self.keeps_file_numbers = keep;
    }

    /// Whether the rows hold the time of the last change of each file from here
    /// on: only on a volume that keeps it with the numbers.
    pub fn keep_the_change_times_of_files(&mut self, keep: bool) {
        self.keeps_change_times = keep;
    }

    /// Notes that the row of `path` took the time of the last change of its file from a
    /// look that did not compare the content. The row holds the time as a negative
    /// number. A scan compares with it as with any other one, and it is no word that
    /// the file is as it synced ([`SyncIndexEntry::is_untouched`]).
    pub(crate) fn note_as_not_compared(&mut self, path: &Path) -> Result<(), StateDbError> {
        self.connection
            .prepare_cached(
                "UPDATE sync_index SET local_changed_at_ns = -ABS(local_changed_at_ns)
                 WHERE path_text = ?",
            )?
            .execute(params![path_to_text(path)?])?;
        Ok(())
    }

    /// Takes the number and the time of the last change off each row. After the
    /// restore of a disk each file has others, and none of them says that
    /// somebody replaced or changed the file.
    pub fn forget_the_numbers_of_files(&mut self) -> Result<usize, StateDbError> {
        Ok(self.connection.execute(
            "UPDATE sync_index SET local_number = NULL, local_changed_at_ns = NULL
             WHERE local_number IS NOT NULL OR local_changed_at_ns IS NOT NULL",
            [],
        )?)
    }

    /// Records what a look at the cloud read of the object at `path`,
    /// as the row that a removal ordered by an answer of the user rests
    /// on: its size, its time, its tag, its id, and its hash only when
    /// the look read one. No file here synced with it, so the row has
    /// no local time.
    #[allow(clippy::too_many_arguments)]
    pub fn set_sync_index_from_a_look(
        &mut self,
        path: &Path,
        size_bytes: u64,
        remote_modified_at: SystemTime,
        content_hash: Option<&str>,
        op_id: Option<&str>,
        remote_id: Option<&str>,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        self.write_sync_index(
            path,
            content_hash.unwrap_or(""),
            size_bytes,
            None,
            Some(remote_modified_at),
            op_id.unwrap_or(""),
            now,
        )?;
        match remote_id {
            Some(remote_id) => self.set_sync_index_remote_id(path, remote_id),
            None => {
                self.connection
                    .prepare_cached("UPDATE sync_index SET remote_id = NULL WHERE path_text = ?")?
                    .execute(params![path_to_text(path)?])?;
                Ok(())
            }
        }
    }

    /// The row of `path`. A row that a scan marked, because it found the name
    /// on neither side, is no row of the path any more
    /// ([`Self::row_that_left_both_sides`]).
    pub fn sync_index(&self, path: &Path) -> Result<Option<SyncIndexEntry>, StateDbError> {
        self.row_at(path, false)
    }

    /// The row of `path` with that mark. Only a search by the id of a cloud
    /// file asks for it.
    pub(crate) fn row_that_left_both_sides(
        &self,
        path: &Path,
    ) -> Result<Option<SyncIndexEntry>, StateDbError> {
        self.row_at(path, true)
    }

    fn row_at(&self, path: &Path, left: bool) -> Result<Option<SyncIndexEntry>, StateDbError> {
        let path_text = path_to_text(path)?;
        let row = self
            .connection
            .prepare_cached(
                "SELECT content_hash, size_bytes, local_modified_at_ms, remote_modified_at_ms, local_number,
                        last_op_id, updated_at_ms, remote_id, local_changed_at_ns
                 FROM sync_index WHERE path_text = ?1 AND (hidden_by_rule = 2) = ?2",
            )?
            .query_row(params![path_text, left], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<i64>>(8)?,
                ))
            })
            .optional()?;
        row.map(
            |(
                content_hash,
                size_bytes,
                local_modified_at_ms,
                remote_modified_at_ms,
                last_op_id,
                updated_at_ms,
                remote_id,
                local_number,
                local_changed_at_ns,
            )| {
                Ok(SyncIndexEntry {
                    path: path.to_path_buf(),
                    content_hash,
                    size_bytes: u64::try_from(size_bytes).unwrap_or(0),
                    local_modified_at: local_modified_at_ms
                        .map(millis_to_system_time)
                        .transpose()?,
                    local_number: local_number.map(number_from_row),
                    local_changed_at: local_changed_at_ns.and_then(change_time_from_row),
                    was_compared: local_changed_at_ns.is_some_and(|since| since > 0),
                    remote_modified_at: remote_modified_at_ms
                        .map(millis_to_system_time)
                        .transpose()?,
                    last_op_id,
                    updated_at: millis_to_system_time(updated_at_ms)?,
                    remote_id,
                })
            },
        )
        .transpose()
    }

    /// The synced paths whose last transfer had this content, at most 16, for
    /// move detection (a file that vanished at one path and appeared at
    /// another with the same bytes). A tree can hold one content many times (a
    /// licence, empty files), so the rows that can be of `file` itself come first: the
    /// one with its number, then the ones with its time. At most `rows_to_read` rows of the
    /// content are read: the query runs on the tick thread.
    pub fn sync_index_by_content(
        &self,
        content_hash: &str,
        size_bytes: u64,
        file: Option<LocalVersion>,
        rows_to_read: usize,
    ) -> Result<Vec<SyncIndexEntry>, StateDbError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text FROM (
                 SELECT rowid AS written, path_text, local_modified_at_ms, local_number
                 FROM sync_index WHERE content_hash = ?1 AND size_bytes = ?2 LIMIT ?5)
             ORDER BY local_number IS NOT ?4, local_modified_at_ms IS NOT ?3, written
             LIMIT 16",
        )?;
        // A time that no row can hold finds no row of the file.
        let saved_at = file.and_then(|file| system_time_to_millis(file.modified_at).ok());
        let paths: Vec<String> = statement
            .query_map(
                params![
                    content_hash,
                    i64::try_from(size_bytes).unwrap_or(i64::MAX),
                    saved_at,
                    file.and_then(|file| file.number).map(u64::cast_signed),
                    i64::try_from(rows_to_read).unwrap_or(i64::MAX)
                ],
                |row| row.get::<_, String>(0),
            )?
            .collect::<Result<_, _>>()?;
        let mut entries = Vec::new();
        for path in paths {
            if let Some(entry) = self.synced_row(&path_from_text(path))? {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    /// The synced paths whose last transfer had this content and whose
    /// file name is `name`: the same file under the same name in
    /// another folder. The look for a folder that this device renamed
    /// asks for them. A tree can hold one content many times (empty
    /// files), so the name is part of the query, and at most
    /// `rows_to_read` rows of the content are read: the query runs on
    /// the tick thread. A row that was out of sight is left out: it
    /// says nothing about what this device did to its file.
    pub fn sync_index_by_content_and_name(
        &self,
        content_hash: &str,
        size_bytes: u64,
        name: &Path,
        rows_to_read: usize,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        let ending = format!("{}{}", std::path::MAIN_SEPARATOR, path_to_text(name)?);
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text FROM (
                 SELECT path_text, hidden_since_ms FROM sync_index
                 WHERE content_hash = ?1 AND size_bytes = ?2 LIMIT ?4)
             WHERE hidden_since_ms IS NULL
               AND substr(path_text, -length(?3)) = ?3",
        )?;
        let paths = statement
            .query_map(
                params![
                    content_hash,
                    i64::try_from(size_bytes).unwrap_or(i64::MAX),
                    ending,
                    i64::try_from(rows_to_read).unwrap_or(i64::MAX)
                ],
                |row| row.get::<_, String>(0),
            )?
            .map(|path| path.map(path_from_text))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(paths)
    }

    /// The synced files whose cloud object had this size and this time
    /// at the last transfer, at most 16: the files that a cloud object
    /// can be the moved copy of, since an object keeps both when it
    /// gets another name. Many files can share a size and a
    /// millisecond, so the likeliest come first: the row that holds
    /// `remote_id`, then the rows whose path waits for a removal from
    /// the cloud (the other half of a rename), then the others. In each
    /// group a file named `file_name` comes first, since a folder that
    /// got another name keeps the names of its files, and then the
    /// order in which the rows were first written.
    pub fn move_candidates(
        &self,
        size_bytes: u64,
        remote_modified_at: SystemTime,
        remote_id: Option<&str>,
        file_name: Option<&str>,
    ) -> Result<Vec<MoveCandidate>, StateDbError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text,
                    coalesce(remote_id = ?3, 0) AS by_id,
                    EXISTS (SELECT 1 FROM queue_intents
                            WHERE path_text = candidate.path_text AND kind = ?4) AS by_removal,
                    coalesce(substr(path_text, -length(?5)) = ?5, 0) AS by_name
             FROM sync_index AS candidate
             WHERE size_bytes = ?1 AND remote_modified_at_ms = ?2
             ORDER BY by_id DESC, by_removal DESC, by_name DESC, rowid
             LIMIT 16",
        )?;
        // The path of a row ends with a separator and the name.
        let name_at_the_end = file_name.map(|name| format!("{}{name}", std::path::MAIN_SEPARATOR));
        let rows: Vec<(String, MoveCandidateBy)> = statement
            .query_map(
                params![
                    i64::try_from(size_bytes).unwrap_or(i64::MAX),
                    system_time_to_millis(remote_modified_at)?,
                    remote_id,
                    intent_kind_label(PendingIntentKind::ApplyRemoteDelete),
                    name_at_the_end,
                ],
                |row| {
                    let chosen_by = if row.get::<_, bool>(1)? {
                        MoveCandidateBy::Id
                    } else if row.get::<_, bool>(2)? {
                        MoveCandidateBy::QueuedCloudRemoval
                    } else if row.get::<_, bool>(3)? {
                        MoveCandidateBy::SameName
                    } else {
                        MoveCandidateBy::OrderOfWriting
                    };
                    Ok((row.get::<_, String>(0)?, chosen_by))
                },
            )?
            .collect::<Result<_, _>>()?;
        let mut candidates = Vec::new();
        for (path, chosen_by) in rows {
            if let Some(entry) = self.sync_index(&path_from_text(path))? {
                candidates.push(MoveCandidate { entry, chosen_by });
            }
        }
        Ok(candidates)
    }

    /// Moves the row of `from` to `to`: the same file under a new name
    /// or in a new place. A row already at `to` is replaced. The record
    /// of the uploads of `from` moves with the row, and the record of
    /// `to` goes with the row it had.
    pub fn rekey_sync_index(&mut self, from: &Path, to: &Path) -> Result<(), StateDbError> {
        if from == to {
            return Ok(());
        }
        self.note_a_move(from, to);
        self.rows_written.push(RowsWritten::File(to.to_path_buf()));
        let folder = to.parent().map(Path::to_path_buf);
        let (from, to) = (path_to_text(from)?, path_to_text(to)?);
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let moved = transaction
            .query_row(
                "SELECT 1 FROM sync_index WHERE path_text = ?",
                params![from],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if moved {
            if let Some(folder) = &folder {
                note_index_folder(&transaction, folder)?;
            }
            transaction.execute("DELETE FROM sync_index WHERE path_text = ?", params![to])?;
            transaction.execute(
                "UPDATE sync_index SET path_text = ?, fold_key = ?,
                     displaced_id = NULLIF(displaced_id, remote_id)
                 WHERE path_text = ?",
                params![to, vapor_shared::paths::fold_name(&to), from],
            )?;
            let record = upload_record_of(&transaction, &from)?;
            move_upload_records(
                &transaction,
                record
                    .into_iter()
                    .map(|record| (record, to.clone()))
                    .collect(),
                std::slice::from_ref(&to),
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Moves every row under the folder `from` to the same place under
    /// `to`, and with them the folder rows of `from` and of the folders
    /// under it: the same folder under a new name or in a new place.
    /// The records of the uploads under `from` move too, those of paths
    /// with no row included, and a row that a moved row replaces takes
    /// its record with it.
    pub fn rekey_sync_index_under(&mut self, from: &Path, to: &Path) -> Result<(), StateDbError> {
        if from == to {
            return Ok(());
        }
        self.note_a_move(from, to);
        self.rows_written.push(RowsWritten::Under(to.to_path_buf()));
        let (lower, upper) = rows_under_bounds(from)?;
        let to_folder = to.to_path_buf();
        let to = format!("{}{}", path_to_text(to)?, std::path::MAIN_SEPARATOR);
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let target = |path: &str| format!("{to}{}", &path[lower.len()..]);
        let replaced = {
            let mut statement = transaction.prepare_cached(
                "SELECT path_text FROM sync_index WHERE path_text >= ?1 AND path_text < ?2",
            )?;
            let rows = statement.query_map(params![lower, upper], |row| row.get::<_, String>(0))?;
            let mut replaced = Vec::new();
            for row in rows {
                replaced.push(target(&row?));
            }
            replaced
        };
        let moves = upload_records_under(&transaction, &lower, &upper)?
            .into_iter()
            .map(|record| {
                let to = target(&record.path);
                (record, to)
            })
            .collect();
        move_upload_records(&transaction, moves, &replaced)?;
        transaction.execute(
            "DELETE FROM sync_index WHERE path_text IN (
                 SELECT ?1 || substr(path_text, ?2) FROM sync_index
                 WHERE path_text >= ?3 AND path_text < ?4)",
            params![to, lower.chars().count() as i64 + 1, lower, upper],
        )?;
        // A path separator composes with nothing, so the folded key of
        // a path is the folded prefix followed by the folded rest.
        let folded_to = vapor_shared::paths::fold_name(&to);
        let folded_from_chars = vapor_shared::paths::fold_name(&lower).chars().count() as i64;
        transaction.execute(
            "UPDATE sync_index SET path_text = ?1 || substr(path_text, ?2),
                                   fold_key = ?5 || substr(fold_key, ?6)
             WHERE path_text >= ?3 AND path_text < ?4",
            params![
                to,
                lower.chars().count() as i64 + 1,
                lower,
                upper,
                folded_to,
                folded_from_chars + 1
            ],
        )?;
        // The folder itself and the folders under it keep their ids.
        let from_text = &lower[..lower.len() - std::path::MAIN_SEPARATOR.len_utf8()];
        let to_text = &to[..to.len() - std::path::MAIN_SEPARATOR.len_utf8()];
        // The folders of the rows follow them: those under the folder go
        // under its new name, and the old name goes. The new names are
        // read before the old ones go, because one name can be under
        // the other.
        let folders: Vec<(String, String)> = transaction
            .prepare_cached(
                "SELECT ?1 || substr(path_text, ?2), ?3 || substr(fold_key, ?4) FROM index_folders
                 WHERE path_text >= ?5 AND path_text < ?6",
            )?
            .query_map(
                params![
                    to,
                    lower.chars().count() as i64 + 1,
                    folded_to,
                    folded_from_chars + 1,
                    lower,
                    upper
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?
            .collect::<Result<_, _>>()?;
        forget_index_folder(&transaction, from_text)?;
        if !replaced.is_empty() {
            note_index_folder(&transaction, &to_folder)?;
            let mut note = transaction.prepare_cached(
                "INSERT OR IGNORE INTO index_folders (path_text, fold_key) VALUES (?1, ?2)",
            )?;
            for (path, fold) in &folders {
                note.execute(params![path, fold])?;
            }
        }
        transaction.execute(
            "DELETE FROM sync_folders WHERE path_text = ?1 OR path_text IN (
                 SELECT ?2 || substr(path_text, ?3) FROM sync_folders
                 WHERE path_text >= ?4 AND path_text < ?5)",
            params![to_text, to, lower.chars().count() as i64 + 1, lower, upper],
        )?;
        transaction.execute(
            "UPDATE sync_folders SET path_text = ?1 || substr(path_text, ?2)
             WHERE path_text >= ?3 AND path_text < ?4",
            params![to, lower.chars().count() as i64 + 1, lower, upper],
        )?;
        transaction.execute(
            "UPDATE sync_folders SET path_text = ?1 WHERE path_text = ?2",
            params![to_text, from_text],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// A synced path that is another spelling of `path`, or lies under
    /// another spelling of it: the names fold together and the text
    /// differs. `None` when every row at and under `path` is spelled as
    /// `path` is, and when there is none.
    pub fn sync_index_row_spelled_otherwise(
        &self,
        path: &Path,
    ) -> Result<Option<PathBuf>, StateDbError> {
        let path_text = path_to_text(path)?;
        let folded = vapor_shared::paths::fold_name(&path_text);
        let twin: Option<String> = self
            .connection
            .prepare_cached(
                "SELECT path_text FROM sync_index WHERE fold_key = ?1 AND path_text <> ?2 LIMIT 1",
            )?
            .query_row(params![folded, path_text], |row| row.get(0))
            .optional()?;
        if let Some(twin) = twin {
            return Ok(Some(path_from_text(twin)));
        }
        // A row under another spelling of the folder is under a folder
        // of the index with that spelling: one seek finds the folder,
        // and one more the row. A folder whose rows all left since is
        // forgotten here, once no spelling has a row.
        let others: Vec<String> = self
            .connection
            .prepare_cached(
                "SELECT path_text FROM index_folders WHERE fold_key = ?1 AND path_text <> ?2",
            )?
            .query_map(params![folded, path_text], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut stale = Vec::new();
        for other in others {
            let (lower, upper) = rows_under_bounds(Path::new(&other))?;
            let below: Option<String> = self
                .connection
                .prepare_cached(
                    "SELECT path_text FROM sync_index
                     WHERE path_text >= ?1 AND path_text < ?2 LIMIT 1",
                )?
                .query_row(params![lower, upper], |row| row.get(0))
                .optional()?;
            match below {
                Some(row) => return Ok(Some(path_from_text(row))),
                None => stale.push(other),
            }
        }
        for other in stale {
            forget_index_folder(&self.connection, &other)?;
        }
        Ok(None)
    }

    /// Marks the row of `path`, and every row under it, as hidden by an
    /// ignore rule since `at`. While a rule hides a path nothing watches
    /// it, so the row no longer says what this device did to the file:
    /// a file that is gone when the rule goes was removed in that time,
    /// and that is not a deletion to carry to the cloud. A file that is
    /// gone from the cloud then is no deletion to carry out here either:
    /// for the sync it did not exist. The mark goes when a transfer
    /// writes the row again, or when a walk finds the file on both sides
    /// with no rule on it. The records of uploads at and
    /// under `path` go: for the same reason, an object that one of them
    /// sent is no evidence of what this device did to the file.
    pub fn mark_sync_index_hidden(
        &mut self,
        path: &Path,
        at: SystemTime,
    ) -> Result<usize, StateDbError> {
        self.mark_hidden_rows(path, HiddenRows::AtAndUnder, HiddenBy::IgnoreRule, at)
    }

    /// [`Self::mark_sync_index_hidden`] for a part of these rows (a rule
    /// can hide the folder of a name and not the file, and the other way
    /// round), or for a mounted disk. The mark of a disk says only that a
    /// file which is gone from here was not removed here: the row stays
    /// evidence for a removal in the cloud. Where a rule hides the file
    /// too, the rule decides.
    ///
    /// The ids of the folders that a rule hides go. The changes feed says
    /// what became of such a folder while nobody listens, and work under a
    /// known folder that left the cloud waits for that word. A walk writes
    /// the id again when the folder is on both sides with no rule on it.
    ///
    /// The row of a name that left both sides goes when a rule hides the name.
    /// The mark of the rule ends with the rule, and the row would be evidence
    /// again for a file that never synced.
    pub fn mark_hidden_rows(
        &mut self,
        path: &Path,
        rows: HiddenRows,
        by: HiddenBy,
        at: SystemTime,
    ) -> Result<usize, StateDbError> {
        let (its_own, under) = (rows != HiddenRows::Under, rows != HiddenRows::At);
        let (lower, upper) = rows_under_bounds(path)?;
        let path_text = path_to_text(path)?;
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        if by == HiddenBy::IgnoreRule {
            transaction.execute(
                "DELETE FROM sync_index
                 WHERE hidden_by_rule = 2
                   AND ((?4 AND path_text = ?1) OR (?5 AND path_text >= ?2 AND path_text < ?3))",
                params![path_text, lower, upper, its_own, under],
            )?;
        }
        let marked = transaction.execute(
            "UPDATE sync_index SET hidden_since_ms = coalesce(hidden_since_ms, ?1),
                                   hidden_by_rule = ?7
             WHERE (hidden_since_ms IS NULL OR (?7 AND NOT hidden_by_rule))
               AND ((?5 AND path_text = ?2) OR (?6 AND path_text >= ?3 AND path_text < ?4))",
            params![
                system_time_to_millis(at)?,
                path_text,
                lower,
                upper,
                its_own,
                under,
                by == HiddenBy::IgnoreRule
            ],
        )?;
        if under && by == HiddenBy::IgnoreRule {
            transaction.execute(
                "DELETE FROM sync_folders
                 WHERE path_text = ?1 OR (path_text >= ?2 AND path_text < ?3)",
                params![path_text, lower, upper],
            )?;
        }
        let mut records = match under {
            true => upload_records_under(&transaction, &lower, &upper)?,
            false => Vec::new(),
        };
        if its_own {
            records.extend(upload_record_of(&transaction, &path_text)?);
        }
        delete_upload_records(&transaction, &records)?;
        transaction.commit()?;
        Ok(marked)
    }

    /// The files whose row is evidence of what this device did to them, which
    /// a row with the mark of a rule is not: all of them, or those under
    /// `folder`. In the order of their paths: the first `limit` ones behind
    /// `after`. With each file, the size and the time in milliseconds that its
    /// row holds, for a row with a local time.
    pub fn files_with_evidence(
        &self,
        folder: Option<&Path>,
        after: Option<&Path>,
        limit: usize,
    ) -> Result<Vec<(PathBuf, Option<SizeAndTime>)>, StateDbError> {
        // No row is at the lower bound: it ends in a separator.
        let bounds = folder.map(rows_under_bounds).transpose()?;
        let (lower, upper) = match bounds {
            Some((lower, upper)) => (lower, Some(upper)),
            None => (String::new(), None),
        };
        let after = after.map(path_to_text).transpose()?.unwrap_or(lower);
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text, size_bytes, local_modified_at_ms FROM sync_index
             WHERE hidden_by_rule <> 1 AND path_text > ?1 AND (?2 IS NULL OR path_text < ?2)
             ORDER BY path_text LIMIT ?3",
        )?;
        let files = statement
            .query_map(
                params![after, upper, i64::try_from(limit).unwrap_or(i64::MAX)],
                |row| {
                    let size = u64::try_from(row.get::<_, i64>(1)?).unwrap_or_default();
                    let time: Option<i64> = row.get(2)?;
                    Ok((path_from_text(row.get(0)?), time.map(|time| (size, time))))
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(files)
    }

    /// Gives each row from `first` to `last`, in the order of their paths, the
    /// mark of an ignore rule ([`Self::mark_hidden_rows`]). The row of a name
    /// that left both sides goes, as there.
    pub fn mark_files_hidden_by_a_rule(
        &mut self,
        first: &Path,
        last: &Path,
        at: SystemTime,
    ) -> Result<(), StateDbError> {
        self.connection
            .prepare_cached(
                "DELETE FROM sync_index
                 WHERE hidden_by_rule = 2 AND path_text >= ?1 AND path_text <= ?2",
            )?
            .execute(params![path_to_text(first)?, path_to_text(last)?])?;
        self.connection
            .prepare_cached(
                "UPDATE sync_index
                 SET hidden_since_ms = coalesce(hidden_since_ms, ?1), hidden_by_rule = 1
                 WHERE NOT hidden_by_rule AND path_text >= ?2 AND path_text <= ?3",
            )?
            .execute(params![
                system_time_to_millis(at)?,
                path_to_text(first)?,
                path_to_text(last)?
            ])?;
        Ok(())
    }

    /// [`Self::synced_row`] for a removal in the cloud that would remove
    /// the file here. The row of a file that an ignore rule hid is no
    /// evidence for it, and neither is one of an entry that is elsewhere
    /// ([`Self::row_is_of_an_entry_elsewhere`]), nor one that is older than
    /// the folder that is there now ([`Self::is_older_than_its_folder`]).
    pub fn row_behind_a_cloud_removal(
        &self,
        path: &Path,
    ) -> Result<Option<SyncIndexEntry>, StateDbError> {
        Ok(match self.synced_row(path)? {
            Some(row)
                if self.sync_index_was_hidden_by_a_rule(path)?
                    || self.row_is_of_an_entry_elsewhere(path)?
                    || self.is_older_than_its_folder(&row)? =>
            {
                None
            }
            row => row,
        })
    }

    /// Whether another folder took a place above the file of `row` after the
    /// row was written, and no look found the file on both sides since. The
    /// file that is there can be a new one with the content of the old one.
    fn is_older_than_its_folder(&self, row: &SyncIndexEntry) -> Result<bool, StateDbError> {
        let written_at = system_time_to_millis(row.updated_at)?;
        for folder in row.path.ancestors().skip(1) {
            if self
                .another_folder_since(folder)?
                .is_some_and(|since| written_at <= since)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn another_folder_since(&self, folder: &Path) -> Result<Option<i64>, StateDbError> {
        let since: Option<Option<i64>> = self
            .connection
            .prepare_cached("SELECT another_since_ms FROM sync_folders WHERE path_text = ?")?
            .query_row(params![path_to_text(folder)?], |row| row.get(0))
            .optional()?;
        Ok(since.flatten())
    }

    /// Since when, in milliseconds, another folder is at `folder` or above it:
    /// the last one that has older rows under it.
    pub(crate) fn another_folder_at_or_above_since(
        &self,
        folder: &Path,
    ) -> Result<Option<i64>, StateDbError> {
        let mut last = None;
        for folder in folder.ancestors() {
            last = last.max(self.another_folder_since(folder)?);
        }
        Ok(last)
    }

    /// [`Self::another_folder_at_or_above_since`], when the folder took the path
    /// before `listed_at`: an older list says nothing about its files.
    pub(crate) fn another_folder_in_a_list_since(
        &self,
        folder: &Path,
        listed_at: SystemTime,
    ) -> Result<Option<i64>, StateDbError> {
        let listed_at = system_time_to_millis(listed_at)?;
        let since = self.another_folder_at_or_above_since(folder)?;
        Ok(since.filter(|since| *since <= listed_at))
    }

    /// Both sides have the file `path` now. A row that is not newer than `since`
    /// is one of the file that is there from now on. One with no local time was
    /// not compared with a file here, and the row of a look is known by its time
    /// ([`Self::is_row_of_a_look`]): it stays as it is.
    pub(crate) fn renew_a_row_from_before(
        &mut self,
        path: &Path,
        since: i64,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        self.connection
            .prepare_cached(
                "UPDATE sync_index SET updated_at_ms = max(?2, ?3 + 1)
                 WHERE path_text = ?1 AND updated_at_ms <= ?3
                   AND local_modified_at_ms IS NOT NULL",
            )?
            .execute(params![
                path_to_text(path)?,
                system_time_to_millis(now)?,
                since
            ])?;
        Ok(())
    }

    /// Forgets when another folder took the place `folder`, once no row under
    /// it is older.
    fn end_another_folder(&mut self, folder: &Path) -> Result<(), StateDbError> {
        if self.another_folder_since(folder)?.is_none() {
            return Ok(());
        }
        let (lower, upper) = rows_under_bounds(folder)?;
        self.connection
            .prepare_cached(
                "UPDATE sync_folders SET another_since_ms = NULL
                 WHERE path_text = ?1 AND NOT EXISTS (
                     SELECT 1 FROM sync_index
                     WHERE sync_index.path_text >= ?2 AND sync_index.path_text < ?3
                       AND sync_index.updated_at_ms <= another_since_ms)",
            )?
            .execute(params![path_to_text(folder)?, lower, upper])?;
        Ok(())
    }

    /// Whether the row of `path` describes an entry that left the path, for a
    /// caller that has a file there: the user made another one. The rows of an
    /// entry stay where they are until the cloud made the move that it is
    /// owed, and under a folder until something tells that another one is at
    /// its path. Such a row says nothing about the file that is there.
    pub(crate) fn row_is_of_an_entry_elsewhere(&self, path: &Path) -> Result<bool, StateDbError> {
        if self.row_waits_for_an_owed_move(path)? {
            return Ok(true);
        }
        for folder in path.ancestors().skip(1) {
            if self.is_the_folder_of_the_index(folder)? == Some(false) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the row of `path` waits there for a move that the cloud is
    /// owed: the entry has another path on this device.
    pub(crate) fn row_waits_for_an_owed_move(&self, path: &Path) -> Result<bool, StateDbError> {
        let folded =
            |path: &Path| path_to_text(path).map(|text| vapor_shared::paths::fold_name(&text));
        for carry in self.name_carries()? {
            // Another spelling of a name can be the same entry.
            if path.starts_with(&carry.rows_at) && folded(&carry.rows_at)? != folded(&carry.new)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The rows under `folder` go when they are those of a folder that left
    /// the path on this device and in the cloud: each side has another one
    /// there now. Left in place, they would say about the files of the new
    /// folders that one side removed them. Rows that an owed move waits for
    /// stay, and so does a row that was written now, or since the folder of this
    /// device was recorded as another one.
    fn forget_the_rows_of_a_folder_that_left(
        &mut self,
        folder: &Path,
        folder_here: Option<&str>,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let known = self.folder_mark(folder)?;
        let another_one = known
            .zip(folder_here)
            .is_some_and(|(known, here)| known != here);
        let written_before = match self.another_folder_since(folder)? {
            _ if another_one => now,
            Some(since) => millis_to_system_time(since)?,
            None => return Ok(()),
        };
        self.forget_rows_written_before(folder, written_before)?;
        Ok(())
    }

    /// The folder `folder` gets another path, with its rows. Those that are
    /// older than the folder that this device has at the path, above it, or
    /// below it go first: at the new path nothing says any more that they
    /// describe other files. Returns whether any row went.
    pub(crate) fn forget_rows_older_than_their_folder(
        &mut self,
        folder: &Path,
    ) -> Result<bool, StateDbError> {
        let mut gone = 0;
        if let Some(since) = self.another_folder_at_or_above_since(folder)? {
            gone += self.forget_rows_written_before(folder, millis_to_system_time(since)?)?;
        }
        let (lower, upper) = rows_under_bounds(folder)?;
        let below = self
            .connection
            .prepare_cached(
                "SELECT path_text, another_since_ms FROM sync_folders
                 WHERE path_text >= ?1 AND path_text < ?2 AND another_since_ms IS NOT NULL",
            )?
            .query_map(params![lower, upper], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (below, since) in below {
            let since = millis_to_system_time(since)?;
            gone += self.forget_rows_written_before(&path_from_text(below), since)?;
        }
        Ok(gone > 0)
    }

    /// Removes the rows under `folder` from before `written_before`. Those that
    /// an owed move waits for stay.
    fn forget_rows_written_before(
        &mut self,
        folder: &Path,
        written_before: SystemTime,
    ) -> Result<usize, StateDbError> {
        let mut owed: Vec<PathBuf> = self
            .name_carries()?
            .into_iter()
            .map(|carry| carry.rows_at)
            .collect();
        if owed.iter().any(|rows_at| folder.starts_with(rows_at)) {
            return Ok(0);
        }
        owed.retain(|rows_at| rows_at.starts_with(folder));
        if owed.is_empty() {
            return self.remove_sync_index_tree_written_before(folder, written_before, false);
        }
        let mut gone = 0;
        for row in self.sync_index_rows_under(folder)? {
            if !owed.iter().any(|rows_at| row.path.starts_with(rows_at)) {
                gone +=
                    self.remove_sync_index_tree_written_before(&row.path, written_before, false)?;
            }
        }
        Ok(gone)
    }

    /// Forgets the record of the folder `path` and nothing else, as a first sync can leave it.
    #[cfg(test)]
    pub(crate) fn forget_the_record_of(&mut self, path: &Path) {
        let path = path_to_text(path).expect("a path");
        let forget = "DELETE FROM sync_folders WHERE path_text = ?";
        (self.connection.execute(forget, params![path])).expect("no record");
    }

    /// What the index holds to tell the folder at `path` from another one.
    pub(crate) fn folder_mark(&self, path: &Path) -> Result<Option<String>, StateDbError> {
        let known: Option<Option<String>> = self
            .connection
            .prepare_cached("SELECT folder_here FROM sync_folders WHERE path_text = ?")?
            .query_row(params![path_to_text(path)?], |row| row.get(0))
            .optional()?;
        Ok(known.flatten())
    }

    /// Marks the row of `path`, and every row under it, that was last written
    /// before `before`: a scan found the name on neither side. For its own
    /// path such a row is no row any more ([`Self::sync_index`]): a file that
    /// comes back there on one side was not removed on the other one. It still
    /// says which file the cloud object of its id is, wherever the cloud has
    /// that object now. A row with another mark keeps it. The records of
    /// uploads written before `before` go.
    ///
    /// `a_file_has_the_name` leaves out the row of the file at `path`.
    pub(crate) fn mark_rows_that_left_both_sides(
        &mut self,
        path: &Path,
        before: SystemTime,
        a_file_has_the_name: bool,
    ) -> Result<(), StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        let path_text = path_to_text(path)?;
        // A comparison with no value matches no row.
        let file_text = (!a_file_has_the_name).then_some(path_text.as_str());
        let before_ms = system_time_to_millis(before)?;
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        transaction.execute(
            "UPDATE sync_index SET hidden_since_ms = ?4, hidden_by_rule = 2
             WHERE (path_text = ?1 OR (path_text >= ?2 AND path_text < ?3))
               AND updated_at_ms < ?4 AND hidden_since_ms IS NULL",
            params![file_text, lower, upper, before_ms],
        )?;
        let old =
            upload_records_written_before(&transaction, file_text, &lower, &upper, before_ms)?;
        delete_upload_records(&transaction, &old)?;
        transaction.commit()?;
        Ok(())
    }

    /// Whether a row under `folder` carries the mark of
    /// [`Self::mark_rows_that_left_both_sides`].
    pub(crate) fn rows_under_left_both_sides(&self, folder: &Path) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(folder)?;
        Ok(self
            .connection
            .prepare_cached(
                "SELECT 1 FROM sync_index
                 WHERE hidden_since_ms IS NOT NULL AND hidden_by_rule = 2
                   AND path_text >= ? AND path_text < ? LIMIT 1",
            )?
            .exists(params![lower, upper])?)
    }

    /// Takes that mark off the row of the file at `path`, or off the rows under
    /// the folder at it: the rows say where the cloud object was. A row of the
    /// other kind is one of another entry that had the name.
    pub(crate) fn no_longer_left_both_sides(
        &mut self,
        path: &Path,
        is_folder: bool,
    ) -> Result<(), StateDbError> {
        let (file, lower, upper) = rows_of_the_entry(path, is_folder)?;
        self.connection
            .prepare_cached(
                "UPDATE sync_index SET hidden_since_ms = NULL, hidden_by_rule = 0
                 WHERE hidden_since_ms IS NOT NULL AND hidden_by_rule = 2
                   AND (path_text = ? OR (path_text >= ? AND path_text < ?))",
            )?
            .execute(params![file, lower, upper])?;
        Ok(())
    }

    /// Undoes [`Self::no_longer_left_both_sides`]: nothing took the rows along.
    pub(crate) fn left_both_sides_all_the_same(
        &mut self,
        path: &Path,
        is_folder: bool,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let (file, lower, upper) = rows_of_the_entry(path, is_folder)?;
        self.connection
            .prepare_cached(
                "UPDATE sync_index SET hidden_since_ms = ?4, hidden_by_rule = 2
                 WHERE hidden_since_ms IS NULL
                   AND (path_text = ?1 OR (path_text >= ?2 AND path_text < ?3))",
            )?
            .execute(params![file, lower, upper, system_time_to_millis(now)?])?;
        Ok(())
    }

    /// Whether the row of `path` carries the mark of a rule.
    pub fn sync_index_was_hidden_by_a_rule(&self, path: &Path) -> Result<bool, StateDbError> {
        Ok(self
            .connection
            .prepare_cached("SELECT 1 FROM sync_index WHERE path_text = ? AND hidden_by_rule")?
            .query_row(params![path_to_text(path)?], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Whether the row of `path` carries the mark of a rule or of a disk.
    pub fn sync_index_was_hidden(&self, path: &Path) -> Result<bool, StateDbError> {
        Ok(self
            .connection
            .prepare_cached(
                "SELECT 1 FROM sync_index WHERE path_text = ? AND hidden_since_ms IS NOT NULL",
            )?
            .query_row(params![path_to_text(path)?], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// The files under `directory` whose rows carry the mark of a disk, in
    /// the order of their paths: the first `limit` ones behind `after`.
    pub fn files_under_a_disk(
        &self,
        directory: &Path,
        after: Option<&Path>,
        limit: usize,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        // No row is at the lower bound: it ends in a separator.
        let (lower, upper) = rows_under_bounds(directory)?;
        let after = after.map(path_to_text).transpose()?.unwrap_or(lower);
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text FROM sync_index
             WHERE hidden_since_ms IS NOT NULL AND NOT hidden_by_rule
               AND path_text > ?1 AND path_text < ?2
             ORDER BY path_text LIMIT ?3",
        )?;
        let files = statement
            .query_map(
                params![after, upper, i64::try_from(limit).unwrap_or(i64::MAX)],
                |row| row.get::<_, String>(0),
            )?
            .map(|path| path.map(path_from_text))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(files)
    }

    /// The files directly in `directory` whose rows carry a mark.
    pub fn sync_index_hidden_files_in(
        &self,
        directory: &Path,
    ) -> Result<Vec<String>, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT substr(path_text, ?3) FROM sync_index
             WHERE hidden_since_ms IS NOT NULL
               AND path_text >= ?1 AND path_text < ?2
               AND instr(substr(path_text, ?3), ?4) = 0",
        )?;
        let names = statement
            .query_map(
                params![
                    lower,
                    upper,
                    i64::try_from(lower.chars().count() + 1).unwrap_or(i64::MAX),
                    std::path::MAIN_SEPARATOR.to_string()
                ],
                |row| row.get::<_, String>(0),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(names)
    }

    /// Takes that mark off the row of `path`.
    pub fn clear_sync_index_hidden(&mut self, path: &Path) -> Result<usize, StateDbError> {
        Ok(self.connection.execute(
            "UPDATE sync_index SET hidden_since_ms = NULL, hidden_by_rule = 0
             WHERE path_text = ? AND hidden_since_ms IS NOT NULL",
            params![path_to_text(path)?],
        )?)
    }

    /// Removes the row of `path` and every row under it, with the
    /// records of their uploads.
    pub fn remove_sync_index_tree(&mut self, path: &Path) -> Result<usize, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        let path_text = path_to_text(path)?;
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        transaction.execute(
            "DELETE FROM sync_folders
             WHERE path_text = ?1 OR (path_text >= ?2 AND path_text < ?3)",
            params![path_text, lower, upper],
        )?;
        let removed = transaction.execute(
            "DELETE FROM sync_index
             WHERE path_text = ?1 OR (path_text >= ?2 AND path_text < ?3)",
            params![path_text, lower, upper],
        )?;
        let mut records = upload_records_under(&transaction, &lower, &upper)?;
        records.extend(upload_record_of(&transaction, &path_text)?);
        delete_upload_records(&transaction, &records)?;
        transaction.commit()?;
        Ok(removed)
    }

    /// The row of `path`, when a file of this device synced with the
    /// cloud file that it describes. The row of a look
    /// ([`Self::is_row_of_a_look`]) says what the cloud held when the
    /// user answered, and it is evidence only for the removal that the
    /// answer ordered: here it reads as no row. Whatever replaces,
    /// removes, or moves a file on the word of its row asks here.
    pub fn synced_row(&self, path: &Path) -> Result<Option<SyncIndexEntry>, StateDbError> {
        Ok(match self.sync_index(path)? {
            Some(row) if self.is_row_of_a_look(&row)? => None,
            row => row,
        })
    }

    /// Whether `row` is what the look of a `prefer-local` answer about a
    /// file against a folder wrote at its path: it has no local time,
    /// and it was written when an answer about its path, or about a
    /// name above it, acted. No file here synced with the cloud file
    /// that it describes. An upload whose file changed on its way
    /// leaves a row with no local time too, and that one synced.
    pub fn is_row_of_a_look(&self, row: &SyncIndexEntry) -> Result<bool, StateDbError> {
        if row.local_modified_at.is_some() {
            return Ok(false);
        }
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text FROM pending_decisions
             WHERE applied_at_ms = ? AND kind = ? AND choice = ? AND path_text IS NOT NULL",
        )?;
        let mut names = statement.query_map(
            params![
                system_time_to_millis(row.updated_at)?,
                constants::decision::KIND_TYPE_MISMATCH,
                constants::decision::OPTION_PREFER_LOCAL
            ],
            |name| name.get::<_, String>(0),
        )?;
        names.try_fold(false, |found, name| {
            Ok(found || row.path.starts_with(path_from_text(name?)))
        })
    }

    /// Removes the rows at `at`, and with `under` the rows under it,
    /// that the look of a `prefer-local` answer about `name` wrote
    /// ([`Self::is_row_of_a_look`]) and whose path has no deletion
    /// pending or in work. Returns how many went.
    pub fn remove_rows_of_a_look(
        &mut self,
        name: &Path,
        at: &Path,
        under: bool,
    ) -> Result<usize, StateDbError> {
        #[cfg(test)]
        {
            self.searches_for_rows_of_a_look += usize::from(under);
        }
        let (lower, upper) = rows_under_bounds(at)?;
        Ok(self
            .connection
            .prepare_cached(
                "DELETE FROM sync_index
                 WHERE (path_text = ?1 OR (?2 AND path_text >= ?3 AND path_text < ?4))
                   AND local_modified_at_ms IS NULL
                   AND EXISTS (
                       SELECT 1 FROM pending_decisions AS answer
                       WHERE answer.applied_at_ms = sync_index.updated_at_ms
                         AND answer.kind = ?8 AND answer.path_text = ?9
                         AND answer.choice = ?10)
                   AND NOT EXISTS (
                       SELECT 1 FROM queue_intents AS queued
                       WHERE queued.path_text = sync_index.path_text
                         AND queued.kind = ?5 AND queued.state IN (?6, ?7))",
            )?
            .execute(params![
                path_to_text(at)?,
                under,
                lower,
                upper,
                intent_kind_label(PendingIntentKind::Delete),
                STATE_PENDING,
                STATE_LEASED,
                constants::decision::KIND_TYPE_MISMATCH,
                path_to_text(name)?,
                constants::decision::OPTION_PREFER_LOCAL
            ])?)
    }

    /// Whether a deletion that an answer of the user queued at `path`
    /// or under it waits or is in work.
    pub fn has_deletions_of_answers(&self, path: &Path) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        Ok(self
            .connection
            .prepare_cached(DELETIONS_OF_ANSWERS_QUERY)?
            .query_row(params![path_to_text(path)?, lower, upper], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Whether a deletion that an answer of the user queued at `path`
    /// or at a folder above it waits or is in work: the removal that the
    /// answer ordered still covers `path`.
    pub fn deletion_of_an_answer_covers(&self, path: &Path) -> Result<bool, StateDbError> {
        let mut statement = self
            .connection
            .prepare_cached(DELETION_OF_AN_ANSWER_AT_QUERY)?;
        for at in path.ancestors() {
            if statement.exists(params![path_to_text(at)?])? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Removes the deletions that an answer of the user queued at
    /// `path` and under it, and that wait. A deletion in work stays.
    /// Returns how many went.
    pub fn withdraw_waiting_deletions_of_answers(
        &mut self,
        path: &Path,
    ) -> Result<usize, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        Ok(self.connection.execute(
            "DELETE FROM queue_intents
             WHERE kind = ?1 AND state = ?5 AND approved != 0
               AND (path_text = ?2 OR (path_text >= ?3 AND path_text < ?4))",
            params![
                intent_kind_label(PendingIntentKind::Delete),
                path_to_text(path)?,
                lower,
                upper,
                STATE_PENDING
            ],
        )?)
    }

    /// Whether an upload of a file under `folder` is in the queue or in work, or
    /// failed for good.
    pub(crate) fn an_upload_is_owed_under(&self, folder: &Path) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(folder)?;
        let [upload, rename, compare] = [
            PendingIntentKind::Upload,
            PendingIntentKind::Rename,
            PendingIntentKind::CompareContent,
        ]
        .map(intent_kind_label);
        for table in ["queue_intents", "failed_intents"] {
            let mut owed = self.connection.prepare_cached(&format!(
                "SELECT 1 FROM {table}
                 WHERE path_text >= ?1 AND path_text < ?2 AND kind IN (?3, ?4, ?5) LIMIT 1"
            ))?;
            if owed.exists(params![lower, upper, upload, rename, compare])? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The next synced files under `folder` after the path `after`, at most
    /// `limit`. A row that a rule hid is no evidence that its file is here.
    pub(crate) fn synced_paths_under(
        &self,
        folder: &Path,
        after: Option<&Path>,
        limit: usize,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        let (lower, upper) = rows_under_bounds(folder)?;
        let after = after.map(path_to_text).transpose()?.unwrap_or(lower);
        let mut rows = self.connection.prepare_cached(
            "SELECT path_text FROM sync_index
             WHERE path_text > ?1 AND path_text < ?2 AND hidden_since_ms IS NULL
             ORDER BY path_text LIMIT ?3",
        )?;
        let paths = rows.query_map(params![after, upper, limit as i64], |row| {
            row.get(0).map(path_from_text)
        })?;
        Ok(paths.collect::<Result<_, _>>()?)
    }

    /// The path and the content of the file at `path`, as both sides had it last.
    pub(crate) fn synced_content(
        &self,
        path: &Path,
    ) -> Result<Option<(PathBuf, String)>, StateDbError> {
        self.synced_contents("path_text = ?1 AND ?2 = ?2", &path_to_text(path)?, "")
            .map(|found| found.into_iter().next())
    }

    /// The same for each synced file under `folder`.
    pub(crate) fn synced_contents_under(
        &self,
        folder: &Path,
    ) -> Result<Vec<(PathBuf, String)>, StateDbError> {
        let (lower, upper) = rows_under_bounds(folder)?;
        self.synced_contents("path_text >= ?1 AND path_text < ?2", &lower, &upper)
    }

    /// A row that a rule hid, or whose object has no path any more, says nothing.
    fn synced_contents(
        &self,
        at: &str,
        from: &str,
        to: &str,
    ) -> Result<Vec<(PathBuf, String)>, StateDbError> {
        let mut rows = self.connection.prepare_cached(&format!(
            "SELECT path_text, content_hash FROM sync_index
             WHERE {at} AND content_hash <> ''
               AND hidden_since_ms IS NULL AND displaced_id IS NULL"
        ))?;
        let found = rows.query_map(params![from, to], |row| {
            Ok((path_from_text(row.get(0)?), row.get(1)?))
        })?;
        Ok(found.collect::<Result<_, _>>()?)
    }

    /// Whether any synced file lies under the folder `directory`.
    pub fn sync_index_has_rows_under(&self, directory: &Path) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        Ok(self
            .connection
            .prepare_cached(
                "SELECT 1 FROM sync_index WHERE path_text >= ? AND path_text < ? LIMIT 1",
            )?
            .query_row(params![lower, upper], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Whether the index knows nothing at `path` or under it: no file, and no folder by
    /// its id or by what tells it from another one.
    pub fn sync_index_knows_nothing_at_or_under(&self, path: &Path) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        let knows_something: bool = self
            .connection
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM sync_index
                                WHERE path_text = ?1 OR (path_text >= ?2 AND path_text < ?3))
                     OR EXISTS (SELECT 1 FROM sync_folders
                                WHERE (path_text = ?1 OR (path_text >= ?2 AND path_text < ?3))
                                  AND (remote_id IS NOT NULL OR folder_here IS NOT NULL))",
            )?
            .query_row(params![path_to_text(path)?, lower, upper], |row| row.get(0))?;
        Ok(!knows_something)
    }

    /// Whether a synced file lies under the folder `directory` whose
    /// row is evidence for what this device did to it: a row with the
    /// mark of [`Self::mark_sync_index_hidden`] is none. A folder whose
    /// rows are all marked was out of sight (under an ignore rule, or
    /// under a disk mounted over it), so its absence is no removal.
    pub fn sync_index_has_unhidden_rows_under(
        &self,
        directory: &Path,
    ) -> Result<bool, StateDbError> {
        self.has_unhidden_rows_under(directory, None)
    }

    /// [`Self::sync_index_has_unhidden_rows_under`] for a file other
    /// than `path`.
    pub fn sync_index_has_unhidden_rows_beside(
        &self,
        directory: &Path,
        path: &Path,
    ) -> Result<bool, StateDbError> {
        self.has_unhidden_rows_under(directory, Some(path))
    }

    fn has_unhidden_rows_under(
        &self,
        directory: &Path,
        except: Option<&Path>,
    ) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        Ok(self
            .connection
            .prepare_cached(
                "SELECT 1 FROM sync_index
                 WHERE path_text >= ?1 AND path_text < ?2 AND path_text IS NOT ?3
                   AND hidden_since_ms IS NULL LIMIT 1",
            )?
            .query_row(
                params![lower, upper, except.map(path_to_text).transpose()?],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Whether the index has a row for `path`, or one under it, that no
    /// ignore rule hid: this device synced the name, or something in the
    /// folder.
    pub fn sync_index_has_unhidden_rows_at_or_under(
        &self,
        path: &Path,
    ) -> Result<bool, StateDbError> {
        Ok(
            (self.sync_index(path)?.is_some() && !self.sync_index_was_hidden(path)?)
                || self.sync_index_has_unhidden_rows_under(path)?,
        )
    }

    /// Whether the row of `path`, or a row under it, was written at
    /// `since` or after it. A row that moved to the path counts from
    /// its move ([`Self::touch_sync_index_tree`]).
    pub fn sync_index_written_since(
        &self,
        path: &Path,
        since: SystemTime,
    ) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        Ok(self
            .connection
            .query_row(
                "SELECT 1 FROM sync_index
                 WHERE (path_text = ?1 OR (path_text >= ?2 AND path_text < ?3))
                   AND updated_at_ms >= ?4 LIMIT 1",
                params![
                    path_to_text(path)?,
                    lower,
                    upper,
                    system_time_to_millis(since)?
                ],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Gives the row of `path` and every row under it the time `at` as
    /// the time of its last write. A row that moved here from another
    /// path keeps what it describes, and it is new at this path: a
    /// removal that asked the cloud about the path before the move
    /// must not act on it.
    pub fn touch_sync_index_tree(
        &mut self,
        path: &Path,
        at: SystemTime,
    ) -> Result<(), StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        self.connection.execute(
            "UPDATE sync_index SET updated_at_ms = ?4
             WHERE path_text = ?1 OR (path_text >= ?2 AND path_text < ?3)",
            params![
                path_to_text(path)?,
                lower,
                upper,
                system_time_to_millis(at)?
            ],
        )?;
        Ok(())
    }

    /// [`Self::compare_the_content_at_and_under`] for the row of one file. The row
    /// keeps the number: with no time it says nothing about the content, and it still
    /// says which file it was ([`SyncIndexEntry::has_the_number_of`]).
    pub(crate) fn compare_the_content_of(&mut self, file: &Path) -> Result<(), StateDbError> {
        self.connection
            .prepare_cached(
                "UPDATE sync_index SET local_modified_at_ms = NULL WHERE path_text = ?",
            )?
            .execute(params![path_to_text(file)?])?;
        Ok(())
    }

    /// [`Self::compare_the_content_of`] for a path that another file can have
    /// taken. A row with the number of its file needs none: another file has
    /// another number. One with no time waits for a comparison in any case.
    /// Returns whether the row cannot tell the two apart.
    pub(crate) fn compare_a_file_with_no_number(
        &mut self,
        path: &Path,
    ) -> Result<bool, StateDbError> {
        let changed = self
            .connection
            .prepare_cached(
                "UPDATE sync_index SET local_modified_at_ms = NULL
                 WHERE path_text = ?
                   AND (local_number IS NULL OR local_modified_at_ms IS NULL)",
            )?
            .execute(params![path_to_text(path)?])?;
        Ok(changed > 0)
    }

    /// [`Self::compare_the_content_of`] for a file that a program wrote into at
    /// `path`. When a folder above it got another name and the cloud did not
    /// follow yet, its row is still where the folder was. Returns each path at
    /// which the file can have a row, or work that is under way.
    pub(crate) fn compare_a_changed_file(
        &mut self,
        path: &Path,
        places: &mut PlacesBefore<'_>,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        let mut paths = vec![path.to_path_buf()];
        if self.sync_index(path)?.is_none()
            && let (Some(folder), Some(name)) = (path.parent(), path.file_name())
        {
            let before = self.places_before(folder, places)?;
            paths.extend(before.into_iter().map(|place| place.join(name)));
        }
        for path in &paths {
            self.compare_the_content_of(path)?;
        }
        Ok(paths)
    }

    /// The other paths at which the index can have the folder that is at `folder`
    /// now: it got another name, or one of the folders above it did. The number
    /// of a folder says where it was.
    fn places_before(
        &self,
        folder: &Path,
        places: &mut PlacesBefore<'_>,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        if folder == places.local_root || !folder.starts_with(places.local_root) {
            return Ok(Vec::new());
        }
        if let Some(known) = places.of_folders.get(folder) {
            return Ok(known.clone());
        }
        let mut before = match crate::root_identity::what_tells_a_folder_inside(folder) {
            Some(mark) => self.folders_with_the_mark(&mark)?,
            None => Vec::new(),
        };
        if let (Some(above), Some(name)) = (folder.parent(), folder.file_name()) {
            let above = self.places_before(above, places)?;
            before.extend(above.into_iter().map(|above| above.join(name)));
        }
        before.retain(|place| place != folder);
        before.sort();
        before.dedup();
        places
            .of_folders
            .insert(folder.to_path_buf(), before.clone());
        Ok(before)
    }

    /// The paths at which the index knows the folder that `mark` tells.
    fn folders_with_the_mark(&self, mark: &str) -> Result<Vec<PathBuf>, StateDbError> {
        let paths = self
            .connection
            .prepare_cached("SELECT path_text FROM sync_folders WHERE folder_here = ?")?
            .query_map(params![mark], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(paths.into_iter().map(path_from_text).collect())
    }

    /// Takes the time of the file here off the row of `path` and of each file
    /// under it. The rows came to the path on names, sizes, and times, which
    /// another file can have too. The next look reads each file one time: the
    /// same content gets its time back, and other content is an edit.
    pub(crate) fn compare_the_content_at_and_under(
        &mut self,
        path: &Path,
    ) -> Result<(), StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        self.connection
            .prepare_cached(
                "UPDATE sync_index SET local_modified_at_ms = NULL, local_number = NULL
                 WHERE path_text = ?1 OR (path_text >= ?2 AND path_text < ?3)",
            )?
            .execute(params![path_to_text(path)?, lower, upper])?;
        Ok(())
    }

    /// The files under the folder `directory`, at any depth, whose rows
    /// carry the mark of an ignored name.
    pub fn sync_index_hidden_paths_under(
        &self,
        directory: &Path,
    ) -> Result<std::collections::BTreeSet<PathBuf>, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text FROM sync_index
             WHERE hidden_since_ms IS NOT NULL AND path_text >= ?1 AND path_text < ?2",
        )?;
        let paths = statement
            .query_map(params![lower, upper], |row| row.get::<_, String>(0))?
            .map(|path| path.map(path_from_text))
            .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
        Ok(paths)
    }

    /// The row of every synced file under the folder `directory`.
    pub fn sync_index_rows_under(
        &self,
        directory: &Path,
    ) -> Result<Vec<SyncIndexEntry>, StateDbError> {
        self.sync_index_first_rows_under(directory, usize::MAX)
    }

    /// The files under the folder `directory` whose row was written before
    /// `before` and holds no id of a cloud object. The rows of what a rule
    /// hides are left out: a hidden tree can have very many.
    pub fn files_with_no_id_written_before(
        &self,
        directory: &Path,
        before: SystemTime,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text FROM sync_index
             WHERE path_text >= ?1 AND path_text < ?2 AND NOT hidden_by_rule
               AND remote_id IS NULL AND updated_at_ms < ?3
             ORDER BY path_text",
        )?;
        let files = statement
            .query_map(
                params![lower, upper, system_time_to_millis(before)?],
                |row| row.get(0).map(path_from_text),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(files)
    }

    /// The rows of the first `limit` synced files under the folder
    /// `directory`, in the order of their paths.
    pub fn sync_index_first_rows_under(
        &self,
        directory: &Path,
        limit: usize,
    ) -> Result<Vec<SyncIndexEntry>, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text, content_hash, size_bytes, local_modified_at_ms,
                    remote_modified_at_ms, last_op_id, updated_at_ms, remote_id, local_number,
                    local_changed_at_ns
             FROM sync_index WHERE path_text >= ?1 AND path_text < ?2
             ORDER BY path_text LIMIT ?3",
        )?;
        let rows = statement.query_map(
            params![lower, upper, i64::try_from(limit).unwrap_or(i64::MAX)],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<i64>>(8)?,
                    row.get::<_, Option<i64>>(9)?,
                ))
            },
        )?;
        let mut entries = Vec::new();
        for row in rows {
            let (
                path_text,
                content_hash,
                size_bytes,
                local_modified_at_ms,
                remote_modified_at_ms,
                last_op_id,
                updated_at_ms,
                remote_id,
                local_number,
                local_changed_at_ns,
            ) = row?;
            entries.push(SyncIndexEntry {
                path: path_from_text(path_text),
                content_hash,
                size_bytes: u64::try_from(size_bytes).unwrap_or(0),
                local_modified_at: local_modified_at_ms
                    .map(millis_to_system_time)
                    .transpose()?,
                local_number: local_number.map(number_from_row),
                local_changed_at: local_changed_at_ns.and_then(change_time_from_row),
                was_compared: local_changed_at_ns.is_some_and(|since| since > 0),
                remote_modified_at: remote_modified_at_ms
                    .map(millis_to_system_time)
                    .transpose()?,
                last_op_id,
                updated_at: millis_to_system_time(updated_at_ms)?,
                remote_id,
            });
        }
        Ok(entries)
    }

    /// The paths of the first `limit` synced files under the folder
    /// `directory` that sort after `after`, in the order of their paths.
    pub fn synced_files_under(
        &self,
        directory: &Path,
        after: Option<&Path>,
        limit: usize,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        // No row is at `lower`: it ends in a separator.
        let after = after.map(path_to_text).transpose()?.unwrap_or(lower);
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text FROM sync_index
             WHERE path_text > ?1 AND path_text < ?2 ORDER BY path_text LIMIT ?3",
        )?;
        let paths = statement
            .query_map(
                params![after, upper, i64::try_from(limit).unwrap_or(i64::MAX)],
                |row| row.get::<_, String>(0),
            )?
            .map(|path| path.map(path_from_text))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(paths)
    }

    /// The names directly inside `directory` that the sync index holds
    /// a row for, or rows under, each with whether rows are under it.
    /// One index seek for each name, however many rows lie under it.
    pub fn sync_index_names_in(
        &self,
        directory: &Path,
    ) -> Result<std::collections::BTreeMap<String, bool>, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        let mut from_row = self.connection.prepare_cached(
            "SELECT path_text FROM sync_index
             WHERE path_text >= ? AND path_text < ? ORDER BY path_text LIMIT 1",
        )?;
        let mut after_row = self.connection.prepare_cached(
            "SELECT path_text FROM sync_index
             WHERE path_text > ? AND path_text < ? ORDER BY path_text LIMIT 1",
        )?;
        let mut names = std::collections::BTreeMap::new();
        // The next seek starts at `position`, or just past it.
        let (mut position, mut inclusive) = (lower.clone(), true);
        loop {
            let statement = if inclusive {
                &mut from_row
            } else {
                &mut after_row
            };
            let found: Option<String> = statement
                .query_row(params![position, upper], |row| row.get(0))
                .optional()?;
            let Some(path) = found else {
                break;
            };
            let below = &path[lower.len()..];
            match below.split_once(std::path::MAIN_SEPARATOR) {
                Some((name, _)) => {
                    // Past every row under this name. A name that only
                    // starts the same way (`photos.txt` next to
                    // `photos/`) sorts before the folder's rows and was
                    // seen already.
                    position = rows_under_bounds(&directory.join(name))?.1;
                    inclusive = true;
                    names.insert(name.to_string(), true);
                }
                None => {
                    names.insert(below.to_string(), false);
                    position = path;
                    inclusive = false;
                }
            }
        }
        Ok(names)
    }

    /// Removes the row of `path` and every row under it, where the row
    /// was last written before `before`, and the records of uploads of
    /// those paths that were written before `before` too. The record of
    /// a path with queued work stays: an upload that is out can land
    /// after `before`. Returns the rows removed.
    ///
    /// `a_file_has_the_name` says that a file took the name of the
    /// folder: the row of the file at `path`, and the record of its
    /// uploads, stay.
    pub fn remove_sync_index_tree_written_before(
        &mut self,
        path: &Path,
        before: SystemTime,
        a_file_has_the_name: bool,
    ) -> Result<usize, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        let path_text = path_to_text(path)?;
        // A comparison with no value matches no row.
        let file_text = (!a_file_has_the_name).then_some(path_text.as_str());
        let before_ms = system_time_to_millis(before)?;
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        transaction.execute(
            "DELETE FROM sync_folders
             WHERE (path_text = ?1 OR (path_text >= ?2 AND path_text < ?3))
               AND updated_at_ms < ?4",
            params![path_text, lower, upper, before_ms],
        )?;
        let removed = transaction.execute(
            "DELETE FROM sync_index
             WHERE (path_text = ?1 OR (path_text >= ?2 AND path_text < ?3))
               AND updated_at_ms < ?4",
            params![file_text, lower, upper, before_ms],
        )?;
        let old =
            upload_records_written_before(&transaction, file_text, &lower, &upper, before_ms)?;
        delete_upload_records(&transaction, &old)?;
        transaction.commit()?;
        Ok(removed)
    }

    /// Removes the row of the file `path` with the record of its
    /// uploads, and the row of a folder at that path.
    pub fn remove_sync_index(&mut self, path: &Path) -> Result<(), StateDbError> {
        self.remove_sync_index_rows(path, true)
    }

    /// [`Self::remove_sync_index`], with the row of a folder at `path`
    /// kept.
    pub fn remove_sync_index_of_file(&mut self, path: &Path) -> Result<(), StateDbError> {
        self.remove_sync_index_rows(path, false)
    }

    fn remove_sync_index_rows(
        &mut self,
        path: &Path,
        with_folder: bool,
    ) -> Result<(), StateDbError> {
        let path_text = path_to_text(path)?;
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        transaction
            .prepare_cached("DELETE FROM sync_index WHERE path_text = ?")?
            .execute(params![path_text])?;
        if with_folder {
            transaction
                .prepare_cached("DELETE FROM sync_folders WHERE path_text = ?")?
                .execute(params![path_text])?;
        }
        let record = upload_record_of(&transaction, &path_text)?;
        delete_upload_records(&transaction, record.as_slice())?;
        transaction.commit()?;
        Ok(())
    }

    /// The cloud has another folder at `folder` than the index knew. Takes the
    /// time of the cloud object off the row of each file right in it, where
    /// files have no id of their own: the new folder can hold a file of the
    /// same size and time with other content. The next look compares the
    /// content of each one time.
    fn compare_the_files_of_another_cloud_folder(
        &mut self,
        folder: &Path,
    ) -> Result<(), StateDbError> {
        let (lower, upper) = rows_under_bounds(folder)?;
        self.connection
            .prepare_cached(
                "UPDATE sync_index SET remote_modified_at_ms = NULL
                 WHERE path_text >= ?1 AND path_text < ?2 AND remote_id IS NULL
                   AND instr(substr(path_text, ?3), ?4) = 0",
            )?
            .execute(params![
                lower,
                upper,
                i64::try_from(lower.chars().count() + 1).unwrap_or(i64::MAX),
                std::path::MAIN_SEPARATOR.to_string()
            ])?;
        Ok(())
    }

    /// Takes the time of the cloud object off the row of the synced file
    /// `path` when the row holds another id than `remote_id`: the size and the
    /// time of another object do not say that it holds the same content, and
    /// the last write of the row went into another object. The row keeps the id that
    /// it had ([`Self::displaced_object`]) until that object has the path again.
    pub(crate) fn compare_another_cloud_object(
        &mut self,
        path: &Path,
        remote_id: &str,
    ) -> Result<(), StateDbError> {
        let path_text = path_to_text(path)?;
        let is_back = self
            .connection
            .prepare_cached(
                "UPDATE sync_index SET displaced_id = NULL
                 WHERE path_text = ?1 AND displaced_id = ?2",
            )?
            .execute(params![path_text, remote_id])?
            > 0;
        if is_back {
            self.forget_the_ids_of_the_folders_above(path)?;
        }
        self.connection
            .prepare_cached(
                "UPDATE sync_index SET
                     remote_modified_at_ms = NULL,
                     displaced_id = CASE WHEN ?3 THEN NULL ELSE COALESCE(displaced_id, remote_id) END
                 WHERE path_text = ?1 AND remote_id <> ?2",
            )?
            .execute(params![path_text, remote_id, is_back])?;
        Ok(())
    }

    /// The object of the file at `path` has its path again, which another folder had until now.
    /// So the ids that the folders above have in the index can be the ones of that other folder,
    /// and it can be under another name by now. With them, that rename would take this folder
    /// along with files that are not in it. The next listing of each folder gives its id.
    fn forget_the_ids_of_the_folders_above(&mut self, path: &Path) -> Result<(), StateDbError> {
        let mut forget = self
            .connection
            .prepare_cached("UPDATE sync_folders SET remote_id = NULL WHERE path_text = ?1")?;
        for folder in path.ancestors().skip(1) {
            forget.execute(params![path_to_text(folder)?])?;
        }
        Ok(())
    }

    /// The cloud object that the file at `path` synced with last, also when a look gave the
    /// row the id of another one at that path since.
    pub(crate) fn displaced_object(&self, path: &Path) -> Result<Option<String>, StateDbError> {
        let of_the_row = "SELECT COALESCE(displaced_id, remote_id) FROM sync_index
             WHERE path_text = ?1 AND hidden_since_ms IS NULL";
        let id = (self.connection.prepare_cached(of_the_row)?)
            .query_row(params![path_to_text(path)?], |row| row.get(0))
            .optional()?;
        Ok(id.flatten())
    }

    /// A look said that the objects of the files at and under `path` are alive with no path of
    /// their own: the path stands for another object. Marks their rows, and says whether one
    /// had no mark before.
    pub(crate) fn note_displaced(&mut self, path: &Path) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        let marked = self
            .connection
            .prepare_cached(
                "UPDATE sync_index SET displaced_id = remote_id
                 WHERE displaced_id IS NULL
                   AND remote_id IS NOT NULL
                   AND (path_text = ?1 OR path_text >= ?2 AND path_text < ?3)",
            )?
            .execute(params![path_to_text(path)?, lower, upper])?;
        Ok(marked > 0)
    }

    /// Whether the file at `path` synced with another object than the one that has the path now,
    /// as far as anybody knows: a look said so, or the two sides are not compared yet. The
    /// removal of what has the path is no word about such a file.
    pub(crate) fn is_displaced(&self, path: &Path) -> Result<bool, StateDbError> {
        let marked = "SELECT 1 FROM sync_index WHERE path_text = ?1 AND displaced_id IS NOT NULL";
        Ok((self.connection.prepare_cached(marked)?).exists(params![path_to_text(path)?])?)
    }

    /// The files that synced with the cloud object `id`, and whose path stands for another object
    /// or for none ([`Self::note_displaced`]).
    pub(crate) fn files_displaced_from(&self, id: &str) -> Result<Vec<PathBuf>, StateDbError> {
        let mut displaced = self.connection.prepare_cached(
            "SELECT path_text FROM sync_index WHERE displaced_id IS NOT NULL AND displaced_id = ?1",
        )?;
        let files = displaced
            .query_map(params![id], |row| row.get(0).map(path_from_text))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(files)
    }

    /// The files under `folder` for which that is so ([`Self::is_displaced`]). What a rule hides
    /// is left out: no listing takes the mark off it.
    pub(crate) fn displaced_files_under(
        &self,
        folder: &Path,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        let (lower, upper) = rows_under_bounds(folder)?;
        let mut displaced = self.connection.prepare_cached(
            "SELECT path_text FROM sync_index
             WHERE displaced_id IS NOT NULL AND hidden_since_ms IS NULL
               AND path_text >= ?1 AND path_text < ?2",
        )?;
        let files = displaced
            .query_map(params![lower, upper], |row| row.get(0).map(path_from_text))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(files)
    }

    /// Whether `folder` holds a synced file whose object is in another cloud folder than the
    /// one that the path stands for ([`Self::note_displaced`]).
    pub(crate) fn holds_files_with_no_path(&self, folder: &Path) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(folder)?;
        Ok(self
            .connection
            .prepare_cached(
                "SELECT 1 FROM sync_index
                 WHERE displaced_id = remote_id AND path_text >= ?1 AND path_text < ?2 LIMIT 1",
            )?
            .exists(params![lower, upper])?)
    }

    /// Records the id that the provider has for the cloud object of
    /// the synced file `path`. An id names one object, so a row that
    /// held it for another path gives it up, and the time of the object with
    /// it: the object is here now, and what comes to the other path is another one.
    /// With no file at that other path the row goes. A removal that waits for
    /// the path has nothing to remove then, and an equal file there is one of
    /// somebody else. A row that a scan marked, because the name left both sides,
    /// stays: it is no row of its path already.
    /// Nothing is written when the row holds the id already, and
    /// nothing when the path has no row.
    pub fn set_sync_index_remote_id(
        &mut self,
        path: &Path,
        remote_id: &str,
    ) -> Result<(), StateDbError> {
        let path_text = path_to_text(path)?;
        let changed = self
            .connection
            .prepare_cached(
                "UPDATE sync_index SET remote_id = ?1
                 WHERE path_text = ?2 AND remote_id IS NOT ?1",
            )?
            .execute(params![remote_id, path_text])?;
        if changed == 0 {
            return Ok(());
        }
        let before = self
            .connection
            .prepare_cached(
                "SELECT path_text, hidden_by_rule = 2 FROM sync_index
                 WHERE remote_id = ?1 AND path_text <> ?2",
            )?
            .query_map(params![remote_id, path_text], |row| {
                Ok((row.get(0).map(path_from_text)?, row.get(1)?))
            })?
            .collect::<Result<Vec<(PathBuf, bool)>, _>>()?;
        for (before, left_both_sides) in before {
            if left_both_sides || crate::remote_move::is_at(&before, false) {
                self.connection
                    .prepare_cached(
                        "UPDATE sync_index SET remote_id = NULL, remote_modified_at_ms = NULL
                         WHERE path_text = ?",
                    )?
                    .execute(params![path_to_text(&before)?])?;
            } else {
                self.remove_sync_index_of_file(&before)?;
            }
        }
        Ok(())
    }

    /// Records the folder `path` as synced, with the id that the
    /// provider has for its cloud folder. A row that held the id for
    /// another path goes: the folder is here now. The row also holds what
    /// tells the folder that this device has at the path from another one.
    pub fn record_synced_folder(
        &mut self,
        path: &Path,
        remote_id: &str,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let folder_here = crate::root_identity::what_tells_a_folder_inside(path);
        self.record_synced_folder_as(path, remote_id, folder_here, now)?;
        Ok(())
    }

    /// [`Self::record_synced_folder`] for a caller that knows what told the
    /// folder of this device at the time that counts. Returns whether another
    /// folder took the path since the last record.
    pub(crate) fn record_synced_folder_as(
        &mut self,
        path: &Path,
        remote_id: &str,
        folder_here: Option<String>,
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        let path_text = path_to_text(path)?;
        let known: Option<(Option<String>, Option<String>)> = self
            .connection
            .prepare_cached("SELECT remote_id, folder_here FROM sync_folders WHERE path_text = ?")?
            .query_row(params![path_text], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        // While the cloud is owed the move of a folder, what is at its old path
        // tells that folder. Another one that is there now has its own row
        // after the move.
        let folder_here = match self.row_waits_for_an_owed_move(path)? {
            true => known.as_ref().and_then(|(_, here)| here.clone()),
            false => folder_here,
        };
        let is_another = known
            .as_ref()
            .and_then(|(_, here)| here.as_ref())
            .zip(folder_here.as_ref())
            .is_some_and(|(known, here)| known != here);
        match known {
            Some((id, here)) if id.as_deref() == Some(remote_id) && here == folder_here => {
                self.end_another_folder(path)?;
                return Ok(false);
            }
            Some((Some(id), _)) if id != remote_id => {
                self.forget_the_rows_of_a_folder_that_left(path, folder_here.as_deref(), now)?;
                self.compare_the_files_of_another_cloud_folder(path)?;
                // The other one can be alive. The listing of this folder takes the mark off
                // each file that is in it.
                self.note_displaced(path)?;
            }
            // The cloud folder of these rows has another path by now.
            Some((None, _)) => self.compare_the_files_of_another_cloud_folder(path)?,
            _ => {}
        }
        let other: Option<String> = self
            .connection
            .prepare_cached(
                "SELECT path_text FROM sync_folders WHERE remote_id = ?1 AND path_text <> ?2",
            )?
            .query_row(params![remote_id, path_text], |row| row.get(0))
            .optional()?;
        if let Some(other) = other.map(path_from_text) {
            self.the_cloud_folder_left(&other, path, now)?;
        }
        self.connection.execute(
            "INSERT INTO sync_folders (path_text, remote_id, folder_here, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(path_text) DO UPDATE SET
                 remote_id = excluded.remote_id,
                 another_since_ms = CASE
                     WHEN folder_here <> excluded.folder_here THEN excluded.updated_at_ms
                     ELSE another_since_ms END,
                 folder_here = excluded.folder_here,
                 updated_at_ms = excluded.updated_at_ms",
            params![
                path_text,
                remote_id,
                folder_here,
                system_time_to_millis(now)?
            ],
        )?;
        Ok(is_another)
    }

    /// The cloud folder that the index has at `other` is at `path`. The record of
    /// `other` goes, and with it what says that this device has another folder
    /// there. The old rows go first. While rows stay, the record stays with no
    /// id: the files that they describe are compared with those of the next
    /// cloud folder there.
    fn the_cloud_folder_left(
        &mut self,
        other: &Path,
        path: &Path,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        // A disk that covers the place is no other folder of the user.
        let here = crate::volumes::are_on_one_volume(other, path)
            .then(|| crate::root_identity::what_tells_a_folder_inside(other))
            .flatten();
        self.forget_the_rows_of_a_folder_that_left(other, here.as_deref(), now)?;
        if self.sync_index_has_rows_under(other)? {
            self.connection
                .prepare_cached("UPDATE sync_folders SET remote_id = NULL WHERE path_text = ?")?
                .execute(params![path_to_text(other)?])?;
            return Ok(());
        }
        self.end_the_record_of_a_folder(other)
    }

    /// A list found the cloud folder `remote_id` at `path`, and this device does
    /// not follow it there as one rename. The folder at its old path is one of
    /// the user from here on, and no later rename of the cloud folder takes it
    /// along. While the cloud is owed a move of the old path, the id stays: that
    /// move compares it.
    pub(crate) fn the_cloud_folder_is_at(
        &mut self,
        path: &Path,
        remote_id: &str,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        match self.path_of_remote_id(remote_id)? {
            Some((other, true)) if other != path && !self.row_waits_for_an_owed_move(&other)? => {
                self.the_cloud_folder_left(&other, path, now)
            }
            _ => Ok(()),
        }
    }

    /// Records what tells the synced folder `path` of this device from another
    /// one, where the cloud gives its folders no id. A row with an id stays.
    /// Returns whether another folder took the path since the last record.
    pub(crate) fn record_synced_folder_with_no_id(
        &mut self,
        path: &Path,
        folder_here: &str,
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        if self.row_waits_for_an_owed_move(path)? {
            return Ok(false);
        }
        let known = self.folder_mark(path)?;
        if known.as_deref() == Some(folder_here) {
            self.end_another_folder(path)?;
            return Ok(false);
        }
        let changed = self
            .connection
            .prepare_cached(
                "INSERT INTO sync_folders (path_text, remote_id, folder_here, updated_at_ms)
                 VALUES (?1, NULL, ?2, ?3)
                 ON CONFLICT(path_text) DO UPDATE SET
                     another_since_ms = CASE
                         WHEN folder_here <> excluded.folder_here THEN excluded.updated_at_ms
                         ELSE another_since_ms END,
                     folder_here = excluded.folder_here,
                     updated_at_ms = excluded.updated_at_ms
                 WHERE remote_id IS NULL AND folder_here IS NOT excluded.folder_here",
            )?
            .execute(params![
                path_to_text(path)?,
                folder_here,
                system_time_to_millis(now)?
            ])?;
        Ok(known.is_some() && changed > 0)
    }

    /// Forgets the id of the cloud folder at `path`: another folder is there
    /// now. The rows of the files under it stay, unless this device has
    /// another folder there too.
    pub(crate) fn forget_synced_folder_id(
        &mut self,
        path: &Path,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let folder_here = crate::root_identity::what_tells_a_folder_inside(path);
        self.forget_the_rows_of_a_folder_that_left(path, folder_here.as_deref(), now)?;
        self.compare_the_files_of_another_cloud_folder(path)?;
        self.end_the_record_of_a_folder(path)
    }

    /// The cloud folder of `path` is another one now, or at another path. While
    /// an owed move holds the rows there, the record stays with no id: it says
    /// which folder of this device they describe, and it goes with them.
    fn end_the_record_of_a_folder(&mut self, path: &Path) -> Result<(), StateDbError> {
        let mut owed = self.name_carries()?.into_iter();
        let statement = match owed.any(|carry| path.starts_with(carry.rows_at)) {
            true => "UPDATE sync_folders SET remote_id = NULL WHERE path_text = ?",
            false => "DELETE FROM sync_folders WHERE path_text = ?",
        };
        self.connection
            .prepare_cached(statement)?
            .execute(params![path_to_text(path)?])?;
        Ok(())
    }

    /// Whether this device has at `path` the folder that the index knows
    /// there. `None` when nothing tells it: the volume does not tell its
    /// folders apart, or the folder cannot be looked at.
    pub(crate) fn is_the_folder_of_the_index(
        &self,
        path: &Path,
    ) -> Result<Option<bool>, StateDbError> {
        self.is_the_folder_of_the_rows_at(path, path)
    }

    /// Whether the folder at `candidate` is the one that the index knows at
    /// `rows_at`. `None` as for [`Self::is_the_folder_of_the_index`].
    pub(crate) fn is_the_folder_of_the_rows_at(
        &self,
        rows_at: &Path,
        candidate: &Path,
    ) -> Result<Option<bool>, StateDbError> {
        let Some(known) = self.folder_mark(rows_at)? else {
            return Ok(None);
        };
        let here = crate::root_identity::what_tells_a_folder_inside(candidate);
        Ok(here.map(|here| here == known))
    }

    /// The id that the index holds for the synced folder `path`.
    pub fn synced_folder_id(&self, path: &Path) -> Result<Option<String>, StateDbError> {
        Ok(self
            .connection
            .prepare_cached("SELECT remote_id FROM sync_folders WHERE path_text = ?")?
            .query_row(params![path_to_text(path)?], |row| row.get(0))
            .optional()?
            .flatten())
    }

    /// The names directly inside `directory` that hold the record of
    /// an upload, at the name or under it.
    pub fn upload_record_names_in(
        &self,
        directory: &Path,
    ) -> Result<std::collections::BTreeSet<String>, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        Ok(upload_records_under(&self.connection, &lower, &upper)?
            .into_iter()
            .filter_map(|record| {
                record.path[lower.len()..]
                    .split(std::path::MAIN_SEPARATOR)
                    .next()
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
            })
            .collect())
    }

    /// The names directly inside `directory` that the index holds as a
    /// synced folder, by the id of its cloud folder.
    pub fn synced_folder_names_in(&self, directory: &Path) -> Result<Vec<String>, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT substr(path_text, ?3) FROM sync_folders
             WHERE path_text >= ?1 AND path_text < ?2 AND remote_id IS NOT NULL
               AND instr(substr(path_text, ?3), ?4) = 0",
        )?;
        let names = statement
            .query_map(
                params![
                    lower,
                    upper,
                    i64::try_from(lower.chars().count() + 1).unwrap_or(i64::MAX),
                    std::path::MAIN_SEPARATOR.to_string()
                ],
                |row| row.get::<_, String>(0),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(names)
    }

    /// The synced path that the index holds the id `remote_id` under,
    /// and whether it is a folder.
    pub fn path_of_remote_id(
        &self,
        remote_id: &str,
    ) -> Result<Option<(PathBuf, bool)>, StateDbError> {
        let folder: Option<String> = self
            .connection
            .prepare_cached("SELECT path_text FROM sync_folders WHERE remote_id = ? LIMIT 1")?
            .query_row(params![remote_id], |row| row.get(0))
            .optional()?;
        if let Some(folder) = folder {
            return Ok(Some((path_from_text(folder), true)));
        }
        let file: Option<String> = self
            .connection
            .prepare_cached("SELECT path_text FROM sync_index WHERE remote_id = ? LIMIT 1")?
            .query_row(params![remote_id], |row| row.get(0))
            .optional()?;
        Ok(file.map(|file| (path_from_text(file), false)))
    }

    /// Forgets the sync index: every row, the id of each synced file
    /// and folder, each move that the cloud is owed, and each name that
    /// stands in for another. A profile that takes another folder as
    /// one of its roots starts from none of it. A row says what a file
    /// was in the pair of folders before. Read against another folder,
    /// it is a file that was deleted there, and an id of the folder
    /// before names no object of the new one. With no row, nothing is
    /// deleted on either side. One write. Returns how many rows went.
    pub fn forget_the_sync_index(&mut self) -> Result<usize, StateDbError> {
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let rows = transaction.execute("DELETE FROM sync_index", [])?;
        transaction.execute("DELETE FROM index_folders", [])?;
        transaction.execute("DELETE FROM sync_folders", [])?;
        transaction.execute("DELETE FROM name_carries", [])?;
        transaction.execute("DELETE FROM name_aliases", [])?;
        // The records of uploads that had no outcome name objects of
        // the pair of folders before.
        let prefix = constants::state::UPLOAD_RECORD_KEY_PREFIX;
        transaction.execute(
            "DELETE FROM state_entries WHERE key >= ?1 AND key < ?2",
            params![prefix, key_after_prefix(prefix)],
        )?;
        // What follows is a first sync again.
        self.first_contacts += 1;
        transaction.execute(
            "UPDATE state_entries SET value = ?1 WHERE key = ?2",
            params![
                constants::state::FIRST_SYNC_OPEN,
                constants::state::FIRST_SYNC_KEY
            ],
        )?;
        // The first sync of the folders before is gone, and its pace with it.
        // With no row that one did not begin yet.
        if rows > 0 {
            let pace = constants::state::FIRST_SYNC_AT_THE_USUAL_PACE_KEY;
            transaction.execute(
                "DELETE FROM state_entries WHERE key = ?1 AND value = ?2",
                params![pace, constants::state::USUAL_PACE_OF_THIS_FIRST_SYNC],
            )?;
            transaction.execute(
                "UPDATE state_entries SET value = ?2 WHERE key = ?1",
                params![pace, constants::state::USUAL_PACE_OF_THIS_FIRST_SYNC],
            )?;
        }
        transaction.commit()?;
        Ok(rows)
    }

    /// Forgets what the profile holds about the files of its local
    /// folder: the sync index, every queued intent, every intent that
    /// failed for good, and each open question about one path. A
    /// profile whose local folder is at another path starts from none
    /// of it. Each of them names a path of the folder before: such an
    /// intent can never run, a failure would be counted as one of the
    /// new folder, and such a row has nothing that reads it. With no
    /// row, nothing is deleted on either side, and the scan that
    /// follows compares each file one time: a file that still fails
    /// fails again. One write. Returns what went.
    pub fn forget_the_local_folder(
        &mut self,
        now: SystemTime,
    ) -> Result<ForgottenFolder, StateDbError> {
        self.in_one_write(|state_db| {
            let index_rows = state_db.forget_the_sync_index()?;
            let queued = state_db
                .connection
                .execute("DELETE FROM queue_intents", [])?;
            let failed = state_db
                .connection
                .execute("DELETE FROM failed_intents", [])?;
            state_db.withdraw_path_questions(now)?;
            Ok(ForgottenFolder {
                index_rows,
                queued,
                failed,
            })
        })
    }

    /// Closes every question about a path, and every answer to one that
    /// was given and not applied yet, as withdrawn: the history says
    /// that nothing of it was applied. For a folder that the profile no
    /// longer syncs. A `skip` of a name that the cloud folder held under
    /// another spelling ends too: another cloud folder can hold both
    /// names. Returns how many.
    pub fn withdraw_path_questions(&mut self, now: SystemTime) -> Result<usize, StateDbError> {
        self.write_decisions(
            "UPDATE pending_decisions
             SET applied_at_ms = ?1,
                 choice = 'withdrawn',
                 resolved_at_ms = COALESCE(resolved_at_ms, ?1)
             WHERE scope = ?2
               AND (applied_at_ms IS NULL
                    OR (kind = ?3 AND choice = ?4
                        AND json_extract(evidence_json, '$.' || ?5) IS NOT NULL))",
            params![
                system_time_to_millis(now)?,
                constants::decision::SCOPE_PATH,
                crate::unsyncable::DECISION_KIND,
                crate::unsyncable::OPTION_SKIP,
                crate::unsyncable::TAKEN_BY
            ],
            now,
        )
    }

    /// The same for every question of `kind`, and every answer to one
    /// that was not applied yet. Returns how many.
    pub fn withdraw_questions_of_kind(
        &mut self,
        kind: &str,
        now: SystemTime,
    ) -> Result<usize, StateDbError> {
        self.write_decisions(
            "UPDATE pending_decisions
             SET applied_at_ms = ?1,
                 choice = 'withdrawn',
                 resolved_at_ms = COALESCE(resolved_at_ms, ?1)
             WHERE kind = ?2 AND applied_at_ms IS NULL",
            params![system_time_to_millis(now)?, kind],
            now,
        )
    }

    /// [`Self::withdraw_questions_of_kind`] for the ones that have no answer.
    pub fn withdraw_open_questions_of_kind(
        &mut self,
        kind: &str,
        now: SystemTime,
    ) -> Result<usize, StateDbError> {
        self.write_decisions(
            "UPDATE pending_decisions
             SET applied_at_ms = ?1, choice = 'withdrawn', resolved_at_ms = ?1
             WHERE kind = ?2 AND applied_at_ms IS NULL AND resolved_at_ms IS NULL",
            params![system_time_to_millis(now)?, kind],
            now,
        )
    }

    /// [`Self::withdraw_questions_of_kind`] for the ones whose evidence
    /// has another value than `value` at `key`, or none.
    pub fn withdraw_questions_with_another(
        &mut self,
        kind: &str,
        key: &str,
        value: &str,
        now: SystemTime,
    ) -> Result<usize, StateDbError> {
        self.write_decisions(
            "UPDATE pending_decisions
             SET applied_at_ms = ?1,
                 choice = 'withdrawn',
                 resolved_at_ms = COALESCE(resolved_at_ms, ?1)
             WHERE kind = ?2 AND applied_at_ms IS NULL
               AND json_extract(evidence_json, '$.' || ?3) IS NOT ?4",
            params![system_time_to_millis(now)?, kind, key, value],
            now,
        )
    }

    /// Every id that the index holds, as (synced path, id, is a
    /// folder): what a provider gets back at a start.
    pub fn remote_identities(&self) -> Result<Vec<(PathBuf, String, bool)>, StateDbError> {
        let mut identities = Vec::new();
        let mut folders = self
            .connection
            .prepare("SELECT path_text, remote_id FROM sync_folders WHERE remote_id IS NOT NULL")?;
        for row in folders.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })? {
            let (path, id) = row?;
            identities.push((path_from_text(path), id, true));
        }
        let mut files = self
            .connection
            .prepare("SELECT path_text, remote_id FROM sync_index WHERE remote_id IS NOT NULL")?;
        for row in files.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })? {
            let (path, id) = row?;
            identities.push((path_from_text(path), id, false));
        }
        Ok(identities)
    }

    /// Takes each path of an owed move that is under the folder `from`
    /// to the same place under `to`: the folder has that path now on
    /// this device and in the cloud, and its rows followed it.
    pub fn rekey_name_carries_under(&mut self, from: &Path, to: &Path) -> Result<(), StateDbError> {
        let follow = |path: &Path| match path.strip_prefix(from) {
            Ok(rest) if !rest.as_os_str().is_empty() => to.join(rest),
            _ => path.to_path_buf(),
        };
        for carry in self.name_carries()? {
            let followed = NameCarry {
                new: follow(&carry.new),
                rows_at: follow(&carry.rows_at),
                cloud_at: follow(&carry.cloud_at),
            };
            if followed != carry {
                // As a second record for one path does, it replaces the first.
                self.connection.execute(
                    "UPDATE OR REPLACE name_carries
                     SET new_path_text = ?1, rows_path_text = ?2, cloud_path_text = ?3
                     WHERE new_path_text = ?4",
                    params![
                        path_to_text(&followed.new)?,
                        path_to_text(&followed.rows_at)?,
                        path_to_text(&followed.cloud_at)?,
                        path_to_text(&carry.new)?,
                    ],
                )?;
            }
        }
        Ok(())
    }

    /// Records that the entry at `carry.new` still has to go to the
    /// cloud as one move. A second record for the same path replaces
    /// the first: the cloud object is where the newer one says.
    pub fn record_name_carry(
        &mut self,
        carry: &NameCarry,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        self.connection.execute(
            "INSERT INTO name_carries
                 (new_path_text, rows_path_text, cloud_path_text, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(new_path_text) DO UPDATE SET
                 rows_path_text = excluded.rows_path_text,
                 cloud_path_text = excluded.cloud_path_text,
                 created_at_ms = excluded.created_at_ms",
            params![
                path_to_text(&carry.new)?,
                path_to_text(&carry.rows_at)?,
                path_to_text(&carry.cloud_at)?,
                system_time_to_millis(now)?
            ],
        )?;
        Ok(())
    }

    /// When the record of the move that `new` is owed was written.
    pub(crate) fn name_carry_made_at(
        &self,
        new: &Path,
    ) -> Result<Option<SystemTime>, StateDbError> {
        self.connection
            .prepare_cached("SELECT created_at_ms FROM name_carries WHERE new_path_text = ?")?
            .query_row(params![path_to_text(new)?], |row| row.get::<_, i64>(0))
            .optional()?
            .map(millis_to_system_time)
            .transpose()
    }

    /// The names that still have to go to the cloud as one move.
    pub fn name_carries(&self) -> Result<Vec<NameCarry>, StateDbError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT new_path_text, rows_path_text, cloud_path_text FROM name_carries",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut carries = Vec::new();
        for row in rows {
            let (new, rows_at, cloud_at) = row?;
            carries.push(NameCarry {
                new: path_from_text(new),
                rows_at: path_from_text(rows_at),
                cloud_at: path_from_text(cloud_at),
            });
        }
        Ok(carries)
    }

    /// Removes the record of the move that `new` was owed.
    pub fn remove_name_carry(&mut self, new: &Path) -> Result<bool, StateDbError> {
        Ok(self.connection.execute(
            "DELETE FROM name_carries WHERE new_path_text = ?",
            params![path_to_text(new)?],
        )? > 0)
    }

    /// Removes every record of a move that is owed to the cloud. A
    /// profile whose mode sends nothing to the cloud can make none of
    /// them.
    pub fn clear_name_carries(&mut self) -> Result<usize, StateDbError> {
        Ok(self.connection.execute("DELETE FROM name_carries", [])?)
    }

    /// Removes every intent of `kind` that waits at `path` or under it.
    /// A rename of the folder that a scan read as removals withdraws
    /// them this way. An intent that is in work stays: no rename is
    /// made while one is ([`Self::intents_in_the_way_at_or_under`]).
    pub fn discard_queued_of_kind_under(
        &mut self,
        path: &Path,
        kind: PendingIntentKind,
    ) -> Result<usize, StateDbError> {
        #[cfg(test)]
        DISCARDS.with(|discards| discards.set(discards.get() + 1));
        let (lower, upper) = rows_under_bounds(path)?;
        Ok(self.connection.execute(
            "DELETE FROM queue_intents
             WHERE kind = ?1 AND state = ?5
               AND (path_text = ?2 OR (path_text >= ?3 AND path_text < ?4))",
            params![
                intent_kind_label(kind),
                path_to_text(path)?,
                lower,
                upper,
                STATE_PENDING
            ],
        )?)
    }

    /// Removes the intent of `kind` that waits at `path`, and none under
    /// it. The move of a file's cloud object withdraws the deletion of
    /// the old name this way. An intent that is in work stays: a
    /// deletion that waits for a slot waits for a move of its object.
    pub fn discard_queued_of_kind_at(
        &mut self,
        path: &Path,
        kind: PendingIntentKind,
    ) -> Result<usize, StateDbError> {
        Ok(self.connection.execute(
            "DELETE FROM queue_intents WHERE kind = ?1 AND state = ?3 AND path_text = ?2",
            params![intent_kind_label(kind), path_to_text(path)?, STATE_PENDING],
        )?)
    }

    /// Removes the uploads that wait at `path` or under it, for a
    /// comparison of the folder that is queued in the same write and
    /// does their work. An upload that the user asked for (an answer to
    /// a decision) stays, and so does one that names its own cloud
    /// path: a comparison would not queue it the same way. An intent
    /// that is in work stays too.
    pub fn withdraw_waiting_uploads_under(&mut self, path: &Path) -> Result<usize, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        Ok(self.connection.execute(
            "DELETE FROM queue_intents
             WHERE kind IN (?1, ?2) AND state = ?6
               AND approved = 0 AND remote_path_text IS NULL
               AND (path_text = ?3 OR (path_text >= ?4 AND path_text < ?5))",
            params![
                intent_kind_label(PendingIntentKind::Upload),
                intent_kind_label(PendingIntentKind::Rename),
                path_to_text(path)?,
                lower,
                upper,
                STATE_PENDING
            ],
        )?)
    }

    /// Whether an intent for `path` is in work, of another kind than `but`.
    pub(crate) fn work_runs_at(
        &self,
        path: &Path,
        but: PendingIntentKind,
    ) -> Result<bool, StateDbError> {
        Ok(self
            .connection
            .prepare_cached(
                "SELECT 1 FROM queue_intents
                 WHERE path_text = ? AND state = ? AND kind <> ? LIMIT 1",
            )?
            .exists(params![
                path_to_text(path)?,
                STATE_LEASED,
                intent_kind_label(but)
            ])?)
    }

    /// How many intents at `path` and under it stand in the way of a
    /// change of that path: each intent of a kind that is not one of
    /// `waiting_is_fine`, and each intent that is in work, of any
    /// kind. An intent in work has a worker on the old path, or has
    /// changed the device already and not recorded it yet.
    pub fn intents_in_the_way_at_or_under(
        &self,
        path: &Path,
        waiting_is_fine: &[PendingIntentKind],
    ) -> Result<usize, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT kind, state, COUNT(*) FROM queue_intents
             WHERE path_text = ?1 OR (path_text >= ?2 AND path_text < ?3)
             GROUP BY kind, state",
        )?;
        let mut rows = statement.query(params![path_to_text(path)?, lower, upper])?;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            let kind = intent_kind_from_label(&row.get::<_, String>(0)?)?;
            if row.get::<_, String>(1)? == STATE_LEASED || !waiting_is_fine.contains(&kind) {
                count += usize::try_from(row.get::<_, i64>(2)?).unwrap_or(usize::MAX);
            }
        }
        Ok(count)
    }

    /// Whether a walk waits in the queue at `from`, or at a folder that the entry leaves
    /// when it goes to `to`. The walk finds nothing of the entry there.
    pub(crate) fn a_queued_walk_misses(
        &self,
        from: &Path,
        to: &Path,
    ) -> Result<bool, StateDbError> {
        for folder in from.ancestors() {
            if !crate::reconcile_walk::leaves(from, to, folder) {
                break;
            }
            let waits = self
                .connection
                .prepare_cached(
                    "SELECT 1 FROM queue_intents WHERE path_text = ?1 AND kind = ?2 AND state = ?3",
                )?
                .exists(params![
                    path_to_text(folder)?,
                    intent_kind_label(PendingIntentKind::ReconcileSubtree),
                    STATE_PENDING
                ])?;
            if waits {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether work waits in the queue under the folder `path`, a
    /// comparison of a folder included.
    pub fn work_waits_under(&self, path: &Path) -> Result<bool, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        Ok(self
            .connection
            .prepare_cached(
                "SELECT 1 FROM queue_intents
                 WHERE state = ?1 AND path_text >= ?2 AND path_text < ?3 LIMIT 1",
            )?
            .query_row(params![STATE_PENDING, lower, upper], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Takes the work that waits under the folder `from` to the same
    /// place under `to`: the folder has that name on this device now.
    /// `remote_from` and `remote_to` are the mirrors of the two in the
    /// cloud, for a row that names its own cloud path under the first.
    /// A wait for the folder is over, and its row is due now. A row
    /// that finds one of its kind at the new path joins it, with its
    /// approval.
    ///
    /// Work for the folder itself has nothing left to do and goes: the
    /// folder is here. A comparison of a folder stays, because it is
    /// about a path and not about an entry, and so does a removal that
    /// the cloud asked for, because the caller withdraws those.
    pub fn move_waiting_work_under(
        &mut self,
        from: &Path,
        to: &Path,
        (remote_from, remote_to): (&str, &str),
        now: SystemTime,
    ) -> Result<usize, StateDbError> {
        const KINDS: [PendingIntentKind; 5] = [
            PendingIntentKind::Upload,
            PendingIntentKind::Rename,
            PendingIntentKind::Delete,
            PendingIntentKind::Download,
            PendingIntentKind::CompareContent,
        ];
        let (lower, upper) = rows_under_bounds(from)?;
        let to_prefix = format!("{}{}", path_to_text(to)?, std::path::MAIN_SEPARATOR);
        let now_ms = system_time_to_millis(now)?;
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        transaction.execute(
            "DELETE FROM queue_intents
             WHERE state = ?1 AND path_text = ?2 AND kind IN (?3, ?4, ?5, ?6, ?7)",
            params![
                STATE_PENDING,
                path_to_text(from)?,
                intent_kind_label(KINDS[0]),
                intent_kind_label(KINDS[1]),
                intent_kind_label(KINDS[2]),
                intent_kind_label(KINDS[3]),
                intent_kind_label(KINDS[4]),
            ],
        )?;
        let waiting: Vec<(i64, String, String, Option<String>, i64)> = transaction
            .prepare_cached(
                "SELECT id, path_text, kind, remote_path_text, approved FROM queue_intents
                 WHERE state = ?1 AND path_text >= ?2 AND path_text < ?3
                   AND kind IN (?4, ?5, ?6, ?7, ?8)
                 ORDER BY id",
            )?
            .query_map(
                params![
                    STATE_PENDING,
                    lower,
                    upper,
                    intent_kind_label(KINDS[0]),
                    intent_kind_label(KINDS[1]),
                    intent_kind_label(KINDS[2]),
                    intent_kind_label(KINDS[3]),
                    intent_kind_label(KINDS[4]),
                ],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )?
            .collect::<Result<_, _>>()?;
        for (id, path, kind, remote_path, approved) in &waiting {
            let path = format!("{to_prefix}{}", &path[lower.len()..]);
            let at_the_new_path: Option<i64> = transaction
                .prepare_cached(&format!(
                    "SELECT id FROM queue_intents
                     WHERE path_text = ?1 AND {} AND state = ?3 LIMIT 1",
                    same_kind_of_work("?2", "kind")
                ))?
                .query_row(params![path, kind, STATE_PENDING], |row| row.get(0))
                .optional()?;
            if let Some(joined) = at_the_new_path {
                transaction.execute(
                    "UPDATE queue_intents SET approved = MAX(approved, ?1) WHERE id = ?2",
                    params![approved, joined],
                )?;
                transaction.execute("DELETE FROM queue_intents WHERE id = ?1", params![id])?;
                continue;
            }
            let remote_path = remote_path.as_ref().map(|remote| {
                match remote
                    .strip_prefix(remote_from)
                    .filter(|rest| rest.starts_with('/'))
                {
                    Some(rest) => format!("{remote_to}{rest}"),
                    None => remote.clone(),
                }
            });
            transaction
                .prepare_cached(&format!(
                    "UPDATE queue_intents
                     SET path_text = ?1, remote_path_text = ?2,
                         available_at_ms = CASE WHEN {0} THEN MIN(available_at_ms, ?3)
                                                ELSE available_at_ms END,
                         last_error = CASE WHEN {0} THEN NULL ELSE last_error END
                     WHERE id = ?4",
                    waits_for_a_folder()
                ))?
                .execute(params![path, remote_path, now_ms, id])?;
        }
        transaction.commit()?;
        Ok(waiting.len())
    }

    /// Makes the work at `path` and under it that waits for a folder
    /// (`FOLDER_WAIT_REASONS`) due now, with no reason left on it: what
    /// it waited for came, or the wait is over.
    pub fn end_folder_waits_under(
        &mut self,
        path: &Path,
        now: SystemTime,
    ) -> Result<usize, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        Ok(self.connection.execute(
            &format!(
                "UPDATE queue_intents
                 SET available_at_ms = MIN(available_at_ms, ?1), last_error = NULL
                 WHERE state = ?2 AND {}
                   AND (path_text = ?3 OR (path_text >= ?4 AND path_text < ?5))",
                waits_for_a_folder()
            ),
            params![
                system_time_to_millis(now)?,
                STATE_PENDING,
                path_to_text(path)?,
                lower,
                upper
            ],
        )?)
    }

    /// Puts the work at `folder` and under it off until `until`, for
    /// `reason`. A row that has a reason of its own keeps it, and its time. So
    /// does a scan: it is no work on one entry.
    pub fn put_off_work_under(
        &mut self,
        folder: &Path,
        until: SystemTime,
        reason: &str,
    ) -> Result<usize, StateDbError> {
        let (lower, upper) = rows_under_bounds(folder)?;
        Ok(self
            .connection
            .prepare_cached(
                "UPDATE queue_intents SET available_at_ms = ?1, last_error = ?2
                 WHERE state = ?3 AND kind <> ?4 AND available_at_ms < ?1
                   AND (last_error IS NULL OR last_error = ?2)
                   AND (path_text = ?5 OR (path_text >= ?6 AND path_text < ?7))",
            )?
            .execute(params![
                system_time_to_millis(until)?,
                sanitize_persisted_error(reason),
                STATE_PENDING,
                intent_kind_label(PendingIntentKind::ReconcileSubtree),
                path_to_text(folder)?,
                lower,
                upper
            ])?)
    }

    /// Ends each wait for `reason`: the work is due now, with no reason left
    /// on it.
    pub fn wake_work_that_waits_for(
        &mut self,
        reason: &str,
        now: SystemTime,
    ) -> Result<usize, StateDbError> {
        Ok(self
            .connection
            .prepare_cached(
                "UPDATE queue_intents
                 SET available_at_ms = MIN(available_at_ms, ?1), last_error = NULL
                 WHERE state = ?2 AND last_error = ?3",
            )?
            .execute(params![
                system_time_to_millis(now)?,
                STATE_PENDING,
                sanitize_persisted_error(reason),
            ])?)
    }

    /// Queues a walk of `folder` that waits until `at`, with `reason` on
    /// it from the start. The walk that is queued for the folder takes
    /// both, so the folder has one row.
    pub fn queue_walk_that_waits(
        &mut self,
        folder: &Path,
        reason: &str,
        at: SystemTime,
    ) -> Result<(), StateDbError> {
        self.enqueue_intents_coalesced(
            &[(
                folder.to_path_buf(),
                PendingIntentKind::ReconcileSubtree,
                at,
            )],
            crate::safeguards::IntentSource::ReconcileBacklog,
        )?;
        self.connection.execute(
            "UPDATE queue_intents SET available_at_ms = ?1, last_error = ?2
             WHERE path_text = ?3 AND kind = ?4 AND state = ?5",
            params![
                system_time_to_millis(at)?,
                sanitize_persisted_error(reason),
                path_to_text(folder)?,
                intent_kind_label(PendingIntentKind::ReconcileSubtree),
                STATE_PENDING
            ],
        )?;
        Ok(())
    }

    /// Asks for each row that waits for the ignore rules of its folder
    /// why it still waits. A row with an answer takes it as its reason.
    /// One with none is due now, with no reason left on it. Returns the
    /// path and the kind of each row whose wait is over.
    pub fn end_waits_for_unknown_rules(
        &mut self,
        now: SystemTime,
        still_waits: impl Fn(&Path, PendingIntentKind) -> Option<String>,
    ) -> Result<Vec<(PathBuf, PendingIntentKind)>, StateDbError> {
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let waiting: Vec<(i64, String, String)> = transaction
            .prepare_cached(&format!(
                "SELECT id, path_text, kind FROM queue_intents
                 WHERE state = '{STATE_PENDING}' AND {}",
                waits_for_unknown_rules()
            ))?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?;
        let now_ms = system_time_to_millis(now)?;
        let mut over = Vec::new();
        for (id, path_text, kind) in waiting {
            let path = path_from_text(path_text);
            let kind = intent_kind_from_label(&kind)?;
            if let Some(reason) = still_waits(&path, kind) {
                transaction
                    .prepare_cached("UPDATE queue_intents SET last_error = ?1 WHERE id = ?2")?
                    .execute(params![sanitize_persisted_error(&reason), id])?;
                continue;
            }
            transaction
                .prepare_cached(
                    "UPDATE queue_intents
                     SET available_at_ms = MIN(available_at_ms, ?1), last_error = NULL
                     WHERE id = ?2",
                )?
                .execute(params![now_ms, id])?;
            over.push((path, kind));
        }
        transaction.commit()?;
        Ok(over)
    }

    /// Since when the oldest intent that is in work at `path` or under
    /// it was due. `None` when no intent is in work there: an intent
    /// that waits in the queue for its next try is not work that runs.
    /// A comparison of a folder is left out, because it records nothing
    /// by the path of an entry.
    ///
    /// The queue does not keep the time at which work began (the time
    /// of a lease is renewed while the work runs). An intent is leased
    /// when it is due, so the time from which it was due says how long
    /// the work has run, or a little more.
    pub fn work_in_progress_since_at_or_under(
        &self,
        path: &Path,
    ) -> Result<Option<SystemTime>, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        let due_ms = self.connection.query_row(
            "SELECT MIN(available_at_ms) FROM queue_intents
             WHERE state = ?1 AND kind <> ?2
               AND (path_text = ?3 OR (path_text >= ?4 AND path_text < ?5))",
            params![
                STATE_LEASED,
                intent_kind_label(PendingIntentKind::ReconcileSubtree),
                path_to_text(path)?,
                lower,
                upper
            ],
            |row| row.get::<_, Option<i64>>(0),
        )?;
        due_ms.map(millis_to_system_time).transpose()
    }

    /// The failures that a whole-scope scan of `root` that began at
    /// `began` may end, as (id, path): written before the scan began,
    /// with no queue row at their path or at a folder above it under
    /// `root`. A scan that queues one intent for a folder does not
    /// compare what the folder holds. A rename keeps its failure while
    /// the cloud is owed its move ([`Self::record_name_carry`]): the
    /// row names the new path only.
    pub fn failures_a_scan_may_end(
        &self,
        root: &Path,
        began: SystemTime,
    ) -> Result<Vec<(i64, PathBuf)>, StateDbError> {
        let mut statement = self.connection.prepare(
            "SELECT failed.id, failed.path_text FROM failed_intents AS failed
             WHERE failed.failed_at_ms < ?1
               AND NOT EXISTS (
                   SELECT 1 FROM name_carries WHERE new_path_text = failed.path_text
               )
             ORDER BY failed.id",
        )?;
        let rows = statement.query_map(params![system_time_to_millis(began)?], |row| {
            Ok((row.get::<_, i64>(0)?, path_from_text(row.get(1)?)))
        })?;
        let failures: Vec<(i64, PathBuf)> = rows.collect::<Result<_, _>>()?;
        let mut queued = self
            .connection
            .prepare_cached("SELECT 1 FROM queue_intents WHERE path_text = ? LIMIT 1")?;
        let mut may_end = Vec::with_capacity(failures.len());
        for (id, path) in failures {
            let mut owed = false;
            for folder in path.ancestors().take_while(|folder| *folder != root) {
                if queued.exists(params![path_to_text(folder)?])? {
                    owed = true;
                    break;
                }
            }
            if !owed {
                may_end.push((id, path));
            }
        }
        Ok(may_end)
    }

    /// Ends the failures `ids`. Returns how many ended.
    pub fn end_failures(&mut self, ids: &[i64]) -> Result<usize, StateDbError> {
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let mut ended = 0;
        {
            let mut statement =
                transaction.prepare_cached("DELETE FROM failed_intents WHERE id = ?")?;
            for id in ids {
                ended += statement.execute(params![id])?;
            }
        }
        transaction.commit()?;
        Ok(ended)
    }

    /// Ends the failures of `paths`: a file synced at each of them, or
    /// a download found the file here and the cloud file in sync.
    /// Returns how many ended.
    pub fn end_failures_at(&mut self, paths: &[&Path]) -> Result<usize, StateDbError> {
        let transaction = Atomic::begin(&mut self.connection, self.batch_open)?;
        let mut ended = 0;
        {
            let mut statement =
                transaction.prepare_cached("DELETE FROM failed_intents WHERE path_text = ?")?;
            for path in paths {
                ended += statement.execute(params![path_to_text(path)?])?;
            }
        }
        transaction.commit()?;
        Ok(ended)
    }

    /// Prunes terminally-failed intent records: those older than the
    /// retention window, plus any beyond the newest-N cap. Keeps the
    /// durable DB bounded after a large failure burst (e.g. a revoked
    /// OAuth token finalizing an entire backlog). Returns rows removed.
    pub fn prune_failed_intents(&mut self, now: SystemTime) -> Result<usize, StateDbError> {
        let now_ms = system_time_to_millis(now)?;
        let cutoff = now_ms.saturating_sub(
            i64::try_from(constants::state::FAILED_INTENT_RETENTION_MILLIS).unwrap_or(i64::MAX),
        );
        let mut pruned = self.connection.execute(
            "DELETE FROM failed_intents WHERE failed_at_ms < ?",
            params![cutoff],
        )?;
        // Bounded row cap: keep only the newest N by (failed_at_ms, id).
        let cap = i64::try_from(constants::state::MAX_FAILED_INTENTS_RETAINED).unwrap_or(i64::MAX);
        pruned += self.connection.execute(
            "DELETE FROM failed_intents
             WHERE id NOT IN (
                 SELECT id FROM failed_intents
                 ORDER BY failed_at_ms DESC, id DESC
                 LIMIT ?
             )",
            params![cap],
        )?;
        Ok(pruned)
    }
}

/// The marks of a transfer that waits for room, in the cloud or on
/// this device. Each of those waits has its own end, and the status
/// names it on its own.
const ROOM_WAIT_PREFIXES: [&str; 3] = [
    constants::engine::CLOUD_FULL_WAIT_PREFIX,
    constants::engine::DEVICE_FULL_WAIT_PREFIX,
    constants::engine::DEVICE_FULL_WRITE_WAIT_PREFIX,
];

/// The stored reasons of the waits for a folder that is not at its
/// path in the cloud: for what the feed says of it, and for its rename
/// on this device.
const FOLDER_WAIT_REASONS: [&str; 3] = [
    constants::engine::FOLDER_NEWS_WAIT_REASON,
    constants::engine::FOLDER_RENAME_WAIT_REASON,
    constants::engine::FOLDER_RENAME_WAITS_FOR_WORK_REASON,
];

/// An earlier version put this one on rows, which an update keeps.
const WAITS_FOR_THE_FIRST_SCAN: &str = "waiting for startup reconstruction reconcile";
pub(crate) const WAITS_FOR_ITS_PATH: &str = "waiting for in-flight work on the same path";
pub(crate) const WAITS_FOR_A_PLACE: &str = "waiting for planner permit";
pub(crate) const WAITS_AFTER_ITS_BATCH: &str =
    "requeued unprocessed remainder of an interrupted lease batch";
/// What a row can wait for before it starts. A row has one of these only when
/// no failure is left on it, so its tries say nothing about the next one.
pub(crate) const ADMISSION_WAITS: [&str; 4] = [
    WAITS_FOR_THE_FIRST_SCAN,
    WAITS_FOR_ITS_PATH,
    WAITS_FOR_A_PLACE,
    WAITS_AFTER_ITS_BATCH,
];

/// The stored reasons of the waits that end by themselves: the one for
/// the look at the cloud root, those of a
/// deletion, the wait of work for the capitals of its folder, the
/// wait of a download for the move of its folder, the waits for a
/// folder that is not at its path in the cloud, the wait for the
/// ignore rules of a folder, the wait of a scan for its turn, the wait for
/// the other files of a git repository or for the older version of a file, the wait of a
/// download for the folder that has its name, and the wait until git is done there.
const SELF_ENDING_WAIT_REASONS: [&str; 15] = [
    constants::engine::FOLDER_HAS_THE_NAME_WAIT_REASON,
    constants::conflict::OLDER_VERSION_WAIT_REASON,
    constants::engine::CLOUD_ROOT_WAIT_REASON,
    constants::engine::CLOUD_REMOVAL_WAIT_REASON,
    constants::engine::IGNORE_RULES_WAIT_REASON,
    constants::engine::RENAME_HALF_WAIT_REASON,
    constants::engine::RENAME_HALF_SCAN_WAIT_REASON,
    constants::engine::SCAN_TURN_WAIT_REASON,
    constants::engine::SPELLING_WAIT_REASON,
    constants::engine::DOWNLOAD_FOLDER_WAIT_REASON,
    constants::engine::REPOSITORY_ORDER_WAIT_REASON,
    constants::engine::GIT_WAIT_REASON,
    FOLDER_WAIT_REASONS[0],
    FOLDER_WAIT_REASONS[1],
    FOLDER_WAIT_REASONS[2],
];

/// Whether a stored error marks a wait that is no failure of the file:
/// room in the cloud or on this device, a file that has to stay the
/// same, a cloud that is still removing, a transfer or a walk that can
/// find the new name of the file, a folder that has to take the
/// capitals of the cloud, a folder that can have another name here or
/// in the cloud, the ignore rules of a folder that are not read yet.
/// Such a row is never blocked, and a requeue that is no try keeps the
/// mark, which the status, the blocked count, and the end of the wait
/// read.
pub(crate) fn is_wait_mark(last_error: &str) -> bool {
    SELF_ENDING_WAIT_REASONS.contains(&last_error)
        || ROOM_WAIT_PREFIXES
            .iter()
            .chain([&constants::engine::SOURCE_CHANGED_WAIT_PREFIX])
            .any(|prefix| last_error.starts_with(prefix))
}

/// SQL that holds for a row that waits for a folder that is not at its
/// path in the cloud.
fn waits_for_a_folder() -> String {
    format!(
        "last_error IN ({})",
        FOLDER_WAIT_REASONS
            .map(|reason| format!("'{}'", reason.replace('\'', "''")))
            .join(", ")
    )
}

/// SQL that holds when `last_error` does not start with `prefix`.
fn without_prefix(prefix: &str) -> String {
    format!(
        "substr(last_error, 1, {}) <> '{}'",
        prefix.len(),
        prefix.replace('\'', "''")
    )
}

/// How the stored reason starts of a row that waits in a folder whose
/// ignore rules are not known.
const UNKNOWN_RULES_PREFIXES: [&str; 2] = [
    constants::engine::UNREAD_IGNORE_FILE_PREFIX,
    constants::engine::UNLISTED_FOLDER_PREFIX,
];

/// How the reason starts of a row that waits until the user repairs or ends
/// something else, which the rest of the reason names. It is blocked from its
/// first moment.
const BLOCKED_BY_THEIR_REASON: [&str; 2] = [
    constants::engine::REPOSITORY_BLOCKED_PREFIX,
    constants::engine::GIT_WAIT_LASTS_PREFIX,
];

/// Whether a stored error is the reason of such a row. A requeue that is
/// no try keeps it, as it keeps a wait mark.
pub(crate) fn is_unknown_rules_mark(last_error: &str) -> bool {
    UNKNOWN_RULES_PREFIXES
        .iter()
        .any(|prefix| last_error.starts_with(prefix))
}

/// SQL that holds for a row that waits in a folder whose ignore rules
/// are not known. It counts no try, and it is blocked from the start:
/// the wait ends when the user repairs what stops the read.
fn waits_for_unknown_rules() -> String {
    format!(
        "({})",
        UNKNOWN_RULES_PREFIXES
            .map(|prefix| format!(
                "substr(last_error, 1, {}) = '{}'",
                prefix.len(),
                prefix.replace('\'', "''")
            ))
            .join(" OR ")
    )
}

/// Rows that are blocked, as SQL: pending, and [`cannot_sync`].
fn blocked_predicate() -> String {
    format!("state = '{STATE_PENDING}' AND {}", cannot_sync())
}

/// Rows with a reason that stopped them, as SQL, also while one is tried
/// again: either in a folder whose ignore rules are not known, or failed at least
/// `BLOCKED_AFTER_ATTEMPTS` times and not a row that waits
/// (`is_wait_mark`). Looks that only waited count too, once the next one
/// is `BLOCKED_AFTER_WAIT_SECONDS` after the row came in.
fn cannot_sync() -> String {
    // A transfer that waits for its file to stay the same is not
    // blocked: nothing stops it but the program that writes the file.
    // One that waits until the user repairs or ends something is.
    // Nor is a deletion that waits for the cloud to stop removing, for
    // a transfer of its size, or for a walk, nor work that waits for
    // its folder, nor work that the cloud refused for a rate limit: each wait
    // ends by itself. A row that waits for its turn has no failure any more:
    // what ended a wait, or another cloud folder, took it away.
    format!(
        "last_error IS NOT NULL
         AND ({} OR {} OR (attempt_count + wait_count >= {tries}
                     AND (attempt_count >= {tries}
                          OR available_at_ms - enqueued_at_ms >= {})
                     AND {} AND {}
                     AND last_error NOT IN ('{}')))",
        waits_for_unknown_rules(),
        is_blocked_by_its_reason(),
        constants::state::BLOCKED_AFTER_WAIT_SECONDS * 1_000,
        is_no_wait(),
        without_prefix(constants::engine::RATE_LIMIT_WAIT_PREFIX),
        ADMISSION_WAITS.join("', '"),
        tries = constants::state::BLOCKED_AFTER_ATTEMPTS,
    )
}

/// [`DurableStateDb::has_old_work`], as SQL. Few rows run at one time. A row
/// that runs keeps the reason of its last wait, and only the one of a file
/// that changed says that this try can fail the same way. The rows that were
/// due first came in first, so the look at the others ends at the first of
/// them, or after so many that wait. A request that came in while the file
/// is sent has a row of its own, which says nothing more than the first.
fn old_work_query() -> String {
    const ROWS: usize = 1_000;
    format!(
        "SELECT EXISTS (
             SELECT 1 FROM queue_intents
             WHERE state = '{STATE_LEASED}' AND kind <> ?1 AND enqueued_at_ms <= ?2
               AND attempt_count < ?4
               AND (last_error IS NULL OR {}))
         OR EXISTS (
             SELECT 1 FROM (
                 SELECT path_text, kind, state, last_error, enqueued_at_ms, attempt_count
                 FROM queue_intents
                 WHERE available_at_ms <= ?3
                 ORDER BY available_at_ms, id LIMIT {ROWS}) AS due
             WHERE state = '{STATE_PENDING}' AND kind <> ?1 AND enqueued_at_ms <= ?2
               AND attempt_count < ?4
               AND (last_error IS NULL OR ({} AND NOT {} AND NOT {}))
               AND NOT EXISTS (
                   SELECT 1 FROM queue_intents AS runs
                   WHERE runs.path_text = due.path_text AND runs.state = '{STATE_LEASED}'))",
        without_prefix(constants::engine::SOURCE_CHANGED_WAIT_PREFIX),
        is_no_wait(),
        waits_for_unknown_rules(),
        is_blocked_by_its_reason()
    )
}

/// SQL that holds for a row that waits until the user repairs or ends something else.
fn is_blocked_by_its_reason() -> String {
    let begins = BLOCKED_BY_THEIR_REASON
        .map(|prefix| format!("substr(last_error, 1, {}) = '{prefix}'", prefix.len()));
    format!("({})", begins.join(" OR "))
}

/// SQL that holds for a stored error that marks no wait ([`is_wait_mark`]).
fn is_no_wait() -> String {
    let waits: Vec<String> = ROOM_WAIT_PREFIXES
        .iter()
        .chain([&constants::engine::SOURCE_CHANGED_WAIT_PREFIX])
        .map(|prefix| without_prefix(prefix))
        .chain(
            SELF_ENDING_WAIT_REASONS
                .iter()
                .map(|reason| format!("last_error <> '{}'", reason.replace('\'', "''"))),
        )
        .collect();
    waits.join(" AND ")
}

/// Rows that wait in a retry backoff, as SQL: pending, not due, failed
/// before or in a folder whose ignore rules are not known, and not a
/// transfer that waits for room in the cloud or on this device (each of
/// those waits has its own end).
fn waiting_retry_predicate() -> String {
    let waits: Vec<String> = ROOM_WAIT_PREFIXES
        .iter()
        .map(|prefix| without_prefix(prefix))
        .collect();
    format!(
        "state = '{STATE_PENDING}' AND available_at_ms > ?1
         AND (attempt_count + wait_count > 0 OR {} OR NOT ({}))
         AND (last_error IS NULL OR ({}))",
        waits_for_unknown_rules(),
        without_prefix(constants::engine::RATE_LIMIT_WAIT_PREFIX),
        waits.join(" AND ")
    )
}

/// A new event for `path_text` at `observed_at`: the retries of that
/// path are due now. What stopped them (a file that could not be read,
/// a target that was locked) may be gone, and the event is the only
/// sign of that the daemon gets. A row whose last try is younger than
/// the grace is left alone: the event is most likely the trace of that
/// try, and waking on it would retry in a loop with no backoff.
fn wake_retries_of(
    connection: &Connection,
    path_text: &str,
    observed_at: SystemTime,
) -> Result<usize, StateDbError> {
    let now_ms = system_time_to_millis(observed_at)?;
    let grace_ms = i64::try_from(constants::state::RETRY_WAKE_GRACE_MILLIS).unwrap_or(i64::MAX);
    Ok(connection
        .prepare_cached(&format!(
            "UPDATE queue_intents SET available_at_ms = ?1
             WHERE path_text = ?2 AND {}
               AND last_attempt_at_ms IS NOT NULL AND last_attempt_at_ms <= ?3",
            waiting_retry_predicate()
        ))?
        .execute(params![now_ms, path_text, now_ms.saturating_sub(grace_ms)])?)
}

/// A program saved a file with a rename while the upload `id` of the file waits for its next
/// try, or wrote into one that waits after a rename. No try of an upload leaves such an
/// event, so this is a change of the file, and the upload is due with it. After a failed try
/// it is due at the end of the grace of [`wake_retries_of`], and not at the end of a wait
/// that can have grown to minutes.
fn wake_an_upload_of_a_save(
    connection: &Connection,
    id: i64,
    observed_at: SystemTime,
) -> Result<(), StateDbError> {
    let grace_ms = i64::try_from(constants::state::RETRY_WAKE_GRACE_MILLIS).unwrap_or(i64::MAX);
    connection
        .prepare_cached(&format!(
            "UPDATE queue_intents
             SET available_at_ms = MIN(available_at_ms, MAX(?1, last_attempt_at_ms + ?3))
             WHERE id = ?2 AND {} AND last_attempt_at_ms IS NOT NULL",
            waiting_retry_predicate()
        ))?
        .execute(params![system_time_to_millis(observed_at)?, id, grace_ms])?;
    Ok(())
}

/// A new event for `path_text`, or a scan that asks for it: a transfer
/// that waits because its file changed while it was read is due now. An
/// event comes when the file stays the same, so it is no trace of the
/// try, and the grace of [`wake_retries_of`] does not apply: a file
/// whose writer stopped a moment after the try would otherwise wait out
/// a delay that grew while the writer wrote. A scan is rare, so a try
/// that it starts on a file that still changes costs one read.
fn wake_waits_for_a_quiet_file(
    connection: &Connection,
    path_text: &str,
    observed_at: SystemTime,
) -> Result<usize, StateDbError> {
    wake_waits_with_prefix(
        connection,
        path_text,
        observed_at,
        constants::engine::SOURCE_CHANGED_WAIT_PREFIX,
    )
}

/// The waits of `path_text` whose stored error starts with `prefix` are
/// due at `observed_at`.
fn wake_waits_with_prefix(
    connection: &Connection,
    path_text: &str,
    observed_at: SystemTime,
    prefix: &str,
) -> Result<usize, StateDbError> {
    Ok(connection
        .prepare_cached(
            "UPDATE queue_intents SET available_at_ms = ?1
             WHERE path_text = ?2 AND state = ?3 AND available_at_ms > ?1
               AND substr(last_error, 1, ?4) = ?5",
        )?
        .execute(params![
            system_time_to_millis(observed_at)?,
            path_text,
            STATE_PENDING,
            prefix.len() as i64,
            prefix
        ])?)
}

/// SQL that holds when the kinds `one` and `other` are the same work at a path. An upload
/// and a rename of a path are both an upload of the file at the path: the watcher reports a
/// save that a program made with a rename as one, and a scan that finds the file as the other.
fn same_kind_of_work(one: &str, other: &str) -> String {
    let [upload, rename] =
        [PendingIntentKind::Upload, PendingIntentKind::Rename].map(intent_kind_label);
    let sends = format!("IN ('{upload}', '{rename}')");
    format!("({one} = {other} OR ({one} {sends} AND {other} {sends}))")
}

/// The row `id` waits again, and takes in each other waiting row of its path that does the
/// same work. A row in work takes no request in, so one that came meanwhile has a row of
/// its own. When the work ends with no result, the path has one row again, and a file that
/// cannot sync counts one time.
///
/// The row takes the better place and the higher approval, as a waiting row does that a
/// request joins. The tries stay, as they do there: a file that changes during each try is
/// blocked too after some of them. The row is due with the request, and not before
/// `not_before`. Each try reads the file as it is then.
///
/// Two removals stay apart. The time of a removal is evidence: it says what synced after it,
/// and if the user asked for it or Vapor queued it again. So do two scans: the one in work
/// can have passed a folder before the change that the other one is for.
///
/// Returns the rows that left the queue.
fn take_in_what_was_asked_meanwhile(
    connection: &Connection,
    id: i64,
    not_before: Option<SystemTime>,
) -> Result<Vec<i64>, StateDbError> {
    let not_before_ms = not_before.map_or(Ok(0), system_time_to_millis)?;
    let [scan, removal, cloud_removal] = [
        PendingIntentKind::ReconcileSubtree,
        PendingIntentKind::Delete,
        PendingIntentKind::ApplyRemoteDelete,
    ]
    .map(intent_kind_label);
    let asked: Vec<i64> = connection
        .prepare_cached(&format!(
            "SELECT asked.id
             FROM queue_intents AS here
             JOIN queue_intents AS asked
               ON asked.path_text = here.path_text
              AND {}
              AND asked.remote_path_text IS here.remote_path_text
             WHERE here.id = ?1 AND here.state = ?2
               AND here.kind NOT IN ('{scan}', '{removal}', '{cloud_removal}')
               AND asked.id <> here.id AND asked.state = ?2",
            same_kind_of_work("here.kind", "asked.kind")
        ))?
        .query_map(params![id, STATE_PENDING], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for other in &asked {
        connection
            .prepare_cached(
                "UPDATE queue_intents AS here
                 SET priority_rank = MIN(here.priority_rank, asked.priority_rank),
                     approved = MAX(here.approved, asked.approved),
                     attempt_count = MAX(here.attempt_count, asked.attempt_count),
                     wait_count = MAX(here.wait_count, asked.wait_count),
                     available_at_ms =
                         MIN(here.available_at_ms, MAX(asked.available_at_ms, ?3))
                 FROM queue_intents AS asked
                 WHERE here.id = ?1 AND asked.id = ?2",
            )?
            .execute(params![id, other, not_before_ms])?;
        connection
            .prepare_cached("DELETE FROM queue_intents WHERE id = ?1")?
            .execute(params![other])?;
    }
    Ok(asked)
}

fn insert_intent(
    connection: &Connection,
    path: &Path,
    kind: PendingIntentKind,
    enqueued_at: SystemTime,
    available_at: SystemTime,
    source: crate::safeguards::IntentSource,
) -> Result<i64, StateDbError> {
    let enqueued_at_ms = system_time_to_millis(enqueued_at)?;
    let available_at_ms = system_time_to_millis(available_at)?;
    let priority_rank = crate::safeguards::durable_intent_priority_rank(path, kind, source);
    connection
        .prepare_cached(
            "INSERT INTO queue_intents (
                path_text,
                kind,
                state,
                priority_rank,
                enqueued_at_ms,
                available_at_ms,
                leased_at_ms,
                attempt_count,
                last_error
            ) VALUES (?, ?, ?, ?, ?, ?, NULL, 0, NULL)",
        )?
        .execute(params![
            path_to_text(path)?,
            intent_kind_label(kind),
            STATE_PENDING,
            i64::from(priority_rank),
            enqueued_at_ms,
            available_at_ms
        ])?;
    Ok(connection.last_insert_rowid())
}

/// One answer the user can give to a decision.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DecisionOption {
    pub key: String,
    pub label: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecisionScope {
    /// One path.
    Path,
    /// The whole profile is waiting.
    Profile,
}

impl DecisionScope {
    pub fn label(self) -> &'static str {
        match self {
            DecisionScope::Path => constants::decision::SCOPE_PATH,
            DecisionScope::Profile => constants::decision::SCOPE_PROFILE,
        }
    }

    fn parse(text: &str) -> Result<Self, StateDbError> {
        match text {
            constants::decision::SCOPE_PATH => Ok(Self::Path),
            constants::decision::SCOPE_PROFILE => Ok(Self::Profile),
            other => Err(StateDbError::InvalidStateValue(format!(
                "decision scope {other:?}"
            ))),
        }
    }
}

/// What the status of a profile says about its questions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecisionsTally {
    /// The questions that wait for an answer.
    pub open: u64,
    /// Goes up at each change of a question: one that comes, is
    /// answered, opens again, gets other words, or ends. 0 before the
    /// first.
    pub revision: u64,
}

/// A durable question: an irreversible action whose evidence is
/// ambiguous, parked until the user answers. Lives in the profile's
/// state DB; `vapor decisions` reads and resolves it with or without a
/// running daemon, and the daemon applies the answer on its next tick.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionRecord {
    pub id: i64,
    pub kind: String,
    pub scope: DecisionScope,
    pub path: Option<PathBuf>,
    pub question: String,
    pub options: Vec<DecisionOption>,
    pub evidence: serde_json::Value,
    pub created_at: SystemTime,
    pub resolved_at: Option<SystemTime>,
    pub choice: Option<String>,
    pub applied_at: Option<SystemTime>,
}

/// A decision at a path that is not applied yet
/// ([`DurableStateDb::open_decision_question`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionAtPath {
    pub id: i64,
    pub question: String,
    /// The user answered, and the answer has not acted yet.
    pub answered: bool,
}

impl DecisionRecord {
    pub fn is_open(&self) -> bool {
        self.resolved_at.is_none()
    }

    /// Whether the two ask the same question, of what can change in an
    /// open one.
    fn asks_what(&self, other: &Self) -> bool {
        (&self.question, &self.options, &self.evidence)
            == (&other.question, &other.options, &other.evidence)
    }

    /// Answered, and not applied, closed, or withdrawn yet.
    pub fn waits_to_be_applied(&self) -> bool {
        self.resolved_at.is_some() && self.applied_at.is_none()
    }
}

impl DurableStateDb {
    /// Opens a decision. Returns its id.
    #[allow(clippy::too_many_arguments)]
    pub fn create_decision(
        &mut self,
        kind: &str,
        scope: DecisionScope,
        path: Option<&Path>,
        question: &str,
        options: &[DecisionOption],
        evidence: &serde_json::Value,
        now: SystemTime,
    ) -> Result<i64, StateDbError> {
        let path_text = path.map(path_to_text).transpose()?;
        let options_json = serde_json::to_string(options)
            .map_err(|error| StateDbError::InvalidStateValue(error.to_string()))?;
        let evidence_json = serde_json::to_string(evidence)
            .map_err(|error| StateDbError::InvalidStateValue(error.to_string()))?;
        let created_at_ms = system_time_to_millis(now)?;
        self.in_one_write(|db| {
            db.connection.execute(
                "INSERT INTO pending_decisions
                     (kind, scope, path_text, question, options_json, evidence_json, created_at_ms)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![
                    kind,
                    scope.label(),
                    path_text,
                    question,
                    options_json,
                    evidence_json,
                    created_at_ms
                ],
            )?;
            // Before the step, which can insert a row of its own.
            let id = db.connection.last_insert_rowid();
            db.step_decisions_revision(1, now)?;
            Ok(id)
        })
    }

    /// The open decisions of `kind` that name a path, each with the text
    /// at `key` of its evidence. A read of the index of open decisions:
    /// no row when none is open. SQLite reads each evidence to find the
    /// value, and Rust parses none of it.
    pub fn open_decision_paths(
        &self,
        kind: &str,
        key: &str,
    ) -> Result<Vec<(PathBuf, Option<String>)>, StateDbError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text, json_extract(evidence_json, '$.' || ?2) FROM pending_decisions
             WHERE applied_at_ms IS NULL AND resolved_at_ms IS NULL AND kind = ?1
               AND path_text IS NOT NULL
             ORDER BY id",
        )?;
        let rows = statement.query_map(params![kind, key], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        let mut found = Vec::new();
        for row in rows {
            let (path, value) = row?;
            found.push((path_from_text(path), value));
        }
        Ok(found)
    }

    /// The paths of the decisions of `kind` whose evidence has a text at
    /// `key`, each with that text, the oldest first: the open ones, and
    /// the ones that the user answered with `choice`. The flag says
    /// that a question has that answer.
    pub fn decision_paths_with(
        &self,
        kind: &str,
        key: &str,
        choice: &str,
    ) -> Result<Vec<(PathBuf, String, bool)>, StateDbError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text, json_extract(evidence_json, '$.' || ?2), choice IS NOT NULL
             FROM pending_decisions
             WHERE kind = ?1 AND path_text IS NOT NULL AND (choice IS NULL OR choice = ?3)
               AND json_extract(evidence_json, '$.' || ?2) IS NOT NULL
             ORDER BY id",
        )?;
        let rows = statement.query_map(params![kind, key, choice], |row| {
            Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?))
        })?;
        let mut found = Vec::new();
        for row in rows {
            let (path, value, answered) = row?;
            found.push((path_from_text(path), value, answered));
        }
        Ok(found)
    }

    /// The decision of `kind` at `path` that is not applied yet: open,
    /// or answered with its answer still to act. Read with no parse of
    /// its evidence.
    pub fn open_decision_question(
        &self,
        kind: &str,
        path: &Path,
    ) -> Result<Option<QuestionAtPath>, StateDbError> {
        Ok(self
            .connection
            .query_row(
                "SELECT id, question, resolved_at_ms IS NOT NULL FROM pending_decisions
                 WHERE kind = ? AND applied_at_ms IS NULL AND path_text = ?
                 ORDER BY id LIMIT 1",
                params![kind, path_to_text(path)?],
                |row| {
                    Ok(QuestionAtPath {
                        id: row.get(0)?,
                        question: row.get(1)?,
                        answered: row.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// The id and the path of the decision of `kind` at `path` or at a folder above it,
    /// below `scope_root`, that is not applied yet: open, or answered with
    /// its answer still to act.
    pub fn unapplied_decision_at_or_above(
        &self,
        kind: &str,
        path: &Path,
        scope_root: &Path,
    ) -> Result<Option<(i64, PathBuf)>, StateDbError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id FROM pending_decisions
             WHERE applied_at_ms IS NULL AND kind = ?1 AND path_text = ?2
             LIMIT 1",
        )?;
        for folder in path
            .ancestors()
            .take_while(|folder| *folder != scope_root && folder.starts_with(scope_root))
        {
            let found = statement.query_row(params![kind, path_to_text(folder)?], |row| row.get(0));
            if let Some(id) = found.optional()? {
                return Ok(Some((id, folder.to_path_buf())));
            }
        }
        Ok(None)
    }

    /// The open decisions of `kind` under `directory`, at any depth,
    /// that were asked before `asked_before`.
    pub fn open_decisions_under(
        &self,
        kind: &str,
        directory: &Path,
        asked_before: SystemTime,
    ) -> Result<Vec<(i64, PathBuf)>, StateDbError> {
        let (lower, upper) = rows_under_bounds(directory)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT id, path_text FROM pending_decisions
             WHERE applied_at_ms IS NULL AND resolved_at_ms IS NULL AND kind = ?1
               AND path_text >= ?2 AND path_text < ?3 AND created_at_ms < ?4
             ORDER BY id",
        )?;
        let rows = statement.query_map(
            params![kind, lower, upper, system_time_to_millis(asked_before)?],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )?;
        let mut found = Vec::new();
        for row in rows {
            let (id, text) = row?;
            found.push((id, path_from_text(text)));
        }
        Ok(found)
    }

    /// The unresolved decision of `kind` for `path` (or for the profile
    /// when `path` is `None`), if one is already open.
    pub fn open_decision(
        &self,
        kind: &str,
        path: Option<&Path>,
    ) -> Result<Option<DecisionRecord>, StateDbError> {
        let path_text = path.map(path_to_text).transpose()?;
        let id = self
            .connection
            .query_row(
                "SELECT id FROM pending_decisions
                 WHERE kind = ? AND resolved_at_ms IS NULL
                   AND ((path_text IS NULL AND ? IS NULL) OR path_text = ?)
                 ORDER BY id LIMIT 1",
                params![kind, path_text, path_text],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        match id {
            Some(id) => self.decision(id),
            None => Ok(None),
        }
    }

    pub fn decision(&self, id: i64) -> Result<Option<DecisionRecord>, StateDbError> {
        let mut records = self.decisions_where("id = ?", params![id])?;
        Ok(records.pop())
    }

    /// Every decision, open first, newest first within each group.
    pub fn decisions(&self, include_closed: bool) -> Result<Vec<DecisionRecord>, StateDbError> {
        if include_closed {
            self.decisions_where("1 = 1", [])
        } else {
            self.decisions_where("resolved_at_ms IS NULL", [])
        }
    }

    /// The open questions and their revision, in one statement: the
    /// status reads them on the tick.
    pub fn decisions_tally(&self) -> Result<DecisionsTally, StateDbError> {
        let (open, revision) = self
            .connection
            .prepare_cached(
                "SELECT COUNT(*),
                        (SELECT CAST(value AS INTEGER) FROM state_entries WHERE key = ?1)
                 FROM pending_decisions WHERE resolved_at_ms IS NULL",
            )?
            .query_row(params![constants::state::DECISIONS_REVISION_KEY], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?))
            })?;
        Ok(DecisionsTally {
            open: u64::try_from(open).unwrap_or(0),
            revision: revision
                .and_then(|value| u64::try_from(value).ok())
                .unwrap_or(0),
        })
    }

    /// Keep-both conflict copies the user has not resolved: every path
    /// the sync index knows whose file name parses as a conflict copy,
    /// plus the copies still queued for their first upload (a copy
    /// enters the index only once it has synced, and the user should
    /// hear about it before that). Two partial indexes over the marker
    /// keep this a read of the matching rows.
    pub fn conflict_copy_paths(&self) -> Result<Vec<PathBuf>, StateDbError> {
        let mut statement = self
            .connection
            .prepare_cached(UNRESOLVED_CONFLICT_COPY_QUERY)?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut paths = Vec::new();
        for row in rows {
            let path = path_from_text(row?);
            let is_conflict_copy = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| crate::conflict::parse_conflict_copy_name(name).is_some());
            if is_conflict_copy {
                paths.push(path);
            }
        }
        Ok(paths)
    }

    /// Every decision of `kind` at `path`, open first, newest first
    /// within each group.
    pub fn decisions_at(
        &self,
        kind: &str,
        path: &Path,
    ) -> Result<Vec<DecisionRecord>, StateDbError> {
        self.decisions_where(
            "d.kind = ? AND d.path_text = ?",
            params![kind, path_to_text(path)?],
        )
    }

    /// Decisions the user answered that the daemon has not acted on.
    /// The tick reads this list each time, and the evidence of a
    /// `type-mismatch` answer can name thousands of files: it is not
    /// read here, and the record holds `null` for it. Its applier reads
    /// it with [`Self::decision_evidence`] in the tick that acts.
    pub fn resolved_unapplied_decisions(&self) -> Result<Vec<DecisionRecord>, StateDbError> {
        self.decisions_selecting(
            "CASE WHEN d.kind = ?1 THEN 'null' ELSE d.evidence_json END",
            "resolved_at_ms IS NOT NULL AND applied_at_ms IS NULL",
            params![constants::decision::KIND_TYPE_MISMATCH],
        )
    }

    /// The evidence of the decision `id`, or `null` when there is none.
    pub fn decision_evidence(&self, id: i64) -> Result<serde_json::Value, StateDbError> {
        let text = self
            .connection
            .query_row(
                "SELECT evidence_json FROM pending_decisions WHERE id = ?",
                params![id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(text
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(serde_json::Value::Null))
    }

    /// The text at `key` of the evidence of the decision `id`. SQLite
    /// reads the one value, with no parse of the evidence in Rust.
    pub fn decision_evidence_text(
        &self,
        id: i64,
        key: &str,
    ) -> Result<Option<String>, StateDbError> {
        Ok(self
            .connection
            .query_row(
                "SELECT json_extract(evidence_json, '$.' || ?2) FROM pending_decisions
                 WHERE id = ?1",
                params![id, key],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Whether the decision `id` is answered and its answer has not
    /// acted yet.
    pub fn decision_waits_to_be_applied(&self, id: i64) -> Result<bool, StateDbError> {
        Ok(self
            .connection
            .query_row(
                "SELECT 1 FROM pending_decisions
                 WHERE id = ? AND resolved_at_ms IS NOT NULL AND applied_at_ms IS NULL",
                params![id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// The decisions of `kind` at `path` and at each path under it, the
    /// closed ones too.
    pub fn decisions_at_or_under(
        &self,
        kind: &str,
        path: &Path,
    ) -> Result<Vec<DecisionRecord>, StateDbError> {
        let (lower, upper) = rows_under_bounds(path)?;
        self.decisions_where(
            "d.kind = ? AND (d.path_text = ? OR (d.path_text >= ? AND d.path_text < ?))",
            params![kind, path_to_text(path)?, lower, upper],
        )
    }

    fn decisions_where(
        &self,
        clause: &str,
        parameters: impl rusqlite::Params,
    ) -> Result<Vec<DecisionRecord>, StateDbError> {
        self.decisions_selecting("d.evidence_json", clause, parameters)
    }

    /// The decisions that match `clause`, with `evidence` as the SQL
    /// that gives the text of the evidence of each.
    fn decisions_selecting(
        &self,
        evidence: &str,
        clause: &str,
        parameters: impl rusqlite::Params,
    ) -> Result<Vec<DecisionRecord>, StateDbError> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT d.id, d.kind, d.scope, d.path_text, d.question, d.options_json,
                    {evidence}, d.created_at_ms, d.resolved_at_ms, d.choice, d.applied_at_ms
             FROM pending_decisions d
             WHERE {clause}
             ORDER BY (d.resolved_at_ms IS NOT NULL) ASC, d.id DESC"
        ))?;
        let rows = statement.query_map(parameters, |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, Option<String>>(9)?,
                row.get::<_, Option<i64>>(10)?,
            ))
        })?;
        let mut records = Vec::new();
        for row in rows {
            let (
                id,
                kind,
                scope,
                path_text,
                question,
                options_json,
                evidence_json,
                created_at_ms,
                resolved_at_ms,
                choice,
                applied_at_ms,
            ) = row?;
            records.push(DecisionRecord {
                id,
                kind,
                scope: DecisionScope::parse(&scope)?,
                path: path_text.map(path_from_text),
                question,
                options: serde_json::from_str(&options_json)
                    .map_err(|error| StateDbError::InvalidStateValue(error.to_string()))?,
                evidence: serde_json::from_str(&evidence_json).unwrap_or(serde_json::Value::Null),
                created_at: millis_to_system_time(created_at_ms)?,
                resolved_at: resolved_at_ms.map(millis_to_system_time).transpose()?,
                choice,
                applied_at: applied_at_ms.map(millis_to_system_time).transpose()?,
            });
        }
        Ok(records)
    }

    /// Records the user's answer. Refuses an unknown option or an
    /// already-resolved decision.
    pub fn resolve_decision(
        &mut self,
        id: i64,
        choice: &str,
        now: SystemTime,
    ) -> Result<DecisionRecord, StateDbError> {
        let Some(record) = self.decision(id)? else {
            return Err(StateDbError::QuestionClosed(format!(
                "decision {id} does not exist"
            )));
        };
        if !record.is_open() {
            // A question withdrawn for a newer one about the same thing
            // changed after the user read it: the answer goes to the
            // newer one, which names what changed.
            if record.choice.as_deref() == Some("withdrawn")
                && let Some(newer) = self
                    .open_decision(&record.kind, record.path.as_deref())?
                    .filter(|open| open.id > id)
            {
                return Err(StateDbError::QuestionClosed(format!(
                    "decision {id} changed after it was asked, and decision {} asks it now; \
                     nothing was applied, read decision {} and answer it",
                    newer.id, newer.id
                )));
            }
            return Err(StateDbError::QuestionClosed(format!(
                "decision {id} was already resolved as {:?}",
                record.choice.as_deref().unwrap_or("")
            )));
        }
        if !record.options.iter().any(|option| option.key == choice) {
            return Err(StateDbError::InvalidStateValue(format!(
                "decision {id} has no option {choice:?}; choose one of {}",
                record
                    .options
                    .iter()
                    .map(|option| option.key.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        // Conditional on the question still being open, so two answers
        // racing (two CLIs, or the CLI and a withdrawal) cannot both win.
        let claimed = self.write_decisions(
            "UPDATE pending_decisions SET resolved_at_ms = ?, choice = ?
             WHERE id = ? AND resolved_at_ms IS NULL",
            params![system_time_to_millis(now)?, choice, id],
            now,
        )?;
        if claimed == 0 {
            return Err(StateDbError::QuestionClosed(format!(
                "decision {id} was answered or closed meanwhile"
            )));
        }
        self.decision(id)?
            .ok_or_else(|| StateDbError::InvalidStateValue(format!("decision {id} vanished")))
    }

    /// Records the answer to the question `seen`, as the caller read it.
    /// The daemon rewrites an open question in place: when that came
    /// between the read and the answer, the answer is refused.
    /// `accepted` is what the user saw that the answer loses. When it
    /// would lose more by the time it is applied, the daemon asks again.
    pub fn answer_question(
        &mut self,
        seen: &DecisionRecord,
        choice: &str,
        accepted: Option<Loss>,
        now: SystemTime,
    ) -> Result<DecisionRecord, StateDbError> {
        self.in_one_write(|db| {
            let asked = db.decision(seen.id)?;
            if asked.is_some_and(|asked| asked.is_open() && !asked.asks_what(seen)) {
                return Err(StateDbError::QuestionChanged(seen.id));
            }
            let answered = db.resolve_decision(seen.id, choice, now)?;
            if let Some(accepted) = accepted {
                db.set_state(&accepted_loss_key(seen.id), accepted.as_str(), now)?;
            }
            Ok(answered)
        })
    }

    /// What the user accepted to lose with the answer to the question
    /// `id`, when that is known.
    pub fn accepted_loss(&self, id: i64) -> Result<Option<Loss>, StateDbError> {
        let record = self.state(&accepted_loss_key(id))?;
        Ok(record.and_then(|record| Loss::from_value(&record.value)))
    }

    /// Puts an answered but unapplied decision back to open, so it can
    /// be asked again (an answer whose application failed half way).
    pub fn reopen_decision(&mut self, id: i64, now: SystemTime) -> Result<(), StateDbError> {
        self.write_decisions(
            "UPDATE pending_decisions SET resolved_at_ms = NULL, choice = NULL
             WHERE id = ? AND applied_at_ms IS NULL",
            params![id],
            now,
        )
        .map(|_| ())
    }

    /// Whether a decision of `kind` for `path` was applied after `since`:
    /// the walk uses it to give an answer time to land before asking
    /// the same question again.
    pub fn decision_applied_since(
        &self,
        kind: &str,
        path: &Path,
        since: SystemTime,
    ) -> Result<bool, StateDbError> {
        // A question that was withdrawn had no answer to land.
        let count = self.connection.query_row(
            "SELECT COUNT(*) FROM pending_decisions
             WHERE kind = ? AND path_text = ? AND applied_at_ms >= ?
               AND choice != 'withdrawn'",
            params![kind, path_to_text(path)?, system_time_to_millis(since)?],
            |row| row.get::<_, i64>(0),
        )?;
        Ok(count > 0)
    }

    /// Whether a decision of `kind` at `path` was ever answered with
    /// `choice`. An answer that means "stop asking" is honoured across
    /// walks and restarts through this.
    pub fn decision_answered(
        &self,
        kind: &str,
        path: &Path,
        choice: &str,
    ) -> Result<bool, StateDbError> {
        let count = self.connection.query_row(
            "SELECT COUNT(*) FROM pending_decisions
             WHERE kind = ? AND path_text = ? AND choice = ?",
            params![kind, path_to_text(path)?, choice],
            |row| row.get::<_, i64>(0),
        )?;
        Ok(count > 0)
    }

    /// The evidence of each decision of `kind` at `path` that the user answered
    /// with `choice`.
    pub fn evidence_of_answers(
        &self,
        kind: &str,
        path: &Path,
        choice: &str,
    ) -> Result<Vec<serde_json::Value>, StateDbError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT evidence_json FROM pending_decisions
             WHERE kind = ? AND path_text = ? AND choice = ?",
        )?;
        let rows = statement.query_map(params![kind, path_to_text(path)?, choice], |row| {
            row.get::<_, String>(0)
        })?;
        let mut evidence = Vec::new();
        for row in rows {
            evidence.push(serde_json::from_str(&row?).unwrap_or(serde_json::Value::Null));
        }
        Ok(evidence)
    }

    /// The paths of the decisions of `kind` that are not applied yet:
    /// open, or answered with the answer still to act.
    pub fn paths_not_applied(
        &self,
        kind: &str,
    ) -> Result<std::collections::HashSet<PathBuf>, StateDbError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT path_text FROM pending_decisions
             WHERE applied_at_ms IS NULL AND kind = ? AND path_text IS NOT NULL",
        )?;
        let rows = statement.query_map(params![kind], |row| row.get::<_, String>(0))?;
        let mut paths = std::collections::HashSet::new();
        for row in rows {
            paths.insert(path_from_text(row?));
        }
        Ok(paths)
    }

    /// The paths of the decisions of `kind` that the user answered with
    /// `choice`.
    pub fn paths_answered(&self, kind: &str, choice: &str) -> Result<Vec<PathBuf>, StateDbError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT DISTINCT path_text FROM pending_decisions
             WHERE kind = ? AND choice = ? AND path_text IS NOT NULL",
        )?;
        let rows = statement.query_map(params![kind, choice], |row| row.get::<_, String>(0))?;
        let mut paths = Vec::new();
        for row in rows {
            paths.push(path_from_text(row?));
        }
        Ok(paths)
    }

    /// Closes an open decision the daemon no longer needs an answer to
    /// (the condition it asked about went away). Recorded as resolved
    /// and applied with the choice `withdrawn`, so the history says
    /// why it closed.
    pub fn withdraw_decision(&mut self, id: i64, now: SystemTime) -> Result<(), StateDbError> {
        let now_ms = system_time_to_millis(now)?;
        self.write_decisions(
            "UPDATE pending_decisions
             SET resolved_at_ms = ?, choice = 'withdrawn', applied_at_ms = ?
             WHERE id = ? AND resolved_at_ms IS NULL",
            params![now_ms, now_ms, id],
            now,
        )
        .map(|_| ())
    }

    /// Rewrites an open decision's question, options, and evidence in
    /// place, so the id the user already saw stays valid while what it
    /// asks about changes (a conflict gaining or losing a version, or
    /// another folder at the path of a root). Returns whether the
    /// question was still open: an answer can come first, from another
    /// process.
    pub fn update_open_decision(
        &mut self,
        id: i64,
        question: &str,
        options: &[DecisionOption],
        evidence: &serde_json::Value,
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        let options_json = serde_json::to_string(options)
            .map_err(|error| StateDbError::InvalidStateValue(error.to_string()))?;
        let evidence_json = serde_json::to_string(evidence)
            .map_err(|error| StateDbError::InvalidStateValue(error.to_string()))?;
        let rewritten = self.write_decisions(
            "UPDATE pending_decisions SET question = ?, options_json = ?, evidence_json = ?
             WHERE id = ? AND resolved_at_ms IS NULL",
            params![question, options_json, evidence_json, id],
            now,
        )?;
        Ok(rewritten > 0)
    }

    pub fn mark_decision_applied(&mut self, id: i64, now: SystemTime) -> Result<(), StateDbError> {
        self.write_decisions(
            "UPDATE pending_decisions SET applied_at_ms = ? WHERE id = ?",
            params![system_time_to_millis(now)?, id],
            now,
        )
        .map(|_| ())
    }

    /// Runs `update`, which opens, rewrites, answers, or ends questions. The step
    /// of the revision goes in the same write, and so does what the user
    /// accepted to lose, for each answer that does not wait to be
    /// applied any more. Returns how many questions changed.
    fn write_decisions(
        &mut self,
        update: &str,
        params: impl rusqlite::Params,
        now: SystemTime,
    ) -> Result<usize, StateDbError> {
        self.in_one_write(|db| {
            let changed = db.connection.execute(update, params)?;
            db.step_decisions_revision(changed, now)?;
            db.connection.execute(
                "DELETE FROM state_entries
                 WHERE key GLOB ?1 || '*'
                   AND key NOT IN (
                     SELECT ?1 || id FROM pending_decisions
                     WHERE resolved_at_ms IS NOT NULL AND applied_at_ms IS NULL
                   )",
                params![constants::state::ACCEPTED_LOSS_KEY_PREFIX],
            )?;
            Ok(changed)
        })
    }

    /// Moves the revision of the questions on, in the write that changed
    /// `changed` of them: a write that changed none moves nothing. Every
    /// write of `pending_decisions` calls it. The value is the time of
    /// the change, or one more than the last when the clock gives no
    /// later time, and never below 1, the first value after none. A
    /// database that replaces one that was set aside so starts above
    /// every value of the old one.
    fn step_decisions_revision(
        &mut self,
        changed: usize,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        if changed == 0 {
            return Ok(());
        }
        self.connection
            .prepare_cached(
                "INSERT INTO state_entries (key, value, updated_at_ms) VALUES (?1, MAX(?2, 1), ?2)
                 ON CONFLICT(key) DO UPDATE SET
                     value = MAX(CAST(value AS INTEGER) + 1, ?2, 1),
                     updated_at_ms = ?2",
            )?
            .execute(params![
                constants::state::DECISIONS_REVISION_KEY,
                system_time_to_millis(now)?
            ])?;
        Ok(())
    }

    /// The rows that this connection inserted, changed, and deleted. While
    /// the number stays, the queue and the index are as they were.
    pub(crate) fn rows_written(&self) -> u64 {
        self.connection.total_changes()
    }

    /// Number of paths the sync index knows.
    pub fn sync_index_count(&self) -> Result<usize, StateDbError> {
        let count = self
            .connection
            .query_row("SELECT COUNT(*) FROM sync_index", [], |row| {
                row.get::<_, i64>(0)
            })?;
        Ok(count as usize)
    }

    /// The folders above `folder`, up to `scope_root`, whose walk is
    /// due at `now` or taken from the queue. The caller leaves out the
    /// walk that runs: it can have passed the folder.
    pub fn due_walks_above(
        &self,
        folder: &Path,
        scope_root: &Path,
        now: SystemTime,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        let now_ms = system_time_to_millis(now)?;
        let mut found = Vec::new();
        for above in folder.ancestors().skip(1) {
            if !above.starts_with(scope_root) {
                break;
            }
            let queued = self
                .connection
                .query_row(
                    "SELECT 1 FROM queue_intents
                     WHERE path_text = ? AND kind = ?
                       AND (state = ? AND available_at_ms <= ? OR state = ?)
                     LIMIT 1",
                    params![
                        path_to_text(above)?,
                        intent_kind_label(PendingIntentKind::ReconcileSubtree),
                        STATE_PENDING,
                        now_ms,
                        STATE_LEASED
                    ],
                    |_| Ok(()),
                )
                .optional()?;
            if queued.is_some() {
                found.push(above.to_path_buf());
            }
        }
        Ok(found)
    }

    /// Whether the queue still holds intent `id` in a working state.
    /// An in-flight intent checks this before an irreversible step, so
    /// a row dropped meanwhile (a root recovery) is honoured.
    pub fn intent_is_queued(&self, id: i64) -> Result<bool, StateDbError> {
        let count = self.connection.query_row(
            "SELECT COUNT(*) FROM queue_intents WHERE id = ? AND state IN (?, ?)",
            params![id, STATE_PENDING, STATE_LEASED],
            |row| row.get::<_, i64>(0),
        )?;
        Ok(count > 0)
    }

    /// Removes every queued (pending or leased) intent of `kind`. A
    /// root recovery uses it: deletions observed while a root was
    /// going away describe the root's absence, not the user's intent.
    pub fn discard_queued_of_kind(
        &mut self,
        kind: PendingIntentKind,
    ) -> Result<usize, StateDbError> {
        let changed = self.connection.execute(
            "DELETE FROM queue_intents WHERE kind = ? AND state IN (?, ?)",
            params![intent_kind_label(kind), STATE_PENDING, STATE_LEASED],
        )?;
        Ok(changed)
    }

    /// Removes every queued intent whose path is not `root` or under
    /// it. A profile whose configuration named another local folder for
    /// a while held behind the question about that folder, with the
    /// scan of that folder in its queue and what its watcher saw there.
    /// When the user sets the first folder back, no such intent can
    /// run: every path of a profile is inside its local root. Returns
    /// how many went.
    pub fn discard_queued_outside(&mut self, root: &Path) -> Result<usize, StateDbError> {
        let root = path_to_text(root)?;
        // A root that is a whole volume ends in a separator already
        // (`/`, `C:\`), and one more would name no path under it.
        let mut under = root.clone();
        if !under.ends_with(std::path::MAIN_SEPARATOR) {
            under.push(std::path::MAIN_SEPARATOR);
        }
        let after = after_every_path_under(&under);
        let changed = self.connection.execute(
            "DELETE FROM queue_intents
             WHERE path_text != ?1 AND NOT (path_text > ?2 AND path_text < ?3)",
            params![root, under, after],
        )?;
        Ok(changed)
    }

    /// Enqueues a download whose remote object lives at `remote_path`
    /// rather than at the local path's mirror.
    pub fn enqueue_download_from(
        &mut self,
        local_path: &Path,
        remote_path: &str,
        now: SystemTime,
    ) -> Result<i64, StateDbError> {
        let path_text = path_to_text(local_path)?;
        let now_ms = system_time_to_millis(now)?;
        let rank = i64::from(crate::safeguards::durable_intent_priority_rank(
            local_path,
            PendingIntentKind::Download,
            crate::safeguards::IntentSource::Fresh,
        ));
        self.connection.execute(
            "INSERT INTO queue_intents
                 (path_text, kind, state, priority_rank, enqueued_at_ms, available_at_ms, remote_path_text)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                path_text,
                intent_kind_label(PendingIntentKind::Download),
                STATE_PENDING,
                rank,
                now_ms,
                now_ms,
                remote_path
            ],
        )?;
        let id = self.connection.last_insert_rowid();
        self.tally
            .came(id, PendingIntentKind::Download, local_path, true);
        Ok(id)
    }

    /// Records that `remote_path` is materialized locally at `local_path`
    /// holding the remote version `remote_hash`.
    pub fn record_name_alias(
        &mut self,
        remote_path: &str,
        local_path: &Path,
        remote_hash: &str,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        self.connection.execute(
            "INSERT INTO name_aliases (remote_path_text, local_path_text, remote_hash, created_at_ms)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(remote_path_text) DO UPDATE SET
                 local_path_text = excluded.local_path_text,
                 remote_hash = excluded.remote_hash,
                 created_at_ms = excluded.created_at_ms",
            params![
                remote_path,
                path_to_text(local_path)?,
                remote_hash,
                system_time_to_millis(now)?
            ],
        )?;
        Ok(())
    }

    /// `(local path, remote hash)` the remote name is materialized as.
    pub fn name_alias(&self, remote_path: &str) -> Result<Option<(PathBuf, String)>, StateDbError> {
        let row = self
            .connection
            .prepare_cached(
                "SELECT local_path_text, remote_hash FROM name_aliases WHERE remote_path_text = ?",
            )?
            .query_row(params![remote_path], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .optional()?;
        Ok(row.map(|(local, hash)| (path_from_text(local), hash)))
    }

    /// The remote path a local file is materialized from, when its cloud
    /// object lives under a name this filesystem cannot hold next to
    /// another local name.
    pub fn alias_remote_for_local(
        &self,
        local_path: &Path,
    ) -> Result<Option<String>, StateDbError> {
        let remote = self
            .connection
            .prepare_cached("SELECT remote_path_text FROM name_aliases WHERE local_path_text = ?")?
            .query_row(params![path_to_text(local_path)?], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        Ok(remote)
    }

    /// Every alias under `directory` (direct children only), as
    /// `(remote file name, local file name)`.
    pub fn name_aliases_in(&self, directory: &Path) -> Result<Vec<(String, String)>, StateDbError> {
        let mut prefix = path_to_text(directory)?;
        if !prefix.ends_with(std::path::MAIN_SEPARATOR) {
            prefix.push(std::path::MAIN_SEPARATOR);
        }
        let mut statement = self
            .connection
            .prepare("SELECT remote_path_text, local_path_text FROM name_aliases")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut found = Vec::new();
        for row in rows {
            let (remote, local) = row?;
            let Some(rest) = local.strip_prefix(&prefix) else {
                continue;
            };
            if rest.contains(std::path::MAIN_SEPARATOR) {
                continue;
            }
            let remote_name = remote.rsplit('/').next().unwrap_or(&remote).to_string();
            found.push((remote_name, rest.to_string()));
        }
        Ok(found)
    }

    /// Moves the aliases of the files under the folder `from` to the
    /// folder `to`, on both sides: the local folder changed its
    /// spelling, and its cloud folder moved from `remote_from` to
    /// `remote_to` with it. An alias that kept the old spelling would
    /// not be found for its file any more, and the file would be
    /// compared with a cloud name that holds nothing.
    pub fn rekey_name_aliases_under(
        &mut self,
        from: &Path,
        to: &Path,
        remote_from: &str,
        remote_to: &str,
    ) -> Result<usize, StateDbError> {
        let (lower, upper) = rows_under_bounds(from)?;
        let to_prefix = format!("{}{}", path_to_text(to)?, std::path::MAIN_SEPARATOR);
        let (remote_from, remote_to) = (format!("{remote_from}/"), format!("{remote_to}/"));
        Ok(self.connection.execute(
            "UPDATE name_aliases
             SET local_path_text = ?1 || substr(local_path_text, ?2),
                 remote_path_text = ?3 || substr(remote_path_text, ?4)
             WHERE local_path_text >= ?5 AND local_path_text < ?6
               AND substr(remote_path_text, 1, ?7) = ?8",
            params![
                to_prefix,
                lower.chars().count() as i64 + 1,
                remote_to,
                remote_from.chars().count() as i64 + 1,
                lower,
                upper,
                remote_from.chars().count() as i64,
                remote_from,
            ],
        )?)
    }

    /// The local paths that stand in for a cloud object of another
    /// name.
    pub fn aliased_local_paths(&self) -> Result<std::collections::HashSet<PathBuf>, StateDbError> {
        let aliases = self.every_name_alias()?;
        Ok(aliases.into_iter().map(|(local, _)| local).collect())
    }

    /// Every alias, as `(local path, remote path)`.
    pub fn every_name_alias(&self) -> Result<Vec<(PathBuf, String)>, StateDbError> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT local_path_text, remote_path_text FROM name_aliases")?;
        let rows = statement.query_map([], |row| {
            Ok((path_from_text(row.get::<_, String>(0)?), row.get(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The file that was here as the copy `copy` has `own`, the name of its cloud file, from
    /// now on. It stands in for nothing any more, and its row goes along when `own` has none.
    pub fn give_a_copy_its_own_name(
        &mut self,
        copy: &Path,
        own: &Path,
    ) -> Result<(), StateDbError> {
        self.in_one_write(|state_db| {
            state_db.remove_name_alias_for_local(copy)?;
            match state_db.sync_index(own)? {
                None => state_db.rekey_sync_index(copy, own),
                Some(_) => state_db.remove_sync_index_of_file(copy),
            }
        })
    }

    /// The copy `copy` stands in for no cloud file any more, because another file here has the
    /// name of that one. It is a file that no side synced.
    pub fn let_go_of_a_copy(&mut self, copy: &Path) -> Result<(), StateDbError> {
        self.in_one_write(|state_db| {
            state_db.remove_name_alias_for_local(copy)?;
            state_db.remove_sync_index_of_file(copy)
        })
    }

    pub fn remove_name_alias_for_local(&mut self, local_path: &Path) -> Result<(), StateDbError> {
        self.connection.execute(
            "DELETE FROM name_aliases WHERE local_path_text = ?",
            params![path_to_text(local_path)?],
        )?;
        Ok(())
    }

    pub fn remove_name_alias(&mut self, remote_path: &str) -> Result<(), StateDbError> {
        self.connection.execute(
            "DELETE FROM name_aliases WHERE remote_path_text = ?",
            params![remote_path],
        )?;
        Ok(())
    }
}

/// Whether a SQLite error means the file is genuinely not a usable
/// database (structural corruption or "not a database"), as opposed to a
/// transient/environmental failure (disk full, I/O error, busy lock,
/// permission). Only the former justifies quarantining the durable state.
fn is_corruption_error(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseCorrupt) | Some(rusqlite::ErrorCode::NotADatabase)
    )
}

impl DurableStateDb {
    /// For the last writes before an end. SQLite moves the log into the
    /// database at the commit that finds 1,000 pages in it, which bounds the
    /// log while the daemon runs. That waits for the disk too, and the next
    /// start does it at one of its first commits.
    pub fn stop_moving_the_log(&self) {
        // It only saves time, so an error stops nothing.
        let _ = self
            .connection
            .execute_batch("PRAGMA wal_autocheckpoint = 0;");
    }

    /// The number of pages at which a commit moves the log. 0 is never.
    #[cfg(test)]
    pub(crate) fn pages_that_move_the_log(&self) -> i64 {
        self.connection
            .query_row("PRAGMA wal_autocheckpoint", [], |row| row.get(0))
            .expect("the setting reads")
    }

    /// Ends the connection of a process that ends. At the close of its last
    /// connection SQLite moves the log into the database and waits until the
    /// disk has both, which takes seconds on a busy device. Here the log stays
    /// as it is: what is committed outlives the process, and the next start
    /// reads it, as after a kill.
    pub fn leave(self) {
        // SQLite refuses only an option that it does not know, and then it
        // closes as always.
        let _ = self.connection.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        );
    }
}

impl Drop for DurableStateDb {
    fn drop(&mut self) {
        // A connection that only reads ends with no checkpoint, so that it
        // never moves a log with content into the database. A log with no
        // content is SQLite's to remove, as at the end of any connection,
        // and that end writes nothing into the database.
        if self.reads_only && log_is_empty(&self.path) {
            // SQLite refuses only an option that it does not know. A
            // refusal would leave the files of the log, as for a log with
            // content.
            let _ = self.connection.set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                false,
            );
        }
    }
}

/// The log of the database at `path` holds no frame: there is no `-wal`
/// file, or it is empty. Only the size is asked for; the file is not read.
fn log_is_empty(path: &Path) -> bool {
    let mut log = path.as_os_str().to_owned();
    log.push("-wal");
    match std::fs::metadata(PathBuf::from(log)) {
        Ok(metadata) => metadata.len() == 0,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Registers the commit hook that refuses a commit while a batch is
/// open: one that comes before the batch's own is the commit of a
/// write that runs on its own, because an error (a full disk, an I/O
/// error) ended the transaction of the batch. Refused, such a write
/// fails and lands nothing, and the commit of the batch reports the
/// batch as not saved. A read commits nothing, so reads go on.
fn guard_the_batch(
    connection: &mut Connection,
) -> Result<std::sync::Arc<std::sync::atomic::AtomicBool>, StateDbError> {
    let guard = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let open = guard.clone();
    connection.commit_hook(Some(move || open.load(std::sync::atomic::Ordering::SeqCst)))?;
    Ok(guard)
}

/// What a connection that only reads needs too.
fn configure_every_connection(connection: &mut Connection) -> Result<(), StateDbError> {
    // A connection that only reads waits for no write, but it can meet a
    // short lock: while another connection builds the index of the log
    // again, after a crash or when the last connection to it ended.
    connection.busy_handler(Some(wait_for_the_lock))?;
    connection.set_prepared_statement_cache_capacity(STATEMENT_CACHE_CAPACITY);
    // Without this, SQLite compiles a cached statement again at each use when
    // its plan could depend on a value. An index of a part of the queue, such
    // as `WHERE kind = 'delete'`, makes that each query of the queue with a
    // `kind = ?`, for every intent, and a `LIMIT ?` does the same.
    connection.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG,
        true,
    )?;
    Ok(())
}

pub(crate) fn configure_connection(connection: &mut Connection) -> Result<(), StateDbError> {
    configure_every_connection(connection)?;
    // A unit test lives through no loss of power, and a process that ends
    // loses nothing that it wrote. Thousands of these files paid for flushes
    // that no test looks at: more than a sixth of their time on Windows. The
    // change to a WAL file makes some too, so this comes before it. The tests
    // under `tests/` and Tier E2E run with the value of the product.
    if cfg!(test) {
        connection.execute_batch("PRAGMA synchronous = OFF;")?;
    }
    // Two connections that make a new file a WAL file at the same moment
    // (the daemon and a command at a first start) both read it first.
    // SQLite refuses the second one at once instead of waiting, since it
    // waits on a lock that the first one can never get. It tries again.
    ask_until_not_busy(
        || connection.execute_batch("PRAGMA journal_mode = WAL;"),
        Instant::now,
        || std::thread::sleep(LOCK_PAUSE),
    )?;
    // `synchronous = NORMAL` is the documented durability point for WAL
    // mode: the database can never corrupt, and at most the final
    // transaction(s) before an OS crash / power loss are rolled back.
    // The queue's at-least-once semantics plus the startup whole-scope
    // reconcile already reconstruct anything lost that way, so paying
    // `FULL`'s per-commit fsync bought nothing the design needs.
    if !cfg!(test) {
        connection.execute_batch("PRAGMA synchronous = NORMAL;")?;
    }
    connection.execute_batch("PRAGMA foreign_keys = ON;")?;
    Ok(())
}

/// How long a connection asks again for a lock that another connection
/// holds. A deadline, not a count of tries: a sleep of one millisecond
/// lasts up to about 16 ms on Windows.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// The pause between two tries for a lock.
const LOCK_PAUSE: Duration = Duration::from_millis(1);

thread_local! {
    /// When the wait for a lock on this thread began. SQLite calls the
    /// busy handler on the thread that runs the statement, with a count
    /// of tries that starts at 0 for each wait.
    static LOCK_WAIT_BEGAN: std::cell::Cell<Option<Instant>> =
        const { std::cell::Cell::new(None) };
}

/// The wait for a lock that another connection holds. SQLite's own
/// wait grows to a tenth of a second between two tries. A daemon in a
/// burst holds the write lock for the length of each tick and frees it
/// for an instant between two ticks, so a command that asks ten times
/// a second waits up to three seconds for its turn (measured with a
/// burst of 12 000 files). At one try each millisecond, the longest
/// wait is a third of a second.
fn wait_for_the_lock(tries: i32) -> bool {
    if !lock_wait_goes_on(tries, Instant::now()) {
        return false;
    }
    std::thread::sleep(LOCK_PAUSE);
    true
}

/// Runs a statement that SQLite can refuse as busy at once, again and
/// again, until it is not busy or [`LOCK_WAIT`] has passed. The start is
/// the one of this loop: a try can wait in the busy handler too, and
/// each such wait has a start of its own.
fn ask_until_not_busy(
    mut statement: impl FnMut() -> rusqlite::Result<()>,
    now: impl Fn() -> Instant,
    pause: impl Fn(),
) -> rusqlite::Result<()> {
    let start = now();
    loop {
        match statement() {
            Err(error)
                if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
                    && now().saturating_duration_since(start) < LOCK_WAIT =>
            {
                pause();
            }
            ended => return ended,
        }
    }
}

/// Whether the wait for a lock goes on at `now`. Try 0 starts a wait.
fn lock_wait_goes_on(tries: i32, now: Instant) -> bool {
    LOCK_WAIT_BEGAN.with(|began| {
        let start = match began.get() {
            Some(start) if tries > 0 => start,
            _ => {
                began.set(Some(now));
                now
            }
        };
        now.saturating_duration_since(start) < LOCK_WAIT
    })
}

fn ensure_schema(connection: &mut Connection, version: i64) -> Result<(), StateDbError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;

    // Validate the recorded schema version BEFORE running any DDL: a
    // database of another layout must fail with the clean
    // `SchemaVersionMismatch` instead of whatever confusing SQLite
    // error a conflicting `CREATE TABLE / INDEX` would produce first.
    if has_schema_meta(&transaction)?
        && let Some(found) = read_schema_version(&transaction)?
        && found != version
    {
        return Err(StateDbError::SchemaVersionMismatch {
            found,
            expected: version,
        });
    }

    create_missing_tables(&transaction)?;
    if read_schema_version(&transaction)?.is_none() {
        transaction.execute(
            "INSERT INTO schema_meta (singleton, schema_version) VALUES (1, ?)",
            params![version],
        )?;
    }

    transaction.commit()?;
    Ok(())
}

/// The tables and the indexes of the schema, each made where it is missing. A
/// change to a table that a released version made needs a step in
/// [`Schema::SHIPPED`] too: this leaves a table that is there as it is.
pub(crate) fn create_missing_tables(connection: &Connection) -> Result<(), StateDbError> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_meta (
             singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
             schema_version INTEGER NOT NULL CHECK(schema_version > 0)
         );
         CREATE TABLE IF NOT EXISTS queue_intents (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             path_text TEXT NOT NULL,
             kind TEXT NOT NULL CHECK(kind IN ('upload', 'delete', 'rename', 'download', 'apply_remote_delete', 'reconcile_subtree', 'compare_content')),
             state TEXT NOT NULL CHECK(state IN ('pending', 'leased')),
             priority_rank INTEGER NOT NULL DEFAULT 4 CHECK(priority_rank >= 0),
             enqueued_at_ms INTEGER NOT NULL,
             available_at_ms INTEGER NOT NULL,
             leased_at_ms INTEGER,
             attempt_count INTEGER NOT NULL DEFAULT 0 CHECK(attempt_count >= 0),
             wait_count INTEGER NOT NULL DEFAULT 0 CHECK(wait_count >= 0),
             last_error TEXT,
             remote_path_text TEXT,
             approved INTEGER NOT NULL DEFAULT 0,
             last_attempt_at_ms INTEGER
         );
         -- A durable question for the user: an irreversible action whose
         -- evidence is ambiguous. The CLI resolves it; the daemon
         -- applies the answer.
         CREATE TABLE IF NOT EXISTS pending_decisions (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             kind TEXT NOT NULL,
             scope TEXT NOT NULL CHECK(scope IN ('path', 'profile')),
             path_text TEXT,
             question TEXT NOT NULL,
             options_json TEXT NOT NULL,
             evidence_json TEXT NOT NULL,
             created_at_ms INTEGER NOT NULL,
             resolved_at_ms INTEGER,
             choice TEXT,
             applied_at_ms INTEGER
         );
         CREATE INDEX IF NOT EXISTS idx_pending_decisions_open
             ON pending_decisions(applied_at_ms, kind, path_text);
         -- A remote name this filesystem cannot hold next to a
         -- differently-cased sibling, materialized under another local
         -- name (a keep-both copy). The hash records which remote
         -- version the copy holds.
         CREATE TABLE IF NOT EXISTS name_aliases (
             remote_path_text TEXT PRIMARY KEY,
             local_path_text TEXT NOT NULL,
             remote_hash TEXT NOT NULL,
             created_at_ms INTEGER NOT NULL
         );
         -- Lease order: priority class first, then readiness, then id.
         CREATE INDEX IF NOT EXISTS idx_queue_intents_ready
             ON queue_intents(state, priority_rank, available_at_ms, id);
         -- Supports the coalesced-enqueue dedup lookup (path_text + kind +
         -- state) so a large pending queue does not turn every ingest
         -- flush into a full table scan.
         CREATE INDEX IF NOT EXISTS idx_queue_intents_path
             ON queue_intents(path_text, kind, state);
         -- Supports the diagnostics list ordering (available_at_ms, id)
         -- without a full scan + temp b-tree sort on a deep queue.
         CREATE INDEX IF NOT EXISTS idx_queue_intents_order
             ON queue_intents(available_at_ms, id);
         CREATE TABLE IF NOT EXISTS failed_intents (
             id INTEGER PRIMARY KEY,
             path_text TEXT NOT NULL,
             kind TEXT NOT NULL CHECK(kind IN ('upload', 'delete', 'rename', 'download', 'apply_remote_delete', 'reconcile_subtree', 'compare_content')),
             failure_kind TEXT NOT NULL CHECK(failure_kind IN ('authentication', 'permanent')),
             enqueued_at_ms INTEGER NOT NULL,
             failed_at_ms INTEGER NOT NULL,
             attempt_count INTEGER NOT NULL CHECK(attempt_count >= 0),
             last_error TEXT NOT NULL
         );
         -- A failure ends when a file syncs at its path, or when a scan
         -- finds the path settled: one seek finds the rows of a path.
         CREATE INDEX IF NOT EXISTS idx_failed_intents_path
             ON failed_intents(path_text);
         CREATE TABLE IF NOT EXISTS state_entries (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL,
             updated_at_ms INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS sync_index (
             path_text TEXT PRIMARY KEY,
             fold_key TEXT NOT NULL,
             content_hash TEXT NOT NULL,
             size_bytes INTEGER NOT NULL CHECK(size_bytes >= 0),
             local_modified_at_ms INTEGER,
             -- What tells the file of this device from another one with its
             -- size and its time. NULL where the volume does not keep it.
             local_number INTEGER,
             -- When anything of that file changed last, in nanoseconds. No
             -- program can set it back. NULL like the number.
             local_changed_at_ns INTEGER,
             remote_modified_at_ms INTEGER,
             last_op_id TEXT NOT NULL,
             updated_at_ms INTEGER NOT NULL,
             -- Set while an ignore rule hides the path, or a mounted
             -- disk covers it: what happened to the file in that time
             -- was not watched.
             hidden_since_ms INTEGER,
             -- 1: a rule did it. The row is no evidence for a removal in
             -- the cloud then. 2: the same, because a scan found the name on
             -- neither side.
             hidden_by_rule INTEGER NOT NULL DEFAULT 0,
             -- The id that the provider has for the cloud object, when
             -- it has ids. It stays with the object under a new name.
             remote_id TEXT,
             -- The id of the object that the file synced with last, from the
             -- moment when the cloud has another object at the path until the
             -- two sides are compared. The cloud can hold two of one name, and
             -- then the file here is of the one that has no path.
             displaced_id TEXT
         );
         CREATE INDEX IF NOT EXISTS idx_sync_index_remote_id
             ON sync_index(remote_id) WHERE remote_id IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_sync_index_displaced
             ON sync_index(path_text) WHERE displaced_id IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_sync_index_displaced_id
             ON sync_index(displaced_id) WHERE displaced_id IS NOT NULL;
         -- The synced folders that have an id at the provider. A file
         -- has its row in sync_index; a folder has only this one.
         CREATE TABLE IF NOT EXISTS sync_folders (
             path_text TEXT PRIMARY KEY,
             -- NULL where the cloud gives its folders no id.
             remote_id TEXT,
             -- What tells the folder of this device from another one that
             -- takes its path. NULL where the volume does not say it.
             folder_here TEXT,
             -- When another folder took the path. An older row under it
             -- describes a file of the folder before.
             another_since_ms INTEGER,
             updated_at_ms INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_sync_folders_remote_id
             ON sync_folders(remote_id);
         -- A file with no row can have one where its folder was.
         CREATE INDEX IF NOT EXISTS idx_sync_folders_folder_here
             ON sync_folders(folder_here);
         -- A name of this device that still has to go to the cloud as
         -- one move of the cloud object.
         CREATE TABLE IF NOT EXISTS name_carries (
             new_path_text TEXT PRIMARY KEY,
             rows_path_text TEXT NOT NULL,
             cloud_path_text TEXT NOT NULL,
             created_at_ms INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_sync_index_hidden
             ON sync_index(path_text) WHERE hidden_since_ms IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_sync_index_content
             ON sync_index(content_hash, size_bytes);
         -- The path with every name folded: one seek finds the rows a
         -- path has under another spelling of its name.
         CREATE INDEX IF NOT EXISTS idx_sync_index_fold
             ON sync_index(fold_key, path_text);
         -- The folders that rows of the sync index are in, each in the
         -- spelling of its rows, with every name folded: one seek finds
         -- a folder that the index holds under another spelling. A
         -- folder whose rows all left stays until a look finds it.
         CREATE TABLE IF NOT EXISTS index_folders (
             path_text TEXT PRIMARY KEY,
             fold_key TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_index_folders_fold
             ON index_folders(fold_key, path_text);
         CREATE INDEX IF NOT EXISTS idx_sync_index_remote_state
             ON sync_index(size_bytes, remote_modified_at_ms);
         -- Partial indexes holding only the rows whose name carries the
         -- conflict-copy marker, so counting unresolved conflicts for
         -- every status publish reads a handful of rows instead of
         -- scanning the whole index and queue. The predicate must be
         -- spelled exactly as in `conflict_copy_paths` for
         -- the planner to pick the index.
         CREATE INDEX IF NOT EXISTS idx_sync_index_conflict_copy
             ON sync_index(path_text) WHERE path_text LIKE '%~conflict-%';
         CREATE INDEX IF NOT EXISTS idx_queue_intents_conflict_copy
             ON queue_intents(path_text, kind) WHERE path_text LIKE '%~conflict-%';
         -- The queued deletions only, newest last: the look for a folder
         -- that moved reads the newest of them and no other intent. The
         -- predicate must be spelled exactly as in
         -- `queued_folder_deletions` for the planner to pick the index.
         CREATE INDEX IF NOT EXISTS idx_queue_intents_deletions
             ON queue_intents(id) WHERE kind = 'delete';
         -- The queued deletions that an answer of the user ordered, by
         -- path. The predicate must be spelled exactly as in the
         -- queries that name the index.
         CREATE INDEX IF NOT EXISTS idx_queue_intents_answer_deletions
             ON queue_intents(path_text) WHERE kind = 'delete' AND approved != 0;
         -- The work in git repositories: whether a commit is on its way
         -- is asked for each branch, also with the thousands of rows
         -- that a `git gc` makes.
         CREATE INDEX IF NOT EXISTS idx_queue_intents_repository
             ON queue_intents(kind, path_text, state DESC, enqueued_at_ms)
             WHERE path_text LIKE '%.git%';",
    )?;
    Ok(())
}

/// The first finding of SQLite's page check, or `None` for a sound file. Run
/// once per daemon start: a damaged page inside a table otherwise fails
/// later, at run time, on every start.
pub(crate) fn finding_of_the_page_check(
    connection: &Connection,
) -> Result<Option<String>, StateDbError> {
    let finding: String = connection.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    Ok((finding != "ok").then_some(finding))
}

enum QuarantineReason {
    Corrupt(String),
    OtherSchema(i64),
}

/// Removes the databases set aside next to `path` longer ago than the
/// retention window. The time is the one in the file name.
fn prune_quarantined(path: &Path, now: SystemTime) {
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let name = name.to_string_lossy();
    let Ok(now_ms) = system_time_to_millis(now) else {
        return;
    };
    let cutoff =
        now_ms.saturating_sub(i64::try_from(QUARANTINE_RETENTION.as_millis()).unwrap_or(i64::MAX));
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        let Some(suffix) = file_name.strip_prefix(&*name) else {
            continue;
        };
        if !(suffix.starts_with(".corrupt-") || suffix.starts_with(".schema-v")) {
            continue;
        }
        let set_aside_at = suffix
            .rsplit('-')
            .next()
            .and_then(|text| text.parse::<i64>().ok());
        if set_aside_at.is_some_and(|at| at < cutoff) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn has_schema_meta(connection: &Connection) -> Result<bool, StateDbError> {
    Ok(connection
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'schema_meta'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .is_some())
}

fn read_schema_version(connection: &Connection) -> Result<Option<i64>, StateDbError> {
    let version = connection
        .query_row(
            "SELECT schema_version FROM schema_meta WHERE singleton = 1",
            [],
            |row| row.get::<_, i64>(0),
        )
        .optional()?;

    if let Some(version) = version
        && version <= 0
    {
        return Err(StateDbError::InvalidSchemaVersion(version));
    }

    Ok(version)
}

/// Counts queue rows in `state`, or the workable rows (pending and
/// leased) when `state` is `None`.
fn count_intents(connection: &Connection, state: Option<&str>) -> Result<usize, StateDbError> {
    let count = match state {
        Some(state) => connection
            .prepare_cached("SELECT COUNT(*) FROM queue_intents WHERE state = ?")?
            .query_row(params![state], |row| row.get::<_, i64>(0))?,
        None => connection
            .prepare_cached("SELECT COUNT(*) FROM queue_intents WHERE state IN (?, ?)")?
            .query_row(params![STATE_PENDING, STATE_LEASED], |row| {
                row.get::<_, i64>(0)
            })?,
    };
    Ok(count as usize)
}

/// Raw column tuple for a `queue_intents` row, in the canonical
/// `id, path_text, kind, enqueued_at_ms, available_at_ms, leased_at_ms,
/// attempt_count, last_error` order.
type RawIntentRow = (
    i64,
    String,
    String,
    i64,
    i64,
    i64,
    Option<i64>,
    i64,
    Option<String>,
    Option<String>,
    i64,
    i64,
);

const INTENT_COLUMNS: &str = "id, path_text, kind, priority_rank, enqueued_at_ms, available_at_ms, \
                              leased_at_ms, attempt_count, last_error, remote_path_text, approved, \
                              wait_count";

fn intent_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawIntentRow> {
    Ok((
        row.get::<_, i64>(0)?,
        row.get::<_, String>(1)?,
        row.get::<_, String>(2)?,
        row.get::<_, i64>(3)?,
        row.get::<_, i64>(4)?,
        row.get::<_, i64>(5)?,
        row.get::<_, Option<i64>>(6)?,
        row.get::<_, i64>(7)?,
        row.get::<_, Option<String>>(8)?,
        row.get::<_, Option<String>>(9)?,
        row.get::<_, i64>(10)?,
        row.get::<_, i64>(11)?,
    ))
}

fn raw_intent_to_record(raw: RawIntentRow) -> Result<DurableIntentRecord, StateDbError> {
    let (
        id,
        path_text,
        kind,
        priority_rank,
        enqueued_at_ms,
        available_at_ms,
        leased_at_ms,
        attempt_count,
        last_error,
        remote_path_text,
        approved,
        wait_count,
    ) = raw;
    Ok(DurableIntentRecord {
        id,
        path: path_from_text(path_text),
        kind: intent_kind_from_label(&kind)?,
        priority_rank: u8::try_from(priority_rank).unwrap_or(u8::MAX),
        enqueued_at: millis_to_system_time(enqueued_at_ms)?,
        available_at: millis_to_system_time(available_at_ms)?,
        leased_at: leased_at_ms.map(millis_to_system_time).transpose()?,
        attempt_count: validate_attempt_count(attempt_count)?,
        wait_count: u32::try_from(wait_count).unwrap_or(u32::MAX),
        last_error: last_error.map(|value| sanitize_persisted_error(&value)),
        remote_path: remote_path_text,
        approved: approved != 0,
    })
}

fn fetch_intent(
    connection: &Connection,
    id: i64,
) -> Result<Option<DurableIntentRecord>, StateDbError> {
    let raw_intent = connection
        .query_row(
            &format!(
                "SELECT {INTENT_COLUMNS}
                 FROM queue_intents
                 WHERE id = ?"
            ),
            params![id],
            intent_from_row,
        )
        .optional()?;

    raw_intent.map(raw_intent_to_record).transpose()
}

fn fetch_failed_intent(
    connection: &Connection,
    id: i64,
) -> Result<Option<DurableFailedIntentRecord>, StateDbError> {
    let raw_intent = connection
        .query_row(
            "SELECT id, path_text, kind, failure_kind, enqueued_at_ms, failed_at_ms, attempt_count, last_error
             FROM failed_intents
             WHERE id = ?",
            params![id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, String>(7)?,
                ))
            },
        )
        .optional()?;

    raw_intent
        .map(
            |(
                row_id,
                path_text,
                kind,
                failure_kind,
                enqueued_at_ms,
                failed_at_ms,
                attempt_count,
                last_error,
            )| {
                Ok(DurableFailedIntentRecord {
                    id: row_id,
                    path: path_from_text(path_text),
                    kind: intent_kind_from_label(&kind)?,
                    failure_kind: terminal_failure_from_label(&failure_kind)?,
                    enqueued_at: millis_to_system_time(enqueued_at_ms)?,
                    failed_at: millis_to_system_time(failed_at_ms)?,
                    attempt_count: validate_attempt_count(attempt_count)?,
                    last_error: sanitize_persisted_error(&last_error),
                })
            },
        )
        .transpose()
}

/// Notes `folder` and the folders it is in as folders of the sync
/// index, from `folder` up to the first one that is noted already: a
/// noted folder has the folders it is in noted, so a new file in a
/// known folder costs one look.
fn note_index_folder(connection: &Connection, folder: &Path) -> Result<(), StateDbError> {
    let mut note = connection.prepare_cached(
        "INSERT OR IGNORE INTO index_folders (path_text, fold_key) VALUES (?1, ?2)",
    )?;
    for folder in folder.ancestors() {
        let text = path_to_text(folder)?;
        if text.is_empty()
            || note.execute(params![text, vapor_shared::paths::fold_name(&text)])? == 0
        {
            break;
        }
    }
    Ok(())
}

/// Forgets the folder `folder_text` of the sync index with the folders
/// under it, so a noted folder keeps the folders it is in noted.
fn forget_index_folder(connection: &Connection, folder_text: &str) -> Result<(), StateDbError> {
    let (lower, upper) = rows_under_bounds(Path::new(folder_text))?;
    connection
        .prepare_cached(
            "DELETE FROM index_folders
             WHERE path_text = ?1 OR (path_text >= ?2 AND path_text < ?3)",
        )?
        .execute(params![folder_text, lower, upper])?;
    Ok(())
}

/// The durable spelling of a path. On Windows a path may arrive with
/// either separator (`docs/keep.txt` joined onto `C:\\watch`), and the
/// same file must key the same row, so the text is rebuilt from the
/// path's components, which spells every separator the OS way.
fn path_to_text(path: &Path) -> Result<String, StateDbError> {
    #[cfg(windows)]
    let normalized: PathBuf = path.components().collect();
    #[cfg(windows)]
    let path = normalized.as_path();
    path.to_str()
        .map(|s| s.to_string())
        .ok_or_else(|| StateDbError::NonUtf8Path(path.display().to_string()))
}

/// The row of the file at `path`, or the bounds of the rows under the folder at
/// it. The part of the other kind matches no row.
fn rows_of_the_entry(
    path: &Path,
    is_folder: bool,
) -> Result<(Option<String>, String, String), StateDbError> {
    if !is_folder {
        return Ok((Some(path_to_text(path)?), String::new(), String::new()));
    }
    let (lower, upper) = rows_under_bounds(path)?;
    Ok((None, lower, upper))
}

/// The key range that holds every path under `directory`: from the
/// folder's path plus a separator, up to the same text with the
/// separator's successor. A range on the primary key, so no scan.
fn rows_under_bounds(directory: &Path) -> Result<(String, String), StateDbError> {
    let base = path_to_text(directory)?;
    let separator = std::path::MAIN_SEPARATOR;
    let after = char::from_u32(separator as u32 + 1).unwrap_or(separator);
    Ok((format!("{base}{separator}"), format!("{base}{after}")))
}

/// The text that every path under `prefix` sorts before, for a prefix
/// that ends in a separator: the prefix with the separator's successor
/// in its place. The highest character as a bound would leave out a
/// name that starts with it.
fn after_every_path_under(prefix: &str) -> String {
    let separator = std::path::MAIN_SEPARATOR;
    let after = char::from_u32(separator as u32 + 1).unwrap_or(separator);
    let mut bound = prefix.strip_suffix(separator).unwrap_or(prefix).to_string();
    bound.push(after);
    bound
}

/// Steps through the newest queued deletions in the order of their
/// index and keeps the paths of folders, at most
/// `QUEUED_FOLDER_DELETIONS_KEPT`: the read stops there.
fn read_folder_deletions(
    statement: &mut rusqlite::Statement<'_>,
) -> Result<Vec<PathBuf>, StateDbError> {
    let mut rows = statement.query(params![constants::engine::QUEUED_DELETIONS_READ as i64])?;
    let mut paths = Vec::new();
    while paths.len() < constants::engine::QUEUED_FOLDER_DELETIONS_KEPT
        && let Some(row) = rows.next()?
    {
        if let Some(path) = row.get::<_, Option<String>>(0)? {
            paths.push(path_from_text(path));
        }
    }
    Ok(paths)
}

fn path_from_text(text: String) -> PathBuf {
    PathBuf::from(text)
}

pub(crate) fn system_time_to_millis(time: SystemTime) -> Result<i64, StateDbError> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| StateDbError::TimeBeforeUnixEpoch)?;
    let millis = i64::try_from(duration.as_millis())
        .map_err(|_| StateDbError::InvalidTimestampMillis(i64::MAX))?;
    if !(0..=constants::state::MAX_TIMESTAMP_MILLIS).contains(&millis) {
        return Err(StateDbError::InvalidTimestampMillis(millis));
    }
    Ok(millis)
}

fn millis_to_system_time(millis: i64) -> Result<SystemTime, StateDbError> {
    if !(0..=constants::state::MAX_TIMESTAMP_MILLIS).contains(&millis) {
        return Err(StateDbError::InvalidTimestampMillis(millis));
    }
    Ok(UNIX_EPOCH + Duration::from_millis(millis as u64))
}

fn sanitize_persisted_error(raw: &str) -> String {
    // The start of such a reason is a mark that its wait is found by. The
    // path after it can hold a text that is taken for a secret.
    let mark = UNKNOWN_RULES_PREFIXES
        .into_iter()
        .chain(BLOCKED_BY_THEIR_REASON)
        .find(|prefix| raw.starts_with(prefix))
        .unwrap_or_default();
    let sanitized = sanitize_diagnostic_text(&raw[mark.len()..]);
    [mark, &sanitized]
        .concat()
        .chars()
        .take(constants::state::MAX_DIAGNOSTIC_TEXT_LENGTH)
        .collect()
}

fn validate_attempt_count(value: i64) -> Result<u32, StateDbError> {
    if !(0..=i64::from(constants::state::MAX_ATTEMPT_COUNT)).contains(&value) {
        return Err(StateDbError::InvalidAttemptCount(value));
    }

    Ok(value as u32)
}

/// A key that sorts after every key that starts with `prefix`. Keys
/// are compared byte for byte, so the keys of a prefix are one range of
/// the primary key, and the last code point of Unicode ends it.
fn key_after_prefix(prefix: &str) -> String {
    format!("{prefix}\u{10FFFF}")
}

/// An upload record as `state_entries` holds it.
struct StoredUploadRecord {
    key: String,
    path: String,
    value: String,
    updated_at_ms: i64,
}

/// The upload record of the path `path_text`, if there is one. Two
/// paths can share a key, so a record counts only when its value names
/// the path.
fn upload_record_of(
    connection: &Connection,
    path_text: &str,
) -> Result<Option<StoredUploadRecord>, StateDbError> {
    let key = constants::state::upload_record_key(path_text);
    let entry = connection
        .prepare_cached("SELECT value, updated_at_ms FROM state_entries WHERE key = ?")?
        .query_row(params![key], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .optional()?;
    Ok(entry.and_then(|(value, updated_at_ms)| {
        let path = constants::state::parse_upload_record(&value)?.0.to_string();
        (path == path_text).then_some(StoredUploadRecord {
            key,
            path,
            value,
            updated_at_ms,
        })
    }))
}

/// The upload records of the paths under the folder whose rows
/// [`rows_under_bounds`] gives as `lower` and `upper`. The key of a
/// record is a hash of its path, so the records are read by the prefix
/// of their keys and kept by the path in their values. An install has
/// a record only for an upload whose outcome is not recorded yet.
fn upload_records_under(
    connection: &Connection,
    lower: &str,
    upper: &str,
) -> Result<Vec<StoredUploadRecord>, StateDbError> {
    let prefix = constants::state::UPLOAD_RECORD_KEY_PREFIX;
    let mut statement = connection.prepare_cached(
        "SELECT key, value, updated_at_ms FROM state_entries WHERE key >= ?1 AND key < ?2",
    )?;
    let rows = statement.query_map(params![prefix, key_after_prefix(prefix)], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut records = Vec::new();
    for row in rows {
        let (key, value, updated_at_ms) = row?;
        let Some((path, _)) = constants::state::parse_upload_record(&value) else {
            continue;
        };
        if path >= lower && path < upper {
            records.push(StoredUploadRecord {
                key,
                path: path.to_string(),
                value,
                updated_at_ms,
            });
        }
    }
    Ok(records)
}

/// Whether an intent at exactly `path_text` is pending or leased.
fn has_queued_intent(connection: &Connection, path_text: &str) -> Result<bool, StateDbError> {
    Ok(connection
        .prepare_cached(
            "SELECT 1 FROM queue_intents WHERE path_text = ? AND state IN (?, ?) LIMIT 1",
        )?
        .exists(params![path_text, STATE_PENDING, STATE_LEASED])?)
}

/// The records at `file` and between the bounds that were written before
/// `before_ms`. The record of a path with queued work is left out: an upload
/// that is out can land after that time.
fn upload_records_written_before(
    connection: &Connection,
    file: Option<&str>,
    lower: &str,
    upper: &str,
    before_ms: i64,
) -> Result<Vec<StoredUploadRecord>, StateDbError> {
    let mut records = upload_records_under(connection, lower, upper)?;
    if let Some(file) = file {
        records.extend(upload_record_of(connection, file)?);
    }
    let mut old = Vec::with_capacity(records.len());
    for record in records {
        if record.updated_at_ms < before_ms && !has_queued_intent(connection, &record.path)? {
            old.push(record);
        }
    }
    Ok(old)
}

fn delete_upload_records(
    connection: &Connection,
    records: &[StoredUploadRecord],
) -> Result<(), StateDbError> {
    for record in records {
        connection.execute(
            "DELETE FROM state_entries WHERE key = ?",
            params![record.key],
        )?;
    }
    Ok(())
}

/// Moves the records that `moves` names to their new paths, each with
/// its uploads and its time, and removes the records that sat at those
/// paths and at `replaced`: paths whose rows a moved row replaces. A
/// record is read against the row of its path, and a row that another
/// row replaced takes its record with it.
fn move_upload_records(
    connection: &Connection,
    moves: Vec<(StoredUploadRecord, String)>,
    replaced: &[String],
) -> Result<(), StateDbError> {
    let mut stale = Vec::new();
    for path in replaced.iter().chain(moves.iter().map(|(_, to)| to)) {
        stale.extend(upload_record_of(connection, path)?);
    }
    delete_upload_records(connection, &stale)?;
    for (record, _) in &moves {
        connection.execute(
            "DELETE FROM state_entries WHERE key = ?",
            params![record.key],
        )?;
    }
    for (record, to) in moves {
        let value = format!("{to}{}", &record.value[record.path.len()..]);
        // A path that a record cannot hold goes with no record, as at
        // the dispatch of an upload.
        if to.contains('\n') || value.len() > constants::state::MAX_STATE_VALUE_LENGTH {
            continue;
        }
        connection.execute(
            "INSERT INTO state_entries (key, value, updated_at_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value,
                                            updated_at_ms = excluded.updated_at_ms",
            params![
                constants::state::upload_record_key(&to),
                value,
                record.updated_at_ms
            ],
        )?;
    }
    Ok(())
}

/// The state entry with what the user accepted to lose with the answer
/// to the question `id`.
fn accepted_loss_key(id: i64) -> String {
    format!("{}{id}", constants::state::ACCEPTED_LOSS_KEY_PREFIX)
}

fn validate_state_key(key: &str) -> Result<(), StateDbError> {
    if key.is_empty() || key.len() > constants::state::MAX_STATE_KEY_LENGTH {
        return Err(StateDbError::InvalidStateValue(format!(
            "state key length {} is outside 1..={}",
            key.len(),
            constants::state::MAX_STATE_KEY_LENGTH
        )));
    }

    Ok(())
}

fn validate_state_value(value: &str) -> Result<(), StateDbError> {
    if value.len() > constants::state::MAX_STATE_VALUE_LENGTH {
        return Err(StateDbError::InvalidStateValue(format!(
            "state value length {} exceeds {}",
            value.len(),
            constants::state::MAX_STATE_VALUE_LENGTH
        )));
    }

    Ok(())
}

fn number_from_row(number: i64) -> u64 {
    u64::from_ne_bytes(number.to_ne_bytes())
}

fn change_time_from_row(since_ns: i64) -> Option<SystemTime> {
    let since = Duration::from_nanos(since_ns.unsigned_abs());
    SystemTime::UNIX_EPOCH.checked_add(since)
}

fn intent_kind_label(kind: PendingIntentKind) -> &'static str {
    match kind {
        PendingIntentKind::Upload => "upload",
        PendingIntentKind::Delete => "delete",
        PendingIntentKind::Rename => "rename",
        PendingIntentKind::Download => "download",
        PendingIntentKind::ApplyRemoteDelete => "apply_remote_delete",
        PendingIntentKind::ReconcileSubtree => "reconcile_subtree",
        PendingIntentKind::CompareContent => "compare_content",
    }
}

fn intent_kind_from_label(label: &str) -> Result<PendingIntentKind, StateDbError> {
    match label {
        "upload" => Ok(PendingIntentKind::Upload),
        "delete" => Ok(PendingIntentKind::Delete),
        "rename" => Ok(PendingIntentKind::Rename),
        "download" => Ok(PendingIntentKind::Download),
        "apply_remote_delete" => Ok(PendingIntentKind::ApplyRemoteDelete),
        "reconcile_subtree" => Ok(PendingIntentKind::ReconcileSubtree),
        "compare_content" => Ok(PendingIntentKind::CompareContent),
        other => Err(StateDbError::InvalidIntentKind(other.to_string())),
    }
}

fn terminal_failure_label(failure_kind: RetryFailureKind) -> Option<&'static str> {
    match failure_kind {
        RetryFailureKind::Authentication => Some("authentication"),
        RetryFailureKind::Permanent => Some("permanent"),
        RetryFailureKind::Transient | RetryFailureKind::RateLimited { .. } => None,
    }
}

fn terminal_failure_from_label(label: &str) -> Result<RetryFailureKind, StateDbError> {
    match label {
        "authentication" => Ok(RetryFailureKind::Authentication),
        "permanent" => Ok(RetryFailureKind::Permanent),
        other => Err(StateDbError::InvalidIntentState(format!(
            "invalid terminal failure kind '{other}'"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retry::RetryFailureKind;
    use std::fs;
    use tempfile::TempDir;

    fn hour(number: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + number * 3_600)
    }

    /// Gives the file at `path` a row, with the id `id` when there is one.
    fn has_a_row(state_db: &mut DurableStateDb, path: &Path, id: Option<&str>) {
        state_db
            .set_sync_index(path, "hash", 1, None, None, "op0", hour(0))
            .expect("a row");
        if let Some(id) = id {
            (state_db.set_sync_index_remote_id(path, id)).expect("its id");
        }
    }

    /// A device with no connection tries a save again and again. The first try, which
    /// the cloud can have in hand, stays on record until a listing shows that the
    /// object does not hold it, a day after the last word of it.
    #[test]
    fn an_upload_with_no_outcome_stays_on_record_through_the_tries_that_follow() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut state_db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        for tried in 0..12 {
            let op_id = format!("op{tried}");
            (state_db.record_upload_asked("x", &op_id, "base", "hash", hour(1)))
                .expect("a try goes out");
            if tried < 10 {
                (state_db.request_came_back("x", &op_id, hour(1))).expect("no answer");
            }
        }
        state_db
            .end_upload_asked("x", "op11")
            .expect("the last one landed");

        let on_record =
            |state_db: &DurableStateDb, id, op_id| state_db.upload_asked(id, op_id).expect("read");
        let first = on_record(&state_db, "x", "op0").expect("a try");
        assert_eq!(
            (first.content_hash.as_str(), first.sent_after()),
            ("hash", Some(hour(1)))
        );
        assert_eq!(on_record(&state_db, "x", "op11"), None, "it landed");
        assert_eq!(on_record(&state_db, "y", "op0"), None, "another object");
        let sent = |hash| state_db.upload_asked_that_sent("x", hash).expect("read");
        assert!(sent("hash").is_some());
        assert!(sent("other").is_none());

        // The device sleeps while one try is out.
        let look = |state_db: &mut DurableStateDb, listed_at, on_record_then: [bool; 2]| {
            (state_db.end_uploads_that_are_not_in("x", hour(listed_at))).expect("a listing");
            let left = ["op0", "op10"].map(|op_id| on_record(state_db, "x", op_id).is_some());
            assert_eq!(left, on_record_then, "a listing at hour {listed_at}");
        };
        look(&mut state_db, 25, [true, true]);
        look(&mut state_db, 26, [false, true]);
        look(&mut state_db, 99, [false, true]);
        let last = on_record(&state_db, "x", "op10").expect("it is out");
        (state_db.request_came_back("x", "op10", hour(100))).expect("no answer");
        let back = on_record(&state_db, "x", "op10");
        assert_eq!(back.expect("a try").sent_after(), last.sent_after());
        look(&mut state_db, 124, [false, true]);
        look(&mut state_db, 125, [false, false]);
        assert!(!state_db.any_upload_asked().expect("read"));
    }

    /// The number tells one file at a path from another. A row that waits for a comparison
    /// tells nothing of what is there now, also when it kept the number.
    #[test]
    fn a_row_that_waits_for_its_comparison_cannot_tell_another_file() {
        for (number, waits, cannot_tell) in [
            (Some(7), false, false),
            (Some(7), true, true),
            (None, false, true),
        ] {
            let temp_dir = TempDir::new().expect("temp dir");
            let file = temp_dir.path().join("a.txt");
            let mut state_db =
                DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
            state_db.keep_the_numbers_of_files(true);
            (state_db.set_sync_index(&file, "hash", 1, None, None, "op1", hour(1))).expect("a row");
            let version = LocalVersion {
                modified_at: hour(1),
                number,
                changed_at: None,
            };
            (state_db.set_sync_index_local_version(&file, version)).expect("its version");
            if waits {
                (state_db.compare_the_content_of(&file)).expect("a write is reported");
            }
            let row = state_db.sync_index(&file).expect("read").expect("the row");
            assert_eq!(row.has_the_number_of(Some(version)), number.is_some());
            let answer = (state_db.compare_a_file_with_no_number(&file)).expect("asked");
            assert_eq!(answer, cannot_tell, "number {number:?}, waits {waits}");
        }
    }

    /// An upload that landed after its object got another name counts for the text that it
    /// brought, and for no other one. It can not land late, and it ends after a day.
    #[test]
    fn an_upload_that_left_its_name_counts_until_the_text_changes_or_a_day_ends() {
        let temp_dir = TempDir::new().expect("temp dir");
        let file = temp_dir.path().join("a.txt");
        let mut state_db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        (state_db.record_upload_asked("x", "op1", "base", "hash", hour(1))).expect("it goes out");
        (state_db.keep_upload_that_left_its_name("x", "op1", &file, hour(2))).expect("it landed");
        (state_db.keep_upload_that_left_its_name("y", "op1", &file, hour(2))).expect("no record");

        let is_asked = |state_db: &mut DurableStateDb, hash| {
            (state_db.set_sync_index(&file, hash, 1, None, None, "op1", hour(2))).expect("a row");
            (state_db.set_sync_index_remote_id(&file, "x")).expect("its id");
            let row = state_db.synced_row(&file).expect("read").expect("a row");
            state_db.another_text_is_asked(&row).expect("read")
        };
        assert!(!is_asked(&mut state_db, "a newer text"));
        assert!(is_asked(&mut state_db, "hash"));
        assert_eq!(state_db.uploads_asked().expect("read"), [""; 0]);
        assert!((state_db.upload_asked_that_sent("x", "hash").expect("read")).is_none());
        for (listed_at, stays) in [(25, true), (27, false)] {
            (state_db.end_uploads_that_are_not_in("x", hour(listed_at))).expect("a listing");
            assert_eq!(is_asked(&mut state_db, "hash"), stays, "hour {listed_at}");
        }
    }

    /// The save of the user landed in the backup of another program, and the backup went. The
    /// record says one time where the user saved the file. It says nothing when the file holds
    /// another text by then or never left its place, when a later upload into the backup is
    /// out, and when the path is too long for it.
    #[test]
    fn a_record_says_one_time_where_a_save_that_comes_back_was_made() {
        let long = ["a"; 30].map(|name| name.repeat(200)).join("/");
        for (saved_at, back_from, holds, later_one, says) in [
            ("a.txt", "a.txt.old", "hash", false, true),
            ("a.txt", "a.txt.old", "a newer text", false, false),
            ("a.txt", "a.txt.old", "hash", true, false),
            ("a.txt", "a.txt", "hash", false, false),
            (&*long, "a.txt.old", "hash", false, false),
        ] {
            let temp_dir = TempDir::new().expect("temp dir");
            let [saved_at, back_from] =
                [saved_at, back_from].map(|name| temp_dir.path().join(name));
            let mut state_db =
                DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
            (state_db.record_upload_asked("x", "op1", "base", "hash", hour(1))).expect("it leaves");
            if later_one {
                (state_db.record_upload_asked("x", "op2", "hash", "newer", hour(1)))
                    .expect("it leaves too");
            }
            (state_db.keep_upload_that_left_its_name("x", "op1", &saved_at, hour(2)))
                .expect("it landed");
            let take = |state_db: &mut DurableStateDb| {
                (state_db.take_where_it_was_saved(&back_from, holds, hour(4))).expect("read")
            };
            assert_eq!(take(&mut state_db), None, "the backup is there");
            (state_db.note_that_a_save_comes_back("x", &back_from, hour(3))).expect("it went");
            assert_eq!(take(&mut state_db), says.then(|| saved_at.clone()));
            assert_eq!(take(&mut state_db), None, "one time");
            assert!(
                state_db.any_upload_asked().expect("read"),
                "the record stays"
            );
        }
    }

    /// A row says that another object has the path of its file: when a scan gives the row, or the
    /// folder above it, the id of another one. The move of a folder keeps that. A listing with
    /// the own object ends it.
    #[test]
    fn a_row_says_that_another_object_has_the_path_until_its_own_one_is_there() {
        let temp_dir = TempDir::new().expect("temp dir");
        let (folder, moved) = (temp_dir.path().join("src"), temp_dir.path().join("src2"));
        let mut state_db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        for (name, id) in [("a.txt", "a"), ("b.txt", "b")] {
            let file = folder.join(name);
            (state_db.set_sync_index(&file, "hash", 1, None, None, "op1", hour(1))).expect("a row");
            (state_db.set_sync_index_remote_id(&file, id)).expect("its id");
        }
        let marked = |state_db: &DurableStateDb, folder: &Path| {
            ["a.txt", "b.txt"].map(|name| state_db.is_displaced(&folder.join(name)).expect("read"))
        };
        (state_db.record_synced_folder(&folder, "one", hour(2))).expect("the folder");
        assert_eq!(marked(&state_db, &folder), [false, false]);
        // A scan finds another file at the name, and gives the row its id.
        (state_db.compare_another_cloud_object(&folder.join("a.txt"), "other")).expect("a file");
        (state_db.set_sync_index_remote_id(&folder.join("a.txt"), "other")).expect("its id");
        assert_eq!(marked(&state_db, &folder), [true, false]);
        assert!(!state_db.holds_files_with_no_path(&folder).expect("read"));
        let own = state_db.displaced_object(&folder.join("a.txt"));
        assert_eq!(own.expect("read").as_deref(), Some("a"));

        // Another folder has the path. Nobody listed it yet.
        (state_db.record_synced_folder(&folder, "two", hour(3))).expect("another folder");
        assert_eq!(marked(&state_db, &folder), [true, true]);
        (state_db.rekey_sync_index_under(&folder, &moved)).expect("the user renames the folder");
        (state_db.record_synced_folder(&moved, "two", hour(4))).expect("its row");
        assert_eq!(marked(&state_db, &moved), [true, true]);

        for (name, id) in [("a.txt", "a"), ("b.txt", "b")] {
            (state_db.compare_another_cloud_object(&moved.join(name), id)).expect("a listing");
        }
        assert_eq!(marked(&state_db, &moved), [false, false]);
        // The folder here can still have the id of the other one.
        assert_eq!(state_db.synced_folder_id(&moved).expect("read"), None);
    }

    /// A removal with no outcome counts for its object only, until its own outcome
    /// is known. When a listing a day after it shows the object where its row is, the
    /// cloud carries it out no more. While work waits at the file, the record stays.
    #[test]
    fn a_removal_with_no_outcome_is_known_until_its_object_outlives_it() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut state_db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let asked = |db: &DurableStateDb, id| db.removal_is_asked(id).expect("read");
        let [file, other] = ["/root/a.txt", "/root/b.txt"].map(Path::new);
        assert!(!asked(&state_db, "x"));
        (state_db.record_removal_asked("x", "op1", SeenObject::file("a.txt"), hour(0)))
            .and_then(|()| {
                state_db.record_removal_asked("x", "op2", SeenObject::file("a.txt"), hour(1))
            })
            .and_then(|()| state_db.end_removal_asked("y", "op2"))
            .and_then(|()| state_db.end_removal_asked("x", "op2"))
            .expect("the first one stays");
        assert!(asked(&state_db, "x") && !asked(&state_db, "y"));
        has_a_row(&mut state_db, file, Some("x"));

        // The request is out. The device can sleep for some days before it goes out.
        let look = |db: &mut DurableStateDb, id: &str, here: &Path, at: u64| {
            (db.end_requests_that_an_object_outlived(id, here, hour(at))).expect("look");
        };
        look(&mut state_db, "x", file, 99);
        (state_db.request_came_back("x", "op2", hour(2))).expect("another request");
        look(&mut state_db, "x", file, 99);
        assert!(asked(&state_db, "x"));

        // Its job ended, and nobody heard the outcome.
        (state_db.request_came_back("x", "op1", hour(2))).expect("the job ended");
        for (id, here, at, why) in [
            ("x", file, 26, "too early"),
            ("x", other, 27, "it is not where its row is"),
            ("y", file, 27, "another object"),
        ] {
            look(&mut state_db, id, here, at);
            assert!(asked(&state_db, "x"), "{why}");
        }
        (state_db.enqueue_intent(file, PendingIntentKind::Delete, hour(1))).expect("queue");
        look(&mut state_db, "x", file, 27);
        assert!(asked(&state_db, "x"), "work waits at the file");
        let work = (state_db.lease_next_ready(hour(1)).expect("lease")).expect("the work");
        assert!(state_db.complete_leased(work.id).expect("done"));

        // Each request has a time of its own. The daemon stops with the second one out,
        // which went out at the end of that run at the latest.
        (state_db.record_removal_asked("x", "op3", SeenObject::file("a.txt"), hour(20)))
            .expect("record");
        look(&mut state_db, "x", file, 27);
        let left = state_db.on_record::<AskedRemoval>("x").expect("read");
        assert_eq!(
            left.expect("a record").requests.len(),
            1,
            "the old one ends"
        );
        let seen = SeenObject::file("a.txt");
        for wanted in [vec![("x".to_string(), "op3".to_string(), seen)], Vec::new()] {
            let cut_off = state_db.removals_that_a_stop_cut_off(hour(30));
            assert_eq!(cut_off.expect("the next start"), wanted);
        }
        look(&mut state_db, "x", file, 54);
        assert!(asked(&state_db, "x"));
        look(&mut state_db, "x", file, 55);
        assert!(!asked(&state_db, "x"));

        // An entry has a longest length. One of that length can come back.
        let longest = (0..constants::state::MAX_STATE_VALUE_LENGTH)
            .rev()
            .find(|length| {
                let id = "i".repeat(*length);
                (state_db.record_removal_asked(&id, "op", SeenObject::file("a.txt"), hour(2)))
                    .is_ok()
            });
        let id = "i".repeat(longest.expect("a length"));
        (state_db.request_came_back(&id, "op", hour(3))).expect("it fits");
        (state_db.forget_removal_asked(&id)).expect("it goes");

        // After a month, one that no row names goes with the next record. The row can
        // name another object by then.
        (state_db.record_removal_asked("x", "op3", SeenObject::file("a.txt"), hour(0)))
            .and_then(|()| {
                state_db.record_removal_asked("z", "op3", SeenObject::file("a.txt"), hour(0))
            })
            .and_then(|()| {
                state_db.record_removal_asked("w", "op4", SeenObject::file("a.txt"), hour(31 * 24))
            })
            .expect("record");
        assert!(asked(&state_db, "x") && !asked(&state_db, "z"));
        has_a_row(&mut state_db, file, Some("x2"));
        (state_db.record_removal_asked("v", "op5", SeenObject::file("a.txt"), hour(31 * 24)))
            .expect("record");
        assert!(!asked(&state_db, "x") && asked(&state_db, "w"));
    }

    /// What this device saw of an object is on record while the request is out. The
    /// record of a folder ends with the job. A path that is too long for an entry
    /// leaves the record of a file, and gives a folder none.
    #[test]
    fn a_removal_keeps_what_was_seen_while_it_is_out() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut state_db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let folder = |path: &str| SeenObject {
            is_folder: true,
            ..SeenObject::file(path)
        };
        (state_db.record_removal_asked("x", "op1", SeenObject::file("a.txt"), hour(0)))
            .and_then(|()| state_db.request_came_back("x", "op1", hour(1)))
            .and_then(|()| state_db.record_removal_asked("x", "op2", folder("a"), hour(2)))
            .and_then(|()| state_db.record_removal_asked("x", "op3", folder("b"), hour(3)))
            .expect("record");
        let cut_off = (state_db.removals_that_a_stop_cut_off(hour(4))).expect("the next start");
        let wanted = [("op2", "a"), ("op3", "b")]
            .map(|(op_id, path)| ("x".to_string(), op_id.to_string(), folder(path)));
        assert_eq!(cut_off, wanted);
        assert!(state_db.removal_is_asked("x").expect("read"), "the file");
        state_db.end_removal_asked("x", "op1").expect("its outcome");
        assert!(!state_db.any_removal_asked().expect("read"), "no folder");

        let long = "p".repeat(constants::state::MAX_STATE_VALUE_LENGTH);
        (state_db.record_removal_asked("y", "op4", folder(&long), hour(5))).expect_err("a folder");
        assert!(!state_db.any_removal_asked().expect("read"));
        (state_db.record_removal_asked("y", "op4", SeenObject::file(&long), hour(5)))
            .expect("a file");
        assert!(state_db.removal_is_asked("y").expect("read"));
        let cut_off = state_db.removals_that_a_stop_cut_off(hour(6));
        assert_eq!(cut_off.expect("the next start"), []);
    }

    /// Each try of an upload keeps its place while all of them are out, also on a
    /// device with the longest name.
    #[test]
    fn a_full_record_of_uploads_that_are_out_fits() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut state_db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let prefix = crate::executor::own_op_id_prefix(&"d".repeat(32), "default");
        let most = constants::state::UPLOADS_ON_RECORD_PER_OBJECT;
        let op_id = |tried: usize| format!("{prefix}{}-a{}-t{}", i64::MAX, tried, i64::MAX);
        let (object, hash) = ("i".repeat(64), "h".repeat(64));
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        for tried in 0..most {
            (state_db.record_upload_asked(&object, &op_id(tried), &hash, &hash, now))
                .expect("it fits");
        }
        for tried in 0..most {
            let asked = state_db.upload_asked(&object, &op_id(tried));
            assert!(asked.expect("read").is_some(), "{tried}");
        }
    }

    /// The answers of moves of one object were lost, one after the other. Each of
    /// them counts until its own outcome is known, or until the object outlives it and
    /// no file that it names can need the record.
    #[test]
    fn a_move_with_no_outcome_is_known_by_its_object_its_tag_and_its_files() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut state_db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let [file, one, two] =
            ["/root/file.txt", "/root/one.txt", "/root/two\n.txt"].map(Path::new);
        let asked = |db: &DurableStateDb| db.move_asked("x").expect("read");
        let took = |db: &DurableStateDb, path: &Path, id: Option<&str>| {
            db.an_open_move_took_from(path, id).expect("read")
        };
        assert_eq!(asked(&state_db), None);
        assert!(!state_db.any_move_asked().expect("read"));

        state_db
            .record_move_asked("x", "op1", (file, two), hour(0))
            .expect("record");
        let first = asked(&state_db).expect("a record");
        assert!(first.has_the_tag("op1") && !first.has_the_tag("op2"));
        assert_eq!(first.taken_from("op1"), Some(file));
        assert!(first.is_for_another_file_than(one));
        assert!(!first.is_for_another_file_than(two), "a retry of one file");
        assert!(took(&state_db, file, Some("x")) && took(&state_db, file, None));
        assert!(!took(&state_db, file, Some("y")), "a later upload");
        assert!(!took(&state_db, two, Some("x")), "the file that asked");
        assert!(took(&state_db, one, Some("x")), "it has a new name by now");
        assert!(!took(&state_db, one, None), "nothing says which file it is");

        state_db
            .record_move_asked("x", "op2", (file, one), hour(1))
            .and_then(|()| state_db.record_move_asked("y", "op2", (two, one), hour(1)))
            .and_then(|()| state_db.end_move_asked("x", "op2"))
            .expect("the second one landed");
        assert_eq!(asked(&state_db), Some(first), "the first one is open");
        assert!(took(&state_db, two, Some("y")), "the one of another object");
        (state_db.request_came_back("y", "op2", hour(1))).expect("its job ended");
        // The row has the new path of the file, and the object is at the old one still.
        has_a_row(&mut state_db, one, Some("y"));
        (state_db.end_requests_that_an_object_outlived("y", two, hour(26))).expect("look");
        assert!(took(&state_db, two, Some("y")));
        // The object is where its row is. The row of the file that had it names no
        // object, so only the record tells what became of that one.
        has_a_row(&mut state_db, two, None);
        (state_db.end_requests_that_an_object_outlived("y", one, hour(26))).expect("look");
        assert!(took(&state_db, two, None));
        state_db.remove_sync_index(two).expect("the row goes");
        (state_db.end_requests_that_an_object_outlived("y", one, hour(26))).expect("look");
        assert!(!took(&state_db, two, None));

        state_db.end_move_asked("x", "op1").expect("all are over");
        assert!(!state_db.any_move_asked().expect("read"));

        // After a month, one whose object no row names goes with the next record. The
        // file that had the object still needs it while its row names none.
        has_a_row(&mut state_db, file, None);
        let month = |state_db: &mut DurableStateDb| {
            (state_db.record_move_asked("z", "op4", (one, two), hour(32 * 24)))
                .and_then(|()| state_db.end_move_asked("z", "op4"))
                .expect("record");
        };
        (state_db.record_move_asked("x", "op3", (file, two), hour(0))).expect("record");
        // The daemon stops while that move is out, and starts a day later.
        let cut_off = (state_db.moves_that_a_stop_cut_off(hour(30))).expect("the next start");
        let op3 = MoveCutOff {
            id: "x".to_string(),
            op_id: "op3".to_string(),
            from: file.to_path_buf(),
            to: two.to_path_buf(),
        };
        assert_eq!(cut_off, [op3]);
        assert_eq!(
            state_db.moves_that_a_stop_cut_off(hour(30)).expect("told"),
            []
        );
        has_a_row(&mut state_db, file, Some("x"));
        (state_db.end_requests_that_an_object_outlived("x", file, hour(54))).expect("look");
        assert!(asked(&state_db).is_some(), "it went out before the start");
        state_db.remove_sync_index(file).expect("another row");
        has_a_row(&mut state_db, file, None);
        month(&mut state_db);
        assert!(asked(&state_db).is_some());
        state_db.remove_sync_index(file).expect("the row goes");
        month(&mut state_db);
        assert!(!state_db.any_move_asked().expect("read"));
    }

    #[test]
    fn opening_database_creates_schema_and_parent_directory() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");

        let database = DurableStateDb::open(&database_path).expect("open durable state db");

        assert_eq!(database.path(), database_path.as_path());
        assert!(database_path.exists());
        assert_eq!(
            database.schema_version().expect("schema version"),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(database.queue_depth().expect("queue depth"), 0);
    }

    #[test]
    fn two_connections_that_open_a_new_database_at_once_both_open() {
        // The daemon at a first start, and a command that reads the
        // decisions at the same moment. Without the wait, about one
        // round in three refused one of the two.
        for _ in 0..40 {
            let temp_dir = TempDir::new().expect("temp dir");
            let database_path = temp_dir.path().join("state/vapor.sqlite");
            let start = std::sync::Arc::new(std::sync::Barrier::new(2));
            let opens: Vec<_> = (0..2)
                .map(|_| {
                    let start = start.clone();
                    let database_path = database_path.clone();
                    std::thread::spawn(move || {
                        start.wait();
                        DurableStateDb::open(&database_path).map(|_| ())
                    })
                })
                .collect();
            for open in opens {
                open.join().expect("join").expect("both open");
            }
        }
    }

    #[test]
    fn enqueue_and_complete_intent_round_trip() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");

        let queued = database
            .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(100))
            .expect("enqueue intent");
        assert_eq!(queued.path, path);
        assert_eq!(queued.kind, PendingIntentKind::Upload);
        assert_eq!(queued.attempt_count, 0);
        assert_eq!(database.pending_depth().expect("pending depth"), 1);

        let leased = database
            .lease_next_ready(timestamp_ms(100))
            .expect("lease next ready")
            .expect("leased record");
        assert_eq!(leased.id, queued.id);
        assert_eq!(leased.attempt_count, 0);
        assert!(leased.leased_at.is_some());
        assert_eq!(database.pending_depth().expect("pending depth"), 0);
        assert_eq!(database.leased_depth().expect("leased depth"), 1);

        assert!(
            database
                .complete_leased(leased.id)
                .expect("complete leased")
        );
        assert_eq!(database.queue_depth().expect("queue depth"), 0);
    }

    fn index_a_file(db: &mut DurableStateDb, path: &str) {
        db.record_synced_version(
            Path::new(path),
            "hash",
            1,
            None,
            None,
            "op",
            timestamp_ms(1),
        )
        .expect("a row of the index");
    }

    #[test]
    fn the_count_of_the_queue_grows_with_each_new_file_and_follows_every_way_out() {
        use PendingIntentKind::{Download, ReconcileSubtree, Upload};
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.sqlite");
        let file = |name: &str| PathBuf::from("/v").join(name);
        let fresh = crate::safeguards::IntentSource::Fresh;
        let mut db = DurableStateDb::open(&path).expect("open");
        let of = |db: &mut DurableStateDb| {
            let depth = db.queue_depth().expect("depth") as u64;
            let blocked = db.blocked_depth().expect("blocked") as u64;
            let soon = timestamp_ms(1);
            db.queue_count(depth, blocked, soon).expect("count")
        };
        let count = |db: &mut DurableStateDb| {
            let count = of(db);
            (count.files, count.waiting, count.bytes)
        };
        assert_eq!(count(&mut db), (0, 0, 0));

        let batch = [
            (file("a"), Upload, timestamp_ms(1)),
            (file("b"), Upload, timestamp_ms(1)),
            (file("folder"), ReconcileSubtree, timestamp_ms(1)),
        ];
        db.with_sizes([(file("a"), 10), (file("other"), 99)], |db| {
            db.enqueue_intents_coalesced(&batch, fresh)
        })
        .expect("queue");
        assert_eq!(count(&mut db), (2, 2, 10), "a scan is no file");
        assert_eq!((of(&mut db).scans, of(&mut db).blocked), (1, 0));
        db.connection
            .execute(
                "UPDATE queue_intents SET attempt_count = 5, last_error = 'no'
                 WHERE kind = 'reconcile_subtree'",
                [],
            )
            .expect("a folder that cannot be listed");
        let now = of(&mut db);
        assert_eq!(
            (now.waiting, now.scans, now.blocked),
            (2, 0, 0),
            "a scan that is blocked finds no files, and it is no blocked file"
        );

        // Asked for again: no new file, and its size is the one of now.
        db.with_sizes([(file("a"), 30), (file("b"), 5)], |db| {
            db.enqueue_intents_coalesced(&batch, fresh)
        })
        .expect("queue");
        assert_eq!(count(&mut db), (2, 2, 35));
        db.with_sizes([(file("c"), 100)], |db| {
            db.enqueue_download_from(&file("c"), "/c", timestamp_ms(2))
        })
        .expect("queue");
        assert_eq!(count(&mut db), (3, 3, 135));

        // One ends, and the others go many at a time.
        let leased = db
            .lease_ready_batch(timestamp_ms(3), 1, timestamp_ms(0))
            .expect("lease");
        assert_eq!(count(&mut db).1, 3, "a file that runs is not done");
        // A scan meets the file while it runs.
        let again = [(leased[0].path.clone(), leased[0].kind, timestamp_ms(3))];
        db.with_sizes([(leased[0].path.clone(), 1_000)], |db| {
            db.enqueue_intents_coalesced(&again, fresh)
        })
        .expect("queue");
        assert_eq!(db.queue_depth().expect("depth"), 5, "with the scan");
        assert_eq!(count(&mut db), (3, 3, 135), "it is still one file");
        // The second row is tried, waits again, and a scan meets it again.
        let tried = db
            .lease_ready_batch(timestamp_ms(3), 5, timestamp_ms(0))
            .expect("lease");
        assert_eq!(count(&mut db), (3, 3, 135), "with both rows leased");
        for row in &tried {
            db.defer_leased(row.id, timestamp_ms(3), "the file runs")
                .expect("wait");
        }
        assert_eq!(count(&mut db), (3, 3, 135));
        db.with_sizes([(leased[0].path.clone(), 1_000)], |db| {
            db.enqueue_intents_coalesced(&again, fresh)
        })
        .expect("queue");
        assert_eq!(count(&mut db), (3, 3, 135), "its first row still runs");
        let size = db.queued_size(leased[0].id);
        assert!(db.complete_leased(leased[0].id).expect("complete"));
        assert_eq!(count(&mut db), (3, 3, 135 - size), "it waits one more time");
        let leased = db
            .lease_ready_batch(timestamp_ms(3), 5, timestamp_ms(0))
            .expect("lease");
        let of_the_scan = leased.iter().find(|row| row.path == again[0].0);
        let of_the_scan = of_the_scan.expect("the row of the scan").id;
        assert!(db.complete_leased(of_the_scan).expect("complete"));
        assert_eq!(count(&mut db), (3, 2, 135 - size));
        db.connection
            .execute("DELETE FROM queue_intents WHERE kind = 'download'", [])
            .expect("a way out that names no row");
        let left = count(&mut db);
        assert_eq!((left.0, left.1), (3, 1));
        assert!(
            left.2 <= 30,
            "the size of the row that went is gone: {left:?}"
        );

        // Another start counts from what waits.
        drop(db);
        let mut db = DurableStateDb::open(&path).expect("open");
        assert_eq!(count(&mut db), (1, 1, 0));
        db.enqueue_intents_coalesced(&[(file("d"), Download, timestamp_ms(4))], fresh)
            .expect("queue");
        assert_eq!(count(&mut db), (2, 2, 0));
    }

    /// The sizes live in memory. A start leases many files before its scan
    /// comes to them, and in a small sync these are all of them.
    #[test]
    fn a_file_that_runs_since_the_start_gets_its_size_from_the_scan() {
        let folder = tempfile::tempdir().expect("folder");
        let path = folder.path().join("vapor.sqlite");
        let large = Path::new("/v/large").to_path_buf();
        let found = [(large.clone(), PendingIntentKind::Upload, timestamp_ms(1))];
        let scan = |db: &mut DurableStateDb, size: u64| {
            db.with_sizes([(large.clone(), size)], |db| {
                db.enqueue_intents_coalesced(
                    &found,
                    crate::safeguards::IntentSource::ReconcileBacklog,
                )
            })
            .expect("queue");
        };
        let mut db = DurableStateDb::open(&path).expect("open");
        scan(&mut db, 10_000);
        assert_eq!(count_at(&mut db, 3).bytes, 10_000);
        drop(db);

        let mut db = DurableStateDb::open(&path).expect("open");
        let leased = db
            .lease_ready_batch(timestamp_ms(3), 1, timestamp_ms(0))
            .expect("lease");
        assert_eq!(count_at(&mut db, 3).bytes, 0);
        scan(&mut db, 10_000);
        let count = count_at(&mut db, 3);
        assert_eq!((count.files, count.waiting, count.bytes), (1, 1, 10_000));
        // The next scan finds a file whose size is known.
        scan(&mut db, 20_000);
        assert_eq!(count_at(&mut db, 3).bytes, 10_000);
        assert!(db.complete_leased(leased[0].id).expect("complete"));
        assert_eq!(count_at(&mut db, 3).bytes, 0);
    }

    /// The user removed a file and put it back. The removal runs or waits
    /// again, and the bytes are those of the upload, one time.
    #[test]
    fn a_removal_takes_no_size_of_the_file_that_is_there_again() {
        let mut db = DurableStateDb::open_in_memory().expect("open");
        let path = Path::new("/v/large").to_path_buf();
        db.enqueue_intent(&path, PendingIntentKind::Delete, timestamp_ms(1))
            .expect("queue");
        let removal = db
            .lease_ready_batch(timestamp_ms(3), 1, timestamp_ms(0))
            .expect("lease")[0]
            .id;
        let back = [(path.clone(), PendingIntentKind::Upload, timestamp_ms(2))];
        let is_back = |db: &mut DurableStateDb| {
            db.with_sizes([(path.clone(), 10_000)], |db| {
                db.enqueue_intents_coalesced(&back, crate::safeguards::IntentSource::Fresh)
            })
            .expect("queue");
            count_at(db, 3).bytes
        };
        assert_eq!(is_back(&mut db), 10_000, "while the removal runs");
        db.defer_leased(removal, timestamp_ms(4), "it waits")
            .expect("wait");
        assert_eq!(is_back(&mut db), 10_000, "while it waits again");
        let leased = db
            .lease_ready_batch(timestamp_ms(5), 5, timestamp_ms(0))
            .expect("lease");
        assert!(leased.iter().any(|row| row.id == removal));
        assert!(db.complete_leased(removal).expect("complete"));
        assert_eq!(count_at(&mut db, 5).bytes, 10_000, "after it");
    }

    /// What the status asks: all the rows, and the blocked ones of them.
    fn count_at(db: &mut DurableStateDb, soon: u64) -> crate::queue_tally::QueueCount {
        let depth = db.queue_depth().expect("depth") as u64;
        let blocked = db.blocked_depth().expect("blocked") as u64;
        db.queue_count(depth, blocked, timestamp_ms(soon))
            .expect("count")
    }

    /// Most rows have no size here, so a size that stays is no row too many.
    #[test]
    fn the_size_of_a_file_goes_with_it_whatever_way_it_leaves() {
        type Leave = fn(&mut DurableStateDb, i64);
        // The file that is handed over still waits, in another row.
        let ways: [(&str, u64, Leave); 4] = [
            ("done", 0, |db, id| {
                assert!(db.complete_leased(id).expect("complete"));
            }),
            ("refused for good", 0, |db, id| {
                db.finalize_leased_failure(id, RetryFailureKind::Permanent, "no", timestamp_ms(3))
                    .expect("fail");
            }),
            ("handed over", 10_000, |db, id| {
                let path = Path::new("/v/large");
                db.enqueue_intent(path, PendingIntentKind::Upload, timestamp_ms(3))
                    .expect("queue");
                assert!(db.hand_over_leased_to_queued(id).expect("hand over"));
            }),
            ("many at a time", 0, |db, id| {
                db.connection
                    .execute("DELETE FROM queue_intents WHERE id = ?", params![id])
                    .expect("delete");
            }),
        ];
        for (way, left, leave) in ways {
            let mut db = DurableStateDb::open_in_memory().expect("open");
            let large = PathBuf::from("/v/large");
            let upload = PendingIntentKind::Upload;
            db.with_sizes([(large.clone(), 10_000)], |db| {
                db.enqueue_intent(&large, upload, timestamp_ms(1))
            })
            .expect("queue");
            for name in ["a", "b", "c"] {
                let path = Path::new("/v").join(name);
                db.enqueue_intent(&path, upload, timestamp_ms(2))
                    .expect("queue");
            }
            assert_eq!(count_at(&mut db, 3).bytes, 10_000, "{way}");
            let leased = db
                .lease_ready_batch(timestamp_ms(3), 1, timestamp_ms(0))
                .expect("lease");
            assert_eq!(leased[0].path, large);
            leave(&mut db, leased[0].id);
            assert_eq!(count_at(&mut db, 3).bytes, left, "{way}");
        }
    }

    #[test]
    fn a_blocked_file_stays_blocked_while_it_is_tried_and_its_size_does_not_count() {
        let mut db = DurableStateDb::open_in_memory().expect("open");
        let path = Path::new("/v/locked");
        let upload = PendingIntentKind::Upload;
        db.with_sizes([(path.to_path_buf(), 10_000)], |db| {
            db.enqueue_intent(path, upload, timestamp_ms(1))
        })
        .expect("queue");
        let mut at = 2;
        for tries in 1..=constants::state::BLOCKED_AFTER_ATTEMPTS + 2 {
            at += 24 * 3_600_000;
            let leased = db
                .lease_next_ready(timestamp_ms(at))
                .expect("lease")
                .expect("due");
            let count = count_at(&mut db, at);
            let is_blocked = tries > constants::state::BLOCKED_AFTER_ATTEMPTS;
            assert_eq!(
                (count.waiting, count.blocked),
                (1, u64::from(is_blocked)),
                "try {tries}"
            );
            assert_eq!(count.bytes, if tries == 1 { 10_000 } else { 0 });
            db.schedule_retry(
                leased.id,
                RetryFailureKind::Transient,
                "locked",
                timestamp_ms(at),
            )
            .expect("retry");
            // A scan that sees it again knows no more about it.
            let again = [(path.to_path_buf(), upload, timestamp_ms(at))];
            db.with_sizes([(path.to_path_buf(), 10_000)], |db| {
                db.enqueue_intents_coalesced(&again, crate::safeguards::IntentSource::Fresh)
            })
            .expect("queue");
            assert_eq!(count_at(&mut db, at).bytes, 0, "try {tries}");
        }
    }

    /// The end of the first scan says which files the first sync still has to
    /// do. A scan of every day, a scan that the user asks for, and a restart
    /// leave it, or a profile that never rests would begin its first sync
    /// again with each of them.
    #[test]
    fn only_a_folder_that_the_first_scan_left_out_moves_the_end_of_that_scan() {
        let temp_dir = TempDir::new().expect("temp dir");
        let path = temp_dir.path().join("vapor.sqlite");
        let mut db = DurableStateDb::open(&path).expect("open");
        let ended = |db: &DurableStateDb| db.first_scan_ended().expect("the end");
        assert!(db.first_sync_goes_on(timestamp_ms(1)).expect("it begins"));
        db.first_scan_got_further(timestamp_ms(2))
            .expect("a folder");
        assert_eq!(ended(&db), None, "the first scan goes on");

        db.a_whole_scan_ended(timestamp_ms(3)).expect("the scan");
        db.a_whole_scan_ended(timestamp_ms(4))
            .expect("a later scan");
        assert_eq!(ended(&db), Some(timestamp_ms(3)));
        drop(db);
        let mut db = DurableStateDb::open(&path).expect("open again");
        db.a_whole_scan_ended(timestamp_ms(5))
            .expect("a start scan");
        assert_eq!(ended(&db), Some(timestamp_ms(3)));
        db.first_scan_got_further(timestamp_ms(6))
            .expect("a folder");
        assert_eq!(ended(&db), Some(timestamp_ms(6)));

        db.nothing_goes_on().expect("the end");
        assert_eq!(ended(&db), None, "the first sync is over");
        db.first_scan_got_further(timestamp_ms(7))
            .expect("a folder");
        assert!(!db.first_sync_goes_on(timestamp_ms(8)).expect("it is over"));
    }

    #[test]
    fn old_work_came_in_a_while_ago_and_waits_for_nothing() {
        let mut db = DurableStateDb::open_in_memory().expect("open");
        let has_old = |db: &DurableStateDb, by, now| {
            db.has_old_work(timestamp_ms(by), timestamp_ms(now))
                .expect("ask")
        };
        db.enqueue_intent(
            Path::new("/v/folder"),
            PendingIntentKind::ReconcileSubtree,
            timestamp_ms(1),
        )
        .expect("a scan");
        assert!(!has_old(&db, 9_000, 9_000), "a scan is no file");
        db.enqueue_intent(
            Path::new("/v/file"),
            PendingIntentKind::Upload,
            timestamp_ms(5_000),
        )
        .expect("a file");
        assert!(!has_old(&db, 4_999, 9_000), "it came in just now");
        assert!(has_old(&db, 5_000, 9_000));

        let full = format!("{}no room", constants::engine::CLOUD_FULL_WAIT_PREFIX);
        let changes = format!(
            "{}(3) it changed",
            constants::engine::SOURCE_CHANGED_WAIT_PREFIX
        );
        let unknown = format!("{}no permission", UNKNOWN_RULES_PREFIXES[0]);
        // Such as an open rebase, which can stay for days.
        let repair = format!("{}app", BLOCKED_BY_THEIR_REASON[0]);
        // Each reason, with whether the row is old work while it is due and
        // while it runs. One that runs has what it waited for.
        for (reason, due, runs) in [
            ("no answer", true, true),
            (&*unknown, false, true),
            (&*changes, false, false),
            (&*full, false, true),
            (SELF_ENDING_WAIT_REASONS[1], false, true),
            (&*repair, false, true),
        ] {
            for (state, is_old) in [(STATE_LEASED, runs), (STATE_PENDING, due)] {
                db.connection
                    .execute(
                        "UPDATE queue_intents
                         SET last_error = ?1, state = ?2, available_at_ms = 7000
                         WHERE kind = 'upload'",
                        params![reason, state],
                    )
                    .expect("a try that failed");
                assert_eq!(has_old(&db, 6_000, 7_000), is_old, "{reason}, {state}");
                assert!(!has_old(&db, 4_999, 9_000), "it came in just now");
            }
            assert!(!has_old(&db, 6_000, 6_999), "the next try is not due yet");
        }

        // A file that failed so often is tried again for days. Its bytes can
        // still move all night.
        for (tries, can_sync) in [
            (constants::state::BLOCKED_AFTER_ATTEMPTS - 1, true),
            (constants::state::BLOCKED_AFTER_ATTEMPTS, false),
        ] {
            for state in [STATE_LEASED, STATE_PENDING] {
                db.connection
                    .execute(
                        "UPDATE queue_intents
                         SET last_error = 'locked', state = ?1, attempt_count = ?2
                         WHERE kind = 'upload'",
                        params![state, tries],
                    )
                    .expect("tries that failed");
                assert!(has_old(&db, 6_000, 7_000), "{tries}, {state}");
                let without = db
                    .has_old_work_that_can_sync(timestamp_ms(6_000), timestamp_ms(7_000))
                    .expect("ask");
                assert_eq!(without, can_sync, "{tries}, {state}");
            }
        }
        db.connection
            .execute("UPDATE queue_intents SET attempt_count = 0", [])
            .expect("no try");

        // A file that a program always writes says nothing of the others, and
        // neither does the row that a save during its upload makes.
        db.connection
            .execute(
                "UPDATE queue_intents SET last_error = ?1, state = ?2 WHERE kind = 'upload'",
                [&*changes, STATE_LEASED],
            )
            .expect("the database");
        db.enqueue_intent(
            Path::new("/v/file"),
            PendingIntentKind::Upload,
            timestamp_ms(5_000),
        )
        .expect("a save during the upload");
        assert!(!has_old(&db, 6_000, 9_000));
        db.enqueue_intent(
            Path::new("/v/large"),
            PendingIntentKind::Upload,
            timestamp_ms(5_000),
        )
        .expect("a file that nobody changes");
        assert!(has_old(&db, 6_000, 9_000));
        db.connection
            .execute(
                "DELETE FROM queue_intents WHERE path_text = ?1",
                [path_to_text(Path::new("/v/large")).expect("a path")],
            )
            .expect("it is up");
        assert!(!has_old(&db, 6_000, 9_000), "only the database is left");
    }

    /// A save during an upload makes a row of its own. It waits for the upload,
    /// and it never becomes old work next to the row whose try failed.
    #[test]
    fn a_file_that_changes_during_each_upload_is_old_work_only_in_its_first_try() {
        let mut db = DurableStateDb::open_in_memory().expect("open");
        let file = PathBuf::from("/v/database");
        let save = |db: &mut DurableStateDb, at| {
            let saved = [(file.clone(), PendingIntentKind::Upload, timestamp_ms(at))];
            db.enqueue_intents_coalesced(&saved, crate::safeguards::IntentSource::Fresh)
                .expect("a save");
        };
        let start = |db: &mut DurableStateDb, at| {
            let at = timestamp_ms(at);
            let leased = db.lease_ready_batch(at, 10, at).expect("lease");
            assert_eq!(leased.len(), 1, "one row of the file is due");
            leased[0].id
        };
        let is_old = |db: &DurableStateDb, at: u64| {
            db.has_old_work(timestamp_ms(at - 30_000), timestamp_ms(at))
                .expect("ask")
        };

        save(&mut db, 1_000);
        let uploads = start(&mut db, 1_000);
        assert!(is_old(&db, 40_000), "no try has failed yet");
        for upload in 1..=5 {
            let began = upload * 100_000;
            save(&mut db, began + 5_000);
            assert_eq!(is_old(&db, began + 50_000), upload == 1, "{upload}");
            // The new row is due, and the file is being sent.
            let waits = start(&mut db, began + 50_000);
            assert_ne!(waits, uploads);
            db.requeue_leased(
                waits,
                timestamp_ms(began + 51_000),
                Some(WAITS_FOR_ITS_PATH),
            )
            .expect("put back");
            assert_eq!(is_old(&db, began + 52_000), upload == 1, "{upload}");

            let failed = began + 60_000;
            let changed = format!(
                "{}({upload}) it changed",
                constants::engine::SOURCE_CHANGED_WAIT_PREFIX
            );
            db.defer_leased(uploads, timestamp_ms(failed + 4_000), &changed)
                .expect("the file changed");
            for after in [0, 1_000, 4_000, 30_000] {
                assert!(!is_old(&db, failed + after), "{upload}, {after}");
            }
            assert_eq!(start(&mut db, failed + 4_000), uploads, "it goes up again");
            assert!(!is_old(&db, failed + 35_000), "{upload}");
        }
    }

    #[test]
    fn the_look_for_old_work_reads_few_rows_of_a_deep_queue() {
        let mut db = DurableStateDb::open_in_memory().expect("open");
        let files: Vec<_> = (0..10_000)
            .map(|file| {
                let path = PathBuf::from(format!("/v/{file}"));
                (path, PendingIntentKind::Upload, timestamp_ms(5_000))
            })
            .collect();
        db.enqueue_intents_coalesced(&files, crate::safeguards::IntentSource::Fresh)
            .expect("queue");
        let ask = |db: &DurableStateDb, by| {
            db.has_old_work(timestamp_ms(by), timestamp_ms(9_000))
                .expect("ask")
        };
        let began = Instant::now();
        for _ in 0..100 {
            assert!(!ask(&db, 4_999), "all of it is new");
        }
        let one = began.elapsed() / 100;
        println!("one look at {} new rows takes {one:?}", files.len());
        assert!(ask(&db, 5_000));

        // What runs shows also behind many files that wait for room.
        let full = format!("{}no room", constants::engine::CLOUD_FULL_WAIT_PREFIX);
        db.connection
            .execute("UPDATE queue_intents SET last_error = ?1", [&full])
            .expect("a full cloud");
        assert!(!ask(&db, 5_000));
        db.connection
            .execute(
                "UPDATE queue_intents SET state = 'leased', last_error = NULL WHERE id = 9000",
                [],
            )
            .expect("a download");
        assert!(ask(&db, 5_000));

        let plan: Vec<String> = db
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {}", old_work_query()))
            .expect("prepare")
            .query_map(params!["reconcile_subtree", 1, 1, 5], |row| row.get(3))
            .expect("plan")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert!(
            plan.iter()
                .any(|step| step.contains("USING INDEX idx_queue_intents_order")),
            "{plan:?}"
        );
        assert!(
            !plan.iter().any(|step| {
                step.contains("TEMP B-TREE")
                    || (step.contains("queue_intents") && !step.contains("USING"))
            }),
            "{plan:?}"
        );
    }

    #[test]
    fn a_scan_counts_when_it_is_due_soon_and_can_run() {
        let mut db = DurableStateDb::open_in_memory().expect("open");
        db.enqueue_intent_with_available_at(
            Path::new("/v/folder"),
            PendingIntentKind::ReconcileSubtree,
            timestamp_ms(1),
            timestamp_ms(900_000),
        )
        .expect("queue");
        assert_eq!(count_at(&mut db, 899_999).scans, 0);
        assert_eq!(count_at(&mut db, 900_000).scans, 1);
        db.connection
            .execute(
                "UPDATE queue_intents SET attempt_count = 9, last_error = 'no', state = 'leased'",
                [],
            )
            .expect("a folder that cannot be listed, tried again");
        assert_eq!(count_at(&mut db, 900_000).scans, 0);
    }

    #[test]
    fn the_error_of_most_files_that_wait_is_the_one_of_the_queue() {
        let mut db = DurableStateDb::open_in_memory().expect("open");
        assert_eq!(db.most_common_error().expect("read"), None);
        for (name, error, tries) in [
            ("a", Some("no route"), 1),
            ("b", Some("no route"), 2),
            ("c", Some("locked"), 1),
            ("d", None, 0),
            // Blocked files say why themselves.
            ("e", Some("no permission"), 9),
            ("f", Some("no permission"), 9),
            ("g", Some("no permission"), 9),
        ] {
            let path = Path::new("/v").join(name);
            let id = db
                .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(1))
                .expect("queue")
                .id;
            db.connection
                .execute(
                    "UPDATE queue_intents SET last_error = ?, attempt_count = ? WHERE id = ?",
                    params![error, tries, id],
                )
                .expect("a try");
        }
        let error = db.most_common_error().expect("read");
        assert_eq!(error.as_deref(), Some("no route"));
    }

    #[test]
    fn the_first_sync_goes_on_until_it_ended_and_begins_again_with_another_folder() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.sqlite");
        let open = || DurableStateDb::open(&path).expect("open");
        let mut db = open();
        assert!(db.first_sync_goes_on(timestamp_ms(1)).expect("read"));
        index_a_file(&mut db, "/v/a");
        drop(db);
        // A restart in the middle, with files that synced.
        let mut db = open();
        assert!(db.first_sync_goes_on(timestamp_ms(2)).expect("read"));
        db.enqueue_intent(
            Path::new("/v/a"),
            PendingIntentKind::Upload,
            timestamp_ms(2),
        )
        .expect("queue");
        db.enqueue_intent(
            Path::new("/v/b"),
            PendingIntentKind::Upload,
            timestamp_ms(2),
        )
        .expect("queue");
        let count = db.first_sync_count().expect("count");
        assert_eq!((count.synced, count.waiting), (1, 1), "`a` is done");

        db.nothing_goes_on().expect("rest");
        assert!(
            db.first_sync_goes_on(timestamp_ms(3)).expect("read"),
            "nothing waits, and the scan can still find files"
        );
        db.a_whole_scan_ended(timestamp_ms(3)).expect("scan");
        assert!(db.first_sync_goes_on(timestamp_ms(3)).expect("read"));
        drop(db);
        let mut db = open();
        db.nothing_goes_on().expect("rest");
        assert!(!db.first_sync_goes_on(timestamp_ms(4)).expect("read"));
        // Another scan opens nothing.
        db.a_whole_scan_ended(timestamp_ms(4)).expect("scan");
        assert!(!db.first_sync_goes_on(timestamp_ms(4)).expect("read"));

        db.forget_the_sync_index().expect("another folder");
        assert!(db.first_sync_goes_on(timestamp_ms(5)).expect("read"));
        db.nothing_goes_on().expect("rest");
        assert!(
            db.first_sync_goes_on(timestamp_ms(5)).expect("read"),
            "the scan of the folder before does not count"
        );
    }

    /// A version before stored nothing about the first sync, and left a mark
    /// only after an answer about a root.
    #[test]
    fn a_database_of_a_version_before_says_by_its_rows_whether_the_first_sync_is_over() {
        for (rows, answer_is_done, goes_on) in [(true, false, true), (false, true, true)] {
            let mut db = DurableStateDb::open_in_memory().expect("open");
            if rows {
                index_a_file(&mut db, "/v/a");
            }
            if !answer_is_done {
                let key = constants::state::MERGE_WITHOUT_DELETIONS_KEY;
                db.set_state(key, "1", timestamp_ms(1)).expect("mark");
            }
            let case = format!("rows {rows}, answer done {answer_is_done}");
            assert_eq!(
                db.first_sync_goes_on(timestamp_ms(2)).expect("read"),
                goes_on,
                "{case}"
            );
            // It is stored now, so more rows change nothing.
            index_a_file(&mut db, "/v/b");
            assert_eq!(
                db.first_sync_goes_on(timestamp_ms(3)).expect("read"),
                goes_on,
                "{case}"
            );
        }
    }

    /// The version before stored nothing about the first sync. 200 files synced,
    /// and so many more were never sent.
    #[test]
    fn an_older_first_sync_goes_on_only_with_a_good_part_of_the_files_left() {
        for (left, scan_ended_first, goes_on) in [
            (200, false, true),
            (200, true, true),
            (99, false, false),
            (0, false, false),
        ] {
            let case = format!("{left} files left, scan ended first: {scan_ended_first}");
            let mut db = DurableStateDb::open_in_memory().expect("open");
            for file in 0..200 {
                index_a_file(&mut db, &format!("/v/synced-{file}"));
            }
            for file in 0..left {
                let path = PathBuf::from(format!("/v/new-{file}"));
                db.enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(1))
                    .expect("queue");
            }
            // An edit of a synced file is no file that is left.
            for file in 0..150 {
                let path = PathBuf::from(format!("/v/synced-{file}"));
                db.enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(1))
                    .expect("queue");
            }
            assert!(!db.first_sync_goes_on(timestamp_ms(2)).expect("read"));
            if !scan_ended_first {
                let looked = db.look_at_an_older_first_sync(timestamp_ms(2));
                assert_eq!(looked.expect("look"), goes_on, "{case}");
            }
            db.a_whole_scan_ended(timestamp_ms(3)).expect("scan");
            assert_eq!(
                db.first_sync_goes_on(timestamp_ms(4)).expect("read"),
                goes_on,
                "{case}"
            );
            db.nothing_goes_on().expect("rest");
            for _ in 0..2 {
                assert!(!db.first_sync_goes_on(timestamp_ms(5)).expect("read"));
                let looked = db.look_at_an_older_first_sync(timestamp_ms(5));
                assert!(!looked.expect("look"), "{case}: it is over");
            }
        }
    }

    #[test]
    fn the_pace_of_a_first_sync_outlives_a_restart_and_goes_with_that_first_sync() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.sqlite");
        let open = || DurableStateDb::open(&path).expect("open");
        let is_fast = |db: &DurableStateDb| db.first_sync_takes_full_speed().expect("read");
        let mut db = open();
        assert!(is_fast(&db));
        db.run_the_first_sync(false, timestamp_ms(1)).expect("pace");
        drop(db);
        let mut db = open();
        db.forget_the_sync_index().expect("the first contact");
        assert!(db.first_sync_goes_on(timestamp_ms(2)).expect("read"));
        index_a_file(&mut db, "/v/a");
        drop(db);
        let mut db = open();
        assert!(!is_fast(&db), "after the start and a restart");
        db.a_whole_scan_ended(timestamp_ms(3)).expect("scan");
        assert!(!is_fast(&db), "files still wait");
        db.nothing_goes_on().expect("rest");
        assert!(is_fast(&db), "it ended");

        db.forget_the_sync_index().expect("another folder");
        assert!(is_fast(&db), "the next first sync is another one");
        db.run_the_first_sync(false, timestamp_ms(4)).expect("pace");
        index_a_file(&mut db, "/v/b");
        assert!(!is_fast(&db));
        db.forget_the_sync_index().expect("another folder again");
        assert!(is_fast(&db), "that first sync did not end, and is gone");
        db.run_the_first_sync(false, timestamp_ms(5)).expect("pace");
        db.run_the_first_sync(true, timestamp_ms(6)).expect("pace");
        assert!(is_fast(&db));
    }

    /// Somebody took a profile out of `vapor.json`, and a new one has its id.
    #[test]
    fn the_pace_of_a_new_profile_stays_in_the_database_that_an_older_one_left() {
        for older_version in [false, true] {
            let mut db = DurableStateDb::open_in_memory().expect("open");
            index_a_file(&mut db, "/v/a");
            if !older_version {
                assert!(!db.first_sync_goes_on(timestamp_ms(1)).expect("read"));
                db.a_whole_scan_ended(timestamp_ms(2)).expect("scan");
            }
            db.run_the_first_sync(false, timestamp_ms(3)).expect("pace");
            db.first_sync_goes_on(timestamp_ms(4)).expect("read");
            db.forget_the_sync_index()
                .expect("the folder of the new one");
            assert!(db.first_sync_goes_on(timestamp_ms(5)).expect("read"));
            let is_fast = |db: &DurableStateDb| db.first_sync_takes_full_speed().expect("read");
            assert!(!is_fast(&db), "older version: {older_version}");

            index_a_file(&mut db, "/w/a");
            db.forget_the_sync_index().expect("another folder");
            assert!(is_fast(&db), "that first sync is gone");

            // The new profile has the folders of the old one, which synced.
            index_a_file(&mut db, "/w/a");
            db.a_whole_scan_ended(timestamp_ms(6)).expect("scan");
            db.nothing_goes_on().expect("rest");
            db.run_the_first_sync(false, timestamp_ms(7)).expect("pace");
            assert!(!is_fast(&db));
            db.a_whole_scan_ended(timestamp_ms(8)).expect("scan");
            assert!(is_fast(&db), "no first sync is left for it");
        }
    }

    #[test]
    fn batched_leasing_preserves_ready_order() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let watch_root = PathBuf::from("/tmp/vapor-root");

        database
            .enqueue_intent(
                &watch_root.join("older.txt"),
                PendingIntentKind::Upload,
                timestamp_ms(100),
            )
            .expect("enqueue older intent");
        database
            .enqueue_intent(
                &watch_root.join("newer.txt"),
                PendingIntentKind::Upload,
                timestamp_ms(200),
            )
            .expect("enqueue newer intent");

        let leased = database
            .lease_ready_batch(timestamp_ms(200), 2, timestamp_ms(0))
            .expect("lease ready batch");

        assert_eq!(leased.len(), 2);
        assert_eq!(leased[0].path, watch_root.join("older.txt"));
        assert_eq!(leased[1].path, watch_root.join("newer.txt"));
    }

    #[test]
    fn downloads_that_wait_for_their_folder_leave_the_places_to_the_work_that_ends_their_wait() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        // Many downloads into `docs` wait, and are due again. Then a
        // scan finds the rename of `docs`: a deletion under the old
        // name, and an upload under the new one.
        for index in 0..20 {
            let id = database
                .enqueue_intent(
                    &root.join(format!("docs/new-{index:02}.bin")),
                    PendingIntentKind::Download,
                    timestamp_ms(1_000),
                )
                .expect("enqueue")
                .id;
            database
                .lease_ready_batch(timestamp_ms(1_000), 1, timestamp_ms(0))
                .expect("lease");
            assert!(
                database
                    .requeue_leased(
                        id,
                        timestamp_ms(10_000),
                        Some(constants::engine::DOWNLOAD_FOLDER_WAIT_REASON),
                    )
                    .expect("hold")
            );
        }
        for (path, kind) in [
            ("docs/a.txt", PendingIntentKind::Delete),
            ("papers/a.txt", PendingIntentKind::Upload),
        ] {
            database
                .enqueue_intents_coalesced(
                    &[(root.join(path), kind, timestamp_ms(20_000))],
                    crate::safeguards::IntentSource::ReconcileBacklog,
                )
                .expect("enqueue");
        }
        let longest = constants::engine::RENAME_HALF_WAIT_MAX_SECONDS * 1_000;
        let lease = |database: &mut DurableStateDb, now_ms: u64, limit: usize| {
            let leased = database
                .lease_ready_batch(timestamp_ms(now_ms), limit, timestamp_ms(0))
                .expect("lease");
            for intent in &leased {
                database
                    .requeue_leased(intent.id, intent.available_at, intent.last_error.as_deref())
                    .expect("hand back");
            }
            leased
                .iter()
                .map(|intent| intent.path.strip_prefix(&root).expect("name").to_owned())
                .collect::<Vec<_>>()
        };

        assert_eq!(
            lease(&mut database, 20_000, 3),
            ["docs/a.txt", "papers/a.txt", "docs/new-00.bin"].map(PathBuf::from)
        );
        // With other work due all the time, a download that is due for
        // as long as the longest wait gets its place in lease order.
        assert_eq!(
            lease(&mut database, 10_000 + longest, 1),
            [PathBuf::from("docs/new-00.bin")]
        );
    }

    #[test]
    fn a_deletion_that_waits_for_a_transfer_of_its_size_or_a_walk_takes_the_places_that_other_rows_leave()
     {
        for local_reason in [
            constants::engine::RENAME_HALF_WAIT_REASON,
            constants::engine::RENAME_HALF_SCAN_WAIT_REASON,
        ] {
            let temp_dir = TempDir::new().expect("temp dir");
            let database_path = temp_dir.path().join("state/vapor.sqlite");
            let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
            let root = PathBuf::from("/tmp/vapor-root");
            // Deletions of this device and of the cloud that wait for a
            // transfer of their size (this device's, or for a walk), one
            // that waits for something else, and the upload of a scan, all
            // due.
            for (name, kind) in [
                ("waits.txt", PendingIntentKind::Delete),
                ("cloud-waits.txt", PendingIntentKind::ApplyRemoteDelete),
                ("other.txt", PendingIntentKind::Delete),
            ] {
                database
                    .enqueue_intent(&root.join(name), kind, timestamp_ms(10_000))
                    .expect("enqueue");
            }
            for deletion in database
                .lease_ready_batch(timestamp_ms(10_000), 3, timestamp_ms(0))
                .expect("lease")
            {
                let reason = if deletion.path.ends_with("other.txt") {
                    "waits for the cloud"
                } else if deletion.path.ends_with("waits.txt") {
                    local_reason
                } else {
                    constants::engine::RENAME_HALF_WAIT_REASON
                };
                database
                    .requeue_leased(deletion.id, timestamp_ms(10_000), Some(reason))
                    .expect("hold");
            }
            database
                .enqueue_intents_coalesced(
                    &[(
                        root.join("scan.txt"),
                        PendingIntentKind::Upload,
                        timestamp_ms(10_000),
                    )],
                    crate::safeguards::IntentSource::ReconcileBacklog,
                )
                .expect("enqueue the upload");
            // Leases, and hands the rows back as they were.
            let lease =
                |database: &mut DurableStateDb, now_ms: u64, limit: usize, since_ms: u64| {
                    let leased = database
                        .lease_ready_batch(timestamp_ms(now_ms), limit, timestamp_ms(since_ms))
                        .expect("lease");
                    for intent in &leased {
                        database
                            .requeue_leased(
                                intent.id,
                                intent.available_at,
                                intent.last_error.as_deref(),
                            )
                            .expect("hand back");
                    }
                    leased
                        .iter()
                        .map(|intent| intent.path.file_name().expect("name").to_owned())
                        .collect::<Vec<_>>()
                };

            assert_eq!(
                lease(&mut database, 20_000, 2, 0),
                ["other.txt", "scan.txt"],
                "the rows that do not wait come first"
            );
            assert_eq!(
                lease(&mut database, 20_000, 4, 0),
                ["other.txt", "scan.txt", "waits.txt", "cloud-waits.txt"],
                "the waiting deletions take the places left, in lease order"
            );
            assert_eq!(
                lease(&mut database, 310_000, 2, 0),
                ["waits.txt", "cloud-waits.txt"],
                "a wait that ended leaves the row its usual place"
            );
            assert_eq!(
                lease(&mut database, 310_000, 2, 100_000),
                ["other.txt", "scan.txt"],
                "the wait counts from the start of the sync when that is later"
            );
        }
    }

    #[test]
    fn the_lease_of_scans_finds_each_scan_whatever_wrote_its_row() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut db = DurableStateDb::open(temp_dir.path().join("vapor.sqlite")).expect("open");
        let scan = PendingIntentKind::ReconcileSubtree;
        let now = timestamp_ms(1_000);
        let root = Path::new("/watch");
        use crate::safeguards::IntentSource::{Fresh, ReconcileBacklog};
        // The names of the folders have other ranks as names of files.
        for name in ["src", "Cargo.lock", "package.json", "main.rs"] {
            let row = |place: &str| (root.join(place).join(name), scan, now);
            for (place, first, second) in [
                ("fresh", Fresh, None),
                ("backlog", ReconcileBacklog, None),
                ("fresh-then-backlog", Fresh, Some(ReconcileBacklog)),
                ("backlog-then-fresh", ReconcileBacklog, Some(Fresh)),
            ] {
                for source in [Some(first), second].into_iter().flatten() {
                    db.enqueue_intents_coalesced(&[row(place)], source)
                        .expect("queue");
                }
            }
            db.enqueue_intent(&row("alone").0, scan, now)
                .expect("queue");
            db.enqueue_startup_reconcile_intent(&row("start").0, now)
                .expect("queue");
            db.queue_walk_that_waits(&row("waits").0, "a reason", now)
                .expect("queue");
        }
        // One that failed, and one that gave way to a new request.
        let leased = db.lease_scan(now, None).expect("lease").expect("a scan");
        db.schedule_retry(leased.id, RetryFailureKind::Transient, "no answer", now)
            .expect("retry");
        let leased = db.lease_scan(now, None).expect("lease").expect("a scan");
        db.enqueue_intents_coalesced(&[(leased.path, scan, now)], ReconcileBacklog)
            .expect("queue");
        assert!(db.hand_over_leased_to_queued(leased.id).expect("hand over"));

        let queued = db.queue_depth().expect("depth");
        assert_eq!(queued, 4 * 7);
        let later = timestamp_ms(60_000);
        let leased = std::iter::from_fn(|| db.lease_scan(later, None).expect("lease")).count();
        assert_eq!(leased, queued);
    }

    #[test]
    fn peek_next_ready_kind_reports_oldest_ready_intent_kind() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let watch_root = PathBuf::from("/tmp/vapor-root");

        database
            .enqueue_intent(
                &watch_root.join("delete.txt"),
                PendingIntentKind::Delete,
                timestamp_ms(100),
            )
            .expect("enqueue delete intent");
        database
            .enqueue_intent(
                &watch_root.join("upload.txt"),
                PendingIntentKind::Upload,
                timestamp_ms(200),
            )
            .expect("enqueue upload intent");

        assert_eq!(
            database
                .peek_next_ready_kind(timestamp_ms(200))
                .expect("peek next ready kind"),
            Some(PendingIntentKind::Delete)
        );
    }

    #[test]
    fn startup_reconcile_is_prioritized_ahead_of_existing_pending_work() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let watch_root = PathBuf::from("/tmp/vapor-root");

        database
            .enqueue_intent(
                &watch_root.join("src/main.rs"),
                PendingIntentKind::Upload,
                timestamp_ms(100),
            )
            .expect("enqueue upload intent");
        let startup_reconcile = database
            .enqueue_startup_reconcile_intent(&watch_root, timestamp_ms(200))
            .expect("enqueue startup reconcile intent");

        assert_eq!(startup_reconcile.kind, PendingIntentKind::ReconcileSubtree);
        assert_eq!(startup_reconcile.available_at, UNIX_EPOCH);

        let leased = database
            .lease_next_ready(timestamp_ms(200))
            .expect("lease next ready")
            .expect("leased record");
        assert_eq!(leased.path, watch_root);
        assert_eq!(leased.kind, PendingIntentKind::ReconcileSubtree);
    }

    #[test]
    fn startup_reconcile_is_deduplicated_when_one_already_exists() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let watch_root = PathBuf::from("/tmp/vapor-root");

        let first = database
            .enqueue_startup_reconcile_intent(&watch_root, timestamp_ms(100))
            .expect("enqueue first startup reconcile intent");
        let second = database
            .enqueue_startup_reconcile_intent(&watch_root, timestamp_ms(200))
            .expect("reuse startup reconcile intent");

        assert_eq!(database.queue_depth().expect("queue depth"), 1);
        assert_eq!(first.id, second.id);
        assert_eq!(second.available_at, UNIX_EPOCH);
    }

    #[test]
    fn writes_made_as_one_write_land_together_or_not_at_all() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let refuse = || StateDbError::InvalidStateValue("refused".to_string());
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1);

        // On its own: a failure takes the writes before it back.
        let failed: Result<(), _> = state_db.in_one_write(|state_db| {
            state_db.set_state("one", "1", at)?;
            Err(refuse())
        });
        assert!(failed.is_err());
        assert!(state_db.state("one").expect("read").is_none());
        state_db
            .in_one_write(|state_db| state_db.set_state("one", "1", at).map(|_| ()))
            .expect("write");
        assert!(state_db.state("one").expect("read").is_some());

        // Inside the batch of a tick: the failure takes back its own
        // writes and leaves the rest of the batch, and what the batch
        // commits is what a second handle would read.
        state_db.begin_batch().expect("begin");
        state_db.set_state("of-the-tick", "1", at).expect("write");
        let failed: Result<(), _> = state_db.in_one_write(|state_db| {
            state_db.set_state("two", "1", at)?;
            state_db.forget_the_sync_index()?;
            Err(refuse())
        });
        assert!(failed.is_err());
        state_db
            .in_one_write(|state_db| {
                state_db.set_state("three", "1", at)?;
                state_db.forget_the_local_folder(at).map(|_| ())
            })
            .expect("write");
        // A panic in the middle takes its writes back too: the tick
        // that catches it commits the batch.
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state_db.in_one_write(|state_db| -> Result<(), StateDbError> {
                state_db.set_state("four", "1", at)?;
                panic!("in the middle of the writes");
            })
        }));
        assert!(panicked.is_err());
        state_db.commit_batch().expect("commit");
        assert!(state_db.state("of-the-tick").expect("read").is_some());
        assert!(state_db.state("two").expect("read").is_none());
        assert!(state_db.state("three").expect("read").is_some());
        assert!(state_db.state("four").expect("read").is_none());
        // The database takes a batch and a write of its own again.
        state_db.begin_batch().expect("begin");
        state_db.set_state("five", "1", at).expect("write");
        state_db.commit_batch().expect("commit");
        assert!(state_db.state("five").expect("read").is_some());
    }

    #[test]
    fn a_batch_with_a_part_that_cannot_be_taken_back_alone_does_not_commit() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        state_db.begin_batch().expect("begin");
        state_db.set_state("of-the-tick", "1", at).expect("write");
        // The part fails, and its mark in the transaction is gone by
        // then, so its writes cannot be taken back alone.
        let failed: Result<(), _> = state_db.in_one_write(|state_db| {
            state_db.set_state("half", "1", at)?;
            state_db.connection.execute_batch("RELEASE one_write")?;
            Err(StateDbError::InvalidStateValue("refused".to_string()))
        });
        assert!(failed.is_err());
        // The batch would land with half of the part in it. It does not
        // land at all, and the caller learns that.
        assert!(state_db.commit_batch().is_err());
        assert!(state_db.state("of-the-tick").expect("read").is_none());
        assert!(state_db.state("half").expect("read").is_none());
        // The next batch is a batch like any other.
        state_db.begin_batch().expect("begin");
        state_db.set_state("next", "1", at).expect("write");
        state_db.commit_batch().expect("commit");
        assert!(state_db.state("next").expect("read").is_some());
    }

    #[test]
    fn a_part_that_ends_the_transaction_of_the_batch_takes_the_rest_of_the_batch_with_it() {
        // A full drive ends the whole transaction, not one statement.
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        state_db.fail_writes_and_end_the_transaction(
            "INSERT",
            "state_entries",
            "NEW.key = 'faulty'",
        );
        state_db.begin_batch().expect("begin");
        state_db.set_state("before", "1", at).expect("write");
        let failed =
            state_db.in_one_write(|state_db| state_db.set_state("faulty", "1", at).map(|_| ()));
        assert!(failed.is_err());
        // The tick goes on. Its later writes do not land one by one
        // while the batch reports that none of it was saved.
        state_db.set_state("after", "1", at).expect("write");
        assert!(state_db.commit_batch().is_err());
        for key in ["before", "faulty", "after"] {
            assert!(state_db.state(key).expect("read").is_none(), "{key} landed");
        }
        state_db.begin_batch().expect("begin");
        state_db.set_state("next", "1", at).expect("write");
        state_db.commit_batch().expect("commit");
        assert!(state_db.state("next").expect("read").is_some());
    }

    #[test]
    fn a_write_that_ends_the_transaction_of_the_batch_lets_no_later_write_land() {
        // Outside a part: a plain write of the tick ends the transaction
        // (a full disk), and the tick goes on writing.
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        state_db.fail_writes_and_end_the_transaction(
            "INSERT",
            "state_entries",
            "NEW.key = 'faulty'",
        );
        state_db.begin_batch().expect("begin");
        state_db.set_state("before", "1", at).expect("write");
        assert!(state_db.set_state("faulty", "1", at).is_err());
        assert!(
            state_db.set_state("after", "1", at).is_err(),
            "a later write of the batch is refused, not saved on its own"
        );
        // A read commits nothing, and goes on.
        assert!(state_db.state("before").expect("read").is_none());
        assert!(state_db.commit_batch().is_err());
        for key in ["before", "faulty", "after"] {
            assert!(state_db.state(key).expect("read").is_none(), "{key} landed");
        }
        // Outside a batch, writes land as before, and the next batch
        // saves.
        state_db.set_state("alone", "1", at).expect("write");
        state_db.begin_batch().expect("begin");
        state_db.set_state("next", "1", at).expect("write");
        state_db.commit_batch().expect("commit");
        for key in ["alone", "next"] {
            assert!(state_db.state(key).expect("read").is_some(), "{key}");
        }
    }

    #[test]
    fn a_write_with_a_part_that_cannot_be_taken_back_alone_lands_nothing() {
        // With no batch open, a write is the batch of the parts inside
        // it, and a part that cannot be taken back alone takes it all.
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        state_db.fail_writes_and_end_the_transaction(
            "INSERT",
            "state_entries",
            "NEW.key = 'faulty'",
        );
        let failed = state_db.in_one_write(|state_db| {
            state_db.set_state("one", "1", at)?;
            let _ignored =
                state_db.in_one_write(|state_db| state_db.set_state("faulty", "1", at).map(|_| ()));
            state_db.set_state("two", "1", at)?;
            Ok(())
        });
        assert!(failed.is_err());
        for key in ["one", "faulty", "two"] {
            assert!(state_db.state(key).expect("read").is_none(), "{key} landed");
        }
        // The mark went with that write: the next batch saves.
        state_db.begin_batch().expect("begin");
        state_db.set_state("next", "1", at).expect("write");
        state_db.commit_batch().expect("commit");
        assert!(state_db.state("next").expect("read").is_some());
    }

    #[test]
    fn a_queued_path_under_the_root_stays_whatever_its_first_character() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let at = UNIX_EPOCH + Duration::from_secs(1);
        let separator = std::path::MAIN_SEPARATOR_STR;
        let root = PathBuf::from(format!("{separator}home{separator}Docs"));
        let inside = [root.join("\u{10FFFF}"), root.join("\u{10FFFF}a.txt")];
        // The first text after every path under the root, and a path
        // under it: both are outside.
        let after = char::from_u32(std::path::MAIN_SEPARATOR as u32 + 1).expect("a character");
        let next_to_it = PathBuf::from(format!("{separator}home{separator}Docs{after}"));
        let under_next_to_it = next_to_it.join("x");
        for path in inside.iter().chain([&next_to_it, &under_next_to_it]) {
            state_db
                .enqueue_intent(path, PendingIntentKind::Upload, at)
                .expect("intent");
        }
        assert_eq!(state_db.intents_under(&root, -1).expect("count"), 2);
        assert_eq!(state_db.discard_queued_outside(&root).expect("discard"), 2);
        for path in &inside {
            assert_eq!(
                state_db.queued_kinds_at(path).expect("queue").len(),
                1,
                "{} went",
                path.display()
            );
        }
        for path in [&next_to_it, &under_next_to_it] {
            assert!(state_db.queued_kinds_at(path).expect("queue").is_empty());
        }
    }

    #[test]
    fn an_answer_that_a_new_local_folder_drops_goes_as_withdrawn() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let at = UNIX_EPOCH + Duration::from_secs(10);
        let path = PathBuf::from("/watch/a");
        let options = [DecisionOption {
            key: "keep-both".to_string(),
            label: "Keep both".to_string(),
        }];
        let ask = |state_db: &mut DurableStateDb| {
            state_db
                .create_decision(
                    constants::decision::KIND_TYPE_MISMATCH,
                    DecisionScope::Path,
                    Some(&path),
                    "?",
                    &options,
                    &serde_json::json!({}),
                    at,
                )
                .expect("ask")
        };
        let answered = ask(&mut state_db);
        state_db
            .resolve_decision(answered, "keep-both", at)
            .expect("answer");
        let open = ask(&mut state_db);
        state_db.forget_the_local_folder(at).expect("forget");
        // Neither was applied: the history says so, and the walk may ask
        // about the path again at once.
        for id in [answered, open] {
            let decision = state_db.decision(id).expect("read").expect("kept");
            assert_eq!(decision.choice.as_deref(), Some("withdrawn"), "{id}");
            assert!(decision.applied_at.is_some());
        }
        assert!(
            !state_db
                .decision_applied_since(constants::decision::KIND_TYPE_MISMATCH, &path, UNIX_EPOCH)
                .expect("read")
        );
    }

    #[test]
    fn a_full_database_inside_a_part_of_the_batch_lets_nothing_of_the_tick_land() {
        // A full drive in earnest, on a file database in WAL: SQLite ends
        // the transaction of the batch, and not the part alone.
        let temp = TempDir::new().expect("temp");
        let mut state_db = DurableStateDb::open(temp.path().join("vapor.sqlite")).expect("open");
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        state_db.begin_batch().expect("begin");
        state_db.set_state("before", "1", at).expect("write");
        let pages: i64 = state_db
            .connection
            .query_row("PRAGMA page_count", [], |row| row.get(0))
            .expect("pages");
        state_db
            .connection
            .execute_batch(&format!("PRAGMA max_page_count = {}", pages + 2))
            .expect("limit");
        let big = "x".repeat(4000);
        let failed: Result<(), _> = state_db.in_one_write(|state_db| {
            for n in 0..400 {
                state_db.set_state(&format!("big-{n}"), &big, at)?;
            }
            Ok(())
        });
        assert!(failed.is_err(), "the database is full");
        state_db
            .connection
            .execute_batch("PRAGMA max_page_count = 1073741823")
            .expect("room again");
        // A later write of the same tick, as the tick goes on after an
        // answer that it could not apply.
        let _ignored = state_db.set_state("after", "1", at);
        assert!(state_db.commit_batch().is_err());
        assert!(state_db.state("before").expect("read").is_none());
        assert!(
            state_db.state("after").expect("read").is_none(),
            "a write after the failure landed on its own"
        );
    }

    #[test]
    fn a_nested_part_that_cannot_be_taken_back_alone_fails_its_own_transaction() {
        // The transaction outlives the part here, unlike a full drive:
        // the part ends its own savepoint and then fails.
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        let half_a_part = |state_db: &mut DurableStateDb| -> Result<(), StateDbError> {
            state_db.in_one_write(|state_db| {
                state_db.set_state("half", "1", at)?;
                state_db.connection.execute_batch("RELEASE one_write")?;
                Err(StateDbError::InvalidStateValue("refused".to_string()))
            })
        };
        // The outer write has no batch around it, and goes on after the
        // error of the inner one.
        let outer: Result<(), _> = state_db.in_one_write(|state_db| {
            assert!(half_a_part(state_db).is_err());
            state_db.set_state("outer", "1", at).map(|_| ())
        });
        assert!(
            outer.is_err(),
            "the outer write would land half of the part"
        );
        assert!(state_db.state("half").expect("read").is_none());
        assert!(state_db.state("outer").expect("read").is_none());
        // An outer write that passes the error up takes the mark with
        // it, and the next batch lands.
        let outer: Result<(), _> = state_db.in_one_write(half_a_part);
        assert!(outer.is_err());
        state_db.begin_batch().expect("begin");
        state_db.set_state("next", "1", at).expect("write");
        state_db.commit_batch().expect("the next batch lands");
        assert!(state_db.state("next").expect("read").is_some());
    }

    #[test]
    fn the_intents_outside_a_local_root_go_and_the_ones_inside_stay() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        let separator = std::path::MAIN_SEPARATOR_STR;
        let queue = |state_db: &mut DurableStateDb, path: &Path| {
            state_db
                .enqueue_intent(path, PendingIntentKind::Upload, at)
                .expect("intent");
        };
        let queued = |state_db: &DurableStateDb, path: &Path| {
            !state_db.queued_kinds_at(path).expect("queue").is_empty()
        };

        // A folder: itself and what is under it stay. A folder next to
        // it whose name starts the same way is another folder.
        let root = PathBuf::from(format!("{separator}home{separator}Docs"));
        let inside = [
            root.clone(),
            root.join("a.txt"),
            root.join("sub").join("b.txt"),
            root.join("año").join("ß.txt"),
        ];
        let outside = [
            PathBuf::from(format!("{separator}home{separator}Docs2{separator}c.txt")),
            PathBuf::from(format!("{separator}home{separator}Docs-old")),
            PathBuf::from(format!("{separator}home{separator}Other{separator}d.txt")),
        ];
        for path in inside.iter().chain(&outside) {
            queue(&mut state_db, path);
        }
        assert_eq!(state_db.discard_queued_outside(&root).expect("discard"), 3);
        for path in &inside {
            assert!(queued(&state_db, path), "{} went", path.display());
        }
        for path in &outside {
            assert!(!queued(&state_db, path), "{} stayed", path.display());
        }

        // A root that is a whole volume ends in a separator: every path
        // of the volume is under it, and nothing goes.
        let volume = PathBuf::from(separator);
        assert_eq!(
            state_db.discard_queued_outside(&volume).expect("discard"),
            0
        );
        for path in &inside {
            assert!(queued(&state_db, path), "{} went", path.display());
        }
    }

    #[test]
    fn startup_reconcile_reprioritizes_existing_delayed_root_reconcile() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let watch_root = PathBuf::from("/tmp/vapor-root");

        let first = database
            .enqueue_startup_reconcile_intent(&watch_root, timestamp_ms(100))
            .expect("enqueue startup reconcile intent");
        assert!(
            database
                .lease_next_ready(timestamp_ms(100))
                .expect("lease next ready")
                .is_some()
        );
        assert!(
            database
                .requeue_leased(first.id, timestamp_ms(500), Some("yielded"))
                .expect("requeue yielded reconcile")
        );

        let reprioritized = database
            .enqueue_startup_reconcile_intent(&watch_root, timestamp_ms(600))
            .expect("reprioritize startup reconcile intent");

        assert_eq!(reprioritized.id, first.id);
        assert_eq!(reprioritized.available_at, UNIX_EPOCH);
        assert!(reprioritized.last_error.is_none());
    }

    #[test]
    fn leased_intent_is_recovered_after_reopen_for_at_least_once_replay() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");

        {
            let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
            database
                .enqueue_intent(&path, PendingIntentKind::Delete, timestamp_ms(100))
                .expect("enqueue delete intent");
            let leased = database
                .lease_next_ready(timestamp_ms(100))
                .expect("lease next ready")
                .expect("leased record");
            assert_eq!(leased.attempt_count, 0);
        }

        let mut reopened = DurableStateDb::open(&database_path).expect("reopen durable state db");
        assert_eq!(reopened.leased_depth().expect("leased depth"), 1);
        assert_eq!(
            reopened
                .recover_leased(timestamp_ms(300))
                .expect("recover leased"),
            1
        );
        assert_eq!(reopened.pending_depth().expect("pending depth"), 1);

        let replayed = reopened
            .lease_next_ready(timestamp_ms(300))
            .expect("lease recovered record")
            .expect("replayed intent");
        assert_eq!(replayed.path, path);
        assert_eq!(replayed.kind, PendingIntentKind::Delete);
        assert_eq!(replayed.attempt_count, 0);
    }

    /// The status names a download that needs the user, also when one
    /// that the trash helps later came first. A restart reads it so too.
    #[test]
    fn a_wait_for_room_that_needs_the_user_comes_before_one_that_does_not() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let later = format!(
            "{}; a.bin needs 1.0 MiB on this device",
            constants::engine::DEVICE_ROOM_FROM_THE_TRASH_LATER
        );
        let missing = "b.bin needs 9.0 GiB on this device; 1.0 GiB is free".to_string();
        for (name, reason) in [("a.bin", &later), ("b.bin", &missing)] {
            let path = PathBuf::from("/tmp/vapor-root").join(name);
            database
                .enqueue_intent(&path, PendingIntentKind::Download, timestamp_ms(0))
                .expect("enqueue");
            let leased = database
                .lease_next_ready(timestamp_ms(1))
                .expect("lease")
                .expect("due");
            database
                .requeue_leased(
                    leased.id,
                    timestamp_ms(900_000),
                    Some(&format!(
                        "{}{reason}",
                        constants::engine::DEVICE_FULL_WAIT_PREFIX
                    )),
                )
                .expect("requeue");
            let expected = DeviceRoomWait {
                message: reason.clone(),
                trash_gives_later: name == "a.bin",
            };
            assert_eq!(
                database.wait_for_device_room().expect("wait"),
                Some(expected)
            );
        }
        assert!(database.downloads_wait_for_device_room().expect("wait"));
    }

    #[test]
    fn a_download_that_waits_for_room_on_this_device_is_neither_blocked_nor_a_retry() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let path = PathBuf::from("/tmp/vapor-root/docs/big.bin");
        database
            .enqueue_intent(&path, PendingIntentKind::Download, timestamp_ms(0))
            .expect("enqueue");
        // The download failed often before, so it counts as blocked.
        let failed_ms = fail_repeatedly(
            &mut database,
            u64::from(constants::state::BLOCKED_AFTER_ATTEMPTS),
        );
        assert_eq!(database.blocked_depth().expect("blocked"), 1);

        // Then it found no room before it wrote: a read of the room ends
        // that wait, and nothing else of the queue does.
        let now_ms = failed_ms + 3_600_000;
        let leased = database
            .lease_next_ready(timestamp_ms(now_ms))
            .expect("lease")
            .expect("the retry is due");
        database
            .requeue_leased(
                leased.id,
                timestamp_ms(now_ms + 900_000),
                Some(&format!(
                    "{}docs/big.bin needs 16.0 MiB on this device",
                    constants::engine::DEVICE_FULL_WAIT_PREFIX
                )),
            )
            .expect("requeue");
        assert_eq!(database.blocked_depth().expect("blocked"), 0);
        assert_eq!(
            database.room_wait_message(true).expect("message"),
            Some("docs/big.bin needs 16.0 MiB on this device".to_string())
        );
        assert_eq!(
            database
                .wake_all_retries(timestamp_ms(now_ms))
                .expect("not a retry"),
            0
        );
        assert_eq!(
            database
                .end_wait_for_cloud_room(timestamp_ms(now_ms))
                .expect("another wait"),
            0
        );
        assert_eq!(
            database
                .end_wait_for_device_room(timestamp_ms(now_ms))
                .expect("end the wait"),
            1
        );

        // A download that is leased waits no more.
        let due = database
            .lease_next_ready(timestamp_ms(now_ms))
            .expect("lease")
            .expect("the download is due");
        assert_eq!(database.room_wait_message(true).expect("message"), None);

        // Its write found no room. A read of the room does not end that
        // wait; a scan that asks for the path does, and so does a
        // request for sync.
        database
            .requeue_leased(
                due.id,
                timestamp_ms(now_ms + 15_000),
                Some(&format!(
                    "{}(1) docs/big.bin: no room",
                    constants::engine::DEVICE_FULL_WRITE_WAIT_PREFIX
                )),
            )
            .expect("requeue");
        assert_eq!(database.blocked_depth().expect("blocked"), 0);
        assert_eq!(
            database.room_wait_message(true).expect("message"),
            Some("docs/big.bin: no room".to_string()),
            "the state names the reason, not the count of the waits"
        );
        assert_eq!(
            database
                .wake_all_retries(timestamp_ms(now_ms))
                .expect("not a retry"),
            0
        );
        assert_eq!(
            database
                .end_wait_for_device_room(timestamp_ms(now_ms))
                .expect("a read of the room"),
            0
        );
        database
            .enqueue_intents_coalesced(
                &[(
                    path.clone(),
                    PendingIntentKind::Download,
                    timestamp_ms(now_ms + 1),
                )],
                crate::safeguards::IntentSource::ReconcileBacklog,
            )
            .expect("a scan");
        let due = database
            .lease_next_ready(timestamp_ms(now_ms + 1))
            .expect("lease")
            .expect("the scan made the download due");
        database
            .requeue_leased(
                due.id,
                timestamp_ms(now_ms + 30_000),
                Some(&format!(
                    "{}(2) docs/big.bin: no room",
                    constants::engine::DEVICE_FULL_WRITE_WAIT_PREFIX
                )),
            )
            .expect("requeue");
        assert_eq!(
            database
                .end_every_wait_for_device_room(timestamp_ms(now_ms + 2))
                .expect("a request for sync"),
            1
        );
        let due = database
            .lease_next_ready(timestamp_ms(now_ms + 2))
            .expect("lease")
            .expect("the download is due");
        database.complete_leased(due.id).expect("lands");
        assert_eq!(database.room_wait_message(true).expect("message"), None);
    }

    #[test]
    fn only_the_uploads_that_wait_for_room_in_the_cloud_end_their_wait() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let waits_for_room = PathBuf::from("/tmp/vapor-root/big.bin");
        let rate_limited = PathBuf::from("/tmp/vapor-root/other.bin");
        let room_message = format!(
            "{}the volume is full (big.bin)",
            constants::engine::CLOUD_FULL_WAIT_PREFIX
        );
        for (path, message) in [
            (&waits_for_room, room_message.as_str()),
            (&rate_limited, "rate limited"),
        ] {
            database
                .enqueue_intent(path, PendingIntentKind::Upload, timestamp_ms(100))
                .expect("enqueue");
            let leased = database
                .lease_next_ready(timestamp_ms(100))
                .expect("lease")
                .expect("leased");
            database
                .requeue_leased(leased.id, timestamp_ms(900_000), Some(message))
                .expect("requeue");
        }
        assert_eq!(
            database.wait_for_cloud_room_message().expect("message"),
            Some("the volume is full (big.bin)".to_string())
        );

        assert_eq!(
            database
                .end_wait_for_cloud_room(timestamp_ms(200))
                .expect("end the wait"),
            1
        );

        let due = database
            .lease_next_ready(timestamp_ms(200))
            .expect("lease")
            .expect("the upload that waited for room is due");
        assert_eq!(due.path, waits_for_room);
        assert!(
            database
                .lease_next_ready(timestamp_ms(200))
                .expect("lease")
                .is_none(),
            "a row that waits for another reason keeps its wait"
        );
    }

    #[test]
    fn a_commit_that_fails_loses_the_batch_and_leaves_the_database_usable() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let kept = PathBuf::from("/tmp/vapor-root/kept.txt");
        let lost = PathBuf::from("/tmp/vapor-root/lost.txt");
        database
            .enqueue_intent(&kept, PendingIntentKind::Upload, timestamp_ms(100))
            .expect("enqueue before the batch");

        database.begin_batch().expect("begin");
        database
            .enqueue_intent(&lost, PendingIntentKind::Upload, timestamp_ms(100))
            .expect("enqueue in the batch");
        database.fail_the_commit_of_the_open_batch();
        database
            .commit_batch()
            .expect_err("the commit of the batch fails");
        assert_eq!(
            database.queue_depth().expect("depth"),
            1,
            "the write of the batch is gone, and what came before it stays"
        );

        // No transaction is left open: the next batch begins and ends.
        database.begin_batch().expect("begin again");
        database
            .enqueue_intent(&lost, PendingIntentKind::Upload, timestamp_ms(200))
            .expect("enqueue again");
        database.commit_batch().expect("commit");
        assert_eq!(database.queue_depth().expect("depth"), 2);
    }

    #[test]
    fn requeue_leased_intent_preserves_retry_metadata() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");

        database
            .enqueue_intent(&path, PendingIntentKind::Rename, timestamp_ms(100))
            .expect("enqueue rename intent");
        let leased = database
            .lease_next_ready(timestamp_ms(100))
            .expect("lease next ready")
            .expect("leased record");

        assert!(
            database
                .requeue_leased(leased.id, timestamp_ms(500), Some("rate limited"))
                .expect("requeue leased")
        );
        assert!(
            database
                .lease_next_ready(timestamp_ms(300))
                .expect("lease before delay")
                .is_none()
        );

        let retried = database
            .lease_next_ready(timestamp_ms(500))
            .expect("lease retried intent")
            .expect("retried record");
        assert_eq!(retried.last_error.as_deref(), Some("rate limited"));
        assert_eq!(retried.attempt_count, 0);
    }

    #[test]
    fn schedule_retry_applies_transient_backoff_and_persists_error_text() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");

        let queued = database
            .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(100))
            .expect("enqueue upload intent");
        let leased = database
            .lease_next_ready(timestamp_ms(100))
            .expect("lease next ready")
            .expect("leased record");
        assert_eq!(leased.id, queued.id);

        let scheduled = database
            .schedule_retry(
                leased.id,
                RetryFailureKind::Transient,
                "temporary network failure",
                timestamp_ms(100),
            )
            .expect("schedule transient retry")
            .expect("retry should be scheduled");

        assert_eq!(database.pending_depth().expect("pending depth"), 1);
        assert_eq!(database.leased_depth().expect("leased depth"), 0);
        assert_eq!(
            scheduled.intent.last_error.as_deref(),
            Some("temporary network failure")
        );
        assert!(scheduled.decision.delay.unwrap() >= Duration::from_millis(1_600));
        assert!(
            database
                .lease_next_ready(timestamp_ms(1_000))
                .expect("lease too early")
                .is_none()
        );

        let retried = database
            .lease_next_ready(scheduled.decision.available_at.unwrap())
            .expect("lease retried intent")
            .expect("retried record");
        assert_eq!(retried.attempt_count, 1);
    }

    /// Fails the one queued intent `attempts` times in a row, each try
    /// a minute after the one before. Returns the time of the last try.
    fn fail_repeatedly(database: &mut DurableStateDb, attempts: u64) -> u64 {
        let mut now_ms = 0;
        for attempt in 0..attempts {
            now_ms = (attempt + 1) * 3_600_000;
            let leased = database
                .lease_next_ready(timestamp_ms(now_ms))
                .expect("lease")
                .expect("the retry is due an hour later");
            database
                .schedule_retry(
                    leased.id,
                    RetryFailureKind::Transient,
                    "cannot stat local file: Permission denied",
                    timestamp_ms(now_ms),
                )
                .expect("schedule retry");
        }
        now_ms
    }

    #[test]
    fn an_intent_that_keeps_failing_is_blocked_and_not_queued_work() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let path = PathBuf::from("/tmp/vapor-root/locked.txt");
        database
            .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(0))
            .expect("enqueue");

        fail_repeatedly(
            &mut database,
            u64::from(constants::state::BLOCKED_AFTER_ATTEMPTS) - 1,
        );
        assert_eq!(database.blocked_depth().expect("blocked"), 0);

        // One more failed try: the file is blocked, and named.
        let leased = database
            .lease_next_ready(timestamp_ms(100 * 3_600_000))
            .expect("lease")
            .expect("due");
        database
            .schedule_retry(
                leased.id,
                RetryFailureKind::Transient,
                "cannot stat local file: Permission denied",
                timestamp_ms(100 * 3_600_000),
            )
            .expect("schedule retry");
        assert_eq!(database.blocked_depth().expect("blocked"), 1);
        let blocked = database.blocked_intents(10).expect("list");
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].path, path);
        assert_eq!(
            blocked[0].last_error.as_deref(),
            Some("cannot stat local file: Permission denied")
        );
    }

    /// Work in a folder whose ignore rules are not known is blocked from
    /// the start, with no try. It is due again when its folder has known
    /// rules, and at once when the user asks for a sync.
    #[test]
    fn work_that_waits_for_unknown_rules_is_blocked_with_no_try() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let (project, other) = (PathBuf::from("/sync/project"), PathBuf::from("/sync/other"));
        let file = project.join("it's.txt");
        let walk = PendingIntentKind::ReconcileSubtree;
        database
            .enqueue_intent(&file, PendingIntentKind::Upload, timestamp_ms(0))
            .expect("enqueue");
        // A walk of the folder is due already: it takes the wait.
        database
            .enqueue_intent(&project, walk, timestamp_ms(0))
            .expect("enqueue");
        let unread = format!(
            "{}/sync/project/.gitignore: permission denied",
            constants::engine::UNREAD_IGNORE_FILE_PREFIX
        );
        let unlisted = format!(
            "{}/sync/other: permission denied",
            constants::engine::UNLISTED_FOLDER_PREFIX
        );
        let later = timestamp_ms(900_000);
        database
            .queue_walk_that_waits(&project, &unread, later)
            .expect("the walk waits");
        database
            .queue_walk_that_waits(&other, &unlisted, later)
            .expect("a walk that waits");
        let leased = database
            .lease_next_ready(timestamp_ms(1_000))
            .expect("lease")
            .expect("the upload is due");
        assert_eq!(leased.path, file);
        database
            .requeue_leased(leased.id, later, Some(&unread))
            .expect("the upload waits");

        let list = database.files_that_cannot_sync(10).expect("list");
        assert_eq!((list.blocked, list.failed), (3, 0));
        let mut shown: Vec<_> = list
            .files
            .iter()
            .map(|row| (row.path.clone(), row.tries, row.reason.clone(), row.at))
            .collect();
        shown.sort();
        assert_eq!(
            shown,
            vec![
                (other.clone(), 0, unlisted, later),
                (project.clone(), 0, unread.clone(), later),
                (file.clone(), 0, unread, later),
            ]
        );
        assert!(
            database
                .lease_next_ready(timestamp_ms(2_000))
                .expect("lease")
                .is_none()
        );
        assert_eq!(
            database
                .wake_all_retries(timestamp_ms(3_000))
                .expect("wake"),
            3
        );

        // What stops the other folder is another thing by now.
        let still_unlisted = format!(
            "{}/sync/other: Input/output error",
            constants::engine::UNLISTED_FOLDER_PREFIX
        );
        let mut over = database
            .end_waits_for_unknown_rules(timestamp_ms(4_000), |path, _| {
                path.starts_with(&other).then(|| still_unlisted.clone())
            })
            .expect("end");
        over.sort_by(|left, right| left.0.cmp(&right.0));
        assert_eq!(
            over,
            vec![
                (project, PendingIntentKind::ReconcileSubtree),
                (file, PendingIntentKind::Upload),
            ]
        );
        let waiting: Vec<_> = database
            .blocked_intents(10)
            .expect("list")
            .into_iter()
            .map(|row| (row.path, row.last_error))
            .collect();
        assert_eq!(waiting, vec![(other, Some(still_unlisted))]);
    }

    #[test]
    fn the_files_that_cannot_sync_are_the_blocked_rows_then_the_failed_ones() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let locked = PathBuf::from("/tmp/vapor-root/locked.txt");
        database
            .enqueue_intent(&locked, PendingIntentKind::Upload, timestamp_ms(0))
            .expect("enqueue");
        let last_try_ms = fail_repeatedly(
            &mut database,
            u64::from(constants::state::BLOCKED_AFTER_ATTEMPTS),
        );
        // Two rows that failed for good, one after the other.
        for (name, at_ms) in [("old.txt", 1_000), ("new.txt", 2_000)] {
            database
                .enqueue_intent(
                    &PathBuf::from("/tmp/vapor-root").join(name),
                    PendingIntentKind::Download,
                    timestamp_ms(0),
                )
                .expect("enqueue");
            let leased = database
                .lease_next_ready(timestamp_ms(at_ms))
                .expect("lease")
                .expect("due");
            database
                .finalize_leased_failure(
                    leased.id,
                    RetryFailureKind::Permanent,
                    "the cloud refused the name",
                    timestamp_ms(at_ms),
                )
                .expect("finalize");
        }
        // Work that only waits is not in the list.
        database
            .enqueue_intent(
                &PathBuf::from("/tmp/vapor-root/fine.txt"),
                PendingIntentKind::Upload,
                timestamp_ms(0),
            )
            .expect("enqueue");

        let list = database.files_that_cannot_sync(10).expect("list");
        assert_eq!((list.blocked, list.failed), (1, 2));
        let names: Vec<(bool, &Path)> = list
            .files
            .iter()
            .map(|file| (file.failed, file.path.as_path()))
            .collect();
        let root = Path::new("/tmp/vapor-root");
        assert_eq!(
            names,
            [
                (false, locked.as_path()),
                (true, root.join("new.txt").as_path()),
                (true, root.join("old.txt").as_path()),
            ]
        );
        let blocked = &list.files[0];
        assert_eq!(blocked.kind, PendingIntentKind::Upload);
        assert_eq!(blocked.tries, constants::state::BLOCKED_AFTER_ATTEMPTS);
        assert!(blocked.at > timestamp_ms(last_try_ms), "the next try");
        let failed = &list.files[1];
        assert_eq!(failed.reason, "the cloud refused the name");
        assert_eq!(failed.at, timestamp_ms(2_000));

        // A cut list keeps both counts, also with no room for a row.
        let cut = database.files_that_cannot_sync(1).expect("list");
        assert_eq!((cut.files.len(), cut.blocked, cut.failed), (1, 1, 2));
        let none = database.files_that_cannot_sync(0).expect("list");
        assert_eq!((none.files.len(), none.blocked, none.failed), (0, 1, 2));
    }

    /// Five tries in a folder with a fault, then a full cloud, and then another
    /// cloud folder: nothing says that the file cannot sync there.
    #[test]
    fn a_file_that_waits_for_its_turn_in_another_cloud_folder_is_not_blocked() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let file = PathBuf::from("/tmp/vapor-root/film.bin");
        database
            .enqueue_intent(&file, PendingIntentKind::Upload, timestamp_ms(0))
            .expect("enqueue");
        let tries = u64::from(constants::state::BLOCKED_AFTER_ATTEMPTS);
        let last_try_ms = fail_repeatedly(&mut database, tries);
        assert_eq!(database.blocked_depth().expect("depth"), 1);

        let hour = 3_600_000;
        let full = format!("{}no room", constants::engine::CLOUD_FULL_WAIT_PREFIX);
        let requeue = |database: &mut DurableStateDb, at_ms: u64, reason: &str| {
            let leased = database
                .lease_next_ready(timestamp_ms(at_ms))
                .expect("lease")
                .expect("due");
            database
                .requeue_leased(leased.id, timestamp_ms(at_ms + 1), Some(reason))
                .expect("requeue");
        };
        requeue(&mut database, last_try_ms + hour, &full);
        assert_eq!(database.blocked_depth().expect("depth"), 0);

        let changed = last_try_ms + 2 * hour;
        database
            .end_the_waits_for_the_cloud_before(timestamp_ms(changed))
            .expect("another folder");
        // As they are on the rows of each version since 1.0.0-alpha.2.
        let turns = [
            "waiting for startup reconstruction reconcile",
            "waiting for in-flight work on the same path",
            "waiting for planner permit",
            "requeued unprocessed remainder of an interrupted lease batch",
        ];
        for (turn, reason) in (1..).zip(turns) {
            requeue(&mut database, changed + turn * hour, reason);
            let list = database.files_that_cannot_sync(10).expect("list");
            assert_eq!((list.blocked, list.files.len()), (0, 0), "{reason}");
        }

        // A failure in the new folder counts again, with the tries of before.
        let at = timestamp_ms(changed + 10 * hour);
        let leased = database.lease_next_ready(at).expect("lease").expect("due");
        database
            .schedule_retry(leased.id, RetryFailureKind::Transient, "no answer", at)
            .expect("a failed try");
        assert_eq!(database.blocked_depth().expect("depth"), 1);
    }

    /// No try and no time ends such a wait. The reason says what stands in the way.
    #[test]
    fn a_row_that_waits_for_what_the_user_has_to_repair_is_blocked_at_once() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let path = PathBuf::from("/tmp/vapor-root/app/.git/index");
        let upload = PendingIntentKind::Upload;
        let queued = database.enqueue_intent(&path, upload, timestamp_ms(0));
        let id = queued.expect("enqueue").id;
        let waits = constants::engine::GIT_WAIT_REASON.to_string();
        let blocked = BLOCKED_BY_THEIR_REASON.map(|prefix| format!("{prefix}app/.git/x"));
        for (reason, depth) in std::iter::once((waits, 0)).chain(blocked.map(|text| (text, 1))) {
            let leased = (database.lease_next_ready(timestamp_ms(0))).expect("lease");
            assert_eq!(leased.expect("due").id, id);
            (database.requeue_leased(id, timestamp_ms(0), Some(&reason))).expect("requeue");
            assert_eq!(
                database.blocked_depth().expect("blocked"),
                depth,
                "{reason}"
            );
            let list = database.files_that_cannot_sync(5).expect("list");
            assert!(list.files.iter().all(|file| file.reason == reason));
        }
    }

    #[test]
    fn a_row_whose_wait_ends_by_itself_is_not_blocked() {
        for reason in [
            constants::engine::CLOUD_ROOT_WAIT_REASON,
            constants::engine::CLOUD_REMOVAL_WAIT_REASON,
            constants::engine::RENAME_HALF_WAIT_REASON,
            constants::engine::RENAME_HALF_SCAN_WAIT_REASON,
            constants::engine::SPELLING_WAIT_REASON,
            constants::engine::DOWNLOAD_FOLDER_WAIT_REASON,
            constants::engine::REPOSITORY_ORDER_WAIT_REASON,
            constants::engine::GIT_WAIT_REASON,
        ] {
            let temp_dir = TempDir::new().expect("temp dir");
            let mut database =
                DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
            let path = PathBuf::from("/tmp/vapor-root/gone.txt");
            database
                .enqueue_intent(&path, PendingIntentKind::ApplyRemoteDelete, timestamp_ms(0))
                .expect("enqueue");
            let failed_at = fail_repeatedly(
                &mut database,
                u64::from(constants::state::BLOCKED_AFTER_ATTEMPTS),
            );
            assert_eq!(database.blocked_depth().expect("blocked"), 1);

            // The next look finds a wait that has its own end: the cloud
            // still removes, a transfer of the same size or a walk runs,
            // or the folder waits for the capitals of the cloud. It is no
            // further try.
            let due = failed_at + 100 * 3_600_000;
            let leased = database
                .lease_next_ready(timestamp_ms(due))
                .expect("lease")
                .expect("due");
            database
                .requeue_leased(leased.id, timestamp_ms(due + 3_000), Some(reason))
                .expect("hold");
            assert_eq!(database.blocked_depth().expect("blocked"), 0, "{reason}");
            let waiting = database
                .intent_record(leased.id)
                .expect("read")
                .expect("row");
            assert_eq!(waiting.tries(), leased.tries());
            assert_eq!(waiting.last_error.as_deref(), Some(reason));
        }
    }

    #[test]
    fn a_new_event_for_a_path_makes_its_retry_due_unless_the_try_just_failed() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let path = PathBuf::from("/tmp/vapor-root/locked.txt");
        database
            .enqueue_intent(&path, PendingIntentKind::Download, timestamp_ms(0))
            .expect("enqueue");
        let failed_at = fail_repeatedly(&mut database, 8);
        let event = |database: &mut DurableStateDb, at_ms: u64| {
            database
                .enqueue_intents_coalesced(
                    &[(path.clone(), PendingIntentKind::Upload, timestamp_ms(at_ms))],
                    crate::safeguards::IntentSource::Fresh,
                )
                .expect("event")
        };
        let download_is_due = |database: &DurableStateDb, at_ms: u64| {
            database
                .list_queue_intents(10)
                .expect("list")
                .into_iter()
                .any(|intent| {
                    intent.kind == PendingIntentKind::Download
                        && intent.available_at <= timestamp_ms(at_ms)
                })
        };

        // An event two seconds after the try is most likely its own
        // trace: the backoff stands.
        event(&mut database, failed_at + 2_000);
        assert!(!download_is_due(&database, failed_at + 2_000));

        // An event a minute later is the user: the lock is gone, maybe.
        event(&mut database, failed_at + 60_000);
        assert!(download_is_due(&database, failed_at + 60_000));
    }

    #[test]
    fn a_sync_on_request_makes_every_retry_due_but_not_an_upload_that_waits_for_room() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let retried = PathBuf::from("/tmp/vapor-root/retried.txt");
        let waiting = PathBuf::from("/tmp/vapor-root/waits-for-room.txt");
        database
            .enqueue_intent(&retried, PendingIntentKind::Upload, timestamp_ms(0))
            .expect("enqueue");
        let failed_at = fail_repeatedly(&mut database, 3);
        database
            .enqueue_intent(&waiting, PendingIntentKind::Upload, timestamp_ms(failed_at))
            .expect("enqueue");
        let leased = database
            .lease_next_ready(timestamp_ms(failed_at))
            .expect("lease")
            .expect("the new upload is due");
        assert_eq!(leased.path, waiting);
        database
            .requeue_leased(
                leased.id,
                timestamp_ms(failed_at + 900_000),
                Some(&format!(
                    "{}the cloud is full",
                    constants::engine::CLOUD_FULL_WAIT_PREFIX
                )),
            )
            .expect("wait for room");

        assert_eq!(
            database
                .wake_all_retries(timestamp_ms(failed_at + 1_000))
                .expect("wake"),
            1
        );
        let due = database
            .lease_next_ready(timestamp_ms(failed_at + 1_000))
            .expect("lease")
            .expect("the retry is due");
        assert_eq!(due.path, retried);
    }

    #[test]
    fn a_refusal_for_a_rate_limit_costs_no_try_and_blocks_nothing_however_often_it_comes() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let path = PathBuf::from("/tmp/vapor-root/photo.jpg");
        let upload = PendingIntentKind::Upload;
        (database.enqueue_intent(&path, upload, timestamp_ms(0))).expect("enqueue");
        let hour = std::cell::Cell::new(0);
        let fails = |database: &mut DurableStateDb, failure| {
            hour.set(hour.get() + 1);
            let at = timestamp_ms(hour.get() * 3_600_000);
            let leased = database.lease_next_ready(at).expect("lease").expect("due");
            let retry = database.schedule_retry(leased.id, failure, "Drive said no", at);
            retry.expect("schedule").expect("a retry")
        };
        let refused = RetryFailureKind::RateLimited { retry_after: None };
        let more_than_blocks = constants::state::BLOCKED_AFTER_ATTEMPTS + 2;
        let mut delays = Vec::new();
        for refusal in 1..=more_than_blocks {
            let retry = fails(&mut database, refused);
            let row = retry.intent;
            assert_eq!((row.attempt_count, row.tries()), (0, refusal));
            assert_eq!(database.blocked_depth().expect("blocked"), 0, "{refusal}");
            delays.extend(retry.decision.delay);
        }
        assert!(
            delays.is_sorted() && delays[2] >= 4 * Duration::from_secs(15),
            "each refusal in a row waits longer: {delays:?}"
        );
        assert_eq!(
            database.most_common_error().expect("an error").as_deref(),
            Some("the cloud asked for fewer requests: Drive said no"),
            "the status can say why nothing moves"
        );

        // Another failure is one of the file, and counts from the first. So does
        // each way that puts the row back for another reason.
        let failed = fails(&mut database, RetryFailureKind::Transient).intent;
        assert_eq!((failed.attempt_count, failed.tries()), (1, 1));
        assert_eq!(database.blocked_depth().expect("blocked"), 0);
        let reason = "the sign-in ended";
        for is_a_wait in [true, false] {
            for _ in 0..more_than_blocks {
                fails(&mut database, refused);
            }
            hour.set(hour.get() + 1);
            let at = timestamp_ms(hour.get() * 3_600_000);
            let leased = database.lease_next_ready(at).expect("lease").expect("due");
            let waits = u32::from(!is_a_wait);
            assert_eq!(leased.wait_count, waits, "no refusal is a wait");
            let is_back = match is_a_wait {
                true => database.defer_leased(leased.id, at, reason),
                false => database.requeue_leased(leased.id, at, Some(reason)),
            };
            assert!(is_back.expect("back"));
            let row = database.list_queue_intents(1).expect("rows").remove(0);
            assert_eq!(row.tries() - row.wait_count, 1, "{row:?}");
            assert_eq!(database.blocked_depth().expect("blocked"), 0);
        }
        let again = fails(&mut database, refused);
        assert_eq!(again.intent.attempt_count, 1);
        assert!(
            again.decision.delay < Some(Duration::from_secs(20)),
            "the refusals in a row begin again: {again:?}"
        );
        for _ in 1..constants::state::BLOCKED_AFTER_ATTEMPTS {
            fails(&mut database, RetryFailureKind::Transient);
        }
        assert_eq!(database.blocked_depth().expect("blocked"), 1);
    }

    /// Three files, refused one, two, and three times, and two that fail
    /// otherwise.
    #[test]
    fn refused_files_are_one_reason_wait_for_a_request_and_start_anew_in_another_cloud() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let refused = RetryFailureKind::RateLimited { retry_after: None };
        let mut at = 0;
        for (file, times, failure, error) in [
            ("a", 1, refused, "too many"),
            ("b", 2, refused, "too many"),
            ("c", 3, refused, "too many"),
            ("d", 1, RetryFailureKind::Transient, "locked"),
            ("e", 1, RetryFailureKind::Transient, "locked"),
        ] {
            let path = Path::new("/watch").join(file);
            let upload = PendingIntentKind::Upload;
            (database.enqueue_intent(&path, upload, timestamp_ms(at))).expect("queue");
            for _ in 0..times {
                at += 3_600_000;
                let now = timestamp_ms(at);
                let rows = database.lease_ready_batch(now, 10, now).expect("lease");
                for row in rows {
                    if row.path == path {
                        let retry = database.schedule_retry(row.id, failure, error, now);
                        retry.expect("retry");
                    } else {
                        let kept = row.last_error.as_deref();
                        let far = timestamp_ms(at * 2);
                        assert!(database.requeue_leased(row.id, far, kept).expect("back"));
                    }
                }
            }
        }
        let tries = |database: &DurableStateDb| {
            let mut rows = database.list_queue_intents(10).expect("rows");
            rows.sort_by(|a, b| a.path.cmp(&b.path));
            rows.iter().map(|row| row.tries()).collect::<Vec<_>>()
        };
        assert_eq!(tries(&database), [1, 2, 3, 1, 1]);
        assert_eq!(
            database.most_common_error().expect("an error").as_deref(),
            Some("the cloud asked for fewer requests: too many")
        );

        // A request for a sync makes each of them due.
        let now = timestamp_ms(at + 1);
        assert_eq!(database.wake_all_retries(now).expect("wake"), 5);

        (database.end_the_waits_for_the_cloud_before(now)).expect("another cloud folder");
        assert_eq!(tries(&database), [0, 0, 0, 1, 1]);
    }

    #[test]
    fn schedule_retry_uses_slower_rate_limit_backoff() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");

        database
            .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(100))
            .expect("enqueue upload intent");
        let leased = database
            .lease_next_ready(timestamp_ms(100))
            .expect("lease next ready")
            .expect("leased record");

        let scheduled = database
            .schedule_retry(
                leased.id,
                RetryFailureKind::RateLimited {
                    retry_after: Some(Duration::from_secs(30)),
                },
                "429 rate limited",
                timestamp_ms(100),
            )
            .expect("schedule rate-limited retry")
            .expect("retry should be scheduled");

        assert!(scheduled.decision.delay.unwrap() >= Duration::from_secs(30));
        assert_eq!(
            scheduled.decision.slowdown_until,
            scheduled.decision.available_at
        );
        assert!(
            database
                .lease_next_ready(timestamp_ms(10_000))
                .expect("lease before retry window")
                .is_none()
        );
    }

    #[test]
    fn persisted_retry_error_text_is_sanitized_and_bounded() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");
        let long_error = format!("Bearer {}", "x".repeat(5_000));

        database
            .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(100))
            .expect("enqueue upload intent");
        let leased = database
            .lease_next_ready(timestamp_ms(100))
            .expect("lease next ready")
            .expect("leased record");

        let scheduled = database
            .schedule_retry(
                leased.id,
                RetryFailureKind::Transient,
                &long_error,
                timestamp_ms(100),
            )
            .expect("schedule retry")
            .expect("scheduled retry");

        let last_error = scheduled.intent.last_error.expect("persisted last_error");
        assert_eq!(last_error, "[REDACTED]");
        assert!(last_error.len() <= constants::state::MAX_DIAGNOSTIC_TEXT_LENGTH);
    }

    #[test]
    fn rate_limit_slowdown_marker_survives_reopen_until_it_expires() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");

        {
            let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
            database
                .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(100))
                .expect("enqueue upload intent");
            let leased = database
                .lease_next_ready(timestamp_ms(100))
                .expect("lease next ready")
                .expect("leased record");
            database
                .schedule_retry(
                    leased.id,
                    RetryFailureKind::RateLimited {
                        retry_after: Some(Duration::from_secs(30)),
                    },
                    "429 rate limited",
                    timestamp_ms(100),
                )
                .expect("schedule rate-limited retry")
                .expect("retry should be scheduled");
        }

        let mut reopened = DurableStateDb::open(&database_path).expect("reopen durable state db");
        assert!(
            reopened
                .take_active_retry_slowdown_until(timestamp_ms(10_000))
                .expect("load active slowdown marker")
                .is_some()
        );
        assert!(
            reopened
                .take_active_retry_slowdown_until(timestamp_ms(40_000))
                .expect("load expired slowdown marker")
                .is_none()
        );
        assert!(
            reopened
                .retry_slowdown_until()
                .expect("reload slowdown marker")
                .is_none()
        );
    }

    #[test]
    fn durable_retry_slowdown_keeps_the_longest_rate_limit_window() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");

        for (index, retry_after_seconds) in [3_600u64, 30u64].into_iter().enumerate() {
            let path = PathBuf::from(format!("/tmp/vapor-root/project/file-{index}.txt"));
            let now = timestamp_ms((index as u64 + 1) * 100);
            database
                .enqueue_intent(&path, PendingIntentKind::Upload, now)
                .expect("enqueue upload intent");
            let leased = database
                .lease_next_ready(now)
                .expect("lease next ready")
                .expect("leased record");
            database
                .schedule_retry(
                    leased.id,
                    RetryFailureKind::RateLimited {
                        retry_after: Some(Duration::from_secs(retry_after_seconds)),
                    },
                    "429 rate limited",
                    now,
                )
                .expect("schedule rate-limited retry")
                .expect("retry should be scheduled");
        }

        let persisted = database
            .retry_slowdown_until()
            .expect("load retry slowdown marker")
            .expect("persisted slowdown marker");
        assert_eq!(persisted, timestamp_ms(100) + Duration::from_secs(3_600));
    }

    #[test]
    fn finalize_leased_failure_moves_terminal_errors_out_of_active_queue() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");

        database
            .enqueue_intent(&path, PendingIntentKind::Delete, timestamp_ms(100))
            .expect("enqueue delete intent");
        let leased = database
            .lease_next_ready(timestamp_ms(100))
            .expect("lease next ready")
            .expect("leased record");

        let failed = database
            .finalize_leased_failure(
                leased.id,
                RetryFailureKind::Permanent,
                "remote path missing permanently",
                timestamp_ms(200),
            )
            .expect("finalize terminal failure");

        assert_eq!(failed.path, path);
        assert_eq!(failed.failure_kind, RetryFailureKind::Permanent);
        assert_eq!(failed.last_error, "remote path missing permanently");
        assert_eq!(database.queue_depth().expect("queue depth"), 0);
        assert_eq!(database.failed_depth().expect("failed depth"), 1);
        assert!(
            database
                .intent_record(leased.id)
                .expect("queue record")
                .is_none()
        );
        assert!(
            database
                .failed_record(leased.id)
                .expect("failed record")
                .is_some()
        );
    }

    #[test]
    fn oversized_state_values_are_rejected() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let oversized = "x".repeat(constants::state::MAX_STATE_VALUE_LENGTH + 1);

        let error = database
            .set_state("queue.resume_marker", &oversized, timestamp_ms(100))
            .expect_err("oversized state value should fail");

        assert!(matches!(error, StateDbError::InvalidStateValue(_)));
    }

    #[test]
    fn scheduled_retry_survives_reopen_and_still_respects_available_at() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");

        let scheduled_available_at = {
            let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
            database
                .enqueue_intent(&path, PendingIntentKind::Delete, timestamp_ms(100))
                .expect("enqueue delete intent");
            let leased = database
                .lease_next_ready(timestamp_ms(100))
                .expect("lease next ready")
                .expect("leased record");

            database
                .schedule_retry(
                    leased.id,
                    RetryFailureKind::Transient,
                    "temporary backend failure",
                    timestamp_ms(100),
                )
                .expect("schedule transient retry")
                .expect("retry should be scheduled")
                .decision
                .available_at
                .expect("scheduled retry timestamp")
        };

        let mut reopened = DurableStateDb::open(&database_path).expect("reopen durable state db");
        assert!(
            reopened
                .lease_next_ready(timestamp_ms(1_000))
                .expect("lease too early after reopen")
                .is_none()
        );
        let retried = reopened
            .lease_next_ready(scheduled_available_at)
            .expect("lease scheduled retry after reopen")
            .expect("retried record");
        assert_eq!(retried.path, path);
        assert_eq!(
            retried.last_error.as_deref(),
            Some("temporary backend failure")
        );
        assert_eq!(retried.attempt_count, 1);
    }

    #[test]
    fn schedule_retry_rejects_non_retryable_failures() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");

        database
            .enqueue_intent(&path, PendingIntentKind::Delete, timestamp_ms(100))
            .expect("enqueue delete intent");
        let leased = database
            .lease_next_ready(timestamp_ms(100))
            .expect("lease next ready")
            .expect("leased record");

        let error = database
            .schedule_retry(
                leased.id,
                RetryFailureKind::Permanent,
                "permanent failure",
                timestamp_ms(100),
            )
            .expect_err("permanent failures should be finalized outside retry scheduling");

        assert!(matches!(error, StateDbError::InvalidIntentState(_)));
        assert_eq!(database.leased_depth().expect("leased depth"), 1);
        assert_eq!(database.pending_depth().expect("pending depth"), 0);
    }

    #[test]
    fn state_entries_survive_reopen() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");

        {
            let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
            let entry = database
                .set_state("queue.resume_marker", "cursor-123", timestamp_ms(100))
                .expect("set state");
            assert_eq!(entry.value, "cursor-123");
        }

        let mut reopened = DurableStateDb::open(&database_path).expect("reopen durable state db");
        let entry = reopened
            .state("queue.resume_marker")
            .expect("load state entry")
            .expect("existing state entry");
        assert_eq!(entry.value, "cursor-123");
        assert!(
            reopened
                .delete_state("queue.resume_marker")
                .expect("delete state entry")
        );
        assert!(
            reopened
                .state("queue.resume_marker")
                .expect("load state")
                .is_none()
        );
    }

    #[test]
    fn the_entries_of_a_prefix_are_listed_oldest_first_and_no_other_key_is() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        for (key, value, at) in [
            ("provider.follow_up.b", "second", 20),
            ("provider.follow_up.a", "third", 30),
            ("provider.follow_up.c", "first", 10),
            ("provider.follow_up", "the prefix with no dot", 5),
            ("provider.follow_up/", "the key after the range", 5),
            ("provider.changes_cursor.default", "a cursor", 5),
        ] {
            database
                .set_state(key, value, timestamp_ms(at))
                .expect("set state");
        }

        let listed: Vec<String> = database
            .states_with_prefix("provider.follow_up.")
            .expect("list")
            .into_iter()
            .map(|entry| entry.value)
            .collect();
        assert_eq!(listed, ["first", "second", "third"]);
        assert_eq!(
            database
                .count_states_with_prefix("provider.follow_up.")
                .expect("count"),
            3
        );
        assert_eq!(
            database
                .count_states_with_prefix("provider.nothing.")
                .expect("count"),
            0
        );
    }

    #[test]
    fn non_utf8_paths_are_rejected_when_enqueued() {
        // Paths are stored as UTF-8, so the durable schema
        // is portable across macOS / Linux / Windows. Non-UTF-8 paths are
        // rejected at the enqueue boundary instead of silently corrupting
        // either the wire format or the consumer side.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;

            let temp_dir = TempDir::new().expect("temp dir");
            let database_path = temp_dir.path().join("state/vapor.sqlite");
            let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
            let path = PathBuf::from(std::ffi::OsString::from_vec(vec![0x66, 0x6f, 0x80]));

            let error = database
                .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(100))
                .expect_err("non-UTF-8 enqueue should be rejected");

            assert!(matches!(error, StateDbError::NonUtf8Path(_)));
        }
        #[cfg(not(unix))]
        {
            // Windows OS strings can carry unpaired surrogates. The
            // path_to_text helper returns NonUtf8Path in that case as well;
            // the unit test for `path_to_text` covers that branch directly
            // without depending on platform-specific OsString constructors.
        }
    }

    #[cfg(unix)]
    #[test]
    fn path_to_text_returns_utf8_for_ascii_paths() {
        let path = PathBuf::from("/tmp/vapor/file.txt");
        let text = path_to_text(&path).expect("ascii path is UTF-8");
        assert_eq!(text, "/tmp/vapor/file.txt");
    }

    #[cfg(windows)]
    #[test]
    fn path_to_text_spells_every_separator_the_os_way() {
        let mixed = PathBuf::from("C:\\watch\\docs/keep.txt");
        assert_eq!(
            path_to_text(&mixed).expect("utf-8"),
            "C:\\watch\\docs\\keep.txt"
        );
    }

    #[cfg(unix)]
    #[test]
    fn path_to_text_rejects_non_utf8_path_unix() {
        use std::os::unix::ffi::OsStringExt;

        let path = PathBuf::from(std::ffi::OsString::from_vec(vec![0x66, 0x6f, 0x80]));
        let error = path_to_text(&path).expect_err("non-UTF-8 path should error");
        assert!(matches!(error, StateDbError::NonUtf8Path(_)));
    }

    #[test]
    fn a_batch_is_one_transaction_that_ends_with_its_commit() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.sqlite");
        let mut daemon = DurableStateDb::open(&path).expect("open");
        let reader = DurableStateDb::open(&path).expect("second connection");
        let file = |name: &str| PathBuf::from("/tmp/vapor-root").join(name);

        daemon.begin_batch().expect("begin");
        daemon
            .enqueue_intent(&file("a.txt"), PendingIntentKind::Upload, timestamp_ms(1))
            .expect("one statement");
        // A write of several statements is a part of the batch, not a
        // transaction of its own.
        daemon
            .enqueue_intents_coalesced(
                &[(file("b.txt"), PendingIntentKind::Upload, timestamp_ms(2))],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("several statements");
        daemon
            .set_sync_index(
                &file("photos/a.jpg"),
                "hash",
                1,
                None,
                None,
                "op",
                timestamp_ms(1),
            )
            .expect("seed");
        daemon
            .rekey_sync_index_under(&file("photos"), &file("Photos"))
            .expect("several statements");
        assert_eq!(daemon.pending_depth().expect("own view"), 2);
        assert_eq!(
            reader.pending_depth().expect("other view"),
            0,
            "nothing of an open batch is written yet"
        );

        daemon.commit_batch().expect("commit");
        assert_eq!(reader.pending_depth().expect("other view"), 2);
        assert!(
            reader
                .sync_index(&file("Photos/a.jpg"))
                .expect("read")
                .is_some()
        );

        // With no batch open, each write lands on its own, as before,
        // and a commit with nothing open does nothing.
        daemon.commit_batch().expect("nothing to commit");
        daemon
            .enqueue_intent(&file("c.txt"), PendingIntentKind::Upload, timestamp_ms(3))
            .expect("enqueue");
        assert_eq!(reader.pending_depth().expect("other view"), 3);
    }

    #[test]
    fn a_batch_that_is_never_committed_leaves_the_database_as_it_was() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.sqlite");
        {
            let mut daemon = DurableStateDb::open(&path).expect("open");
            daemon
                .enqueue_intent(
                    Path::new("/tmp/vapor-root/before.txt"),
                    PendingIntentKind::Upload,
                    timestamp_ms(1),
                )
                .expect("enqueue");
            daemon.begin_batch().expect("begin");
            daemon
                .enqueue_intent(
                    Path::new("/tmp/vapor-root/in-the-batch.txt"),
                    PendingIntentKind::Upload,
                    timestamp_ms(2),
                )
                .expect("enqueue");
            // The daemon is killed here: the connection goes with no
            // commit.
        }
        let reopened = DurableStateDb::open(&path).expect("reopen");
        assert_eq!(
            reopened.pending_depth().expect("count"),
            1,
            "the writes of the batch are gone, and nothing else is"
        );
    }

    #[test]
    fn a_writer_waits_for_the_lock_of_another_connection() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.sqlite");
        let mut daemon = DurableStateDb::open(&path).expect("open");
        let mut command = DurableStateDb::open(&path).expect("second connection");
        daemon.begin_batch().expect("begin");
        let (asking, asked) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            asking.send(()).expect("signal");
            command.enqueue_intent(
                Path::new("/tmp/vapor-root/answer.txt"),
                PendingIntentKind::Upload,
                timestamp_ms(1),
            )
        });
        // The lock goes while the other connection asks for it or just
        // before: both orders end with its write in the database.
        asked.recv().expect("the writer started");
        daemon.commit_batch().expect("commit");
        writer
            .join()
            .expect("writer thread")
            .expect("the write waited for the lock and landed");
        assert_eq!(daemon.pending_depth().expect("count"), 1);
    }

    #[test]
    fn the_wait_for_a_lock_ends_at_its_deadline_whatever_the_count_of_tries() {
        use crate::clock::{Clock, ManualClock};
        let clock = ManualClock::at_now();
        assert!(lock_wait_goes_on(0, clock.now()));
        // Each try of a slow host sleeps longer than it asked: the
        // count of tries says nothing of the time.
        clock.advance(LOCK_WAIT - Duration::from_millis(1));
        assert!(lock_wait_goes_on(100_000, clock.now()));
        clock.advance(Duration::from_millis(1));
        assert!(!lock_wait_goes_on(100_001, clock.now()));
        // The next wait has a deadline of its own.
        assert!(lock_wait_goes_on(0, clock.now()));
        clock.advance(LOCK_WAIT - Duration::from_millis(1));
        assert!(lock_wait_goes_on(1, clock.now()));
    }

    #[test]
    fn the_tries_of_a_busy_statement_end_at_their_own_deadline() {
        use crate::clock::{Clock, ManualClock};
        let busy = || {
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                None,
            )
        };
        let clock = ManualClock::at_now();
        let tries = std::cell::Cell::new(0);
        let ended = ask_until_not_busy(
            || {
                tries.set(tries.get() + 1);
                assert!(tries.get() < 100, "the tries go on past the deadline");
                // Each try waits in the busy handler first, which starts
                // a wait of its own.
                assert!(lock_wait_goes_on(0, clock.now()));
                Err(busy())
            },
            || clock.now(),
            || clock.advance(LOCK_WAIT / 5),
        );
        assert_eq!(
            ended.expect_err("still busy").sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        assert_eq!(tries.get(), 6, "at 0, 1, 2, 3, 4, and 5 seconds");
        // A statement that is free again ends the tries with its answer.
        tries.set(0);
        ask_until_not_busy(
            || {
                tries.set(tries.get() + 1);
                if tries.get() < 3 { Err(busy()) } else { Ok(()) }
            },
            || clock.now(),
            || clock.advance(LOCK_PAUSE),
        )
        .expect("free at the third try");
    }

    #[test]
    fn the_look_for_another_spelling_of_a_folder_reads_none_of_the_rows_under_it() {
        use std::sync::atomic::Ordering;
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let seed = |database: &mut DurableStateDb, path: &Path| {
            database
                .set_sync_index(path, "hash", 1, None, None, "op", timestamp_ms(1))
                .expect("seed");
        };
        let photos = root.join("Photos");
        database.begin_batch().expect("batch");
        for year in 0..20 {
            for file in 0..100 {
                seed(&mut database, &photos.join(format!("{year}/{file}.jpg")));
            }
        }
        database.commit_batch().expect("commit");
        let steps = database.count_the_steps();
        let look = |database: &DurableStateDb, path: &Path| {
            database
                .sync_index_row_spelled_otherwise(path)
                .expect("look")
        };
        assert_eq!(look(&database, &photos), None);
        let taken = steps.load(Ordering::Relaxed);
        // A read of the 2 000 rows under the folder takes some ten
        // thousand steps of the database engine.
        assert!(taken < 500, "the look took {taken} steps");

        // A row deep under another spelling of the folder is found,
        // from either spelling.
        seed(&mut database, &root.join("photos/2024/c.jpg"));
        assert_eq!(
            look(&database, &photos),
            Some(root.join("photos/2024/c.jpg"))
        );
        assert!(look(&database, &root.join("photos")).is_some());

        // The rows and their folders follow the folder to one spelling.
        database
            .rekey_sync_index_under(&root.join("photos"), &photos)
            .expect("rekey");
        assert_eq!(look(&database, &photos), None);
        assert!(!folder_noted(&database, &root.join("photos")));
        assert!(!folder_noted(&database, &root.join("photos/2024")));
        assert!(folder_noted(&database, &photos.join("2024")));
        database
            .rekey_sync_index(&photos.join("2024/c.jpg"), &root.join("Albums/c.jpg"))
            .expect("rekey");
        assert!(folder_noted(&database, &root.join("Albums")));

        // A folder whose rows all left is forgotten at the next look.
        seed(&mut database, &root.join("PHOTOS/d.jpg"));
        database
            .remove_sync_index(&root.join("PHOTOS/d.jpg"))
            .expect("remove");
        assert!(folder_noted(&database, &root.join("PHOTOS")));
        assert_eq!(look(&database, &photos), None);
        assert!(!folder_noted(&database, &root.join("PHOTOS")));

        database.forget_the_sync_index().expect("forget");
        assert!(!folder_noted(&database, &photos));
    }

    fn folder_noted(database: &DurableStateDb, folder: &Path) -> bool {
        database
            .connection
            .query_row(
                "SELECT count(*) FROM index_folders WHERE path_text = ?",
                params![path_to_text(folder).expect("text")],
                |row| row.get::<_, i64>(0),
            )
            .expect("count")
            > 0
    }

    #[test]
    fn a_move_keeps_the_folders_of_its_rows_when_one_name_is_under_the_other() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let seed = |database: &mut DurableStateDb, path: &Path| {
            database
                .set_sync_index(path, "hash", 1, None, None, "op", timestamp_ms(1))
                .expect("seed");
        };
        let look = |database: &DurableStateDb, path: &Path| {
            database
                .sync_index_row_spelled_otherwise(path)
                .expect("look")
        };

        // Up into the folder it was in.
        seed(&mut database, &root.join("x/y/y/q/f.txt"));
        database
            .rekey_sync_index_under(&root.join("x/y"), &root.join("x"))
            .expect("rekey");
        for folder in ["x", "x/y", "x/y/q"] {
            assert!(folder_noted(&database, &root.join(folder)), "{folder}");
        }
        assert_eq!(
            look(&database, &root.join("x/Y/Q")),
            Some(root.join("x/y/q/f.txt"))
        );

        // Down into a folder of its own name.
        seed(&mut database, &root.join("a/f.txt"));
        database
            .rekey_sync_index_under(&root.join("a"), &root.join("a/a"))
            .expect("rekey");
        assert!(folder_noted(&database, &root.join("a/a")));
        assert_eq!(
            look(&database, &root.join("A/a")),
            Some(root.join("a/a/f.txt"))
        );

        // Names that are not ASCII fold the same after the move.
        seed(&mut database, &root.join("Ñandú/Ärger/f.txt"));
        database
            .rekey_sync_index_under(&root.join("Ñandú"), &root.join("Émile"))
            .expect("rekey");
        assert!(!folder_noted(&database, &root.join("Ñandú")));
        assert_eq!(
            look(&database, &root.join("ÉMILE/ärger")),
            Some(root.join("Émile/Ärger/f.txt"))
        );

        // A file has no rows under it, so its new name is no folder.
        seed(&mut database, &root.join("report.txt"));
        database
            .rekey_sync_index(&root.join("report.txt"), &root.join("Report.txt"))
            .expect("rekey");
        database
            .rekey_sync_index_under(&root.join("report.txt"), &root.join("Report.txt"))
            .expect("rekey");
        assert!(!folder_noted(&database, &root.join("Report.txt")));
    }

    #[test]
    fn the_look_finds_a_spelling_with_rows_past_one_that_it_cannot_forget() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        database
            .set_sync_index(
                &root.join("PHOTOS/a.jpg"),
                "hash",
                1,
                None,
                None,
                "op",
                timestamp_ms(1),
            )
            .expect("seed");
        database
            .remove_sync_index(&root.join("PHOTOS/a.jpg"))
            .expect("remove");
        database
            .set_sync_index(
                &root.join("photos/b.jpg"),
                "hash",
                1,
                None,
                None,
                "op",
                timestamp_ms(1),
            )
            .expect("seed");
        assert!(folder_noted(&database, &root.join("PHOTOS")));
        // The stale spelling sorts first, and the database takes no
        // write.
        database
            .connection
            .pragma_update(None, "query_only", true)
            .expect("read only");
        assert_eq!(
            database
                .sync_index_row_spelled_otherwise(&root.join("Photos"))
                .expect("look"),
            Some(root.join("photos/b.jpg"))
        );
    }

    #[test]
    fn the_id_of_a_synced_file_or_folder_follows_it_and_leaves_with_it() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let seed = |database: &mut DurableStateDb, name: &str, id: &str| {
            let path = root.join(name);
            database
                .set_sync_index(&path, "hash", 1, None, None, "op", timestamp_ms(1))
                .expect("row");
            database
                .set_sync_index_remote_id(&path, id)
                .expect("the id of the row");
        };
        seed(&mut database, "report.txt", "id-report");
        seed(&mut database, "Photos/a.jpg", "id-a");
        seed(&mut database, "Photos/2026/b.jpg", "id-b");
        for (folder, id) in [("Photos", "id-photos"), ("Photos/2026", "id-2026")] {
            database
                .record_synced_folder(&root.join(folder), id, timestamp_ms(1))
                .expect("folder row");
        }
        let place_of = |database: &DurableStateDb, id: &str| {
            database
                .path_of_remote_id(id)
                .expect("read")
                .map(|(path, is_folder)| {
                    (
                        path.strip_prefix(&root)
                            .expect("under the root")
                            .to_string_lossy()
                            .replace('\\', "/"),
                        is_folder,
                    )
                })
        };
        // A path that has no row takes no id.
        database
            .set_sync_index_remote_id(&root.join("never-synced.txt"), "id-none")
            .expect("no row, no write");
        assert_eq!(place_of(&database, "id-none"), None);

        // The folder gets another place: its id, the ids of what is in
        // it, and the id of a folder in it go along.
        database
            .rekey_sync_index_under(&root.join("Photos"), &root.join("Archive/Pictures"))
            .expect("rekey");
        assert_eq!(
            place_of(&database, "id-photos"),
            Some(("Archive/Pictures".to_string(), true))
        );
        assert_eq!(
            place_of(&database, "id-2026"),
            Some(("Archive/Pictures/2026".to_string(), true))
        );
        assert_eq!(
            place_of(&database, "id-b"),
            Some(("Archive/Pictures/2026/b.jpg".to_string(), false))
        );
        assert_eq!(
            database
                .synced_folder_names_in(&root.join("Archive"))
                .expect("names"),
            vec!["Pictures".to_string()]
        );
        // A file gets another name: its id goes along.
        database
            .rekey_sync_index(&root.join("report.txt"), &root.join("final.txt"))
            .expect("rekey");
        assert_eq!(
            place_of(&database, "id-report"),
            Some(("final.txt".to_string(), false))
        );
        // A rename to the path it has changes nothing.
        database
            .rekey_sync_index_under(&root.join("Archive"), &root.join("Archive"))
            .expect("rekey to the same path");
        assert_eq!(
            place_of(&database, "id-a"),
            Some(("Archive/Pictures/a.jpg".to_string(), false))
        );

        // An id names one object: the path that gets it takes it from
        // the path that had it, and with no file there the row goes.
        seed(&mut database, "copy.txt", "id-report");
        assert_eq!(
            place_of(&database, "id-report"),
            Some(("copy.txt".to_string(), false))
        );
        assert_eq!(
            database.sync_index(&root.join("final.txt")).expect("read"),
            None
        );
        let folder = tempfile::tempdir().expect("a folder");
        let here = folder.path().join("here.txt");
        std::fs::write(&here, "a file").expect("a file at the other path");
        for path in [&here, &folder.path().join("moved.txt")] {
            (database.set_sync_index(path, "hash", 1, None, None, "op", timestamp_ms(1)))
                .expect("row");
            (database.set_sync_index_remote_id(path, "id-here")).expect("the id of the row");
        }
        let row = database.sync_index(&here).expect("read");
        assert_eq!(row.expect("the row stays").remote_id, None);
        (database.remove_sync_index(&folder.path().join("moved.txt"))).expect("remove");
        database
            .record_synced_folder(&root.join("Elsewhere"), "id-2026", timestamp_ms(2))
            .expect("folder row");
        assert_eq!(
            place_of(&database, "id-2026"),
            Some(("Elsewhere".to_string(), true))
        );

        // What a start hands back to the provider.
        let mut known: Vec<String> = database
            .remote_identities()
            .expect("read")
            .into_iter()
            .map(|(_, id, is_folder)| format!("{id} folder={is_folder}"))
            .collect();
        known.sort();
        assert_eq!(
            known,
            vec![
                "id-2026 folder=true",
                "id-a folder=false",
                "id-b folder=false",
                "id-photos folder=true",
                "id-report folder=false",
            ]
        );

        // The rows of a folder that left take its ids with them.
        database
            .remove_sync_index_tree(&root.join("Archive"))
            .expect("remove");
        for id in ["id-photos", "id-a", "id-b"] {
            assert_eq!(place_of(&database, id), None, "{id}");
        }
        database
            .remove_sync_index(&root.join("Elsewhere"))
            .expect("remove");
        assert_eq!(place_of(&database, "id-2026"), None);
    }

    /// A row for `path`, written at `at_ms`.
    fn seed_row(database: &mut DurableStateDb, path: &Path, at_ms: u64) {
        database
            .set_sync_index(path, "hash", 4, None, None, "op-row", timestamp_ms(at_ms))
            .expect("row");
    }

    /// A record of one upload of `path`, `op_id`, written at `at_ms`.
    fn record_an_upload(database: &mut DurableStateDb, path: &Path, op_id: &str, at_ms: u64) {
        assert!(
            database
                .set_upload_record(
                    path,
                    &[(op_id.to_string(), format!("hash-{op_id}"))],
                    timestamp_ms(at_ms),
                )
                .expect("record")
        );
    }

    #[test]
    fn a_move_candidate_with_the_id_or_a_queued_cloud_removal_comes_before_the_order_of_writing() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let file = |index: usize| PathBuf::from("/tmp/vapor-root").join(format!("f{index:02}.ts"));
        let remote_time = timestamp_ms(5_000);
        // More files than the query returns share one size and one
        // millisecond, as a burst of small files does.
        for index in 0..20 {
            database
                .set_sync_index(
                    &file(index),
                    "hash",
                    300,
                    None,
                    Some(remote_time),
                    "op",
                    timestamp_ms(1),
                )
                .expect("row");
        }
        database
            .set_sync_index(
                &file(20),
                "hash",
                301,
                None,
                Some(remote_time),
                "op",
                timestamp_ms(1),
            )
            .expect("a row of another size");
        let candidates = |database: &DurableStateDb, id: Option<&str>| -> Vec<PathBuf> {
            database
                .move_candidates(300, remote_time, id, None)
                .expect("candidates")
                .into_iter()
                .map(|candidate| candidate.entry.path)
                .collect()
        };
        let first_by = |database: &DurableStateDb, id: Option<&str>| {
            database
                .move_candidates(300, remote_time, id, None)
                .expect("candidates")[0]
                .chosen_by
        };
        assert_eq!(
            candidates(&database, None),
            (0..16).map(file).collect::<Vec<_>>(),
            "the order of writing, at most 16"
        );
        assert_eq!(first_by(&database, None), MoveCandidateBy::OrderOfWriting);

        // The cloud removed the last file written: the other half of a
        // rename. Other work on a file does not count.
        database
            .enqueue_intents_coalesced(
                &[
                    (
                        file(19),
                        PendingIntentKind::ApplyRemoteDelete,
                        timestamp_ms(2),
                    ),
                    (file(18), PendingIntentKind::Upload, timestamp_ms(2)),
                ],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("queue");
        let with_a_removal = candidates(&database, None);
        assert_eq!(with_a_removal[0], file(19));
        assert_eq!(
            with_a_removal[1..],
            (0..15).map(file).collect::<Vec<_>>()[..]
        );
        assert_eq!(
            first_by(&database, None),
            MoveCandidateBy::QueuedCloudRemoval
        );

        // The id of the object comes before all of them. An id that no
        // row holds changes nothing.
        database
            .set_sync_index_remote_id(&file(17), "id-17")
            .expect("id");
        assert_eq!(
            candidates(&database, Some("id-17"))[..2],
            [file(17), file(19)]
        );
        assert_eq!(first_by(&database, Some("id-17")), MoveCandidateBy::Id);
        assert_eq!(candidates(&database, Some("id-other")), with_a_removal);
    }

    #[test]
    fn a_move_candidate_with_the_name_of_the_new_file_comes_first_in_its_group() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let at = |relative: &str| {
            relative
                .split('/')
                .fold(PathBuf::from("/tmp/vapor-root"), |path, name| {
                    path.join(name)
                })
        };
        let remote_time = timestamp_ms(5_000);
        let row = |database: &mut DurableStateDb, relative: &str, size: u64| {
            database
                .set_sync_index(
                    &at(relative),
                    "hash",
                    size,
                    None,
                    Some(remote_time),
                    "op",
                    timestamp_ms(1),
                )
                .expect("row");
        };
        // A folder of files of one size and one millisecond that got
        // another name in the cloud: each old file waits for its removal.
        let old_files: Vec<String> = (0..8).map(|index| format!("F/f{index:02}.ts")).collect();
        for relative in &old_files {
            row(&mut database, relative, 300);
        }
        let removals: Vec<_> = old_files
            .iter()
            .map(|relative| {
                (
                    at(relative),
                    PendingIntentKind::ApplyRemoteDelete,
                    timestamp_ms(2),
                )
            })
            .collect();
        database
            .enqueue_intents_coalesced(&removals, crate::safeguards::IntentSource::Fresh)
            .expect("queue");
        let first = |database: &DurableStateDb, size: u64, name: &str| {
            let candidates = database
                .move_candidates(size, remote_time, None, Some(name))
                .expect("candidates");
            (candidates[0].entry.path.clone(), candidates[0].chosen_by)
        };
        assert_eq!(
            first(&database, 300, "f05.ts"),
            (at("F/f05.ts"), MoveCandidateBy::QueuedCloudRemoval)
        );

        // With no removal, the name decides before the order of writing.
        // A name that only ends like it is another name.
        for relative in ["H/xb.ts", "H/a.ts", "H/b.ts"] {
            row(&mut database, relative, 301);
        }
        assert_eq!(
            first(&database, 301, "b.ts"),
            (at("H/b.ts"), MoveCandidateBy::SameName)
        );
        assert_eq!(
            first(&database, 301, "c.ts"),
            (at("H/xb.ts"), MoveCandidateBy::OrderOfWriting)
        );
    }

    /// The op-ids that the record of `path` holds, and its time.
    fn recorded(database: &DurableStateDb, path: &Path) -> Option<(Vec<String>, SystemTime)> {
        database.upload_record(path).expect("read").map(|record| {
            let op_ids = record.uploads.into_iter().map(|(op_id, _)| op_id).collect();
            (op_ids, record.recorded_at)
        })
    }

    /// A save that landed in a folder which left stays on record however many tries come
    /// after it, and it takes no place of theirs. Of two such saves the last one counts.
    #[test]
    fn what_landed_last_stays_on_record_next_to_the_tries() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let file = PathBuf::from("/tmp/vapor-root/a.txt");
        for number in 1..=8 {
            let op_id = format!("op-{number}");
            let mut uploads = vec![(op_id.clone(), format!("hash-{number}"))];
            let earlier = database.upload_record(&file).expect("read");
            uploads.extend(earlier.into_iter().flat_map(|record| record.uploads));
            (database.set_upload_record(&file, &uploads, timestamp_ms(number))).expect("a try");
            if number <= 2 {
                (database.keep_what_an_upload_sent(&file, &op_id)).expect("its folder left");
            }
        }
        let tries = ["op-8", "op-7", "op-6", "op-5"].map(str::to_string);
        let on_record = |database: &DurableStateDb| {
            let record = database.upload_record(&file).expect("read");
            record.expect("a record").landed
        };
        assert_eq!(recorded(&database, &file).expect("a record").0, tries);
        assert_eq!(on_record(&database), ["hash-2"]);
        database.forget_what_landed(&file).expect("it ends");
        assert_eq!(recorded(&database, &file).expect("a record").0, tries);
        assert!(on_record(&database).is_empty());
    }

    #[test]
    fn a_removed_row_takes_the_record_of_its_uploads_with_it() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let (file, other) = (root.join("a.txt"), root.join("b.txt"));
        for path in [&file, &other] {
            seed_row(&mut database, path, 1);
            record_an_upload(&mut database, path, "op-1", 2);
        }
        database.remove_sync_index(&file).expect("remove");
        assert_eq!(recorded(&database, &file), None);
        assert_eq!(
            recorded(&database, &other),
            Some((vec!["op-1".to_string()], timestamp_ms(2))),
            "another path keeps its record"
        );
    }

    #[test]
    fn a_removed_tree_takes_the_records_at_and_under_it_with_it() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let synced = root.join("photos/a.jpg");
        seed_row(&mut database, &synced, 1);
        record_an_upload(&mut database, &synced, "op-a", 2);
        // A new file: a record and no row.
        let new = root.join("photos/2026/new.jpg");
        record_an_upload(&mut database, &new, "op-new", 3);
        // A folder whose name starts with the same letters.
        let sibling = root.join("photos2/c.jpg");
        record_an_upload(&mut database, &sibling, "op-c", 4);
        let file = root.join("top.txt");
        seed_row(&mut database, &file, 1);
        record_an_upload(&mut database, &file, "op-top", 5);

        database
            .remove_sync_index_tree(&root.join("photos"))
            .expect("remove");
        assert_eq!(recorded(&database, &synced), None);
        assert_eq!(recorded(&database, &new), None);
        assert!(recorded(&database, &sibling).is_some(), "the other folder");

        // The tree of a file is the file.
        database.remove_sync_index_tree(&file).expect("remove");
        assert_eq!(recorded(&database, &file), None);
        assert!(recorded(&database, &sibling).is_some());
    }

    #[test]
    fn a_folder_whose_name_a_file_has_leaves_the_row_and_the_record_of_that_file() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let file = PathBuf::from("/tmp/vapor-root").join("photos");
        let below = file.join("2026/a.jpg");
        for path in [&file, &below] {
            seed_row(&mut database, path, 1);
            record_an_upload(&mut database, path, "op-1", 2);
        }
        // A folder that has the name at the same time as a file: the
        // file took it, and nothing took the folder out of the index.
        database
            .record_synced_folder(&file, "id-photos", timestamp_ms(1))
            .expect("folder");

        let removed = database
            .remove_sync_index_tree_written_before(&file, timestamp_ms(10), true)
            .expect("remove");

        assert_eq!(removed, 1);
        assert_eq!(database.sync_index(&below).expect("read"), None);
        assert_eq!(recorded(&database, &below), None);
        assert_eq!(database.synced_folder_id(&file).expect("read"), None);
        assert!(database.sync_index(&file).expect("read").is_some());
        assert!(recorded(&database, &file).is_some());
    }

    #[test]
    fn a_tree_removed_by_age_takes_the_records_older_than_its_bound() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let old = root.join("photos/old.jpg");
        seed_row(&mut database, &old, 1);
        record_an_upload(&mut database, &old, "op-old", 2);
        // An upload sent after the bound: the listing that called the
        // name gone came before it.
        let late = root.join("photos/late.jpg");
        record_an_upload(&mut database, &late, "op-late", 20);
        let sibling = root.join("photos2/c.jpg");
        record_an_upload(&mut database, &sibling, "op-c", 2);
        // An upload that is still out: its intent is queued, and the
        // object can land after the listing.
        let out = root.join("photos/out.jpg");
        record_an_upload(&mut database, &out, "op-out", 2);
        database
            .enqueue_intent(&out, PendingIntentKind::Upload, timestamp_ms(2))
            .expect("enqueue");

        database
            .remove_sync_index_tree_written_before(&root.join("photos"), timestamp_ms(10), false)
            .expect("remove");
        assert_eq!(recorded(&database, &old), None);
        assert_eq!(
            recorded(&database, &late),
            Some((vec!["op-late".to_string()], timestamp_ms(20)))
        );
        assert_eq!(
            recorded(&database, &out),
            Some((vec!["op-out".to_string()], timestamp_ms(2)))
        );
        assert!(recorded(&database, &sibling).is_some(), "the other folder");
    }

    #[test]
    fn a_row_that_moved_under_a_path_counts_as_written_at_its_move() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let photos = root.join("photos");
        seed_row(&mut database, &photos.join("a.jpg"), 5);
        seed_row(&mut database, &root.join("photos2/c.jpg"), 50);
        seed_row(&mut database, &root.join("inbox/sub/b.jpg"), 5);
        let written_since = |database: &DurableStateDb, ms| {
            database
                .sync_index_written_since(&photos, timestamp_ms(ms))
                .expect("read")
        };
        assert!(written_since(&database, 5), "a write at the time counts");
        assert!(
            !written_since(&database, 6),
            "the other folder is not under it"
        );

        // A move keeps the time of the row, so the path looks as old
        // as the file that moved to it.
        database
            .rekey_sync_index_under(&root.join("inbox"), &photos.join("inbox"))
            .expect("move");
        assert!(!written_since(&database, 6));
        database
            .touch_sync_index_tree(&photos.join("inbox"), timestamp_ms(30))
            .expect("touch");
        assert!(written_since(&database, 30));
        assert!(!written_since(&database, 31));
        let moved = database
            .sync_index(&photos.join("inbox/sub/b.jpg"))
            .expect("read")
            .expect("the row moved");
        assert_eq!(
            moved.content_hash, "hash",
            "the row describes the same file"
        );
        // The tree of a file is the file.
        database
            .touch_sync_index_tree(&photos.join("a.jpg"), timestamp_ms(40))
            .expect("touch");
        assert!(
            database
                .sync_index_written_since(&photos.join("a.jpg"), timestamp_ms(40))
                .expect("read")
        );
        assert!(
            !written_since(&database, 51),
            "the sibling folder never counts"
        );
    }

    #[test]
    fn a_try_that_landed_nothing_leaves_the_rest_of_the_record_as_it_was() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let path = PathBuf::from("/tmp/vapor-root/doc.txt");
        let uploads =
            ["op-c", "op-b", "op-a"].map(|op_id| (op_id.to_string(), format!("hash-{op_id}")));
        assert!(
            database
                .set_upload_record(&path, &uploads, timestamp_ms(4))
                .expect("record")
        );
        database
            .forget_upload_of_record(&path, "op-b")
            .expect("forget");
        assert_eq!(
            recorded(&database, &path),
            Some((
                vec!["op-c".to_string(), "op-a".to_string()],
                timestamp_ms(4)
            ))
        );
        // An op-id that the record does not hold changes nothing.
        database
            .forget_upload_of_record(&path, "op-other")
            .expect("forget");
        assert_eq!(
            recorded(&database, &path).map(|(ids, _)| ids.len()),
            Some(2)
        );
        for op_id in ["op-c", "op-a"] {
            database
                .forget_upload_of_record(&path, op_id)
                .expect("forget");
        }
        assert_eq!(recorded(&database, &path), None, "no upload left");
    }

    #[test]
    fn each_upload_of_a_record_keeps_the_time_when_it_was_recorded() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let path = PathBuf::from("/tmp/vapor-root/doc.txt");
        let upload = |op_id: &str| (op_id.to_string(), format!("hash-{op_id}"));
        database
            .set_upload_record(&path, &[upload("op-a")], timestamp_ms(1))
            .expect("record");
        database
            .set_upload_record(&path, &[upload("op-b"), upload("op-a")], timestamp_ms(2))
            .expect("record");
        let times = |database: &DurableStateDb| {
            let record = database
                .upload_record(&path)
                .expect("read")
                .expect("a record");
            (
                record.left_after("op-b"),
                record.left_after("op-a"),
                record.recorded_at,
            )
        };
        assert_eq!(
            times(&database),
            (
                Some(timestamp_ms(2)),
                Some(timestamp_ms(1)),
                timestamp_ms(2)
            )
        );
        // A later try that landed nothing goes, and the earlier upload
        // keeps its own time, not the one of the record.
        database
            .forget_upload_of_record(&path, "op-b")
            .expect("forget");
        assert_eq!(
            times(&database),
            (None, Some(timestamp_ms(1)), timestamp_ms(2))
        );
    }

    #[test]
    fn a_hidden_mark_takes_the_records_at_and_under_its_path() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        // A file whose first upload has no outcome: a record, no row.
        let new = root.join("drafts/new.txt");
        record_an_upload(&mut database, &new, "op-new", 2);
        let file = root.join("a.secret");
        seed_row(&mut database, &file, 1);
        record_an_upload(&mut database, &file, "op-a", 2);
        let other = root.join("b.txt");
        record_an_upload(&mut database, &other, "op-b", 2);
        assert_eq!(
            database
                .upload_record_names_in(&root)
                .expect("names")
                .into_iter()
                .collect::<Vec<_>>(),
            vec!["a.secret", "b.txt", "drafts"]
        );

        for hidden in [root.join("drafts"), file.clone()] {
            database
                .mark_sync_index_hidden(&hidden, timestamp_ms(5))
                .expect("mark");
        }
        assert_eq!(recorded(&database, &new), None);
        assert_eq!(recorded(&database, &file), None);
        assert!(database.sync_index_was_hidden(&file).expect("mark"));
        assert!(recorded(&database, &other).is_some());
    }

    /// The row under a disk stays evidence for a removal in the cloud. A
    /// rule that hides the same file decides, whichever came first. A row
    /// that lost its mark, or that a transfer wrote again, is evidence.
    #[test]
    fn a_rule_decides_over_a_disk_about_a_removal_in_the_cloud() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let file = PathBuf::from("/tmp/vapor-root/photos/a.jpg");
        let state = |database: &DurableStateDb| {
            let row = database.row_behind_a_cloud_removal(&file).expect("row");
            let hidden = database.sync_index_was_hidden(&file).expect("mark");
            (hidden, row.is_some())
        };
        let mark = |database: &mut DurableStateDb, by| {
            database
                .mark_hidden_rows(&file, HiddenRows::AtAndUnder, by, timestamp_ms(5))
                .expect("mark");
        };
        for a_disk_first in [true, false] {
            // At the second turn, the row has the mark of a rule here.
            seed_row(&mut database, &file, 1);
            assert_eq!(state(&database), (false, true), "written by a transfer");
            if a_disk_first {
                mark(&mut database, HiddenBy::MountedDisk);
                assert_eq!(state(&database), (true, true), "under a disk");
                mark(&mut database, HiddenBy::IgnoreRule);
            } else {
                mark(&mut database, HiddenBy::IgnoreRule);
                mark(&mut database, HiddenBy::MountedDisk);
            }
            assert_eq!(state(&database), (true, false), "a rule decides");
            database.clear_sync_index_hidden(&file).expect("clear");
            assert_eq!(state(&database), (false, true), "in sight again");
            mark(&mut database, HiddenBy::IgnoreRule);
        }
    }

    #[test]
    fn a_rekeyed_row_takes_the_record_of_its_uploads_with_its_time() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let (from, to) = (root.join("report.txt"), root.join("final.txt"));
        seed_row(&mut database, &from, 1);
        record_an_upload(&mut database, &from, "op-report", 5);
        // The row at the new name goes, and so does its record.
        seed_row(&mut database, &to, 1);
        record_an_upload(&mut database, &to, "op-final", 7);

        database.rekey_sync_index(&from, &to).expect("rekey");
        assert_eq!(recorded(&database, &from), None);
        assert_eq!(
            recorded(&database, &to),
            Some((vec!["op-report".to_string()], timestamp_ms(5)))
        );

        // A row that goes to a name with a record and comes with none
        // takes that record away.
        let (bare, taken) = (root.join("bare.txt"), root.join("taken.txt"));
        seed_row(&mut database, &bare, 1);
        record_an_upload(&mut database, &taken, "op-taken", 3);
        database.rekey_sync_index(&bare, &taken).expect("rekey");
        assert_eq!(recorded(&database, &taken), None);

        // With no row at the old name, nothing moves.
        let lone = root.join("lone.txt");
        record_an_upload(&mut database, &lone, "op-lone", 3);
        database
            .rekey_sync_index(&lone, &root.join("elsewhere.txt"))
            .expect("rekey");
        assert!(recorded(&database, &lone).is_some());
        assert_eq!(recorded(&database, &root.join("elsewhere.txt")), None);
    }

    #[test]
    fn a_rekeyed_folder_takes_the_records_under_it_with_their_times() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let synced = root.join("photos/a.jpg");
        seed_row(&mut database, &synced, 1);
        record_an_upload(&mut database, &synced, "op-a", 3);
        // A new file: a record and no row.
        let new = root.join("photos/2026/b.jpg");
        record_an_upload(&mut database, &new, "op-b", 4);
        // The row that the moved row of a.jpg replaces, and its record.
        let replaced = root.join("Archive/a.jpg");
        seed_row(&mut database, &replaced, 1);
        record_an_upload(&mut database, &replaced, "op-old-a", 9);
        // A file of the new folder that no moved row replaces.
        let kept = root.join("Archive/keep.jpg");
        record_an_upload(&mut database, &kept, "op-keep", 6);
        let sibling = root.join("photos2/c.jpg");
        record_an_upload(&mut database, &sibling, "op-c", 2);

        database
            .rekey_sync_index_under(&root.join("photos"), &root.join("Archive"))
            .expect("rekey");
        assert_eq!(recorded(&database, &synced), None);
        assert_eq!(recorded(&database, &new), None);
        assert_eq!(
            recorded(&database, &replaced),
            Some((vec!["op-a".to_string()], timestamp_ms(3)))
        );
        assert_eq!(
            recorded(&database, &root.join("Archive/2026/b.jpg")),
            Some((vec!["op-b".to_string()], timestamp_ms(4)))
        );
        assert!(recorded(&database, &kept).is_some());
        assert!(recorded(&database, &sibling).is_some(), "the other folder");

        // A row that comes with no record takes the record of the row
        // it replaces away.
        let lone = root.join("Lone/x.jpg");
        seed_row(&mut database, &lone, 1);
        let target = root.join("Other/x.jpg");
        seed_row(&mut database, &target, 1);
        record_an_upload(&mut database, &target, "op-x", 5);
        database
            .rekey_sync_index_under(&root.join("Lone"), &root.join("Other"))
            .expect("rekey");
        assert_eq!(recorded(&database, &target), None);
    }

    /// The cloud gives the place of a folder whose move it is owed to another
    /// one. What tells the folder of this device goes with its rows.
    #[test]
    fn the_record_of_a_folder_stays_with_the_rows_that_an_owed_move_holds() {
        let root = Path::new("/tmp/vapor-root");
        let (old, taken) = (root.join("Photos"), root.join("Taken"));
        for (new, the_id_goes_to_another_path) in [
            ("Pics", true),
            ("Pics", false),
            ("photos", true),
            ("photos", false),
        ] {
            let new = root.join(new);
            let mut database = DurableStateDb::open_in_memory().expect("open");
            seed_row(&mut database, &old.join("a.jpg"), 1);
            for (number, at) in [("1:10", 2), ("1:20", 5)] {
                database
                    .record_synced_folder_as(&old, "id-1", Some(number.into()), timestamp_ms(at))
                    .expect("record");
            }
            let carry = NameCarry {
                new: new.clone(),
                rows_at: old.clone(),
                cloud_at: root.join("Pictures"),
            };
            database
                .record_name_carry(&carry, timestamp_ms(6))
                .expect("owed");
            match the_id_goes_to_another_path {
                true => database
                    .record_synced_folder_as(&taken, "id-1", None, timestamp_ms(7))
                    .map(|_| ()),
                false => database.forget_synced_folder_id(&old, timestamp_ms(7)),
            }
            .expect("another one is there");
            assert_eq!(database.synced_folder_id(&old).expect("read"), None);

            database.rekey_sync_index_under(&old, &new).expect("made");
            assert_eq!(
                database.folder_mark(&new).expect("read").as_deref(),
                Some("1:20")
            );
            let row = database.row_behind_a_cloud_removal(&new.join("a.jpg"));
            assert_eq!(row.expect("read"), None, "a row from before the folder");
        }
    }

    #[test]
    fn a_comparison_that_waits_moves_along_with_its_folder() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let [from, to] = ["Photos", "Pics"].map(|name| Path::new("/tmp/vapor-root").join(name));
        let compare = PendingIntentKind::CompareContent;
        database
            .enqueue_intent(&from.join("a.txt"), compare, timestamp_ms(1))
            .expect("queue");
        let mirrors = ("/Photos", "/Pics");
        database
            .move_waiting_work_under(&from, &to, mirrors, timestamp_ms(2))
            .expect("move");
        let waits = |path: &Path| database.queued_kinds_at(path).expect("read");
        assert!(waits(&from.join("a.txt")).is_empty());
        assert_eq!(waits(&to.join("a.txt")), [compare]);
    }

    /// The upload of a file moves along with its folder, and the watcher asked for the file
    /// at the new place already, as a rename. That is one upload of one file.
    #[test]
    fn an_upload_that_moves_along_joins_the_rename_at_its_new_place() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let [from, to] = ["Photos", "Pics"].map(|name| Path::new("/tmp/vapor-root").join(name));
        for (folder, kind) in [
            (&from, PendingIntentKind::Upload),
            (&to, PendingIntentKind::Rename),
        ] {
            database
                .enqueue_intent(&folder.join("a.txt"), kind, timestamp_ms(1))
                .expect("queue");
        }
        database
            .move_waiting_work_under(&from, &to, ("/Photos", "/Pics"), timestamp_ms(2))
            .expect("move");
        assert_eq!(database.queue_depth().expect("depth"), 1);
        let kinds = database.queued_kinds_at(&to.join("a.txt")).expect("read");
        assert_eq!(kinds, [PendingIntentKind::Rename]);
    }

    /// While the cloud is owed the move of a folder, another folder at the old
    /// path goes up too. It does not become the folder of the rows there.
    #[test]
    fn a_folder_at_the_old_path_of_an_owed_move_does_not_take_its_number() {
        let old = Path::new("/tmp/vapor-root/Photos");
        let carry = NameCarry {
            new: PathBuf::from("/tmp/vapor-root/Pics"),
            rows_at: old.to_path_buf(),
            cloud_at: old.to_path_buf(),
        };
        for cloud_gives_ids in [true, false] {
            let mut database = DurableStateDb::open_in_memory().expect("open");
            let record = |database: &mut DurableStateDb, number: &str| {
                match cloud_gives_ids {
                    true => database.record_synced_folder_as(
                        old,
                        "id-1",
                        Some(number.to_string()),
                        timestamp_ms(1),
                    ),
                    false => database.record_synced_folder_with_no_id(old, number, timestamp_ms(1)),
                }
                .expect("record");
                database.folder_mark(old).expect("read")
            };
            assert_eq!(record(&mut database, "1:10").as_deref(), Some("1:10"));
            database
                .record_name_carry(&carry, timestamp_ms(1))
                .expect("owed");
            assert_eq!(record(&mut database, "1:20").as_deref(), Some("1:10"));
            database.remove_name_carry(&carry.new).expect("made");
            assert_eq!(record(&mut database, "1:20").as_deref(), Some("1:20"));
        }
    }

    /// Many new files come into one folder. The index is asked one time for each
    /// folder, whatever the count of its files. The row of a file is found where
    /// its folder was, also when the index knows a folder below it at both
    /// places.
    #[test]
    fn a_changed_file_is_found_where_its_folder_was() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let root = temp.path();
        let mark = |path: &str| crate::root_identity::what_tells_a_folder_inside(&root.join(path));
        std::fs::create_dir_all(root.join("new/a")).expect("folders");
        if mark("new").is_none() {
            return;
        }
        let mut database = DurableStateDb::open_in_memory().expect("open");
        for (path, told) in [("old", "new"), ("old/a", "new/a"), ("new/a", "new/a")] {
            database
                .record_synced_folder_as(&root.join(path), path, mark(told), timestamp_ms(1))
                .expect("a folder");
        }
        let row = root.join("old/a/index.js");
        database
            .set_sync_index(
                &row,
                "hash",
                4,
                Some(timestamp_ms(1)),
                Some(timestamp_ms(1)),
                "op-row",
                timestamp_ms(1),
            )
            .expect("row");
        let mut places = PlacesBefore::new(root);
        for file in 0..1_000 {
            let file = root.join(format!("new/a/{file}.js"));
            database
                .compare_a_changed_file(&file, &mut places)
                .expect("a new file");
        }
        assert_eq!(places.of_folders.len(), 2);
        let time = |database: &DurableStateDb| {
            let row = database.sync_index(&row).expect("read").expect("the row");
            row.local_modified_at
        };
        assert!(time(&database).is_some(), "no report names this file");

        let changed = root.join("new/a/index.js");
        let paths = database
            .compare_a_changed_file(&changed, &mut places)
            .expect("the changed file");
        assert_eq!(paths, vec![changed, row.clone()]);
        assert!(time(&database).is_none());
    }

    /// Another folder took the path of a synced one. The rows of the files that
    /// were there say nothing about a removal of the new files, until a look
    /// finds each file on both sides.
    #[test]
    fn a_row_from_before_another_folder_is_no_evidence_for_a_removal() {
        let folder = Path::new("/tmp/vapor-root/Photos");
        let files = ["a.jpg", "2026/b.jpg"].map(|name| folder.join(name));
        for cloud_gives_ids in [true, false] {
            let mut database = DurableStateDb::open_in_memory().expect("open");
            let record = |database: &mut DurableStateDb, number: &str, at: u64| {
                match cloud_gives_ids {
                    true => database.record_synced_folder_as(
                        folder,
                        "id-1",
                        Some(number.to_string()),
                        timestamp_ms(at),
                    ),
                    false => {
                        database.record_synced_folder_with_no_id(folder, number, timestamp_ms(at))
                    }
                }
                .expect("record")
            };
            let write = |database: &mut DurableStateDb, file: &Path, at: u64| {
                let at = timestamp_ms(at);
                database
                    .set_sync_index(file, "hash", 4, Some(at), None, "op-row", at)
                    .expect("row");
            };
            for file in &files {
                write(&mut database, file, 1);
            }
            let evidence = |database: &DurableStateDb| {
                files.clone().map(|file| {
                    let row = database.row_behind_a_cloud_removal(&file);
                    row.expect("row").is_some()
                })
            };
            assert!(!record(&mut database, "1:10", 2), "the first record");
            assert_eq!(evidence(&database), [true, true]);

            assert!(record(&mut database, "1:20", 5), "another folder");
            assert_eq!(evidence(&database), [false, false]);
            let since = database.another_folder_at_or_above_since(&folder.join("2026"));
            let since = since.expect("read").expect("another folder");
            for (listed_at, counts) in [(4, None), (5, Some(since))] {
                let list = database.another_folder_in_a_list_since(folder, timestamp_ms(listed_at));
                assert_eq!(list.expect("read"), counts, "a list of {listed_at}");
            }
            for (file, seen) in files.iter().zip([[true, false], [true, true]]) {
                database
                    .renew_a_row_from_before(file, since, timestamp_ms(6))
                    .expect("both sides have it");
                assert_eq!(evidence(&database), seen);
                assert!(!record(&mut database, "1:20", 7), "the same folder");
            }
            assert_eq!(database.another_folder_since(folder).expect("read"), None);

            // The cloud folder leaves too, and the index forgets it. The row
            // of the first file is one of the new folder.
            assert!(record(&mut database, "1:30", 8), "another folder");
            write(&mut database, &files[0], 9);
            database
                .forget_synced_folder_id(folder, timestamp_ms(10))
                .expect("forget");
            assert_eq!(evidence(&database), [true, false]);
            let left = database.sync_index_rows_under(folder).expect("rows");
            assert_eq!(left.len(), 1, "{left:?}");
        }
    }

    #[test]
    fn a_name_that_is_owed_to_the_cloud_is_stored_until_its_move_is_made() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let carry = |cloud_at: &str| NameCarry {
            new: root.join("Pics"),
            rows_at: root.join("Photos"),
            cloud_at: root.join(cloud_at),
        };
        database
            .record_name_carry(&carry("Pictures"), timestamp_ms(1))
            .expect("record");
        // The cloud renames it once more before the move is made: the
        // newer place stands.
        database
            .record_name_carry(&carry("Images"), timestamp_ms(2))
            .expect("record");
        assert_eq!(
            database.name_carries().expect("read"),
            vec![carry("Images")]
        );
        assert!(
            database
                .remove_name_carry(&root.join("Pics"))
                .expect("remove")
        );
        assert!(
            !database
                .remove_name_carry(&root.join("Pics"))
                .expect("remove")
        );
        assert!(database.name_carries().expect("read").is_empty());
    }

    #[test]
    fn removals_queued_under_a_folder_are_withdrawn_and_other_work_is_counted() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let queue = |database: &mut DurableStateDb, name: &str, kind: PendingIntentKind| {
            database
                .enqueue_intent(&root.join(name), kind, timestamp_ms(1))
                .expect("enqueue");
        };
        queue(
            &mut database,
            "Photos/a.jpg",
            PendingIntentKind::ApplyRemoteDelete,
        );
        queue(
            &mut database,
            "Photos",
            PendingIntentKind::ApplyRemoteDelete,
        );
        queue(&mut database, "Photos/b.jpg", PendingIntentKind::Upload);
        // A name that only starts like the folder is another entry.
        queue(
            &mut database,
            "Photos.txt",
            PendingIntentKind::ApplyRemoteDelete,
        );

        let photos = root.join("Photos");
        assert_eq!(
            database
                .intents_in_the_way_at_or_under(&photos, &[PendingIntentKind::ApplyRemoteDelete])
                .expect("count"),
            1
        );
        assert_eq!(
            database
                .discard_queued_of_kind_under(&photos, PendingIntentKind::ApplyRemoteDelete)
                .expect("discard"),
            2
        );
        assert_eq!(database.queue_depth().expect("depth"), 2);
    }

    #[test]
    fn only_work_that_runs_under_a_folder_is_work_in_progress_there() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let photos = root.join("Photos");
        let since = |database: &DurableStateDb| {
            database
                .work_in_progress_since_at_or_under(&photos)
                .expect("read")
        };
        // Work that waits is not work in progress.
        database
            .enqueue_intent(
                &photos.join("a.jpg"),
                PendingIntentKind::Download,
                timestamp_ms(5),
            )
            .expect("enqueue");
        assert_eq!(since(&database), None);

        // A worker has the download. A comparison of the folder, a
        // name that only starts like the folder, and another spelling
        // of the folder are in work too, and none of them counts.
        for (name, kind) in [
            ("Photos", PendingIntentKind::ReconcileSubtree),
            ("Photos.txt", PendingIntentKind::Upload),
            ("photos/b.jpg", PendingIntentKind::Upload),
        ] {
            database
                .enqueue_intent(&root.join(name), kind, timestamp_ms(1))
                .expect("enqueue");
        }
        while database
            .lease_next_ready(timestamp_ms(9))
            .expect("lease")
            .is_some()
        {}
        assert_eq!(since(&database), Some(timestamp_ms(5)));

        // The walk asks the same of one file. The work at the path
        // itself counts, and a name that only starts like it does not.
        let since_at = |name: &str| {
            database
                .work_in_progress_since_at_or_under(&root.join(name))
                .expect("read")
        };
        assert_eq!(since_at("Photos/a.jpg"), Some(timestamp_ms(5)));
        assert_eq!(since_at("Photos.tx"), None);
    }

    #[test]
    fn a_removal_that_is_in_work_under_a_folder_is_in_the_way_and_is_not_withdrawn() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let photos = root.join("Photos");
        for name in ["a.jpg", "b.jpg"] {
            database
                .enqueue_intent(
                    &photos.join(name),
                    PendingIntentKind::ApplyRemoteDelete,
                    timestamp_ms(1),
                )
                .expect("enqueue");
        }
        // A worker has one of the two removals: its file can be in the
        // trash already, with the index row still at the old path.
        let leased = database
            .lease_next_ready(timestamp_ms(2))
            .expect("lease")
            .expect("an intent");
        assert_eq!(
            database
                .intents_in_the_way_at_or_under(&photos, &[PendingIntentKind::ApplyRemoteDelete])
                .expect("count"),
            1,
            "the removal in work counts, the one that waits does not"
        );
        assert_eq!(
            database
                .discard_queued_of_kind_under(&photos, PendingIntentKind::ApplyRemoteDelete)
                .expect("discard"),
            1,
            "only the removal that waits is withdrawn"
        );
        assert_eq!(
            database
                .queued_paths_of_kind(PendingIntentKind::ApplyRemoteDelete)
                .expect("paths"),
            [leased.path],
            "the removal in work keeps its row"
        );
    }

    #[test]
    fn index_rows_follow_a_file_or_a_folder_to_a_new_spelling() {
        let mut database = DurableStateDb::open_in_memory().expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let seed = |database: &mut DurableStateDb, path: &Path| {
            database
                .set_sync_index(path, "hash", 1, None, None, "op", timestamp_ms(1))
                .expect("seed");
        };
        seed(&mut database, &root.join("report.txt"));
        seed(&mut database, &root.join("photos/a.jpg"));
        seed(&mut database, &root.join("photos/2024/b.jpg"));
        seed(&mut database, &root.join("photos-old/c.jpg"));
        seed(&mut database, &root.join("photos.txt"));

        database
            .rekey_sync_index(&root.join("report.txt"), &root.join("Report.txt"))
            .expect("rekey");
        assert!(
            database
                .sync_index(&root.join("report.txt"))
                .expect("read")
                .is_none()
        );
        assert!(
            database
                .sync_index(&root.join("Report.txt"))
                .expect("read")
                .is_some()
        );

        assert!(
            database
                .sync_index_has_rows_under(&root.join("photos"))
                .expect("under")
        );
        assert!(
            !database
                .sync_index_has_rows_under(&root.join("Photos"))
                .expect("under")
        );
        database
            .rekey_sync_index_under(&root.join("photos"), &root.join("Photos"))
            .expect("rekey");
        for moved in ["Photos/a.jpg", "Photos/2024/b.jpg"] {
            assert!(
                database
                    .sync_index(&root.join(moved))
                    .expect("read")
                    .is_some(),
                "{moved}"
            );
        }
        for kept in ["photos-old/c.jpg", "photos.txt"] {
            assert!(
                database
                    .sync_index(&root.join(kept))
                    .expect("read")
                    .is_some(),
                "{kept}"
            );
        }
        assert!(
            !database
                .sync_index_has_rows_under(&root.join("photos"))
                .expect("under")
        );
        assert_eq!(database.sync_index_count().expect("count"), 5);
    }

    #[test]
    fn an_open_of_an_existing_database_makes_none() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("vapor.sqlite");
        let found = |path: &Path| DurableStateDb::open_existing(path).expect("an answer");
        assert!(found(&path).is_none());
        assert!(found(&temp.path().join("gone/vapor.sqlite")).is_none());
        assert_eq!(std::fs::read_dir(temp.path()).expect("folder").count(), 0);

        let mut made = DurableStateDb::open(&path).expect("made");
        made.set_state("key", "value", SystemTime::UNIX_EPOCH)
            .expect("stored");
        let stored = found(&path).expect("there").state("key").expect("read");
        assert_eq!(stored.map(|entry| entry.value).as_deref(), Some("value"));

        // A file that is there and is no database is an error.
        let damaged = temp.path().join("damaged.sqlite");
        std::fs::write(&damaged, [b'x'; 8192]).expect("damage");
        assert!(DurableStateDb::open_existing(&damaged).is_err());
    }

    fn file_names(folder: &Path) -> std::collections::BTreeSet<String> {
        fs::read_dir(folder)
            .expect("folder")
            .map(|entry| {
                let name = entry.expect("entry").file_name();
                name.to_string_lossy().into_owned()
            })
            .collect()
    }

    fn names(names: &[&str]) -> std::collections::BTreeSet<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    fn a_database_of_schema_version_99(path: &Path) {
        let mut connection = Connection::open(path).expect("open sqlite connection");
        configure_connection(&mut connection).expect("configure connection");
        connection
            .execute_batch(
                "CREATE TABLE schema_meta (
                     singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                     schema_version INTEGER NOT NULL CHECK(schema_version > 0)
                 );
                 INSERT INTO schema_meta (singleton, schema_version) VALUES (1, 99);",
            )
            .expect("seed future schema version");
    }

    fn stored_value(database: &DurableStateDb, key: &str) -> Option<String> {
        database.state(key).expect("read").map(|entry| entry.value)
    }

    fn refused_as_read_only(error: &rusqlite::Error) -> bool {
        error.sqlite_error_code() == Some(rusqlite::ErrorCode::ReadOnly)
    }

    #[test]
    fn a_read_only_open_of_no_database_makes_none_and_no_file() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("vapor.sqlite");
        let found = |path: &Path| DurableStateDb::open_read_only(path).expect("an answer");
        assert!(found(&path).is_none());
        assert!(found(&temp.path().join("gone").join("vapor.sqlite")).is_none());
        assert!(file_names(temp.path()).is_empty());

        // The daemon made the file and has not set its journal mode yet.
        fs::write(&path, b"").expect("made");
        assert!(found(&path).is_none());
        assert_eq!(file_names(temp.path()), names(&["vapor.sqlite"]));
        assert!(fs::read(&path).expect("bytes").is_empty());

        // The daemon set the WAL mode and has not made the schema yet, and
        // the log is gone.
        let mut connection = Connection::open(&path).expect("open");
        configure_connection(&mut connection).expect("configure");
        drop(connection);
        for log in ["vapor.sqlite-wal", "vapor.sqlite-shm"] {
            let log = temp.path().join(log);
            if log.exists() {
                fs::remove_file(&log).expect("remove");
            }
        }
        assert!(found(&path).is_none());

        // A journal with no database: a removal of the profile deleted it.
        fs::write(temp.path().join("removed.sqlite-journal"), b"journal").expect("journal");
        assert!(found(&temp.path().join("removed.sqlite")).is_none());

        // A file that is there and is no database is an error.
        let damaged = temp.path().join("damaged.sqlite");
        std::fs::write(&damaged, [b'x'; 8192]).expect("damage");
        assert!(DurableStateDb::open_read_only(&damaged).is_err());
    }

    #[test]
    fn a_read_only_open_neither_waits_for_a_write_nor_holds_it_up_nor_writes() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("vapor.sqlite");
        let mut made = DurableStateDb::open(&path).expect("made");
        made.set_state("seen", "committed", SystemTime::UNIX_EPOCH)
            .expect("stored");

        // The daemon is in the middle of a write.
        let mut daemon = Connection::open(&path).expect("open");
        configure_connection(&mut daemon).expect("configure");
        daemon
            .execute_batch(
                "BEGIN IMMEDIATE;
                 INSERT INTO state_entries (key, value, updated_at_ms) VALUES ('later', 'new', 0);",
            )
            .expect("write");

        let mut reader = DurableStateDb::open_read_only(&path)
            .expect("opened")
            .expect("there");
        assert_eq!(stored_value(&reader, "seen").as_deref(), Some("committed"));
        assert_eq!(stored_value(&reader, "later"), None);

        // The write ends while the reader is open, and the reader sees it.
        daemon.execute_batch("COMMIT").expect("commit");
        assert_eq!(stored_value(&reader, "later").as_deref(), Some("new"));

        // SQLite refuses every write through it.
        let error = reader
            .set_state("seen", "changed", SystemTime::UNIX_EPOCH)
            .expect_err("refused");
        assert!(
            matches!(&error, StateDbError::Sql(sql) if refused_as_read_only(sql)),
            "{error}"
        );
        let error = reader
            .connection
            .execute_batch("CREATE TABLE extra (value TEXT);")
            .expect_err("refused");
        assert!(refused_as_read_only(&error), "{error}");
        // A batch would take the write lock: SQLite refuses it too.
        let error = reader.begin_batch().expect_err("refused");
        assert!(
            matches!(&error, StateDbError::Sql(sql) if refused_as_read_only(sql)),
            "{error}"
        );
        assert_eq!(stored_value(&made, "seen").as_deref(), Some("committed"));
    }

    #[test]
    fn a_read_only_open_leaves_a_database_of_another_schema_version_as_it_is() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("vapor.sqlite");
        a_database_of_schema_version_99(&path);
        let bytes = fs::read(&path).expect("bytes");

        let error = DurableStateDb::open_read_only(&path).expect_err("another version");
        assert!(matches!(
            error,
            StateDbError::SchemaVersionMismatch {
                found: 99,
                expected: CURRENT_SCHEMA_VERSION
            }
        ));
        assert!(
            fs::read(&path).expect("bytes") == bytes,
            "the database changed"
        );
        let the_log = names(&["vapor.sqlite", "vapor.sqlite-shm", "vapor.sqlite-wal"]);
        assert!(file_names(temp.path()).is_subset(&the_log));
    }

    #[test]
    fn a_read_only_open_reads_the_log_of_a_writer_that_ended_and_never_checkpoints_it() {
        let temp = TempDir::new().expect("temp dir");
        let written = temp.path().join("written");
        fs::create_dir(&written).expect("folder");
        drop(DurableStateDb::open(written.join("vapor.sqlite")).expect("made"));

        // A writer that ends with no checkpoint, as a daemon that was
        // killed: the row is in the log only.
        let mut writer = Connection::open(written.join("vapor.sqlite")).expect("open");
        configure_connection(&mut writer).expect("configure");
        writer
            .set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                true,
            )
            .expect("no checkpoint");
        writer
            .execute(
                "INSERT INTO state_entries (key, value, updated_at_ms) VALUES ('key', 'in the log', 0)",
                [],
            )
            .expect("write");
        drop(writer);

        let copy_of = |files: &[&str]| {
            let folder = temp.path().join(files.join("+"));
            fs::create_dir(&folder).expect("folder");
            for name in files {
                fs::copy(written.join(name), folder.join(name)).expect("copy");
            }
            folder.join("vapor.sqlite")
        };
        // The crash leaves the database and its log, and no shared index.
        let crashed = copy_of(&["vapor.sqlite", "vapor.sqlite-wal"]);
        let bytes = fs::read(&crashed).expect("bytes");
        let reader = DurableStateDb::open_read_only(&crashed)
            .expect("opened")
            .expect("there");
        assert_eq!(stored_value(&reader, "key").as_deref(), Some("in the log"));
        drop(reader);
        assert!(
            fs::read(&crashed).expect("bytes") == bytes,
            "the log was checkpointed"
        );
        let the_log = names(&["vapor.sqlite", "vapor.sqlite-shm", "vapor.sqlite-wal"]);
        assert!(file_names(crashed.parent().expect("folder")).is_subset(&the_log));
        let daemon = DurableStateDb::open(&crashed).expect("the next start");
        assert_eq!(stored_value(&daemon, "key").as_deref(), Some("in the log"));

        // A database in WAL mode whose log is gone reads too.
        let alone = copy_of(&["vapor.sqlite"]);
        let reader = DurableStateDb::open_read_only(&alone)
            .expect("opened")
            .expect("there");
        assert_eq!(stored_value(&reader, "key"), None);
    }

    /// A log with no end would fill the disk of a daemon that runs for weeks,
    /// and the next start has to read all of it.
    #[test]
    fn the_log_stays_small_after_many_writes() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("vapor.sqlite");
        let mut daemon = DurableStateDb::open(&path).expect("open");
        let value = "x".repeat(4_000);
        for turn in 0..900 {
            daemon
                .set_state(
                    &format!("key-{}", turn % 50),
                    &value,
                    SystemTime::UNIX_EPOCH,
                )
                .expect("stored");
        }
        let log = fs::metadata(temp.path().join("vapor.sqlite-wal")).expect("the log");
        // 900 writes of two pages and more: the log starts again at 1,000.
        assert!(log.len() < 5_000_000, "{} bytes", log.len());

        // At a stop no commit moves it, however long it is.
        daemon.stop_moving_the_log();
        for turn in 0..900 {
            daemon
                .set_state(&format!("last-{turn}"), &value, SystemTime::UNIX_EPOCH)
                .expect("stored");
        }
        let log = fs::metadata(temp.path().join("vapor.sqlite-wal")).expect("the log");
        assert!(log.len() > 6_000_000, "{} bytes", log.len());
    }

    /// Nothing moves into the database, so nothing waits for the disk, and the
    /// next start has every row.
    #[test]
    fn a_process_that_ends_leaves_the_log_and_the_next_start_reads_it() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("vapor.sqlite");
        let mut daemon = DurableStateDb::open(&path).expect("open");
        daemon
            .set_state("key", "in the log", SystemTime::UNIX_EPOCH)
            .expect("stored");
        let before = fs::read(&path).expect("the database");
        daemon.leave();
        assert!(
            fs::read(&path).expect("the database") == before,
            "the end moved the log into the database"
        );
        let next = DurableStateDb::open(&path).expect("the next start");
        assert_eq!(stored_value(&next, "key").as_deref(), Some("in the log"));
    }

    #[test]
    fn a_read_only_open_of_a_log_with_no_content_leaves_what_a_plain_close_leaves() {
        fn current(path: &Path) {
            let mut database = DurableStateDb::open(path).expect("made");
            database
                .set_state("key", "value", SystemTime::UNIX_EPOCH)
                .expect("stored");
        }
        fn no_schema(path: &Path) {
            let mut connection = Connection::open(path).expect("open");
            configure_connection(&mut connection).expect("configure");
        }
        let temp = TempDir::new().expect("temp dir");
        let made = |name: String, make: fn(&Path)| {
            let folder = temp.path().join(name);
            fs::create_dir(&folder).expect("folder");
            let path = folder.join("vapor.sqlite");
            make(&path);
            // No log on disk, as a plain close leaves it on some builds.
            for log in ["vapor.sqlite-wal", "vapor.sqlite-shm"] {
                let log = folder.join(log);
                if log.exists() {
                    fs::remove_file(&log).expect("remove");
                }
            }
            path
        };
        let kinds = [
            ("current", current as fn(&Path), Ok(true)),
            (
                "another-version",
                a_database_of_schema_version_99 as fn(&Path),
                Err(()),
            ),
            ("no-schema", no_schema as fn(&Path), Ok(false)),
        ];
        for (kind, make, answer) in kinds {
            let read = made(format!("{kind}-read"), make);
            let plain = made(format!("{kind}-plain"), make);
            let bytes = fs::read(&read).expect("bytes");

            let opened = DurableStateDb::open_read_only(&read);
            assert_eq!(
                opened.as_ref().map(Option::is_some).map_err(|_| ()),
                answer,
                "{kind}"
            );
            drop(opened);
            let writer = Connection::open(&plain).expect("open");
            writer
                .query_row("SELECT count(*) FROM sqlite_master", [], |row| {
                    row.get::<_, i64>(0)
                })
                .expect("read");
            drop(writer);

            assert_eq!(
                file_names(read.parent().expect("folder")),
                file_names(plain.parent().expect("folder")),
                "{kind}"
            );
            assert!(
                fs::read(&read).expect("bytes") == bytes,
                "{kind}: the database changed"
            );
        }
    }

    #[test]
    fn a_read_only_open_does_not_read_while_a_journal_waits_to_take_a_write_back() {
        let temp = TempDir::new().expect("temp dir");
        let written = temp.path().join("written");
        fs::create_dir(&written).expect("folder");

        // A write in the rollback journal mode that stopped in the middle:
        // its pages are in the database, and the journal holds what they
        // were.
        let writer = Connection::open(written.join("vapor.sqlite")).expect("open");
        writer
            .execute_batch(
                "PRAGMA journal_mode = DELETE;
                 CREATE TABLE t (value TEXT);
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 500)
                 INSERT INTO t SELECT 'row ' || i FROM n;
                 BEGIN;
                 UPDATE t SET value = 'changed';",
            )
            .expect("write");
        writer.cache_flush().expect("pages in the database");
        // A copy can drop the locks of the writer, which is not used again.
        let stopped = temp.path().join("stopped");
        fs::create_dir(&stopped).expect("folder");
        for name in ["vapor.sqlite", "vapor.sqlite-journal"] {
            let bytes = fs::read(written.join(name)).expect("read");
            fs::write(stopped.join(name), bytes).expect("copy");
        }
        drop(writer);

        let path = stopped.join("vapor.sqlite");
        let bytes = fs::read(&path).expect("bytes");
        let error = DurableStateDb::open_read_only(&path).expect_err("not read");
        assert!(matches!(error, StateDbError::UnfinishedWrite), "{error}");
        assert!(
            fs::read(&path).expect("bytes") == bytes,
            "the journal was replayed"
        );
        assert_eq!(
            file_names(&stopped),
            names(&["vapor.sqlite", "vapor.sqlite-journal"])
        );
    }

    #[test]
    fn a_plain_open_refuses_a_database_of_another_schema_version() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state").join("vapor.sqlite");
        fs::create_dir_all(temp_dir.path().join("state")).expect("create parent directory");
        a_database_of_schema_version_99(&database_path);

        let error = DurableStateDb::open(&database_path).expect_err("schema mismatch should fail");
        assert!(matches!(
            error,
            StateDbError::SchemaVersionMismatch {
                found: 99,
                expected: CURRENT_SCHEMA_VERSION
            }
        ));
    }

    #[test]
    fn a_decision_takes_one_answer_and_waits_to_be_applied() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let path = PathBuf::from("/tmp/vapor-root/notes");
        let decision = db
            .create_decision(
                "type-mismatch",
                DecisionScope::Path,
                Some(&path),
                "A file here is a folder in the cloud. Which one stays?",
                &[
                    DecisionOption {
                        key: "keep-both".into(),
                        label: "Keep both".into(),
                    },
                    DecisionOption {
                        key: "prefer-local".into(),
                        label: "Keep the file".into(),
                    },
                ],
                &serde_json::json!({ "local": "file", "cloud": "folder" }),
                timestamp_ms(1),
            )
            .expect("decision");

        let open = db
            .open_decision("type-mismatch", Some(&path))
            .expect("open")
            .expect("exists");
        assert_eq!(open.id, decision);
        assert!(
            db.resolved_unapplied_decisions()
                .expect("unapplied")
                .is_empty()
        );

        // A wrong option is refused; a right one records the answer.
        assert!(
            db.resolve_decision(decision, "maybe", timestamp_ms(200))
                .is_err()
        );
        let resolved = db
            .resolve_decision(decision, "keep-both", timestamp_ms(200))
            .expect("resolve");
        assert_eq!(resolved.choice.as_deref(), Some("keep-both"));
        assert!(
            db.resolve_decision(decision, "prefer-local", timestamp_ms(201))
                .is_err()
        );
        assert_eq!(
            db.resolved_unapplied_decisions().expect("unapplied").len(),
            1
        );
        assert_eq!(db.decisions_tally().expect("count").open, 0);

        db.mark_decision_applied(decision, timestamp_ms(300))
            .expect("applied");
        assert!(
            db.resolved_unapplied_decisions()
                .expect("unapplied")
                .is_empty()
        );
    }

    /// A surface reads the list of questions again when the revision
    /// moved, so every write that changes a question moves it, in the
    /// same write, and a write that changes none does not.
    #[test]
    fn every_change_of_a_question_moves_the_revision_of_the_questions() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut db = DurableStateDb::open(temp_dir.path().join("vapor.sqlite")).expect("open");
        assert_eq!(
            db.decisions_tally().expect("tally"),
            DecisionsTally {
                open: 0,
                revision: 0
            },
            "a profile with no question"
        );

        let options = ["a.txt", "b.txt"].map(|key| DecisionOption {
            key: key.to_string(),
            label: format!("Keep {key}"),
        });
        let evidence = serde_json::json!({ "files": 2 });
        let ask = |db: &mut DurableStateDb, kind: &str, path: &str, at: u64| {
            db.create_decision(
                kind,
                DecisionScope::Path,
                Some(Path::new(path)),
                "Which one stays?",
                &options,
                &evidence,
                timestamp_ms(at),
            )
            .expect("question")
        };
        fn step(db: &DurableStateDb, open: u64, last: &mut u64, write: &str) {
            let tally = db.decisions_tally().expect("tally");
            assert_eq!(tally.open, open, "{write}");
            assert!(
                tally.revision > *last,
                "{write} moves the revision: {tally:?}"
            );
            *last = tally.revision;
        }
        let mut last = 0;

        // The writes come at one time: the revision moves all the same.
        let first = ask(&mut db, "conflict", "/r/a.txt", 1_000);
        step(&db, 1, &mut last, "a question that comes");
        assert_eq!(last, 1_000, "the time of the first change");
        let second = ask(&mut db, "conflict", "/r/b.txt", 1_000);
        step(&db, 2, &mut last, "another question");
        assert!(
            db.update_open_decision(
                first,
                "Which one?",
                &options,
                &evidence,
                timestamp_ms(1_000)
            )
            .expect("rewrite")
        );
        step(&db, 2, &mut last, "a question that gets other words");
        db.resolve_decision(first, "a.txt", timestamp_ms(1_000))
            .expect("answer");
        step(&db, 1, &mut last, "an answer");
        db.reopen_decision(first, timestamp_ms(1_000))
            .expect("reopen");
        step(&db, 2, &mut last, "a question that opens again");
        // A clock that went back moves it too.
        let seen = db.decision(first).expect("read").expect("question");
        db.answer_question(&seen, "b.txt", None, timestamp_ms(10))
            .expect("answer");
        step(
            &db,
            1,
            &mut last,
            "an answer through the question that the user read",
        );
        db.mark_decision_applied(first, timestamp_ms(2_000))
            .expect("applied");
        step(&db, 1, &mut last, "an answer that is applied");
        assert_eq!(last, 2_000, "a later time is the value");
        db.withdraw_decision(second, timestamp_ms(2_000))
            .expect("withdraw");
        step(&db, 0, &mut last, "a question that is withdrawn");
        ask(&mut db, "conflict", "/r/c.txt", 2_000);
        step(&db, 1, &mut last, "a question");
        assert_eq!(
            db.withdraw_path_questions(timestamp_ms(2_000))
                .expect("withdraw"),
            1
        );
        step(&db, 0, &mut last, "the questions about paths, withdrawn");
        ask(&mut db, "name-cannot-sync", "/r/d.txt", 2_000);
        step(&db, 1, &mut last, "a question");
        assert_eq!(
            db.withdraw_questions_of_kind("name-cannot-sync", timestamp_ms(2_000))
                .expect("withdraw"),
            1
        );
        step(&db, 0, &mut last, "the questions of a kind, withdrawn");

        // A write that changes no question moves nothing.
        let unchanged = db.decisions_tally().expect("tally");
        assert!(
            !db.update_open_decision(first, "Which?", &options, &evidence, timestamp_ms(3_000))
                .expect("rewrite")
        );
        db.reopen_decision(first, timestamp_ms(3_000))
            .expect("an applied answer stays");
        db.withdraw_decision(second, timestamp_ms(3_000))
            .expect("withdraw");
        db.withdraw_path_questions(timestamp_ms(3_000))
            .expect("withdraw");
        assert!(
            db.resolve_decision(second, "a.txt", timestamp_ms(3_000))
                .is_err()
        );
        assert_eq!(db.decisions_tally().expect("tally"), unchanged);

        // The step is a part of the write: when it fails, the question
        // does not come either.
        let mut fresh = DurableStateDb::open(temp_dir.path().join("other.sqlite")).expect("open");
        fresh.fail_writes(
            "INSERT",
            "state_entries",
            &format!("NEW.key = '{}'", constants::state::DECISIONS_REVISION_KEY),
        );
        assert!(
            fresh
                .create_decision(
                    "conflict",
                    DecisionScope::Path,
                    Some(Path::new("/r/a.txt")),
                    "Which one stays?",
                    &options,
                    &evidence,
                    timestamp_ms(4_000),
                )
                .is_err()
        );
        assert_eq!(
            fresh.decisions_tally().expect("tally"),
            DecisionsTally::default()
        );

        // A database that replaces one that was set aside starts at the
        // time of its first question, above every value of the old one.
        let mut replacement =
            DurableStateDb::open(temp_dir.path().join("replaced.sqlite")).expect("open");
        ask(&mut replacement, "conflict", "/r/a.txt", 4_000);
        let tally = replacement.decisions_tally().expect("tally");
        assert_eq!(tally.open, 1);
        assert!(
            tally.revision > unchanged.revision,
            "{tally:?} after {unchanged:?}"
        );

        // A first question at the start of the clock still moves it
        // above "no question yet".
        let mut at_the_start =
            DurableStateDb::open(temp_dir.path().join("start.sqlite")).expect("open");
        ask(&mut at_the_start, "conflict", "/r/a.txt", 0);
        assert_eq!(
            at_the_start.decisions_tally().expect("tally"),
            DecisionsTally {
                open: 1,
                revision: 1
            }
        );
    }

    /// The daemon rewrites an open question in place, under its number.
    #[test]
    fn an_answer_to_a_question_that_was_rewritten_after_the_read_is_refused() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut db = DurableStateDb::open(temp_dir.path().join("vapor.sqlite")).expect("open");
        let options = ["a.txt", "b.txt"].map(|key| DecisionOption {
            key: key.to_string(),
            label: format!("Keep {key}"),
        });
        let versions = |size: u64| serde_json::json!({ "versions": [{ "sizeBytes": size }] });
        let id = db
            .create_decision(
                "conflict",
                DecisionScope::Path,
                Some(Path::new("/r/a.txt")),
                "Which one stays?",
                &options,
                &versions(1),
                timestamp_ms(1),
            )
            .expect("question");
        let seen = db.decision(id).expect("read").expect("question");
        for (question, options, evidence) in [
            ("Which one stays?", &options[..], versions(2)),
            ("Which one stays?", &options[..1], versions(1)),
            ("Which one?", &options[..], versions(1)),
        ] {
            assert!(
                db.update_open_decision(id, question, options, &evidence, timestamp_ms(2))
                    .expect("rewrite")
            );
            assert!(matches!(
                db.answer_question(&seen, "a.txt", None, timestamp_ms(2)),
                Err(StateDbError::QuestionChanged(changed)) if changed == id
            ));
            assert!(db.decision(id).expect("read").expect("question").is_open());
        }

        let seen = db.decision(id).expect("read").expect("question");
        let answered = db.answer_question(&seen, "b.txt", Some(Loss::Trash), timestamp_ms(3));
        assert_eq!(answered.expect("answer").choice.as_deref(), Some("b.txt"));
        assert!(matches!(
            db.answer_question(&seen, "a.txt", Some(Loss::None), timestamp_ms(4)),
            Err(StateDbError::QuestionClosed(_))
        ));

        // The answer came first: the daemon rewrites nothing.
        assert!(
            !db.update_open_decision(id, "Which one?", &options, &versions(3), timestamp_ms(4))
                .expect("rewrite")
        );
        assert_eq!(
            db.decision(id).expect("read").expect("question").evidence,
            versions(1)
        );

        // What the user accepted goes with the answer.
        assert_eq!(db.accepted_loss(id).expect("read"), Some(Loss::Trash));
        db.reopen_decision(id, timestamp_ms(5)).expect("reopen");
        assert_eq!(db.accepted_loss(id).expect("read"), None);
        db.answer_question(&seen, "b.txt", Some(Loss::None), timestamp_ms(5))
            .expect("answer");
        db.mark_decision_applied(id, timestamp_ms(6))
            .expect("applied");
        assert_eq!(db.accepted_loss(id).expect("read"), None);
    }

    #[test]
    fn what_an_answer_may_lose_goes_when_its_question_is_withdrawn() {
        type Withdraw = fn(&mut DurableStateDb) -> Result<usize, StateDbError>;
        let withdrawals: [Withdraw; 2] = [
            |db| db.withdraw_path_questions(timestamp_ms(3)),
            |db| db.withdraw_questions_of_kind("type-mismatch", timestamp_ms(3)),
        ];
        for withdraw in withdrawals {
            let temp_dir = TempDir::new().expect("temp dir");
            let mut db = DurableStateDb::open(temp_dir.path().join("vapor.sqlite")).expect("open");
            let option = DecisionOption {
                key: "remove".to_string(),
                label: "Remove it".to_string(),
            };
            // The second one is not withdrawn, and its answer waits on.
            let [gone, waits] = [
                ("type-mismatch", DecisionScope::Path),
                ("root-replaced", DecisionScope::Profile),
            ]
            .map(|(kind, scope)| {
                let path = Path::new("/r").join(kind);
                let evidence = serde_json::Value::Null;
                let options = std::slice::from_ref(&option);
                let asked_at = timestamp_ms(1);
                let id = db
                    .create_decision(kind, scope, Some(&path), "?", options, &evidence, asked_at)
                    .expect("question");
                let seen = db.decision(id).expect("read").expect("question");
                db.answer_question(&seen, "remove", Some(Loss::Trash), timestamp_ms(2))
                    .expect("answer");
                id
            });
            assert_eq!(withdraw(&mut db).expect("withdraw"), 1);
            assert_eq!(db.accepted_loss(gone).expect("read"), None);
            assert_eq!(db.accepted_loss(waits).expect("read"), Some(Loss::Trash));
        }
    }

    #[test]
    fn name_aliases_and_aliased_downloads_round_trip() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let local = PathBuf::from("/tmp/vapor-root/readme~conflict-x.md");
        db.record_name_alias("readme.md", &local, "hash-1", timestamp_ms(0))
            .expect("alias");
        assert_eq!(
            db.name_alias("readme.md").expect("alias"),
            Some((local.clone(), "hash-1".to_string()))
        );
        let id = db
            .enqueue_download_from(&local, "readme.md", timestamp_ms(1))
            .expect("enqueue");
        let leased = db
            .lease_next_ready(timestamp_ms(2))
            .expect("lease")
            .expect("row");
        assert_eq!(leased.id, id);
        assert_eq!(leased.kind, PendingIntentKind::Download);
        assert_eq!(leased.remote_path.as_deref(), Some("readme.md"));
        db.remove_name_alias("readme.md").expect("remove");
        assert_eq!(db.name_alias("readme.md").expect("alias"), None);

        // A folder that changes its spelling takes the aliases of its
        // files with it, on both sides.
        let inside = PathBuf::from("/tmp/vapor-root/Folder/readme~conflict-x.md");
        db.record_name_alias("Folder/Readme.md", &inside, "hash-2", timestamp_ms(3))
            .expect("alias");
        let other = PathBuf::from("/tmp/vapor-root/Folders/a~conflict-x.md");
        db.record_name_alias("Folders/A.md", &other, "hash-3", timestamp_ms(3))
            .expect("alias");
        let moved = db
            .rekey_name_aliases_under(
                Path::new("/tmp/vapor-root/Folder"),
                Path::new("/tmp/vapor-root/FOLDER"),
                "Folder",
                "FOLDER",
            )
            .expect("rekey");
        assert_eq!(moved, 1, "only the aliases under the folder move");
        assert_eq!(
            db.alias_remote_for_local(Path::new("/tmp/vapor-root/FOLDER/readme~conflict-x.md"))
                .expect("alias"),
            Some("FOLDER/Readme.md".to_string())
        );
        assert_eq!(
            db.alias_remote_for_local(&other).expect("alias"),
            Some("Folders/A.md".to_string())
        );
    }

    #[test]
    fn reconcile_backlog_leases_after_fresh_edits_even_when_enqueued_first() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut state_db = DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite"))
            .expect("open durable state db");
        // A reconcile walk floods the queue first...
        let backlog: Vec<_> = (0..3)
            .map(|index| {
                (
                    PathBuf::from(format!("/tmp/vapor-root/backlog-{index}.bin")),
                    PendingIntentKind::Download,
                    timestamp_ms(100),
                )
            })
            .collect();
        state_db
            .enqueue_intents_coalesced(&backlog, crate::safeguards::IntentSource::ReconcileBacklog)
            .expect("enqueue backlog");
        // ...then the user edits a file (later timestamp AND later id).
        state_db
            .enqueue_intents_coalesced(
                &[(
                    PathBuf::from("/tmp/vapor-root/fresh-edit.rs"),
                    PendingIntentKind::Upload,
                    timestamp_ms(500),
                )],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("enqueue fresh");

        let first = state_db
            .lease_next_ready(timestamp_ms(1_000))
            .expect("lease")
            .expect("row leased");
        assert_eq!(
            first.path,
            PathBuf::from("/tmp/vapor-root/fresh-edit.rs"),
            "the fresh edit must lease ahead of the earlier reconcile backlog"
        );
    }

    #[test]
    fn fresh_enqueue_promotes_an_existing_backlog_row_out_of_the_backlog_class() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut state_db = DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite"))
            .expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/shared.rs");
        state_db
            .enqueue_intents_coalesced(
                &[(path.clone(), PendingIntentKind::Upload, timestamp_ms(100))],
                crate::safeguards::IntentSource::ReconcileBacklog,
            )
            .expect("enqueue backlog row");
        // The user edits the same path: the coalesced row must adopt the
        // fresh rank instead of inheriting backlog starvation.
        let inserted = state_db
            .enqueue_intents_coalesced(
                &[(path.clone(), PendingIntentKind::Upload, timestamp_ms(200))],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("coalesce fresh");
        assert_eq!(inserted, 0, "the fresh enqueue coalesces, not duplicates");

        let leased = state_db
            .lease_next_ready(timestamp_ms(1_000))
            .expect("lease")
            .expect("row leased");
        assert_eq!(leased.path, path);
        assert!(
            leased.priority_rank < crate::safeguards::BACKLOG_INTENT_PRIORITY_RANK,
            "coalescing with fresh work must promote the row's rank"
        );
    }

    #[test]
    fn renew_leases_prevents_the_stale_sweep_from_reclaiming_live_work() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/big.bin");
        database
            .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(0))
            .expect("enqueue");
        let leased = database
            .lease_next_ready(timestamp_ms(0))
            .expect("lease")
            .expect("leased record");

        let lease_timeout = constants::engine::LEASE_TIMEOUT_MILLIS;
        // Renew the lease just before the timeout would elapse.
        database
            .renew_leases(&[leased.id], timestamp_ms(lease_timeout))
            .expect("renew");
        // A sweep at timeout + 2s must NOT reclaim it: renewed_at + timeout
        // is still in the future.
        let recovered = database
            .recover_stale_leases(timestamp_ms(lease_timeout + 2_000))
            .expect("sweep");
        assert_eq!(recovered, 0, "renewed lease must not be reclaimed");

        // A much later sweep with no further renewal does reclaim it, and
        // keeps the retry history (attempt_count unchanged).
        let recovered = database
            .recover_stale_leases(timestamp_ms(lease_timeout * 3))
            .expect("late sweep");
        assert_eq!(recovered, 1);
        let requeued = database
            .intent_record(leased.id)
            .expect("record")
            .expect("still present");
        assert_eq!(requeued.attempt_count, leased.attempt_count);
    }

    #[test]
    fn prune_failed_intents_drops_rows_past_the_retention_window() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");

        let path = PathBuf::from("/tmp/vapor-root/old.txt");
        database
            .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(0))
            .expect("enqueue");
        let leased = database
            .lease_next_ready(timestamp_ms(0))
            .expect("lease")
            .expect("leased");
        database
            .finalize_leased_failure(
                leased.id,
                RetryFailureKind::Permanent,
                "boom",
                timestamp_ms(0),
            )
            .expect("finalize");
        assert_eq!(database.failed_depth().expect("failed depth"), 1);

        let retention = constants::state::FAILED_INTENT_RETENTION_MILLIS;
        let pruned = database
            .prune_failed_intents(timestamp_ms(retention + 1))
            .expect("prune");
        assert_eq!(pruned, 1);
        assert_eq!(database.failed_depth().expect("failed depth"), 0);
    }

    /// Queues an intent of `path`, leases it, and fails it for good at
    /// `at_ms`.
    fn fail_for_good(
        database: &mut DurableStateDb,
        path: &Path,
        kind: PendingIntentKind,
        at_ms: u64,
    ) -> i64 {
        database
            .enqueue_intent(path, kind, timestamp_ms(at_ms))
            .expect("enqueue");
        let leased = database
            .lease_next_ready(timestamp_ms(at_ms))
            .expect("lease")
            .expect("leased");
        database
            .finalize_leased_failure(
                leased.id,
                RetryFailureKind::Permanent,
                "refused",
                timestamp_ms(at_ms),
            )
            .expect("finalize");
        leased.id
    }

    #[test]
    fn a_failure_ends_when_a_file_syncs_at_its_path_alone() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let repaired = PathBuf::from("/tmp/vapor-root/repaired.txt");
        let other = PathBuf::from("/tmp/vapor-root/other.txt");
        fail_for_good(&mut database, &repaired, PendingIntentKind::Upload, 100);
        let still_failed = fail_for_good(&mut database, &other, PendingIntentKind::Upload, 100);

        // A new try of the path waits, then runs: the failure stays.
        database
            .enqueue_intent(&repaired, PendingIntentKind::Upload, timestamp_ms(200))
            .expect("enqueue");
        assert_eq!(database.failed_depth().expect("failed"), 2);
        let leased = database
            .lease_next_ready(timestamp_ms(200))
            .expect("lease")
            .expect("leased");
        assert_eq!(database.failed_depth().expect("failed"), 2);

        // An intent that ends proves nothing: it can end with no work.
        assert!(database.complete_leased(leased.id).expect("complete"));
        assert_eq!(database.failed_depth().expect("failed"), 2);

        assert_eq!(
            database
                .end_failures_at(&[repaired.as_path()])
                .expect("end"),
            1
        );
        assert_eq!(database.failed_depth().expect("failed"), 1);
        assert!(
            database
                .failed_record(still_failed)
                .expect("read")
                .is_some(),
            "the failure of another path stays"
        );
    }

    #[test]
    fn a_path_that_fails_again_keeps_one_failure_the_newest() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let path = PathBuf::from("/tmp/vapor-root/refused.txt");
        fail_for_good(&mut database, &path, PendingIntentKind::Upload, 100);
        let newest = fail_for_good(&mut database, &path, PendingIntentKind::Download, 300);

        assert_eq!(database.failed_depth().expect("failed"), 1);
        let kept = database
            .failed_record(newest)
            .expect("read")
            .expect("the newest failure stays");
        assert_eq!(kept.failed_at, timestamp_ms(300));
        assert_eq!(kept.kind, PendingIntentKind::Download);
    }

    #[test]
    fn a_scan_may_end_the_failures_it_found_nothing_to_do_for() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut database =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let root = PathBuf::from("/tmp/vapor-root");
        let settled = root.join("settled.txt");
        let queued_again = root.join("queued-again.txt");
        let renamed = root.join("renamed.txt");
        let during_the_scan = root.join("during.txt");
        let under_a_queued_folder = root.join("waits").join("x.txt");
        let settled_id = fail_for_good(&mut database, &settled, PendingIntentKind::Upload, 100);
        fail_for_good(&mut database, &queued_again, PendingIntentKind::Upload, 100);
        fail_for_good(&mut database, &renamed, PendingIntentKind::Rename, 100);
        fail_for_good(
            &mut database,
            &under_a_queued_folder,
            PendingIntentKind::Upload,
            100,
        );
        // The scan begins. A path fails while it runs; the scan queues
        // a new try of another, a walk of the folder of a third, and
        // finds the cloud still owed the move of a fourth.
        let began = timestamp_ms(1_000);
        fail_for_good(
            &mut database,
            &during_the_scan,
            PendingIntentKind::Upload,
            2_000,
        );
        database
            .enqueue_intent(&queued_again, PendingIntentKind::Upload, began)
            .expect("enqueue");
        database
            .enqueue_intent(
                &root.join("waits"),
                PendingIntentKind::ReconcileSubtree,
                began,
            )
            .expect("enqueue");
        database
            .record_name_carry(
                &NameCarry {
                    new: renamed.clone(),
                    rows_at: root.join("before.txt"),
                    cloud_at: root.join("before.txt"),
                },
                began,
            )
            .expect("carry");

        let over = database
            .failures_a_scan_may_end(&root, began)
            .expect("read");
        assert_eq!(over, vec![(settled_id, settled)]);
        assert_eq!(database.end_failures(&[settled_id]).expect("end"), 1);
        assert_eq!(database.failed_depth().expect("failed"), 4);
    }

    #[test]
    fn corrupt_database_is_quarantined_and_replaced_with_a_fresh_one() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        fs::create_dir_all(database_path.parent().unwrap()).expect("parent");
        fs::write(&database_path, b"this is not a sqlite database").expect("seed garbage");

        let mut recovered =
            DurableStateDb::open_with_corruption_recovery(&database_path, timestamp_ms(1_000))
                .expect("corruption must recover, not crash-loop");
        // The fresh database is fully usable.
        recovered
            .enqueue_intent(
                &PathBuf::from("/tmp/vapor-root/after-recovery.txt"),
                PendingIntentKind::Upload,
                timestamp_ms(2_000),
            )
            .expect("fresh database accepts intents");
        // The corrupt payload is preserved for inspection.
        let quarantined: Vec<_> = fs::read_dir(database_path.parent().unwrap())
            .expect("read state dir")
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains("sqlite.corrupt-")
            })
            .collect();
        assert_eq!(quarantined.len(), 1, "corrupt file must be quarantined");
    }

    #[test]
    fn the_daemon_sets_a_database_of_another_schema_version_aside_and_starts_fresh() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        if let Some(parent) = database_path.parent() {
            fs::create_dir_all(parent).expect("create parent directory");
        }
        let mut connection = Connection::open(&database_path).expect("open sqlite connection");
        configure_connection(&mut connection).expect("configure connection");
        connection
            .execute_batch(
                "CREATE TABLE schema_meta (
                     singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                     schema_version INTEGER NOT NULL CHECK(schema_version > 0)
                 );
                 INSERT INTO schema_meta (singleton, schema_version) VALUES (1, 6);",
            )
            .expect("seed an older schema");
        drop(connection);

        let fresh =
            DurableStateDb::open_with_corruption_recovery(&database_path, timestamp_ms(1_000))
                .expect("another schema version must not stop the daemon");
        assert_eq!(
            fresh.schema_version().expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(fresh.queue_depth().expect("depth"), 0);
        assert!(
            database_path
                .with_extension("sqlite.schema-v6-1000")
                .exists(),
            "the old database stays next to the new one"
        );
    }

    /// The look at the database moves the log into it before the log goes.
    #[test]
    fn a_database_that_goes_aside_has_the_last_rows_of_its_log() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("vapor.sqlite");
        let mut newer = DurableStateDb::open(&path).expect("open");
        newer
            .connection
            .execute_batch(
                "PRAGMA wal_checkpoint(TRUNCATE); UPDATE schema_meta SET schema_version = 99;",
            )
            .expect("a newer version");
        newer
            .set_state("last", "in the log", timestamp_ms(1))
            .expect("stored");
        newer.leave();
        assert!(!log_is_empty(&path));

        let fresh = DurableStateDb::open_with_corruption_recovery(&path, timestamp_ms(1_000))
            .expect("a new database");
        assert_eq!(fresh.state("last").expect("read"), None);
        let value: String = Connection::open(path.with_extension("sqlite.schema-v99-1000"))
            .expect("the database that went aside")
            .query_row(
                "SELECT value FROM state_entries WHERE key = 'last'",
                [],
                |row| row.get(0),
            )
            .expect("its last row");
        assert_eq!(value, "in the log");
    }

    #[test]
    fn databases_set_aside_are_removed_after_the_retention_window() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        fs::create_dir_all(database_path.parent().unwrap()).expect("parent");
        let old = database_path.with_extension("sqlite.corrupt-1000");
        let recent_ms = QUARANTINE_RETENTION.as_millis() as u64;
        let recent = database_path.with_extension(format!("sqlite.schema-v6-{recent_ms}"));
        fs::write(&old, b"old").expect("seed");
        fs::write(&recent, b"recent").expect("seed");

        DurableStateDb::open_with_corruption_recovery(
            &database_path,
            timestamp_ms(recent_ms + 2_000),
        )
        .expect("open");
        assert!(!old.exists(), "past the window");
        assert!(recent.exists(), "inside the window");
    }

    #[test]
    fn a_damaged_page_is_found_at_the_daemon_open() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        {
            let mut database = DurableStateDb::open(&database_path).expect("open");
            for index in 0..400 {
                database
                    .enqueue_intent(
                        &PathBuf::from(format!("/tmp/vapor-root/file-{index}.txt")),
                        PendingIntentKind::Upload,
                        timestamp_ms(1),
                    )
                    .expect("enqueue");
            }
            database
                .connection
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .expect("checkpoint");
        }
        // Overwrite a page in the middle of the file: the header stays
        // valid, so the open itself succeeds.
        let mut bytes = fs::read(&database_path).expect("read");
        assert!(bytes.len() > 4096 * 4, "the file has pages to damage");
        let middle = (bytes.len() / 4096 / 2) * 4096;
        for byte in &mut bytes[middle..middle + 4096] {
            *byte = 0xA5;
        }
        fs::write(&database_path, &bytes).expect("damage");

        let fresh =
            DurableStateDb::open_with_corruption_recovery(&database_path, timestamp_ms(5_000))
                .expect("a damaged database is replaced");
        assert_eq!(fresh.queue_depth().expect("depth"), 0);
        assert!(database_path.with_extension("sqlite.corrupt-5000").exists());
    }

    #[test]
    fn oversized_attempt_count_in_local_state_is_rejected() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");
        let queued = database
            .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(100))
            .expect("enqueue upload intent");
        drop(database);

        let mut connection = Connection::open(&database_path).expect("open sqlite connection");
        configure_connection(&mut connection).expect("configure connection");
        connection
            .execute(
                "UPDATE queue_intents SET attempt_count = ? WHERE id = ?",
                params![
                    i64::from(constants::state::MAX_ATTEMPT_COUNT) + 1,
                    queued.id
                ],
            )
            .expect("tamper attempt count");
        drop(connection);

        let reopened = DurableStateDb::open(&database_path).expect("reopen durable state db");
        let error = reopened
            .intent_record(queued.id)
            .expect_err("oversized attempt count should fail");
        assert!(matches!(error, StateDbError::InvalidAttemptCount(_)));
    }

    #[test]
    fn a_wait_of_the_planner_counts_apart_from_the_failed_tries() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/project/folder");
        let queued = database
            .enqueue_intent(&path, PendingIntentKind::Delete, timestamp_ms(100))
            .expect("enqueue");

        for look in 0..6u64 {
            let leased = database
                .lease_next_ready(timestamp_ms(200 + look))
                .expect("lease")
                .expect("the intent is due");
            assert_eq!(leased.wait_count, look as u32);
            database
                .defer_leased(
                    leased.id,
                    timestamp_ms(200 + look),
                    "waiting for the entries under a deleted folder to leave",
                )
                .expect("wait");
        }
        let waiting = database
            .intent_record(queued.id)
            .expect("read")
            .expect("row");
        assert_eq!(
            (waiting.attempt_count, waiting.wait_count, waiting.tries()),
            (0, 6, 6)
        );
        assert_eq!(
            database.blocked_depth().expect("blocked"),
            0,
            "a wait of some looks is work that goes on"
        );
        let long_after = 100 + constants::state::BLOCKED_AFTER_WAIT_SECONDS * 1_000;
        for (next_look, blocked) in [(long_after - 1, 0), (long_after, 1)] {
            let leased = database
                .lease_next_ready(timestamp_ms(long_after))
                .expect("lease")
                .expect("due");
            database
                .defer_leased(
                    leased.id,
                    timestamp_ms(next_look),
                    "waiting for the entries under a deleted folder to leave",
                )
                .expect("wait");
            assert_eq!(
                database.blocked_depth().expect("blocked"),
                blocked,
                "a wait that lasts is shown with its reason: {next_look}"
            );
        }

        // A failure after the waits is the first retry of the intent.
        database
            .lease_next_ready(timestamp_ms(long_after))
            .expect("lease")
            .expect("due");
        database
            .schedule_retry(
                queued.id,
                RetryFailureKind::Transient,
                "the cloud did not answer",
                timestamp_ms(long_after),
            )
            .expect("a retry is left")
            .expect("scheduled");
        let retried = database
            .intent_record(queued.id)
            .expect("read")
            .expect("row");
        assert_eq!((retried.attempt_count, retried.wait_count), (1, 8));
        drop(database);

        // A wait of days: more looks than any count holds. The row
        // still reads, so the queue of the profile can still be leased.
        let mut connection = Connection::open(&database_path).expect("open sqlite connection");
        configure_connection(&mut connection).expect("configure connection");
        connection
            .execute(
                "UPDATE queue_intents SET wait_count = ? WHERE id = ?",
                params![i64::from(u32::MAX) + 10, queued.id],
            )
            .expect("a long wait");
        drop(connection);
        let reopened = DurableStateDb::open(&database_path).expect("reopen");
        let long_wait = reopened
            .intent_record(queued.id)
            .expect("the row reads")
            .expect("row");
        assert_eq!(
            (long_wait.attempt_count, long_wait.wait_count),
            (1, u32::MAX)
        );
    }

    #[test]
    fn coalesced_enqueue_skips_paths_with_an_existing_pending_row() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");

        let inserted = database
            .enqueue_intents_coalesced(
                &[
                    (path.clone(), PendingIntentKind::Upload, timestamp_ms(100)),
                    (path.clone(), PendingIntentKind::Upload, timestamp_ms(200)),
                ],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("coalesced enqueue");
        assert_eq!(inserted, 1);
        assert_eq!(database.pending_depth().expect("pending depth"), 1);

        // A second batch for the same still-pending path coalesces too.
        let inserted = database
            .enqueue_intents_coalesced(
                &[(path.clone(), PendingIntentKind::Upload, timestamp_ms(300))],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("coalesced enqueue");
        assert_eq!(inserted, 0);

        // A different kind for the same path is separate work.
        let inserted = database
            .enqueue_intents_coalesced(
                &[(path.clone(), PendingIntentKind::Delete, timestamp_ms(400))],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("coalesced enqueue");
        assert_eq!(inserted, 1);
        assert_eq!(database.pending_depth().expect("pending depth"), 2);
    }

    #[test]
    fn a_pending_row_takes_the_approval_of_an_intent_that_joins_it() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/clash");
        let other = PathBuf::from("/tmp/vapor-root/other");
        let approved = |database: &DurableStateDb, path: &Path, kind: PendingIntentKind| {
            database
                .list_queue_intents(16)
                .expect("queue")
                .into_iter()
                .find(|intent| intent.path == path && intent.kind == kind)
                .expect("the row")
                .approved
        };
        let fresh = crate::safeguards::IntentSource::Fresh;

        // A deletion with no approval waits, and the answer joins it.
        database
            .enqueue_intents_coalesced(
                &[
                    (path.clone(), PendingIntentKind::Delete, timestamp_ms(100)),
                    (path.clone(), PendingIntentKind::Upload, timestamp_ms(100)),
                    (other.clone(), PendingIntentKind::Delete, timestamp_ms(100)),
                ],
                fresh,
            )
            .expect("work that waits");
        let inserted = database
            .enqueue_intents_coalesced_with(
                &[(path.clone(), PendingIntentKind::Delete, timestamp_ms(200))],
                fresh,
                Approval::Guards,
            )
            .expect("the answer");
        assert_eq!(inserted, 0, "the answer joins the row that waits");
        assert!(
            approved(&database, &path, PendingIntentKind::Delete),
            "the row carries the answer"
        );
        assert!(
            !approved(&database, &path, PendingIntentKind::Upload),
            "another kind at the path takes nothing"
        );
        assert!(
            !approved(&database, &other, PendingIntentKind::Delete),
            "another path takes nothing"
        );

        // Work with no approval takes nothing from it.
        database
            .enqueue_intents_coalesced(
                &[(path.clone(), PendingIntentKind::Delete, timestamp_ms(300))],
                fresh,
            )
            .expect("later work");
        assert!(
            approved(&database, &path, PendingIntentKind::Delete),
            "later work keeps the approval of the answer"
        );

        // A value of the column that this build does not write is a
        // plain approval: it lets an upload pass its gate, and a
        // deletion still needs its row.
        database
            .connection
            .execute(
                "UPDATE queue_intents SET approved = 2 WHERE path_text = ?",
                params![path_to_text(&other).expect("path")],
            )
            .expect("an approval of another value");
        assert!(approved(&database, &other, PendingIntentKind::Delete));
    }

    #[test]
    fn coalesced_enqueue_does_not_coalesce_against_leased_rows() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let path = PathBuf::from("/tmp/vapor-root/project/file.txt");

        database
            .enqueue_intent(&path, PendingIntentKind::Upload, timestamp_ms(100))
            .expect("enqueue upload intent");
        database
            .lease_next_ready(timestamp_ms(100))
            .expect("lease next ready")
            .expect("leased record");

        // The in-flight lease may have read stale content; the new change
        // must survive as its own pending row.
        let inserted = database
            .enqueue_intents_coalesced(
                &[(path.clone(), PendingIntentKind::Upload, timestamp_ms(200))],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("coalesced enqueue");
        assert_eq!(inserted, 1);
        assert_eq!(database.pending_depth().expect("pending depth"), 1);
        assert_eq!(database.leased_depth().expect("leased depth"), 1);
    }

    /// A row in work takes no request in, so one that comes meanwhile gets a row of
    /// its own. When the work ends with no result, the path has one row again, with the
    /// better place and what the user answered. It is due with the request, or ten seconds
    /// after a failed try. The tries stay, so a blocked file stays blocked until a try
    /// succeeds.
    #[test]
    fn a_row_that_waits_again_takes_in_what_was_asked_for_meanwhile() {
        use crate::safeguards::IntentSource::{Fresh, ReconcileBacklog};
        type End = fn(&mut DurableStateDb, i64);
        let ends: [(&str, End); 4] = [
            ("a failed try", |db, id| {
                db.schedule_retry(id, RetryFailureKind::Transient, "closed", timestamp_ms(300))
                    .expect("retry");
            }),
            ("a wait", |db, id| {
                let is_leased = db.defer_leased(id, timestamp_ms(90_000), "closed");
                assert!(is_leased.expect("wait"));
            }),
            ("no place", |db, id| {
                let is_leased = db.requeue_leased(id, timestamp_ms(90_000), Some("closed"));
                assert!(is_leased.expect("requeue"));
            }),
            ("a new start", |db, _| {
                db.recover_leased(timestamp_ms(300)).expect("recover");
            }),
        ];
        // The watcher asks for a file under a new name as a rename, and a scan asks for the
        // same file as an upload.
        let kinds = [
            [PendingIntentKind::Upload; 2],
            [PendingIntentKind::Rename, PendingIntentKind::Upload],
            [PendingIntentKind::Upload, PendingIntentKind::Rename],
            [PendingIntentKind::Download; 2],
            [PendingIntentKind::CompareContent; 2],
        ];
        let cases = ends
            .into_iter()
            .flat_map(|(end, act)| kinds.map(|kinds| (end, kinds, act)))
            .flat_map(|case| [Fresh, ReconcileBacklog].map(|source| (case, source)));
        for ((end, kinds, act), source) in cases {
            let name = format!("{end}, {kinds:?}, {source:?}");
            let temp_dir = TempDir::new().expect("temp dir");
            let mut db = DurableStateDb::open(temp_dir.path().join("vapor.sqlite")).expect("open");
            let ask = |db: &mut DurableStateDb, kind, at_ms, source, approval| {
                let row = (PathBuf::from("/watch/file.txt"), kind, timestamp_ms(at_ms));
                db.enqueue_intents_coalesced_with(&[row], source, approval)
                    .expect("ask")
            };
            ask(&mut db, kinds[0], 100, ReconcileBacklog, Approval::None);
            db.connection
                .execute(
                    "UPDATE queue_intents SET attempt_count = 6, last_error = 'closed'",
                    [],
                )
                .expect("six tries");
            let first = db.lease_next_ready(timestamp_ms(100)).expect("lease");
            let first = first.expect("a row");
            let asked = ask(&mut db, kinds[1], 200, source, Approval::Guards);
            assert_eq!(asked, 1, "{name}: a row of its own");

            act(&mut db, first.id);

            let rows = db.list_queue_intents(8).expect("rows");
            assert_eq!(rows.len(), 1, "{name}: {rows:?}");
            let row = &rows[0];
            assert_eq!((row.id, row.kind), (first.id, first.kind), "{name}");
            assert_eq!(row.enqueued_at, first.enqueued_at, "{name}");
            assert!(row.approved && !first.approved, "{name}");
            let is_new = source == Fresh;
            assert_eq!(row.priority_rank < first.priority_rank, is_new, "{name}");
            let (tries, due_ms) = match end {
                "a failed try" => ((7, 0), 10_300),
                "a wait" => ((6, 1), 200),
                _ => ((6, 0), 200),
            };
            assert_eq!((row.attempt_count, row.wait_count), tries, "{name}");
            assert_eq!(row.available_at, timestamp_ms(due_ms), "{name}: due");
            assert_eq!(db.blocked_depth().expect("blocked"), 1, "{name}");
            let count = db.queue_count(1, 1, timestamp_ms(300));
            let count = count.expect("count");
            assert_eq!((count.files, count.waiting), (1, 1), "{name}");
            let again = db.lease_next_ready(timestamp_ms(9_000_000)).expect("lease");
            assert_eq!(again.map(|row| row.id), Some(first.id), "{name}");
            assert!(db.complete_leased(first.id).expect("complete"));
            assert_eq!(db.queue_depth().expect("depth"), 0, "{name}");
        }
    }

    /// The provider refuses a try and names a time. A save during that try joins the row,
    /// and does not make the pause shorter.
    #[test]
    fn a_save_during_a_refused_try_ends_no_pause_of_the_provider() {
        let mut db = DurableStateDb::open_in_memory().expect("open");
        let row = |at_ms| {
            let path = PathBuf::from("/watch/file.txt");
            [(path, PendingIntentKind::Upload, timestamp_ms(at_ms))]
        };
        let fresh = crate::safeguards::IntentSource::Fresh;
        db.enqueue_intents_coalesced(&row(100), fresh)
            .expect("a save");
        let leased = db.lease_next_ready(timestamp_ms(100)).expect("lease");
        db.enqueue_intents_coalesced(&row(200), fresh)
            .expect("one more");
        let refused = RetryFailureKind::RateLimited {
            retry_after: Some(Duration::from_secs(600)),
        };
        let id = leased.expect("a row").id;
        db.schedule_retry(id, refused, "too many", timestamp_ms(300))
            .expect("retry");
        let rows = db.list_queue_intents(8).expect("rows");
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].available_at >= timestamp_ms(600_300), "{rows:?}");
    }

    /// The watcher reports a save that a program made with a rename as a rename. The file
    /// cannot be read, so the row waits with its tries. A scan asks for the same file as an
    /// upload, and joins the row: the file counts one time, and it stays blocked.
    #[test]
    fn a_scan_joins_the_row_that_waits_for_a_renamed_file() {
        use crate::safeguards::IntentSource::{Fresh, ReconcileBacklog};
        for [first, then] in [
            [PendingIntentKind::Rename, PendingIntentKind::Upload],
            [PendingIntentKind::Upload, PendingIntentKind::Rename],
        ] {
            let temp_dir = TempDir::new().expect("temp dir");
            let mut db = DurableStateDb::open(temp_dir.path().join("vapor.sqlite")).expect("open");
            let path = PathBuf::from("/watch/file.txt");
            let row = |kind, at_ms| [(path.clone(), kind, timestamp_ms(at_ms))];
            db.enqueue_intents_coalesced(&row(first, 100), Fresh)
                .expect("the save");
            db.connection
                .execute(
                    "UPDATE queue_intents SET attempt_count = 6, last_error = 'closed'",
                    [],
                )
                .expect("six tries");
            let added = db.enqueue_intents_coalesced(&row(then, 200), ReconcileBacklog);
            assert_eq!(added.expect("the scan"), 0, "{first:?}, {then:?}");
            assert_eq!(db.blocked_depth().expect("blocked"), 1);
            let rows = db.list_queue_intents(8).expect("rows");
            let rows: Vec<_> = rows.iter().map(|row| (row.kind, row.tries())).collect();
            assert_eq!(rows, [(first, 6)]);

            // The next try comes in an hour. A save with the other word is a change of the
            // file, so the row is due with it, but for ten seconds after a failed try. A row
            // that never failed waits for something else, which a save does not end.
            for (last_try, saved_ms, due_ms) in [
                (None, 5_000, 3_600_000),
                (Some(4_000), 5_000, 14_000),
                (Some(4_000), 20_000, 20_000),
            ] {
                db.connection
                    .execute(
                        "UPDATE queue_intents SET available_at_ms = 3600000, last_attempt_at_ms = ?",
                        params![last_try],
                    )
                    .expect("a long wait");
                let added = db.enqueue_intents_coalesced(&row(then, saved_ms), Fresh);
                assert_eq!(added.expect("the save"), 0);
                let rows = db.list_queue_intents(8).expect("rows");
                let due: Vec<_> = rows.iter().map(|row| row.available_at).collect();
                assert_eq!(due, [timestamp_ms(due_ms)], "{first:?}, {last_try:?}");
            }
        }
    }

    /// Rows that ask for something else stay apart: a scan, which can have looked at a
    /// folder before the change that the other scan is for, a removal, whose time says who
    /// asked for it and what synced after it, a removal next to an upload, and a file of
    /// another cloud path.
    #[test]
    fn a_row_that_waits_again_leaves_other_requests_alone() {
        use crate::safeguards::IntentSource::Fresh;
        let path = Path::new("/watch/thing");
        let at = timestamp_ms(200);
        type Ask = fn(&mut DurableStateDb, &Path, SystemTime);
        let removal_again: Ask = |db, path, at| {
            db.enqueue_intent(path, PendingIntentKind::Delete, at)
                .expect("one more removal");
        };
        let cloud_removal_again: Ask = |db, path, at| {
            db.enqueue_intent(path, PendingIntentKind::ApplyRemoteDelete, at)
                .expect("one more removal");
        };
        let others: [(&str, PendingIntentKind, Ask); 5] = [
            ("a removal", PendingIntentKind::Delete, removal_again),
            (
                "a removal in the cloud",
                PendingIntentKind::ApplyRemoteDelete,
                cloud_removal_again,
            ),
            (
                "a scan",
                PendingIntentKind::ReconcileSubtree,
                |db, path, at| {
                    let scan = (path.to_path_buf(), PendingIntentKind::ReconcileSubtree, at);
                    db.enqueue_intents_coalesced(&[scan], Fresh).expect("scan");
                },
            ),
            ("another kind", PendingIntentKind::Upload, |db, path, at| {
                let removal = (path.to_path_buf(), PendingIntentKind::Delete, at);
                db.enqueue_intents_coalesced(&[removal], Fresh)
                    .expect("removal");
            }),
            (
                "another cloud path",
                PendingIntentKind::Download,
                |db, path, at| {
                    db.enqueue_download_from(path, "Thing", at)
                        .expect("download");
                },
            ),
        ];
        for (name, kind, ask) in others {
            let temp_dir = TempDir::new().expect("temp dir");
            let mut db = DurableStateDb::open(temp_dir.path().join("vapor.sqlite")).expect("open");
            db.enqueue_intent(path, kind, timestamp_ms(100))
                .expect("the first row");
            let leased = db.lease_scan(at, None).expect("lease");
            let leased = leased.or_else(|| db.lease_next_ready(at).expect("lease"));
            ask(&mut db, path, at);
            let id = leased.expect("a row").id;
            assert!(
                db.defer_leased(id, timestamp_ms(300), "waits")
                    .expect("wait")
            );
            let rows = db.list_queue_intents(8).expect("rows");
            let mut times: Vec<_> = rows.iter().map(|row| row.enqueued_at).collect();
            times.sort();
            assert_eq!(times, [timestamp_ms(100), at], "{name}");
        }
    }

    /// The name of a conflict copy waits in the queue, in each state of its row and in each
    /// spelling that a disk can take for it. Another device, moment, number, or folder makes
    /// another name.
    #[test]
    fn work_at_the_name_of_a_copy_is_found_in_each_spelling() {
        let folder = Path::new("/watch/Docs");
        let of = |name: &str, end: &str| folder.join(format!("{name}~conflict-{end}"));
        const MOMENT: &str = "nas.local-1750000000000";
        for (waits, asked, is_one) in [
            (
                of("a", "nas.local-1750000000000.txt"),
                of("A", "nas.local-1750000000000.TXT"),
                true,
            ),
            (of("caf\u{e9}", MOMENT), of("cafe\u{301}", MOMENT), true),
            (
                of("a", "nas.local-1750000000000-2.txt"),
                of("A", "nas.local-1750000000000-2.txt"),
                true,
            ),
            (
                of("a", "nas.local-1750000000000-2.txt"),
                of("A", "nas.local-1750000000000.txt"),
                false,
            ),
            (of("a", MOMENT), of("a", "nas.other-1750000000000"), false),
            (of("a", MOMENT), of("a", "nas.local-1750000000001"), false),
            (of("a", MOMENT), of("b", MOMENT), false),
            (
                of("a", MOMENT),
                Path::new("/watch").join(format!("a~conflict-{MOMENT}")),
                false,
            ),
            (folder.join("a.txt"), folder.join("a.txt"), false),
        ] {
            let mut db = DurableStateDb::open_in_memory().expect("open");
            db.enqueue_intent(&waits, PendingIntentKind::Download, timestamp_ms(1))
                .expect("a download");
            let is_there = |db: &DurableStateDb| db.has_work_at_a_copy_name(&asked).expect("read");
            assert_eq!(is_there(&db), is_one, "{waits:?}, {asked:?}");
            let leased = db.lease_next_ready(timestamp_ms(1)).expect("lease");
            assert!(leased.is_some());
            assert_eq!(is_there(&db), is_one, "in work: {waits:?}, {asked:?}");
        }
    }

    #[test]
    fn in_run_stale_lease_sweep_recovers_only_stale_leases() {
        let temp_dir = TempDir::new().expect("temp dir");
        let database_path = temp_dir.path().join("state/vapor.sqlite");
        let mut database = DurableStateDb::open(&database_path).expect("open durable state db");
        let stale_path = PathBuf::from("/tmp/vapor-root/stale.txt");
        let fresh_path = PathBuf::from("/tmp/vapor-root/fresh.txt");

        database
            .enqueue_intent(&stale_path, PendingIntentKind::Upload, timestamp_ms(0))
            .expect("enqueue stale intent");
        database
            .lease_next_ready(timestamp_ms(0))
            .expect("lease stale")
            .expect("stale lease");

        let lease_timeout = constants::engine::LEASE_TIMEOUT_MILLIS;
        database
            .enqueue_intent(
                &fresh_path,
                PendingIntentKind::Upload,
                timestamp_ms(lease_timeout + 1_000),
            )
            .expect("enqueue fresh intent");
        database
            .lease_next_ready(timestamp_ms(lease_timeout + 1_000))
            .expect("lease fresh")
            .expect("fresh lease");

        // Both files were saved during their work. The row that comes back takes the new
        // request in, and the one in work does not.
        for path in [&stale_path, &fresh_path] {
            let save = (
                path.clone(),
                PendingIntentKind::Upload,
                timestamp_ms(lease_timeout + 1_500),
            );
            let added =
                database.enqueue_intents_coalesced(&[save], crate::safeguards::IntentSource::Fresh);
            assert_eq!(added.expect("a save"), 1);
        }

        let recovered = database
            .recover_stale_leases(timestamp_ms(lease_timeout + 2_000))
            .expect("stale sweep");

        assert_eq!(recovered, 1);
        assert_eq!(database.leased_depth().expect("leased depth"), 1);
        assert_eq!(database.pending_depth().expect("pending depth"), 2);
        assert_eq!(
            database.queued_kinds_at(&stale_path).expect("read").len(),
            1
        );
        let replayed = database
            .lease_next_ready(timestamp_ms(lease_timeout + 3_000))
            .expect("lease replayed")
            .expect("replayed record");
        assert_eq!(replayed.path, stale_path);
    }

    #[test]
    fn unresolved_conflict_copies_count_indexed_and_queued_copies_once() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let now = timestamp_ms(1_700_000_000_000);
        assert_eq!(
            db.conflict_copy_paths()
                .map(|paths| paths.len())
                .expect("count"),
            0
        );

        let root = temp_dir.path().join("local");
        let synced_copy = root.join("report~conflict-mbp-1700000000000.md");
        let queued_copy = root.join("notes~conflict-mbp-1700000000001.txt");
        // Marker text without the machine grammar (no epoch timestamp)
        // is a user file, never a conflict.
        let lookalike = root.join("draft~conflict-notes.txt");
        for path in [&root.join("report.md"), &synced_copy, &lookalike] {
            db.set_sync_index(path, "hash", 1, None, None, "op", now)
                .expect("index");
        }
        db.enqueue_intent(&queued_copy, PendingIntentKind::Upload, now)
            .expect("queue upload");
        // Queued and indexed at once still counts as one copy.
        db.enqueue_intent(&synced_copy, PendingIntentKind::Upload, now)
            .expect("queue upload");
        // A queued deletion is the user resolving; only an upload
        // announces a copy the index has not seen.
        db.enqueue_intent(
            &root.join("old~conflict-mbp-1700000000002.txt"),
            PendingIntentKind::Delete,
            now,
        )
        .expect("queue delete");
        assert_eq!(
            db.conflict_copy_paths()
                .map(|paths| paths.len())
                .expect("count"),
            2
        );

        db.remove_sync_index(&synced_copy).expect("remove");
        // Still queued for upload, so still announced.
        assert_eq!(
            db.conflict_copy_paths()
                .map(|paths| paths.len())
                .expect("count"),
            2
        );
        for leased in db.lease_ready_batch(now, 8, now).expect("lease") {
            assert!(db.complete_leased(leased.id).expect("complete"));
        }
        assert_eq!(
            db.conflict_copy_paths()
                .map(|paths| paths.len())
                .expect("count"),
            0
        );
    }

    #[test]
    fn unresolved_conflict_copy_query_reads_only_the_partial_indexes() {
        let marker = crate::conflict::CONFLICT_MARKER;
        assert!(
            UNRESOLVED_CONFLICT_COPY_QUERY.contains(&format!("LIKE '%{marker}%'")),
            "the query must match on the conflict marker the copy paths carry"
        );

        let temp_dir = TempDir::new().expect("temp dir");
        let db = DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let mut statement = db
            .connection
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {UNRESOLVED_CONFLICT_COPY_QUERY}"
            ))
            .expect("plan");
        let plan: Vec<String> = statement
            .query_map([], |row| row.get::<_, String>(3))
            .expect("plan rows")
            .map(|row| row.expect("plan row"))
            .collect();
        let joined = plan.join("\n");
        for index in [
            "idx_sync_index_conflict_copy",
            "idx_queue_intents_conflict_copy",
        ] {
            assert!(
                joined.contains(&format!("USING COVERING INDEX {index}")),
                "the count must stay a partial-index read, not a table scan: {joined}"
            );
        }
    }

    #[test]
    fn a_cached_statement_compiles_one_time_whatever_its_values() {
        let temp = TempDir::new().expect("tempdir");
        let path = temp.path().join("vapor.sqlite");
        let daemon = DurableStateDb::open(&path).expect("open");
        let command = DurableStateDb::read_only(&path, CURRENT_SCHEMA_VERSION)
            .expect("open to read")
            .expect("a database");
        for (who, database) in [("the daemon", &daemon), ("a command", &command)] {
            let compiled_again = |query: &str, values: [&dyn rusqlite::ToSql; 3]| {
                let mut statement = database.connection.prepare_cached(query).expect("prepare");
                for value in values {
                    assert!(!statement.exists([value]).expect("read"));
                }
                statement.get_status(rusqlite::StatementStatus::RePrepare)
            };
            // The queue has an index of its deletions alone.
            let of_a_kind = "SELECT 1 FROM queue_intents WHERE path_text = 'a.txt' AND kind = ?1";
            let the_first = "SELECT path_text FROM sync_index ORDER BY updated_at_ms LIMIT ?1";
            assert_eq!(
                compiled_again(of_a_kind, [&"upload", &"delete", &"rename"]),
                0,
                "{who} compiled `{of_a_kind}` again"
            );
            assert_eq!(
                compiled_again(the_first, [&1, &2, &3]),
                0,
                "{who} compiled `{the_first}` again"
            );
        }
    }

    #[test]
    fn the_looks_for_deletions_of_an_answer_read_such_deletions_only() {
        let db = DurableStateDb::open_in_memory().expect("open");
        for (query, seeks) in [
            (DELETIONS_OF_ANSWERS_QUERY, 2),
            (DELETION_OF_AN_ANSWER_AT_QUERY, 1),
        ] {
            let mut statement = db
                .connection
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .expect("plan");
            let paths = ["name", "name/", "name0"];
            let plan: Vec<String> = statement
                .query_map(
                    rusqlite::params_from_iter(&paths[..statement.parameter_count()]),
                    |row| row.get::<_, String>(3),
                )
                .expect("plan rows")
                .map(|row| row.expect("plan row"))
                .collect();
            let searches: Vec<&String> = plan
                .iter()
                .filter(|step| step.contains("queue_intents"))
                .collect();
            assert!(
                searches.len() == seeks
                    && searches.iter().all(|step| {
                        step.starts_with("SEARCH queue_intents USING")
                            && step.contains("idx_queue_intents_answer_deletions (path_text")
                    }),
                "the look must stay on the index of these deletions, on SQLite {}: {plan:?}",
                rusqlite::version()
            );
        }
    }

    #[test]
    fn the_queued_folder_deletions_are_a_read_of_the_deletions_only() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let root = temp_dir.path().join("root");
        let now = timestamp_ms(1_000);
        db.set_sync_index(&root.join("Photos/a.jpg"), "hash", 1, None, None, "op", now)
            .expect("row");
        let uploads: Vec<_> = (0..64)
            .map(|i| {
                (
                    root.join(format!("Pics/{i}.jpg")),
                    PendingIntentKind::Upload,
                    now,
                )
            })
            .collect();
        db.enqueue_intents_coalesced(&uploads, crate::safeguards::IntentSource::Fresh)
            .expect("queue");

        // With no deletion queued, the read finds the index of the
        // deletions empty and reads no other intent.
        assert!(db.queued_folder_deletions().expect("read").is_empty());
        let mut statement = db
            .connection
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {QUEUED_FOLDER_DELETIONS_QUERY}"
            ))
            .expect("plan");
        let plan: Vec<String> = statement
            .query_map(
                params![constants::engine::QUEUED_DELETIONS_READ as i64],
                |row| row.get::<_, String>(3),
            )
            .expect("plan rows")
            .map(|row| row.expect("plan row"))
            .collect();
        drop(statement);
        let joined = plan.join("\n");
        assert!(
            plan.iter()
                .filter(|step| step.contains("queue_intents"))
                .all(|step| step == "SCAN queue_intents USING INDEX idx_queue_intents_deletions")
                && joined.contains("SCAN queue_intents USING INDEX idx_queue_intents_deletions")
                && !joined.contains("TEMP B-TREE"),
            "the read must stay on the index of the deletions, with no sort, on SQLite {}: {joined}",
            rusqlite::version()
        );

        // A deletion of a path with a row is the deletion of a file.
        db.enqueue_intents_coalesced(
            &[
                (root.join("Photos"), PendingIntentKind::Delete, now),
                (root.join("Photos/a.jpg"), PendingIntentKind::Delete, now),
            ],
            crate::safeguards::IntentSource::Fresh,
        )
        .expect("queue");
        assert_eq!(
            db.queued_folder_deletions().expect("read"),
            vec![root.join("Photos")]
        );
    }

    #[test]
    fn the_read_of_folder_deletions_stops_at_its_bounds_with_no_sort() {
        // What the SQLite of the build counts while it runs the read, so
        // the check holds on the version that each system links.
        let temp_dir = TempDir::new().expect("temp dir");
        let mut db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let root = temp_dir.path().join("root");
        let now = timestamp_ms(1_000);
        let fresh = crate::safeguards::IntentSource::Fresh;
        let read = constants::engine::QUEUED_DELETIONS_READ;
        let kept = constants::engine::QUEUED_FOLDER_DELETIONS_KEPT;
        let delete_files = |db: &mut DurableStateDb, numbers: std::ops::Range<usize>| {
            let files: Vec<_> = numbers
                .map(|i| root.join(format!("Album/{i}.jpg")))
                .collect();
            for file in &files {
                db.set_sync_index(file, "hash", 1, None, None, "op", now)
                    .expect("row");
            }
            let deletions: Vec<_> = files
                .into_iter()
                .map(|file| (file, PendingIntentKind::Delete, now))
                .collect();
            db.enqueue_intents_coalesced(&deletions, fresh)
                .expect("queue");
        };
        let delete_folders = |db: &mut DurableStateDb, numbers: std::ops::Range<usize>| {
            let deletions: Vec<_> = numbers
                .map(|i| {
                    (
                        root.join(format!("Folder{i}")),
                        PendingIntentKind::Delete,
                        now,
                    )
                })
                .collect();
            db.enqueue_intents_coalesced(&deletions, fresh)
                .expect("queue");
        };
        let run_the_read = |db: &DurableStateDb| {
            let mut statement = db
                .connection
                .prepare(QUEUED_FOLDER_DELETIONS_QUERY)
                .expect("prepare");
            let folders = read_folder_deletions(&mut statement).expect("read");
            let version = rusqlite::version();
            assert_eq!(
                statement.get_status(rusqlite::StatementStatus::Sort),
                0,
                "SQLite {version} sorted the read"
            );
            // The steps of the scan of the index of the deletions.
            let scanned = statement.get_status(rusqlite::StatementStatus::FullscanStep);
            assert!(
                usize::try_from(scanned).expect("steps") <= read,
                "SQLite {version} stepped {scanned} times in a scan"
            );
            (
                folders,
                statement.get_status(rusqlite::StatementStatus::VmStep),
            )
        };

        // The counter counts a sort on this version.
        let mut sorting = db
            .connection
            .prepare("SELECT id FROM queue_intents ORDER BY random()")
            .expect("prepare");
        sorting
            .query_map([], |row| row.get::<_, i64>(0))
            .expect("rows")
            .for_each(drop);
        assert!(sorting.get_status(rusqlite::StatementStatus::Sort) > 0);
        drop(sorting);

        // Deletions of files: the read stops at the rows that it reads,
        // however long the queue is.
        delete_files(&mut db, 0..read + kept);
        let (folders, steps_past_the_bound) = run_the_read(&db);
        assert!(folders.is_empty());
        delete_files(&mut db, read + kept..2 * read);
        let (_, steps_at_twice_the_bound) = run_the_read(&db);
        assert_eq!(
            steps_past_the_bound,
            steps_at_twice_the_bound,
            "the read grew with the queue on SQLite {}",
            rusqlite::version()
        );

        // Deletions of folders: the read stops at the folders that it
        // keeps, the newest first.
        delete_folders(&mut db, 0..2 * kept);
        let (folders, steps_at_twice) = run_the_read(&db);
        assert_eq!(folders.len(), kept);
        delete_folders(&mut db, 2 * kept..3 * kept);
        let (folders, steps_at_three_times) = run_the_read(&db);
        assert_eq!(folders.len(), kept);
        assert_eq!(folders[0], root.join(format!("Folder{}", 3 * kept - 1)));
        assert_eq!(folders[kept - 1], root.join(format!("Folder{}", 2 * kept)));
        assert_eq!(
            steps_at_twice,
            steps_at_three_times,
            "the read grew with the queue on SQLite {}",
            rusqlite::version()
        );
    }

    #[test]
    fn the_read_of_folder_deletions_sees_past_the_files_of_another_expansion() {
        let temp_dir = TempDir::new().expect("temp dir");
        let mut db =
            DurableStateDb::open(temp_dir.path().join("state/vapor.sqlite")).expect("open");
        let root = temp_dir.path().join("root");
        let now = timestamp_ms(1_000);
        let deletion = |path: PathBuf| (path, PendingIntentKind::Delete, now);
        let fresh = crate::safeguards::IntentSource::Fresh;
        db.enqueue_intents_coalesced(&[deletion(root.join("Photos"))], fresh)
            .expect("queue");
        // The expansion of another folder deletion: one deletion for
        // each of its files, more than the folders kept, then the
        // folder again.
        let kept = constants::engine::QUEUED_FOLDER_DELETIONS_KEPT;
        let files: Vec<_> = (0..kept + 44)
            .map(|i| root.join(format!("Album/{i}.jpg")))
            .collect();
        for file in &files {
            db.set_sync_index(file, "hash", 1, None, None, "op", now)
                .expect("row");
        }
        let mut expansion: Vec<_> = files.into_iter().map(deletion).collect();
        expansion.push(deletion(root.join("Album")));
        db.enqueue_intents_coalesced(&expansion, fresh)
            .expect("queue");
        assert_eq!(
            db.queued_folder_deletions().expect("read"),
            vec![root.join("Album"), root.join("Photos")]
        );

        // Of more folders than that, the newest are kept.
        let folders: Vec<_> = (0..kept + 10)
            .map(|i| deletion(root.join(format!("Folder{i}"))))
            .collect();
        db.enqueue_intents_coalesced(&folders, fresh)
            .expect("queue");
        let read = db.queued_folder_deletions().expect("read");
        assert_eq!(read.len(), kept);
        assert_eq!(read[0], root.join(format!("Folder{}", kept + 9)));
        assert_eq!(read[kept - 1], root.join("Folder10"));
    }

    /// A database with the row of a file at `in`, one under a folder `in`, and
    /// the mark of a name that a scan found on neither side on both.
    fn a_file_and_a_folder_of_one_name_that_left() -> (DurableStateDb, [PathBuf; 2]) {
        let mut db = DurableStateDb::open_in_memory().expect("open");
        let file = PathBuf::from("/tmp/vapor-root").join("in");
        let under = file.join("a.txt");
        for (path, id) in [(&file, "id-file"), (&under, "id-under")] {
            db.write_sync_index(path, "hash", 1, None, None, "op", timestamp_ms(1))
                .expect("row");
            db.set_sync_index_remote_id(path, id).expect("id");
        }
        db.mark_rows_that_left_both_sides(&file, timestamp_ms(2), false)
            .expect("mark");
        (db, [file, under])
    }

    #[test]
    fn the_mark_of_a_name_that_left_goes_off_and_on_for_one_kind_of_entry() {
        for is_folder in [false, true] {
            let (mut db, rows) = a_file_and_a_folder_of_one_name_that_left();
            let marked = |db: &DurableStateDb| {
                rows.each_ref()
                    .map(|path| db.row_that_left_both_sides(path).expect("read").is_some())
            };
            assert_eq!(marked(&db), [true, true]);
            db.no_longer_left_both_sides(&rows[0], is_folder)
                .expect("off");
            assert_eq!(marked(&db), [is_folder, !is_folder]);

            // The row of the other kind syncs again in the meantime.
            let other = usize::from(!is_folder);
            db.write_sync_index(&rows[other], "new", 1, None, None, "op", timestamp_ms(3))
                .expect("row");
            db.left_both_sides_all_the_same(&rows[0], is_folder, timestamp_ms(4))
                .expect("on");
            assert_eq!(marked(&db), [!is_folder, is_folder]);
        }
    }

    /// A rule that comes later hides such a name. Its row goes: the mark of the
    /// rule ends with the rule, and the row would be evidence again.
    #[test]
    fn a_rule_ends_the_row_of_a_name_that_left() {
        for by_the_scan in [true, false] {
            let (mut db, [file, under]) = a_file_and_a_folder_of_one_name_that_left();
            let seen = db.files_with_evidence(None, None, 8).expect("read");
            let seen: Vec<PathBuf> = seen.into_iter().map(|(path, _)| path).collect();
            assert_eq!(seen, [file.clone(), under.clone()]);
            match by_the_scan {
                true => db
                    .mark_sync_index_hidden(&file, timestamp_ms(3))
                    .map(|_| ()),
                false => db.mark_files_hidden_by_a_rule(&file, &under, timestamp_ms(3)),
            }
            .expect("the rule");
            for path in [&file, &under] {
                assert!(!db.sync_index_was_hidden_by_a_rule(path).expect("read"));
                assert_eq!(db.row_that_left_both_sides(path).expect("read"), None);
                assert_eq!(db.sync_index(path).expect("read"), None);
            }
        }
    }

    /// The file that syncs at the name again is another cloud object, or the
    /// caller names its id.
    #[test]
    fn a_file_that_syncs_at_a_name_that_left_does_not_take_the_id_of_the_old_one() {
        let (mut db, [file, _]) = a_file_and_a_folder_of_one_name_that_left();
        db.write_sync_index(&file, "hash", 1, None, None, "op", timestamp_ms(3))
            .expect("row");
        let id = |db: &DurableStateDb| db.sync_index(&file).expect("read").expect("row").remote_id;
        assert_eq!(id(&db), None);

        // A row with no mark keeps its id through a write that names none.
        db.set_sync_index_remote_id(&file, "id-new").expect("id");
        db.write_sync_index(&file, "edit", 2, None, None, "op", timestamp_ms(4))
            .expect("row");
        assert_eq!(id(&db).as_deref(), Some("id-new"));
    }

    fn timestamp_ms(milliseconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(milliseconds)
    }
}
