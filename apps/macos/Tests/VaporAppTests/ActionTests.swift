import Combine
import Foundation
import Testing
import VaporTestSupport

@testable import Vapor
@testable import VaporCore
@testable import VaporShell

// What the app shows between a click and the next health tick: the read
// that follows every action, and the reason when an action failed.

@MainActor
@Test
func theFirstAnswerOfTheDaemonReplacesChecking() async throws {
  let app = try AppFixture()
  app.controller.statuses = [.sample(provider: "gdrive", queued: 2)]
  #expect(app.viewModel.state.syncState == .checking)
  #expect(app.viewModel.statusLine == "Checking")

  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()

  #expect(app.controller.operations == ["bootstrap", "service-status", "status"])
  #expect(app.viewModel.state.syncState == .syncing)
  #expect(app.viewModel.statusLine == "Syncing 2 items")
}

@MainActor
@Test
func theStartOfTheAppOpensNoWindowAndDoesNotComeToTheFront() async throws {
  let app = try AppFixture()
  let runtime = RecordingRuntime()
  var windowsShown = 0
  app.viewModel.presentMainWindow = { windowsShown += 1 }
  app.viewModel.configureAppRuntimeControllerIfNeeded(runtime)

  // A daemon that asks for a sign-in gives no reason to either.
  app.controller.statuses = [
    .sample(signInRequired: [SignInRequest(providerKind: "gdrive", profileId: "default")])
  ]
  app.viewModel.prepareMenubarOnlyStartupSurface()
  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()

  // A Dock icon that shows is what brings the app to the front.
  #expect(runtime.dockVisible == [false])
  #expect(windowsShown == 0)
}

@MainActor
private final class RecordingRuntime: AppRuntimeControlling {
  var dockVisible: [Bool] = []

  func setDockVisible(_ isVisible: Bool) {
    dockVisible.append(isVisible)
  }

  let isInFront = true

  func askForFront() {}

  func terminateApplication() {}

  func endAfterUninstall() {}
}

@MainActor
@Test
func theDaemonIsReadAfterEveryAction() async throws {
  typealias Action = (
    operation: String, runState: String, start: @MainActor (AppShellViewModel) -> Void
  )
  let actions: [Action] = [
    ("reconcile", "running", { $0.syncNow() }),
    ("pause(all)", "running", { $0.pauseSync() }),
    ("pause(default)", "running", { $0.pauseSync(profile: "default") }),
    ("resume(all)", "paused", { $0.resumeSync() }),
    ("resume(default)", "paused", { $0.resumeSync(profile: "default") }),
    ("restart", "running", { $0.restartDaemon() }),
    ("uninstall", "running", { $0.toggleAutoLaunch() }),
  ]
  for action in actions {
    for failure in [nil, RecordingServiceController.Failure()] {
      let app = try AppFixture()
      app.controller.statuses = [.sample(runState: action.runState)]
      app.viewModel.apply(
        DaemonReading(
          service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
          status: .sample()))
      app.controller.failures[action.operation] = failure

      action.start(app.viewModel)
      await app.settle()

      #expect(
        app.controller.operations.prefix(3) == [action.operation, "service-status", "status"])
      #expect((app.viewModel.state.actionFailure != nil) == (failure != nil))
    }
  }
}

@MainActor
@Test
func aSyncByHandRunsUntilTheDaemonEndedItsScan() async throws {
  let app = try AppFixture()
  let followUps = app.holdFollowUps()
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample()))
  #expect(!app.viewModel.homeAsksForSync, "a read by itself is nobody's request")

  app.viewModel.syncNow()
  #expect(app.viewModel.homeAsksForSync)
  await app.settle()
  await app.settle(followUps.queue)
  #expect(app.viewModel.homeAsksForSync, "the first read comes too early to see the scan")

  app.controller.failures["reconcile"] = RecordingServiceController.Failure()
  app.viewModel.syncNow()
  await app.settle()
  #expect(!app.viewModel.homeAsksForSync, "a command that failed asked for nothing")
}

