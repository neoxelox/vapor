import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// One deleted item: its name, why and when it went, and the way back. Its
/// path, its size, and which trash holds it are in the tooltip. A click shows
/// it in the Finder.
struct TrashRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let item: TrashItem
  @State private var isUnderPointer = false

  var body: some View {
    VStack(alignment: .leading, spacing: 6) {
      FileRow(
        name: SecondVersion.originalName(of: item.name) ?? item.name, isFolder: item.isFolder,
        detail: facts,
        hint: viewModel.localized(
          "facts_format", viewModel.localized("facts_format", path, size), place),
        nameID: AccessibilityID.Trash.name(entry), detailID: AccessibilityID.Trash.facts(entry)
      ) {
        if item.storedAt != nil {
          Button(action: showInFinder) { LeadSign(.open) }
            .buttonStyle(.plain)
            .help(viewModel.localized("profiles_settings_show_in_finder"))
            .accessibilityLabel(viewModel.localized("profiles_settings_show_in_finder"))
            .accessibilityIdentifier(AccessibilityID.Trash.show(entry))
        }
        if item.restoresTo != nil {
          Button(viewModel.localized(isRestoring ? "trash_restoring" : "trash_restore")) {
            viewModel.restore(item)
          }
          .buttonStyle(.vapor)
          .disabled(isRestoring || viewModel.trash.isEmptying)
          .accessibilityIdentifier(AccessibilityID.Trash.restore(entry))
          // A click on a button that is off goes to the row behind it.
          .onTapGesture {}
        }
      }
      .contentShape(Rectangle())
      .onTapGesture(perform: showInFinder)
      .onHover { isUnderPointer = $0 }
      .environment(\.isUnderPointer, isUnderPointer)
      .accessibilityElement(children: .contain)
      if let reason = viewModel.trash.refusal(of: item.id) {
        ActionFailureText(
          viewModel: viewModel,
          failure: ActionFailure(
            action: .restoreItem, profileId: item.id.profileId, reason: reason))
      }
    }
  }

  private var entry: String { item.id.entry }

  private func showInFinder() {
    viewModel.show(item) { NSWorkspace.shared.activateFileViewerSelecting([$0]) }
  }

  private var isRestoring: Bool { viewModel.trash.restoring.contains(item.id) }

  private var path: String { (item.originalPath as NSString).abbreviatingWithTildeInPath }

  private var locale: Locale { viewModel.locale }

  private var size: String {
    Int64(clamping: item.sizeBytes).formatted(.byteCount(style: .file).locale(locale))
  }

  /// Which of the two trashes holds it.
  private var place: String {
    viewModel.localized(
      item.id.location == .device ? "trash_place_device" : "trash_place_cloud")
  }

  /// Why it went, or where from, and when.
  private var facts: String {
    viewModel.localized("facts_format", reason ?? place, item.removalTime(in: locale))
  }

  /// A reason that this build does not know shows as the CLI gives it.
  private var reason: String? {
    switch item.reason {
    case "": nil
    case VaporConstants.Trash.reasonCloudDelete:
      viewModel.localized(
        "trash_reason_cloud_delete", forKind: viewModel.selectedProfile?.providerKind)
    case VaporConstants.Trash.reasonMirrorDelete:
      viewModel.localized(
        "trash_reason_mirror_delete", forKind: viewModel.selectedProfile?.providerKind)
    case VaporConstants.Trash.reasonConflict: viewModel.localized("trash_reason_conflict")
    case VaporConstants.Trash.reasonReplaced: viewModel.localized("trash_reason_replaced")
    case let other: other
    }
  }
}
