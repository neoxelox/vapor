import Combine
import Foundation
import VaporCore

@MainActor
final class AppShellViewModel: ObservableObject {
  @Published private(set) var state: AppShellState = .initial
  private var daemonLifecycleManager: DaemonLifecycleManager
  private let lifecycleManagerFactory: (VaporConfiguration) -> DaemonLifecycleManager
  private let configurationStore: VaporConfigurationStore
  private let localizationStore: VaporLocalizationStore
  private var configuration: VaporConfiguration
  private var localization: VaporLocalizedCatalog
  private let logger = StructuredLogger(component: "app-shell")
  private let lifecycleQueue = DispatchQueue(label: "sh.arn.vapor.lifecycle", qos: .utility)
  /// The browser sign-in waits on the user for minutes, so it gets its
  /// own queue instead of holding the lifecycle queue.
  private let signInQueue = DispatchQueue(label: "sh.arn.vapor.sign-in", qos: .userInitiated)
  private var runtimeController: (any AppRuntimeControlling)?
  private var lifecycleCoordinator: AppLifecycleCoordinator?
  private var hasScheduledBootstrap = false
  private var healthMonitor: DaemonHealthMonitor?

  convenience init() {
    let configurationStore = VaporConfigurationStore()
    let configurationLoadResult = configurationStore.loadResult()
    let configuration = configurationLoadResult.configuration
    let localizationStore = VaporLocalizationStore()
    // Lifecycle policy lives in the Rust core behind the bundled
    // `vapor` CLI; the manager is configuration-independent: the
    // factory stays for tests and future launch-relevant settings.
    let lifecycleManagerFactory: (VaporConfiguration) -> DaemonLifecycleManager = { _ in
      AppShellViewModel.makeDefaultLifecycleManager()
    }
    self.init(
      daemonLifecycleManager: lifecycleManagerFactory(configuration),
      configurationStore: configurationStore,
      localizationStore: localizationStore,
      configuration: configuration,
      configurationLoadIssue: configurationLoadResult.issue,
      lifecycleManagerFactory: lifecycleManagerFactory
    )
  }

