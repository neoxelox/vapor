import SwiftUI
import VaporCore
import VaporShell

/// The start-at-login switch with what belongs under it: what off means,
/// why the last change did not work, and that macOS blocks the login
/// item. Every window that has the switch shows this view.
struct StartAtLoginSettings: View {
  @ObservedObject var viewModel: AppShellViewModel
  /// The accessibility identifier of the switch in this window.
  let identifier: String

  var body: some View {
    let isOn = viewModel.state.autoLaunchEnabled
    let offHint = viewModel.localized("start_at_login_off_hint")
    Toggle(viewModel.localized("settings_start_at_login"), isOn: autoLaunchBinding)
      .help(isOn ? offHint : "")
      .accessibilityIdentifier(identifier)
    if !isOn {
      Text(offHint)
        .font(.caption)
        .foregroundStyle(.secondary)
        .accessibilityIdentifier(AccessibilityID.Notice.startAtLoginOff)
    }
    ActionFailureNotice(viewModel: viewModel, actions: [.startAtLogin, .bootstrap])
    LoginItemApprovalNotice(viewModel: viewModel)
  }

  private var autoLaunchBinding: Binding<Bool> {
    Binding(
      get: { viewModel.state.autoLaunchEnabled },
      set: { _ in viewModel.toggleAutoLaunch() }
    )
  }
}
