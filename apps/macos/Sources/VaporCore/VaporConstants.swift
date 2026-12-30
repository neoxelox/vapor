import Foundation

public enum VaporConstants {
  public enum Environment {
    public static let vaporDirectory = "VAPOR_DIR"
    public static let vaporEnvironment = "VAPOR_ENV"
    public static let vaporLogLevel = "VAPOR_LOG_LEVEL"
    public static let gdriveClientId = "VAPOR_GDRIVE_CLIENT_ID"
    public static let gdriveClientSecret = "VAPOR_GDRIVE_CLIENT_SECRET"
    public static let throttleInputs = "VAPOR_THROTTLE_INPUTS"
    public static let secretsCommand = "VAPOR_SECRETS_COMMAND"
  }

  public enum Runtime {
    /// Mirrors `core/shared/src/constants.rs::install::MACOS_BUNDLE_ID`
    /// per AGENTS.md §8.6.
    public static let bundleIdentifier = "sh.arn.vapor"
    public static let logsDirectoryName = "logs"
    public static let stateDirectoryName = "state"
    public static let configurationFileName = "vapor.json"
    public static let sqliteDatabaseFileName = "vapor.sqlite"
    /// Under the state directory: what the app remembers between two
    /// starts. The app alone reads and writes it.
    public static let appMemoryFileName = "app.json"
    public static let appLogFileName = "vapor.log"
    public static let daemonLogFileName = "vapord.log"
    public static let daemonStdoutLogFileName = "vapord.stdout.log"
    public static let daemonStderrLogFileName = "vapord.stderr.log"
    /// The trash of the runtime directory, which the daemon purges for
    /// each profile id.
    public static let trashDirectoryName = "trash"
    public static let vaporDirectoryName = ".vapor"
  }

  public enum Defaults {
    public static let autoLaunch = true
    public static let useGitignore = true
    public static let useVaporignore = true
    /// The roots that setup offers. Suggestions only: no profile exists
    /// until the user accepts or changes them, and nothing writes them
    /// by itself. Mirrors `constants.rs::filtering::DEFAULT_LOCAL_ROOT`,
    /// `DEFAULT_CLOUD_ROOT`, and `DEFAULT_FILESYSTEM_CLOUD_ROOT`.
    public static let localRoot = "~/Vapor"
    public static let cloudRoot = "/Vapor"
    public static let filesystemCloudRoot = "~/cloud/Vapor"
    /// The id of the first profile, which `vapor init` writes. Mirrors
    /// `constants.rs::profile::DEFAULT_PROFILE_ID`.
    public static let profileId = "main"
    public static let postIgnoreRules: [String] = []
    public static let language = VaporConstants.Localization.defaultLanguageCode
    public static let timelineLimit = 1000
    public static let keepAwake = true
    /// Mirrors `constants.rs::provider::DEFAULT` / `sync_mode::DEFAULT`.
    public static let provider = "filesystem"
    public static let syncMode = "two-way"
    /// Mirrors `constants.rs::user_activity::DEFAULT`.
    public static let userActivity = "auto"

    public static let preIgnoreRules: [String] = [
      // OS junk
      ".DS_Store",
      "Thumbs.db",
      "desktop.ini",
      ".directory",
      // What macOS writes next to a file on a volume that keeps no
      // extended attributes
      "._*",
      // The same files in the `.git` of a repository, where only a rule
      // that names it counts
      "**/.git/**/.DS_Store",
      "**/.git/**/Thumbs.db",
      "**/.git/**/desktop.ini",
      "**/.git/**/.directory",
      "**/.git/**/._*",
      // What an OS keeps at the root of a volume, for a sync root that
      // is a whole external drive
      ".fseventsd/",
      ".Spotlight-V100/",
      ".Trashes/",
      ".TemporaryItems/",
      ".DocumentRevisions-V100/",
      "System Volume Information/",
      "$RECYCLE.BIN/",
      "lost+found/",
      ".Trash-*/",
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
    ]

  }

