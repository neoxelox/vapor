import AppKit
import Synchronization
import Testing
import VaporTestSupport

@testable import Vapor
@testable import VaporCore
@testable import VaporShell

// Activity: when it reads the timeline, and what it shows of
// the answers.

private func event(
  _ message: String, kind: String = "reconcile", profile: String = "home",
  at timestampMs: UInt64 = 1, sequence: UInt64 = 0
) -> TimelineEvent {
  TimelineEvent(
    sequence: sequence, profileId: profile, kind: kind, message: message,
    timestampMs: timestampMs)
}

/// A file that went to the cloud, with its sequence.
private func file(
  _ sequence: UInt64, _ path: String, action: FileChange.Action = .added,
  direction: FileChange.Direction = .up, oldPath: String? = nil, isFolder: Bool = false,
  twin: FileChange.Twin? = nil, profile: String = "home"
) -> TimelineEvent {
  TimelineEvent(
    sequence: sequence, profileId: profile, kind: "file", message: "synced \(path)",
    timestampMs: 1_798_761_600_000 + sequence,
    file: FileChange(
      path: path, oldPath: oldPath, direction: direction, action: action, isFolder: isFolder,
      twin: twin))
}

@MainActor
private func fixture(profiles: [String] = ["home", "work"]) async throws -> AppFixture {
  let app = try AppFixture()
  app.controller.profileList = profiles.map {
    SyncProfile(id: $0, name: $0.capitalized, providerKind: "filesystem")
  }
  await app.readDaemon()
  app.controller.operations = []
  return app
}

extension AppFixture {
  /// One read of the daemon, as the timer of the app asks for, with what
  /// the pane reads after it.
  @MainActor
  fileprivate func readDaemon() async {
    viewModel.healthMonitor.readNow()
    await settle()
    await settleActivity()
  }

  @MainActor
  fileprivate func settleActivity() async {
    await withCheckedContinuation { continuation in
      AppShellViewModel.activityQueue.async { DispatchQueue.main.async { continuation.resume() } }
    }
  }

  fileprivate var timelineReads: Int {
    controller.operations.filter { $0 == "timeline" }.count
  }

  /// The messages on the screen, `nil` while there is no list.
  @MainActor
  fileprivate var messages: [String]? {
    guard case .events(let days, _, _) = viewModel.activityContent else {
      return nil
    }
    return days.flatMap(\.events).map(\.message)
  }

  /// The runs of files on the screen, the newest first.
  @MainActor
  fileprivate var runs: [FileRun] {
    guard case .events(let days, _, _) = viewModel.activityContent else {
      return []
    }
    return days.flatMap(\.items).compactMap { item in
      if case .files(let run) = item { run } else { nil }
    }
  }
}

@MainActor
@Test
func theTimelineIsReadOnlyWhileThePaneIsOnTheScreen() async throws {
  let app = try await fixture()
  await app.readDaemon()
  #expect(app.timelineReads == 0, "no pane, no process")

  app.viewModel.setActivityOnScreen(true)
  await app.settleActivity()
  #expect(app.controller.operations == ["service-status", "status", "timeline"])
  await app.readDaemon()
  #expect(app.timelineReads == 2, "one with each read of the daemon")

  // Another window covers this one.
  app.viewModel.setActivityOnScreen(false)
  await app.readDaemon()
  #expect(app.timelineReads == 2)
  #expect(app.messages == [], "a covered pane keeps its list")

  app.viewModel.setActivityOnScreen(true)
  await app.settleActivity()
  #expect(app.timelineReads == 3)
  app.viewModel.closeActivity()
  await app.readDaemon()
  #expect(app.timelineReads == 3)
  #expect(app.messages == [], "a pane that comes back shows the last list at once")
}

/// A sync of many files gives a message each moment, and a whole answer
/// has every file that the daemon still knows.
@MainActor
@Test
func aReadOfTheTimelineAsksOnlyForWhatCameAfterTheLastOne() async throws {
  let app = try await fixture()
  app.controller.timelineAnswer = TimelineEventList(
    oldestFirst: [file(1, "a.txt")], cursor: "7-1")
  app.viewModel.setActivityOnScreen(true)
  await app.settleActivity()

  app.controller.timelineAnswer = TimelineEventList(
    oldestFirst: [file(2, "b.txt")], cursor: "7-2", continues: true)
  await app.readDaemon()
  #expect(app.messages == ["synced b.txt", "synced a.txt"])

  // The daemon started again, and gives everything that it has.
  app.controller.timelineAnswer = TimelineEventList(
    oldestFirst: [file(1, "c.txt")], cursor: "8-1")
  await app.readDaemon()
  #expect(app.messages == ["synced c.txt"])
  #expect(app.controller.timelineCursors == [nil, "7-1", "7-2"])
}

