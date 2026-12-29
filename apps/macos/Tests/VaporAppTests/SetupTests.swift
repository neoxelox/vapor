import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// The setup of a profile: when its window opens by itself, the entries
// that open it, what Cancel leaves, and what Start does.

private let filesystem = ProviderChoice(
  id: "filesystem", name: "Filesystem", suggestedCloudFolder: "/Users/mary/cloud/Vapor",
  cloudOnDevice: true)
private let drive = ProviderChoice(
  id: "gdrive", name: "Google Drive", needsSignIn: true, suggestedCloudFolder: "/Vapor")
private let home = SyncProfile(id: "home", name: "Home", providerKind: "filesystem")

/// An install that the app finds at its start: `profiles` in
/// `vapor.json`, the sign-ins that wait for a profile, and no daemon
/// while there is none.
@MainActor
private func appThatStarts(
  with profiles: [SyncProfile], pending: [PendingSignIn] = [], account: String? = nil
) async throws -> AppFixture {
  let app = try AppFixture(firstStart: true)
  app.controller.profileList = profiles
  app.controller.providerChoices = [filesystem, drive]
  app.controller.pendingSignInList = pending
  app.controller.accounts = account.map { [VaporConstants.Defaults.profileId: $0] } ?? [:]
  if profiles.isEmpty {
    app.controller.bootstrapResult = .notSetUp
    app.controller.healths = [.notInstalled]
    app.controller.statuses = [nil]
  }
  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()
  return app
}

/// Returns when the commands of the setup that were started have
/// ended, with their answers in the flow.
@MainActor
private func settle(_ app: AppFixture, _ setup: SetupModel) async {
  for queue in [setup.reads, setup.signIns, setup.writes] {
    await app.settle(queue)
  }
}

/// Answers a check with each folder that it was given, as a new one.
private let everyFolderIsNew: @Sendable (ProfileCheckRequest) -> ProfileCheck = {
  ProfileCheck(
    id: $0.name.map { _ in "photos" },
    local: $0.local.map { CheckedFolder(path: $0, state: .new) },
    cloud: $0.cloud.map { CheckedFolder(path: $0, state: .new) })
}

/// As `everyFolderIsNew`, with an id of its own for each name.
private let eachNameItsId: @Sendable (ProfileCheckRequest) -> ProfileCheck = {
  var check = everyFolderIsNew($0)
  check.id = $0.name?.lowercased()
  return check
}

/// Returns when the command that `semaphore` hears from runs.
private func block(until semaphore: DispatchSemaphore) {
  semaphore.wait()
}

/// Names the new profile, signs it in to Google Drive, and goes back
/// to the name, for each of `names`.
@MainActor
private func signIn(as names: [String], _ app: AppFixture, _ setup: SetupModel) async {
  for name in names {
    if setup.flow.screen != .name {
      setup.goBack()
      setup.goBack()
    }
    setup.setName(name)
    setup.goOn()
    await settle(app, setup)
    setup.choose(provider: drive.id)
    setup.goOn()
    setup.signIn()
    await settle(app, setup)
  }
}

@MainActor
@Test
func theSetupOpensByItselfAtTheFirstStartOfAnInstallWithNoProfile() async throws {
  let app = try await appThatStarts(with: [])

  #expect(app.viewModel.setup?.purpose == .firstRun)
  #expect(app.viewModel.state.syncState == .notSetUp, "no daemon, and no profile to sync")
  #expect(app.viewModel.state.stateAction == .setUp)
  #expect(app.viewModel.menuContent.items[.stateAction]?.title == "Set Up Vapor…")
  #expect(AppMemoryStore(vaporDirectoryURL: app.rootURL).load().setupOffered == true)
  #expect(
    !app.controller.operations.contains { $0.hasPrefix("install") || $0.hasPrefix("init") },
    "nothing is registered before Start")

  // Cancel, and the next start of the app.
  app.viewModel.setup?.cancel()
  #expect(app.viewModel.setup == nil)
  let next = AppShellViewModel(
    daemonLifecycleManager: DaemonLifecycleManager(launchAgentController: app.controller),
    configurationStore: app.store)
  next.bootstrapDaemonLifecycleIfNeeded()
  await app.settle(next.lifecycleQueue)
  await app.settle(next.healthMonitor.queue)
  #expect(next.setup == nil, "it opens by itself once")
  #expect(next.state.syncState == .notSetUp)

  next.choose(.stateAction)
  #expect(next.setup?.purpose == .firstRun)
}

