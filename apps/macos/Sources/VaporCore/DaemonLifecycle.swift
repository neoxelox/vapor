import Foundation

/// Result of a lifecycle action, decoded from the `vapor service …`
/// JSON contract. `relaunchDeferred(.infinity)` represents the
/// crash-loop paused state (mirrors `Duration::MAX` on the Rust side).
public enum DaemonLifecycleActionResult: Equatable, Sendable {
  case unchanged
  case started
  case stopped
  case relaunchDeferred(TimeInterval)
  /// No service definition is registered, so there was nothing to
  /// start or restart; turning auto-launch on is what registers one.
  case notInstalled
  /// `bootstrap` on an install with no profile: nothing was registered,
  /// and nothing starts before the setup's Start.
  case notSetUp
}

/// Why a command that worked started no daemon: the pause after repeated
/// crashes, which only the user ends.
public struct DaemonStartPaused: Error, Equatable, Sendable {
  public init() {}
}

/// The health of the daemon job, as `vapor service status` reads it.
/// The supervisor job does the restarts; the app only shows what it
/// finds. `restartDeferred` covers an exit that the supervisor has not
/// answered yet, with the time its backoff still runs.
public enum ServiceHealthOutcome: Equatable, Sendable {
  case running
  case notInstalled
  case stoppedExpected
  case restartDeferred(TimeInterval)
  /// The daemon does not run, and no start works until the user
  /// acknowledges the pause.
  case crashLoopPaused
}

/// Decoded `vapor service status --json`: the subset the app uses.
public struct ServiceStatusSnapshot: Equatable, Sendable {
  public var health: ServiceHealthOutcome
  /// The start-at-login setting as `vapor.json` holds it now, `nil` when
  /// the CLI could not read it.
  public var autoLaunchEnabled: Bool?
  /// What the daemon of this install sends when something changed.
  public var messages: MessageNames?

  public init(
    health: ServiceHealthOutcome, autoLaunchEnabled: Bool?, messages: MessageNames? = nil
  ) {
    self.health = health
    self.autoLaunchEnabled = autoLaunchEnabled
    self.messages = messages
  }
}

/// A profile whose provider refused the sign-in: sync waits until the
/// user signs in again (`vapor auth login --profile <profileId>`).
public struct SignInRequest: Equatable, Hashable, Codable, Sendable {
  public var providerKind: String
  public var profileId: String
  /// The name of the profile, `nil` when it is the only one: with more
  /// than one, the user has to know which account to choose.
  public var profileName: String?

  public init(providerKind: String, profileId: String, profileName: String? = nil) {
    self.providerKind = providerKind
    self.profileId = profileId
    self.profileName = profileName
  }
}

/// The folders inside the sync folders that are on another disk, so
/// they do not sync: how many, and the first of them by path, as the
/// daemon names them.
public struct OtherVolumeFolders: Equatable, Codable, Sendable {
  public var count: UInt64
  public var named: [String]

  public init(count: UInt64, named: [String]) {
    self.count = count
    self.named = named
  }

  public static let none = OtherVolumeFolders(count: 0, named: [])
}

/// A file that cannot sync for now, and why, as the status names it.
public struct BlockedFile: Equatable, Sendable {
  public var path: String
  public var reason: String

  public init(path: String, reason: String) {
    self.path = path
    self.reason = reason
  }
}

/// One profile inside `vapor status --json`. A profile that is switched
/// off has no row.
/// `by` names who refuses it (`VaporConstants.FolderRefusal`).
public struct RefusedFolder: Equatable, Sendable, Decodable {
  public var path: String
  public var by: String

  public init(path: String, by: String) {
    self.path = path
    self.by = by
  }
}

public struct ProfileStatusSnapshot: Equatable, Sendable {
  public var id: String
  public var name: String
  public var provider: String
  public var runState: String
  /// What is watched, what stops sync, or the question it waits on.
  public var runReason: String?
  public var reconcileState: String
  public var reconcileDetail: String
  public var queued: UInt64
  public var failed: UInt64
  /// Files that cannot sync for now. `queued` does not count them.
  public var blocked: UInt64
  /// How many folders wait until Vapor can read their ignore rules.
  /// `blocked` counts such a folder as one, whatever it holds. `nil`
  /// while nobody knows it: right after a start of the daemon, or with a
  /// daemon of an older build.
  public var unreadRules: UInt64?
  /// The cloud cannot be reached now. The profile can still be `running`.
  /// `nil` for a daemon of an older build.
  public var cloudIsUnreachable: Bool?
  /// The sync folder that the system does not let Vapor read.
  public var refusedFolder: RefusedFolder?
  /// The first of them. The status names only a few, so a profile with
  /// blocked files can have none here.
  public var firstBlockedFile: BlockedFile?
  public var decisions: UInt64
  /// Goes up at each change of a question of the profile: one that
  /// comes, is answered, opens again, gets other words, or ends. Only
  /// its equality means something.
  public var decisionsRevision: UInt64
  public var signInRequired: Bool
  /// The throttle state of the profile and its reason. `nil` for a
  /// profile that does not run.
  public var throttle: Throttle?
  /// How many entries the ignore rules kept out at the last whole-scope
  /// scan. `nil` before the first one.
  public var ignoredPaths: UInt64?
  /// Files that wait for their writer, on this device and in the cloud.
  public var filesStillWritten: UInt64
  /// What a one-way mirror changed since the daemon last started the
  /// profile.
  public var mirror: MirrorCounts
  /// The numbers of the sync that goes on. `nil` for a profile at rest.
  public var round: SyncRound?

