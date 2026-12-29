import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// One deleted item: its name, why and when it went, and the way back. Its
/// path, its size, and which trash holds it are in the tooltip. A click shows
/// what is in it.
struct TrashRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let item: TrashItem

  var body: some View {
    VStack(alignment: .leading, spacing: 6) {
      FileRow(
        name: item.shownName, isFolder: item.isFolder, detail: viewModel.facts(of: item),
        hint: viewModel.localized(
          "facts_format", viewModel.localized("facts_format", path, size),
          viewModel.place(of: item)),
        nameID: AccessibilityID.Trash.name(entry), detailID: AccessibilityID.Trash.facts(entry)
      ) {
        if isOpening {
          ProgressView()
            .controlSize(.small)
            .accessibilityLabel(viewModel.localized("trash_opening"))
          Button(viewModel.localized("cancel")) { viewModel.cancelOpen(item.id) }
            .buttonStyle(.vapor)
            .accessibilityIdentifier(AccessibilityID.Trash.cancelOpen(entry))
        } else {
          TrashItemButtons(
            viewModel: viewModel, item: item, openID: AccessibilityID.Trash.open(entry),
            showID: AccessibilityID.Trash.show(entry))
        }
        if item.restoresTo != nil {
          Button(viewModel.localized(isRestoring ? "trash_restoring" : "trash_restore")) {
            viewModel.restore(item)
          }
          .buttonStyle(.vapor)
          .disabled(isRestoring || viewModel.trash.isEmptying)
          .accessibilityIdentifier(AccessibilityID.Trash.restore(entry))
        }
      }
      .contentShape(Rectangle())
      .onTapGesture(perform: look)
      .accessibilityElement(children: .contain)
      .accessibilityAction(named: Text(viewModel.localized("trash_preview_action")), look)
      if let refused = viewModel.trash.refusal(of: item.id) {
        ActionFailureText(
          viewModel: viewModel,
          failure: ActionFailure(
            action: refused.action, profileId: item.id.profileId, reason: refused.reason))
      }
    }
  }

  private var entry: String { item.id.entry }

  private func look() {
    viewModel.look(at: item) { NSWorkspace.shared.activateFileViewerSelecting([$0]) }
  }

  private var isOpening: Bool { viewModel.trash.opening.contains(item.id) }

  private var isRestoring: Bool { viewModel.trash.restoring.contains(item.id) }

  private var path: String { (item.originalPath as NSString).abbreviatingWithTildeInPath }

  private var size: String {
    Int64(clamping: item.sizeBytes)
      .formatted(.byteCount(style: .file).locale(viewModel.locale))
  }
}