/// `vapor init` in a terminal, with the app open: its daemon sends a
/// message while the terminal still registers the jobs.
@MainActor
@Test
func aMessageOfTheFirstProfileStartsNoSecondInstallNextToTheOneOfATerminal() async throws {
  let app = try await appThatStarts(with: [])
  app.viewModel.setup?.cancel()
  app.controller.bootstrapResult = .started
  app.controller.operations = []
  let profile = SyncProfile(id: "home", name: "Home", providerKind: "filesystem")
  var reading = DaemonReading(
    service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true), status: .sample(),
    profiles: [profile],
    isForAMessage: true)

  app.viewModel.apply(reading)
  await app.settle()
  #expect(!app.controller.operations.contains("bootstrap"))
  #expect(app.viewModel.state.syncState != .notSetUp, "the profile shows at once")

  // The timer. The login item of the app comes with it.
  reading.isForAMessage = false
  app.viewModel.apply(reading)
  app.viewModel.apply(reading)
  await app.settle()
  #expect(app.controller.operations.count { $0 == "bootstrap" } == 1)
}

@MainActor
@Test
func everyProfileOffOrAFileThatDoesNotParseIsNoFirstRun() async throws {
  let off = SyncProfile(id: "home", name: "Home", providerKind: "filesystem", isEnabled: false)
  let app = try await appThatStarts(with: [off])
  #expect(app.viewModel.setup == nil)
  #expect(app.viewModel.setupPurpose == .addProfile)

  let unreadable = try AppFixture()
  unreadable.controller.failures["profiles"] = RecordingServiceController.Failure()
  unreadable.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await unreadable.settle()
  #expect(unreadable.viewModel.setup == nil)
  #expect(unreadable.viewModel.setupPurpose == nil)
  unreadable.viewModel.openSetup()
  #expect(unreadable.viewModel.setup == nil, "the entry does nothing")
}

@MainActor
@Test
func aSecondOpenBringsTheSetupThatIsOpenToTheFront() async throws {
  let app = try await appThatStarts(with: [home])
  var presented = 0
  app.viewModel.presentSetup = { presented += 1 }

  app.viewModel.openSetup()
  let setup = try #require(app.viewModel.setup)
  app.viewModel.openSetup()

  #expect(app.viewModel.setup === setup)
  #expect(presented == 2)
  #expect(setup.purpose == .addProfile)
  #expect(setup.flow.name == "Profile 2")
}

@MainActor
@Test
func cancelOfAnAddedProfileRemovesTheSignInThatItStored() async throws {
  let app = try await appThatStarts(with: [home])
  app.controller.checkAnswer = everyFolderIsNew
  app.viewModel.openSetup()
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)

  setup.setName("Photos")
  setup.goOn()
  await settle(app, setup)
  setup.choose(provider: drive.id)
  setup.goOn()
  setup.signIn()
  await settle(app, setup)
  #expect(setup.flow.signIn == .signedIn(account: nil))
  setup.cancel()
  await settle(app, setup)

  #expect(app.controller.operations.contains("sign-in-new(gdrive photos)"))
  #expect(app.controller.operations.last == "sign-out(photos gdrive)")
  #expect(app.viewModel.setup == nil)
  #expect(app.controller.starts.isEmpty)
}

