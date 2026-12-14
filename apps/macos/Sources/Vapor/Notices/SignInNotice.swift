import SwiftUI
import VaporCore
import VaporShell

/// Shown while a provider refused the sign-in of a profile: what
/// happened, that nothing is lost, and the button that opens the consent
/// page. Each profile has its own button. The daemon notices the new
/// sign-in by itself, so a notice clears on a later read of its status
/// and, until then, says that the sign-in is stored.
struct SignInNotice: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    let requests = viewModel.state.signInRequired
    ForEach(requests, id: \.profileId) { request in
      SignInRow(viewModel: viewModel, request: request)
    }
    if requests.contains(where: { viewModel.state.signIns[$0.profileId] != .stored }) {
      Text(viewModel.localized("sign_in_required_detail"))
        .font(.caption2)
        .foregroundStyle(.secondary)
    }
  }
}

/// The sign-in of one profile.
private struct SignInRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let request: SignInRequest

  var body: some View {
    let progress = viewModel.state.signIns[request.profileId]
    VStack(alignment: .leading, spacing: 4) {
      if progress == .stored {
        Text(viewModel.localized("sign_in_stored_format", providerName))
          .font(.caption)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier(AccessibilityID.Notice.signInProgress)
      } else {
        Text(requiredText)
          .font(.caption)
          .foregroundStyle(Color.vaporPrimary)
          .accessibilityIdentifier(AccessibilityID.Notice.signIn)
        SignInControls(
          viewModel: viewModel, profile: request.profileId,
          buttonIdentifier: AccessibilityID.Notice.signInButton,
          progressIdentifier: AccessibilityID.Notice.signInProgress
        )
        .controlSize(.small)
      }
    }
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier(AccessibilityID.Notice.signInProfile(request.profileId))
  }

  private var providerName: String {
    VaporConstants.Provider.displayName(forKind: request.providerKind)
  }

  private var requiredText: String {
    if let profileName = request.profileName {
      return viewModel.localized("sign_in_required_profile_format", providerName, profileName)
    }
    return viewModel.localized("sign_in_required_format", providerName)
  }
}

/// The sign-in button of a profile and what its sign-in says while it
/// runs: one view, so the notice of the main window and Settings never
/// differ. The button stays on while the browser waits: the user may
/// have closed the page, and a press starts the sign-in again.
struct SignInControls: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: String
  let buttonIdentifier: String
  let progressIdentifier: String

  var body: some View {
    let progress = viewModel.state.signIns[profile]
    if progress == .waitsForBrowser {
      Text(viewModel.localized("sign_in_waiting_for_browser"))
        .font(.caption)
        .foregroundStyle(.secondary)
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityIdentifier(progressIdentifier)
    }
    Button(
      viewModel.localized(progress == .waitsForBrowser ? "sign_in_again_button" : "sign_in_button")
    ) {
      viewModel.signIn(profile: profile)
    }
    .help(viewModel.localized("sign_in_hint"))
    .accessibilityIdentifier(buttonIdentifier)
    if case .failed(let failure) = progress {
      ActionFailureText(viewModel: viewModel, failure: failure)
    }
  }
}