  public init(
    id: String,
    name: String = "",
    provider: String,
    runState: String,
    runReason: String? = nil,
    reconcileState: String = "",
    reconcileDetail: String = "",
    queued: UInt64 = 0,
    failed: UInt64 = 0,
    blocked: UInt64 = 0,
    unreadRules: UInt64? = nil,
    cloudIsUnreachable: Bool? = nil,
    refusedFolder: RefusedFolder? = nil,
    firstBlockedFile: BlockedFile? = nil,
    decisions: UInt64 = 0,
    decisionsRevision: UInt64 = 0,
    signInRequired: Bool = false,
    throttle: Throttle? = nil,
    ignoredPaths: UInt64? = nil,
    filesStillWritten: UInt64 = 0,
    mirror: MirrorCounts = .none,
    round: SyncRound? = nil
  ) {
    self.id = id
    self.name = name
    self.provider = provider
    self.runState = runState
    self.runReason = runReason
    self.reconcileState = reconcileState
    self.reconcileDetail = reconcileDetail
    self.queued = queued
    self.failed = failed
    self.blocked = blocked
    self.unreadRules = unreadRules
    self.cloudIsUnreachable = cloudIsUnreachable
    self.refusedFolder = refusedFolder
    self.firstBlockedFile = firstBlockedFile
    self.decisions = decisions
    self.decisionsRevision = decisionsRevision
    self.signInRequired = signInRequired
    self.throttle = throttle
    self.ignoredPaths = ignoredPaths
    self.filesStillWritten = filesStillWritten
    self.mirror = mirror
    self.round = round
  }

  /// How many files cannot sync for now. `nil` when it is not known: no
  /// one counts the files of a folder whose rules cannot be read.
  public var blockedFileCount: UInt64? { unreadRules == 0 ? blocked : nil }

  /// A scan of the sync folders waits or runs. A folder with a change
  /// waits for its scan too.
  public var hasScan: Bool {
    reconcileState == VaporConstants.ReconcileState.waiting || scanIsRunning
  }

  public var scanIsRunning: Bool { reconcileState == VaporConstants.ReconcileState.running }
}

/// Decoded `vapor status --json`: the subset the app renders.
public struct DaemonStatusSnapshot: Equatable, Sendable {
  public var runState: String
  public var throttleState: String
  public var throttleReason: String
  public var provider: String
  public var queued: UInt64
  public var failed: UInt64
  /// Set when a restart-required key of `vapor.json` changed under the
  /// running daemon; the daemon phrases the notice.
  public var restartRequired: String?
  /// What the user paused is not saved, or could not be read, in the words of
  /// the daemon.
  public var pauseProblem: String?
  /// Questions the daemon is waiting on the user for, conflicts
  /// included (`vapor decisions list`).
  public var decisions: UInt64
  /// Why the daemon is in its run state, as the daemon phrases it: a
  /// sync root it cannot ensure, a decision it waits on, a suspension.
  /// `nil` when it gives none.
  public var runReason: String?
  /// What the whole-scope scan is doing: `waiting` (queued, held by
  /// the throttle), `running`, or nothing (`idle` or empty).
  public var reconcileState: String
  /// Why the scan waits, or what it scans; empty otherwise.
  public var reconcileDetail: String
  /// Profiles on hold until the user signs in again.
  public var signInRequired: [SignInRequest]
  /// Each profile that is switched on, in the order of the daemon.
  public var profiles: [ProfileStatusSnapshot]
  /// Folders that the scans leave out because they are on another disk.
  public var otherVolumeFolders: OtherVolumeFolders
  /// Files that wait for their writer, on this device and in the cloud
  /// together: each changes with no pause long enough to sync.
  public var filesStillWritten: UInt64
  /// The limits of every profile and what the daemon uses of them.
  /// `nil` until the daemon has measured once.
  public var resources: ResourceUse?

  public init(
    runState: String,
    throttleState: String,
    throttleReason: String,
    provider: String,
    queued: UInt64,
    failed: UInt64,
    restartRequired: String? = nil,
    pauseProblem: String? = nil,
    decisions: UInt64 = 0,
    runReason: String? = nil,
    reconcileState: String = "",
    reconcileDetail: String = "",
    signInRequired: [SignInRequest] = [],
    profiles: [ProfileStatusSnapshot] = [],
    otherVolumeFolders: OtherVolumeFolders = .none,
    filesStillWritten: UInt64 = 0,
    resources: ResourceUse? = nil
  ) {
    self.runState = runState
    self.throttleState = throttleState
    self.throttleReason = throttleReason
    self.provider = provider
    self.queued = queued
    self.failed = failed
    self.restartRequired = restartRequired
    self.pauseProblem = pauseProblem
    self.decisions = decisions
    self.runReason = runReason
    self.reconcileState = reconcileState
    self.reconcileDetail = reconcileDetail
    self.signInRequired = signInRequired
    self.profiles = profiles
    self.otherVolumeFolders = otherVolumeFolders
    self.filesStillWritten = filesStillWritten
    self.resources = resources
  }

  /// The scan is queued but the throttle holds it.
  public var scanIsWaiting: Bool { reconcileState == VaporConstants.ReconcileState.waiting }
  public var scanIsRunning: Bool { reconcileState == VaporConstants.ReconcileState.running }
}

