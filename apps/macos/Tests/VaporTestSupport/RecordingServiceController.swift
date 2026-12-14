import Foundation
import VaporCore

/// The `LaunchAgentControlling` fake of both test targets: it records
/// each operation in order, answers what a test sets, and throws what a
/// test sets for an operation or for all of them.
///
/// The app reaches it from several queues at once, so a lock guards it.
public final class RecordingServiceController: LaunchAgentControlling, @unchecked Sendable {
  public struct Failure: Error {
    public init() {}
  }

  private struct Answers {
    var operations: [String] = []
    var failure: (any Error)?
    var failures: [String: any Error] = [:]
    var healths: [ServiceHealthOutcome] = [.running]
    var statuses: [DaemonStatusSnapshot?] = [.sample()]
    var questions: [OpenQuestion] = []
    var skippedProfiles: [String] = []
    var timeline = TimelineEventList()
    var workList = WorkList()
    var cannotSync: [String: CannotSyncList] = [:]
    var ignored: [String: IgnoredList] = [:]
    var trash: [TrashItem] = []
    var unreadTrash: [UnreadTrash] = []
    var trashProblems: [String] = []
    var restored: [TrashItem.ID: RestoredItem] = [:]
    var itemsInUse: Set<TrashItem.ID> = []
    var keptPlaces: Set<TrashPlace> = []
    var autoLaunchEnabled = true
    var profiles: [SyncProfile] = []
    var removalPlan = UninstallReport(uninstalled: false, directory: "/v")
    var removal = UninstallReport(uninstalled: true, directory: "/v")
    var providers: [ProviderChoice] = []
    var pendingSignIns: [PendingSignIn] = []
    var account: String?
    var check: @Sendable (ProfileCheckRequest) -> ProfileCheck = { _ in ProfileCheck() }
    var listing: @Sendable (String?) -> CloudFolderListing = {
      CloudFolderListing(path: $0 ?? "/", parent: nil, folders: [])
    }
    var initReport = InitReport(initialized: true, steps: [], profileId: "default")
    var oneWayAsks = false
    var checks: [ProfileCheckRequest] = []
    var starts: [NewProfile] = []

    /// One for each place that holds an item, as the CLI gives them.
    var marks: [TrashPlace: String] {
      Dictionary(grouping: trash.map(\.id), by: \.place)
        .mapValues { $0.map(\.entry).sorted().joined(separator: " ") }
    }
  }

  private let lock = NSLock()
  private var answers = Answers()

  public var bootstrapResult: DaemonLifecycleActionResult = .started
  public var restartResult: DaemonLifecycleActionResult = .started
  /// Whether a sign-in waits for its browser, or ends at once.
  public var signInsWait = false
  private var browsers: [String: [DispatchSemaphore]] = [:]
  private let signInStarted = DispatchSemaphore(value: 0)
  /// Hears each operation as it happens.
  public var onOperation: (String) -> Void = { _ in }

  public init() {}

  public var operations: [String] {
    get { lock.withLock { answers.operations } }
    set { lock.withLock { answers.operations = newValue } }
  }

  /// Thrown by every operation.
  public var failure: (any Error)? {
    get { lock.withLock { answers.failure } }
    set { lock.withLock { answers.failure = newValue } }
  }

  /// Thrown by the operation of that name.
  public var failures: [String: any Error] {
    get { lock.withLock { answers.failures } }
    set { lock.withLock { answers.failures = newValue } }
  }

  /// One answer for each read, the last one for every read after it.
  public var healths: [ServiceHealthOutcome] {
    get { lock.withLock { answers.healths } }
    set { lock.withLock { answers.healths = newValue } }
  }

  /// The same for the daemon's own status; `nil` is a daemon that does
  /// not answer.
  public var statuses: [DaemonStatusSnapshot?] {
    get { lock.withLock { answers.statuses } }
    set { lock.withLock { answers.statuses = newValue } }
  }

