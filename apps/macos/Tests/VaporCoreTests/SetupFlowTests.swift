import Testing

@testable import VaporCore

// The steps of the setup: their order for each provider, what each
// screen needs before Continue, and the answers that a later choice
// made old.

private let filesystem = ProviderChoice(
  id: "filesystem", name: "Filesystem", suggestedCloudFolder: "/Users/mary/cloud/Vapor",
  cloudOnDevice: true)
private let drive = ProviderChoice(
  id: "gdrive", name: "Google Drive", needsSignIn: true, suggestedCloudFolder: "/Vapor")
private let unavailable = ProviderChoice(
  id: "other", name: "Other", unavailableReason: "not in this build")

private func firstRun(pending: [PendingSignIn] = []) -> SetupFlow {
  var flow = SetupFlow(purpose: .firstRun, suggestedLocalFolder: "/Users/mary/Vapor")
  flow.take(providers: [filesystem, drive, unavailable], pending: pending)
  return flow
}

private func found(_ path: String, _ state: CheckedFolder.State = .new) -> ProfileCheck {
  ProfileCheck(local: CheckedFolder(path: path, state: state))
}

private func foundPair(
  _ local: String, _ cloud: String, problems: [FolderProblem] = []
) -> ProfileCheck {
  ProfileCheck(
    local: CheckedFolder(path: local, state: .exists),
    cloud: CheckedFolder(path: cloud, state: .new), problems: problems)
}

/// A first run with `provider`, at the cloud folder, with both folders
/// usable.
private func atTheCloudFolder(of provider: ProviderChoice) -> SetupFlow {
  var flow = firstRun()
  flow.choose(provider: provider.id)
  flow.goOn()
  if provider.needsSignIn {
    flow.signInEnded(.signedIn(account: "mary@example.com"))
    flow.goOn()
  }
  flow.setLocal("/Users/mary/Vapor")
  flow.take(.success(found("/Users/mary/Vapor")), ofLocal: "/Users/mary/Vapor")
  flow.goOn()
  flow.setCloud(provider.suggestedCloudFolder)
  flow.take(
    .success(foundPair("/Users/mary/Vapor", provider.suggestedCloudFolder)),
    ofCloud: provider.suggestedCloudFolder, local: "/Users/mary/Vapor", mode: flow.mode)
  return flow
}

@Test
func theSignInComesOnlyForAProviderWithAnAccount() {
  var flow = firstRun()
  #expect(flow.screen == .provider)
  #expect(flow.screens == [.provider, .localFolder, .cloudFolder, .start])
  #expect(!flow.canContinue, "no provider is chosen for the user")

  flow.choose(provider: unavailable.id)
  #expect(!flow.canContinue, "a provider that this build cannot use")

  flow.choose(provider: drive.id)
  #expect(flow.screens == [.provider, .signIn, .localFolder, .cloudFolder, .start])
  flow.goOn()
  #expect(flow.screen == .signIn)
  #expect(!flow.canContinue)

  for outcome: SetupFlow.SignIn in [.waitsForBrowser, .refused, .timedOut, .needed, .failed("x")] {
    flow.signInEnded(outcome)
    #expect(!flow.canContinue, "\(outcome)")
  }
  flow.signInEnded(.signedIn(account: nil))
  #expect(flow.canContinue)
  flow.take(account: "mary@example.com")
  #expect(flow.signIn == .signedIn(account: "mary@example.com"))
}

@Test
func anAddedProfileIsNamedFirstAndTheCheckOfTheNameGivesItsId() {
  var flow = SetupFlow(purpose: .addProfile, suggestedLocalFolder: "/Users/mary/Vapor")
  flow.name = "  "
  #expect(flow.screens.first == .name)
  #expect(!flow.canContinue, "a name of spaces")
  #expect(!flow.canGoBack, "the first screen")

  flow.name = "Photos 2024"
  #expect(flow.canContinue)
  flow.begin()
  #expect(!flow.canContinue, "the check of the name runs")
  flow.take(profileId: "photos-2024")
  #expect(flow.screen == .provider)
  #expect(flow.profileId == "photos-2024")
}

@Test
func backKeepsEveryChoice() {
  var flow = atTheCloudFolder(of: drive)
  flow.setMode(VaporConstants.SyncModes.pullOnly)

  flow.goBack()
  flow.goBack()
  flow.goBack()
  #expect(flow.screen == .provider)
  #expect(flow.providerId == drive.id)
  #expect(flow.signIn == .signedIn(account: "mary@example.com"))
  #expect(flow.chosenLocal == "/Users/mary/Vapor")
  #expect(flow.cloudPath == "/Vapor")
  #expect(flow.mode == VaporConstants.SyncModes.pullOnly)
  flow.goBack()
  #expect(flow.screen == .provider, "there is no screen before the first one")
}