/// The app's seam onto daemon lifecycle operations. The
/// default implementation is `VaporCLIServiceController`, which invokes
/// the bundled `vapor` CLI as a subprocess: all lifecycle *policy*
/// (autolaunch persistence, crash-loop backoff and pause, supervision)
/// lives in the Rust `core/lifecycle` crate behind that CLI. Swift only
/// ever sees the outcomes.
public protocol LaunchAgentControlling {
  /// App-startup path (`vapor service bootstrap`): install + start only
  /// when autolaunch is enabled; `.unchanged` when it is disabled.
  @discardableResult
  func bootstrap() throws -> DaemonLifecycleActionResult
  /// Enable autolaunch, install the service definition, start the
  /// daemon (`vapor service install`).
  @discardableResult
  func installAndEnable() throws -> DaemonLifecycleActionResult
  /// Disable autolaunch and remove the service definition
  /// (`vapor service uninstall`), which stops the daemon.
  @discardableResult
  func disableAndUninstall() throws -> DaemonLifecycleActionResult
  /// Stop the daemon (`vapor service stop`).
  func stopDaemon() throws
  /// The daemon job and the start-at-login setting, read with nothing
  /// changed (`vapor service status`).
  func status() throws -> ServiceStatusSnapshot
  /// Clear a crash-loop pause (`vapor service acknowledge`).
  func acknowledgeCrashLoopPause() throws
  /// Stop and start the daemon (`vapor service restart`), which is how
  /// a restart-required configuration change takes effect.
  @discardableResult
  func restartDaemon() throws -> DaemonLifecycleActionResult
  /// Live daemon status over IPC (`vapor status --json`). Throws when
  /// the daemon is not running.
  func daemonStatus() throws -> DaemonStatusSnapshot
  /// The profiles that `vapor.json` names, also the disabled ones and
  /// also with no daemon (`vapor profiles list --json`). Throws when
  /// the file cannot be read.
  func profiles() throws -> [SyncProfile]
  /// The user's on-demand sync (`vapor reconcile --json`), of one
  /// profile or of all of them when `profile` is `nil`: a scan of both
  /// roots that does not wait for an idle moment, a short boost that
  /// releases deferred work, and a try at once of each file that waits
  /// for its next try. Throws when the daemon is not running or refuses.
  func reconcile(profile: String?) throws
  /// Holds sync (`vapor pause --json`), of one profile or of all of them
  /// when `profile` is `nil`. Throws when the daemon is not running or
  /// refuses.
  func pause(profile: String?) throws
  /// Ends the pause (`vapor resume --json`), with the same choice.
  func resume(profile: String?) throws
  /// The questions that wait for the user (`vapor decisions list
  /// --json`). The status only counts them.
  func openQuestions() throws -> OpenQuestionList
  /// What the running daemon did of late (`vapor timeline --json`). With
  /// the cursor of an earlier answer, only what came after it.
  /// Throws when the daemon is not running.
  func timeline(after cursor: String?) throws -> TimelineEventList
  /// The work that waits or moves, of every profile, each item with why
  /// it does not move (`vapor diagnostics --json`). Throws when the
  /// daemon is not running.
  func workList() throws -> WorkList
  /// The files of a profile that cannot sync (`vapor blocked --profile
  /// <id> --json`). Needs no daemon.
  func filesThatCannotSync(profile: String) throws -> CannotSyncList
  /// What does not sync in the local folder of a profile, and why
  /// (`vapor ignored --profile <id> --json`). The CLI walks the whole
  /// folder, so `cancellation` can end it. Needs no daemon.
  func ignoredPaths(profile: String, cancellation: VaporCLICancellation) throws -> IgnoredList
  /// Answers a question (`vapor decisions resolve --json`) with the key
  /// of one of its options. Works with the daemon stopped too. Throws
  /// when the CLI refuses the answer, which changes nothing: so it does
  /// for a question that is not the same any more.
  func answer(_ question: OpenQuestion, with option: String) throws
  /// How Vapor does (`vapor stats --json`), of one profile or of all of
  /// them. Needs no daemon, as the two below.
  func stats(_ range: StatsRange, profile: String?) throws -> StatsSummary
  /// The same as a short text for somebody who helps (`vapor stats
  /// --text`). It names no file, no folder, and no account.
  func statsText(_ range: StatsRange, profile: String?) throws -> String
  /// Every number that Vapor keeps, as a file (`vapor stats --export`).
  func exportStats(to file: URL) throws
  /// What Vapor removed and keeps, of every profile (`vapor trash list
  /// --json`). Needs no daemon, as the two below.
  func trashListing() throws -> TrashListing
  /// Puts an item back (`vapor trash restore --json`) at the path that
  /// the mode of its profile gives, or next to it when that path is
  /// taken. Returns where it is.
  func restore(_ item: TrashItem.ID) throws -> RestoredItem
  /// Deletes for good what one place holds (`vapor trash empty --yes
  /// --json`). Asks nothing: the caller has the confirmation of the
  /// user. Returns how many items went. Throws `TrashChanged` when the
  /// place holds another set than the one that `mark` names, or cannot be
  /// read.
  func emptyTrash(in place: TrashPlace, mark: String) throws -> Int
  /// Signs the profile in to its provider again (`vapor auth login
  /// --profile <profile> --browser`; the profile's provider decides the
  /// flow): the CLI opens the consent page and blocks until the browser
  /// answers, its deadline passes, or `cancellation` ends it. The
  /// running daemon notices the new sign-in on its own.
  func signIn(profile: String, cancellation: VaporCLICancellation) throws
  /// What a removal of Vapor takes and keeps (`vapor uninstall --dry-run
  /// --json`). Changes nothing.
  func uninstallPlan() throws -> UninstallReport
  /// Removes Vapor (`vapor uninstall --dialog --yes --json`), and the
  /// trash of this device when `emptyTrash`. macOS asks for the password
  /// in a dialog. A refusal and a failed step return their report too.
  func uninstall(emptyTrash: Bool) throws -> UninstallReport

