import Testing
import VaporTestSupport

@testable import Vapor
@testable import VaporCore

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
  #expect(app.viewModel.state.syncState == .error)

  // An acknowledgement that failed leaves the banner, with the reason.
  app.controller.failures["acknowledge"] = RecordingServiceController.Failure()
  app.viewModel.acknowledgeCrashLoopPause()
  await app.settle()
  #expect(app.viewModel.state.crashLoopPaused)
  #expect(app.viewModel.state.actionFailure?.action == .acknowledgeCrashLoop)

  app.controller.failures = [:]
  app.controller.healths = [.running]
  app.viewModel.acknowledgeCrashLoopPause()
  await app.settle()
  #expect(!app.viewModel.state.crashLoopPaused)
  #expect(app.viewModel.state.actionFailure == nil)
  #expect(app.viewModel.state.syncState == .idle)
}
