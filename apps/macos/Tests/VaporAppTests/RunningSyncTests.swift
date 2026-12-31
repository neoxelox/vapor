import Foundation
import Testing
import VaporTestSupport

@testable import Vapor
@testable import VaporCore
@testable import VaporShell

// What Home and the window of the menu bar item say while a long sync goes
// on, and next to a question.

/// Each look is a minute after the last one, so no form of Home waits for its
/// time.
@MainActor
private func show(
  _ row: ProfileStatusSnapshot, in app: AppFixture, questions: Int = 0,
  after seconds: TimeInterval = 60
) {
  let now = app.viewModel.clock().addingTimeInterval(seconds)
  app.viewModel.clock = { now }
  // The places that the sidebar has while a question waits.
  app.viewModel.panes = [
    AccessibilityID.Sidebar.overview, AccessibilityID.Sidebar.decisions,
    AccessibilityID.Sidebar.settings,
  ]
  let question = OpenQuestion(profileId: row.id, kind: "conflict", scope: "path", text: "Which?")
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample(profiles: [row]),
      questions: OpenQuestionList(questions: Array(repeating: question, count: questions))))
}

@MainActor
@Test
func aLongSyncSaysHowFarItIsAndWhatIsLeft() throws {
  let app = try AppFixture()
  func words(_ round: SyncRound) -> Headline {
    show(.sample(queued: 9, round: round), in: app)
    var words = app.viewModel.headline
    // A size and its unit never stand on two lines.
    words.detail = words.detail?.replacingOccurrences(of: "\u{A0}", with: " ")
    return words
  }

  let gigabytes: UInt64 = 18_400_000_000
  #expect(
    words(SyncRound(files: 121_599, done: 78_204, bytesLeft: gigabytes, secondsLeft: 3_010))
      == Headline(title: "78,204 of 121,599 files", detail: "18.4 GB left, about 50 min"),
    "a person watches these numbers, so they are whole")
  #expect(
    words(SyncRound(files: 60, done: 1, bytesLeft: gigabytes)).detail == "18.4 GB left")
  #expect(
    words(SyncRound(files: 60, done: 1, secondsLeft: 7_500)).detail == "About 2 h 5 min left")
  #expect(words(SyncRound(files: 60, done: 1, secondsLeft: 4)).detail == "About 1 min left")
  #expect(words(SyncRound(files: 60, done: 60)) == Headline(title: "60 files synced"))
  #expect(
    words(SyncRound(files: 60, done: 60, bytesLeft: gigabytes))
      == Headline(title: "60 of 60 files", detail: "18.4 GB left"))

  // With a scan that still finds files nobody knows the total.
  #expect(
    words(SyncRound(files: 900, done: 700, isCounting: true))
      == Headline(title: "700 files synced", detail: "Still finding files"))
  #expect(words(SyncRound(files: 900, done: 1, isCounting: true)).title == "1 file synced")
  #expect(words(SyncRound(files: 900, isCounting: true)).title == "Looking for changes")

  // The speed is why this Mac is busy, so it comes before the bytes.
  let fast = SyncRound(
    files: 60, done: 1, bytesLeft: gigabytes, secondsLeft: 3_010, isAtFullSpeed: true)
  #expect(words(fast).detail == "First sync at full speed, about 50 min")
  #expect(
    words(SyncRound(files: 60, done: 1, isAtFullSpeed: true)).detail
      == "First sync at full speed")
  #expect(
    words(
      SyncRound(files: 60, done: 1, isCounting: true, isAtFullSpeed: true)
    )
    .detail == "First sync at full speed, still finding files")
}

/// A few files have the large words only next to a question. The owner saw
/// "Vapor needs you" and nothing of the scan that ran.
@MainActor
@Test
func aSmallSyncNextToAQuestionSaysWhatItDoes() throws {
  func words(_ round: SyncRound?, scan: String = "running", queued: UInt64 = 0) throws -> Headline {
    let app = try AppFixture()
    show(
      .sample(reconcileState: scan, queued: queued, decisions: 160, round: round), in: app,
      questions: 160)
    #expect(app.viewModel.waitingLine(of: app.viewModel.homeState)?.text == "160 questions for you")
    #expect(app.viewModel.menuContent.waiting?.button == "Review")
    #expect(app.viewModel.menuContent.items[.status]?.title == app.viewModel.headline.title)
    return app.viewModel.headline
  }
  #expect(
    try words(SyncRound(files: 3, done: 3, isCounting: true))
      == Headline(title: "3 files synced", detail: "Still finding files"))
  #expect(try words(nil) == Headline(title: "Looking for changes"))
  #expect(try words(SyncRound(files: 3, done: 1), scan: "", queued: 2).title == "1 of 3 files")
  #expect(try words(SyncRound(files: 1), scan: "", queued: 1).title == "Syncing 1 item")
  for (files, title) in [(1, "1 file synced"), (3, "3 files synced"), (900, "900 files synced")] {
    let over = SyncRound(files: UInt64(files), done: UInt64(files), secondsLeft: 0)
    #expect(try words(over, scan: "") == Headline(title: title), "no time is left")
  }
}

