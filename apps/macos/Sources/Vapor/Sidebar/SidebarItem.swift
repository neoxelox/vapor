import SwiftUI
import VaporCore
import VaporShell

/// One place of the main window.
@MainActor
struct SidebarItem: Identifiable {
  /// Its accessibility identifier too.
  let id: String
  let titleKey: String
  let symbolName: String
  /// How many things in the pane wait for the user. None shows nothing.
  let count: (AppShellViewModel) -> Int
  let pane: (AppShellViewModel) -> AnyView

  init(
    _ id: String, _ titleKey: String, _ symbolName: String,
    count: @escaping (AppShellViewModel) -> Int = { _ in 0 },
    pane: @escaping (AppShellViewModel) -> some View
  ) {
    self.id = id
    self.titleKey = titleKey
    self.symbolName = symbolName
    self.count = count
    self.pane = { AnyView(pane($0)) }
  }

  /// The order is fixed.
  static let all = [
    SidebarItem(AccessibilityID.Sidebar.overview, "nav_overview", "square.grid.2x2") {
      OverviewView(viewModel: $0)
    },
    SidebarItem(AccessibilityID.Sidebar.activity, "nav_activity", "clock.arrow.circlepath") {
      ActivityView(viewModel: $0)
    },
    SidebarItem(
      AccessibilityID.Sidebar.decisions, "nav_decisions", "questionmark.bubble",
      count: { $0.openQuestionCount },
      pane: { DecisionsView(viewModel: $0) }),
    SidebarItem(AccessibilityID.Sidebar.trash, "nav_trash", "trash") {
      TrashView(viewModel: $0)
    },
    SidebarItem(AccessibilityID.Sidebar.diagnostics, "nav_diagnostics", "stethoscope") {
      DiagnosticsView(viewModel: $0)
    },
  ]
}
