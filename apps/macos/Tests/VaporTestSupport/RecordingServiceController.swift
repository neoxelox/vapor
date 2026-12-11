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
  }

  private let lock = NSLock()
  private var answers = Answers()

  public var bootstrapResult: DaemonLifecycleActionResult = .started
  public var restartResult: DaemonLifecycleActionResult = .started
  public var uninstallResult: DaemonLifecycleActionResult = .unchanged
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

  public func reconcile() throws {
    try record("reconcile")
  }

  public func signIn(profile: String) throws {
    try record("sign-in(\(profile))")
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
