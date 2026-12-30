import SwiftUI
import VaporCore
import VaporShell

/// What never syncs: the ignore files of the folders, the rules of the
/// user, and what they leave out now.
struct IgnoredPage: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    SettingsScreen(viewModel: viewModel, title: viewModel.localized("settings_ignored")) {
      if viewModel.selectedProfile != nil {
        // A folder whose rules cannot be read waits for the user.
        UnreadRulesSection(viewModel: viewModel)
      }
      RowGroup {
        SwitchRow(
          title: viewModel.localized("settings_use_gitignore"),
          identifier: AccessibilityID.Settings.useGitignore, isOn: useGitignoreBinding)
        SwitchRow(
          title: viewModel.localized("settings_use_vaporignore"),
          identifier: AccessibilityID.Settings.useVaporignore, isOn: useVaporignoreBinding)
        ActionFailureNotice(viewModel: viewModel, actions: [.ignoreFiles])
      } header: {
        SettingsCaption(text: viewModel.localized("settings_ignored_detail"))
      }
      RowGroup {
        editor(
          "settings_pre_ignore_rules", "settings_pre_ignore_rules_help", preIgnoreRulesBinding,
          height: 120, AccessibilityID.Settings.preIgnoreRules)
        editor(
          "settings_post_ignore_rules", "settings_post_ignore_rules_help", postIgnoreRulesBinding,
          height: 64, AccessibilityID.Settings.postIgnoreRules)
        HStack {
          ActionFailureNotice(viewModel: viewModel, actions: [.ignoreRules])
          Spacer()
          Button(viewModel.localized("settings_save_ignore_rules")) {
            viewModel.saveIgnoreRuleSettings()
          }
          .disabled(!viewModel.hasPendingIgnoreRuleChanges)
          .accessibilityIdentifier(AccessibilityID.Settings.saveIgnoreRules)
        }
      }
      if viewModel.selectedProfile != nil {
        IgnoredNowSection(viewModel: viewModel)
      }
    }
    .readsDiagnostics(viewModel, page: .ignored)
    // A window that shows again after it was covered appears no second
    // time, so only an open of the page walks the folder again.
    .onAppear { viewModel.diagnosticsOpened() }
  }

  private func editor(
    _ titleKey: String, _ helpKey: String, _ text: Binding<String>, height: CGFloat,
    _ identifier: String
  ) -> some View {
    VStack(alignment: .leading, spacing: 6) {
      RowTitle(viewModel.localized(titleKey))
      SettingsCaption(text: viewModel.localized(helpKey))
      TextEditor(text: text)
        .font(.system(size: 12, design: .monospaced))
        .scrollContentBackground(.hidden)
        .padding(Design.Space.small)
        .frame(height: height)
        .background(Color.vaporPanel, in: squircle(Design.Radius.row))
        .overlay { squircle(Design.Radius.row).strokeBorder(Color.vaporLine, lineWidth: 0.5) }
        .accessibilityLabel(viewModel.localized(titleKey))
        .accessibilityIdentifier(identifier)
    }
  }

  private var useGitignoreBinding: Binding<Bool> {
    Binding(
      get: { viewModel.state.useGitignore },
      set: { viewModel.setUseGitignore($0) }
    )
  }

  private var useVaporignoreBinding: Binding<Bool> {
    Binding(
      get: { viewModel.state.useVaporignore },
      set: { viewModel.setUseVaporignore($0) }
    )
  }

  private var preIgnoreRulesBinding: Binding<String> {
    Binding(
      get: { viewModel.state.preIgnoreRules },
      set: { viewModel.updatePreIgnoreRulesDraft($0) }
    )
  }

  private var postIgnoreRulesBinding: Binding<String> {
    Binding(
      get: { viewModel.state.postIgnoreRules },
      set: { viewModel.updatePostIgnoreRulesDraft($0) }
    )
  }
}

extension View {
  /// The page reads what the CLI says about the selected profile while
  /// somebody sees it.
  func readsDiagnostics(_ viewModel: AppShellViewModel, page: SettingsPage) -> some View {
    onPaneVisibilityChange { viewModel.setDiagnosticsOnScreen($0, page: page) }
      .onChange(of: viewModel.selectedProfile?.id) { viewModel.readDiagnostics() }
  }
}

/// A page shows this many rows of a kind at most. `vapor ignored` and
/// `vapor blocked` list them all.
let shownRows = 100

