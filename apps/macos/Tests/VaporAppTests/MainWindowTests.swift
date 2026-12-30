import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

private let home = SyncProfile(id: "home", name: "Home", providerKind: "filesystem")
private let work = SyncProfile(id: "work", name: "Work", providerKind: "gdrive")

/// An app that read a daemon with these profiles.
@MainActor
private func app(
  _ profiles: [SyncProfile], states: [ProfileStatusSnapshot] = []
) async throws -> AppFixture {
  let fixture = try AppFixture()
  fixture.controller.profileList = profiles
  fixture.controller.statuses = [.sample(profiles: states)]
  try await fixture.read()
  return fixture
}

extension AppFixture {
  fileprivate func read() async throws {
    viewModel.healthMonitor.readNow()
    await settle()
  }
}

@MainActor
@Test
func theMainWindowOpensWithItsDockIconOnTheProfileOfTheCaller() async throws {
  let fixture = try await app([home, work])
  let runtime = RecordingRuntimeController()
  let viewModel = fixture.viewModel
  viewModel.configureAppRuntimeControllerIfNeeded(runtime)
  viewModel.presentMainWindow = { runtime.operations.append("window") }

  viewModel.openMainWindow(onProfile: "work")

  // A window of an app with no Dock icon would open behind the others.
  #expect(runtime.operations == ["dock:true", "window"])
  #expect(viewModel.selectedProfile == work)
}

@MainActor
@Test
func aWindowThatOpensShowsTheProfileThatNeedsTheUserAndAnOpenOneStays() async throws {
  let fixture = try await app([home, work], states: [.sample(id: "home"), .sample(id: "work")])
  let viewModel = fixture.viewModel
  viewModel.openMainWindow()
  // The window asks for a read when it appears.
  try await fixture.read()
  #expect(viewModel.selectedProfile == home)

  fixture.controller.statuses = [
    .sample(profiles: [.sample(id: "home"), .sample(id: "work", signInRequired: true)])
  ]
  try await fixture.read()
  viewModel.openMainWindow()
  #expect(viewModel.selectedProfile == home, "Open Vapor on an open window only focuses it")

  viewModel.handleMainWindowClosed()
  viewModel.openMainWindow()
  #expect(viewModel.selectedProfile == work)
}

@MainActor
@Test
func aWindowThatOpensWhileTheDaemonStartsFindsTheProfileThatNeedsTheUser() async throws {
  let fixture = try AppFixture()
  let followUps = fixture.holdFollowUps()
  let viewModel = fixture.viewModel
  fixture.controller.profileList = [home, work]
  fixture.controller.statuses = [
    nil,
    .sample(
      runState: "starting",
      profiles: [.sample(id: "home"), .sample(id: "work", runState: "starting")]),
    .sample(profiles: [.sample(id: "home"), .sample(id: "work", signInRequired: true)]),
    .sample(profiles: [.sample(id: "home", signInRequired: true), .sample(id: "work")]),
  ]
  viewModel.openMainWindow()
  try await fixture.read()
  #expect(viewModel.selectedProfile == home, "no daemon answers yet")
  followUps.runNext()
  await fixture.settle()
  #expect(viewModel.selectedProfile == home)
  followUps.runNext()
  await fixture.settle()
  #expect(viewModel.selectedProfile == work)

  try await fixture.read()
  #expect(viewModel.selectedProfile == work, "the daemon is ready, so the window stays")
}

@MainActor
@Test
func theNextStartOfTheAppOpensOnTheProfileThatTheUserSelectedLast() async throws {
  let fixture = try await app([home, work])
  // The daemon makes the directory.
  try VaporPaths.prepareRuntimeDirectories(vaporDirectoryURL: fixture.rootURL)
  let memory = AppMemoryStore(vaporDirectoryURL: fixture.rootURL)

  fixture.viewModel.openMainWindow(onProfile: "work")
  #expect(memory.load().selectedProfile == nil, "only a selection of the user is remembered")
  fixture.viewModel.selectProfile("work")

  func nextStart() async -> AppShellViewModel {
    let next = AppShellViewModel(
      daemonLifecycleManager: DaemonLifecycleManager(launchAgentController: fixture.controller),
      configurationStore: fixture.store)
    next.healthMonitor.readNow()
    await withCheckedContinuation { continuation in
      next.healthMonitor.queue.async { DispatchQueue.main.async { continuation.resume() } }
    }
    next.openMainWindow()
    return next
  }
  #expect(await nextStart().selectedProfile == work)

  fixture.controller.profileList = [home]
  #expect(await nextStart().selectedProfile == home, "the profile is gone")
}

@MainActor
@Test
func theSelectedProfileShowsTheValuesOfTheLastListAndStaysWithoutOne() async throws {
  let fixture = try await app([home, work])
  let viewModel = fixture.viewModel
  viewModel.selectProfile("work")

  // The user renames the profile in a terminal.
  fixture.controller.profileList[1].name = "Office"
  try fixture.writeConfiguration("{}")
  try await fixture.read()
  #expect(viewModel.selectedProfile?.name == "Office")

  fixture.controller.failures["profiles"] = RecordingServiceController.Failure()
  try fixture.writeConfiguration("{ }")
  try await fixture.read()
  #expect(viewModel.selectedProfile?.name == "Office")
}

