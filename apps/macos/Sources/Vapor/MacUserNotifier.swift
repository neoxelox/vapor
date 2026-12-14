import Foundation
import UserNotifications
import VaporCore
import VaporShell

/// Gives the notifications of the app to Notification Center, and opens
/// the window where a clicked one points.
@MainActor
final class MacUserNotifier: NSObject, UserNotifying {
  private nonisolated static let kindKey = "kind"
  private nonisolated static let profileKey = "profile"

  private let center = UNUserNotificationCenter.current()
  private weak var viewModel: AppShellViewModel?
  private let logger = StructuredLogger(component: "notifications")

  /// macOS gives a click that starts the app to the delegate that is set
  /// when the app ends its launch, so the app makes this in its `init`.
  init(viewModel: AppShellViewModel) {
    self.viewModel = viewModel
    super.init()
    center.delegate = self
  }

  func readPermission(_ done: @escaping @MainActor (NotificationPermission) -> Void) {
    center.getNotificationSettings { settings in
      let permission: NotificationPermission =
        switch settings.authorizationStatus {
        case .notDetermined: .notAsked
        case .authorized, .provisional: .allowed
        default: .refused
        }
      Task { @MainActor in done(permission) }
    }
  }

  /// Asks for banners and the list only: a sound would interrupt more
  /// than what waits for the user needs.
  func askPermission(_ done: @escaping @MainActor (Bool) -> Void) {
    let logger = logger
    center.requestAuthorization(options: [.alert]) { allowed, error in
      // macOS gives a refusal of the user as an error too. The view model
      // logs that answer.
      if let error, !Self.isRefusalOfTheUser(error) {
        logger.error(
          "macOS did not ask about notifications",
          metadata: ["reason": error.localizedDescription])
      }
      Task { @MainActor in done(allowed) }
    }
  }

  func post(_ notice: UserNotice) {
    let content = UNMutableNotificationContent()
    content.title = notice.title
    content.subtitle = notice.subtitle
    content.body = notice.body
    // A passive notification changes the list and shows no banner.
    content.interruptionLevel = notice.showsBanner ? .active : .passive
    content.userInfo = [
      Self.kindKey: notice.kind.rawValue, Self.profileKey: notice.profileId ?? "",
    ]
    let logger = logger
    let kind = notice.kind.rawValue
    center.add(
      UNNotificationRequest(identifier: notice.identifier, content: content, trigger: nil)
    ) { error in
      guard let error else { return }
      let metadata = ["kind": kind, "reason": error.localizedDescription]
      if Self.isRefusalOfTheUser(error) {
        logger.info("Notification Center refused a notification", metadata: metadata)
      } else {
        logger.error("Notification Center refused a notification", metadata: metadata)
      }
    }
  }

  /// The user does not allow notifications of Vapor: a choice, not a
  /// failure.
  private nonisolated static func isRefusalOfTheUser(_ error: any Error) -> Bool {
    (error as? UNError)?.code == .notificationsNotAllowed
  }

  func remove(_ identifiers: [String]) {
    center.removeDeliveredNotifications(withIdentifiers: identifiers)
  }

  private var showsMainWindow: Bool {
    viewModel?.isMainWindowOpen == true
  }

  private func open(kind: String, profile: String) {
    guard let kind = UserNotice.Kind(rawValue: kind) else {
      return
    }
    viewModel?.openFromNotification(kind: kind, profile: profile.isEmpty ? nil : profile)
  }
}

extension MacUserNotifier: UNUserNotificationCenterDelegate {
  /// macOS asks this only while the app is in front. With its window open
  /// the user sees the same thing there, so no banner covers it.
  nonisolated func userNotificationCenter(
    _ center: UNUserNotificationCenter, willPresent notification: UNNotification
  ) async -> UNNotificationPresentationOptions {
    let isPassive = notification.request.content.interruptionLevel == .passive
    let showsMainWindow = await showsMainWindow
    return isPassive || showsMainWindow ? [.list] : [.banner, .list]
  }

  nonisolated func userNotificationCenter(
    _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse
  ) async {
    guard response.actionIdentifier == UNNotificationDefaultActionIdentifier else {
      return
    }
    let info = response.notification.request.content.userInfo
    let kind = info[Self.kindKey] as? String ?? ""
    let profile = info[Self.profileKey] as? String ?? ""
    await open(kind: kind, profile: profile)
  }
}
