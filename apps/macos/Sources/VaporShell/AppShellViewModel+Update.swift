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
  /// behind the actions that were clicked, on each of their queues, so
  /// every one of them ends first: a restore can go on for minutes after
  /// its window closed.
  public func lookForUpdate() {
    guard let isReplaced = bundleIsReplaced else {
      return
    }
    Self.run(behind: actionQueues[...]) { [weak self] in
      let isReplaced = isReplaced()
      DispatchQueue.main.async { self?.take(isReplaced: isReplaced) }
    }
  }

  /// The queues of the actions that change something. The setup has one of
  /// its own, and it holds an update back as long as it is open.
  var actionQueues: [DispatchQueue] {
    [lifecycleQueue, Self.answerQueue, Self.trashQueue, Self.profilesQueue]
  }

  /// Runs `look` once each of `queues` has done what it has now. It goes
  /// from one to the next and holds none.
  private nonisolated static func run(
    behind queues: ArraySlice<DispatchQueue>, _ look: @escaping @Sendable () -> Void
  ) {
    guard let queue = queues.first else {
      look()
      return
    }
    queue.async { run(behind: queues.dropFirst(), look) }
  }

  /// Something that can hold an update back ended: a window or the menu
  /// closed, a sign-in or the question of an uninstall ended.
  public func goOnWithUpdate() {
    if updateWaits {
      lookForUpdate()
    }
  }

  /// A window with a title bar closed, whichever it was.
  public func handleWindowClosed() {
    settingsWereOpened = false
    goOnWithUpdate()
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
  /// in front of the user, with what was typed into it. A window that was
  /// asked for counts from the request: SwiftUI can take a second to put
  /// it on the screen. The new app takes the daemon as it is, so a start
  /// that waits for the repair of `vapor.json` comes first.
  private func mayEndForUpdate(_ starter: any InstalledAppStarting) -> Bool {
    let isInUse = hasOpenWindow || settingsWereOpened || starter.isInUse
    return !isInUse && !isQuitting && !startWaitsForTheRepair && signInCancellations.isEmpty
      && uninstallFlow == .idle
  }
}
