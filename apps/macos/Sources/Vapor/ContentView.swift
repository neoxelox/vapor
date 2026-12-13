import SwiftUI
import VaporCore
import VaporShell

/// The main window: the profile switcher over the list of places, and
/// the place that is selected.
struct ContentView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    NavigationSplitView {
      List(SidebarItem.all, selection: selection) { item in
        Label(viewModel.localized(item.titleKey), systemImage: item.symbolName)
          .badge(item.count(viewModel))
          .accessibilityIdentifier(item.id)
      }
      .safeAreaInset(edge: .top, spacing: 0) {
        ProfileSwitcher(viewModel: viewModel)
          .padding(.horizontal, 10)
          .padding(.vertical, 8)
      }
      .navigationSplitViewColumnWidth(min: 180, ideal: 210)
      .navigationTitle(viewModel.localized("app_title"))
    } detail: {
      selectedItem.pane(viewModel)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .navigationTitle(viewModel.localized(selectedItem.titleKey))
    }
    .disabled(!viewModel.mayUseTheRuntimeDirectory)
  }

  private var selectedItem: SidebarItem {
    SidebarItem.all.first { $0.id == viewModel.selectedPane } ?? SidebarItem.all[0]
  }

  private var selection: Binding<SidebarItem.ID?> {
    Binding {
      selectedItem.id
    } set: {
      viewModel.selectedPane = $0
    }
  }
}
