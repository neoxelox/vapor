import AppKit
import VaporCore
import VaporShell

/// Starts Vapor again after an install put another build in the place of
/// the one that runs. macOS says when the bundle changes and when a
/// window closes, and `AppShellViewModel` decides.
@MainActor
final class UpdateRestart: InstalledAppStarting {
  private let bundleURL = Bundle.main.bundleURL
  private let menuIsOpen: () -> Bool
  private var watcher: BundleWatcher?
  /// The app was hidden with a window open. macOS then says that none of
  /// its windows is visible.
  private var hidesWindow = false

  init(viewModel: AppShellViewModel, build: InstalledBuild, menuIsOpen: @escaping () -> Bool) {
    self.menuIsOpen = menuIsOpen
    viewModel.followUpdates(with: self, isReplaced: build.isReplaced)
    watcher = BundleWatcher(bundleURL: bundleURL, queue: .main) { [weak viewModel] in
      MainActor.assumeIsolated { viewModel?.lookForUpdate() }
    }
    if watcher == nil {
      StructuredLogger(component: "app-lifecycle").warning(
        "macOS gave no watch on the app bundle; after an update, Vapor has to be quit and opened")
    }
    // The window that closes is on the screen until the next turn.
    NotificationCenter.default.addObserver(
      forName: NSWindow.willCloseNotification, object: nil, queue: .main
    ) { [weak viewModel] _ in
      DispatchQueue.main.async { viewModel?.goOnWithUpdate() }
    }
    NotificationCenter.default.addObserver(
      forName: NSApplication.willHideNotification, object: nil, queue: .main
    ) { [weak self] _ in
      MainActor.assumeIsolated { self?.hidesWindow = Self.hasOpenWindow }
    }
    NotificationCenter.default.addObserver(
      forName: NSApplication.didUnhideNotification, object: nil, queue: .main
    ) { [weak self, weak viewModel] _ in
      MainActor.assumeIsolated {
        self?.hidesWindow = false
        // The window can have closed while the app was hidden.
        viewModel?.goOnWithUpdate()
      }
    }
    // An install can have ended between the start of this process and
    // the watch.
    viewModel.lookForUpdate()
  }

  var isInUse: Bool {
    menuIsOpen() || hidesWindow || Self.hasOpenWindow
  }

  /// Every window of the app that a person opens has a title bar, and
  /// the one that holds the menu bar item has none.
  private static var hasOpenWindow: Bool {
    NSApp.windows.contains {
      $0.styleMask.contains(.titled) && ($0.isVisible || $0.isMiniaturized)
    }
  }

  func startInstalledApp(_ done: @escaping @MainActor ((any Error)?) -> Void) {
    let configuration = NSWorkspace.OpenConfiguration()
    configuration.createsNewApplicationInstance = true
    configuration.activates = false
    configuration.addsToRecentItems = false
    configuration.arguments = UpdateStart.arguments(
      oldApp: ProcessInfo.processInfo.processIdentifier)
    // macOS starts the new app with none of the variables of this one,
    // and one of them can name the runtime directory.
    configuration.environment = ProcessInfo.processInfo.environment.filter {
      $0.key.hasPrefix("VAPOR_")
    }
    NSWorkspace.shared.openApplication(at: bundleURL, configuration: configuration) { _, error in
      DispatchQueue.main.async { done(error) }
    }
  }
}
