import SwiftUI
import VaporCore
import VaporShell

private enum SidebarDestination: CaseIterable, Identifiable {
  case dashboard
  case diagnostics

  var id: String {
    switch self {
    case .dashboard:
      return "dashboard"
    case .diagnostics:
      return "diagnostics"
    }
  }

  var localizationKey: String {
    switch self {
    case .dashboard:
      return "nav_dashboard"
    case .diagnostics:
      return "nav_diagnostics"
    }
  }

  var accessibilityID: String {
    switch self {
    case .dashboard:
      return AccessibilityID.Sidebar.dashboard
    case .diagnostics:
      return AccessibilityID.Sidebar.diagnostics
    }
  }

  var symbolName: String {
    switch self {
    case .dashboard:
      return "speedometer"
    case .diagnostics:
      return "stethoscope"
    }
  }
}

struct ContentView: View {
  @ObservedObject var viewModel: AppShellViewModel
  @State private var selection: SidebarDestination? = .dashboard

  var body: some View {
    NavigationSplitView {
      List(SidebarDestination.allCases, selection: $selection) { destination in
        Label(viewModel.localized(destination.localizationKey), systemImage: destination.symbolName)
          .tag(destination)
          .accessibilityIdentifier(destination.accessibilityID)
      }
      .navigationSplitViewColumnWidth(min: 180, ideal: 210)
      .navigationTitle(viewModel.localized("app_title"))
    } detail: {
      detailView
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .navigationTitle(
          selection.map { viewModel.localized($0.localizationKey) }
            ?? viewModel.localized("app_title")
        )
    }
  }

  @ViewBuilder
  private var detailView: some View {
    switch selection ?? .dashboard {
    case .dashboard:
      DashboardView(viewModel: viewModel)
    case .diagnostics:
      DiagnosticsView(viewModel: viewModel)
    }
  }
}
