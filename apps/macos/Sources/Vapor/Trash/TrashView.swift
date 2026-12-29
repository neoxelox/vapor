import SwiftUI
import VaporCore
import VaporShell

/// What Vapor removed for the selected profile and keeps: each item with
/// a way back, and one way to delete them all for good.
struct TrashView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    VStack(spacing: 0) {
      PageHeader(viewModel.localized("nav_trash")) { emptyButton }
      content
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .sheet(
          item: Binding(get: { viewModel.trash.preview }, set: { _ in viewModel.endLook() })
        ) { TrashPreview(viewModel: viewModel, item: $0) }
    }
    .onDisappear { viewModel.leaveTrash() }
    .onPaneVisibilityChange { viewModel.setTrashOnScreen($0) }
    .onChange(of: viewModel.selectedProfile?.id) {
      viewModel.leaveTrash()
      viewModel.readTrash()
    }
    // The two buttons answer the question, and nothing else ends the sheet.
    .sheet(item: Binding(get: { viewModel.trash.question }, set: { _ in })) { question in
      QuestionSheet(
        title: title(of: question), text: text(of: question),
        answer: .init(
          title: viewModel.localized("trash_confirm_delete"),
          identifier: AccessibilityID.Trash.confirmEmpty, isLoss: true
        ) { viewModel.emptyTrash() },
        cancel: .init(
          title: viewModel.localized("cancel"), identifier: AccessibilityID.Trash.cancelEmpty
        ) { viewModel.keepTrash() }
      ) {
        ThingOnGlass {
          VStack(spacing: 1) {
            IconImage(.deleted, size: 36)
              .foregroundStyle(Color.vaporIcon)
              .padding(.bottom, 6)
            Text(itemCount(question.items.count))
              .font(Design.Font.section)
            Text(viewModel.size(of: question))
              .font(Design.Font.note)
              .foregroundStyle(Color.vaporSecondary)
          }
          .accessibilityElement(children: .combine)
        }
      }
    }
  }

  @ViewBuilder private var emptyButton: some View {
    if case .items(let items, _, _) = viewModel.trashContent,
      viewModel.trash.canDelete(anyOf: items)
    {
      Button(viewModel.localized("trash_empty_action")) { viewModel.askToEmptyTrash() }
        .buttonStyle(.vapor)
        .disabled(!viewModel.trash.canBeEmptied)
        .accessibilityIdentifier(AccessibilityID.Trash.empty)
    }
  }

  @ViewBuilder
  private var content: some View {
    switch viewModel.trashContent {
    case .reading:
      WaitingRows(label: viewModel.localized("trash_reading"))
    case .noProfile:
      message(
        .folder, viewModel.localized("no_profile_title"),
        viewModel.localized("trash_empty_detail"))
    case .unreadable(let reason):
      EmptyPage(
        icon: .warning,
        title: viewModel.localized("trash_unreadable_title"), detail: reason,
        titleID: AccessibilityID.Trash.message, detailID: AccessibilityID.Trash.messageDetail
      ) {
        Button(viewModel.localized("try_again")) { viewModel.readTrashAgain() }
          .accessibilityIdentifier(AccessibilityID.Trash.tryAgain)
      }
    case .items(let items, let unread, let problems):
      if viewModel.trashContent.isEmptyTrash, !hasNotice(items, unread, problems) {
        message(
          .deleted, viewModel.localized("trash_empty_title"),
          viewModel.localized("trash_empty_detail"))
      } else {
        list(of: items, unread: unread, problems: problems)
      }
    }
  }

  private func list(of items: [TrashItem], unread: [UnreadTrash], problems: [String])
    -> some View
  {
    PageScroll {
      LazyVStack(alignment: .leading, spacing: 0) {
        header(of: items)
        TrashNotices(viewModel: viewModel, items: items, unread: unread, problems: problems)
        ForEach(Array(items.enumerated()), id: \.element.id) { index, item in
          TrashRow(viewModel: viewModel, item: item)
            .groupedRow(RowPlace(index, of: items.count))
        }
      }
      .pageColumn()
      .padding(.bottom, Design.Space.large)
    }
  }

  /// How many there are, and how long they stay.
  private func header(of items: [TrashItem]) -> some View {
    HStack(spacing: 8) {
      Text(countText(of: items))
        .help(viewModel.exact(items.count))
        .accessibilityIdentifier(AccessibilityID.Trash.count)
      Spacer()
      if viewModel.trash.isEmptying {
        ProgressView()
          .controlSize(.small)
        Text(viewModel.localized("trash_emptying"))
          .accessibilityIdentifier(AccessibilityID.Trash.emptying)
      }
    }
    .font(Design.Font.note)
    .foregroundStyle(Color.vaporSecondary)
    .padding(.horizontal, 2)
    .padding(.bottom, Design.Space.medium)
  }

  /// The time is a promise only for the trash of this device, and the
  /// longest one: a full disk ends it earlier.
  private func countText(of items: [TrashItem]) -> String {
    let count = itemCount(items.count)
    let settings = viewModel.trashSettings
    guard settings.isEnabled, !items.isEmpty else {
      return count
    }
    return viewModel.localized("facts_format", count, viewModel.daysText(settings.retentionDays))
  }

  private func message(_ icon: Pictogram, _ title: String, _ detail: String) -> some View {
    EmptyPage(
      icon: icon, title: title, detail: detail,
      titleID: AccessibilityID.Trash.message, detailID: AccessibilityID.Trash.messageDetail)
  }

  /// Something to say besides the items: an item came back at another
  /// place, or something did not work.
  private func hasNotice(_ items: [TrashItem], _ unread: [UnreadTrash], _ problems: [String])
    -> Bool
  {
    let profile = viewModel.selectedProfile?.id
    return !unread.isEmpty || !problems.isEmpty
      || viewModel.trash.refused.contains { $0.item.id.profileId == profile }
      || viewModel.trash.restoredElsewhere.contains { $0.item.id.profileId == profile }
      || viewModel.state.actionFailure?.action == .emptyTrash
  }

  private func itemCount(_ count: Int) -> String {
    count == 1
      ? viewModel.localized("trash_count_one")
      : viewModel.localized("trash_count_format", Int64(count))
  }

  private func title(of question: TrashPane.EmptyQuestion) -> String {
    question.items.count == 1
      ? viewModel.localized("trash_confirm_one")
      : viewModel.localized("trash_confirm_format", Int64(question.items.count))
  }

  /// Names the place.
  private func text(of question: TrashPane.EmptyQuestion) -> String {
    let isOne = question.items.count == 1
    let place =
      switch question.place.location {
      case .device: isOne ? "trash_confirm_device_one" : "trash_confirm_device"
      case .cloud: isOne ? "trash_confirm_cloud_one" : "trash_confirm_cloud"
      }
    return ((question.isAskedAgain ? ["trash_confirm_changed"] : []) + [place, "cannot_undo"])
      .map { viewModel.localized($0) }.asParagraph(separator: "\n")
  }
}

