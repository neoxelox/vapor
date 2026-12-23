import SwiftUI
import VaporCore
import VaporShell

/// Shown on the Overview and in Settings while `vapor.json` cannot be
/// read: which file was kept, why, and that Settings may show something
/// else. Empty otherwise.
struct ConfigurationIssueSection: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if let configurationIssuePath = viewModel.state.configurationIssuePath,
      let configurationIssueReason = viewModel.state.configurationIssueReason
    {
      Section(viewModel.localized("config_issue_group")) {
        Text(viewModel.localized("config_issue_preserved_file_format", configurationIssuePath))
          .accessibilityIdentifier(AccessibilityID.Overview.configurationIssue)
        Text(configurationIssueReason)
          .font(.caption)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier(AccessibilityID.Overview.configurationIssueReason)
        Text(viewModel.localized("config_issue_settings_differ"))
          .font(.caption)
          .foregroundStyle(.secondary)
      }
    }
  }
}
