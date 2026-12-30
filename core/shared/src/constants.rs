/// Names of the variables a build also reads at compile time.
/// `option_env!` accepts only a literal or a macro that expands to one,
/// so these macros hold the literal and `env::*` expands them.
#[macro_export]
macro_rules! gdrive_client_id_env {
    () => {
        "VAPOR_GDRIVE_CLIENT_ID"
    };
}

#[macro_export]
macro_rules! gdrive_client_secret_env {
    () => {
        "VAPOR_GDRIVE_CLIENT_SECRET"
    };
}

pub mod env {
    pub const VAPOR_DIR: &str = "VAPOR_DIR";
    pub const VAPOR_ENV: &str = "VAPOR_ENV";
    pub const VAPOR_LOG_LEVEL: &str = "VAPOR_LOG_LEVEL";
    /// OAuth client credentials for the Google Drive provider
    /// (installed-app PKCE). Read twice: at compile time, so a build
    /// carries the client it was built with, and at run time, where a
    /// set value overrides the built-in client. See
    /// `docs/operations/provider-auth-operations.md`.
    pub const VAPOR_GDRIVE_CLIENT_ID: &str = crate::gdrive_client_id_env!();
    pub const VAPOR_GDRIVE_CLIENT_SECRET: &str = crate::gdrive_client_secret_env!();
    /// Where the daemon's throttle inputs come from: `host` (default)
    /// reads the native sampler and idle clock; `static` uses the
    /// neutral defaults and zero idle time; `file:<path>` re-reads a
    /// JSON document every sample so a driver can script the inputs.
    /// Test harnesses set `static` so a run is not shaped by whoever is
    /// typing on the machine; the soak driver uses `file:`.
    pub const VAPOR_THROTTLE_INPUTS: &str = "VAPOR_THROTTLE_INPUTS";
    /// An external secret manager on macOS and Linux (`pass`, a vault
    /// CLI, an `age` wrapper): the program the secret store shells out
    /// to with the verbs in `secrets::COMMAND_VERB_*`. When set, it is
    /// the store, and the login keychain or the desktop Secret Service
    /// is not read.
    pub const VAPOR_SECRETS_COMMAND: &str = "VAPOR_SECRETS_COMMAND";
}

pub mod runtime {
    /// Executable names. On macOS the CLI ships at
    /// `Contents/Helpers/vapor` and the daemon at `Contents/MacOS/vapord`;
    /// in a build directory they sit side by side.
    pub const CLI_BINARY_NAME: &str = "vapor";
    pub const DAEMON_BINARY_NAME: &str = "vapord";
    /// The supervisor, next to the CLI. No service definition names it: the
    /// CLI that the definition names becomes it.
    pub const SUPERVISOR_BINARY_NAME: &str = "vapors";
    pub const VAPOR_DIRECTORY_NAME: &str = ".vapor";
    pub const LOGS_DIRECTORY_NAME: &str = "logs";
    pub const STATE_DIRECTORY_NAME: &str = "state";
    /// Under the state directory: one directory per named profile.
    pub const PROFILES_DIRECTORY_NAME: &str = "profiles";
    /// Under the state directory: `<profile id>.<mark of the picture>.<png or
    /// jpg>`, the picture of the account that a profile is signed in to.
    pub const PICTURES_DIRECTORY_NAME: &str = "pictures";
    /// Under the state directory: what the user paused, until they resume.
    pub const PAUSE_FILE_NAME: &str = "pause.json";
    /// How the status begins when that file cannot be read. Every surface
    /// tells this case from a pause that is not saved by these words.
    pub const PAUSE_UNREAD: &str = "Vapor cannot read what you paused";
    /// How it begins when what the user said is not in the file: the next start
    /// syncs again, or pauses again.
    pub const PAUSE_NOT_SAVED: &str =
        "Vapor cannot save what you paused, so it syncs again after its next start";
    pub const EARLIER_PAUSE_RETURNS: &str =
        "Vapor cannot save this, so an earlier pause returns after its next start";
    /// Under the state directory: one `<profile id>.json` for each
    /// profile whose removal was ordered and is not over.
    pub const REMOVALS_DIRECTORY_NAME: &str = "removals";
    /// The managed trash: `vapor_dir/trash/<profile>/<entry>/`, one
    /// directory per discarded item holding the payload under its
    /// original name and a `meta.json` next to it. A payload that has
    /// that name itself is kept as `<name>~payload`.
    pub const TRASH_DIRECTORY_NAME: &str = "trash";
    /// The trash on a volume other than the one of the runtime
    /// directory: `<volume root>/.vapor/volume-trash/<install>/<profile>/`.
    /// The folder of an install is
    /// [`crate::runtime_paths::volume_trash_scope`], so the installs that
    /// share a volume (two users, two devices that share a disk) never
    /// share a folder.
    pub const VOLUME_TRASH_DIRECTORY_NAME: &str = "volume-trash";
    /// Where `vapor report` writes by default: `vapor_dir/reports/`.
    pub const REPORTS_DIRECTORY_NAME: &str = "reports";
    pub const TRASH_ENTRY_META_FILE_NAME: &str = "meta.json";
    pub const CONFIGURATION_FILE_NAME: &str = "vapor.json";
    pub const SQLITE_DATABASE_FILE_NAME: &str = "vapor.sqlite";
    /// Under the state directory: what Vapor counted about its own work,
    /// for every profile. Numbers only.
    pub const STATISTICS_DATABASE_FILE_NAME: &str = "statistics.sqlite";
    pub const APP_LOG_FILE_NAME: &str = "vapor.log";
    pub const DAEMON_LOG_FILE_NAME: &str = "vapord.log";
    /// launchd / service-manager stdout & stderr redirection targets for
    /// the daemon, under `vapor_dir/logs/`. Referenced by every surface
    /// that writes a service definition (macOS app, `vapor` CLI) per
    /// `docs/operations/macos/launchagent-policy.md`.
    pub const DAEMON_STDOUT_LOG_FILE_NAME: &str = "vapord.stdout.log";
    pub const DAEMON_STDERR_LOG_FILE_NAME: &str = "vapord.stderr.log";
    /// The headless supervisor's output under the service manager.
    pub const SUPERVISOR_LOG_FILE_NAME: &str = "vapor-supervisor.log";
    /// Advisory lock file inside `vapor_dir` that enforces the
    /// one-daemon-per-vapor-dir invariant. Held (via OS file locking)
    /// for the lifetime of the daemon process.
    pub const DAEMON_LOCK_FILE_NAME: &str = "vapord.lock";
    /// Durable daemon-lifecycle side-file under `vapor_dir/state/`.
    /// Persists crash-loop bookkeeping (`consecutive_crashes`,
    /// `last_crash_at_ms`, pause flag) plus supervision expectations so
    /// backoff survives process restarts and is shared by every surface
    /// that drives the lifecycle (`vapor` CLI, macOS app shim).
    pub const LIFECYCLE_STATE_FILE_NAME: &str = "lifecycle.json";
    /// Under the state directory: the lock of a command that registers or
    /// removes a job. Empty, and it stays.
    pub const JOBS_LOCK_FILE_NAME: &str = "service.lock";
    pub const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
    pub const PRIVATE_FILE_MODE: u32 = 0o600;
    /// Size cap for a single structured-log file before it is rotated.
    /// An always-on daemon logging at Debug under storms would otherwise
    /// grow its log without bound, violating the low-device-impact goal.
    pub const LOG_FILE_MAX_BYTES: u64 = 8 * 1024 * 1024;
    /// How many rotated generations (`<name>.1` … `<name>.N`) are kept
    /// alongside the live file; older generations are dropped.
    pub const LOG_FILE_GENERATIONS: u32 = 3;
}

pub mod state {
    pub const RETRY_SLOWDOWN_UNTIL_KEY: &str = "queue.retry_slowdown_until_ms";
    /// A queued intent that failed this many times in a row is blocked,
    /// not queued work: something about the file stops it (it cannot be
    /// read, its target is locked), the tries are minutes apart, and
    /// the user has to be told. `vapor status` counts it apart.
    pub const BLOCKED_AFTER_ATTEMPTS: u32 = 5;
    /// Work that waits for other work, as the removal of a folder waits for
    /// its files to leave, looks each two seconds. It is blocked only when it
    /// waits this long after it came into the queue.
    pub const BLOCKED_AFTER_WAIT_SECONDS: u64 = 120;
    /// Blocked files `vapor status` names with their reason.
    pub const STATUS_BLOCKED_FILES_MAX: usize = 10;
    /// Folders on another volume that `vapor status` names for one
    /// profile; it counts them all. `vapor ignored` finds those of this
    /// device with its own walk, and takes the others from these names.
    pub const STATUS_OTHER_VOLUME_FOLDERS_MAX: usize = 10;
    /// A new event for a path makes a retry of that path due at once,
    /// but only when the last try is at least this old: an event that
    /// follows a failed try by seconds is most likely made by the try.
    pub const RETRY_WAKE_GRACE_MILLIS: u64 = 10_000;
    /// The root identities a profile adopted, checked at every start
    /// and on a cadence so a replaced root is never mirrored blindly.
    pub const LOCAL_ROOT_IDENTITY_KEY: &str = "root_identity.local";
    pub const CLOUD_ROOT_IDENTITY_KEY: &str = "root_identity.cloud";
    /// Where each adopted root was: the local root with its links
    /// resolved, and the provider with the cloud root as the
    /// configuration gives it. A root at another place is a folder
    /// that the user set, which is not the adopted root gone missing.
    /// A profile with an identity and no place was adopted by an older
    /// build, and reads as "the same place".
    pub const LOCAL_ROOT_PATH_KEY: &str = "root_identity.local_path";
    /// The size and the modification time of the marker file of the
    /// adopted local root, when a worker last read it there. The tick
    /// compares the file with them and reads no content.
    pub const LOCAL_ROOT_MARKER_KEY: &str = "root_identity.local_marker";
    /// The number and the creation time of the adopted local root, or a
    /// digest of the mark of its volume for the top folder of a card,
    /// for a root whose marker could not be written (a full disk, a
    /// quota, a read-only volume). Each check tries the marker again,
    /// and the key goes when it lands. With no such record for a root
    /// with an empty identity, the profile holds.
    pub const LOCAL_ROOT_FOLDER_KEY: &str = "root_identity.local_folder";
    /// How the disk of the adopted local root takes names: whether it
    /// takes two that differ in capitals for one ([`NAMES_JOINED`] or
    /// [`NAMES_APART`]), then the type of its file system. A word that
    /// the disk never said is [`NAMES_NOT_SAID`]. The same folder can
    /// come to the same path on another disk, as a copy, and the sync
    /// index describes the files of the disk before.
    pub const LOCAL_ROOT_NAMES_KEY: &str = "root_identity.local_names";
    /// The same of the disk of the adopted cloud root, for a cloud folder
    /// on a disk.
    pub const CLOUD_ROOT_NAMES_KEY: &str = "root_identity.cloud_names";
    pub const NAMES_JOINED: &str = "joined";
    pub const NAMES_APART: &str = "apart";
    pub const NAMES_NOT_SAID: &str = "-";
    /// What gave the numbers of the files that the sync index holds: the
    /// number of the adopted local root (on Linux with the time when it
    /// was made), and a digest of the mark of its volume. A restore or
    /// another disk gives each file another number, and it has another
    /// value here.
    pub const LOCAL_ROOT_NUMBERS_KEY: &str = "root_identity.local_numbers";
    pub const CLOUD_ROOT_PATH_KEY: &str = "root_identity.cloud_path";
    /// The cloud place where the profile found no folder and makes
    /// one, and the identity of that folder once a try learned it.
    /// Written before the folder is made, so a daemon that stops
    /// between the two still takes the folder as its own at the next
    /// start. It goes when the folder is adopted.
    pub const CLOUD_ROOT_PENDING_KEY: &str = "root_identity.cloud_pending";
    /// The id of the marker that a `recreate` answer writes into the
    /// local root it makes, with the answer and the path. Written
    /// before a worker writes the marker, so a write of the answer that
    /// does not land leaves a folder that the profile knows as the
    /// answer's. It counts only while that answer waits.
    pub const LOCAL_ROOT_PENDING_KEY: &str = "root_identity.local_pending";
    /// The ids of the folders on the way to the adopted cloud root, the
    /// root last, with the place that they were found for. A daemon
    /// judges from them whether two profiles on one local folder have
    /// cloud folders that hold each other, before a provider answers.
    pub const CLOUD_ROOT_ANCESTRY_KEY: &str = "root_identity.cloud_ancestry";
    /// The cloud folders on a disk that the profile left, one entry for
    /// each, with a hash of the identity of the folder appended: a file
    /// that a stopped deletion took out there still goes back to its
    /// name (`docs/architecture/data-flow.md` §The end of a compared
    /// deletion).
    pub const LEFT_CLOUD_FOLDER_KEY_PREFIX: &str = "root_identity.cloud_left.";
    /// How often a profile looks again into a cloud folder that it left
    /// and that is away.
    pub const LEFT_CLOUD_FOLDER_LOOK_INTERVAL_SECONDS: u64 = 1_800;
    /// How long after the change the last look into such a folder comes.
    pub const LEFT_CLOUD_FOLDER_RETENTION_MILLIS: u64 = 30 * 24 * 60 * 60 * 1_000;
    /// How long a look waits for the disks of the folders that the
    /// profile left.
    pub const LEFT_CLOUD_FOLDER_WAIT_SECONDS: u64 = 5;
    /// The one-way mode, the pair of roots, and the provider that the user
    /// acknowledged.
    pub const ONE_WAY_ACKNOWLEDGED_KEY: &str = "one_way.acknowledged";
    /// The mirror that the user confirmed, as the acknowledgement names
    /// it, and on the line after it what tells the folder that it copies
    /// from, as that folder was at the confirmation. When nothing in it
    /// synced then and the user read that, the reason of the question is on
    /// a line before the folder. Gone at the first contact.
    pub const ONE_WAY_CONFIRMED_SOURCE_KEY: &str = "one_way.confirmed_source";
    /// The mirror, as an acknowledgement names it, whose question gives a
    /// reason, and on the line after it which one.
    pub const ONE_WAY_ASKS_AGAIN_KEY: &str = "one_way.asks_again";
    /// Set by an answer about a sync root (`reattach`, `recreate`) and
    /// by the first contact with a new cloud folder: the next
    /// whole-scope reconcile merges the two roots without propagating
    /// any deletion.
    pub const MERGE_WITHOUT_DELETIONS_KEY: &str = "reconcile.merge_without_deletions";
    /// Whether the first sync of the profile goes on: from its first contact
    /// with its folders until nothing waits the first time after a whole scan.
    /// A first contact that starts anew opens it again.
    pub const FIRST_SYNC_KEY: &str = "first_sync";
    pub const FIRST_SYNC_OPEN: &str = "open";
    /// The whole scan of it ended, and files still wait.
    pub const FIRST_SYNC_SCANNED: &str = "scanned";
    pub const FIRST_SYNC_ENDED: &str = "ended";
    /// A version that stored nothing about the first sync left rows of synced
    /// files. Whether its first sync ended is told by the files that still wait
    /// for their first upload or download, at the latest when the next whole
    /// scan ends.
    pub const FIRST_SYNC_NOT_KNOWN: &str = "not-known";
    /// So many files that never synced, and this share of all, are a first sync
    /// that goes on.
    pub const FIRST_SYNC_LEFT_MIN_FILES: u64 = 100;
    pub const FIRST_SYNC_LEFT_MIN_PERCENT: u64 = 10;
    /// Set for a first sync that the user does not want at full speed. It goes
    /// with that first sync, and is no setting.
    pub const FIRST_SYNC_AT_THE_USUAL_PACE_KEY: &str = "first_sync.usual_pace";
    pub const USUAL_PACE_OF_THIS_FIRST_SYNC: &str = "this";
    /// The database has the files of other folders, of a profile that somebody
    /// took out of `vapor.json`. The answer is for the folders that come.
    pub const USUAL_PACE_OF_THE_NEXT_FIRST_SYNC: &str = "next";
    /// The digest of the ignore rules whose hidden files all have their mark
    /// in the sync index: a start under the same rules looks at no row.
    pub const RULES_MARKED_KEY: &str = "ignore_rules.marked";
    /// In its place while rows still wait for their mark. A start that finds
    /// it knows no more which rules those were.
    pub const RULES_MARKED_OPEN: &str = "open";
    /// Before the digest while only the rows of a moved folder wait: they are
    /// asked about the same rules. A start under these asks them again.
    pub const RULES_MARKED_BUT_A_MOVED_FOLDER: &str = "moved:";
    /// What the user accepted to lose with an answer, under this prefix
    /// and the number of the question, until the answer is applied. An
    /// answer with no record was given with no mark of its question.
    pub const ACCEPTED_LOSS_KEY_PREFIX: &str = "decision.accepted_loss.";
    /// A number that goes up at each change of a question of the
    /// profile. The status carries it, so a surface reads the list of
    /// questions again only when it moved.
    pub const DECISIONS_REVISION_KEY: &str = "decision.revision";
    /// Written when a runtime ends in order, after everything that it
    /// held in memory only went to the durable queue. A start that
    /// finds the mark takes it away, and holds no work behind its scan.
    pub const CLEAN_STOP_KEY: &str = "runtime.clean_stop";
    /// Terminally-failed intent records older than this are pruned at
    /// daemon startup: a single auth outage can finalize thousands of
    /// rows, and the diagnostics surface only needs recent failures.
    /// Unbounded growth would violate the low-device-impact storage bound.
    pub const FAILED_INTENT_RETENTION_MILLIS: u64 = 30 * 24 * 60 * 60 * 1_000;
    /// Hard cap on retained terminally-failed rows regardless of age, so a
    /// single massive incident cannot bloat the durable DB.
    pub const MAX_FAILED_INTENTS_RETAINED: usize = 10_000;
    pub const MAX_ATTEMPT_COUNT: u32 = 10_000;
    pub const MAX_DIAGNOSTIC_TEXT_LENGTH: usize = 1_024;
    pub const MAX_STATE_KEY_LENGTH: usize = 128;
    pub const MAX_STATE_VALUE_LENGTH: usize = 4_096;
    pub const MAX_TIMESTAMP_MILLIS: i64 = 32_503_680_000_000;
    /// The uploads of a local path whose outcome is not recorded yet:
    /// written in the tick that sends an upload, removed with the next
    /// outcome of the path. One entry for each path.
    pub const UPLOAD_RECORD_KEY_PREFIX: &str = "upload.unrecorded.";
    /// How many uploads of one path its entry keeps, newest first: an
    /// upload that failed before its commit leaves the one before it
    /// provable.
    pub const UPLOAD_RECORDS_PER_PATH: usize = 4;

    /// The key of the upload record of `local_path`: a hash of the
    /// path, since a key is short. The value holds the path itself, so
    /// two paths with one hash read as no record.
    pub fn upload_record_key(local_path: &str) -> String {
        format!("{UPLOAD_RECORD_KEY_PREFIX}{:016x}", hash_of(local_path))
    }

    /// The cloud objects that this device asked for by the move of a file, and
    /// whose move has no known outcome: written in the tick that sends the move,
    /// removed when the outcome is known. One entry for each object.
    pub const MOVE_ASKED_KEY_PREFIX: &str = "move.unrecorded.";
    /// The cloud objects that this device asked the cloud to remove, and whose
    /// removal has no known outcome. Written and removed as an entry of
    /// [`MOVE_ASKED_KEY_PREFIX`].
    pub const REMOVAL_ASKED_KEY_PREFIX: &str = "removal.unrecorded.";
    /// The cloud objects that this device asked to write into by an upload that
    /// has no known outcome, or that landed after the object got another name.
    /// Written and removed as an entry of [`MOVE_ASKED_KEY_PREFIX`].
    pub const UPLOAD_ASKED_KEY_PREFIX: &str = "upload.unanswered.";
    /// How many uploads into one object such an entry keeps. A device with no
    /// connection tries again and again, and none of these tries may push out the
    /// one that the cloud has in hand.
    pub const UPLOADS_ON_RECORD_PER_OBJECT: usize = 16;
    /// How many requests for one object such an entry keeps when its kind says no
    /// other number, newest first: the cloud can carry out an earlier one, whose
    /// answer was lost, after a later one was sent.
    pub const REQUESTS_ON_RECORD_PER_OBJECT: usize = 4;
    /// The cloud carries out no request that is older than this. This device can hear
    /// of it later, after a sleep of some days. So the age ends no entry. It ends when
    /// a listing that is so much younger shows the object.
    pub const REQUEST_LANDS_WITHIN_MILLIS: u64 = 24 * 60 * 60 * 1_000;
    /// An entry that is older than this goes when no row names its object, and no file
    /// that it names still needs it. Google Drive removes an object from its trash
    /// after this time.
    pub const REQUEST_WITH_NO_ROW_KEPT_MILLIS: u64 = 30 * 24 * 60 * 60 * 1_000;