  // The setup of a profile. Each one changes nothing but the four that
  // say what they write.

  /// The providers a new profile can sync with (`vapor providers
  /// --json`).
  func providers() throws -> [ProviderChoice]
  /// The sign-ins that no profile uses yet (`pending` and `switching` of
  /// `vapor auth status --json`).
  func pendingSignIns() throws -> [PendingSignIn]
  /// The browser sign-in of a profile that does not exist yet (`vapor
  /// auth login --provider <provider> [--profile <profile>] --browser`):
  /// the first profile when `profile` is `nil`. For a profile that
  /// exists and has another provider, the sign-in waits for the change
  /// of the provider. It stores the sign-in and blocks as
  /// `signIn(profile:cancellation:)` does.
  func signIn(provider: String, profile: String?, cancellation: VaporCLICancellation) throws
  /// The account of a sign-in, as the cloud says it (`vapor auth account
  /// --json`), with no address for a provider with no account. With no `provider`, the one that the profile has.
  func account(profile: String?, provider: String?) throws -> SignedInAccount
  /// The picture of that account, a file of this Mac, as the same command
  /// brings it. `nil` when there is none.
  func picture(profile: String) throws -> String?
  /// Removes the sign-in of a profile to `provider`, or each one that it
  /// has with `nil`, also one that waits (`vapor auth logout --profile
  /// <profile> [--provider <provider>] --json`). Returns whether there
  /// was one.
  @discardableResult
  func signOut(profile: String, provider: String?) throws -> Bool
  /// What is at the folders of a profile, and what keeps them from
  /// syncing (`vapor profiles check --stdin --json`).
  func check(_ request: ProfileCheckRequest) throws -> ProfileCheck
  /// One level of the folders of a cloud (`vapor folders list --stdin
  /// --json`).
  func folders(provider: String, profile: String?, path: String?) throws -> CloudFolderListing
  /// Start of a first run (`vapor init --stdin --json`): writes the
  /// profile, registers the jobs when `startAtLogin`, and starts the
  /// daemon. A step that waits or failed is in the report, not thrown.
  func initialize(_ profile: NewProfile, startAtLogin: Bool) throws -> InitReport
  /// Start of "Add Profile" (`vapor profiles add --stdin --json`).
  func add(_ profile: NewProfile) throws -> AddedProfile
  /// The removals of profiles that are not over (`removals` of `vapor
  /// profiles list --json`). Throws when the file cannot be read.
  func profileRemovals() throws -> [OpenRemoval]
  /// The web page of the cloud folder of a profile (`vapor profiles link
  /// <id> --json`). It holds the id of the folder, so the app logs none.
  func webPage(ofProfile profile: String) throws -> URL
  /// Gives a profile another name (`vapor profiles rename <id> --stdin
  /// --json`). Throws the refusal of the CLI, with its code.
  func rename(profile: String, to name: String) throws -> ProfileChange
  /// Switches a profile on or off (`vapor profiles enable|disable <id>
  /// --json`). Off keeps its sync state, its sign-in, and its files.
  func setEnabled(_ enabled: Bool, profile: String) throws -> ProfileChange
  /// Sets the sync mode of a profile (`vapor profiles set <id> --stdin
  /// --json`). To a one-way mode the answer has the confirmation that
  /// the profile waits for.
  func setMode(_ mode: String, profile: String) throws -> ProfileChange
  /// Gives a profile another folder on this device or in the cloud
  /// (`vapor profiles set <id> --stdin --json`). The path goes on stdin,
  /// with its own letters.
  func setFolder(_ folder: SetupFolder, to path: String, profile: String) throws
    -> ProfileChange
  /// Gives a profile another provider and the cloud folder there
  /// (`vapor profiles set <id> --stdin --json`), and removes its sign-in
  /// to the provider before. Refused while the new provider needs a
  /// sign-in that is not there.
  func setProvider(_ provider: String, cloud: String, profile: String) throws -> ProfileChange
  /// Removes a profile (`vapor profiles remove <id> --yes --json`). Asks
  /// nothing: the caller has the confirmation of the user. The files in
  /// both folders and in the trash stay.
  func removeProfile(_ profile: String) throws -> RemovedProfile
}

/// Outcome of a login-item registration attempt, surfaced so the UI
/// can distinguish "will launch at login" from "macOS is blocking it".
/// Silently reporting success while the app will not actually launch at
/// login violates the degrade-safely rule for permissioned features.
public enum LoginItemRegistrationOutcome: Equatable, Sendable {
  case registered
  /// macOS deferred or refused the registration: typically the user
  /// disabled the login item in System Settings, or device management
  /// policy blocks it. The user must approve it under System Settings
  /// › General › Login Items.
  case requiresApproval
  case failed(String)
  /// No login-item controller is wired (tests, hosts without
  /// ServiceManagement).
  case unavailable
}

public protocol LoginItemControlling {
  @discardableResult
  func register() throws -> LoginItemRegistrationOutcome
  /// What macOS does with the login item now, `nil` when it has none of
  /// this app.
  func currentOutcome() -> LoginItemRegistrationOutcome?
  func unregister() throws
  /// Opens System Settings at the Login Items pane so the user can
  /// approve a blocked registration. No-op where unsupported.
  func openLoginItemSettings()
}

public struct NoopLoginItemController: LoginItemControlling {
  public init() {}

  @discardableResult
  public func register() throws -> LoginItemRegistrationOutcome { .unavailable }

  public func currentOutcome() -> LoginItemRegistrationOutcome? { nil }

  public func unregister() throws {}

