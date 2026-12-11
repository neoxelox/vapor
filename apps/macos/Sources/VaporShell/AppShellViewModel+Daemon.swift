import VaporCore

/// The start of the daemon with the app, and the reads of its state.
extension AppShellViewModel {
  public func bootstrapDaemonLifecycleIfNeeded() {
    guard !hasScheduledBootstrap else {
      return
    }

    hasScheduledBootstrap = true
    logger.info("Scheduling non-blocking daemon lifecycle bootstrap")

    perform(.bootstrap) {
      try Self.bootstrap($0)
    } completion: { [weak self] outcome in
      guard let self else {
        return
      }
      // Whatever became of the start, the app follows the daemon from
      // here: the read that ends this action is the first one.
      self.healthMonitor.start()
      if case .success(let bootstrap) = outcome {
        self.show(bootstrap)
      }
    }
  }

  /// What the start of the daemon gave: its result, and what macOS did
  /// with the login item.
  typealias Bootstrap = (DaemonLifecycleActionResult, LoginItemRegistrationOutcome)

  nonisolated static func bootstrap(_ manager: DaemonLifecycleManager) throws -> Bootstrap {
    let result = try manager.bootstrapIfNeeded()
    return (result, manager.lastLoginItemRegistrationOutcome())
  }

  func show(_ bootstrap: Bootstrap) {
    let (result, loginItemOutcome) = bootstrap
    state.loginItemRequiresApproval = Self.loginItemNeedsAttention(loginItemOutcome)
    logger.info(
      "Daemon lifecycle bootstrap completed",
      metadata: ["result": String(describing: result)]
    )
    reportHeldBackStart(result, of: .bootstrap)
  }

  /// Shows what one read of the daemon found. The Rust core owns
  /// detection and restart policy; the app only reflects the answer.
  func apply(_ reading: DaemonReading) {
    let status = reading.status
    state.crashLoopPaused = reading.service.health == .crashLoopPaused
    // A toggle that runs shows what the user asked for; a read that
    // started before it would put the old value back.
    if autoLaunchChangesInProgress == 0,
      state.autoLaunchEnabled != reading.service.autoLaunchEnabled
    {
      state.autoLaunchEnabled = reading.service.autoLaunchEnabled
      clearFailure(of: .startAtLogin)
      clearFailure(of: .stopNow)
    }
    // A configuration issue owns the Error state until it is fixed;
    // otherwise the daemon's own status drives the surface.
    if !state.hasConfigurationIssue {
      state.syncState = SyncSurfaceState.from(reading)
    }
    state.syncDetail = AppShellState.syncDetail(for: state.syncState, status: status)
    if state.syncDetail == nil, state.syncState == .error, let status, status.failed > 0 {
      state.syncDetail = localized("sync_detail_failed_format", String(status.failed))
    }
    state.scanIsWaiting = status?.scanIsWaiting ?? false
    state.scanIsRunning = status?.scanIsRunning ?? false
    state.restartRequired = status?.restartRequired
    state.otherVolumeFolders = status?.otherVolumeFolders ?? .none
    state.filesStillWritten = status?.filesStillWritten ?? 0
    clearFailuresThatEnded(by: reading)
    daemonAnswers = status != nil
    // Below are facts about the profiles that last, so a read without a
    // status answer (daemon stopped or restarting) keeps what is known
    // instead of pretending nothing is waiting.
    guard let status else {
      return
    }
    state.decisions = status.decisions
    state.signInRequired = status.signInRequired
    if !status.provider.isEmpty {
      state.providerName = VaporConstants.Provider.displayName(forKind: status.provider)
    }
  }

  /// A failure can end by itself, or in a terminal: what did not happen
  /// has happened after all, and the sentence about it is no longer
  /// true.
  private func clearFailuresThatEnded(by reading: DaemonReading) {
    if reading.service.health != .crashLoopPaused {
      clearFailure(of: .acknowledgeCrashLoop)
    }
    guard let status = reading.status else {
      return
    }
    clearFailure(of: .bootstrap)
    // A daemon that answered all the time is the one that the restart
    // was to replace.
    if !daemonAnswers {
      clearFailure(of: .restart)
    }
    if status.scanIsRunning {
      clearFailure(of: .syncNow)
    }
    if status.signInRequired.isEmpty {
      clearFailure(of: .signIn)
    }
  }

  /// A daemon that could not be read keeps the state it last had. The
  /// app that never had one says why instead of checking for ever.
  func applyFailedReading(_ error: any Error) {
    guard state.syncState == .checking else {
      return
    }
    state.syncState = .error
    state.syncDetail = localization.reason(for: error)
  }
}
