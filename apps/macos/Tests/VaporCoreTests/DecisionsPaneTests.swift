import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore

private func question(
  _ number: Int64, of profile: String = "home", kind: String = "type-mismatch",
  path: String? = nil, evidence: JSONValue = .null
) -> OpenQuestion {
  OpenQuestion(
    profileId: profile, number: number, kind: kind, scope: "path", path: path,
    text: "Question \(number) of \(profile)", evidence: evidence)
}

private func selection(_ profiles: [SyncProfile], on id: String? = nil) -> ProfileSelection {
  var selection = ProfileSelection()
  selection.update(profiles: profiles, states: [], isFinal: true)
  if let id {
    selection.choose(id)
  }
  return selection
}

private let home = SyncProfile(id: "home", name: "Home", providerKind: "filesystem")
private let work = SyncProfile(id: "work", name: "Work", providerKind: "gdrive")

@Test
func thePaneShowsTheQuestionsOfTheSelectedProfileOnly() {
  var pane = DecisionsPane()
  // A kind that this build does not know is a question like each other.
  let ofHome = [question(1), question(2, kind: "a-later-kind")]
  let ofWork = [question(1, of: "work", kind: "conflict")]
  pane.show(OpenQuestionList(questions: ofHome + ofWork))

  #expect(pane.content(for: selection([home, work])) == .questions(ofHome))
  #expect(pane.content(for: selection([home, work], on: "work")) == .questions(ofWork))
}

@Test
func thePaneSaysNoQuestionOnlyWhenTheListSaysIt() {
  let both = selection([home, work])
  var pane = DecisionsPane()
  pane.isOnScreen = true
  #expect(pane.content(for: both) == .reading)

  pane.show(OpenQuestionList(skippedProfiles: ["home"]))
  #expect(pane.content(for: both) == .unreadable(reason: nil))
  #expect(pane.content(for: selection([home, work], on: "work")) == .questions([]))

  pane.listing = .failed(reason: "the command did not answer")
  #expect(pane.content(for: both) == .unreadable(reason: "the command did not answer"))

  // Nothing was asked about these, whatever the last list said.
  var off = home
  off.isEnabled = false
  pane.show(OpenQuestionList())
  #expect(pane.content(for: selection([off])) == .profileIsOff)
  #expect(pane.content(for: selection([])) == .noProfile)
  #expect(pane.content(for: ProfileSelection()) == .reading, "the profiles are not known yet")
}

@Test
func aPaneThatComesBackShowsNoOldList() {
  var pane = DecisionsPane()
  pane.isOnScreen = true
  pane.show(OpenQuestionList(questions: [question(1)]))

  pane.isOnScreen = false
  pane.isOnScreen = true

  #expect(pane.content(for: selection([home])) == .reading)
  #expect(pane.count(of: "home") == 1, "the sidebar keeps the count that was read last")
}

@Test
func theCountFollowsTheListOnTheScreenAndTheStatusWithoutOne() {
  var pane = DecisionsPane()
  pane.count(from: [.sample(id: "home", decisions: 2), .sample(id: "work", decisions: 1)])
  #expect(pane.count(of: "home") == 2)
  #expect(pane.count(of: "work") == 1)
  #expect(pane.count(of: "gone") == 0)

  pane.show(
    OpenQuestionList(questions: [question(1), question(2)], skippedProfiles: ["work"]))
  #expect(pane.count(of: "work") == 1, "a list that could not be read counts nothing")

  // The daemon still counts an answered question until its next tick.
  pane.close(question(1).id)
  pane.count(from: [.sample(id: "home", decisions: 2), .sample(id: "work", decisions: 1)])
  #expect(pane.count(of: "home") == 1)
}

@Test
func aRefusalGoesWithAQuestionThatClosesLater() {
  let refused = { (question: OpenQuestion) in
    DecisionsPane.Refused(
      question: question.id, failure: ActionFailure(action: .answerQuestion, reason: "why"))
  }
  var pane = DecisionsPane()
  pane.show(OpenQuestionList(questions: [question(1)]))
  pane.refused = [refused(question(1))]

  pane.show(OpenQuestionList(questions: [question(1)]))
  #expect(pane.refused.map(\.question) == [question(1).id])
  pane.show(OpenQuestionList(skippedProfiles: ["home"]))
  #expect(pane.refused.map(\.question) == [question(1).id], "unread is not the same as closed")
  // The user took the versions apart in the Finder, for example.
  pane.show(OpenQuestionList())
  #expect(pane.refused.isEmpty)

  // A refusal that closed its question still has to say why.
  pane.refused = [refused(question(2))]
  for _ in 1...2 {
    pane.show(OpenQuestionList())
    #expect(pane.refused == [refused(question(2))])
  }
}

@Test
func aConflictNamesTheFilesOfItsVersions() {
  let version: (String, JSONValue) -> JSONValue = { file, size in
    .object([
      "file": .string(file), "device": .string("studio"), "sizeBytes": size,
      "modifiedAtMs": .number(1_700_000_000_500),
    ])
  }
  let conflict = question(
    1, kind: "conflict", path: "/tmp/sync/plans/trip.txt",
    evidence: .object([
      "versions": .array([
        version("trip.txt", .number(12)), version("trip (from studio).txt", .null), .null,
      ])
    ]))

  #expect(
    conflict.versions == [
      ConflictVersion(
        url: URL(filePath: "/tmp/sync/plans/trip.txt"), device: "studio", sizeBytes: 12,
        modifiedAt: Date(timeIntervalSince1970: 1_700_000_000.5)),
      ConflictVersion(
        url: URL(filePath: "/tmp/sync/plans/trip (from studio).txt"), device: "studio",
        sizeBytes: nil,
        modifiedAt: Date(timeIntervalSince1970: 1_700_000_000.5)),
    ])
  let keep = OpenQuestion.Option(key: "trip (from studio).txt", label: "Keep it")
  let keepAll = OpenQuestion.Option(key: "keep-all", label: "Keep every version")
  #expect(conflict.version(keptBy: keep) == conflict.versions[1])
  #expect(conflict.version(keptBy: keepAll) == nil)

  #expect(question(1, kind: "conflict", path: "/tmp/sync/a.txt").versions.isEmpty)
  #expect(
    question(1, path: "/tmp/sync/a.txt", evidence: conflict.evidence).versions.isEmpty,
    "only a conflict is about versions of one file")
}

/// The settings of a profile can change after the daemon asked, so the
/// mirror comes from the question.
@Test
func aMirrorIsTheOneOfItsQuestion() {
  let evidence = JSONValue.object([
    "mode": .string("push-only"), "localRoot": .string("/Users/ada/Photos"),
    "provider": .string("gdrive"), "cloudRoot": .string("/Photos"),
  ])
  let asked = question(1, kind: VaporConstants.Decision.oneWayMode, evidence: evidence)
  #expect(
    asked.mirror
      == .init(
        mode: "push-only", localRoot: "/Users/ada/Photos", cloudRoot: "/Photos",
        provider: "gdrive"))
  #expect(question(1, kind: VaporConstants.Decision.oneWayMode).mirror == nil)
  #expect(question(1, kind: "conflict", evidence: evidence).mirror == nil)
}
