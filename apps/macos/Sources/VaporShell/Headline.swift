import Foundation
import VaporCore

/// What the app says about a state: a few large words, and at most one
/// sentence under them.
public struct Headline: Equatable, Sendable {
  public var title: String
  public var detail: String?
  /// What the pointer shows: the whole number of a short one, or the words
  /// of the daemon.
  public var hint: String?

  public init(title: String, detail: String? = nil, hint: String? = nil) {
    self.title = title
    self.detail = detail?.asSubtitle
    self.hint = hint
  }

  /// One text for assistive tools.
  public var spoken: String {
    [title, detail].compactMap { $0 }.asParagraph()
  }
}

/// What one click does about the state of the install.
public enum HeadlineAction: Equatable, Sendable {
  /// The action that the menu offers too.
  case state(StateAction)
  case resume
  /// The page with the files that cannot sync and what sync does now.
  case showHelp
  case showSettingsFile
  case openSettings

  /// The person has to do it before sync goes on.
  public var isNeeded: Bool {
    switch self {
    case .state, .showSettingsFile: true
    case .resume, .showHelp, .openSettings: false
    }
  }
}

/// How the Vapor mark looks. It has no sign: its colour, its light, and its
/// movement say the state, and the words next to it name it.
public enum MarkMood: Equatable, Sendable, CaseIterable {
  /// All is well.
  case calm
  case moving
  /// Somebody has to do something: a light breathes behind the mark.
  case needsYou
  /// Red.
  case error
  /// Grey: a pause, and a cloud that is out of reach.
  case still
  /// A pale grey: sync is off.
  case off

  init(_ syncState: SyncSurfaceState) {
    switch syncState {
    case .idle, .filesCannotSync: self = .calm
    case .checking, .throttled, .syncing: self = .moving
    case .needsYou, .notSetUp: self = .needsYou
    case .error, .folderNotFound: self = .error
    case .paused, .suspended: self = .still
    case .stopped: self = .off
    }
  }
}

/// The short words of the app for each state. The daemon and the CLI word
/// a state for a terminal, in English and with their own names for things,
/// so the app says it by the state and its cause. Their words stay on the
/// page Help.
extension AppShellViewModel {
  /// The state of the whole install.
  public var headline: Headline { headline(of: state) }

  /// `state` is the one of the install, or `homeState`.
  public func headline(of state: AppShellState) -> Headline {
    guard !state.hasConfigurationIssue else {
      return Headline(
        title: localized("headline_settings_file"),
        detail: localized("headline_settings_file_detail"))
    }
    if let round = state.round {
      return headline(of: round)
    }
    var words = headline(
      of: state.syncState, cause: state.cause, blockedFiles: state.blockedFiles,
      providerKind: state.worstProfile?.providerKind)
    // A sign-in that runs says how far it is.
    switch state.neededSignIn.flatMap({ state.signIns[$0.profileId] }) {
    case .waitsForBrowser: words.detail = localized("sign_in_waiting_for_browser")
    case .stored: words.detail = localized("sign_in_stored")
    case .failed, nil: break
    }
    return words
  }

  /// `nil` too while the button stands in the line under a sync
  /// (`waitingLine`).
  public func headlineAction(of state: AppShellState) -> HeadlineAction? {
    if state.hasConfigurationIssue {
      return .showSettingsFile
    }
    guard state.round == nil else {
      return nil
    }
    if let action = state.stateAction {
      return .state(action)
    }
    switch state.syncState {
    case .paused: return .resume
    case .error, .filesCannotSync: return .showHelp
    case .folderNotFound, .needsYou, .suspended, .checking, .throttled, .syncing, .idle,
      .notSetUp, .stopped:
      return nil
    }
  }

  /// The title of the button of an action of `state`.
  public func title(of action: HeadlineAction, in state: AppShellState) -> String {
    switch action {
    case .state(let action): title(of: action, in: state, inMenu: false)
    case .resume: localized("home_resume")
    case .showHelp:
      localized(state.syncState == .filesCannotSync ? "home_show_files" : "home_see_why")
    case .showSettingsFile: localized("home_show_settings_file")
    case .openSettings: localized("home_open_settings")
    }
  }

  /// `inMenu` is for the menu of the menu bar item, which has no other
  /// words around the title.
  func title(of action: StateAction, in state: AppShellState, inMenu: Bool) -> String {
    switch action {
    case .showQuestion:
      switch state.cause {
      case .question(VaporConstants.Decision.conflict, _, 1)?:
        return localized("home_choose_version")
      // A folder that is gone has the words, whatever else waits.
      case .question(_, _, 2...)? where state.syncState == .needsYou:
        return localized("nav_review")
      default:
        return localized("menubar_show_question")
      }
    case .signIn:
      return signInTitle(ofKind: state.neededSignIn?.providerKind ?? "")
    case .acknowledgeCrashLoop:
      return localized("menubar_acknowledge_crash_loop_pause")
    case .start, .turnOnStartAtLogin:
      return localized(inMenu ? "menubar_start_sync" : "home_turn_on")
    case .setUp:
      return localized("setup_open")
    case .allowTheFolder:
      return localized("home_open_system_settings")
    }
  }

