import Foundation
import VaporCore

/// The setup of a profile: the first run, "Add Profile", and the change
/// of the provider of a profile. One window, one setup at a time.
extension AppShellViewModel {
  /// The way to the setup, for every entry: the menu, Home, the
  /// profile switcher, and Settings. It sets up the first profile while
  /// the last read found none, and adds one while there is one. A second
  /// call brings the open window to the front.
  public func openSetup() {
    openSetup(for: setupPurpose)
  }

  /// "Change…" of the provider in Settings: the setup of a profile that
  /// exists, which keeps its folder on this device and its mode.
  public func openProviderChange(of profile: SyncProfile) {
    guard let provider = profilesPane.provider(profile.providerKind),
      let local = profile.localRoot
    else {
      return
    }
    openSetup(
      for: .changeProvider(
        ProfileBeforeChange(
          id: profile.id, name: profile.name, provider: provider.id,
          providerName: provider.name, needsSignIn: provider.needsSignIn, local: local,
          cloud: profile.cloudRoot, mode: profile.syncMode)))
  }

  private func openSetup(for purpose: SetupFlow.Purpose?) {
    if setup == nil {
      guard mayUseTheRuntimeDirectory else {
        return
      }
      guard let purpose else {
        logger.info("The setup does not open: the profiles could not be read")
        return
      }
      let count = profileSelection.profiles?.count ?? 0
      let model = SetupModel(
        purpose: purpose,
        suggestedName: purpose == .addProfile
          ? localized("setup_name_suggestion_format", Int64(count + 1)) : "",
        manager: daemonLifecycleManager, localization: localization,
        comeBack: { [weak self] in self?.openSetup() },
        mayRun: { [weak self] in self?.mayUseTheRuntimeDirectory ?? false },
        onEnd: { [weak self] in self?.setupEnded($0) })
      setup = model
      logger.info("The setup opens", metadata: ["purpose": purpose.name])
      model.load()
    }
    lifecycleCoordinator?.handleOpenFromMenuBar()
    presentSetup()
  }

  /// The setup that changes the provider of `profile` is open. It says
  /// what happens with the folder and the mode that the profile had when
  /// it opened, so the settings of the profile wait for its end.
  public func changesProvider(of profile: SyncProfile) -> Bool {
    setup?.flow.before?.id == profile.id
  }

  /// `nil` while the app cannot tell whether a profile exists: before
  /// the first read, and with a `vapor.json` that does not parse.
  public var setupPurpose: SetupFlow.Purpose? {
    profileSelection.profiles.map { $0.isEmpty ? .firstRun : .addProfile }
  }

  /// The close button of the window is Cancel.
  public func handleSetupWindowClosed() {
    setup?.cancel()
  }

  private func setupEnded(_ end: SetupEnd) {
    let purpose = setup?.purpose
    setup = nil
    dismissSetup()
    switch end {
    case .cancelled:
      goBackFromSetup()
    case .started(let profileId):
      // `vapor init` registered the jobs, so no second bootstrap.
      bootstrapFoundNoProfile = false
      openMainWindow(onProfile: profileId, pane: AccessibilityID.Sidebar.overview, byUser: false)
      healthMonitor.readNow()
      if purpose == .firstRun {
        logger.info("The first profile is set up")
        // Its last step said that Vapor asks to notify.
        askToNotify()
      }
    case .changedProvider(let change):
      goBackFromSetup()
      // No sheet asks for a one-way confirmation now: the question about
      // the new cloud folder in Decisions comes before it.
      takeConfirmation(of: change)
      healthMonitor.readNow(until: Self.shows(change))
    }
  }

  /// The setup is gone and opens no window.
  private func goBackFromSetup() {
    leaveDockWithLastWindow()
  }

  /// At the first start of the app, the setup opens by itself when the
  /// install has no profile. It never does again: a later start with no
  /// profile says Not set up, and the menu opens the setup.
  func offerSetupAtFirstStart(_ reading: DaemonReading) {
    guard !hasLookedForFirstStart else {
      return
    }
    hasLookedForFirstStart = true
    guard memory.setupOffered != true else {
      return
    }
    memory.setupOffered = true
    saveMemory()
    // Every profile off, or a file that does not parse, is not a first
    // run.
    guard reading.profiles?.isEmpty == true else {
      return
    }
    logger.info("First start with no profile: the setup opens")
    openSetup()
  }

  /// A profile that a terminal made while the app ran: the start of the
  /// app registered nothing, so the daemon starts now, once. A message of a
  /// daemon is no moment for it: the terminal can still register the same
  /// jobs, and two installs at a time fail. The next read of the timer
  /// starts it.
  func startWithFirstProfile(_ reading: DaemonReading) {
    guard bootstrapFoundNoProfile, !reading.isForAMessage,
      reading.profiles?.isEmpty == false
    else {
      return
    }
    bootstrapFoundNoProfile = false
    logger.info("The first profile exists; starting the daemon")
    startSync()
  }
}
