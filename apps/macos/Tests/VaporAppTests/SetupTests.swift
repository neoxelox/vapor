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
  app.controller.accountAnswer = account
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

@MainActor
@Test
func theSetupOpensByItselfAtTheFirstStartOfAnInstallWithNoProfile() async throws {
  let app = try await appThatStarts(with: [])

  #expect(app.viewModel.setup?.purpose == .firstRun)
  #expect(app.viewModel.state.syncState == .notSetUp, "no daemon, and no profile to sync")
  #expect(app.viewModel.state.stateAction == .setUp)
  #expect(app.viewModel.menuContent.items[.stateAction]?.title == "Set up Vapor…")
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
  #expect(app.controller.operations.last == "sign-out(photos)")
  #expect(app.viewModel.setup == nil)
  #expect(app.controller.starts.isEmpty)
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
    with: [], pending: [PendingSignIn(profileId: "default", provider: drive.id)],
    account: "ana@example.com")
  let setup = try #require(first.viewModel.setup)
  // Twice: the read of the account comes after the read of the sign-ins.
  await settle(first, setup)
  await settle(first, setup)

  #expect(setup.flow.screen == .localFolder)
  #expect(setup.flow.signIn == .signedIn(account: "ana@example.com"))
  #expect(first.controller.operations.contains("account(first)"))

  let added = try await appThatStarts(
    with: [home], pending: [PendingSignIn(profileId: "photos", provider: drive.id)])
  added.controller.checkAnswer = everyFolderIsNew
  added.controller.accountAnswer = "ana@example.com"
  added.viewModel.openSetup()
  let adding = try #require(added.viewModel.setup)
  await settle(added, adding)
  adding.setName("Photos")
  adding.goOn()
  await settle(added, adding)
  await settle(added, adding)

  #expect(adding.flow.screen == .localFolder)
  #expect(adding.flow.signIn == .signedIn(account: "ana@example.com"))
  #expect(added.controller.operations.contains("account(photos)"))
}

@MainActor
@Test
func aOneWayModeAsksAfterStartAndTwoWayEndsTheSetup() async throws {
  let app = try await appThatStarts(with: [])
  app.controller.checkAnswer = everyFolderIsNew
  let question = OpenQuestion(
    profileId: "default", number: 1, kind: VaporConstants.Decision.oneWayMode,
    scope: "profile", text: "Mirror the cloud?", mark: "m1")
  app.controller.initReport = InitReport(
    initialized: false,
    steps: [.init(name: "profile", state: "waits"), .init(name: "service", state: "done")],
    profileId: "default", question: question)
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  setup.choose(provider: filesystem.id)
  for _ in 0..<4 {
    setup.goOn()
    await settle(app, setup)
  }
  #expect(setup.flow.oneWay?.question == question)

  setup.declineOneWay()
  setup.useTwoWay()
  await settle(app, setup)

  #expect(app.controller.operations.contains("set-mode(default two-way)"))
  #expect(app.viewModel.setup == nil)
}

@MainActor
@Test
func aSignInThatTheCloudNoLongerTakesSendsTheSetupBackToTheSignIn() async throws {
  let app = try await appThatStarts(with: [])
  app.controller.checkAnswer = everyFolderIsNew
  app.controller.initReport = InitReport(
    initialized: false, steps: [.init(name: "sign-in", state: "failed", detail: "refused")])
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

  #expect(setup.flow.screen == .signIn)
  #expect(setup.flow.signIn == .needed)
  #expect(app.viewModel.setup === setup)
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
  app.controller.finishSignIn(of: "default")
  // Twice: a read that the end of the sign-in starts comes after it.
  await settle(app, setup)
  await settle(app, setup)

  #expect(setup.flow.signIn == .signedIn(account: nil))
  #expect(!app.controller.operations.contains { $0.hasPrefix("account") })

  // A close of the window of "Add profile…" while the command runs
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