  init(
    daemonLifecycleManager: DaemonLifecycleManager,
    configurationStore: VaporConfigurationStore = VaporConfigurationStore(),
    localizationStore: VaporLocalizationStore = VaporLocalizationStore(),
    configuration: VaporConfiguration? = nil,
    configurationLoadIssue: VaporConfigurationLoadIssue? = nil,
    lifecycleManagerFactory: ((VaporConfiguration) -> DaemonLifecycleManager)? = nil
  ) {
    let configurationLoadResult = configuration == nil ? configurationStore.loadResult() : nil
    let resolvedConfiguration = configuration ?? configurationLoadResult!.configuration
    let resolvedConfigurationLoadIssue = configurationLoadIssue ?? configurationLoadResult?.issue

    self.daemonLifecycleManager = daemonLifecycleManager
    self.lifecycleManagerFactory = lifecycleManagerFactory ?? { _ in daemonLifecycleManager }
    self.configurationStore = configurationStore
    self.localizationStore = localizationStore
    self.configuration = resolvedConfiguration
    self.localization = localizationStore.resolve(languageCode: resolvedConfiguration.language)

    // Startup reads must stay in-process (config file only). The
    // lifecycle-backed values (`autoLaunchEnabled`, `crashLoopPaused`)
    // would each spawn a `vapor` CLI subprocess, so the UI seeds from
    // `vapor.json` / defaults here and refreshes asynchronously once
    // the bootstrap and health-tick paths report back.
    state.autoLaunchEnabled = self.configuration.autoLaunch
    // The provider label reflects the loaded configuration; a provider
    // change requires the daemon (and app) to restart anyway, so a
    // startup read is accurate. Live provider status over IPC arrives
    // with the diagnostics work.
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
    state.crashLoopPaused = false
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

  var availableLanguageCodes: [String] {
    localization.availableLanguageCodes
  }

  var versionDisplay: String {
    VaporBuildInfo.displayVersion
  }

  var buildVersionDisplay: String {
    VaporBuildInfo.buildVersion
  }

  var hasPendingIgnoreRuleChanges: Bool {
    VaporConfiguration.rules(fromEditorText: state.preIgnoreRules) != configuration.preIgnoreRules
      || VaporConfiguration.rules(fromEditorText: state.postIgnoreRules)
        != configuration.postIgnoreRules
  }

  func localized(_ key: String) -> String {
    localization.text(key)
  }

  func localized(_ key: String, _ arguments: CVarArg...) -> String {
    localization.formatted(key, arguments)
  }

  func configureAppRuntimeControllerIfNeeded(_ runtimeController: any AppRuntimeControlling) {
    guard self.runtimeController == nil else {
      return
    }

    self.runtimeController = runtimeController
    refreshLifecycleCoordinator()
    logger.debug("Configured app runtime lifecycle controller")
  }

  func bootstrapDaemonLifecycleIfNeeded() {
    guard !hasScheduledBootstrap else {
      return
    }

    hasScheduledBootstrap = true
    logger.info("Scheduling non-blocking daemon lifecycle bootstrap")

    let daemonLifecycleManager = self.daemonLifecycleManager
    let logger = self.logger

    lifecycleQueue.async { [weak self] in
      do {
        let result = try daemonLifecycleManager.bootstrapIfNeeded()
        let isPaused = result == .relaunchDeferred(.infinity)
        let loginItemOutcome = daemonLifecycleManager.lastLoginItemRegistrationOutcome()
        Task { @MainActor [weak self] in
          guard let self else {
            return
          }

          self.state.crashLoopPaused = isPaused
          self.state.autoLaunchEnabled = self.configuration.autoLaunch
          self.state.loginItemRequiresApproval =
            self.state.autoLaunchEnabled && Self.loginItemNeedsAttention(loginItemOutcome)
          self.startDaemonHealthMonitoringIfNeeded()
          logger.info(
            "Daemon lifecycle bootstrap completed",
            metadata: [
              "result": String(describing: result),
              "crash_loop_paused": String(isPaused),
            ]
          )
        }
      } catch {
        Task { @MainActor [weak self] in
          guard let self else {
            return
          }

          self.state.syncState = .error
          self.startDaemonHealthMonitoringIfNeeded()
          logger.error(
            "Daemon lifecycle bootstrap failed",
            metadata: ["error": String(describing: error)]
          )
        }
      }
    }
  }

  /// Periodic health read. The Rust core owns detection and restart
  /// policy, in the supervisor job; the monitor only owns the timer and
  /// reflects what `vapor service status` reports into UI state.
  private func startDaemonHealthMonitoringIfNeeded() {
    guard healthMonitor == nil else {
      return
    }

    let monitor = DaemonHealthMonitor(manager: daemonLifecycleManager) {
      [weak self] outcome, status in
      Task { @MainActor [weak self] in
        guard let self else {
          return
        }
        self.state.crashLoopPaused = outcome == .crashLoopPaused
        // A configuration issue owns the Error state until it is fixed;
        // otherwise the daemon's own status drives the surface.
        if !self.state.hasConfigurationIssue {
          self.state.syncState = SyncSurfaceState.from(health: outcome, status: status)
        }
        self.state.syncDetail = AppShellState.syncDetail(for: self.state.syncState, status: status)
        if self.state.syncDetail == nil, self.state.syncState == .error, let status,
          status.failed > 0
        {
          self.state.syncDetail = self.localized("sync_detail_failed_format", String(status.failed))
        }
        self.state.scanIsWaiting = status?.scanIsWaiting ?? false
        self.state.scanIsRunning = status?.scanIsRunning ?? false
        self.state.restartRequired = status?.restartRequired
        self.state.otherVolumeFolders = status?.otherVolumeFolders ?? .none
        self.state.filesStillWritten = status?.filesStillWritten ?? 0
        // The count is a durable fact about the profile state, so a
        // tick without a status answer (daemon stopped or restarting)
        // keeps the last known value instead of pretending nothing is
        // waiting.
        if let status {
          self.state.decisions = status.decisions
          self.state.signInRequired = status.signInRequired
        }
        if let status, !status.provider.isEmpty {
          self.state.providerName = VaporConstants.Provider.displayName(
            forKind: status.provider)
        }
      }
    }
    healthMonitor = monitor
    monitor.start()
    logger.info("Daemon health monitoring active")
  }

  /// Reads the crash-loop pause state over the `vapor` CLI. The read is
  /// a blocking subprocess round-trip, so it runs on `lifecycleQueue`
  /// (never the main actor) and publishes back after the `await`.
  func refreshCrashLoopPauseState() async {
    state.crashLoopPaused = await readCrashLoopPausedOffMain()
  }

  func acknowledgeCrashLoopPause() async {
    let manager = self.daemonLifecycleManager
    let logger = self.logger
    // Keep the current banner on any CLI failure: silently clearing it
    // would report the app healthy while the daemon is still paused.
    let previous = state.crashLoopPaused
    // Acknowledge and re-read in one background hop so the click never
    // parks the main run loop on two back-to-back subprocess round-trips.
    let paused: Bool = await withCheckedContinuation { continuation in
      lifecycleQueue.async {
        do {
          try manager.acknowledgeCrashLoopPause()
          continuation.resume(returning: try manager.crashLoopPauseState())
        } catch {
          logger.error(
            "Failed to acknowledge crash-loop pause; keeping the current state",
            metadata: ["error": String(describing: error)]
          )
          continuation.resume(returning: previous)
        }
      }
    }
    state.crashLoopPaused = paused
    logger.warning("Acknowledged crash-loop pause from app surface")
  }

  /// Reads the crash-loop state on `lifecycleQueue` so its CLI subprocess
  /// never runs on the main actor; keeps the previous state on error.
  private func readCrashLoopPausedOffMain() async -> Bool {
    let manager = self.daemonLifecycleManager
    let previous = state.crashLoopPaused
    return await withCheckedContinuation { continuation in
      lifecycleQueue.async {
        continuation.resume(returning: (try? manager.crashLoopPauseState()) ?? previous)
      }
    }
  }

  func prepareMenubarOnlyStartupSurface() {
    DispatchQueue.main.async { [weak self] in
      guard let self else {
        return
      }

      self.lifecycleCoordinator?.handleMainWindowClosed()
      self.logger.info("Prepared menubar-only startup surface")
    }
  }

  func handleMainWindowClosed() {
    lifecycleCoordinator?.handleMainWindowClosed()
  }

  func handleOpenFromMenuBar() {
    lifecycleCoordinator?.handleOpenFromMenuBar()
  }

  func handleQuitFromMenuBar() async {
    // Drain the health tick off the main actor first: `stop()` blocks on
    // the health queue behind any in-flight `vapor service status`, which
    // could otherwise beachball the main thread. Running it on
    // `lifecycleQueue` also orders it ahead of the coordinator's stop on
    // the same queue.
    let monitor = self.healthMonitor
    await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
      lifecycleQueue.async {
        monitor?.stop()
        continuation.resume()
      }
    }
    await lifecycleCoordinator?.handleQuitFromMenuBar(serializingOn: lifecycleQueue)
  }