/// A sign-in that ends after the user gave the profile another name is
/// no news: the new name still needs its own. The one that was stored
/// goes at Cancel.
@MainActor
@Test
func aSignInForANameThatTheUserLeftSignsInNoOtherName() async throws {
  let app = try await appThatStarts(with: [home])
  app.controller.checkAnswer = eachNameItsId
  app.controller.signInsWait = true
  app.viewModel.openSetup()
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.setName("Work")
  setup.goOn()
  await settle(app, setup)
  setup.choose(provider: drive.id)
  setup.goOn()
  setup.signIn()
  app.controller.waitForSignIn()

  // The browser still waits when the user names the profile again.
  setup.goBack()
  setup.goBack()
  setup.setName("Photos")
  setup.goOn()
  await app.settle(setup.reads)
  setup.choose(provider: drive.id)
  setup.goOn()
  app.controller.finishSignIn(of: "work")
  await settle(app, setup)

  #expect(setup.flow.screen == .signIn)
  #expect(setup.flow.signIn == .notYet)
  setup.cancel()
  await settle(app, setup)
  #expect(
    app.controller.operations.filter { $0.hasPrefix("sign-out") } == ["sign-out(work gdrive)"])
}

/// Start with another cloud than the one of a sign-in that still waits
/// ends that sign-in: no `vapor auth login` stays for a cloud that the
/// new profile does not use.
@MainActor
@Test
func startWithAnotherCloudEndsTheSignInThatWaits() async throws {
  let app = try await appThatStarts(with: [home])
  app.controller.checkAnswer = eachNameItsId
  app.controller.signInsWait = true
  app.viewModel.openSetup()
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.setName("Work")
  setup.goOn()
  await settle(app, setup)
  setup.choose(provider: drive.id)
  setup.goOn()
  setup.signIn()
  app.controller.waitForSignIn()

  setup.goBack()
  setup.choose(provider: filesystem.id)
  for _ in 0..<4 {
    setup.goOn()
    await app.settle(setup.reads)
    await app.settle(setup.writes)
  }
  // A sign-in that Start did not end gets its answer here, and records
  // no `sign-in-ended`.
  app.controller.finishSignIn(of: "work")
  await settle(app, setup)

  #expect(app.controller.operations.contains("add(work)"))
  #expect(app.controller.operations.contains("sign-in-ended(work)"))
  #expect(!app.controller.operations.contains { $0.hasPrefix("sign-out") })
  #expect(app.viewModel.setup == nil)
}

/// A refusal of the folder list says what the user can do: wait for
/// the cloud, sign in again, or choose another folder.
@MainActor
@Test
func eachRefusalOfTheFolderListGivesWhatTheUserCanDo() async throws {
  let app = try await appThatStarts(with: [home])
  let kinds: [(String?, String)] = [
    (VaporConstants.CloudLook.unreachable, "no-route"),
    (VaporConstants.CloudLook.noAnswer, "no-route"),
    (VaporConstants.CloudLook.rateLimited, "no-route"),
    (VaporConstants.CloudLook.signInRequired, "sign-in"),
    ("folder-gone", "failed"),
    (nil, "failed"),
  ]
  for (code, expected) in kinds {
    app.controller.failures = [
      "folders(gdrive home top)": VaporCLIServiceError.refused(
        arguments: ["folders", "list"], code: code, reason: "no list")
    ]
    let model = app.viewModel.cloudBrowser(provider: drive.id, profileId: "home")
    model.open(nil)
    await app.settle(model.queue)
    let kind: String
    switch model.browser.level {
    case .noRoute: kind = "no-route"
    case .signInNeeded: kind = "sign-in"
    case .failed: kind = "failed"
    case .reading, .shown, nil: kind = "other"
    }
    #expect(kind == expected, "\(code ?? "no code")")
  }
}

/// At quit the sign-in of the setup ends with the others: no `vapor
/// auth login` stays behind the app.
@MainActor
@Test
func theSignInOfTheSetupEndsWhenTheAppQuits() async throws {
  let app = try await appThatStarts(with: [])
  app.controller.signInsWait = true
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.choose(provider: drive.id)
  setup.goOn()
  setup.signIn()
  app.controller.waitForSignIn()

  app.viewModel.endSignIns()
  await settle(app, setup)

  #expect(app.controller.operations.contains("sign-in-ended(\(VaporConstants.Defaults.profileId))"))
}