/// Home shows one profile, and its button waits for the sync of that one.
@MainActor
@Test
func aSyncByHandOfOneProfileLeavesTheButtonOfAnotherOneOn() async throws {
  let app = try AppFixture()
  let followUps = app.holdFollowUps()
  app.controller.profileList = ["home", "work"].map {
    SyncProfile(id: $0, name: $0, providerKind: "filesystem")
  }
  app.controller.statuses = [
    .sample(
      reconcileState: VaporConstants.ReconcileState.running,
      profiles: [
        .sample(id: "home", reconcileState: VaporConstants.ReconcileState.running),
        .sample(id: "work"),
      ])
  ]
  app.viewModel.healthMonitor.readNow()
  await app.settle(followUps.queue)
  app.viewModel.selectProfile("home")

  app.viewModel.syncHome()
  #expect(app.viewModel.homeAsksForSync)
  #expect(app.viewModel.homeState.scanIsRunning)

  app.viewModel.selectProfile("work")
  #expect(!app.viewModel.homeAsksForSync)
  #expect(!app.viewModel.homeState.scanIsRunning)
  app.viewModel.syncNow()
  #expect(app.viewModel.homeAsksForSync, "a sync of all is one of this profile too")
}

@MainActor
@Test
func theBackgroundServiceOffAndOnShowsEachStateAtOnce() async throws {
  let app = try AppFixture()
  // With no profile, there is nothing to stop.
  app.controller.profileList = [SyncProfile(id: "home", name: "Home", providerKind: "gdrive")]

  app.controller.healths = [.notInstalled]
  app.viewModel.toggleAutoLaunch()
  await app.settle()
  #expect(app.viewModel.state.syncState == .stopped)
  #expect(!app.viewModel.state.autoLaunchEnabled)
  #expect(
    app.viewModel.statusReason == "Sync runs only while Start at Login is on.")

  app.controller.healths = [.running]
  app.viewModel.toggleAutoLaunch()
  await app.settle()
  #expect(app.viewModel.state.syncState == .idle)
  #expect(app.viewModel.state.autoLaunchEnabled)
}

@MainActor
@Test
func aClickOnACloudFolderOpensItsPageOrSaysWhyNot() async throws {
  let app = try AppFixture()
  let work = SyncProfile(id: "work", name: "Work", providerKind: "gdrive", cloudRoot: "/Work")
  app.controller.profileList = [work]
  var opened: [String] = []
  let open: @MainActor (URL) -> Void = { opened.append($0.absoluteString) }

  app.viewModel.openInBrowser(work, open)
  app.viewModel.openInBrowser(work, open)
  await app.settle(AppShellViewModel.linkQueue)
  #expect(opened == ["https://cloud.test/work"], "a second click opens nothing more")
  app.viewModel.openInBrowser(work, open)
  await app.settle(AppShellViewModel.linkQueue)
  #expect(opened.count == 2, "the next one does")
  opened.removeLast()
  #expect(app.viewModel.state.actionFailure == nil)

  app.controller.failures["link(work)"] = VaporCLIServiceError.refused(
    arguments: [], code: "profile-no-link", reason: "Vapor did not reach the folder yet")
  app.viewModel.openInBrowser(work, open)
  await app.settle(AppShellViewModel.linkQueue)
  #expect(opened.count == 1)
  #expect(
    app.viewModel.state.actionFailure
      == ActionFailure(
        action: .openInBrowser, profileId: "work",
        reason: app.viewModel.localized("failure_reason_no_link")))
}

@MainActor
@Test
func aReadThatStartedBeforeAToggleDoesNotPutItBack() async throws {
  let app = try AppFixture()
  let before = DaemonReading(
    service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true), status: .sample())

  app.viewModel.toggleAutoLaunch()
  app.viewModel.apply(before)
  #expect(!app.viewModel.state.autoLaunchEnabled)

  // Once the change ended, a read shows a change from a terminal too.
  await app.settle()
  #expect(!app.viewModel.state.autoLaunchEnabled)
  app.viewModel.apply(before)
  #expect(app.viewModel.state.autoLaunchEnabled)
}

