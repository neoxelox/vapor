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
func needsUserActionFollowsEveryStateOnlyTheUserCanClear() {
  var state = AppShellState.initial
  #expect(!state.needsUserAction)

  state.signInRequired = [SignInRequest(providerKind: "gdrive", profileId: "default")]
  #expect(state.needsUserAction)
  state.signInRequired = []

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

  for syncState in SyncSurfaceState.allCases {
    state.syncState = syncState
    #expect(
      state.needsUserAction == [.error, .folderNotFound, .needsYou].contains(syncState),
      "\(syncState)")
  }
  state.syncState = .idle

  // Nobody clicked when the daemon did not start with the app. The
  // other failures answer a click, and the user has seen them.
  for action in ShellAction.allCases {
    state.actionFailure = ActionFailure(action: action, reason: "why")
    #expect(state.needsUserAction == (action == .bootstrap))
  }
}

@Test
func eachStateHasTheOneActionThatItNeeds() {
  func action(
    _ syncState: SyncSurfaceState, _ change: (inout AppShellState) -> Void = { _ in }
  ) -> StateAction? {
    var state = AppShellState.initial
    state.syncState = syncState
    state.profiles = [
      ProfileState(id: "home", name: "Home", providerKind: "gdrive", syncState: .idle),
      ProfileState(id: "work", name: "Work", providerKind: "gdrive", syncState: syncState),
    ]
    change(&state)
    return state.stateAction
  }

  #expect(action(.folderNotFound) == .showQuestion)
  #expect(action(.needsYou) == .showQuestion)
  #expect(
    action(.needsYou) {
      $0.signInRequired = [SignInRequest(providerKind: "gdrive", profileId: "work")]
    } == .signIn)
  #expect(
    action(.folderNotFound) {
      $0.signInRequired = [SignInRequest(providerKind: "gdrive", profileId: "home")]
    } == .showQuestion, "the action is about the profile that the state is about")
  #expect(action(.needsYou) { $0.crashLoopPaused = true } == .acknowledgeCrashLoop)

  // Nothing starts sync while start at login is off, so the setting is
  // what brings it back.
  #expect(action(.stopped) == nil)
  #expect(action(.stopped) { $0.serviceIsStopped = true } == .start)
  #expect(
    action(.stopped) {
      $0.serviceIsStopped = true
      $0.autoLaunchEnabled = false
    } == .turnOnStartAtLogin)

  // With no profile, the setup is what syncs a folder.
  #expect(action(.notSetUp) == .setUp)

  for syncState in SyncSurfaceState.allCases
  where ![.folderNotFound, .needsYou, .stopped, .notSetUp].contains(syncState) {
    #expect(action(syncState) { $0.serviceIsStopped = true } == nil)
  }
}

@Test
func theCountOfFilesIsOfTheProfileThatTheStateIsAbout() {
  var state = AppShellState.initial
  state.profiles = [
    ProfileState(
      id: "home", name: "Home", providerKind: "gdrive", syncState: .paused, blockedFiles: 4),
    ProfileState(
      id: "work", name: "Work", providerKind: "gdrive", syncState: .filesCannotSync,
      blockedFiles: 2),
  ]
  #expect(state.worstProfile?.id == "home")
  state.profiles[0].syncState = .filesCannotSync
  #expect(state.blockedFiles == 6, "the line is about every profile")
  state.profiles[0].blockedFiles = nil
  #expect(state.blockedFiles == nil, "a sum with a count that nobody knows")
  state.profiles[0].syncState = .idle
  #expect(state.worstProfile?.id == "work")
  #expect(state.blockedFiles == 2)
}

@Test
func syncNeedsADaemonAndAProfile() {
  var state = AppShellState.initial
  #expect(!state.canSync)
  state.daemonIsReachable = true
  #expect(!state.canSync, "there is nothing to sync")
  state.profiles = [
    ProfileState(id: "home", name: "Home", providerKind: "gdrive", syncState: .idle)
  ]
  #expect(state.canSync)
  state.daemonIsReachable = false
  #expect(!state.canSync)
}

// MARK: - The state of one profile

private func twoProfiles() -> AppShellState {
  var state = AppShellState.initial
  state.daemonIsReachable = true
  state.syncState = .folderNotFound
  state.syncDetail = "The folder is gone."
  state.cause = .question(kind: VaporConstants.Decision.rootMissing, path: "/s/Work", count: 1)
  state.decisions = 1
  state.profiles = [
    ProfileState(id: "main", name: "Main", providerKind: "gdrive", syncState: .idle),
    ProfileState(
      id: "work", name: "Work", providerKind: "filesystem", syncState: .folderNotFound,
      reason: "The folder is gone.", cause: state.cause),
  ]
  return state
}

/// The trouble of another profile is not on the Home of this one.
@Test
func theStateOfOneProfileLeavesOutTheOthers() {
  let main = twoProfiles().narrowed(to: "main")

  #expect(main.syncState == .idle)
  #expect(main.cause == nil)
  #expect(main.decisions == 0)
  #expect(main.stateAction == nil)
  #expect(!main.needsUserAction)

  let work = twoProfiles().narrowed(to: "work")
  #expect(work.syncState == .folderNotFound)
  #expect(work.stateAction == .showQuestion)
}

/// What is of the whole install shows whatever profile is open.
@Test
func theStateOfTheInstallStaysWithNoDaemonAndWithABrokenFile() {
  var stopped = twoProfiles()
  stopped.daemonIsReachable = false
  stopped.syncState = .stopped
  #expect(stopped.narrowed(to: "main") == stopped)

  var broken = twoProfiles()
  broken.configurationIssuePath = "/v/vapor.json"
  #expect(broken.narrowed(to: "main") == broken)

  var skipped = twoProfiles()
  skipped.syncState = .error
  #expect(skipped.narrowed(to: "main") == skipped)

  // One that the daemon does not name yet does not show the state of the
  // others.
  let new = twoProfiles().narrowed(to: "new")
  #expect(new.syncState == .checking)
  #expect(new.cause == nil && new.signInRequired.isEmpty && new.decisions == 0)
  #expect(!new.canSync)
}
