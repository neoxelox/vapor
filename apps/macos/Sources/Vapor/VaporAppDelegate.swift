import AppKit
import VaporCore
import VaporShell

/// What SwiftUI has no scene for: the menu bar item and the alerts of
/// "Uninstall Vapor…", which live as long as the app does.
@MainActor
final class VaporAppDelegate: NSObject, NSApplicationDelegate {
  var viewModel: AppShellViewModel?
  private var statusItemController: StatusItemController?
  private var uninstallAlerts: UninstallAlerts?

  func applicationDidFinishLaunching(_ notification: Notification) {
    guard let viewModel else {
      return
    }
    let icons = MenuBarIcon.loadSet()
    if icons == nil {
      let missing = MenuBarFace.allCases.filter { MenuBarIcon.load($0) == nil }
      StructuredLogger(component: "app-lifecycle").warning(
        "Menu bar images missing from the resource bundle; showing the system symbol instead",
        metadata: [
          "resources": missing.map(MenuBarIcon.resourceName(of:)).joined(separator: ", ")
        ]
      )
    }
    statusItemController = StatusItemController(
      viewModel: viewModel, icons: icons,
      statusItem: NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength))
    uninstallAlerts = UninstallAlerts(viewModel: viewModel)
  }

  /// A start of Vapor while it runs, from Finder or Spotlight, opens the
  /// main window, as the menu does, also when only Settings is open. With
  /// the main window on the screen macOS only brings Vapor to the front.
  /// A setup that is open with no main window comes to the front instead.
  func applicationShouldHandleReopen(
    _ sender: NSApplication, hasVisibleWindows: Bool
  ) -> Bool {
    let showsMainWindow = sender.windows.contains {
      $0.identifier?.rawValue == AccessibilityID.mainWindow && $0.isVisible
    }
    if !showsMainWindow {
      if viewModel?.setup != nil {
        viewModel?.openSetup()
      } else {
        viewModel?.openMainWindow()
      }
    }
    return showsMainWindow
  }

  /// Vapor goes on in the menu bar with no window open.
  func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
    false
  }
}
