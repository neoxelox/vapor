import Foundation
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
      try $0.bootstrapIfNeeded()
    } completion: { [weak self] outcome in
      guard let self else {
        return
      }
      // Whatever became of the start, the app follows the daemon from
      // here: the read that ends this action is the first one.
      self.healthMonitor.start()
      switch outcome {
      case .success(let result):
        self.show(result)
      case .failure:
        self.keepTheStartForTheRepair()
      }
    }
  }

  /// The CLI registers no job while it cannot read `vapor.json`. With no
  /// daemon that runs, the start that the user asked for by opening the
  /// app still has to happen, and the repair of the file does it. With one
  /// that runs there is nothing to start, and one that stops later was
  /// stopped by the user.
  private func keepTheStartForTheRepair() {
    // The repair can come before the app learns that the start failed.
    let hadIssue = state.hasConfigurationIssue
    readChangedConfiguration()
    guard hadIssue || state.hasConfigurationIssue, mayUseTheRuntimeDirectory else {
      return
    }
    let manager = daemonLifecycleManager
    lifecycleQueue.async { [weak self] in
      let runs = (try? manager.daemonStatus()) != nil
      DispatchQueue.main.async {
        guard let self, !runs, self.mayUseTheRuntimeDirectory else {
          return
        }
        if self.state.hasConfigurationIssue {
          self.startWaitsForTheRepair = true
        } else {
          self.startSync()
        }
      }
    }
  }

  /// The start of the app after an update takes the daemon as it is. The
  /// supervisor brings the daemon of the installed build, and one that
  /// the user stopped stays stopped, which a bootstrap would start.
  public func followDaemonAfterUpdate() {
    guard !hasScheduledBootstrap else {
      return
    }

    hasScheduledBootstrap = true
    logger.info("Started after an update; the daemon goes on as it is")
    let manager = daemonLifecycleManager
    let monitor = healthMonitor
    lifecycleQueue.async { [weak self] in
      // A read says whether macOS blocks the login item.
      manager.takeLoginItemAsItIs()
      // With no profile yet, the first one still starts the daemon, as
      // after a bootstrap that found none.
      let hasNoProfile = (try? manager.profiles())?.isEmpty == true
      DispatchQueue.main.async {
        self?.bootstrapFoundNoProfile = hasNoProfile
        monitor.start()
        monitor.readNow()
      }
    }
  }

  /// Starts a daemon that was stopped, as the start of the app does.
  public func startSync() {
    logger.info("Requesting the start of the daemon")
    perform(.bootstrap) {
      try $0.bootstrapIfNeeded()
    } completion: { [weak self] outcome in
      if case .success(let result) = outcome {
        self?.show(result)
      }
    }
  }

  /// Reads the daemon for somebody who looks now: the menu or the
  /// window opens.
  public func refresh() {
    healthMonitor.refresh()
  }

  /// What the start of the daemon gave.
  func show(_ result: DaemonLifecycleActionResult) {
    logger.info(
      "Daemon lifecycle bootstrap completed",
      metadata: ["result": String(describing: result)]
    )
    bootstrapFoundNoProfile = result == .notSetUp
    startWaitsForTheRepair = false
    reportPausedStart(result, of: .bootstrap)
  }

  /// Takes a read of the monitor. One that began before the last
  /// request shows the daemon as it was before the action that asked,
  /// and the read for that request comes next.
  func take(_ reading: DaemonReading, request: Int) {
    if request == healthMonitor.lastRequest {
      apply(reading)
    }
  }

  /// Shows what one read of the daemon found. The Rust core owns
  /// detection and restart policy; the app only reflects the answer.
  func apply(_ reading: DaemonReading) {
    // This read began before the app knew of the repair. Another one
    // follows, and that one shows the state.
    guard !readChangedConfiguration() else {
      return
    }
    let status = reading.status
    state.crashLoopPaused = reading.service.health == .crashLoopPaused
    // A setting that the CLI cannot read stays as the app knows it.
    if let autoLaunchEnabled = reading.service.autoLaunchEnabled {
      // A toggle that runs shows what the user asked for; a read that
      // started before it would put the old value back.
      if autoLaunchChangesInProgress == 0, state.autoLaunchEnabled != autoLaunchEnabled {
        state.autoLaunchEnabled = autoLaunchEnabled
        clearFailure(of: .startAtLogin)
      }
      state.loginItemRequiresApproval = reading.loginItemIsBlocked
    }
    state.serviceIsStopped = [.stoppedExpected, .notInstalled].contains(reading.service.health)
    state.showStates(of: reading, copy: localization, at: clock())
    showTheNextForm()
    state.scanIsRunning = status?.scanIsRunning ?? false
    state.restartRequired = status?.restartRequired
    state.pauseProblem = status?.pauseProblem
    state.otherVolumeFolders = status?.otherVolumeFolders ?? .none
    state.filesStillWritten = status?.filesStillWritten ?? 0
    clearFailuresThatEnded(by: reading)
    endAskedSyncs(isFollowedUp: reading.isFollowedUp)
    knowsTheState = knowsTheState || status != nil || state.syncState != .checking
    state.daemonIsReachable = status != nil
    applyProfiles(of: reading)
    remember(reading.questions)
    offerSetupAtFirstStart(reading)
    startWithFirstProfile(reading)
    readActivity(after: reading)
    readStats(after: reading)
    readDiagnostics(after: reading)
    applyDecisions(of: reading)
    applyTrash(of: reading)
    notify(about: reading)
    applyProfileSettings(of: reading)
    // Below are facts about the profiles that last, so a read without a
    // status answer (daemon stopped or restarting) keeps what is known
    // instead of pretending nothing is waiting.
    guard let status else {
      endStoredSignIns(isFollowedUp: reading.isFollowedUp)
      return
    }
    state.decisions = status.decisions
    applySignIns(status.signInRequired, isFollowedUp: reading.isFollowedUp)
    if !status.provider.isEmpty {
      state.providerName = VaporConstants.Provider.displayName(forKind: status.provider)
    }
  }

  /// The daemon says nothing at the moment when a form had its time, so the
  /// app reads again then.
  private func showTheNextForm() {
    guard !waitsForTheNextForm, let next = state.profiles.compactMap(\.turnsAt).min() else {
      return
    }
    waitsForTheNextForm = true
    delay(max(next.timeIntervalSince(clock()), 0)) { [weak self] in
      self?.waitsForTheNextForm = false
      self?.refresh()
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
    startWaitsForTheRepair = false
    // A daemon that answered all the time is the one that the restart
    // was to replace.
    if !state.daemonIsReachable {
      clearFailure(of: .restart)
    }
    if status.scanIsRunning {
      clearFailure(of: .syncNow)
    }
    let profile = state.actionFailure?.profileId
    if Self.shows(pause: true, of: profile, in: status) {
      clearFailure(of: .pause)
    }
    // The daemon has no row for a profile that Vapor did not switch on.
    let isStillOff = (reading.profiles ?? profileSelection.profiles ?? []).contains {
      !$0.isEnabled && (profile == nil || $0.id == profile)
    }
    if !isStillOff, Self.shows(pause: false, of: profile, in: status) {
      clearFailure(of: .resume)
    }
  }

  /// A daemon that could not be read keeps the state it last had. The
  /// app that never had one says why instead of checking for ever, after
  /// the last of the reads that follow each other.
  func applyFailedReading(_ error: any Error, isFollowedUp: Bool = false) {
    // The file says what it says without the CLI. After a repair another
    // read of the daemon follows.
    guard !readChangedConfiguration(), !isFollowedUp else {
      return
    }
    endAskedSyncs(isFollowedUp: false)
    knowsTheState = true
    readActivity()
    readStats()
    readDiagnosticsAfterFailedReading()
    readOpenQuestions()
    readTrash()
    guard !state.hasConfigurationIssue, state.syncState == .checking, !state.daemonIsReachable
    else {
      return
    }
    state.syncState = .error
    state.syncDetail = localization.reason(for: error)
    state.cause = nil
  }
}
