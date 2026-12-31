/// What the app says about one profile, or about the whole install.
///
/// A profile has one of the first ten. They go from the worst to the
/// best: a state in which nothing syncs is worse than one in which
/// something syncs, and inside each of the two groups a state that needs
/// the user is worse. The last three are of the whole install.
public enum SyncSurfaceState: String, CaseIterable, Codable, Sendable {
  case error = "Error"
  /// A sync folder is gone, or another folder is in its place.
  case folderNotFound = "Sync folder not found"
  /// A question waits, a sign-in is needed, or the daemon is in the
  /// pause after repeated crashes.
  case needsYou = "Needs you"
  case paused = "Paused"
  case suspended = "Suspended"
  /// The daemon did not say yet what it does: it has not answered, or it
  /// still checks its folders.
  case checking = "Checking"
  /// Files keep failing. The others sync.
  case filesCannotSync = "Some files cannot sync"
  case throttled = "Throttled"
  case syncing = "Syncing"
  case idle = "Idle"
  case notSetUp = "Not set up"
  /// No daemon runs.
  case stopped = "Stopped"

  /// The catalog key of the name of the state. The one of
  /// `filesCannotSync` takes the number of them.
  public var labelLocalizationKey: String {
    switch self {
    case .error:
      return "sync_state_error_label"
    case .folderNotFound:
      return "sync_state_folder_not_found_label"
    case .needsYou:
      return "sync_state_needs_you_label"
    case .paused:
      return "sync_state_paused_label"
    case .suspended:
      return "sync_state_suspended_label"
    case .checking:
      return "sync_state_checking_label"
    case .filesCannotSync:
      return "sync_state_files_cannot_sync_label_format"
    case .throttled:
      return "sync_state_throttled_label"
    case .syncing:
      return "sync_state_syncing_label"
    case .idle:
      return "sync_state_idle_label"
    case .notSetUp:
      return "sync_state_not_set_up_label"
    case .stopped:
      return "sync_state_stopped_label"
    }
  }

  public var detailLocalizationKey: String {
    switch self {
    case .error:
      return "sync_state_error_detail"
    case .folderNotFound:
      return "sync_state_folder_not_found_detail"
    case .needsYou:
      return "sync_state_needs_you_detail"
    case .paused:
      return "sync_state_paused_detail"
    case .suspended:
      return "sync_state_suspended_detail"
    case .checking:
      return "sync_state_checking_detail"
    case .filesCannotSync:
      return "sync_state_files_cannot_sync_detail"
    case .throttled:
      return "sync_state_throttled_detail"
    case .syncing:
      return "sync_state_syncing_detail"
    case .idle:
      return "sync_state_idle_detail"
    case .notSetUp:
      return "sync_state_not_set_up_detail"
    case .stopped:
      return "sync_state_stopped_detail"
    }
  }

  /// Sync goes on only after the user did something.
  public var needsUser: Bool {
    switch self {
    case .error, .folderNotFound, .needsYou:
      return true
    case .paused, .suspended, .checking, .filesCannotSync, .throttled, .syncing, .idle,
      .notSetUp, .stopped:
      return false
    }
  }

  func isWorse(than other: SyncSurfaceState) -> Bool {
    let order = Self.allCases
    return order.firstIndex(of: self)! < order.firstIndex(of: other)!
  }
}

/// What the user can do about a state right where it shows.
public enum StateAction: Equatable, Sendable {
  case showQuestion
  case signIn
  case acknowledgeCrashLoop
  case start
  /// Nothing starts sync while the setting is off, so what starts it is
  /// the setting.
  case turnOnStartAtLogin
  /// No profile exists: the setup makes the first one.
  case setUp
  /// macOS keeps Vapor out of a folder until a person allows it.
  case allowTheFolder
}

/// What waits for the user while sync goes on, so the state does not
/// speak of it.
public enum MenuNotice: Equatable, Sendable {
  /// A changed setting that only a restart applies, in the words of the
  /// daemon.
  case restartRequired(String)
  case loginItemBlocked
  /// A pause that does not last, or that nobody asked for, in the words of the
  /// daemon.
  case pause(String)
}