  public enum Localization {
    public static let localesSubdirectory = "locales"
    public static let defaultLanguageCode = "en"
  }

  /// Accepted `provider` values. Mirrors
  /// `core/shared/src/constants.rs::provider::*` per AGENTS.md §8.6.
  public enum Provider {
    public static let filesystem = "filesystem"
    public static let gdrive = "gdrive"
    public static let all = [filesystem, gdrive]
    public static let defaultKind = filesystem

    /// How long `vapor auth login` waits for the consent in the
    /// browser. The app waits as long, and lets the command end by
    /// itself. Mirrors
    /// `core/shared/src/constants.rs::provider::BROWSER_SIGN_IN_TIMEOUT_SECONDS`.
    public static let browserSignInTimeoutSeconds = 30 * 60

    /// User-facing display name for a `provider` config value. Unknown
    /// values render verbatim so a misconfiguration stays visible.
    public static func displayName(forKind kind: String) -> String {
      switch kind.trimmingCharacters(in: .whitespaces) {
      case gdrive:
        return "Google Drive"
      case filesystem, "":
        return "Filesystem"
      case let other:
        return other
      }
    }

    /// The cloud side is a folder on a disk, and not a cloud account.
    public static func isFolderOnADisk(_ kind: String) -> Bool {
      ["", filesystem].contains(kind.trimmingCharacters(in: .whitespaces))
    }
  }

  /// Vapor's primary colour, Aerospace International Orange. The value
  /// is documented in `assets/README.md` (Identity) and every brand
  /// raster under `assets/` shades around it; this is the copy code
  /// consumes. Use it wherever a surface needs a brand or accent colour:
  /// the app accent colour set (`assets/macos/Vapor.xcassets`), the
  /// menu bar mark while Vapor is waiting on the user, and any highlight
  /// that should read as Vapor's own.
  public enum Brand {
    public static let primaryColorHex = "#FF4F00"
    /// sRGB components of `primaryColorHex`, each in 0...1.
    public static let primaryColorRed: Double = 1.0
    public static let primaryColorGreen: Double = 79.0 / 255.0
    public static let primaryColorBlue: Double = 0.0
  }

  public enum Daemon {
    public static let launchAgentLabel = "sh.arn.vapor.daemon"
    /// Mirrors `core/shared/src/constants.rs::service::HEALTH_TICK_INTERVAL_SECONDS`
    /// per AGENTS.md §8.6.
    public static let healthTickIntervalSeconds: TimeInterval = 30
    /// After an action the app reads the daemon at once, and again while
    /// the daemon is between two states (it starts, it scans, it has not
    /// noticed the new sign-in). Each read is at least two `vapor`
    /// processes, so no window of this length has more of those further
    /// reads than this, however many actions wait.
    public static let followUpReadsMax = 5
    public static let followUpWindowSeconds: TimeInterval = 25
    /// The wait before the first further read. It doubles for each one
    /// after it, up to the longest wait.
    public static let followUpFirstDelaySeconds: TimeInterval = 1
    public static let followUpLongestDelaySeconds: TimeInterval = 8
    /// An action waits this long for its effect, which is the sum of the
    /// waits of `followUpReadsMax` reads; the health tick goes on from
    /// there. It covers the daemon's check of a cloud folder that waits
    /// for a sign-in, which comes every 15 seconds
    /// (`core/shared/src/constants.rs::engine::ROOT_CHECK_INTERVAL_SECONDS`).
    public static let effectWaitSeconds: TimeInterval = 23
  }