  /// The questions that wait for the user.
  public var questions: [OpenQuestion] {
    get { lock.withLock { answers.questions } }
    set { lock.withLock { answers.questions = newValue } }
  }

  /// The profiles whose questions cannot be read.
  public var skippedProfiles: [String] {
    get { lock.withLock { answers.skippedProfiles } }
    set { lock.withLock { answers.skippedProfiles = newValue } }
  }

  /// What the daemon did of late.
  public var timelineAnswer: TimelineEventList {
    get { lock.withLock { answers.timeline } }
    set { lock.withLock { answers.timeline = newValue } }
  }

  /// The work that waits or moves, of every profile.
  public var workListAnswer: WorkList {
    get { lock.withLock { answers.workList } }
    set { lock.withLock { answers.workList = newValue } }
  }

  /// The files that cannot sync, by profile: none for a profile that
  /// is not here.
  public var cannotSync: [String: CannotSyncList] {
    get { lock.withLock { answers.cannotSync } }
    set { lock.withLock { answers.cannotSync = newValue } }
  }

  /// What does not sync, by profile: nothing for a profile that is not
  /// here.
  public var ignored: [String: IgnoredList] {
    get { lock.withLock { answers.ignored } }
    set { lock.withLock { answers.ignored = newValue } }
  }

  /// Whether a walk of `vapor ignored` goes on until its cancellation,
  /// or ends at once.
  public var walksWait = false

  /// What the trash holds. A restore and an empty that work take from it.
  public var trash: [TrashItem] {
    get { lock.withLock { answers.trash } }
    set { lock.withLock { answers.trash = newValue } }
  }

  public var unreadTrash: [UnreadTrash] {
    get { lock.withLock { answers.unreadTrash } }
    set { lock.withLock { answers.unreadTrash = newValue } }
  }

  public var trashProblems: [String] {
    get { lock.withLock { answers.trashProblems } }
    set { lock.withLock { answers.trashProblems = newValue } }
  }

  /// What a restore answers, when it is not the path that the list
  /// gave for the item.
  public var restored: [TrashItem.ID: RestoredItem] {
    get { lock.withLock { answers.restored } }
    set { lock.withLock { answers.restored = newValue } }
  }

  /// The places whose trash this device does not empty.
  public var keptPlaces: Set<TrashPlace> {
    get { lock.withLock { answers.keptPlaces } }
    set { lock.withLock { answers.keptPlaces = newValue } }
  }

  /// The items that an empty passes over.
  public var itemsInUse: Set<TrashItem.ID> {
    get { lock.withLock { answers.itemsInUse } }
    set { lock.withLock { answers.itemsInUse = newValue } }
  }

  /// The start-at-login setting, which an install and an uninstall that
  /// work change.
  public var autoLaunchEnabled: Bool {
    get { lock.withLock { answers.autoLaunchEnabled } }
    set { lock.withLock { answers.autoLaunchEnabled = newValue } }
  }

  /// What `vapor profiles list` names.
  public var profileList: [SyncProfile] {
    get { lock.withLock { answers.profiles } }
    set { lock.withLock { answers.profiles = newValue } }
  }

  /// What `vapor uninstall --dry-run` reports.
  public var removalPlan: UninstallReport {
    get { lock.withLock { answers.removalPlan } }
    set { lock.withLock { answers.removalPlan = newValue } }
  }

  /// What `vapor uninstall` reports.
  public var removal: UninstallReport {
    get { lock.withLock { answers.removal } }
    set { lock.withLock { answers.removal = newValue } }
  }

  /// What `vapor providers` lists.
  public var providerChoices: [ProviderChoice] {
    get { lock.withLock { answers.providers } }
    set { lock.withLock { answers.providers = newValue } }
  }

  /// The sign-ins that no profile uses yet.
  public var pendingSignInList: [PendingSignIn] {
    get { lock.withLock { answers.pendingSignIns } }
    set { lock.withLock { answers.pendingSignIns = newValue } }
  }

  /// The address that `vapor auth account` gives.
  public var accountAnswer: String? {
    get { lock.withLock { answers.account } }
    set { lock.withLock { answers.account = newValue } }
  }