  public func openLoginItemSettings() {}
}

public struct NoopLaunchAgentController: LaunchAgentControlling {
  public init() {}

  public func bootstrap() throws -> DaemonLifecycleActionResult { .unchanged }

  public func installAndEnable() throws -> DaemonLifecycleActionResult { .unchanged }

  public func disableAndUninstall() throws -> DaemonLifecycleActionResult { .unchanged }

  public func stopDaemon() throws {}

  public func status() throws -> ServiceStatusSnapshot {
    ServiceStatusSnapshot(
      health: .notInstalled, autoLaunchEnabled: VaporConstants.Defaults.autoLaunch)
  }

  public func acknowledgeCrashLoopPause() throws {}

  public func restartDaemon() throws -> DaemonLifecycleActionResult { .unchanged }

  public func daemonStatus() throws -> DaemonStatusSnapshot {
    struct NotRunning: Error {}
    throw NotRunning()
  }

  public func profiles() throws -> [SyncProfile] { [] }

  public func reconcile(profile _: String?) throws {}

  public func pause(profile _: String?) throws {}

  public func resume(profile _: String?) throws {}

  public func openQuestions() throws -> OpenQuestionList { OpenQuestionList() }

  public func timeline(after cursor: String?) throws -> TimelineEventList { TimelineEventList() }

  public func workList() throws -> WorkList { WorkList() }

  public func filesThatCannotSync(profile _: String) throws -> CannotSyncList {
    CannotSyncList()
  }

  public func ignoredPaths(
    profile _: String, cancellation _: VaporCLICancellation
  ) throws -> IgnoredList { IgnoredList() }

  public func answer(_: OpenQuestion, with _: String) throws {}

  public func stats(_: StatsRange, profile _: String?) throws -> StatsSummary {
    throw CocoaError(.featureUnsupported)
  }

  public func statsText(_: StatsRange, profile _: String?) throws -> String { "" }

  public func exportStats(to _: URL) throws {}

  public func trashListing() throws -> TrashListing { TrashListing() }

  public func restore(_: TrashItem.ID) throws -> RestoredItem {
    RestoredItem(aimedAt: "", path: "")
  }

  public func emptyTrash(in _: TrashPlace, mark _: String) throws -> Int { 0 }

  public func signIn(profile _: String, cancellation _: VaporCLICancellation) throws {}

  public func uninstallPlan() throws -> UninstallReport {
    UninstallReport(uninstalled: true, directory: "")
  }

  public func uninstall(emptyTrash _: Bool) throws -> UninstallReport {
    UninstallReport(uninstalled: true, directory: "")
  }

  public func providers() throws -> [ProviderChoice] { [] }

  public func pendingSignIns() throws -> [PendingSignIn] { [] }

  public func signIn(
    provider _: String, profile _: String?, cancellation _: VaporCLICancellation
  ) throws {}

  public func account(profile _: String?, provider _: String?) throws -> SignedInAccount {
    SignedInAccount()
  }

  public func picture(profile _: String) throws -> String? { nil }

  public func signOut(profile _: String, provider _: String?) throws -> Bool { false }

  public func check(_: ProfileCheckRequest) throws -> ProfileCheck { ProfileCheck() }

  public func folders(provider _: String, profile _: String?, path: String?) throws
    -> CloudFolderListing
  {
    CloudFolderListing(path: path ?? "/", parent: nil, folders: [])
  }

  public func initialize(_: NewProfile, startAtLogin _: Bool) throws -> InitReport {
    InitReport(initialized: true, steps: [])
  }

  public func add(_ profile: NewProfile) throws -> AddedProfile {
    AddedProfile(id: profile.id ?? "")
  }

  public func profileRemovals() throws -> [OpenRemoval] { [] }

  public func webPage(ofProfile _: String) throws -> URL {
    throw CocoaError(.featureUnsupported)
  }

  public func rename(profile: String, to name: String) throws -> ProfileChange {
    ProfileChange(
      profile: SyncProfile(
        id: profile, name: name, providerKind: VaporConstants.Provider.defaultKind),
      changed: false)
  }

  public func setEnabled(_ enabled: Bool, profile: String) throws -> ProfileChange {
    ProfileChange(
      profile: SyncProfile(
        id: profile, name: profile, providerKind: VaporConstants.Provider.defaultKind,
        isEnabled: enabled),
      changed: false)
  }

  public func setMode(_ mode: String, profile: String) throws -> ProfileChange {
    ProfileChange(
      profile: SyncProfile(
        id: profile, name: profile, providerKind: VaporConstants.Provider.defaultKind,
        syncMode: mode),
      changed: false)
  }

  public func setFolder(_: SetupFolder, to _: String, profile: String) throws -> ProfileChange {
    ProfileChange(
      profile: SyncProfile(
        id: profile, name: profile, providerKind: VaporConstants.Provider.defaultKind),
      changed: false)
  }

  public func setProvider(_ provider: String, cloud _: String, profile: String) throws
    -> ProfileChange
  {
    ProfileChange(
      profile: SyncProfile(id: profile, name: profile, providerKind: provider), changed: false)
  }

  public func removeProfile(_ profile: String) throws -> RemovedProfile {
    RemovedProfile(id: profile, name: profile)
  }
}

