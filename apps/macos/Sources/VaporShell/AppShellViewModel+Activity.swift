import Foundation
import VaporCore

/// A place that shows what synced of late.
public enum ActivityViewer: Hashable, Sendable {
  case home
  case activity
  case menu
}

/// What Home, Activity, and the menu bar item show of the activity. The
/// app keeps it in memory, and nothing writes it anywhere.
struct ActivityPane: Equatable {
  /// The last answer of the daemon, with the events of every profile. It
  /// stays while nobody looks, so that a place that comes back shows it at
  /// once and then the next one.
  var answer: TimelineEventList?
  var answeredAt: Date?
  /// Why the read after that answer did not work.
  var failure: String?
  /// The places on the screen that show it.
  var viewers: Set<ActivityViewer> = []
  var isOnScreen: Bool { !viewers.isEmpty }
  /// The first read of the app, before anybody looks.
  var isAwaited = false
  var isReading = false
  /// The daemon was read while a read ran, so another one follows it.
  var readsAgain = false
  /// The file entries of each run that the user opened. A run in a later
  /// answer is open when it has one of them.
  var openRuns: [Set<UInt64>] = []
}

/// Activity: what Vapor did of late in the selected profile.
///
/// A read is one `vapor` process. One runs when a place that shows it comes
/// on the screen and one with each read of the daemon, and none while no
/// such place is on the screen or there is no profile. It asks only for what
/// came after the last answer. An answer holds the events of every profile,
/// so another profile needs no read.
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
    var parts = FileChange.Action.allCases.compactMap { action -> String? in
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
    if run.twins > 0 {
      let kind = selectedProfile?.providerKind
      parts.append(
        run.twins == 1
          ? localized("activity_run_twins_one", forKind: kind)
          : localized("activity_run_twins_format", forKind: kind, Int64(run.twins)))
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
    hearProgressWhileItShows()
  }

  public func closeActivity(for viewer: ActivityViewer = .activity) {
    activity.viewers.remove(viewer)
    if viewer == .activity {
      activity.openRuns = []
    }
    hearProgressWhileItShows()
  }

  /// The daemon says that a file synced or a number of the sync moved. That
  /// is a reason to read only while a person can see it.
  func hearProgressWhileItShows() {
    healthMonitor.setShowsProgress(activity.isOnScreen || !statistics.viewers.isEmpty)
  }

  /// The first read of the daemon reads the activity too, so that the window
  /// of the menu bar item has something to show when it opens.
  public func awaitActivity() {
    activity.isAwaited = true
  }

  /// With each read of the daemon, and with the last one of several. What
  /// that read found can be newer than an answer that is on its way.
  func readActivity(after reading: DaemonReading) {
    guard !reading.isFollowedUp else {
      return
    }
    activity.readsAgain = activity.isReading
    readActivity()
  }

  func readActivity() {
    guard activity.isOnScreen || activity.isAwaited, !activity.isReading, selectedProfile != nil,
      mayUseTheRuntimeDirectory
    else {
      return
    }
    activity.isReading = true
    let manager = daemonLifecycleManager
    let before = activity.answer
    Self.activityQueue.async { [weak self] in
      let result = Result {
        let next = try manager.timeline(after: before?.cursor)
        return before?.followed(by: next) ?? next
      }
      DispatchQueue.main.async { self?.showActivity(result) }
    }
  }

  private func showActivity(_ result: Result<TimelineEventList, any Error>) {
    activity.isReading = false
    activity.isAwaited = false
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
    if activity.readsAgain {
      activity.readsAgain = false
      readActivity()
    }
  }

  /// An open run stays open while files join it and its oldest ones fall
  /// off: it takes the file entries of the run that has one of its own
  /// now. A run of another profile keeps the entries that the daemon
  /// still lists until that profile shows again, and one with none goes.
  /// The sequences of another daemon name other entries, so none is open.
  private func keepOpenRuns(in answer: TimelineEventList) {
    guard !activity.openRuns.isEmpty else {
      return
    }
    if let before = activity.answer, answer.isOfAnotherDaemon(than: before) {
      activity.openRuns = []
      return
    }
    guard let profile = selectedProfile else {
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
