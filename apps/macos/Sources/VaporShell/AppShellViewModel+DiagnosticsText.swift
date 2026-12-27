import Foundation
import VaporCore

/// The texts of the pages Help and Ignored, in the language of the app. A value
/// that this build does not know shows as the CLI gives it.
extension AppShellViewModel {
  private var displayLocale: Locale {
    Locale.display(language: state.effectiveLanguageCode)
  }

  /// The pace of a profile; `nil` for a profile that does not run.
  public func paceLabel(_ throttle: Throttle?) -> String {
    guard let throttle else {
      return localized("diagnostics_pace_not_running")
    }
    return switch throttle.state {
    case VaporConstants.ThrottleState.idle: localized("diagnostics_pace_idle")
    case VaporConstants.ThrottleState.light: localized("diagnostics_pace_light")
    case VaporConstants.ThrottleState.throttled: localized("diagnostics_pace_throttled")
    case VaporConstants.ThrottleState.suspended: localized("diagnostics_pace_suspended")
    case let other: other
    }
  }

  /// What a slower pace means. Why it is slower is in the words of the
  /// daemon, which give no code.
  public func paceDetail(_ throttle: Throttle?) -> String? {
    switch throttle?.state {
    case VaporConstants.ThrottleState.light, VaporConstants.ThrottleState.throttled:
      localized("sync_state_throttled_detail")
    case VaporConstants.ThrottleState.suspended:
      localized("sync_state_suspended_detail")
    default:
      nil
    }
  }

  /// "2% of 15%".
  public func percentText(used: UInt8, limit: UInt8) -> String {
    localized("diagnostics_percent_of_format", Int64(used), Int64(limit))
  }

  /// A speed in kbit/s, or in Mbit/s from 1 000 kbit/s; `nil` is a link
  /// that the daemon has not measured yet.
  public func speedText(kbps: UInt64?) -> String {
    guard let kbps else {
      return localized("diagnostics_not_measured")
    }
    guard kbps >= 1_000 else {
      return localized(
        "diagnostics_kbps_format", Int64(kbps).formatted(.number.locale(displayLocale)))
    }
    let mbps = (Double(kbps) / 1_000).formatted(
      .number.precision(.fractionLength(0...1)).locale(displayLocale))
    return localized("diagnostics_mbps_format", mbps)
  }

  /// What Vapor moves now, and its share of the link.
  public func networkText(_ resources: ResourceUse) -> String {
    localized(
      "diagnostics_network_format", speedText(kbps: resources.usedKbps),
      Int64(resources.bandwidthLimitPercent))
  }

  /// When sync gets faster, while it is not.
  public func idleBoostDetail(_ state: String) -> String? {
    guard state == VaporConstants.IdleBoostState.off else {
      return nil
    }
    return localized(
      limitSettings.usesIdleBoost
        ? "diagnostics_idle_boost_waits" : "diagnostics_idle_boost_disabled")
  }

  public func idleBoostLabel(_ state: String) -> String {
    switch state {
    case VaporConstants.IdleBoostState.off: localized("diagnostics_idle_boost_off")
    case VaporConstants.IdleBoostState.rampingUp: localized("diagnostics_idle_boost_ramping_up")
    case VaporConstants.IdleBoostState.active: localized("diagnostics_idle_boost_active")
    case VaporConstants.IdleBoostState.rampingDown:
      localized("diagnostics_idle_boost_ramping_down")
    case let other: other
    }
  }

  /// "1 item", "3 items".
  public func itemsText(_ count: UInt64) -> String {
    count == 1
      ? localized("diagnostics_items_one") : localized("diagnostics_items_format", Int64(count))
  }

  public func actionLabel(_ action: String) -> String {
    switch VaporConstants.Work.Action(rawValue: action) {
    case .upload: localized("diagnostics_action_upload")
    case .download: localized("diagnostics_action_download")
    case .rename: localized("diagnostics_action_rename")
    case .localDelete: localized("diagnostics_action_local_delete")
    case .cloudDelete:
      localized("diagnostics_action_cloud_delete", forKind: selectedProfile?.providerKind)
    case .reconcile: localized("diagnostics_action_reconcile")
    case .compare: localized("diagnostics_action_compare")
    case nil: action
    }
  }

  public func stageLabel(_ stage: String) -> String {
    switch VaporConstants.Work.Stage(rawValue: stage) {
    case .queued: localized("diagnostics_stage_queued")
    case .retrying: localized("diagnostics_stage_retrying")
    case .planning: localized("diagnostics_stage_planning")
    case .waitingToHash: localized("diagnostics_stage_waiting_to_hash")
    case .hashing: localized("diagnostics_stage_hashing")
    case .waitingToUpload: localized("diagnostics_stage_waiting_to_upload")
    case .uploading: localized("diagnostics_stage_uploading")
    case .waitingToDownload: localized("diagnostics_stage_waiting_to_download")
    case .downloading: localized("diagnostics_stage_downloading")
    case nil: stage
    }
  }

  public func filterLabel(_ filter: WorkFilter) -> String {
    switch filter {
    case .all: localized("diagnostics_filter_all")
    case .moving: localized("diagnostics_filter_moving")
    case .waiting: localized("diagnostics_filter_waiting")
    case .retrying: localized("diagnostics_filter_retrying")
    }
  }