/// "Use Another Account" shows the folders of that account.
@MainActor
@Test
func anotherAccountReadsItsOwnFolderList() async throws {
  let app = try await appThatStarts(with: [])
  app.controller.checkAnswer = everyFolderIsNew
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.choose(provider: drive.id)
  setup.goOn()
  let lists = { app.controller.operations.filter { $0.hasPrefix("folders") }.count }
  for account in 1...2 {
    setup.signIn()
    await settle(app, setup)
    for _ in 0..<2 {
      setup.goOn()
      await settle(app, setup)
    }
    #expect(setup.flow.screen == .cloudFolder)
    #expect(lists() == account)
    setup.goBack()
    setup.goBack()
  }
}

/// The user named the profile, signed in, went back, and gave another
/// name: the first sign-in has no profile either.
@MainActor
@Test
func eachSignInThatTheSetupStoredGoesWhenNoProfileUsesIt() async throws {
  let cancelled = try await appThatStarts(with: [home])
  cancelled.controller.checkAnswer = eachNameItsId
  cancelled.viewModel.openSetup()
  let setup = try #require(cancelled.viewModel.setup)
  await settle(cancelled, setup)
  await signIn(as: ["Photos", "Pictures"], cancelled, setup)
  setup.cancel()
  await settle(cancelled, setup)
  #expect(
    cancelled.controller.operations.filter { $0.hasPrefix("sign-out") }
      == ["sign-out(photos gdrive)", "sign-out(pictures gdrive)"])

  // Start keeps the sign-in of the new profile only.
  let started = try await appThatStarts(with: [home])
  started.controller.checkAnswer = eachNameItsId
  started.viewModel.openSetup()
  let adding = try #require(started.viewModel.setup)
  await settle(started, adding)
  await signIn(as: ["Photos", "Pictures"], started, adding)
  for _ in 0..<4 {
    adding.goOn()
    await settle(started, adding)
  }
  #expect(started.controller.operations.contains("add(pictures)"))
  #expect(
    started.controller.operations.filter { $0.hasPrefix("sign-out") }
      == ["sign-out(photos gdrive)"])
  #expect(started.viewModel.setup == nil)

  // A sign-in that waited before the setup opened stays at Cancel.
  let waited = try await appThatStarts(
    with: [home], pending: [PendingSignIn(profileId: "photos", provider: drive.id)])
  waited.controller.checkAnswer = everyFolderIsNew
  waited.viewModel.openSetup()
  let resumed = try #require(waited.viewModel.setup)
  await settle(waited, resumed)
  resumed.setName("Photos")
  resumed.goOn()
  await settle(waited, resumed)
  #expect(resumed.flow.screen == .localFolder)
  resumed.cancel()
  await settle(waited, resumed)
  #expect(!waited.controller.operations.contains { $0.hasPrefix("sign-out") })
}

@MainActor
@Test
func cancelOfAFirstRunKeepsItsSignInForTheNextSetup() async throws {
  let app = try await appThatStarts(with: [])
  var presented = 0
  app.viewModel.presentSetup = { presented += 1 }
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.choose(provider: drive.id)
  setup.goOn()
  setup.signIn()
  await settle(app, setup)
  #expect(presented == 1, "the window comes back in front of the browser")

  setup.cancel()
  await settle(app, setup)

  #expect(!app.controller.operations.contains { $0.hasPrefix("sign-out") })
}

