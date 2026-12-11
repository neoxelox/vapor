import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// The one control that says which profile the window shows. It is
/// there with one profile too, and with none it says so.
struct ProfileSwitcher: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    ProfilePopUpButton(content: content) { viewModel.selectProfile($0) }
      // SwiftUI sets the enabled state of the button itself.
      .disabled(content.entries.isEmpty)
      .frame(maxWidth: .infinity)
  }

  private var content: ProfilePopUpButton.Content {
    .init(
      entries: (viewModel.profileSelection.profiles ?? []).map { profile in
        .init(
          id: profile.id,
          name: profile.name,
          symbolName: VaporConstants.Provider.symbolName(forKind: profile.providerKind),
          provider: VaporConstants.Provider.displayName(forKind: profile.providerKind),
          mark: viewModel.state(of: profile)
            .flatMap { $0.needsUser ? viewModel.stateLabel(of: $0) : nil }
        )
      },
      selectedID: viewModel.profileSelection.selectedID,
      placeholder: viewModel.noProfileText,
      label: viewModel.selectedProfile.map {
        viewModel.localized(
          "profile_switcher_label_format",
          VaporConstants.Provider.displayName(forKind: $0.providerKind))
      } ?? ""
    )
  }
}

/// The pop-up button of AppKit. SwiftUI builds the menu of a picker
/// itself and drops the identifier of each item.
private struct ProfilePopUpButton: NSViewRepresentable {
  struct Entry: Equatable {
    let id: SyncProfile.ID
    let name: String
    let symbolName: String
    let provider: String
    /// The state of a profile that needs the user, next to its name.
    let mark: String?
  }

  struct Content: Equatable {
    var entries: [Entry] = []
    var selectedID: SyncProfile.ID?
    /// Shown while there is nothing to choose from.
    var placeholder: String
    var label = ""
  }

  let content: Content
  let select: (SyncProfile.ID) -> Void

  @MainActor
  final class Coordinator: NSObject {
    var content: Content?
    var select: (SyncProfile.ID) -> Void = { _ in }

    @objc func choose(_ button: NSPopUpButton) {
      if let id = button.selectedItem?.representedObject as? SyncProfile.ID {
        select(id)
      }
    }
  }

  func makeCoordinator() -> Coordinator {
    Coordinator()
  }

  func makeNSView(context: Context) -> NSPopUpButton {
    let button = NSPopUpButton(frame: .zero, pullsDown: false)
    button.target = context.coordinator
    button.action = #selector(Coordinator.choose(_:))
    // As wide as the sidebar, and a long name ends in an ellipsis.
    button.setContentHuggingPriority(.defaultLow, for: .horizontal)
    button.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
    button.setAccessibilityIdentifier(AccessibilityID.Sidebar.profileSwitcher)
    return button
  }

  func updateNSView(_ button: NSPopUpButton, context: Context) {
    context.coordinator.select = select
    // The state of the app changes often; the menu only with this.
    guard context.coordinator.content != content else {
      return
    }
    context.coordinator.content = content
    button.removeAllItems()
    if content.entries.isEmpty {
      button.addItem(withTitle: content.placeholder)
    }
    for entry in content.entries {
      let item = NSMenuItem(title: entry.name, action: nil, keyEquivalent: "")
      item.image = NSImage(
        systemSymbolName: entry.symbolName, accessibilityDescription: entry.provider)
      item.representedObject = entry.id
      item.badge = entry.mark.map { NSMenuItemBadge(string: $0) }
      item.setAccessibilityIdentifier(AccessibilityID.Sidebar.profile(entry.id))
      button.menu?.addItem(item)
      if entry.id == content.selectedID {
        button.select(item)
      }
    }
    button.setAccessibilityLabel(content.label)
  }
}
