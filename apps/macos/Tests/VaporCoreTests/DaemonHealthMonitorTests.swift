import Foundation
import Testing
import VaporTestSupport
import notify

@testable import VaporCore

// The monitor owns only when to read; each read goes to the Rust core
// through the manager. The clock and the delays are injected, so the
// follow-up reads run with no wait.

@Test
func aReadReportsTheServiceAndTheDaemon() {
  let reads = MonitorFixture()

  reads.monitor.readNow()
  reads.drain()

  #expect(reads.readings.map(\.service.health) == [.running])
  #expect(reads.readings.map(\.status) == [.sample()])
  #expect(reads.controller.operations == ["service-status", "status"])
}

@Test
func aReadSaysThatMacOSBlocksTheLoginItemOnlyWithTheSettingOn() throws {
  let reads = MonitorFixture()
  reads.loginItem.registrationOutcome = .requiresApproval
  try reads.manager.setAutoLaunchEnabled(true)

  // Each change is one that the app did not make: in System Settings,
  // and in a terminal.
  let changes: [(LoginItemRegistrationOutcome, Bool?, Bool)] = [
    (.requiresApproval, true, true),
    (.registered, true, false),
    (.requiresApproval, true, true),
    (.requiresApproval, false, false),
    (.requiresApproval, nil, false),
  ]
  for (outcome, setting, isBlocked) in changes {
    reads.loginItem.registrationOutcome = outcome
    reads.controller.autoLaunchEnabled = setting
    reads.monitor.readNow()
    reads.drain()
    #expect(
      reads.readings.last?.loginItemIsBlocked == isBlocked,
      "\(outcome), \(String(describing: setting))")
  }
}

@Test
func aDaemonThatDoesNotRunIsNotAskedForItsStatus() {
  let reads = MonitorFixture()

  for health in [ServiceHealthOutcome.stoppedExpected, .notInstalled, .crashLoopPaused] {
    reads.controller.operations = []
    reads.controller.healths = [health]
    reads.monitor.readNow()
    reads.drain()

    #expect(reads.readings.last == reading(health, nil))
    #expect(reads.controller.operations == ["service-status"], "and no read follows")
  }
}

@Test
func aDaemonThatStartsIsReadAgainUntilItHasArrived() {
  let reads = MonitorFixture()
  // launchd has the job and no process yet, then a process that does
  // not answer, then a daemon that checks its folders.
  reads.controller.healths = [.restartDeferred(0), .running]
  reads.controller.statuses = [nil, .sample(runState: "starting"), .sample()]

  reads.monitor.readNow()
  reads.drain()

  #expect(
    reads.readings == [
      reading(.restartDeferred(0), nil, isFollowedUp: true),
      reading(.running, nil, isFollowedUp: true),
      reading(.running, .sample(runState: "starting"), isFollowedUp: true),
      reading(.running, .sample()),
    ])
  #expect(reads.delays == [1, 2, 4])
}

@Test
func theFollowUpReadsEndAtTheirCount() {
  let reads = MonitorFixture()
  reads.controller.statuses = [nil]

  reads.monitor.readNow()
  reads.drain()

  #expect(reads.readings.count == 1 + VaporConstants.Daemon.followUpReadsMax)
  #expect(
    reads.readings.map(\.isFollowedUp) == [true, true, true, true, true, false],
    "only the last one shows a daemon that does not answer as it is")
  #expect(reads.delays == [1, 2, 4, 8, 8])
  #expect(reads.delays.reduce(0, +) == VaporConstants.Daemon.effectWaitSeconds)
}

@Test
func theFollowUpReadsEndAtTheirTimeWhenEachReadIsSlow() {
  let reads = MonitorFixture()
  reads.controller.statuses = [nil]
  // A daemon that hangs holds each read until the CLI gives up.
  reads.controller.onOperation = { if $0 == "status" { reads.now += 6 } }

  reads.monitor.readNow()
  reads.drain()

  #expect(reads.delays == [1, 2, 4])
  #expect(reads.readings.last?.isFollowedUp == false)
}

@Test
func aRequestSaysItselfWhenItsEffectShows() {
  let reads = MonitorFixture()

  reads.monitor.readNow(until: { _, waited in waited >= 3 })
  reads.drain()

  #expect(reads.readings.map(\.isFollowedUp) == [true, true, false])
}

@Test
func aNewRequestLeavesTheReadsOfTheOneBefore() {
  let reads = MonitorFixture()

  // The first request waits for its second read when the next one comes,
  // which has nothing to wait for.
  reads.monitor.readNow(until: { _, waited in waited >= 3 })
  reads.queue.sync {}
  reads.monitor.readNow()
  reads.drain()

  #expect(reads.readings.map(\.isFollowedUp) == [true, true, true, false])
  #expect(reads.delays == [1, 2])
}