@MainActor
@Test
func eachProfileOfTheListHasTheStateThatTheAppKnowsForIt() async throws {
  var disabled = SyncProfile(id: "old", name: "Old", providerKind: "filesystem")
  disabled.isEnabled = false
  let fixture = try await app(
    [home, work, disabled], states: [.sample(id: "home", runState: "paused")])
  let viewModel = fixture.viewModel

  #expect(viewModel.state(of: home)?.syncState == .paused)
  #expect(viewModel.state(of: home)?.isPaused == true)
  #expect(viewModel.state(of: work)?.syncState == .checking, "the daemon takes it in a moment")
  #expect(viewModel.state(of: disabled) == nil)

  viewModel.selectProfile("work")
  #expect(viewModel.homeState.syncState == .checking, "the pause is of the other one")
  #expect(!viewModel.homeState.canSync, "there is nothing to pause yet")
  viewModel.selectProfile("home")
  #expect(viewModel.homeState.syncState == .paused)
  #expect(viewModel.homeState.canSync)
  viewModel.selectProfile("old")
  #expect(viewModel.homeState.syncState == .paused, "one that is off counts as paused")

  fixture.controller.healths = [.stoppedExpected]
  try await fixture.read()
  #expect(viewModel.state(of: home)?.syncState == .stopped)
  #expect(viewModel.state(of: work)?.syncState == .stopped)
  #expect(!viewModel.homeState.canSync)

  // A daemon that started with a file that it cannot read.
  fixture.controller.healths = [.running]
  fixture.controller.statuses = [
    .sample(runState: "error", runReason: "vapor.json cannot be read", profiles: [])
  ]
  try await fixture.read()
  #expect(viewModel.state(of: home)?.syncState == .error)
  #expect(!viewModel.homeState.canSync)
  viewModel.selectProfile("old")
  #expect(viewModel.homeState.syncState == .error, "the error is of the whole install")
}

@MainActor
@Test
func anIssueOfTheConfigurationIsNotTheStateOfAProfile() async throws {
  // The app uses the defaults in place of this file. The daemon is not
  // there to say a word about the profile.
  let fixture = try AppFixture(vaporJSON: #"{"useGitignore": "no"}"#)
  fixture.controller.profileList = [home]
  fixture.controller.healths = [.stoppedExpected]
  try await fixture.read()

  #expect(fixture.viewModel.state.syncState == .error)
  #expect(fixture.viewModel.state(of: home)?.syncState == .stopped)
}

@MainActor
@Test
func theSwitcherSaysWhyItHasNoProfile() async throws {
  let fixture = try AppFixture()
  let viewModel = fixture.viewModel
  #expect(viewModel.noProfileText == "Checking")

  fixture.controller.failures["profiles"] = RecordingServiceController.Failure()
  try await fixture.read()
  #expect(viewModel.noProfileText == "Can’t read the profiles")

  fixture.controller.failures = [:]
  try await fixture.read()
  #expect(viewModel.noProfileText == "No profile")
}

@MainActor
@Test
func aWindowThatTheUserOpensAsksForTheFrontOneMoreTime() async throws {
  let fixture = try await app([home])
  let runtime = RecordingRuntimeController()
  let viewModel = fixture.viewModel
  viewModel.configureAppRuntimeControllerIfNeeded(runtime)
  runtime.isInFront = false
  func requests(_ steps: () -> Void) -> Int {
    runtime.operations = []
    steps()
    return runtime.operations.count { $0 == "front" }
  }

  #expect(
    requests {
      viewModel.openMainWindow()
      viewModel.handleMainWindowShown()
      viewModel.handleMainWindowShown()
    } == 1)
  #expect(
    requests {
      viewModel.openMainWindow()
      viewModel.handleMainWindowShown()
    } == 0, "the window was open, so the first request came after it")
  viewModel.handleMainWindowClosed()
  #expect(
    requests {
      viewModel.openMainWindow(byUser: false)
      viewModel.handleMainWindowShown()
    } == 0)
  viewModel.handleMainWindowClosed()
  #expect(
    requests {
      viewModel.openMainWindow()
      viewModel.handleMainWindowClosed()
      viewModel.handleMainWindowShown()
    } == 0)
}

@MainActor
private final class RecordingRuntimeController: AppRuntimeControlling {
  var operations: [String] = []
  var isInFront = true

  func askForFront() {
    operations.append("front")
  }

  func setDockVisible(_ isVisible: Bool) {
    operations.append("dock:\(isVisible)")
  }

  func terminateApplication() {
    operations.append("terminate")
  }

  func endAfterUninstall() {
    operations.append("end-after-uninstall")
  }
}
