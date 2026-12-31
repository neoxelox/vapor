import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore

// From a status payload to the state of each profile and of the whole
// install, with the reason that the daemon or the CLI gave for it.

@Test
func aProfileShowsTheStateOfItsRowWithTheReasonOfTheDaemon() {
  #expect(state(.sample(runReason: "watching /v")) == .init(.idle, "watching /v"))
  #expect(
    state(.sample(runState: "paused", runReason: "user paused"))
      == .init(.paused, "user paused"))
  #expect(
    state(.sample(runState: "starting", runReason: "checking the cloud folder /Vapor"))
      == .init(.checking, "checking the cloud folder /Vapor"))
  #expect(
    state(.sample(runState: "error", runReason: "the disk is full"))
      == .init(.error, "the disk is full"))

  // The throttle is one for the whole daemon. It explains a pace, and
  // a profile with nothing to do has none.
  #expect(
    state(.sample(queued: 3), throttle: ("idle", "idle and cool"))
      == .init(.syncing, "idle and cool"))
  #expect(
    state(.sample(queued: 3), throttle: ("throttled", "user activity is active"))
      == .init(.throttled, "user activity is active"))
  #expect(state(.sample(), throttle: ("throttled", "user activity is active")).syncState == .idle)
  #expect(
    state(.sample(), throttle: ("suspended", "thermal pressure is critical"))
      == .init(.suspended, "thermal pressure is critical"))
}

@Test
func aFolderThatWaitsForItsScanSyncs() {
  for scan in ["waiting", "running"] {
    let row = ProfileStatusSnapshot.sample(reconcileState: scan, reconcileDetail: "the detail")
    #expect(state(row) == .init(.syncing, "the detail"), "with nothing in the queue yet")
    #expect(state(row, throttle: ("throttled", "busy")) == .init(.throttled, "the detail"))
  }
  #expect(state(.sample(reconcileState: "idle")).syncState == .idle)
}

@Test
func aFileThatCannotSyncIsNoWorkInProgress() {
  let file = BlockedFile(path: "/Users/ada/Vapor/Docs/plan.md", reason: "permission denied")
  let blocked = ProfileStatusSnapshot.sample(blocked: 2, firstBlockedFile: file)
  #expect(state(blocked) == .init(.filesCannotSync, "plan.md: permission denied"))
  #expect(profile(blocked).blockedFiles == 2)

  // It is worse than the work that goes on next to it.
  #expect(state(.sample(queued: 5, blocked: 1)).syncState == .filesCannotSync)
  // The status names only the first files of all profiles.
  #expect(state(.sample(blocked: 1)) == .init(.filesCannotSync, nil))
}

@Test
func aChangeThatFailedIsAnErrorThatDoesNotBorrowTheReasonOfAHealthyRun() {
  let failed = state(.sample(runReason: "watching /v", queued: 1, failed: 2))
  #expect(failed.syncState == .error)
  #expect(failed.reason?.hasPrefix("2 changes failed") == true)
}

/// The state of an install with this one profile.
private func shown(
  _ row: ProfileStatusSnapshot, throttle: String = "idle", questions: [OpenQuestion]? = [],
  health: ServiceHealthOutcome = .running, after before: AppShellState = .initial,
  at now: Date = Date()
) -> AppShellState {
  var state = before
  state.crashLoopPaused = health == .crashLoopPaused
  state.showStates(
    of: DaemonReading(
      service: ServiceStatusSnapshot(health: health, autoLaunchEnabled: true),
      status: .sample(throttleState: throttle, profiles: [row]),
      questions: questions.map { OpenQuestionList(questions: $0) }),
    copy: shippedCatalog, at: now)
  return state
}

