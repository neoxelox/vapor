import Testing
import VaporTestSupport

@testable import VaporCore

@Test
func providerKindReadsThePreservedConfigKeyAndMapsDisplayNames() {
  var config = VaporConfiguration()
  #expect(config.providerKind == VaporConstants.Provider.filesystem)
  config.additionalKeys[VaporConstants.ConfigKeys.provider] = .string("gdrive")
  #expect(config.providerKind == "gdrive")
  #expect(VaporConstants.Provider.displayName(forKind: "gdrive") == "Google Drive")
  #expect(VaporConstants.Provider.displayName(forKind: "filesystem") == "Filesystem")
  #expect(
    VaporConstants.Provider.displayName(forKind: "gdrvie") == "gdrvie",
    "unknown provider values must stay visible verbatim")
}

@Test
func providerKindFallsBackToTheFirstEnabledProfileWhenTheTopLevelHasNone() {
  var config = VaporConfiguration()
  config.additionalKeys[VaporConstants.ConfigKeys.profiles] = .array([
    .object(["id": .string("old"), "provider": .string("filesystem"), "enabled": .bool(false)]),
    .object(["id": .string("default"), "provider": .string("gdrive")]),
  ])
  #expect(
    config.providerKind == "gdrive",
    "the first profile moved into the list takes the top-level provider with it")
  config.additionalKeys[VaporConstants.ConfigKeys.provider] = .string("filesystem")
  #expect(
    config.providerKind == "filesystem",
    "a top-level provider that a user wrote by hand still names the provider")
  config.additionalKeys[VaporConstants.ConfigKeys.provider] = nil
  config.additionalKeys[VaporConstants.ConfigKeys.profiles] = .array([
    .object(["id": .string("default")])
  ])
  #expect(
    config.providerKind == VaporConstants.Provider.defaultKind,
    "an entry that sets no provider takes the default")
}

@Test
func theAppStartsWithNoStateOfTheDaemon() {
  let state = AppShellState.initial
  #expect(state.syncState == .checking)
  #expect(!state.daemonIsReachable, "there is nobody to ask for a sync yet")
  #expect(!state.needsUserAction)
}

@Test
func surfaceStateFollowsTheDaemonStatusWhenRunning() {
  func surface(_ status: DaemonStatusSnapshot) -> SyncSurfaceState {
    .from(reading(.running, status))
  }
  #expect(surface(.sample()) == .idle)
  #expect(surface(.sample(queued: 3)) == .syncing)
  #expect(surface(.sample(throttleState: "throttled", queued: 3)) == .throttled)
  #expect(surface(.sample(throttleState: "suspended", queued: 3)) == .suspended)
  #expect(surface(.sample(runState: "paused")) == .paused)
  #expect(surface(.sample(runState: "unconfigured")) == .paused)
  #expect(surface(.sample(runState: "error")) == .error)
  #expect(surface(.sample(failed: 2)) == .error)
}

@Test
func aDaemonWithNoAnswerIsCheckedOnlyWhileAnotherReadFollows() {
  for health in [ServiceHealthOutcome.running, .restartDeferred(30)] {
    #expect(SyncSurfaceState.from(reading(health, nil, isFollowedUp: true)) == .checking)
    #expect(SyncSurfaceState.from(reading(health, nil)) == .stopped)
  }
  // An answer counts from the first read, whatever follows.
  #expect(SyncSurfaceState.from(reading(.running, .sample(), isFollowedUp: true)) == .idle)
  // With no daemon to wait for, there is nothing to check.
  #expect(SyncSurfaceState.from(reading(.stoppedExpected, nil)) == .stopped)
  #expect(SyncSurfaceState.from(reading(.notInstalled, nil)) == .stopped)
  #expect(SyncSurfaceState.from(reading(.crashLoopPaused, nil)) == .error)
}