    /// The key of the entry of the object `id` under the prefix of its kind: a hash
    /// of the id, since a key is short. The value holds the id itself.
    pub fn request_on_record_key(prefix: &str, id: &str) -> String {
        format!("{prefix}{:016x}", hash_of(id))
    }

    /// The old files that wait for the question whether a program still has
    /// them open, one entry for each.
    pub const FILE_ASIDE_KEY_PREFIX: &str = "files_aside.";

    /// The key of the record of the file at `aside`: a hash of the path,
    /// since a key is short. Vapor gives each such file a name of its own.
    pub fn file_aside_key(aside: &str) -> String {
        format!("{FILE_ASIDE_KEY_PREFIX}{:016x}", hash_of(aside))
    }

    /// The git repositories whose state waits until this device and an old copy in the cloud
    /// have one, one entry for each.
    pub const REPOSITORY_KEY_PREFIX: &str = "repository.";

    /// The key of the record of the git folder at `git`.
    pub fn repository_key(git: &str) -> String {
        format!("{REPOSITORY_KEY_PREFIX}{:016x}", hash_of(git))
    }

    /// FNV-1a: stable across builds, with no dependency.
    fn hash_of(path: &str) -> u64 {
        path.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
    }

    /// The value of an upload record: the local path on the first line,
    /// then one line for each upload, newest first: its op-id, the
    /// content hash of what it sent, and the time in milliseconds when
    /// it was recorded, which it left after.
    pub fn upload_record_value(local_path: &str, uploads: &[(String, String, i64)]) -> String {
        let mut value = local_path.to_string();
        for (op_id, content_hash, recorded_at_ms) in uploads {
            value.push('\n');
            value.push_str(op_id);
            value.push(' ');
            value.push_str(content_hash);
            value.push(' ');
            value.push_str(&recorded_at_ms.to_string());
        }
        value
    }

    /// One upload of an upload record: its op-id, the content hash of
    /// what it sent, and when it was recorded, in milliseconds since
    /// the Unix epoch.
    pub type RecordedUpload<'a> = (&'a str, &'a str, i64);

    /// The path and the uploads of an upload record; `None` for a value
    /// that is not one.
    pub fn parse_upload_record(value: &str) -> Option<(&str, Vec<RecordedUpload<'_>>)> {
        let mut lines = value.split('\n');
        let path = lines.next().filter(|path| !path.is_empty())?;
        let uploads = lines
            .map(|line| {
                let mut fields = line.split(' ');
                let upload = (fields.next()?, fields.next()?, fields.next()?.parse().ok()?);
                fields.next().is_none().then_some(upload)
            })
            .collect::<Option<Vec<_>>>()?;
        Some((path, uploads))
    }
}

pub mod config {
    /// The `code` of a command that shows nothing because `vapor.json`
    /// cannot be read, so that it names no profile.
    pub const REFUSAL_UNREADABLE: &str = "configuration-unreadable";

    /// Top-level keys recognized in `vapor.json`. Mirrors the Swift
    /// `VaporConfigurationStore` keyspace; AGENTS.md §8.6 mandates
    /// centralization so the CLI and the macOS app cannot drift.
    pub const KEY_AUTO_LAUNCH: &str = "autoLaunch";
    pub const KEY_USE_GITIGNORE: &str = "useGitignore";
    pub const KEY_USE_VAPORIGNORE: &str = "useVaporignore";
    /// The local sync root: the folder on this device that Vapor keeps
    /// in step with `cloudRoot`.
    pub const KEY_LOCAL_ROOT: &str = "localRoot";
    /// The cloud sync root: the folder on the provider side (a local
    /// directory when the provider is `filesystem`).
    pub const KEY_CLOUD_ROOT: &str = "cloudRoot";
    pub const KEY_PRE_IGNORE_RULES: &str = "preIgnoreRules";
    pub const KEY_POST_IGNORE_RULES: &str = "postIgnoreRules";
    pub const KEY_LANGUAGE: &str = "language";
    pub const KEY_TIMELINE_LIMIT: &str = "timelineLimit";
    /// Provider selection: `filesystem` (the default) or
    /// `gdrive`. See `provider::*` for the accepted values.
    pub const KEY_PROVIDER: &str = "provider";
    /// Sync direction selector: `two-way` (default),
    /// `pull-only`, `push-only`. See `sync_mode::*` and
    /// `docs/architecture/sync-modes.md`.
    pub const KEY_SYNC_MODE: &str = "syncMode";
    /// Stable per-device identifier used by the keep-both conflict
    /// suffix. Derived from the hostname at first run, persisted
    /// here, and never silently regenerated.
    pub const KEY_DEVICE_ID: &str = "deviceId";
    /// Profile array. Each entry is an object with the
    /// `profile::KEY_*` fields; absent means the single implicit
    /// profile assembled from the top-level settings.
    pub const KEY_PROFILES: &str = "profiles";
    /// User resource-budget group; object with the
    /// `resource_limits::KEY_*` fields.
    pub const KEY_RESOURCE_LIMITS: &str = "resourceLimits";
    /// Idle-boost group; object with the `idle_boost::KEY_*`
    /// fields.
    pub const KEY_IDLE_BOOST: &str = "idleBoost";
    /// Trash group; object with the `trash::KEY_*` fields.
    pub const KEY_TRASH: &str = "trash";
    /// Who counts as a user at the device on a host that gives no
    /// input signal: `auto`, `always`, or `never`. See
    /// `user_activity::*`.
    pub const KEY_USER_ACTIVITY: &str = "userActivity";
    /// Whether the device stays awake while files move and it is plugged
    /// in. The screen can go off, and a closed lid still means sleep.
    pub const KEY_KEEP_AWAKE: &str = "keepAwake";

    /// Keys a running daemon applies at its first tick after the file
    /// changed, without a restart. The CLI tells the user which class a
    /// key falls in after `config set`.
    pub const LIVE_RELOAD_KEYS: &[&str] = &[
        KEY_USE_GITIGNORE,
        KEY_USE_VAPORIGNORE,
        KEY_PRE_IGNORE_RULES,
        KEY_POST_IGNORE_RULES,
        KEY_TIMELINE_LIMIT,
        KEY_RESOURCE_LIMITS,
        KEY_IDLE_BOOST,
        KEY_TRASH,
        KEY_USER_ACTIVITY,
        KEY_KEEP_AWAKE,
        // The profile set and the scope of each profile: roots,
        // provider, direction. A profile that is added, removed,
        // enabled, disabled, or renamed is started, ended, or renamed.
        // A profile whose scope changed is ended and composed again;
        // the other profiles go on.
        KEY_LOCAL_ROOT,
        KEY_CLOUD_ROOT,
        KEY_PROVIDER,
        KEY_SYNC_MODE,
        KEY_PROFILES,
    ];

    /// Keys that take effect on the next daemon start; a running daemon
    /// reports them as `restartRequired` in status until it is
    /// restarted.
    pub const RESTART_REQUIRED_KEYS: &[&str] = &[KEY_DEVICE_ID];

    /// Every recognized key in one slice. Kept in lockstep with the
    /// `KEY_*` constants above; the CLI uses this for `validate_key`.
    pub const ALL_KEYS: &[&str] = &[
        KEY_AUTO_LAUNCH,
        KEY_USE_GITIGNORE,
        KEY_USE_VAPORIGNORE,
        KEY_LOCAL_ROOT,
        KEY_CLOUD_ROOT,
        KEY_PRE_IGNORE_RULES,
        KEY_POST_IGNORE_RULES,
        KEY_LANGUAGE,
        KEY_TIMELINE_LIMIT,
        KEY_PROVIDER,
        KEY_SYNC_MODE,
        KEY_DEVICE_ID,
        KEY_PROFILES,
        KEY_RESOURCE_LIMITS,
        KEY_IDLE_BOOST,
        KEY_TRASH,
        KEY_USER_ACTIVITY,
        KEY_KEEP_AWAKE,
    ];

    /// Default values for the config keys whose defaults are not already
    /// hosted by another constants module (`filtering::*` owns the
    /// directory + ignore-rule defaults). Mirrored by the Swift
    /// `VaporConstants.Defaults` per AGENTS.md §8.6: the Rust side is
    /// the source of truth.
    pub const DEFAULT_AUTO_LAUNCH: bool = true;
    pub const DEFAULT_USE_GITIGNORE: bool = true;
    pub const DEFAULT_USE_VAPORIGNORE: bool = true;
    pub const DEFAULT_LANGUAGE: &str = "en";
    pub const DEFAULT_TIMELINE_LIMIT: i64 = 1_000;
    pub const DEFAULT_KEEP_AWAKE: bool = true;
    /// The most entries that each list of the timeline keeps: the
    /// events, and the synced files of one profile. The timeline
    /// answers `vapor timeline` in one IPC frame, and a frame has a
    /// size limit: a larger list could not be read back.
    pub const MAX_TIMELINE_LIMIT: i64 = 10_000;
}

pub mod provider {
    /// Bytes one transfer step moves unless the provider chooses its
    /// own chunk size. The engine checks the throttle gates and the
    /// bandwidth bucket between two steps.
    pub const TRANSFER_STEP_BYTES: u64 = 8 * 1024 * 1024;
    /// Accepted `provider` config values. `filesystem` is the
    /// default; when selected, `cloudRoot` is
    /// reinterpreted as an absolute local directory that plays the role
    /// of the cloud side. `gdrive` selects the real cloud provider.
    pub const FILESYSTEM: &str = "filesystem";
    pub const GDRIVE: &str = "gdrive";
    pub const DEFAULT: &str = FILESYSTEM;
    pub const ALL: &[&str] = &[FILESYSTEM, GDRIVE];
    /// Providers whose profiles sign in (`vapor auth login`); the rest
    /// need no credentials.
    pub const SIGN_IN_REQUIRED: &[&str] = &[GDRIVE];

    /// The name of a provider kind as a user reads it. A kind that
    /// Vapor does not have shows as it is written.
    pub fn display_name(kind: &str) -> &str {
        match kind {
            FILESYSTEM => "Filesystem",
            GDRIVE => "Google Drive",
            other => other,
        }
    }

    /// Extended-attribute name carrying the daemon's operation id on
    /// files the daemon itself wrote (self-write loop prevention).
    /// Doubles as the NTFS ADS stream name once Windows support lands.
    pub const OP_ID_XATTR_NAME: &str = "sh.arn.vapor.op-id";
    /// Side-file suffix used when xattr writes are unavailable
    /// (`ENOTSUP`/`EACCES`/`EROFS`) per `data-flow.md §Loop prevention`:
    /// the fallback for `{path}` is `{path}.vapor-meta.json`. Providers
    /// must hide these from enumeration and changes feeds.
    pub const OP_ID_SIDE_FILE_SUFFIX: &str = ".vapor-meta.json";
    /// Durable state key prefix for provider changes-feed cursors; the
    /// profile id is appended (`provider.changes_cursor.<profile_id>`).
    pub const CHANGES_CURSOR_STATE_KEY_PREFIX: &str = "provider.changes_cursor.";
    /// Durable state key prefix for the work a provider still owes
    /// after a write (`Provider::take_follow_up_changes`). One entry
    /// holds one record; a hash of the record is appended.
    pub const FOLLOW_UP_STATE_KEY_PREFIX: &str = "provider.follow_up.";
    /// The most follow-up records one profile stores. A record over
    /// this number is not stored: its work still runs, and a stop of
    /// the daemon loses it.
    pub const FOLLOW_UPS_STORED_MAX: usize = 10_000;
    /// Prefix of the hidden temp files the filesystem provider (and the
    /// engine's local apply path) write before an atomic rename. Both
    /// enumeration and every changes feed hide these; the local ingest
    /// path filter drops them unconditionally.
    pub const TEMP_FILE_PREFIX: &str = ".vapor-tmp-";
    /// The AppleDouble file of such a temp file. On a volume that keeps no
    /// extended attributes (NFS, exFAT), macOS writes the tag of the file
    /// into it.
    pub const TEMP_FILE_APPLE_DOUBLE_PREFIX: &str = "._.vapor-tmp-";
    /// The time between two rounds of looks at a cloud folder on a network
    /// share, where no event tells what another device changed. macOS keeps
    /// an old answer about a folder on SMB for 29.9 seconds (measured), so a
    /// round that comes later asks the server.
    pub const SHARE_LOOKS_SECONDS: u64 = 35;
    /// The same while the device is under load (`Throttled`).
    pub const SHARE_LOOKS_SLOW_SECONDS: u64 = 120;
    /// The folders that one round looks at. A larger cloud folder takes
    /// more rounds.
    pub const SHARE_LOOKS_PER_ROUND: usize = 500;
    /// The folders, and the files, that changed a short time ago and that
    /// each round looks at first.
    pub const SHARE_BUSY_MAX: usize = 100;
    pub const SHARE_BUSY_SECONDS: u64 = 10 * 60;
    /// What one round lists in turn, counted in files: about 100 KB. A
    /// folder costs as much as [`SHARE_FOLDER_WEIGHT`] files.
    pub const SHARE_LISTED_PER_ROUND: usize = 600;
    pub const SHARE_FOLDER_WEIGHT: usize = 7;
    /// How long one poll looks at a share. The next poll goes on with the
    /// round, and a change of this device is not held up by it.
    pub const SHARE_LOOKS_PER_POLL_MILLIS: u64 = 400;
    /// The text of the file that claims a name in a cloud folder on a
    /// network share, up to the id of the claim: 32 hex digits and a line
    /// end follow. Every Vapor knows a claim by these bytes, so a change
    /// of the text makes the claims of older versions files of the user.
    pub const NAME_CLAIM_TEXT: &str = "Vapor is putting a file here. If this text stays, the device that sends the file has stopped.\nid ";
    /// The start of the name of the empty file that keeps a folder in
    /// place while a move goes into it, on a disk that would lose the
    /// file with the folder. It starts with [`TEMP_FILE_PREFIX`], and it
    /// is there for the moment of the move.
    pub const HOLD_FILE_PREFIX: &str = ".vapor-tmp-hold-";
    /// The root identity marker written once into a sync root when a
    /// profile adopts it (`docs/architecture/data-flow.md` §Root
    /// identity). Hidden from enumeration, feeds, and local ingest
    /// like the other internal names; never synced.
    pub const ROOT_MARKER_FILE_NAME: &str = ".vapor-root";
    /// The name of the marker in other capitals. A disk that takes the two
    /// for one name finds the marker by it.
    pub const ROOT_MARKER_IN_CAPITALS: &str = ".VAPOR-ROOT";
    /// Where a backend that is a folder on a disk keeps what a deletion
    /// removes from it: under the hidden `.vapor` directory of the
    /// cloud root, one folder for each day (`2026-11-29`), with the
    /// path that the file had. A cloud API has a trash of its own.
    pub const CLOUD_TRASH_DIRECTORY: &str = "cloud-trash";
    /// The folder of the cloud trash where a compared deletion keeps
    /// its file until the comparison ends: one folder for each install
    /// and profile in it. It is no day, so no reader of the trash lists
    /// it.
    pub const CLOUD_TRASH_COMPARING_DIRECTORY: &str = "comparing";
    /// How many folders of its own a deleted file is tried in when its
    /// place under the day of the cloud trash is taken.
    pub const CLOUD_TRASH_PLACE_ATTEMPTS: u8 = 8;
    /// For how long one reading of the mounts of the host says that a
    /// path of a cloud folder on a disk is on no disk mounted inside
    /// it. The engine asks for each intent on its tick thread; the
    /// length of a tick, so the list is read one time a tick for the
    /// paths that are on no such disk. A disk that came since the
    /// reading is found by the device check of the call that would
    /// touch it. A path that the reading puts on a disk is asked about
    /// again at once: the disk can have left.
    pub const MOUNT_TABLE_MAX_AGE_MILLIS: u64 = 250;
    /// A hidden `TEMP_FILE_PREFIX` staging file older than this is
    /// orphaned crash residue (an interrupted upload/download stage), not
    /// an in-flight transfer, and is reaped so it cannot accumulate in the
    /// user's folder across repeated unclean shutdowns. Conservative so a
    /// legitimately long, throttle-paused transfer's temp is never reaped.
    pub const STALE_TEMP_FILE_MAX_AGE_MILLIS: u64 = 24 * 60 * 60 * 1_000;
    /// Bounded in-memory ring size of the filesystem provider's changes
    /// feed. A cursor older than the ring floor reports `CursorExpired`,
    /// which forces a reconcile instead of silently missing changes.
    pub const CHANGES_FEED_RING_MAX_EVENTS: usize = 8_192;
    /// The most folders and folder entries that one poll of the
    /// filesystem provider's changes feed reads to keep the prints of
    /// folders, by which it reports a renamed folder as one move. A
    /// folder past the bound loses the evidence of its entries until a
    /// listing reads it.
    pub const CHANGES_FEED_FOLDER_READS_PER_POLL: usize = 32;
    pub const CHANGES_FEED_NAMES_READ_PER_POLL: usize = 4_096;
    /// The most names that the changes feed reads in one look at a
    /// folder that appeared, to tell whether it is a removed folder
    /// under another name. A look counts in the folders of a poll and
    /// not in its names: with no look the folder is walked, which reads
    /// the same names and more. A read of a folder took 1 300 to 2 300
    /// names each millisecond (release build, warm cache, a Mac with
    /// Apple silicon), so one look takes about 50 ms at most.
    pub const CHANGES_FEED_NAMES_READ_PER_LOOK: usize = 65_536;
    /// The most folder prints that the changes feed keeps, about 43
    /// bytes each. A folder past it gets no print.
    pub const CHANGES_FEED_FOLDER_PRINTS_MAX: usize = 200_000;
    /// Per-socket read/write timeout for the native HTTP transport. A
    /// black-holed connection (Wi-Fi switch, dropped NAT flow) must not
    /// hold a provider worker for ever: a stalled read surfaces as a
    /// transient error the retry machinery handles.
    pub const HTTP_SOCKET_TIMEOUT_SECONDS: u64 = 120;
    /// Connect timeout for the native HTTP transport.
    pub const HTTP_CONNECT_TIMEOUT_SECONDS: u64 = 30;
    /// How long the HTTP transport goes on with the proxy it last read
    /// before it reads the proxy settings again. A device that moves to
    /// another network follows within this time.
    pub const HTTP_PROXY_RECHECK_SECONDS: u64 = 30;
    /// The longest proxy auto-configuration script the HTTP transport
    /// reads. A script is a few kilobytes.
    pub const HTTP_PROXY_SCRIPT_MAX_BYTES: u64 = 1024 * 1024;
    /// How long a request waits for the first read of a script at the
    /// address that automatic proxy discovery gave, before it goes
    /// directly. The read goes on, and a script that arrives late is
    /// used. The system names such an address on a network that has no
    /// script too, and there a server that never answers would hold the
    /// first request for the whole read.
    pub const HTTP_PROXY_DISCOVERY_WAIT_SECONDS: u64 = 1;
    /// How long a request waits for the answer of a proxy
    /// auto-configuration script before it goes directly. The run stays
    /// open, and a late answer is used.
    pub const HTTP_PROXY_SCRIPT_TIMEOUT_SECONDS: u64 = 5;
    /// How long no proxy auto-configuration script runs after one gave
    /// no answer in time, unless that run answers late. The system runs
    /// a script in a process of its own and cannot be told to stop it,
    /// so a script that never ends costs a core of that process until
    /// the system ends it. This bounds how often Vapor starts one.
    pub const HTTP_PROXY_SCRIPT_PAUSE_SECONDS: u64 = 3600;
    /// How long the thread of a proxy auto-configuration script run
    /// waits for the system. At this limit it ends the run, which gives
    /// a failure. The system ends a script that never ends after about
    /// 2 minutes; the limit is for a system that does not, and it is
    /// shorter than the pause, so the one thread of an open run has
    /// ended before another run can start.
    pub const HTTP_PROXY_SCRIPT_RUN_LIMIT_SECONDS: u64 = 600;
    /// After a certificate of an unknown issuer, the HTTP transport
    /// reads the certificate authorities of the system again, at most
    /// once in this time. An authority that an administrator added
    /// while the daemon runs is trusted with no restart.
    pub const HTTP_ROOTS_REREAD_SECONDS: u64 = 600;
    /// Hard cap on a single HTTP response body. Reading one extra byte
    /// past this and erroring (rather than silently truncating) keeps a
    /// mis-ranged full-file download from completing as a corrupt file.
    pub const MAX_HTTP_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;
    /// How long `vapor auth login` waits for the browser consent before
    /// giving up: long enough for a person who was called away from
    /// the consent page.
    pub const BROWSER_SIGN_IN_TIMEOUT_SECONDS: u64 = 30 * 60;
    /// How long the address of a sign-in that timed out still answers
    /// the browser, with a page that says to sign in again. The consent
    /// page of the provider stays open in the browser and looks alive
    /// long after nobody waits for it.
    pub const EXPIRED_SIGN_IN_PAGE_SECONDS: u64 = 24 * 60 * 60;
}

