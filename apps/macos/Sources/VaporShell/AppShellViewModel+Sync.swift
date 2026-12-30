import VaporCore

/// How far a sync is that the user asked for by hand.
enum AskedSync {
  /// The command runs. A read of the daemon that ends now began before it.
  case isSent
  /// The daemon took it, and the reads that follow say when its scan ended.
  case isTaken
}

/// What the user asks of the running daemon.
extension AppShellViewModel {
  /// The user's on-demand sync, of one profile or of all of them when
  /// `profile` is `nil`: the daemon scans both roots without waiting for
  /// an idle moment, releases deferred work, and tries each file that
  /// waits for its next try at once. The daemon takes the request a
  /// moment after it accepted it, so a read in the first second can still
  /// show the state before the scan.
  public func syncNow(profile: String? = nil) {
    logger.info("Requesting an on-demand sync", metadata: ["profile": profile ?? "all"])
    let scanEnded: DaemonHealthMonitor.Settled = { reading, waited in
      waited >= VaporConstants.Daemon.followUpFirstDelaySeconds
        && reading.isSettled
        && !(reading.status.map { Self.scanRuns(of: profile, in: $0) } ?? false)
    }
    askedSyncs[profile] = .isSent
    perform(.syncNow, profile: profile, until: scanEnded) {
      try $0.reconcile(profile: profile)
    } completion: { [weak self] result in
      switch result {
      case .success: self?.askedSyncs[profile] = .isTaken
      case .failure: self?.askedSyncs[profile] = nil
      }
    }
  }

  /// A scan of the folders of `profile` runs, or with `nil` one of any.
  nonisolated static func scanRuns(of profile: String?, in status: DaemonStatusSnapshot) -> Bool {
    status.profiles.first { $0.id == profile }?.scanIsRunning ?? status.scanIsRunning
  }

  /// A sync that the user asked for by hand runs for the profile of Home, or
  /// for all of them.
  public var homeAsksForSync: Bool {
    guard let homeProfileID else {
      return !askedSyncs.isEmpty
    }
    return askedSyncs[homeProfileID] != nil || askedSyncs[nil] != nil
  }

  /// The last of the reads that follow an action has come. A scan of many
  /// files can go on after it, and the state of the daemon shows that.
  func endAskedSyncs(isFollowedUp: Bool) {
    if !isFollowedUp, askedSyncs.values.contains(.isTaken) {
      askedSyncs = askedSyncs.filter { $0.value != .isTaken }
    }
  }

  /// Holds sync until the user resumes it, of one profile or of all of
  /// them when `profile` is `nil`.
  public func pauseSync(profile: String? = nil) {
    logger.info("Requesting a pause", metadata: ["profile": profile ?? "all"])
    perform(.pause, profile: profile, until: Self.isPaused(true, profile: profile)) {
      try $0.pause(profile: profile)
    }
  }

  /// Ends the pause, with the same choice. A profile that is off in
  /// `vapor.json` is switched on. One that Vapor refuses to switch on keeps no
  /// other one in the pause.
  public func resumeSync(profile: String? = nil) {
    logger.info("Requesting a resume", metadata: ["profile": profile ?? "all"])
    let off = (profileSelection.profiles ?? [])
      .filter { !$0.isEnabled && (profile == nil || $0.id == profile) }.map(\.id)
    perform(.resume, profile: profile, until: Self.isPaused(false, profile: profile)) { daemon in
      if profile == nil {
        try daemon.resume(profile: nil)
      }
      let switchedOn = off.map { id in
        Result { try daemon.setEnabled(true, profile: id) }
      }
      for result in switchedOn {
        _ = try result.get()
      }
      if let profile {
        try daemon.resume(profile: profile)
      }
    }
  }

  /// Every profile is paused, so the menu Profile offers to resume them all.
  public var everythingIsPaused: Bool {
    state.profiles.isEmpty ? state.isPaused : state.profiles.allSatisfy(\.isPaused)
  }

  /// What is wrong with the pause, for a person.
  public func pauseText(of problem: String) -> String {
    if problem.hasPrefix(VaporConstants.pauseUnread) {
      return localized("pause_unread")
    }
    return localized(
      problem.hasPrefix(VaporConstants.earlierPauseReturns)
        ? "earlier_pause_returns" : "pause_not_saved")
  }

  /// The buttons of Home.
  public func syncHome() { syncNow(profile: homeProfileID) }
  public func pauseHome() { pauseSync(profile: homeProfileID) }
  public func resumeHome() { resumeSync(profile: homeProfileID) }

  /// Home pauses the profile that it shows and no other one.
  public var homePausesOneOfSeveral: Bool { homeProfileID != nil }

  /// What the pause button of Home does, with the name of the profile when
  /// there is more than one.
  public var homePauseTitle: String {
    pauseTitle(
      isPaused: homeState.isPaused, profile: homePausesOneOfSeveral ? selectedProfile : nil)
  }

  /// With `nil` there is one profile, and nobody has to say which one.
  func pauseTitle(isPaused: Bool, profile: SyncProfile?) -> String {
    guard let profile else {
      return localized(isPaused ? "menubar_resume" : "menubar_pause")
    }
    return localized(isPaused ? "home_resume_format" : "home_pause_format", profile.name)
  }

  /// The daemon takes a pause and a resume a moment after it accepted
  /// them.
  nonisolated static func isPaused(
    _ paused: Bool, profile: String?
  ) -> DaemonHealthMonitor.Settled {
    { reading, _ in
      reading.status.map { shows(pause: paused, of: profile, in: $0) } ?? reading.isSettled
    }
  }

  /// Whether `status` shows the pause of a profile, or of all of them
  /// when `profile` is `nil`, or with `pause` false, shows that there is
  /// none. A profile in error keeps that state under a pause, so it
  /// tells nothing about one.
  nonisolated static func shows(
    pause: Bool, of profile: String?, in status: DaemonStatusSnapshot
  ) -> Bool {
    let runStates = status.profiles
      .filter { profile == nil || $0.id == profile }
      .map(\.runState)
      .filter { $0 != VaporConstants.RunState.error }
    return pause
      ? !runStates.isEmpty && runStates.allSatisfy { $0 == VaporConstants.RunState.paused }
      : !runStates.contains(VaporConstants.RunState.paused)
  }

  /// Stop and start the daemon. Offered whenever the daemon reports a
  /// restart-required configuration change, and always on the page Help
  /// while `AppShellState.canRestart` holds. With auto-launch off there is
  /// no service to restart; the CLI says so, and the read after it shows
  /// the daemon as stopped rather than failed.
  public func restartDaemon() {
    logger.info("Requesting daemon restart")
    perform(.restart) {
      try $0.restartDaemon()
    } completion: { [weak self] outcome in
      guard let self, case .success(let result) = outcome else {
        return
      }
      self.reportPausedStart(result, of: .restart)
      if result == .notInstalled {
        self.logger.warning(
          "Daemon restart requested with no background service registered; turn on auto-launch to run sync in the background"
        )
      }
    }
  }
}