  /// Whether a registration outcome means "the app will not actually
  /// launch at login despite the preference being ON".
  static func loginItemNeedsAttention(_ outcome: LoginItemRegistrationOutcome) -> Bool {
    switch outcome {
    case .requiresApproval, .failed:
      return true
    case .registered, .unavailable:
      return false
    }
  }

  func openLoginItemSettings() {
    logger.info("Opening System Settings at the Login Items pane")
    daemonLifecycleManager.openLoginItemSettings()
  }

  func toggleAutoLaunch() {
    let nextState = !state.autoLaunchEnabled
    // Optimistically flip the published value now so a rapid second click
    // computes its target from this intent (not the pre-op value that only
    // updates after the full CLI round-trip); the queued operations run
    // serially and the final completion publishes the persisted truth.
    state.autoLaunchEnabled = nextState
    logger.info("Toggling auto-launch", metadata: ["next_value": String(nextState)])

    let daemonLifecycleManager = self.daemonLifecycleManager
    let logger = self.logger

    lifecycleQueue.async { [weak self] in
      do {
        let result = try daemonLifecycleManager.setAutoLaunchEnabled(nextState)
        let persistedValue = daemonLifecycleManager.autoLaunchEnabled
        let loginItemOutcome = daemonLifecycleManager.lastLoginItemRegistrationOutcome()

        Task { @MainActor [weak self] in
          guard let self else {
            return
          }

          self.state.autoLaunchEnabled = persistedValue
          self.state.loginItemRequiresApproval =
            persistedValue && Self.loginItemNeedsAttention(loginItemOutcome)
          self.configuration.autoLaunch = persistedValue
          self.clearConfigurationIssueIfResolved()
          logger.info(
            "Auto-launch toggle completed",
            metadata: [
              "persisted_value": String(persistedValue),
              "result": String(describing: result),
              "login_item": String(describing: loginItemOutcome),
            ]
          )
        }
      } catch {
        // A refused toggle leaves the key as it was: the switch shows
        // the key, not the value that was asked for.
        let persistedValue = daemonLifecycleManager.autoLaunchEnabled
        Task { @MainActor [weak self] in
          guard let self else {
            return
          }

          self.state.autoLaunchEnabled = persistedValue
          self.configuration.autoLaunch = persistedValue
          self.state.syncState = .error
          logger.error(
            "Auto-launch toggle failed",
            metadata: [
              "error": String(describing: error),
              "persisted_value": String(persistedValue),
            ]
          )
        }
      }
    }
  }

