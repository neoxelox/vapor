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

private func bad(
  _ name: String, to new: String? = "new", side: String = "cloud", why: String = "sign"
) -> JSONValue {
  var fields: [String: JSONValue] = [
    "name": .string(name), "side": .string(side), "why": .string(why), "folder": .bool(false),
    "id": .string("0a"),
  ]
  fields["newName"] = new.map(JSONValue.string) ?? .null
  return .object(fields)
}

/// The title names this Mac only when its disk is what refuses the names, and
/// the line under it says on which side the rename happens.
@MainActor
@Test(
  arguments: [
    (
      [bad("a", why: "disk"), bad("b", why: "disk")],
      "2 names in “plan.txt” can’t be saved on this Mac", "Vapor can rename them in Google Drive"
    ),
    (
      [bad("a", why: "disk")],
      "A name in “plan.txt” can’t be saved on this Mac", "Vapor can rename it in Google Drive"
    ),
    (
      [bad("a", why: "disk"), bad("b")],
      "2 names in “plan.txt” can’t sync", "Vapor can rename them in Google Drive"
    ),
    (
      [bad("a", side: "local"), bad("b", side: "local")],
      "2 names in “plan.txt” can’t sync", "Vapor can rename them on this Mac"
    ),
    (
      [bad("a", side: "local"), bad("b")],
      "2 names in “plan.txt” can’t sync", "Vapor can rename them for you"
    ),
    (
      [bad("a", side: "local"), bad("b", to: nil)],
      "2 names in “plan.txt” can’t sync", "Vapor can rename those on this Mac"
    ),
    (
      [bad("a", to: nil, side: "local"), bad("b", to: nil)],
      "2 names in “plan.txt” can’t sync", "Give them other names, or leave them out"
    ),
    (
      [bad("a", to: nil)],
      "A name in “plan.txt” can’t sync", "Rename it in Google Drive, or leave it out"
    ),
    (
      [bad("a", to: nil, side: "local"), bad("b", to: nil, side: "local")],
      "2 names in “plan.txt” can’t sync", "Rename them on this Mac, or leave them out"
    ),
  ])
func theNamesOfAFolderSayWhereTheyAreAndWhoRefusesThem(
  names: [JSONValue], title: String, detail: String
) throws {
  let viewModel = try viewModel(provider: "gdrive")
  let asked = question(kinds.folderNames, evidence: ["names": .array(names)])

  #expect(viewModel.words(for: asked) == QuestionWords(title: title, detail: detail))
}

@Test
func theNamesOfAFolderStandAsTheFinderSortsThem() {
  let names = ["Invoice 1/10", "Invoice 1/2", "invoice 1/3"]
  let asked = question(kinds.folderNames, evidence: ["names": .array(names.map { bad($0) })])
  #expect(asked.badNames.map(\.name) == ["Invoice 1/2", "invoice 1/3", "Invoice 1/10"])
}

@MainActor
@Test
func theRenameIsTheMainAnswerAndOneThatIsNotThereIsNoAnswer() throws {
  let viewModel = try viewModel()
  let rename = [option("rename", .nothing), option("skip", .nothing)]
  func asked(_ kind: String, _ options: [OpenQuestion.Option]) -> OpenQuestion {
    question(
      kind, options: options,
      evidence: ["names": .array([bad("a", side: "local")]), "newName": .string("plan 2.txt")])
  }

  for kind in [kinds.folderNames, kinds.unsyncableName] {
    #expect(viewModel.answers(to: asked(kind, rename)).map(\.key) == ["skip", "rename"])
    #expect(viewModel.mainAnswer(to: asked(kind, rename))?.key == "rename")
  }
  // The folder, where the user gives the names by hand.
  #expect(
    viewModel.filesToShow(of: asked(kinds.folderNames, [option("skip", .nothing)])).count == 1)
  #expect(
    viewModel.filesToShow(
      of: question(kinds.folderNames, evidence: ["names": .array([bad("a")])])
    ).isEmpty)
}

@MainActor
@Test
func aNameThatIsTakenThereShowsTheNewOne() throws {
  let asked = question(
    kinds.unsyncableName,
    evidence: ["takenBy": .string("Plan.txt"), "newName": .string("plan 2.txt")])

  #expect(
    try viewModel().words(for: asked).detail == "Vapor can rename “plan.txt” to “plan 2.txt”")
}

