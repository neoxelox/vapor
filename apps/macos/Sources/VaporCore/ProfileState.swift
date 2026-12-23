import Foundation

/// What the app shows for one profile: its state, and why it is in it.
public struct ProfileState: Equatable, Identifiable, Codable, Sendable {
  public var id: String
  public var name: String
  public var providerKind: String
  public var syncState: SyncSurfaceState
  /// In the words of the daemon or of the CLI (English). `nil` when they
  /// give no reason.
  public var reason: String?
  /// How many files cannot sync for now, `nil` when that is not known.
  public var blockedFiles: UInt64?
  /// A pause of the user holds the profile, whatever its state says.
  public var isPaused: Bool

  public init(
    id: String,
    name: String,
    providerKind: String,
    syncState: SyncSurfaceState,
    reason: String? = nil,
    blockedFiles: UInt64? = 0,
    isPaused: Bool = false
  ) {
    self.id = id
    self.name = name
    self.providerKind = providerKind
    self.syncState = syncState
    self.reason = reason
    self.blockedFiles = blockedFiles
    self.isPaused = isPaused
  }

  public var providerName: String {
    VaporConstants.Provider.displayName(forKind: providerKind)
  }

  public var needsUser: Bool { syncState.needsUser }

  /// The profile with the worst state, the first one when several have
  /// it.
  static func worst(of profiles: [ProfileState]) -> ProfileState? {
    profiles.min { $0.syncState.isWorse(than: $1.syncState) }
  }

  /// The profile while no daemon speaks for it.
  func unanswered(in syncState: SyncSurfaceState) -> ProfileState {
    ProfileState(id: id, name: name, providerKind: providerKind, syncState: syncState)
  }
}

extension ProfileState {
  /// Reads the state of a profile from its row of the status.
  /// `questions` are the open ones of every profile, `nil` when the list
  /// could not be read; the row only counts them.
  init(
    _ profile: ProfileStatusSnapshot,
    in status: DaemonStatusSnapshot,
    questions: OpenQuestionList?,
    copy: VaporLocalizedCatalog
  ) {
    let (syncState, reason) = Self.state(
      of: profile, in: status, questions: questions, copy: copy)
    self.init(
      id: profile.id,
      name: profile.name.isEmpty ? profile.id : profile.name,
      providerKind: profile.provider,
      syncState: syncState,
      reason: reason.flatMap { $0.isEmpty ? nil : $0 },
      blockedFiles: profile.blockedFileCount,
      isPaused: profile.runState == VaporConstants.RunState.paused
    )
  }

  private static func state(
    of profile: ProfileStatusSnapshot,
    in status: DaemonStatusSnapshot,
    questions: OpenQuestionList?,
    copy: VaporLocalizedCatalog
  ) -> (SyncSurfaceState, String?) {
    let isInError = profile.runState == VaporConstants.RunState.error

    // What holds the whole profile comes first: it explains an error
    // that the daemon reports, and it says what ends it. A pause keeps
    // its run state under a hold, so its reason is not the one to show.
    if profile.signInRequired {
      return (.needsYou, isInError ? profile.runReason : nil)
    }
    let open = questions?.questions(of: profile.id)
    if let hold = open?.first(where: \.holdsTheProfile) {
      return (hold.isAboutASyncFolder ? .folderNotFound : .needsYou, hold.text)
    }

    let questionWaits = profile.decisions > 0 && open?.isEmpty != true
    if isInError {
      // With no list to read, the count is what is left to go by.
      return (questionWaits && open == nil ? .needsYou : .error, profile.runReason)
    }
    if profile.failed > 0 {
      // The reason of a profile that runs is the one of a healthy run.
      return (.error, copy.formatted("sync_detail_failed_format", String(profile.failed)))
    }
    if questionWaits {
      return (.needsYou, open?.first?.text)
    }

    if profile.runState == VaporConstants.RunState.paused {
      return (.paused, profile.runReason)
    }
    if status.throttleState == VaporConstants.ThrottleState.suspended {
      return (.suspended, status.throttleReason)
    }
    if profile.runState == VaporConstants.RunState.starting {
      return (.checking, profile.runReason)
    }
    if profile.blocked > 0 {
      return (.filesCannotSync, profile.firstBlockedFile?.sentence)
    }
    if profile.queued > 0 || profile.hasScan {
      let isThrottled = status.throttleState == VaporConstants.ThrottleState.throttled
      // A scan that waits or runs says why a change has not moved yet.
      // The throttle says why the work goes at this pace.
      return (
        isThrottled ? .throttled : .syncing,
        profile.hasScan && !profile.reconcileDetail.isEmpty
          ? profile.reconcileDetail : status.throttleReason
      )
    }
    return (.idle, profile.runReason)
  }
}