/// Its title is about the sync, and the words of the question alone stood under
/// it.
@MainActor
@Test
func helpSaysWhatTheSyncDoesAndWhatWaits() throws {
  let app = try AppFixture()
  show(
    .sample(
      reconcileState: "running", decisions: 2, round: SyncRound(files: 3, done: 3, isCounting: true)
    ),
    in: app, questions: 2)
  #expect(app.viewModel.statusLine == "3 files synced")
  #expect(app.viewModel.helpDetail == "Still finding files. 2 questions for you.")
  show(.sample(decisions: 2), in: app, questions: 2)
  #expect(app.viewModel.helpDetail == "Which?")
}

/// "160 questions wait for you" stood over "Show the Question".
@MainActor
@Test
func theButtonUnderSeveralQuestionsSaysReview() throws {
  func button(_ kind: String, _ count: Int, scope: String = "path") throws -> String? {
    let app = try AppFixture()
    let row = ProfileStatusSnapshot.sample(decisions: UInt64(count))
    let question = OpenQuestion(profileId: row.id, kind: kind, scope: scope, text: "Which?")
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
        status: .sample(profiles: [row]),
        questions: OpenQuestionList(questions: Array(repeating: question, count: count))))
    let state = app.viewModel.homeState
    let onHome = app.viewModel.headlineAction(of: state).map {
      app.viewModel.title(of: $0, in: state)
    }
    #expect(app.viewModel.menuContent.items[.stateAction]?.title == onHome)
    return onHome
  }
  #expect(try button("conflict", 160) == "Review")
  #expect(try button("type-mismatch", 2) == "Review")
  #expect(try button("type-mismatch", 1) == "Show the Question")
  #expect(try button("conflict", 1) == "Choose a Version…")
  #expect(try button("root-missing", 2, scope: "profile") == "Show the Question")
}

/// The daemon says nothing when a form had its time.
@MainActor
@Test
func theAppReadsAgainWhenTheFormHadItsTime() async throws {
  let app = try AppFixture()
  var waits: [TimeInterval] = []
  var later: (@MainActor () -> Void)?
  app.viewModel.delay = { seconds, action in
    waits.append(seconds)
    later = action
  }
  let rests = ProfileStatusSnapshot.sample(decisions: 1)
  show(rests, in: app, questions: 1)
  show(.sample(reconcileState: "running", decisions: 1), in: app, questions: 1)
  #expect(app.viewModel.headline.title == "Looking for changes" && waits.isEmpty)

  show(rests, in: app, questions: 1, after: 1)
  show(rests, in: app, questions: 1, after: 0)
  #expect(app.viewModel.headline.title == "Looking for changes")
  #expect(waits == [4], "one read is enough")

  let end = app.viewModel.clock().addingTimeInterval(4)
  app.viewModel.clock = { end }
  app.controller.statuses = [.sample(profiles: [rests])]
  app.controller.questions = [
    OpenQuestion(profileId: rests.id, kind: "conflict", scope: "path", text: "Which?")
  ]
  let read = try #require(later)
  read()
  await app.settle()
  #expect(app.viewModel.headline.title == "Vapor needs you")
  #expect(waits.count == 1)
}

/// The window of the menu bar item is narrow.
@MainActor
@Test
func theMenuSaysTheSpeedOfAFirstSyncInFewerWords() throws {
  let app = try AppFixture()
  func words(_ round: SyncRound) -> String? {
    show(.sample(queued: 9, round: round), in: app)
    return app.viewModel.menuContent.items[.status]?.detail
  }
  func fast(_ seconds: UInt64? = nil, isCounting: Bool = false) -> SyncRound {
    SyncRound(
      files: 60, done: 1, isCounting: isCounting, bytesLeft: 9, secondsLeft: seconds,
      isAtFullSpeed: true)
  }
  #expect(words(fast(isCounting: true)) == "Full speed, still finding files")
  #expect(words(fast()) == "First sync at full speed")
  #expect(words(fast(3_010)) == "Full speed, about 50 min")
  #expect(
    words(SyncRound(files: 60, done: 1, isCounting: true))
      == "Still finding files")
}

