import AppKit
import VaporCore
import VaporShell

/// What SwiftUI has no scene for: the menu bar item, which lives as long
/// as the app does.
@MainActor
final class VaporAppDelegate: NSObject, NSApplicationDelegate {
  var viewModel: AppShellViewModel?
  private var statusItemController: StatusItemController?

  func applicationDidFinishLaunching(_ notification: Notification) {
    guard let viewModel else {
      return
    }
    let icons = MenuBarIcon.loadSet()
    if icons == nil {
      StructuredLogger(component: "app-lifecycle").warning(
        "Menu bar icon missing from the resource bundle; showing the system symbol instead",
        metadata: ["resource": MenuBarIcon.resourceName]
      )
    }
    statusItemController = StatusItemController(
      viewModel: viewModel, icons: icons,
      statusItem: NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength))
  }

  /// A start of Vapor while it runs, from Finder or Spotlight, opens the
  /// main window, as the menu does. With a window on the screen macOS
  /// only brings Vapor to the front.
  func applicationShouldHandleReopen(
    _ sender: NSApplication, hasVisibleWindows: Bool
  ) -> Bool {
    if !hasVisibleWindows {
      viewModel?.openMainWindow()
    }
    return hasVisibleWindows
  }

  /// Vapor goes on in the menu bar with no window open.
  func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
    false
  }
}