@Test
func aFolderIsUsableOnlyWithAnAnswerThatHasNoProblem() throws {
  var flow = firstRun()
  flow.choose(provider: filesystem.id)
  flow.goOn()
  #expect(flow.screen == .localFolder)
  let checks = flow.setLocal("/Users/mary/Vapor")
  #expect(checks, "a folder with no answer yet is checked")
  #expect(!flow.canContinue, "the check runs")

  let overlap = FolderProblem(code: "folder-overlap", folder: .local, message: "inside")
  flow.take(
    .success(
      ProfileCheck(
        local: CheckedFolder(path: "/Users/mary/Vapor", state: .exists),
        problems: [overlap])),
    ofLocal: "/Users/mary/Vapor")
  #expect(!flow.canContinue)
  flow.take(.failure(CheckFailure(reason: "the command failed")), ofLocal: "/Users/mary/Vapor")
  #expect(!flow.canContinue)

  for state: CheckedFolder.State in [.new, .exists] {
    flow.take(.success(found("/Users/mary/Vapor", state)), ofLocal: "/Users/mary/Vapor")
    #expect(flow.canContinue, "\(state)")
  }
  // A folder that macOS keeps Vapor out of, as `vapor profiles check`
  // gives it: the state refused and the problem folder-refused. Start
  // takes it, as `vapor init` does.
  let runner = SetupCLIRunner()
  runner.answers["profiles check"] = .init(
    standardOutput: """
      {"local":{"path":"/Users/mary/Vapor","state":"refused"},
       "problems":[{"code":"folder-refused","folder":"local",
                    "message":"the system does not let Vapor into /Users/mary/Vapor"}]}
      """)
  let refused = try VaporCLIServiceController(runner: runner).check(
    ProfileCheckRequest(provider: "filesystem", local: "/Users/mary/Vapor"))
  flow.take(.success(refused), ofLocal: "/Users/mary/Vapor")
  #expect(flow.canContinue, "refused")
  let checksAgain = flow.setLocal("/Users/mary/Vapor")
  #expect(!checksAgain, "the same folder with its answer")
}

@Test
func theAnswerForAFolderThatTheUserChangedSinceIsOld() {
  var flow = firstRun()
  flow.choose(provider: filesystem.id)
  flow.goOn()
  flow.setLocal("/Users/mary/Old")
  flow.setLocal("/Users/mary/New")

  flow.take(.success(found("/Users/mary/Old")), ofLocal: "/Users/mary/Old")
  #expect(flow.local == .checking)

  flow.take(.success(found("/Users/mary/New")), ofLocal: "/Users/mary/New")
  #expect(flow.chosenLocal == "/Users/mary/New")
}

/// A problem of the pair shows where the cloud folder and the mode
/// change, also one that the CLI puts on the local folder, such as a
/// local folder of another profile under a one-way mode. Back keeps
/// the way to the mode open.
@Test
func aProblemOfThePairShowsOnTheCloudStepAndTheWayBackStaysOpen() {
  var flow = atTheCloudFolder(of: filesystem)
  #expect(flow.canContinue)
  let shared = FolderProblem(
    code: "folder-shared", folder: .local, message: "a one-way profile has it alone")
  flow.setMode(VaporConstants.SyncModes.pullOnly)
  flow.take(
    .success(
      foundPair("/Users/mary/Vapor", filesystem.suggestedCloudFolder, problems: [shared])),
    ofCloud: filesystem.suggestedCloudFolder, local: "/Users/mary/Vapor",
    mode: VaporConstants.SyncModes.pullOnly)
  #expect(!flow.canContinue)
  guard case .checked(_, let problems) = flow.cloud else {
    Issue.record("the cloud folder has its answer")
    return
  }
  #expect(problems == [shared], "the cloud step says why Continue is off")
  #expect(flow.chosenLocal == "/Users/mary/Vapor")

  flow.goBack()
  #expect(flow.canContinue, "the local folder alone has no problem")
  flow.goOn()
  flow.setMode(VaporConstants.SyncModes.twoWay)
  flow.take(
    .success(foundPair("/Users/mary/Vapor", filesystem.suggestedCloudFolder)),
    ofCloud: filesystem.suggestedCloudFolder, local: "/Users/mary/Vapor",
    mode: VaporConstants.SyncModes.twoWay)
  #expect(flow.canContinue)

  let overlap = [
    FolderProblem(code: "folder-overlap", folder: .local, message: "inside each other"),
    FolderProblem(code: "folder-overlap", folder: .cloud, message: "inside each other"),
  ]
  flow.setCloud("/Users/mary/Vapor/cloud")
  flow.take(
    .success(foundPair("/Users/mary/Vapor", "/Users/mary/Vapor/cloud", problems: overlap)),
    ofCloud: "/Users/mary/Vapor/cloud", local: "/Users/mary/Vapor", mode: flow.mode)
  #expect(!flow.canContinue)

  flow.setCloud("/Users/mary/cloud")
  flow.take(
    .success(foundPair("/Users/mary/Vapor", "/Users/mary/cloud")),
    ofCloud: "/Users/mary/cloud", local: "/Users/mary/Vapor", mode: flow.mode)
  #expect(flow.canContinue)
  #expect(flow.chosenLocal == "/Users/mary/Vapor")
}

