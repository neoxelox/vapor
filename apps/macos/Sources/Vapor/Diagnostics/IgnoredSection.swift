import SwiftUI
import VaporCore
import VaporShell

/// What does not sync in the local folder of the selected profile, and
/// the rule or the disk that keeps it out.
struct IgnoredSection: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Section(viewModel.localized("diagnostics_ignored")) {
      HStack {
        Text(viewModel.ignoredCountText)
          .accessibilityIdentifier(AccessibilityID.Diagnostics.ignoredCount)
        Spacer()
        Button(viewModel.localized("diagnostics_refresh")) { viewModel.readIgnoredAgain() }
          .accessibilityIdentifier(AccessibilityID.Diagnostics.ignoredRefresh)
        Button(viewModel.localized("diagnostics_edit_rules")) { viewModel.openSettings() }
          .accessibilityIdentifier(AccessibilityID.Diagnostics.editRules)
      }
      switch viewModel.ignoredContent {
      case .reading:
        DiagnosticsReading(
          text: viewModel.localized("diagnostics_ignored_reading"),
          identifier: AccessibilityID.Diagnostics.ignoredReading)
      case .unreadable(let reason):
        DiagnosticsNote(
          text: viewModel.localized("diagnostics_ignored_unreadable_format", reason),
          identifier: AccessibilityID.Diagnostics.ignoredUnreadable, isWarning: true)
      case .paths(let rows, let isCut, let daemonAnswered, let notListed):
        if rows.isEmpty {
          DiagnosticsNote(
            text: viewModel.localized("diagnostics_ignored_none"),
            identifier: AccessibilityID.Diagnostics.ignoredNone)
        } else {
          list(rows)
        }
        if isCut {
          DiagnosticsNote(
            text: viewModel.localized("diagnostics_ignored_cut_format", Int64(rows.count)),
            identifier: AccessibilityID.Diagnostics.ignoredCut)
        }
        if !daemonAnswered {
          DiagnosticsNote(
            text: viewModel.localized("diagnostics_ignored_no_daemon"),
            identifier: AccessibilityID.Diagnostics.ignoredNoDaemon)
        }
        if notListed > 0 {
          DiagnosticsNote(
            text: notListed == 1
              ? viewModel.localized("diagnostics_ignored_not_listed_one")
              : viewModel.localized("diagnostics_ignored_not_listed_format", Int64(notListed)),
            identifier: AccessibilityID.Diagnostics.ignoredNotListed)
        }
      }
    }
  }

  /// The pane shows this many paths at most, so that the sections
  /// below stay a short scroll away. `vapor ignored` lists them all.
  static let shownRows = 100

  @ViewBuilder
  private func list(_ rows: [AppShellViewModel.IgnoredRow]) -> some View {
    // Rows of the pane, not a table: the wheel over a table in the pane
    // moved the pane and left the rows below out of reach.
    ForEach(rows.prefix(Self.shownRows)) { row in
      HStack(spacing: 12) {
        Label {
          Text(row.shownPath)
            .lineLimit(1)
            .truncationMode(.middle)
            .help(row.path)
            .accessibilityIdentifier(AccessibilityID.Diagnostics.ignoredPath(row.shownPath))
        } icon: {
          Image(systemName: row.rule == nil ? "externaldrive" : row.isFolder ? "folder" : "doc")
            .foregroundStyle(.secondary)
            .accessibilityHidden(true)
        }
        Spacer(minLength: 12)
        Text(viewModel.ignoredCauseText(row))
          .foregroundStyle(.secondary)
          .lineLimit(1)
          .truncationMode(.middle)
          .accessibilityIdentifier(AccessibilityID.Diagnostics.ignoredCause(row.shownPath))
      }
    }
    if rows.count > Self.shownRows {
      DiagnosticsNote(
        text: viewModel.localized("diagnostics_ignored_more_format", Int64(Self.shownRows)),
        identifier: AccessibilityID.Diagnostics.ignoredMore)
    }
  }
}