  /// How long an item is in its stage: "45s", "4 min", "2 hr, 5 min".
  public func elapsedText(milliseconds: UInt64) -> String {
    let formatter = DateComponentsFormatter()
    var calendar = Calendar(identifier: .gregorian)
    calendar.locale = displayLocale
    formatter.calendar = calendar
    formatter.unitsStyle = .abbreviated
    formatter.allowedUnits = [.day, .hour, .minute, .second]
    formatter.maximumUnitCount = 2
    return formatter.string(from: TimeInterval(milliseconds / 1_000)) ?? ""
  }

  /// One short sentence about a file that cannot sync. The CLI gives the
  /// cause in words only, with no code, so the sentence says what does not
  /// work and the page shows those words next to it.
  public func shortReason(of file: CannotSyncFile) -> String {
    if file.waitsForItsRules {
      return localized("cannot_sync_rules")
    }
    return switch VaporConstants.Work.Action(rawValue: file.action) {
    case .upload:
      localized("cannot_sync_upload", forKind: selectedProfile?.providerKind)
    case .download: localized("cannot_sync_download")
    case .rename: localized("cannot_sync_rename")
    case .localDelete, .cloudDelete: localized("cannot_sync_delete")
    case .reconcile: localized("cannot_sync_folder")
    case .compare, nil: localized("cannot_sync_other")
    }
  }

  /// What was tried, and what comes next: "Upload. Tried 7 times. Next
  /// try in 4 minutes." or "Upload. Tried 5 times. Failed on 13 Dec
  /// 2026 at 21:05." What waits for its rules has no try. While the
  /// profile runs, which gives it a pace, Vapor looks at the rules again.
  public func triesText(of file: CannotSyncFile, now: Date = Date()) -> String? {
    guard !file.waitsForItsRules else {
      return selectedStatusRow?.throttle == nil ? nil : localized("diagnostics_waits_for_rules")
    }
    var sentences = [localized("diagnostics_action_sentence_format", actionLabel(file.action))]
    switch file.attempts {
    case 0: break
    case 1: sentences.append(localized("diagnostics_tried_once"))
    default: sentences.append(localized("diagnostics_tried_format", Int64(file.attempts)))
    }
    if let failedAtMs = file.failedAtMs {
      let failedAt = Date(timeIntervalSince1970: TimeInterval(failedAtMs) / 1_000)
      sentences.append(
        localized(
          "diagnostics_failed_at_format",
          failedAt.formatted(.dateTime.day().month().year().hour().minute().locale(displayLocale))
        ))
    } else if let nextAttemptMs = file.nextAttemptMs {
      let next = Date(timeIntervalSince1970: TimeInterval(nextAttemptMs) / 1_000)
      if next <= now {
        sentences.append(localized("diagnostics_next_try_due"))
      } else {
        let formatter = RelativeDateTimeFormatter()
        formatter.locale = displayLocale
        formatter.unitsStyle = .full
        sentences.append(
          localized(
            "diagnostics_next_try_format", formatter.localizedString(for: next, relativeTo: now)))
      }
    }
    return sentences.joined(separator: " ")
  }

  /// "3 files cannot sync." `nil` is a count that nobody knows.
  public func cannotSyncCountText(_ count: UInt64?) -> String {
    switch count {
    case nil: localized("diagnostics_cannot_sync_count_uncounted")
    case 1: localized("diagnostics_cannot_sync_count_one")
    case let count?: localized("diagnostics_cannot_sync_count_format", Int64(count))
    }
  }

  /// Why the whole profile does not sync, or not in full.
  public func holdText(_ hold: ProfileHold) -> String {
    switch hold {
    case .unknown: localized("diagnostics_cannot_sync_hold_unknown")
    case .problem(let reason): localized("diagnostics_cannot_sync_profile_problem_format", reason)
    case .cloudIsAway(let reason):
      localized(
        "diagnostics_cannot_sync_cloud_away_format", forKind: selectedProfile?.providerKind, reason)
    case .doesNotSync(let reason?) where !reason.isEmpty:
      localized("diagnostics_cannot_sync_profile_waits_format", reason)
    case .doesNotSync: localized("diagnostics_cannot_sync_profile_waits")
    }
  }

  /// What the pane says when no file is on the list of those that cannot
  /// sync. Only a profile that syncs has files that can all sync.
  public var noFileText: String {
    localized(
      profileHold == nil
        ? "diagnostics_cannot_sync_none" : "diagnostics_cannot_sync_no_single_file")
  }

  /// What the work list says when it is empty. What cannot sync waits
  /// too, and it is in its own list.
  public var noWorkText: String {
    if case .files = cannotSyncContent {
      return localized("diagnostics_work_none_other")
    }
    return localized("diagnostics_work_none")
  }

  /// What the last whole-scope scan left out.
  public var ignoredCountText: String {
    switch ignoredCount {
    case nil: localized("diagnostics_ignored_count_unknown")
    case 0 where hasUnreadRules: localized("diagnostics_ignored_count_unread")
    case 0: localized("diagnostics_ignored_count_none")
    case 1: localized("diagnostics_ignored_count_one")
    case let count?: localized("diagnostics_ignored_count_format", Int64(count))
    }
  }

  /// Why nothing in the folder of `row` syncs, and what helps.
  public func unreadRulesText(_ row: UnreadRulesRow) -> String {
    localized(
      row.isUnlisted ? "diagnostics_ignored_unlisted_folder" : "diagnostics_ignored_unread_file")
  }

  /// The cause of a path that does not sync.
  public func ignoredCauseText(_ row: IgnoredRow) -> String {
    row.rule.map { localized("diagnostics_ignored_rule_format", $0) }
      ?? localized("diagnostics_ignored_other_volume")
  }
}
