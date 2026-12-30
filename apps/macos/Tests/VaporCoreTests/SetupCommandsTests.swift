import Foundation
import Testing

@testable import VaporCore

// The commands of the setup of a profile: what each one gives the CLI,
// and how its answer reads. The shapes mirror the JSON locks of
// core/cli/src/commands/{providers,auth,check,folders,init,profiles}.rs.

/// Answers each command with what a test set for its first two
/// arguments, and keeps what each one got on its standard input.
final class SetupCLIRunner: VaporCLIRunning, @unchecked Sendable {
  struct Answer {
    var standardOutput: String
    var exitCode: Int32 = 0
  }

  var answers: [String: Answer] = [:]
  var invocations: [[String]] = []
  var inputs: [[String: String]] = []

  func run(arguments: [String]) throws -> VaporCLIResult {
    try run(arguments: arguments, input: nil, timeoutSeconds: 0, cancellation: .init())
  }

  func run(
    arguments: [String], input: Data?, timeoutSeconds _: Int, cancellation _: VaporCLICancellation
  ) throws -> VaporCLIResult {
    invocations.append(arguments)
    if let input {
      inputs.append(
        (try JSONSerialization.jsonObject(with: input) as? [String: String]) ?? [:])
    }
    let answer = answers[arguments.prefix(2).joined(separator: " ")] ?? Answer(standardOutput: "")
    return VaporCLIResult(
      exitCode: answer.exitCode, standardOutput: answer.standardOutput, standardError: "")
  }
}

@Test
func theProvidersComeFromTheCLIWithWhatEachNeeds() throws {
  // A cloud folder on this Mac shows whole, as the local one does.
  let runner = SetupCLIRunner()
  runner.answers["providers --json"] = .init(
    standardOutput: """
      {"providers":[
        {"id":"filesystem","name":"Filesystem","signIn":false,"available":true,
         "cloudRoot":"~/cloud/Vapor","cloudOnDevice":true},
        {"id":"gdrive","name":"Google Drive","signIn":true,"available":false,
         "reason":"this build has no Google client","cloudRoot":"/Vapor","cloudOnDevice":false}],
       "default":"filesystem"}
      """)
  let controller = VaporCLIServiceController(runner: runner)

  #expect(
    try controller.providers() == [
      ProviderChoice(
        id: "filesystem", name: "Filesystem",
        suggestedCloudFolder: ("~/cloud/Vapor" as NSString).expandingTildeInPath,
        cloudOnDevice: true),
      ProviderChoice(
        id: "gdrive", name: "Google Drive", needsSignIn: true,
        unavailableReason: "this build has no Google client", suggestedCloudFolder: "/Vapor"),
    ])
}

@Test
func aSignInThatWaitsForItsProfileIsRead() throws {
  let runner = SetupCLIRunner()
  runner.answers["auth status"] = .init(
    standardOutput: """
      {"profiles":[{"profileId":"work","provider":"gdrive","state":"signed-in"}],
       "pending":[{"profileId":"photos","provider":"gdrive"}],
       "switching":[{"profileId":"home","provider":"gdrive"}]}
      """)
  let controller = VaporCLIServiceController(runner: runner)

  // One for a profile that comes, and one for the change of a provider.
  #expect(
    try controller.pendingSignIns() == [
      PendingSignIn(profileId: "photos", provider: "gdrive"),
      PendingSignIn(profileId: "home", provider: "gdrive"),
    ])
  #expect(runner.invocations == [["auth", "status", "--json"]])
}