  /// Top-level keys recognized in `vapor.json`. Mirrors
  /// `core/shared/src/constants.rs::config::*` per AGENTS.md §8.6.
  public enum ConfigKeys {
    public static let autoLaunch = "autoLaunch"
    public static let useGitignore = "useGitignore"
    public static let useVaporignore = "useVaporignore"
    public static let localRoot = "localRoot"
    public static let cloudRoot = "cloudRoot"
    public static let preIgnoreRules = "preIgnoreRules"
    public static let postIgnoreRules = "postIgnoreRules"
    public static let language = "language"
    public static let timelineLimit = "timelineLimit"
    public static let provider = "provider"
    public static let syncMode = "syncMode"
    public static let deviceId = "deviceId"
    public static let profiles = "profiles"
    public static let resourceLimits = "resourceLimits"
    public static let idleBoost = "idleBoost"
    public static let trash = "trash"
    public static let userActivity = "userActivity"
    public static let keepAwake = "keepAwake"
  }

  /// Keys of an entry of the `profiles` list that the app reads.
  /// Mirrors `core/shared/src/constants.rs::profile::*` per AGENTS.md
  /// §8.6.
  public enum ProfileKeys {
    public static let provider = "provider"
    public static let enabled = "enabled"
  }

  /// How the reason of a wait starts that only more room ends. Mirrors
  /// `DEVICE_FULL_WAIT_PREFIX` and `DEVICE_FULL_WRITE_WAIT_PREFIX` of
  /// `core/shared/src/constants.rs` per AGENTS.md §8.6.
  public enum WaitReason {
    /// How the reason of a profile starts that waits for room which the user
    /// has to make. Mirrors `UPLOADS_WAIT_PREFIX` and `DOWNLOADS_WAIT_PREFIX`.
    public static let uploads = "uploads wait: "
    public static let downloads = "downloads wait: "
    public static let deviceFull = [
      "waits for room on this device: ", "found no room on this device as it wrote: ",
    ]
  }

  /// A folder that the system does not let Vapor read.
  public enum FolderRefusal {
    /// `refusedFolder.by` for a privacy rule of macOS. Mirrors `BY_MACOS` of
    /// `core/shared/src/constants.rs` per AGENTS.md §8.6.
    public static let byMacOS = "macos"
    /// Privacy & Security › Files and Folders. A macOS that does not know the
    /// page opens Privacy & Security.
    public static let settings = URL(
      string: "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension"
        + "?Privacy_FilesAndFolders")!
  }

  /// Values `vapor … --json` prints. Every value is kebab-case and every
  /// key camelCase. Mirrors the `run_state`, `throttle_state`,
  /// `reconcile_state`, `decision`, and `service` modules of
  /// `core/shared/src/constants.rs` per AGENTS.md §8.6.
  public enum RunState {
    public static let starting = "starting"
    public static let running = "running"
    public static let paused = "paused"
    public static let error = "error"
    /// No sync profile exists yet: the daemon is up and syncs nothing.
    public static let unconfigured = "unconfigured"
  }

  public enum ThrottleState {
    public static let idle = "idle"
    public static let light = "light"
    public static let throttled = "throttled"
    public static let suspended = "suspended"
  }

  public enum ReconcileState {
    public static let idle = "idle"
    public static let waiting = "waiting"
    public static let running = "running"
  }

  /// Mirrors `core/shared/src/constants.rs::idle_boost_state`.
  public enum IdleBoostState {
    public static let off = "off"
    public static let rampingUp = "ramping-up"
    public static let active = "active"
    public static let rampingDown = "ramping-down"
  }

  /// The items of work of `vapor diagnostics`. Mirrors
  /// `core/shared/src/constants.rs::intent`.
  public enum Work {
    public enum Action: String, Sendable {
      case upload
      case download
      case rename
      case localDelete = "local-delete"
      case cloudDelete = "cloud-delete"
      case reconcile
      case compare
    }

    public enum Stage: String, Sendable {
      case queued
      case retrying
      case planning
      case waitingToHash = "waiting-to-hash"
      case hashing
      case waitingToUpload = "waiting-to-upload"
      case uploading
      case waitingToDownload = "waiting-to-download"
      case downloading
    }
  }

