import SwiftUI
import VaporCore
import VaporShell

/// Start at login and the language, on one card. It is the same card in
/// Settings and on the last page of the first setup.
struct GeneralSettings<More: View>: View {
  @ObservedObject var viewModel: AppShellViewModel
  @Binding var startsAtLogin: Bool
  /// What sync does while the switch is off.
  let offHint: String
  let startAtLoginID: String
  let languageID: String
  /// The rows that only one of the two places has.
  @ViewBuilder let more: More

  var body: some View {
    RowGroup {
      SwitchRow(
        title: viewModel.localized("settings_start_at_login"),
        caption: viewModel.localized(startsAtLogin ? "settings_start_at_login_detail" : offHint),
        captionID: startsAtLogin ? "" : AccessibilityID.Notice.startAtLoginOff,
        identifier: startAtLoginID, isOn: $startsAtLogin)
      // Why the last change did not work, and that macOS blocks the login
      // item.
      ActionFailureNotice(viewModel: viewModel, actions: [.startAtLogin, .bootstrap])
      LoginItemNote(viewModel: viewModel)
      LabeledContent(viewModel.localized("settings_language")) {
        Picker(viewModel.localized("settings_language"), selection: language) {
          ForEach(viewModel.availableLanguageCodes, id: \.self) { code in
            Text(name(of: code)).tag(code)
          }
        }
        .rowPicker()
        .accessibilityIdentifier(languageID)
      }
      ActionFailureNotice(viewModel: viewModel, actions: [.language])
      more
    }
    .labeledContentStyle(RowLabeledContentStyle())
    .multilineTextAlignment(.leading)
  }

  /// The language by the name that it has in itself.
  private func name(of code: String) -> String {
    let locale = Locale(identifier: code)
    return locale.localizedString(forIdentifier: code)?.capitalized(with: locale) ?? code
  }

  private var language: Binding<String> {
    Binding(
      // The language in use: the one of `vapor.json` can have no catalog,
      // and then no item of the picker is its own.
      get: { viewModel.state.effectiveLanguageCode },
      set: { viewModel.setLanguage($0) }
    )
  }
}

/// The theme of the app. "Auto" follows macOS.
struct AppearanceRow: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    let title = viewModel.localized("settings_appearance")
    LabeledContent(title) {
      Picker(
        title,
        selection: Binding(
          get: { viewModel.appearance }, set: { viewModel.setAppearance($0) })
      ) {
        ForEach(AppAppearance.allCases, id: \.self) { appearance in
          Text(viewModel.localized("appearance_\(appearance.rawValue)")).tag(appearance)
        }
      }
      .rowPicker()
      .accessibilityIdentifier(AccessibilityID.Settings.appearance)
    }
  }
}
