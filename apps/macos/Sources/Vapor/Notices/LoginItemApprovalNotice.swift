import SwiftUI
import VaporCore
import VaporShell

/// Shown when macOS blocks the login item: the toggle alone would
/// claim "starts at login" while the app never launches. Follows the
/// HIG guidance pattern: a short explanation plus a direct path to
/// the System Settings pane that resolves it.
struct LoginItemApprovalNotice: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if viewModel.state.loginItemRequiresApproval {
      VStack(alignment: .leading, spacing: 4) {
        Text(viewModel.localized("login_item_requires_approval_detail"))
          .font(.caption)
          .foregroundStyle(Color.vaporPrimary)
          .accessibilityIdentifier(AccessibilityID.Notice.loginItemApproval)
        Button(viewModel.localized("login_item_open_settings")) {
          viewModel.openLoginItemSettings()
        }
        .controlSize(.small)
        .accessibilityIdentifier(AccessibilityID.Notice.openLoginItemSettings)
      }
    }
  }
}
