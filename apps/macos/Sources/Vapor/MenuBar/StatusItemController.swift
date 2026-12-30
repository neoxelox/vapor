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
  private var panel: MenuPanel?
  private var updates: Set<AnyCancellable> = []
  private var appearance: NSKeyValueObservation?
  /// Clicks in other apps while the window is open. One on an empty part of
  /// the menu bar takes the keys from nobody.
  private var clicksElsewhere: Any?
  /// The height that each part of the window needs.
  private var heights: [MenuPanelView.Part: CGFloat] = [:]

  /// A test gives no status item, because one shows in the menu bar of
  /// whoever runs it.
  init(viewModel: AppShellViewModel, icons: MenuBarIconSet?, statusItem: NSStatusItem?) {
    self.viewModel = viewModel
    self.icons = icons
    self.statusItem = statusItem
    super.init()

    if let button = statusItem?.button {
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
    // The picture behind the menu bar decides whether it is dark, whatever
    // the theme.
    appearance = statusItem?.button?.observe(\.effectiveAppearance) { [weak self] _, _ in
      DispatchQueue.main.async { self?.update() }
    }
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
    // The item can be on another screen than the last time.
    resize()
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
    // The window takes its height from `resize`, one step at a time.
    host.sizingOptions = []
    panel.contentView = host
    return panel
  }

  private func show(isOpen: Bool) {
    (panel?.contentView as? NSHostingView<MenuPanelView>)?.rootView = content(isOpen: isOpen)
  }

  private func content(isOpen: Bool) -> MenuPanelView {
    MenuPanelView(
      viewModel: viewModel, isOpen: isOpen,
      choose: { [weak self] item in
        guard let self else {
          return
        }
        // The browser of a sign-in closes the window when it comes in front. A
        // sign-in that fails before that says why here.
        if item != .stateAction || viewModel.menuContent.signInKind == nil {
          close()
        }
        viewModel.choose(item)
      },
      needs: { [weak self] part, height in
        self?.heights[part] = height
        self?.resize()
      })
  }

  /// The window grows and shrinks at its lower edge, as a menu does, and
  /// with one movement while somebody looks.
  private func resize() {
    guard let panel, let cards = heights[.cards], let buttons = heights[.buttons] else {
      return
    }
    let screen = statusItem?.button?.window?.screen
    let height = min(cards + buttons, ScreenRoom.height(on: screen))
    let frame = CGRect(
      x: panel.frame.minX, y: panel.frame.maxY - height, width: MenuPanelView.width,
      height: height)
    guard isMenuOpen, !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else {
      panel.setFrame(frame, display: true)
      panel.invalidateShadow()
      return
    }
    NSAnimationContext.runAnimationGroup { context in
      context.duration = 0.32
      // It starts as softly as the content of the window comes in.
      context.timingFunction = CAMediaTimingFunction(controlPoints: 0.33, 0, 0.2, 1)
      panel.animator().setFrame(frame, display: true)
    } completionHandler: {
      MainActor.assumeIsolated { panel.invalidateShadow() }
    }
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
    guard let icons else {
      button.title = viewModel.localized("app_title")
      return
    }
    let isDark = button.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
    let image = icons.image(of: viewModel.state.menuBarFace, isDark: isDark)
    if button.image !== image {
      button.image = image
    }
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
