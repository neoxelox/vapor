import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// Where a person looks when something is wrong: the files that cannot
/// sync first, then what sync does now, and the restart. What is wrong
/// stands here in the words of the daemon, whole.
struct HelpPage: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    SettingsScreen(viewModel: viewModel, title: viewModel.localized("settings_help")) {
      RowGroup {
        VStack(alignment: .leading, spacing: 3) {
          Text(viewModel.statusLine)
            .fontWeight(.semibold)
            .accessibilityIdentifier(AccessibilityID.Diagnostics.status)
          SettingsCaption(
            text: viewModel.helpDetail.asSentence,
            identifier: AccessibilityID.Diagnostics.statusDetail
          )
          .textSelection(.enabled)
          .help(viewModel.statusReason.asSentence)
        }
      }
      if viewModel.selectedProfile != nil {
        CannotSyncSection(viewModel: viewModel)
        PaceSection(viewModel: viewModel)
        WorkSection(viewModel: viewModel)
      }
      about
    }
    .readsDiagnostics(viewModel, page: .help)
  }

  private var about: some View {
    RowGroup {
      LabeledContent(viewModel.localized("diagnostics_service")) {
        Button(viewModel.localized("restart_button")) { viewModel.restartDaemon() }
          .disabled(!viewModel.state.canRestart)
          .help(viewModel.localized("restart_needs_auto_launch_hint"))
          .accessibilityIdentifier(AccessibilityID.Diagnostics.restart)
      }
      ActionFailureNotice(viewModel: viewModel, actions: [.restart])
      LabeledContent(viewModel.localized("diagnostics_version")) {
        VStack(alignment: .trailing, spacing: 2) {
          Text(viewModel.versionDisplay)
            .accessibilityIdentifier(AccessibilityID.Diagnostics.version)
          SettingsCaption(
            text: viewModel.localized("diagnostics_build_format", viewModel.buildVersionDisplay),
            identifier: AccessibilityID.Diagnostics.build)
        }
        .textSelection(.enabled)
      }
      LabeledContent(viewModel.localized("diagnostics_data_folder")) {
        HStack {
          Text((viewModel.state.vaporDirectoryPath as NSString).abbreviatingWithTildeInPath)
            .lineLimit(1)
            .truncationMode(.middle)
            .textSelection(.enabled)
            .accessibilityIdentifier(AccessibilityID.Diagnostics.runtimeDirectory)
          Button(viewModel.localized("profiles_settings_show_in_finder")) {
            NSWorkspace.shared.activateFileViewerSelecting([
              URL(fileURLWithPath: viewModel.state.vaporDirectoryPath)
            ])
          }
        }
      }
    }
  }
}

/// A line that says why a section has nothing to list.
struct DiagnosticsNote: View {
  let text: String
  let identifier: String
  var isWarning = false

  var body: some View {
    HStack(alignment: .top, spacing: 6) {
      if isWarning {
        IconImage(.warning, size: 15)
      }
      Text(text)
        .textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityIdentifier(identifier)
    }
    .font(Design.Font.note)
    .foregroundStyle(Color.vaporSecondary)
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
        .foregroundStyle(Color.vaporSecondary)
        .accessibilityIdentifier(identifier)
    }
  }
}