@MainActor
@Test
func whatChangesDuringAReadIsReadAfterItOneTime() async throws {
  let app = try await fixture()
  app.viewModel.setActivityOnScreen(true)
  app.viewModel.setStatsOnScreen(true, for: .analytics)
  await app.settleActivity()
  await app.settle(AppShellViewModel.statsQueue)
  app.controller.operations = []

  let answered = DispatchSemaphore(value: 0)
  app.controller.onOperation = { _ in
    answered.wait()
    answered.signal()
  }
  let reading = DaemonReading(
    service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true), status: .sample())
  for _ in 0..<5 {
    app.viewModel.readActivity(after: reading)
    app.viewModel.readStats(after: reading)
  }
  answered.signal()
  for _ in 0..<3 {
    await app.settleActivity()
    await app.settle(AppShellViewModel.statsQueue)
  }

  #expect(app.timelineReads == 2)
  #expect(app.controller.operations.count == 4, "\(app.controller.operations)")
}

@MainActor
@Test
func theAppListensToTheNumbersWhileAPlaceShowsThem() async throws {
  let app = try await fixture()
  let names = Mutex<[String]>([])
  app.controller.messages = MessageNames(state: "state", progress: "progress")
  _ = app.holdFollowUps { name in names.withLock { $0.append(name) } }
  await app.readDaemon()
  #expect(names.withLock { $0 } == ["state"], "no place is on the screen")

  app.viewModel.setActivityOnScreen(true, for: .menu)
  app.viewModel.setStatsOnScreen(true, for: .home)
  await app.settle()
  #expect(names.withLock { $0 } == ["state", "progress"], "one time for both")

  app.viewModel.closeActivity(for: .menu)
  app.viewModel.setStatsOnScreen(false, for: .home)
  app.viewModel.setStatsOnScreen(true, for: .home)
  await app.settle()
  #expect(names.withLock { $0 } == ["state", "progress", "progress"])
}

@MainActor
@Test
func theFirstReadOfTheAppReadsTheTimelineForTheMenuBarItem() async throws {
  let app = try AppFixture()
  app.controller.profileList = [
    SyncProfile(id: "home", name: "Home", providerKind: "filesystem")
  ]
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: [file(1, "a.txt")])
  app.viewModel.awaitActivity()
  #expect(app.viewModel.menuWaitsForTheState)
  #expect(app.viewModel.menuWaitsForFiles)

  await app.readDaemon()
  #expect(!app.viewModel.menuWaitsForTheState)
  #expect(app.timelineReads == 1)
  #expect(app.viewModel.menuFiles.count == 1)

  await app.readDaemon()
  #expect(app.timelineReads == 1, "one time, and then only for somebody who looks")

  app.viewModel.menuOpened()
  #expect(!app.viewModel.menuWaitsForFiles)
  #expect(app.viewModel.menuFiles.count == 1, "the last files stand there while it reads")
  app.viewModel.menuClosed()
  #expect(app.viewModel.menuFiles.count == 1)
}

@MainActor
@Test
func theMenuSaysWhatADaemonThatStartsDoes() async throws {
  let app = try AppFixture()
  #expect(app.viewModel.menuWaitsForTheState)
  app.controller.statuses = [.sample(runState: "starting")]

  await app.readDaemon()

  #expect(app.viewModel.state.syncState == .checking)
  #expect(!app.viewModel.menuWaitsForTheState, "it has words for that")
}

@MainActor
@Test
func aMenuWithNoAnswerForItsFilesWaitsForNoneForEver() async throws {
  let app = try await fixture()
  app.controller.failures["timeline"] = RecordingServiceController.Failure()

  app.viewModel.menuOpened()
  #expect(app.viewModel.menuWaitsForFiles)
  await app.settleActivity()

  #expect(!app.viewModel.menuWaitsForFiles)
  #expect(app.viewModel.menuFiles.isEmpty)
}

