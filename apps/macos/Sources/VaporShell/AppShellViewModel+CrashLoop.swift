import VaporCore

/// The pause after repeated crashes of the daemon.
extension AppShellViewModel {
  /// Ends the pause and runs the start of the daemon that the pause held
  /// back. The supervisor would do that start at its next check, up to
  /// 30 seconds later, and whoever ended the pause waits for it now. The
  /// state changes when a read finds the daemon out of the pause, so an
  /// acknowledgement that failed keeps it.
  public func acknowledgeCrashLoopPause() {
    logger.warning("Acknowledging the crash-loop pause from the app")
    perform(.acknowledgeCrashLoop) { manager in
      try manager.acknowledgeCrashLoopPause()
      return Result { try Self.bootstrap(manager) }
    } completion: { [weak self] outcome in
      guard let self, case .success(let start) = outcome else {
        return
      }
      switch start {
      case .success(let bootstrap):
        self.show(bootstrap)
      case .failure(let error):
        // The pause is over, so this is a start that failed.
        self.report(error, of: .bootstrap)
      }
    }
  }
}