  /// What `vapor blocked` and `vapor ignored` say of a file. Mirrors
  /// `core/cli/src/commands/blocked.rs` and `ignored.rs`.
  public enum NotSyncing {
    /// A file whose tries keep failing, and that Vapor tries again.
    public static let blocked = "blocked"
    /// A file that Vapor stopped trying.
    public static let failed = "failed"
    /// What an ignore rule keeps out.
    public static let causeRule = "rule"
    public static let folderKind = "folder"
    /// How long the app waits for `vapor ignored`, which walks the whole
    /// local folder.
    public static let ignoredTimeoutSeconds = 300
  }

  /// The questions of `vapor decisions list` that the app tells apart:
  /// the two about a sync folder, the one whose files it can reveal, and
  /// those that hold a whole profile.
  public enum Decision {
    public static let rootMissing = "root-missing"
    public static let rootReplaced = "root-replaced"
    public static let conflict = "conflict"
    /// A file on one side is a folder, a link, or a special file on the
    /// other.
    public static let typeMismatch = "type-mismatch"
    public static let unsyncableName = "unsyncable-name"
    /// Names in one folder that one of the two sides cannot hold.
    public static let folderNames = "folder-names"
    /// Names in one cloud folder that more than one object has.
    public static let folderTwins = "folder-twins"
    /// Its answer that keeps the newest file of each name. `keep-1` keeps the
    /// first object of the one name that it lists, and so on.
    public static let keepNewest = "keep-newest"
    public static let keepOnePrefix = "keep-"
    /// Why equal files of one name stay, in the evidence of `folder-twins`.
    public static let whyOfSomebodyElse = "of-somebody-else"
    public static let whyShared = "shared"
    public static let whyRefused = "refused"
    /// The answer of these three that leaves the names out of sync.
    public static let skip = "skip"
    /// The answer of `folder-names` and `unsyncable-name` that gives the names
    /// new ones.
    public static let rename = "rename"
    /// Why the disk of this device refuses a name, in the evidence of
    /// `folder-names`.
    public static let whyDisk = "disk"
    /// Why a file that is here as a copy can have the name that it has in the cloud.
    public static let whyRealName = "real-name"
    /// A folder that the user removed here holds files in the cloud that
    /// never synced.
    public static let cloudOnlyFiles = "cloud-only-files"
    /// The answers of `type-mismatch` that keep one side.
    public static let preferLocal = "prefer-local"
    public static let preferCloud = "prefer-cloud"
    /// The one that keeps both.
    public static let keepBoth = "keep-both"
    /// The answers of `cloud-only-files`.
    public static let keep = "keep"
    public static let remove = "remove"
    /// The device of a version that another upload replaced, in the
    /// evidence of a conflict.
    public static let replacedVersion = "replaced"
    /// The same for the older one of two versions that met with no sync before. The newer one
    /// has the name of the file then.
    public static let olderVersion = "older"
    /// What a side of `type-mismatch` is, in its evidence.
    public static let sideFolder = "directory"
    public static let sideFile = "file"
    /// The side of a question about a sync folder, in its evidence.
    public static let sideCloud = "cloud"
    /// The scope of a question about a whole profile.
    public static let profileScope = "profile"

    /// Why `vapor decisions` refuses, as the `code` of its answer names
    /// it. The question is not the one that the user read.
    public static let refusalVersionsChanged = "versions-changed"
    /// The question is not open any more.
    public static let refusalQuestionClosed = "question-closed"
    /// The confirmation of a one-way mode, which holds its profile, and
    /// its one answer.
    public static let oneWayMode = "one-way-mode"
    /// Why it asks more than the plain question, in `asksAgain` of its
    /// evidence: the folder that the mirror copies from has no file that
    /// syncs, or it is not the one that the user confirmed.
    public static let nothingSyncs = "nothing-syncs"
    public static let notAllRead = "not-all-read"
    public static let anotherFolder = "another-folder"
    public static let enable = "enable"

    /// How long the app waits for `vapor decisions resolve`. The answer
    /// to a conflict moves files to the trash, and on a volume that
    /// takes no trash folder it copies them, so it gets longer than
    /// another command.
    public static let answerTimeoutSeconds = 600
  }