@MainActor
@Test
func startOfAFirstRunWritesTheProfileAndOpensTheMainWindowOnIt() async throws {
  let app = try await appThatStarts(with: [])
  app.controller.checkAnswer = everyFolderIsNew
  let notifier = FakeNotifier(.notAsked)
  app.viewModel.notifier = notifier
  var dismissed = 0
  app.viewModel.dismissSetup = { dismissed += 1 }
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)

  setup.choose(provider: filesystem.id)
  for _ in 0..<3 {
    setup.goOn()
    await settle(app, setup)
  }
  #expect(setup.flow.screen == .start)
  setup.setStartAtLogin(false)
  setup.goOn()
  await settle(app, setup)

  #expect(
    app.controller.starts == [
      NewProfile(
        provider: "filesystem",
        local: (VaporConstants.Defaults.localRoot as NSString).expandingTildeInPath,
        cloud: "/Users/mary/cloud/Vapor", mode: "two-way")
    ])
  #expect(app.controller.operations.contains("init(off)"))
  #expect(app.viewModel.setup == nil)
  #expect(dismissed == 1)
  #expect(app.viewModel.isMainWindowOpen)
  // The last step said so. A read of the daemon asks only when it finds
  // the profile, and this one finds none.
  #expect(notifier.asks == 1)
}

@MainActor
@Test
func aSignInThatWaitedNamesItsAccountAsAfterABrowserSignIn() async throws {
  let first = try await appThatStarts(
    with: [],
    pending: [PendingSignIn(profileId: VaporConstants.Defaults.profileId, provider: drive.id)],
    account: "ana@example.com")
  let setup = try #require(first.viewModel.setup)
  // Twice: the read of the account comes after the read of the sign-ins.
  await settle(first, setup)
  await settle(first, setup)

  #expect(setup.flow.screen == .localFolder)
  #expect(setup.flow.signIn == .signedIn(account: "ana@example.com"))
  #expect(first.controller.operations.contains("account(first gdrive)"))

  let added = try await appThatStarts(
    with: [home], pending: [PendingSignIn(profileId: "photos", provider: drive.id)])
  added.controller.checkAnswer = everyFolderIsNew
  added.controller.accounts = ["photos": "ana@example.com"]
  added.viewModel.openSetup()
  let adding = try #require(added.viewModel.setup)
  await settle(added, adding)
  adding.setName("Photos")
  adding.goOn()
  await settle(added, adding)
  await settle(added, adding)

  #expect(adding.flow.screen == .localFolder)
  #expect(adding.flow.signIn == .signedIn(account: "ana@example.com"))
  #expect(added.controller.operations.contains("account(photos gdrive)"))
}

@MainActor
@Test
func aOneWayModeAsksAfterStartAndTwoWayEndsTheSetup() async throws {
  let app = try await appThatStarts(with: [])
  app.controller.checkAnswer = everyFolderIsNew
  let question = OpenQuestion(
    profileId: VaporConstants.Defaults.profileId, number: 1, kind: "one-way-mode",
    scope: "profile", text: "Mirror the cloud?", mark: "m1")
  app.controller.initReport = InitReport(
    initialized: false,
    steps: [.init(name: "profile", state: "waits"), .init(name: "service", state: "done")],
    profileId: VaporConstants.Defaults.profileId, question: question)
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.choose(provider: filesystem.id)
  for _ in 0..<4 {
    setup.goOn()
    await settle(app, setup)
  }
  #expect(setup.flow.oneWay?.question == question)

  // "Enable …" after a Cancel shows the warning again, and answers
  // nothing by itself.
  setup.declineOneWay()
  setup.askOneWayAgain()
  await settle(app, setup)
  #expect(setup.flow.oneWay?.declined == false)
  #expect(!app.controller.operations.contains { $0.hasPrefix("answer") })

  setup.declineOneWay()
  setup.useTwoWay()
  await settle(app, setup)

  #expect(app.controller.operations.contains("mode(\(VaporConstants.Defaults.profileId) two-way)"))
  #expect(app.viewModel.setup == nil)
}

