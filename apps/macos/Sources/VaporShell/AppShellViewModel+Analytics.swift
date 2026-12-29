import Foundation
import VaporCore

/// A place that shows statistics.
public enum StatsViewer: Hashable, Sendable {
  /// Home counts the files of today.
  case home
  case analytics
}

/// What Home and Analytics show of the statistics. Nothing writes it
/// anywhere: the core keeps the numbers.
struct StatisticsPane: Equatable {
  /// What a read was for. Another profile or another time is another read.
  struct Subject: Hashable {
    let range: StatsRange
    let profile: SyncProfile.ID
  }

  var summaries: [Subject: StatsSummary] = [:]
  /// Why the last read of each one failed.
  var failures: [Subject: String] = [:]
  var viewers: Set<StatsViewer> = []
  var reading: Set<Subject> = []
  /// The daemon was read while a read ran, so another one follows it.
  var readsAgain = false
  /// The numbers that the page showed when a person chose another time.
  var before: Subject?
}

/// Analytics: how Vapor does, in the words of a person. Each read is one
/// `vapor` process. One runs when a place that shows statistics comes on
/// the screen, when it shows another time or another profile, and with each
/// read of the daemon.
extension AppShellViewModel {
  public enum AnalyticsContent: Equatable {
    case noProfile
    case reading
    case unreadable(reason: String)
    /// Vapor has counted too little to say something.
    case learning
    case summary(StatsSummary)
  }

  nonisolated static let statsQueue = DispatchQueue(
    label: "sh.arn.vapor.stats", qos: .userInitiated)

  public var analyticsContent: AnalyticsContent {
    guard let profile = selectedProfile else {
      guard profileSelection.profiles == nil else {
        return .noProfile
      }
      return switch state.syncState {
      case .checking: .reading
      case .error: .unreadable(reason: statusReason)
      default: .unreadable(reason: noProfileText)
      }
    }
    let shown = shownStats(of: profile.id)
    guard let summary = statistics.summaries[shown] else {
      return statistics.failures[shown].map { .unreadable(reason: $0) } ?? .reading
    }
    return summary.verdict.isLearning ? .learning : .summary(summary)
  }

  /// The numbers that the page shows. The ones from before stay in their
  /// place until those of a time that nobody looked at yet are there.
  private func shownStats(of profile: SyncProfile.ID) -> StatisticsPane.Subject {
    let chosen = StatisticsPane.Subject(range: statsRange, profile: profile)
    guard statistics.summaries[chosen] == nil, statistics.failures[chosen] == nil,
      let before = statistics.before, before.profile == profile,
      statistics.summaries[before] != nil
    else {
      return chosen
    }
    return before
  }

  /// The time that the numbers on the page are of.
  private var shownStatsRange: StatsRange {
    selectedProfile.map { shownStats(of: $0.id).range } ?? statsRange
  }

  /// The page offers another time also while it reads one, when a read
  /// failed, and when a day is too young to say something: that is the way
  /// back.
  public var offersStatsRanges: Bool {
    switch analyticsContent {
    case .reading, .unreadable, .summary: selectedProfile != nil
    case .learning:
      statistics.summaries.contains {
        $0.key.profile == selectedProfile?.id && !$0.value.verdict.isLearning
      }
    case .noProfile: false
    }
  }

  /// An export reads the numbers itself, so it does not wait for the page.
  public var offersStatsExport: Bool {
    switch analyticsContent {
    case .reading, .summary: true
    case .noProfile, .unreadable, .learning: false
    }
  }

  /// The files that synced today, for Home. `nil` while none did.
  public var today: StatsSummary.Files? {
    guard let profile = selectedProfile,
      let files = statistics.summaries[.init(range: .today, profile: profile.id)]?.files,
      files.value > 0
    else {
      return nil
    }
    return files
  }

  // MARK: Reads

  public func setStatsOnScreen(_ isOnScreen: Bool, for viewer: StatsViewer) {
    let changed =
      isOnScreen
      ? statistics.viewers.insert(viewer).inserted : statistics.viewers.remove(viewer) != nil
    if changed, isOnScreen {
      readStats()
    }
    hearProgressWhileItShows()
  }

  public func showStats(of range: StatsRange) {
    if let profile = selectedProfile {
      statistics.before = shownStats(of: profile.id)
    }
    statsRange = range
    readStats()
  }