  /// The kinds of the events of `vapor timeline`. Mirrors
  /// `core/shared/src/constants.rs::timeline`.
  public enum TimelineKind: String, CaseIterable, Sendable {
    case runState = "run-state"
    case throttle
    case profile
    case config
    case decision
    case conflict
    case collision
    case file
    case failure
    case reconcile
    case feed
    case cloudRoot = "cloud-root"
    case signIn = "sign-in"
    case cloudFull = "cloud-full"
    case deviceFull = "device-full"
    case trashRoom = "trash-room"

    /// The profile id of an event of the whole install, such as a change
    /// of the settings. No profile can have it.
    public static let installProfileId = "daemon"
  }

  /// What an entry of the kind `file` says. Mirrors the `DIRECTION_*`
  /// and `ACTION_*` values of `core/shared/src/constants.rs::timeline`.
  public enum TimelineFile {
    /// The side that the sync of the file changed.
    public enum Direction: String, CaseIterable, Sendable {
      /// This device changed the cloud.
      case up
      /// The cloud changed this device.
      case down
    }

    public enum Action: String, CaseIterable, Sendable {
      case added
      case changed
      case moved
      case removed
    }

    /// Why a file that has the name of another one left the cloud.
    public enum Twin: String, CaseIterable, Sendable {
      /// The two held the same.
      case equal
      /// The user chose the other one.
      case other
    }
  }

  /// How the daemon begins to say what is wrong with a pause. They mirror
  /// `core/shared/src/constants.rs::runtime`.
  public static let pauseUnread = "Vapor cannot read what you paused"
  public static let earlierPauseReturns = "Vapor cannot save this, so an earlier pause returns"

  /// What `vapor trash` says about an item, and why it refuses. The
  /// reasons and the codes mirror `core/shared/src/constants.rs::trash::*`
  /// per AGENTS.md §8.6.
  public enum Trash {
    /// The kind of an item that is a folder (`core/daemon/src/trash.rs`).
    public static let folderKind = "directory"
    /// A deletion that was made in the cloud.
    public static let reasonCloudDelete = "cloud-delete"
    /// A one-way mirror removed what its source does not have.
    public static let reasonMirrorDelete = "mirror-delete"
    /// A version of a conflicted file that the user did not keep.
    public static let reasonConflict = "conflict"
    /// An old version that a program could still write into when a newer
    /// one came from the cloud.
    public static let reasonReplaced = "replaced"
    /// Why `vapor trash empty` or `vapor trash restore` refused, as the
    /// `code` of its JSON names it.
    public static let refusedChanged = "trash-changed"
    public static let refusedInUse = "trash-in-use"
    public static let refusedGone = "trash-gone"
    public static let refusedBlocked = "trash-blocked"
    public static let refusedRestore = "trash-restore-failed"
    public static let refusedPullOnly = "trash-pull-only"

    /// How long the app waits for a restore and for an empty. A restore
    /// between two disks copies the item, and an empty removes each file
    /// on its own, so they get longer than another command.
    public static let commandTimeoutSeconds = 1800
  }

  /// The words of `vapor uninstall --json` (`constants::uninstall`), and
  /// the mode of the app binary that removes its login item.
  public enum Uninstall {
    public static let stateRemoved = "removed"
    public static let stateAbsent = "absent"

    /// A step failed. With every other code nothing changed.
    public static let stepFailed = "step-failed"
    /// The person closed the dialog of macOS for the password.
    public static let administratorCancelled = "administrator-cancelled"

    public static let keptTrash = "trash"
    public static let keptOther = "other"

    /// The argument that starts the app binary as the mode that removes
    /// the login item of the app and ends. It prints `stateRemoved` or
    /// `stateAbsent`.
    public static let removeLoginItemFlag = "--remove-login-item"

    /// How long the app waits for the removal. A person types the
    /// password in that time, and the command ends after it.
    public static let commandTimeoutSeconds = 600
  }

