import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// Review without its views: when it starts a process, what
// an answer runs, and what comes on the screen after it.

private let home = SyncProfile(id: "home", name: "Home", providerKind: "filesystem")
private let work = SyncProfile(id: "work", name: "Work", providerKind: "gdrive")

private func question(
  _ number: Int64, of profile: String = "home", loses loss: AnswerLoss = .nothing,
  mark: String = "first"
) -> OpenQuestion {
  OpenQuestion(
    profileId: profile, number: number, kind: "type-mismatch", scope: "path", path: "/tmp/a",
    text: "Which one stays?",
    options: [OpenQuestion.Option(key: "keep-local", label: "Keep this one", loss: loss)],
    mark: mark)
}

@MainActor
extension AppFixture {
  /// An app that has read its profiles, with the counts that a daemon
  /// gives for the questions of the fake.
  fileprivate static func withProfiles(
    _ profiles: [SyncProfile] = [home, work], questions: [OpenQuestion] = []
  ) async throws -> AppFixture {
    let app = try AppFixture()
    app.controller.profileList = profiles
    app.controller.questions = questions
    app.controller.statuses = [
      .sample(
        profiles: profiles.map { profile in
          .sample(
            id: profile.id, decisions: UInt64(questions.count { $0.profileId == profile.id }))
        })
    ]
    app.viewModel.healthMonitor.readNow()
    await app.settle()
    app.controller.operations = []
    return app
  }

  /// `settle`, and the answers and the lists that the pane started.
  fileprivate func settleDecisions() async {
    for queue in [
      AppShellViewModel.answerQueue, viewModel.healthMonitor.queue,
      AppShellViewModel.questionsQueue, AppShellViewModel.questionsQueue,
    ] {
      await withCheckedContinuation { continuation in
        queue.async { DispatchQueue.main.async { continuation.resume() } }
      }
    }
  }

  fileprivate var lists: Int {
    controller.operations.count { $0 == "questions" }
  }

  fileprivate var answers: [String] {
    controller.operations.filter { $0.hasPrefix("answer") }
  }
}

@MainActor
@Test
func theQuestionsAreReadOnlyWhileThePaneIsOnTheScreen() async throws {
  let app = try await AppFixture.withProfiles()

  app.viewModel.healthMonitor.readNow()
  await app.settleDecisions()
  #expect(app.lists == 0)

  app.viewModel.setDecisionsOnScreen(true)
  #expect(app.viewModel.decisionsContent == .reading)
  await app.settleDecisions()
  #expect(app.lists == 1)
  #expect(app.viewModel.decisionsContent == .questions([]))

  // Another program asked something: the next read of the daemon shows
  // it, also when the status counts as many questions as before.
  app.controller.questions = [question(1)]
  app.viewModel.healthMonitor.readNow()
  await app.settleDecisions()
  #expect(app.lists == 2)
  #expect(app.viewModel.decisionsContent == .questions([question(1)]))

  app.viewModel.setDecisionsOnScreen(false)
  app.viewModel.healthMonitor.readNow()
  await app.settleDecisions()
  #expect(app.lists == 2)
}

@MainActor
@Test
func noProcessRunsForAProfileThatCanHaveNoQuestion() async throws {
  var off = home
  off.isEnabled = false
  for profiles in [[], [off]] {
    let app = try await AppFixture.withProfiles(profiles)
    app.viewModel.setDecisionsOnScreen(true)
    app.viewModel.healthMonitor.readNow()
    await app.settleDecisions()
    #expect(app.lists == 0)
    #expect(
      app.viewModel.decisionsContent == (profiles.isEmpty ? .noProfile : .profileIsOff))
  }
}

@MainActor
@Test
func aProfileThatIsSwitchedOffCountsNothing() async throws {
  let app = try await AppFixture.withProfiles([home], questions: [question(1)])
  app.viewModel.setDecisionsOnScreen(true)
  await app.settleDecisions()
  #expect(app.viewModel.openQuestionCount == 1)

  var off = home
  off.isEnabled = false
  app.controller.profileList = [off]
  app.controller.questions = []
  app.controller.statuses = [.sample(runState: "unconfigured", profiles: [])]
  try app.writeConfiguration("{}")
  app.viewModel.healthMonitor.readNow()
  await app.settleDecisions()
  #expect(app.viewModel.decisionsContent == .profileIsOff)
  #expect(app.viewModel.openQuestionCount == 0)
}

