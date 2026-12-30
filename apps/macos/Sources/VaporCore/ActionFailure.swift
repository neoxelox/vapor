import Foundation

/// What the app does through the `vapor` CLI or in `vapor.json`, named
/// so that a failure shows at the control of its action.
public enum ShellAction: String, CaseIterable, Codable, Sendable {
  /// The start of the daemon, together with the app or from the menu.
  /// The start-at-login setting is what asks for it, so a window shows a
  /// failure there. The menu shows it as the reason of the state.
  case bootstrap
  case startAtLogin
  case acknowledgeCrashLoop
  case pause
  case resume
  case syncNow
  case restart
  case signIn
  case answerQuestion
  case restoreItem
  /// A copy of an item of the trash, for the program of its kind.
  case openItem
  case emptyTrash
  case ignoreFiles
  case ignoreRules
  case language
  case limits
  case trashSettings
  case renameProfile
  /// A profile switched on or off.
  case switchProfile
  case changeMode
  /// The folder on this device or in the cloud of a profile.
  case changeFolder
  /// The page of the cloud folder of a profile.
  case openInBrowser
  case signOut
  case removeProfile
  case exportStats

  /// The catalog key of the sentence that says what did not happen. Its
  /// one argument is the reason.
  public var failureLocalizationKey: String {
    switch self {
    case .bootstrap:
      return "action_failed_bootstrap_format"
    case .startAtLogin:
      return "action_failed_start_at_login_format"
    case .acknowledgeCrashLoop:
      return "action_failed_acknowledge_format"
    case .pause:
      return "action_failed_pause_format"
    case .resume:
      return "action_failed_resume_format"
    case .syncNow:
      return "action_failed_sync_now_format"
    case .exportStats:
      return "action_failed_export_format"
    case .restart:
      return "action_failed_restart_format"
    case .signIn:
      return "action_failed_sign_in_format"
    case .answerQuestion:
      return "action_failed_answer_format"
    case .restoreItem:
      return "action_failed_restore_item_format"
    case .openItem:
      return "action_failed_open_item_format"
    case .emptyTrash:
      return "action_failed_empty_trash_format"
    case .ignoreFiles, .ignoreRules, .language, .limits, .trashSettings:
      return "action_failed_setting_format"
    case .renameProfile:
      return "action_failed_rename_profile_format"
    case .switchProfile:
      return "action_failed_switch_profile_format"
    case .changeMode:
      return "action_failed_change_mode_format"
    case .changeFolder:
      return "action_failed_change_folder_format"
    case .openInBrowser:
      return "action_failed_open_in_browser_format"
    case .signOut:
      return "action_failed_sign_out_format"
    case .removeProfile:
      return "action_failed_remove_profile_format"
    }
  }
}

/// An action that did not work, and why.
public struct ActionFailure: Equatable, Codable, Sendable {
  public var action: ShellAction
  /// The profile that the action was for, `nil` for the whole install.
  public var profileId: String?
  public var reason: String

  public init(action: ShellAction, profileId: String? = nil, reason: String) {
    self.action = action
    self.profileId = profileId
    self.reason = reason
  }
}

/// A list of ignore rules got another content in `vapor.json` while the
/// user edited it in Settings, so the save would drop what is there.
public struct IgnoreRulesChanged: Error, Equatable {
  public init() {}
}

/// No program on this Mac opens a file of this kind.
public struct NoProgramForFile: Error, Equatable {
  public init() {}
}

extension VaporLocalizedCatalog {
  /// Why an action failed, for a person: the words of the CLI when it
  /// gave any, and the app's own when it could not, or when those of the
  /// CLI name a command to run next.
  public func reason(for error: any Error) -> String {
    if error is DaemonStartPaused {
      return formatted(
        "failure_reason_crash_loop_paused_format", text("menubar_acknowledge_crash_loop_pause"))
    }
    if error is NoProgramForFile {
      return text("failure_reason_no_program")
    }
    if error is IgnoreRulesChanged {
      return text("failure_reason_ignore_rules_changed")
    }
    if let refused = error as? AnswerRefused {
      switch refused.code {
      case VaporConstants.Decision.refusalVersionsChanged:
        return text("failure_reason_question_changed")
      case VaporConstants.Decision.refusalQuestionClosed:
        return text("failure_reason_question_closed")
      default:
        return refused.message.asSubtitle
      }
    }
    if let refusal = error as? RestoreRefusal {
      return switch refusal {
      case .inUse: text("failure_reason_trash_in_use")
      case .gone: text("failure_reason_trash_gone")
      case .blocked: text("failure_reason_trash_blocked")
      case .pullOnly: text("failure_reason_trash_pull_only")
      }
    }
    if let left = error as? TrashItemsLeft {
      return left.count == 1
        ? text("failure_reason_trash_item_left")
        : formatted("failure_reason_trash_items_left_format", Int64(left.count))
    }
    guard let error = error as? VaporCLIServiceError else {
      return ((error as? VaporConfigurationStoreError)?.description ?? error.localizedDescription)
        .asSubtitle
    }
    switch error {
    case .refused(_, VaporConstants.Profile.refusedNoLink, _):
      return text("failure_reason_no_link")
    case .refused(_, _, let reason) where !reason.isEmpty:
      return reason.asSubtitle
    case .commandFailed(_, let exitCode, let standardError):
      return VaporCLIServiceError.message(in: standardError)?.asSubtitle
        ?? formatted("failure_reason_exit_code_format", Int64(exitCode))
    case .timedOut(_, let seconds):
      return formatted("failure_reason_timed_out_format", duration(Double(seconds)))
    case .cliExecutableMissing:
      return text("failure_reason_cli_missing")
    case .malformedResponse, .refused:
      return text("failure_reason_unreadable")
    }
  }
}

extension VaporCLIServiceError {
  /// What `vapor` puts before each message on its standard error.
  private static let messagePrefix = "vapor: "
  /// Messages that are no reason: the command went on after them.
  private static let asidePrefixes = ["warning: ", "note: "]

  /// The error that ended the command: the last message on its standard
  /// error, which can be longer than a line. `nil` when there is none.
  /// What comes before it (a warning, the address of a sign-in page) is
  /// not the reason.
  static func message(in standardError: String) -> String? {
    let lines = standardError.components(separatedBy: .newlines)
    guard let start = lines.lastIndex(where: { $0.hasPrefix(messagePrefix) }) else {
      return nil
    }
    let message = lines[start...].joined(separator: "\n").dropFirst(messagePrefix.count)
      .trimmingCharacters(in: .whitespacesAndNewlines)
    guard !message.isEmpty, !asidePrefixes.contains(where: message.hasPrefix) else {
      return nil
    }
    return message
  }
}