@MainActor
@Test
func withNoProfileThePaneSaysSoAndReadsNothing() async throws {
  let app = try await fixture(profiles: [])

  app.viewModel.setActivityOnScreen(true)
  await app.readDaemon()

  #expect(app.viewModel.activityContent == .noProfile)
  #expect(app.timelineReads == 0)

  // The user sets the first profile up in a terminal.
  app.controller.profileList = [SyncProfile(id: "home", name: "Home", providerKind: "filesystem")]
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: [event("first scan")])
  try app.writeConfiguration("{}")
  await app.readDaemon()
  #expect(app.messages == ["first scan"])
}

@MainActor
@Test
func anInstallWhoseProfilesCannotBeReadSaysWhyAndNotThatItReads() async throws {
  // A file that does not parse, and a command that gave no answer next
  // to a daemon that works.
  for damaged in ["{", nil] {
    let app = try AppFixture(vaporJSON: damaged)
    app.controller.failures["profiles"] = VaporCLIServiceError.timedOut(
      arguments: ["profiles", "list", "--json"], seconds: 30)
    app.viewModel.setActivityOnScreen(true)
    await app.readDaemon()

    let reason =
      app.viewModel.state.configurationIssueReason
      ?? app.viewModel.localized("profile_switcher_unknown")
    #expect((app.viewModel.state.syncState == .error) == (damaged != nil))
    #expect(app.viewModel.activityContent == .unreadable(reason: reason))
    #expect(app.timelineReads == 0)
  }
}

@MainActor
@Test
func aReadThatRunsIsTheOnlyOneAndItsAnswerIsForAPaneOnTheScreen() async throws {
  let app = try await fixture()
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: [event("scan")])

  // The user leaves the pane and comes back before the answer is there.
  app.viewModel.setActivityOnScreen(true)
  app.viewModel.closeActivity()
  app.viewModel.setActivityOnScreen(true)
  await app.settleActivity()
  #expect(app.timelineReads == 1)
  #expect(app.messages == ["scan"])

  app.viewModel.closeActivity()
  app.viewModel.setActivityOnScreen(true)
  app.viewModel.closeActivity()
  await app.settleActivity()
  #expect(app.timelineReads == 2)
  #expect(app.viewModel.activity.viewers.isEmpty)
  #expect(app.messages == ["scan"])
}

@MainActor
@Test
func ofTheReadsThatFollowEachOtherOnlyTheLastOneAsksForTheTimeline() async throws {
  let app = try await fixture()
  let followUps = app.holdFollowUps()
  app.viewModel.setActivityOnScreen(true)
  await app.settleActivity()

  app.controller.statuses = [.sample(runState: "starting"), .sample()]
  await app.readDaemon()
  #expect(followUps.count == 1)
  #expect(app.timelineReads == 1, "only the one of the pane that opened")

  followUps.runNext()
  await app.settle()
  await app.settleActivity()
  #expect(followUps.count == 0)
  #expect(app.timelineReads == 2)
}

@MainActor
@Test
func anotherProfileShowsItsOwnEventsWithNoOtherRead() async throws {
  let app = try await fixture()
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: [
    event("scan of home"), event("scan of work", profile: "work"),
    event("new settings", kind: "config", profile: "daemon"),
  ])
  app.viewModel.setActivityOnScreen(true)
  await app.settleActivity()
  #expect(app.messages == ["new settings", "scan of home"])

  app.viewModel.selectProfile("work")

  #expect(app.messages == ["new settings", "scan of work"])
  await app.settleActivity()
  #expect(app.timelineReads == 1)
}

@MainActor
@Test
func eachAnswerTakesThePlaceOfTheOneBefore() async throws {
  let app = try await fixture()
  let limit = VaporConstants.Defaults.timelineLimit
  func answer(from first: Int) -> TimelineEventList {
    TimelineEventList(
      oldestFirst: (first..<first + limit).map { event("event \($0)", at: UInt64($0)) })
  }
  app.controller.timelineAnswer = answer(from: 0)
  app.viewModel.setActivityOnScreen(true)
  await app.settleActivity()

  app.controller.timelineAnswer = answer(from: 3)
  await app.readDaemon()

  let messages = try #require(app.messages)
  #expect(messages.count == limit, "the app adds no answer to another")
  #expect(messages.first == "event \(limit + 2)")
  #expect(messages.last == "event 3")

  // The daemon no longer lists the oldest of each profile.
  app.controller.timelineAnswer = TimelineEventList(
    oldestFirst: [event("long")], olderEvents: ["home": 2, "daemon": 1, "work": 5],
    olderFiles: ["home": 4, "work": 9])
  await app.readDaemon()
  guard case .events(_, let leftOut, _) = app.viewModel.activityContent else {
    Issue.record("the pane shows no list")
    return
  }
  #expect(leftOut == .init(events: 3, files: 4))
}