/// Thin coordinator over the `LaunchAgentControlling` seam. Owns
/// serialization (one lifecycle operation at a time) and macOS login-item
/// registration; every lifecycle decision is delegated to the Rust
/// `core/lifecycle` layer through the controller, no runtime or
/// lifecycle policy lives in Swift.
public final class DaemonLifecycleManager: @unchecked Sendable {
  private let launchAgentController: any LaunchAgentControlling
  private let loginItemController: (any LoginItemControlling)?
  /// Guarded by `stateQueue`: every mutation happens inside the
  /// serialized lifecycle operations, and the public accessor reads
  /// through the same queue.
  private var loginItemOutcome: LoginItemRegistrationOutcome = .unavailable
  /// One lifecycle operation at a time. A periodic read in the middle of
  /// an install or an uninstall would show a state that exists only
  /// halfway through it, so the app has one manager for all of them.
  private let stateQueue = DispatchQueue(label: "sh.arn.vapor.daemon-lifecycle.state")
  private let logger: StructuredLogger

  public init(
    launchAgentController: any LaunchAgentControlling,
    loginItemController: (any LoginItemControlling)? = nil,
    logger: StructuredLogger = StructuredLogger(component: "daemon-lifecycle")
  ) {
    self.launchAgentController = launchAgentController
    self.loginItemController = loginItemController
    self.logger = logger
  }

  public static func placeholder() -> DaemonLifecycleManager {
    DaemonLifecycleManager(
      launchAgentController: NoopLaunchAgentController(),
      loginItemController: nil
    )
  }

  @discardableResult
  public func bootstrapIfNeeded() throws -> DaemonLifecycleActionResult {
    try stateQueue.sync {
      let result = try launchAgentController.bootstrap()
      if result == .notSetUp {
        // The setup's Start registers the jobs, and the login item
        // with them.
        logger.info("Lifecycle bootstrap registered nothing: no profile yet")
        return result
      }
      if result == .unchanged {
        // The key is off. A terminal can turn it off with the app
        // closed, and only the app can remove its own login item.
        unregisterLoginItemIfAvailable()
        logger.debug("Lifecycle bootstrap was a no-op (auto-launch disabled)")
        return result
      }

      registerLoginItemIfAvailable()
      logger.info(
        "Lifecycle bootstrap completed",
        metadata: ["result": String(describing: result)]
      )
      return result
    }
  }

  @discardableResult
  public func setAutoLaunchEnabled(_ enabled: Bool) throws -> DaemonLifecycleActionResult {
    try stateQueue.sync {
      logger.info("Updating auto-launch setting", metadata: ["enabled": String(enabled)])

      if enabled {
        let result = try launchAgentController.installAndEnable()
        registerLoginItemIfAvailable()
        return result
      }

      let result = try launchAgentController.disableAndUninstall()
      unregisterLoginItemIfAvailable()
      logger.warning("Disabled auto-launch; crash-loop state was reset by the lifecycle core")
      return result
    }
  }

  public func acknowledgeCrashLoopPause() throws {
    try stateQueue.sync {
      try launchAgentController.acknowledgeCrashLoopPause()
      logger.warning("Acknowledged crash-loop pause; auto-restart may proceed again")
    }
  }

  public func stopDaemonForTermination() throws {
    try stateQueue.sync {
      try launchAgentController.stopDaemon()
      logger.warning("Requested daemon stop for app termination")
    }
  }

  /// The daemon job and the start-at-login setting, read through
  /// `vapor service status`. Nothing is restarted from here: detection,
  /// crash registration, and restart policy run in the Rust lifecycle
  /// core, in the supervisor job. Waits for a lifecycle operation that
  /// runs, so it never shows a state that exists only halfway through.
  public func serviceStatus() throws -> ServiceStatusSnapshot {
    try stateQueue.sync {
      try launchAgentController.status()
    }
  }

  /// Live daemon status over IPC. Read-only, so it does not need the
  /// lifecycle queue; a daemon that is not running throws.
  public func daemonStatus() throws -> DaemonStatusSnapshot {
    try launchAgentController.daemonStatus()
  }

  /// The profiles of the install. Read-only, like the status.
  public func profiles() throws -> [SyncProfile] {
    try launchAgentController.profiles()
  }

  /// Stop and start the daemon; the way a restart-required
  /// configuration change is applied.
  @discardableResult
  public func restartDaemon() throws -> DaemonLifecycleActionResult {
    try stateQueue.sync {
      let result = try launchAgentController.restartDaemon()
      logger.info("Requested daemon restart", metadata: ["result": String(describing: result)])
      return result
    }
  }

  /// Asks the running daemon to scan both roots now, whatever the
  /// throttle says short of suspended, for one profile or for all.
  public func reconcile(profile: String?) throws {
    try stateQueue.sync {
      try launchAgentController.reconcile(profile: profile)
      logger.info("Requested an on-demand reconcile", metadata: ["profile": profile ?? "all"])
    }
  }

  /// Holds sync of one profile, or of all of them.
  public func pause(profile: String?) throws {
    try stateQueue.sync {
      try launchAgentController.pause(profile: profile)
      logger.info("Requested a pause", metadata: ["profile": profile ?? "all"])
    }
  }

  /// Ends the pause of one profile, or of all of them.
  public func resume(profile: String?) throws {
    try stateQueue.sync {
      try launchAgentController.resume(profile: profile)
      logger.info("Requested a resume", metadata: ["profile": profile ?? "all"])
    }
  }

  /// The questions that wait for the user. Read-only, as `daemonStatus`.
  public func openQuestions() throws -> OpenQuestionList {
    try launchAgentController.openQuestions()
  }

  /// What the daemon did of late. Read-only, as `daemonStatus`.
  public func timeline(after cursor: String? = nil) throws -> TimelineEventList {
    try launchAgentController.timeline(after: cursor)
  }

  /// The work that waits or moves. Read-only, as `daemonStatus`.
  public func workList() throws -> WorkList {
    try launchAgentController.workList()
  }

