import Combine
import Foundation
import VaporCore

@MainActor
public final class AppShellViewModel: ObservableObject {
  /// Views read the state, and only this module writes it. Each group of
  /// actions has an extension in a file of its own, which is why the
  /// parts below are not private.
  @Published public internal(set) var state: AppShellState = .initial
  /// The profiles of the install, and the one that the window shows.
  @Published public internal(set) var profileSelection: ProfileSelection
  @Published var activity = ActivityPane()
  /// The syncs that the user asked for by hand, by the profile of each and
  /// `nil` for all of them, until the daemon ended the scan.
  @Published var askedSyncs: [SyncProfile.ID?: AskedSync] = [:]
  /// Activity also lists what Vapor notes about itself: its
  /// state, its pace, and its scans.
  @Published public var activityShowsEverything = false
  /// Review, and the count next to its item.
  @Published public internal(set) var decisions = DecisionsPane()
  /// The statistics, for Analytics and for Home.
  @Published var statistics = StatisticsPane()
  /// The time that Analytics is about.
  @Published public internal(set) var statsRange = StatsRange.week
  /// The answer that is open over the page of Analytics, if one is.
  @Published public var openAnswer: StatsSummary.Question?
  /// Trash.
  @Published public internal(set) var trash = TrashPane()
  /// "Uninstall Vapor…" in Settings.
  @Published public internal(set) var uninstallFlow = UninstallFlow.idle {
    didSet { goOnWithUpdate() }
  }
  /// The pages Help and Ignored.
  @Published var diagnostics = DiagnosticsPane()
  /// What ends the walk of the ignored paths that runs.
  var ignoredWalk: VaporCLICancellation?
  /// The setup window, while it is open.
  @Published public internal(set) var setup: SetupModel? {
    didSet { goOnWithUpdate() }
  }
  /// The profiles in Settings.
  @Published public internal(set) var profilesPane = ProfilesPane()
  /// The `trash` group of `vapor.json`, for Settings.
  @Published public internal(set) var trashSettings: TrashSettings
  /// The limits, for Settings.
  @Published public internal(set) var limitSettings: LimitSettings
  let daemonLifecycleManager: DaemonLifecycleManager
  let configurationStore: VaporConfigurationStore
  let localizationStore: VaporLocalizationStore
  let memoryStore: AppMemoryStore
  /// The questions since the start of the app, each by its text. The daemon
  /// puts the text into the row of Activity, and the app has shorter words.
  @Published var askedQuestions: [String: OpenQuestion] = [:]
  /// The ones that still wait.
  var waitingQuestions: Set<OpenQuestion.ID> = []
  /// What the app remembers between two starts. It is saved whole.
  @Published var memory: AppMemory
  /// The picture of each account that this app asked for, or `nil` for one that
  /// has none. It says more than the list of the profiles, which is as old as
  /// `vapor.json`.
  @Published var accountPictures: [SyncProfile.ID: String?] = [:]
  /// The read of each picture that is on its way.
  var pictureReads: [SyncProfile.ID: UUID] = [:]
  /// The profiles that asked for a sign-in at the last answer of the daemon.
  var asksForSignIn: Set<SyncProfile.ID> = []
  /// The notifications of macOS. The app sets it; with none, the app
  /// notifies nothing.
  public var notifier: (any UserNotifying)?
  var hasAskedToNotify = false
  /// The user allowed notifications a moment ago, and macOS shows no
  /// banner yet.
  var waitsAfterTheGrant = false
  /// The change of a form that waits (`ProfileState.turnsAt`) has its read.
  var waitsForTheNextForm = false
  /// The time, and how something waits. Tests set both.
  var clock: () -> Date = Date.init
  var delay: (TimeInterval, @escaping @MainActor () -> Void) -> Void = {
    seconds, action in
    Task { @MainActor in
      try? await Task.sleep(for: .seconds(seconds))
      action()
    }
  }
  var configuration: VaporConfiguration
  /// The rules that the text in each editor of ignore rules began from.
  var preIgnoreRulesBase: [String] = []
  var postIgnoreRulesBase: [String] = []
  var localization: VaporLocalizedCatalog
  let logger = StructuredLogger(component: "app-shell")
  let lifecycleQueue = DispatchQueue(label: "sh.arn.vapor.lifecycle", qos: .utility)
  /// A browser sign-in waits on the user for minutes, so it holds
  /// neither the lifecycle queue nor the sign-in of another profile.
  let signInQueue = DispatchQueue(
    label: "sh.arn.vapor.sign-in", qos: .userInitiated, attributes: .concurrent)
  /// The profiles whose page in the browser is on its way.
  var pagesOnTheirWay: Set<SyncProfile.ID> = []