@MainActor
@Test
func anInstallWhoseProfilesCannotBeReadSaysSoUntilTheyCan() async throws {
  // A file that does not parse, and a command that did not answer.
  for damaged in ["{", nil] {
    let app = try AppFixture(vaporJSON: damaged)
    app.controller.statuses = [.sample(profiles: [.sample(id: "home")])]
    app.controller.failures["profiles"] =
      damaged == nil
      ? VaporCLIServiceError.timedOut(arguments: [], seconds: 30)
      : VaporCLIServiceError.refused(arguments: [], code: nil, reason: "damaged")
    app.viewModel.setDecisionsOnScreen(true)
    #expect((app.viewModel.decisionsContent == .reading) == (damaged == nil))
    app.viewModel.healthMonitor.readNow()
    await app.settleDecisions()
    let reason =
      app.viewModel.state.configurationIssueReason
      ?? app.viewModel.localized("profile_switcher_unknown")
    #expect((app.viewModel.state.syncState == .error) == (damaged != nil))
    #expect(app.viewModel.decisionsContent == .unreadable(reason: reason))
    #expect(app.lists == 0)

    app.controller.failures = [:]
    app.controller.profileList = [home]
    app.controller.questions = [question(1)]
    if damaged != nil {
      try app.writeConfiguration("{}")
    }
    app.viewModel.readDecisionsAgain()
    await app.settleDecisions()
    #expect(app.viewModel.decisionsContent == .questions([question(1)]))
  }
}

@MainActor
@Test
func aListThatWasAskedForTwiceShowsTheLaterAnswer() async throws {
  let app = try await AppFixture.withProfiles()
  app.viewModel.setDecisionsOnScreen(true)
  app.viewModel.readOpenQuestions()
  app.viewModel.readOpenQuestions()
  await app.settleDecisions()
  #expect(app.lists == 2, "one process runs at a time, and one follows for all that asked")
  #expect(app.viewModel.decisionsContent == .questions([]))
}

@MainActor
@Test
func aListThatCannotBeReadSaysWhyInPlaceOfTheOldOne() async throws {
  let app = try await AppFixture.withProfiles(questions: [question(1)])
  app.viewModel.setDecisionsOnScreen(true)
  await app.settleDecisions()
  #expect(app.viewModel.decisionsContent == .questions([question(1)]))

  // The app keeps the profiles that it knows when the file breaks.
  let reason = "vapor.json cannot be read: it is cut off"
  app.controller.failures["questions"] = VaporCLIServiceError.refused(
    arguments: [], code: nil, reason: reason)
  app.viewModel.readOpenQuestions()
  await app.settleDecisions()
  #expect(app.viewModel.decisionsContent == .unreadable(reason: reason))
  #expect(app.viewModel.openQuestionCount == 1, "the daemon still counts it")

  // A daemon that starts is read for some seconds, and the list does not
  // wait for the last of those reads.
  app.controller.failures = [:]
  app.controller.statuses = [.sample(runState: "starting", profiles: [])]
  app.viewModel.readDecisionsAgain()
  #expect(app.viewModel.decisionsContent == .reading, "a click shows that it does something")
  await app.settleDecisions()
  #expect(app.viewModel.decisionsContent == .questions([question(1)]))
}

@MainActor
@Test
func tryAgainAlsoRepairsTheStateOfTheProfile() async throws {
  let gone = OpenQuestion(
    profileId: "home", number: 1, kind: "root-missing", scope: "profile",
    text: "The local folder is gone.")
  let app = try await AppFixture.withProfiles([home])
  app.controller.questions = [gone]
  app.controller.statuses = [
    .sample(profiles: [.sample(id: "home", runState: "error", decisions: 1)])
  ]
  app.controller.failures["questions"] = VaporCLIServiceError.refused(
    arguments: [], code: nil, reason: "vapor.json cannot be read")
  app.viewModel.setDecisionsOnScreen(true)
  app.viewModel.healthMonitor.readNow()
  await app.settleDecisions()
  #expect(app.viewModel.state.profiles.map(\.syncState) == [.needsYou])

  app.controller.failures = [:]
  app.viewModel.readDecisionsAgain()
  await app.settleDecisions()
  #expect(app.viewModel.decisionsContent == .questions([gone]))
  #expect(app.viewModel.state.profiles.map(\.syncState) == [.folderNotFound])
}

