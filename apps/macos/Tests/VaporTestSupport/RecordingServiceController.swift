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
    var autoLaunchEnabled = true
    var profiles: [SyncProfile] = []
    var profileLists = 0
  }

  private let lock = NSLock()
  private var answers = Answers()

  public var bootstrapResult: DaemonLifecycleActionResult = .started
  public var restartResult: DaemonLifecycleActionResult = .started
  public var uninstallResult: DaemonLifecycleActionResult = .unchanged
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

  /// How many times the profiles were listed. Not one of `operations`:
  /// a list is no action, and no part of each read.
  public var profileLists: Int {
    lock.withLock { answers.profileLists }
  }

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

  public func disableAndUninstall(stopDaemonNow: Bool) throws -> DaemonLifecycleActionResult {
    try record(stopDaemonNow ? "uninstall(stop-now)" : "uninstall(keep-running)")
    autoLaunchEnabled = false
    return uninstallResult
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
      answers.profileLists += 1
      if let failure = answers.failures["profiles"] {
        throw failure
      }
      return answers.profiles
    }
  }

  public func reconcile() throws {
    try record("reconcile")
  }

  /// Waits for its browser while `signInsWait` is on, as the real one
  /// does: until the app ends it, or the test with `finishSignIn`.
  public func signIn(profile: String, cancellation: VaporCLICancellation) throws {
    let operation = "sign-in(\(profile))"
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
  /// A daemon at rest, with what a test changes.
  public static func sample(
    runState: String = "running", runReason: String? = nil, throttleState: String = "idle",
    provider: String = "filesystem", queued: UInt64 = 0, failed: UInt64 = 0,
    reconcileState: String = "", signInRequired: [SignInRequest] = []
  ) -> DaemonStatusSnapshot {
    DaemonStatusSnapshot(
      runState: runState, throttleState: throttleState, throttleReason: "",
      provider: provider, queued: queued, failed: failed, runReason: runReason,
      reconcileState: reconcileState, signInRequired: signInRequired)
  }
}
