import SwiftUI
import VaporCore
import VaporShell

/// Shown while a provider refused the sign-in: what happened, that
/// nothing is lost, and the button that opens the consent page. The
/// daemon notices the new sign-in by itself, so the notice clears on a
/// later status read rather than when the button returns.
struct SignInNotice: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if let providerName = viewModel.state.signInProviderName {
      VStack(alignment: .leading, spacing: 4) {
        Text(viewModel.localized("sign_in_required_format", providerName))
          .font(.caption)
          .foregroundStyle(Color.vaporPrimary)
          .accessibilityIdentifier(AccessibilityID.Notice.signIn)
        Text(viewModel.localized("sign_in_required_detail"))
          .font(.caption2)
          .foregroundStyle(.secondary)
        Button(
          viewModel.localized(
            viewModel.state.signInInProgress ? "sign_in_waiting_for_browser" : "sign_in_button"
          )
        ) {
          viewModel.signIn()
        }
        .controlSize(.small)
        .disabled(viewModel.state.signInInProgress)
        .help(viewModel.localized("sign_in_hint"))
        .accessibilityIdentifier(AccessibilityID.Notice.signInButton)
        ActionFailureNotice(viewModel: viewModel, actions: [.signIn])
      }
    }
  }
}
