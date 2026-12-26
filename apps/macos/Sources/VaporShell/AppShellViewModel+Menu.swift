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
  static let menuFileCount = 4

  public var menuProfiles: [SyncProfile] {
    profileSelection.profiles ?? []
  }

  /// The window is on the screen.
  public func menuOpened() {
    menuProfileID = nil
    if menuProfiles.count > 1 {
      let needsUser = state.profiles.first { profile in
        profile.needsUser && menuProfiles.contains { $0.id == profile.id }
      }
      menuProfileID = needsUser?.id ?? selectedProfile?.id
    }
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

  private var menuProfile: SyncProfile? {
    menuProfiles.first { $0.id == menuProfileID }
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

  public var menuFiles: [TimelineEvent] {
    recentFiles(limit: Self.menuFileCount, of: menuProfile ?? selectedProfile)
  }
}
