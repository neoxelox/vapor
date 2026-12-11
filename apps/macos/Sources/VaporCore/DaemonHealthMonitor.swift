import Foundation
import Synchronization

/// What one read of the daemon found.
public struct DaemonReading: Equatable, Sendable {
  public var service: ServiceStatusSnapshot
  /// The daemon's own status, `nil` when no daemon answered.
  public var status: DaemonStatusSnapshot?
  /// The questions that wait for the user, `nil` when the status counts
  /// some and the list could not be read.
  public var questions: OpenQuestionList?
  /// There are profiles, and each one is switched off. The status has
  /// the same run state for that as for no profile at all.
  public var everyProfileIsOff: Bool
  /// Another read follows within seconds, because the daemon was
  /// between two states in this one.
  public var isFollowedUp: Bool

  public init(
    service: ServiceStatusSnapshot,
    status: DaemonStatusSnapshot?,
    questions: OpenQuestionList? = OpenQuestionList(),
    everyProfileIsOff: Bool = false,
    isFollowedUp: Bool = false
  ) {
    self.service = service
    self.status = status
    self.questions = questions
    self.everyProfileIsOff = everyProfileIsOff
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
/// So a read is two processes. The status only counts the questions that
/// wait for the user, and it has no row for a profile that is switched
/// off. The list of either takes one process more, which runs when what
/// the status says about it changes, and when somebody looks
/// (`refresh`). Between those moments the last answer stands, because a
/// question can wait for days.
///
/// A read that was asked for (`readNow`) can come too early: a daemon
/// that just started answers nothing for a moment. Such a read is
/// followed by a few more. All the requests that wait share them, so
/// more actions do not mean more of those reads, and no action ends what
/// another one waits for.
public final class DaemonHealthMonitor: @unchecked Sendable {
  public static let defaultInterval: TimeInterval =
    VaporConstants.Daemon.healthTickIntervalSeconds

  /// Runs a closure on the monitor's queue after a delay.
  typealias Scheduler = (TimeInterval, @escaping @Sendable () -> Void) -> Void

  /// Says that a read shows where the daemon arrived, so that the
  /// request needs no other one. The time is how long after the request
  /// the read began.
  public typealias Settled = @Sendable (DaemonReading, TimeInterval) -> Bool

  /// What somebody waits for.
  private struct Request {
    let id = UUID()
    let startedAt: TimeInterval
    let isSettled: Settled
  }

  /// What a status says about the questions that wait: how many each
  /// profile has, and why a profile is in error, which names the
  /// question that holds it.
  private struct QuestionCount: Equatable {
    let profileId: String
    let count: UInt64
    let error: String?

    init(_ profile: ProfileStatusSnapshot) {
      profileId = profile.id
      count = profile.decisions
      error = profile.runState == VaporConstants.RunState.error ? profile.runReason : nil
    }
  }

  /// The last answer to a question that costs a process, and what it
  /// was asked for.
  private struct Remembered<Key: Equatable, Answer> {
    private var last: (key: Key, answer: Answer)?

    mutating func answer(for key: Key, ask: () -> Answer) -> Answer {
      if let last, last.key == key {
        return last.answer
      }
      let answer = ask()
      last = (key, answer)
      return answer
    }

    mutating func forget() {
      last = nil
    }
  }

  private let manager: DaemonLifecycleManager
  private let interval: TimeInterval
  /// Every read runs here, one at a time.
  let queue: DispatchQueue
  private let clock: () -> TimeInterval
  private let schedule: Scheduler
  private let onReading: @Sendable (DaemonReading, Int) -> Void
  private let onFailure: @Sendable (any Error) -> Void
  private let logger: StructuredLogger
  private let requests = Mutex(0)
  /// On `queue` only, as is everything below.
  private var timer: DispatchSourceTimer?
  /// The requests that wait. While there is one, a follow-up is
  /// scheduled.
  private var open: [Request] = []
  /// Counts the follow-ups that were scheduled. Only the last one runs.
  private var lastFollowUp = 0
  /// When the last `followUpReadsMax` follow-ups began.
  private var followUps: [TimeInterval] = []
  /// The open questions, `nil` when their list could not be read.
  private var listedQuestions = Remembered<[QuestionCount], OpenQuestionList?>()
  /// Whether there are profiles and each one is switched off, by the
  /// reason that the daemon gives for running none.
  private var profilesAreOff = Remembered<String?, Bool>()
  private var isStopped = false

  /// `onReading` gets `lastRequest` as it was when the read began.
  public convenience init(
    manager: DaemonLifecycleManager,
    onReading: @escaping @Sendable (DaemonReading, Int) -> Void,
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
    onReading: @escaping @Sendable (DaemonReading, Int) -> Void,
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
        self?.read()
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
      open = []
    }
  }

  /// The number of the last `readNow`. It counts from the call, so a
  /// read that runs at that moment has an older number.
  public var lastRequest: Int {
    requests.withLock { $0 }
  }

  /// Asks for a read as soon as the one that may run has ended, and for
  /// more of them while `isSettled` is false, for `effectWaitSeconds`.
  public func readNow(
    until isSettled: @escaping Settled = { reading, _ in reading.isSettled }
  ) {
    requests.withLock { $0 += 1 }
    queue.async { [weak self] in
      self?.serve(isSettled)
    }
  }

  /// Reads the daemon and the lists again, for somebody who looks now.
  /// One read is enough while others follow.
  public func refresh() {
    queue.async { [weak self] in
      guard let self else {
        return
      }
      self.listedQuestions.forget()
      self.profilesAreOff.forget()
      if self.open.isEmpty {
        self.serve { reading, _ in reading.isSettled }
      } else {
        self.read()
      }
    }
  }

  /// Reads for a new request. One that needs more reads starts the waits
  /// between them again, for every request that is open.
  private func serve(_ isSettled: @escaping Settled) {
    guard !isStopped else {
      return
    }
    let request = Request(startedAt: clock(), isSettled: isSettled)
    open.append(request)
    read()
    if open.last?.id == request.id {
      follow(0)
    }
  }

  /// One read, which serves every open request. A request ends when the
  /// read shows what it waits for, or when its time is over. A read that
  /// failed (the CLI could not be spawned) is logged and never fatal; it
  /// is reported when no other read follows.
  private func read() {
    let lastRequest = self.lastRequest
    let start = clock()
    open.removeAll { start - $0.startedAt >= VaporConstants.Daemon.effectWaitSeconds }
    do {
      let service = try manager.serviceStatus()
      let answer = service.health == .running ? Result { try manager.daemonStatus() } : nil
      var reading = DaemonReading(service: service, status: try? answer?.get())
      if let status = reading.status {
        reading.questions = questions(for: status)
        reading.everyProfileIsOff = everyProfileIsOff(in: status)
      }
      open.removeAll { $0.isSettled(reading, start - $0.startedAt) }
      reading.isFollowedUp = !open.isEmpty
      if !reading.isFollowedUp {
        log(service.health, answer)
      }
      onReading(reading, lastRequest)
    } catch {
      logger.error(
        "Daemon health check failed",
        metadata: ["error": String(describing: error)]
      )
      if open.isEmpty {
        onFailure(error)
      }
    }
    // The next tick counts from this read, so the two never run one
    // right after the other.
    timer?.schedule(deadline: .now() + interval, repeating: interval)
  }

  private func questions(for status: DaemonStatusSnapshot) -> OpenQuestionList? {
    guard status.decisions > 0 else {
      listedQuestions.forget()
      return OpenQuestionList()
    }
    return listedQuestions.answer(for: status.profiles.map(QuestionCount.init)) {
      list("questions") { try manager.openQuestions() }
    }
  }

  private func everyProfileIsOff(in status: DaemonStatusSnapshot) -> Bool {
    guard status.runState == VaporConstants.RunState.unconfigured else {
      profilesAreOff.forget()
      return false
    }
    return profilesAreOff.answer(for: status.runReason) {
      // A profile that is on is one that the daemon did not take yet.
      let profiles = list("profiles") { try manager.profiles() } ?? []
      return !profiles.isEmpty && !profiles.contains(where: \.isEnabled)
    }
  }

  /// A list of the CLI, `nil` when it cannot be read: the status alone
  /// still says what the daemon does.
  private func list<Answer>(_ name: String, _ read: () throws -> Answer) -> Answer? {
    do {
      return try read()
    } catch {
      logger.warning(
        "Could not read a list for the state of the profiles",
        metadata: ["list": name, "error": String(describing: error)]
      )
      return nil
    }
  }

  /// Schedules the next follow-up, in place of one that waits. `step` is
  /// how many there were since the waits started.
  private func follow(_ step: Int) {
    let wait = min(
      VaporConstants.Daemon.followUpFirstDelaySeconds * pow(2, Double(step)),
      VaporConstants.Daemon.followUpLongestDelaySeconds)
    // Many actions one after the other use up the reads of the window.
    let free =
      followUps.count < VaporConstants.Daemon.followUpReadsMax
      ? 0 : followUps[0] + VaporConstants.Daemon.followUpWindowSeconds - clock()
    lastFollowUp += 1
    schedule(max(wait, free)) { [weak self, lastFollowUp] in
      guard let self, self.lastFollowUp == lastFollowUp, !self.open.isEmpty else {
        return
      }
      self.followUps.append(self.clock())
      if self.followUps.count > VaporConstants.Daemon.followUpReadsMax {
        self.followUps.removeFirst()
      }
      self.read()
      if !self.open.isEmpty {
        self.follow(step + 1)
      }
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
