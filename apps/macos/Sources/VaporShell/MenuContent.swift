import Foundation
import VaporCore

/// What the menu of the menu bar item says: the text and the state of
/// each item, apart from AppKit. An item that is not here does not show.
public struct MenuContent: Equatable, Sendable {
  public struct Item: Equatable, Sendable {
    public var title: String
    /// A sentence under the title: why the state is what it is, or why
    /// the last click on the item did not work.
    public var detail: String?
    public var hint: String?
    public var isEnabled = true
    public var isChecked = false
  }

  public var items: [AccessibilityID.MenuItem: Item]

  /// Two lines at the width that macOS gives the second line of an
  /// item.
  static let reasonLengthMax = 110

  /// The part of `reason` that a menu has room for: all of it, or its
  /// first sentence, or the words that fit.
  static func short(_ reason: String) -> String {
    guard reason.count > reasonLengthMax else {
      return reason
    }
    // A full stop in a path ends no sentence: `/Users/mary/Dr. Smith`.
    if let end = reason.firstMatch(of: /(?:^|\s)[^\s\/]+[.!?](?=\s)/)?.range.upperBound {
      let sentence = reason[..<end]
      if sentence.count <= reasonLengthMax {
        return String(sentence)
      }
    }
    // The mark that says that more follows takes one place.
    let room = reason.prefix(reasonLengthMax)
    let words = room.lastIndex(where: \.isWhitespace).map { room[..<$0] } ?? room.dropLast()
    return words.trimmingCharacters(in: CharacterSet(charactersIn: " ,;:(")) + "…"
  }
}

extension AppShellViewModel {
  public var menuContent: MenuContent {
    let action = state.stateAction
    // A start that failed shows at the item that starts sync. The one
    // with the app was nobody's click, and not every state has that item.
    let failedStart = failureSentence(of: [.bootstrap])
    let reason = (action == .start ? nil : failedStart) ?? statusReason
    let shortReason = MenuContent.short(reason)
    var items: [AccessibilityID.MenuItem: MenuContent.Item] = [
      // macOS dims an item that is off, and this is the one to read.
      .status: .init(
        title: statusLine, detail: shortReason, hint: shortReason == reason ? nil : reason),
      .syncNow: syncItem("menubar_sync_now", [.syncNow], hint: localized("sync_now_hint")),
      .openVapor: .init(title: localized("menubar_open_vapor")),
      .settings: .init(title: localized("menubar_settings")),
      .startAtLogin: .init(
        title: localized("settings_start_at_login"),
        detail: failureSentence(of: [.startAtLogin]), isChecked: state.autoLaunchEnabled),
      .quit: .init(title: localized("menubar_quit_vapor")),
    ]
    if let action {
      items[.stateAction] = .init(
        title: title(of: action),
        detail: action == .start ? failedStart : failureSentence(of: [.acknowledgeCrashLoop]))
    }
    items[state.isPaused ? .resume : .pause] = syncItem(
      state.isPaused ? "menubar_resume" : "menubar_pause", [.pause, .resume])
    return MenuContent(items: items)
  }

  /// An item that needs a daemon with a profile. It is on without one
  /// while it says why its last click did not work: macOS dims that
  /// reason too when the item is off, and a click tries again.
  private func syncItem(
    _ titleKey: String, _ actions: [ShellAction], hint: String? = nil
  ) -> MenuContent.Item {
    let failure = failureSentence(of: actions)
    return .init(
      title: localized(titleKey), detail: failure, hint: hint,
      isEnabled: state.canSync || failure != nil)
  }

  /// A click on an item of the menu.
  public func choose(_ item: AccessibilityID.MenuItem) {
    switch item {
    case .status:
      openMainWindow(
        onProfile: state.profilesDiffer ? state.worstProfile?.id : nil,
        pane: AccessibilityID.Sidebar.dashboard)
    case .stateAction:
      state.stateAction.map(act)
    case .pause:
      pauseSync()
    case .resume:
      resumeSync()
    case .syncNow:
      syncNow()
    case .openVapor:
      openMainWindow()
    case .settings:
      openSettings()
    case .startAtLogin:
      toggleAutoLaunch()
    case .quit:
      Task { await handleQuitFromMenuBar() }
    }
  }

  private func act(on action: StateAction) {
    switch action {
    case .showQuestion:
      // A build with no pane for the questions says in the state what
      // the question is about.
      let questions = AccessibilityID.Sidebar.decisions
      openMainWindow(
        onProfile: state.worstProfile?.id,
        pane: panes.contains(questions) ? questions : AccessibilityID.Sidebar.dashboard)
    case .signIn:
      openMainWindow(
        onProfile: state.worstProfile?.id, pane: AccessibilityID.Sidebar.dashboard)
    case .acknowledgeCrashLoop:
      acknowledgeCrashLoopPause()
    case .start:
      startSync()
    }
  }

  private func title(of action: StateAction) -> String {
    switch action {
    case .showQuestion:
      return localized("menubar_show_question")
    case .signIn:
      return localized(
        "menubar_sign_in_format", state.worstProfile?.providerName ?? state.providerName)
    case .acknowledgeCrashLoop:
      return localized("menubar_acknowledge_crash_loop_pause")
    case .start:
      return localized("menubar_start_sync")
    }
  }

  /// The failure of an action that was for the whole install. One of a
  /// single profile shows where that profile does.
  private func failureSentence(of actions: [ShellAction]) -> String? {
    guard let failure = state.actionFailure, actions.contains(failure.action),
      failure.profileId == nil
    else {
      return nil
    }
    return localized(failure.action.failureLocalizationKey, failure.reason)
  }
}
