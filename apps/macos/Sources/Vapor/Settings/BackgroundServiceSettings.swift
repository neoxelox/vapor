import SwiftUI
import VaporCore
import VaporShell

/// The daemon behind the app: where it keeps its files, and a restart
/// that a setting needs.
struct BackgroundServiceSettings: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Text(viewModel.localized("runtime_directory_format", viewModel.state.vaporDirectoryPath))
      .font(.caption)
      .foregroundStyle(.secondary)

    RestartRequiredNotice(viewModel: viewModel)
  }
}
