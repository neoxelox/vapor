import Foundation
import VaporCore

/// A place that shows what synced of late.
public enum ActivityViewer: Hashable, Sendable {
  case home
  case activity
  case menu
}

/// What Home and Activity show of the activity. It lives as long
/// as one of them is on the screen, and nothing writes it anywhere.
struct ActivityPane: Equatable {
  /// The last answer of the daemon, with the events of every profile.
  var answer: TimelineEventList?
  var answeredAt: Date?
  /// Why the read after that answer did not work.
  var failure: String?
  /// The places on the screen that show it.
  var viewers: Set<ActivityViewer> = []
  var isOnScreen: Bool { !viewers.isEmpty }
  var isReading = false
  /// The file entries of each run that the user opened. A run in a later
  /// answer is open when it has one of them.
  var openRuns: [Set<UInt64>] = []
}

/// Activity: what Vapor did of late in the selected profile.
///
/// A read is one `vapor` process. One runs when the pane or Home comes on
/// the screen and one with each read of the daemon, and none while neither
/// is on the screen or there is no profile. An answer holds the
/// events of every profile, so another profile needs no read.
extension AppShellViewModel {
  public enum ActivityContent: Equatable {
    case noProfile
    /// No answer came yet.
    case reading
    /// There is no answer to show, and why.
    case unreadable(reason: String)
    /// The events by day, the newest first, and how many older ones of
    /// the profile the daemon no longer lists. `outdated` says that the
    /// last read did not work, so they are those of an earlier one.
    case events(
      [TimelineDay], leftOut: TimelineEventList.LeftOut, outdated: OutdatedActivity?)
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
      leftOut: answer.leftOut(of: profile.id),
      outdated: activity.failure.map { OutdatedActivity(reason: $0, answeredAt: answeredAt) })
  }

  public func isOpen(_ run: FileRun) -> Bool {
    let files = run.fileSequences
    return activity.openRuns.contains { !$0.isDisjoint(with: files) }
  }

  public func setOpen(_ run: FileRun, _ isOpen: Bool) {
    let files = run.fileSequences
    activity.openRuns.removeAll { !$0.isDisjoint(with: files) }
    if isOpen {
      activity.openRuns.append(files)
    }
  }

  /// The words of the row of a run: how many files went which way.
  public func title(of run: FileRun, locale: Locale) -> String {
    let count = run.count
    var parts: [String] = []
    if count.files > 0 || count.folders == 0 {
      parts.append(
        count.files == 1
          ? localized("activity_run_files_one")
          : localized("activity_run_files_format", Int64(count.files)))
    }
    if count.folders > 0 {
      parts.append(
        count.folders == 1
          ? localized("activity_run_folders_one")
          : localized("activity_run_folders_format", Int64(count.folders)))
    }
    var what = Self.joined(parts, locale: locale)
    if run.mayHaveOlderFiles {
      what = localized("activity_run_at_least_format", what)
    }
    return switch run.directions {
    case [.up]:
      localized("activity_run_up_format", forKind: selectedProfile?.providerKind, what)
    case [.down]: localized("activity_run_down_format", what)
    default: localized("activity_run_both_format", what)
    }
  }

  /// What the files of a run did, such as "5 added and 1 removed".
  public func actions(of run: FileRun, locale: Locale) -> String {
    let parts = FileChange.Action.allCases.compactMap { action -> String? in
      let rows = run.rows(that: action)
      let key =
        switch action {
        case .added: "activity_run_added_format"
        case .changed: "activity_run_changed_format"
        case .moved: "activity_run_moved_format"
        case .removed: "activity_run_removed_format"
        }
      return rows > 0 ? localized(key, Int64(rows)) : nil
    }
    return Self.joined(parts, locale: locale)
  }

  private static func joined(_ parts: [String], locale: Locale) -> String {
    let formatter = ListFormatter()
    formatter.locale = locale
    return formatter.string(from: parts) ?? parts.joined(separator: ", ")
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
  public func setActivityOnScreen(_ isOnScreen: Bool, for viewer: ActivityViewer = .activity) {
    let changed =
      isOnScreen
      ? activity.viewers.insert(viewer).inserted : activity.viewers.remove(viewer) != nil
    if changed, isOnScreen {
      readActivity()
    }
  }

  /// The window goes from Home to the pane and back, and the new view can
  /// come before the old one goes: the events stay for the one that shows.
  public func closeActivity(for viewer: ActivityViewer = .activity) {
    activity.viewers.remove(viewer)
    if viewer == .activity {
      activity.openRuns = []
    }
    if !activity.isOnScreen {
      // A read that still runs stays on record, so a pane that comes back
      // starts no second one next to it.
      activity = ActivityPane(isReading: activity.isReading)
    }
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
      keepOpenRuns(in: answer)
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

  /// An open run stays open while files join it and its oldest ones fall
  /// off: it takes the file entries of the run that has one of its own
  /// now. A run of another profile keeps the entries that the daemon
  /// still lists until that profile shows again, and one with none goes.
  /// The sequences of another daemon name other entries, so none is open.
  private func keepOpenRuns(in answer: TimelineEventList) {
    if let before = activity.answer, answer.isOfAnotherDaemon(than: before) {
      activity.openRuns = []
      return
    }
    guard let profile = selectedProfile, !activity.openRuns.isEmpty else {
      return
    }
    let runs = answer.days(of: profile.id).flatMap(\.items).compactMap { item in
      if case .files(let run) = item { run.fileSequences } else { nil }
    }
    let listed = Set(answer.events.map(\.sequence))
    activity.openRuns = activity.openRuns.compactMap { open in
      if let run = runs.first(where: { !$0.isDisjoint(with: open) }) {
        return run
      }
      let kept = open.intersection(listed)
      return kept.isEmpty ? nil : kept
    }
  }
}