  public enum ServiceResult {
    public static let unchanged = "unchanged"
    public static let started = "started"
    public static let stopped = "stopped"
    public static let notInstalled = "not-installed"
    public static let crashLoopPaused = "crash-loop-paused"
    public static let relaunchDeferred = "relaunch-deferred"
    public static let acknowledged = "acknowledged"
    /// `bootstrap` on an install with no profile: nothing is registered.
    public static let notSetUp = "not-set-up"
  }

  /// The steps of `vapor init --json` and their states. Mirrors
  /// `core/shared/src/constants.rs::init::*`.
  public enum Init {
    public static let stepProfile = "profile"
    public static let stepSignIn = "sign-in"
    public static let stepService = "service"
    public static let stateDone = "done"
    public static let stateWaits = "waits"
    public static let stateFailed = "failed"
    public static let stateOff = "off"
  }

  /// The refusals of `vapor auth login` that the app has words of its
  /// own for. Mirrors `core/shared/src/constants.rs::auth::REFUSAL_*`.
  public enum SignInRefusal {
    public static let denied = "sign-in-denied"
    public static let timedOut = "sign-in-timed-out"
  }

  /// A look into a cloud: the folders of a level, a folder of a profile,
  /// the account of a sign-in. Mirrors
  /// `core/shared/src/constants.rs::folders::LOOK_TIMEOUT_SECONDS`.
  public enum CloudLook {
    public static let timeoutSeconds = 60
    /// The refusals that say nothing about the folder: the cloud gave no
    /// answer now, or it does not take the sign-in. Mirrors
    /// `constants.rs::folders::REFUSAL_*`.
    public static let unreachable = "unreachable"
    public static let noAnswer = "no-answer"
    public static let rateLimited = "rate-limited"
    public static let signInRequired = "sign-in-required"
  }

  /// The problems of `vapor profiles check` that the app reads. Mirrors
  /// `constants.rs::folders::REFUSAL_REFUSED` and `PROBLEM_MISSING`.
  public enum FolderProblems {
    /// macOS keeps Vapor out of the folder. The state of the folder says
    /// it too.
    public static let refused = "folder-refused"
    /// A mirror copies from this folder, and nothing is there.
    public static let missing = "folder-missing"
    /// The path is no folder, or Vapor cannot use it.
    public static let unusable = "folder-unusable"
    /// One of the two folders lies in the other one.
    public static let overlap = "folder-overlap"
    /// Another profile syncs the folder in a way that does not go with
    /// this one.
    public static let shared = "folder-shared"
  }

  public enum ServiceHealth {
    public static let running = "running"
    public static let notInstalled = "not-installed"
    public static let stoppedExpected = "stopped-expected"
    public static let restartDeferred = "restart-deferred"
    public static let crashLoopPaused = "crash-loop-paused"
    public static let notReached = "not-reached"
  }

  /// What `vapor profiles` and `vapor auth` say about a profile, as the
  /// `code` of their JSON names it. Mirrors the `profile`, `auth`, and
  /// `folders` modules of `core/shared/src/constants.rs` per AGENTS.md
  /// §8.6.
  public enum Profile {
    /// No profile has the id.
    public static let refusedUnknown = "profile-unknown"
    /// The cloud folder of the profile has no page on the web, or Vapor did
    /// not reach it yet.
    public static let refusedNoLink = "profile-no-link"
    /// A profile with this id was removed, and the removal is not over.
    public static let refusedRemovalOpen = "removal-open"
    /// The order of a removal, or `vapor.json`, could not be written.
    public static let refusedNotWritten = "removal-not-written"
    public static let refusedUnreadable = "configuration-unreadable"
    public static let refusedFailed = "profile-failed"
    public static let refusedInvalid = "invalid-request"

    /// What the removal of a profile waits for: the last work of the
    /// profile, a file of its sync state, or the store of its sign-in.
    public static let removalWaitsForWork = "work"
    public static let removalWaitsForState = "state"
    public static let removalWaitsForSignIn = "sign-in"

