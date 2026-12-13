import VaporCore

/// The profiles of the install, and the one that the window shows.
extension AppShellViewModel {
  /// The profile that every pane of the window reads. `nil` only while
  /// there is none.
  public var selectedProfile: SyncProfile? {
    profileSelection.selected
  }

  /// The user selects a profile in the switcher. The window opens on it
  /// the next time, also after a new start of the app, unless another
  /// one needs the user then.
  public func selectProfile(_ id: SyncProfile.ID) {
    let last = profileSelection.lastChosenID
    profileSelection.choose(id)
    if profileSelection.lastChosenID != last {
      memory.selectedProfile = profileSelection.lastChosenID
      memoryStore.save(memory)
    }
  }

  /// What the switcher says while it has no profile to choose.
  public var noProfileText: String {
    guard profileSelection.profiles == nil else {
      return localized("profile_switcher_empty")
    }
    return localized(
      state.syncState == .checking ? "sync_state_checking_label" : "profile_switcher_unknown")
  }

  /// What the app shows for a profile of the list. `nil` for a disabled
  /// one, which the daemon does not run.
  public func state(of profile: SyncProfile) -> ProfileState? {
    guard profile.isEnabled else {
      return nil
    }
    return state.profiles.first { $0.id == profile.id }
      ?? ProfileState(
        id: profile.id, name: profile.name, providerKind: profile.providerKind,
        syncState: state.unnamedProfileState)
  }

  /// There is a daemon to ask, and it runs the profile.
  public func canPause(_ profile: SyncProfile) -> Bool {
    state.daemonIsReachable && state.profiles.contains { $0.id == profile.id }
  }

  /// A read with no list says nothing about the profiles, so the last
  /// one stays.
  func applyProfiles(of reading: DaemonReading) {
    guard let list = reading.profiles else {
      return
    }
    let isFirstList = profileSelection.profiles == nil
    profileSelection.update(
      profiles: list, states: state.profiles, isFinal: !reading.isFollowedUp)
    if isFirstList, let last = profileSelection.lastChosenID,
      !list.contains(where: { $0.id == last })
    {
      logger.info("The profile that was selected last is gone", metadata: ["profile_id": last])
    }
  }
}