/// What no row can say: a trash that could not be read, a profile whose
/// items this device may not restore, an empty that did not work, a
/// restore that failed and whose item is gone, and an item that came back
/// at another path.
private struct TrashNotices: View {
  @ObservedObject var viewModel: AppShellViewModel
  let items: [TrashItem]
  let unread: [UnreadTrash]
  let problems: [String]

  var body: some View {
    VStack(alignment: .leading, spacing: 8) {
      if !problems.isEmpty {
        missing(
          "trash_unread_part", id: AccessibilityID.Trash.unreadPart,
          reason: problems.joined(separator: "\n"))
      }
      ForEach(unread, id: \.self) { folder in
        let isOfTheDevice = folder.place.location == .device
        missing(
          isOfTheDevice ? "trash_unread_device" : "trash_unread_cloud",
          id: isOfTheDevice
            ? AccessibilityID.Trash.unreadDevice : AccessibilityID.Trash.unreadCloud,
          reason: "\(shortened(folder.path)): \(folder.reason)")
      }
      if items.contains(where: \.isPulledOnly) {
        HomeNote(
          icon: .cloud,
          text: keepsACloudItem
            ? viewModel.localized("trash_pull_only_cloud")
            : viewModel.localized(
              "trash_pull_only", forKind: viewModel.selectedProfile?.providerKind),
          identifier: AccessibilityID.Trash.pullOnly)
      }
      ActionFailureNotice(viewModel: viewModel, actions: [.emptyTrash], profile: profile)
      ForEach(refusedWithNoRow, id: \.item.id) { refused in
        HomeNote(
          icon: .warning,
          text: viewModel.localized(
            refused.action == .openItem ? "trash_not_opened_format" : "trash_not_restored_format",
            refused.item.name, refused.reason),
          identifier: AccessibilityID.Trash.notRestored)
      }
      ForEach(restoredElsewhere, id: \.item.id) { restored in
        HomeNote(
          icon: .check,
          text: viewModel.localized(
            restored.isBeside ? "trash_restored_beside_format" : "trash_restored_here_format",
            restored.item.name, shortened(restored.path)),
          identifier: AccessibilityID.Trash.restoredElsewhere)
      }
    }
    .frame(maxWidth: .infinity, alignment: .leading)
    .padding(.bottom, isEmpty ? 0 : 14)
  }

  private var isEmpty: Bool {
    problems.isEmpty && unread.isEmpty && !items.contains(where: \.isPulledOnly)
      && refusedWithNoRow.isEmpty && restoredElsewhere.isEmpty
  }

  private var profile: String? { viewModel.selectedProfile?.id }

  /// The others say it at their row.
  private var refusedWithNoRow: [TrashPane.RefusedAction] {
    viewModel.trash.refused.filter { refused in
      refused.item.id.profileId == profile && !items.contains { $0.id == refused.item.id }
    }
  }

  private var restoredElsewhere: [TrashPane.RestoredElsewhere] {
    viewModel.trash.restoredElsewhere.filter { $0.item.id.profileId == profile }
  }

  /// An item of the list is in a trash that Empty leaves as it is.
  private var keepsACloudItem: Bool {
    items.contains { !viewModel.trash.canDelete(anyOf: [$0]) }
  }

  /// A part of the trash that the list does not have, and why.
  private func missing(_ sentence: String, id: String, reason: String) -> some View {
    HomeNote(
      icon: .warning, text: viewModel.localized(sentence), identifier: id
    )
    .help(reason)
  }

  private func shortened(_ path: String) -> String {
    (path as NSString).abbreviatingWithTildeInPath
  }
}
