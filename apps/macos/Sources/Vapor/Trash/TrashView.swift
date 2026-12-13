import SwiftUI
import VaporCore
import VaporShell

/// What Vapor removed for the selected profile and keeps: each item with
/// a way back, and one way to delete them all for good.
struct TrashView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    content
      // Without a smallest size, a message that can wrap makes the window
      // as tall as that message is at one letter for each line.
      .frame(minWidth: 460, maxWidth: .infinity, minHeight: 320, maxHeight: .infinity)
      .onDisappear { viewModel.leaveTrash() }
      .onPaneVisibilityChange { viewModel.setTrashOnScreen($0) }
      .onChange(of: viewModel.selectedProfile?.id) {
        viewModel.leaveTrash()
        viewModel.readTrash()
      }
      .alert(
        questionTitle, isPresented: isAsking, presenting: viewModel.trash.question
      ) { _ in
        Button(viewModel.localized("trash_confirm_delete"), role: .destructive) {
          viewModel.emptyTrash()
        }
        .accessibilityIdentifier(AccessibilityID.Trash.confirmEmpty)
        Button(viewModel.localized("trash_confirm_cancel"), role: .cancel) {
          viewModel.keepTrash()
        }
        .accessibilityIdentifier(AccessibilityID.Trash.cancelEmpty)
      } message: { question in
        Text(
          viewModel.localized(
            question.isAskedAgain
              ? "trash_confirm_changed_detail_format" : "trash_confirm_detail_format",
            viewModel.selectedProfile?.name ?? ""))
      }
  }

  @ViewBuilder
  private var content: some View {
    switch viewModel.trashContent {
    case .reading:
      ProgressView(viewModel.localized("trash_reading"))
    case .noProfile:
      TrashMessage(
        title: viewModel.localized("profile_switcher_empty"),
        symbolName: "folder.badge.questionmark",
        detail: viewModel.localized("trash_no_profile_detail"))
    case .unreadable(let reason):
      TrashMessage(
        title: viewModel.localized("trash_unreadable_title"),
        symbolName: "exclamationmark.triangle", detail: reason
      ) {
        Button(viewModel.localized("trash_try_again")) { viewModel.readTrashAgain() }
          .accessibilityIdentifier(AccessibilityID.Trash.tryAgain)
      }
    case .items(let items, let unread, let problems):
      VStack(alignment: .leading, spacing: 0) {
        if !items.isEmpty {
          header(of: items)
        }
        TrashNotices(viewModel: viewModel, items: items, unread: unread, problems: problems)
        if viewModel.trashContent.isEmptyTrash {
          TrashMessage(
            title: viewModel.localized("trash_empty_title"), symbolName: "trash",
            detail: viewModel.localized("trash_empty_detail"))
        } else if items.isEmpty {
          TrashMessage(
            title: viewModel.localized("trash_no_item_title"), symbolName: "trash",
            detail: viewModel.localized("trash_no_item_detail"))
        } else {
          List(items) { item in
            TrashRow(viewModel: viewModel, item: item)
              .padding(.vertical, 6)
          }
        }
      }
    }
  }

  /// The count and the one action on all of them, above the list, as the
  /// Trash of the Finder has them.
  private func header(of items: [TrashItem]) -> some View {
    let count = items.count
    return HStack {
      Text(
        count == 1
          ? viewModel.localized("trash_count_one")
          : viewModel.localized("trash_count_format", Int64(count))
      )
      .foregroundStyle(.secondary)
      .accessibilityIdentifier(AccessibilityID.Trash.count)
      Spacer()
      if viewModel.trash.isEmptying {
        ProgressView()
          .controlSize(.small)
        Text(viewModel.localized("trash_emptying"))
          .foregroundStyle(.secondary)
          .accessibilityIdentifier(AccessibilityID.Trash.emptying)
      }
      if viewModel.trash.canDelete(anyOf: items) {
        Button(viewModel.localized("trash_empty_action")) { viewModel.askToEmptyTrash() }
          .disabled(!viewModel.trash.canBeEmptied)
          .accessibilityIdentifier(AccessibilityID.Trash.empty)
      }
    }
    .padding(.horizontal)
    .padding(.vertical, 10)
  }

  /// Names the place and the count.
  private var questionTitle: String {
    guard let question = viewModel.trash.question else {
      return ""
    }
    let count = question.items.count
    return switch question.place.location {
    case .device where count == 1: viewModel.localized("trash_confirm_device_one")
    case .device: viewModel.localized("trash_confirm_device_format", Int64(count))
    case .cloud where count == 1: viewModel.localized("trash_confirm_cloud_one")
    case .cloud: viewModel.localized("trash_confirm_cloud_format", Int64(count))
    }
  }

  /// The two buttons answer the question, and nothing else does. SwiftUI
  /// writes here when the alert closes, and a question that went with it
  /// would leave the action of the button with nothing to answer.
  private var isAsking: Binding<Bool> {
    Binding(get: { viewModel.trash.question != nil }, set: { _ in })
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
    VStack(alignment: .leading, spacing: 0) {
      Group {
        if !problems.isEmpty {
          missing(
            "trash_unread_part", id: AccessibilityID.Trash.unreadPart,
            reason: problems.joined(separator: "\n"))
        }
        ForEach(unread, id: \.self) { folder in
          let reason = "\(shortened(folder.path)): \(folder.reason)"
          switch folder.place.location {
          case .device:
            missing(
              "trash_unread_device", id: AccessibilityID.Trash.unreadDevice, reason: reason)
          case .cloud:
            missing("trash_unread_cloud", id: AccessibilityID.Trash.unreadCloud, reason: reason)
          }
        }
        if items.contains(where: \.isPulledOnly) {
          result(
            viewModel.localized(
              keepsACloudItem ? "trash_pull_only_cloud" : "trash_pull_only"),
            id: AccessibilityID.Trash.pullOnly)
        }
        ActionFailureNotice(viewModel: viewModel, actions: [.emptyTrash], profile: profile)
        ForEach(refusedWithNoRow, id: \.item.id) { refused in
          result(
            viewModel.localized(
              "trash_not_restored_format", refused.item.name, refused.reason),
            id: AccessibilityID.Trash.notRestored)
        }
        ForEach(restoredElsewhere, id: \.item.id) { restored in
          result(
            viewModel.localized(
              restored.isBeside ? "trash_restored_beside_format" : "trash_restored_here_format",
              restored.item.name, shortened(restored.path)),
            id: AccessibilityID.Trash.restoredElsewhere)
        }
      }
      .padding(.vertical, 8)
    }
    .frame(maxWidth: .infinity, alignment: .leading)
    .padding(.horizontal)
  }

  private var profile: String? { viewModel.selectedProfile?.id }

  /// The others say it at their row.
  private var refusedWithNoRow: [TrashPane.RefusedRestore] {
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
    VStack(alignment: .leading, spacing: 2) {
      HStack(alignment: .firstTextBaseline, spacing: 6) {
        Image(systemName: "exclamationmark.triangle")
          .accessibilityHidden(true)
        Text(viewModel.localized(sentence))
          .accessibilityIdentifier(id)
      }
      .font(.callout)
      Text(reason)
        .font(.caption)
        .foregroundStyle(.secondary)
        .textSelection(.enabled)
    }
    .fixedSize(horizontal: false, vertical: true)
  }

  private func result(_ text: String, id: String) -> some View {
    Text(text)
      .font(.callout)
      .fixedSize(horizontal: false, vertical: true)
      .textSelection(.enabled)
      .accessibilityIdentifier(id)
  }

  private func shortened(_ path: String) -> String {
    (path as NSString).abbreviatingWithTildeInPath
  }
}

/// What the pane says when it has no item to show, and why.
private struct TrashMessage<Actions: View>: View {
  let title: String
  let symbolName: String
  let detail: String
  @ViewBuilder var actions: Actions

  init(
    title: String, symbolName: String, detail: String,
    @ViewBuilder actions: () -> Actions = { EmptyView() }
  ) {
    self.title = title
    self.symbolName = symbolName
    self.detail = detail
    self.actions = actions()
  }

  var body: some View {
    ContentUnavailableView {
      Label(title, systemImage: symbolName)
        .accessibilityIdentifier(AccessibilityID.Trash.message)
    } description: {
      Text(detail)
        .accessibilityIdentifier(AccessibilityID.Trash.messageDetail)
    } actions: {
      actions
    }
    .frame(maxWidth: .infinity, maxHeight: .infinity)
  }
}