@Test
func manyRequestsShareTheFollowUpsOfOne() {
  let reads = MonitorFixture()

  // Three actions, and the daemon shows the effect of none.
  let actions: [TimeInterval] = [0, 4, 8]
  for action in actions {
    reads.drain(until: action)
    reads.monitor.readNow { _, waited in
      reads.servedAt[action, default: []].append(action + waited)
      return false
    }
    reads.queue.sync {}
  }
  reads.drain()

  let followUps = reads.times.filter { !actions.contains($0) }
  for start in followUps {
    let window = start..<start + VaporConstants.Daemon.followUpWindowSeconds
    let inWindow = followUps.filter { window.contains($0) }
    #expect(inWindow.count <= VaporConstants.Daemon.followUpReadsMax, "of \(followUps)")
  }
  for action in actions {
    let time = action..<action + VaporConstants.Daemon.effectWaitSeconds
    let inTime = reads.times.filter { time.contains($0) }
    #expect(
      reads.servedAt[action] == inTime, "each read serves every request whose time is not over")
  }
}

@Test
func aRequestStaysOpenForItsWholeTimeWhileOthersComeAndGo() throws {
  let reads = MonitorFixture()

  reads.monitor.readNow(until: { _, _ in false })
  for action: TimeInterval in [4, 8] {
    reads.drain(until: action)
    reads.monitor.readNow(until: { _, waited in waited >= 1 })
  }
  reads.drain()

  let ends = zip(reads.readings, reads.times).filter { !$0.0.isFollowedUp }.map(\.1)
  #expect(ends.count == 1)
  let end = try #require(ends.first)
  #expect(end == reads.times.last)
  #expect(end >= VaporConstants.Daemon.effectWaitSeconds)
}

@Test
func aFailedReadSaysWhetherAnotherOneFollows() {
  let reads = MonitorFixture()
  reads.controller.failure = RecordingServiceController.Failure()

  reads.monitor.readNow()
  reads.drain()

  #expect(reads.readings.isEmpty)
  let followUps = VaporConstants.Daemon.followUpReadsMax
  #expect(reads.failures == Array(repeating: true, count: followUps) + [false])
  #expect(reads.controller.operations.count == 1 + followUps)
}

@Test
func theTimerReadsWithNoRequest() async {
  let controller = RecordingServiceController()
  controller.messages = MonitorFixture.messages
  let queue = DispatchQueue(label: "test.daemon-health.timer")
  let (readings, continuation) = AsyncStream.makeStream(of: DaemonReading.self)
  let monitor = DaemonHealthMonitor(
    manager: DaemonLifecycleManager(launchAgentController: controller),
    interval: 0.001,
    queue: queue,
    clock: { 0 },
    schedule: { _, _ in },
    listen: { _, _ in nil },
    onReading: { reading, _ in continuation.yield(reading) },
    onFailure: { _, _ in }
  )

  monitor.start()
  // Two of them: each read sets the timer again.
  var read: [DaemonReading] = []
  for await reading in readings.prefix(2) {
    read.append(reading)
  }
  monitor.stop()

  #expect(read == [reading(.running, .sample()), reading(.running, .sample())])
}

