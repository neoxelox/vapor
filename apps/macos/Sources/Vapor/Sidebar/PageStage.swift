import SwiftUI
import VaporCore
import VaporShell

/// The page of the selected place.
///
/// To lay out and draw a page takes some frames, and the window answers no
/// click in that time. So the next frame after a click has the new title
/// alone, and the content comes in the one after it.
struct PageStage: View {
  @ObservedObject var viewModel: AppShellViewModel
  /// The place whose content is drawn.
  @State private var drawn: SidebarItem.ID?

  init(viewModel: AppShellViewModel) {
    self.viewModel = viewModel
    // A window that opens shows its page at once.
    _drawn = State(initialValue: SidebarItem.selected(in: viewModel).id)
  }

  var body: some View {
    let item = SidebarItem.selected(in: viewModel)
    ZStack(alignment: .topLeading) {
      if drawn == item.id {
        if item.hasCharts {
          item.pane(viewModel)
        } else {
          item.pane(viewModel).hasNoCharts()
        }
      } else if let pageTitle = item.pageTitle(in: viewModel) {
        PageHeader(pageTitle)
      }
    }
    .task(id: item.id) {
      // The timer fires after this turn of the run loop gave its frame to
      // the system.
      try? await Task.sleep(for: .milliseconds(1))
      if !Task.isCancelled {
        drawn = item.id
      }
    }
  }
}
