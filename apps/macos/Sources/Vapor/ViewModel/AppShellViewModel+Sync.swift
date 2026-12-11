import VaporCore

/// What the user asks of the running daemon.
extension AppShellViewModel {
  /// The user's on-demand sync: the daemon scans both roots without
  /// waiting for an idle moment and releases deferred work. The daemon
  /// takes the request a moment after it accepted it, so the first read
  /// can still show the state before the scan.
  func syncNow() {
    logger.info("Requesting an on-demand sync")
    let scanEnded: DaemonHealthMonitor.Settled = { reading, readsBefore in
      readsBefore > 0 && reading.isSettled && reading.status?.scanIsRunning != true
    }
    perform(.syncNow, until: scanEnded) { try $0.reconcile() }
  }

  /// Stop and start the daemon. Offered whenever the daemon reports a
  /// restart-required configuration change, and always from the menu bar
  /// while the background service exists. With auto-launch off there is
  /// no service to restart; the CLI says so, and the read after it shows
  /// the daemon as stopped rather than failed.
  func restartDaemon() {
    logger.info("Requesting daemon restart")
    perform(.restart) {
      try $0.restartDaemon()
    } completion: { [weak self] outcome in
      if case .success(.notInstalled) = outcome {
        self?.logger.warning(
          "Daemon restart requested with no background service registered; turn on auto-launch to run sync in the background"
        )
      }
    }
  }
}