  /// What a check of the folders finds.
  public var checkAnswer: @Sendable (ProfileCheckRequest) -> ProfileCheck {
    get { lock.withLock { answers.check } }
    set { lock.withLock { answers.check = newValue } }
  }

  /// The level of a cloud at a path, the top for `nil`.
  public var listingAnswer: @Sendable (String?) -> CloudFolderListing {
    get { lock.withLock { answers.listing } }
    set { lock.withLock { answers.listing = newValue } }
  }

  /// What `vapor init` reports.
  public var initReport: InitReport {
    get { lock.withLock { answers.initReport } }
    set { lock.withLock { answers.initReport = newValue } }
  }

  /// `vapor profiles add` says that the daemon asks about a one-way
  /// mode.
  public var addAsksAboutOneWay: Bool {
    get { lock.withLock { answers.oneWayAsks } }
    set { lock.withLock { answers.oneWayAsks = newValue } }
  }

  /// Each check, in order.
  public var checks: [ProfileCheckRequest] { lock.withLock { answers.checks } }

  /// What each `init` and `profiles add` was given, in order.
  public var starts: [NewProfile] { lock.withLock { answers.starts } }

  private func record(_ operation: String) throws {
    let failure = lock.withLock {
      answers.operations.append(operation)
      return answers.failure ?? answers.failures[operation]
    }
    onOperation(operation)
    if let failure {
      throw failure
    }
  }

  private func next<Answer>(_ queue: WritableKeyPath<Answers, [Answer]>) -> Answer {
    lock.withLock {
      answers[keyPath: queue].count > 1
        ? answers[keyPath: queue].removeFirst() : answers[keyPath: queue][0]
    }
  }

  public func bootstrap() throws -> DaemonLifecycleActionResult {
    try record("bootstrap")
    return bootstrapResult
  }

  public func installAndEnable() throws -> DaemonLifecycleActionResult {
    try record("install")
    autoLaunchEnabled = true
    return .started
  }

  public func disableAndUninstall() throws -> DaemonLifecycleActionResult {
    try record("uninstall")
    autoLaunchEnabled = false
    return .stopped
  }

  public func stopDaemon() throws {
    try record("stop")
  }

  public func status() throws -> ServiceStatusSnapshot {
    try record("service-status")
    return ServiceStatusSnapshot(health: next(\.healths), autoLaunchEnabled: autoLaunchEnabled)
  }

  public func acknowledgeCrashLoopPause() throws {
    try record("acknowledge")
  }

  public func restartDaemon() throws -> DaemonLifecycleActionResult {
    try record("restart")
    return restartResult
  }

  public func daemonStatus() throws -> DaemonStatusSnapshot {
    try record("status")
    guard let status = next(\.statuses) else {
      throw Failure()
    }
    return status
  }

  public func profiles() throws -> [SyncProfile] {
    try lock.withLock {
      if let failure = answers.failures["profiles"] {
        throw failure
      }
      return answers.profiles
    }
  }

  public func reconcile(profile: String?) throws {
    try record(profile.map { "reconcile(\($0))" } ?? "reconcile")
  }

  public func pause(profile: String?) throws {
    try record("pause(\(profile ?? "all"))")
  }

  public func resume(profile: String?) throws {
    try record("resume(\(profile ?? "all"))")
  }

  public func openQuestions() throws -> OpenQuestionList {
    try record("questions")
    return OpenQuestionList(questions: questions, skippedProfiles: skippedProfiles)
  }

  public func timeline() throws -> TimelineEventList {
    try record("timeline")
    return timelineAnswer
  }

  public func workList() throws -> WorkList {
    try record("diagnostics")
    return workListAnswer
  }

  public func filesThatCannotSync(profile: String) throws -> CannotSyncList {
    try record("blocked(\(profile))")
    return cannotSync[profile] ?? CannotSyncList()
  }

