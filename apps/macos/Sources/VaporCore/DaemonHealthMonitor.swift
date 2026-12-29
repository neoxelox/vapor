import Foundation
import Synchronization

/// What one read of the daemon found.
public struct DaemonReading: Equatable, Sendable {
  public var service: ServiceStatusSnapshot
  /// The daemon's own status, `nil` when no daemon answered.
  public var status: DaemonStatusSnapshot?
  /// The profiles of the install, `nil` when no list could be read.
  public var profiles: [SyncProfile]?
  /// The questions that wait for the user, `nil` when the status counts
  /// some and the list could not be read.
  public var questions: OpenQuestionList?
  /// The app is set to start at login, and macOS does not let it.
  public var loginItemIsBlocked: Bool
  /// Another read follows within seconds, because the daemon was
  /// between two states in this one.
  public var isFollowedUp: Bool
  /// Only a message of the daemon asked for this read. A command in a
  /// terminal can be the cause, and it can still be at work.
  public var isForAMessage: Bool

  public init(
    service: ServiceStatusSnapshot,
    status: DaemonStatusSnapshot?,
    profiles: [SyncProfile]? = nil,
    questions: OpenQuestionList? = OpenQuestionList(),
    loginItemIsBlocked: Bool = false,
    isFollowedUp: Bool = false,
    isForAMessage: Bool = false
  ) {
    self.service = service
    self.status = status
    self.profiles = profiles
    self.questions = questions
    self.loginItemIsBlocked = loginItemIsBlocked
    self.isFollowedUp = isFollowedUp
    self.isForAMessage = isForAMessage
  }

  /// There are profiles, and each one is switched off. The status has
  /// the same run state for that as for no profile at all.
  public var everyProfileIsOff: Bool {
    guard let profiles, !profiles.isEmpty else {
      return false
    }
    return !profiles.contains(where: \.isEnabled)
  }

  /// The daemon has no profile and nothing to say against one that
  /// `vapor.json` has switched on: it takes the file in a moment.
  var daemonIsBehindTheFile: Bool {
    status?.runState == VaporConstants.RunState.unconfigured
      && profiles?.contains(where: \.isEnabled) == true
  }

