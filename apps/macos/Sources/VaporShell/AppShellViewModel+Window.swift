import Foundation
import VaporCore

/// The main window, the menu bar item, and the end of the app.
extension AppShellViewModel {
  public func configureAppRuntimeControllerIfNeeded(_ runtimeController: any AppRuntimeControlling)
  {
    guard self.runtimeController == nil else {
      return
    }

    self.runtimeController = runtimeController
    refreshLifecycleCoordinator()
    logger.debug("Configured app runtime lifecycle controller")
  }

  public func prepareMenubarOnlyStartupSurface() {
    DispatchQueue.main.async { [weak self] in
      guard let self else {
        return
      }

      self.leaveDockWithLastWindow()
      self.logger.info("Prepared menubar-only startup surface")
    }
  }

  public func handleMainWindowClosed() {
    isMainWindowOpen = false
    userOpensMainWindow = false
    goOnWithUpdate()
    leaveDockWithLastWindow()
  }

  /// A window of Vapor is open: the main window or the setup.
  var hasOpenWindow: Bool {
    isMainWindowOpen || setup != nil
  }

  /// Each window that closes calls this, and the last one takes the app
  /// out of the Dock. An app that leaves the Dock goes behind the other
  /// apps, and macOS can refuse it the front after that, so a window that
  /// is still open would be behind them.
  func leaveDockWithLastWindow() {
    guard !hasOpenWindow else {
      return
    }
    lifecycleCoordinator?.handleLastWindowClosed()
  }

  /// The window that `openMainWindow` opened is on the screen.
  public func handleMainWindowShown() {
    let asksForFront = userOpensMainWindow
    userOpensMainWindow = false
    lifecycleCoordinator?.handleMainWindowShown(asksForFront: asksForFront)
  }

  /// Opens the main window, or brings the open one to the front. The one
  /// way to it, for the menu and for everything else that leads there.
  /// `profile` is the profile to look at, when the caller has one. With
  /// none, a window that opens follows the rule of `ProfileSelection`,
  /// and an open one stays on its profile. `pane` is the sidebar item to
  /// show, by its accessibility identifier. With none the window stays on
  /// its pane. One that this build does not have gives the first one,
  /// Home. `byUser` is false when no click on Vapor asked for the window.
  /// Such a window gets no second request for the front.
  public func openMainWindow(
    onProfile profile: SyncProfile.ID? = nil, pane: String? = nil, byUser: Bool = true
  ) {
    if profile != nil || !isMainWindowOpen {
      profileSelection.open(on: profile, states: state.profiles)
      readStats()
    }
    if let pane {
      selectedPane = panes.contains(pane) ? pane : panes.first
    }
    if byUser, !isMainWindowOpen {
      userOpensMainWindow = true
    }
    isMainWindowOpen = true
    lifecycleCoordinator?.handleOpenFromMenuBar()
    presentMainWindow()
  }

  /// Settings is a place in the main window. With no page it stays on the
  /// one that was open last.
  public func openSettings(at page: SettingsPage? = nil) {
    if let page {
      settingsPath = [page]
    }
    openMainWindow(pane: AccessibilityID.Sidebar.settings)
  }

  public func handleQuitFromMenuBar() async {
    // Drain the health tick off the main actor first: `stop()` blocks on
    // the health queue behind any in-flight `vapor service status`, which
    // could otherwise beachball the main thread. Running it on
    // `lifecycleQueue` also orders it ahead of the coordinator's stop on
    // the same queue.
    let monitor = self.healthMonitor
    await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
      lifecycleQueue.async {
        monitor.stop()
        continuation.resume()
      }
    }
    await lifecycleCoordinator?.handleQuitFromMenuBar(serializingOn: lifecycleQueue)
  }

  func refreshLifecycleCoordinator() {
    guard let runtimeController else {
      lifecycleCoordinator = nil
      return
    }

    lifecycleCoordinator = AppLifecycleCoordinator(
      daemonLifecycleManager: daemonLifecycleManager,
      runtimeController: runtimeController
    )
  }
}
