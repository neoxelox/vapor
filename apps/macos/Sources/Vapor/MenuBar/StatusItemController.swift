import AppKit
import Combine
import VaporCore
import VaporShell

/// The menu bar item and its menu. The items are made once and take
/// their text and state from `AppShellViewModel.menuContent`, so a menu
/// that is open follows the daemon under the pointer of the user.
///
/// The menu holds only the items that it shows. With a hidden item in an
/// open menu, AppKit lays out the wrong row when an item below it gets a
/// second line, and the title of that item is cut off.
@MainActor
final class StatusItemController: NSObject, NSMenuDelegate {
  /// The items from top to bottom, with a separator between two groups.
  static let groups: [[AccessibilityID.MenuItem]] = [
    [.status, .stateAction, .notice],
    [.pause, .resume, .syncNow],
    [.openVapor, .settings],
    [.startAtLogin],
    [.quit],
  ]

  let menu = NSMenu()
  private(set) var isMenuOpen = false
  private let viewModel: AppShellViewModel
  private let icons: MenuBarIconSet?
  private let statusItem: NSStatusItem?
  private let menuItems: [AccessibilityID.MenuItem: NSMenuItem]
  private var updates: AnyCancellable?

  /// A test gives no status item, because one shows in the menu bar of
  /// whoever runs it.
  init(viewModel: AppShellViewModel, icons: MenuBarIconSet?, statusItem: NSStatusItem?) {
    self.viewModel = viewModel
    self.icons = icons
    self.statusItem = statusItem
    menuItems = Dictionary(
      uniqueKeysWithValues: AccessibilityID.MenuItem.allCases.map { id in
        let item = NSMenuItem(title: "", action: #selector(choose), keyEquivalent: "")
        item.representedObject = id
        item.setAccessibilityIdentifier(id.rawValue)
        return (id, item)
      })
    super.init()

    menu.autoenablesItems = false
    menu.delegate = self
    for item in menuItems.values {
      item.target = self
    }
    for _ in Self.groups.dropFirst() {
      menu.addItem(.separator())
    }
    statusItem?.menu = menu

    update()
    // A published property announces a change before it has the new
    // value, which the next turn of the main queue sees.
    updates = viewModel.objectWillChange
      .receive(on: DispatchQueue.main)
      .sink { [weak self] _ in self?.update() }
  }

  func menuWillOpen(_ menu: NSMenu) {
    isMenuOpen = true
    viewModel.refresh()
  }

  func menuDidClose(_ menu: NSMenu) {
    isMenuOpen = false
    // The item that was clicked acts first: it can open a window.
    DispatchQueue.main.async { [viewModel] in viewModel.goOnWithUpdate() }
  }

  @objc private func choose(_ sender: NSMenuItem) {
    if let id = sender.representedObject as? AccessibilityID.MenuItem {
      viewModel.choose(id)
    }
  }

  func update() {
    let items = viewModel.menuContent.items
    for (id, menuItem) in menuItems where items[id] == nil && menuItem.menu != nil {
      menu.removeItem(menuItem)
    }
    var row = 0
    for group in Self.groups {
      for id in group {
        guard let item = items[id], let menuItem = menuItems[id] else {
          continue
        }
        // The item goes in with its title only. An open menu gets wider
        // for a second line that comes after, not for one that an item
        // brings along.
        menuItem.title = item.title
        if menuItem.menu == nil {
          menuItem.subtitle = nil
          menu.insertItem(menuItem, at: row)
        }
        menuItem.subtitle = item.detail
        menuItem.toolTip = item.hint
        menuItem.isEnabled = item.isEnabled
        menuItem.state = item.isChecked ? .on : .off
        row += 1
      }
      // The separator below the group.
      row += 1
    }

    let title = viewModel.menuBarItemTitle
    statusItem?.button?.image =
      icons?.image(of: viewModel.state.menuBarFace)
      ?? NSImage(
        systemSymbolName: MenuBarIcon.fallbackSystemImage, accessibilityDescription: title)
    statusItem?.button?.setAccessibilityTitle(title)
  }
}