@MainActor
@Test
func anOpenRunStaysOpenWhileFilesJoinItAndItsOldestFallOff() async throws {
  let app = try await fixture()
  let conflict = event(
    "kept both versions", kind: "conflict", at: 1_798_761_600_003, sequence: 3)
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: [
    file(1, "a.txt"), file(2, "b.txt"), conflict, file(4, "c.txt"), file(5, "d.txt"),
  ])
  app.viewModel.setActivityOnScreen(true)
  await app.settleActivity()
  let newest = try #require(app.runs.first)
  app.viewModel.setOpen(newest, true)
  #expect(app.runs.map(app.viewModel.isOpen) == [true, false])

  // Two files join it, and the daemon no longer lists its first one.
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: [
    conflict, file(5, "d.txt"), file(6, "e.txt"), file(7, "f.txt"),
  ])
  await app.readDaemon()
  #expect(app.runs.map(\.fileSequences) == [[5, 6, 7]])
  #expect(app.runs.map(app.viewModel.isOpen) == [true])
  #expect(app.viewModel.activity.openRuns == [[5, 6, 7]])

  app.viewModel.setOpen(try #require(app.runs.first), false)
  #expect(app.runs.map(app.viewModel.isOpen) == [false])
  #expect(app.viewModel.activity.openRuns.isEmpty)

  // The daemon no longer lists any file of a run that was open.
  app.viewModel.setOpen(try #require(app.runs.first), true)
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: [
    file(8, "g.txt"), file(9, "h.txt"),
  ])
  await app.readDaemon()
  #expect(app.runs.map(app.viewModel.isOpen) == [false])
  #expect(app.viewModel.activity.openRuns.isEmpty)
}

@MainActor
@Test
func aRunThatIsOpenInOneProfileOpensNoRunOfAnother() async throws {
  let app = try await fixture()
  // The two profiles sync at the same time, so their entries alternate.
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: [
    file(1, "a.txt"), file(2, "b.txt", profile: "work"), file(3, "c.txt"),
    file(4, "d.txt", profile: "work"),
  ])
  app.viewModel.setActivityOnScreen(true)
  await app.settleActivity()
  app.viewModel.setOpen(try #require(app.runs.first), true)

  app.viewModel.selectProfile("work")
  await app.settleActivity()
  #expect(app.runs.map(\.fileSequences) == [[2, 4]])
  #expect(app.runs.map(app.viewModel.isOpen) == [false])

  app.viewModel.selectProfile("home")
  await app.settleActivity()
  #expect(app.runs.map(app.viewModel.isOpen) == [true])
}

@MainActor
@Test
func anOpenRunOfAnotherProfileKeepsOnlyTheEntriesThatTheDaemonStillLists() async throws {
  let app = try await fixture()
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: [
    file(1, "a.txt"), file(2, "b.txt", profile: "work"), file(3, "c.txt"),
    file(4, "d.txt", profile: "work"),
  ])
  app.viewModel.setActivityOnScreen(true)
  await app.settleActivity()
  app.viewModel.setOpen(try #require(app.runs.first), true)
  app.viewModel.selectProfile("work")
  await app.settleActivity()

  // The daemon no longer lists the first file of the open run of home.
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: [
    file(2, "b.txt", profile: "work"), file(3, "c.txt"), file(4, "d.txt", profile: "work"),
  ])
  await app.readDaemon()
  #expect(app.viewModel.activity.openRuns == [[3]])
}