  public func ignoredPaths(
    profile: String, cancellation: VaporCLICancellation
  ) throws -> IgnoredList {
    try record("ignored(\(profile))")
    if walksWait {
      let ended = DispatchSemaphore(value: 0)
      cancellation.onCancel { ended.signal() }
      ended.wait()
      throw CancellationError()
    }
    return ignored[profile] ?? IgnoredList()
  }

  /// An answer that is taken closes its question. One for a question
  /// that is closed, or is not the same any more, is refused, as the CLI
  /// does it.
  public func answer(_ question: OpenQuestion, with option: String) throws {
    try record("answer(\(question.profileId) \(question.number) \(option))")
    try lock.withLock {
      guard let open = answers.questions.firstIndex(where: { $0.id == question.id }) else {
        throw AnswerRefused(
          code: VaporConstants.Decision.refusalQuestionClosed, message: "it is closed")
      }
      guard answers.questions[open].mark == question.mark else {
        throw AnswerRefused(
          code: VaporConstants.Decision.refusalVersionsChanged, message: "it changed")
      }
      answers.questions.remove(at: open)
    }
  }

  public func trashListing() throws -> TrashListing {
    try record("trash")
    return lock.withLock {
      TrashListing(
        items: answers.trash, marks: answers.marks, keptPlaces: answers.keptPlaces,
        unread: answers.unreadTrash, problems: answers.trashProblems)
    }
  }

  public func restore(_ item: TrashItem.ID) throws -> RestoredItem {
    try record("restore(\(item.profileId) \(item.location.rawValue) \(item.entry))")
    return try lock.withLock {
      guard let index = answers.trash.firstIndex(where: { $0.id == item }) else {
        throw Failure()
      }
      let removed = answers.trash.remove(at: index)
      let aimedAt = removed.restoresTo ?? removed.originalPath
      return answers.restored[item] ?? RestoredItem(aimedAt: aimedAt, path: aimedAt)
    }
  }

  public func emptyTrash(in place: TrashPlace, mark: String) throws -> Int {
    try record("empty-trash(\(place.profileId) \(place.location.rawValue))")
    return try lock.withLock {
      guard answers.marks[place] == mark else {
        throw TrashChanged()
      }
      let before = answers.trash.count
      let inUse = answers.itemsInUse
      answers.trash.removeAll { $0.id.place == place && !inUse.contains($0.id) }
      return before - answers.trash.count
    }
  }

  public func uninstallPlan() throws -> UninstallReport {
    try record("removal-plan")
    return removalPlan
  }

  public func uninstall(emptyTrash: Bool) throws -> UninstallReport {
    try record(emptyTrash ? "removal(empty-trash)" : "removal")
    return removal
  }

  /// Waits for its browser while `signInsWait` is on, as the real one
  /// does: until the app ends it, or the test with `finishSignIn`.
  public func signIn(profile: String, cancellation: VaporCLICancellation) throws {
    try waitForBrowser(of: profile, "sign-in(\(profile))", cancellation)
  }

  /// The same, for a profile that does not exist yet. The first one is
  /// `default` to `finishSignIn`.
  public func signIn(
    provider: String, profile: String?, cancellation: VaporCLICancellation
  ) throws {
    let profile = profile ?? "default"
    try waitForBrowser(of: profile, "sign-in-new(\(provider) \(profile))", cancellation)
  }

  private func waitForBrowser(
    of profile: String, _ operation: String, _ cancellation: VaporCLICancellation
  ) throws {
    guard signInsWait else {
      return try record(operation)
    }
    let ended = DispatchSemaphore(value: 0)
    cancellation.onCancel { ended.signal() }
    lock.withLock {
      answers.operations.append(operation)
      browsers[profile, default: []].append(ended)
    }
    signInStarted.signal()
    ended.wait()
    if cancellation.isCancelled {
      lock.withLock { answers.operations.append("sign-in-ended(\(profile))") }
      throw CancellationError()
    }
    if let failure = failures[operation] {
      throw failure
    }
  }

  public func providers() throws -> [ProviderChoice] {
    try record("providers")
    return providerChoices
  }

