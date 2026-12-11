import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// The crash-loop pause itself is decided and persisted by the Rust
// lifecycle core (tested in core/lifecycle); these tests cover the
// Swift surface: the view model reflecting and acknowledging the state
// reported over the `vapor service` seam.

@MainActor
@Test
func theCrashLoopPauseShowsUntilAReadFindsTheDaemonOutOfIt() async throws {
  let app = try AppFixture()
  app.controller.healths = [.crashLoopPaused]

  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()
  #expect(app.viewModel.state.crashLoopPaused)
  #expect(app.viewModel.state.syncState == .needsYou)

  // An acknowledgement that failed leaves the banner, with the reason.
  app.controller.failures["acknowledge"] = RecordingServiceController.Failure()
  app.viewModel.acknowledgeCrashLoopPause()
  await app.settle()
  #expect(app.viewModel.state.crashLoopPaused)
  #expect(app.viewModel.state.actionFailure?.action == .acknowledgeCrashLoop)

  app.controller.failures = [:]
  app.controller.healths = [.running]
  app.controller.operations = []
  app.viewModel.acknowledgeCrashLoopPause()
  await app.settle()
  #expect(
    app.controller.operations.prefix(2) == ["acknowledge", "bootstrap"],
    "nothing else starts a daemon that a Quit stopped in the pause")
  #expect(!app.viewModel.state.crashLoopPaused)
  #expect(app.viewModel.state.actionFailure == nil)
  #expect(app.viewModel.state.syncState == .idle)
}

@MainActor
@Test
func aStartThatFailsAfterTheAcknowledgementIsAFailedStart() async throws {
  let app = try AppFixture()
  app.controller.healths = [.stoppedExpected]
  app.controller.failures["bootstrap"] = VaporCLIServiceError.commandFailed(
    arguments: [], exitCode: 1, standardError: "vapor: launchd said no\n")

  app.viewModel.acknowledgeCrashLoopPause()
  await app.settle()

  #expect(!app.viewModel.state.crashLoopPaused)
  #expect(
    app.viewModel.state.actionFailure
      == ActionFailure(action: .bootstrap, reason: "launchd said no"))
}

@MainActor
@Test
func aStartThatTheGuardHoldsIsAFailureOnlyWhenTheUserHasToAct() async throws {
  let app = try AppFixture()
  app.controller.healths = [.restartDeferred(4)]
  app.controller.bootstrapResult = .relaunchDeferred(4)

  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()
  #expect(app.viewModel.state.actionFailure == nil)
  #expect(!app.viewModel.state.needsUserAction)
  #expect(app.viewModel.statusReason == "The next start waits 4 s. Vapor does it by itself.")

  app.controller.restartResult = .relaunchDeferred(.infinity)
  app.viewModel.restartDaemon()
  await app.settle()
  #expect(app.viewModel.state.actionFailure?.action == .restart)

  // In the pause no restart works, so none is offered.
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .crashLoopPaused, autoLaunchEnabled: true),
      status: nil))
  #expect(!app.viewModel.state.canRestart)
}