/// What a request of a provider to its cloud did (`requests[].kind` in
/// the row of a profile in status).
pub mod request_kind {
    /// A list of the objects of a folder, or of the objects that match
    /// a query.
    pub const LIST: &str = "list";
    /// A read of the metadata of one object.
    pub const GET: &str = "get";
    /// A read of the bytes of a file.
    pub const DOWNLOAD: &str = "download";
    /// A write of the bytes of a file, or a part of one.
    pub const UPLOAD: &str = "upload";
    /// A new object with no bytes: a folder, or a copy.
    pub const CREATE: &str = "create";
    /// A change of the metadata of an object: a name, a place, the
    /// trash.
    pub const UPDATE: &str = "update";
    pub const DELETE: &str = "delete";
    /// A read of the changes feed.
    pub const CHANGES: &str = "changes";
    pub const OTHER: &str = "other";
    /// Every kind, in the order in which the statistics count them.
    pub const ALL: [&str; 9] = [
        LIST, GET, DOWNLOAD, UPLOAD, CREATE, UPDATE, DELETE, CHANGES, OTHER,
    ];
}

pub mod profile {
    /// Keys of each object in the top-level `profiles` array.
    /// A profile inherits any unset override-capable field from the
    /// top-level configuration.
    pub const KEY_ID: &str = "id";
    pub const KEY_NAME: &str = "name";
    pub const KEY_PROVIDER: &str = "provider";
    pub const KEY_LOCAL_ROOT: &str = "localRoot";
    pub const KEY_CLOUD_ROOT: &str = "cloudRoot";
    pub const KEY_SYNC_MODE: &str = "syncMode";
    pub const KEY_ENABLED: &str = "enabled";
    /// Partial overrides of the top-level groups of the same name.
    pub const KEY_RESOURCE_LIMITS: &str = super::config::KEY_RESOURCE_LIMITS;
    pub const KEY_IDLE_BOOST: &str = super::config::KEY_IDLE_BOOST;
    pub const ALL_KEYS: &[&str] = &[
        KEY_ID,
        KEY_NAME,
        KEY_PROVIDER,
        KEY_LOCAL_ROOT,
        KEY_CLOUD_ROOT,
        KEY_SYNC_MODE,
        KEY_ENABLED,
        KEY_RESOURCE_LIMITS,
        KEY_IDLE_BOOST,
    ];
    /// The id of the first profile: what the setup and the first
    /// `vapor profiles add` write, and the implicit profile of a file
    /// with no `profiles` array. Its state database sits in `state/`
    /// itself.
    pub const DEFAULT_PROFILE_ID: &str = "main";
    /// The name that the first profile shows until the user gives it
    /// another one. Every other profile with no name shows its id.
    pub const DEFAULT_PROFILE_NAME: &str = "Main";
    /// Profile ids must be short filesystem-safe slugs: they name the
    /// per-profile durable state directory and namespace secrets.
    pub const MAX_PROFILE_ID_LENGTH: usize = 32;

    /// Why `vapor profiles` refused a request, as the `code` of its JSON
    /// names it. No profile has the id.
    pub const REFUSED_UNKNOWN: &str = "profile-unknown";
    /// The cloud folder of the profile has no page on the web, or Vapor did
    /// not reach it yet.
    pub const REFUSED_NO_LINK: &str = "profile-no-link";
    /// A removal needs `--yes`, or a person at a terminal.
    pub const REFUSED_UNCONFIRMED: &str = "removal-unconfirmed";
    /// The order of a removal, or `vapor.json`, could not be written.
    /// The profile is whole.
    pub const REFUSED_NOT_WRITTEN: &str = "removal-not-written";
    /// A profile with this id was removed, and the removal is not over.
    pub const REFUSED_REMOVAL_OPEN: &str = "removal-open";
    /// The profile could not be read or written, for a cause that has no
    /// code of its own. The message names it.
    pub const REFUSED_FAILED: &str = "profile-failed";

    /// What the removal of a profile waits for, as the `code` of its
    /// `waitsFor` names it: the last call of the profile to its
    /// provider, or the end of its runtime.
    pub const REMOVAL_WAITS_FOR_WORK: &str = "work";
    /// A file of its sync state that the system does not let Vapor
    /// delete.
    pub const REMOVAL_WAITS_FOR_STATE: &str = "state";
    /// A secret store that does not delete its sign-in now.
    pub const REMOVAL_WAITS_FOR_SIGN_IN: &str = "sign-in";

    /// How long after its first step `vapor profiles remove` still waits
    /// for a daemon that runs to carry the removal out. The daemon goes
    /// on after it.
    pub const REMOVAL_WAIT_SECONDS: u64 = 20;
    /// How long after its first step the command answers at the latest,
    /// when it carries the removal out itself. The Mac app ends a command
    /// after 30 seconds.
    pub const REMOVAL_ANSWER_SECONDS: u64 = 25;
    /// How often it looks meanwhile.
    pub const REMOVAL_LOOK_MILLIS: u64 = 100;
    /// How long a removal waits for a disk of the profile: for the list
    /// of what its trash holds, and for the cloud folders that get back
    /// what a stopped deletion took out.
    pub const REMOVAL_DISK_WAIT_SECONDS: u64 = 5;
}

pub mod resource_limits {
    /// Keys of the `resourceLimits` config group: hard user
    /// ceilings on the daemon's device impact, all `1..=100` percent.
    pub const KEY_CPU_PERCENT: &str = "cpuPercent";
    pub const KEY_MEMORY_PERCENT: &str = "memoryPercent";
    pub const KEY_BANDWIDTH_PERCENT: &str = "bandwidthPercent";
    /// Optional hard ceiling on concurrent uploads and on concurrent
    /// downloads (each direction separately). Absent means automatic:
    /// the throttle ladder derives the ceiling from the machine's core
    /// count. Clamped into `1..=16`.
    pub const KEY_CONCURRENT_TRANSFERS: &str = "concurrentTransfers";
    pub const ALL_KEYS: &[&str] = &[
        KEY_CPU_PERCENT,
        KEY_MEMORY_PERCENT,
        KEY_BANDWIDTH_PERCENT,
        KEY_CONCURRENT_TRANSFERS,
    ];
    pub const DEFAULT_CPU_PERCENT: u8 = 15;
    pub const DEFAULT_MEMORY_PERCENT: u8 = 10;
    pub const DEFAULT_BANDWIDTH_PERCENT: u8 = 25;
    pub const MIN_PERCENT: u8 = 1;
    pub const MAX_PERCENT: u8 = 100;
    pub const MIN_CONCURRENT_TRANSFERS: usize = 1;
    pub const MAX_CONCURRENT_TRANSFERS: usize = 16;
}

pub mod idle_boost {
    /// Keys of the `idleBoost` config group: optional dynamic
    /// headroom expansion while the device is verifiably idle. The
    /// three percentages are the raised ceilings that replace the
    /// `resourceLimits` ones while boost is active.
    pub const KEY_ENABLED: &str = "enabled";
    pub const KEY_MIN_IDLE_SECONDS: &str = "minIdleSeconds";
    pub const KEY_CPU_PERCENT: &str = "cpuPercent";
    pub const KEY_MEMORY_PERCENT: &str = "memoryPercent";
    pub const KEY_BANDWIDTH_PERCENT: &str = "bandwidthPercent";
    pub const KEY_HEADROOM_CPU_PERCENT: &str = "headroomCpuPercent";
    pub const KEY_RAMP_UP_SECONDS: &str = "rampUpSeconds";
    pub const KEY_RAMP_DOWN_SECONDS: &str = "rampDownSeconds";
    pub const ALL_KEYS: &[&str] = &[
        KEY_ENABLED,
        KEY_MIN_IDLE_SECONDS,
        KEY_CPU_PERCENT,
        KEY_MEMORY_PERCENT,
        KEY_BANDWIDTH_PERCENT,
        KEY_HEADROOM_CPU_PERCENT,
        KEY_RAMP_UP_SECONDS,
        KEY_RAMP_DOWN_SECONDS,
    ];
    pub const DEFAULT_ENABLED: bool = true;
    pub const DEFAULT_MIN_IDLE_SECONDS: u64 = 300;
    pub const DEFAULT_CPU_PERCENT: u8 = 50;
    pub const DEFAULT_MEMORY_PERCENT: u8 = 20;
    pub const DEFAULT_BANDWIDTH_PERCENT: u8 = 80;
    /// Non-Vapor utilization must stay at or below this for boost to
    /// engage (per-resource headroom gate).
    pub const DEFAULT_HEADROOM_CPU_PERCENT: u8 = 30;
    pub const DEFAULT_RAMP_UP_SECONDS: u64 = 30;
    /// Must stay <= ramp-up so activity resumption is non-invasive
    /// (`data-flow.md §User resource budgets`).
    pub const DEFAULT_RAMP_DOWN_SECONDS: u64 = 10;
    /// The shortest ramp, up or down: a ramp of no time has no slope.
    pub const MIN_RAMP_SECONDS: u64 = 1;
}

/// The old files that wait for the question whether a program still has them
/// open.
pub mod files_aside {
    /// The least time between two questions. Each one looks at every process
    /// of the user, which takes about 0.1 s of CPU.
    pub const PASS_INTERVAL_SECONDS: u64 = 3;
    /// A host with many processes needs more processor time for a question. The
    /// next one then waits this many times as long, so that the questions stay
    /// below 2% of one core.
    pub const PASS_INTERVAL_OF_ITS_TIME: u32 = 50;
    /// How many files of a folder go into one question, so that a folder of
    /// any size takes little memory.
    pub const MOST_FILES_OF_A_QUESTION: usize = 10_000;
    /// The same for the files that wait. Each question is followed by the end
    /// of its files, so none of them stays long without a new one.
    pub const MOST_FILES_OF_A_PASS: usize = 1_000;
    /// After this many passes that could not end one file, the log says it.
    pub const PASSES_BEFORE_A_WARNING: u32 = 5;
    /// What the name of a conflict copy says in place of the device, when
    /// the profile of the file is gone.
    pub const COPY_OF_A_REMOVED_PROFILE: &str = "replaced";
    /// How long a file is looked for whose folder is not at its path any
    /// more. A scan finds it when the folder has another name.
    pub const MISSING_SECONDS: u64 = 600;
    /// How long the starts look for a file that waited in a folder which the
    /// profile had before, from the first one that does not find it. Its
    /// disk can be away.
    pub const MISSING_ELSEWHERE_SECONDS: u64 = 30 * 24 * 60 * 60;
    /// How long the stop of a profile waits for a question that runs.
    pub const STOP_WAITS_SECONDS: u64 = 2;
}

pub mod trash {
    /// Keys of the `trash` config group. Every file Vapor itself
    /// removes on this device (a delete that arrived from the cloud,
    /// a mirror removal in `pull-only`) goes to a trash instead of
    /// being unlinked, so a wrong deletion can be undone here without
    /// the cloud's own trash.
    pub const KEY_ENABLED: &str = "enabled";
    /// Days a managed-trash entry is kept before the daemon purges it.
    pub const KEY_RETENTION_DAYS: &str = "retentionDays";
    /// Try the user's own trash (the Finder's Trash on macOS) first and
    /// fall back to the managed trash when that fails.
    pub const KEY_USE_SYSTEM: &str = "useSystem";
    pub const ALL_KEYS: &[&str] = &[KEY_ENABLED, KEY_RETENTION_DAYS, KEY_USE_SYSTEM];
    pub const DEFAULT_ENABLED: bool = true;
    pub const DEFAULT_RETENTION_DAYS: u32 = 7;
    pub const DEFAULT_USE_SYSTEM: bool = false;
    /// How often a running daemon looks for expired entries.
    pub const PURGE_INTERVAL_SECONDS: u64 = 1_800;
    /// An entry with its `meta.json` and no payload is what a discard
    /// leaves when it is cut off between its two steps. It is removed
    /// once it is this old, so a discard in flight is never taken for
    /// one.
    pub const ENTRY_WITHOUT_PAYLOAD_SECONDS: u64 = 3_600;
    /// Why an item is in the trash; recorded in `meta.json` and shown by
    /// `vapor trash list`. A `*-delete` name says where the delete came
    /// from: a delete made in the cloud, or a mirror removing what its
    /// source does not have.
    pub const REASON_CLOUD_DELETE: &str = "cloud-delete";
    pub const REASON_MIRROR_DELETE: &str = "mirror-delete";
    /// A version of a conflicted file the user did not keep.
    pub const REASON_CONFLICT: &str = "conflict";
    /// The version of a file that a newer one from the cloud took the place
    /// of, while a program could still write into it.
    pub const REASON_REPLACED: &str = "replaced";
    /// Why `vapor trash empty` or `vapor trash restore` refused, as the
    /// `code` of its JSON names it.
    pub const REFUSED_CHANGED: &str = "trash-changed";
    pub const REFUSED_IN_USE: &str = "trash-in-use";
    pub const REFUSED_GONE: &str = "trash-gone";
    pub const REFUSED_BLOCKED: &str = "trash-blocked";
    pub const REFUSED_RESTORE: &str = "trash-restore-failed";
    /// The profile is `pull-only`: this device restores nothing, and
    /// deletes nothing in the cloud.
    pub const REFUSED_PULL_ONLY: &str = "trash-pull-only";
}

pub mod sync_mode {
    /// Accepted `syncMode` config values. The names describe the
    /// direction from the local device's perspective; see
    /// `docs/architecture/sync-modes.md`.
    pub const TWO_WAY: &str = "two-way";
    pub const PULL_ONLY: &str = "pull-only";
    pub const PUSH_ONLY: &str = "push-only";
    pub const DEFAULT: &str = TWO_WAY;
    pub const ALL: &[&str] = &[TWO_WAY, PULL_ONLY, PUSH_ONLY];
}

pub mod user_activity {
    /// Accepted `userActivity` config values. They apply on a host that
    /// gives no input signal: a daemon on a Mac with no window-server
    /// session, and every Linux host until its input reading exists. A
    /// host that reads its keyboard and pointer keeps that reading, and
    /// Windows reads neither input nor this key yet.
    ///
    /// The reading of the host: a host with no desktop counts nobody
    /// at the device, a Linux desktop counts a user.
    pub const AUTO: &str = "auto";
    /// A user is always at the device: sync runs at the pace of a user
    /// at the keyboard, and idle boost stays off.
    pub const ALWAYS: &str = "always";
    /// Nobody is at the device: idle boost may run.
    pub const NEVER: &str = "never";
    pub const DEFAULT: &str = AUTO;
    pub const ALL: &[&str] = &[AUTO, ALWAYS, NEVER];
}

/// The names every user-facing surface prints: values in `--json`
/// output, in the IPC status, in the timeline, and in the options a
/// command accepts. Every value is kebab-case and every JSON key is
/// camelCase, on every surface; the Swift mirror in
/// `apps/macos/Sources/VaporCore/VaporConstants.swift` repeats the ones
/// the app reads.
pub mod run_state {
    pub const STARTING: &str = "starting";
    pub const RUNNING: &str = "running";
    pub const PAUSED: &str = "paused";
    pub const ERROR: &str = "error";
    /// No sync profile exists yet: the daemon is up and syncs nothing.
    pub const UNCONFIGURED: &str = "unconfigured";
}

pub mod throttle_state {
    /// The device is idle: queued work drains at full width.
    pub const IDLE: &str = "idle";
    /// Some load, battery power, or mild heat: reduced width.
    pub const LIGHT: &str = "light";
    /// Heavy load, a user at the keyboard, serious heat, Low Power
    /// Mode, or an almost full disk: the narrowest width that still
    /// syncs. Scans run.
    pub const THROTTLED: &str = "throttled";
    /// Critical heat: transfers and hashing stop; changes are still
    /// recorded.
    pub const SUSPENDED: &str = "suspended";
}

/// What the whole-scope reconcile is doing (`reconcile.state` in status).
pub mod reconcile_state {
    pub const IDLE: &str = "idle";
    pub const WAITING: &str = "waiting";
    pub const RUNNING: &str = "running";
}

/// Where idle boost is (`idleBoostState`).
pub mod idle_boost_state {
    pub const OFF: &str = "off";
    pub const RAMPING_UP: &str = "ramping-up";
    pub const ACTIVE: &str = "active";
    pub const RAMPING_DOWN: &str = "ramping-down";
}

/// The work items `vapor diagnostics` lists: what each one does
/// (`action`) and where it is (`stage`). A `*-delete` action names the
/// side the delete was made on: `local-delete` carries a delete made on
/// this device to the cloud, `cloud-delete` applies a delete made in the
/// cloud to this device.
pub mod intent {
    pub const ACTION_UPLOAD: &str = "upload";
    pub const ACTION_DOWNLOAD: &str = "download";
    pub const ACTION_RENAME: &str = "rename";
    pub const ACTION_LOCAL_DELETE: &str = "local-delete";
    pub const ACTION_CLOUD_DELETE: &str = "cloud-delete";
    pub const ACTION_RECONCILE: &str = "reconcile";
    pub const ACTION_COMPARE: &str = "compare";

    pub const STAGE_QUEUED: &str = "queued";
    pub const STAGE_RETRYING: &str = "retrying";
    pub const STAGE_PLANNING: &str = "planning";
    pub const STAGE_WAITING_TO_HASH: &str = "waiting-to-hash";
    pub const STAGE_HASHING: &str = "hashing";
    pub const STAGE_WAITING_TO_UPLOAD: &str = "waiting-to-upload";
    pub const STAGE_UPLOADING: &str = "uploading";
    pub const STAGE_WAITING_TO_DOWNLOAD: &str = "waiting-to-download";
    pub const STAGE_DOWNLOADING: &str = "downloading";
}

