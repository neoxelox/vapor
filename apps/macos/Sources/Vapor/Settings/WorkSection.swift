import SwiftUI
import VaporCore
import VaporShell

/// The work of the selected profile that waits or moves, and why it does
/// not move. A file that cannot sync is in its own section.
struct WorkSection: View {
  @ObservedObject var viewModel: AppShellViewModel
  @State private var filter = AppShellViewModel.WorkFilter.all
  @State private var search = ""
  @State private var open: WorkItem.ID?

  var body: some View {
    RowGroup {
      switch viewModel.workContent {
      case .noAnswer:
        DiagnosticsNote(
          text: viewModel.localized("diagnostics_work_no_answer"),
          identifier: AccessibilityID.Diagnostics.workNoAnswer)
      case .reading:
        DiagnosticsReading(
          text: viewModel.localized("diagnostics_work_reading"),
          identifier: AccessibilityID.Diagnostics.workReading)
      case .unreadable(let reason):
        DiagnosticsNote(
          text: viewModel.localized("diagnostics_work_unreadable_format", reason),
          identifier: AccessibilityID.Diagnostics.workUnreadable, isWarning: true)
      case .items(let items, let isCut, let droppedEvents, let suppressedEchoes):
        if !items.isEmpty {
          controls
          list(AppShellViewModel.work(items, in: filter, matching: search))
        } else if !isCut {
          // A cut list can hold only files that cannot sync, which are
          // in their own section: then more work waits, and the note of
          // the cut says so.
          DiagnosticsNote(
            text: viewModel.noWorkText,
            identifier: AccessibilityID.Diagnostics.workNone)
        }
        if isCut {
          DiagnosticsNote(
            text: viewModel.localized("diagnostics_work_cut"),
            identifier: AccessibilityID.Diagnostics.workCut)
        }
        LabeledContent(viewModel.localized("diagnostics_dropped_events")) {
          Text(viewModel.count(droppedEvents))
            .help(viewModel.exact(droppedEvents))
            .accessibilityIdentifier(AccessibilityID.Diagnostics.droppedEvents)
        }
        LabeledContent(viewModel.localized("diagnostics_skipped_echoes")) {
          Text(viewModel.count(suppressedEchoes))
            .help(viewModel.exact(suppressedEchoes))
            .accessibilityIdentifier(AccessibilityID.Diagnostics.skippedEchoes)
        }
      }
    } header: {
      Text(viewModel.localized("diagnostics_work"))
    } footer: {
      if case .items = viewModel.workContent {
        SettingsCaption(text: viewModel.localized("diagnostics_counts_scope"))
      }
    }
  }

  private var controls: some View {
    HStack(spacing: 12) {
      ChoiceBar(
        choices: AppShellViewModel.WorkFilter.allCases, selected: filter,
        title: { viewModel.filterLabel($0) },
        identifier: { AccessibilityID.Diagnostics.workFilter($0.rawValue) },
        choose: { filter = $0 }
      )
      .fixedSize()
      .accessibilityElement(children: .contain)
      .accessibilityLabel(viewModel.localized("diagnostics_stage_filter"))
      TextField(
        viewModel.localized("diagnostics_search_prompt"), text: $search,
        prompt: Text(viewModel.localized("diagnostics_search_prompt"))
      )
      .textFieldStyle(.roundedBorder)
      .labelsHidden()
      .accessibilityIdentifier(AccessibilityID.Diagnostics.workSearch)
    }
  }

  @ViewBuilder
  private func list(_ shown: [WorkItem]) -> some View {
    if shown.isEmpty {
      DiagnosticsNote(
        text: viewModel.localized("diagnostics_work_no_match"),
        identifier: AccessibilityID.Diagnostics.workNone)
    } else {
      // Rows of the pane, not a table: the wheel over a table in the
      // pane moved the pane and left the rows below out of reach.
      ForEach(shown) { item in
        row(item, isOpen: open == item.id || shown.count == 1)
      }
    }
  }

  /// One item of work. The row that the user opened, or the only one that
  /// the filter keeps, has its details under it.
  private func row(_ item: WorkItem, isOpen: Bool) -> some View {
    let path = AppShellViewModel.shown(item.path, under: viewModel.selectedProfile?.localRoot)
    let work = viewModel.localized(
      "diagnostics_work_row_format", viewModel.actionLabel(item.action),
      viewModel.stageLabel(item.stage), viewModel.elapsedText(milliseconds: item.elapsedMs))
    let toggle = {
      withAnimation(.smooth(duration: 0.25)) { open = isOpen ? nil : item.id }
    }
    return VStack(alignment: .leading, spacing: Design.Space.small) {
      Button(action: toggle) {
        HStack(spacing: Design.Space.small) {
          FileIcon(
            name: item.path,
            isFolder: item.action == VaporConstants.Work.Action.reconcile.rawValue, size: 24)
          Text(path)
            .lineLimit(1)
            .truncationMode(.middle)
            .help(item.path)
          Spacer(minLength: 12)
          Text(work)
            .foregroundStyle(Color.vaporSecondary)
            .lineLimit(1)
          RowChevron(isOpen: isOpen)
        }
        .contentShape(Rectangle())
      }
      .buttonStyle(.row)
      .accessibilityOpens(
        "\(path), \(work)", state: viewModel.localized(isOpen ? "row_open" : "row_closed"),
        identifier: AccessibilityID.Diagnostics.workFile(item.id), toggle: toggle)
      if isOpen {
        details(of: item)
          .padding(.leading, 24 + Design.Space.small)
      }
    }
  }

  private func details(of item: WorkItem) -> some View {
    VStack(alignment: .leading, spacing: 4) {
      Text(item.path)
        .textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityIdentifier(AccessibilityID.Diagnostics.workDetailPath)
      if !item.reason.isEmpty {
        Text(viewModel.localized("diagnostics_detail_reason_format", item.reason))
          .textSelection(.enabled)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier(AccessibilityID.Diagnostics.workDetailReason)
      }
      Text(viewModel.localized("diagnostics_detail_tries_format", Int64(item.attempts)))
        .foregroundStyle(Color.vaporSecondary)
      if !item.error.isEmpty {
        Text(viewModel.localized("diagnostics_detail_error_format", item.error))
          .foregroundStyle(Color.vaporSecondary)
          .textSelection(.enabled)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier(AccessibilityID.Diagnostics.workDetailError)
      }
    }
    .font(Design.Font.note)
    .frame(maxWidth: .infinity, alignment: .leading)
  }
}
