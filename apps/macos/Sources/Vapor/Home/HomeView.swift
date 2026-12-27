import SwiftUI
import VaporCore
import VaporShell

/// The profile at one look: is everything fine, where the files are, and
/// what synced today. What needs the user is the large tile, with one
/// button.
struct HomeView: View {
  @ObservedObject var viewModel: AppShellViewModel
  @State private var isOnScreen = false

  var body: some View {
    // A page that has to scroll does so only with notes in a small window.
    ViewThatFits(in: .vertical) {
      page
      PageScroll { page }
    }
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    .onPaneVisibilityChange { isShown in
      isOnScreen = isShown
      viewModel.setActivityOnScreen(isShown, for: .home)
      viewModel.setStatsOnScreen(isShown, for: .home)
    }
    .onDisappear {
      viewModel.closeActivity(for: .home)
      viewModel.setStatsOnScreen(false, for: .home)
    }
    // The state of a sync that moves is old after some seconds. Nobody
    // sees it while the window is covered, and then nothing reads.
    .task(id: isOnScreen && isMoving) {
      while isOnScreen, isMoving {
        try? await Task.sleep(for: .seconds(4))
        guard !Task.isCancelled else {
          return
        }
        viewModel.refresh()
      }
    }
  }

  private var isMoving: Bool {
    viewModel.markMood(of: viewModel.homeState) == .moving
  }

  private var page: some View {
    let recent = viewModel.recentFiles(limit: RecentTile.shownFiles)
    let today = viewModel.today
    // With no profile the large tile is alone.
    let hasLowerRow = viewModel.selectedProfile != nil
    return VStack(spacing: 0) {
      Bento(rows: hasLowerRow ? [252, 176] : [340]) {
        HeroTile(viewModel: viewModel, isOnScreen: isOnScreen)
          .cell(column: 0, row: 0, columns: viewModel.selectedProfile == nil ? 3 : 2)
        if let profile = viewModel.selectedProfile {
          PlaceTiles(viewModel: viewModel, profile: profile, isOnScreen: isOnScreen)
            .cell(column: 2, row: 0)
        }
        if let today {
          TodayTile(viewModel: viewModel, files: today)
            .cell(column: 0, row: 1, columns: recent.isEmpty ? 3 : 1)
        }
        if !recent.isEmpty {
          RecentTile(viewModel: viewModel, files: recent)
            .cell(column: today == nil ? 0 : 1, row: 1, columns: today == nil ? 3 : 2)
        }
        // Right after a start the daemon has no file to list.
        if recent.isEmpty, today == nil, let profile = viewModel.selectedProfile {
          FirstFileTile(viewModel: viewModel, profile: profile)
            .cell(column: 0, row: 1, columns: 3)
        }
      }
      .animation(.smooth(duration: 0.3), value: hasLowerRow)
      HomeNotes(viewModel: viewModel)
    }
    .pageColumn()
    .padding(.vertical, Design.Space.large)
  }
}
