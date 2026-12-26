import SwiftUI
import VaporCore
import VaporShell

/// Why the last action did not work, next to its control. Empty while
/// the failure is of none of `actions`, or of another profile than the
/// control is for.
struct ActionFailureNotice: View {
  @ObservedObject var viewModel: AppShellViewModel
  let actions: [ShellAction]
  /// `nil` for a control of the whole install.
  var profile: String?

  var body: some View {
    if let failure = viewModel.state.actionFailure, actions.contains(failure.action),
      failure.profileId == profile
    {
      ActionFailureText(viewModel: viewModel, failure: failure)
    }
  }
}

/// What did not happen, and why. The sign has the colour, because small
/// text in it is hard to read.
struct ActionFailureText: View {
  let viewModel: AppShellViewModel
  let failure: ActionFailure

  var body: some View {
    HStack(alignment: .top, spacing: 6) {
      IconImage(.attention, size: 15)
        .foregroundStyle(Color.vaporAccentText)
      Text(viewModel.localized(failure.action.failureLocalizationKey, failure.reason))
        .multilineTextAlignment(.leading)
        .fixedSize(horizontal: false, vertical: true)
        .textSelection(.enabled)
        .accessibilityIdentifier(AccessibilityID.Notice.actionFailure)
    }
    .font(Design.Font.note)
  }
}
