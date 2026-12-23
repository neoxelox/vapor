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
  /// The Decisions pane, and the count next to its item.
  @Published public internal(set) var decisions = DecisionsPane()
  /// The Trash pane.
  @Published public internal(set) var trash = TrashPane()
  /// "Uninstall Vapor…" in Settings.
  @Published public internal(set) var uninstallFlow = UninstallFlow.idle {
    didSet { goOnWithUpdate() }
  }
  /// The Diagnostics pane.
  @Published var diagnostics = DiagnosticsPane()
  /// What ends the walk of the ignored paths that runs.
  var ignoredWalk: VaporCLICancellation?
  /// The setup window, while it is open.
  @Published public internal(set) var setup: SetupModel? {
    didSet { goOnWithUpdate() }
  }
  /// The Profiles tab of the Settings window.
  @Published public internal(set) var profilesPane = ProfilesPane()
  /// The `trash` group of `vapor.json`, for the Trash tab of the Settings
  /// window.
  @Published public internal(set) var trashSettings: TrashSettings
  /// The limits of the General tab.
  @Published public internal(set) var limitSettings: LimitSettings
  let daemonLifecycleManager: DaemonLifecycleManager
  let configurationStore: VaporConfigurationStore
  let localizationStore: VaporLocalizationStore
  let memoryStore: AppMemoryStore
  /// What the app remembers between two starts. It is saved whole.
  var memory: AppMemory
  /// The notifications of macOS. The app sets it; with none, the app
  /// notifies nothing.
  public var notifier: (any UserNotifying)?
  var hasAskedToNotify = false
  /// The user allowed notifications a moment ago, and macOS shows no
  /// banner yet.
  var waitsAfterTheGrant = false
  /// The time of the notifications, and how one waits. Tests set both.
  var notificationClock: () -> Date = Date.init
  var notificationDelay: (TimeInterval, @escaping @MainActor () -> Void) -> Void = {
    seconds, action in
    Task { @MainActor in
      try? await Task.sleep(for: .seconds(seconds))
      action()
    }
  }
  var configuration: VaporConfiguration
  var localization: VaporLocalizedCatalog
  let logger = StructuredLogger(component: "app-shell")
  let lifecycleQueue = DispatchQueue(label: "sh.arn.vapor.lifecycle", qos: .utility)
  /// A browser sign-in waits on the user for minutes, so it holds
  /// neither the lifecycle queue nor the sign-in of another profile.
  let signInQueue = DispatchQueue(
    label: "sh.arn.vapor.sign-in", qos: .userInitiated, attributes: .concurrent)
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
  /// Settings was asked for, and no window closed since.
  var settingsWereOpened = false
  /// Puts the main window on the screen. The app sets it, because only
  /// SwiftUI opens the window of a scene.
  public var presentMainWindow: () -> Void = {}
  /// The same for the Settings window.
  public var presentSettings: () -> Void = {}
  /// The same for the setup window, and the way to close it.
  public var presentSetup: () -> Void = {}
  public var dismissSetup: () -> Void = {}
  /// The sidebar items of this build, by their accessibility
  /// identifiers. The app sets them, because the panes are its views.
  public var panes: [String] = []
  /// The sidebar item that the main window shows, the first one when
  /// `nil`.
  @Published public var selectedPane: String?
  public internal(set) var isMainWindowOpen = false
  /// Settings is open, on any tab.
  public internal(set) var isSettingsWindowOpen = false
  /// The user opened the main window in Vapor, and it does not show yet.
  var userOpensMainWindow = false
  var hasScheduledBootstrap = false
  /// The first read of this start looked whether the setup opens by
  /// itself.
  var hasLookedForFirstStart = false
  /// The start of the app registered nothing because no profile existed.
  /// The read that finds the first one starts the daemon.
  var bootstrapFoundNoProfile = false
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
    onFailure: { [weak self] error in
      DispatchQueue.main.async { self?.applyFailedReading(error) }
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
    self.memory = memoryStore.load()
    self.profileSelection = ProfileSelection(lastChosenID: memory.selectedProfile)
    self.configuration = resolvedConfiguration
    self.localization = localizationStore.resolve(languageCode: resolvedConfiguration.language)
    self.trashSettings = TrashSettings(
      group: resolvedConfiguration.additionalKeys[VaporConstants.ConfigKeys.trash])
    self.limitSettings = LimitSettings(
      limits: resolvedConfiguration.additionalKeys[VaporConstants.ConfigKeys.resourceLimits],
      idleBoost: resolvedConfiguration.additionalKeys[VaporConstants.ConfigKeys.idleBoost])

    // Startup reads must stay in-process (config file only): a read of
    // the daemon spawns the `vapor` CLI, so the state stays `Checking`
    // until the read after the bootstrap reports back.
    state.autoLaunchEnabled = self.configuration.autoLaunch
    // What the file names, until the daemon says which provider it runs.
    state.providerName = VaporConstants.Provider.displayName(
      forKind: self.configuration.providerKind)
    state.useGitignore = self.configuration.useGitignore
    state.useVaporignore = self.configuration.useVaporignore
    state.preIgnoreRules = VaporConfiguration.editorText(for: self.configuration.preIgnoreRules)
    state.postIgnoreRules = VaporConfiguration.editorText(for: self.configuration.postIgnoreRules)
    state.language = self.configuration.language
    state.effectiveLanguageCode = localization.effectiveLanguageCode
    state.vaporDirectoryPath = self.configurationStore.resolveVaporDirectoryURL().path
    state.configurationIssuePath = resolvedConfigurationLoadIssue?.configPath
    state.configurationIssueReason = resolvedConfigurationLoadIssue?.reason
    if resolvedConfigurationLoadIssue != nil {
      state.syncState = .error
    }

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

  /// The state of the install, and what it is about: the provider, or
  /// with several profiles in different states, the profile that the
  /// state comes from.
  public var statusLine: String {
    let label = label(of: state.syncState, blockedFiles: state.blockedFiles)
    return statusSubject.map { localized("status_line_format", label, $0) } ?? label
  }

  /// What assistive tools say for the menu bar item: the app, and the
  /// state in the first line of the menu. While Vapor waits for the user
  /// and that state does not say so, they say that it needs the user.
  public var menuBarItemTitle: String {
    let waits = state.needsUserAction && MenuBarFace(state.syncState) != .needsYou
    let label =
      waits
      ? localized(SyncSurfaceState.needsYou.labelLocalizationKey)
      : label(of: state.syncState, blockedFiles: state.blockedFiles)
    return localized("menubar_item_title_format", localized("app_title"), label)
  }

  private var statusSubject: String? {
    switch state.syncState {
    case .notSetUp, .turnedOff:
      // No profile runs, so there is no provider to speak of.
      return nil
    case .checking where state.profiles.isEmpty:
      // Nor is there one before the first answer of the daemon.
      return nil
    default:
      return state.profiles.count > 1 ? state.profileOfTheState?.name : state.providerName
    }
  }

  /// Why the install is in its state: the reason that the daemon or the
  /// CLI gives, or what the state means when they give none.
  public var statusReason: String {
    state.syncDetail ?? localized(state.syncState.detailLocalizationKey)
  }

  /// The same two texts for one profile.
  public func stateLabel(of profile: ProfileState) -> String {
    label(of: profile.syncState, blockedFiles: profile.blockedFiles)
  }

  public func stateReason(of profile: ProfileState) -> String {
    profile.reason ?? localized(profile.syncState.detailLocalizationKey)
  }

  private func label(of syncState: SyncSurfaceState, blockedFiles: UInt64) -> String {
    switch syncState {
    case .filesCannotSync where blockedFiles == 1:
      return localized("sync_state_files_cannot_sync_label_one")
    case .filesCannotSync:
      return localized(syncState.labelLocalizationKey, Int64(blockedFiles))
    default:
      return localized(syncState.labelLocalizationKey)
    }
  }

  public var versionDisplay: String {
    VaporBuildInfo.displayVersion
  }

  public var buildVersionDisplay: String {
    VaporBuildInfo.buildVersion
  }

  public var hasPendingIgnoreRuleChanges: Bool {
    VaporConfiguration.rules(fromEditorText: state.preIgnoreRules) != configuration.preIgnoreRules
      || VaporConfiguration.rules(fromEditorText: state.postIgnoreRules)
        != configuration.postIgnoreRules
  }

  public func localized(_ key: String) -> String {
    localization.text(key)
  }

  public func localized(_ key: String, _ arguments: CVarArg...) -> String {
    localization.formatted(key, arguments)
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