@Test
func aSyncGoesOnNextToAQuestionAboutAFile() {
  let long = SyncRound(files: 121_599, done: 78_204)
  let file = question("conflict", scope: "path", "Which one stays?")
  let asked = shown(.sample(queued: 40_000, decisions: 2, round: long), questions: [file, file])
  #expect(asked.syncState == .needsYou)
  #expect(asked.round == long)
  #expect(asked.filesMove)
  #expect(asked.worstProfile?.questionCount == 2)
  #expect(shown(.sample(queued: 9, blocked: 3, round: long)).round?.done == long.done)
  #expect(shown(.sample(queued: 9, round: long), throttle: "throttled").round == long)

  // What holds the whole profile stops its files, whatever the numbers say.
  let folder = question("root-missing", scope: "profile", "Create it again?")
  for held in [
    shown(.sample(queued: 9, decisions: 1, round: long), questions: [folder]),
    shown(.sample(runState: "paused", decisions: 1, round: long), questions: [file]),
    shown(.sample(decisions: 1, round: long), throttle: "suspended", questions: [file]),
    shown(.sample(cloudIsUnreachable: true, decisions: 1, round: long), questions: [file]),
    shown(.sample(queued: 9, cloudIsUnreachable: true, round: long)),
    shown(.sample(queued: 9, cloudIsUnreachable: true, round: long), throttle: "throttled"),
    shown(.sample(signInRequired: true, round: long)),
    shown(
      .sample(queued: 9, decisions: 1, round: long), questions: [file], health: .crashLoopPaused),
    shown(.sample(queued: 9, failed: 1, round: long)),
  ] {
    #expect(held.round == nil && !held.filesMove, "\(held.syncState)")
  }
}

/// Only the files of the other direction make a profile with a full place look
/// busy. The user has to make room all the same, so the switcher has its dot.
@Test
func aFullPlaceIsAnErrorAsSoonAsNothingMoves() {
  let long = SyncRound(files: 900, done: 300)
  let still = SyncRound(files: 900, done: 300, stillSince: Date(timeIntervalSince1970: 1))
  func full(
    _ round: SyncRound?, away: Bool = false, decisions: UInt64 = 0, throttle: String = "idle",
    questions: [OpenQuestion]? = []
  ) -> AppShellState {
    shown(
      .sample(
        runState: "error", runReason: "uploads wait: the quota is used up", queued: 9,
        cloudIsUnreachable: away, decisions: decisions, round: round),
      throttle: throttle, questions: questions)
  }
  let busy = full(long)
  #expect(busy.syncState == .syncing && busy.round == long && busy.filesMove)
  #expect(busy.worstProfile?.needsUser == true)
  for held in [
    full(nil), full(still), full(SyncRound(files: 3, done: 1)), full(long, away: true),
    full(long, throttle: "suspended"), full(still, decisions: 1, questions: nil),
  ] {
    #expect(held.syncState == .error && held.cause == .noRoom(inCloud: true))
    #expect(held.round == nil && !held.filesMove)
  }
}

/// Without them, Home said only that Vapor needs the user while a scan of the
/// whole folder ran.
@Test
func eachSyncAndEachScanShowsNextToWhatWaitsForTheUser() {
  let file = question("conflict", scope: "path", "Which one stays?")
  let few = SyncRound(files: 3, done: 3, isCounting: true)
  func scan(_ state: String, _ runState: String = "running") -> ProfileStatusSnapshot {
    .sample(runState: runState, reconcileState: state, queued: 1, decisions: 1)
  }
  for busy in [
    shown(.sample(reconcileState: "running", decisions: 1, round: few), questions: [file]),
    shown(.sample(reconcileState: "running", blocked: 3, round: few)),
  ] {
    #expect(busy.round == few && busy.filesMove, "\(busy.syncState)")
  }
  let looks = shown(scan("running"), questions: [file])
  #expect(looks.round == .scan && looks.filesMove && !looks.expectsFiles)

  for rests in [
    shown(scan("waiting"), questions: [file]),
    shown(scan("idle"), questions: [file]),
    shown(scan("running", "paused"), questions: [file]),
    shown(scan("running"), throttle: "suspended", questions: [file]),
    shown(.sample(reconcileState: "running", signInRequired: true)),
    // The first sync of an empty folder has numbers after its scan too.
    shown(.sample(decisions: 1, round: SyncRound(files: 0)), questions: [file]),
  ] {
    #expect(rests.round == nil && !rests.filesMove)
  }
}

