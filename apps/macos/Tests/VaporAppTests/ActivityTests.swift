import AppKit
import Testing
import VaporTestSupport

@testable import Vapor
@testable import VaporCore
@testable import VaporShell

// The Activity pane: when it reads the timeline, and what it shows of
// the answers.

private func event(
  _ message: String, kind: String = "reconcile", profile: String = "home",
  at timestampMs: UInt64 = 1
) -> TimelineEvent {
  TimelineEvent(profileId: profile, kind: kind, message: message, timestampMs: timestampMs)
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
  #expect(app.viewModel.activityContent == .reading, "a closed pane keeps nothing")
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
  #expect(app.viewModel.activity == ActivityPane())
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

  // Too long for one answer, so the daemon leaves the oldest out.
  app.controller.timelineAnswer = TimelineEventList(
    oldestFirst: [event("long")], isTruncated: true)
  await app.readDaemon()
  guard case .events(_, let olderAreLeftOut, _) = app.viewModel.activityContent else {
    Issue.record("the pane shows no list")
    return
  }
  #expect(olderAreLeftOut)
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
func aKindThatThisBuildDoesNotKnowHasItsNameAndAGeneralSymbol() throws {
  let app = try AppFixture()
  for kind in VaporConstants.TimelineKind.allCases {
    let known = ActivityKind(kind.rawValue)
    let key = try #require(known.titleKey)
    #expect(app.viewModel.localized(key) != key, "the catalog has no \(key)")
    #expect(NSImage(systemSymbolName: known.symbolName, accessibilityDescription: nil) != nil)
  }

  let unknown = ActivityKind("folder-moved")
  #expect(unknown.titleKey == nil)
  #expect(NSImage(systemSymbolName: unknown.symbolName, accessibilityDescription: nil) != nil)
}