@MainActor
@Test
func aReadThatBeganBeforeAnActionEndedChangesNothing() async throws {
  let app = try AppFixture()
  var seen: [Bool] = []
  let watch = app.viewModel.$state.map(\.autoLaunchEnabled).removeDuplicates()
    .sink { seen.append($0) }
  defer { watch.cancel() }

  let answer = app.readThatWaits()
  app.viewModel.toggleAutoLaunch()
  await app.settle(app.viewModel.lifecycleQueue)
  answer()
  await app.settle()

  #expect(seen == [true, false], "the old setting is not on the screen again")
  #expect(app.controller.operations.filter { $0 == "service-status" }.count == 2)
}

@MainActor
@Test
func aRefusedToggleGoesBackAndSaysWhy() async throws {
  let app = try AppFixture()
  let reason = "the service on this device belongs to the install at /tmp/other"
  app.controller.failures["uninstall"] = VaporCLIServiceError.commandFailed(
    arguments: [], exitCode: 1, standardError: "vapor: \(reason)\n")

  app.viewModel.toggleAutoLaunch()
  #expect(!app.viewModel.state.autoLaunchEnabled, "the switch follows the click")
  await app.settle()

  #expect(app.viewModel.state.autoLaunchEnabled)
  #expect(
    app.viewModel.state.actionFailure == ActionFailure(action: .startAtLogin, reason: reason))
  #expect(app.viewModel.state.syncState == .idle, "a refusal says nothing about the daemon")

  // The reason goes when the user does something else.
  app.viewModel.restartDaemon()
  #expect(app.viewModel.state.actionFailure == nil)
}

@MainActor
@Test
func aFailureGoesWhenTheDaemonShowsWhatTheActionWasFor() throws {
  let app = try AppFixture()
  func fail(_ action: ShellAction) {
    app.viewModel.state.actionFailure = ActionFailure(action: action, reason: "why")
  }
  func read(
    _ status: DaemonStatusSnapshot?, _ health: ServiceHealthOutcome = .running,
    autoLaunch: Bool = true
  ) -> ShellAction? {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: health, autoLaunchEnabled: autoLaunch),
        status: status))
    return app.viewModel.state.actionFailure?.action
  }

  // A refused restart leaves the old daemon up, and that is no success.
  #expect(read(.sample()) == nil)
  fail(.restart)
  #expect(read(.sample()) == .restart)
  #expect(read(nil) == .restart)
  #expect(read(.sample()) == nil, "the daemon went away and came back")

  // The setting is the one that the user asked for, from a terminal or
  // from a command that ended late.
  fail(.startAtLogin)
  #expect(read(.sample()) == .startAtLogin)
  #expect(read(nil, .notInstalled, autoLaunch: false) == nil)
  #expect(read(.sample()) == nil)

  fail(.acknowledgeCrashLoop)
  #expect(read(nil, .crashLoopPaused) == .acknowledgeCrashLoop)
  #expect(read(nil, .stoppedExpected) == nil)

  fail(.pause)
  #expect(read(.sample()) == .pause)
  #expect(read(.sample(runState: "paused")) == nil)
  fail(.resume)
  #expect(read(.sample(runState: "paused")) == .resume)
  #expect(read(.sample()) == nil)

  fail(.syncNow)
  #expect(read(.sample()) == .syncNow)
  #expect(read(.sample(reconcileState: "running")) == nil)

  // No read of the daemon says that a file was written.
  fail(.language)
  #expect(read(.sample()) == .language)
}

