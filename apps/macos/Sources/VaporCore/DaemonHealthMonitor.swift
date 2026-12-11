import Foundation

/// What one read of the daemon found.
public struct DaemonReading: Equatable, Sendable {
  public var service: ServiceStatusSnapshot
  /// The daemon's own status, `nil` when no daemon answered.
  public var status: DaemonStatusSnapshot?
  /// Another read follows within seconds, because the daemon was
  /// between two states in this one.
  public var isFollowedUp: Bool

  public init(
    service: ServiceStatusSnapshot,
    status: DaemonStatusSnapshot?,
    isFollowedUp: Bool = false
  ) {
    self.service = service
    self.status = status
    self.isFollowedUp = isFollowedUp
  }

  /// False while the daemon is on its way to another state: its job is
  /// there and nothing answers yet, or it still checks its folders.
  public var isSettled: Bool {
    switch service.health {
    case .notInstalled, .stoppedExpected, .crashLoopPaused:
      return true
    case .restartDeferred:
      return false
    case .running:
      return status.map { $0.runState != VaporConstants.RunState.starting } ?? false
    }
  }
}

/// Reads the daemon for the app: at the start, after each action of the
/// user, and on a timer.
///
/// The app owns only *when* to read; each read delegates to
/// `DaemonLifecycleManager.serviceStatus()`, which reads
/// `vapor service status`. The app restarts nothing: detection of
/// unexpected daemon exits, crash registration, backoff, and restart
/// policy all execute in the Rust lifecycle core, in the supervisor job
/// that every install registers, so a crashed daemon comes back with
/// the app closed too. When the daemon is running the read also takes
/// `vapor status --json`, so the UI can show what the daemon is doing.
///
/// A read that was asked for (`readNow`) can come too early: a daemon
/// that just started answers nothing for a moment. Such a read is
/// followed by a few more, bounded by a count and by a time.
public final class DaemonHealthMonitor: @unchecked Sendable {
  public static let defaultInterval: TimeInterval =
    VaporConstants.Daemon.healthTickIntervalSeconds

  /// Runs a closure on the monitor's queue after a delay.
  typealias Scheduler = (TimeInterval, @escaping @Sendable () -> Void) -> Void

  /// Says that a read shows where the daemon arrived, so that no other
  /// one has to follow. The number is how many reads of the same request
  /// came before it.
  public typealias Settled = @Sendable (DaemonReading, Int) -> Bool

  /// The reads of one request.
  private struct Request {
    let id: Int
    let startedAt: TimeInterval
    let isSettled: Settled
    var followUps = 0
  }

  private let manager: DaemonLifecycleManager
  private let interval: TimeInterval
  /// Every read runs here, one at a time.
  let queue: DispatchQueue
  private let clock: () -> TimeInterval
  private let schedule: Scheduler
  private let onReading: @Sendable (DaemonReading) -> Void
  private let onFailure: @Sendable (any Error) -> Void
  private let logger: StructuredLogger
  /// On `queue` only, as is everything below.
  private var timer: DispatchSourceTimer?
  private var lastRequestID = 0
  private var isStopped = false

  public convenience init(
    manager: DaemonLifecycleManager,
    onReading: @escaping @Sendable (DaemonReading) -> Void,
    onFailure: @escaping @Sendable (any Error) -> Void
  ) {
    let queue = DispatchQueue(label: "sh.arn.vapor.daemon-health", qos: .utility)
    self.init(
      manager: manager,
      queue: queue,
      clock: { ProcessInfo.processInfo.systemUptime },
      schedule: { delay, work in queue.asyncAfter(deadline: .now() + delay, execute: work) },
      onReading: onReading,
      onFailure: onFailure
    )
  }

  init(
    manager: DaemonLifecycleManager,
    interval: TimeInterval = DaemonHealthMonitor.defaultInterval,
    queue: DispatchQueue,
    clock: @escaping () -> TimeInterval,
    schedule: @escaping Scheduler,
    logger: StructuredLogger = StructuredLogger(component: "daemon-health"),
    onReading: @escaping @Sendable (DaemonReading) -> Void,
    onFailure: @escaping @Sendable (any Error) -> Void
  ) {
    self.manager = manager
    self.interval = interval
    self.queue = queue
    self.clock = clock
    self.schedule = schedule
    self.logger = logger
    self.onReading = onReading
    self.onFailure = onFailure
  }

