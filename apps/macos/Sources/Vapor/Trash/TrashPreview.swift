import QuickLookUI
import SwiftUI
import VaporCore
import VaporShell

/// A look at a deleted file, over the page. The view of macOS in it reads the
/// file of the trash and has no way to change it. The window of Quick Look has
/// one: its button gives the file itself to a program.
struct TrashPreview: View {
  @ObservedObject var viewModel: AppShellViewModel
  let item: TrashItem

  var body: some View {
    VStack(spacing: Design.Space.large) {
      FileLook(path: item.storedAt)
        .frame(width: 560, height: 380)
        .clipShape(squircle(Design.Radius.card))
        .tile(Design.Radius.card)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(AccessibilityID.Trash.preview)
      HStack(spacing: Design.Space.small) {
        VStack(alignment: .leading, spacing: 1) {
          Text(item.shownName)
            .font(Design.Font.section)
            .truncationMode(.middle)
            .accessibilityAddTraits(.isHeader)
          Text(viewModel.facts(of: item))
            .font(Design.Font.note)
            .foregroundStyle(Color.vaporSecondary)
        }
        .lineLimit(1)
        Spacer(minLength: Design.Space.medium)
        TrashItemButtons(
          viewModel: viewModel, item: item, openID: AccessibilityID.Trash.previewOpen,
          showID: AccessibilityID.Trash.previewShow,
          cancelID: AccessibilityID.Trash.previewCancelOpen, showsGlass: true)
        Button(viewModel.localized("trash_close")) { viewModel.endLook() }
          .buttonStyle(.vapor)
          .keyboardShortcut(.cancelAction)
          .accessibilityIdentifier(AccessibilityID.Trash.previewClose)
        if item.restoresTo != nil {
          Button(viewModel.localized("trash_restore")) {
            viewModel.endLook()
            viewModel.restore(item)
          }
          .buttonStyle(.vaporProminent)
          .accessibilityIdentifier(AccessibilityID.Trash.previewRestore)
        }
      }
      if let refused = viewModel.trash.refusal(of: item.id) {
        TrashFailure(viewModel: viewModel, refused: refused)
          .frame(maxWidth: .infinity, alignment: .leading)
      }
    }
    .padding(Design.Space.large)
    .frame(width: 560 + 2 * Design.Space.large)
    .foregroundStyle(Color.vaporText)
    .background(Color.vaporPanel)
  }
}

/// Why an item was not restored, or did not open.
struct TrashFailure: View {
  let viewModel: AppShellViewModel
  let refused: TrashPane.RefusedAction

  var body: some View {
    ActionFailureText(
      viewModel: viewModel,
      failure: ActionFailure(
        action: refused.action, profileId: refused.item.id.profileId, reason: refused.reason))
  }
}

/// "Open" and "Show in Finder", as icons, and Cancel while a long copy for
/// "Open" is made.
struct TrashItemButtons: View {
  @ObservedObject var viewModel: AppShellViewModel
  let item: TrashItem
  let openID: String
  let showID: String
  let cancelID: String
  var showsGlass = false

  var body: some View {
    if viewModel.trash.opening.contains(item.id) {
      ProgressView()
        .controlSize(.small)
        .accessibilityLabel(viewModel.localized("trash_opening"))
      Button(viewModel.localized("cancel")) { viewModel.cancelOpen(item.id) }
        .buttonStyle(.vapor)
        .accessibilityIdentifier(cancelID)
    } else {
      icons
    }
  }

  private var icons: some View {
    HStack(spacing: 2) {
      if item.canOpen {
        button("trash_open", .open, hint: "trash_open_hint", id: openID) {
          viewModel.openCopy(of: item) { NSWorkspace.shared.open($0) }
        }
      }
      if let path = item.storedAt {
        button("profiles_settings_show_in_finder", .folder, id: showID) {
          NSWorkspace.shared.activateFileViewerSelecting([URL(filePath: path)])
        }
      }
    }
  }

  private func button(
    _ name: String, _ icon: Pictogram, hint: String? = nil, id: String,
    action: @escaping () -> Void
  ) -> some View {
    Button(action: action) {
      Label {
        Text(viewModel.localized(name))
      } icon: {
        IconImage(icon)
      }
    }
    .buttonStyle(VaporIconButtonStyle(showsGlass: showsGlass))
    .help(viewModel.localized(hint ?? name))
    .accessibilityLabel(viewModel.localized(name))
    .accessibilityIdentifier(id)
  }
}

private struct FileLook: NSViewRepresentable {
  let path: String?

  func makeNSView(context _: Context) -> NSView {
    // It is `nil` only without a window server.
    guard let look = QLPreviewView(frame: .zero, style: .normal) else {
      return NSView()
    }
    look.autostarts = true
    return look
  }

  func updateNSView(_ view: NSView, context _: Context) {
    guard let look = view as? QLPreviewView else {
      return
    }
    let file = path.map { URL(filePath: $0) }
    if look.previewItem?.previewItemURL != file {
      look.previewItem = file as NSURL?
    }
  }

  /// A film would go on after the sheet closed.
  static func dismantleNSView(_ view: NSView, coordinator _: ()) {
    (view as? QLPreviewView)?.close()
  }
}