@MainActor
@Test
func anAnswerWithAnUndoRunsAtOnceAndTheListIsReadAgain() async throws {
  for loss in [AnswerLoss.nothing, .trash] {
    let asked = question(7, loses: loss)
    let app = try await AppFixture.withProfiles(questions: [asked, question(8)])
    app.viewModel.setDecisionsOnScreen(true)
    await app.settleDecisions()
    let listsBefore = app.lists

    app.viewModel.answer(asked, with: asked.options[0])
    #expect(app.viewModel.decisions.unconfirmed == nil)
    #expect(app.viewModel.decisions.answering == [asked.id], "the row shows that it runs")
    app.viewModel.answer(asked, with: asked.options[0])
    await app.settleDecisions()

    #expect(app.answers == ["answer(home 7 keep-local)"], "a second click answers nothing")
    #expect(app.viewModel.decisions.answering.isEmpty)
    #expect(app.lists > listsBefore)
    #expect(app.viewModel.decisionsContent == .questions([question(8)]))
    #expect(app.viewModel.openQuestionCount == 1)
  }
}

@MainActor
@Test
func anAnswerWithNoUndoNeverRunsWithoutItsConfirmation() async throws {
  let asked = question(7, loses: .permanent)
  let app = try await AppFixture.withProfiles(questions: [asked])
  app.viewModel.setDecisionsOnScreen(true)
  await app.settleDecisions()

  app.viewModel.answer(asked, with: asked.options[0])
  await app.settleDecisions()
  #expect(
    app.viewModel.decisions.unconfirmed
      == DecisionsPane.Answer(question: asked, option: asked.options[0]))
  #expect(app.answers.isEmpty)

  for leave in [app.viewModel.cancelAnswer, app.viewModel.leaveDecisions] {
    app.viewModel.answer(asked, with: asked.options[0])
    leave()
    app.viewModel.confirmAnswer()
    await app.settleDecisions()
    #expect(app.answers.isEmpty, "there is nothing left to confirm")
    #expect(app.viewModel.decisionsContent == .questions([asked]))
  }

  app.viewModel.answer(asked, with: asked.options[0])
  app.viewModel.confirmAnswer()
  await app.settleDecisions()
  #expect(app.answers == ["answer(home 7 keep-local)"])
  #expect(app.viewModel.decisionsContent == .questions([]))
}

@MainActor
@Test
func anAnswerReachesOnlyTheQuestionThatTheUserRead() async throws {
  // A version of the file changed, or the trash was switched off. The
  // pane reads it while the confirmation is open, or not before the
  // click.
  for (loss, isReadAgain) in [(AnswerLoss.permanent, true), (.trash, false)] {
    let asked = question(7, loses: loss)
    let changed = question(7, loses: .permanent, mark: "second")
    let app = try await AppFixture.withProfiles(questions: [asked])
    app.viewModel.setDecisionsOnScreen(true)
    await app.settleDecisions()

    if isReadAgain {
      app.viewModel.answer(asked, with: asked.options[0])
    }
    app.controller.questions = [changed]
    if isReadAgain {
      app.viewModel.readOpenQuestions()
      await app.settleDecisions()
      app.viewModel.confirmAnswer()
    } else {
      app.viewModel.answer(asked, with: asked.options[0])
    }
    await app.settleDecisions()

    #expect(app.answers == ["answer(home 7 keep-local)"], "no second try by itself")
    #expect(
      app.viewModel.decisions.refused.map(\.failure.reason)
        == [app.viewModel.localized("failure_reason_question_changed")])
    #expect(app.viewModel.decisionsContent == .questions([changed]), "the question as it is now")

    app.viewModel.answer(changed, with: changed.options[0])
    #expect(app.viewModel.decisions.unconfirmed?.question == changed, "it loses more now")
  }
}

