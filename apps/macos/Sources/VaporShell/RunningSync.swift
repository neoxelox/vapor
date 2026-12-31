import Foundation
import VaporCore

/// What else the state of a profile says while its files sync: one line
/// under the numbers, with one button.
public struct WaitingLine: Equatable, Sendable {
  public var text: String
  public var button: String
  public var action: HeadlineAction
  /// The user has to answer. The line has a tint of the brand colour.
  public var isQuestion: Bool
}

/// A sync says how far it is, and what waits for the user stands next to
/// that: neither one hides the other.
extension AppShellViewModel {
  /// The numbers are whole. A person watches them move, and "122k" stands
  /// still for a minute.
  func headline(of round: SyncRound) -> Headline {
    let done = localization.whole(round.done)
    let synced =
      round.done == 1 ? localized("round_done_one") : localized("round_done_format", done)
    guard !round.isCounting else {
      let counting: String? =
        if round.stillSince != nil {
          // A scan that waits for minutes finds nothing.
          whatIsLeft(of: round)
        } else if round.isAtFullSpeed {
          localized("round_full_speed_counting")
        } else {
          round.files == 0 ? nil : localized("round_counting_detail")
        }
      return Headline(
        title: round.done == 0 ? localized("headline_looking") : synced, detail: counting,
        hint: round.stillReason)
    }
    let title =
      if round.files == 1, round.done == 0 {
        localized("headline_syncing_one")
      } else if round.done == round.files, !round.isLong {
        // The numbers of a few files stay for some seconds after the last one.
        synced
      } else {
        localized("round_title_format", done, localization.whole(round.files))
      }
    return Headline(title: title, detail: whatIsLeft(of: round), hint: round.stillReason)
  }

  private func whatIsLeft(of round: SyncRound) -> String? {
    if let since = round.stillSince {
      return localized(
        "round_still_format", roughly(Date().timeIntervalSince(since)),
        whyItStandsStill(round.stillReason ?? ""))
    }
    let time = round.secondsLeft.map { roughly(Double($0)) }
    if round.isAtFullSpeed {
      return time.map { localized("round_full_speed_time_format", $0) }
        ?? localized("round_full_speed")
    }
    let bytes = round.bytesLeft > 0 ? size(Double(round.bytesLeft)) : nil
    return switch (bytes, time) {
    case (let bytes?, let time?): localized("round_left_format", bytes, time)
    case (let bytes?, nil): localized("round_bytes_left_format", bytes)
    case (nil, let time?): localized("round_time_left_format", time)
    case (nil, nil): nil
    }
  }

  /// A full Mac needs the user, and a full cloud has a headline of its own. In
  /// every other case Vapor tries again by itself, and the words of the daemon
  /// are in the tooltip.
  private func whyItStandsStill(_ reason: String) -> String {
    let isFull = VaporConstants.WaitReason.deviceFull.contains { reason.hasPrefix($0) }
    return localized(isFull ? "round_still_device_full" : "round_still_tries_again")
  }

  /// Nobody knows the time to a second, so it has whole minutes.
  private func roughly(_ seconds: Double) -> String {
    localization.duration(max((seconds / 60).rounded(), 1) * 60)
  }

  /// The same words for the narrow window of the menu bar item, where they have
  /// to fit on one line: its buttons stand under them and must not move.
  func shortFullSpeedText(of state: AppShellState) -> String? {
    guard let round = state.round, round.isAtFullSpeed, round.stillSince == nil else {
      return nil
    }
    if round.isCounting {
      return localized("round_full_speed_short_counting")
    }
    return round.secondsLeft.map {
      localized("round_full_speed_short_time_format", roughly(Double($0)))
    }
  }

  private func questionsText(_ count: Int) -> String {
    count > 1 ? localized("questions_format", Int64(count)) : localized("questions_one")
  }

  private func filesThatWait(_ count: UInt64?) -> String {
    count == nil
      ? localized("waiting_files_uncounted") : label(of: .filesCannotSync, blockedFiles: count)
  }

  /// One line has all that waits, and a question comes first. `nil` while the
  /// state says it in its headline.
  public func waitingLine(of state: AppShellState) -> WaitingLine? {
    guard state.round != nil else {
      return nil
    }
    switch state.syncState {
    case .needsYou:
      let count = state.worstProfile?.questionCount ?? 0
      return WaitingLine(
        text: state.worstProfile?.hasBlockedFiles == true
          ? localized(
            "waiting_both_format", questionsText(count), filesThatWait(state.blockedFiles))
          : localized("waiting_questions_format", questionsText(count)),
        button: localized("nav_review"), action: .state(.showQuestion), isQuestion: true)
    case .filesCannotSync:
      return WaitingLine(
        text: label(of: state.syncState, blockedFiles: state.blockedFiles),
        button: localized("home_show_files"), action: .showHelp, isQuestion: false)
    default:
      guard case .noRoom(let inCloud)? = state.cause else {
        return nil
      }
      return WaitingLine(
        text: whatIsFull(inCloud: inCloud, providerKind: state.worstProfile?.providerKind),
        button: localized("home_see_why"), action: .showHelp, isQuestion: false)
    }
  }

  func whatIsFull(inCloud: Bool, providerKind: String?) -> String {
    inCloud
      ? localized("headline_cloud_full", forKind: providerKind) : localized("headline_mac_full")
  }
}