/// A git repository that Vapor reads itself, and one with an old copy in the cloud.
pub mod repository {
    /// The name of the other side for the commits that it alone names, when no device of Vapor
    /// wrote them.
    pub const UNKNOWN_DEVICE: &str = "cloud";
    /// When a worker looks at both sides: after a change of one, and with none.
    pub const LOOKS_AFTER_A_CHANGE_SECONDS: u64 = 5;
    pub const LOOKS_AGAIN_SECONDS: u64 = 60;
    /// How often a `HEAD` waits for the empty folders that git needs next to it.
    pub const TRIES_FOR_A_FOLDER_AT_MOST: u32 = 3;
    /// For how long the files of a repository go one by one, before a worker looks again
    /// whether it can decide over them.
    pub const GOES_FILE_BY_FILE_SECONDS: u64 = 600;
    /// After this long a repository whose worker fails counts as blocked, and the status says
    /// where to look.
    pub const SHOWN_AFTER_SECONDS: u64 = 600;
    /// How many names a commit is offered on this device: `main`, `main-2`, and so on.
    pub const NAMES_TRIED_AT_MOST: usize = 1_000;
    /// How often a ref that keeps a commit gets another name, when the cloud takes it under none.
    pub const NAMES_FOR_A_REF_AT_MOST: usize = 3;
    /// How long a commit that the cloud names can stay away with no download of an object in
    /// the queue, before Vapor goes on without it.
    pub const OBJECTS_COME_WITHIN_SECONDS: u64 = 120;
    /// What a look at a history reads at most: commits, bytes of one object, and how many
    /// changes of others make one.
    pub const COMMITS_READ_AT_MOST: usize = 10_000;
    pub const OBJECT_BYTES_AT_MOST: u64 = 16 * 1024 * 1024;
    pub const CHANGES_OF_AN_OBJECT_AT_MOST: usize = 4_096;
    /// How many packs one look opens, and how many trees.
    pub const PACKS_OPENED_AT_MOST: usize = 100_000;
    pub const TREES_READ_AT_MOST: usize = 100_000;
    /// The bytes of an index, and of all its paths.
    pub const INDEX_BYTES_AT_MOST: u64 = 256 * 1024 * 1024;
    /// No system gives a file a longer path.
    pub const PATH_BYTES_AT_MOST: usize = 4_096;
}

/// Decisions: the questions the daemon parks (`vapor decisions`). Each
/// kind lists the option keys `vapor decisions resolve --choose`
/// accepts for it.
pub mod decision {
    /// A sync root is gone.
    pub const KIND_ROOT_MISSING: &str = "root-missing";
    /// A sync root is present but is not the folder the profile adopted.
    pub const KIND_ROOT_REPLACED: &str = "root-replaced";
    /// A file on one side is a folder on the other.
    pub const KIND_TYPE_MISMATCH: &str = "type-mismatch";
    /// A local name that cannot be a sync path (not valid UTF-8, or
    /// with a backslash in it).
    pub const KIND_UNSYNCABLE_NAME: &str = "unsyncable-name";
    /// The names in one folder that one of the two sides cannot hold, each
    /// with a name that both can.
    pub const KIND_FOLDER_NAMES: &str = "folder-names";
    /// The names in one cloud folder that more than one object has, each with
    /// its objects.
    pub const KIND_FOLDER_TWINS: &str = "folder-twins";
    /// A file changed in more than one place before the changes synced;
    /// Vapor kept every version, and one has to stay.
    pub const KIND_CONFLICT: &str = "conflict";
    /// A profile is set to a one-way mode, which overwrites and removes
    /// on one side; it holds until the user says yes to that.
    pub const KIND_ONE_WAY_MODE: &str = "one-way-mode";
    /// The user removed a folder on this device, and in the cloud it
    /// holds files that do not sync (no listing shows them). The folder
    /// stays in the cloud with them until the user says what goes.
    pub const KIND_CLOUD_ONLY_FILES: &str = "cloud-only-files";

    /// An answer that the daemon could not apply is tried again after
    /// these waits; the last one repeats. The cause is outside the
    /// daemon (a file it cannot move, a provider it cannot reach), so a
    /// try on every tick only fills the log. A request for sync, or the
    /// end of a pause, tries each waiting answer at once.
    pub const APPLY_RETRY_SECONDS: [u64; 3] = [5, 60, 10 * 60];
    /// The waits of an answer about the local root. Its try makes or
    /// takes one folder, the work that a first contact does at each
    /// check of the roots, so it repeats at that cadence: a user who
    /// gives the permission or connects the disk does not wait long.
    pub const LOCAL_ROOT_APPLY_RETRY_SECONDS: [u64; 2] =
        [5, super::engine::ROOT_CHECK_INTERVAL_SECONDS];
    /// The waits of an answer about the cloud root: the cadence at which
    /// a first contact tries to make the cloud folder. A probe that
    /// reaches the cloud tries at once an answer that failed for want
    /// of a route.
    pub const CLOUD_ROOT_APPLY_RETRY_SECONDS: [u64; 2] =
        [5, super::engine::CLOUD_ROOT_ENSURE_RETRY_SECONDS];

    /// `root-missing`: create the root again, empty, and let the other
    /// side fill it.
    pub const OPTION_RECREATE: &str = "recreate";
    /// `root-replaced`: adopt the folder that is there now and merge it
    /// without propagating any delete.
    pub const OPTION_REATTACH: &str = "reattach";
    /// `type-mismatch`: keep both under different names, or let one side
    /// win. `folder-twins`: each object after the first gets a number.
    pub const OPTION_KEEP_BOTH: &str = "keep-both";
    /// `folder-twins`: `keep-1` keeps the first object of the one name that the
    /// question lists, and so on. The others go to the trash of the cloud.
    pub const OPTION_KEEP_ONE_PREFIX: &str = "keep-";
    /// `folder-twins`: of each name the newest file stays.
    pub const OPTION_KEEP_NEWEST: &str = "keep-newest";
    pub const OPTION_PREFER_LOCAL: &str = "prefer-local";
    pub const OPTION_PREFER_CLOUD: &str = "prefer-cloud";
    /// `unsyncable-name`, `folder-names`, and `folder-twins`: leave them out of
    /// sync.
    pub const OPTION_SKIP: &str = "skip";
    /// `folder-names`: give each name the new one that the question shows.
    pub const OPTION_RENAME: &str = "rename";
    /// `one-way-mode`: run the mirror for this mode and these two roots.
    pub const OPTION_ENABLE: &str = "enable";
    /// `cloud-only-files`: remove the files that the question names
    /// from the cloud, then remove the folder; or keep them.
    pub const OPTION_REMOVE: &str = "remove";
    pub const OPTION_KEEP: &str = "keep";
    // A `conflict` has one option per version, keyed by the version's
    // file name, so it has no fixed option keys.

    /// What an option loses: nothing is removed or overwritten.
    pub const LOSS_NONE: &str = "none";
    /// What the option removes goes to a trash.
    pub const LOSS_TRASH: &str = "trash";
    /// What the option removes or overwrites is gone for good. A
    /// surface asks for a confirmation first.
    pub const LOSS_PERMANENT: &str = "permanent";

    /// Why `vapor decisions resolve` refused an answer, as the `code` of
    /// its JSON names it. The question is not the one that the caller
    /// read, or the versions of a conflict changed after it was asked.
    pub const REFUSAL_VERSIONS_CHANGED: &str = "versions-changed";
    /// No open question has this number.
    pub const REFUSAL_QUESTION_CLOSED: &str = "question-closed";
    /// Each other cause. The message names it.
    pub const REFUSAL_ANSWER_FAILED: &str = "answer-failed";

    /// What a decision covers.
    pub const SCOPE_PATH: &str = "path";
    pub const SCOPE_PROFILE: &str = "profile";
}

/// Keep-both conflicts. The original is the file at the path both sides
/// edited; the copy is the other version, saved next to it as
/// `{stem}~conflict-{deviceId}-{ms}{ext}` and holding the edit of the
/// device it names. Each copy is a `conflict` decision.
pub mod conflict {
    pub const COPY_MARKER: &str = "~conflict-";
    /// The name of a file that was left under a temporary name with no room
    /// for the name that it had. Its copy name asks no question.
    pub const UNKNOWN_ORIGINAL: &str = "recovered-file";
    /// The rule that keeps such a file on this device, as `vapor ignored`
    /// names it.
    pub const UNKNOWN_ORIGINAL_RULE: &str = "recovered-file~conflict-*";
    /// Stands where the device id goes in the name of a copy that no
    /// device chose to make: the version an upload replaced without
    /// having seen it, because two uploads of one file landed in the
    /// same moment. A device id always has a `-` in it, so this is
    /// never one.
    pub const REPLACED_VERSION: &str = "replaced";
    /// The same for the older one of two versions that met with no sync before: the
    /// newer one keeps the name.
    pub const OLDER_VERSION: &str = "older";
    /// A file with an earlier time than this, in March 1973, has no known one: an archive
    /// that knows none gives 1970. The time in the name of a copy has 12 digits from here on.
    pub const FIRST_KNOWN_TIME_MILLIS: u64 = 100_000_000_000;
    /// How long an upload waits for the older version while this device has no room for it.
    /// Then this device's version goes up under the name of a copy. The upload looks again
    /// after this time too, when nothing woke it before.
    pub const OLDER_VERSION_WAIT_SECONDS: u64 = 600;
    /// How many downloads such an upload asks for. One can end with nothing here, as when
    /// a rule of the cloud hides the object.
    pub const OLDER_VERSION_DOWNLOADS: usize = 3;
    /// Why such an upload waits. A new event for its path makes it due at once.
    pub const OLDER_VERSION_WAIT_REASON: &str =
        "waits for the older version in the cloud, which comes down first";
    /// How often a running daemon matches the open `conflict` decisions
    /// to the copies on disk: a file with copies gets a question, one
    /// whose versions changed gets the question rewritten, and one with
    /// no copy left has its question closed.
    pub const DECISION_SYNC_SECONDS: u64 = 5;
    /// How long an answer that gives a copy a new name waits for a newer text that comes
    /// down for the copy. After it the copy gets the name with the text that is here, and
    /// the newer text comes down as one more copy.
    pub const NEWER_TEXT_WAIT_SECONDS: u64 = 600;
    /// `vapor decisions resolve` applies a conflict answer itself, in
    /// milliseconds; one still answered but unapplied after this long
    /// belongs to a command that died, and the daemon opens the
    /// question again rather than touching the files.
    pub const ANSWER_GRACE_SECONDS: u64 = 60;
}

/// Kinds of the entries in the activity timeline (`vapor timeline`).
pub mod timeline {
    /// The profile id of an event of the whole install (a live setting).
    /// No profile can have it.
    pub const INSTALL_PROFILE_ID: &str = "daemon";
    pub const KIND_RUN_STATE: &str = "run-state";
    pub const KIND_THROTTLE: &str = "throttle";
    pub const KIND_PROFILE: &str = "profile";
    pub const KIND_CONFIG: &str = "config";
    pub const KIND_DECISION: &str = "decision";
    pub const KIND_CONFLICT: &str = "conflict";
    /// A download discarded because its name would collide with a
    /// differently-cased local file.
    pub const KIND_COLLISION: &str = "collision";
    /// A file that synced: one row for each, in a list of its own next
    /// to the other events.
    pub const KIND_FILE: &str = "file";
    /// Work that failed for good (retries exhausted or a permanent error).
    pub const KIND_FAILURE: &str = "failure";
    pub const KIND_RECONCILE: &str = "reconcile";
    /// The cloud changes feed.
    pub const KIND_FEED: &str = "feed";
    pub const KIND_CLOUD_ROOT: &str = "cloud-root";
    /// A profile's provider refused the sign-in, or a new sign-in ended
    /// the hold.
    pub const KIND_SIGN_IN: &str = "sign-in";
    /// The cloud has no room for an upload; uploads wait.
    pub const KIND_CLOUD_FULL: &str = "cloud-full";
    /// This device has no room for a download; downloads wait. One
    /// entry when the wait starts and one when it ends.
    pub const KIND_DEVICE_FULL: &str = "device-full";
    /// The oldest days of Vapor's trash went to make room for a
    /// transfer.
    pub const KIND_TRASH_ROOM: &str = "trash-room";

    /// The side that a file row changed: the cloud, or this device.
    pub const DIRECTION_UP: &str = "up";
    pub const DIRECTION_DOWN: &str = "down";
    /// What a file row did on that side.
    pub const ACTION_ADDED: &str = "added";
    pub const ACTION_CHANGED: &str = "changed";
    pub const ACTION_MOVED: &str = "moved";
    pub const ACTION_REMOVED: &str = "removed";
    /// Why a removal in the cloud was one of another file with the name:
    /// the two were equal, or the user chose the one that stays.
    pub const TWIN_EQUAL: &str = "equal";
    pub const TWIN_OTHER: &str = "other";

    /// The fewest entries a list of the timeline keeps: what is left
    /// when memory is short, and what a smaller `timelineLimit` gets.
    pub const MIN_ENTRIES: usize = 64;
}

/// What Vapor counts about its own work (`vapor stats`): how it is kept,
/// the words that it is told in, and the limits of the verdict.
pub mod statistics {
    /// The version of the file. A file of a newer version is set aside,
    /// and the count begins again. A new number needs the way from each
    /// older one with it, so that an update keeps the counts.
    pub const FILE_VERSION: i64 = 1;
    /// What a file that cannot be used is renamed to, over an earlier one.
    pub const SET_ASIDE_SUFFIX: &str = ".old";
    /// The version of what `vapor stats --json` and the export print.
    pub const SCHEMA_VERSION: u32 = 1;

    /// The profile id of the rows that count the whole daemon. No
    /// profile can have it.
    pub const WHOLE_DAEMON: &str = "";
    /// The seconds that a row counts, and how many days it stays.
    pub const SHORT_SPAN_SECONDS: u64 = 300;
    pub const HOUR_SPAN_SECONDS: u64 = 3_600;
    pub const KEPT_DAYS: [(u64, u64); 2] = [(SHORT_SPAN_SECONDS, 2), (HOUR_SPAN_SECONDS, 31)];
    /// The least time between two writes. A crash loses no more than what
    /// was counted in it.
    pub const WRITE_SECONDS: u64 = 60;
    /// How long a write or a read waits for the other one.
    pub const FILE_WAIT_MILLIS: u64 = 2_000;
    /// How long the log next to that file gets before a write moves it into
    /// the file. Each write reads the whole log first.
    pub const FILE_LOG_MOST_BYTES: u64 = 1_000_000;

    /// The upper ends of the steps that the times of files are counted
    /// in. One more step holds what took longer.
    pub const STEP_ENDS_MILLIS: [u64; 23] = [
        250, 500, 1_000, 1_500, 2_000, 3_000, 4_000, 6_000, 8_000, 12_000, 16_000, 24_000, 32_000,
        48_000, 60_000, 120_000, 240_000, 480_000, 900_000, 1_800_000, 3_600_000, 14_400_000,
        86_400_000,
    ];
    /// The upper ends of the first two classes of size that uploads are
    /// timed in. The third holds the larger files.
    pub const SIZE_ENDS_BYTES: [u64; 2] = [256 * 1024, 10 * 1024 * 1024];
    /// The changes that the daemon follows at one time to time them. A
    /// change over it counts as a file with no time.
    pub const FOLLOWED_CHANGES: usize = 10_000;
    /// How long a change is followed when others need the place.
    pub const FOLLOWED_SECONDS: u64 = 24 * 60 * 60;
    /// How far the time that the file system gives for a change may lie
    /// before the report of the watcher. The change of a file that was
    /// moved here can be older, and nobody waited since then.
    pub const CHANGE_BEFORE_ITS_REPORT_SECONDS: u64 = 60;

    /// The ranges of `vapor stats --range`.
    pub const RANGE_TODAY: &str = "today";
    pub const RANGE_WEEK: &str = "week";
    pub const RANGE_MONTH: &str = "month";

    /// The states of the verdict.
    pub const HEALTHY: &str = "healthy";
    pub const LOOK: &str = "look";
    pub const LEARNING: &str = "learning";
    /// The states of an answer and of a point of the verdict.
    pub const GOOD: &str = "good";
    pub const NONE: &str = "none";

    /// The answers, in the order in which every surface shows them.
    pub const ANSWER_SPEED: &str = "speed";
    pub const ANSWER_DATA: &str = "data";
    pub const ANSWER_IMPACT: &str = "impact";
    pub const ANSWER_SLOWED: &str = "slowed";
    pub const ANSWER_TROUBLES: &str = "troubles";
    pub const ANSWER_REQUESTS: &str = "requests";
    /// The second number of an answer.
    pub const SECOND_CLOUD_TO_DEVICE: &str = "cloud-to-device";
    pub const SECOND_MEMORY: &str = "memory";
    pub const SECOND_REFUSED: &str = "refused";
    pub const UNIT_SECONDS: &str = "seconds";
    pub const UNIT_BYTES: &str = "bytes";
    pub const UNIT_PERCENT: &str = "percent";
    pub const UNIT_COUNT: &str = "count";
    /// The share of the part `waiting` in which nothing but Vapor let the
    /// file wait.
    pub const PART_FREE_WAIT: &str = "waiting-next-to-a-free-place";
    pub const PART_SENT: &str = "sent";
    pub const PART_RECEIVED: &str = "received";
    pub const PART_FAILED_TRIES: &str = "failed-tries";
    pub const PART_OPEN: &str = "open";
    pub const PART_RESTARTS: &str = "restarts";

    /// What the verdict says, by the rule that hit.
    pub const VERDICT_DID_NOT_RUN: &str = "did-not-run";
    pub const VERDICT_NEEDS_YOU: &str = "needs-you";
    pub const VERDICT_PAUSED: &str = "paused";
    pub const VERDICT_RAN_LITTLE: &str = "ran-little";
    pub const VERDICT_TOO_LITTLE: &str = "too-little";
    pub const VERDICT_STOPPED: &str = "stopped-by-itself";
    pub const VERDICT_FILES_STUCK: &str = "files-stuck";
    pub const VERDICT_SLOWER_THAN_NEEDED: &str = "slower-than-needed";
    pub const VERDICT_CLOUD_REFUSES: &str = "cloud-refuses";
    pub const VERDICT_BAD_CONNECTION: &str = "bad-connection";
    pub const VERDICT_MANY_RETRIES: &str = "many-retries";
    pub const VERDICT_PROCESSOR: &str = "too-much-processor";
    pub const VERDICT_MEMORY: &str = "too-much-memory";
    pub const VERDICT_SLOW_BYTES: &str = "slow-bytes";
    pub const VERDICT_HELD_BACK: &str = "held-back";
    pub const VERDICT_ALL_WELL: &str = "all-well";
    /// What the user can do about it.
    pub const ACTION_WAIT: &str = "wait";
    pub const ACTION_SHARE: &str = "share";
    pub const ACTION_OPEN_STATUS: &str = "open-status";
    pub const ACTION_OPEN_FILES: &str = "open-files";
    pub const ACTION_CHECK_CONNECTION: &str = "check-connection";
    pub const ACTION_CHANGE_LIMITS: &str = "change-limits";

    /// Numbers of less than this share of a range do not speak for it.
    pub const ENOUGH_OF_THE_RANGE_PERCENT: f64 = 2.0;
    /// Fewer synced files than this, in less than a day, say nothing.
    pub const ENOUGH_FILES: u64 = 20;
    pub const ENOUGH_RUN_SECONDS: u64 = 24 * 60 * 60;
    /// The ends of the daemon that nobody asked for.
    pub const STOPS_TO_LOOK_AT: u64 = 2;
    /// The requests that a share of them needs to say something.
    pub const ENOUGH_REQUESTS: u64 = 200;
    pub const REFUSED_PERCENT: f64 = 5.0;
    pub const UNANSWERED_PERCENT: f64 = 5.0;
    /// The share of the time of files that went by before another try.
    pub const RETRYING_PERCENT: f64 = 50.0;
    /// The targets of the release gate for the processor of an idle
    /// daemon, on average, and for its memory.
    pub const IDLE_PROCESSOR_PERCENT: f64 = 1.0;
    pub const MEMORY_BYTES: u64 = 350 * 1024 * 1024;
    /// The samples over a limit that a busy moment explains.
    pub const PROCESSOR_SAMPLES_PERCENT: f64 = 10.0;
    pub const MEMORY_SAMPLES_PERCENT: f64 = 5.0;
    /// An idle time shorter than this holds too few samples. Half an hour,
    /// so that one hour alone can show a fault.
    pub const ENOUGH_SAMPLE_SECONDS: u64 = 30 * 60;
    /// A file waits longer than it has to when it waits next to a free
    /// place: this share of the whole time, and this long on average.
    pub const FREE_WAIT_PERCENT: f64 = 10.0;
    pub const FREE_WAIT_MILLIS: u64 = 2_000;
    /// The bytes that have to move before their rate says something, and
    /// the share of the allowed rate that is slow.
    pub const ENOUGH_MOVED_BYTES: u64 = 100_000_000;
    pub const SLOW_BYTES_PERCENT: f64 = 50.0;
    /// The share of the time of files that Vapor was slowed on purpose.
    pub const HELD_BACK_PERCENT: f64 = 50.0;
}

