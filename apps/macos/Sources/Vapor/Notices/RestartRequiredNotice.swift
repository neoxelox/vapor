import SwiftUI
import VaporCore
import VaporShell

/// Shown while the daemon reports that a setting needing a restart
/// changed, with the action that applies it. Empty otherwise.
struct RestartRequiredNotice: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if let notice = viewModel.state.restartRequired {
      VStack(alignment: .leading, spacing: 4) {
        Text(viewModel.localized("settings_restart_required_format", notice))
          .font(.caption)
          .foregroundStyle(Color.vaporPrimary)
          .accessibilityIdentifier(AccessibilityID.Notice.restartRequired)
        Button(viewModel.localized("settings_restart_daemon")) {
          viewModel.restartDaemon()
        }
        .controlSize(.small)
        .disabled(!viewModel.state.canRestart)
        .help(viewModel.localized("restart_needs_auto_launch_hint"))
        .accessibilityIdentifier(AccessibilityID.Notice.restart)
      }
    }
    // Outside the condition: a daemon that did not come back has no
    // notice to give.
    ActionFailureNotice(viewModel: viewModel, actions: [.restart])
  }
}
