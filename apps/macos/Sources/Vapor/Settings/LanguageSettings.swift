import SwiftUI
import VaporCore
import VaporShell

struct LanguageSettings: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Picker(viewModel.localized("settings_language"), selection: languageBinding) {
      ForEach(viewModel.availableLanguageCodes, id: \.self) { code in
        Text(code).tag(code)
      }
    }
    .accessibilityIdentifier(AccessibilityID.Settings.language)
    ActionFailureNotice(viewModel: viewModel, actions: [.language])
  }

  private var languageBinding: Binding<String> {
    Binding(
      // The language in use: the one of `vapor.json` can have no catalog,
      // and then no item of the picker is its own.
      get: { viewModel.state.effectiveLanguageCode },
      set: { viewModel.setLanguage($0) }
    )
  }
}
