import SwiftUI
import VaporCore
import VaporShell

/// Shown on the first page of Settings while `vapor.json` cannot be read:
/// the switches may show something else than the file holds.
struct ConfigurationIssueSection: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if let reason = viewModel.state.configurationIssueReason {
      RowGroup {
        HStack(alignment: .top, spacing: Design.Space.small) {
          IconImage(.warning)
            .foregroundStyle(Color.vaporAccentText)
          VStack(alignment: .leading, spacing: 2) {
            Text(viewModel.localized("config_issue_settings_differ"))
              .accessibilityIdentifier(AccessibilityID.Overview.configurationIssue)
            Text(reason)
              .font(Design.Font.note)
              .foregroundStyle(Color.vaporSecondary)
              .textSelection(.enabled)
              .accessibilityIdentifier(AccessibilityID.Overview.configurationIssueReason)
          }
          .fixedSize(horizontal: false, vertical: true)
        }
      }
    }
  }
}
