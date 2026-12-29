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
  }

  private var page: some View {
    let recent = viewModel.recentFiles(limit: RecentTile.shownFiles)
    let today = viewModel.today
    // Nothing synced yet, and the first files are on their way.
    let waits = recent.isEmpty && viewModel.homeState.expectsFiles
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
            .cell(column: 0, row: 1, columns: recent.isEmpty && !waits ? 3 : 1)
        } else if waits {
          WaitingTodayTile(viewModel: viewModel, isOnScreen: isOnScreen)
            .cell(column: 0, row: 1, columns: 1)
        }
        if !recent.isEmpty || waits {
          let isAlone = today == nil && !waits
          RecentTile(viewModel: viewModel, files: recent, isOnScreen: isOnScreen)
            .cell(column: isAlone ? 0 : 1, row: 1, columns: isAlone ? 3 : 2)
        }
        // Right after a start the daemon has no file to list.
        if recent.isEmpty, today == nil, !waits, let profile = viewModel.selectedProfile {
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