/// The daemon counts them in the numbers of the sync, and the line under those
/// says how many they are.
@Test
func filesThatCannotSyncAreNotInTheNumbers() {
  func files(_ round: SyncRound, blocked: UInt64, unreadRules: UInt64 = 0) -> UInt64? {
    shown(.sample(queued: 1, blocked: blocked, unreadRules: unreadRules, round: round)).round?.files
  }
  #expect(files(SyncRound(files: 4), blocked: 3) == 1)
  #expect(files(SyncRound(files: 200, done: 50), blocked: 3) == 197)
  let over = shown(.sample(blocked: 3, round: SyncRound(files: 4, done: 1, secondsLeft: 0)))
  #expect(over.round?.isOver == true && over.round?.files == 1)
  #expect(files(SyncRound(files: 1), blocked: 1, unreadRules: 1) == 1, "that is a folder")
  // The user removed three files before their turn.
  let left = shown(.sample(blocked: 1, round: SyncRound(files: 100, done: 97, secondsLeft: 0)))
  #expect(left.round?.isOver == true)
  #expect(files(SyncRound(files: 4, done: 3), blocked: 2) == 3)

  let refused = shown(.sample(blocked: 1, round: SyncRound(files: 1)))
  #expect(refused.syncState == .filesCannotSync)
  #expect(refused.round == nil && !refused.filesMove, "nothing synced, and nothing does")
}

/// A save next to a question is over in a second. Home would show the question,
/// the sync, and the question again in that time.
@Test
func theLargeWordsChangeOnceInSomeSeconds() {
  let file = question("conflict", scope: "path", "Which one stays?")
  let start = Date(timeIntervalSince1970: 1_000)
  let scans = ProfileStatusSnapshot.sample(reconcileState: "running", decisions: 1)
  let rests = ProfileStatusSnapshot.sample(decisions: 1)
  var state = AppShellState.initial
  func look(_ row: ProfileStatusSnapshot, _ seconds: TimeInterval) -> Bool {
    state = shown(
      row, questions: [file], after: state, at: start.addingTimeInterval(seconds))
    return state.round != nil
  }
  var next: Date? { state.worstProfile?.turnsAt }

  #expect(!look(rests, 0))
  #expect(!look(scans, 1), "the question came a moment ago")
  #expect(next == start.addingTimeInterval(5))
  #expect(look(scans, 5))
  #expect(next == nil)
  #expect(look(rests, 6), "the words of the scan stay after its end")
  #expect(next == start.addingTimeInterval(10))
  #expect(!look(rests, 10))
  #expect(look(scans, 60), "it is there since long, so the scan shows at once")
  #expect(!look(rests, 90))

  // The question of a sync that ran is as new as one at the start.
  _ = look(.sample(queued: 1), 92)
  #expect(!look(rests, 93))
  #expect(!look(scans, 94))
  #expect(!look(rests, 99))

  // Nothing syncs in a pause, so nothing says that it does.
  #expect(look(scans, 100))
  #expect(!look(.sample(runState: "paused", reconcileState: "running", decisions: 1), 101))
  #expect(look(scans, 102))
  // Somebody sets the clock back.
  #expect(!look(rests, -5_000))
}

@Test
func aShortSyncMovesTheFoldersAndHasNoNumbers() {
  let short = shown(.sample(queued: 2, round: SyncRound(files: 3, done: 1)))
  #expect(short.syncState == .syncing)
  #expect(short.round == nil, "it is over before a person read the numbers")
  #expect(short.filesMove)
  // A few large files take long, and after a minute the daemon knows it.
  #expect(SyncRound(files: 3, secondsLeft: 900).isLong)
  #expect(!SyncRound(files: 49).isLong && SyncRound(files: 50).isLong)

  let still = SyncRound(files: 3, stillSince: Date(timeIntervalSince1970: 0))
  let stands = shown(.sample(queued: 2, round: still))
  #expect(stands.round == still)
  #expect(!stands.filesMove, "nothing moves, so nothing on the screen does")
}

@Test
func aSyncIsOverOnlyWithNothingLeft() {
  #expect(SyncRound(files: 3, done: 3).isOver)
  #expect(SyncRound(files: 3, done: 3, secondsLeft: 0).isOver)
  #expect(!SyncRound(files: 3, done: 2).isOver)
  #expect(!SyncRound(files: 3, done: 3, isCounting: true).isOver)
  // A file that was done changed in a first sync and is on its way again.
  #expect(!SyncRound(files: 900, done: 900, bytesLeft: 9).isOver)
  #expect(!SyncRound(files: 900, done: 900, secondsLeft: 60).isOver)
  #expect(!SyncRound(files: 900, done: 900, stillSince: Date(timeIntervalSince1970: 0)).isOver)
}