  func readStats(after reading: DaemonReading) {
    guard !reading.isFollowedUp else {
      return
    }
    statistics.readsAgain = !statistics.reading.isEmpty
    readStats()
  }

  public func readStats() {
    guard let profile = selectedProfile, mayUseTheRuntimeDirectory else {
      return
    }
    let ranges = statistics.viewers.map { $0 == .home ? .today : statsRange }
    for range in Set(ranges) {
      let subject = StatisticsPane.Subject(range: range, profile: profile.id)
      guard statistics.reading.insert(subject).inserted else {
        continue
      }
      let manager = daemonLifecycleManager
      Self.statsQueue.async { [weak self] in
        let result = Result { try manager.stats(range, profile: profile.id) }
        DispatchQueue.main.async { self?.show(result, of: subject) }
      }
    }
  }

  private func show(
    _ result: Result<StatsSummary, any Error>, of subject: StatisticsPane.Subject
  ) {
    statistics.reading.remove(subject)
    switch result {
    case .success(let summary):
      statistics.summaries[subject] = summary
      statistics.failures[subject] = nil
    case .failure(let error):
      let reason = localization.reason(for: error)
      if !statistics.failures.values.contains(reason) {
        logger.warning(
          "The statistics could not be read", metadata: ["error": String(describing: error)])
      }
      statistics.failures[subject] = reason
      // Old numbers would look like new ones.
      statistics.summaries[subject] = nil
    }
    if statistics.readsAgain, statistics.reading.isEmpty {
      statistics.readsAgain = false
      readStats()
    }
  }

  // MARK: Export

  /// Hands over the numbers as a short text. The clipboard is work of a
  /// view.
  ///
  /// They are the ones that the page shows, of one profile and one time.
  public func copyStats(_ copy: @escaping @MainActor (String) -> Void) {
    let range = statsRange
    let profile = selectedProfile?.id
    perform(.exportStats, on: Self.statsQueue) {
      try $0.statsText(range, profile: profile)
    } completion: { result in
      if case .success(let text) = result {
        copy(text)
      }
    }
  }

  public func exportStats(to file: URL) {
    perform(.exportStats, on: Self.statsQueue) { try $0.exportStats(to: file) }
  }

  // MARK: The words