public struct AppShellState: Equatable, Codable, Sendable {
  /// The state of the whole install: the worst one of its profiles.
  public var syncState: SyncSurfaceState
  public var configurationIssuePath: String?
  public var configurationIssueReason: String?
  public var autoLaunchEnabled: Bool
  public var useGitignore: Bool
  public var useVaporignore: Bool
  public var preIgnoreRules: String
  public var postIgnoreRules: String
  public var language: String
  public var effectiveLanguageCode: String
  public var providerName: String
  public var vaporDirectoryPath: String
  public var crashLoopPaused: Bool
  /// The app is set to start at login but macOS is blocking the login
  /// item (user disabled it in System Settings, or MDM policy). The UI
  /// shows a hint with a shortcut to System Settings › Login Items.
  public var loginItemRequiresApproval: Bool
  /// Why the install is in `syncState`, in the words of the daemon or of
  /// the CLI (English). `nil` when they give no reason.
  public var syncDetail: String?
  /// What the state comes from, `nil` when no code says it.
  public var cause: StateCause?
  /// Each profile that is switched on, in the order of the daemon. One
  /// that the daemon does not speak for now has the state of the
  /// install.
  public var profiles: [ProfileState]
  /// The state of a profile that is switched on and that the daemon has
  /// not named.
  public var unnamedProfileState: SyncSurfaceState
  /// A daemon answered the last read, so a control that talks to it has
  /// someone to talk to.
  public var daemonIsReachable: Bool
  /// No daemon runs because it was stopped or has no service: a start
  /// of sync brings it back.
  public var serviceIsStopped: Bool
  /// The daemon's notice that a restart-required setting changed.
  public var restartRequired: String?
  public var pauseProblem: String?
  /// Questions the daemon parked until the user answers them
  /// (`vapor decisions list`): a conflict, a missing or replaced sync
  /// root, a file that changed type.
  public var decisions: UInt64
  /// The whole-scope scan holds the reconcile permit right now.
  public var scanIsRunning: Bool
  /// Profiles whose provider refused the sign-in (an expired or revoked
  /// token). Sync is on hold for each until the user signs in again.
  public var signInRequired: [SignInRequest]
  /// How far the sign-in of each profile is that the user started from
  /// the app, by the id of the profile.
  public var signIns: [String: SignInProgress]
  /// Folders inside the sync folders that are on another disk, so they
  /// do not sync.
  public var otherVolumeFolders: OtherVolumeFolders
  /// Files that wait for their writer: each syncs when its writes
  /// pause.
  public var filesStillWritten: UInt64
  /// Why the last action did not work, until another one starts or the
  /// daemon shows what the action was for. The views show it at the
  /// control of that action.
  public var actionFailure: ActionFailure?

  public init(
    syncState: SyncSurfaceState,
    configurationIssuePath: String?,
    configurationIssueReason: String?,
    autoLaunchEnabled: Bool,
    useGitignore: Bool,
    useVaporignore: Bool,
    preIgnoreRules: String,
    postIgnoreRules: String,
    language: String,
    effectiveLanguageCode: String,
    providerName: String,
    vaporDirectoryPath: String,
    crashLoopPaused: Bool = false,
    loginItemRequiresApproval: Bool = false,
    syncDetail: String? = nil,
    cause: StateCause? = nil,
    profiles: [ProfileState] = [],
    unnamedProfileState: SyncSurfaceState = .checking,
    daemonIsReachable: Bool = false,
    serviceIsStopped: Bool = false,
    restartRequired: String? = nil,
    decisions: UInt64 = 0,
    scanIsRunning: Bool = false,
    signInRequired: [SignInRequest] = [],
    signIns: [String: SignInProgress] = [:],
    otherVolumeFolders: OtherVolumeFolders = .none,
    filesStillWritten: UInt64 = 0,
    actionFailure: ActionFailure? = nil
  ) {
    self.syncState = syncState
    self.configurationIssuePath = configurationIssuePath
    self.configurationIssueReason = configurationIssueReason
    self.autoLaunchEnabled = autoLaunchEnabled
    self.useGitignore = useGitignore
    self.useVaporignore = useVaporignore
    self.preIgnoreRules = preIgnoreRules
    self.postIgnoreRules = postIgnoreRules
    self.language = language
    self.effectiveLanguageCode = effectiveLanguageCode
    self.providerName = providerName
    self.vaporDirectoryPath = vaporDirectoryPath
    self.crashLoopPaused = crashLoopPaused
    self.loginItemRequiresApproval = loginItemRequiresApproval
    self.syncDetail = syncDetail
    self.cause = cause
    self.profiles = profiles
    self.unnamedProfileState = unnamedProfileState
    self.daemonIsReachable = daemonIsReachable
    self.serviceIsStopped = serviceIsStopped
    self.restartRequired = restartRequired
    self.decisions = decisions
    self.scanIsRunning = scanIsRunning
    self.signInRequired = signInRequired
    self.signIns = signIns
    self.otherVolumeFolders = otherVolumeFolders
    self.filesStillWritten = filesStillWritten
    self.actionFailure = actionFailure
  }