@Test
func theShareOfASyncIsKnownOnlyWithItsTotal() {
  #expect(SyncRound(files: 200, done: 50).share == 0.25)
  #expect(SyncRound(files: 200, done: 50, isCounting: true).share == nil)
  #expect(SyncRound(files: 0).share == nil)
  #expect(SyncRound(files: 1).share == nil, "one file is on its way or there")
  #expect(SyncRound(files: 10, done: 11).share == 1)
}

@Test
func aHoldExplainsTheErrorOfItsProfile() {
  let held = ProfileStatusSnapshot.sample(
    runState: "error", runReason: "local root /v is missing (decision #7)", decisions: 1)
  for kind in ["root-missing", "root-replaced"] {
    #expect(
      state(held, questions: [question(kind, scope: "profile", "Create it again?")])
        == .init(.folderNotFound, "Create it again?"))
  }
  #expect(
    state(held, questions: [question("one-way-mode", scope: "profile", "Enable the mirror?")])
      == .init(.needsYou, "Enable the mirror?"))

  let signIn = ProfileStatusSnapshot.sample(
    runState: "error", runReason: "Vapor needs to sign in to Google Drive", decisions: 1,
    signInRequired: true)
  #expect(
    state(signIn, questions: [question("root-missing", scope: "profile", "Create it again?")])
      == .init(.needsYou, "Vapor needs to sign in to Google Drive"),
    "no folder can be checked before the sign-in")

  // A pause covers the run state of a hold, and not the hold.
  let paused = ProfileStatusSnapshot.sample(
    runState: "paused", runReason: "user paused", decisions: 1)
  #expect(
    state(paused, questions: [question("root-missing", scope: "profile", "Create it again?")])
      == .init(.folderNotFound, "Create it again?"))
  #expect(profile(paused).isPaused)
}

@Test
func aQuestionAboutAFileNeedsTheUserAndIsNoError() {
  let waiting = ProfileStatusSnapshot.sample(queued: 4, decisions: 1)
  #expect(
    state(waiting, questions: [question("conflict", scope: "path", "Which one stays?")])
      == .init(.needsYou, "Which one stays?"))

  // An error that no question explains stays an error.
  #expect(
    state(
      .sample(runState: "error", runReason: "the disk is full", decisions: 1),
      questions: [question("conflict", scope: "path", "Which one stays?")])
      == .init(.error, "the disk is full"))

  // The question of another profile says nothing about this one.
  let other = OpenQuestion(profileId: "work", kind: "conflict", scope: "path", text: "Which?")
  #expect(state(.sample(), questions: [other]).syncState == .idle)

  // The user settled a conflict in the Finder: the CLI lists it no
  // more, and the daemon counts it until its next pass.
  #expect(state(.sample(decisions: 1), questions: []).syncState == .idle)
}

@Test
func aListThatCannotBeReadLeavesTheCountToGoBy() {
  #expect(state(.sample(decisions: 1), questions: nil) == .init(.needsYou, nil))
  #expect(
    state(.sample(runState: "error", runReason: "decision #7", decisions: 1), questions: nil)
      == .init(.needsYou, "decision #7"))
  #expect(state(.sample(runState: "error"), questions: nil).syncState == .error)

  // The same when the list says that it could not read this profile.
  let unread = ProfileStatusSnapshot.sample(
    runState: "error", runReason: "decision #7", decisions: 1)
  let profile = ProfileState(
    unread, in: .sample(profiles: [unread]),
    questions: OpenQuestionList(skippedProfiles: [unread.id]), copy: shippedCatalog)
  #expect(profile.syncState == .needsYou)
}

@Test
func theInstallShowsTheWorstStateOfItsProfiles() {
  // One row for each state, from the worst to the best.
  let questions = [
    OpenQuestion(profileId: "folder", kind: "root-missing", scope: "profile", text: "Again?"),
    OpenQuestion(profileId: "question", kind: "conflict", scope: "path", text: "Which?"),
  ]
  var rows: [(ProfileStatusSnapshot, SyncSurfaceState)] = [
    (.sample(id: "error", runState: "error", runReason: "the disk is full"), .error),
    (.sample(id: "folder", runState: "error", decisions: 1), .folderNotFound),
    (.sample(id: "question", decisions: 1), .needsYou),
    (.sample(id: "paused", runState: "paused"), .paused),
    (.sample(id: "starting", runState: "starting"), .checking),
    (.sample(id: "blocked", blocked: 1), .filesCannotSync),
    (.sample(id: "working", queued: 1), .syncing),
    (.sample(id: "idle"), .idle),
  ]
  while !rows.isEmpty {
    let expected = rows[0]
    // The order of the profiles in the list does not count.
    for order in [rows, rows.reversed()] {
      let status = DaemonStatusSnapshot.sample(profiles: order.map(\.0))
      #expect(install(status, questions: questions).syncState == expected.1)
    }
    rows.removeFirst()
  }
}