@Test
func eachPathGoesOnTheStandardInputAndNeverAsAnArgument() throws {
  let runner = SetupCLIRunner()
  runner.answers["profiles check"] = .init(standardOutput: #"{"problems":[]}"#)
  runner.answers["folders list"] = .init(
    standardOutput:
      #"{"provider":"gdrive","path":"/","parent":null,"folders":[],"truncated":false}"#)
  let controller = VaporCLIServiceController(runner: runner)
  // A name as macOS gives it, with its accent composed.
  let local = "/Users/mary/Caf\u{e9}"

  _ = try controller.check(ProfileCheckRequest(provider: "gdrive", local: local, mode: "two-way"))
  _ = try controller.folders(provider: "gdrive", profile: "work", path: "/Caf\u{e9}")
  _ = try controller.folders(provider: "gdrive", profile: nil, path: nil)

  #expect(
    runner.invocations == [
      ["profiles", "check", "--stdin", "--json"],
      ["folders", "list", "--stdin", "--json"],
      ["folders", "list", "--stdin", "--json"],
    ])
  #expect(
    runner.inputs == [
      ["provider": "gdrive", "local": local, "mode": "two-way"],
      ["provider": "gdrive", "profile": "work", "path": "/Caf\u{e9}"],
      ["provider": "gdrive"],
    ], "a key that is not set is left out")
  #expect(runner.inputs[0]["local"]?.unicodeScalars.count == local.unicodeScalars.count)
}

@Test
func aCheckGivesEachFolderAndTheProblemsOfEachStep() throws {
  let runner = SetupCLIRunner()
  runner.answers["profiles check"] = .init(
    standardOutput: """
      {"id":"photos",
       "local":{"path":"/Users/mary/Vapor","state":"exists","sharedWith":["work"]},
       "cloud":{"path":"/Vapor","state":"unchecked",
                "unchecked":{"code":"unreachable","message":"no route to the cloud"}},
       "problems":[{"code":"folder-overlap","folder":"local","message":"inside another"},
                   {"code":"folder-new-kind","folder":"elsewhere","message":"unknown"}]}
      """)
  let controller = VaporCLIServiceController(runner: runner)

  let check = try controller.check(ProfileCheckRequest(name: "Photos"))

  #expect(runner.inputs == [["name": "Photos"]])
  #expect(check.id == "photos")
  #expect(
    check.local
      == CheckedFolder(path: "/Users/mary/Vapor", state: .exists, sharedWith: ["work"]))
  #expect(
    check.cloud
      == CheckedFolder(
        path: "/Vapor", state: .unchecked,
        uncheckedBecause: CommandRefusal(code: "unreachable", message: "no route to the cloud")))
  #expect(
    check.problems == [
      FolderProblem(code: "folder-overlap", folder: .local, message: "inside another")
    ],
    "a problem of a step that the app does not know has no screen to show it on")
}

@Test
func aFolderThatMacOSKeepsVaporOutOfIsNoProblemAsInVaporInit() throws {
  let runner = SetupCLIRunner()
  runner.answers["profiles check"] = .init(
    standardOutput: """
      {"local":{"path":"/Users/mary/Documents/Vapor","state":"refused"},
       "cloud":{"path":"/Users/mary/Desktop/Cloud","state":"refused"},
       "problems":[
         {"code":"folder-refused","folder":"local",
          "message":"the system does not let Vapor into /Users/mary/Documents/Vapor"},
         {"code":"folder-refused","folder":"cloud",
          "message":"the system does not let Vapor into /Users/mary/Desktop/Cloud"},
         {"code":"folder-overlap","folder":"cloud","message":"inside another"}]}
      """)
  let controller = VaporCLIServiceController(runner: runner)

  let check = try controller.check(
    ProfileCheckRequest(
      provider: "filesystem", local: "/Users/mary/Documents/Vapor",
      cloud: "/Users/mary/Desktop/Cloud"))

  #expect(check.local?.state == .refused)
  #expect(check.cloud?.state == .refused)
  #expect(
    check.problems == [
      FolderProblem(code: "folder-overlap", folder: .cloud, message: "inside another")
    ], "the state says refused, and the other problems stay")
}

@Test
func aFolderListGivesItsLevelAndTheFoldersThatCannotBeChosen() throws {
  let runner = SetupCLIRunner()
  runner.answers["folders list"] = .init(
    standardOutput: """
      {"provider":"gdrive","path":"/Photos","parent":"/",
       "folders":[{"name":"2024","path":"/Photos/2024","sameName":1},
                  {"name":"a/b","path":null,"sameName":1},
                  {"name":"Trips","path":"/Photos/Trips","sameName":2}],
       "truncated":true}
      """)
  let controller = VaporCLIServiceController(runner: runner)

  #expect(
    try controller.folders(provider: "gdrive", profile: nil, path: "/Photos")
      == CloudFolderListing(
        path: "/Photos", parent: "/",
        folders: [
          .init(name: "2024", path: "/Photos/2024"),
          .init(name: "a/b", path: nil),
          .init(name: "Trips", path: "/Photos/Trips", sameName: 2),
        ],
        truncated: true))
}