@MainActor
@Test
func aNameWithTheEndOfALineStaysInItsLine() throws {
  #expect(try viewModel().inOneLine("a\u{0}b\nc é.txt") == "a\\0b\\nc é.txt")
}

private func device(
  _ name: String, isThis: Bool = false, on branch: String? = "main",
  subject: String = "Fix the login", at time: Int? = 1, staged: Bool = true,
  commit: String? = "0123456789abcdef", isWhole: Bool = true
) -> JSONValue {
  .object([
    "name": .string(name), "thisDevice": .bool(isThis),
    "branch": branch.map(JSONValue.string) ?? .null,
    "commit": commit.map(JSONValue.string) ?? .null,
    "subject": .string(subject), "committedAt": time.map { .integer($0) } ?? .null,
    "staged": .bool(staged), "isWhole": .bool(isWhole),
  ])
}

private func repository(
  _ devices: [JSONValue], path: String = "/Users/sam/Code/app/.git",
  loss: AnswerLoss = .trash, more: [String: JSONValue] = [:]
) -> OpenQuestion {
  let evidence: [String: JSONValue] = [
    "devices": .array(devices), "merge": .string("git merge mac-studio/main"),
    "mergeEnds": .bool(true),
  ]
  return OpenQuestion(
    profileId: "home", number: 7, kind: kinds.repository, scope: "path", path: path,
    text: "From the daemon.", options: [option("macbook-air", loss), option("mac-studio", loss)],
    evidence: .object(evidence.merging(more) { $1 }))
}

@MainActor
@Test
func aRepositoryOfTwoDevicesHasItsNameAndOneButtonForEachDevice() throws {
  let viewModel = try viewModel()
  let here = device("macbook-air", isThis: true)
  let asked = repository([here, device("mac-studio", at: 2)])

  #expect(
    viewModel.words(for: asked)
      == QuestionWords(
        title: "“app” was changed on two devices",
        detail: "No commit is lost, only what is staged on the other one"))
  #expect(
    viewModel.answers(to: asked).map { viewModel.shortTitle(of: $0, in: asked) }
      == ["Use This Mac", "Label of mac-studio"])
  // Vapor cannot know which one a person wants.
  #expect(viewModel.mainAnswer(to: asked) == nil && viewModel.proposal(of: asked) == nil)
  #expect(
    viewModel.questionSentence(
      kind: asked.kind, path: asked.path, count: 1, providerKind: "filesystem")
      == "“app” was changed on two devices")
  // A submodule has its data in the repository around it.
  let submodule = repository([here], path: "/Users/sam/Code/app/.git/modules/lib")
  #expect(viewModel.words(for: submodule).title == "“lib” was changed on two devices")
}

@MainActor
@Test
func aDeviceOfARepositorySaysWhatItHasAndTheLaterOneIsNewer() throws {
  let viewModel = try viewModel()
  let asked = repository([
    device("macbook-air", isThis: true, at: 60_000),
    device("mac-studio", on: nil, subject: "", at: 120_000),
  ])
  let (here, there) = (asked.devices[0], asked.devices[1])

  #expect(viewModel.title(of: here) == "This Mac" && viewModel.title(of: there) == "mac-studio")
  #expect(viewModel.commit(of: here) == "Fix the login")
  #expect(viewModel.commit(of: there) == "Commit 0123456")
  #expect(viewModel.facts(of: here, in: asked).hasPrefix("main · "))
  #expect(viewModel.facts(of: there, in: asked).hasPrefix("No branch · "))
  #expect(viewModel.newestDevice(of: asked) == there)
  for times: [Int?] in [[1, 1], [1, nil]] {
    let unknown = repository([device("a", at: times[0]), device("b", at: times[1])])
    #expect(viewModel.newestDevice(of: unknown) == nil)
  }
}

/// The daemon offers no answer or one, and the card says why.
@MainActor
@Test
func aRepositoryWithoutBothAnswersSaysWhy() throws {
  let viewModel = try viewModel()
  let here = device("macbook-air", isThis: true)
  var away = repository([here, device("mac-studio", isWhole: false)])
  away.options = []

  #expect(viewModel.answers(to: away).isEmpty)
  #expect(
    viewModel.words(for: away).detail == "You can choose when mac-studio has sent all its commits")
  #expect(viewModel.commit(of: away.devices[1]) == "Fix the login")
  #expect(viewModel.facts(of: away.devices[1], in: away) == "main · A commit is not here yet")
  let merging = repository([here, device("mac-studio")], more: ["open": .string("a merge")])
  #expect(
    viewModel.facts(of: merging.devices[0], in: merging) == "main · A merge or rebase is open")
  #expect(viewModel.facts(of: merging.devices[1], in: merging).hasSuffix(" · staged"))
}