@Test
func anotherLocalFolderOrModeChecksThePairAgain() {
  var flow = atTheCloudFolder(of: filesystem)

  flow.setMode(VaporConstants.SyncModes.pushOnly)
  #expect(flow.cloud == .checking)
  flow.take(
    .success(foundPair("/Users/mary/Vapor", filesystem.suggestedCloudFolder)),
    ofCloud: filesystem.suggestedCloudFolder, local: "/Users/mary/Vapor",
    mode: VaporConstants.SyncModes.twoWay)
  #expect(flow.cloud == .checking, "the answer for the mode before")

  flow.goBack()
  flow.setLocal("/Users/mary/Other")
  #expect(flow.cloud == .notChecked)
}

@Test
func aCloudFolderWithNoAnswerFromTheCloudStaysUsable() {
  var flow = atTheCloudFolder(of: drive)
  flow.setCloud("/Photos")
  flow.take(
    .success(
      ProfileCheck(
        local: CheckedFolder(path: "/Users/mary/Vapor", state: .exists),
        cloud: CheckedFolder(
          path: "/Photos", state: .unchecked,
          uncheckedBecause: CommandRefusal(code: "unreachable", message: "no route")))),
    ofCloud: "/Photos", local: "/Users/mary/Vapor", mode: flow.mode)

  #expect(flow.canContinue)
  #expect(flow.chosenCloud == "/Photos")
}

@Test
func startWritesTheFoldersAsTheChecksGaveThem() {
  var flow = atTheCloudFolder(of: drive)
  flow.setCloud("/fotos")
  // The cloud stores the name with its own letters.
  flow.take(
    .success(foundPair("/Users/mary/Vapor", "/Fotos")), ofCloud: "/fotos",
    local: "/Users/mary/Vapor", mode: flow.mode)
  flow.goOn()

  #expect(flow.screen == .start)
  #expect(flow.canContinue)
  #expect(
    flow.newProfile
      == NewProfile(
        provider: drive.id, local: "/Users/mary/Vapor", cloud: "/Fotos",
        mode: VaporConstants.SyncModes.twoWay),
    "the first profile has no id and no name")
}

@Test
func aSignInThatWaitsForTheFirstProfileGoesOnAtTheFolders() {
  let flow = firstRun(pending: [
    PendingSignIn(profileId: VaporConstants.Defaults.profileId, provider: drive.id)
  ])

  #expect(flow.screen == .localFolder)
  #expect(flow.providerId == drive.id)
  #expect(flow.signIn == .signedIn(account: nil))
  #expect(flow.canGoBack)

  let other = firstRun(pending: [PendingSignIn(profileId: "work", provider: drive.id)])
  #expect(other.screen == .provider, "the sign-in of another profile")
}

@Test
func anAddedProfileGoesOnAtTheFoldersWithTheSignInOfItsId() {
  var flow = SetupFlow(purpose: .addProfile, suggestedLocalFolder: "/Users/mary/Vapor")
  flow.take(
    providers: [filesystem, drive],
    pending: [PendingSignIn(profileId: "photos", provider: drive.id)])
  #expect(flow.screen == .name, "the id is not known before the name")

  flow.name = "Photos"
  flow.take(profileId: "photos")
  #expect(flow.screen == .localFolder)
  #expect(flow.providerId == drive.id)
}

@Test
func anotherProviderNeedsItsOwnSignInAndOffersItsOwnFolder() {
  var flow = atTheCloudFolder(of: drive)
  flow.goBack()
  flow.goBack()
  flow.goBack()

  flow.choose(provider: filesystem.id)

  #expect(flow.signIn == .notYet)
  #expect(flow.cloudPath == filesystem.suggestedCloudFolder)
  #expect(flow.cloud == .notChecked)
  #expect(flow.screens == [.provider, .localFolder, .cloudFolder, .start])
}

@Test
func nothingMovesWhileTheOneWayQuestionWaits() {
  var flow = atTheCloudFolder(of: filesystem)
  flow.goOn()
  let question = OpenQuestion(
    profileId: VaporConstants.Defaults.profileId, number: 1, kind: "one-way-mode", scope: "profile",
    path: nil, text: "Mirror?", options: [], evidence: .object([:]), mark: "m",
    createdAtMs: 0)

  flow.asks(SetupFlow.OneWay(profileId: VaporConstants.Defaults.profileId, question: question))
  #expect(!flow.canContinue)
  #expect(!flow.canGoBack)

  flow.declineOneWay()
  #expect(flow.oneWay?.declined == true)
}