  /// False while the daemon is on its way to another state: its job is
  /// there and nothing answers yet, it still checks its folders, or it
  /// has not taken the last change of `vapor.json`.
  public var isSettled: Bool {
    switch service.health {
    case .notInstalled, .stoppedExpected, .crashLoopPaused:
      return true
    case .restartDeferred:
      return false
    case .running:
      return status.map { $0.runState != VaporConstants.RunState.starting } ?? false
        && !daemonIsBehindTheFile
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
/// So a read is two processes.
///
/// The daemon also says when something changed (`MessageListener`), and
/// the app reads then. Such a read is the status alone, one process, while
/// a daemon runs and the last whole read is not old. A message can get lost,
/// a daemon that crashed sends none, and an older one never does, so the
/// timer stays: 30 seconds after the last read of any kind.
///
/// The status only counts the questions that
/// wait for the user; their list takes one process more, which runs when
/// what the status says about them changes, and when somebody looks
/// (`refresh`). Between those moments the last answer stands, because a
/// question can wait for days.
/// The list of the profiles comes with each read, and costs a process
/// only when `vapor.json` changed (`SyncProfileReader`).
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

  /// Calls a closure at each message of a name, while the value it gives
  /// is there.
  typealias Listen = (String, @escaping @Sendable () -> Void) -> AnyObject?

  /// Says that a read shows where the daemon arrived, so that the
  /// request needs no other one. The time is how long after the request
  /// the read began.
  public typealias Settled = @Sendable (DaemonReading, TimeInterval) -> Bool

  /// What somebody waits for.
  private struct Request {
    let id = UUID()
    let startedAt: TimeInterval
    let isForAMessage: Bool
    let isSettled: Settled
  }

  /// What a status says about the questions that wait: how many each
  /// profile has, the revision of them, and why a profile is in error,
  /// which names the question that holds it. The revision moves at each
  /// change of what the state database holds of a question, its words
  /// included, so the words and the numbers here stay current. It does
  /// not move when the CLI derives another `loss` or `mark` at the
  /// read, which is why Review reads its own list.
  private struct QuestionCount: Equatable {
    let profileId: String
    let count: UInt64
    let revision: UInt64
    let error: String?

    init(_ profile: ProfileStatusSnapshot) {
      profileId = profile.id
      count = profile.decisions
      revision = profile.decisionsRevision
      error = profile.runState == VaporConstants.RunState.error ? profile.runReason : nil
    }
  }

  private let manager: DaemonLifecycleManager
  private let interval: TimeInterval
  /// Every read runs here, one at a time.
  let queue: DispatchQueue
  private let clock: () -> TimeInterval
  private let schedule: Scheduler
  private let listen: Listen
  private let onReading: @Sendable (DaemonReading, Int) -> Void
  private let onFailure: @Sendable (any Error, Bool) -> Void
  private let logger: StructuredLogger
  private let requests = Mutex(0)
  /// A read for a message is on its way. The messages until it begins need
  /// no other one, and one that comes later does.
  private let messageWaits = Mutex(false)
  /// On `queue` only, as is everything below.
  private let readProfiles: () -> [SyncProfile]?
  private var timer: DispatchSourceTimer?
  /// The number of the last `readNow` that was served.
  private var servedRequest = 0
  /// The requests that wait. While there is one, a follow-up is
  /// scheduled.
  private var open: [Request] = []
  /// Counts the follow-ups that were scheduled. Only the last one runs.
  private var lastFollowUp = 0
  /// When the last `followUpReadsMax` follow-ups began.
  private var followUps: [TimeInterval] = []
  /// The last list of the questions, with what the status said then.
  /// The list is `nil` when it could not be read.
  private var listed: (counts: [QuestionCount], questions: OpenQuestionList?)?
  /// The service at the last whole read, and when that began.
  private var service: (status: ServiceStatusSnapshot, readAt: TimeInterval)?
  private var names: MessageNames?
  private var stateListener: AnyObject?
  /// Only while a place on the screen shows what moves in a sync.
  private var progressListener: AnyObject?
  private var showsProgress = false
  private var isStopped = false
  /// No read runs while this holds. `wasTicking` says whether the timer
  /// ran when the pause began.
  private var isPaused = false
  private var wasTicking = false

  /// `onReading` gets `lastRequest` as it was when the read began.
  /// `onFailure` gets whether another read follows the failed one.
  public convenience init(
    manager: DaemonLifecycleManager,
    configurationURL: URL,
    onReading: @escaping @Sendable (DaemonReading, Int) -> Void,
    onFailure: @escaping @Sendable (any Error, Bool) -> Void
  ) {
    let profileReader = SyncProfileReader(
      configurationURL: configurationURL, list: manager.profiles)
    let queue = DispatchQueue(label: "sh.arn.vapor.daemon-health", qos: .utility)
    self.init(
      manager: manager,
      queue: queue,
      clock: { ProcessInfo.processInfo.systemUptime },
      schedule: { delay, work in queue.asyncAfter(deadline: .now() + delay, execute: work) },
      readProfiles: profileReader.read,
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
    listen: @escaping Listen = { MessageListener(name: $0, heard: $1) },
    readProfiles: @escaping () -> [SyncProfile]? = { nil },
    logger: StructuredLogger = StructuredLogger(component: "daemon-health"),
    onReading: @escaping @Sendable (DaemonReading, Int) -> Void,
    onFailure: @escaping @Sendable (any Error, Bool) -> Void
  ) {
    self.manager = manager
    self.interval = interval
    self.queue = queue
    self.clock = clock
    self.schedule = schedule
    self.listen = listen
    self.readProfiles = readProfiles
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
        guard let self, !self.aRequestComes else {
          return
        }
        self.read()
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
      stateListener = nil
      progressListener = nil
    }
  }

  /// Holds every read until `resume()`, and ends the ones that were
  /// asked for. Returns after a read that runs now.
  public func pause() {
    queue.sync {
      isPaused = true
      open = []
      wasTicking = wasTicking || timer != nil
      timer?.cancel()
      timer = nil
    }
  }

  /// Reads again at once, and on the timer when it ran before the pause.
  public func resume() {
    let restart = queue.sync {
      isPaused = false
      defer { wasTicking = false }
      return wasTicking
    }
    if restart {
      start()
    }
    readNow()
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
      guard let self else {
        return
      }
      self.servedRequest += 1
      self.serve(isSettled)
    }
  }

  /// The next read lists the questions again. A list that failed is not
  /// tried again by itself, and the reason can be over.
  public func forgetQuestions() {
    queue.async { [weak self] in
      self?.listed = nil
    }
  }

  /// Reads the daemon and the lists again, for somebody who looks now.
  /// One read is enough while others follow.
  public func refresh() {
    queue.async { [weak self] in
      guard let self else {
        return
      }
      self.listed = nil
      if self.open.isEmpty {
        self.serve { reading, _ in reading.isSettled }
      } else {
        self.read()
      }
    }
  }

  /// Whether a place on the screen shows files that sync, or numbers that
  /// move with them. While one does, the app also hears of those.
  public func setShowsProgress(_ showsProgress: Bool) {
    queue.async { [weak self] in
      guard let self, self.showsProgress != showsProgress else {
        return
      }
      self.showsProgress = showsProgress
      self.listenToProgress()
      if self.progressListener != nil {
        // What changed before the app listened.
        self.heard()
      }
    }
  }

  private func listenToProgress() {
    progressListener =
      if showsProgress, !isStopped, let names {
        listen(names.progress) { [weak self] in self?.heard() }
      } else {
        nil
      }
  }

  /// Listens before the read that follows, so no change falls between.
  private func follow(_ names: MessageNames?) {
    guard self.names != names else {
      return
    }
    self.names = names
    stateListener = names.flatMap { names in
      listen(names.state) { [weak self] in self?.heard() }
    }
    listenToProgress()
  }

  /// The daemon says that something changed.
  private func heard() {
    let isOnItsWay = messageWaits.withLock { waits in
      defer { waits = true }
      return waits
    }
    guard !isOnItsWay else {
      return
    }
    queue.async { [weak self] in
      guard let self else {
        return
      }
      self.messageWaits.withLock { $0 = false }
      self.readAfterMessage()
    }
  }

  /// A request was made, and its read is the next one on the queue. A read
  /// before that one would not know what the request waits for, and would
  /// show the state from before its effect as the last word.
  private var aRequestComes: Bool { servedRequest != lastRequest }

  private func readAfterMessage() {
    guard !isStopped, !isPaused, !aRequestComes else {
      return
    }
    let lastRequest = self.lastRequest
    let start = clock()
    // It is time for the read of the timer. Without this, messages that
    // come all the time would put it off for as long as a sync lasts.
    if let service, start - service.readAt >= interval {
      serve { reading, _ in reading.isSettled }
      return
    }
    guard let service, service.status.health == .running,
      let status = try? manager.daemonStatus()
    else {
      // A daemon that starts or ends takes a moment to get there.
      serve(forAMessage: true) { reading, _ in reading.isSettled }
      return
    }
    // The setting can have changed since, and the app reads it from the
    // file itself.
    var known = service.status
    known.autoLaunchEnabled = nil
    take(known, .success(status), since: start, lastRequest: lastRequest, isForAMessage: true)
    restartTimer()
  }

  /// Reads for a new request. One that needs more reads starts the waits
  /// between them again, for every request that is open.
  private func serve(forAMessage isForAMessage: Bool = false, _ isSettled: @escaping Settled) {
    guard !isStopped, !isPaused else {
      return
    }
    let request = Request(
      startedAt: clock(), isForAMessage: isForAMessage, isSettled: isSettled)
    open.append(request)
    read()
    if open.last?.id == request.id {
      follow(0)
    }
  }

  /// One read, which serves every open request. A request ends when the
  /// read shows what it waits for, or when its time is over. A read that
  /// failed (the CLI could not be spawned) is logged and never fatal.
  private func read() {
    guard !isPaused else {
      return
    }
    let lastRequest = self.lastRequest
    let start = clock()
    let isForAMessage = !open.isEmpty && open.allSatisfy(\.isForAMessage)
    do {
      let service = try manager.serviceStatus()
      self.service = (service, start)
      follow(service.messages)
      let answer = service.health == .running ? Result { try manager.daemonStatus() } : nil
      take(
        service, answer, since: start, lastRequest: lastRequest, isForAMessage: isForAMessage)
    } catch {
      open.removeAll { start - $0.startedAt >= VaporConstants.Daemon.effectWaitSeconds }
      logger.error(
        "Daemon health check failed",
        metadata: ["error": String(describing: error)]
      )
      onFailure(error, !open.isEmpty)
    }
    restartTimer()
  }

  /// The next tick counts from this read, so the two never run one right
  /// after the other.
  private func restartTimer() {
    timer?.schedule(deadline: .now() + interval, repeating: interval)
  }

  /// Gives what a read that began at `start` found.
  private func take(
    _ service: ServiceStatusSnapshot, _ answer: Result<DaemonStatusSnapshot, any Error>?,
    since start: TimeInterval, lastRequest: Int, isForAMessage: Bool
  ) {
    open.removeAll { start - $0.startedAt >= VaporConstants.Daemon.effectWaitSeconds }
    var reading = DaemonReading(
      service: service, status: try? answer?.get(), profiles: readProfiles(),
      // A terminal can turn the setting off, and the item of the app
      // stays until its next start.
      loginItemIsBlocked: service.autoLaunchEnabled == true && manager.loginItemIsBlocked(),
      isForAMessage: isForAMessage)
    if let status = reading.status {
      reading.questions = questions(for: status)
    }
    open.removeAll { $0.isSettled(reading, start - $0.startedAt) }
    reading.isFollowedUp = !open.isEmpty
    if !reading.isFollowedUp {
      log(service.health, answer)
    }
    onReading(reading, lastRequest)
  }

  /// The questions that `status` counts, `nil` when their list cannot be
  /// read.
  private func questions(for status: DaemonStatusSnapshot) -> OpenQuestionList? {
    guard status.decisions > 0 else {
      listed = nil
      return OpenQuestionList()
    }
    let counts = status.profiles.map(QuestionCount.init)
    if let listed, listed.counts == counts {
      return listed.questions
    }
    let questions = Result { try manager.openQuestions() }
    if case .failure(let error) = questions {
      logger.warning(
        "Could not list the questions that wait for an answer",
        metadata: ["error": String(describing: error)]
      )
    }
    listed = (counts, try? questions.get())
    return listed?.questions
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
