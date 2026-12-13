import SwiftUI
import VaporCore
import VaporShell

/// The questions waiting on the user (conflicts included), as counted
/// by the daemon's status, and the way to them. Empty when nothing is
/// waiting.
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
        Button(viewModel.localized("attention_show_decisions")) {
          viewModel.showOpenQuestions()
        }
        .controlSize(.small)
        .accessibilityIdentifier(AccessibilityID.Notice.showDecisions)
      }
    }
  }
}