  public static let initial = AppShellState(
    syncState: .checking,
    configurationIssuePath: nil,
    configurationIssueReason: nil,
    autoLaunchEnabled: true,
    useGitignore: true,
    useVaporignore: true,
    preIgnoreRules: VaporConfiguration.editorText(for: VaporConfiguration.defaultPreIgnoreRules),
    postIgnoreRules: VaporConfiguration.editorText(for: VaporConfiguration.defaultPostIgnoreRules),
    language: VaporConfiguration.defaultLanguage,
    effectiveLanguageCode: VaporConstants.Localization.defaultLanguageCode,
    providerName: VaporConstants.Provider.displayName(
      forKind: VaporConstants.Provider.defaultKind),
    vaporDirectoryPath: VaporPaths.resolveVaporDirectoryURL().path,
    crashLoopPaused: false
  )

  public var hasConfigurationIssue: Bool {
    configurationIssuePath != nil
  }

  /// A restart can bring the daemon up: there is a background service,
  /// and no crash-loop pause holds its start back.
  public var canRestart: Bool {
    autoLaunchEnabled && !crashLoopPaused
  }

  /// The profile that gives the install its state, the first one when
  /// several are in it.
  public var worstProfile: ProfileState? {
    ProfileState.worst(of: profiles)
  }

  /// The same state as one profile sees it. What is of the whole install
  /// stays: a settings file that does not parse, a service that does not
  /// run, and an error that no profile explains.
  public func narrowed(to id: ProfileState.ID) -> AppShellState {
    guard daemonIsReachable, !hasConfigurationIssue, !crashLoopPaused,
      syncState != .error || worstProfile?.syncState == .error, !profiles.isEmpty
    else {
      return self
    }
    var narrowed = self
    guard let profile = profiles.first(where: { $0.id == id }) else {
      // The daemon takes it in a moment, and what it says of the others is
      // not about this one.
      narrowed.profiles = []
      narrowed.syncState = unnamedProfileState
      narrowed.syncDetail = nil
      narrowed.cause = nil
      narrowed.signInRequired = []
      narrowed.decisions = 0
      narrowed.scanIsRunning = false
      return narrowed
    }
    narrowed.profiles = [profile]
    narrowed.syncState = profile.syncState
    narrowed.syncDetail = profile.reason
    narrowed.cause = profile.cause
    narrowed.scanIsRunning = profile.scanIsRunning
    narrowed.signInRequired.removeAll { $0.profileId != id }
    // The question of another profile is not one of this one.
    narrowed.decisions = profile.syncState == .needsYou ? decisions : 0
    return narrowed
  }

  /// The profiles differ, so a word about the install has to say which
  /// one it is about.
  public var profilesDiffer: Bool {
    Set(profiles.map(\.syncState)).count > 1
  }

  /// The profile to name with the state of the install. `nil` while that
  /// state is of every profile, or of none, as an entry of `vapor.json`
  /// that the daemon skips.
  public var profileOfTheState: ProfileState? {
    worstProfile.flatMap { profilesDiffer && $0.syncState == syncState ? $0 : nil }
  }

  /// How many files the state of the install is about, while that state
  /// is that some cannot sync. `nil` when that is not known of a
  /// profile.
  public var blockedFiles: UInt64? {
    let counts = (profilesDiffer ? worstProfile.map { [$0] } ?? [] : profiles).map(\.blockedFiles)
    return counts.contains(nil) ? nil : counts.compactMap { $0 }.reduce(0, +)
  }

