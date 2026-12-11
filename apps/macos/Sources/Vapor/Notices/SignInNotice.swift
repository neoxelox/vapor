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
        if progress == .waitsForBrowser {
          Text(viewModel.localized("sign_in_waiting_for_browser"))
            .font(.caption)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Notice.signInProgress)
        }
        Button(
          viewModel.localized(
            progress == .waitsForBrowser ? "sign_in_again_button" : "sign_in_button")
        ) {
          viewModel.signIn(profile: request.profileId)
        }
        .controlSize(.small)
        .help(viewModel.localized("sign_in_hint"))
        .accessibilityIdentifier(AccessibilityID.Notice.signInButton)
        if case .failed(let failure) = progress {
          ActionFailureText(viewModel: viewModel, failure: failure)
        }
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