/// The daemon can find something else in the folder while the user reads. The
/// yes to the old words never counts, and the setup asks with the new ones.
@MainActor
@Test
func aQuestionThatChangedWhileTheUserReadIsAskedAgainInTheSetup() async throws {
  let app = try await appThatStarts(with: [])
  app.controller.checkAnswer = everyFolderIsNew
  let id = VaporConstants.Defaults.profileId
  let read = OpenQuestion(
    profileId: id, number: 1, kind: "one-way-mode", scope: "profile", text: "Mirror the cloud?",
    mark: "m1")
  app.controller.initReport = InitReport(
    initialized: false,
    steps: [.init(name: "profile", state: "waits"), .init(name: "service", state: "done")],
    profileId: id, question: read)
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.choose(provider: filesystem.id)
  for _ in 0..<4 {
    setup.goOn()
    await settle(app, setup)
  }

  var now = read
  now.number = 2
  now.mark = "m2"
  now.evidence = .object(["mode": .string("pull-only"), "asksAgain": .string("nothing-syncs")])
  app.controller.questions = [now]
  setup.enableOneWay()
  await settle(app, setup)

  let oneWay = try #require(setup.flow.oneWay)
  #expect(oneWay.question == now)
  #expect(!oneWay.declined && !setup.flow.isBusy)

  setup.enableOneWay()
  await settle(app, setup)
  #expect(app.viewModel.setup == nil)
}

/// The sign-in step of `init` fails when this Mac keeps no sign-in.
/// Another sign-in would fail the same way, so Start shows the reason.
@MainActor
@Test
func aSignInStepThatFailsShowsItsReasonOnStart() async throws {
  let app = try await appThatStarts(with: [])
  app.controller.checkAnswer = everyFolderIsNew
  let reason = "This Mac has no place to keep the sign-in"
  app.controller.initReport = InitReport(
    initialized: false, steps: [.init(name: "sign-in", state: "failed", detail: reason)])
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.choose(provider: drive.id)
  setup.goOn()
  setup.signIn()
  await settle(app, setup)
  for _ in 0..<4 {
    setup.goOn()
    await settle(app, setup)
  }

  #expect(setup.flow.screen == .start)
  #expect(setup.flow.failure == reason)
  #expect(!setup.flow.isBusy)
  #expect(app.viewModel.setup === setup)
}

/// `vapor profiles add` gives the question of a one-way mode, so the
/// warning comes at once, as after `init`.
@MainActor
@Test
func startOfAnAddedProfileAsksTheQuestionOfItsModeOrEndsTheSetup() async throws {
  let question = OpenQuestion(
    profileId: "photos", number: 2, kind: "one-way-mode", scope: "profile",
    text: "Mirror the cloud?", mark: "m2")
  for asks in [true, false] {
    let app = try await appThatStarts(with: [home])
    app.controller.checkAnswer = everyFolderIsNew
    app.controller.addQuestion = asks ? question : nil
    app.viewModel.openSetup()
    let setup = try #require(app.viewModel.setup)
    await settle(app, setup)
    setup.setName("Photos")
    setup.goOn()
    await settle(app, setup)
    setup.choose(provider: filesystem.id)
    for _ in 0..<4 {
      setup.goOn()
      await settle(app, setup)
    }

    #expect(app.controller.operations.contains("add(photos)"), "\(asks)")
    #expect(setup.flow.oneWay?.question == (asks ? question : nil))
    #expect((app.viewModel.setup === setup) == asks)
  }
}

/// `init` writes the profile and starts the service also when the cloud
/// does not take the stored sign-in. The setup ends, and the main
/// window asks for the sign-in.
@MainActor
@Test
func aSignInThatWaitsAfterTheProfileIsWrittenEndsTheSetup() async throws {
  let app = try await appThatStarts(with: [])
  app.controller.checkAnswer = everyFolderIsNew
  app.controller.initReport = InitReport(
    initialized: false,
    steps: [
      .init(name: "profile", state: "done"),
      .init(name: "sign-in", state: "waits", detail: "the cloud refused the sign-in"),
      .init(name: "service", state: "done"),
    ],
    profileId: VaporConstants.Defaults.profileId)
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.choose(provider: drive.id)
  setup.goOn()
  setup.signIn()
  await settle(app, setup)
  for _ in 0..<4 {
    setup.goOn()
    await settle(app, setup)
  }

  #expect(app.controller.starts.count == 1)
  #expect(app.viewModel.setup == nil)
  #expect(app.viewModel.isMainWindowOpen)
}

