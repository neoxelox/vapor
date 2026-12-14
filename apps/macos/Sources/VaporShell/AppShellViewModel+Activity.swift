import Foundation
import VaporCore

/// What the Activity pane holds. It lives as long as the pane is on the
/// screen, and nothing writes it anywhere.
struct ActivityPane: Equatable {
  /// The last answer of the daemon, with the events of every profile.
  var answer: TimelineEventList?
  var answeredAt: Date?
  /// Why the read after that answer did not work.
  var failure: String?
  var isOnScreen = false
  var isReading = false
}

/// The Activity pane: what Vapor did of late in the selected profile.
///
/// A read is one `vapor` process. One runs when the pane comes on the
/// screen and one with each read of the daemon, and none while the pane
/// is not on the screen or there is no profile. An answer holds the
/// events of every profile, so another profile needs no read.
extension AppShellViewModel {
  public enum ActivityContent: Equatable {
    case noProfile
    /// No answer came yet.
    case reading
    /// There is no answer to show, and why.
    case unreadable(reason: String)
    /// The events by day, the newest first. `outdated` says that the
    /// last read did not work, so they are those of an earlier one.
    case events([TimelineDay], olderAreLeftOut: Bool, outdated: OutdatedActivity?)
  }

  public struct OutdatedActivity: Equatable {
    public var reason: String
    public var answeredAt: Date
  }

  nonisolated static let activityQueue = DispatchQueue(
    label: "sh.arn.vapor.activity", qos: .userInitiated)

  public var activityContent: ActivityContent {
    guard let profile = selectedProfile else {
      return contentWithNoProfile
    }
    guard let answer = activity.answer, let answeredAt = activity.answeredAt else {
      return activity.failure.map { .unreadable(reason: $0) } ?? .reading
    }
    return .events(
      answer.days(of: profile.id),
      olderAreLeftOut: answer.isTruncated,
      outdated: activity.failure.map { OutdatedActivity(reason: $0, answeredAt: answeredAt) })
  }

  /// A list of profiles that could not be read is not an install with
  /// none. It can stay that way, as with a `vapor.json` that is damaged.
  private var contentWithNoProfile: ActivityContent {
    if profileSelection.profiles != nil {
      return .noProfile
    }
    switch state.syncState {
    case .checking: return .reading
    case .error: return .unreadable(reason: statusReason)
    default: return .unreadable(reason: noProfileText)
    }
  }

  /// A pane whose window is covered or minimized is not on the screen
  /// and keeps its events; one that is closed (`closeActivity`) does not.
  public func setActivityOnScreen(_ isOnScreen: Bool) {
    guard activity.isOnScreen != isOnScreen else {
      return
    }
    activity.isOnScreen = isOnScreen
    readActivity()
  }

  public func closeActivity() {
    // A read that still runs stays on record, so a pane that comes back
    // starts no second one next to it.
    activity = ActivityPane(isReading: activity.isReading)
  }

  /// With each read of the daemon, and with the last one of several.
  func readActivity(after reading: DaemonReading) {
    if !reading.isFollowedUp {
      readActivity()
    }
  }

  func readActivity() {
    guard activity.isOnScreen, !activity.isReading, selectedProfile != nil,
      mayUseTheRuntimeDirectory
    else {
      return
    }
    activity.isReading = true
    let manager = daemonLifecycleManager
    Self.activityQueue.async { [weak self] in
      let result = Result { try manager.timeline() }
      DispatchQueue.main.async { self?.showActivity(result) }
    }
  }

  private func showActivity(_ result: Result<TimelineEventList, any Error>) {
    activity.isReading = false
    guard activity.isOnScreen else {
      return
    }
    switch result {
    case .success(let answer):
      activity.answer = answer
      activity.answeredAt = Date()
      activity.failure = nil
    case .failure(let error):
      let reason = localization.reason(for: error)
      // Each read of a daemon that stays away fails the same way.
      if activity.failure != reason {
        logger.warning(
          "The activity could not be read", metadata: ["error": String(describing: error)])
      }
      activity.failure = reason
    }
  }
}