  /// What ends the sign-in that waits, by the id of its profile.
  var signInCancellations: [String: VaporCLICancellation] = [:] {
    didSet { goOnWithUpdate() }
  }
  var runtimeController: (any AppRuntimeControlling)?
  var lifecycleCoordinator: AppLifecycleCoordinator?
  /// Starts the installed app after an update. The app sets it; with
  /// none, the app never starts itself again.
  var installedAppStarter: (any InstalledAppStarting)?
  /// Whether the bundle of the app holds another build, whole.
  var bundleIsReplaced: (@Sendable () -> Bool)?
  /// An update is installed, and somebody uses this app.
  var updateWaits = false
  /// The installed build is on its way, and this process ends.
  var startsInstalledApp = false
  /// The user quits Vapor, so no update starts it again.
  var isQuitting = false
  /// Puts the main window on the screen. The app sets it, because only
  /// SwiftUI opens the window of a scene.
  public var presentMainWindow: () -> Void = {}
  /// The same for the setup window, and the way to close it.
  public var presentSetup: () -> Void = {}
  public var dismissSetup: () -> Void = {}
  /// Opens a page of another app.
  public var openPage: (URL) -> Void = { _ in }
  /// The sidebar items of this build, by their accessibility
  /// identifiers. The app sets them, because the panes are its views.
  public var panes: [String] = []
  /// The sidebar item that the main window shows, the first one when
  /// `nil`.
  @Published public var selectedPane: String?
  /// The page of Settings that is open over the first one, if one is.
  @Published public var settingsPath: [SettingsPage] = []
  @Published public var sidebarIsHidden = false
  /// The profile that the window of the menu bar item shows. `nil` with one
  /// profile, whose state is the one of the install.
  @Published public internal(set) var menuProfileID: SyncProfile.ID?
  /// The daemon answered, or the app knows why it does not. Before that the
  /// window of the menu bar item has nothing to show.
  @Published var knowsTheState = false
  public internal(set) var isMainWindowOpen = false
  /// The user opened the main window in Vapor, and it does not show yet.
  var userOpensMainWindow = false
  var hasScheduledBootstrap = false
  /// The first read of this start looked whether the setup opens by
  /// itself.
  var hasLookedForFirstStart = false
  /// The start of the app registered nothing because no profile existed.
  /// The read that finds the first one starts the daemon.
  var bootstrapFoundNoProfile = false
  /// The start of the app could not start the daemon because of
  /// `vapor.json`, and none ran. The repair of the file does that start.
  var startWaitsForTheRepair = false {
    didSet {
      if oldValue, !startWaitsForTheRepair {
        goOnWithUpdate()
      }
    }
  }
  /// Changes of the start-at-login setting that have not ended.
  var autoLaunchChangesInProgress = 0
  /// The main queue keeps the readings in their order, so an older one
  /// never ends on the screen.
  lazy var healthMonitor = DaemonHealthMonitor(
    manager: daemonLifecycleManager,
    configurationURL: VaporPaths.configurationFileURL(
      vaporDirectoryURL: configurationStore.resolveVaporDirectoryURL()),
    onReading: { [weak self] reading, request in
      DispatchQueue.main.async { self?.take(reading, request: request) }
    },
    onFailure: { [weak self] error, isFollowedUp in
      DispatchQueue.main.async {
        self?.applyFailedReading(error, isFollowedUp: isFollowedUp)
      }
    }
  )

  public convenience init() {
    let configurationStore = VaporConfigurationStore()
    let configurationLoadResult = configurationStore.loadResult()
    let configuration = configurationLoadResult.configuration
    let localizationStore = VaporLocalizationStore()
    self.init(
      daemonLifecycleManager: AppShellViewModel.makeDefaultLifecycleManager(),
      configurationStore: configurationStore,
      localizationStore: localizationStore,
      configuration: configuration,
      configurationLoadIssue: configurationLoadResult.issue
    )
  }