@MainActor
@Test
func aFirstProfileFromATerminalStartsTheDaemonOnce() async throws {
  let app = try await appThatStarts(with: [])
  app.viewModel.setup?.cancel()
  #expect(app.controller.operations.filter { $0 == "bootstrap" }.count == 1)

  // `vapor init` in a terminal writes the profile.
  app.controller.profileList = [home]
  try app.writeConfiguration("{}")
  app.controller.bootstrapResult = .started
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  app.viewModel.healthMonitor.readNow()
  await app.settle()

  #expect(app.controller.operations.filter { $0 == "bootstrap" }.count == 2)
}

@MainActor
@Test
func aSignInThatEndsWhileVaporIsRemovedRunsNoCommand() async throws {
  let app = try await appThatStarts(with: [])
  defer { StructuredLogger.speak(in: app.rootURL) }
  app.controller.signInsWait = true
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.choose(provider: drive.id)
  setup.goOn()
  setup.signIn()
  app.controller.waitForSignIn()

  app.viewModel.prepareUninstall()
  await app.settle()
  try #require(app.viewModel.uninstallFlow == .asking(app.controller.removalPlan))
  app.viewModel.uninstall(emptyTrash: false)
  // The browser answers while the command runs.
  app.controller.finishSignIn(of: VaporConstants.Defaults.profileId)
  // Twice: a read that the end of the sign-in starts comes after it.
  await settle(app, setup)
  await settle(app, setup)

  #expect(setup.flow.signIn == .signedIn(account: nil))
  #expect(!app.controller.operations.contains { $0.hasPrefix("account") })

  // Neither a folder nor a mode is checked then.
  let checks = app.controller.checks.count
  setup.goOn()
  setup.setLocal("/Users/mary/Elsewhere")
  setup.setMode(VaporConstants.SyncModes.pullOnly)
  await settle(app, setup)
  #expect(setup.flow.screen == .localFolder)
  #expect(app.controller.checks.count == checks)

  // A close of the window of "Add Profile…" while the command runs
  // removes no sign-in.
  let added = try await appThatStarts(with: [home])
  defer { StructuredLogger.speak(in: added.rootURL) }
  added.controller.checkAnswer = everyFolderIsNew
  added.viewModel.openSetup()
  let adding = try #require(added.viewModel.setup)
  await settle(added, adding)
  adding.setName("Photos")
  adding.goOn()
  await settle(added, adding)
  adding.choose(provider: drive.id)
  adding.goOn()
  adding.signIn()
  await settle(added, adding)
  guard case .signedIn = adding.flow.signIn else {
    Issue.record("\(adding.flow.signIn)")
    return
  }
  added.viewModel.prepareUninstall()
  await added.settle()
  try #require(added.viewModel.uninstallFlow == .asking(added.controller.removalPlan))
  added.viewModel.uninstall(emptyTrash: false)
  adding.cancel()
  await settle(added, adding)

  #expect(!added.controller.operations.contains { $0.hasPrefix("sign-out") })
}

/// A field that goes with its screen writes its text one more time. The
/// screen after it has the answer about the pair already.
@MainActor
@Test
func theLastWriteOfAFieldThatGoesAsksForNothing() async throws {
  let app = try await appThatStarts(with: [])
  defer { StructuredLogger.speak(in: app.rootURL) }
  app.controller.checkAnswer = everyFolderIsNew
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.choose(provider: filesystem.id)
  setup.goOn()
  await settle(app, setup)
  // This mode copies from the local folder, which does not exist yet. The
  // local step looks at such a folder each time that it comes.
  setup.setMode(VaporConstants.SyncModes.pushOnly)
  setup.goOn()
  await settle(app, setup)
  try #require(setup.flow.screen == .cloudFolder)
  let answer = setup.flow.cloud
  #expect(answer.hasAnswer)

  setup.setLocal(setup.flow.localPath, after: 0.5)
  setup.setCloud(setup.flow.cloudPath, after: 0.5)

  #expect(setup.flow.cloud == answer)
}