@MainActor
@Test
func theCardOfARepositorySaysOnlyWhatIsTrueForIt() throws {
  let viewModel = try viewModel()
  let clean = [
    device("macbook-air", isThis: true, staged: false), device("mac-studio", staged: false),
  ]
  let plain = repository(clean)
  #expect(viewModel.words(for: plain).detail == "No commit is lost")
  #expect(!viewModel.facts(of: plain.devices[0], in: plain).contains("staged"))
  #expect(
    viewModel.mergeSteps(of: plain) == "To keep the work of both, commit all files, then run this")

  let more = repository(clean, more: ["othersDiffer": .bool(true), "mergeEnds": .bool(false)])
  #expect(
    viewModel.words(for: more).detail
      == "Other branches, tags, or stashes differ too. No commit is lost.")
  #expect(
    viewModel.mergeSteps(of: more)
      == "To keep the work of both, commit all files, run this, then use this Mac")

  let empty = repository([device("macbook-air", isThis: true, subject: "", commit: nil)])
  #expect(viewModel.commit(of: empty.devices[0]) == "No commit")
}

@MainActor
@Test
func anAnswerForARepositoryNamesTheDeviceWhoseStagedFilesGo() throws {
  let viewModel = try viewModel()
  let devices = [device("macbook-air", isThis: true), device("mac-studio")]
  let asked = repository(devices)
  #expect(!asked.options.contains { viewModel.asksAgain(for: $0, in: asked) })
  let forGood = repository(devices, loss: .permanent)
  #expect(forGood.options.allSatisfy { viewModel.asksAgain(for: $0, in: forGood) })
  #expect(
    forGood.options.map { viewModel.confirmation(of: .init(question: forGood, option: $0)) } == [
      "What is staged on mac-studio is no longer staged. You can’t undo this.",
      "What is staged on this Mac is no longer staged. You can’t undo this.",
    ])
}

private func twins(
  _ name: String, folders: [Bool] = [false, false], why: String? = nil, at times: [Int] = [2, 1]
) -> JSONValue {
  let objects = zip(folders, times).enumerated().map { index, object in
    JSONValue.object([
      "folder": .bool(object.0), "sizeBytes": .integer(3), "modifiedAtMs": .integer(object.1),
      "newName": index == 0 ? .null : .string("\(name) (2)"),
    ])
  }
  return .object([
    "name": .string(name), "objects": .array(objects), "why": why.map(JSONValue.string) ?? .null,
  ])
}

/// Two files of one name are two cards. Nothing is selected, because both can stay, and that is
/// the main answer until a click selects one.
@MainActor
@Test
func twoCloudFilesOfOneNameProposeToKeepBoth() throws {
  let viewModel = try viewModel(provider: "gdrive")
  let options = [
    option("keep-both", .nothing), option("keep-1"), option("keep-2"), option("skip", .nothing),
  ]
  func asked(_ why: String?) -> OpenQuestion {
    question(
      kinds.folderTwins, options: options,
      evidence: ["twins": .array([twins("notes.txt", why: why)])])
  }

  let one = asked(nil)
  #expect(viewModel.choices(of: one).map(\.key) == ["keep-1", "keep-2"])
  #expect(viewModel.proposal(of: one) == nil)
  #expect(viewModel.answers(to: one).map(\.key) == ["skip", "keep-both"])
  #expect(viewModel.mainAnswer(to: one)?.key == "keep-both")
  #expect(options[1...2].map(viewModel.isOnThisMac) == [true, false])
  #expect(
    viewModel.words(for: one)
      == QuestionWords(
        title: "Two files are named “notes.txt”",
        detail: "Both are in “plan.txt” in Google Drive"))
  #expect(
    viewModel.words(for: asked("shared")).detail
      == "Both are in “plan.txt” in Google Drive. They are equal, but one is shared.")

  // Each file says what the main button does with it.
  func outcomes(_ question: OpenQuestion, _ selected: OpenQuestion.Option?) -> [String?] {
    options[1...2].map { viewModel.outcome(ofTwinKeptBy: $0, selected: selected, in: question) }
  }
  #expect(outcomes(one, nil) == [nil, "Becomes “notes.txt (2)”"])
  #expect(outcomes(one, options[1]) == [nil, "Goes to Trash in Google Drive"])
  #expect(outcomes(one, options[2]) == ["Goes to Trash in Google Drive", nil])
  #expect(!viewModel.asksAgain(for: options[1], in: one), "the card says where it goes")

  // Google Drive lets only the owner put a file into the trash, so the other file says it.
  #expect(
    viewModel.words(for: asked("of-somebody-else")).detail
      == "Both are in “plan.txt” in Google Drive. "
      + "They are equal, but one belongs to somebody else.")
  #expect(
    viewModel.words(for: asked("refused")).detail
      == "Both are in “plan.txt” in Google Drive. "
      + "Google Drive didn’t let Vapor remove one of them.")
  for why in ["of-somebody-else", "refused"] {
    #expect(outcomes(asked(why), options[1]) == [nil, "Goes to Trash if you own it"])
    #expect(outcomes(asked(why), options[2]) == ["Goes to Trash if you own it", nil])
  }
}