/// The daemon gives the reason as text for a terminal. The app has short
/// words for what the user can end, and the text in the tooltip.
@MainActor
@Test
func aSyncThatStandsStillSaysWhy() throws {
  let app = try AppFixture()
  let ago = Date(timeIntervalSinceNow: -300)
  for (reason, why) in [
    ("waits for room on this device: 2 GB more", "this Mac is full"),
    ("found no room on this device as it wrote: disk full", "this Mac is full"),
    ("cannot open local file for hashing", "trying again"),
  ] {
    let still = SyncRound(
      files: 60, done: 9, bytesLeft: 9, secondsLeft: 60, stillSince: ago, stillReason: reason)
    show(.sample(provider: "gdrive", queued: 9, round: still), in: app)
    #expect(app.viewModel.headline.detail == "Nothing moved for 5 min, \(why)")
    #expect(app.viewModel.headline.hint == reason)
  }
  #expect(app.viewModel.markMood(of: app.viewModel.homeState) == .calm)
}

@MainActor
@Test
func aQuestionStandsUnderTheNumbersWithItsButton() throws {
  let app = try AppFixture()
  let long = SyncRound(files: 200, done: 50)
  show(.sample(queued: 9, decisions: 12, round: long), in: app, questions: 12)

  let state = app.viewModel.homeState
  #expect(app.viewModel.headline(of: state).title == "50 of 200 files")
  #expect(app.viewModel.markMood(of: state) == .moving)
  #expect(app.viewModel.headlineAction(of: state) == nil, "the line has the one button")
  let line = try #require(app.viewModel.waitingLine(of: state))
  #expect(line.text == "12 questions for you")
  #expect(line.button == "Review" && line.isQuestion)
  #expect(state.menuBarFace == .needsYou, "the mark in the menu bar still asks")

  app.viewModel.act(on: line.action)
  #expect(app.viewModel.selectedPane == AccessibilityID.Sidebar.decisions)

  show(.sample(queued: 9, decisions: 1, round: long), in: app, questions: 1)
  #expect(app.viewModel.waitingLine(of: app.viewModel.homeState)?.text == "1 question for you")

  // With no sync the question has the large words again.
  show(.sample(decisions: 1), in: app, questions: 1)
  #expect(app.viewModel.waitingLine(of: app.viewModel.homeState) == nil)
  #expect(app.viewModel.headline.title == "Vapor needs you")
  #expect(app.viewModel.headlineAction(of: app.viewModel.homeState) == .state(.showQuestion))
}

@MainActor
@Test
func filesThatCannotSyncDoNotHideTheOthers() throws {
  let app = try AppFixture()
  show(.sample(queued: 9, blocked: 3, round: SyncRound(files: 200, done: 50)), in: app)
  let line = try #require(app.viewModel.waitingLine(of: app.viewModel.homeState))
  #expect(line.text == "3 files can’t sync")
  #expect(!line.isQuestion && line.action == .showHelp)
}

@MainActor
@Test
func aQuestionAndFilesThatCannotSyncShareOneLine() throws {
  let app = try AppFixture()
  func line(_ blocked: UInt64, unreadRules: UInt64? = 0, questions: Int) -> WaitingLine? {
    show(
      .sample(
        queued: 9, blocked: blocked, unreadRules: unreadRules, decisions: UInt64(questions),
        round: SyncRound(files: 200, done: 50)),
      in: app, questions: questions)
    return app.viewModel.waitingLine(of: app.viewModel.homeState)
  }
  let both = try #require(line(3, questions: 12))
  #expect(both.text == "12 questions, 3 files can’t sync")
  #expect(both.isQuestion && both.button == "Review", "the question comes first")
  #expect(line(1, questions: 1)?.text == "1 question, 1 file can’t sync")
  #expect(line(1, unreadRules: 1, questions: 1)?.text == "1 question, some files can’t sync")
  // Right after a start nobody knows the count, and nothing is blocked.
  #expect(line(0, unreadRules: nil, questions: 1)?.text == "1 question for you")
}

@MainActor
@Test
func theMenuShowsTheNumbersAndTheQuestion() throws {
  let app = try AppFixture()
  let long = SyncRound(files: 200, done: 50)
  show(.sample(queued: 9, decisions: 2, round: long), in: app, questions: 2)
  let content = app.viewModel.menuContent
  #expect(content.items[.status]?.title == "50 of 200 files")
  #expect(content.round == long)
  #expect(content.waiting?.text == "2 questions for you")
  #expect(content.items[.stateAction]?.title == "Review")
  app.viewModel.choose(.stateAction)
  #expect(app.viewModel.selectedPane == AccessibilityID.Sidebar.decisions)

  show(.sample(queued: 9, blocked: 3, round: long), in: app)
  #expect(app.viewModel.menuContent.items[.stateAction]?.title == "Show Files")
  app.viewModel.choose(.stateAction)
  #expect(app.viewModel.settingsPath == [.help])

  show(.sample(), in: app)
  #expect(app.viewModel.menuContent.round == nil && app.viewModel.menuContent.waiting == nil)
}

