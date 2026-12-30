import SwiftUI
import VaporCore
import VaporShell

/// A setting changed that only a restart of the background service takes.
struct RestartNote: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if let reason = viewModel.state.restartRequired {
      HomeNote(
        icon: .sync, text: viewModel.localized("restart_required"),
        identifier: AccessibilityID.Notice.restartRequired
      ) {
        Button(viewModel.localized("restart_button")) { viewModel.restartDaemon() }
          .disabled(!viewModel.state.canRestart)
          .accessibilityIdentifier(AccessibilityID.Notice.restart)
      }
      // The words of the daemon name the setting.
      .help(reason)
    }
  }
}

/// The pause does not last over a restart, or Vapor could not read it.
struct PauseNote: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if let problem = viewModel.state.pauseProblem {
      HomeNote(
        icon: .warning, text: viewModel.pauseText(of: problem),
        identifier: AccessibilityID.Notice.pause
      )
      .help(problem)
    }
  }
}

/// macOS blocks the login item: the switch alone would say "starts at
/// login" while the app never does. The button opens the place in System
/// Settings that ends it.
struct LoginItemNote: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if viewModel.state.loginItemRequiresApproval {
      HomeNote(
        icon: .locked, text: viewModel.localized("login_item_blocked"),
        identifier: AccessibilityID.Notice.loginItemApproval
      ) {
        Button(viewModel.localized("login_item_open_settings")) {
          viewModel.openLoginItemSettings()
        }
        .accessibilityIdentifier(AccessibilityID.Notice.openLoginItemSettings)
      }
    }
  }
}