  /// The large words of the page, and the sentence under them.
  public func headline(of verdict: StatsSummary.Verdict) -> Headline {
    let key = "stats_verdict_\(verdict.code.replacingOccurrences(of: "-", with: "_"))"
    let number = { (name: String) in verdict.number(name) ?? 0 }
    switch verdict.code {
    case "all-well", "slow-bytes", "did-not-run", "paused":
      return Headline(title: localized(key), detail: localized("\(key)_detail"))
    case "bad-connection":
      return Headline(
        title: localized(key),
        detail: localized("\(key)_detail", forKind: selectedProfile?.providerKind))
    case "held-back":
      return Headline(
        title: localized(verdict.needsALook ? "stats_verdict_other" : "stats_verdict_all_well"),
        detail: verdict.isForThisMac
          ? localized("\(key)_detail_format", duration(number("seconds")))
          : localized("\(key)_other_detail"))
    case "ran-little":
      return Headline(
        title: localized(key),
        detail: localized("\(key)_detail_format", duration(number("seconds"))))
    case "needs-you":
      let profiles = Int64(number("profiles"))
      return Headline(
        title: localized("headline_needs_you"),
        detail: profiles == 1
          ? localized("\(key)_detail_one") : localized("\(key)_detail_format", profiles))
    case "slower-than-needed":
      return Headline(
        title: localized(key),
        detail: localized("\(key)_detail_format", duration(number("seconds"))))
    case "files-stuck":
      let files = Int64(number("files"))
      return Headline(
        title: files == 1 ? localized("\(key)_one") : localized("\(key)_format", files),
        detail: localized("sync_state_files_cannot_sync_detail"))
    case "stopped-by-itself":
      let times = Int64(number("times"))
      return Headline(
        title: times == 1 ? localized("\(key)_one") : localized("\(key)_format", times),
        detail: localized("\(key)_detail"))
    case "cloud-refuses":
      let provider = selectedProfile?.providerKind
      let title = localized(key, forKind: provider)
      guard let since = verdict.number("since"), let until = verdict.number("until") else {
        return Headline(title: title, detail: localized("\(key)_now_detail", forKind: provider))
      }
      // Only the hours of one day say when it was.
      let hours = [since, until].map { hour(of: Int64($0)) }
      guard shownStatsRange == .today, hours[0] != hours[1] else {
        return Headline(title: title, detail: localized("\(key)_past_detail", forKind: provider))
      }
      return Headline(
        title: title,
        detail: localized("\(key)_detail_format", forKind: provider, hours[0], hours[1]))
    case "many-retries":
      switch verdict.cause {
      case "cloud-limit":
        return Headline(
          title: localized("stats_verdict_cloud_refuses", forKind: selectedProfile?.providerKind),
          detail: localized("\(key)_cloud_limit_detail"))
      case "connection":
        return Headline(
          title: localized("stats_verdict_bad_connection"),
          detail: localized(
            "stats_verdict_bad_connection_detail", forKind: selectedProfile?.providerKind))
      default:
        return Headline(title: localized(key), detail: localized("\(key)_detail"))
      }
    case "too-much-processor":
      guard let idle = verdict.number("idlePercent") else {
        return Headline(
          title: localized(key),
          detail: localized(
            "\(key)_detail_format", percent(number("limit")), percent(number("timeOverPercent"))))
      }
      return Headline(
        title: localized(key),
        detail: localized("\(key)_idle_detail_format", percent(idle, digits: 1)))
    case "too-much-memory":
      return Headline(
        title: localized(key),
        detail: localized("\(key)_detail_format", size(number("bytes")), size(number("limitBytes")))
      )
    default:
      // A code of a newer core. Its state says how it looks.
      let title =
        verdict.needsALook
        ? "stats_verdict_other"
        : verdict.isHealthy ? "stats_verdict_all_well" : "stats_verdict_none"
      return Headline(title: localized(title), detail: verdict.text)
    }
  }

  /// The question of a tile, in the words of a person.
  public func wording(of question: StatsSummary.Question) -> String {
    localized("stats_question_\(question.rawValue)")
  }

  /// The answer in the largest letters of the tile, and what it means.
  public func words(
    for answer: StatsSummary.Answer, to question: StatsSummary.Question, in summary: StatsSummary
  ) -> Headline {
    let value = answer.value ?? 0
    let provider = selectedProfile?.providerKind
    switch question {
    case .speed:
      // A profile that only takes files has no save. What it has is the way
      // back.
      guard answer.value != nil else {
        return Headline(
          title: duration(answer.second?.value ?? 0),
          detail: localized("stats_speed_from_cloud_detail", forKind: provider))
      }
      return Headline(
        title: duration(value), detail: localized("stats_speed_detail", forKind: provider))
    case .impact:
      return Headline(title: percent(value), detail: localized("stats_impact_detail"))
    case .slowed:
      return Headline(
        title: value > 0 ? duration(value) : localized("stats_slowed_never"), detail: rangeText)
    case .data:
      return Headline(
        title: size(value),
        detail: summary.files.map {
          localized("stats_data_detail_format", rangeText, fileCount($0.value))
        } ?? rangeText)
    }
  }

  /// The value of one step of a chart, for the pointer and for assistive
  /// tools.
  public func text(_ value: Double, of question: StatsSummary.Question) -> String {
    switch question {
    case .speed, .slowed: duration(value)
    case .impact: percent(value)
    case .data: size(value)
    }
  }

  /// "Up to 15%", with the higher limit for the time in which nobody uses
  /// this Mac when that is on.
  public func limitText(_ limit: Double) -> String {
    guard limitSettings.usesIdleBoost, Double(limitSettings.awayCpuPercent) > limit else {
      return localized("stats_limit_format", percent(limit))
    }
    return localized(
      "stats_limit_away_format", percent(limit), percent(Double(limitSettings.awayCpuPercent)))
  }

  /// What the page says while Vapor is off: the numbers are old then, and it
  /// says from when they are.
  public func notRunningText(_ summary: StatsSummary) -> String {
    summary.lastCountedAt.map {
      localized("stats_not_running_since_format", time(of: $0, in: summary))
    } ?? localized("stats_not_running")
  }