/// `vapor init`: the steps of a first run, and the state of each.
pub mod init {
    pub const STEP_PROFILE: &str = "profile";
    pub const STEP_SIGN_IN: &str = "sign-in";
    pub const STEP_SERVICE: &str = "service";

    pub const STATE_DONE: &str = "done";
    /// The provider has no account, so there is nothing to sign in to.
    pub const STATE_NOT_NEEDED: &str = "not-needed";
    /// A person has to act: sign in, or answer a question.
    pub const STATE_WAITS: &str = "waits";
    pub const STATE_FAILED: &str = "failed";
    /// The user chose not to start Vapor at login.
    pub const STATE_OFF: &str = "off";
    /// The platform has no service manager that Vapor drives yet.
    pub const STATE_UNAVAILABLE: &str = "unavailable";

    /// The states that leave nothing for `vapor init` to do.
    pub const SETTLED_STATES: &[&str] =
        &[STATE_DONE, STATE_NOT_NEEDED, STATE_OFF, STATE_UNAVAILABLE];
}

/// A profile's sign-in state (`vapor auth status`), and why a command
/// of `vapor auth` refused.
pub mod auth {
    pub const STATE_SIGNED_IN: &str = "signed-in";
    pub const STATE_SIGNED_OUT: &str = "signed-out";
    /// The profile's provider has nothing to sign in to.
    pub const STATE_NOT_NEEDED: &str = "not-needed";

    /// Why `vapor auth` refused, as the `code` of its JSON names it.
    /// The profile, the provider, or the token option is not one that
    /// the command can use.
    pub const REFUSAL_INVALID_REQUEST: &str = "invalid-request";
    /// This build cannot sign in to the provider.
    pub const REFUSAL_PROVIDER_UNAVAILABLE: &str = "provider-unavailable";
    /// The secret store is locked, or the host has none.
    pub const REFUSAL_STORE_UNAVAILABLE: &str = "store-unavailable";
    /// The secret store answered, and refused.
    pub const REFUSAL_STORE_FAILED: &str = "store-failed";
    /// The user said no on the page of the provider.
    pub const REFUSAL_DENIED: &str = "sign-in-denied";
    /// Nobody answered the page of the provider in time.
    pub const REFUSAL_TIMED_OUT: &str = "sign-in-timed-out";
    /// Each other cause. The message names it.
    pub const REFUSAL_SIGN_IN_FAILED: &str = "sign-in-failed";
}

/// The lists of folders that a person chooses the two folders of a
/// profile from, and why a list or a folder is refused.
pub mod folders {
    /// The most folders of one level that a list has. A path that is
    /// typed reaches the rest.
    pub const LEVEL_MAX: usize = 5_000;
    /// How long a look into a cloud can take, each request of it
    /// counted.
    pub const LOOK_TIMEOUT_SECONDS: u64 = 60;
    /// The same for the look that goes with a yes to a mirror: the user
    /// waits for the answer to be recorded. With no answer in this time, the
    /// yes is for no folder (`docs/architecture/sync-modes.md`).
    pub const SOURCE_LOOK_TIMEOUT_SECONDS: u64 = 10;

    /// What is at the path of a folder (`vapor profiles check`).
    pub const STATE_EXISTS: &str = "exists";
    /// Nothing is there. The daemon makes the folder, but not one that a
    /// mirror copies from ([`PROBLEM_MISSING`]).
    pub const STATE_NEW: &str = "new";
    pub const STATE_NOT_A_FOLDER: &str = "not-a-folder";
    /// The system does not let Vapor in.
    pub const STATE_REFUSED: &str = "refused";
    /// Nobody could look.
    pub const STATE_UNCHECKED: &str = "unchecked";

    /// The folder of a profile that a problem is about.
    pub const LOCAL: &str = "local";
    pub const CLOUD: &str = "cloud";

    /// Why a folder cannot be a folder of the profile, as the `code` of
    /// a problem names it, next to [`REFUSAL_REFUSED`] and
    /// [`REFUSAL_TWO_NAMES`]. The path cannot be a synced folder.
    pub const PROBLEM_UNUSABLE: &str = "folder-unusable";
    /// The folder is inside or around one that Vapor has in use: the
    /// other folder of the profile, the folder of another profile, or
    /// the files of Vapor.
    pub const PROBLEM_OVERLAP: &str = "folder-overlap";
    /// Another profile has the folder, and the two cannot share it.
    pub const PROBLEM_SHARED: &str = "folder-shared";

    /// Nothing is at the path that the one-way mode copies from. Vapor
    /// does not make that folder: an empty one would empty the other
    /// side.
    pub const PROBLEM_MISSING: &str = "folder-missing";

    /// Why a look into a cloud has no answer, as the `code` of its JSON
    /// names it, next to the codes of [`super::auth`] about the sign-in
    /// and the store.
    ///
    /// Nobody is signed in, or the cloud takes the sign-in no more.
    pub const REFUSAL_SIGN_IN_REQUIRED: &str = "sign-in-required";
    /// The folder to list is not there.
    pub const REFUSAL_GONE: &str = "folder-gone";
    /// A file has the name of the folder.
    pub const REFUSAL_NOT_A_FOLDER: &str = "not-a-folder";
    /// The system does not let Vapor into the folder.
    pub const REFUSAL_REFUSED: &str = "folder-refused";
    /// Two folders have the name, each in another Unicode form.
    pub const REFUSAL_TWO_NAMES: &str = "folder-ambiguous";
    /// The cloud wants fewer requests.
    pub const REFUSAL_RATE_LIMITED: &str = "rate-limited";
    /// No route to the cloud, or an error of its server.
    pub const REFUSAL_UNREACHABLE: &str = "unreachable";
    /// The look took longer than [`LOOK_TIMEOUT_SECONDS`].
    pub const REFUSAL_NO_ANSWER: &str = "no-answer";
    /// Each other cause. The message names it.
    pub const REFUSAL_FAILED: &str = "folders-failed";
}

/// Why the system refuses a read: the words that name the cause, and what a
/// person can do about it. `vapor_platform::fs_ops::Refusal` tells which one it
/// is.
pub mod refusal {
    /// macOS asks for consent before a background process reads Documents,
    /// Desktop, Downloads, iCloud Drive, or a removable or network volume.
    pub const MACOS: &str = "macOS keeps Vapor out";
    pub const MACOS_HINT: &str = "allow Vapor to read the folder in System Settings > \
         Privacy & Security > Files and Folders (or Full Disk Access)";
    /// The permissions of the path, or of a folder above it.
    pub const PERMISSIONS: &str = "permission denied";
    pub const PERMISSIONS_HINT: &str =
        "change the permissions of the folder so that Vapor can read it";
    /// Who refuses the folder that `refusedFolder` of a profile names in
    /// `vapor status --json`.
    pub const BY_MACOS: &str = "macos";
    pub const BY_PERMISSIONS: &str = "permissions";
}

/// `vapor doctor` check names and outcomes.
pub mod doctor {
    pub const CHECK_VAPOR_DIR: &str = "vapor-dir";
    /// The profile set as a whole: none yet, or what stops the file
    /// from giving one.
    pub const CHECK_PROFILES: &str = "profiles";
    /// One check for each profile, named `profile:<id>`.
    pub const CHECK_PROFILE_PREFIX: &str = "profile:";
    pub const CHECK_IPC_SOCKET: &str = "ipc-socket";
    pub const CHECK_VAPORD_BINARY: &str = "vapord-binary";
    pub const CHECK_SECRET_STORE: &str = "secret-store";
    pub const CHECK_THROTTLE_INPUTS: &str = "throttle-inputs";
    /// Whether `autoLaunch` and the jobs of this install agree.
    pub const CHECK_AUTO_LAUNCH: &str = "auto-launch";
    pub const CHECK_LAUNCH_AGENT: &str = "launch-agent";
    pub const CHECK_SYSTEMD_UNIT: &str = "systemd-unit";
    /// Linux, on a host where no desktop keeps a session open: whether
    /// the daemon keeps running after the last logout.
    pub const CHECK_LINGER: &str = "linger";
    /// Which Google Drive OAuth client a sign-in would use: built in,
    /// from the environment, or none.
    pub const CHECK_GDRIVE_OAUTH_CLIENT: &str = "gdrive-oauth-client";
    pub const STATUS_OK: &str = "ok";
    pub const STATUS_WARNING: &str = "warning";
    pub const STATUS_FAILURE: &str = "failure";
}

pub mod service {
    /// Reverse-DNS identifier used by every Vapor surface that talks to
    /// the OS service manager (macOS LaunchAgent, Linux systemd unit,
    /// Windows Task Scheduler task). Mirrored by the Swift constants
    /// file under `apps/macos/Sources/VaporCore/VaporConstants.swift`
    /// per AGENTS.md §8.6.
    pub const DAEMON_LABEL: &str = "sh.arn.vapor.daemon";
    /// Cadence at which the supervisor runs `vapor service check` to
    /// detect unexpected daemon exits and route them through the
    /// crash-loop guard, and at which an app reads the result. Mirrored
    /// by the Swift constants file per AGENTS.md §8.6.
    pub const HEALTH_TICK_INTERVAL_SECONDS: u64 = 30;
    /// How often the supervisor asks, between two ticks, whether the
    /// daemon still answers on its socket. An answer that stops is the
    /// sign of an exit, and the tick runs at once: a crashed daemon is
    /// back in about a second, not at the next tick.
    pub const SUPERVISOR_WATCH_MILLIS: u64 = 500;
    /// A daemon whose process is there and which gives no answer on its
    /// socket for this long is ended by the supervisor, and started
    /// again under the crash-loop guard: it holds its job and syncs
    /// nothing. Long enough for a daemon that starts, and for one that
    /// stops.
    pub const UNRESPONSIVE_KILL_SECONDS: u64 = 30;
    /// The same for a daemon that has not answered since it started:
    /// a start may take long (a large state database, a volume that
    /// wakes up), and it is not a hang. After one such daemon was
    /// ended, the next is left alone until it answers.
    pub const UNRESPONSIVE_START_SECONDS: u64 = 300;
    /// How long a daemon that was told to stop waits for its worker
    /// threads. A worker inside a call that does not return (a read of
    /// a mount that hangs) must not keep the process alive: the state
    /// is durable, so the process ends without it.
    pub const SHUTDOWN_JOIN_LIMIT_SECONDS: u64 = 5;
    /// How long `vapor service stop` on macOS waits for the daemon to
    /// end after SIGTERM, before it sends SIGKILL. It is the shortest
    /// bound of a stop: launchd gives a job that it stops 20 seconds,
    /// and the systemd unit of Vapor sets `TimeoutStopSec=30`.
    pub const STOP_KILL_AFTER_SECONDS: u64 = 10;
    /// The crash-loop policy. Crashes inside the window count together.
    /// The first restarts at once; from the second on, the restart
    /// waits a delay that doubles from the base up to the maximum; the
    /// fifth pauses restarts until the user acknowledges.
    pub const CRASH_LOOP_WINDOW_SECONDS: u64 = 600;
    pub const CRASH_LOOP_BASE_DELAY_SECONDS: u64 = 2;
    pub const CRASH_LOOP_MAX_DELAY_SECONDS: u64 = 120;
    pub const CRASH_LOOP_FREE_RESTARTS: u32 = 1;
    pub const CRASH_LOOP_PAUSE_AFTER_CRASHES: u32 = 5;
    /// How long after a stop request a daemon that still runs counts as
    /// "on its way out". A worker inside a network call can hold the
    /// exit for as long as its socket timeout.
    pub const STOP_GRACE_SECONDS: u64 = 180;
    /// How long the supervisor leaves a daemon that a restart stopped to
    /// that restart, which starts the new one itself. After it the
    /// restart has died, and the supervisor starts the daemon. Longer
    /// than any stop takes, so the two never start one at the same time.
    pub const RESTART_LIMIT_SECONDS: u64 = 40;
    /// How long a command waits for another one that registers or removes a
    /// job. Such a change takes about a second, and longer only for a daemon
    /// that is slow to end. The Mac app gives a command 30 seconds. This wait
    /// and the longest unload of a job (15 seconds) fit into them.
    pub const JOBS_CHANGE_WAIT_SECONDS: u64 = 10;
    /// How long the supervisor starts nothing while a command changes the
    /// jobs. Longer than any change, so a command that still holds its lock
    /// then hangs.
    pub const JOBS_CHANGE_HANGS_SECONDS: u64 = 60;
    /// The supervisor: a second service definition, registered by
    /// every install, that runs `vapor service check --loop`. It is the
    /// one thing that restarts a crashed daemon, under the crash-loop
    /// guard's budget. Kept alive by the service manager.
    pub const SUPERVISOR_LABEL: &str = "sh.arn.vapor.supervisor";

    /// `vapor service status --json` `status`.
    pub const STATUS_NOT_INSTALLED: &str = "not-installed";
    pub const STATUS_STOPPED: &str = "stopped";
    pub const STATUS_RUNNING: &str = "running";
    pub const STATUS_CRASH_LOOP_PAUSED: &str = "crash-loop-paused";
    /// The service manager was not reached: `HOME` is not the home of
    /// the account. `note` says why. Also a `health` value.
    pub const STATUS_NOT_REACHED: &str = "not-reached";

    /// `result` of `bootstrap`, `install`, `uninstall`, `start`, `stop`,
    /// `restart`, and `acknowledge`.
    pub const RESULT_UNCHANGED: &str = "unchanged";
    pub const RESULT_STARTED: &str = "started";
    pub const RESULT_STOPPED: &str = "stopped";
    pub const RESULT_NOT_INSTALLED: &str = "not-installed";
    pub const RESULT_CRASH_LOOP_PAUSED: &str = "crash-loop-paused";
    pub const RESULT_RELAUNCH_DEFERRED: &str = "relaunch-deferred";
    pub const RESULT_ACKNOWLEDGED: &str = "acknowledged";
    /// `bootstrap` on an install with no profile: nothing was registered.
    pub const RESULT_NOT_SET_UP: &str = "not-set-up";

    /// `health` of `vapor service check`.
    pub const HEALTH_RUNNING: &str = "running";
    pub const HEALTH_NOT_INSTALLED: &str = "not-installed";
    pub const HEALTH_STOPPED_EXPECTED: &str = "stopped-expected";
    pub const HEALTH_RESTARTED_AFTER_CRASH: &str = "restarted-after-crash";
    pub const HEALTH_RESTART_DEFERRED: &str = "restart-deferred";
    pub const HEALTH_CRASH_LOOP_PAUSED: &str = "crash-loop-paused";
    pub const HEALTH_NOT_REACHED: &str = "not-reached";
}

pub mod install {
    /// The bundle identifier of the macOS app, which is also the domain
    /// of its preferences. The LaunchAgents name it, so macOS lists them
    /// under the app.
    pub const MACOS_BUNDLE_ID: &str = "sh.arn.vapor";
    /// The name of the installer in the package database of macOS.
    pub const MACOS_PACKAGE_ID: &str = "sh.arn.vapor.pkg";
    /// Where the installer puts the app, with no slash at the end.
    pub const MACOS_APP_PATH: &str = "/Applications/Vapor.app";
    pub const MACOS_APP_EXECUTABLE: &str = "/Applications/Vapor.app/Contents/MacOS/Vapor";
    pub const MACOS_INSTALLED_CLI_PATH: &str = "/Applications/Vapor.app/Contents/Helpers/vapor";
    /// The CLI in an app of Vapor, wherever the app is. The installer
    /// links [`MACOS_COMMAND_PATH`] to one.
    pub const MACOS_CLI_IN_AN_APP: &str = "Vapor.app/Contents/Helpers/vapor";
    pub const MACOS_COMMAND_PATH: &str = "/usr/local/bin/vapor";
    /// The argument that starts [`MACOS_APP_EXECUTABLE`] as a mode that
    /// removes the login item of the app and ends, with no window. It
    /// prints `removed` or `absent`. macOS lets only the app remove it.
    pub const MACOS_REMOVE_LOGIN_ITEM_FLAG: &str = "--remove-login-item";
}

/// The words of `vapor uninstall --json`.
pub mod uninstall {
    /// The steps, in the order that they run.
    pub const STEP_SERVICE: &str = "service";
    pub const STEP_APP_PROCESS: &str = "app-process";
    pub const STEP_LOGIN_ITEM: &str = "login-item";
    pub const STEP_SIGN_INS: &str = "sign-ins";
    pub const STEP_TRASH: &str = "trash";
    pub const STEP_DIRECTORY: &str = "directory";
    pub const STEP_PREFERENCES: &str = "preferences";
    pub const STEP_PACKAGE: &str = "package";
    pub const STEP_LINK: &str = "link";
    pub const STEP_APP: &str = "app";

    pub const STATE_REMOVED: &str = "removed";
    /// Nothing was there.
    pub const STATE_ABSENT: &str = "absent";
    /// It is there, and it stays on purpose.
    pub const STATE_KEPT: &str = "kept";
    pub const STATE_FAILED: &str = "failed";
    /// It is there, and the command did not come to it.
    pub const STATE_NOT_RUN: &str = "not-run";

    /// Why the command ended with something left to remove. A step
    /// failed under [`FAILED`] only: with every other code nothing
    /// changed.
    pub const FAILED: &str = "step-failed";
    pub const REFUSED_CONFIRMATION: &str = "needs-confirmation";
    pub const REFUSED_NOT_THE_APP: &str = "not-the-installed-app";
    pub const REFUSED_OTHER_INSTALL: &str = "other-install";
    pub const REFUSED_OTHER_ACCOUNT: &str = "other-account";
    pub const REFUSED_DAEMON: &str = "daemon-by-hand";
    /// What is there could not be read.
    pub const REFUSED_LOOK: &str = "look-failed";
    pub const REFUSED_CANCELLED: &str = "administrator-cancelled";
    pub const REFUSED_NO_RIGHTS: &str = "administrator-refused";
    pub const REFUSED_NO_DIALOG: &str = "administrator-dialog-failed";
    pub const REFUSED_UNSUPPORTED: &str = "unsupported";

    /// What stays on the device.
    pub const KEPT_LOCAL_FOLDER: &str = "local-folder";
    pub const KEPT_CLOUD_FOLDER: &str = "cloud-folder";
    pub const KEPT_TRASH: &str = "trash";
    /// An entry of the runtime directory that is not a part of Vapor: a
    /// file that it did not make, or a synced folder that `vapor.json`
    /// does not name.
    pub const KEPT_OTHER: &str = "other";
}

pub mod secrets {
    /// The start of the name of each sign-in: `auth.<profile>.<provider>`.
    pub const SIGN_IN_PREFIX: &str = "auth.";
    /// Namespace under which every native secret store files Vapor's
    /// entries: the Keychain service name on macOS, the credential
    /// target prefix on Windows, the Secret Service attribute on Linux.
    /// Secret names (`auth.<profile>.<provider>.token`) are the account
    /// inside that namespace, so a user can find and remove every Vapor
    /// item in the OS keychain UI by this one string.
    pub const STORE_NAMESPACE: &str = "sh.arn.vapor";
    /// The verbs of the external-command store, for a host where an
    /// external secret manager holds the tokens: `<command> get <name>` prints
    /// the secret, `<command> set <name>` reads it on stdin,
    /// `<command> delete <name>`, `<command> list` prints one name per
    /// line. Exit 0 on success, 1 when a secret is not found.
    pub const COMMAND_VERB_GET: &str = "get";
    pub const COMMAND_VERB_SET: &str = "set";
    pub const COMMAND_VERB_DELETE: &str = "delete";
    pub const COMMAND_VERB_LIST: &str = "list";
    /// How long the daemon waits for one answer of that program. One
    /// that asks a password manager or an agent answers in a second or
    /// two, so 30 s leaves room for a busy host. The daemon waits no
    /// longer, because the worker that asks waits with it, and through
    /// the lock of the token every other worker of the profile too. The
    /// CLI has no limit: a person is there to answer the program or to
    /// stop it.
    pub const COMMAND_TIME_LIMIT_SECONDS: u64 = 30;
    /// The exit status of the daemon binary's `secret set|delete`
    /// helper when the store did not answer (no login keychain, a
    /// locked one, a secrets program that fails): the process that ran
    /// it reports a store that cannot be asked, not a refusal. Standard
    /// error then holds the reason alone.
    pub const HELPER_EXIT_UNAVAILABLE: i32 = 3;
    /// The exit status of the helper for any other failure. Standard
    /// error holds what failed.
    pub const HELPER_EXIT_FAILED: i32 = 1;
}

