import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// The start of the app binary. `vapor uninstall` starts it with one
/// argument to remove the login item and end, before SwiftUI starts: the
/// app would write a log line and its preferences.
@main
enum VaporMain {
  static func main() {
    if CommandLine.arguments.dropFirst().first == VaporConstants.Uninstall.removeLoginItemFlag {
      exit(LoginItemRemoval.run())
    }
    VaporApp.main()
  }
}

struct VaporApp: App {
  private static let mainWindowID = AccessibilityID.mainWindow
  private static let setupWindowID = AccessibilityID.setupWindow

  @NSApplicationDelegateAdaptor private var appDelegate: VaporAppDelegate
  @Environment(\.openWindow) private var openWindow
  @Environment(\.dismissWindow) private var dismissWindow
  @Environment(\.openSettings) private var openSettings
  @StateObject private var viewModel: AppShellViewModel
  private let logger = StructuredLogger(component: "app-lifecycle")

  init() {
    let viewModel = AppShellViewModel()
    _viewModel = StateObject(wrappedValue: viewModel)
    logger.info("Vapor app launched")
    appDelegate.viewModel = viewModel
    viewModel.panes = SidebarItem.all.map(\.id)
    // Notification Center serves an app bundle only, and `swift run`
    // starts the app with none.
    if Bundle.main.bundleURL.pathExtension == "app" {
      viewModel.notifier = MacUserNotifier(viewModel: viewModel)
    }
    viewModel.configureAppRuntimeControllerIfNeeded(MacAppRuntimeController())
    viewModel.prepareMenubarOnlyStartupSurface()
    viewModel.bootstrapDaemonLifecycleIfNeeded()
    // Each way to end the app posts this: the menu, the Dock, Command-Q.
    NotificationCenter.default.addObserver(
      forName: NSApplication.willTerminateNotification, object: nil, queue: .main
    ) { _ in
      MainActor.assumeIsolated { viewModel.endSignIns() }
    }
  }

  var body: some Scene {
    let _ = connectMainWindow()
    let _ = connectSetup()
    let _ = connectSettings()
    Window(viewModel.localized("app_title"), id: Self.mainWindowID) {
      ContentView(viewModel: viewModel)
        .onAppear {
          viewModel.refresh()
          // The window is on the screen one turn later, and what macOS
          // said about the app in front until then is read.
          DispatchQueue.main.async { viewModel.handleMainWindowShown() }
        }
        .onDisappear {
          viewModel.handleMainWindowClosed()
        }
    }
    // Menubar-first startup (CLAUDE.md §2.1): the main window opens only
    // via the menubar `openWindow` action, never automatically at launch
    // or via state restoration. An activation-policy change cannot suppress
    // window presentation, so this is the declarative fix.
    .defaultLaunchBehavior(.suppressed)
    .restorationBehavior(.disabled)
    // Tall enough for the Overview of two profiles.
    .defaultSize(width: 900, height: 640)

    // The setup of a profile. It opens by itself only at the first start
    // of an install with no profile; else the menu, the Overview, and
    // the profile switcher open it.
    Window(viewModel.localized("setup_window_title"), id: Self.setupWindowID) {
      SetupWindowContent(viewModel: viewModel)
    }
    .defaultLaunchBehavior(.suppressed)
    .restorationBehavior(.disabled)
    .windowResizability(.contentSize)

    Settings {
      SettingsView(viewModel: viewModel)
    }
  }

  /// Gives the view model the one way to the window. SwiftUI hands
  /// `openWindow` out only while it makes the scenes.
  private func connectMainWindow() {
    viewModel.presentMainWindow = { openWindow(id: Self.mainWindowID) }
  }

  /// The same for the setup window, which also closes from the view
  /// model when the setup ends.
  private func connectSetup() {
    viewModel.presentSetup = { openWindow(id: Self.setupWindowID) }
    viewModel.dismissSetup = { dismissWindow(id: Self.setupWindowID) }
  }

  /// The same for Settings. With no window open the app is in the
  /// background, and Settings would open behind the app in front.
  private func connectSettings() {
    viewModel.presentSettings = {
      NSApp.activate()
      openSettings()
    }
  }
}