  /// The sync that goes on in the profile that gives the state, when its
  /// numbers are the large words: a long one, and next to something that waits
  /// for the user each one, and a scan. An error comes first.
  public var round: SyncRound? {
    switch syncState {
    case .syncing, .throttled: running.flatMap { $0.isLong ? $0 : nil }
    case .needsYou, .filesCannotSync: running
    case .error, .folderNotFound, .paused, .suspended, .checking, .idle, .notSetUp,
      .stopped:
      nil
    }
  }

  /// Files move between the two folders, also next to a question.
  public var filesMove: Bool {
    switch syncState {
    case .syncing, .throttled: cause != .cloudIsAway && running?.stillSince == nil
    case .needsYou, .filesCannotSync: running.map { $0.stillSince == nil } ?? false
    case .error, .folderNotFound, .paused, .suspended, .checking, .idle, .notSetUp,
      .stopped:
      false
    }
  }

  /// Files are on their way that no list has yet. Not so in a folder with no
  /// file, which is scanned too.
  public var expectsFiles: Bool {
    filesMove && running.map { $0.done < $0.files } ?? false
  }

  /// The pause after repeated crashes is about the install, also when a daemon
  /// that somebody started by hand answers.
  private var running: SyncRound? {
    crashLoopPaused
      ? nil : worstProfile.flatMap { $0.syncState == syncState ? $0.round : nil }
  }

  /// There is a daemon to ask and a profile to sync, or one to resume.
  public var canSync: Bool {
    daemonIsReachable && (!profiles.isEmpty || isPaused)
  }

  /// A person can start a sync by hand.
  public var canSyncNow: Bool { canSync && !isPaused }

  /// A pause of the user holds a profile. One that is off in `vapor.json` has
  /// no row, because the daemon does not run it, and is paused as well.
  public var isPaused: Bool {
    profiles.isEmpty ? syncState == .paused : profiles.contains(where: \.isPaused)
  }

  /// The one thing to do about the state of the install, if there is
  /// one.
  public var stateAction: StateAction? {
    if crashLoopPaused {
      return .acknowledgeCrashLoop
    }
    switch syncState {
    case .folderNotFound:
      return .showQuestion
    case .needsYou:
      return signInRequired.contains { $0.profileId == worstProfile?.id }
        ? .signIn : .showQuestion
    case .stopped:
      guard serviceIsStopped else {
        return nil
      }
      return autoLaunchEnabled ? .start : .turnOnStartAtLogin
    case .notSetUp:
      return .setUp
    case .error:
      if case .cannotRead(_, byMacOS: true)? = cause {
        return .allowTheFolder
      }
      return nil
    case .paused, .suspended, .checking, .filesCannotSync, .throttled, .syncing, .idle:
      return nil
    }
  }

  /// The sign-in that `stateAction` starts.
  public var neededSignIn: SignInRequest? {
    stateAction == .signIn ? signInRequired.first { $0.profileId == worstProfile?.id } : nil
  }

  /// The restart comes first: until it, the daemon works with the old
  /// setting. A daemon that the user started by hand with the setting
  /// off is not the app's to restart, and the window says what it needs.
  public var menuNotice: MenuNotice? {
    if let restartRequired, canRestart {
      return .restartRequired(restartRequired)
    }
    if let pauseProblem {
      return .pause(pauseProblem)
    }
    return loginItemRequiresApproval ? .loginItemBlocked : nil
  }

  /// True while Vapor is waiting on something only the user can do:
  /// sign in again, answer a parked question, pick a side of a
  /// conflict, acknowledge a crash-loop pause, approve the login item,
  /// restart after a restart-required setting, fix an unreadable config
  /// file, look at an Error state (a sync root the daemon cannot
  /// ensure, a failed intent), or at a daemon that did not start with
  /// the app.
  /// Nobody looks at the app then, as with a start at login; every
  /// other failure is the answer to a click. The menu bar mark turns
  /// the brand colour while this holds.
  public var needsUserAction: Bool {
    // With no daemon, what it last asked for is old, and an answer does
    // nothing. The next daemon asks again.
    let daemonAsks = !signInRequired.isEmpty || decisions > 0
    return (daemonAsks && syncState != .stopped)
      || crashLoopPaused
      || menuNotice != nil
      || hasConfigurationIssue
      || syncState.needsUser
      || actionFailure?.action == .bootstrap
  }
}