  /// The user's on-demand sync: the daemon scans both roots without
  /// waiting for an idle moment and releases deferred work. Runs on the
  /// lifecycle queue like every CLI round-trip; a refusal is logged and
  /// the surface keeps showing what the daemon last reported.
  func syncNow() {
    logger.info("Requesting an on-demand sync")

    let daemonLifecycleManager = self.daemonLifecycleManager
    let logger = self.logger

    lifecycleQueue.async {
      do {
        try daemonLifecycleManager.reconcile()
      } catch {
        logger.warning(
          "On-demand sync was not accepted",
          metadata: ["error": String(describing: error)]
        )
      }
    }
  }

  /// Signs every held profile in again, one browser consent each. The
  /// daemon picks the new sign-in up by itself within a root check, and
  /// the next health tick clears the notice; a failure or a closed
  /// browser tab leaves the notice up so the user can try again.
  func signIn() {
    guard !state.signInInProgress, !state.signInRequired.isEmpty else {
      return
    }
    state.signInInProgress = true
    let requests = state.signInRequired
    let daemonLifecycleManager = self.daemonLifecycleManager
    let logger = self.logger

    signInQueue.async { [weak self] in
      for request in requests {
        do {
          try daemonLifecycleManager.signIn(profile: request.profileId)
        } catch {
          logger.warning(
            "Browser sign-in did not complete",
            metadata: [
              "provider": request.providerKind,
              "profile": request.profileId,
              "error": String(describing: error),
            ]
          )
        }
      }
      Task { @MainActor [weak self] in
        self?.state.signInInProgress = false
      }
    }
  }