@MainActor
@Test
func aDaemonThatStartsAgainClosesEveryRun() async throws {
  let app = try await fixture()
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: [
    file(7, "a.txt"), file(8, "b.txt"),
  ])
  app.viewModel.setActivityOnScreen(true)
  await app.settleActivity()
  app.viewModel.setOpen(try #require(app.runs.first), true)

  // The new daemon counts its entries from 1 again, and it already has
  // more than the one before.
  var again = (1...9).map { file($0, "new-\($0).txt") }
  for index in again.indices {
    again[index].timestampMs += 60_000
  }
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: again)
  await app.readDaemon()
  #expect(app.runs.map(\.fileSequences) == [Set(1...9)])
  #expect(app.runs.map(app.viewModel.isOpen) == [false])
  #expect(app.viewModel.activity.openRuns.isEmpty)
}

@MainActor
@Test
func theRowOfARunSaysHowManyFilesWentWhichWayAndWhatTheyDid() async throws {
  let app = try await fixture()
  let english = Locale(identifier: "en")
  func run(_ events: [TimelineEvent], olderFiles: UInt64 = 0) throws -> FileRun {
    let answer = TimelineEventList(oldestFirst: events, olderFiles: ["home": olderFiles])
    let item = try #require(answer.days(of: "home").first?.items.first)
    let run: FileRun? = if case .files(let run) = item { run } else { nil }
    return try #require(run, "no run: \(item)")
  }

  let up = try run([file(1, "a.txt"), file(2, "a.txt", action: .changed), file(3, "b.txt")])
  #expect(app.viewModel.title(of: up, locale: english) == "2 files to the disk")
  #expect(app.viewModel.actions(of: up, locale: english) == "2 added and 1 changed")

  let down = try run([
    file(1, "photos", action: .moved, direction: .down, oldPath: "pictures", isFolder: true),
    file(2, "c.txt", action: .removed, direction: .down),
  ])
  #expect(
    app.viewModel.title(of: down, locale: english) == "1 file and 1 folder to this Mac")
  #expect(app.viewModel.actions(of: down, locale: english) == "1 moved and 1 deleted")

  let both = try run(
    [file(1, "a.txt"), file(2, "a.txt", direction: .down), file(3, "c.txt")], olderFiles: 9)
  #expect(app.viewModel.title(of: both, locale: english) == "At least 2 files both ways")

  // Another file of a name went, and the one with the name is still there.
  let twins = try run([
    file(1, "a.txt"), file(2, "a.txt", action: .removed, twin: .equal),
    file(3, "b.txt", action: .removed, twin: .other),
  ])
  let went = "2 files of the same name moved to Trash on the disk"
  #expect(app.viewModel.actions(of: twins, locale: english) == "1 added and \(went)")
}

@MainActor
@Test
func aReadThatFailsGivesTheReasonAndMarksTheListAsAnOldOne() async throws {
  let app = try await fixture()
  let reason = "daemon not running: try `vapor service start`"
  let failure = VaporCLIServiceError.commandFailed(
    arguments: ["timeline", "--json"], exitCode: 1, standardError: "vapor: \(reason)\n")
  app.controller.timelineAnswer = TimelineEventList(oldestFirst: [event("scan")])

  app.controller.failures["timeline"] = failure
  app.viewModel.setActivityOnScreen(true)
  await app.settleActivity()
  #expect(app.viewModel.activityContent == .unreadable(reason: reason))

  func outdated() -> AppShellViewModel.OutdatedActivity? {
    if case .events(_, _, let outdated) = app.viewModel.activityContent { outdated } else { nil }
  }
  app.controller.failures["timeline"] = nil
  await app.readDaemon()
  #expect(app.messages == ["scan"])
  #expect(outdated() == nil)

  // The app could not read the daemon either.
  app.controller.failures["timeline"] = failure
  app.viewModel.applyFailedReading(failure)
  await app.settleActivity()
  #expect(app.messages == ["scan"])
  #expect(outdated()?.reason == reason)

  app.controller.failures["timeline"] = nil
  await app.readDaemon()
  #expect(outdated() == nil)
}

@MainActor
@Test
func aKindThatThisBuildDoesNotKnowHasItsNameAndAGeneralIcon() throws {
  let app = try AppFixture()
  for kind in VaporConstants.TimelineKind.allCases {
    let known = ActivityKind(kind.rawValue)
    let key = try #require(known.titleKey)
    #expect(
      app.viewModel.localized(key, forKind: nil) != key, "the catalog has no \(key)")
  }

  let unknown = ActivityKind("folder-moved")
  #expect(unknown.titleKey == nil)
  #expect(unknown.icon == .info)
}
