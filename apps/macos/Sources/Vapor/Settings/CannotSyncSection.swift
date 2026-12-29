import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// Why the whole selected profile does not sync, if it does not, and
/// each file of it that cannot sync, and why: what
/// waits until Vapor can read its ignore rules, then the files that
/// Vapor tries again, then the ones that it stopped trying.
struct CannotSyncSection: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    RowGroup(viewModel.localized("diagnostics_cannot_sync")) {
      if let hold = viewModel.profileHold {
        DiagnosticsNote(
          text: viewModel.holdText(hold),
          identifier: AccessibilityID.Diagnostics.cannotSyncProfileHold,
          isWarning: hold != .unknown)
      }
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
          text: viewModel.noFileText,
          identifier: AccessibilityID.Diagnostics.cannotSyncNone)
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
          ForEach(held.prefix(shownRows)) { CannotSyncRow(viewModel: viewModel, file: $0) }
        }
        if !waiting.isEmpty {
          group("diagnostics_cannot_sync_waiting")
          ForEach(waiting.prefix(shownRows)) { CannotSyncRow(viewModel: viewModel, file: $0) }
        }
        if !stopped.isEmpty {
          group("diagnostics_cannot_sync_stopped")
          ForEach(stopped.prefix(shownRows)) { CannotSyncRow(viewModel: viewModel, file: $0) }
          DiagnosticsNote(
            text: viewModel.localized("diagnostics_stopped_note"),
            identifier: AccessibilityID.Diagnostics.stoppedNote)
        }
        let groups = [held.count, waiting.count, stopped.count]
        if isCut || groups.contains(where: { $0 > shownRows }) {
          DiagnosticsNote(
            text: viewModel.localized(
              "diagnostics_cannot_sync_cut_format",
              groups.reduce(Int64(0)) { $0 + Int64(min($1, shownRows)) }),
            identifier: AccessibilityID.Diagnostics.cannotSyncCut)
        }
      }
    }
  }

  /// The count, and the one action on every file of the profile.
  private func header(count: UInt64?) -> some View {
    VStack(alignment: .leading, spacing: 4) {
      HStack {
        // With a state that could not be read there is nothing to count.
        if count != 0 {
          Text(viewModel.cannotSyncCountText(count))
            .help(viewModel.exact(count ?? 0))
            .accessibilityIdentifier(AccessibilityID.Diagnostics.cannotSyncCount)
        }
        Spacer()
        if viewModel.homeState.canSyncNow {
          Button(viewModel.localized("diagnostics_try_again_now")) { viewModel.tryAgainNow() }
            .disabled(viewModel.homeState.scanIsRunning)
            .accessibilityIdentifier(AccessibilityID.Diagnostics.tryAgainNow)
        }
      }
      ActionFailureNotice(
        viewModel: viewModel, actions: [.syncNow], profile: viewModel.selectedProfile?.id)
    }
  }

  private func group(_ key: String) -> some View {
    SettingsCaption(text: viewModel.localized(key))
  }
}

/// One file: its name, the folder that it is in, and that Vapor cannot
/// sync it. The cause and the tries, in the words of the daemon, are one
/// click away.
private struct CannotSyncRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let file: CannotSyncFile
  @State private var isOpen = false

  var body: some View {
    let name = AppShellViewModel.name(of: file.path)
    let shownPath = AppShellViewModel.shown(file.path, under: viewModel.selectedProfile?.localRoot)
    let shortReason = viewModel.shortReason(of: file)
    let toggle = {
      withAnimation(.smooth(duration: 0.25)) { isOpen.toggle() }
    }
    VStack(alignment: .leading, spacing: 4) {
      HStack(spacing: Design.Space.small) {
        Button(action: toggle) {
          FileRow(name: name, isFolder: file.isFolder, detail: shortReason) {}
            .contentShape(Rectangle())
        }
        .buttonStyle(.row)
        .accessibilityOpens(
          "\(name), \(shortReason)",
          state: viewModel.localized(isOpen ? "row_open" : "row_closed"),
          identifier: AccessibilityID.Diagnostics.cannotSyncFile(file.id), toggle: toggle)
        if viewModel.isOnThisDevice(file.path) {
          Button(viewModel.localized("profiles_settings_show_in_finder")) { showInFinder() }
            .accessibilityIdentifier(AccessibilityID.Diagnostics.showInFinder(file.id))
        }
        RowChevron(isOpen: isOpen)
          .contentShape(Rectangle())
          .onTapGesture(perform: toggle)
          .accessibilityHidden(true)
      }
      if isOpen {
        details(shownPath: shownPath == name ? nil : shownPath)
      }
    }
  }

  /// `shownPath` is `nil` for a file at the top of the local folder, where
  /// it has no more to say than the name.
  private func details(shownPath: String?) -> some View {
    VStack(alignment: .leading, spacing: 4) {
      if let shownPath {
        SettingsCaption(text: shownPath)
      }
      SettingsCaption(
        text: file.reason, identifier: AccessibilityID.Diagnostics.cannotSyncReason(file.id))
      if let tries = viewModel.triesText(of: file) {
        SettingsCaption(
          text: tries, identifier: AccessibilityID.Diagnostics.cannotSyncWhen(file.id))
      }
    }
    .textSelection(.enabled)
    .frame(maxWidth: .infinity, alignment: .leading)
    .padding(.leading, FileRowMetrics.text)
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
