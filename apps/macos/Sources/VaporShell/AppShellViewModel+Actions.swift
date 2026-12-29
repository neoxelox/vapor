import Foundation
import VaporCore

/// What every action of the user has in common: it runs off the main
/// actor, its failure shows where the user started it, and the app reads
/// the daemon when it ended, so the screen does not wait for the next
/// health tick.
extension AppShellViewModel {
  /// Runs `operation` on `queue` (the lifecycle queue when there is
  /// none), hands its result to `completion`, and reads the daemon.
  /// `profile` is the one that the action is for, `nil` for all of them.
  /// `isSettled` says when the daemon shows the effect of an action that
  /// worked; the reads until then are bounded. `settledAfter` says it
  /// from what the action answered, in place of `isSettled`.
  func perform<Value: Sendable>(
    _ action: ShellAction,
    profile: String? = nil,
    on queue: DispatchQueue? = nil,
    until isSettled: @escaping DaemonHealthMonitor.Settled = { reading, _ in reading.isSettled },
    settledAfter: (@MainActor (Value) -> DaemonHealthMonitor.Settled)? = nil,
    _ operation: @escaping @Sendable (DaemonLifecycleManager) throws -> Value,
    completion: @escaping @MainActor (Result<Value, any Error>) -> Void = { _ in }
  ) {
    state.actionFailure = nil
    let daemonLifecycleManager = self.daemonLifecycleManager

    (queue ?? lifecycleQueue).async { [weak self] in
      let result = Result { try operation(daemonLifecycleManager) }
      // The main queue keeps the results in their order, which a task
      // for each of them would not.
      DispatchQueue.main.async { [weak self] in
        guard let self else {
          return
        }
        switch result {
        case .success(let value):
          self.clearFailure(of: action)
          completion(result)
          self.healthMonitor.readNow(until: settledAfter?(value) ?? isSettled)
        case .failure(let error):
          self.report(error, of: action, profile: profile)
          completion(result)
          self.healthMonitor.readNow()
        }
      }
    }
  }

  /// Gives `open` the page of the cloud folder of a profile. The app keeps
  /// no link: the CLI says it at each click.
  /// A second click while the first one is on its way opens nothing more.
  public func openInBrowser(_ profile: SyncProfile, _ open: @escaping @MainActor (URL) -> Void) {
    let id = profile.id
    guard mayUseTheRuntimeDirectory, pagesOnTheirWay.insert(id).inserted else {
      return
    }
    perform(.openInBrowser, profile: id, on: Self.linkQueue) {
      try $0.webPage(ofProfile: id)
    } completion: { [weak self] result in
      self?.pagesOnTheirWay.remove(id)
      if case .success(let page) = result {
        open(page)
      }
    }
  }

  /// A click never waits for a start of the daemon.
  static let linkQueue = DispatchQueue(label: "sh.arn.vapor.link", qos: .userInitiated)

  func report(_ error: any Error, of action: ShellAction, profile: String? = nil) {
    state.actionFailure = ActionFailure(
      action: action, profileId: profile, reason: localization.reason(for: error))
    log(
      "An action did not work", error,
      metadata: ["action": action.rawValue, "profile": profile ?? "all"])
  }

  /// Logs what did not work at the level that it has: INFO for a profile
  /// that is gone already, which needs nothing more, and for a question
  /// to the user, WARNING for what the
  /// user can need to act on (no sign-in, no route to the cloud, a cloud
  /// that does not answer), and ERROR for each other failure.
  func log(_ message: String, _ error: any Error, metadata: [String: String] = [:]) {
    var metadata = metadata
    metadata["error"] = String(describing: error)
    switch error {
    case is IgnoreRulesChanged,
      VaporCLIServiceError.refused(_, VaporConstants.Profile.refusedUnknown?, _),
      VaporCLIServiceError.refused(_, VaporConstants.Profile.refusedNoLink?, _):
      logger.info(message, metadata: metadata)
    case VaporCLIServiceError.refused(_, VaporConstants.Profile.accountSignInRequired?, _),
      VaporCLIServiceError.refused(_, VaporConstants.Profile.accountUnreachable?, _),
      VaporCLIServiceError.refused(_, VaporConstants.Profile.accountRateLimited?, _),
      VaporCLIServiceError.refused(_, VaporConstants.Profile.accountNoAnswer?, _):
      logger.warning(message, metadata: metadata)
    default:
      logger.error(message, metadata: metadata)
    }
  }

  /// A command can work and start no daemon, because the crash-loop
  /// guard holds the start back. In the pause that lasts until the user
  /// ends it. A shorter wait is no failure: the supervisor does the start
  /// when it ends, and the state says so.
  func reportPausedStart(_ result: DaemonLifecycleActionResult, of action: ShellAction) {
    if result == .relaunchDeferred(.infinity) {
      report(DaemonStartPaused(), of: action)
    }
  }

  func clearFailure(of action: ShellAction) {
    if state.actionFailure?.action == action {
      state.actionFailure = nil
    }
  }
}
