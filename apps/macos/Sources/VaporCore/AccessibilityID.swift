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
  /// The same for the setup window.
  public static let setupWindow = "setup-window"
  /// The page that the main window shows, without the sidebar.
  public static let page = "page"
  /// The title at the head of that page.
  public static let pageTitle = "page.title"

  /// The window that the menu bar item opens.
  public static let menuWindow = "menu"

  /// Why the last click in that window did not work, and what waits for
  /// the user next to the state.
  public static let menuFailure = "menu.failure"
  public static let menuNoticeText = "menu.notice-text"
  /// What waits next to a sync that goes on.
  public static let menuWaiting = "menu.waiting"

  /// The orb of one profile in that window.
  public static func menuProfile(_ id: String) -> String { "menu.profile.\(id)" }

  /// The controls of that window.
  public enum MenuItem: String, CaseIterable, Sendable {
    case status = "menu.status"
    /// What the state needs from the user, with a title for each.
    case stateAction = "menu.state-action"
    /// What else waits for the user, with a title for each.
    case notice = "menu.notice"
    case pause = "menu.pause"
    case resume = "menu.resume"
    case openVapor = "menu.open-vapor"
    case quit = "menu.quit"
  }

  public enum Sidebar {
    /// Home.
    public static let overview = "sidebar.overview"
    /// Review, which shows only while a question waits.
    public static let decisions = "sidebar.decisions"
    public static let activity = "sidebar.activity"
    public static let analytics = "sidebar.analytics"
    /// Trash.
    public static let trash = "sidebar.trash"
    public static let settings = "sidebar.settings"
    /// Hides the sidebar and shows it again.
    public static let toggle = "sidebar.toggle"
    /// The profile at the bottom, which opens the list of all of them.
    public static let profileSwitcher = "sidebar.profile-switcher"
    /// The last row of that list.
    public static let addProfile = "sidebar.add-profile"

    /// The row of one profile in that list.
    public static func profile(_ id: String) -> String { "sidebar.profile.\(id)" }
  }

  /// Home.
  public enum Overview {
    /// The headline, and the sentence under it.
    public static let status = "overview.status"
    public static let statusDetail = "overview.status-detail"
    /// The one button of the headline, with a title for each state. The
    /// one of a sign-in is `Notice.signInButton`.
    public static let action = "overview.action"
    /// The bar under the numbers of a sync, and the line with what waits
    /// next to it. Its button is `action`.
    public static let progress = "overview.progress"
    public static let waiting = "overview.waiting"
    public static let syncNow = "overview.sync-now"
    /// Pause and Resume of the profile that Home shows.
    public static let pause = "overview.pause"
    public static let resume = "overview.resume"
    public static let otherVolume = "overview.other-volume"
    public static let stillWritten = "overview.still-written"
    public static let configurationIssueReason = "overview.configuration-issue-reason"
    /// The same in Settings.
    public static let configurationIssue = "overview.configuration-issue"
    /// The tile with the files of today. It opens Analytics.
    public static let today = "overview.today"
    public static let recentFile = "overview.recent-file"
    /// What stands there while there is none.
    public static let noFiles = "overview.no-files"
    public static let openFolder = "overview.open-folder"
    public static let showActivity = "overview.show-activity"

    // The two folders of a profile carry its id.
    public static func profile(_ id: String) -> String { "overview.profile.\(id)" }
    public static func profileName(_ id: String) -> String { "overview.profile-name.\(id)" }
    public static func profileLocalFolder(_ id: String) -> String {
      "overview.profile-local-folder.\(id)"
    }
    public static func profileCloudFolder(_ id: String) -> String {
      "overview.profile-cloud-folder.\(id)"
    }
  }

  /// Analytics.
  public enum Analytics {
    public static let pane = "analytics.pane"
    /// The answer in the largest letters, and the sentence under it.
    public static let title = "analytics.title"
    public static let detail = "analytics.detail"
    /// What the first tile offers when something is wrong.
    public static let action = "analytics.action"
    /// Each hour or day of the first tile.
    public static let day = "analytics.day"
    /// The value of a chart under the pointer.
    public static let card = "analytics.card"
    /// The line that says that the numbers are old.
    public static let notRunning = "analytics.not-running"
    public static let export = "analytics.export"
    public static let copy = "analytics.copy"
    public static let save = "analytics.save"

    public static func range(_ range: String) -> String { "analytics.range.\(range)" }
    public static func tile(_ question: String) -> String { "analytics.tile.\(question)" }
  }

  public enum Activity {
    /// The choice between the files and everything.
    public static let filter = "activity.filter"
    /// What the pane says when it has no event to show.
    public static let message = "activity.message"
    public static let messageDetail = "activity.message-detail"
    /// Each event has these three, so the first match is the newest.
    public static let eventKind = "activity.event-kind"
    public static let eventTime = "activity.event-time"
    public static let eventMessage = "activity.event-message"
    /// A run of synced files: a button that opens and closes it, with the
    /// count and the side as its label and the open state as its value.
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

    /// What the app calls the question, and the whole text of the daemon.
    public static func title(_ number: Int64) -> String { "decisions.title.\(number)" }
    public static func question(_ number: Int64) -> String { "decisions.question.\(number)" }
    /// The button that keeps the selected version or side.
    public static func keep(_ number: Int64) -> String { "decisions.keep.\(number)" }
    /// The text of a question over a window.
    public static let sheetText = "question.text"
    /// The version of a file that an answer keeps, which opens in Quick
    /// Look.
    public static func version(_ key: String, of number: Int64) -> String {
      "decisions.version.\(number).\(key)"
    }
    /// When it was changed, and its size.
    public static func versionFacts(_ key: String, of number: Int64) -> String {
      "decisions.version-facts.\(number).\(key)"
    }
    public static func profileSettings(_ number: Int64) -> String {
      "decisions.profile-settings.\(number)"
    }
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
    public static func facts(_ entry: String) -> String { "trash.facts.\(entry)" }
    public static func restore(_ entry: String) -> String { "trash.restore.\(entry)" }
    public static func open(_ entry: String) -> String { "trash.open.\(entry)" }
    public static func show(_ entry: String) -> String { "trash.show.\(entry)" }
    public static func cancelOpen(_ entry: String) -> String { "trash.cancel-open.\(entry)" }

    /// The sheet with the preview of a file, and its buttons.
    public static let preview = "trash.preview"
    public static let previewOpen = "trash.preview.open"
    public static let previewShow = "trash.preview.show"
    public static let previewRestore = "trash.preview.restore"
    public static let previewCancelOpen = "trash.preview.cancel-open"
    public static let previewClose = "trash.preview.close"
  }

  /// The setup window. Each screen has one decision.
  public enum Setup {
    /// The heading and the sentence of the screen.
    public static let title = "setup.title"
    public static let message = "setup.message"
    public static let cancel = "setup.cancel"
    public static let back = "setup.back"
    /// Continue, and on the last screen Start, Add Profile, or Change
    /// Provider.
    public static let goOn = "setup.continue"
    /// Why the last command of the screen did not work.
    public static let failure = "setup.failure"
    public static let name = "setup.name"
    public static func provider(_ id: String) -> String { "setup.provider.\(id)" }
    public static let signIn = "setup.sign-in"
    /// What the sign-in is: waits, signed in as, refused.
    public static let signInState = "setup.sign-in-state"
    public static let localPath = "setup.local-path"
    public static let chooseLocal = "setup.choose-local"
    public static let localResult = "setup.local-result"
    public static let checkLocalAgain = "setup.check-local-again"
    public static let cloudPath = "setup.cloud-path"
    /// The folder panel, for a cloud folder on this Mac.
    public static let chooseCloud = "setup.choose-cloud"
    public static let cloudResult = "setup.cloud-result"
    public static let checkCloudAgain = "setup.check-cloud-again"
    public static let advanced = "setup.advanced"
    public static func mode(_ mode: String) -> String { "setup.mode.\(mode)" }
    public static let summaryLocal = "setup.summary-local"
    public static let summaryCloud = "setup.summary-cloud"
    public static let summaryAccount = "setup.summary-account"
    public static let summaryMode = "setup.summary-mode"
    /// The change of a provider: the cloud folder before it, and what
    /// happens.
    public static let summaryBefore = "setup.summary-before"
    public static let changeEffect = "setup.change-effect"
    public static let startAtLogin = "setup.start-at-login"
    public static let language = "setup.language"
    public static let notifications = "setup.notifications"
    /// The sheet of a one-way mode after Start, and what the screen
    /// offers after its Cancel.
    public static let oneWayEnable = "setup.one-way-enable"
    /// "Enable …" after a Cancel of the warning, which shows it again.
    public static let oneWayEnableAgain = "setup.one-way-enable-again"
    public static let oneWayCancel = "setup.one-way-cancel"
    public static let useTwoWay = "setup.use-two-way"
    public static let done = "setup.done"
  }

  /// The folder browser of a cloud, in the setup and in Settings.
  public enum CloudFolders {
    public static let path = "folders.path"
    public static let up = "folders.up"
    public static let useThisFolder = "folders.use-this-folder"
    public static let newFolder = "folders.new-folder"
    public static let newFolderName = "folders.new-folder-name"
    public static let newFolderAdd = "folders.new-folder-add"
    public static let newFolderCancel = "folders.new-folder-cancel"
    /// What shows in place of the list: it is read, no route, gone.
    public static let message = "folders.message"
    public static let tryAgain = "folders.try-again"
    public static let signInAgain = "folders.sign-in-again"
    public static let truncated = "folders.truncated"
    /// A row carries the name of its folder, which is unique in a level
    /// but for the folders that share it.
    public static func folder(_ name: String) -> String { "folders.folder.\(name)" }
    public static func folderNote(_ name: String) -> String { "folders.folder-note.\(name)" }
  }

  /// The page Help of Settings, and what the page Ignored lists.
  public enum Diagnostics {
    /// The headline, and the reason in the words of the daemon.
    public static let status = "diagnostics.status"
    public static let statusDetail = "diagnostics.status-detail"
    public static let version = "diagnostics.version"
    public static let build = "diagnostics.build"
    public static let runtimeDirectory = "diagnostics.runtime-directory"
    public static let restart = "diagnostics.restart"

    // The files that cannot sync.
    public static let cannotSyncCount = "diagnostics.cannot-sync-count"
    public static let cannotSyncNone = "diagnostics.cannot-sync-none"
    /// Why the whole profile does not sync, or not in full.
    public static let cannotSyncProfileHold = "diagnostics.cannot-sync-profile-hold"
    /// The title of what waits until Vapor can read its ignore rules.
    public static let cannotSyncHeld = "diagnostics.cannot-sync-held"
    public static let cannotSyncReading = "diagnostics.cannot-sync-reading"
    public static let cannotSyncUnreadable = "diagnostics.cannot-sync-unreadable"
    public static let cannotSyncCut = "diagnostics.cannot-sync-cut"
    public static let stoppedNote = "diagnostics.stopped-note"
    public static let tryAgainNow = "diagnostics.try-again-now"
    /// The row of one file, by the id of its work.
    public static func cannotSyncFile(_ id: Int64) -> String { "diagnostics.cannot-sync.\(id)" }
    public static func cannotSyncReason(_ id: Int64) -> String {
      "diagnostics.cannot-sync-reason.\(id)"
    }
    public static func cannotSyncWhen(_ id: Int64) -> String {
      "diagnostics.cannot-sync-when.\(id)"
    }
    public static func showInFinder(_ id: Int64) -> String { "diagnostics.show-in-finder.\(id)" }

    // The pace and the limits.
    public static let pace = "diagnostics.pace"
    public static let paceReason = "diagnostics.pace-reason"
    public static let processor = "diagnostics.processor"
    public static let memory = "diagnostics.memory"
    public static let network = "diagnostics.network"
    public static let uploadLink = "diagnostics.upload-link"
    public static let downloadLink = "diagnostics.download-link"
    public static let idleBoost = "diagnostics.idle-boost"
    public static let idleBoostReason = "diagnostics.idle-boost-reason"
    public static let limitsScope = "diagnostics.limits-scope"
    public static let waiting = "diagnostics.waiting"
    public static let failed = "diagnostics.failed"
    public static let openQuestions = "diagnostics.open-questions"
    public static let showQuestions = "diagnostics.show-questions"
    public static let stillWritten = "diagnostics.still-written"
    public static let noAnswer = "diagnostics.no-answer"

    // The work in progress.
    public static func workFilter(_ filter: String) -> String {
      "diagnostics.work-filter.\(filter)"
    }
    public static let workSearch = "diagnostics.work-search"
    public static let workNone = "diagnostics.work-none"
    public static let workNoAnswer = "diagnostics.work-no-answer"
    public static let workReading = "diagnostics.work-reading"
    public static let workUnreadable = "diagnostics.work-unreadable"
    public static let workCut = "diagnostics.work-cut"
    public static let workDetailPath = "diagnostics.work-detail-path"
    public static let workDetailReason = "diagnostics.work-detail-reason"
    public static let workDetailError = "diagnostics.work-detail-error"
    public static let droppedEvents = "diagnostics.dropped-events"
    public static let skippedEchoes = "diagnostics.skipped-echoes"
    /// The file of one item of work, by its id.
    public static func workFile(_ id: Int64) -> String { "diagnostics.work-file.\(id)" }

    // The ignored paths.
    public static let ignoredCount = "diagnostics.ignored-count"
    public static let ignoredNone = "diagnostics.ignored-none"
    public static let ignoredReading = "diagnostics.ignored-reading"
    public static let ignoredUnreadable = "diagnostics.ignored-unreadable"
    public static let ignoredCut = "diagnostics.ignored-cut"
    public static let ignoredMore = "diagnostics.ignored-more"
    public static let ignoredNoDaemon = "diagnostics.ignored-no-daemon"
    public static let ignoredNotListed = "diagnostics.ignored-not-listed"
    public static let ignoredRefresh = "diagnostics.ignored-refresh"
    /// The row of one path, by the path under the local folder.
    public static func ignoredPath(_ shownPath: String) -> String {
      "diagnostics.ignored.\(shownPath)"
    }
    public static func ignoredCause(_ shownPath: String) -> String {
      "diagnostics.ignored-cause.\(shownPath)"
    }
    public static let unreadRulesMore = "diagnostics.unread-rules-more"
    /// An ignore file that cannot be read, or a folder that cannot be
    /// listed, by its path under the local folder. One folder can hold two
    /// such files.
    public static func unreadRules(_ shownPath: String) -> String {
      "diagnostics.unread-rules.\(shownPath)"
    }
    public static func unreadRulesHelp(_ shownPath: String) -> String {
      "diagnostics.unread-rules-help.\(shownPath)"
    }
    public static func unreadRulesCause(_ shownPath: String) -> String {
      "diagnostics.unread-rules-cause.\(shownPath)"
    }
  }

  public enum Settings {
    public static let autoLaunch = "settings.auto-launch"
    public static let useGitignore = "settings.use-gitignore"
    public static let useVaporignore = "settings.use-vaporignore"
    public static let preIgnoreRules = "settings.pre-ignore-rules"
    public static let postIgnoreRules = "settings.post-ignore-rules"
    public static let saveIgnoreRules = "settings.save-ignore-rules"
    public static let language = "settings.language"
    public static let appearance = "settings.appearance"
    /// The orb of the profile, which opens the list of all of them.
    public static let profileOrb = "settings.profile-orb"
    public static func orb(_ name: String) -> String { "settings.orb.\(name)" }
    public static let uninstall = "settings.uninstall"
    /// What the section says while the command runs.
    public static let uninstalling = "settings.uninstalling"
    /// The sheet that asks: its switch for the trash and its two buttons.
    public static let uninstallEmptyTrash = "settings.uninstall.empty-trash"
    public static let uninstallConfirm = "settings.uninstall.confirm"
    public static let uninstallCancel = "settings.uninstall.cancel"
    /// The sheet that says why nothing changed.
    public static let uninstallRefusedOK = "settings.uninstall.refused-ok"
    /// The sheet after a removal that stopped, and its one button.
    public static let uninstallQuit = "settings.uninstall.quit"

    /// The way from one of the pages back to the first one, and from an
    /// answer back to Analytics.
    public static let back = "settings.back"
    /// The rows of the first page that open another one. A profile has
    /// `profileRow`.
    public static let performancePage = "settings.page.performance"
    public static let ignoredPage = "settings.page.ignored"
    public static let trashPage = "settings.page.trash"
    public static let helpPage = "settings.page.help"

    /// The slider of a limit of `resourceLimits`, by its key.
    public static func limit(_ key: String) -> String { "settings.limit.\(key)" }
    public static let concurrentTransfers = "settings.limit.concurrent-transfers"
    public static let concurrentTransfersDetail = "settings.limit.concurrent-transfers.detail"
    public static let idleBoost = "settings.idle-boost"

    public static let trashEnabled = "settings.trash.enabled"
    public static let retentionDays = "settings.trash.retention-days"
    public static let retentionDaysStepper = "settings.trash.retention-days.stepper"
    public static let useSystemTrash = "settings.trash.use-system"
    public static let trashOff = "settings.trash.off"

    public static let setUp = "settings.set-up"
    public static let addProfile = "settings.profiles.add"
    public static func profileRow(_ profileId: String) -> String {
      "settings.profiles.row.\(profileId)"
    }
    public static func removalRow(_ profileId: String) -> String {
      "settings.profiles.removal.\(profileId)"
    }
    public static func retryRemoval(_ profileId: String) -> String {
      "settings.profiles.removal.\(profileId).retry"
    }
    public static func removalIDTaken(_ profileId: String) -> String {
      removalRow(profileId) + ".id-taken"
    }
    public static let noProfile = "settings.profiles.none"
    public static let profileName = "settings.profile.name"
    public static let profileEnabled = "settings.profile.enabled"
    public static let profileDisabled = "settings.profile.disabled"
    public static let provider = "settings.profile.provider"
    public static let changeProvider = "settings.profile.provider.change"
    /// The setup that changes the provider is open.
    public static let providerChanges = "settings.profile.provider.changes"
    public static let account = "settings.profile.account"
    public static let signIn = "settings.profile.sign-in"
    public static let signInProgress = "settings.profile.sign-in-progress"
    public static let signOut = "settings.profile.sign-out"
    public static let localFolder = "settings.profile.local-folder"
    public static let showLocalFolder = "settings.profile.local-folder.show"
    public static let changeLocalFolder = "settings.profile.local-folder.change"
    public static let cloudFolder = "settings.profile.cloud-folder"
    public static let changeCloudFolder = "settings.profile.cloud-folder.change"
    /// The sheet with the folders of a cloud that is not on this device.
    public static let cloudFolders = "settings.profile.cloud-folders"
    public static let cancelCloudFolders = "settings.profile.cloud-folders.cancel"
    public static let mode = "settings.profile.mode"
    public static let modeWaits = "settings.profile.mode-waits"
    public static let enableMode = "settings.profile.enable-mode"
    public static let useTwoWay = "settings.profile.use-two-way"
    public static let mirrorOverwritten = "settings.profile.mirror-overwritten"
    public static let mirrorRemoved = "settings.profile.mirror-removed"
    public static let removeProfile = "settings.profile.remove"
    /// The two buttons of what the page asks: a one-way mode, a sign-out,
    /// a folder, a removal. A folder that cannot change has OK alone,
    /// with the identifier of Cancel.
    public static let confirmQuestion = "settings.profile.confirm"
    public static let cancelQuestion = "settings.profile.cancel"
    public static let removed = "settings.profile.removed"
    /// A trash folder of a removed profile, by its place in the list,
    /// and its button.
    public static func removedTrash(_ index: Int) -> String {
      "settings.profile.removed.trash.\(index)"
    }
    public static func showRemovedTrash(_ index: Int) -> String {
      "settings.profile.removed.trash.\(index).show"
    }
  }

  /// Notices that Home and Settings share.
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
    public static let startAtLoginOff = "notice.start-at-login-off"
    public static let loginItemApproval = "notice.login-item-approval"
    public static let openLoginItemSettings = "notice.open-login-item-settings"
    public static let actionFailure = "notice.action-failure"
  }
}