  /// The button of a sign-in has the same words in each place.
  public func signInTitle(ofKind kind: String) -> String {
    localized(kind == VaporConstants.Provider.gdrive ? "sign_in_with_google" : "sign_in_button")
  }

  // MARK: The mark

  public func markMood(of state: AppShellState) -> MarkMood {
    if state.round != nil {
      return state.filesMove ? .moving : .calm
    }
    return state.cause == .cloudIsAway ? .still : MarkMood(state.syncState)
  }

  // MARK: The words

  private func headline(
    of syncState: SyncSurfaceState, cause: StateCause?, blockedFiles: UInt64?,
    providerKind: String?
  ) -> Headline {
    if cause == .cloudIsAway, syncState != .filesCannotSync {
      return Headline(
        title: localized("headline_cloud_away", forKind: providerKind),
        detail: localized("headline_cloud_away_detail"))
    }
    switch syncState {
    case .idle:
      return Headline(title: label(of: syncState, blockedFiles: nil))
    case .syncing:
      return Headline(title: progress(cause), hint: exactProgress(cause))
    case .throttled:
      return Headline(
        title: progress(cause), detail: localized("headline_going_easy"),
        hint: exactProgress(cause))
    case .filesCannotSync:
      return Headline(
        title: label(of: syncState, blockedFiles: blockedFiles),
        detail: cause == .cloudIsAway
          ? localized("headline_cloud_away", forKind: providerKind)
          : localized("sync_state_files_cannot_sync_detail"),
        hint: blockedFiles.flatMap { localization.exact(Int64(clamping: $0)) })
    case .needsYou:
      return headlineForTheUser(cause, providerKind: providerKind)
    case .folderNotFound:
      return headlineOfAFolder(cause)
    case .error:
      if case .failed(let count)? = cause {
        return Headline(
          title: count == 1
            ? localized("headline_failed_one") : localized("headline_failed_format", Int64(count)),
          detail: localized("headline_failed_detail"),
          hint: localization.exact(Int64(clamping: count)))
      }
      if case .noRoom(let inCloud)? = cause {
        return Headline(
          title: whatIsFull(inCloud: inCloud, providerKind: providerKind),
          detail: localized("headline_full_detail"))
      }
      if case .cannotRead(let path, let byMacOS)? = cause {
        return Headline(
          title: localized("headline_cannot_read"),
          detail: byMacOS
            ? localized("headline_kept_out_format", Self.nameInSystemSettings(of: path))
            : localized("headline_no_permission_format", Self.name(of: path)))
      }
      return words("sync_state_error")
    case .checking:
      if case .startsAgain(let seconds)? = cause {
        return Headline(
          title: localized("sync_state_checking_label"),
          detail: localized(
            "sync_state_start_waits_detail_format", localization.duration(Double(seconds))))
      }
      return words("sync_state_checking")
    case .paused: return words("sync_state_paused")
    case .suspended: return words("sync_state_suspended")
    case .notSetUp: return words("headline_welcome")
    case .stopped:
      guard cause == .startAtLoginIsOff else {
        return words("sync_state_stopped")
      }
      return Headline(
        title: localized("sync_state_stopped_label"),
        detail: localized("sync_state_stopped_start_at_login_off_detail"))
    }
  }

  private func words(_ key: String) -> Headline {
    // The names of the states in the catalog end in `_label`.
    let title = key.hasPrefix("sync_state_") ? "\(key)_label" : key
    return Headline(title: localized(title), detail: localized("\(key)_detail"))
  }

  private func progress(_ cause: StateCause?) -> String {
    switch cause {
    case .scan: localized("headline_looking")
    case .work(1): localized("headline_syncing_one")
    case .work(let count) where count > 1: localized("headline_syncing_format", Int64(count))
    default: localized("sync_state_syncing_label")
    }
  }

  private func exactProgress(_ cause: StateCause?) -> String? {
    if case .work(let count) = cause { localization.exact(Int64(count)) } else { nil }
  }

