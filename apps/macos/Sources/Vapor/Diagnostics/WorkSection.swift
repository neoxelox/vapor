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
    Section {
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
            text: viewModel.localized("diagnostics_work_none"),
            identifier: AccessibilityID.Diagnostics.workNone)
        }
        if isCut {
          DiagnosticsNote(
            text: viewModel.localized("diagnostics_work_cut"),
            identifier: AccessibilityID.Diagnostics.workCut)
        }
        LabeledContent(viewModel.localized("diagnostics_dropped_events")) {
          Text("\(droppedEvents)")
            .accessibilityIdentifier(AccessibilityID.Diagnostics.droppedEvents)
        }
        LabeledContent(viewModel.localized("diagnostics_skipped_echoes")) {
          Text("\(suppressedEchoes)")
            .accessibilityIdentifier(AccessibilityID.Diagnostics.skippedEchoes)
        }
      }
    } header: {
      Text(viewModel.localized("diagnostics_work"))
    } footer: {
      if case .items = viewModel.workContent {
        Text(viewModel.localized("diagnostics_counts_scope"))
          .font(.caption)
          .foregroundStyle(.secondary)
      }
    }
  }

  private var controls: some View {
    HStack(spacing: 12) {
      Picker(viewModel.localized("diagnostics_stage_filter"), selection: $filter) {
        ForEach(AppShellViewModel.WorkFilter.allCases, id: \.self) { filter in
          Text(viewModel.filterLabel(filter)).tag(filter)
        }
      }
      .pickerStyle(.segmented)
      .labelsHidden()
      .fixedSize()
      .accessibilityIdentifier(AccessibilityID.Diagnostics.workFilter)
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
        DisclosureGroup(isExpanded: isOpen(item, of: shown)) {
          details(of: item)
        } label: {
          row(item)
        }
      }
    }
  }

  /// The row that the user opened, or the only one that the filter
  /// keeps.
  private func isOpen(_ item: WorkItem, of shown: [WorkItem]) -> Binding<Bool> {
    Binding(
      get: { open == item.id || shown.count == 1 },
      set: { open = $0 ? item.id : nil })
  }

  private func row(_ item: WorkItem) -> some View {
    let path = AppShellViewModel.shown(item.path, under: viewModel.selectedProfile?.localRoot)
    let work = viewModel.localized(
      "diagnostics_work_row_format", viewModel.actionLabel(item.action),
      viewModel.stageLabel(item.stage), viewModel.elapsedText(milliseconds: item.elapsedMs))
    return HStack(spacing: 12) {
      Label {
        Text(path)
          .lineLimit(1)
          .truncationMode(.middle)
          .help(item.path)
      } icon: {
        Image(
          systemName: item.action == VaporConstants.Work.Action.reconcile.rawValue
            ? "folder" : "doc"
        )
        .foregroundStyle(.secondary)
        .accessibilityHidden(true)
      }
      Spacer(minLength: 12)
      Text(work)
        .foregroundStyle(.secondary)
        .lineLimit(1)
    }
    .accessibilityElement(children: .ignore)
    .accessibilityLabel("\(path), \(work)")
    .accessibilityIdentifier(AccessibilityID.Diagnostics.workFile(item.id))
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
        .foregroundStyle(.secondary)
      if !item.error.isEmpty {
        Text(viewModel.localized("diagnostics_detail_error_format", item.error))
          .foregroundStyle(.secondary)
          .textSelection(.enabled)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier(AccessibilityID.Diagnostics.workDetailError)
      }
    }
    .font(.callout)
    .frame(maxWidth: .infinity, alignment: .leading)
  }
}