@MainActor
@Test
func aFailedPauseOrResumeLooksAtTheProfilesThatItWasFor() throws {
  let app = try AppFixture()
  /// Whether the sentence about `action` is still there after a read
  /// with these run states.
  func stays(_ action: ShellAction, of profile: String?, _ home: String, _ work: String) -> Bool {
    app.viewModel.state.actionFailure = ActionFailure(
      action: action, profileId: profile, reason: "why")
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
        status: .sample(
          profiles: [.sample(id: "home", runState: home), .sample(id: "work", runState: work)])))
    return app.viewModel.state.actionFailure != nil
  }

  // One profile: what the other one does is no answer.
  #expect(stays(.pause, of: "work", "paused", "running"))
  #expect(!stays(.pause, of: "work", "running", "paused"))
  #expect(stays(.resume, of: "work", "running", "paused"))
  #expect(!stays(.resume, of: "work", "paused", "running"))

  // Every profile: one that was paused before is not enough.
  #expect(stays(.pause, of: nil, "paused", "running"))
  #expect(!stays(.pause, of: nil, "paused", "paused"))
  #expect(stays(.resume, of: nil, "paused", "running"))
  #expect(!stays(.resume, of: nil, "running", "running"))

  // A profile in error shows no pause, so it holds nothing up and
  // settles nothing.
  #expect(!stays(.pause, of: nil, "error", "paused"))
  #expect(stays(.pause, of: nil, "error", "error"))
  #expect(stays(.pause, of: "home", "error", "paused"))
}

@MainActor
@Test
func aPauseOfOneProfileIsNoneOfTheOthers() async throws {
  let app = try AppFixture()
  func profiles(_ home: String, _ work: String) -> DaemonStatusSnapshot {
    .sample(
      profiles: [
        .sample(id: "home", name: "Home", runState: home),
        .sample(id: "work", name: "Work", runState: work),
      ])
  }
  app.controller.statuses = [profiles("running", "paused")]
  app.viewModel.pauseSync(profile: "work")
  await app.settle()
  #expect(app.viewModel.state.profiles.map(\.isPaused) == [false, true])
  #expect(app.viewModel.state.isPaused)
  #expect(app.viewModel.statusLine == "Paused · Work")

  // The daemon takes the request a moment after it accepted it, so the
  // reads go on until it shows.
  let settled = AppShellViewModel.isPaused(true, profile: "work")
  #expect(settled(reading(profiles("running", "paused")), 0))
  #expect(!settled(reading(profiles("paused", "running")), 0))
  let allSettled = AppShellViewModel.isPaused(false, profile: nil)
  #expect(!allSettled(reading(profiles("running", "paused")), 0))
  #expect(allSettled(reading(profiles("running", "running")), 0))

  app.controller.failures["resume(work)"] = VaporCLIServiceError.refused(
    arguments: [], code: nil, reason: "no daemon runs")
  app.viewModel.resumeSync(profile: "work")
  await app.settle()
  #expect(
    app.viewModel.state.actionFailure
      == ActionFailure(action: .resume, profileId: "work", reason: "no daemon runs"))
}

@MainActor
@Test
func theStatusLineNamesTheProfileThatTheStateIsAbout() throws {
  let app = try AppFixture()
  func line(_ profiles: [ProfileStatusSnapshot]) -> String {
    app.viewModel.apply(reading(.sample(provider: "gdrive", profiles: profiles)))
    return app.viewModel.statusLine
  }
  let home = ProfileStatusSnapshot.sample(id: "home", name: "Home", provider: "gdrive")

  #expect(line([home]) == "Up to date", "there is one profile")
  #expect(line([home, .sample(id: "work")]) == "Up to date", "the line is about all of them")
  #expect(line([home, .sample(id: "work", runState: "paused")]) == "Paused · work")
  #expect(
    line([home, .sample(id: "work", name: "Work", blocked: 3)]) == "3 files can’t sync · Work")
  #expect(line([.sample(provider: "gdrive", blocked: 1)]) == "1 file can’t sync")
  // One of the two is a folder, and nobody counts the files in it.
  #expect(
    line([.sample(provider: "gdrive", blocked: 2, unreadRules: 1)])
      == "Some files can’t sync")

  app.viewModel.apply(
    reading(.sample(runState: "unconfigured", runReason: "no sync profile yet", profiles: [])))
  #expect(app.viewModel.statusLine == "Welcome to Vapor")
  #expect(app.viewModel.statusReason == "no sync profile yet")
}