@Test
func aRefusedLookKeepsItsCode() {
  let runner = SetupCLIRunner()
  runner.answers["folders list"] = .init(
    standardOutput: #"{"code":"unreachable","message":"no route to Google Drive"}"#, exitCode: 1)
  let controller = VaporCLIServiceController(runner: runner)

  #expect {
    try controller.folders(provider: "gdrive", profile: nil, path: nil)
  } throws: {
    guard case .refused(_, let code, let reason) = $0 as? VaporCLIServiceError else {
      return false
    }
    return code == "unreachable" && reason == "no route to Google Drive"
  }
}

@Test
func theSignInOfANewProfileNamesItsProviderAndItsId() throws {
  let runner = SetupCLIRunner()
  runner.answers["auth login"] = .init(
    standardOutput: #"{"profileId":"default","provider":"gdrive","state":"signed-in"}"#)
  runner.answers["auth account"] = .init(
    standardOutput: #"{"profileId":"photos","provider":"gdrive","email":"mary@example.com"}"#)
  runner.answers["auth logout"] = .init(standardOutput: #"{"profileId":"photos","removed":true}"#)
  let controller = VaporCLIServiceController(runner: runner)

  try controller.signIn(provider: "gdrive", profile: nil, cancellation: .init())
  try controller.signIn(provider: "gdrive", profile: "photos", cancellation: .init())
  #expect(try controller.account(profile: "photos", provider: nil).email == "mary@example.com")
  #expect(
    try controller.account(profile: "photos", provider: "gdrive").email == "mary@example.com")
  #expect(try controller.signOut(profile: "photos", provider: nil))
  #expect(try controller.signOut(profile: "photos", provider: "gdrive"))

  #expect(
    runner.invocations == [
      ["auth", "login", "--provider", "gdrive", "--browser", "--json"],
      ["auth", "login", "--provider", "gdrive", "--profile", "photos", "--browser", "--json"],
      ["auth", "account", "--profile", "photos", "--json"],
      ["auth", "account", "--profile", "photos", "--provider", "gdrive", "--json"],
      ["auth", "logout", "--profile", "photos", "--json"],
      ["auth", "logout", "--profile", "photos", "--provider", "gdrive", "--json"],
    ])
}

@Test
func aProviderWithNoAccountHasNoAddress() throws {
  let runner = SetupCLIRunner()
  runner.answers["auth account"] = .init(
    standardOutput: #"{"profileId":"default","provider":"filesystem","email":null}"#)

  #expect(
    try VaporCLIServiceController(runner: runner).account(profile: nil, provider: nil)
      == SignedInAccount())
  #expect(runner.invocations == [["auth", "account", "--json"]])
}

@Test
func theAccountCommandGivesThePictureToo() throws {
  let runner = SetupCLIRunner()
  runner.answers["auth account"] = .init(
    standardOutput:
      #"{"profileId":"work","provider":"gdrive","email":null,"picture":"/v/state/pictures/work.1.png"}"#
  )
  #expect(
    try VaporCLIServiceController(runner: runner).picture(profile: "work")
      == "/v/state/pictures/work.1.png")
  #expect(runner.invocations == [["auth", "account", "--profile", "work", "--json"]])
}

