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
  #expect(reads.delays.reduce(0, +) <= VaporConstants.Daemon.followUpWindowSeconds)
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

  reads.monitor.readNow(until: { _, readsBefore in readsBefore == 2 })
  reads.drain()

  #expect(reads.readings.map(\.isFollowedUp) == [true, true, false])
}

@Test
func aNewRequestTakesThePlaceOfTheOneBefore() {
  let reads = MonitorFixture()
  reads.controller.statuses = [nil, .sample()]

  // The first request waits for its second read when the next one comes.
  reads.monitor.readNow()
  reads.queue.sync {}
  reads.monitor.readNow()
  reads.drain()

  #expect(reads.readings.map(\.isFollowedUp) == [true, false])
}

@Test
func aFailedReadIsReportedOnceAfterTheLastTry() {
  let reads = MonitorFixture()
  reads.controller.failure = RecordingServiceController.Failure()

  reads.monitor.readNow()
  reads.drain()

  #expect(reads.readings.isEmpty)
  #expect(reads.failures == 1)
  #expect(reads.controller.operations.count == 1 + VaporConstants.Daemon.followUpReadsMax)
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
    onReading: { continuation.yield($0) },
    onFailure: { _ in }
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
  let queue = DispatchQueue(label: "test.daemon-health")
  var now: TimeInterval = 0
  private(set) var delays: [TimeInterval] = []
  private(set) var readings: [DaemonReading] = []
  private(set) var failures = 0
  private var waiting: [(TimeInterval, @Sendable () -> Void)] = []

  private(set) lazy var monitor = DaemonHealthMonitor(
    manager: DaemonLifecycleManager(launchAgentController: controller),
    interval: 3_600,
    queue: queue,
    clock: { [unowned self] in now },
    schedule: { [unowned self] delay, work in
      delays.append(delay)
      waiting.append((delay, work))
    },
    onReading: { [unowned self] in readings.append($0) },
    onFailure: { [unowned self] _ in failures += 1 }
  )

  /// Runs what is on the queue, and each read that waits for its delay.
  func drain() {
    queue.sync {
      while !waiting.isEmpty {
        let (delay, work) = waiting.removeFirst()
        now += delay
        work()
      }
    }
  }
}
