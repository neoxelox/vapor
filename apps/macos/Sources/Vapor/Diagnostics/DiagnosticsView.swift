import SwiftUI
import VaporCore
import VaporShell

/// What sync does in the selected profile and why: what needs the user
/// first, then the pace and the limits, the work, what does not sync, and
/// the lifecycle of this Mac.
struct DiagnosticsView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Form {
      Section(viewModel.localized("diagnostics_current_status")) {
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

      if viewModel.selectedProfile == nil {
        Section {
          Text(viewModel.localized("profile_switcher_empty"))
            .foregroundStyle(.secondary)
        }
      } else {
        CannotSyncSection(viewModel: viewModel)
        PaceSection(viewModel: viewModel)
        WorkSection(viewModel: viewModel)
        IgnoredSection(viewModel: viewModel)
      }

      Section(viewModel.localized("diagnostics_lifecycle")) {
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
    }
    .formStyle(.grouped)
    .accessibilityIdentifier(AccessibilityID.Diagnostics.pane)
    .frame(minWidth: 520, minHeight: 360)
    .onPaneVisibilityChange { viewModel.setDiagnosticsOnScreen($0) }
    // A window that shows again after it was covered appears no second
    // time, so only an open of the pane walks the folder again.
    .onAppear { viewModel.diagnosticsOpened() }
    .onChange(of: viewModel.selectedProfile?.id) { viewModel.readDiagnostics() }
  }
}

/// A line that says why a section has nothing to list.
struct DiagnosticsNote: View {
  let text: String
  let identifier: String
  var isWarning = false

  var body: some View {
    HStack(alignment: .firstTextBaseline, spacing: 6) {
      if isWarning {
        Image(systemName: "exclamationmark.triangle")
          .accessibilityHidden(true)
      }
      Text(text)
        .textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityIdentifier(identifier)
    }
    .font(.callout)
    .foregroundStyle(.secondary)
  }
}

/// A spinner and what it reads.
struct DiagnosticsReading: View {
  let text: String
  let identifier: String

  var body: some View {
    HStack(spacing: 8) {
      ProgressView()
        .controlSize(.small)
      Text(text)
        .foregroundStyle(.secondary)
        .accessibilityIdentifier(identifier)
    }
  }
}