  /// A part that this build does not know shows by the word that stands
  /// for all others.
  public func name(ofPart id: String, of question: StatsSummary.Question) -> String {
    let key = "stats_part_\(question.rawValue)_\(id.replacingOccurrences(of: "-", with: "_"))"
    return localized(
      localization.has(key) ? key : "stats_part_other", forKind: selectedProfile?.providerKind)
  }

  public func title(of range: StatsRange) -> String { localized("stats_range_\(range.rawValue)") }

  /// "today", "in 7 days", or "in 30 days".
  private var rangeText: String { localized("stats_in_\(shownStatsRange.rawValue)") }

  /// "38 files".
  public func fileCount(_ count: Double) -> String {
    count == 1 ? localized("files_one") : localized("files_format", Int64(count))
  }

  /// "31 new, 7 changed". `nil` when the core does not say it.
  public func whatHappened(to files: StatsSummary.Files) -> String? {
    guard let added = files.added, let changed = files.changed else {
      return nil
    }
    let parts: [(count: Double, key: String)] = [
      (added, "home_new_format"), (changed, "home_changed_format"),
      (files.removed ?? 0, "home_removed_format"),
    ]
    return parts.filter { $0.count > 0 }
      .map { localized($0.key, Int64($0.count)) }
      .formatted(.list(type: .and, width: .narrow).locale(locale))
  }

  private var locale: Locale { .display(language: state.effectiveLanguageCode) }

  /// One unit and no fraction: "4 seconds", "2 minutes", "3 hours".
  private func duration(_ seconds: Double) -> String {
    let isShort = seconds < 1 && seconds > 0
    return Duration.seconds(isShort ? 1 : seconds.rounded()).formatted(
      .units(
        allowed: [.days, .hours, .minutes, .seconds], width: .wide, maximumUnitCount: 1,
        fractionalPart: .hide(rounded: .toNearestOrAwayFromZero)
      ).locale(locale))
  }

  private func percent(_ value: Double, digits: Int = 0) -> String {
    let text = { (value: Double) in
      (value / 100).formatted(.percent.precision(.fractionLength(0...digits)).locale(self.locale))
    }
    return digits == 0 && value > 0 && value < 1
      ? localized("stats_under_format", text(1)) : text(value)
  }

  func size(_ bytes: Double) -> String {
    Int64(bytes).formatted(.byteCount(style: .file).locale(locale))
  }

  /// "11 AM", or "11" with a clock of 24 hours.
  public func hour(of milliseconds: Int64) -> String {
    Date(timeIntervalSince1970: Double(milliseconds) / 1000)
      .formatted(.dateTime.hour().locale(locale))
  }

  /// When a step of a chart was: an hour of today, else a day. A day with
  /// several steps has the hour too.
  public func time(
    of milliseconds: Int64, in summary: StatsSummary, step: Int64? = nil
  ) -> String {
    let date = Date(timeIntervalSince1970: Double(milliseconds) / 1000)
    let isPartOfADay = step.map { $0 < 20 * 3_600_000 } ?? false
    return switch StatsRange(rawValue: summary.range) {
    case .today: hour(of: milliseconds)
    case .week where isPartOfADay:
      date.formatted(.dateTime.weekday(.wide).hour().locale(locale))
    case .week: date.formatted(.dateTime.weekday(.wide).locale(locale))
    case .month, nil: date.formatted(.dateTime.day().month(.abbreviated).locale(locale))
    }
  }

  /// What stands under the left end of a chart.
  public func start(of summary: StatsSummary, at milliseconds: Int64) -> String {
    summary.range == StatsRange.month.rawValue
      ? localized("stats_30_days_ago") : time(of: milliseconds, in: summary)
  }
}

extension AppShellViewModel {
  /// The value next to an answer: how fast a change comes from the cloud,
  /// and how much memory Vapor takes.
  /// `nil` for one that this build does not know.
  public func title(ofSecond id: String) -> String? {
    switch id {
    case "memory": localized("stats_second_memory")
    case "cloud-to-device":
      localized("stats_second_cloud_to_device", forKind: selectedProfile?.providerKind)
    default: nil
    }
  }

  public func text(_ value: Double, ofSecond id: String) -> String {
    text(value, of: id == "memory" ? .data : .speed)
  }
}