@Test
func theStatesOfTheThrottleAreBetweenThoseOfTheProfiles() {
  func worst(_ throttle: String, _ other: ProfileStatusSnapshot) -> SyncSurfaceState {
    install(.sample(throttleState: throttle, profiles: [.sample(queued: 1), other])).syncState
  }
  #expect(worst("suspended", .sample(runState: "paused")) == .paused)
  #expect(worst("suspended", .sample(runState: "starting")) == .suspended)
  #expect(worst("throttled", .sample(blocked: 1)) == .filesCannotSync)
  #expect(worst("throttled", .sample()) == .throttled)
}

@Test
func theReasonOfTheInstallIsTheOneOfItsWorstProfile() {
  let rows: [ProfileStatusSnapshot] = [
    .sample(id: "home", runReason: "watching /home"),
    .sample(id: "work", runState: "paused", runReason: "user paused"),
    .sample(id: "docs", runState: "paused", runReason: "another pause"),
  ]
  #expect(install(.sample(profiles: rows)) == .init(.paused, "user paused"))
  #expect(install(.sample(profiles: [rows[0]])) == .init(.idle, "watching /home"))

  // With every profile at rest the reason is about all of them.
  #expect(
    install(
      .sample(
        throttleReason: "2 of 2 profiles active", profiles: [rows[0], .sample(runReason: "other")]))
      == .init(.idle, "2 of 2 profiles active"))
}

@Test
func anInstallWithNoProfileToSyncSaysWhy() {
  func empty(_ runState: String, _ reason: String, enabled: Bool...) -> State {
    install(
      .sample(runState: runState, runReason: reason, profiles: []),
      profiles: enabled.map {
        SyncProfile(id: "home", name: "Home", providerKind: "gdrive", isEnabled: $0)
      })
  }
  #expect(empty("unconfigured", "no sync profile yet") == .init(.notSetUp, "no sync profile yet"))
  #expect(
    empty("unconfigured", "every profile is disabled (home)", enabled: false)
      == .init(.paused, nil))
  #expect(
    empty("unconfigured", "every profile is disabled (home)", enabled: false, true)
      == .init(.checking, nil),
    "the daemon has not taken the profile that was just switched on")
  #expect(
    empty("error", "vapor.json: expected a value") == .init(.error, "vapor.json: expected a value"))
  #expect(
    empty("starting", "profile `home` starts again with its new settings")
      == .init(.checking, "profile `home` starts again with its new settings"))
}

/// What `vapor status --json` gives for two entries with one id: the
/// first one runs, and the second one has no row.
@Test
func anEntryThatTheDaemonSkipsIsAnErrorOfTheInstall() {
  let reason = "two profiles have the id `work`; the second one is skipped"
  let work = ProfileStatusSnapshot.sample(id: "work", runReason: "watching /v")
  let home = ProfileStatusSnapshot.sample(id: "home", runState: "paused")
  var state = AppShellState.initial
  state.showStates(
    of: reading(.running, .sample(runState: "error", runReason: reason, profiles: [work, home])),
    copy: shippedCatalog)
  #expect(State(state.syncState, state.syncDetail) == .init(.error, reason))
  #expect(state.profiles.map(\.syncState) == [.idle, .paused])
  #expect(state.profileOfTheState == nil, "no profile did this")

  // A row in error explains the install by itself.
  let missing = OpenQuestion(
    profileId: "docs", kind: "root-missing", scope: "profile", text: "Again?")
  let docs = ProfileStatusSnapshot.sample(id: "docs", runState: "error", decisions: 1)
  state.showStates(
    of: DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample(runState: "error", runReason: reason, profiles: [work, docs]),
      questions: OpenQuestionList(questions: [missing])),
    copy: shippedCatalog)
  #expect(State(state.syncState, state.syncDetail) == .init(.folderNotFound, "Again?"))
  #expect(state.profileOfTheState?.id == "docs")

  // So does a profile that runs with changes that failed.
  let photos = ProfileStatusSnapshot.sample(id: "photos", failed: 2)
  state.showStates(
    of: reading(.running, .sample(runState: "error", runReason: reason, profiles: [work, photos])),
    copy: shippedCatalog)
  #expect(state.profileOfTheState?.id == "photos")
  #expect(state.syncDetail == state.profiles[1].reason)
}