@MainActor
@Test
func anAnswerToAQuestionThatIsClosedSaysSoAndTheQuestionGoes() async throws {
  let (asked, other) = (question(7), question(8))
  let app = try await AppFixture.withProfiles(questions: [asked, other])
  app.viewModel.setDecisionsOnScreen(true)
  await app.settleDecisions()

  // Answered in a terminal.
  app.controller.questions = [other]
  app.viewModel.answer(asked, with: asked.options[0])
  await app.settleDecisions()
  #expect(app.viewModel.decisionsContent == .questions([other]))
  #expect(
    app.viewModel.decisions.refused.map(\.failure.reason)
      == [app.viewModel.localized("failure_reason_question_closed")])
}

@MainActor
@Test
func anAnswerThatFindsABrokenConfigurationWasNotTaken() async throws {
  let asked = question(7)
  let app = try await AppFixture.withProfiles(questions: [asked])
  app.viewModel.setDecisionsOnScreen(true)
  await app.settleDecisions()

  let reason = "vapor.json cannot be read: it is cut off"
  app.controller.failures = [
    "answer(home 7 keep-local)": AnswerRefused(
      code: "configuration-unreadable", message: reason),
    "questions": VaporCLIServiceError.refused(arguments: [], code: nil, reason: reason),
  ]
  app.viewModel.answer(asked, with: asked.options[0])
  await app.settleDecisions()
  #expect(app.viewModel.decisionsContent == .unreadable(reason: reason))

  app.controller.failures = [:]
  app.viewModel.readDecisionsAgain()
  await app.settleDecisions()
  #expect(app.viewModel.decisionsContent == .questions([asked]))
  #expect(app.viewModel.decisions.refused.map(\.failure.reason) == [reason])
}

@MainActor
@Test
func eachRefusedAnswerSaysWhyAtItsQuestion() async throws {
  let questions = [question(7), question(8), question(9)]
  let app = try await AppFixture.withProfiles(questions: questions)
  let answerTo = { (question: OpenQuestion) in
    app.viewModel.answer(question, with: question.options[0])
  }
  let refused = { app.viewModel.decisions.refused.map { ($0.question.number, $0.failure.reason) } }
  for (number, reason) in [(7, "the disk is full"), (8, "the folder is gone")] {
    app.controller.failures["answer(home \(number) keep-local)"] = AnswerRefused(
      code: "answer-failed", message: reason)
  }
  app.viewModel.setDecisionsOnScreen(true)
  await app.settleDecisions()

  // Another action of the user says nothing about the answers, and they
  // say nothing about it.
  let other = ActionFailure(action: .syncNow, reason: "the profile is paused")
  app.viewModel.state.actionFailure = other
  for question in questions {
    answerTo(question)
  }
  await app.settleDecisions()
  #expect(app.viewModel.decisionsContent == .questions([question(7), question(8)]))
  #expect(refused().elementsEqual([(7, "the disk is full"), (8, "the folder is gone")], by: ==))
  #expect(app.viewModel.state.actionFailure == other)

  app.controller.failures = [:]
  answerTo(question(7))
  #expect(refused().map(\.0) == [8], "the next answer to a question starts with no reason")
  await app.settleDecisions()
  #expect(app.viewModel.decisionsContent == .questions([question(8)]))

  app.viewModel.leaveDecisions()
  #expect(app.viewModel.decisions.refused.isEmpty)
}