/// Help has a sentence of the app while all is well. What is wrong stands
/// there in the words of the daemon.
@MainActor
@Test
func helpHasTheWordsOfTheDaemonForWhatIsWrong() throws {
  let app = try AppFixture()
  func help(_ runState: String, _ reason: String) -> String {
    app.viewModel.apply(
      reading(
        .sample(
          runState: runState, runReason: reason,
          profiles: [.sample(id: "home", runState: runState, runReason: reason)])))
    return app.viewModel.helpDetail
  }

  #expect(help("running", "watching the folder") == "Vapor watches your folders.")
  #expect(help("error", "the keychain is locked") == "the keychain is locked")

  // The list under it has the reason of each file.
  let file = BlockedFile(path: "/Users/ada/Vapor/plan.md", reason: "permission denied")
  var row = ProfileStatusSnapshot.sample(id: "home", blocked: 1, firstBlockedFile: file)
  app.viewModel.apply(reading(.sample(profiles: [row])))
  #expect(app.viewModel.helpDetail == "The other files sync.")
  row.cloudIsUnreachable = true
  app.viewModel.apply(reading(.sample(profiles: [row])))
  #expect(app.viewModel.helpDetail == "Can’t reach the disk", "no other file syncs now")
}

/// The mark says what the words next to it say. The item in the menu bar has
/// no words, so it shows what else waits too.
@MainActor
@Test
func theMarkOfAProfileThatIsWellIsCalm() throws {
  let app = try AppFixture()
  var status = DaemonStatusSnapshot.sample(profiles: [.sample(id: "home")])
  status.restartRequired = "syncMode changed"
  app.viewModel.apply(reading(status))

  #expect(app.viewModel.state.menuBarFace == .needsYou)
  #expect(app.viewModel.markMood(of: app.viewModel.homeState) == .calm)
}

@MainActor
@Test
func theProfilesStayWhenTheDaemonGoes() throws {
  let app = try AppFixture()
  app.viewModel.apply(
    reading(.sample(profiles: [.sample(id: "home", name: "Home", runState: "paused")])))
  #expect(app.viewModel.state.canSync)

  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .stoppedExpected, autoLaunchEnabled: true),
      status: nil))

  #expect(
    app.viewModel.state.profiles == [
      ProfileState(id: "home", name: "Home", providerKind: "filesystem", syncState: .stopped)
    ])
  #expect(!app.viewModel.state.canSync)
  #expect(app.viewModel.state.stateAction == .start)
  #expect(app.viewModel.statusReason == app.viewModel.localized("sync_state_stopped_detail"))
}

@MainActor
@Test
func anAppThatNeverReadTheDaemonSaysWhyInsteadOfChecking() throws {
  let app = try AppFixture()
  let missing = VaporCLIServiceError.cliExecutableMissing(path: "/gone")

  app.viewModel.applyFailedReading(missing)
  #expect(app.viewModel.state.syncState == .error)
  #expect(app.viewModel.state.syncDetail == app.viewModel.localized("failure_reason_cli_missing"))

  // A state that the daemon gave stays when a later read fails.
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample()))
  app.viewModel.applyFailedReading(missing)
  #expect(app.viewModel.state.syncState == .idle)
}

@MainActor
@Test
func nothingReadsTheDaemonAfterQuit() async throws {
  let app = try AppFixture()
  app.viewModel.configureAppRuntimeControllerIfNeeded(NoopAppRuntimeController())

  await app.viewModel.handleQuitFromMenuBar()
  app.viewModel.healthMonitor.readNow()
  await app.settle()

  #expect(app.controller.operations == ["stop"])
}

private func reading(_ status: DaemonStatusSnapshot) -> DaemonReading {
  DaemonReading(
    service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true), status: status)
}
