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
  /// No card is around it.
  var standsAlone = false

  var body: some View {
    if let failure = viewModel.failure(of: actions, profile: profile) {
      if standsAlone {
        ActionFailureBanner(viewModel: viewModel, failure: failure)
      } else {
        ActionFailureText(viewModel: viewModel, failure: failure)
      }
    }
  }
}

/// The same on a card of its own, for a place with no card around it: a loose
/// line on a page looks like a fault of the page.
struct ActionFailureBanner: View {
  let viewModel: AppShellViewModel
  let failure: ActionFailure

  var body: some View {
    HomeNote(
      icon: .warning,
      text: viewModel.localized(failure.action.failureLocalizationKey, failure.reason),
      identifier: AccessibilityID.Notice.actionFailure)
  }
}

/// What did not happen, and why, on the card of its control. The sign has the
/// colour, because small text in it is hard to read.
struct ActionFailureText: View {
  let viewModel: AppShellViewModel
  let failure: ActionFailure

  var body: some View {
    HStack(alignment: .top, spacing: 6) {
      IconImage(.attention, size: 15)
        .foregroundStyle(Color.vaporAccent)
      Text(viewModel.localized(failure.action.failureLocalizationKey, failure.reason))
        .multilineTextAlignment(.leading)
        .fixedSize(horizontal: false, vertical: true)
        .textSelection(.enabled)
        .accessibilityIdentifier(AccessibilityID.Notice.actionFailure)
    }
    .font(Design.Font.note)
    .fontWeight(.regular)
  }
}