@MainActor
@Test
func theCountAndTheWayToThePaneFollowTheProfiles() async throws {
  let app = try await AppFixture.withProfiles(
    questions: [question(1, of: "work"), question(2, of: "work")])
  app.viewModel.panes = [AccessibilityID.Sidebar.overview, AccessibilityID.Sidebar.decisions]
  app.viewModel.selectProfile("home")
  #expect(app.viewModel.openQuestionCount == 0)

  app.viewModel.menuOpened()
  app.viewModel.choose(.stateAction)
  #expect(app.viewModel.selectedPane == AccessibilityID.Sidebar.decisions)
  #expect(app.viewModel.selectedProfile?.id == "work")
  #expect(app.viewModel.openQuestionCount == 2)

  // The count of a daemon that has not taken the change yet is no
  // question of a profile that is switched off.
  app.viewModel.selectProfile("home")
  app.controller.profileList = [home, work].map { profile in
    var off = profile
    off.isEnabled = profile.id != "work"
    return off
  }
  app.controller.statuses = [
    .sample(profiles: [.sample(id: "home"), .sample(id: "work", decisions: 2)])
  ]
  app.controller.questions = []
  try app.writeConfiguration(#"{"language": "en"}"#)
  app.viewModel.healthMonitor.readNow()
  await app.settleDecisions()
  app.viewModel.selectProfile("work")
  #expect(app.viewModel.openQuestionCount == 0)

  // An install that reads no profile any more counts nothing.
  app.controller.profileList = []
  try app.writeConfiguration("{}")
  app.viewModel.healthMonitor.readNow()
  await app.settleDecisions()
  #expect(app.viewModel.openQuestionCount == 0)
}

/// The daemon gives an open question other words under its number: the
/// count stays, and the page of the questions and the menu show the new
/// words.
@MainActor
@Test
func aQuestionThatGetsOtherWordsShowsThemOnItsPageAndInTheMenu() async throws {
  let asked = question(1)
  let app = try await AppFixture.withProfiles([home], questions: [asked])
  let shown = {
    (app.viewModel.decisionsContent, app.viewModel.menuContent.items[.status]?.hint)
  }
  app.viewModel.setDecisionsOnScreen(true)
  await app.settleDecisions()
  #expect(shown() == (.questions([asked]), asked.text))

  var rewritten = asked
  rewritten.text = "Which one stays, of the three?"
  app.controller.questions = [rewritten]
  app.controller.statuses = [
    .sample(profiles: [.sample(id: "home", decisions: 1, decisionsRevision: 2)])
  ]
  app.viewModel.healthMonitor.readNow()
  await app.settleDecisions()

  #expect(shown() == (.questions([rewritten]), rewritten.text))
}

/// "Photos can't sync" is false when the cloud has it twice, because one
/// of the two does sync.
@MainActor
@Test
func aNameThatIsTakenIsNoNameThatCannotSync() throws {
  let app = try AppFixture()
  func words(_ evidence: [String: JSONValue]) -> QuestionWords {
    app.viewModel.words(
      for: OpenQuestion(
        profileId: "home", kind: VaporConstants.Decision.unsyncableName, scope: "path",
        path: "/Users/ada/Drive/photos", text: "From the daemon.", evidence: .object(evidence)))
  }

  #expect(
    words(["side": .string("local")])
      == QuestionWords(
        title: "“photos” can’t sync with this name", detail: "Rename it, or leave it out."))
  #expect(
    words(["side": .string("cloud"), "sharedBy": .string("two folders")])
      == QuestionWords(
        title: "“photos” is in the cloud twice",
        detail: "Rename one of them there. Until then only one of them syncs."))
  #expect(
    words(["side": .string("local"), "takenBy": .string("Photos")])
      == QuestionWords(
        title: "The cloud already has “Photos”",
        detail: "Give “photos” another name, or leave it out."))
}

/// The daemon speaks for every system and every provider. The app names this
/// Mac, and a disk is no cloud.
@MainActor
@Test
func anAnswerNamesThisMacAndTheDisk() throws {
  let app = try AppFixture()
  func titles(_ provider: String) -> [String] {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
        status: .sample(profiles: [.sample(id: "home")]),
        profiles: [SyncProfile(id: "home", name: "Home", providerKind: provider)],
        questions: nil))
    let question = OpenQuestion(
      profileId: "home", kind: VaporConstants.Decision.typeMismatch, scope: "path",
      path: "/Users/ada/Drive/plans", text: "Which one?",
      options: [
        .init(key: VaporConstants.Decision.preferLocal, label: "Keep This Device's Folder"),
        .init(key: VaporConstants.Decision.preferCloud, label: "Keep the Cloud's File"),
        .init(key: "keep-both", label: "Keep Both"),
      ],
      evidence: .object(["local": .string("directory"), "cloud": .string("file")]))
    return question.options.map { app.viewModel.title(of: $0, in: question) }
  }

  #expect(
    titles("filesystem") == ["Keep This Mac’s Folder", "Keep the Disk’s File", "Keep Both"])
  #expect(
    titles("gdrive") == ["Keep This Mac’s Folder", "Keep Google Drive’s File", "Keep Both"])
}