  private func headlineForTheUser(_ cause: StateCause?, providerKind: String?) -> Headline {
    switch cause {
    case .signIn:
      return Headline(
        title: localized(
          "headline_sign_in_format", providerKind.map(providerName(forKind:)) ?? state.providerName),
        detail: localized("sign_in_required_detail"))
    case .crashLoop:
      return words("headline_stopped_by_itself")
    case .question(let kind, let path, let count):
      return Headline(
        title: localized("headline_needs_you"),
        detail: questionSentence(
          kind: kind, path: path, count: count, providerKind: providerKind))
    default:
      return Headline(
        title: localized("headline_needs_you"), detail: localized("headline_question_other"))
    }
  }

  private func headlineOfAFolder(_ cause: StateCause?) -> Headline {
    guard case .question(let kind, let path, _)? = cause else {
      return words("sync_state_folder_not_found")
    }
    let name = path.map(Self.name(of:))
    if kind == VaporConstants.Decision.rootReplaced {
      return Headline(
        title: localized("headline_another_folder"),
        detail: name.map { localized("headline_another_folder_format", $0) })
    }
    return Headline(
      title: localized("sync_state_folder_not_found_label"),
      detail: name.map { localized("headline_folder_missing_format", $0) }
        ?? localized("sync_state_folder_not_found_detail"))
  }

  /// One sentence about what waits for an answer.
  func questionSentence(
    kind: String, path: String?, count: Int, providerKind: String?
  ) -> String {
    guard count <= 1 else {
      return localized("headline_questions_format", Int64(count))
    }
    guard let name = path.map(Self.name(of:)) else {
      return localized(
        kind == VaporConstants.Decision.oneWayMode
          ? "headline_question_one_way" : "headline_question_other")
    }
    return switch kind {
    case VaporConstants.Decision.conflict: localized("headline_question_conflict_format", name)
    case VaporConstants.Decision.typeMismatch:
      localized("headline_question_type_format", name)
    case VaporConstants.Decision.unsyncableName:
      localized("headline_question_name_format", name)
    case VaporConstants.Decision.folderNames:
      localized("headline_question_names_format", name)
    case VaporConstants.Decision.folderTwins:
      localized("headline_question_twins_format", forKind: providerKind, name)
    case VaporConstants.Decision.cloudOnlyFiles:
      localized("headline_question_cloud_only_format", forKind: providerKind, name)
    case VaporConstants.Decision.oneWayMode: localized("headline_question_one_way")
    default: localized("headline_question_other")
    }
  }

  // MARK: Names

  /// The name under which macOS lists what holds the folder at `path`. It asks
  /// about Documents, and not about a folder in it.
  static func nameInSystemSettings(of path: String) -> String {
    if path.contains("/Library/Mobile Documents/com~apple~CloudDocs") {
      return "iCloud Drive"
    }
    let parts = path.split(separator: "/")
    guard parts.count > 2, parts[0] == "Users",
      ["Desktop", "Documents", "Downloads"].contains(parts[2])
    else {
      return name(of: path)
    }
    return String(parts[2])
  }

  /// The names of the two folders of a profile, and the two in words, with
  /// the way that the changes go.
  public func places(of profile: SyncProfile) -> ProfilePlaces {
    func name(of path: String?) -> String {
      guard let path else {
        return localized("profiles_settings_folder_not_set")
      }
      let name = Self.name(of: path)
      // The top of an account has no name of its own.
      return name == "/" ? providerName(forKind: profile.providerKind) : name
    }
    let local = name(of: profile.localRoot)
    let cloud = name(of: profile.cloudRoot)
    let key =
      switch profile.syncMode {
      case VaporConstants.SyncModes.pullOnly: "profile_places_pull_format"
      case VaporConstants.SyncModes.pushOnly: "profile_places_push_format"
      default: "profile_places_format"
      }
    return ProfilePlaces(
      local: local, cloud: cloud,
      spoken: localized(key, forKind: profile.providerKind, local, cloud))
  }

  /// The last name of a path, which is what a person calls a folder. The
  /// top of a cloud has none.
  public nonisolated static func name(of path: String) -> String {
    let name = (path as NSString).lastPathComponent
    return name.isEmpty ? path : name
  }

  /// What the app calls a provider. One that this build does not know
  /// shows by its value.
  public func providerName(forKind kind: String) -> String {
    VaporConstants.Provider.isFolderOnADisk(kind)
      ? localized("provider_filesystem") : VaporConstants.Provider.displayName(forKind: kind)
  }

  /// What a click on the cloud folder of a profile does, for a folder that
  /// is not on a disk.
  public func openInBrowserHint(forKind kind: String) -> String {
    localized("place_open_in_format", providerName(forKind: kind))
  }

  /// What the app calls the folder that is not on this Mac.
  public func placeName(forKind kind: String) -> String {
    localized("place_cloud", forKind: kind)
  }
}