@Test
func theQuestionsAreListedOnlyWhenTheStatusOfThemChanges() {
  let reads = MonitorFixture()
  let question = OpenQuestion(
    profileId: "home", kind: "conflict", scope: "path", text: "Which one stays?")
  reads.controller.questions = [question]
  func operations(_ profiles: [ProfileStatusSnapshot]) -> [String] {
    reads.controller.statuses = [.sample(profiles: profiles)]
    reads.controller.operations = []
    reads.monitor.readNow()
    reads.drain()
    return reads.controller.operations
  }
  let twoProcesses = ["service-status", "status"]

  #expect(operations([.sample(id: "home")]) == twoProcesses, "no question, no list")
  #expect(reads.readings.last?.questions == OpenQuestionList())

  #expect(operations([.sample(id: "home", decisions: 1)]) == twoProcesses + ["questions"])
  #expect(reads.readings.last?.questions == OpenQuestionList(questions: [question]))
  // A question can wait for days.
  #expect(operations([.sample(id: "home", queued: 3, decisions: 1)]) == twoProcesses)
  #expect(reads.readings.last?.questions?.questions == [question], "the last answer stands")

  #expect(operations([.sample(id: "home", decisions: 2)]).last == "questions")
  // One question goes and another comes, or one gets other words: the
  // number stays, and the revision moves.
  let rewritten = OpenQuestion(
    profileId: "home", kind: "conflict", scope: "path", text: "Which one stays now?")
  reads.controller.questions = [rewritten]
  let moved = [ProfileStatusSnapshot.sample(id: "home", decisions: 2, decisionsRevision: 9)]
  #expect(operations(moved).last == "questions")
  #expect(reads.readings.last?.questions?.questions == [rewritten])
  #expect(operations(moved) == twoProcesses)
  #expect(
    operations([.sample(id: "home", decisions: 1), .sample(id: "work", decisions: 1)]).last
      == "questions", "the same number, in other profiles")
  // The reason of a hold names its question.
  for reason in ["decision #7", "decision #8"] {
    let held = [
      ProfileStatusSnapshot.sample(runState: "error", runReason: reason, decisions: 1)
    ]
    #expect(operations(held).last == "questions")
    #expect(operations(held) == twoProcesses)
  }

  // A list that cannot be read is not tried at each read either.
  reads.controller.failures["questions"] = RecordingServiceController.Failure()
  #expect(operations([.sample(id: "home", decisions: 1)]).last == "questions")
  #expect(reads.readings.last?.questions == nil)
  #expect(operations([.sample(id: "home", decisions: 1)]) == twoProcesses)
  reads.monitor.forgetQuestions()
  #expect(operations([.sample(id: "home", decisions: 1)]).last == "questions")
}

@Test
func somebodyWhoLooksGetsTheQuestionsAsTheyAreNow() {
  let reads = MonitorFixture()
  reads.controller.statuses = [.sample(profiles: [.sample(decisions: 1)])]
  reads.monitor.readNow()
  reads.drain()

  reads.controller.operations = []
  reads.monitor.refresh()
  reads.queue.sync {}
  reads.drain()

  #expect(reads.controller.operations == ["service-status", "status", "questions"])
}

@Test
func somebodyWhoLooksDoesNotEndTheReadsOfAnAction() {
  let reads = MonitorFixture()
  reads.controller.statuses = [nil, nil, .sample()]

  // The daemon starts, and the user opens the menu before it answers.
  reads.monitor.readNow()
  reads.queue.sync {}
  reads.monitor.refresh()
  reads.queue.sync {}
  #expect(
    reads.readings.map(\.isFollowedUp) == [true, true],
    "a daemon that still gets its time is not stopped")
  reads.drain()

  #expect(reads.readings.last == reading(.running, .sample()))
  #expect(reads.delays == [1])
}

@Test
func aStoppedMonitorReadsNothingMore() {
  let reads = MonitorFixture()
  reads.controller.statuses = [nil]

  reads.monitor.start()
  reads.monitor.readNow()
  reads.queue.sync {}
  let before = reads.controller.operations
  reads.monitor.stop()
  reads.monitor.readNow()
  reads.drain()

  #expect(!before.isEmpty)
  #expect(reads.controller.operations == before)
}

@Test
func aPausedMonitorReadsNothingAndReadsAtOnceWhenItGoesOn() {
  let reads = MonitorFixture()

  reads.monitor.pause()
  reads.monitor.readNow()
  reads.monitor.refresh()
  reads.drain()
  // A read runs the CLI, and the CLI can make the runtime directory
  // that `vapor uninstall` removes.
  #expect(reads.controller.operations.isEmpty)
  #expect(reads.readings.isEmpty)

  reads.monitor.resume()
  reads.drain()
  #expect(reads.controller.operations == ["service-status", "status"])
  #expect(reads.readings.count == 1)
}

// The daemon says that something changed.

@Test
func aMessageReadsTheStatusAlone() {
  let reads = MonitorFixture()
  reads.monitor.readNow()
  reads.drain()
  reads.controller.operations = []
  reads.controller.statuses = [.sample(runState: "paused")]

  reads.send("state")
  reads.drain()

  #expect(reads.controller.operations == ["status"], "one process")
  // The setting that the last whole read found can be another one by now.
  var expected = reading(.running, .sample(runState: "paused"))
  expected.service.autoLaunchEnabled = nil
  expected.isForAMessage = true
  #expect(reads.readings.last == expected)
}