pub mod ipc {
    /// Current schema version emitted by every Vapor surface that
    /// participates in the IPC handshake (`vapor` CLI, future macOS /
    /// Windows / Linux apps, the daemon). Bump on any backwards-
    /// incompatible payload shape change. The sliding tolerance
    /// is `|N - M| <= 1`; see `docs/architecture/ipc-contracts.md`.
    pub const SCHEMA_VERSION_CURRENT: u32 = 6;
    /// Minimum peer schema version this build can interoperate with.
    /// Together with [`SCHEMA_VERSION_CURRENT`] this defines the local
    /// support window; the handshake fails when both sides cannot find
    /// an overlapping version. Version 6 counts the older entries of
    /// the timeline for each profile, where version 5 gave one number
    /// that a version 6 reader cannot take, so the window starts at 6.
    pub const SCHEMA_VERSION_MIN_SUPPORTED: u32 = 6;
    /// Maximum size of a single IPC frame in bytes. Frames whose
    /// declared length exceeds this cap are rejected before any
    /// deserialization attempt.
    pub const MAX_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
    /// Filename of the Unix-domain-socket endpoint inside `vapor_dir`.
    pub const SOCKET_FILE_NAME: &str = "vapord.sock";
    /// Portable byte budget for a Unix-domain-socket address path.
    /// `sun_path` is 104 bytes on macOS/BSD and 108 on Linux (both
    /// including the NUL terminator); one conservative shared ceiling
    /// keeps a single build behaving identically everywhere. Socket
    /// paths longer than this are relocated to a short deterministic
    /// path under the OS temp directory (see
    /// `runtime_paths::ipc_socket_location`).
    pub const MAX_SOCKET_PATH_BYTES: usize = 100;
    /// Maximum number of concurrently served IPC connections. Excess
    /// connections are dropped at accept time so a runaway local client
    /// cannot park an unbounded number of daemon threads.
    pub const MAX_CONCURRENT_CONNECTIONS: usize = 32;
    /// Per-connection idle read timeout on the daemon side. A client
    /// that connects and then goes silent for longer than this has its
    /// session reaped instead of holding a thread forever.
    pub const CONNECTION_IDLE_TIMEOUT_MILLIS: u64 = 300_000;
}

pub mod self_write_cache {
    pub const DEFAULT_TTL_MILLIS: u64 = 30_000;
    pub const MIN_TTL_MILLIS: u64 = 5_000;
    pub const MAX_ENTRIES: usize = 10_000;
    pub const MIN_ENTRIES: usize = 1_000;
    /// The longest that the daemon remembers a rename that it made on
    /// this device. A record ends one debounce window after the watcher
    /// reported both paths of the rename; this cap ends a record whose
    /// report never comes. A watcher that folds a burst into a scan can
    /// report a rename minutes late.
    pub const OWN_RENAME_MAX_MILLIS: u64 = 300_000;
}

pub mod filtering {
    pub const GIT_IGNORE_FILE_NAME: &str = ".gitignore";
    pub const VAPOR_IGNORE_FILE_NAME: &str = ".vaporignore";
    /// Internal artifacts the engine must always ignore on the local
    /// side, independent of user-configurable ignore rules: in-flight
    /// atomic-write temp files, op-id side-files, and the root marker.
    /// Loop prevention depends on these never becoming intents, so they
    /// are enforced in the path filter itself rather than the editable
    /// rule set. The names come from the provider constants, which
    /// define them. The marker is matched as a whole name: a user file
    /// named `.vapor-roots.txt` syncs.
    pub const INTERNAL_IGNORE_FILE_PREFIXES: &[&str] = &[
        super::provider::TEMP_FILE_PREFIX,
        super::provider::TEMP_FILE_APPLE_DOUBLE_PREFIX,
    ];
    pub const INTERNAL_IGNORE_FILE_SUFFIXES: &[&str] = &[super::provider::OP_ID_SIDE_FILE_SUFFIX];
    pub const INTERNAL_IGNORE_FILE_NAMES: &[&str] = &[super::provider::ROOT_MARKER_FILE_NAME];
    /// Directory names that are Vapor's own state wherever they sit
    /// and never sync, with everything under them: the runtime
    /// directory (`~/.vapor`, a `VAPOR_DIR` of this name inside a sync
    /// root, a dev checkout's `./.vapor` with its logs and e2e sandboxes)
    /// and the trash a sync root's volume carries under
    /// `<volume root>/.vapor/`. The daemon refuses a root that holds its
    /// runtime directory under another name, or deeper than right under
    /// the root.
    /// Matched as a whole name only, so `.vaporignore` still syncs.
    pub const INTERNAL_IGNORE_DIRECTORY_NAMES: &[&str] = &[".vapor"];
    /// The local root that setup offers (`vapor profiles add`, the
    /// app's first run). A suggestion: no profile exists until the user
    /// accepts or changes it.
    pub const DEFAULT_LOCAL_ROOT: &str = "~/Vapor";
    /// The cloud root that setup offers for a remote provider: a
    /// folder at the account root.
    pub const DEFAULT_CLOUD_ROOT: &str = "/Vapor";
    /// The cloud root that setup offers for the filesystem provider.
    /// It plays the cloud role from a local folder, so the suggestion
    /// is a folder under the home directory that the daemon can
    /// create; a path at the filesystem root would never be writable
    /// on a stock macOS install.
    pub const DEFAULT_FILESYSTEM_CLOUD_ROOT: &str = "~/cloud/Vapor";

