import SwiftUI
import VaporCore
import VaporShell

/// Why the last action did not work, next to its control. Empty while
/// the failure is of none of `actions`.
struct ActionFailureNotice: View {
  @ObservedObject var viewModel: AppShellViewModel
  let actions: [ShellAction]

  var body: some View {
    if let failure = viewModel.state.actionFailure, actions.contains(failure.action) {
      ActionFailureText(viewModel: viewModel, failure: failure)
    }
  }
}

/// What did not happen, and why.
struct ActionFailureText: View {
  let viewModel: AppShellViewModel
  let failure: ActionFailure
  @Environment(\.isInMenu) private var isInMenu

  var body: some View {
    let sentence = viewModel.localized(failure.action.failureLocalizationKey, failure.reason)
    if isInMenu {
      ForEach(Array(MenuText.lines(of: sentence).enumerated()), id: \.offset) { _, line in
        Text(line)
      }
    } else {
      Text(sentence)
        .font(.caption)
        .foregroundStyle(Color.vaporPrimary)
        .fixedSize(horizontal: false, vertical: true)
        .textSelection(.enabled)
        .accessibilityIdentifier(AccessibilityID.Notice.actionFailure)
    }
  }
}
