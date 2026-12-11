import SwiftUI
import VaporCore
import VaporShell

/// The daemon behind the app: where it keeps its files, a restart that a
/// setting needs, and the way to stop it.
struct BackgroundServiceSettings: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Text(viewModel.localized("runtime_directory_format", viewModel.state.vaporDirectoryPath))
      .font(.caption)
      .foregroundStyle(.secondary)

    RestartRequiredNotice(viewModel: viewModel)

    Button(viewModel.localized("settings_disable_auto_launch_and_stop_now")) {
      viewModel.disableAutoLaunchAndStopNow()
    }
    .disabled(!viewModel.state.autoLaunchEnabled)
    .accessibilityIdentifier(AccessibilityID.Settings.stopNow)
    ActionFailureNotice(viewModel: viewModel, actions: [.stopNow])
  }
}