@Test
func aDaemonWithNoAnswerIsCheckedOnlyWhileAnotherReadFollows() {
  for health in [ServiceHealthOutcome.running, .restartDeferred(0)] {
    #expect(install(reading(health, nil, isFollowedUp: true)).syncState == .checking)
    #expect(install(reading(health, nil)).syncState == .stopped)
  }
  // An answer counts from the first read, whatever follows.
  #expect(install(reading(.running, .sample(), isFollowedUp: true)).syncState == .idle)
  // With no daemon to wait for, there is nothing to check.
  #expect(install(reading(.stoppedExpected, nil)).syncState == .stopped)
  #expect(install(reading(.notInstalled, nil)).syncState == .stopped)

  // The supervisor does a start that the crash-loop guard holds, so
  // that is no stop, also when no read follows.
  #expect(
    install(reading(.restartDeferred(7.2), nil))
      == .init(.checking, "Vapor starts again in 8 s"))

  let pause = install(reading(.crashLoopPaused, nil))
  #expect(pause.syncState == .needsYou, "only the user ends the pause")
  #expect(pause.reason?.isEmpty == false)
}

/// A state with its reason, which is all that these tests compare.
private struct State: Equatable {
  var syncState: SyncSurfaceState
  var reason: String?

  init(_ syncState: SyncSurfaceState, _ reason: String?) {
    self.syncState = syncState
    self.reason = reason
  }
}

private func question(_ kind: String, scope: String, _ text: String) -> OpenQuestion {
  OpenQuestion(profileId: "default", kind: kind, scope: scope, text: text)
}

private func profile(
  _ row: ProfileStatusSnapshot, throttle: (String, String) = ("idle", ""),
  questions: [OpenQuestion]? = []
) -> ProfileState {
  ProfileState(
    row, in: .sample(throttleState: throttle.0, throttleReason: throttle.1, profiles: [row]),
    questions: questions.map { OpenQuestionList(questions: $0) }, copy: shippedCatalog)
}

private func state(
  _ row: ProfileStatusSnapshot, throttle: (String, String) = ("idle", ""),
  questions: [OpenQuestion]? = []
) -> State {
  let profile = profile(row, throttle: throttle, questions: questions)
  return State(profile.syncState, profile.reason)
}

private func install(_ reading: DaemonReading) -> State {
  var state = AppShellState.initial
  state.showStates(of: reading, copy: shippedCatalog)
  return State(state.syncState, state.syncDetail)
}

private func install(
  _ status: DaemonStatusSnapshot, questions: [OpenQuestion] = [], profiles: [SyncProfile] = []
) -> State {
  install(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true), status: status,
      profiles: profiles, questions: OpenQuestionList(questions: questions)))
}

private func reading(
  _ health: ServiceHealthOutcome, _ status: DaemonStatusSnapshot?, isFollowedUp: Bool = false
) -> DaemonReading {
  DaemonReading(
    service: ServiceStatusSnapshot(health: health, autoLaunchEnabled: true), status: status,
    isFollowedUp: isFollowedUp)
}

private let shippedCatalog = VaporLocalizationStore().resolve(languageCode: "en")

@Test
func aCloudOutOfReachIsWorseThanTheSameStateWithoutIt() {
  func row(_ id: String, _ state: SyncSurfaceState, _ cause: StateCause? = nil) -> ProfileState {
    ProfileState(id: id, name: id, providerKind: "gdrive", syncState: state, cause: cause)
  }
  let home = row("home", .idle)
  let away = row("work", .idle, .cloudIsAway)
  #expect(ProfileState.worst(of: [home, away]) == away)
  #expect(ProfileState.worst(of: [away, home]) == away)
  #expect(ProfileState.worst(of: [away, row("photos", .error)])?.id == "photos")
  #expect(ProfileState.worst(of: [home, row("work", .idle)]) == home, "the first one")
}