@Test
func needsUserActionFollowsEveryStateOnlyTheUserCanClear() {
  var state = AppShellState.initial
  #expect(!state.needsUserAction)

  state.signInRequired = [SignInRequest(providerKind: "gdrive", profileId: "default")]
  #expect(state.needsUserAction)
  #expect(state.signInProviderName == "Google Drive")
  state.signInRequired = []
  #expect(state.signInProviderName == nil)

  state.decisions = 1
  #expect(state.needsUserAction)
  state.decisions = 0

  state.crashLoopPaused = true
  #expect(state.needsUserAction)
  state.crashLoopPaused = false

  state.loginItemRequiresApproval = true
  #expect(state.needsUserAction)
  state.loginItemRequiresApproval = false

  state.restartRequired = "syncMode changed"
  #expect(state.needsUserAction)
  state.restartRequired = nil

  state.configurationIssuePath = "/tmp/.vapor/vapor.json"
  #expect(state.needsUserAction)
  state.configurationIssuePath = nil

  // The Error state's own copy says "Action required"; the mark agrees.
  state.syncState = .error
  #expect(state.needsUserAction)
  state.syncState = .paused
  #expect(!state.needsUserAction)

  // Nobody clicked when the daemon did not start with the app. The
  // other failures answer a click, and the user has seen them.
  for action in ShellAction.allCases {
    state.actionFailure = ActionFailure(action: action, reason: "why")
    #expect(state.needsUserAction == (action == .bootstrap))
  }
}

@Test
func onlyASuspensionMakesAScanWaitForSyncToResume() {
  var state = AppShellState.initial
  state.scanIsWaiting = true
  for syncState in SyncSurfaceState.allCases {
    state.syncState = syncState
    #expect(state.scanWaitsForResume == (syncState == .suspended))
  }
  state.syncState = .suspended
  state.scanIsWaiting = false
  #expect(!state.scanWaitsForResume)
}

@Test
func syncDetailPrefersTheReasonTheUserCanActOn() {
  func status(
    run: String = "running",
    throttle: String = "user activity is active",
    runReason: String? = nil,
    scan: String = "",
    scanDetail: String = ""
  ) -> DaemonStatusSnapshot {
    DaemonStatusSnapshot(
      runState: run, throttleState: "throttled", throttleReason: throttle,
      provider: "filesystem", queued: 1, failed: 0,
      runReason: runReason, reconcileState: scan, reconcileDetail: scanDetail)
  }
  // Nothing answered: nothing to say.
  #expect(AppShellState.syncDetail(for: .stopped, status: nil) == nil)
  // The throttle explains the pace by default.
  #expect(
    AppShellState.syncDetail(for: .throttled, status: status()) == "user activity is active")
  // A held or running scan explains why nothing has moved yet.
  #expect(
    AppShellState.syncDetail(
      for: .throttled,
      status: status(
        scan: "waiting", scanDetail: "waiting: thermal pressure is critical")
    ) == "waiting: thermal pressure is critical")
  #expect(
    AppShellState.syncDetail(
      for: .syncing, status: status(scan: "running", scanDetail: "scanning /Users/alex/Vapor")
    ) == "scanning /Users/alex/Vapor")
  // Under Error the daemon's own reason wins over both.
  #expect(
    AppShellState.syncDetail(
      for: .error,
      status: status(
        run: "error", runReason: "cloud root /Vapor is unavailable", scan: "waiting",
        scanDetail: "waiting")
    ) == "cloud root /Vapor is unavailable")
  // An Error the app derived from failed changes never borrows the
  // reason of a healthy run.
  #expect(
    AppShellState.syncDetail(for: .error, status: status(runReason: "watching ~/Vapor")) == nil)
  // An empty throttle reason is no detail at all.
  #expect(AppShellState.syncDetail(for: .idle, status: status(throttle: "")) == nil)
}

@Test
func daemonIsReachableOnlyWhileTheDaemonAnswers() {
  var state = AppShellState.initial
  state.syncState = .idle
  #expect(state.daemonIsReachable)
  state.syncState = .stopped
  #expect(!state.daemonIsReachable)
  state.syncState = .error
  #expect(state.daemonIsReachable)
  state.crashLoopPaused = true
  #expect(!state.daemonIsReachable)
}

private func reading(
  _ health: ServiceHealthOutcome, _ status: DaemonStatusSnapshot?, isFollowedUp: Bool = false
) -> DaemonReading {
  DaemonReading(
    service: ServiceStatusSnapshot(health: health, autoLaunchEnabled: true), status: status,
    isFollowedUp: isFollowedUp)
}
