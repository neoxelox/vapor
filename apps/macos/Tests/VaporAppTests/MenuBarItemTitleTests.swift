import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// What assistive tools say for the menu bar item. Tier VM reads the same
// text from the installed app.

@MainActor
@Test
func theMenuBarItemSaysTheStateInTheFirstLineOfTheMenu() throws {
  let app = try AppFixture()
  func title(_ status: DaemonStatusSnapshot?, _ health: ServiceHealthOutcome = .running) -> String {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: health, autoLaunchEnabled: true), status: status))
    return app.viewModel.menuBarItemTitle
  }

  #expect(app.viewModel.menuBarItemTitle == "Vapor, Checking", "nothing is known yet")
  #expect(title(.sample(provider: "gdrive")) == "Vapor, Up to date")
  #expect(title(.sample(profiles: [.sample(queued: 2)])) == "Vapor, Syncing")
  #expect(title(.sample(profiles: [.sample(runState: "paused")])) == "Vapor, Paused")
  #expect(
    title(.sample(profiles: [.sample(blocked: 1)])) == "Vapor, 1 file can’t sync",
    "the mark stays calm in this state, and the text does not")
  #expect(title(nil, .stoppedExpected) == "Vapor, Sync is off")
  #expect(title(.sample(profiles: [.sample(failed: 1)])) == "Vapor, Something went wrong")
  #expect(title(.sample(runState: "unconfigured", profiles: [])) == "Vapor, Not set up")

  app.viewModel.state.loginItemRequiresApproval = true
  #expect(
    app.viewModel.menuBarItemTitle == "Vapor, Not set up",
    "a state that needs the user keeps its name")
}

@MainActor
@Test
func theMenuBarItemSaysNeedsYouWhileVaporWaitsAndTheStateDoesNotSayIt() throws {
  let app = try AppFixture()
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample()))
  #expect(app.viewModel.menuBarItemTitle == "Vapor, Up to date")

  app.viewModel.state.restartRequired = "syncMode changed"
  #expect(app.viewModel.statusLine == "Up to date")
  #expect(app.viewModel.menuBarItemTitle == "Vapor, Needs you")
}
