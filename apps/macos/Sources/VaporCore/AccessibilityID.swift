/// Accessibility identifiers of the app's controls and status texts.
///
/// An identifier is the stable name of one control. Assistive tools and
/// the tests that drive the installed app find a control by it, so it
/// must not change with the copy or with the language. A control that
/// more than one window shows keeps one identifier; a reader narrows
/// the search to the window.
public enum AccessibilityID {
  /// The scene identifier of the main window. macOS reports it as the
  /// window's accessibility identifier.
  public static let mainWindow = "main-window"

  /// The items of the menu of the menu bar item.
  public enum MenuItem: String, CaseIterable, Sendable {
    case status = "menu.status"
    /// What the state needs from the user, with a title for each.
    case stateAction = "menu.state-action"
    /// What else waits for the user, with a title for each.
    case notice = "menu.notice"
    case pause = "menu.pause"
    case resume = "menu.resume"
    case syncNow = "menu.sync-now"
    case openVapor = "menu.open-vapor"
    case settings = "menu.settings"
    case startAtLogin = "menu.start-at-login"
    case quit = "menu.quit"
  }

  public enum Sidebar {
    public static let overview = "sidebar.overview"
    public static let activity = "sidebar.activity"
    public static let decisions = "sidebar.decisions"
    public static let trash = "sidebar.trash"
    public static let diagnostics = "sidebar.diagnostics"
    public static let profileSwitcher = "sidebar.profile-switcher"

    /// The item of one profile in the menu of the switcher.
    public static func profile(_ id: String) -> String { "sidebar.profile.\(id)" }
  }

  public enum Overview {
    public static let status = "overview.status"
    public static let statusDetail = "overview.status-detail"
    public static let syncDetail = "overview.sync-detail"
    public static let syncNow = "overview.sync-now"
    public static let scanWaiting = "overview.scan-waiting"
    public static let otherVolume = "overview.other-volume"
    public static let stillWritten = "overview.still-written"
    public static let autoLaunch = "overview.auto-launch"
    public static let runtimeDirectory = "overview.runtime-directory"
    public static let configurationIssue = "overview.configuration-issue"
    public static let noProfile = "overview.no-profile"

    // Each part of the row of a profile carries the id of its profile.
    public static func profile(_ id: String) -> String { "overview.profile.\(id)" }
    public static func profileName(_ id: String) -> String { "overview.profile-name.\(id)" }
    public static func profileProvider(_ id: String) -> String { "overview.profile-provider.\(id)" }
    public static func profileLocalFolder(_ id: String) -> String {
      "overview.profile-local-folder.\(id)"
    }
    public static func profileCloudFolder(_ id: String) -> String {
      "overview.profile-cloud-folder.\(id)"
    }
    public static func profileState(_ id: String) -> String { "overview.profile-state.\(id)" }
    public static func profileReason(_ id: String) -> String { "overview.profile-reason.\(id)" }
    public static func profilePause(_ id: String) -> String { "overview.profile-pause.\(id)" }
  }

  public enum Activity {
    /// What the pane says when it has no event to show.
    public static let message = "activity.message"
    public static let messageDetail = "activity.message-detail"
    /// Each event has these three, so the first match is the newest.
    public static let eventKind = "activity.event-kind"
    public static let eventTime = "activity.event-time"
    public static let eventMessage = "activity.event-message"
    /// A run of synced files: the label of its row, with the count and
    /// the side as its label and the open state as its value. The
    /// disclosure triangle of the row opens and closes it.
    public static let fileRun = "activity.file-run"
    /// The row of one synced file also has a time and a message.
    public static let fileName = "activity.file-name"
    public static let fileSize = "activity.file-size"
    /// How many older events and synced files the daemon no longer lists.
    public static let olderEvents = "activity.older-events"
    public static let olderFiles = "activity.older-files"
    /// Why the list is not a new one, and when it was read.
    public static let outdated = "activity.outdated"
    public static let lastRead = "activity.last-read"
  }

  /// The parts of one question carry its number, which is unique in a
  /// profile, and the pane shows one profile.
  public enum Decisions {
    /// What the pane says when it has no question to show.
    public static let message = "decisions.message"
    public static let tryAgain = "decisions.try-again"
    public static let confirmAnswer = "decisions.confirm-answer"
    public static let cancelAnswer = "decisions.cancel-answer"