  /// Reads the daemon on the timer from now on.
  public func start() {
    queue.async { [weak self] in
      guard let self, self.timer == nil, !self.isStopped else {
        return
      }
      let queue = self.queue
      let interval = self.interval

      let source = DispatchSource.makeTimerSource(queue: queue)
      source.schedule(deadline: .now() + interval, repeating: interval)
      source.setEventHandler { [weak self] in
        self?.read(for: nil)
      }
      source.resume()
      self.timer = source
      self.logger.info(
        "Started daemon health monitoring",
        metadata: ["interval_seconds": String(interval)]
      )
    }
  }

  /// Ends the timer and every read that was asked for. A stopped
  /// monitor does not start again.
  public func stop() {
    queue.sync {
      timer?.cancel()
      timer = nil
      isStopped = true
    }
  }

  /// Asks for a read as soon as the one that may run has ended, and for
  /// more of them, within the bounds, while `isSettled` is false. A new
  /// request takes the place of the one before it.
  public func readNow(
    until isSettled: @escaping Settled = { reading, _ in reading.isSettled }
  ) {
    queue.async { [weak self] in
      guard let self else {
        return
      }
      self.lastRequestID += 1
      self.read(
        for: Request(id: self.lastRequestID, startedAt: self.clock(), isSettled: isSettled))
    }
  }

  /// One read: for a request, or for the timer when there is none. A
  /// failed one (the CLI could not be spawned) is logged and never
  /// fatal; it is reported when no other read of the request follows.
  private func read(for request: Request?) {
    guard !isStopped else {
      return
    }
    var next: TimeInterval?
    do {
      let service = try manager.serviceStatus()
      let answer = service.health == .running ? Result { try manager.daemonStatus() } : nil
      var reading = DaemonReading(service: service, status: try? answer?.get())
      next = request.flatMap { $0.isSettled(reading, $0.followUps) ? nil : delay(after: $0) }
      reading.isFollowedUp = next != nil
      if !reading.isFollowedUp {
        log(service.health, answer)
      }
      onReading(reading)
    } catch {
      logger.error(
        "Daemon health check failed",
        metadata: ["error": String(describing: error)]
      )
      next = request.flatMap { delay(after: $0) }
      if next == nil {
        onFailure(error)
      }
    }
    // The next tick counts from this read, so the two never run one
    // right after the other.
    timer?.schedule(deadline: .now() + interval, repeating: interval)
    if let request, let next {
      follow(request, after: next)
    }
  }

  /// The wait before the next read of `request`, `nil` at its bounds.
  private func delay(after request: Request) -> TimeInterval? {
    let doubled =
      VaporConstants.Daemon.followUpFirstDelaySeconds * pow(2, Double(request.followUps))
    let delay = min(doubled, VaporConstants.Daemon.followUpLongestDelaySeconds)
    let elapsed = clock() - request.startedAt
    guard request.followUps < VaporConstants.Daemon.followUpReadsMax,
      elapsed + delay <= VaporConstants.Daemon.followUpWindowSeconds
    else {
      return nil
    }
    return delay
  }

  private func follow(_ request: Request, after delay: TimeInterval) {
    var request = request
    request.followUps += 1
    schedule(delay) { [weak self, request] in
      guard let self, self.lastRequestID == request.id else {
        return
      }
      self.read(for: request)
    }
  }

  /// What a user may have to act on. A daemon between two states is not
  /// logged: the read that follows tells where it arrived.
  private func log(
    _ health: ServiceHealthOutcome,
    _ answer: Result<DaemonStatusSnapshot, any Error>?
  ) {
    switch health {
    case .stoppedExpected, .notInstalled:
      break
    case .running:
      if case .failure(let error) = answer {
        logger.warning(
          "Daemon reported running but its status endpoint did not answer",
          metadata: ["error": String(describing: error)]
        )
      }
    case .restartDeferred(let remaining):
      logger.warning(
        "Health tick found an unexpected daemon exit; the supervisor restarts it",
        metadata: ["remaining_seconds": String(remaining)]
      )
    case .crashLoopPaused:
      logger.error(
        "Daemon is in crash-loop pause; auto-restart suspended until user acknowledges"
      )
    }
  }
}
