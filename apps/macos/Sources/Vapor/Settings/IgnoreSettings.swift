import SwiftUI
import VaporCore
import VaporShell

/// Which names sync never looks at: the ignore files of the folders, and
/// the user's own rules before and after them.
struct IgnoreSettings: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Toggle(viewModel.localized("settings_use_gitignore"), isOn: useGitignoreBinding)
      .accessibilityIdentifier(AccessibilityID.Settings.useGitignore)
    Toggle(viewModel.localized("settings_use_vaporignore"), isOn: useVaporignoreBinding)
      .accessibilityIdentifier(AccessibilityID.Settings.useVaporignore)
    ActionFailureNotice(viewModel: viewModel, actions: [.ignoreFiles])

    Section(viewModel.localized("settings_user_ignore_rules")) {
      VStack(alignment: .leading, spacing: 6) {
        Text(viewModel.localized("settings_pre_ignore_rules"))
          .font(.headline)
        Text(viewModel.localized("settings_pre_ignore_rules_help"))
          .font(.caption)
          .foregroundStyle(.secondary)
        TextEditor(text: preIgnoreRulesBinding)
          .font(.system(.body, design: .monospaced))
          .frame(minHeight: 110)
          .accessibilityIdentifier(AccessibilityID.Settings.preIgnoreRules)
      }

      VStack(alignment: .leading, spacing: 6) {
        Text(viewModel.localized("settings_post_ignore_rules"))
          .font(.headline)
        Text(viewModel.localized("settings_post_ignore_rules_help"))
          .font(.caption)
          .foregroundStyle(.secondary)
        TextEditor(text: postIgnoreRulesBinding)
          .font(.system(.body, design: .monospaced))
          .frame(minHeight: 110)
          .accessibilityIdentifier(AccessibilityID.Settings.postIgnoreRules)
      }

      Button(viewModel.localized("settings_save_ignore_rules")) {
        viewModel.saveIgnoreRuleSettings()
      }
      .disabled(!viewModel.hasPendingIgnoreRuleChanges)
      .accessibilityIdentifier(AccessibilityID.Settings.saveIgnoreRules)
      ActionFailureNotice(viewModel: viewModel, actions: [.ignoreRules])

      Text(viewModel.localized("settings_ignore_rules_apply_note"))
        .font(.caption)
        .foregroundStyle(.secondary)
    }
  }

  private var useGitignoreBinding: Binding<Bool> {
    Binding(
      get: { viewModel.state.useGitignore },
      set: { viewModel.setUseGitignore($0) }
    )
  }

  private var useVaporignoreBinding: Binding<Bool> {
    Binding(
      get: { viewModel.state.useVaporignore },
      set: { viewModel.setUseVaporignore($0) }
    )
  }

  private var preIgnoreRulesBinding: Binding<String> {
    Binding(
      get: { viewModel.state.preIgnoreRules },
      set: { viewModel.updatePreIgnoreRulesDraft($0) }
    )
  }

  private var postIgnoreRulesBinding: Binding<String> {
    Binding(
      get: { viewModel.state.postIgnoreRules },
      set: { viewModel.updatePostIgnoreRulesDraft($0) }
    )
  }
}
