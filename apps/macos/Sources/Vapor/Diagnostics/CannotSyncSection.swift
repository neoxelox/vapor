import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// Each file of the selected profile that cannot sync, and why: what
/// waits until Vapor can read its ignore rules, then the files that
/// Vapor tries again, then the ones that it stopped trying.
struct CannotSyncSection: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Section(viewModel.localized("diagnostics_cannot_sync")) {
      switch viewModel.cannotSyncContent {
      case .reading:
        DiagnosticsReading(
          text: viewModel.localized("diagnostics_cannot_sync_reading"),
          identifier: AccessibilityID.Diagnostics.cannotSyncReading)
      case .unreadable(let reason):
        DiagnosticsNote(
          text: viewModel.localized("diagnostics_cannot_sync_unreadable_format", reason),
          identifier: AccessibilityID.Diagnostics.cannotSyncUnreadable, isWarning: true)
      case .none:
        DiagnosticsNote(
          text: viewModel.localized("diagnostics_cannot_sync_none"),
          identifier: AccessibilityID.Diagnostics.cannotSyncNone)
      case .profileProblem(let reason):
        DiagnosticsNote(
          text: viewModel.localized("diagnostics_cannot_sync_profile_problem_format", reason),
          identifier: AccessibilityID.Diagnostics.cannotSyncProfileProblem, isWarning: true)
      case .profileDoesNotSync:
        DiagnosticsNote(
          text: viewModel.localized("diagnostics_cannot_sync_profile_does_not_sync"),
          identifier: AccessibilityID.Diagnostics.cannotSyncProfileProblem)
      case .files(let held, let waiting, let stopped, let count, let isCut, let unread):
        header(count: count)
        ForEach(unread, id: \.self) { reason in
          DiagnosticsNote(
            text: viewModel.localized("diagnostics_cannot_sync_unread_format", reason),
            identifier: AccessibilityID.Diagnostics.cannotSyncUnreadable, isWarning: true)
        }
        if !held.isEmpty {
          group("diagnostics_cannot_sync_held")
            .accessibilityIdentifier(AccessibilityID.Diagnostics.cannotSyncHeld)
          ForEach(held) { CannotSyncRow(viewModel: viewModel, file: $0) }
        }
        if !waiting.isEmpty {
          group("diagnostics_cannot_sync_waiting")
          ForEach(waiting) { CannotSyncRow(viewModel: viewModel, file: $0) }
        }
        if !stopped.isEmpty {
          group("diagnostics_cannot_sync_stopped")
          ForEach(stopped) { CannotSyncRow(viewModel: viewModel, file: $0) }
          DiagnosticsNote(
            text: viewModel.localized("diagnostics_stopped_note"),
            identifier: AccessibilityID.Diagnostics.stoppedNote)
        }
        if isCut {
          DiagnosticsNote(
            text: viewModel.localized(
              "diagnostics_cannot_sync_cut_format",
              Int64(held.count + waiting.count + stopped.count)),
            identifier: AccessibilityID.Diagnostics.cannotSyncCut)
        }
      }
    }
  }

  /// The count, and the one action on every file of the profile.
  private func header(count: UInt64?) -> some View {
    VStack(alignment: .leading, spacing: 4) {
      HStack {
        Text(viewModel.cannotSyncCountText(count))
          .font(.headline)
          .accessibilityIdentifier(AccessibilityID.Diagnostics.cannotSyncCount)
        Spacer()
        Button(viewModel.localized("diagnostics_try_again_now")) { viewModel.tryAgainNow() }
          .disabled(!viewModel.state.daemonIsReachable || viewModel.state.scanIsRunning)
          .accessibilityIdentifier(AccessibilityID.Diagnostics.tryAgainNow)
      }
      ActionFailureNotice(
        viewModel: viewModel, actions: [.syncNow], profile: viewModel.selectedProfile?.id)
    }
  }

  private func group(_ key: String) -> some View {
    Text(viewModel.localized(key))
      .font(.subheadline)
      .foregroundStyle(.secondary)
  }
}

/// One file: its name, its path in the profile, why it cannot sync, and
/// what was tried.
private struct CannotSyncRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let file: CannotSyncFile

  var body: some View {
    let name = (file.path as NSString).lastPathComponent
    let shownPath = AppShellViewModel.shown(file.path, under: viewModel.selectedProfile?.localRoot)
    HStack(alignment: .top, spacing: 10) {
      Image(systemName: file.isFolder ? "folder" : "doc")
        .foregroundStyle(.secondary)
        .accessibilityHidden(true)
      VStack(alignment: .leading, spacing: 3) {
        Text(name)
          .lineLimit(1)
          .truncationMode(.middle)
          .help(file.path)
          .accessibilityIdentifier(AccessibilityID.Diagnostics.cannotSyncFile(file.id))
        // A file at the top of the local folder has no more to say.
        if shownPath != name {
          Text(shownPath)
            .font(.callout)
            .foregroundStyle(.secondary)
            .lineLimit(1)
            .truncationMode(.middle)
        }
        Text(file.reason)
          .font(.callout)
          .textSelection(.enabled)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier(AccessibilityID.Diagnostics.cannotSyncReason(file.id))
        Text(viewModel.triesText(of: file))
          .font(.caption)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier(AccessibilityID.Diagnostics.cannotSyncWhen(file.id))
      }
      Spacer(minLength: 12)
      if viewModel.isOnThisDevice(file.path) {
        Button(viewModel.localized("diagnostics_show_in_finder")) { showInFinder() }
          .accessibilityIdentifier(AccessibilityID.Diagnostics.showInFinder(file.id))
      }
    }
    .padding(.vertical, 2)
  }

  /// A file that is gone shows its nearest folder that is still there.
  private func showInFinder() {
    var url = URL(fileURLWithPath: file.path)
    while !FileManager.default.fileExists(atPath: url.path), url.pathComponents.count > 1 {
      url.deleteLastPathComponent()
    }
    NSWorkspace.shared.activateFileViewerSelecting([url])
  }
}
