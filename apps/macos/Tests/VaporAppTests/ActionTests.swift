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
  #expect(app.viewModel.statusLine == "Checking", "no provider before the daemon names it")

  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()

  #expect(app.controller.operations == ["bootstrap", "service-status", "status"])
  #expect(app.viewModel.state.syncState == .syncing)
  #expect(app.viewModel.statusLine.contains("Google Drive"))
}

@MainActor
@Test
func theDaemonIsReadAfterEveryAction() async throws {
  let actions: [(operation: String, start: @MainActor (AppShellViewModel) -> Void)] = [
    ("reconcile", { $0.syncNow() }),
    ("restart", { $0.restartDaemon() }),
    ("uninstall(keep-running)", { $0.toggleAutoLaunch() }),
    ("uninstall(stop-now)", { $0.disableAutoLaunchAndStopNow() }),
    ("sign-in(default)", { $0.signIn() }),
  ]
  for action in actions {
    for failure in [nil, RecordingServiceController.Failure()] {
      let app = try AppFixture()
      let held = DaemonStatusSnapshot.sample(
        signInRequired: [SignInRequest(providerKind: "gdrive", profileId: "default")])
      app.controller.statuses = [held]
      app.viewModel.apply(
        DaemonReading(
          service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true), status: held))
      app.controller.failures[action.operation] = failure

      action.start(app.viewModel)
      await app.settle()

      #expect(
        app.controller.operations.prefix(3) == [action.operation, "service-status", "status"])
      #expect(app.viewModel.state.syncState == .idle, "\(action.operation) left no new state")
      #expect((app.viewModel.state.actionFailure != nil) == (failure != nil))
    }
  }
}

@MainActor
@Test
func theBackgroundServiceOffAndOnShowsEachStateAtOnce() async throws {
  let app = try AppFixture()

  app.controller.healths = [.notInstalled]
  app.viewModel.toggleAutoLaunch()
  await app.settle()
  #expect(app.viewModel.state.syncState == .stopped)
  #expect(!app.viewModel.state.autoLaunchEnabled)

  app.controller.healths = [.running]
  app.viewModel.toggleAutoLaunch()
  await app.settle()
  #expect(app.viewModel.state.syncState == .idle)
  #expect(app.viewModel.state.autoLaunchEnabled)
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
func aRefusedToggleGoesBackAndSaysWhy() async throws {
  let app = try AppFixture()
  let reason = "the service on this device belongs to the install at /tmp/other"
  app.controller.failures["uninstall(keep-running)"] = VaporCLIServiceError.commandFailed(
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
func aFailedSignInKeepsTheNoticeAndSaysWhyUntilTheProfileIsSignedIn() async throws {
  let app = try AppFixture()
  let held = DaemonStatusSnapshot.sample(
    runState: "error", provider: "gdrive",
    signInRequired: [
      SignInRequest(providerKind: "gdrive", profileId: "home"),
      SignInRequest(providerKind: "gdrive", profileId: "work"),
    ])
  app.controller.statuses = [held]
  app.controller.failures["sign-in(home)"] = VaporCLIServiceError.commandFailed(
    arguments: [], exitCode: 1, standardError: "vapor: access_denied\n")
  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()
  app.controller.operations = []

  app.viewModel.signIn()
  #expect(app.viewModel.state.signInInProgress)
  await app.settle()

  #expect(
    app.controller.operations.prefix(2) == ["sign-in(home)", "sign-in(work)"],
    "one profile that fails does not keep the next from its turn")
  #expect(!app.viewModel.state.signInInProgress)
  #expect(app.viewModel.state.signInRequired.count == 2)
  #expect(
    app.viewModel.state.actionFailure == ActionFailure(action: .signIn, reason: "access_denied"))

  // A sign-in from a terminal ends the notice, and its reason with it.
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample(provider: "gdrive")))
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
  for action in [ShellAction.startAtLogin, .stopNow] {
    fail(action)
    #expect(read(.sample()) == action)
    #expect(read(nil, .notInstalled, autoLaunch: false) == nil)
    #expect(read(.sample()) == nil)
  }

  fail(.acknowledgeCrashLoop)
  #expect(read(nil, .crashLoopPaused) == .acknowledgeCrashLoop)
  #expect(read(nil, .stoppedExpected) == nil)

  fail(.syncNow)
  #expect(read(.sample()) == .syncNow)
  #expect(read(.sample(reconcileState: "running")) == nil)

  // No read of the daemon says that a file was written.
  fail(.language)
  #expect(read(.sample()) == .language)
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

@MainActor
@Test
func aLongReasonTakesSeveralItemsOfTheMenu() {
  let path = String(repeating: "/folder", count: 20)
  let reason = "Start at login did not change: the service belongs to the install at \(path) now"

  let lines = MenuText.lines(of: reason)

  #expect(lines.joined(separator: " ") == reason)
  #expect(lines.allSatisfy { $0.count <= MenuText.longestLine || $0 == path })
  #expect(lines.count == 4)
}