/// The action that somebody waits for gives a message too, and the read of
/// that message is on the queue first.
@Test
func aMessageDoesNotTakeThePlaceOfARequestThatComes() {
  let reads = MonitorFixture()
  reads.monitor.readNow()
  reads.drain()
  reads.controller.operations = []
  let count = reads.readings.count

  let isBusy = DispatchSemaphore(value: 0)
  reads.queue.async { isBusy.wait() }
  reads.send("state")
  reads.monitor.readNow(until: { _, waited in waited >= 1 })
  isBusy.signal()
  reads.drain()

  #expect(
    reads.readings.dropFirst(count).map(\.isFollowedUp) == [true, false],
    "no read says that it is the last one before the effect shows")
  #expect(reads.controller.operations.first == "service-status")
}

@Test
func aMessageReadsTheServiceTooWhenThatReadIsOld() {
  let reads = MonitorFixture()
  reads.monitor.readNow()
  reads.drain()
  for (time, operations) in [
    (MonitorFixture.interval - 1, ["status"]),
    (MonitorFixture.interval, ["service-status", "status"]),
    (MonitorFixture.interval + 1, ["status"]),
  ] {
    reads.controller.operations = []
    reads.drain(until: time)
    reads.send("state")
    reads.drain()
    #expect(reads.controller.operations == operations, "at \(time)")
    // Messages that never end take no read of the timer away.
    #expect(reads.readings.last?.isForAMessage == (operations.count == 1), "at \(time)")
  }
}

@Test
func aMessageOfADaemonThatStartsOrEndsIsFollowedUntilItHasArrived() {
  let reads = MonitorFixture()
  reads.monitor.readNow()
  reads.drain()

  // The last message of the daemon, and its job takes a moment to end.
  reads.controller.statuses = [nil]
  reads.controller.healths = [.running, .stoppedExpected]
  reads.send("state")
  reads.drain()
  #expect(reads.readings.last?.service.health == .stoppedExpected)
  #expect(reads.readings.last?.isFollowedUp == false)
  let count = reads.readings.count

  // A terminal starts it again.
  reads.controller.healths = [.running]
  reads.controller.statuses = [.sample(runState: "starting"), .sample()]
  reads.send("state")
  reads.drain()
  #expect(reads.readings.last?.status == .sample())
  #expect(reads.readings.last?.isFollowedUp == false)
  #expect(
    reads.readings.dropFirst(count).map(\.isForAMessage) == [true, true],
    "also the read that follows")

  // An action of the user next to a message is no read for the message.
  reads.controller.statuses = [nil, .sample()]
  reads.send("state")
  reads.queue.sync {}
  reads.monitor.readNow()
  reads.drain()
  #expect(reads.readings.last?.isForAMessage == false)
}

@Test
func manyMessagesDuringAReadGiveOneMoreRead() {
  let reads = MonitorFixture()
  reads.monitor.readNow()
  reads.drain()
  reads.controller.operations = []
  reads.controller.onOperation = { _ in
    reads.controller.onOperation = { _ in }
    for _ in 0..<20 {
      reads.send("state")
    }
  }

  reads.send("state")
  reads.drain()

  #expect(reads.controller.operations == ["status", "status"])
}

@Test
func theAppHearsOfTheNumbersOnlyWhileSomebodySeesThem() {
  let reads = MonitorFixture()
  reads.monitor.readNow()
  reads.drain()
  reads.controller.operations = []

  reads.send("progress")
  reads.drain()
  #expect(reads.controller.operations.isEmpty, "no window, no process")

  reads.monitor.setShowsProgress(true)
  reads.drain()
  #expect(reads.controller.operations == ["status"], "what changed before it listened")
  reads.send("progress")
  reads.drain()
  #expect(reads.controller.operations == ["status", "status"])

  reads.monitor.setShowsProgress(false)
  reads.drain()
  reads.send("progress")
  reads.drain()
  #expect(reads.controller.operations.count == 2)
}

@Test
func aMonitorThatRestsOrEndedReadsForNoMessage() {
  let reads = MonitorFixture()
  reads.monitor.readNow()
  reads.drain()
  reads.controller.operations = []

  reads.monitor.pause()
  reads.send("state")
  reads.drain()
  #expect(reads.controller.operations.isEmpty)

  reads.monitor.resume()
  reads.drain()
  reads.monitor.stop()
  reads.controller.operations = []
  reads.send("state")
  reads.drain()
  #expect(reads.controller.operations.isEmpty)
  #expect(reads.names.isEmpty, "nobody listens any more")
}

/// The CLI of this Mac names no message for a host that sends none.
@Test
func theAppListensToTheNamesOfTheLastRead() {
  let reads = MonitorFixture()
  #expect(reads.names.isEmpty)
  reads.monitor.readNow()
  reads.drain()
  #expect(reads.names == ["state"])

  reads.controller.messages = MessageNames(state: "other", progress: "progress")
  reads.monitor.readNow()
  reads.drain()
  #expect(reads.names == ["other"])

  reads.controller.messages = nil
  reads.monitor.readNow()
  reads.drain()
  #expect(reads.names.isEmpty)
}