  init(
    daemonLifecycleManager: DaemonLifecycleManager,
    configurationStore: VaporConfigurationStore = VaporConfigurationStore(),
    localizationStore: VaporLocalizationStore = VaporLocalizationStore(),
    configuration: VaporConfiguration? = nil,
    configurationLoadIssue: VaporConfigurationLoadIssue? = nil
  ) {
    let configurationLoadResult = configuration == nil ? configurationStore.loadResult() : nil
    let resolvedConfiguration = configuration ?? configurationLoadResult!.configuration
    let resolvedConfigurationLoadIssue = configurationLoadIssue ?? configurationLoadResult?.issue

    self.daemonLifecycleManager = daemonLifecycleManager
    self.configurationStore = configurationStore
    self.localizationStore = localizationStore
    self.memoryStore = AppMemoryStore(
      vaporDirectoryURL: configurationStore.resolveVaporDirectoryURL())
    let memory = memoryStore.load()
    self.memory = memory
    self.profileSelection = ProfileSelection(lastChosenID: memory.selectedProfile)
    self.configuration = resolvedConfiguration
    self.localization = localizationStore.resolve(languageCode: resolvedConfiguration.language)
    self.trashSettings = TrashSettings(
      group: resolvedConfiguration.additionalKeys[VaporConstants.ConfigKeys.trash])
    self.limitSettings = LimitSettings(file: resolvedConfiguration.additionalKeys)

    // Startup reads must stay in-process (config file only): a read of
    // the daemon spawns the `vapor` CLI, so the state stays `Checking`
    // until the read after the bootstrap reports back.
    showConfiguration()
    // What the file names, until the daemon says which provider it runs.
    state.providerName = VaporConstants.Provider.displayName(
      forKind: self.configuration.providerKind)
    state.vaporDirectoryPath = self.configurationStore.resolveVaporDirectoryURL().path
    show(resolvedConfigurationLoadIssue)

    if let resolvedConfigurationLoadIssue {
      logger.error(
        "Preserved unreadable vapor configuration on startup",
        metadata: [
          "config_path": resolvedConfigurationLoadIssue.configPath,
          "error": resolvedConfigurationLoadIssue.reason,
        ]
      )
    }

    logger.debug(
      "Initialized app shell state",
      metadata: [
        "auto_launch_enabled": String(state.autoLaunchEnabled),
        "use_gitignore": String(state.useGitignore),
        "use_vaporignore": String(state.useVaporignore),
        "language": state.language,
        "effective_language": state.effectiveLanguageCode,
        "version": VaporBuildInfo.version,
        "bundle_build": VaporBuildInfo.buildVersion,
        "git_commit": VaporBuildInfo.gitCommitShort ?? "unknown",
        "vapor_directory": state.vaporDirectoryPath,
      ]
    )
  }

  public var availableLanguageCodes: [String] {
    localization.availableLanguageCodes
  }

  /// The state of the install in the words of its headline, and with
  /// several profiles in different states, the profile that it comes from.
  public var statusLine: String {
    let title = headline.title
    return state.profileOfTheState.map { localized("status_line_format", title, $0.name) } ?? title
  }

  /// What assistive tools say for the menu bar item: the app, and the
  /// state in the first line of the menu. While Vapor waits for the user
  /// and that state does not say so, they say that it needs the user.
  public var menuBarItemTitle: String {
    let waits = state.menuBarFace == .needsYou && MenuBarFace(state.syncState) != .needsYou
    let label =
      waits
      ? localized(SyncSurfaceState.needsYou.labelLocalizationKey)
      : label(
        of: state.syncState, cause: state.cause, blockedFiles: state.blockedFiles,
        providerKind: state.worstProfile?.providerKind)
    return localized("menubar_item_title_format", localized("app_title"), label)
  }

  /// Why the install is in its state, in the words of the daemon or of
  /// the CLI, or what the state means when they give none. For the
  /// page Help and for a tooltip.
  public var statusReason: String {
    state.syncDetail?.asSubtitle ?? headline.detail ?? headline.title
  }

  /// What the page Help says under the state. A state that is well has a
  /// sentence of the app. In any other one the words of the daemon say what
  /// is wrong and what to do.
  public var helpDetail: String {
    // The place of the file and the reason, with a pause that is not saved.
    if let problem = state.pauseProblem {
      return problem.asSubtitle
    }
    if state.cause == .cloudIsAway, state.syncState != .filesCannotSync {
      return statusReason
    }
    if case .noRoom? = state.cause {
      return statusReason
    }
    // The title is about the sync then.
    if let waiting = waitingLine(of: state) {
      return [headline.detail, waiting.text].compactMap { $0 }.asParagraph()
    }
    return switch state.syncState {
    case .idle:
      localized("help_watching")
    case .syncing, .throttled, .suspended, .checking, .paused, .notSetUp,
      // Each file has its reason in the list.
      .filesCannotSync:
      headline.detail ?? localized(state.syncState.detailLocalizationKey)
    case .needsYou, .folderNotFound, .error, .stopped:
      statusReason
    }
  }

