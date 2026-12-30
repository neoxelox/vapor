import Foundation
import VaporCore

/// What the window of the menu bar item says: the text and the state of
/// each control, apart from its view. A control that is not here does not
/// show.
public struct MenuContent: Equatable, Sendable {
  public struct Item: Equatable, Sendable {
    public var title: String
    /// A sentence under the title: why the state is what it is, or why
    /// the last click on the item did not work.
    public var detail: String?
    public var hint: String?
    public var isEnabled = true
  }

  public var items: [AccessibilityID.MenuItem: Item]
  /// The sync that goes on, when its numbers are the title.
  public var round: SyncRound?
  /// What waits next to it. Its button is `stateAction`.
  public var waiting: WaitingLine?
  /// The provider of the sign-in that `stateAction` starts.
  public var signInKind: String?

  /// Two lines at the width that macOS gives the second line of an
  /// item.
  static let reasonLengthMax = 110

  /// The part of `reason` that a menu has room for: all of it, or its
  /// first sentence, or the words that fit.
  static func short(_ reason: String) -> String {
    guard reason.count > reasonLengthMax else {
      return reason.asSubtitle
    }
    if let sentence = reason.firstSentence, sentence.count <= reasonLengthMax {
      return String(sentence).asSubtitle
    }
    // The mark that says that more follows takes one place.
    let room = reason.prefix(reasonLengthMax)
    let words = room.lastIndex(where: \.isWhitespace).map { room[..<$0] } ?? room.dropLast()
    return words.trimmingCharacters(in: CharacterSet(charactersIn: " ,;:(")) + "…"
  }
}

extension AppShellViewModel {
  public var menuContent: MenuContent {
    let shown = menuState
    let action = shown.stateAction
    // A start that failed shows at the item that starts sync. The one
    // with the app was nobody's click, and not every state has that item.
    let failedStart = failureSentence(of: [.bootstrap])
    // A restart that left no daemon took the item of its click with it.
    let failedRestart = state.daemonIsReachable ? nil : failureSentence(of: [.restart])
    let failure = (action == .start ? nil : failedStart) ?? failedRestart
    let words = headline(of: shown)
    let detail =
      failure.map(MenuContent.short) ?? shortFullSpeedText(of: shown) ?? words.detail
      ?? (shown.syncState == .idle ? menuLastChangeText : nil)
    // The words of the daemon are in the tooltip.
    let reason = (failure ?? shown.syncDetail)?.asSubtitle ?? detail
    let hint = [words.hint, detail == reason ? nil : reason].compactMap { $0 }
    var items: [AccessibilityID.MenuItem: MenuContent.Item] = [
      .status: .init(
        title: shownMenuProfileID == nil ? statusLine : words.title, detail: detail,
        hint: hint.isEmpty ? nil : hint.joined(separator: "\n")),
      .openVapor: .init(title: localized("menubar_open_vapor")),
      .quit: .init(title: localized("menubar_quit_vapor")),
    ]
    let waiting = waitingLine(of: shown)
    if let waiting {
      items[.stateAction] = .init(title: waiting.button)
    } else if let action, !signInIsStored(in: shown) {
      items[.stateAction] = .init(
        title: title(of: action, in: shown, inMenu: true),
        detail: failureText(of: action, in: shown))
    }
    items[.notice] = state.menuNotice.map(item)
    items[shown.isPaused ? .resume : .pause] = pauseItem(shown)
    if !mayUseTheRuntimeDirectory {
      for id in items.keys where !Self.opensAWindow.contains(id) {
        items[id]?.isEnabled = false
      }
    }
    return MenuContent(
      items: items, round: shown.round, waiting: waiting,
      signInKind: shown.neededSignIn?.providerKind)
  }

  /// The daemon reads it in a moment, and nothing is left to do.
  private func signInIsStored(in shown: AppShellState) -> Bool {
    shown.neededSignIn.flatMap { shown.signIns[$0.profileId] } == .stored
  }

  /// The items that only open a window. The others act, and without
  /// `mayUseTheRuntimeDirectory` they are off.
  static let opensAWindow: Set<AccessibilityID.MenuItem> = [.status, .openVapor]

  /// What waits for the user next to the state: the title is what ends
  /// it, and the second line says why.
  private func item(for notice: MenuNotice) -> MenuContent.Item {
    switch notice {
    case .restartRequired(let setting):
      let reason = localized("settings_restart_required_format", setting)
      return .init(
        title: localized("settings_restart_daemon"),
        detail: failureSentence(of: [.restart]) ?? MenuContent.short(reason), hint: reason)
    case .pause(let problem):
      return .init(
        title: localized(endsWithAResume(problem) ? "menubar_resume" : "home_see_why"),
        detail: failureSentence(of: [.resume]) ?? pauseText(of: problem), hint: problem)
    case .loginItemBlocked:
      return .init(
        title: localized("login_item_open_settings"),
        detail: localized("menubar_login_item_blocked_detail"),
        hint: localized("login_item_requires_approval_detail"))
    }
  }

