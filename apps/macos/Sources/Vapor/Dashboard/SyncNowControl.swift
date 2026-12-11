import SwiftUI
import VaporCore

/// The on-demand sync on the Dashboard: a button, and while the scan
/// is held by the throttle, one line saying the button is the way past
/// it. Hidden while the daemon is not reachable, since there is nothing
/// to ask.
struct SyncNowControl: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if viewModel.state.daemonIsReachable {
      VStack(alignment: .leading, spacing: 4) {
        if viewModel.state.scanIsWaiting {
          Text(viewModel.localized("scan_waiting_hint"))
            .font(.caption)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Dashboard.scanWaiting)
        }
        Button(viewModel.localized("menubar_sync_now")) {
          viewModel.syncNow()
        }
        .controlSize(.small)
        .disabled(viewModel.state.scanIsRunning)
        .help(viewModel.localized("sync_now_hint"))
        .accessibilityIdentifier(AccessibilityID.Dashboard.syncNow)
      }
    }
    // Outside the condition: a daemon that went away is one reason.
    ActionFailureNotice(viewModel: viewModel, actions: [.syncNow])
  }
}