    public static func question(_ number: Int64) -> String { "decisions.question.\(number)" }
    public static func option(_ key: String, of number: Int64) -> String {
      "decisions.option.\(number).\(key)"
    }
    public static func reveal(_ number: Int64) -> String { "decisions.reveal.\(number)" }
    public static func answering(_ number: Int64) -> String { "decisions.answering.\(number)" }
  }

  /// The parts of a row carry the entry of its item, which is unique in
  /// a profile, and the pane shows one profile.
  public enum Trash {
    /// What the pane says when it has no item to show, and why.
    public static let message = "trash.message"
    public static let messageDetail = "trash.message-detail"
    public static let tryAgain = "trash.try-again"
    public static let count = "trash.count"
    public static let empty = "trash.empty"
    public static let emptying = "trash.emptying"
    public static let restoredElsewhere = "trash.restored-elsewhere"
    /// Why no item of a `pull-only` profile has a Restore.
    public static let pullOnly = "trash.pull-only"
    public static let notRestored = "trash.not-restored"
    /// The trash of this device, or the one of the cloud folder, could
    /// not be read.
    public static let unreadDevice = "trash.unread.device"
    public static let unreadCloud = "trash.unread.cloud"
    /// The CLI could not tell every place of the trash.
    public static let unreadPart = "trash.unread.part"
    public static let confirmEmpty = "trash.confirm-empty"
    public static let cancelEmpty = "trash.cancel-empty"

    public static func name(_ entry: String) -> String { "trash.name.\(entry)" }
    public static func path(_ entry: String) -> String { "trash.path.\(entry)" }
    public static func facts(_ entry: String) -> String { "trash.facts.\(entry)" }
    public static func restore(_ entry: String) -> String { "trash.restore.\(entry)" }
  }

  public enum Diagnostics {
    public static let status = "diagnostics.status"
    public static let statusDetail = "diagnostics.status-detail"
    public static let autoLaunch = "diagnostics.auto-launch"
    public static let provider = "diagnostics.provider"
    public static let version = "diagnostics.version"
    public static let build = "diagnostics.build"
    public static let runtimeDirectory = "diagnostics.runtime-directory"
    public static let restart = "diagnostics.restart"
  }

  public enum Settings {
    public static let autoLaunch = "settings.auto-launch"
    public static let useGitignore = "settings.use-gitignore"
    public static let useVaporignore = "settings.use-vaporignore"
    public static let preIgnoreRules = "settings.pre-ignore-rules"
    public static let postIgnoreRules = "settings.post-ignore-rules"
    public static let saveIgnoreRules = "settings.save-ignore-rules"
    public static let language = "settings.language"
    public static let uninstall = "settings.uninstall"
    /// What the section says while the command runs.
    public static let uninstalling = "settings.uninstalling"
    /// The alert that asks: its box for the trash and its two buttons.
    public static let uninstallEmptyTrash = "settings.uninstall.empty-trash"
    public static let uninstallConfirm = "settings.uninstall.confirm"
    public static let uninstallCancel = "settings.uninstall.cancel"
    /// The alert that says why nothing changed.
    public static let uninstallRefusedOK = "settings.uninstall.refused-ok"
    /// The alert after a removal that stopped, and its one button.
    public static let uninstallQuit = "settings.uninstall.quit"
  }

  /// Notices that the Overview, Diagnostics, and Settings share.
  public enum Notice {
    public static let restartRequired = "notice.restart-required"
    public static let restart = "notice.restart"
    public static let signIn = "notice.sign-in"
    public static let signInButton = "notice.sign-in-button"
    public static let signInProgress = "notice.sign-in-progress"
    /// Holds the three above for one profile, because more than one can
    /// wait for a sign-in.
    public static func signInProfile(_ profileId: String) -> String {
      "notice.sign-in-profile.\(profileId)"
    }
    public static let decisions = "notice.decisions"
    public static let showDecisions = "notice.show-decisions"
    public static let startAtLoginOff = "notice.start-at-login-off"
    public static let loginItemApproval = "notice.login-item-approval"
    public static let openLoginItemSettings = "notice.open-login-item-settings"
    public static let actionFailure = "notice.action-failure"
  }
}
