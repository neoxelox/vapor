import VaporCore

/// The pause after repeated crashes of the daemon.
extension AppShellViewModel {
  /// The banner goes when a read finds the daemon out of the pause, so
  /// an acknowledgement that failed keeps it.
  func acknowledgeCrashLoopPause() {
    logger.warning("Acknowledging the crash-loop pause from the app")
    perform(.acknowledgeCrashLoop) { try $0.acknowledgeCrashLoopPause() }
  }
}
