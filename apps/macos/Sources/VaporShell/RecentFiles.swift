import Foundation
import VaporCore

/// The last files that synced, for Home, and what Activity says
/// about one file.
extension AppShellViewModel {
  /// The newest files that synced in the profile that the window shows,
  /// each one time. The daemon keeps them in memory, so there are none
  /// right after its start.
  public func recentFiles(limit: Int) -> [TimelineEvent] {
    recentFiles(limit: limit, of: selectedProfile)
  }

  func recentFiles(limit: Int, of profile: SyncProfile?) -> [TimelineEvent] {
    var seen: Set<String> = []
    var files: [TimelineEvent] = []
    for event in activity.answer?.events ?? [] {
      guard files.count < limit else {
        break
      }
      if event.profileId == profile?.id, let file = event.file,
        seen.insert(file.path).inserted
      {
        files.append(event)
      }
    }
    return files
  }

  /// The folder that a first file goes into. `nil` where a file in the folder
  /// on this Mac does not sync, or does not now.
  public func folderForAFirstFile(of profile: SyncProfile) -> String? {
    guard profile.syncMode != VaporConstants.SyncModes.pullOnly, state(of: profile) != nil else {
      return nil
    }
    return switch shownState(of: profile).syncState {
    case .idle, .syncing, .throttled, .checking: profile.localRoot
    default: nil
    }
  }

  /// When the last file synced, as "2 minutes ago". `nil` when the daemon
  /// lists none.
  public var lastChangeText: String? {
    recentFiles(limit: 1).first.map {
      localized("home_last_change_format", timeAgo($0.date))
    }
  }

  /// How long ago something was, for a list: "Just now", "12 sec", "6 min",
  /// "2 hr", "Yesterday".
  public func shortTimeAgo(_ date: Date, now: Date = Date()) -> String {
    let seconds = now.timeIntervalSince(date)
    // A clock that was set back gives a file a time that is to come.
    guard seconds >= Self.momentSeconds else {
      return localized("time_just_now")
    }
    let locale = Locale.display(language: state.effectiveLanguageCode)
    guard seconds < 24 * 3600 else {
      return timeAgo(date, now: now).capitalizedFirstLetter(locale)
    }
    var calendar = Calendar.current
    // The region of the Mac would change the words: "12 secs" in Europe.
    calendar.locale = Locale(identifier: state.effectiveLanguageCode)
    let formatter = DateComponentsFormatter()
    formatter.calendar = calendar
    formatter.unitsStyle = .short
    formatter.maximumUnitCount = 1
    formatter.allowedUnits = [.hour, .minute, .second]
    return formatter.string(from: seconds) ?? timeAgo(date, now: now)
  }

  /// The same inside a sentence: "just now", "6 minutes ago", "yesterday".
  public func timeAgo(_ date: Date, now: Date = Date()) -> String {
    guard now.timeIntervalSince(date) >= Self.momentSeconds else {
      return localized("time_just_now_inline")
    }
    let formatter = RelativeDateTimeFormatter()
    formatter.locale = .display(language: state.effectiveLanguageCode)
    formatter.unitsStyle = .full
    formatter.dateTimeStyle = .named
    return formatter.localizedString(for: date, relativeTo: now)
  }

  /// A count of seconds under this one changes faster than a person reads.
  private static let momentSeconds: TimeInterval = 10

  /// What the sync of one file did, and on which side.
  public func text(of change: FileChange, in profile: SyncProfile?) -> String {
    // The name of a second version shows as the one of its file, so the
    // words must not say that something happened to the file.
    if change.originalName != nil {
      return localized(
        change.action != .removed
          ? "file_second_version"
          : trashSettings.isEnabled
            ? "file_second_version_trashed" : "file_second_version_removed")
    }
    let side = change.direction == .up ? "cloud" : "mac"
    let action =
      switch change.action {
      case .added: "added"
      case .changed: "changed"
      case .moved: "moved"
      case .removed: "removed"
      }
    let key = "file_\(action)_\(side)"
    return change.direction == .up
      ? localized(key, forKind: profile?.providerKind) : localized(key)
  }

  /// The rows of Activity: the files and what concerns the user,
  /// or with `activityShowsEverything` also what Vapor notes about itself.
  public func shown(_ days: [TimelineDay]) -> [TimelineDay] {
    guard !activityShowsEverything else {
      return days
    }
    return days.compactMap { day in
      var day = day
      day.items.removeAll { item in
        if case .event(let event) = item { !Self.concernsTheUser(event) } else { false }
      }
      return day.items.isEmpty ? nil : day
    }
  }

  /// The files of a run, and with `activityShowsEverything` the changes of
  /// pace and state between them.
  public func shown(_ run: FileRun) -> [TimelineEvent] {
    activityShowsEverything ? run.events : run.events.filter { $0.file != nil }
  }

  /// A kind that this build does not know counts: it can be important.
  nonisolated static func concernsTheUser(_ event: TimelineEvent) -> Bool {
    switch VaporConstants.TimelineKind(rawValue: event.kind) {
    case .runState, .throttle, .profile, .config, .reconcile, .feed, .cloudRoot:
      false
    case .file, .decision, .conflict, .collision, .failure, .signIn, .cloudFull, .deviceFull,
      .trashRoom, nil:
      true
    }
  }
}

extension String {
  fileprivate func capitalizedFirstLetter(_ locale: Locale) -> String {
    prefix(1).uppercased(with: locale) + dropFirst()
  }
}
