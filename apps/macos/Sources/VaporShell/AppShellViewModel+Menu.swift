import VaporCore

/// A control of the window of the menu bar item, for the arrow keys.
public enum MenuPanelControl: Equatable, Sendable {
  case profile(SyncProfile.ID)
  case item(AccessibilityID.MenuItem)

  /// From top to bottom, each one that shows and is on.
  static func all(in content: MenuContent, profiles: [SyncProfile.ID]) -> [MenuPanelControl] {
    let items: [AccessibilityID.MenuItem] = [
      .stateAction, .notice, .openVapor, .pause, .resume, .quit,
    ]
    return (profiles.count > 1 ? profiles.map { .profile($0) } : [])
      + items.filter { content.items[$0]?.isEnabled == true }.map { .item($0) }
  }

  /// The one after `control`, or before it with a `step` of -1. It goes on
  /// at the other end, and with no control it begins at the first or the
  /// last one.
  public static func next(
    after control: MenuPanelControl?, by step: Int, in content: MenuContent,
    profiles: [SyncProfile.ID]
  ) -> MenuPanelControl? {
    let all = all(in: content, profiles: profiles)
    guard !all.isEmpty else {
      return nil
    }
    guard let control, let index = all.firstIndex(of: control) else {
      return step > 0 ? all.first : all.last
    }
    return all[(index + step + all.count) % all.count]
  }
}

/// The window of the menu bar item. With several profiles it shows one of
/// them, which is not always the one of the main window: what needs the
/// user comes first.
extension AppShellViewModel {
  public static let menuFileCount = 4

  public var menuProfiles: [SyncProfile] {
    profileSelection.profiles ?? []
  }

  /// The window is on the screen.
  public func menuOpened() {
    menuProfileID = nil
    menuProfileID = shownMenuProfileID
    setActivityOnScreen(true, for: .menu)
    refresh()
  }

  public func menuClosed() {
    setActivityOnScreen(false, for: .menu)
    closeActivity(for: .menu)
  }

  /// A click on the orb of a profile. The main window stays on its own.
  public func showInMenu(_ id: SyncProfile.ID) {
    menuProfileID = id
  }

  /// The profile that the window shows. The list can change while it is
  /// open, and with several profiles an action is always for one of them.
  public var shownMenuProfileID: SyncProfile.ID? {
    guard menuProfiles.count > 1 else {
      return nil
    }
    if let menuProfileID, menuProfiles.contains(where: { $0.id == menuProfileID }) {
      return menuProfileID
    }
    let needsUser = state.profiles.first { profile in
      profile.needsUser && menuProfiles.contains { $0.id == profile.id }
    }
    return needsUser?.id ?? selectedProfile?.id ?? menuProfiles[0].id
  }

  /// The same with one profile, where it needs no name.
  public var shownMenuProfile: SyncProfile? { menuProfile ?? menuProfiles.first }

  private var menuProfile: SyncProfile? {
    menuProfiles.first { $0.id == shownMenuProfileID }
  }

  /// The state of the profile that the window shows, or with one profile
  /// the one of the whole install.
  public var menuState: AppShellState {
    menuProfile.map(shownState(of:)) ?? state
  }

  /// When the last file of that profile synced.
  var menuLastChangeText: String? {
    recentFiles(limit: 1, of: menuProfile ?? selectedProfile).first.map {
      localized("home_last_change_format", timeAgo($0.date))
    }
  }

  /// The first moment after the start of the app: there is no state yet that
  /// the window could show. A daemon that starts, or that waits with its
  /// start, has one.
  public var menuWaitsForTheState: Bool {
    !knowsTheState && state.syncState == .checking && state.syncDetail == nil
  }

  /// The state is known, and no answer says which files synced.
  public var menuWaitsForFiles: Bool {
    menuWaitsForTheState
      || selectedProfile != nil && mayUseTheRuntimeDirectory && activity.answer == nil
        && activity.failure == nil
  }

  public var menuFiles: [TimelineEvent] {
    recentFiles(limit: Self.menuFileCount, of: menuProfile ?? selectedProfile)
  }
}
