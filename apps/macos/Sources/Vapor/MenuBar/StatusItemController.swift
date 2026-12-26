import AppKit
import Combine
import SwiftUI
import VaporCore
import VaporShell

/// The menu bar item, and the small window that it opens. The window
/// behaves as a menu: a click on the item opens and closes it, and Escape, a
/// click anywhere else, or another app in front closes it. Vapor does not
/// come to the front for it.
@MainActor
final class StatusItemController: NSObject, NSWindowDelegate {
  private let viewModel: AppShellViewModel
  private let icons: MenuBarIconSet?
  private let statusItem: NSStatusItem?
  private let ring: MenuBarRing?
  private var panel: MenuPanel?
  private var updates: Set<AnyCancellable> = []
  /// Clicks in other apps while the window is open. One on an empty part of
  /// the menu bar takes the keys from nobody.
  private var clicksElsewhere: Any?

  /// A test gives no status item, because one shows in the menu bar of
  /// whoever runs it.
  init(viewModel: AppShellViewModel, icons: MenuBarIconSet?, statusItem: NSStatusItem?) {
    self.viewModel = viewModel
    self.icons = icons
    self.statusItem = statusItem
    ring = icons.map { MenuBarRing(image: $0.ring) }
    super.init()

    if let button = statusItem?.button {
      ring.map(button.addSubview)
      button.target = self
      button.action = #selector(toggle)
      // A menu opens with the press and not with the release.
      button.sendAction(on: [.leftMouseDown, .rightMouseDown])
    }
    update()
    // A published property announces a change before it has the new
    // value, which the next turn of the main queue sees.
    viewModel.objectWillChange
      .receive(on: DispatchQueue.main)
      .sink { [weak self] _ in self?.update() }
      .store(in: &updates)
    // An app that comes to the front with no click, as with Command-Tab,
    // leaves the keys with the window, and so does another desktop.
    NSWorkspace.shared.notificationCenter
      .publisher(for: NSWorkspace.didActivateApplicationNotification)
      .merge(
        with: NSWorkspace.shared.notificationCenter
          .publisher(for: NSWorkspace.activeSpaceDidChangeNotification)
      )
      .receive(on: DispatchQueue.main)
      .sink { [weak self] _ in self?.close() }
      .store(in: &updates)
    // What decides whether the ring may turn.
    NSWorkspace.shared.notificationCenter
      .publisher(for: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification)
      .merge(with: NotificationCenter.default.publisher(for: .NSProcessInfoPowerStateDidChange))
      .receive(on: DispatchQueue.main)
      .sink { [weak self] _ in self?.update() }
      .store(in: &updates)
  }

  var isMenuOpen: Bool { panel?.isVisible == true }

  @objc private func toggle() {
    if isMenuOpen {
      close()
    } else {
      open()
    }
  }

