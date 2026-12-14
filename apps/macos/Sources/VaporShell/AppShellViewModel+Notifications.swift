import Foundation
import VaporCore

/// What the user lets the app do with the notifications of macOS.
public enum NotificationPermission: Sendable {
  /// The user has not answered yet.
  case notAsked
  case allowed
  /// The user said no, to the question or in System Settings.
  case refused
}

/// The notifications of macOS. The app gives the one that talks to
/// Notification Center, and the tests give a fake.
@MainActor
public protocol UserNotifying: AnyObject {
  func readPermission(_ done: @escaping @MainActor (NotificationPermission) -> Void)
  /// Shows the question of macOS. `done` gets true when the user allows.
  func askPermission(_ done: @escaping @MainActor (Bool) -> Void)
  /// Replaces the entry of the same identifier in Notification Center.
  func post(_ notice: UserNotice)
  func remove(_ identifiers: [String])
}

/// The notifications that tell the user what waits for them. The window
/// and the menu say the same, so a user who refused notifications loses
/// nothing.
extension AppShellViewModel {
  /// Notifies what a read of the daemon found that waits for the user.
  func notify(about reading: DaemonReading) {
    // A read between two states is followed within seconds by the one
    // that counts.
    guard let notifier, !reading.isFollowedUp, mayUseTheRuntimeDirectory else {
      return
    }
    notifier.readPermission { [weak self] permission in
      self?.notify(about: reading, permission: permission)
    }
  }

  private func notify(about reading: DaemonReading, permission: NotificationPermission) {
    // An uninstall can start while macOS answers. Then the app asks
    // nothing, posts nothing, and writes nothing.
    guard mayUseTheRuntimeDirectory else {
      return
    }
    switch permission {
    case .notAsked:
      // An install that was set up in a terminal asks at the first start
      // of the app that has a profile to sync.
      if reading.profiles?.contains(where: \.isEnabled) == true {
        askToNotify()
      }
    case .refused:
      // What waits is told when the user allows notifications later.
      return
    case .allowed:
      guard !waitsAfterTheGrant else {
        return
      }
      let plan = NotificationPlanner.plan(
        for: reading, after: memory.notifications, at: notificationClock(), copy: localization)
      if !plan.removals.isEmpty {
        notifier?.remove(plan.removals)
      }
      for notice in plan.posts {
        notifier?.post(notice)
        logger.info(
          "Notified the user",
          metadata: [
            "kind": notice.kind.rawValue, "profile": notice.profileId ?? "",
            "banner": String(notice.showsBanner),
          ])
      }
      if plan.memory != memory.notifications {
        memory.notifications = plan.memory
        saveMemory()
      }
    }
  }

  /// Asks macOS for the permission to notify, once in a run of the app.
  public func askToNotify() {
    guard let notifier, !hasAskedToNotify, mayUseTheRuntimeDirectory else {
      return
    }
    hasAskedToNotify = true
    notifier.askPermission { [weak self] allowed in
      guard let self else {
        return
      }
      logger.info(
        "macOS answered the request to notify",
        metadata: ["allowed": String(allowed)])
      guard allowed else {
        return
      }
      // macOS shows no banner for a post at the moment that the user
      // allows, and one a few seconds later.
      waitsAfterTheGrant = true
      notificationDelay(VaporConstants.Notification.firstPostDelaySeconds) { [weak self] in
        self?.waitsAfterTheGrant = false
        self?.refresh()
      }
    }
  }

  /// The user clicked a notification: the window opens where the thing
  /// waits.
  public func openFromNotification(kind: UserNotice.Kind, profile: String?) {
    // While an uninstall runs the windows are off, and a selection would
    // write `app.json`.
    guard mayUseTheRuntimeDirectory else {
      return
    }
    switch kind {
    case .question:
      openMainWindow(onProfile: profile, pane: AccessibilityID.Sidebar.decisions)
    case .signIn, .blockedFiles:
      openMainWindow(onProfile: profile, pane: AccessibilityID.Sidebar.overview)
    case .crashLoopPause, .several:
      openMainWindow(
        onProfile: profile ?? state.worstProfile?.id, pane: AccessibilityID.Sidebar.overview)
    }
  }
}