  /// The files of a profile that cannot sync. Read-only, as
  /// `daemonStatus`.
  public func filesThatCannotSync(profile: String) throws -> CannotSyncList {
    try launchAgentController.filesThatCannotSync(profile: profile)
  }

  /// What does not sync in a local folder. Read-only, as `daemonStatus`.
  public func ignoredPaths(
    profile: String, cancellation: VaporCLICancellation
  ) throws -> IgnoredList {
    try launchAgentController.ignoredPaths(profile: profile, cancellation: cancellation)
  }

  /// Answers a question. Stays off the lifecycle queue: an answer can
  /// move files for a while, and supervision must keep ticking.
  public func answer(_ question: OpenQuestion, with option: String) throws {
    let metadata = ["profile": question.profileId, "question": String(question.number)]
    logger.info("Answering a question", metadata: metadata)
    try launchAgentController.answer(question, with: option)
    logger.info("The answer was taken", metadata: metadata)
  }

  /// How Vapor does. Read-only, as `daemonStatus`.
  public func stats(_ range: StatsRange, profile: String?) throws -> StatsSummary {
    try launchAgentController.stats(range, profile: profile)
  }

  public func statsText(_ range: StatsRange, profile: String?) throws -> String {
    try launchAgentController.statsText(range, profile: profile)
  }

  public func exportStats(to file: URL) throws {
    try launchAgentController.exportStats(to: file)
  }

  /// What the trash holds. Read-only, as `daemonStatus`.
  public func trashListing() throws -> TrashListing {
    try launchAgentController.trashListing()
  }

  /// Puts an item of the trash back. Stays off the lifecycle queue, as
  /// the empty below: both can take as long as the disk needs.
  public func restore(_ item: TrashItem.ID) throws -> RestoredItem {
    let restored = try launchAgentController.restore(item)
    logger.info(
      "Restored an item of the trash",
      metadata: ["profile": item.profileId, "location": item.location.rawValue])
    return restored
  }

  public func emptyTrash(in place: TrashPlace, mark: String) throws -> Int {
    let removed = try launchAgentController.emptyTrash(in: place, mark: mark)
    logger.info(
      "Emptied the trash",
      metadata: [
        "profile": place.profileId, "location": place.location.rawValue,
        "removed": String(removed),
      ])
    return removed
  }

  /// Signs a profile in to its provider again. Stays off the lifecycle
  /// queue: the browser consent can take minutes, and supervision must
  /// keep ticking while the user is in the browser.
  public func signIn(profile: String, cancellation: VaporCLICancellation) throws {
    logger.info("Starting a browser sign-in", metadata: ["profile": profile])
    try launchAgentController.signIn(profile: profile, cancellation: cancellation)
    logger.info("Sign-in stored", metadata: ["profile": profile])
  }

  /// What a removal of Vapor takes and keeps. Read-only, as
  /// `daemonStatus`.
  public func uninstallPlan() throws -> UninstallReport {
    try launchAgentController.uninstallPlan()
  }

  /// Removes the login item of the app, and says whether the app had
  /// one: one that macOS keeps, or one that the app asked for and macOS
  /// blocks or refused. Only the app can remove it, so it goes before
  /// the command that removes the app.
  public func removeLoginItem() -> Bool {
    stateQueue.sync {
      let hadOne =
        loginItemOutcome != .unavailable || loginItemController?.currentOutcome() != nil
      unregisterLoginItemIfAvailable()
      return hadOne
    }
  }

  /// Reads the login item that an earlier start of the app registered,
  /// and changes nothing.
  public func takeLoginItemAsItIs() {
    stateQueue.sync {
      loginItemOutcome = loginItemController?.currentOutcome() ?? .unavailable
    }
  }

  /// Registers the login item again, after a removal that changed
  /// nothing.
  public func restoreLoginItem() {
    stateQueue.sync {
      registerLoginItemIfAvailable()
    }
  }

  /// Removes Vapor. Writes no log line: once the command runs, a line
  /// would make the runtime directory again.
  public func uninstall(emptyTrash: Bool) throws -> UninstallReport {
    try launchAgentController.uninstall(emptyTrash: emptyTrash)
  }

  // The setup of a profile. The reads and the sign-in stay off the
  // lifecycle queue, as `signIn(profile:cancellation:)`: a look into a
  // cloud can take a minute.

  public func providers() throws -> [ProviderChoice] {
    try launchAgentController.providers()
  }

  public func pendingSignIns() throws -> [PendingSignIn] {
    try launchAgentController.pendingSignIns()
  }

  public func signIn(
    provider: String, profile: String?, cancellation: VaporCLICancellation
  ) throws {
    let metadata = ["provider": provider, "profile": profile ?? "first"]
    logger.info("Starting the browser sign-in of a setup", metadata: metadata)
    try launchAgentController.signIn(
      provider: provider, profile: profile, cancellation: cancellation)
    logger.info("Sign-in stored", metadata: metadata)
  }

  /// No log line here: the account is a person's address.
  public func account(profile: String?, provider: String? = nil) throws -> SignedInAccount {
    try launchAgentController.account(profile: profile, provider: provider)
  }

  public func picture(profile: String) throws -> String? {
    try launchAgentController.picture(profile: profile)
  }

  /// The sign-in of a profile in Settings, or of one that the setup
  /// did not add.
  @discardableResult
  public func signOut(profile: String, provider: String? = nil) throws -> Bool {
    let removed = try launchAgentController.signOut(profile: profile, provider: provider)
    logger.info(
      "Removed the sign-in of a profile",
      metadata: [
        "profile": profile, "provider": provider ?? "every", "removed": String(removed),
      ])
    return removed
  }

