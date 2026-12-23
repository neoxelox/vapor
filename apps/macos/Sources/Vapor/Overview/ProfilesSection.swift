import Foundation
import SwiftUI
import VaporCore
import VaporShell

/// Every profile of the install, one row each.
struct ProfilesSection: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    // Before the first list there is nothing to say about the profiles.
    if let profiles = viewModel.profileSelection.profiles {
      Section(viewModel.localized("overview_profiles")) {
        if profiles.isEmpty {
          Text(viewModel.localized("overview_no_profile"))
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Overview.noProfile)
          Button(viewModel.localized("setup_open")) { viewModel.openSetup() }
            .accessibilityIdentifier(AccessibilityID.Overview.setUp)
        }
        ForEach(profiles) { profile in
          ProfileRow(viewModel: viewModel, profile: profile)
        }
      }
    }
  }
}

/// What a profile is, what it does now, and the pause of this profile
/// alone.
private struct ProfileRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile

  var body: some View {
    let state = viewModel.state(of: profile)
    HStack(alignment: .firstTextBaseline, spacing: 10) {
      Image(systemName: VaporConstants.Provider.symbolName(forKind: profile.providerKind))
        .foregroundStyle(.secondary)
        .accessibilityHidden(true)
      VStack(alignment: .leading, spacing: 4) {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
          Text(profile.name)
            .font(.headline)
            .accessibilityIdentifier(AccessibilityID.Overview.profileName(profile.id))
          Text(VaporConstants.Provider.displayName(forKind: profile.providerKind))
            .font(.subheadline)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Overview.profileProvider(profile.id))
        }
        Text(state.map(viewModel.stateLabel(of:)) ?? viewModel.localized("profile_disabled"))
          .font(.subheadline)
          .foregroundStyle(state?.needsUser == true ? Color.vaporPrimary : .primary)
          .accessibilityIdentifier(AccessibilityID.Overview.profileState(profile.id))
        if let state {
          Text(viewModel.stateReason(of: state))
            .font(.caption)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Overview.profileReason(profile.id))
        }
        folder(
          "profile_local_folder_format", profile.localRoot,
          AccessibilityID.Overview.profileLocalFolder(profile.id))
        folder(
          "profile_cloud_folder_format", profile.cloudRoot,
          AccessibilityID.Overview.profileCloudFolder(profile.id))
        ActionFailureNotice(
          viewModel: viewModel, actions: [.pause, .resume], profile: profile.id)
      }
      Spacer(minLength: 12)
      if let state {
        pauseControl(isPaused: state.isPaused)
      }
    }
    .accessibilityElement(children: .contain)
    .accessibilityLabel(profile.name)
    .accessibilityIdentifier(AccessibilityID.Overview.profile(profile.id))
  }

  private func pauseControl(isPaused: Bool) -> some View {
    Button(viewModel.localized(isPaused ? "profile_resume" : "profile_pause")) {
      if isPaused {
        viewModel.resumeSync(profile: profile.id)
      } else {
        viewModel.pauseSync(profile: profile.id)
      }
    }
    .controlSize(.small)
    .disabled(!viewModel.canPause(profile))
    .accessibilityIdentifier(AccessibilityID.Overview.profilePause(profile.id))
  }

  private func folder(_ key: String, _ path: String?, _ identifier: String) -> some View {
    let shown =
      path.map { ($0 as NSString).abbreviatingWithTildeInPath }
      ?? viewModel.localized("profile_folder_not_set")
    return Text(viewModel.localized(key, shown))
      .font(.caption)
      .foregroundStyle(.secondary)
      .lineLimit(1)
      .truncationMode(.middle)
      .help(path ?? "")
      .accessibilityIdentifier(identifier)
  }
}
