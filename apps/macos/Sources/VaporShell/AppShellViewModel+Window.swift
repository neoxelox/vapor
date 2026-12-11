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

      self.lifecycleCoordinator?.handleMainWindowClosed()
      self.logger.info("Prepared menubar-only startup surface")
    }
  }

  public func handleMainWindowClosed() {
    lifecycleCoordinator?.handleMainWindowClosed()
  }

  public func handleOpenFromMenuBar() {
    lifecycleCoordinator?.handleOpenFromMenuBar()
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
