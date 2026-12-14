import SwiftUI
import VaporCore
import VaporShell

struct SettingsView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Form {
      ConfigurationIssueSection(viewModel: viewModel)
      StartAtLoginSettings(
        viewModel: viewModel, identifier: AccessibilityID.Settings.autoLaunch)
      IgnoreSettings(viewModel: viewModel)
      LanguageSettings(viewModel: viewModel)
      BackgroundServiceSettings(viewModel: viewModel)
      Divider()
      UninstallSettings(viewModel: viewModel)
    }
    .disabled(!viewModel.mayUseTheRuntimeDirectory)
    .padding(24)
    .frame(width: 420)
  }
}
