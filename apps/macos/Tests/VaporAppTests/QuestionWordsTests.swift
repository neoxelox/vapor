import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// What the card and the sheet of a question say, and which answer is where.

private let kinds = VaporConstants.Decision.self

@MainActor
private func viewModel(
  provider: String = "filesystem", questions: [OpenQuestion]? = nil
) throws -> AppShellViewModel {
  let viewModel = try AppFixture().viewModel
  read(viewModel, provider: provider, questions: questions)
  return viewModel
}

@MainActor
private func read(
  _ viewModel: AppShellViewModel, provider: String = "filesystem", questions: [OpenQuestion]?
) {
  viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample(profiles: [.sample(id: "home", decisions: UInt64(questions?.count ?? 0))]),
      profiles: [
        SyncProfile(
          id: "home", name: "Home", providerKind: provider, localRoot: "/Users/sam/Photos",
          cloudRoot: "/cloud/Backup")
      ],
      questions: questions.map { OpenQuestionList(questions: $0) }))
}

private func question(
  _ kind: String, options: [OpenQuestion.Option] = [], evidence: [String: JSONValue] = [:],
  scope: String = "path", text: String = "From the daemon."
) -> OpenQuestion {
  OpenQuestion(
    profileId: "home", number: 7, kind: kind, scope: scope, path: "/Users/sam/Photos/plan.txt",
    text: text, options: options, evidence: .object(evidence))
}

private func version(_ file: String, device: String?, at: Int?) -> JSONValue {
  var fields: [String: JSONValue] = ["file": .string(file)]
  fields["modifiedAtMs"] = at.map { .integer($0) }
  fields["device"] = device.map(JSONValue.string)
  return .object(fields)
}

private func option(_ key: String, _ loss: AnswerLoss = .trash) -> OpenQuestion.Option {
  OpenQuestion.Option(key: key, label: "Label of \(key)", loss: loss)
}

/// The most important warning of a mirror: with an empty folder to copy
/// from, every file of the other side goes.
@MainActor
@Test(
  arguments: [
    (
      "pull-only", "filesystem", "The folder on the disk has nothing to sync",
      "The folder on this Mac becomes a copy of it, so all its files are deleted, "
        + "and you can’t undo this. Is the right disk connected?"
    ),
    (
      "pull-only", "gdrive", "The folder in Google Drive has nothing to sync",
      "The folder on this Mac becomes a copy of it, so all its files are deleted, "
        + "and you can’t undo this. Is it the right folder?"
    ),
    (
      "push-only", "filesystem", "The folder on this Mac has nothing to sync",
      "The folder on the disk becomes a copy of it, so all its files are deleted, "
        + "and you can’t undo this. Is it the right folder?"
    ),
  ])
func anEmptySourceSaysThatEveryFileGoes(
  mode: String, provider: String, title: String, detail: String
) throws {
  let viewModel = try viewModel(provider: provider)
  let asked = question(
    kinds.oneWayMode, options: [option("enable", .permanent)],
    evidence: [
      "mode": .string(mode), "provider": .string(provider), "localRoot": .string("/Users/sam/A"),
      "cloudRoot": .string("/B"), "asksAgain": .string("nothing-syncs"),
    ], scope: "profile")
  let mirror = try #require(asked.mirror)

  #expect(mirror.sourceIsEmpty)
  #expect(viewModel.words(for: asked) == QuestionWords(title: title, detail: detail))
  #expect(viewModel.answerTitle(of: mirror) == "Replace Anyway")
}

@MainActor
@Test
func aMirrorSaysWhichFolderIsReplacedAndWhyItAsksAgain() throws {
  let viewModel = try viewModel()
  func words(_ mode: String, _ reason: String?) -> QuestionWords {
    viewModel.words(
      for: OpenQuestion.Mirror(
        mode: mode, localRoot: "/A", cloudRoot: "/B", provider: "filesystem", asksAgain: reason))
  }

  #expect(
    words("pull-only", nil)
      == QuestionWords(
        title: "Replace the folder on this Mac?",
        detail: "It becomes a copy of the one on the disk. Its other files are deleted, "
          + "and you can’t undo this."))
  #expect(words("push-only", nil).title == "Replace the folder on the disk?")
  #expect(
    words("pull-only", "another-folder").detail?
      .hasPrefix("The folder on the disk isn’t as it was before. It becomes") == true)
  let unread = OpenQuestion.Mirror(
    mode: "pull-only", localRoot: "/A", cloudRoot: "/B", provider: "filesystem",
    asksAgain: "not-all-read")
  #expect(
    viewModel.words(for: unread).detail?.hasPrefix(
      "Vapor couldn’t read all of the folder on the disk, and found nothing to sync in it. "
        + "It becomes") == true)
  #expect(viewModel.answerTitle(of: unread) == "Replace Anyway")
  // A reason of a later build is not hidden either.
  #expect(
    words("push-only", "something-new").detail?
      .hasPrefix("Vapor can’t tell if the folder on this Mac is the right one. It becomes") == true)
}

/// Two full folders met for the first time. The file under the name is the newer one,
/// and "the version of the disk" would name the wrong one of the two.
@MainActor
@Test(arguments: [
  ("older", ["Keep the Newer Version", "Keep the Older Version"], "The newer version"),
  ("replaced", ["Keep the Disk’s Version", "Label of copy.txt"], "On the disk"),
])
func aQuestionSaysWhichVersionIsTheNewerOne(
  device: String, answers: [String], underTheName: String
) throws {
  let viewModel = try viewModel()
  let asked = question(
    kinds.conflict, options: [option("plan.txt"), option("copy.txt")],
    evidence: [
      "versions": .array([
        version("plan.txt", device: nil, at: 2), version("copy.txt", device: device, at: 1),
      ])
    ])
  #expect(asked.options.map { viewModel.title(of: $0, in: asked) } == answers)
  let origins = asked.versions.map { viewModel.origin(of: $0, in: asked) }
  #expect(origins == [underTheName, "The \(device) version"])
}