  /// The pause needs a daemon with a profile. It is on without one while it
  /// says why its last click did not work: a click tries again.
  private func pauseItem(_ shown: AppShellState) -> MenuContent.Item {
    let failure = failureSentence(of: [.pause, .resume], profile: shownMenuProfileID)
    return .init(
      title: pauseTitle(
        isPaused: shown.isPaused, profile: menuProfiles.first { $0.id == shownMenuProfileID }),
      detail: failure, isEnabled: shown.canSync || failure != nil)
  }

  /// A click on a control of the window.
  public func choose(_ item: AccessibilityID.MenuItem) {
    guard mayUseTheRuntimeDirectory || Self.opensAWindow.contains(item) else {
      return
    }
    switch item {
    case .status:
      openMainWindow(
        onProfile: shownMenuProfileID ?? state.profileOfTheState?.id,
        pane: AccessibilityID.Sidebar.overview)
    case .stateAction:
      if waitingLine(of: menuState)?.action == .showHelp {
        settingsPath = [.help]
        openMainWindow(
          onProfile: shownMenuProfileID ?? state.profileOfTheState?.id,
          pane: AccessibilityID.Sidebar.settings)
      } else {
        menuState.stateAction.map { act(on: $0, of: menuState) }
      }
    case .notice:
      state.menuNotice.map(act)
    case .pause:
      pauseSync(profile: shownMenuProfileID)
    case .resume:
      resumeSync(profile: shownMenuProfileID)
    case .openVapor:
      openMainWindow(onProfile: shownMenuProfileID)
    case .quit:
      // For some tenths of a second the installed build is on its way.
      // A Quit then would end this app and stop the daemon, and the new
      // app would stay.
      guard !startsInstalledApp else {
        return
      }
      isQuitting = true
      Task { await handleQuitFromMenuBar() }
    }
  }

  /// A click on the button of the headline of Home, which is about the
  /// profile that the window shows.
  public func act(on action: HeadlineAction) {
    switch action {
    case .state(let action): act(on: action, of: homeState)
    case .resume: resumeHome()
    case .showHelp: openSettings(at: .help)
    case .openSettings: openSettings(at: selectedProfile.map { .profile($0.id) })
    // The Finder shows it, which is work of a view.
    case .showSettingsFile: break
    }
  }

  func act(on action: StateAction, of state: AppShellState) {
    switch action {
    case .showQuestion:
      openMainWindow(
        onProfile: state.worstProfile?.id, pane: AccessibilityID.Sidebar.decisions)
    case .signIn:
      state.neededSignIn.map { signIn(profile: $0.profileId) }
    case .acknowledgeCrashLoop:
      acknowledgeCrashLoopPause()
    case .start:
      startSync()
    case .turnOnStartAtLogin:
      toggleAutoLaunch()
    case .setUp:
      openSetup()
    case .allowTheFolder:
      logger.info("Opening System Settings at the page Files and Folders")
      openPage(VaporConstants.FolderRefusal.settings)
    }
  }

  private func act(on notice: MenuNotice) {
    switch notice {
    case .restartRequired:
      restartDaemon()
    case .pause(let problem):
      endsWithAResume(problem) ? resumeSync() : openSettings(at: .help)
    case .loginItemBlocked:
      openLoginItemSettings()
    }
  }

  /// Nobody asked for the pause. One that is not saved needs another remedy, and
  /// the daemon tries to save it again.
  private func endsWithAResume(_ problem: String) -> Bool {
    problem.hasPrefix(VaporConstants.pauseUnread)
  }

  /// Why the last click on the action of the state did not work.
  private func failureText(of action: StateAction, in shown: AppShellState) -> String? {
    switch action {
    case .showQuestion, .setUp, .allowTheFolder:
      return nil
    case .signIn:
      guard let profile = shown.neededSignIn?.profileId,
        case .failed(let failure) = shown.signIns[profile]
      else {
        return nil
      }
      return localized(failure.action.failureLocalizationKey, failure.reason)
    case .acknowledgeCrashLoop:
      return failureSentence(of: [.acknowledgeCrashLoop])
    case .start:
      return failureSentence(of: [.bootstrap])
    case .turnOnStartAtLogin:
      return failureSentence(of: [.startAtLogin])
    }
  }

  private func failureSentence(
    of actions: [ShellAction], profile: SyncProfile.ID? = nil
  ) -> String? {
    failure(of: actions, profile: profile).map {
      localized($0.action.failureLocalizationKey, $0.reason)
    }
  }

  /// The failure of an action that was for the whole install, or for
  /// `profile`.
  public func failure(of actions: [ShellAction], profile: SyncProfile.ID?) -> ActionFailure? {
    state.actionFailure.flatMap {
      actions.contains($0.action) && $0.profileId == profile ? $0 : nil
    }
  }
}
