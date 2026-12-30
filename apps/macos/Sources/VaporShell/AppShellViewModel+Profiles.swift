import VaporCore

/// The profiles of the install, and the one that the window shows.
extension AppShellViewModel {
  /// The profile that every pane of the window reads. `nil` only while
  /// there is none.
  public var selectedProfile: SyncProfile? {
    profileSelection.selected
  }

  /// The state that Home shows: the one of the profile that the window
  /// shows, and what is of the whole install.
  public var homeState: AppShellState {
    selectedProfile.map(shownState(of:)) ?? state
  }

  /// What a place that is about one profile shows as its state.
  func shownState(of profile: SyncProfile) -> AppShellState {
    var shown = state.narrowed(to: profile.id)
    // One that is off has no row, and an error of the whole install stays.
    if !profile.isEnabled, shown.profiles.isEmpty, shown.daemonIsReachable,
      !shown.hasConfigurationIssue, !shown.crashLoopPaused, shown.syncState != .error
    {
      shown.syncState = .paused
      shown.cause = nil
    }
    return shown
  }

  /// The profile that an action of Home is for: the one that it shows, and
  /// with one profile the whole install.
  var homeProfileID: SyncProfile.ID? {
    (profileSelection.profiles?.count ?? 0) > 1 ? selectedProfile?.id : nil
  }

  /// A profile that the window does not show needs the user, so the
  /// switcher has a dot.
  public var anotherProfileNeedsUser: Bool {
    state.daemonIsReachable
      && state.profiles.contains { $0.id != selectedProfile?.id && $0.needsUser }
  }

  /// The user selects a profile in the switcher. The window opens on it
  /// the next time, also after a new start of the app, unless another
  /// one needs the user then.
  public func selectProfile(_ id: SyncProfile.ID) {
    let last = profileSelection.lastChosenID
    profileSelection.choose(id)
    if profileSelection.lastChosenID != last {
      memory.selectedProfile = profileSelection.lastChosenID
      saveMemory()
    }
    readStats()
  }

  /// What a page says while there is no profile to show.
  public var noProfileText: String {
    guard profileSelection.profiles == nil else {
      return localized("profile_switcher_empty")
    }
    return localized(
      state.syncState == .checking ? "sync_state_checking_label" : "profile_switcher_unknown")
  }

  /// What the app shows for a profile of the list. `nil` for one that is off
  /// in `vapor.json`, which the daemon does not run: it counts as paused.
  public func state(of profile: SyncProfile) -> ProfileState? {
    guard profile.isEnabled else {
      return nil
    }
    return state.profiles.first { $0.id == profile.id }
      ?? ProfileState(
        id: profile.id, name: profile.name, providerKind: profile.providerKind,
        syncState: state.unnamedProfileState)
  }

  /// The profile runs, nothing waits, and its cloud answers.
  public func isAsItShouldBe(_ profile: SyncProfile) -> Bool {
    let state = state(of: profile)
    return state?.syncState == .idle && state?.cause != .cloudIsAway
  }

  /// The name of that state. With no daemon nothing runs, so nothing is paused
  /// either.
  public func stateText(of profile: SyncProfile) -> String {
    if let state = state(of: profile) {
      return stateLabel(of: state)
    }
    return state.daemonIsReachable
      ? localized("sync_state_paused_label")
      : label(of: state.unnamedProfileState, blockedFiles: nil)
  }

  /// A read with no list says nothing about the profiles, so the last
  /// one stays.
  func applyProfiles(of reading: DaemonReading) {
    guard let list = reading.profiles else {
      return
    }
    forgetOrbs(except: list)
    let before = profileSelection.profiles
    let isFirstList = before == nil
    profileSelection.update(
      profiles: list, states: state.profiles, isFinal: !reading.isFollowedUp)
    followTheAccounts(from: before ?? [], in: reading)
    readMissingPictures()
    if isFirstList, let last = profileSelection.lastChosenID,
      !list.contains(where: { $0.id == last })
    {
      logger.info("The profile that was selected last is gone", metadata: ["profile_id": last])
    }
  }
}
