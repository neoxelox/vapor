import Testing
import VaporCore

@testable import VaporShell

@MainActor
@Test
func theMainWindowOpensWithItsDockIconOnTheProfileOfTheCaller() throws {
  let fixture = try AppFixture()
  let runtime = RecordingRuntimeController()
  let viewModel = fixture.viewModel
  viewModel.configureAppRuntimeControllerIfNeeded(runtime)
  viewModel.presentMainWindow = { runtime.operations.append("window") }

  viewModel.openMainWindow(onProfile: "work")

  // A window of an app with no Dock icon would open behind the others.
  #expect(runtime.operations == ["dock:true", "window"])
  #expect(viewModel.selectedProfileID == "work")

  viewModel.openMainWindow()

  #expect(viewModel.selectedProfileID == "work", "a caller with no profile changes none")
}

@MainActor
private final class RecordingRuntimeController: AppRuntimeControlling {
  var operations: [String] = []

  func setDockVisible(_ isVisible: Bool) {
    operations.append("dock:\(isVisible)")
  }

  func terminateApplication() {
    operations.append("terminate")
  }
}