    /// The cloud root that setup offers, by provider kind.
    pub fn default_cloud_root(provider_kind: &str) -> &'static str {
        if provider_kind.trim() == super::provider::FILESYSTEM {
            DEFAULT_FILESYSTEM_CLOUD_ROOT
        } else {
            DEFAULT_CLOUD_ROOT
        }
    }
    /// Baseline low-signal exclusions applied before discovered ignore
    /// files: OS junk, editor temp/partial files, and the common
    /// build / cache / dependency directories across ecosystems:
    /// regenerable machine output that would dominate sync traffic.
    /// Deliberately NOT ignored: `.git/` (repositories sync whole) and
    /// dotenv files (a personal sync root is exactly where a backup of
    /// local secrets belongs: project owner decision, 2026-07-13).
    pub const DEFAULT_PRE_IGNORE_RULES: &[&str] = &joined::<
        {
            OS_FOLDER_FILES.len()
                + APPLE_DOUBLE_RULES.len()
                + OS_FILES_IN_GIT_RULES.len()
                + OS_VOLUME_RULES.len()
                + OTHER_PRE_IGNORE_RULES.len()
        },
    >(&[
        OS_FOLDER_FILES,
        APPLE_DOUBLE_RULES,
        OS_FILES_IN_GIT_RULES,
        OS_VOLUME_RULES,
        OTHER_PRE_IGNORE_RULES,
    ]);

    /// The files that an OS writes into a folder by itself, for the
    /// view of that folder: Finder, Windows Explorer, and KDE. They are
    /// ignored by default. A folder that the cloud no longer has, and
    /// that holds nothing but files with these names, is removed with
    /// them; a folder with any other entry stays.
    pub const OS_FOLDER_FILES: &[&str] =
        &[FINDER_FOLDER_FILE, "Thumbs.db", "desktop.ini", ".directory"];

    /// The one that the Finder writes, also into a folder that a person
    /// only looks into.
    pub const FINDER_FOLDER_FILE: &str = ".DS_Store";

    /// Whether `name` is the name of a file that an OS writes into a
    /// folder by itself ([`OS_FOLDER_FILES`]).
    pub fn is_os_folder_file(name: &str) -> bool {
        OS_FOLDER_FILES.contains(&name)
    }

    /// The AppleDouble files. On a volume that keeps no extended
    /// attributes (FAT, exFAT, NFS), macOS writes those of a file or a
    /// folder into a file `._<name>` next to it. Vapor syncs no extended
    /// attributes, so they are ignored by default.
    const APPLE_DOUBLE_RULES: &[&str] = &["._*"];

    /// The files of an OS in the `.git` of a repository, where only a rule
    /// that names it counts. git takes one in `refs/` for a branch with a
    /// broken name, and `._pack-<id>.idx` for the index of a pack.
    pub const OS_FILES_IN_GIT_RULES: &[&str] = &[
        "**/.git/**/.DS_Store",
        "**/.git/**/Thumbs.db",
        "**/.git/**/desktop.ini",
        "**/.git/**/.directory",
        "**/.git/**/._*",
    ];

    /// Whether `name` is the name of an AppleDouble file. A user can have
    /// files with such names too, so the name alone does not say that a
    /// file may go: [`APPLE_DOUBLE_MAGIC`] does.
    pub fn is_apple_double(name: &str) -> bool {
        name.starts_with("._")
    }

    /// The first bytes of each AppleDouble file.
    pub const APPLE_DOUBLE_MAGIC: [u8; 4] = [0x00, 0x05, 0x16, 0x07];

    /// What an OS keeps at the root of a volume, for a sync root that is
    /// a whole external drive. A `*` stands at the end of a name only.
    const OS_VOLUME_RULES: &[&str] = &[
        ".fseventsd/",
        ".Spotlight-V100/",
        ".Trashes/",
        ".TemporaryItems/",
        ".DocumentRevisions-V100/",
        "System Volume Information/",
        "$RECYCLE.BIN/",
        "lost+found/",
        ".Trash-*/",
    ];

    /// Whether `name` is the name of a folder that an OS keeps at the root
    /// of a volume.
    pub fn is_os_volume_folder(name: &str) -> bool {
        OS_VOLUME_RULES.iter().any(|rule| {
            let rule = rule.trim_end_matches('/');
            rule.strip_suffix('*')
                .map_or(rule == name, |start| name.starts_with(start))
        })
    }

    /// The `lists` one after the other, as one list. `N` is the length of
    /// all of them together; another value does not compile.
    const fn joined<const N: usize>(lists: &[&[&'static str]]) -> [&'static str; N] {
        let mut all = [""; N];
        let (mut list, mut at) = (0, 0);
        while list < lists.len() {
            let mut index = 0;
            while index < lists[list].len() {
                all[at] = lists[list][index];
                (index, at) = (index + 1, at + 1);
            }
            list += 1;
        }
        assert!(at == N);
        all
    }

    /// The built-in rules after the ones for the files of an OS.
    const OTHER_PRE_IGNORE_RULES: &[&str] = &[
        // Editor swap / temp / partial files
        "*.tmp",
        "*.temp",
        "*.swp",
        "*.swo",
        "*~",
        "*.bak",
        "*.part",
        "*.crdownload",
        "*.log",
        // A document that is open in Office or in LibreOffice
        "~$*",
        ".~lock.*",
        // Generic build & cache outputs
        "dist/",
        "build/",
        "out/",
        "coverage/",
        ".cache/",
        // The worktrees of coding agents, inside the project
        "**/.claude/worktrees/",
        "**/.gemini/worktrees/",
        "**/.kilo/worktrees/",
        // The conversations, the caches, and the pages that coding tools keep
        // inside the project: Crush, Aider, and the Playwright server
        ".crush/",
        ".aider.tags.cache.*/",
        ".playwright-mcp/",
        // JavaScript / TypeScript
        "node_modules/",
        ".pnpm-store/",
        "**/.yarn/cache/",
        "**/.yarn/unplugged/",
        ".npm/",
        ".next/",
        ".nuxt/",
        ".svelte-kit/",
        ".astro/",
        ".angular/",
        ".expo/",
        ".turbo/",
        ".vite/",
        ".parcel-cache/",
        "storybook-static/",
        "*.tsbuildinfo",
        ".eslintcache",
        // Rust / JVM build trees
        "target/",
        ".gradle/",
        "*.class",
        // Python
        "__pycache__/",
        "*.pyc",
        ".venv/",
        "venv/",
        "site-packages/",
        ".tox/",
        ".mypy_cache/",
        ".pytest_cache/",
        ".ruff_cache/",
        ".ipynb_checkpoints/",
        "*.egg-info/",
        ".eggs/",
        // Ruby
        ".bundle/",
        // .NET, Visual Studio, and the C++ tools of VS Code
        "obj/",
        ".vs/",
        "ipch/",
        // Elixir
        "_build/",
        "deps/",
        // Swift / Xcode / CocoaPods
        "DerivedData/",
        ".build/",
        "Pods/",
        // Haskell
        ".stack-work/",
        "dist-newstyle/",
        // C / C++ objects & CMake trees
        "*.o",
        "CMakeFiles/",
        "cmake-build-*/",
        // Dart / Flutter
        ".dart_tool/",
        // Zig
        "zig-cache/",
        "zig-out/",
        // Terraform
        ".terraform/",
        // In a `.git`, only what names no object that git still needs. With a
        // ref or `worktrees/` hidden, a `git gc` on another device throws the
        // objects away, and that removal would come back here.
        "**/.git/rr-cache/",
        "**/.git/*.lock",
        "**/.git/refs/**/*.lock",
        "**/.git/logs/**/*.lock",
        "**/.git/objects/**/*.lock",
        "**/.git/info/*.lock",
        "**/.git/worktrees/*/*.lock",
        "**/.git/modules/**/HEAD.lock",
        "**/.git/modules/**/index.lock",
        "**/.git/modules/**/config.lock",
        "**/.git/modules/**/packed-refs.lock",
        "**/.git/modules/**/refs/**/*.lock",
        "**/.git/objects/tmp_objdir-*/",
        "**/.git/objects/*/tmp_obj_*",
        "**/.git/objects/pack/tmp_*",
        "**/.git/objects/pack/multi-pack-index",
        "**/.git/objects/pack/multi-pack-index-*",
        "**/.git/objects/pack/multi-pack-index.d/",
        "**/.git/modules/**/objects/*/tmp_obj_*",
        "**/.git/modules/**/objects/pack/tmp_*",
        "**/.git/modules/**/objects/pack/multi-pack-index",
        "**/.git/modules/**/objects/pack/multi-pack-index-*",
        "**/.git/modules/**/objects/pack/multi-pack-index.d/",
        "**/.git/t3-checkpoint-indexes/",
        "**/.git/t3-checkpoint-index-*",
        "**/.git/cursor/",
    ];
}

pub mod engine {
    /// How long two or more equal files of one name stand in the cloud before the
    /// later ones go. A program that puts a backup under a name for a moment makes
    /// such a pair too.
    pub const EQUAL_TWINS_WAIT_SECONDS: u64 = 10 * 60;
    /// The wait before the next look at a pair that is not ready to go, and the
    /// number of looks after which the user is asked.
    pub const EQUAL_TWINS_LOOK_SECONDS: u64 = 60;
    pub const EQUAL_TWINS_LOOKS: u32 = 30;
    /// How often a pair that the user is asked about is looked at again: its file can be
    /// shared no more, or belong to somebody else.
    pub const EQUAL_TWINS_ASK_AGAIN_SECONDS: u64 = 24 * 60 * 60;
    pub const MAX_IN_MEMORY_PENDING_PATHS: usize = 20_000;
    pub const MAX_IN_MEMORY_PENDING_PATHS_PER_SUBTREE: usize = 5_000;
    pub const DEBOUNCE_TICK_MILLIS: u64 = 250;
    pub const MIN_DEBOUNCE_WINDOW_MILLIS: u64 = 500;
    pub const MAX_DEBOUNCE_WINDOW_MILLIS: u64 = 8_000;
    pub const KEY_CONFIG_DEBOUNCE_WINDOW_MILLIS: u64 = 900;
    pub const CODE_TEXT_DEBOUNCE_WINDOW_MILLIS: u64 = 1_200;
    pub const LOCKFILE_DEBOUNCE_WINDOW_MILLIS: u64 = 2_500;
    /// Office documents, PDFs, and images: the files ordinary users care
    /// about most. Their atomic-save patterns settle within 1–2s, and the
    /// per-path coalescing map absorbs multi-event bursts, so they need
    /// nowhere near the conservative `Other` window.
    pub const DOCUMENT_DEBOUNCE_WINDOW_MILLIS: u64 = 1_500;
    pub const DEFAULT_DEBOUNCE_WINDOW_MILLIS: u64 = 4_000;
    /// The quiet window of a file with no class of its own whose writes
    /// came in one short burst: it was written in one go (a copy, a
    /// save), so it is complete when the burst is. The longer default
    /// window stays for a file whose writes are spread out, which is
    /// what a file that still grows looks like.
    pub const SETTLED_FILE_DEBOUNCE_WINDOW_MILLIS: u64 = 1_000;
    /// Writes spread over more than this are those of a file that grows.
    pub const GROWING_FILE_SPAN_MILLIS: u64 = 1_000;
    pub const THROTTLE_SAMPLE_INTERVAL_MILLIS: u64 = 1_000;
    /// Keyboard or pointer input inside this window marks the user as
    /// active, which holds the throttle at `Throttled` so sync never
    /// competes with someone at the keyboard. Long enough that a pause
    /// between keystrokes does not flip the state every second.
    pub const USER_ACTIVE_INPUT_WINDOW_MILLIS: u64 = 30_000;
    /// Accepted values of `VAPOR_THROTTLE_INPUTS`.
    pub const THROTTLE_INPUTS_HOST: &str = "host";
    pub const THROTTLE_INPUTS_STATIC: &str = "static";
    /// `file:<path>`: every sample re-reads a JSON document at the path
    /// (a `ThrottleInputs` object under `inputs`, plus `idle_seconds`),
    /// so a test driver can walk the daemon through every throttle
    /// state. Unreadable or missing files sample as the static defaults.
    pub const THROTTLE_INPUTS_FILE_PREFIX: &str = "file:";
    /// A transfer session that reports progress without moving a byte
    /// this many times in a row is failed as transient, so a misbehaving
    /// endpoint cannot spin a worker at full speed forever.
    pub const MAX_ZERO_PROGRESS_TRANSFER_STEPS: u32 = 8;
    /// How long `vapor.json` is gone or empty before that counts as what
    /// the user did, and not as a file that is being written.
    pub const CONFIG_GONE_WAIT_MILLIS: u64 = 1_000;
    /// How often the daemon looks for orders to remove a profile.
    pub const REMOVAL_LOOK_MILLIS: u64 = 1_000;
    pub const STARTUP_RECONSTRUCTION_BARRIER_DEADLINE_MILLIS: u64 = 60_000;
    /// A profile that the runtime suspended (a panic, repeated tick
    /// errors) is composed again after these waits; the last one
    /// repeats. A full disk or a locked database clears on its own, and
    /// a profile that stays suspended until a manual restart would not
    /// find out.
    pub const SUSPENDED_PROFILE_RETRY_SECONDS: [u64; 3] = [60, 5 * 60, 30 * 60];
    /// A folder the walk could not read (a permission, a transient I/O
    /// error) is walked again after this long.
    pub const RECONCILE_UNREADABLE_RETRY_SECONDS: u64 = 15 * 60;
    /// A running daemon scans the whole scope again this long after the
    /// last whole-scope scan, so a change that no event reported is
    /// found within a day and not at the next restart.
    pub const WHOLE_SCOPE_RECONCILE_INTERVAL_SECONDS: u64 = 24 * 60 * 60;
    pub const LEASE_TIMEOUT_MILLIS: u64 = 15 * 60 * 1_000;
    /// The CPU load outside Vapor (the system CPU less the daemon's
    /// own) that gives `Light` and `Throttled`. The daemon's own CPU
    /// has its own measured ceiling.
    pub const LIGHT_SYSTEM_CPU_PERCENT: u8 = 35;
    pub const THROTTLED_SYSTEM_CPU_PERCENT: u8 = 60;
    pub const LIGHT_NETWORK_ERROR_RATE_PERCENT: u8 = 10;
    pub const THROTTLED_NETWORK_ERROR_RATE_PERCENT: u8 = 25;
    /// A link that carries this little (in its slower direction) is
    /// a slow link: fewer transfers at a time.
    pub const LIGHT_LINK_CAPACITY_KBPS: u32 = 512;
    pub const THROTTLED_LINK_CAPACITY_KBPS: u32 = 128;
    /// Idle concurrency tier bounds. The effective tier derives
    /// from the machine's available parallelism (half the cores),
    /// clamped into `[MIN, MAX]`: a 16-core desktop drains faster than
    /// a 2-core laptop without oversubscribing either. Light/Throttled
    /// tiers stay fixed: they bound device impact while the user is
    /// active, where core count is not the limit that matters.
    pub const IDLE_CONCURRENCY_MIN: usize = 4;
    pub const IDLE_CONCURRENCY_MAX: usize = 8;
    pub const IDLE_READ_TOKENS: usize = 2;
    pub const LIGHT_PLANNER_WORKERS: usize = 2;
    pub const LIGHT_HASH_WORKERS: usize = 2;
    pub const LIGHT_READ_TOKENS: usize = 1;
    pub const LIGHT_UPLOAD_CONCURRENCY: usize = 2;
    pub const LIGHT_DOWNLOAD_CONCURRENCY: usize = 2;
    pub const THROTTLED_PLANNER_WORKERS: usize = 1;
    pub const THROTTLED_HASH_WORKERS: usize = 1;
    pub const THROTTLED_READ_TOKENS: usize = 1;
    pub const THROTTLED_UPLOAD_CONCURRENCY: usize = 1;
    pub const THROTTLED_DOWNLOAD_CONCURRENCY: usize = 1;
    /// A transfer of at most this many bytes is a small one. What a
    /// small transfer costs is its commit, not its bytes: one flush of
    /// the drive, which the transfers of the same moment share. So on a
    /// provider whose commits are shared, small transfers have a lane
    /// of their own next to the transfer slots of the throttle state.
    pub const SMALL_TRANSFER_MAX_BYTES: u64 = 256 * 1024;
    /// The width of that lane: this many small transfers for each
    /// transfer slot of the throttle state, in each direction. Every
    /// state keeps its ladder (the lane of `Throttled` is the narrowest
    /// and `Suspended` has none), and a flush that carries more files
    /// is fewer flushes for the same work.
    pub const SMALL_TRANSFERS_PER_SLOT: usize = 5;
    /// Byte budget one hashing execution may consume per runtime tick.
    /// Bounds the per-tick CPU/read cost of the hash stage while still
    /// hashing large files at a useful rate (8 MiB * 4 Hz = 32 MiB/s).
    pub const HASH_STAGE_STEP_BYTES: u64 = 8 * 1024 * 1024;
    /// Bounds on worker threads running blocking provider I/O (probes,
    /// transfer sessions, remote deletes) off the runtime tick thread.
    /// The effective cap is twice the Idle concurrency tier with its
    /// lane of small transfers, clamped into `[MIN, MAX]`, so uploads
    /// and downloads can both run at full width. A small transfer holds
    /// its worker while it waits for the flush it shares, so the lane
    /// needs a thread for each. Threads spawn lazily per in-flight job
    /// and sit parked on a channel otherwise; the throttle workgate,
    /// not this cap, bounds how much work is admitted.
    pub const PROVIDER_JOB_WORKERS_MIN: usize = 8;
    pub const PROVIDER_JOB_WORKERS_MAX: usize = 96;
    /// How long a stop of the daemon waits for the deletions in the
    /// cloud that workers run and that compare what they take out, one
    /// wait for all profiles. A deletion reports the work that its
    /// provider owes after it while it runs, and the last save of the
    /// stop must hold that.
    pub const STOP_WAITS_FOR_DELETIONS_SECONDS: u64 = 4;
    // The last save of a stop, and the wait for the workers after it,
    // end before the SIGKILL of `vapor service stop`.
    const _: () = assert!(
        STOP_WAITS_FOR_DELETIONS_SECONDS + super::service::SHUTDOWN_JOIN_LIMIT_SECONDS
            < super::service::STOP_KILL_AFTER_SECONDS
    );
    /// Remote changes-feed poll cadence per throttle state, for a feed
    /// that is a network call. Suspended never polls.
    pub const REMOTE_POLL_IDLE_SECONDS: u64 = 5;
    pub const REMOTE_POLL_LIGHT_SECONDS: u64 = 15;
    pub const REMOTE_POLL_THROTTLED_SECONDS: u64 = 60;
    /// The cadence of a feed that a watcher on this device feeds: a
    /// poll costs no request, so it is read each second in every state
    /// but `Suspended`.
    pub const REMOTE_POLL_WATCHED_SECONDS: u64 = 1;
    /// The cadence while a change is near: for this long after a poll
    /// that brought changes, or after a transfer of this device, the
    /// feed is polled at the `Idle` cadence in every state but
    /// `Suspended`. A device in use would otherwise see the next change
    /// of a working session a minute late.
    pub const REMOTE_POLL_ACTIVE_WINDOW_SECONDS: u64 = 60;
    /// Maximum remote changes consumed per poll page.
    pub const REMOTE_CHANGES_PAGE_MAX: usize = 256;
    /// The bounds of the look for one file that syncs in the folder that a
    /// mirror copies from. At a bound the mirror asks. The first is of the
    /// entries that it reads on this device. In a cloud the look ends after
    /// 20 requests (for a page of a folder, or for one object), and the one
    /// that goes with a yes also after 8 seconds: its answer then comes
    /// before the command stops waiting
    /// (`folders::SOURCE_LOOK_TIMEOUT_SECONDS`).
    pub const SOURCE_LOOK_MAX_ENTRIES: usize = 10_000;
    pub const SOURCE_LOOK_MAX_CLOUD_REQUESTS: usize = 20;
    pub const SOURCE_LOOK_CLOUD_SECONDS: u64 = 8;
    /// Retry cadence for ensuring the provider-side sync root when the
    /// initial attempt failed. Sync work stays blocked (and
    /// intents accumulate durably) between attempts.
    pub const CLOUD_ROOT_ENSURE_RETRY_SECONDS: u64 = 60;
    /// How long the record counts that a profile makes a cloud folder
    /// at a place the user set, while it holds no identity of the
    /// folder. The record lets the profile take the folder as its own
    /// when the attempt that made it ended with no answer. So it
    /// outlives one request of that attempt, which can end at its
    /// timeout with the folder made, and the wait before the attempt
    /// after it, which finds the folder. It does not live longer: a
    /// folder that someone else makes at that path later is no folder
    /// of this profile, and it asks.
    pub const CLOUD_ROOT_CREATION_RECORD_SECONDS: u64 =
        super::provider::HTTP_CONNECT_TIMEOUT_SECONDS
            + super::provider::HTTP_SOCKET_TIMEOUT_SECONDS
            + CLOUD_ROOT_ENSURE_RETRY_SECONDS;
    /// A read of the ignore files that failed is tried again after
    /// this long. Until it works, no local change and no transfer is
    /// released: a name that an ignore file hides must not sync on the
    /// word of rules that are out of date. While one ignore file cannot
    /// be read, only its folder waits, and a worker tries that file
    /// again each time this long passed.
    pub const IGNORE_RULES_RETRY_SECONDS: u64 = 60;
    /// A change of the ignore rules in more folders than this one gets one
    /// scan of everything. Each folder is a scan of its own, a row in the
    /// queue, and a turn of the one walk that a profile has. In a tree of
    /// 120,000 files, 64 small folders took a quarter of the processor time
    /// of a scan of everything.
    pub const RULE_CHANGE_MAX_FOLDERS: usize = 256;
    /// The stored reason of work whose ignore rules are not in force: a
    /// folder above its path holds an ignore file that the rules were
    /// not read from (a folder that moved in), or the rules are being
    /// read again. The read is asked for, and the planner holds the
    /// work until the rules decide for its path. It counts no try.
    pub const IGNORE_RULES_WAIT_REASON: &str = "waits for the ignore rules to load";
    /// How long such work waits before the planner looks again.
    pub const IGNORE_RULES_WAIT_MILLIS: u64 = 1_000;
    /// How the stored reason starts of work in a folder that holds an
    /// ignore file that cannot be read. The work waits until the rules
    /// of the folder are known, counts no try, and shows as blocked at
    /// once: the user can repair the file.
    pub const UNREAD_IGNORE_FILE_PREFIX: &str = "cannot read the ignore file ";
    /// The same for a folder on this device that cannot be listed.
    pub const UNLISTED_FOLDER_PREFIX: &str = "cannot list the folder ";
    /// How often a running daemon re-checks both sync roots (present,
    /// and carrying the identity the profile adopted).
    pub const ROOT_CHECK_INTERVAL_SECONDS: u64 = 15;
    /// How long a folder with no marker is at the path of a missing root
    /// before the profile asks about it. A system makes the folder of a
    /// mount point before the disk is there.
    pub const UNMARKED_ROOT_SECOND_LOOK_SECONDS: u64 = 10;
    /// How long a profile that holds while the provider merges two
    /// cloud folders of the root's name waits for its running work to
    /// end. The files of the root move only while no work of the
    /// profile runs; work that runs longer is stopped, and its rows go
    /// back to the queue.
    pub const ROOT_MERGE_DRAIN_SECONDS: u64 = 120;
    /// The cloud counts as away after this many checks of the cloud root in
    /// a row that got no answer, with no answer to any other request
    /// meanwhile. One check can lose its answer on a weak network.
    pub const CLOUD_AWAY_AFTER_CHECKS: u32 = 2;
    /// How many checks of the cloud root can hang and give way to another
    /// one: as many as start while one request hangs until its time limit.
    /// Only checks that wait for each other get there.
    pub const HUNG_CLOUD_CHECKS_KEPT: usize = ((super::provider::HTTP_CONNECT_TIMEOUT_SECONDS
        + super::provider::HTTP_SOCKET_TIMEOUT_SECONDS)
        / ROOT_CHECK_INTERVAL_SECONDS) as usize;
    /// How often the cloud root is checked while the changes feed of
    /// its provider reports each change that can move the root and
    /// polls with no gap. The feed asks for a check when the root
    /// changes; this one is for a report that never came.
    pub const CLOUD_ROOT_CHECK_FALLBACK_SECONDS: u64 = 600;
    /// An upload that the cloud had no room for is tried again after
    /// this long. Freeing space takes a person, so a faster retry only
    /// spends requests.
    pub const CLOUD_FULL_RETRY_SECONDS: u64 = 15 * 60;
    /// How the stored error of an upload that waits for room in the
    /// cloud starts. The queue row is the record of the wait, so a
    /// request for sync finds the waiting uploads after a restart too.
    pub const CLOUD_FULL_WAIT_PREFIX: &str = "waits for room in the cloud: ";
    /// How the reason of a profile starts whose uploads, or whose downloads,
    /// wait for room that the user has to make.
    pub const UPLOADS_WAIT_PREFIX: &str = "uploads wait: ";
    pub const DOWNLOADS_WAIT_PREFIX: &str = "downloads wait: ";
    /// The room that a download leaves free on the volume of the local
    /// folder, in bytes: the OS and the other programs write there too.
    /// A smaller volume keeps `DEVICE_ROOM_RESERVE_PERCENT` of its size
    /// instead.
    pub const DEVICE_ROOM_RESERVE_BYTES: u64 = 1024 * 1024 * 1024;
    /// The most of a volume, in percent of its size, that the reserve
    /// takes, so that a small volume still takes downloads.
    pub const DEVICE_ROOM_RESERVE_PERCENT: u64 = 5;
    /// How often one check of a download reads the room at the most. It
    /// reads again when only the bytes that the other downloads wrote
    /// during the read say that the download does not fit: the reading
    /// can count them already.
    pub const DEVICE_ROOM_READS: u32 = 3;
    /// How long the trash of a volume gives no room after a take from
    /// it that freed none, as when a local snapshot keeps the blocks of
    /// the removed files. Takes that repeat would empty the trash and
    /// land nothing.
    pub const TRASH_ROOM_PAUSE_SECONDS: u64 = 24 * 60 * 60;
    /// How long a count of Vapor's trash on a volume holds for the
    /// downloads that wait for room there. A count reads every entry
    /// of the trash, and the wait looks at the room every few seconds;
    /// a download that needs more than the count walks no trash.
    pub const TRASH_ROOM_RECOUNT_SECONDS: u64 = 5 * 60;
    /// A download that this device had no room for is tried again
    /// after this long when no read of the room ends the wait first.
    /// While a download waits, the room is read at each check of the
    /// roots (`ROOT_CHECK_INTERVAL_SECONDS`), and room that is free
    /// ends the wait at once.
    pub const DEVICE_FULL_RETRY_SECONDS: u64 = 15 * 60;
    /// How the stored error of a download that waits for room on this
    /// device starts. The queue row is the record of the wait, so a
    /// daemon that starts finds the waiting downloads.
    pub const DEVICE_FULL_WAIT_PREFIX: &str = "waits for room on this device: ";
    /// How the reason of such a wait goes on when the trash gives the
    /// room once the other downloads end. It needs nothing of the user.
    pub const DEVICE_ROOM_FROM_THE_TRASH_LATER: &str =
        "the trash gives the room when the other downloads end";
    /// How the stored error of a download whose write found no room
    /// starts, though the read of the room said there was (a quota, a
    /// payload of no known size). A read of the room does not end that
    /// wait. Each wait is twice the one before, and a scan, an event of
    /// the path, or a request for sync ends it.
    pub const DEVICE_FULL_WRITE_WAIT_PREFIX: &str = "found no room on this device as it wrote: ";
    /// How the stored error of a transfer starts whose file changed
    /// while it was read. The queue row is the record of the wait: a new
    /// event for its path makes it due at once, with no grace.
    pub const SOURCE_CHANGED_WAIT_PREFIX: &str = "waits for its file to stay the same: ";
    /// How the stored error of work starts that the cloud refused for a rate
    /// limit. It says nothing of the file, so it is no failed try, however often
    /// it comes. How many times in a row follows from the second time on.
    pub const RATE_LIMIT_WAIT_PREFIX: &str = "the cloud asked for fewer requests";
    /// After a path-scoped decision is applied, the reconcile walk gives
    /// the answer this long to land before it may ask about the same
    /// path again.
    pub const DECISION_APPLY_GRACE_SECONDS: u64 = 600;
    /// The deletion of a synced file may be half of a rename whose
    /// create is still coming through the debounce. Its first planning
    /// waits this long while changes of its side are not in the queue
    /// yet, and it is first planned again after this long while a
    /// transfer of the same size waits (`RENAME_HALF_WAIT_MAX_SECONDS`).
    /// The other waits for a move that the feed has not said yet stop
    /// after this many.
    pub const MOVE_SETTLE_DELAY_SECONDS: u64 = 3;
    pub const MOVE_SETTLE_MAX_DEFERRALS: u32 = 3;
    /// How many synced objects of a git repository one tick looks for, after
    /// git wrote a pack: macOS does not report which old ones it removed.
    pub const UNREPORTED_REMOVALS_LOOKED_AT_PER_TICK: usize = 500;
    /// The stored reason of a write into a `.git` of this device in which git
    /// works. It counts no try, and it is over when git is done.
    pub const GIT_WAIT_REASON: &str = "waits until git is done in this repository";
    /// How the reason starts after `GIT_WAIT_SHOWN_AFTER_SECONDS`. The rest
    /// says what the user has to end, and the row counts as blocked.
    pub const GIT_WAIT_LASTS_PREFIX: &str = "waits for git: ";
    pub const GIT_WAIT_SHOWN_AFTER_SECONDS: u64 = 600;
    /// A command of git ends in a moment, so the first looks come fast.
    pub const GIT_WAIT_IS_SHORT_SECONDS: u64 = 60;
    pub const GIT_WAIT_SHORT_RETRY_SECONDS: u64 = 2;
    pub const GIT_WAIT_RETRY_SECONDS: u64 = 30;
    /// How long the message of a commit that is not made says that the user still
    /// writes it.
    pub const GIT_MESSAGE_AT_MOST_SECONDS: u64 = 600;
    /// The stored reason of work in a git repository that waits for other
    /// work there: a branch goes after its commits, and an old object
    /// leaves after what takes its place came. It counts no try. The wait
    /// is over when that work ended.
    pub const REPOSITORY_ORDER_WAIT_REASON: &str =
        "waits for the other files of its git repository, so that the copy stays whole";
    /// How the reason starts when that other work cannot go on by itself. The
    /// rest names its file, and the row counts as blocked.
    pub const REPOSITORY_BLOCKED_PREFIX: &str = "waits for a file that cannot sync: ";
    /// How long a branch, or another file that names objects, has to be
    /// the same before it goes: the watcher reported the objects that it
    /// names by then.
    pub const REPOSITORY_SETTLES_MILLIS: u64 = 2_000;
    /// When to look again at a wait in a repository that nothing ended:
    /// while its files are in the queue, and while they are not yet.
    pub const REPOSITORY_LOOK_AGAIN_SECONDS: u64 = 30;
    pub const REPOSITORY_NOT_QUEUED_SECONDS: u64 = 5;
    /// When a branch, an index, or `HEAD` looks again while it waits for something with no
    /// row, such as a scan: no transfer tells of its end.
    pub const REPOSITORY_LOOK_SOON_SECONDS: u64 = 1;
    /// After this long a branch waits for no object any more that was queued in
    /// the last moments (`REPOSITORY_RECENT_SECONDS`): a program that commits
    /// without a pause must not keep it back for ever.
    pub const REPOSITORY_LONGEST_WAIT_SECONDS: u64 = 600;
    pub const REPOSITORY_RECENT_SECONDS: u64 = 60;
    /// How many rows of a repository one step puts off: there can be tens of
    /// thousands, and the step runs between the other work.
    pub const REPOSITORY_PUT_OFF_AT_ONCE: usize = 1_000;
    /// The longest time the deletion of a synced file waits while a
    /// file of the same size waits for its transfer: that file can be
    /// the same one under a new name, and the deletion would send it
    /// to a trash and the file over the network again. Counted from the
    /// later of two moments: the deletion was queued, or this run
    /// started to sync. A deletion with no such transfer waits no
    /// longer than before.
    pub const RENAME_HALF_WAIT_MAX_SECONDS: u64 = 300;
    /// The longest delay between two plannings of a deletion that waits
    /// for a transfer of its size. The delay is the age of the wait,
    /// from `MOVE_SETTLE_DELAY_SECONDS` up to this, so the deletion
    /// goes at most this long after that transfer left the queue, and
    /// its plannings stay few.
    pub const RENAME_HALF_WAIT_LONGEST_DELAY_SECONDS: u64 = 30;
    /// The stored reason of a deletion that waits for a transfer of
    /// the same size. The wait has its own end. The lease reads it:
    /// until that end, such a deletion takes only the planner places
    /// that other due work leaves.
    pub const RENAME_HALF_WAIT_REASON: &str =
        "waits for a transfer of the same size, which can be this file under a new name";
    /// The stored reason of the deletion of a synced file, on this
    /// device or in the cloud, that waits while a scan of the folders
    /// runs: the scan has not queued every change of either side yet,
    /// and can still find the file at a new place. The wait ends with
    /// the scan, or at `RENAME_HALF_WAIT_MAX_SECONDS`, and the lease
    /// reads it as it reads `RENAME_HALF_WAIT_REASON`.
    pub const RENAME_HALF_SCAN_WAIT_REASON: &str =
        "waits for the scan of the folders, which can find this file under a new name";
    /// The stored reason of work under a folder that the cloud gave
    /// other capitals, while the rename of the folder on this device
    /// waits for other work under it. The planner holds such work, and
    /// the upload gate holds work that was planned before. The hold ends
    /// with the walk that renames the folder or finds no change of
    /// spelling, or 5 minutes after that walk was due. It counts no try.
    pub const SPELLING_WAIT_REASON: &str =
        "waits for its folder to take the capitals that the cloud gave it";
    /// The stored reason of an upload whose name the cloud folder holds
    /// under another spelling, while this device is about to take that
    /// one away: its deletion or its move is queued, or the next look at
    /// the folder queues it. The wait ends with the other spelling, or
    /// when nothing takes it away any more, and then the user is asked.
    /// It counts no try.
    pub const NAME_TAKEN_WAIT_REASON: &str =
        "waits for another spelling of its name to leave the cloud folder";
    /// How long such an upload waits for its next look. Each look
    /// doubles the delay up to the longest: it reads the whole file
    /// again.
    pub const NAME_TAKEN_WAIT_SECONDS: u64 = 2;
    pub const NAME_TAKEN_WAIT_LONGEST_SECONDS: u64 = 300;
    /// How often such an upload looks before it asks for a walk, when no
    /// deletion of the other name is in the queue.
    pub const NAME_TAKEN_WAITS_BEFORE_A_WALK: u32 = 3;
    /// The stored reason of an edit of a file whose cloud object is on no path: another object
    /// has its name or the one of a folder above it, or no sync path can carry such a name. By
    /// the path here the edit would go into another object. A new file in a folder whose name a
    /// file in the cloud has waits so too. The wait ends when the name is free. It counts no try.
    pub const CLOUD_NAME_WAIT_REASON: &str = "waits until its name in the cloud can be synced: \
         two entries there have one name, no path can hold it, or this device has no room there";
    /// How long such an edit waits for its next look. Each look doubles the delay up to the
    /// longest.
    pub const CLOUD_NAME_WAIT_SECONDS: u64 = 60;
    pub const CLOUD_NAME_WAIT_LONGEST_SECONDS: u64 = 1_800;
    /// The stored reason of work that waits for the look at the cloud root:
    /// an answer said that the folder there may be another one. The wait
    /// ends with that look, and counts no try.
    pub const CLOUD_ROOT_WAIT_REASON: &str =
        "the cloud root is not confirmed as the folder this profile adopted";
    /// The stored reason of work under a folder that the cloud no
    /// longer has at its path, while the changes feed has not said what
    /// became of the folder. A write there would make a second folder
    /// when the folder has another name or place. The wait ends when
    /// the feed says what became of the folder, with a read of the feed
    /// that began `RENAME_HALF_WAIT_MAX_SECONDS` or more after it, or
    /// with a scan that compared the folder. It counts no try.
    /// A row with this reason, or with the next one, takes the places
    /// of the planner that other due work leaves.
    pub const FOLDER_NEWS_WAIT_REASON: &str =
        "waits for news of its folder, which the cloud no longer has under this name";
    /// The stored reason of work under a folder that got another name
    /// or place in the cloud, while this device cannot rename it yet:
    /// work that began before runs under it. The wait ends with the
    /// rename, or at `RENAME_HALF_WAIT_MAX_SECONDS` after that work
    /// ended. It counts no try.
    pub const FOLDER_RENAME_WAIT_REASON: &str =
        "waits for its folder to take the name or the place that the cloud gave it";
    /// The stored reason of the comparison of such a folder, which
    /// follows its rename.
    pub const FOLDER_RENAME_WAITS_FOR_WORK_REASON: &str = "waits for the work under the folder \
         to end, then takes the name or the place that the cloud gave it";
    /// The stored reason of a download into a folder that is not on
    /// this device while the sync index holds files under it: the user
    /// can have given the folder another name or place, and the move
    /// that the cloud is owed is not recorded yet. The wait ends when
    /// the folder is back, when no other row is left under it that no
    /// ignore rule hid, when the move is owed, or at
    /// `RENAME_HALF_WAIT_MAX_SECONDS` after its first wait in this run.
    /// It counts no try. A row with this reason takes the places of the
    /// planner that other due work leaves.
    pub const DOWNLOAD_FOLDER_WAIT_REASON: &str =
        "waits for its folder, which is not on this device and can have another name here";
    /// How many cloud sizes of queued downloads the daemon keeps in
    /// memory for each profile, so that a deletion that the cloud made
    /// waits only for a download of its size. At this many the record
    /// starts again empty: a download whose size is not known can be of
    /// any size, so the loss costs a wait and never a file.
    pub const CLOUD_SIZES_HELD_MAX: usize = 4_096;
    /// How many entries of a folder say that a folder under another
    /// path is the same one: the first index rows of the folder for
    /// the engine, and the first entries of a folder of a cloud folder
    /// on a disk for its changes feed. For the feed, each one must be
    /// unchanged.
    pub const SAME_FOLDER_EVIDENCE_ENTRIES: usize = 16;
    /// How many of the newest queued deletions the upload gate reads
    /// for the old place of a folder that this device moved. The
    /// deletions of files count too: the expansion of a folder deletion
    /// queues one for each of its files, and enough of them push an
    /// older folder deletion out of the window. A folder deletion that
    /// is not seen pairs nothing at the gate, and the files under the
    /// new place go one by one.
    pub const QUEUED_DELETIONS_READ: usize = 4_096;
    /// How many folder deletions, the newest, the upload gate keeps
    /// from that read.
    pub const QUEUED_FOLDER_DELETIONS_KEPT: usize = 256;
    /// How many of those first index rows must be unchanged (the size
    /// and the time) for the engine. Each other row must be a file at
    /// its place, with any content: a folder that was renamed after an
    /// edit in a few of its files is still one move, and the edits go
    /// up after it. A folder with fewer rows needs the same share,
    /// rounded up, so a folder of one to three rows needs all of them.
    pub const SAME_FOLDER_EVIDENCE_UNCHANGED: usize = 12;
    /// A wait of the planner for something else (the entries of a
    /// removed folder that have to leave, the files of a folder that
    /// the cloud replaced) keeps its delay for this many looks. Each
    /// further run of that many looks doubles the delay, up to
    /// `PLANNER_WAIT_MAX_SECONDS`.
    pub const PLANNER_WAIT_STRETCH_AFTER: u32 = 50;
    pub const PLANNER_WAIT_MAX_SECONDS: u64 = 300;
    /// Directories the reconcile comparison walk processes per runtime
    /// tick while a reconcile slice is active. Bounds per-tick I/O so
    /// the slice checkpoints keep their interruptibility guarantee.
    pub const RECONCILE_DIRS_PER_CHECKPOINT: usize = 8;
    /// Files a directory that appeared (created, renamed in) is
    /// reported for, one synthesized watcher event each, before the
    /// runtime gives up enumerating and leaves a subtree reconcile
    /// marker instead. Keeps the tick-thread walk bounded.
    pub const SYNTHESIZED_SUBTREE_EVENT_CAP: usize = 10_000;
    /// Per-tick directory budget for the reconcile walk (runs only under
    /// Idle). Higher than the checkpoint granularity so a large tree
    /// converges quickly on a fast (filesystem) provider; the per-slice
    /// wall-clock deadline caps the cost when the provider's enumerate is
    /// a slow network call.
    pub const RECONCILE_DIRS_PER_SLICE_IDLE: usize = 64;
    /// Cloud folders a reconcile walk asks for at one time while the
    /// device is idle; fewer in the other throttle states. A listing is
    /// one request to the provider, and a walk that waits for each
    /// answer before it asks for the next folder takes a second a
    /// folder on a cloud API. The comparison still takes the folders
    /// one by one.
    pub const RECONCILE_LISTINGS_IN_FLIGHT: usize = 8;
    /// The most names that one whole-scope reconcile walk holds for a
    /// second look at its end: cloud entries that may be an entry that
    /// this device moved into a folder the walk has not compared yet,
    /// and the names that left both sides whose index rows can pair
    /// them. Each is one path in memory. Past this number the walk
    /// works on what it finds at once, file by file.
    /// Also the most names that left both sides whose rows a profile keeps
    /// after the scan of one folder, until the changes feed was read.
    pub const RECONCILE_HELD_NAMES: usize = 1_024;
    /// The link capacity the daemon uses under
    /// `VAPOR_THROTTLE_INPUTS=static`, where nothing is measured: the
    /// test harnesses need the same transfer rate on every host. A
    /// production daemon measures its link and never uses this.
    pub const STATIC_INPUTS_LINK_CAPACITY_KBPS: u32 = 100_000;
    /// The link capacity is the highest rate that a transfer step
    /// with no limiter on it reached inside this window. It is also
    /// the longest time from one check of the number to the next.
    pub const LINK_CAPACITY_WINDOW_SECONDS: u64 = 5 * 60;
    /// A new number is checked again after this time. The wait doubles
    /// each time the number comes again.
    pub const LINK_CAPACITY_FIRST_CHECK_SECONDS: u64 = 30;
    /// A transfer step measures the link only when it moved at least
    /// this much over at least this long; anything smaller is timer
    /// noise and request overhead. Small steps that are measured
    /// together move this much in all.
    pub const LINK_CAPACITY_SAMPLE_MIN_BYTES: u64 = 128 * 1024;
    pub const LINK_CAPACITY_SAMPLE_MIN_MILLIS: u64 = 10;
    /// Measurements kept for each direction.
    pub const LINK_CAPACITY_SAMPLES_MAX: usize = 64;
    /// The step that checks the number may move this much where that
    /// takes four seconds at most. On a faster link it moves one
    /// second's worth. The round trip to the provider is then a small
    /// part of what it times.
    pub const LINK_CAPACITY_PROBE_BYTES: u64 = 1024 * 1024;
    /// On a link that is slower still, it may move this much. It is
    /// the least that a resumable upload to Google Drive can send, and
    /// more would hold the link full for longer.
    pub const LINK_CAPACITY_PROBE_MIN_BYTES: u64 = 256 * 1024;
    /// An edit of a file in a cloud folder reads the copy there first.
    /// Such reads may go before the bucket has paid for them, up to
    /// this much for each check of the number.
    pub const LINK_CAPACITY_OLD_COPIES_BYTES: u64 = 8 * 1024 * 1024;
    /// `vapor status` reports the bandwidth the daemon used over this
    /// many seconds.
    pub const BANDWIDTH_USAGE_WINDOW_SECONDS: u64 = 5;
    /// The least time between two status snapshots while work is in
    /// flight. A snapshot runs SQL for each profile, and under a burst
    /// the tick loop turns over a thousand times a second. A state that
    /// changes (a pause, an error, a question) is published at once.
    pub const STATUS_BUSY_REPUBLISH_MILLIS: u64 = 250;
    /// The least time between two messages of one topic to an app. Each
    /// one costs a read, and a user sees a change within two seconds.
    pub const APP_MESSAGE_GAP_MILLIS: u64 = 1_500;
    /// Work that takes less time does not change the sign of an app: a
    /// saved file would move it two times.
    pub const WORK_SHOWS_AFTER_MILLIS: u64 = 2_000;
    /// A sync that has nothing to do for this long is over. The next file
    /// begins a new count.
    pub const SYNC_ROUND_REST_SECONDS: u64 = 10;
    /// The status says that a sync stands still, and why, when no file ended
    /// and no byte moved for this long.
    pub const SYNC_STANDS_STILL_SECONDS: u64 = 180;
    /// A sync is a long one while work is left that came in this long ago.
    /// Only a long sync keeps the device awake: a program that saves a file
    /// every few seconds would keep it awake for good.
    pub const LONG_SYNC_AFTER_SECONDS: u64 = 30;
    /// Fallback cadence for re-publishing the IPC status snapshot while
    /// idle. Control requests and per-profile state flips publish
    /// immediately; this heartbeat only bounds the staleness of
    /// anything those triggers miss, so a fully idle daemon runs the
    /// snapshot's per-profile SQL at this cadence instead of every tick.
    pub const STATUS_REPUBLISH_HEARTBEAT_SECONDS: u64 = 10;
    /// After `vapor reconcile` the runtime releases deferred work
    /// eagerly for this long, so what the scan finds moves at once.
    pub const RECONCILE_BOOST_SECONDS: u64 = 30;
    pub const RETRY_BASE_DELAY_MILLIS: u64 = 2_000;
    pub const RETRY_RATE_LIMIT_BASE_DELAY_MILLIS: u64 = 15_000;
    /// So many refusals for a rate limit with no time named, or refusals in so
    /// many moments, within this window are a provider that wants a pause. Those
    /// that made a paced lane narrower do not count: that is the answer to them.
    /// So is a refusal at that number of refusals in a row of one piece of work,
    /// and one in a slowdown. Any other one says that the requests of a moment
    /// were too many.
    pub const REFUSALS_THAT_SLOW: usize = 10;
    pub const REFUSED_MOMENTS_THAT_SLOW: usize = 3;
    pub const REFUSALS_WINDOW_MILLIS: u64 = 10_000;
    pub const RETRY_MAX_DELAY_MILLIS: u64 = 900_000;
    /// Ceiling for a server-supplied `Retry-After`: a bogus or absurd
    /// header (garbage seconds, a mistaken epoch timestamp) is clamped to
    /// this so it cannot overflow time arithmetic or park an intent, and
    /// the persisted global rate-limit slowdown, for months. One hour is
    /// well past any legitimate provider backoff.
    pub const RETRY_AFTER_CEILING_MILLIS: u64 = 3_600_000;
    pub const RETRY_JITTER_PERCENT: u8 = 20;
    pub const STORM_WINDOW_MILLIS: u64 = 2_000;
    pub const STORM_DIRECTORY_UNIQUE_PATHS_THRESHOLD: usize = 200;
    pub const STORM_DIRECTORY_EVENT_COUNT_THRESHOLD: usize = 600;
    pub const STORM_GLOBAL_PENDING_EVENT_COUNT_THRESHOLD: usize = 5_000;
    /// How long after a storm ends its deferred reconcile starts, in the
    /// throttle states other than `Idle`: the device is in use or under
    /// a constraint, and the scan must not compete with what made the
    /// storm.
    pub const DEFERRED_RECONCILE_DELAY_MILLIS: u64 = 30_000;
    /// The same wait in `Idle`. The deferral protects a device under
    /// load; on an idle one it only costs the time the user waits for a
    /// clone or an install to reach the cloud folder.
    pub const DEFERRED_RECONCILE_IDLE_QUIET_RELEASE_MILLIS: u64 = 1_500;
    /// A compacted folder still counts as in a storm while it takes in
    /// this many events inside one storm window. Fewer than that is
    /// ordinary work (a save a second), which must not keep pushing the
    /// reconcile of the folder back.
    pub const STORM_ABSORBED_BUSY_EVENTS: usize = 50;
    /// Upper bound on how long a storm-deferred reconcile may keep being
    /// pushed back by a storm that goes on, measured from the moment the
    /// storm was first detected. Once reached, the reconcile starts even
    /// if the folder never goes quiet, so a folder that is busy for good
    /// still converges.
    pub const DEFERRED_RECONCILE_MAX_DELAY_MILLIS: u64 = 600_000;
    /// The same bound in `Idle`: nothing else needs the device, so a
    /// long storm is scanned every half minute while it lasts.
    pub const DEFERRED_RECONCILE_IDLE_MAX_DELAY_MILLIS: u64 = 30_000;
    /// Requeue delay for durable intents that could not start because a
    /// workgate permit or reconcile slot was unavailable. Deliberately
    /// coarser than the tick interval so blocked intents do not churn the
    /// durable queue with a lease + requeue write pair on every tick.
    pub const BLOCKED_INTENT_REQUEUE_DELAY_MILLIS: u64 = 1_000;
    /// The scans that one tick looks at, at most, to find the one that can
    /// start. Each of the others ends or is put off, which costs a write.
    pub const SCANS_LOOKED_AT_IN_A_TICK: usize = 32;
    /// The stored reason of the scan of a folder that was scanned a moment
    /// ago and changed meanwhile, while the scan of another folder is due.
    /// The wait ends after two of the delays above, and counts no try.
    pub const SCAN_TURN_WAIT_REASON: &str = "waits for the scans of other folders";
    /// Cadence of the in-run stale-lease recovery sweep. Complements the
    /// startup `recover_leased` pass so a lease orphaned mid-run (a bug or
    /// a lost execution) is replayed without waiting for a restart.
    pub const STALE_LEASE_SWEEP_INTERVAL_MILLIS: u64 = 60_000;
    /// Tick interval used when the previous tick found no work anywhere:
    /// no pending events, no in-flight executions, nothing stabilizing.
    /// Bounded by the throttle sample interval so state decisions stay
    /// fresh; fs events and IPC requests wake the loop immediately via the
    /// tick waker, so a fully idle daemon polls at 1 Hz instead of 4 Hz.
    pub const IDLE_TICK_MILLIS: u64 = 1_000;
    pub const RECONCILE_SLICE_MILLIS: u64 = 500;
    /// How long a removal that needs a copy to the trash of another
    /// volume waits before it looks again, while the throttle is
    /// `Suspended`.
    pub const SUSPENDED_COPY_WAIT_SECONDS: u64 = 30;
    /// How long a `pull-only` download whose file here only its content
    /// can compare waits before it looks again, while the throttle
    /// allows no read of a file.
    pub const SUSPENDED_READ_WAIT_SECONDS: u64 = 30;
    /// How long the removal of a cloud folder waits, at least, while
    /// removals of its entries are still in the queue.
    pub const FOLDER_DELETE_WAIT_SECONDS: u64 = 2;
    /// Why a download waits whose name a folder has here, in other capitals, while the cloud
    /// removes what is in that folder. It counts no try, and ends with the last removal.
    pub const FOLDER_HAS_THE_NAME_WAIT_REASON: &str =
        "waits until the folder that has its name on this device is gone";
    /// Why the removal of a folder waits once each file in it has a removal of its own.
    pub const FOLDER_DELETE_WAIT_REASON: &str =
        "waiting for the entries under a deleted folder to leave";
    /// A deletion that the cloud made is carried out on this device
    /// only when the cloud stopped removing: this long passed since the
    /// deletion was queued and since the changes feed last reported a
    /// removal. A folder that is removed with all it holds loses its
    /// entries one by one, and the folder itself last. Until the last
    /// one is gone, a missing entry does not tell the removal of a sync
    /// root from the deletion of one file.
    pub const CLOUD_REMOVAL_SETTLE_SECONDS: u64 = 3;
    /// The longest time a cloud deletion waits for the cloud to stop
    /// removing, from the later of two moments: the deletion was
    /// queued, or the profile started. A cloud folder where files are
    /// removed all day makes a deletion slower by this much, and never
    /// stops it.
    pub const CLOUD_REMOVAL_SETTLE_MAX_SECONDS: u64 = 60;
    /// The stored reason of a cloud deletion that waits for the cloud
    /// to stop removing. The wait has its own end, so the row never
    /// counts as blocked.
    pub const CLOUD_REMOVAL_WAIT_REASON: &str = "waits for the cloud to stop removing";
    /// How long a download waits when a synced folder that the cloud
    /// replaced with a file still holds files here: their removals are
    /// queued and run in this time.
    pub const TYPE_CLASH_WAIT_SECONDS: u64 = 3;
    /// Minimum dwell time before the throttle controller may down-shift to
    /// or out of `Light`. Pairs with `MIN_DWELL_THROTTLED_SECONDS` to keep
    /// state stable under oscillating CPU / network samples.
    pub const MIN_DWELL_LIGHT_SECONDS: u64 = 5;
    /// Minimum dwell time before the throttle controller may down-shift to
    /// or out of `Throttled`. See `MIN_DWELL_LIGHT_SECONDS`.
    pub const MIN_DWELL_THROTTLED_SECONDS: u64 = 5;
    /// Minimum dwell time before the throttle controller may exit
    /// `Suspended`. Shorter than the lower-pressure tiers because
    /// `Suspended` is the safest state: staying suspended for an extra
    /// second is never harmful, but exiting too aggressively could mask
    /// real pressure.
    pub const MIN_DWELL_SUSPENDED_SECONDS: u64 = 1;
}
