import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// The start of the app binary. `vapor uninstall` starts it with one
/// argument to remove the login item and end, before SwiftUI starts: the
/// app would write a log line and its preferences.
///
/// The build before starts it with another argument when an install
/// replaced that build. It then waits for the end of that app before it
/// reads or shows anything.
@main
enum VaporMain {
  /// What runs, read before an install can change it. `nil` for a build
  /// that is no app bundle, which `swift run` starts.
  static let build =
    Bundle.main.bundleURL.pathExtension == "app"
    ? InstalledBuild(runningAt: Bundle.main.bundleURL) : nil
  static let updateStart = UpdateStart(arguments: CommandLine.arguments)

  static func main() {
    if CommandLine.arguments.dropFirst().first == VaporConstants.Uninstall.removeLoginItemFlag {
      exit(LoginItemRemoval.run())
    }
    _ = build
    if let updateStart {
      // The old app ends when macOS tells it that this one started, and
      // macOS says that once this process has registered as an app.
      _ = NSApplication.shared
      if !updateStart.waitForTheEndOfTheOldApp() {
        StructuredLogger(component: "app-lifecycle").warning(
          "The app before the update did not end; two may show in the menu bar",
          metadata: ["old_process": String(updateStart.oldApp)])
      }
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
    if VaporMain.updateStart == nil {
      viewModel.bootstrapDaemonLifecycleIfNeeded()
    } else {
      viewModel.followDaemonAfterUpdate()
    }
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
    .defaultSize(Design.Size.window)
    .commands {
      // Settings is a place in the main window.
      CommandGroup(replacing: .appSettings) {
        Button(viewModel.localized("menubar_settings")) { viewModel.openSettings() }
          .keyboardShortcut(",")
      }
      CommandGroup(replacing: .sidebar) {
        Button(viewModel.localized(viewModel.sidebarIsHidden ? "sidebar_show" : "sidebar_hide")) {
          viewModel.sidebarIsHidden.toggle()
        }
        .keyboardShortcut("s", modifiers: [.command, .control])
      }
      CommandMenu(viewModel.localized("menu_profile")) {
        let profiles = viewModel.profileSelection.profiles ?? []
        ForEach(Array(profiles.enumerated()), id: \.element.id) { index, profile in
          let button = Button(profile.name) {
            viewModel.openMainWindow(onProfile: profile.id, pane: nil)
          }
          if index < 9 {
            button.keyboardShortcut(KeyEquivalent(Character(String(index + 1))))
          } else {
            button
          }
        }
        if !profiles.isEmpty {
          Divider()
        }
        Button(viewModel.localized("setup_add_profile")) { viewModel.openSetup() }
        // Home and the menu bar item pause the profile that they show.
        if profiles.count > 1 {
          let states = viewModel.state.profiles
          let isPaused = !states.isEmpty && states.allSatisfy(\.isPaused)
          Button(viewModel.localized(isPaused ? "menubar_resume_all" : "menubar_pause_all")) {
            if isPaused {
              viewModel.resumeSync()
            } else {
              viewModel.pauseSync()
            }
          }
          .disabled(!viewModel.state.canSync)
        }
      }
    }
    // The surface goes to the top edge, and the page is a panel on it.
    .windowStyle(.hiddenTitleBar)

    // The setup of a profile. It opens by itself only at the first start
    // of an install with no profile; else the menu, Home, and Settings
    // open it.
    Window(viewModel.localized("setup_window_title"), id: Self.setupWindowID) {
      SetupWindowContent(viewModel: viewModel)
    }
    .defaultLaunchBehavior(.suppressed)
    .restorationBehavior(.disabled)
    .windowResizability(.contentSize)
    // The setup goes to the top edge of its window.
    .windowStyle(.hiddenTitleBar)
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
}