/// Three of one name are not "twice", and not "both".
@MainActor
@Test
func threeOfOneNameAreCounted() throws {
  let viewModel = try viewModel(provider: "gdrive")
  func asked(folders: [Bool]) -> OpenQuestion {
    question(
      kinds.folderTwins, options: [option("keep-both", .nothing), option("skip", .nothing)],
      evidence: ["twins": .array([twins("notes.txt", folders: folders, at: [1, 2, 3])])])
  }
  #expect(
    viewModel.words(for: asked(folders: [false, false, false]))
      == QuestionWords(
        title: "3 files are named “notes.txt”", detail: "All are in “plan.txt” in Google Drive"))
  #expect(
    viewModel.words(for: asked(folders: [true, true, true])).title
      == "3 items are named “notes.txt”")
}

/// Several names are a list. The answer that removes a file of each asks one more time and says
/// how many go.
@MainActor
@Test
func theNewerOfEachNameSaysHowManyFilesGo() throws {
  let viewModel = try viewModel(provider: "gdrive")
  let options = [option("keep-both", .nothing), option("keep-newest"), option("skip", .nothing)]
  let asked = question(
    kinds.folderTwins, options: options,
    evidence: [
      "twins": .array([
        twins("a.txt"), twins("b.txt", folders: [false, false, false], at: [1, 2, 3]),
      ])
    ])

  #expect(viewModel.choices(of: asked).isEmpty)
  #expect(viewModel.answers(to: asked).map(\.key) == ["skip", "keep-newest", "keep-both"])
  #expect(
    viewModel.words(for: asked)
      == QuestionWords(
        title: "2 names in “plan.txt” are used more than once",
        detail: "Keep both of each in Google Drive, or only the newer one"))
  #expect(viewModel.asksAgain(for: options[1], in: asked))
  #expect(!viewModel.asksAgain(for: options[0], in: asked))
  #expect(
    viewModel.confirmation(of: .init(question: asked, option: options[1]))
      == "3 older files go to Trash in Google Drive")
  #expect(
    viewModel.confirmTitle(of: .init(question: asked, option: options[1])) == "Keep Newer",
    "it has to fit on the button")
}

/// With a folder in it no answer removes anything, and in a mirror none changes the cloud.
@MainActor
@Test
func twoFoldersOfOneNameGetANumberAndAMirrorOnlyLeavesThem() throws {
  let viewModel = try viewModel(provider: "gdrive")
  let evidence = ["twins": JSONValue.array([twins("docs", folders: [true, true])])]
  let two = question(
    kinds.folderTwins, options: [option("keep-both", .nothing), option("skip", .nothing)],
    evidence: evidence)
  let mirror = question(
    kinds.folderTwins, options: [option("skip", .nothing)], evidence: evidence)

  #expect(viewModel.choices(of: two).isEmpty)
  #expect(
    viewModel.words(for: two)
      == QuestionWords(
        title: "Two folders are named “docs”", detail: "Both are in “plan.txt” in Google Drive"))
  #expect(
    viewModel.words(for: mirror).detail
      == "Both are in “plan.txt” in Google Drive. "
      + "Give each a name of its own there, or leave them out.")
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