@Test
func aMessageOfMacOSReachesTheListenerUntilItGoes() async throws {
  let name = "user.uid.\(geteuid()).sh.arn.vapor.test.\(UUID().uuidString)"
  let (messages, continuation) = AsyncStream.makeStream(of: Void.self)
  var listener = MessageListener(name: name) { continuation.yield() }
  #expect(listener != nil)

  #expect(notify_post(name) == NOTIFY_STATUS_OK)
  var iterator = messages.makeAsyncIterator()
  await iterator.next()

  listener = nil
  #expect(notify_post(name) == NOTIFY_STATUS_OK, "nobody hears it, and that is no error")
}

private func reading(
  _ health: ServiceHealthOutcome, _ status: DaemonStatusSnapshot?, isFollowedUp: Bool = false
) -> DaemonReading {
  DaemonReading(
    service: ServiceStatusSnapshot(
      health: health, autoLaunchEnabled: true, messages: MonitorFixture.messages),
    status: status,
    isFollowedUp: isFollowedUp)
}

/// A monitor whose delays are steps of a clock that the test owns. The
/// queue of the monitor guards everything in it.
private final class MonitorFixture: @unchecked Sendable {
  static let interval: TimeInterval = 3_600
  static let messages = MessageNames(state: "state", progress: "progress")

  /// What a listener of the monitor is, until it goes.
  private final class Listener {
    let name: String
    let heard: @Sendable () -> Void

    init(name: String, heard: @escaping @Sendable () -> Void) {
      self.name = name
      self.heard = heard
    }
  }

  private struct WeakListener {
    weak var listener: Listener?
  }

  let controller = RecordingServiceController()
  let loginItem = RecordingLoginItemController()
  let queue = DispatchQueue(label: "test.daemon-health")
  private let lock = NSLock()
  private var listeners: [WeakListener] = []
  var now: TimeInterval = 0
  private(set) var delays: [TimeInterval] = []
  private(set) var readings: [DaemonReading] = []
  /// When each of the readings came.
  private(set) var times: [TimeInterval] = []
  /// When the requests of a test got a reading, by the time of each.
  var servedAt: [TimeInterval: [TimeInterval]] = [:]
  /// Whether another read followed, for each read that failed.
  private(set) var failures: [Bool] = []
  private var waiting: [(due: TimeInterval, read: @Sendable () -> Void)] = []

  private(set) lazy var manager = DaemonLifecycleManager(
    launchAgentController: controller, loginItemController: loginItem)
  private(set) lazy var monitor = DaemonHealthMonitor(
    manager: manager,
    interval: MonitorFixture.interval,
    queue: queue,
    clock: { [unowned self] in now },
    schedule: { [unowned self] delay, work in
      delays.append(delay)
      waiting.append((now + delay, work))
    },
    listen: { [unowned self] name, heard in
      let listener = Listener(name: name, heard: heard)
      lock.withLock { listeners.append(WeakListener(listener: listener)) }
      return listener
    },
    onReading: { [unowned self] reading, _ in
      readings.append(reading)
      times.append(now)
    },
    onFailure: { [unowned self] _, isFollowedUp in failures.append(isFollowedUp) }
  )

  init() {
    controller.messages = Self.messages
  }

  private func current() -> [Listener] {
    lock.lock()
    defer { lock.unlock() }
    return listeners.compactMap { $0.listener }
  }

  /// The names that the monitor listens to.
  var names: [String] {
    queue.sync {}
    return current().map { $0.name }
  }

  /// A message of the daemon, on the thread of the caller.
  func send(_ name: String) {
    for listener in current() where listener.name == name {
      listener.heard()
    }
  }

  /// Runs what is on the queue, and each read that waits for its delay,
  /// up to a time of the clock.
  func drain(until end: TimeInterval = .infinity) {
    // A message puts its read on the queue from there.
    for _ in 0..<3 {
      drainOnce(until: end)
    }
  }

  private func drainOnce(until end: TimeInterval) {
    queue.sync {
      while let next = waiting.indices.min(by: { waiting[$0].due < waiting[$1].due }),
        waiting[next].due <= end
      {
        let (due, read) = waiting.remove(at: next)
        now = max(now, due)
        read()
      }
      now = end.isFinite ? max(now, end) : now
    }
  }
}
