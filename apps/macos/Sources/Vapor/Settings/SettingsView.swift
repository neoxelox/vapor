import SwiftUI
import VaporCore
import VaporShell

struct SettingsView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Form {
      ConfigurationIssueSection(viewModel: viewModel)
      StartAtLoginSettings(viewModel: viewModel)
      IgnoreSettings(viewModel: viewModel)
      LanguageSettings(viewModel: viewModel)
      BackgroundServiceSettings(viewModel: viewModel)
    }
    .padding(24)
    .frame(width: 420)
  }
}