/// Each folder whose ignore rules Vapor cannot read: why nothing in it
/// syncs, what helps, and what stopped the read.
private struct UnreadRulesSection: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    if case .paths(_, let unread, _, _, _) = viewModel.ignoredContent, !unread.isEmpty {
      RowGroup {
        ForEach(unread.prefix(shownRows)) { row in
          HStack(alignment: .top, spacing: 10) {
            IconImage(.warning)
              .foregroundStyle(Color.vaporAccent)
            VStack(alignment: .leading, spacing: 3) {
              Text(row.shownFolder)
                .lineLimit(1)
                .truncationMode(.middle)
                .help(row.path)
                .accessibilityIdentifier(AccessibilityID.Diagnostics.unreadRules(row.shownPath))
              SettingsCaption(
                text: viewModel.unreadRulesText(row),
                identifier: AccessibilityID.Diagnostics.unreadRulesHelp(row.shownPath))
              SettingsCaption(
                text: viewModel.localized(
                  "diagnostics_ignored_unread_cause_format", row.shownPath, row.error),
                identifier: AccessibilityID.Diagnostics.unreadRulesCause(row.shownPath)
              )
              .textSelection(.enabled)
            }
          }
        }
        if unread.count > shownRows {
          SettingsCaption(
            text: viewModel.localized(
              "diagnostics_ignored_unread_more_format", Int64(shownRows)),
            identifier: AccessibilityID.Diagnostics.unreadRulesMore)
        }
      }
    }
  }
}

/// What does not sync now in the folder of the selected profile, and the
/// rule or the disk that keeps it out.
private struct IgnoredNowSection: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    RowGroup {
      switch viewModel.ignoredContent {
      case .reading:
        DiagnosticsReading(
          text: viewModel.localized("diagnostics_ignored_reading"),
          identifier: AccessibilityID.Diagnostics.ignoredReading)
      case .unreadable(let reason):
        DiagnosticsNote(
          text: viewModel.localized("diagnostics_ignored_unreadable_format", reason),
          identifier: AccessibilityID.Diagnostics.ignoredUnreadable, isWarning: true)
      case .paths(let rows, let unread, let isCut, let daemonAnswered, let notListed):
        if rows.isEmpty, unread.isEmpty {
          DiagnosticsNote(
            text: viewModel.localized("diagnostics_ignored_none"),
            identifier: AccessibilityID.Diagnostics.ignoredNone)
        }
        // Rows of the page, not a table: the wheel over a table in it moved
        // the page and left the rows below out of reach.
        ForEach(rows.prefix(shownRows)) { row(of: $0) }
        notes(
          count: rows.count, isCut: isCut, daemonAnswered: daemonAnswered, notListed: notListed)
      }
    } header: {
      HStack {
        Text(viewModel.localized("diagnostics_ignored"))
        Spacer()
        RefreshButton(
          title: viewModel.localized("diagnostics_refresh"), isWorking: viewModel.readsIgnored,
          identifier: AccessibilityID.Diagnostics.ignoredRefresh
        ) {
          viewModel.readIgnoredAgain()
        }
      }
    } footer: {
      SettingsCaption(
        text: viewModel.ignoredCountText, identifier: AccessibilityID.Diagnostics.ignoredCount
      )
      .help(viewModel.exact(viewModel.ignoredCount ?? 0))
    }
  }

  private func row(of row: AppShellViewModel.IgnoredRow) -> some View {
    HStack(spacing: 10) {
      if row.rule == nil {
        // On another disk.
        IconImage(.disk)
          .foregroundStyle(Color.vaporIcon)
          .frame(width: 24, height: 24)
      } else {
        FileIcon(name: row.path, isFolder: row.isFolder, size: 24)
      }
      Text(row.shownPath)
        .lineLimit(1)
        .truncationMode(.middle)
        .help(row.path)
        .accessibilityIdentifier(AccessibilityID.Diagnostics.ignoredPath(row.shownPath))
      Spacer(minLength: 12)
      Text(viewModel.ignoredCauseText(row))
        .font(Design.Font.note)
        .foregroundStyle(Color.vaporSecondary)
        .lineLimit(1)
        .truncationMode(.middle)
        .accessibilityIdentifier(AccessibilityID.Diagnostics.ignoredCause(row.shownPath))
    }
  }

  @ViewBuilder
  private func notes(count: Int, isCut: Bool, daemonAnswered: Bool, notListed: UInt64)
    -> some View
  {
    if count > shownRows {
      DiagnosticsNote(
        text: viewModel.localized("diagnostics_ignored_more_format", Int64(shownRows)),
        identifier: AccessibilityID.Diagnostics.ignoredMore)
    }
    if isCut {
      DiagnosticsNote(
        text: viewModel.localized("diagnostics_ignored_cut_format", Int64(count)),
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
