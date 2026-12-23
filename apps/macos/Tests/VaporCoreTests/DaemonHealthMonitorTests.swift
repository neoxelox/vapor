import Foundation
import Testing
import VaporTestSupport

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
  let queue = DispatchQueue(label: "test.daemon-health.timer")
  let (readings, continuation) = AsyncStream.makeStream(of: DaemonReading.self)
  let monitor = DaemonHealthMonitor(
    manager: DaemonLifecycleManager(launchAgentController: controller),
    interval: 0.001,
    queue: queue,
    clock: { 0 },
    schedule: { _, _ in },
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

private func reading(
  _ health: ServiceHealthOutcome, _ status: DaemonStatusSnapshot?, isFollowedUp: Bool = false
) -> DaemonReading {
  DaemonReading(
    service: ServiceStatusSnapshot(health: health, autoLaunchEnabled: true), status: status,
    isFollowedUp: isFollowedUp)
}

/// A monitor whose delays are steps of a clock that the test owns. The
/// queue of the monitor guards everything in it.
private final class MonitorFixture: @unchecked Sendable {
  let controller = RecordingServiceController()
  let loginItem = RecordingLoginItemController()
  let queue = DispatchQueue(label: "test.daemon-health")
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
    interval: 3_600,
    queue: queue,
    clock: { [unowned self] in now },
    schedule: { [unowned self] delay, work in
      delays.append(delay)
      waiting.append((now + delay, work))
    },
    onReading: { [unowned self] reading, _ in
      readings.append(reading)
      times.append(now)
    },
    onFailure: { [unowned self] _, isFollowedUp in failures.append(isFollowedUp) }
  )

  /// Runs what is on the queue, and each read that waits for its delay,
  /// up to a time of the clock.
  func drain(until end: TimeInterval = .infinity) {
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
