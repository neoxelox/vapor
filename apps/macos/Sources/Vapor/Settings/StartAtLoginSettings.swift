import SwiftUI
import VaporCore
import VaporShell

struct StartAtLoginSettings: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Toggle(viewModel.localized("settings_start_at_login"), isOn: autoLaunchBinding)
      .accessibilityIdentifier(AccessibilityID.Settings.autoLaunch)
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