  /// The name of the state of one profile, for a row or a mark next to
  /// its name.
  public func stateLabel(of profile: ProfileState) -> String {
    label(
      of: profile.syncState, cause: profile.cause, blockedFiles: profile.blockedFiles,
      providerKind: profile.providerKind)
  }

  func label(
    of syncState: SyncSurfaceState, cause: StateCause? = nil, blockedFiles: UInt64?,
    providerKind: String? = nil
  ) -> String {
    if cause == .cloudIsAway, syncState != .filesCannotSync {
      return localized("headline_cloud_away", forKind: providerKind)
    }
    guard syncState == .filesCannotSync else {
      return localized(syncState.labelLocalizationKey)
    }
    return switch blockedFiles {
    case nil: localized("sync_state_files_cannot_sync_label_uncounted")
    case 1: localized("sync_state_files_cannot_sync_label_one")
    case let count?: localized(syncState.labelLocalizationKey, Int64(count))
    }
  }

  public var versionDisplay: String {
    VaporBuildInfo.displayVersion
  }

  public var buildVersionDisplay: String {
    VaporBuildInfo.buildVersion
  }

  public var hasPendingIgnoreRuleChanges: Bool {
    Self.ignoreRuleLists.contains(where: hasUnsavedRules)
  }

  /// For each number, size, time, and date that a view words itself.
  public var locale: Locale { localization.locale }

  public func localized(_ key: String) -> String {
    localization.text(key)
  }

  /// For a code of the core that a newer one can add to.
  public func has(_ key: String) -> Bool {
    localization.has(key)
  }

  /// The words of the daemon in it can bring a full stop along.
  public func localized(_ key: String, _ arguments: CVarArg...) -> String {
    localization.formatted(key, arguments).asSubtitle
  }

  /// A count alone, as a person reads it: "31,310" or "122k".
  public func count(_ count: some BinaryInteger) -> String {
    localization.count(Int64(clamping: count))
  }

  /// The tooltip of a text with a short count: the whole number. A text with
  /// a count that is not short needs none.
  public func exact(_ count: some BinaryInteger) -> String {
    localization.exact(Int64(clamping: count)) ?? ""
  }

  /// A text that names the cloud, for a profile of the provider `kind`:
  /// "the disk", "Google Drive", or "the cloud" with no profile.
  public func localized(
    _ key: String, forKind kind: String?, _ arguments: CVarArg...
  ) -> String {
    let place = CloudPlace(providerKind: kind)
    return arguments.isEmpty
      ? localization.text(key, about: place)
      : localization.formatted(key, about: place, arguments).asSubtitle
  }

  public func localized(_ sentence: CatalogSentence, forKind kind: String?) -> String {
    localization.formatted(
      sentence.key, about: CloudPlace(providerKind: kind), sentence.values.map { $0 as CVarArg })
  }

  public func localized(_ sentence: CatalogSentence) -> String {
    localization.formatted(sentence.key, sentence.values.map { $0 as CVarArg })
  }

  /// Builds the production lifecycle manager: a thin facade over the
  /// bundled `vapor` CLI. The Rust `core/lifecycle` layer behind
  /// the CLI owns the LaunchAgent definition (per
  /// `docs/operations/macos/launchagent-policy.md`), autolaunch
  /// persistence, and crash-loop policy: one implementation for every
  /// surface, so the CLI and the app can never clobber each other.
  private static func makeDefaultLifecycleManager() -> DaemonLifecycleManager {
    if ProcessInfo.processInfo.environment["XCTestConfigurationFilePath"] != nil {
      return .placeholder()
    }

    return DaemonLifecycleManager(
      launchAgentController: VaporCLIServiceController(
        cliExecutableURL: bundledCLIExecutableURL()
      ),
      loginItemController: makeOptionalLoginItemController()
    )
  }

  private static func bundledCLIExecutableURL() -> URL {
    VaporBundleLayout.bundledCLIExecutableURL(
      bundleURL: Bundle.main.bundleURL,
      executableURL: Bundle.main.executableURL
    )
  }

  private static func makeOptionalLoginItemController() -> (any LoginItemControlling)? {
    #if canImport(ServiceManagement)
      return SMAppServiceLoginItemController()
    #else
      return nil
    #endif
  }
}