extension BlockedFile {
  fileprivate var sentence: String? {
    let name = (path as NSString).lastPathComponent
    return reason.isEmpty ? nil : "\(name): \(reason)"
  }
}

/// What the app says about the whole install after one read of the
/// daemon.
struct InstallState: Equatable {
  var syncState: SyncSurfaceState
  var reason: String?

  /// `profiles` are those of the status in `reading`.
  init(_ reading: DaemonReading, profiles: [ProfileState], copy: VaporLocalizedCatalog) {
    (syncState, reason) = Self.state(of: reading, profiles: profiles, copy: copy)
    if reason?.isEmpty == true {
      reason = nil
    }
  }

  private static func state(
    of reading: DaemonReading, profiles: [ProfileState], copy: VaporLocalizedCatalog
  ) -> (SyncSurfaceState, String?) {
    // With no profile there is nothing that a daemon would sync: the
    // setup starts it.
    let stopped =
      reading.profiles?.isEmpty == true
      ? (SyncSurfaceState.notSetUp, nil)
      : (
        SyncSurfaceState.stopped,
        reading.service.autoLaunchEnabled
          ? nil : copy.text("sync_state_stopped_start_at_login_off_detail")
      )
    switch reading.service.health {
    case .crashLoopPaused:
      return (.needsYou, copy.text("crash_loop_paused_detail"))
    case .notInstalled, .stoppedExpected:
      return stopped
    case .restartDeferred(let seconds) where seconds > 0:
      return (
        .checking,
        copy.formatted("sync_state_start_waits_detail_format", Int64(seconds.rounded(.up)))
      )
    case .restartDeferred, .running:
      break
    }
    // A daemon that gave no answer is still checked while another read
    // follows, and stopped after the last one.
    guard let status = reading.status else {
      return reading.isFollowedUp ? (.checking, nil) : stopped
    }
    // The daemon skips an entry of `profiles` that it cannot use. The
    // entry has no row, so the state of the install alone speaks of it.
    // A profile that explains an error goes first.
    let isInError = status.runState == VaporConstants.RunState.error
    if isInError, !profiles.contains(where: { $0.syncState == .error }),
      !status.profiles.contains(where: { $0.runState == status.runState })
    {
      return (.error, status.runReason)
    }
    if let worst = ProfileState.worst(of: profiles) {
      // Every profile is at rest, so no single one is the reason.
      return worst.syncState == .idle && profiles.count > 1
        ? (.idle, status.throttleReason) : (worst.syncState, worst.reason)
    }
    if reading.daemonIsBehindTheFile {
      return (.checking, nil)
    }
    switch status.runState {
    case VaporConstants.RunState.unconfigured:
      return (reading.everyProfileIsOff ? .turnedOff : .notSetUp, status.runReason)
    default:
      // A profile that takes new settings has no row for a moment.
      return (.checking, status.runReason)
    }
  }
}

extension AppShellState {
  /// Shows the state of each profile and the one of the install, as a
  /// read of the daemon gives them. When no daemon speaks for the
  /// profiles, the ones that the app knows stay, in the state of the
  /// install.
  public mutating func showStates(of reading: DaemonReading, copy: VaporLocalizedCatalog) {
    let answered = reading.status.map { status in
      status.profiles.map {
        ProfileState($0, in: status, questions: reading.questions, copy: copy)
      }
    }
    let install = InstallState(reading, profiles: answered ?? [], copy: copy)
    profiles = answered ?? profiles.map { $0.unanswered(in: install.syncState) }
    // Next to profiles that the daemon runs, one that it does not name
    // is its to take.
    unnamedProfileState = answered?.isEmpty == false ? .checking : install.syncState

    // A configuration issue owns the Error state until it is fixed;
    // otherwise the daemon's own status drives the surface.
    guard !hasConfigurationIssue else {
      let isInError = reading.status?.runState == VaporConstants.RunState.error
      syncState = .error
      syncDetail = isInError ? install.reason : configurationIssueReason
      return
    }
    syncState = install.syncState
    syncDetail = install.reason
  }

  /// Shows that `vapor.json` cannot be used and that no daemon answered,
  /// because the CLI refuses the file too. What the profiles did before is
  /// old then, so they have no state but that the app asks.
  public mutating func showConfigurationIssueWithNoAnswer() {
    syncState = .error
    syncDetail = configurationIssueReason
    profiles = profiles.map { $0.unanswered(in: .checking) }
    unnamedProfileState = .checking
    daemonIsReachable = false
  }
}
