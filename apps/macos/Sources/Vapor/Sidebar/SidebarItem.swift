import SwiftUI
import VaporCore
import VaporShell

/// One place of the main window.
@MainActor
struct SidebarItem: Identifiable {
  /// Its accessibility identifier too.
  let id: String
  let titleKey: String
  let icon: Pictogram
  /// It shows only while something in it waits for the user.
  let waitsForUser: Bool
  /// How many things in the pane wait for the user. None shows nothing.
  let count: (AppShellViewModel) -> Int
  let pane: (AppShellViewModel) -> AnyView

  init(
    _ id: String, _ titleKey: String, _ icon: Pictogram, waitsForUser: Bool = false,
    count: @escaping (AppShellViewModel) -> Int = { _ in 0 },
    pane: @escaping (AppShellViewModel) -> some View
  ) {
    self.id = id
    self.titleKey = titleKey
    self.icon = icon
    self.waitsForUser = waitsForUser
    self.count = count
    self.pane = { AnyView(pane($0)) }
  }

  /// The order is fixed.
  static let all = [
    SidebarItem(AccessibilityID.Sidebar.overview, "nav_home", .home) {
      HomeView(viewModel: $0)
    },
    SidebarItem(
      AccessibilityID.Sidebar.decisions, "nav_review", .needsYou,
      waitsForUser: true, count: { $0.openQuestionCount },
      pane: { ReviewView(viewModel: $0) }),
    SidebarItem(AccessibilityID.Sidebar.activity, "nav_activity", .activity) {
      ActivityView(viewModel: $0)
    },
    SidebarItem(AccessibilityID.Sidebar.analytics, "nav_analytics", .analytics) {
      AnalyticsView(viewModel: $0)
    },
    SidebarItem(AccessibilityID.Sidebar.trash, "nav_trash", .deleted) {
      TrashView(viewModel: $0)
    },
    SidebarItem(AccessibilityID.Sidebar.settings, "nav_settings", .settings) {
      SettingsPane(viewModel: $0)
    },
  ]

  static func selected(in viewModel: AppShellViewModel) -> SidebarItem {
    all.first { $0.id == viewModel.selectedPane } ?? all[0]
  }

  /// The places in the sidebar now. Review stays while it is open, so
  /// it does not go away under the pointer with the last answer.
  static func shown(in viewModel: AppShellViewModel) -> [SidebarItem] {
    all.filter {
      !$0.waitsForUser || $0.count(viewModel) > 0 || $0.id == viewModel.selectedPane
    }
  }
}