@Test
func theReportOfInitIsReadAlsoWhenAStepWaits() throws {
  let runner = SetupCLIRunner()
  runner.answers["init --stdin"] = .init(
    standardOutput: """
      {"initialized":false,
       "steps":[{"step":"profile","state":"waits","detail":"the mode waits"},
                {"step":"sign-in","state":"not-needed"},
                {"step":"service","state":"done"}],
       "profiles":[{"id":"default","name":"","provider":"filesystem","localRoot":"/a",
                    "cloudRoot":"/b","syncMode":"pull-only","enabled":true}],
       "question":{"profileId":"default","id":1,"mark":"m1","kind":"one-way-mode",
                   "scope":"profile","path":null,"question":"Mirror the cloud?",
                   "options":[{"key":"enable","label":"Enable","loss":"permanent"}],
                   "evidence":{},"createdAtMs":5}}
      """, exitCode: 1)
  let controller = VaporCLIServiceController(runner: runner)

  let report = try controller.initialize(
    NewProfile(provider: "filesystem", local: "/a", cloud: "/b", mode: "pull-only"),
    startAtLogin: false)

  #expect(runner.invocations == [["init", "--stdin", "--auto-launch", "off", "--json"]])
  #expect(
    runner.inputs == [
      ["provider": "filesystem", "local": "/a", "cloud": "/b", "mode": "pull-only"]
    ],
    "the first profile has no id and no name")
  _ = try controller.initialize(
    NewProfile(
      provider: "filesystem", local: "/a", cloud: "/b", mode: "pull-only", hasFastFirstSync: false),
    startAtLogin: false)
  #expect(
    runner.invocations.last == [
      "init", "--stdin", "--auto-launch", "off", "--json", "--fast-first-sync", "off",
    ])
  #expect(!report.initialized)
  #expect(report.profileId == "default")
  #expect(report.step("profile")?.state == "waits")
  #expect(report.step("service")?.state == "done")
  #expect(report.question?.number == 1)
  #expect(report.question?.mark == "m1")
}

@Test
func aStartThatIsRefusedSaysWhy() {
  let runner = SetupCLIRunner()
  runner.answers["init --stdin"] = .init(
    standardOutput: #"{"code":"folder-overlap","message":"the folders are inside each other"}"#,
    exitCode: 1)
  let controller = VaporCLIServiceController(runner: runner)

  #expect {
    try controller.initialize(
      NewProfile(provider: "filesystem", local: "/a", cloud: "/a/b", mode: "two-way"),
      startAtLogin: true)
  } throws: {
    guard case .refused(_, let code, _) = $0 as? VaporCLIServiceError else {
      return false
    }
    return code == "folder-overlap"
  }
}

@Test
func anAddedProfileHasItsIdAndTheQuestionOfItsMode() throws {
  let runner = SetupCLIRunner()
  runner.answers["profiles add"] = .init(
    standardOutput: """
      {"profile":{"id":"photos","name":"Photos"},"oneWay":"asks",
       "question":{"profileId":"photos","id":3,"mark":"m3","kind":"one-way-mode",
                   "scope":"profile","path":null,"question":"Mirror the cloud?",
                   "options":[{"key":"enable","label":"Enable","loss":"permanent"}],
                   "evidence":{},"createdAtMs":5}}
      """)
  let controller = VaporCLIServiceController(runner: runner)

  let added = try controller.add(
    NewProfile(
      id: "photos", name: "Photos", provider: "gdrive", local: "/a", cloud: "/b",
      mode: "pull-only"))

  #expect(added.id == "photos")
  #expect(added.question?.profileId == "photos")
  #expect(added.question?.number == 3)
  #expect(added.question?.mark == "m3")
  #expect(
    runner.inputs == [
      [
        "id": "photos", "name": "Photos", "provider": "gdrive", "local": "/a", "cloud": "/b",
        "mode": "pull-only",
      ]
    ])
  #expect(runner.invocations == [["profiles", "add", "--stdin", "--json"]])
  _ = try controller.add(
    NewProfile(
      id: "photos", provider: "gdrive", local: "/a", cloud: "/b", mode: "two-way",
      hasFastFirstSync: false))
  #expect(
    runner.invocations.last == [
      "profiles", "add", "--stdin", "--json", "--fast-first-sync", "off",
    ])
}

@Test
func aBootstrapWithNoProfileRegistersNothing() throws {
  let runner = SetupCLIRunner()
  runner.answers["service bootstrap"] = .init(standardOutput: #"{"result":"not-set-up"}"#)

  #expect(try VaporCLIServiceController(runner: runner).bootstrap() == .notSetUp)
}
