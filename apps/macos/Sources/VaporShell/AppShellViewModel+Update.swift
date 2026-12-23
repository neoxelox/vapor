import Foundation
import VaporCore

/// What the app needs from macOS to start itself again.
@MainActor
public protocol InstalledAppStarting: AnyObject {
  /// Whether a window or the menu of Vapor is open.
  var isInUse: Bool { get }
  /// Starts the app that is installed now, next to this process and with
  /// no window. `done` gets the error of a start that did not work.
  func startInstalledApp(_ done: @escaping @MainActor ((any Error)?) -> Void)
}

/// The start of the app again after an install replaced its bundle. An
/// install does not end the app that runs, and that process keeps the
/// code of the build before.
///
/// The app starts only itself again. The daemon goes on: the supervisor
/// brings the new one, and a daemon that the user stopped stays stopped.
extension AppShellViewModel {
  /// From now on `lookForUpdate` works. `isReplaced` says whether the
  /// bundle holds another build, whole; it reads files.
  public func followUpdates(
    with starter: any InstalledAppStarting, isReplaced: @escaping @Sendable () -> Bool
  ) {
    installedAppStarter = starter
    bundleIsReplaced = isReplaced
  }

  /// Something in the bundle changed. Starts the installed build when it
  /// is another one, whole, and nobody uses this one. The look runs
  /// behind the actions that were clicked, so each of them ends first.
  public func lookForUpdate() {
    guard let isReplaced = bundleIsReplaced else {
      return
    }
    lifecycleQueue.async { [weak self] in
      let isReplaced = isReplaced()
      DispatchQueue.main.async { self?.take(isReplaced: isReplaced) }
    }
  }

  /// Something that can hold an update back ended: a window or the menu
  /// closed, a sign-in or the question of an uninstall ended.
  public func goOnWithUpdate() {
    if updateWaits {
      lookForUpdate()
    }
  }

  private func take(isReplaced: Bool) {
    guard isReplaced, let starter = installedAppStarter, !startsInstalledApp else {
      updateWaits = false
      return
    }
    guard mayEndForUpdate(starter) else {
      if !updateWaits {
        logger.info("An install replaced Vapor; the app starts again when it is not in use")
      }
      updateWaits = true
      return
    }
    updateWaits = false
    startsInstalledApp = true
    logger.info(
      "An install replaced Vapor; starting the installed build",
      metadata: ["running_version": VaporBuildInfo.version])
    starter.startInstalledApp { [weak self] error in
      guard let self else {
        return
      }
      if let error {
        self.startsInstalledApp = false
        self.logger.warning(
          "The installed build did not start; this one goes on until Vapor is quit and opened",
          metadata: ["error": String(describing: error)])
        return
      }
      // Not the way of Quit Vapor, which stops the daemon.
      self.runtimeController?.terminateApplication()
    }
  }

  /// The new app opens no window, so a window of this one would vanish
  /// in front of the user, with what was typed into it.
  private func mayEndForUpdate(_ starter: any InstalledAppStarting) -> Bool {
    !isQuitting && !starter.isInUse && signInCancellations.isEmpty && uninstallFlow == .idle
  }
}
