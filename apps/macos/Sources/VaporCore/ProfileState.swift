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
  /// What the state comes from, `nil` when no code says it.
  public var cause: StateCause?
  /// How many files cannot sync for now, `nil` when that is not known.
  public var blockedFiles: UInt64?
  /// A pause of the user holds the profile, whatever its state says.
  public var isPaused: Bool
  /// A scan of its folders runs.
  public var scanIsRunning: Bool
  /// Files cannot sync, also when nobody knows how many.
  public var hasBlockedFiles: Bool
  /// How many questions wait for the user.
  public var questionCount: Int
  /// The numbers of its sync, while one goes on. A question about one file
  /// and a file that cannot sync hold no other file, so a profile in such a
  /// state has them too.
  public var round: SyncRound?
  /// Since when its sync, or what waits for the user, has the large words.
  var turnedAt: Date?
  /// When the other one gets them. `nil` while no such change waits.
  public internal(set) var turnsAt: Date?

  public init(
    id: String,
    name: String,
    providerKind: String,
    syncState: SyncSurfaceState,
    reason: String? = nil,
    cause: StateCause? = nil,
    blockedFiles: UInt64? = 0,
    isPaused: Bool = false,
    scanIsRunning: Bool = false,
    hasBlockedFiles: Bool = false,
    questionCount: Int = 0,
    round: SyncRound? = nil
  ) {
    self.id = id
    self.name = name
    self.providerKind = providerKind
    self.syncState = syncState
    self.reason = reason
    self.cause = cause
    self.blockedFiles = blockedFiles
    self.isPaused = isPaused
    self.scanIsRunning = scanIsRunning
    self.hasBlockedFiles = hasBlockedFiles
    self.questionCount = questionCount
    self.round = round
  }

  public var providerName: String {
    VaporConstants.Provider.displayName(forKind: providerKind)
  }

  /// A full place needs the user also while the files of the other direction
  /// move.
  public var needsUser: Bool {
    if case .noRoom? = cause {
      return true
    }
    return syncState.needsUser
  }

  /// The profile with the worst state, the first one when several have
  /// it. Of two in one state the one with its cloud out of reach is worse.
  static func worst(of profiles: [ProfileState]) -> ProfileState? {
    profiles.min { one, other in
      one.syncState.isWorse(than: other.syncState)
        || one.syncState == other.syncState && one.cause == .cloudIsAway
          && other.cause != .cloudIsAway
    }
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
    let (syncState, reason, cause) = Self.state(
      of: profile, in: status, questions: questions, copy: copy)
    self.init(
      id: profile.id,
      name: profile.name.isEmpty ? profile.id : profile.name,
      providerKind: profile.provider,
      syncState: syncState,
      reason: reason.flatMap { $0.isEmpty ? nil : $0 },
      cause: cause,
      blockedFiles: profile.blockedFileCount,
      isPaused: profile.runState == VaporConstants.RunState.paused,
      scanIsRunning: profile.scanIsRunning,
      hasBlockedFiles: profile.blocked > 0,
      questionCount: questions?.questions(of: profile.id)?.count
        ?? Int(clamping: profile.decisions),
      round: Self.goesOn(profile, in: status, questions: questions) ? Self.work(of: profile) : nil
    )
  }

  /// What moves: the files of a sync, or a scan that found none yet. The
  /// daemon counts a file that cannot sync too, and the app says those apart.
  private static func work(of profile: ProfileStatusSnapshot) -> SyncRound? {
    guard var round = profile.round else {
      return profile.scanIsRunning ? .scan : nil
    }
    if profile.queued == 0, !profile.hasScan {
      // Nothing goes on. A file that left before its turn is still in the count
      // of the daemon.
      round.files = round.done
    } else {
      // A folder whose ignore rules cannot be read is in `blocked` too.
      let blocked = profile.blocked - min(profile.unreadRules ?? 0, profile.blocked)
      round.files = max(round.files - min(blocked, round.files), round.done)
    }
    return round.files > 0 || round.isCounting ? round : nil
  }

  /// A sync next to a question has the large words, and without one the
  /// question has them. A scan can be over in a moment, and then the page would
  /// change its form twice in it. So each form stays for this time.
  static let formStays: TimeInterval = 5

  /// Keeps the form that the profile had `before` until its time is over.
  mutating func keepTheForm(of before: ProfileState?, at now: Date) {
    let waits: Set<SyncSurfaceState> = [.needsYou, .filesCannotSync]
    guard waits.contains(syncState) else {
      return
    }
    guard let before, waits.contains(before.syncState) else {
      turnedAt = now
      return
    }
    turnedAt = before.turnedAt
    guard (round == nil) != (before.round == nil) else {
      return
    }
    // A clock that somebody set back gives a time before the last change.
    if let turnedAt, (0..<Self.formStays).contains(now.timeIntervalSince(turnedAt)) {
      round = before.round
      turnsAt = turnedAt.addingTimeInterval(Self.formStays)
    } else {
      turnedAt = now
    }
  }

  /// Nothing holds the whole profile, so its files move.
  fileprivate static func goesOn(
    _ profile: ProfileStatusSnapshot, in status: DaemonStatusSnapshot, questions: OpenQuestionList?
  ) -> Bool {
    (profile.runState == VaporConstants.RunState.running
      || waitForRoom(profile.runReason) != nil)
      && status.throttleState != VaporConstants.ThrottleState.suspended
      && !profile.signInRequired && profile.cloudIsUnreachable != true
      && questions?.questions(of: profile.id)?.contains(where: \.holdsTheProfile) != true
  }

  private static func waitForRoom(_ reason: String?) -> StateCause? {
    typealias Wait = VaporConstants.WaitReason
    guard let reason else {
      return nil
    }
    return reason.hasPrefix(Wait.uploads)
      ? .noRoom(inCloud: true)
      : reason.hasPrefix(Wait.downloads) ? .noRoom(inCloud: false) : nil
  }

  private static func state(
    of profile: ProfileStatusSnapshot,
    in status: DaemonStatusSnapshot,
    questions: OpenQuestionList?,
    copy: VaporLocalizedCatalog
  ) -> (SyncSurfaceState, String?, StateCause?) {
    let isInError = profile.runState == VaporConstants.RunState.error

    // What holds the whole profile comes first: it explains an error
    // that the daemon reports, and it says what ends it. A pause keeps
    // its run state under a hold, so its reason is not the one to show.
    if profile.signInRequired {
      return (.needsYou, isInError ? profile.runReason : nil, .signIn)
    }
    let open = questions?.questions(of: profile.id)
    let cause = { (question: OpenQuestion) in
      StateCause.question(kind: question.kind, path: question.path, count: open?.count ?? 1)
    }
    if let hold = open?.first(where: \.holdsTheProfile) {
      return (
        hold.isAboutASyncFolder ? .folderNotFound : .needsYou, hold.text, cause(hold)
      )
    }

    let questionWaits = profile.decisions > 0 && open?.isEmpty != true
    // A full place stops one direction. While files still move, the profile
    // looks as in every sync, and says next to its numbers what is full.
    let fullPlace = isInError ? waitForRoom(profile.runReason) : nil
    let filesMove =
      goesOn(profile, in: status, questions: questions)
      && work(of: profile).map { $0.isLong && $0.stillSince == nil } ?? false
    if isInError, fullPlace == nil || !filesMove {
      // With no list to read, the count is what is left to go by.
      let why =
        fullPlace
        ?? profile.refusedFolder.map { folder in
          StateCause.cannotRead(
            path: folder.path, byMacOS: folder.by == VaporConstants.FolderRefusal.byMacOS)
        }
      let countsOnly = questionWaits && open == nil && why == nil
      return (countsOnly ? .needsYou : .error, profile.runReason, why)
    }
    if profile.failed > 0 {
      // The reason of a profile that runs is the one of a healthy run.
      return (
        .error,
        copy.formatted(
          "sync_detail_failed_format", copy.count(Int64(clamping: profile.failed))),
        .failed(count: profile.failed)
      )
    }
    if questionWaits {
      return (.needsYou, open?.first?.text, open?.first.map(cause))
    }
    if let fullPlace {
      return (.syncing, profile.runReason, fullPlace)
    }

    if profile.runState == VaporConstants.RunState.paused {
      return (.paused, profile.runReason, nil)
    }
    if status.throttleState == VaporConstants.ThrottleState.suspended {
      return (.suspended, status.throttleReason, nil)
    }
    // The cloud can be out of reach while the profile runs.
    let cloudIsAway = profile.cloudIsUnreachable == true ? StateCause.cloudIsAway : nil
    if profile.runState == VaporConstants.RunState.starting {
      return (.checking, profile.runReason, cloudIsAway)
    }
    if profile.blocked > 0 {
      return (.filesCannotSync, profile.firstBlockedFile?.sentence, cloudIsAway)
    }
    if profile.queued > 0 || profile.hasScan {
      let isThrottled = status.throttleState == VaporConstants.ThrottleState.throttled
      // A scan that waits or runs says why a change has not moved yet.
      // The throttle says why the work goes at this pace.
      return (
        isThrottled ? .throttled : .syncing,
        profile.hasScan && !profile.reconcileDetail.isEmpty
          ? profile.reconcileDetail : status.throttleReason,
        // The scan is an item of the queue too.
        cloudIsAway
          ?? (profile.hasScan && profile.queued <= 1 ? .scan : .work(count: profile.queued))
      )
    }
    return (.idle, profile.runReason, cloudIsAway)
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
  var cause: StateCause?

  /// `profiles` are those of the status in `reading`.
  init(_ reading: DaemonReading, profiles: [ProfileState], copy: VaporLocalizedCatalog) {
    (syncState, reason, cause) = Self.state(of: reading, profiles: profiles, copy: copy)
    if reason?.isEmpty == true {
      reason = nil
    }
  }

  private static func state(
    of reading: DaemonReading, profiles: [ProfileState], copy: VaporLocalizedCatalog
  ) -> (SyncSurfaceState, String?, StateCause?) {
    // With no profile there is nothing that a daemon would sync: the
    // setup starts it.
    let stopped: (SyncSurfaceState, String?, StateCause?)
    if reading.profiles?.isEmpty == true {
      stopped = (.notSetUp, nil, nil)
    } else if reading.service.autoLaunchEnabled == false {
      stopped = (
        .stopped, copy.text("sync_state_stopped_start_at_login_off_detail"), .startAtLoginIsOff
      )
    } else {
      stopped = (.stopped, nil, nil)
    }
    switch reading.service.health {
    case .crashLoopPaused:
      return (.needsYou, copy.text("crash_loop_paused_detail"), .crashLoop)
    case .notInstalled, .stoppedExpected:
      return stopped
    case .restartDeferred(let seconds) where seconds > 0:
      let wait = Int64(seconds.rounded(.up))
      return (
        .checking,
        copy.formatted("sync_state_start_waits_detail_format", copy.duration(Double(wait))),
        .startsAgain(seconds: wait)
      )
    case .restartDeferred, .running:
      break
    }
    // A daemon that gave no answer is still checked while another read
    // follows, and stopped after the last one.
    guard let status = reading.status else {
      return reading.isFollowedUp ? (.checking, nil, nil) : stopped
    }
    // The daemon skips an entry of `profiles` that it cannot use. The
    // entry has no row, so the state of the install alone speaks of it.
    // A profile that explains an error goes first.
    let isInError = status.runState == VaporConstants.RunState.error
    if isInError, !profiles.contains(where: { $0.syncState == .error }),
      !status.profiles.contains(where: { $0.runState == status.runState })
    {
      return (.error, status.runReason, nil)
    }
    if let worst = ProfileState.worst(of: profiles) {
      // Every profile is at rest, so no single one is the reason.
      return worst.syncState == .idle && profiles.count > 1
        ? (.idle, status.throttleReason, worst.cause)
        : (worst.syncState, worst.reason, worst.cause)
    }
    if reading.daemonIsBehindTheFile {
      return (.checking, nil, nil)
    }
    switch status.runState {
    case VaporConstants.RunState.unconfigured:
      // The words of the daemon name a command, and Resume does the same.
      return reading.everyProfileIsOff ? (.paused, nil, nil) : (.notSetUp, status.runReason, nil)
    default:
      // A profile that takes new settings has no row for a moment.
      return (.checking, status.runReason, nil)
    }
  }
}

extension AppShellState {
  /// Shows the state of each profile and the one of the install, as a
  /// read of the daemon gives them. When no daemon speaks for the
  /// profiles, the ones that the app knows stay, in the state of the
  /// install.
  public mutating func showStates(
    of reading: DaemonReading, copy: VaporLocalizedCatalog, at now: Date = Date()
  ) {
    let before = profiles
    let answered = reading.status.map { status in
      status.profiles.map { row in
        var profile = ProfileState(row, in: status, questions: reading.questions, copy: copy)
        // What holds the whole profile ends its sync at once.
        if ProfileState.goesOn(row, in: status, questions: reading.questions) {
          profile.keepTheForm(of: before.first { $0.id == row.id }, at: now)
        }
        return profile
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
      cause = nil
      return
    }
    syncState = install.syncState
    syncDetail = install.reason
    cause = install.cause
  }
}
