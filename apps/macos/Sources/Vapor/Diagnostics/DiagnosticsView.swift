import SwiftUI
import VaporCore
import VaporShell

struct DiagnosticsView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    VStack(alignment: .leading, spacing: 16) {
      GroupBox(viewModel.localized("diagnostics_current_status")) {
        VStack(alignment: .leading, spacing: 8) {
          Text(viewModel.statusLine)
            .font(.headline)
            .accessibilityIdentifier(AccessibilityID.Diagnostics.status)
          Text(viewModel.localized(viewModel.state.syncState.detailLocalizationKey))
            .font(.subheadline)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Diagnostics.statusDetail)
          SignInNotice(viewModel: viewModel)
          UserActionNotice(viewModel: viewModel)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
      }

      GroupBox(viewModel.localized("diagnostics_lifecycle")) {
        VStack(alignment: .leading, spacing: 8) {
          Text(
            viewModel.localized(
              viewModel.state.autoLaunchEnabled
                ? "diagnostics_auto_launch_enabled" : "diagnostics_auto_launch_disabled"
            )
          )
          .accessibilityIdentifier(AccessibilityID.Diagnostics.autoLaunch)
          Text(viewModel.localized("diagnostics_provider_format", viewModel.state.providerName))
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Diagnostics.provider)
          Text(viewModel.localized("diagnostics_version_format", viewModel.versionDisplay))
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Diagnostics.version)
          Text(viewModel.localized("diagnostics_build_format", viewModel.buildVersionDisplay))
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Diagnostics.build)
          Text(viewModel.localized("runtime_directory_format", viewModel.state.vaporDirectoryPath))
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Diagnostics.runtimeDirectory)
          Button(viewModel.localized("settings_restart_daemon")) {
            viewModel.restartDaemon()
          }
          .disabled(!viewModel.state.canRestart)
          .help(viewModel.localized("restart_needs_auto_launch_hint"))
          .accessibilityIdentifier(AccessibilityID.Diagnostics.restart)
          ActionFailureNotice(viewModel: viewModel, actions: [.restart])
        }
        .frame(maxWidth: .infinity, alignment: .leading)
      }

      Spacer(minLength: 0)
    }
    .padding(24)
    .frame(minWidth: 520, minHeight: 360)
  }
}
