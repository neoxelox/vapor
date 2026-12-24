import SwiftUI
import VaporCore
import VaporShell

/// One item of the trash: what it was, where it was, why and when it
/// went, and the way back.
struct TrashRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let item: TrashItem

  var body: some View {
    HStack(alignment: .top, spacing: 10) {
      Image(systemName: item.isFolder ? "folder" : "doc")
        .foregroundStyle(.secondary)
        .accessibilityHidden(true)
      VStack(alignment: .leading, spacing: 3) {
        Text(item.name)
          .font(.headline)
          .lineLimit(1)
          .truncationMode(.middle)
          .accessibilityIdentifier(AccessibilityID.Trash.name(entry))
        Text(path)
          .font(.callout)
          .lineLimit(1)
          .truncationMode(.middle)
          .help(item.originalPath)
          .accessibilityIdentifier(AccessibilityID.Trash.path(entry))
        Text(facts)
          .font(.caption)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier(AccessibilityID.Trash.facts(entry))
        if let reason = viewModel.trash.refusal(of: item.id) {
          ActionFailureText(
            viewModel: viewModel,
            failure: ActionFailure(
              action: .restoreItem, profileId: item.id.profileId, reason: reason))
        }
      }
      Spacer(minLength: 12)
      if item.restoresTo != nil {
        Button(viewModel.localized(isRestoring ? "trash_restoring" : "trash_restore")) {
          viewModel.restore(item)
        }
        .disabled(isRestoring || viewModel.trash.isEmptying)
        .accessibilityIdentifier(AccessibilityID.Trash.restore(entry))
      }
    }
  }

  private var entry: String { item.id.entry }

  private var isRestoring: Bool { viewModel.trash.restoring.contains(item.id) }

  private var path: String { (item.originalPath as NSString).abbreviatingWithTildeInPath }

  /// The reason when the trash keeps one, the time, the place, and the
  /// size.
  private var facts: String {
    let locale = Locale.display(language: viewModel.state.effectiveLanguageCode)
    let time = item.removalTime(in: locale)
    let place = viewModel.localized(
      item.id.location == .device ? "trash_place_device" : "trash_place_cloud")
    let size = Int64(clamping: item.sizeBytes)
      .formatted(.byteCount(style: .file).locale(locale))
    return reason.map {
      viewModel.localized("trash_facts_with_reason_format", $0, time, place, size)
    } ?? viewModel.localized("trash_facts_format", time, place, size)
  }

  /// A reason that this build does not know shows as the CLI gives it.
  private var reason: String? {
    switch item.reason {
    case "": nil
    case VaporConstants.Trash.reasonCloudDelete: viewModel.localized("trash_reason_cloud_delete")
    case VaporConstants.Trash.reasonMirrorDelete: viewModel.localized("trash_reason_mirror_delete")
    case VaporConstants.Trash.reasonConflict: viewModel.localized("trash_reason_conflict")
    case VaporConstants.Trash.reasonReplaced: viewModel.localized("trash_reason_replaced")
    case let other: other
    }
  }
}