  /// Stop and start the daemon on the lifecycle queue. Offered whenever
  /// the daemon reports a restart-required configuration change, and
  /// always from the menu bar while the background service exists.
  /// With auto-launch off there is no service to restart; the CLI says
  /// so and the surface shows the daemon as stopped rather than failed.
  func restartDaemon() {
    logger.info("Requesting daemon restart")

    let daemonLifecycleManager = self.daemonLifecycleManager
    let logger = self.logger

    lifecycleQueue.async { [weak self] in
      do {
        let result = try daemonLifecycleManager.restartDaemon()
        Task { @MainActor [weak self] in
          guard let self else {
            return
          }
          if result == .notInstalled {
            self.state.syncState = .stopped
            logger.warning(
              "Daemon restart requested with no background service registered; turn on auto-launch to run sync in the background"
            )
            return
          }
          self.state.restartRequired = nil
          logger.info("Daemon restart completed", metadata: ["result": String(describing: result)])
        }
      } catch {
        Task { @MainActor [weak self] in
          guard let self else {
            return
          }
          self.state.syncState = .error
          logger.error("Daemon restart failed", metadata: ["error": String(describing: error)])
        }
      }
    }
  }

  func disableAutoLaunchAndStopNow() {
    logger.info("Disabling auto-launch and requesting immediate daemon stop")

    let daemonLifecycleManager = self.daemonLifecycleManager
    let logger = self.logger

    lifecycleQueue.async { [weak self] in
      do {
        let result = try daemonLifecycleManager.setAutoLaunchEnabled(false, stopDaemonNow: true)
        let persistedValue = daemonLifecycleManager.autoLaunchEnabled

        Task { @MainActor [weak self] in
          guard let self else {
            return
          }

          self.state.autoLaunchEnabled = persistedValue
          self.state.loginItemRequiresApproval = false
          self.configuration.autoLaunch = persistedValue
          self.clearConfigurationIssueIfResolved()
          logger.warning(
            "Auto-launch disabled with stop-now",
            metadata: ["result": String(describing: result)]
          )
        }
      } catch {
        Task { @MainActor [weak self] in
          guard let self else {
            return
          }

          self.state.syncState = .error
          logger.error(
            "Disable auto-launch and stop-now failed",
            metadata: ["error": String(describing: error)]
          )
        }
      }
    }
  }

  func setUseGitignore(_ enabled: Bool) {
    guard configuration.useGitignore != enabled else {
      return
    }

    configuration.useGitignore = enabled
    state.useGitignore = enabled

    do {
      try configurationStore.save(configuration, keys: [VaporConstants.ConfigKeys.useGitignore])
      refreshDaemonLifecycleManagerForCurrentConfiguration()
      clearConfigurationIssueIfResolved()
      logger.info(
        "Updated useGitignore setting",
        metadata: [
          "use_gitignore": String(enabled),
          "note": "persisted to vapor.json; the daemon reads it on next start",
        ]
      )
    } catch {
      state.syncState = .error
      logger.error(
        "Failed to persist useGitignore setting",
        metadata: ["error": String(describing: error)]
      )
    }
  }

  func setUseVaporignore(_ enabled: Bool) {
    guard configuration.useVaporignore != enabled else {
      return
    }

    configuration.useVaporignore = enabled
    state.useVaporignore = enabled

    do {
      try configurationStore.save(configuration, keys: [VaporConstants.ConfigKeys.useVaporignore])
      refreshDaemonLifecycleManagerForCurrentConfiguration()
      clearConfigurationIssueIfResolved()
      logger.info(
        "Updated useVaporignore setting",
        metadata: [
          "use_vaporignore": String(enabled),
          "note": "persisted to vapor.json; the daemon reads it on next start",
        ]
      )
    } catch {
      state.syncState = .error
      logger.error(
        "Failed to persist useVaporignore setting",
        metadata: ["error": String(describing: error)]
      )
    }
  }

  func updatePreIgnoreRulesDraft(_ rules: String) {
    state.preIgnoreRules = rules
  }

