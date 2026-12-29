import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// A removal of a profile that is not over, and why.
struct RemovalRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let removal: OpenRemoval

  var body: some View {
    HStack(spacing: 12) {
      VStack(alignment: .leading, spacing: 2) {
        Text(viewModel.localized("profiles_settings_removal_format", removal.name))
        SettingsCaption(text: removal.waitsFor.message.asSubtitle)
        if removal.isIDTaken {
          SettingsCaption(
            text: viewModel.localized("profiles_settings_removal_id_taken"),
            identifier: AccessibilityID.Settings.removalIDTaken(removal.id))
        }
        ActionFailureNotice(viewModel: viewModel, actions: [.removeProfile], profile: removal.id)
      }
      Spacer(minLength: 12)
      Button(viewModel.localized("try_again")) { viewModel.retryRemoval(removal) }
        .disabled(viewModel.profilesPane.isBusy(removal.id) || removal.isIDTaken)
        .accessibilityIdentifier(AccessibilityID.Settings.retryRemoval(removal.id))
    }
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier(AccessibilityID.Settings.removalRow(removal.id))
  }
}

/// What the last removal did, and where the files that Vapor removed for
/// that profile still are.
struct RemovedProfileSection: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if let removed = viewModel.profilesPane.removed {
      RowGroup {
        VStack(alignment: .leading, spacing: 2) {
          Text(viewModel.localized("profiles_settings_removed_format", removed.name))
            .fontWeight(.semibold)
          SettingsCaption(text: viewModel.whereFilesStay(after: removed))
          if let waits = removed.waitsFor {
            SettingsCaption(
              text: viewModel.localized("profiles_settings_removed_waits_format", waits.message))
          }
        }
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier(AccessibilityID.Settings.removed)
        ForEach(Array(removed.trash.enumerated()), id: \.offset) { index, folder in
          trashRow(folder, index)
        }
        ForEach(removed.unreadTrash, id: \.self) { place in
          SettingsCaption(
            text: viewModel.localized(
              "profiles_settings_removed_unread_format", place.path, place.reason))
        }
      }
    }
  }

  private func trashRow(_ folder: RemovedTrashFolder, _ index: Int) -> some View {
    let isEmptied = folder.isEmptiedByVapor(vaporDirectoryPath: viewModel.state.vaporDirectoryPath)
    return HStack(spacing: 12) {
      VStack(alignment: .leading, spacing: 2) {
        Text(viewModel.localized("profiles_settings_removed_trash"))
          .help(folder.path)
        SettingsCaption(
          text: viewModel.localized(
            isEmptied
              ? "profiles_settings_removed_trash_purged" : "profiles_settings_removed_trash_kept"))
      }
      Spacer(minLength: 12)
      Button(viewModel.localized("profiles_settings_show_in_finder")) {
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: folder.path)])
      }
      .accessibilityIdentifier(AccessibilityID.Settings.showRemovedTrash(index))
    }
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier(AccessibilityID.Settings.removedTrash(index))
  }
}