    /// Why `vapor auth account` has no answer: nobody is signed in, no
    /// route to the cloud, the cloud wants fewer requests, or it did not
    /// answer in time.
    public static let accountSignInRequired = "sign-in-required"
    public static let accountUnreachable = "unreachable"
    public static let accountRateLimited = "rate-limited"
    public static let accountNoAnswer = "no-answer"
  }

  /// The groups of `vapor.json` that Settings writes field by
  /// field, with their defaults and ranges. Mirrors the
  /// `resource_limits`, `idle_boost`, and `trash` modules of
  /// `core/shared/src/constants.rs` per AGENTS.md §8.6.
  public enum ResourceLimits {
    public static let cpuPercent = "cpuPercent"
    public static let memoryPercent = "memoryPercent"
    public static let bandwidthPercent = "bandwidthPercent"
    /// Absent means automatic: the throttle sets the number.
    public static let concurrentTransfers = "concurrentTransfers"
    public static let defaultCpuPercent = 15
    public static let defaultMemoryPercent = 10
    public static let defaultBandwidthPercent = 25
    public static let percentRange = 1...100
    public static let concurrentTransfersRange = 1...16
  }

  public enum IdleBoost {
    public static let enabled = "enabled"
    public static let cpuPercent = "cpuPercent"
    public static let defaultEnabled = true
    public static let defaultCpuPercent = 50
  }

  public enum TrashSettings {
    public static let enabled = "enabled"
    public static let retentionDays = "retentionDays"
    public static let useSystem = "useSystem"
    public static let defaultEnabled = true
    public static let defaultRetentionDays = 7
    /// The core reads `retentionDays` as an unsigned 32-bit number, and a
    /// value out of its range makes it drop the whole `trash` group.
    public static let retentionDaysRange = 1...Int(UInt32.max)
    public static let defaultUseSystem = false
  }

  /// Accepted `syncMode` values. Mirrors
  /// `core/shared/src/constants.rs::sync_mode::*` per AGENTS.md §8.6.
  public enum SyncModes {
    public static let twoWay = "two-way"
    public static let pullOnly = "pull-only"
    public static let pushOnly = "push-only"
    public static let all = [twoWay, pullOnly, pushOnly]

    /// A mirror: one side is made to match the other.
    public static func isOneWay(_ mode: String) -> Bool {
      mode == pullOnly || mode == pushOnly
    }
  }

  /// Accepted `userActivity` values: who counts as a user at the device
  /// on a host that gives no input signal. Mirrors
  /// `core/shared/src/constants.rs::user_activity::*` per AGENTS.md §8.6.
  public enum UserActivity {
    public static let auto = "auto"
    public static let always = "always"
    public static let never = "never"
    public static let all = [auto, always, never]
  }

  /// The notifications that the app gives through macOS. The app alone
  /// gives them, so nothing in the Rust core mirrors these.
  public enum Notification {
    /// One profile and one kind get at most one banner in this time. A
    /// new thing inside it changes the entry in Notification Center
    /// with no banner.
    public static let bannerIntervalSeconds: TimeInterval = 10 * 60
    /// macOS shows no banner for a post at the moment that the user
    /// allows notifications, and one some seconds later.
    public static let firstPostDelaySeconds: TimeInterval = 3
  }

  /// The start of the app again after an install replaced its bundle.
  /// Only the app does it, so nothing in the Rust core mirrors these.
  public enum Update {
    /// macOS tells the app about all the files that changed in this time
    /// at once. A bundle that was replaced as a whole comes with no wait.
    public static let bundleChangeLatencySeconds: TimeInterval = 5
    /// The argument of a build that the build before it started, with
    /// the process id of that one after it.
    public static let startedAfterUpdateFlag = "--after-update"
    /// How long the new app waits for the end of the old one before it
    /// shows its menu bar item all the same.
    public static let oldAppEndSeconds: TimeInterval = 10
  }
}