  func updatePostIgnoreRulesDraft(_ rules: String) {
    state.postIgnoreRules = rules
  }

  func saveIgnoreRuleSettings() {
    let preIgnoreRules = VaporConfiguration.rules(fromEditorText: state.preIgnoreRules)
    let postIgnoreRules = VaporConfiguration.rules(fromEditorText: state.postIgnoreRules)
    state.preIgnoreRules = VaporConfiguration.editorText(for: preIgnoreRules)
    state.postIgnoreRules = VaporConfiguration.editorText(for: postIgnoreRules)

    guard
      preIgnoreRules != configuration.preIgnoreRules
        || postIgnoreRules != configuration.postIgnoreRules
    else {
      return
    }

    configuration.preIgnoreRules = preIgnoreRules
    configuration.postIgnoreRules = postIgnoreRules

    do {
      try configurationStore.save(
        configuration,
        keys: [VaporConstants.ConfigKeys.preIgnoreRules, VaporConstants.ConfigKeys.postIgnoreRules])
      refreshDaemonLifecycleManagerForCurrentConfiguration()
      clearConfigurationIssueIfResolved()
      logger.info(
        "Updated user ignore rules",
        metadata: [
          "pre_rule_count": String(preIgnoreRules.count),
          "post_rule_count": String(postIgnoreRules.count),
          "note": "persisted to vapor.json; the daemon reads it on next start",
        ]
      )
    } catch {
      state.syncState = .error
      logger.error(
        "Failed to persist user ignore rules",
        metadata: ["error": String(describing: error)]
      )
    }
  }

  func setLanguage(_ language: String) {
    let sanitizedLanguage = Self.normalizedLanguage(language)

    guard configuration.language != sanitizedLanguage else {
      return
    }

    configuration.language = sanitizedLanguage
    refreshLocalization()

    do {
      try configurationStore.save(configuration, keys: [VaporConstants.ConfigKeys.language])
      clearConfigurationIssueIfResolved()
      logger.info(
        "Updated language setting",
        metadata: [
          "language": configuration.language,
          "effective_language": state.effectiveLanguageCode,
        ]
      )
    } catch {
      state.syncState = .error
      logger.error(
        "Failed to persist language setting",
        metadata: ["error": String(describing: error)]
      )
    }
  }

  private func refreshLifecycleCoordinator() {
    guard let runtimeController else {
      lifecycleCoordinator = nil
      return
    }

    lifecycleCoordinator = AppLifecycleCoordinator(
      daemonLifecycleManager: daemonLifecycleManager,
      runtimeController: runtimeController
    )
  }

  private func refreshLocalization() {
    localization = localizationStore.resolve(languageCode: configuration.language)
    state.language = configuration.language
    state.effectiveLanguageCode = localization.effectiveLanguageCode
  }

  private func refreshDaemonLifecycleManagerForCurrentConfiguration() {
    daemonLifecycleManager = lifecycleManagerFactory(configuration)
    // `state.autoLaunchEnabled` is deliberately not re-read here: the
    // manager-backed read spawns a CLI subprocess (main-thread jank)
    // and sync/filter config changes cannot affect autolaunch.
    refreshLifecycleCoordinator()
  }

  /// After a save, the banner reflects the file as it is now: a value the
  /// save did not touch can still be invalid.
  private func clearConfigurationIssueIfResolved() {
    guard state.configurationIssuePath != nil || state.configurationIssueReason != nil else {
      return
    }

    let issue = configurationStore.loadResult().issue
    state.configurationIssuePath = issue?.configPath
    state.configurationIssueReason = issue?.reason
    if issue == nil && state.syncState == .error {
      state.syncState = .idle
    }
  }

  private static func normalizedLanguage(_ language: String) -> String {
    let normalized = language.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    return normalized.isEmpty ? VaporConfiguration.defaultLanguage : normalized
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
