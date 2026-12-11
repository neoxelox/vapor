import SwiftUI
import VaporCore
import VaporShell

struct MenuBarContentView: View {
  @Environment(\.openWindow) private var openWindow
  @ObservedObject var viewModel: AppShellViewModel
  let mainWindowID: String
  let openVaporAction: () -> Void
  let quitVaporAction: () -> Void

  var body: some View {
    VStack(alignment: .leading, spacing: 10) {
      if viewModel.state.crashLoopPaused {
        Text(viewModel.localized("crash_loop_paused_title"))
          .font(.headline)
        Text(viewModel.localized("crash_loop_paused_detail"))
          .font(.subheadline)
          .foregroundStyle(.secondary)
      } else {
        Text(viewModel.statusLine)
          .font(.headline)
        Text(viewModel.localized(viewModel.state.syncState.detailLocalizationKey))
          .font(.subheadline)
          .foregroundStyle(.secondary)
        SignInNotice(viewModel: viewModel)
        UserActionNotice(viewModel: viewModel)
      }
      Divider()
      Button(viewModel.localized("menubar_open_vapor")) {
        openVaporAction()
        openWindow(id: mainWindowID)
      }
      if viewModel.state.crashLoopPaused {
        Button(viewModel.localized("menubar_acknowledge_crash_loop_pause")) {
          viewModel.acknowledgeCrashLoopPause()
        }
        ActionFailureNotice(viewModel: viewModel, actions: [.acknowledgeCrashLoop])
      } else {
        Button(viewModel.localized("menubar_toggle_auto_launch")) {
          viewModel.toggleAutoLaunch()
        }
        ActionFailureNotice(viewModel: viewModel, actions: [.startAtLogin, .bootstrap])
      }
      Button(viewModel.localized("menubar_sync_now")) {
        viewModel.syncNow()
      }
      .disabled(!viewModel.state.daemonIsReachable)
      .help(viewModel.localized("sync_now_hint"))
      ActionFailureNotice(viewModel: viewModel, actions: [.syncNow])
      Button(viewModel.localized("menubar_restart_daemon")) {
        viewModel.restartDaemon()
      }
      .disabled(!viewModel.state.canRestart)
      .help(viewModel.localized("restart_needs_auto_launch_hint"))
      ActionFailureNotice(viewModel: viewModel, actions: [.restart])
      Divider()
      Button(viewModel.localized("menubar_quit_vapor")) {
        quitVaporAction()
      }
    }
    .padding(14)
    .frame(width: 280)
    .environment(\.isInMenu, true)
  }
}