/// Nothing runs before the button, so the card may propose the version that
/// most people keep.
@MainActor
@Test
func theNewestVersionIsSelectedAtTheStart() throws {
  let viewModel = try viewModel()
  let names = ["plan.txt", "plan (mac).txt", "plan (other).txt"]
  func asked(_ times: [Int?]) -> OpenQuestion {
    question(
      kinds.conflict, options: names.map { option($0) },
      evidence: [
        "versions": .array(
          zip(names, times).map { version($0, device: $0 == names[0] ? nil : "x", at: $1) })
      ])
  }

  #expect(viewModel.choices(of: asked([1, 3, 2])).map(\.key) == names)
  #expect(viewModel.proposal(of: asked([1, 3, 2]))?.key == names[1])
  #expect(viewModel.proposal(of: asked([3, 3, 2]))?.key == names[0], "two of one moment")
  #expect(viewModel.newestVersion(of: asked([nil, 3, 2])) == nil, "nobody knows the time of one")
  #expect(viewModel.answers(to: asked([1, 3, 2])).isEmpty, "the cards have them")
  #expect(viewModel.filesToShow(of: asked([1, 3, 2])).count == 3)
}

@MainActor
@Test
func aFileAgainstAFolderProposesTheFolderAndKeepsBothOnTheSide() throws {
  let viewModel = try viewModel()
  let asked = question(
    kinds.typeMismatch,
    options: [option("keep-both", .nothing), option("prefer-local"), option("prefer-cloud")],
    evidence: ["local": .string("file"), "cloud": .string("directory")])

  #expect(viewModel.proposal(of: asked)?.key == "prefer-cloud")
  #expect(viewModel.answers(to: asked).map(\.key) == ["keep-both"])
  #expect(
    viewModel.words(for: asked)
      == QuestionWords(
        title: "Which one do you want to keep?",
        detail: "“plan.txt” is a file on this Mac and a folder on the disk. "
          + "The other one goes to Trash."))
}

@MainActor
@Test
func filesThatOnlyTheCloudHasAreNamedAndTheMainAnswerIsLast() throws {
  let viewModel = try viewModel(provider: "gdrive")
  func asked(_ names: [String], folders: Set<String> = []) -> OpenQuestion {
    question(
      kinds.cloudOnlyFiles, options: [option("remove"), option("keep", .nothing)],
      evidence: [
        "objects": .array(
          names.map {
            .object([
              "name": .string($0), "kind": .string(folders.contains($0) ? "directory" : "file"),
            ])
          })
      ])
  }
  let three = asked(["Budget", "Notes", "Ideas"])

  #expect(
    viewModel.words(for: three)
      == QuestionWords(
        title: "Remove the files in Google Drive too?",
        detail: "You removed “plan.txt” on this Mac. “Budget” and 2 more are only "
          + "in Google Drive."))
  #expect(viewModel.answers(to: three).map(\.key) == ["keep", "remove"])
  #expect(
    viewModel.answers(to: three).map { viewModel.shortTitle(of: $0, in: three) }
      == ["Keep Them", "Remove Them Too"])
  #expect(viewModel.words(for: asked(["Budget"])).title == "Remove the file in Google Drive too?")

  // A folder can hold more than its name says.
  #expect(
    viewModel.words(for: asked(["Old"], folders: ["Old"]))
      == QuestionWords(
        title: "Remove the folder in Google Drive too?",
        detail: "You removed “plan.txt” on this Mac. “Old” is only in Google Drive. "
          + "The folder goes with all that it holds."))
  #expect(
    viewModel.words(for: asked(["Budget", "Old"], folders: ["Old"])).detail?
      .hasSuffix("1 more are only in Google Drive. The folder goes with all that it holds.")
      == true)
}

/// A build that does not know the kind has no words for it and puts no
/// answer before the others.
@MainActor
@Test
func aKindOfALaterBuildShowsTheTextOfTheDaemon() throws {
  let viewModel = try viewModel()
  let asked = question("something-new", options: [option("a"), option("b")])

  #expect(viewModel.words(for: asked).detail == nil)
  #expect(viewModel.mainAnswer(to: asked) == nil)
  #expect(viewModel.answers(to: asked).map(\.key) == ["a", "b"])
}

/// The daemon puts the whole text of a question into its row of Activity.
@MainActor
@Test
func theRowOfAQuestionHasItsTitleAndNotTheTextOfTheDaemon() throws {
  let asked = question(kinds.unsyncableName, options: [option("skip")], text: "A long text.")
  let viewModel = try viewModel(questions: [asked])
  func row(_ message: String) -> QuestionWords? {
    viewModel.words(
      for: TimelineEvent(
        sequence: 1, profileId: "home", kind: "decision", message: message, timestampMs: 1))
  }

  let message = "A long text. Answer with `vapor decisions resolve 7`."
  #expect(
    row(message)
      == QuestionWords(
        title: "“plan.txt” can’t sync with this name",
        detail: "“plan.txt” waits for your answer"))
  #expect(row("Decision 3 was withdrawn") == nil)

  read(viewModel, questions: nil)
  #expect(row(message)?.detail == "This is settled")
}