  public func check(_ request: ProfileCheckRequest) throws -> ProfileCheck {
    try launchAgentController.check(request)
  }

  public func folders(
    provider: String, profile: String?, path: String?
  ) throws -> CloudFolderListing {
    try launchAgentController.folders(provider: provider, profile: profile, path: path)
  }

  /// Start of a first run. It registers the jobs, so it is a lifecycle
  /// operation, and the login item follows the service step as it
  /// follows `bootstrap`.
  public func initialize(_ profile: NewProfile, startAtLogin: Bool) throws -> InitReport {
    try stateQueue.sync {
      let report = try launchAgentController.initialize(profile, startAtLogin: startAtLogin)
      if report.step(VaporConstants.Init.stepService)?.state == VaporConstants.Init.stateDone {
        registerLoginItemIfAvailable()
      }
      logger.info(
        "Setup started the first profile",
        metadata: [
          "initialized": String(report.initialized),
          "steps": report.steps.map { "\($0.name)=\($0.state)" }.joined(separator: " "),
        ])
      return report
    }
  }

  /// Start of "Add Profile". The running daemon takes the profile from
  /// `vapor.json`, so nothing of the lifecycle changes.
  public func add(_ profile: NewProfile) throws -> AddedProfile {
    let added = try launchAgentController.add(profile)
    logger.info(
      "Setup added a profile",
      metadata: ["profile": added.id, "waitsForConfirmation": String(added.question != nil)])
    return added
  }

  /// The removals that are not over. Read-only, as `daemonStatus`.
  public func profileRemovals() throws -> [OpenRemoval] {
    try launchAgentController.profileRemovals()
  }

  /// Read-only, as `daemonStatus`.
  public func webPage(ofProfile profile: String) throws -> URL {
    try launchAgentController.webPage(ofProfile: profile)
  }

  /// The changes of a profile stay off the lifecycle queue, as an
  /// answer: a removal waits up to half a minute for the daemon.
  public func rename(profile: String, to name: String) throws -> ProfileChange {
    let change = try launchAgentController.rename(profile: profile, to: name)
    logger.info("Renamed a profile", metadata: ["profile": profile])
    return change
  }

  public func setEnabled(_ enabled: Bool, profile: String) throws -> ProfileChange {
    let change = try launchAgentController.setEnabled(enabled, profile: profile)
    logger.info(
      enabled ? "Switched a profile on" : "Switched a profile off",
      metadata: ["profile": profile])
    return change
  }

  public func setMode(_ mode: String, profile: String) throws -> ProfileChange {
    let change = try launchAgentController.setMode(mode, profile: profile)
    logger.info(
      "Set the sync mode of a profile",
      metadata: [
        "profile": profile, "mode": mode,
        "waits_for_confirmation": String(change.question != nil),
      ])
    return change
  }

  /// The path stays out of the log: it can name a person.
  public func setFolder(_ folder: SetupFolder, to path: String, profile: String) throws
    -> ProfileChange
  {
    let change = try launchAgentController.setFolder(folder, to: path, profile: profile)
    logger.info(
      "Changed a folder of a profile",
      metadata: [
        "profile": profile, "folder": folder.rawValue,
        "waits_for_confirmation": String(change.question != nil),
      ])
    return change
  }

  /// The path stays out of the log here too.
  public func setProvider(_ provider: String, cloud: String, profile: String) throws
    -> ProfileChange
  {
    let change = try launchAgentController.setProvider(
      provider, cloud: cloud, profile: profile)
    logger.info(
      "Changed the provider of a profile",
      metadata: [
        "profile": profile, "provider": provider,
        "waits_for_confirmation": String(change.question != nil),
      ])
    return change
  }

  public func removeProfile(_ profile: String) throws -> RemovedProfile {
    let removed = try launchAgentController.removeProfile(profile)
    logger.info(
      "Removed a profile",
      metadata: [
        "profile": profile, "waits_for": removed.waitsFor?.code ?? "nothing",
        "trash_folders": String(removed.trash.count),
      ])
    return removed
  }

  /// Whether macOS keeps the app from starting at login although the
  /// setting is on. The user can block the login item and approve it in
  /// System Settings at any time, and macOS tells the app neither.
  public func loginItemIsBlocked() -> Bool {
    stateQueue.sync {
      // With the setting off the app has no item to look at.
      if loginItemOutcome != .unavailable, let outcome = loginItemController?.currentOutcome() {
        loginItemOutcome = outcome
      }
      switch loginItemOutcome {
      case .requiresApproval, .failed:
        return true
      case .registered, .unavailable:
        return false
      }
    }
  }

  /// Opens System Settings at the Login Items pane.
  public func openLoginItemSettings() {
    loginItemController?.openLoginItemSettings()
  }

  private func registerLoginItemIfAvailable() {
    guard let loginItemController else {
      loginItemOutcome = .unavailable
      return
    }
    do {
      let outcome = try loginItemController.register()
      loginItemOutcome = outcome
      if outcome == .requiresApproval {
        logger.warning(
          "Login item registration requires user approval in System Settings"
        )
      }
    } catch {
      loginItemOutcome = .failed(String(describing: error))
      logger.warning(
        "Failed to register app login item",
        metadata: ["error": String(describing: error)]
      )
    }
  }

  private func unregisterLoginItemIfAvailable() {
    loginItemOutcome = .unavailable
    do {
      try loginItemController?.unregister()
    } catch {
      logger.warning(
        "Failed to unregister app login item",
        metadata: ["error": String(describing: error)]
      )
    }
  }
}