  public func pendingSignIns() throws -> [PendingSignIn] {
    try record("pending-sign-ins")
    return pendingSignInList
  }

  public func account(profile: String?) throws -> String? {
    try record("account(\(profile ?? "first"))")
    return accountAnswer
  }

  public func signOut(profile: String) throws {
    try record("sign-out(\(profile))")
  }

  public func check(_ request: ProfileCheckRequest) throws -> ProfileCheck {
    lock.withLock { answers.checks.append(request) }
    try record("check")
    return checkAnswer(request)
  }

  public func folders(
    provider: String, profile: String?, path: String?
  ) throws -> CloudFolderListing {
    try record("folders(\(provider) \(profile ?? "first") \(path ?? "top"))")
    return listingAnswer(path)
  }

  public func initialize(_ profile: NewProfile, startAtLogin: Bool) throws -> InitReport {
    lock.withLock { answers.starts.append(profile) }
    try record("init(\(startAtLogin ? "on" : "off"))")
    return initReport
  }

  public func add(_ profile: NewProfile) throws -> AddedProfile {
    lock.withLock { answers.starts.append(profile) }
    try record("add(\(profile.id ?? ""))")
    return AddedProfile(id: profile.id ?? "", oneWayAsks: addAsksAboutOneWay)
  }

  public func setMode(profile: String, mode: String) throws {
    try record("set-mode(\(profile) \(mode))")
  }

  /// Returns when one more sign-in waits for its browser.
  public func waitForSignIn() {
    signInStarted.wait()
  }

  /// The browser of the last sign-in of `profile` answers.
  public func finishSignIn(of profile: String) {
    _ = lock.withLock { browsers[profile]?.last }?.signal()
  }
}

extension DaemonStatusSnapshot {
  /// A daemon at rest, with what a test changes. Its one profile is in
  /// the same state as the daemon, unless a test gives the profiles.
  public static func sample(
    runState: String = "running", runReason: String? = nil, throttleState: String = "idle",
    throttleReason: String = "", provider: String = "filesystem", queued: UInt64 = 0,
    failed: UInt64 = 0, reconcileState: String = "", signInRequired: [SignInRequest] = [],
    profiles: [ProfileStatusSnapshot]? = nil
  ) -> DaemonStatusSnapshot {
    let ids = signInRequired.isEmpty ? ["default"] : signInRequired.map(\.profileId)
    let profiles =
      profiles
      ?? ids.map {
        .sample(
          id: $0, provider: provider, runState: runState, runReason: runReason,
          reconcileState: reconcileState, queued: queued, failed: failed,
          signInRequired: !signInRequired.isEmpty)
      }
    return DaemonStatusSnapshot(
      runState: runState, throttleState: throttleState, throttleReason: throttleReason,
      provider: provider, queued: queued, failed: failed,
      decisions: profiles.reduce(0) { $0 + $1.decisions }, runReason: runReason,
      reconcileState: reconcileState, signInRequired: signInRequired, profiles: profiles)
  }
}

extension ProfileStatusSnapshot {
  /// A profile at rest, with what a test changes.
  public static func sample(
    id: String = "default", name: String = "", provider: String = "filesystem",
    runState: String = "running", runReason: String? = nil, reconcileState: String = "",
    reconcileDetail: String = "", queued: UInt64 = 0, failed: UInt64 = 0, blocked: UInt64 = 0,
    firstBlockedFile: BlockedFile? = nil, decisions: UInt64 = 0, decisionsRevision: UInt64 = 0,
    signInRequired: Bool = false
  ) -> ProfileStatusSnapshot {
    ProfileStatusSnapshot(
      id: id, name: name, provider: provider, runState: runState, runReason: runReason,
      reconcileState: reconcileState, reconcileDetail: reconcileDetail, queued: queued,
      failed: failed, blocked: blocked, firstBlockedFile: firstBlockedFile, decisions: decisions,
      decisionsRevision: decisionsRevision, signInRequired: signInRequired)
  }
}
