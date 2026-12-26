import Testing
import VaporCore
import VaporShell

@MainActor
@Test
func theMainWindowOpensOnThePaneOfTheCallerAndElseStaysOnItsPane() throws {
  let fixture = try AppFixture()
  let viewModel = fixture.viewModel
  var shown: [String?] = []
  viewModel.presentMainWindow = { shown.append(viewModel.selectedPane) }
  viewModel.panes = [AccessibilityID.Sidebar.overview, AccessibilityID.Sidebar.activity]

  viewModel.openMainWindow()
  viewModel.openMainWindow(pane: AccessibilityID.Sidebar.activity)
  viewModel.openMainWindow()
  // A build without this pane.
  viewModel.openMainWindow(pane: AccessibilityID.Sidebar.decisions)

  let diagnostics = AccessibilityID.Sidebar.activity
  #expect(shown == [nil, diagnostics, diagnostics, AccessibilityID.Sidebar.overview])
}
