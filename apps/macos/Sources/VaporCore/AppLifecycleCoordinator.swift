import Foundation

@MainActor
public protocol AppRuntimeControlling {
  func setDockVisible(_ isVisible: Bool)
  /// Whether macOS has the app in front of the others now.
  var isInFront: Bool { get }
  /// A request. macOS can refuse it, and it can come late.
  func askForFront()
  func terminateApplication()
  /// Ends the app at once, after `vapor uninstall` removed it. AppKit
  /// does no work at the end: a window that saves its place would write
  /// the preferences of the app again.
  func endAfterUninstall()
}

@MainActor
public struct NoopAppRuntimeController: AppRuntimeControlling {
  public init() {}

  public func setDockVisible(_: Bool) {}

  public var isInFront: Bool { true }

  public func askForFront() {}

  public func terminateApplication() {}

  public func endAfterUninstall() {}
}

@MainActor
public final class AppLifecycleCoordinator {
  private let daemonLifecycleManager: DaemonLifecycleManager
  private let runtimeController: any AppRuntimeControlling
  private let logger: StructuredLogger

  public init(
    daemonLifecycleManager: DaemonLifecycleManager,
    runtimeController: any AppRuntimeControlling,
    logger: StructuredLogger = StructuredLogger(component: "app-lifecycle-coordinator")
  ) {
    self.daemonLifecycleManager = daemonLifecycleManager
    self.runtimeController = runtimeController
    self.logger = logger
  }

  public func handleMainWindowClosed() {
    runtimeController.setDockVisible(false)
    logger.info("Main window closed; switched to menubar-only surface")
  }

  public func handleOpenFromMenuBar() {
    runtimeController.setDockVisible(true)
    logger.info("Main window opens; Vapor shows in the Dock")
  }

  /// The main window is on the screen. The request for the front came
  /// before it, so a refusal, or another app that came to the front in
  /// between, leaves the window behind that app. `asksForFront` says that
  /// the user opened the window in Vapor, and gives one more request.
  public func handleMainWindowShown(asksForFront: Bool) {
    let isInFront = runtimeController.isInFront
    logger.info("Main window shows", metadata: ["inFront": String(isInFront)])
    if asksForFront, !isInFront {
      runtimeController.askForFront()
    }
  }

  /// Stops the daemon and then terminates the app. The stop runs on
  /// `queue` (the caller's single lifecycle-operation queue) so it
  /// serializes behind any pending auto-launch toggle (a queued
  /// `installAndEnable` must not start the daemon *after* this stop) and
  /// never blocks the main actor; the whole path is bounded by the CLI's
  /// own subprocess timeout. `terminateApplication()` runs afterward on
  /// the main actor, so quit is always the last lifecycle operation.
  public func handleQuitFromMenuBar(serializingOn queue: DispatchQueue) async {
    let manager = daemonLifecycleManager
    let logger = self.logger
    await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
      queue.async {
        do {
          try manager.stopDaemonForTermination()
        } catch {
          logger.error(
            "Daemon stop request failed during quit",
            metadata: ["error": String(describing: error)]
          )
        }
        continuation.resume()
      }
    }

    runtimeController.terminateApplication()
    logger.warning("Quit requested from menubar; app termination requested")
  }
}
