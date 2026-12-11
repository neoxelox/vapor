import SwiftUI
import VaporCore
import VaporShell

/// The questions waiting on the user (conflicts included), as counted
/// by the daemon's status. Empty when nothing is waiting. The count is
/// the signal; the CLI is the place to answer until the app has a pane.
struct UserActionNotice: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    let decisions = viewModel.state.decisions
    if decisions > 0 {
      VStack(alignment: .leading, spacing: 4) {
        Text(
          decisions == 1
            ? viewModel.localized("attention_decision_one")
            : viewModel.localized("attention_decisions_format", Int64(decisions))
        )
        .font(.caption)
        .foregroundStyle(Color.vaporPrimary)
        .accessibilityIdentifier(AccessibilityID.Notice.decisions)
        Text(viewModel.localized("attention_cli_hint"))
          .font(.caption2)
          .foregroundStyle(.secondary)
      }
    }
  }
}