/// A check that comes while Vapor is removed runs no command, and asks
/// again after a pause. It runs when a removal that changed nothing
/// ends.
@MainActor
@Test
func aCheckDuringARemovalWaitsForItsEnd() async throws {
  let app = try await appThatStarts(with: [])
  defer { StructuredLogger.speak(in: app.rootURL) }
  app.controller.checkAnswer = everyFolderIsNew
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.choose(provider: filesystem.id)
  setup.goOn()
  await settle(app, setup)
  try #require(setup.flow.screen == .localFolder)

  // The administrator cancels the removal, which changes nothing.
  app.controller.removal = UninstallReport(
    uninstalled: false, directory: "/v", code: VaporConstants.Uninstall.administratorCancelled)
  let removing = DispatchSemaphore(value: 0)
  let cancels = DispatchSemaphore(value: 0)
  let checked = DispatchSemaphore(value: 0)
  app.controller.onOperation = {
    switch $0 {
    case "removal":
      removing.signal()
      cancels.wait()
    case "check":
      checked.signal()
    default:
      break
    }
  }
  app.viewModel.prepareUninstall()
  await app.settle()
  try #require(app.viewModel.uninstallFlow == .asking(app.controller.removalPlan))
  app.viewModel.uninstall(emptyTrash: false)
  block(until: removing)

  let operations = app.controller.operations
  setup.setLocal("/Users/mary/Elsewhere")
  // Past the first pause: the check asked again, and ran nothing.
  try await Task.sleep(for: .milliseconds(1500))
  await settle(app, setup)
  #expect(app.controller.operations == operations)

  cancels.signal()
  let ran = await withCheckedContinuation { continuation in
    DispatchQueue.global().async {
      continuation.resume(returning: checked.wait(timeout: .now() + 10) == .success)
    }
  }
  await settle(app, setup)
  #expect(ran)
  #expect(app.controller.checks.last?.local == "/Users/mary/Elsewhere")
}

/// The question of a one-way mode takes no answer while Vapor is
/// removed: the warning closes, as after a Cancel.
@MainActor
@Test
func theQuestionOfAOneWayModeTakesNoAnswerDuringARemoval() async throws {
  let app = try await appThatStarts(with: [])
  defer { StructuredLogger.speak(in: app.rootURL) }
  app.controller.checkAnswer = everyFolderIsNew
  let question = OpenQuestion(
    profileId: VaporConstants.Defaults.profileId, number: 1, kind: "one-way-mode",
    scope: "profile", text: "Mirror the cloud?", mark: "m1")
  app.controller.initReport = InitReport(
    initialized: false,
    steps: [.init(name: "profile", state: "waits"), .init(name: "service", state: "done")],
    profileId: VaporConstants.Defaults.profileId, question: question)
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.choose(provider: filesystem.id)
  for _ in 0..<4 {
    setup.goOn()
    await settle(app, setup)
  }
  try #require(setup.flow.oneWay?.question == question)

  app.viewModel.prepareUninstall()
  await app.settle()
  try #require(app.viewModel.uninstallFlow == .asking(app.controller.removalPlan))
  app.viewModel.uninstall(emptyTrash: false)
  await app.settle()
  try #require(!app.viewModel.mayUseTheRuntimeDirectory)

  setup.enableOneWay()
  await settle(app, setup)
  #expect(setup.flow.oneWay?.declined == true)
  setup.askOneWayAgain()
  setup.useTwoWay()
  await settle(app, setup)
  #expect(setup.flow.oneWay?.declined == true)
  #expect(
    !app.controller.operations.contains { $0.hasPrefix("answer") || $0.hasPrefix("set-mode") })
  #expect(app.viewModel.setup === setup)
}