  private func open() {
    let panel = panel ?? makePanel()
    self.panel = panel
    viewModel.menuOpened()
    show(isOpen: true)
    panel.layoutIfNeeded()
    place(panel)
    panel.makeKeyAndOrderFront(nil)
    clicksElsewhere = NSEvent.addGlobalMonitorForEvents(
      matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown]
    ) { [weak self] _ in
      // The item answers a click on itself.
      if self?.itemFrame?.contains(NSEvent.mouseLocation) != true {
        self?.close()
      }
    }
    // The button takes its mark away when the press ends.
    DispatchQueue.main.async { [weak self] in
      guard let self else {
        return
      }
      statusItem?.button?.highlight(isMenuOpen)
    }
  }

  private func close() {
    guard isMenuOpen else {
      return
    }
    clicksElsewhere.map(NSEvent.removeMonitor)
    clicksElsewhere = nil
    panel?.orderOut(nil)
    statusItem?.button?.highlight(false)
    show(isOpen: false)
    viewModel.menuClosed()
    // The control that was clicked acts first: it can open a window.
    DispatchQueue.main.async { [viewModel] in viewModel.goOnWithUpdate() }
  }

  // MARK: The window

  private func makePanel() -> MenuPanel {
    let panel = MenuPanel()
    panel.title = viewModel.localized("app_title")
    panel.identifier = .init(AccessibilityID.menuWindow)
    panel.setAccessibilityIdentifier(AccessibilityID.menuWindow)
    panel.delegate = self
    panel.onCancel = { [weak self] in self?.close() }
    let host = NSHostingView(rootView: content(isOpen: false))
    host.safeAreaRegions = []
    panel.contentView = host
    return panel
  }

  private func show(isOpen: Bool) {
    (panel?.contentView as? NSHostingView<MenuPanelContent>)?.rootView = content(isOpen: isOpen)
  }

  private func content(isOpen: Bool) -> MenuPanelContent {
    MenuPanelContent(
      viewModel: viewModel, isOpen: isOpen,
      choose: { [weak self] item in
        self?.close()
        self?.viewModel.choose(item)
      },
      resized: { [weak self] size in self?.resize(to: size) })
  }

  /// The window grows and shrinks at its lower edge, as a menu does.
  private func resize(to size: CGSize) {
    guard let panel, size.height > 0, panel.frame.size != size else {
      return
    }
    let top = panel.frame.maxY
    panel.setFrame(
      CGRect(x: panel.frame.minX, y: top - size.height, width: size.width, height: size.height),
      display: true)
    panel.invalidateShadow()
  }

  /// Under the item, and never over the edge of its screen.
  private func place(_ panel: MenuPanel) {
    guard let button = statusItem?.button, let window = button.window else {
      return
    }
    let item = window.convertToScreen(button.convert(button.bounds, to: nil))
    let screen = (window.screen ?? NSScreen.main)?.visibleFrame ?? item
    let size = panel.frame.size
    let edge = Design.Space.small
    let x = min(
      max(item.midX - size.width / 2, screen.minX + edge), screen.maxX - size.width - edge)
    panel.setFrameTopLeftPoint(CGPoint(x: x, y: min(item.minY, screen.maxY) - 6))
  }

  /// A click anywhere else. One on the item closes the window by itself.
  func windowDidResignKey(_ notification: Notification) {
    // The left and the right button, which the item answers.
    if NSEvent.pressedMouseButtons & 0b11 != 0,
      itemFrame?.contains(NSEvent.mouseLocation) == true
    {
      return
    }
    close()
  }

  /// Where the item is on the screen.
  private var itemFrame: NSRect? {
    statusItem?.button.flatMap { button in
      button.window?.convertToScreen(button.convert(button.bounds, to: nil))
    }
  }

  // MARK: The item

  private func update() {
    guard let button = statusItem?.button else {
      return
    }
    button.setAccessibilityTitle(viewModel.menuBarItemTitle)
    guard let icons, let ring else {
      button.title = viewModel.localized("app_title")
      return
    }
    let face = viewModel.state.menuBarFace
    let turns = face == .syncing && mayMove
    button.image = turns ? icons.syncingMark : icons.image(of: face)
    if turns, let cell = button.cell as? NSButtonCell {
      ring.show(in: cell.imageRect(forBounds: button.bounds))
    } else {
      ring.hide()
    }
  }

  /// Without this the ring stands still in the image of the face.
  private var mayMove: Bool {
    !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
      && !ProcessInfo.processInfo.isLowPowerModeEnabled
  }
}

/// A window with no title bar over the other apps. It takes the keys and
/// leaves the app in front where it is.
private final class MenuPanel: NSPanel {
  var onCancel: () -> Void = {}

  init() {
    super.init(
      contentRect: CGRect(x: 0, y: 0, width: MenuPanelView.width, height: 200),
      styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: true)
    level = .popUpMenu
    backgroundColor = .clear
    isOpaque = false
    hasShadow = true
    hidesOnDeactivate = false
    isReleasedWhenClosed = false
    animationBehavior = .utilityWindow
    collectionBehavior = [.fullScreenAuxiliary, .moveToActiveSpace, .ignoresCycle, .transient]
  }

  override var canBecomeKey: Bool { true }

  override func cancelOperation(_ sender: Any?) {
    onCancel()
  }
}

/// The view with its size, which the window takes.
private struct MenuPanelContent: View {
  let viewModel: AppShellViewModel
  let isOpen: Bool
  let choose: (AccessibilityID.MenuItem) -> Void
  let resized: (CGSize) -> Void

  var body: some View {
    MenuPanelView(viewModel: viewModel, isOpen: isOpen, choose: choose)
      .onGeometryChange(for: CGSize.self) {
        $0.size
      } action: {
        resized($0)
      }
      .frame(maxHeight: .infinity, alignment: .top)
  }
}
