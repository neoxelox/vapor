import SwiftUI
import VaporCore
import VaporShell

/// Shown on the Dashboard while `vapor.json` cannot be read: which file
/// was kept, why, and that the defaults are in use. Empty otherwise.
struct ConfigurationIssueNotice: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if let configurationIssuePath = viewModel.state.configurationIssuePath,
      let configurationIssueReason = viewModel.state.configurationIssueReason
    {
      GroupBox(viewModel.localized("config_issue_group")) {
        VStack(alignment: .leading, spacing: 6) {
          Text(viewModel.localized("config_issue_preserved_file_format", configurationIssuePath))
            .font(.subheadline)
            .accessibilityIdentifier(AccessibilityID.Dashboard.configurationIssue)
          Text(configurationIssueReason)
            .font(.caption)
            .foregroundStyle(.secondary)
          Text(viewModel.localized("config_issue_using_defaults"))
            .font(.caption)
            .foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
      }
    }
  }
}

/// The same notice as a section of the Settings form.
struct ConfigurationIssueSection: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if let configurationIssuePath = viewModel.state.configurationIssuePath,
      let configurationIssueReason = viewModel.state.configurationIssueReason
    {
      Section(viewModel.localized("config_issue_group")) {
        Text(viewModel.localized("config_issue_preserved_file_format", configurationIssuePath))
        Text(configurationIssueReason)
          .font(.caption)
          .foregroundStyle(.secondary)
        Text(viewModel.localized("config_issue_using_defaults"))
          .font(.caption)
          .foregroundStyle(.secondary)
      }
    }
  }
}