/// The daemon says it in the reason of its error, and only the user ends it.
@MainActor
@Test
func aFullCloudAndAFullMacSayWhatIsFull() throws {
  let app = try AppFixture()
  func title(_ reason: String, _ provider: String = "gdrive") -> String {
    show(.sample(provider: provider, runState: "error", runReason: reason, queued: 9), in: app)
    #expect(app.viewModel.headline.detail == "Make some room, and the sync goes on by itself")
    return app.viewModel.headline.title
  }
  #expect(title("uploads wait: the quota is used up") == "Google Drive is full")
  #expect(title("uploads wait: its volume is full", "filesystem") == "The disk is full")
  #expect(title("downloads wait: photo.jpg needs 3 GB more") == "This Mac is full")

  show(.sample(runState: "error", runReason: "the state database is locked"), in: app)
  #expect(app.viewModel.headline.title == app.viewModel.localized("sync_state_error_label"))
}

/// Downloads go on while uploads wait for room, so the sync looks as every
/// other one until nothing moves any more.
@MainActor
@Test
func aFullPlaceStandsNextToTheNumbersWhileFilesMove() throws {
  let app = try AppFixture()
  func showFull(_ round: SyncRound, questions: Int = 0) {
    show(
      .sample(
        provider: "gdrive", runState: "error", runReason: "uploads wait: the quota is used up",
        queued: 9, decisions: UInt64(questions), round: round),
      in: app, questions: questions)
  }

  showFull(SyncRound(files: 900, done: 300))
  #expect(app.viewModel.headline.title == "300 of 900 files")
  #expect(app.viewModel.homeState.syncState == .syncing && app.viewModel.homeState.filesMove)
  let line = app.viewModel.waitingLine(of: app.viewModel.homeState)
  #expect(
    line
      == WaitingLine(
        text: "Google Drive is full", button: "See Why", action: .showHelp, isQuestion: false))

  // There is one line, and what the user has to answer comes first.
  showFull(SyncRound(files: 900, done: 300), questions: 1)
  #expect(app.viewModel.waitingLine(of: app.viewModel.homeState)?.isQuestion == true)

  showFull(SyncRound(files: 900, done: 300, stillSince: Date(timeIntervalSinceNow: -300)))
  #expect(app.viewModel.headline.title == "Google Drive is full")
  #expect(app.viewModel.waitingLine(of: app.viewModel.homeState) == nil)
}

/// Home and the menu have the shapes of files only while real ones come. A
/// folder with no file is scanned too, and its text says what to do first.
@MainActor
@Test
func theShapesOfFilesStandOnlyWhileFilesAreOnTheirWay() throws {
  let app = try AppFixture()
  func expects(_ row: ProfileStatusSnapshot) -> Bool {
    show(row, in: app)
    return app.viewModel.homeState.expectsFiles
  }
  #expect(expects(.sample(queued: 9, round: SyncRound(files: 900, isCounting: true))))
  #expect(expects(.sample(queued: 1, round: SyncRound(files: 3, done: 2))))
  #expect(!expects(.sample(queued: 1, round: SyncRound(files: 0, isCounting: true))))
  #expect(!expects(.sample(queued: 1, round: SyncRound(files: 3, done: 3))))
  let still = SyncRound(files: 900, done: 3, stillSince: Date(timeIntervalSinceNow: -300))
  #expect(!expects(.sample(queued: 9, round: still)))
  #expect(!expects(.sample(runState: "paused", round: SyncRound(files: 900, done: 3))))
  #expect(!expects(.sample()))
}

/// The scan was stopped, or it waits, and nobody knows when it goes on.
@MainActor
@Test
func aScanThatFindsNothingForMinutesSaysSo() throws {
  let app = try AppFixture()
  let ago = Date(timeIntervalSinceNow: -240)
  show(
    .sample(
      queued: 9,
      round: SyncRound(
        files: 900, done: 700, isCounting: true, stillSince: ago, stillReason: "waiting: why")),
    in: app)
  #expect(app.viewModel.headline.title == "700 files synced")
  #expect(app.viewModel.headline.detail == "Nothing moved for 4 min, trying again")
  #expect(app.viewModel.headline.hint == "waiting: why")
  #expect(!app.viewModel.homeState.expectsFiles)
}

/// "See Why" opens the page Help, and its first words are the reason.
@MainActor
@Test
func thePageHelpSaysWhatIsFull() throws {
  let app = try AppFixture()
  let reason = "uploads wait: the quota is used up"
  show(
    .sample(
      runState: "error", runReason: reason, queued: 9, round: SyncRound(files: 900, done: 300)),
    in: app)
  #expect(app.viewModel.homeState.syncState == .syncing)
  #expect(app.viewModel.helpDetail.contains("the quota is used up"))
}
