import Foundation
import VaporCore

/// What every action of the user has in common: it runs off the main
/// actor, its failure shows where the user started it, and the app reads
/// the daemon when it ended, so the screen does not wait for the next
/// health tick.
extension AppShellViewModel {
  /// Runs `operation` on `queue` (the lifecycle queue when there is
  /// none), hands its result to `completion`, and reads the daemon.
  /// `isSettled` says when the daemon shows the effect of an action that
  /// worked; the reads until then are bounded.
  func perform<Value: Sendable>(
    _ action: ShellAction,
    on queue: DispatchQueue? = nil,
    until isSettled: @escaping DaemonHealthMonitor.Settled = { reading, _ in reading.isSettled },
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
        case .success:
          self.clearFailure(of: action)
          completion(result)
          self.healthMonitor.readNow(until: isSettled)
        case .failure(let error):
          self.report(error, of: action)
          completion(result)
          self.healthMonitor.readNow()
        }
      }
    }
  }

  func report(_ error: any Error, of action: ShellAction) {
    state.actionFailure = ActionFailure(action: action, reason: localization.reason(for: error))
    logger.error(
      "An action did not work",
      metadata: ["action": action.rawValue, "error": String(describing: error)]
    )
  }

  /// A command can work and start no daemon, because the crash-loop
  /// guard holds the start back. For the user that is a failure.
  func reportHeldBackStart(_ result: DaemonLifecycleActionResult, of action: ShellAction) {
    if case .relaunchDeferred(let seconds) = result {
      report(DaemonStartHeldBack(seconds: seconds), of: action)
    }
  }

  func clearFailure(of action: ShellAction) {
    if state.actionFailure?.action == action {
      state.actionFailure = nil
    }
  }
}
