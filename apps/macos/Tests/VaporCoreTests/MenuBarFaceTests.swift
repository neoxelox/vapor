import Testing

@testable import VaporCore

// Which face of the menu bar mark a state gets. How a face looks is for
// the pictures of a Tier VM run.

@Test
func eachStateHasItsFace() {
  let faces: [SyncSurfaceState: MenuBarFace] = [
    .error: .error,
    .folderNotFound: .error,
    .needsYou: .needsYou,
    .paused: .notRunning,
    .suspended: .notRunning,
    .checking: .syncing,
    .filesCannotSync: .inSync,
    .throttled: .syncing,
    .syncing: .syncing,
    .idle: .inSync,
    .notSetUp: .needsYou,
    .turnedOff: .notRunning,
    .stopped: .notRunning,
  ]
  #expect(Set(faces.keys) == Set(SyncSurfaceState.allCases))
  for (syncState, face) in faces {
    #expect(MenuBarFace(syncState) == face, "\(syncState)")
  }
}

@Test
func theFaceFollowsTheStateWhileNothingElseWaitsForTheUser() {
  var state = AppShellState.initial
  for syncState in SyncSurfaceState.allCases {
    state.syncState = syncState
    #expect(state.menuBarFace == MenuBarFace(syncState), "\(syncState)")
  }
}

/// These change no state, so the state alone would show a calm face.
@Test
func theFaceIsNeedsYouWhileVaporWaitsForTheUserInAnyState() {
  let waits: [(String, (inout AppShellState) -> Void)] = [
    ("the login item", { $0.loginItemRequiresApproval = true }),
    ("a restart", { $0.restartRequired = "syncMode changed" }),
    (
      "a daemon that did not start with the app",
      { $0.actionFailure = ActionFailure(action: .bootstrap, reason: "why") }
    ),
  ]
  for (what, wait) in waits {
    for syncState in SyncSurfaceState.allCases {
      var state = AppShellState.initial
      state.syncState = syncState
      wait(&state)
      // An error is worse than a question, and it says so.
      let face = MenuBarFace(syncState) == .error ? MenuBarFace.error : .needsYou
      #expect(state.menuBarFace == face, "\(what), \(syncState)")
    }
  }

  // The answer to a click is not a wait: the user has seen it.
  var state = AppShellState.initial
  state.syncState = .idle
  state.actionFailure = ActionFailure(action: .pause, reason: "why")
  #expect(state.menuBarFace == .inSync)
}

/// With no way to the cloud nothing syncs, whatever waits, and nobody has to
/// do something. An error and a question come first.
@Test
func aCloudOutOfReachHasAFaceOfItsOwn() {
  var state = AppShellState.initial
  state.cause = .cloudIsAway
  for syncState: SyncSurfaceState in [.idle, .syncing, .throttled, .checking, .filesCannotSync] {
    state.syncState = syncState
    #expect(state.menuBarFace == .cloudAway, "\(syncState)")
  }
  state.syncState = .error
  #expect(state.menuBarFace == .error)
  state.syncState = .needsYou
  #expect(state.menuBarFace == .needsYou)
}
