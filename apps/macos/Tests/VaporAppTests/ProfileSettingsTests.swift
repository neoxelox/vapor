import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// Settings: the profiles, and the trash and the limits
// that the app writes into `vapor.json` field by field.

private let home = SyncProfile(
  id: "home", name: "Home", providerKind: "filesystem", localRoot: "/Users/alice/Home",
  cloudRoot: "/Volumes/Disk/Home")
private let work = SyncProfile(
  id: "work", name: "Work", providerKind: "gdrive", localRoot: "/Users/alice/Work",
  cloudRoot: "/Work")

/// An app whose Settings show the profiles.
@MainActor
private struct ProfilesApp {
  let fixture: AppFixture
  var viewModel: AppShellViewModel { fixture.viewModel }
  var controller: RecordingServiceController { fixture.controller }

  init(
    _ profiles: [SyncProfile] = [home, work], accounts: [String: String] = [:]
  ) async throws {
    fixture = try AppFixture()
    fixture.controller.profileList = profiles
    fixture.controller.providerChoices = [
      ProviderChoice(id: "filesystem", name: "Filesystem", cloudOnDevice: true),
      ProviderChoice(id: "gdrive", name: "Google Drive", needsSignIn: true),
    ]
    fixture.controller.accounts = accounts
    // The CLI writes `vapor.json` with a change of a mode, a folder, or
    // a provider, and the app lists the profiles again when the file
    // changed.
    let file = fixture.configurationURL
    fixture.controller.onOperation = { operation in
      guard
        operation.hasPrefix("mode(") || operation.hasPrefix("folder(")
          || operation.hasPrefix("provider(")
      else {
        return
      }
      let text = (try? Data(contentsOf: file)) ?? Data("{}".utf8)
      try? text.write(to: file, options: .atomic)
    }
    fixture.viewModel.healthMonitor.readNow()
    await fixture.settle()
    fixture.viewModel.settingsAppeared()
    await settle()
  }

  /// Returns when the commands and the reads of the page have ended,
  /// with the reads of the daemon after them on the screen. A read can
  /// start another one: the providers start the account.
  func settle() async {
    for _ in 0..<2 {
      await drain(AppShellViewModel.profilesQueue)
      await drain(AppShellViewModel.answerQueue)
      await drain(AppShellViewModel.accountsQueue)
      await fixture.settle()
    }
  }

  /// The setup that "Change…" of the provider of `profile` opens.
  func changeProvider(of profile: SyncProfile) async throws -> SetupModel {
    viewModel.openProviderChange(of: profile)
    let setup = try #require(viewModel.setup)
    await settle(setup)
    return setup
  }

  /// Returns when the commands of `setup`, and those that their answers
  /// started, have ended.
  func settle(_ setup: SetupModel) async {
    for _ in 0..<2 {
      for queue in [setup.reads, setup.signIns, setup.writes] {
        await drain(queue)
      }
    }
    await settle()
  }

  /// `setup` on its last screen, with a new folder in Google Drive.
  func goToTheLastScreen(of setup: SetupModel) async {
    controller.checkAnswer = { request in
      ProfileCheck(cloud: request.cloud.map { CheckedFolder(path: $0, state: .new) })
    }
    setup.choose(provider: "gdrive")
    setup.goOn()
    setup.signIn()
    await settle(setup)
    setup.goOn()
    // The checks run side by side, so one ends before the next starts.
    await settle(setup)
    setup.setCloud("/Home")
    await settle(setup)
    setup.goOn()
  }

  private func drain(_ queue: DispatchQueue) async {
    await withCheckedContinuation { continuation in
      queue.async(flags: .barrier) { DispatchQueue.main.async { continuation.resume() } }
    }
  }

  /// What the page ran, with no read of the daemon.
  var commands: [String] {
    controller.operations.filter { !["status", "service-status", "questions"].contains($0) }
  }

  func count(_ command: String) -> Int {
    controller.operations.filter { $0 == command }.count
  }
}

@MainActor
@Test
func theAccountOfAProfileIsReadOnceWhileTheWindowIsOpen() async throws {
  let app = try await ProfilesApp(
    accounts: ["work": "alice@example.com"])

  // A folder on a disk has no account, and nothing asks for one.
  #expect(app.viewModel.settingsProfile == home)
  #expect(app.viewModel.account(of: home) == .none)
  #expect(app.count("account(home)") == 0)

  app.viewModel.selectSettingsProfile("work")
  await app.settle()
  #expect(app.viewModel.account(of: work) == .signedIn(email: "alice@example.com"))
  app.viewModel.selectSettingsProfile("home")
  app.viewModel.selectSettingsProfile("work")
  await app.settle()
  #expect(app.count("account(work)") == 1)
  #expect(app.count("providers") == 1)

  // The next time the window opens, it reads them again.
  app.viewModel.settingsDisappeared()
  app.viewModel.settingsAppeared()
  app.viewModel.selectSettingsProfile("work")
  await app.settle()
  #expect(app.count("account(work)") == 2)
  #expect(app.count("providers") == 2)
}

@MainActor
@Test
func aProfileWithNoSignInOffersOneAndASignOutAsksFirst() async throws {
  let app = try await ProfilesApp()
  app.viewModel.selectSettingsProfile("work")
  await app.settle()
  #expect(app.viewModel.account(of: work) == .signedOut)

  app.controller.accounts = ["work": "alice@example.com"]
  app.viewModel.signIn(profile: "work")
  await app.settle()
  #expect(app.viewModel.account(of: work) == .signedIn(email: "alice@example.com"))

  app.viewModel.askSignOut(of: work)
  #expect(app.viewModel.profilesPane.question == .signOut(work, email: "alice@example.com"))
  #expect(app.count("sign-out(work)") == 0, "nothing runs before the answer")
  app.viewModel.cancelProfileQuestion()
  #expect(app.count("sign-out(work)") == 0)

  app.viewModel.askSignOut(of: work)
  app.viewModel.confirmProfileQuestion()
  await app.settle()
  #expect(app.count("sign-out(work)") == 1)
  #expect(app.viewModel.account(of: work) == .signedOut, "the account is read again")
}

/// The cloud is away, and the sign-in on this device is not: it can go.
@MainActor
@Test(arguments: [
  VaporConstants.Profile.accountUnreachable, VaporConstants.Profile.accountRateLimited,
  VaporConstants.Profile.accountNoAnswer,
])
func aSignInWhoseCloudIsAwayCanBeRemoved(code: String) async throws {
  let app = try await ProfilesApp(accounts: ["work": "alice@example.com"])
  app.controller.failures["account(work)"] = VaporCLIServiceError.refused(
    arguments: [], code: code, reason: "Google Drive is away")
  app.viewModel.selectSettingsProfile("work")
  await app.settle()
  #expect(app.viewModel.account(of: work) == .unreached(reason: "Google Drive is away"))

  app.viewModel.askSignOut(of: work)
  #expect(app.viewModel.profilesPane.question == .signOut(work, email: nil))
  app.controller.failures["account(work)"] = nil
  app.viewModel.confirmProfileQuestion()
  await app.settle()
  #expect(app.count("sign-out(work)") == 1)
  #expect(app.viewModel.account(of: work) == .signedOut)
}

/// Whether somebody is signed in is not known, so there is nothing to
/// offer.
@MainActor
@Test
func anAccountFailureThatNamesNoSignInOffersNoSignOut() async throws {
  let app = try await ProfilesApp()
  app.controller.failures["account(work)"] = VaporCLIServiceError.refused(
    arguments: [], code: "store-unavailable", reason: "the keychain is locked")
  app.viewModel.selectSettingsProfile("work")
  await app.settle()
  #expect(app.viewModel.account(of: work) == .failed(reason: "the keychain is locked"))

  app.viewModel.askSignOut(of: work)
  #expect(app.viewModel.profilesPane.question == nil)
}

@MainActor
@Test
func aRenameSendsTheNameOnceAndNeverAnEmptyOne() async throws {
  let app = try await ProfilesApp()

  app.viewModel.rename(home, to: "  ")
  app.viewModel.rename(home, to: "Home")
  app.viewModel.rename(home, to: "Caf\u{E9}")
  await app.settle()

  #expect(app.commands.filter { $0.hasPrefix("rename") } == ["rename(home Caf\u{E9})"])
}

@MainActor
@Test
func aModeHasTheCapitalsOfATitleOnlyInAButton() throws {
  let viewModel = try AppFixture().viewModel
  let modes = VaporConstants.SyncModes.self
  #expect(modes.all.map(viewModel.modeName) == ["Two-way", "Pull only", "Push only"])
  #expect([modes.pullOnly, modes.pushOnly].map(viewModel.modeTitle) == ["Pull Only", "Push Only"])
}

@MainActor
@Test
func theLastPageOfTheSetupSaysTheWayOfTheChanges() throws {
  let viewModel = try AppFixture().viewModel
  let modes = VaporConstants.SyncModes.all
  let drive = VaporConstants.Provider.gdrive
  #expect(
    modes.map { viewModel.modeSummary($0, providerKind: "filesystem") } == [
      "Two-way, changes go to both folders",
      "Pull only, changes come only from the disk",
      "Push only, changes go only to the disk",
    ])
  #expect(
    modes.map { viewModel.modePromise($0, providerKind: drive) } == [
      "These two stay the same from now on",
      "The folder on this Mac follows the one in Google Drive",
      "The folder in Google Drive follows the one on this Mac",
    ])
}

@MainActor
@Test
func theLineUnderAProfileNamesBothFoldersAndSaysTheWayInWords() throws {
  let viewModel = try AppFixture().viewModel
  func places(_ mode: String, cloud: String? = "/cloud/Backup") -> ProfilePlaces {
    viewModel.places(
      of: SyncProfile(
        id: "work", name: "Work", providerKind: "filesystem", localRoot: "/Users/sam/Clients",
        cloudRoot: cloud, syncMode: mode))
  }
  let modes = VaporConstants.SyncModes.self

  #expect(places(modes.twoWay).local == "Clients")
  #expect(places(modes.twoWay).cloud == "Backup")
  #expect(
    modes.all.map { places($0).spoken } == [
      "Clients on this Mac, both ways with Backup on the disk",
      "Clients on this Mac, from Backup on the disk",
      "Clients on this Mac, to Backup on the disk",
    ])
  #expect(places(modes.twoWay, cloud: nil).cloud == "Not set")
}

/// The list of the profiles is as old as `vapor.json`, and a sign-in does not
/// change that file.
@MainActor
@Test
func thePictureOfAnAccountStandsForItsProfileUntilTheSignOut() async throws {
  let app = try await ProfilesApp()
  #expect(app.viewModel.picture(of: "work") == nil)
  #expect(app.controller.pictureReads == 1, "a folder on a disk has no account")
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  #expect(app.controller.pictureReads == 1, "one time")

  app.controller.pictures = ["work": "/state/pictures/work.1.png"]
  app.viewModel.accountChanged(of: "work")
  await app.settle()
  #expect(app.viewModel.picture(of: "work") == "/state/pictures/work.1.png")
  #expect(app.viewModel.picture(of: "home") == nil)

  app.controller.pictures = [:]
  app.viewModel.accountChanged(of: "work")
  #expect(app.viewModel.picture(of: "work") == nil, "at once")
  await app.settle()
  #expect(app.viewModel.picture(of: "work") == nil)
}

/// A picture must not stand for an account that the profile has no more.
@MainActor
@Test
func aPictureGoesWithTheAccountTheProviderAndTheProfile() async throws {
  let app = try await ProfilesApp()
  let picture = "/state/pictures/work.1.png"
  func read(_ profiles: [SyncProfile], signedOut: Bool = false) {
    var work = ProfileStatusSnapshot.sample(id: "work")
    work.signInRequired = signedOut
    var status = DaemonStatusSnapshot.sample(profiles: [.sample(id: "home"), work])
    status.signInRequired =
      signedOut
      ? [SignInRequest(providerKind: "gdrive", profileId: "work", profileName: "Work")] : []
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
        status: status, profiles: profiles, questions: nil))
  }
  func known() -> String? { app.viewModel.picture(of: "work") }
  app.viewModel.take(picture: picture, of: "work")
  read([home, work])
  #expect(known() == picture)

  // A sign-in that only ended keeps its picture, and nobody asks again.
  let file = app.fixture.rootURL.appending(path: "work.3.png")
  try Data("a picture".utf8).write(to: file)
  let kept = file.path(percentEncoded: false)
  app.viewModel.take(picture: kept, of: "work")
  let asked = app.controller.pictureReads
  read([home, work], signedOut: true)
  read([home, work])
  await app.settle()
  #expect(known() == kept)
  #expect(app.controller.pictureReads == asked)

  // A terminal signs out while the profile asks, which takes the file, and
  // signs in again.
  read([home, work], signedOut: true)
  try FileManager.default.removeItem(at: file)
  read([home, work], signedOut: true)
  #expect(known() == nil)
  app.controller.pictures = ["work": "/state/pictures/work.2.png"]
  read([home, work])
  await app.settle()
  #expect(known() == "/state/pictures/work.2.png")

  var onADisk = work
  onADisk.providerKind = "filesystem"
  app.controller.pictures = [:]
  read([home, onADisk])
  #expect(known() == nil)

  app.viewModel.take(picture: picture, of: "work")
  read([home])
  read([home, onADisk])
  #expect(known() == nil, "a new profile with the same id")
}

/// The page asks the cloud, and its answer is newer than what the app knew.
@MainActor
@Test
func theAccountInSettingsBringsItsPicture() async throws {
  let app = try await ProfilesApp(accounts: ["work": "alice@example.com"])
  let asked = app.controller.pictureReads
  app.controller.pictures = ["work": "/state/pictures/work.2.png"]
  app.viewModel.selectSettingsProfile("work")
  await app.settle()
  #expect(app.viewModel.picture(of: "work") == "/state/pictures/work.2.png")
  #expect(app.controller.pictureReads == asked, "one request gives both")
}

@MainActor
@Test
func aPictureThatIsOnThisMacIsAskedForNoMore() async throws {
  var signedIn = work
  signedIn.picture = "/state/pictures/work.1.png"
  let app = try await ProfilesApp([home, signedIn])
  #expect(app.viewModel.picture(of: "work") == "/state/pictures/work.1.png")
  #expect(app.controller.pictureReads == 0)
}

/// The daemon can hold a pause of a profile that is off in `vapor.json` too, so
/// it gets the resume as well.
@MainActor
@Test
func aProfileThatIsOffShowsAsPausedAndResumeSwitchesItOn() async throws {
  var off = home
  off.isEnabled = false
  let app = try await ProfilesApp([off, work])
  app.controller.statuses = [.sample(profiles: [.sample(id: "work")])]
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  app.viewModel.selectProfile("home")

  #expect(app.viewModel.homeState.syncState == .paused)
  #expect(app.viewModel.homeState.isPaused && app.viewModel.homeState.canSync)
  app.viewModel.resumeHome()
  await app.settle()
  let asked = app.controller.operations.filter { $0.contains("able(") || $0.contains("resume") }
  #expect(asked == ["enable(home)", "resume(home)"])
}

/// One that Vapor refuses to switch on keeps no other one in the pause.
@MainActor
@Test
func resumeAllResumesEachProfileThatItCan() async throws {
  let profiles = [home, work].map { profile in
    var profile = profile
    profile.isEnabled = false
    return profile
  }
  let app = try await ProfilesApp(profiles)
  app.controller.statuses = [.sample(runState: "unconfigured", profiles: [])]
  app.controller.failures["enable(home)"] = VaporCLIServiceError.refused(
    arguments: [], code: nil, reason: "its folder is the one of Work")
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  #expect(app.viewModel.everythingIsPaused)
  #expect(app.viewModel.stateText(of: profiles[0]) == "Paused")

  app.viewModel.resumeSync()
  await app.settle()
  let asked = app.controller.operations.filter { $0.contains("able(") || $0.contains("resume") }
  #expect(asked == ["resume(all)", "enable(home)", "enable(work)"])
  #expect(app.viewModel.state.actionFailure?.reason == "its folder is the one of Work")

  // The user repairs it and switches it on in a terminal.
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample(profiles: [.sample(id: "home"), .sample(id: "work")]),
      profiles: [home, work], questions: nil))
  #expect(app.viewModel.state.actionFailure == nil)
}

@MainActor
@Test
func aOneWayModeAsksForItsConfirmationAtOnceAndTheAnswerCarriesItsMark() async throws {
  let app = try await ProfilesApp()
  // The daemon counts the question that the change opened.
  app.controller.statuses = [.sample(profiles: [.sample(id: "home", decisions: 1)])]

  app.viewModel.setMode(VaporConstants.SyncModes.pullOnly, of: home)
  await app.settle()

  guard case .mode(let question, let mode) = app.viewModel.profilesPane.question else {
    Issue.record("no question: \(String(describing: app.viewModel.profilesPane.question))")
    return
  }
  #expect(mode == VaporConstants.SyncModes.pullOnly)
  #expect(question.kind == VaporConstants.Decision.oneWayMode)
  #expect(app.viewModel.profilesPane.confirmations["home"] == question)

  app.controller.statuses = [.sample()]
  app.viewModel.confirmProfileQuestion()
  await app.settle()
  #expect(app.count("answer(home \(question.number) enable)") == 1)
  #expect(app.viewModel.profilesPane.confirmations["home"] == nil)
}

@MainActor
@Test
func aCancelledConfirmationLeavesTheProfileWaitingWithBothWaysOut() async throws {
  let app = try await ProfilesApp()
  app.controller.statuses = [.sample(profiles: [.sample(id: "home", decisions: 1)])]
  app.viewModel.setMode(VaporConstants.SyncModes.pushOnly, of: home)
  await app.settle()

  app.viewModel.cancelProfileQuestion()
  await app.settle()
  #expect(app.viewModel.profilesPane.question == nil)
  #expect(!app.commands.contains { $0.hasPrefix("answer") })
  // The next look at the daemon still finds the question.
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  #expect(app.viewModel.profilesPane.confirmations["home"] != nil)

  // The way back to the confirmation.
  var waiting = home
  waiting.syncMode = VaporConstants.SyncModes.pushOnly
  app.viewModel.askModeConfirmation(of: waiting)
  #expect(app.viewModel.profilesPane.question != nil)
  app.viewModel.cancelProfileQuestion()

  // And the way out of the mirror, which asks nothing.
  app.controller.statuses = [.sample()]
  app.viewModel.setMode(VaporConstants.SyncModes.twoWay, of: waiting)
  await app.settle()
  #expect(app.count("mode(home two-way)") == 1)
  #expect(app.viewModel.profilesPane.question == nil)
  #expect(app.viewModel.profilesPane.confirmations["home"] == nil)
}

/// `profiles set` opens the confirmation at once, and the daemon counts
/// it at its next tick: a read in between does not take it away, and the
/// app reads again until the daemon lists it.
@MainActor
@Test
func aConfirmationThatAChangeReturnedStaysUntilTheDaemonListsIt() async throws {
  let app = try await ProfilesApp()
  let followUps = app.fixture.holdFollowUps()
  app.controller.statuses = [.sample(), .sample(profiles: [.sample(id: "home", decisions: 1)])]

  app.viewModel.setMode(VaporConstants.SyncModes.pullOnly, of: home)
  await app.settle()
  app.viewModel.cancelProfileQuestion()
  let question = try #require(app.viewModel.profilesPane.confirmations["home"])
  #expect(followUps.count == 1, "one more read follows")

  followUps.runNext()
  await app.settle()
  #expect(app.viewModel.profilesPane.confirmations["home"] == question)
  #expect(app.viewModel.profilesPane.returnedConfirmations.isEmpty, "the daemon lists it now")
  #expect(followUps.count == 0)
}

/// With no answer of the daemon its questions are not known: the
/// confirmation that the change returned stays.
@MainActor
@Test
func aDaemonThatDoesNotAnswerTakesNoConfirmationAway() async throws {
  let app = try await ProfilesApp()
  let followUps = app.fixture.holdFollowUps()
  app.controller.statuses = [nil]

  app.viewModel.setMode(VaporConstants.SyncModes.pullOnly, of: home)
  await app.settle()
  app.viewModel.cancelProfileQuestion()
  followUps.runNext()
  await app.settle()

  #expect(app.viewModel.profilesPane.confirmations["home"] != nil)
}

/// The daemon withdraws the question a moment after the mode changed in
/// `vapor.json`, and a read in between still lists it.
@MainActor
@Test
func aConfirmationOfAModeThatTheProfileLeftDoesNotComeBack() async throws {
  let app = try await ProfilesApp()
  app.controller.statuses = [.sample(profiles: [.sample(id: "home", decisions: 1)])]
  app.viewModel.setMode(VaporConstants.SyncModes.pullOnly, of: home)
  await app.settle()
  let question = try #require(app.viewModel.profilesPane.confirmations["home"])
  app.viewModel.cancelProfileQuestion()

  var waiting = home
  waiting.syncMode = VaporConstants.SyncModes.pullOnly
  app.viewModel.setMode(VaporConstants.SyncModes.twoWay, of: waiting)
  app.controller.questions = [question]
  await app.settle()
  app.viewModel.healthMonitor.readNow()
  await app.settle()

  #expect(app.viewModel.profilesPane.confirmations["home"] == nil)
}

@MainActor
@Test
func aRemovalAsksFirstAndThenShowsWhatStays() async throws {
  let app = try await ProfilesApp()
  let trash = RemovedTrashFolder(location: .device, path: "/Users/alice/.vapor/trash/work")
  app.controller.removedTrash = [trash]

  app.viewModel.askRemoval(of: work)
  #expect(app.viewModel.profilesPane.question == .remove(work))
  #expect(app.count("remove(work)") == 0)
  app.viewModel.confirmProfileQuestion()
  await app.settle()

  #expect(app.count("remove(work)") == 1)
  let removed = try #require(app.viewModel.profilesPane.removed)
  #expect(removed.name == "Work")
  #expect(removed.localRoot == work.localRoot)
  #expect(removed.trash == [trash])
  #expect(app.viewModel.settingsProfile == nil, "the tab shows the removal")

  app.viewModel.selectSettingsProfile("home")
  #expect(app.viewModel.profilesPane.removed == nil)
  #expect(app.viewModel.settingsProfile == home)
}

@MainActor
@Test
func aRemovalThatIsNotOverIsListedAndReadAgainWithEachLookAtTheDaemon() async throws {
  let app = try await ProfilesApp()
  let waits = RemovalWait(
    code: VaporConstants.Profile.removalWaitsForState, message: "a file cannot be deleted")
  app.controller.removalWaits = ["work": waits]

  app.viewModel.askRemoval(of: work)
  app.viewModel.confirmProfileQuestion()
  await app.settle()
  let open = OpenRemoval(id: "work", name: "Work", waitsFor: waits)
  #expect(app.viewModel.profilesPane.removals == [open])
  #expect(app.viewModel.profilesPane.removed?.waitsFor == waits)

  let reads = app.count("removals")
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  #expect(app.count("removals") == reads + 1)

  // The same command tries again, and the row goes when it is over.
  app.controller.removalWaits = [:]
  app.viewModel.retryRemoval(open)
  await app.settle()
  #expect(app.count("remove(work)") == 2)
  #expect(app.viewModel.profilesPane.removals.isEmpty)
  let removed = try #require(app.viewModel.profilesPane.removed)
  #expect(removed.name == "Work")
  #expect(removed.waitsFor == nil)
  let stay = app.viewModel.whereFilesStay(after: removed)
  #expect(stay == "The files stay in “Work” on this Mac and in the other folder, “Work”")

  // Only the folder that is known, and never a word for the other one.
  var known = removed
  known.localRoot = nil
  #expect(app.viewModel.whereFilesStay(after: known) == "The files stay in “Work”")
  known.cloudRoot = nil
  #expect(app.viewModel.whereFilesStay(after: known) == "The files stay in both folders")
}

/// The command that tries a removal again takes the profile in
/// `vapor.json` first, and it asks nothing.
@MainActor
@Test
func aRemovalWhoseIDAnotherProfileHasIsNotTriedAgain() async throws {
  let app = try await ProfilesApp()
  let waits = RemovalWait(
    code: VaporConstants.Profile.removalWaitsForState, message: "a file cannot be deleted")

  app.viewModel.retryRemoval(
    OpenRemoval(id: "work", name: "Old work", waitsFor: waits, isIDTaken: true))
  await app.settle()
  #expect(app.count("remove(work)") == 0)
  #expect(app.viewModel.settingsProfiles.contains(work))
}

@MainActor
@Test
func aProfileThatIsGoneAlreadyIsNoFailureAndARefusalSaysWhy() async throws {
  let app = try await ProfilesApp()
  // Removed with the CLI while the window was open.
  app.controller.profileList = [home]

  app.viewModel.askRemoval(of: work)
  app.viewModel.confirmProfileQuestion()
  await app.settle()
  #expect(app.viewModel.state.actionFailure == nil)

  app.controller.failures["remove(home)"] = VaporCLIServiceError.refused(
    arguments: [], code: VaporConstants.Profile.refusedNotWritten, reason: "the disk is full")
  app.viewModel.askRemoval(of: home)
  app.viewModel.confirmProfileQuestion()
  await app.settle()
  #expect(
    app.viewModel.state.actionFailure
      == ActionFailure(action: .removeProfile, profileId: "home", reason: "the disk is full"))
  #expect(app.viewModel.profilesPane.removed == nil)
}

@MainActor
@Test
func whatAMirrorChangedComesFromTheStatus() async throws {
  let app = try await ProfilesApp()
  app.controller.statuses = [
    .sample(profiles: [.sample(id: "home", mirror: MirrorCounts(reverts: 3, deletes: 1))])
  ]

  app.viewModel.healthMonitor.readNow()
  await app.settle()

  #expect(app.viewModel.profilesPane.mirrors["home"] == MirrorCounts(reverts: 3, deletes: 1))
}

// MARK: The folders

@MainActor
@Test
func anotherFolderIsCheckedFirstAndTheAlertSaysWhatTheDaemonDoes() async throws {
  let app = try await ProfilesApp()
  app.controller.checkAnswer = { request in
    ProfileCheck(
      local: request.local.map { CheckedFolder(path: $0, state: .exists) },
      cloud: request.cloud.map { CheckedFolder(path: $0, state: .new) })
  }

  app.viewModel.askFolderChange(.cloud, of: work, to: "/Work 2")
  await app.settle()
  // A cloud that is not on this device is asked only for the new folder.
  #expect(
    app.controller.checks == [
      ProfileCheckRequest(
        id: "work", provider: "gdrive", local: "/Users/alice/Work", cloud: "/Work 2",
        mode: VaporConstants.SyncModes.twoWay)
    ])
  let change = try #require(
    FolderChange(
      .cloud, to: CheckedFolder(path: "/Work 2", state: .new),
      mode: VaporConstants.SyncModes.twoWay, oldPath: "/Work"))
  #expect(app.viewModel.profilesPane.question == .folder(change, profile: work))
  #expect(!app.commands.contains { $0.hasPrefix("folder(") })

  app.viewModel.confirmProfileQuestion()
  await app.settle()
  #expect(app.count("folder(work cloud /Work 2)") == 1)
  #expect(app.viewModel.profilesPane.question == nil)

  // The local folder of that profile goes alone: no call to the cloud.
  app.viewModel.askFolderChange(.local, of: work, to: "/Users/alice/Work 2")
  await app.settle()
  #expect(
    app.controller.checks.last
      == ProfileCheckRequest(
        id: "work", provider: "gdrive", local: "/Users/alice/Work 2", cloud: nil,
        mode: VaporConstants.SyncModes.twoWay))
  app.viewModel.cancelProfileQuestion()

  // A folder on a disk is checked with the other one: two folders on
  // this device can overlap.
  app.viewModel.askFolderChange(.local, of: home, to: "/Users/alice/Elsewhere")
  await app.settle()
  #expect(
    app.controller.checks.last
      == ProfileCheckRequest(
        id: "home", provider: "filesystem", local: "/Users/alice/Elsewhere",
        cloud: "/Volumes/Disk/Home", mode: VaporConstants.SyncModes.twoWay))
  app.viewModel.cancelProfileQuestion()

  // The folder that the profile has already sends nothing.
  app.viewModel.askFolderChange(.local, of: home, to: "/Users/alice/Home")
  await app.settle()
  #expect(app.controller.checks.count == 3)
  #expect(app.viewModel.profilesPane.question == nil)
}

@MainActor
@Test
func aFolderThatTheCheckRefusesOrCouldNotLookAtStaysAsItIs() async throws {
  let app = try await ProfilesApp()
  app.controller.checkAnswer = { request in
    ProfileCheck(
      local: request.local.map { CheckedFolder(path: $0, state: .exists) },
      problems: [
        FolderProblem(
          code: "folder-overlap", folder: .local,
          message: "/Users/alice/Home/Inside is inside the folder of profile home")
      ])
  }
  app.viewModel.askFolderChange(.local, of: work, to: "/Users/alice/Home/Inside")
  await app.settle()
  #expect(
    app.viewModel.profilesPane.question
      == .folderStopped(
        path: "/Users/alice/Home/Inside",
        reason: "/Users/alice/Home/Inside is inside the folder of profile home",
        looked: true))
  app.viewModel.confirmProfileQuestion()
  await app.settle()

  app.controller.checkAnswer = { request in
    ProfileCheck(
      cloud: request.cloud.map {
        CheckedFolder(
          path: $0, state: .unchecked,
          uncheckedBecause: CommandRefusal(
            code: VaporConstants.CloudLook.unreachable, message: "Google Drive cannot be reached"))
      })
  }
  app.viewModel.askFolderChange(.cloud, of: work, to: "/Work 2")
  await app.settle()
  #expect(
    app.viewModel.profilesPane.question
      == .folderStopped(
        path: "/Work 2", reason: "Google Drive cannot be reached", looked: false))
  app.viewModel.cancelProfileQuestion()

  app.controller.failures["check"] = VaporCLIServiceError.refused(
    arguments: [], code: VaporConstants.Profile.refusedUnreadable, reason: "vapor.json is broken")
  app.viewModel.askFolderChange(.cloud, of: work, to: "/Work 2")
  await app.settle()
  #expect(app.viewModel.profilesPane.question == nil)
  #expect(
    app.viewModel.state.actionFailure
      == ActionFailure(action: .changeFolder, profileId: "work", reason: "vapor.json is broken"))
  #expect(!app.commands.contains { $0.hasPrefix("folder(") })
}

/// The core has one code for two folders that meet, and words that a person
/// did not choose. What meets a folder of another profile keeps them.
@MainActor
@Test
func theTwoFoldersOfAProfileThatMeetAreNamedInPlainWords() async throws {
  let app = try await ProfilesApp()
  func reason(local: String, cloud: String, code: String = "folder-overlap") -> String {
    app.viewModel.reason(
      of: FolderProblem(code: code, folder: .local, message: "The words of the core."),
      for: ProfileCheck(
        local: CheckedFolder(path: local, state: .exists),
        cloud: CheckedFolder(path: cloud, state: .exists)))
  }
  let inside = "One folder is inside the other. Choose another one."
  #expect(
    reason(local: "/Volumes/D/A", cloud: "/Volumes/D/a")
      == "Both folders are the same one. Choose another one.")
  #expect(reason(local: "/Volumes/D/A/B", cloud: "/Volumes/D/A") == inside)
  #expect(reason(local: "/Volumes/D/A", cloud: "/Volumes/D/A/B") == inside)
  #expect(reason(local: "/Volumes/D/A", cloud: "/Volumes/D/A B") == "The words of the core")
  #expect(
    reason(local: "/A", cloud: "/A", code: "folder-shared") == "The words of the core")
}

/// The setup lets such a folder through too: macOS asks when sync
/// starts, and `profiles set` never looks into the folder.
@MainActor
@Test
func aFolderThatMacOSKeepsVaporOutOfChangesWithTheWordsOfTheSetup() async throws {
  let app = try await ProfilesApp()
  app.controller.checkAnswer = { request in
    ProfileCheck(local: request.local.map { CheckedFolder(path: $0, state: .refused) })
  }

  app.viewModel.askFolderChange(.local, of: work, to: "/Users/alice/Documents/Work")
  await app.settle()
  guard case .folder(let change, _) = app.viewModel.profilesPane.question else {
    Issue.record("no change: \(String(describing: app.viewModel.profilesPane.question))")
    return
  }
  #expect(change.sentenceKeys.first == "setup_folder_refused")

  app.viewModel.confirmProfileQuestion()
  await app.settle()
  #expect(app.count("folder(work local /Users/alice/Documents/Work)") == 1)
}

@MainActor
@Test
func aMirrorWithAnotherFolderWaitsForItsConfirmationWithNoAlert() async throws {
  var mirror = home
  mirror.syncMode = VaporConstants.SyncModes.pullOnly
  let app = try await ProfilesApp([mirror, work])
  app.controller.checkAnswer = { request in
    ProfileCheck(local: request.local.map { CheckedFolder(path: $0, state: .exists) })
  }
  app.controller.statuses = [.sample(profiles: [.sample(id: "home", decisions: 1)])]

  app.viewModel.askFolderChange(.local, of: mirror, to: "/Users/alice/Other")
  await app.settle()
  app.viewModel.confirmProfileQuestion()
  await app.settle()

  #expect(app.count("folder(home local /Users/alice/Other)") == 1)
  // The question about the folder in Decisions comes first.
  #expect(app.viewModel.profilesPane.question == nil)
  #expect(app.viewModel.profilesPane.confirmations["home"] != nil)
}

/// The answer of a check that comes after the user went on takes the
/// place of no other question, and opens on no page that the user left.
@MainActor
@Test
func aLateAnswerOfACheckOpensNoAlert() async throws {
  let app = try await ProfilesApp()
  app.controller.checkAnswer = { request in
    ProfileCheck(local: request.local.map { CheckedFolder(path: $0, state: .exists) })
  }

  app.viewModel.askFolderChange(.local, of: work, to: "/Users/alice/Work 2")
  app.viewModel.askRemoval(of: home)
  await app.settle()
  #expect(app.viewModel.profilesPane.question == .remove(home))
  app.viewModel.cancelProfileQuestion()

  app.viewModel.askFolderChange(.local, of: work, to: "/Users/alice/Work 3")
  app.viewModel.settingsDisappeared()
  await app.settle()
  #expect(app.viewModel.profilesPane.question == nil)
  #expect(!app.viewModel.profilesPane.isBusy("work"))
}

/// A profile that the list shows after the providers were read gets its
/// account read too, as the first profile of an install does.
@MainActor
@Test
func theAccountIsReadWhenTheProfileComesAfterTheProviders() async throws {
  let app = try await ProfilesApp([])
  _ = app.fixture.holdFollowUps()
  #expect(app.viewModel.settingsProfile == nil)
  app.viewModel.selectSettingsProfile("work")

  app.controller.profileList = [work]
  app.viewModel.healthMonitor.readNow()
  await app.settle()

  #expect(app.viewModel.settingsProfile == work)
  #expect(app.viewModel.account(of: work) == .signedOut)
}

/// The providers that could not be read say so where the account is,
/// and the page reads them again when it comes back.
@MainActor
@Test
func providersThatCouldNotBeReadSaySoAndAreReadAgain() async throws {
  let app = try await ProfilesApp()
  app.viewModel.settingsDisappeared()
  app.controller.failures["providers"] = VaporCLIServiceError.refused(
    arguments: [], code: VaporConstants.Profile.refusedUnreadable, reason: "vapor.json is broken")
  app.viewModel.settingsAppeared()
  app.viewModel.selectSettingsProfile("work")
  await app.settle()
  #expect(app.viewModel.account(of: work) == .failed(reason: "vapor.json is broken"))

  app.controller.failures["providers"] = nil
  app.viewModel.settingsDisappeared()
  app.viewModel.settingsAppeared()
  app.viewModel.selectSettingsProfile("work")
  await app.settle()
  #expect(app.viewModel.account(of: work) == .signedOut)
}

/// Two commands for one profile: the profile is free when both ended.
@MainActor
@Test
func aProfileStaysBusyUntilItsLastCommandEnded() async throws {
  let app = try await ProfilesApp()
  let checks = DispatchSemaphore(value: 0)
  app.controller.onOperation = { operation in
    if operation == "check" {
      checks.wait()
    }
  }
  app.controller.checkAnswer = { request in
    ProfileCheck(local: request.local.map { CheckedFolder(path: $0, state: .exists) })
  }

  app.viewModel.askFolderChange(.local, of: work, to: "/Users/alice/Work 2")
  app.viewModel.rename(work, to: "Office")
  await app.fixture.settle(AppShellViewModel.profilesQueue)
  #expect(app.count("rename(work Office)") == 1)
  #expect(app.viewModel.profilesPane.isBusy("work"), "the check still runs")

  checks.signal()
  await app.settle()
  #expect(!app.viewModel.profilesPane.isBusy("work"))
}

// MARK: The provider

/// Keeps whether the app is in the Dock.
@MainActor
private final class DockRuntime: AppRuntimeControlling {
  var isInDock = false
  let isInFront = true

  func setDockVisible(_ isVisible: Bool) { isInDock = isVisible }
  func askForFront() {}
  func terminateApplication() {}
  func endAfterUninstall() {}
}

/// An app that leaves the Dock goes behind the other apps, with each
/// window that is still open. So only the last window that closes takes
/// it out of the Dock, whichever window that is.
@MainActor
@Test
func onlyTheLastWindowThatClosesTakesTheAppOutOfTheDock() async throws {
  let app = try await ProfilesApp()
  let runtime = DockRuntime()
  app.viewModel.configureAppRuntimeControllerIfNeeded(runtime)

  // The setup closes next to the main window, which holds Settings.
  app.viewModel.openMainWindow()
  #expect(runtime.isInDock)
  var setup = try await app.changeProvider(of: home)
  setup.cancel()
  await app.settle(setup)
  #expect(runtime.isInDock)
  #expect(app.viewModel.isMainWindowOpen)

  // The main window closes next to the setup, and the setup ends with no
  // way back to it.
  setup = try await app.changeProvider(of: home)
  app.viewModel.presentMainWindow = { Issue.record("the main window opened again") }
  app.viewModel.settingsDisappeared()
  app.viewModel.handleMainWindowClosed()
  #expect(runtime.isInDock)
  setup.cancel()
  await app.settle(setup)
  #expect(!runtime.isInDock)
}

/// How the setup that changes a provider ends.
private enum SetupClose: CaseIterable, Sendable {
  case done, cancel, window, windowDuringARefusedCommand
}

/// While the setup that changes the provider of a profile is open, the
/// other settings of that profile wait, and those of no other one. They
/// come back with each end of the setup. A refused command alone is no
/// end: the setup stays open with the reason.
@MainActor
@Test(arguments: SetupClose.allCases)
private func theSettingsOfAProfileWaitForTheChangeOfItsProvider(close: SetupClose) async throws {
  let app = try await ProfilesApp()
  #expect(!app.viewModel.changesProvider(of: home))
  let setup = try await app.changeProvider(of: home)
  #expect(app.viewModel.changesProvider(of: home))
  #expect(!app.viewModel.changesProvider(of: work))

  let command = "provider(home gdrive /Home)"
  app.controller.failures[command] = VaporCLIServiceError.refused(
    arguments: [], code: "folder-overlap", reason: "refused")
  await app.goToTheLastScreen(of: setup)
  setup.goOn()
  if close != .windowDuringARefusedCommand {
    await app.settle(setup)
    #expect(app.count(command) == 1)
    #expect(app.viewModel.changesProvider(of: home), "the setup shows the refusal")
  }
  switch close {
  case .done:
    app.controller.failures[command] = nil
    setup.goOn()
  case .cancel:
    setup.cancel()
  case .window, .windowDuringARefusedCommand:
    app.viewModel.handleSetupWindowClosed()
  }
  await app.settle(setup)
  await app.settle()
  let after = try #require(app.viewModel.settingsProfiles.first { $0.id == home.id })
  #expect(after.providerKind == (close == .done ? "gdrive" : "filesystem"))
  #expect(!app.viewModel.changesProvider(of: after))
}

/// A profile that gets a provider back can have another account there.
@MainActor
@Test
func theAccountIsReadAgainWhenAProfileGetsItsProviderBack() async throws {
  let app = try await ProfilesApp(accounts: ["work": "alice@example.com"])
  app.viewModel.selectSettingsProfile("work")
  await app.settle()
  #expect(app.viewModel.account(of: work) == .signedIn(email: "alice@example.com"))

  var onDisk = work
  onDisk.providerKind = "filesystem"
  let steps: [(SyncProfile, ProfilesPane.Account)] = [
    (onDisk, .none), (work, .signedIn(email: "bob@example.com")),
  ]
  for (profile, account) in steps {
    app.controller.accounts = ["work": "bob@example.com"]
    app.controller.profileList = [home, profile]
    try app.fixture.writeConfiguration(#"{"profiles": [{"provider": "\#(profile.providerKind)"}]}"#)
    app.viewModel.healthMonitor.readNow()
    await app.settle()
    #expect(app.viewModel.settingsProfile == profile)
    #expect(app.viewModel.account(of: profile) == account)
  }
}

/// With no route to the cloud the folder has no answer, and the change
/// waits. "Try Again" asks for the folder and for the list.
@MainActor
@Test
func aFolderOfTheCloudWithNoAnswerIsLookedAtAgain() async throws {
  let app = try await ProfilesApp()
  let setup = try await app.changeProvider(of: home)
  await app.goToTheLastScreen(of: setup)
  setup.goBack()
  let noRoute = VaporCLIServiceError.refused(
    arguments: [], code: VaporConstants.CloudLook.unreachable, reason: "no route")
  app.controller.failures["folders(gdrive home top)"] = noRoute
  app.controller.checkAnswer = { request in
    ProfileCheck(
      cloud: request.cloud.map {
        CheckedFolder(
          path: $0, state: .unchecked,
          uncheckedBecause: CommandRefusal(code: "unreachable", message: "no route"))
      })
  }
  setup.setCloud("/Other")
  setup.cloudBrowser?.open(nil)
  await app.settle(setup)
  let browser = try #require(setup.cloudBrowser)
  await app.fixture.settle(browser.queue)
  #expect(!setup.flow.canContinue)
  #expect(browser.browser.gotNoAnswer)

  app.controller.failures["folders(gdrive home top)"] = nil
  app.controller.checkAnswer = { request in
    ProfileCheck(cloud: request.cloud.map { CheckedFolder(path: $0, state: .new) })
  }
  setup.askCloudAgain()
  await app.settle(setup)
  await app.fixture.settle(browser.queue)
  #expect(setup.flow.canContinue)
  #expect(!browser.browser.gotNoAnswer)
}

/// The window closes while the last command runs, and the command is
/// refused: no profile takes the sign-in, so it goes. Nothing but the
/// command holds the setup then.
@MainActor
@Test
func aRefusalAfterTheWindowClosedRemovesTheSignIn() async throws {
  let app = try await ProfilesApp()
  let command = "provider(home gdrive /Home)"
  app.controller.failures[command] = VaporCLIServiceError.refused(
    arguments: [], code: "folder-overlap", reason: "refused")
  let mayEnd = DispatchSemaphore(value: 0)
  app.controller.onOperation = { operation in
    if operation == command {
      mayEnd.wait()
    }
  }
  let writes = try await closeDuringTheLastCommand(app)
  mayEnd.signal()
  await app.fixture.settle(writes)
  await app.fixture.settle(writes)
  #expect(app.viewModel.setup == nil)
  #expect(app.commands.filter { $0.hasPrefix("sign-out") } == ["sign-out(home gdrive)"])
}

/// Returns the queue of the commands of the setup, and no reference to
/// the setup.
@MainActor
private func closeDuringTheLastCommand(_ app: ProfilesApp) async throws -> DispatchQueue {
  let setup = try await app.changeProvider(of: home)
  await app.goToTheLastScreen(of: setup)
  setup.goOn()
  app.viewModel.handleSetupWindowClosed()
  return setup.writes
}

/// A terminal gave the profile the provider while the setup was open:
/// the profile uses the sign-in, so Cancel leaves it. It leaves each one
/// too when nobody can tell.
@MainActor
@Test
func cancelLeavesASignInThatAProfileCanUse() async throws {
  for isUnreadable in [false, true] {
    let app = try await ProfilesApp()
    let setup = try await app.changeProvider(of: home)
    await app.goToTheLastScreen(of: setup)
    if isUnreadable {
      app.controller.failures["pending-sign-ins"] = VaporCLIServiceError.refused(
        arguments: [], code: "configuration-unreadable", reason: "vapor.json is broken")
    } else {
      app.controller.pendingSignInList = []
    }
    setup.cancel()
    await app.settle(setup)
    #expect(app.viewModel.setup == nil)
    #expect(!app.commands.contains { $0.hasPrefix("sign-out") }, "\(isUnreadable)")
  }
}

@MainActor
@Test
func aChangeOfTheProviderSignsInFirstAndEndsInTheTab() async throws {
  let app = try await ProfilesApp()
  app.viewModel.panes = [AccessibilityID.Sidebar.overview, AccessibilityID.Sidebar.settings]
  app.viewModel.openSettings()
  let setup = try await app.changeProvider(of: home)
  app.controller.accounts = ["home": "alice@example.com"]
  await app.goToTheLastScreen(of: setup)
  #expect(setup.flow.screen == .start)
  #expect(app.count("sign-in-new(gdrive home)") == 1)
  // The check names the pair and the mode that the profile would have.
  #expect(
    app.controller.checks.last
      == ProfileCheckRequest(
        id: "home", provider: "gdrive", local: "/Users/alice/Home", cloud: "/Home",
        mode: "two-way"))
  #expect(app.viewModel.settingsProfile == home, "nothing changes before the last button")

  setup.goOn()
  await app.settle(setup)
  await app.settle()

  #expect(app.count("provider(home gdrive /Home)") == 1)
  #expect(app.viewModel.setup == nil)
  #expect(app.viewModel.isMainWindowOpen)
  #expect(
    app.viewModel.selectedPane == AccessibilityID.Sidebar.settings, "the user goes back to Settings"
  )
  let changed = try #require(app.viewModel.settingsProfile)
  #expect(changed.providerKind == "gdrive")
  #expect(changed.cloudRoot == "/Home")
  #expect(app.count("account(home)") == 0, "no page of a profile is open yet")
  app.viewModel.selectSettingsProfile("home")
  await app.settle()
  #expect(app.viewModel.account(of: changed) == .signedIn(email: "alice@example.com"))
  #expect(!app.commands.contains { $0.hasPrefix("sign-out") }, "the CLI ends the old sign-in")
}

/// Cancel takes back the sign-in that this setup made, and no other one
/// of the profile. One that waited before stays.
@MainActor
@Test
func cancelOfAChangeOfTheProviderRemovesOnlyItsOwnSignIn() async throws {
  let app = try await ProfilesApp()
  app.viewModel.panes = [AccessibilityID.Sidebar.overview, AccessibilityID.Sidebar.settings]
  app.viewModel.openSettings()
  let setup = try await app.changeProvider(of: home)
  await app.goToTheLastScreen(of: setup)
  setup.cancel()
  await app.settle(setup)
  #expect(app.viewModel.isMainWindowOpen)
  #expect(
    app.viewModel.selectedPane == AccessibilityID.Sidebar.settings, "the user goes back to Settings"
  )
  #expect(app.commands.filter { $0.hasPrefix("sign-out") } == ["sign-out(home gdrive)"])
  #expect(!app.commands.contains { $0.hasPrefix("provider(") })
  #expect(app.viewModel.setup == nil)

  let waits = try await ProfilesApp()
  waits.controller.pendingSignInList = [PendingSignIn(profileId: "home", provider: "gdrive")]
  let resumed = try await waits.changeProvider(of: home)
  #expect(resumed.flow.screen == .cloudFolder)
  // The user closed Settings in the meantime: it stays closed.
  waits.viewModel.settingsDisappeared()
  waits.viewModel.presentMainWindow = { Issue.record("Settings opened again") }
  resumed.cancel()
  await waits.settle(resumed)
  #expect(!waits.commands.contains { $0.hasPrefix("sign-out") })
}

@MainActor
@Test
func aMirrorWithAnotherProviderWaitsForItsConfirmationWithNoAlert() async throws {
  var mirror = home
  mirror.syncMode = VaporConstants.SyncModes.pushOnly
  let app = try await ProfilesApp([mirror, work])
  app.controller.statuses = [.sample(profiles: [.sample(id: "home", decisions: 1)])]
  let setup = try await app.changeProvider(of: mirror)
  await app.goToTheLastScreen(of: setup)
  setup.goOn()
  await app.settle(setup)

  #expect(app.count("provider(home gdrive /Home)") == 1)
  // The question about the folder in Decisions comes first.
  #expect(app.viewModel.setup == nil)
  #expect(app.viewModel.profilesPane.question == nil)
  #expect(app.viewModel.profilesPane.confirmations["home"] != nil)
}

/// A refused change leaves the profile as it is. The screen says why, or
/// asks for the sign-in that something took away.
@MainActor
@Test
func aRefusedChangeOfTheProviderKeepsTheSetupOpen() async throws {
  for (code, screen) in [
    (VaporConstants.CloudLook.signInRequired, SetupFlow.Screen.signIn),
    ("folder-overlap", .start),
  ] {
    let app = try await ProfilesApp()
    app.controller.failures["provider(home gdrive /Home)"] = VaporCLIServiceError.refused(
      arguments: [], code: code, reason: "refused: \(code)")
    let setup = try await app.changeProvider(of: home)
    await app.goToTheLastScreen(of: setup)
    setup.goOn()
    await app.settle(setup)

    #expect(app.viewModel.setup === setup)
    #expect(setup.flow.screen == screen)
    #expect(!setup.flow.isBusy)
    #expect(setup.flow.failure == (screen == .start ? "refused: \(code)" : nil))
    #expect(app.viewModel.settingsProfile?.providerKind == "filesystem")
  }
}

/// While Vapor is removed, the change of a provider starts no command:
/// not from the page, and not from a setup that is open.
@MainActor
@Test
func aChangeOfTheProviderRunsNoCommandDuringARemoval() async throws {
  for isOpen in [false, true] {
    let app = try await ProfilesApp()
    defer { StructuredLogger.speak(in: app.fixture.rootURL) }
    var setup: SetupModel?
    if isOpen {
      let open = try await app.changeProvider(of: home)
      await app.goToTheLastScreen(of: open)
      setup = open
    }
    app.viewModel.prepareUninstall()
    await app.settle()
    try #require(app.viewModel.uninstallFlow == .asking(app.controller.removalPlan))
    app.viewModel.uninstall(emptyTrash: false)
    await app.settle()
    try #require(!app.viewModel.mayUseTheRuntimeDirectory)
    let before = app.commands

    app.viewModel.openProviderChange(of: home)
    #expect(app.viewModel.setup === setup)
    if let setup {
      setup.goOn()
      setup.signIn()
      setup.setCloud("/Elsewhere")
      setup.cancel()
      await app.settle(setup)
    }
    await app.settle()
    #expect(app.commands == before, "\(isOpen)")
  }
}

// MARK: The trash and the limits

@MainActor
private func group(_ key: String, in app: AppFixture) throws -> [String: Any]? {
  let file = try JSONSerialization.jsonObject(with: Data(contentsOf: app.configurationURL))
  return (file as? [String: Any])?[key] as? [String: Any]
}

@MainActor
@Test
func aTrashSettingWritesItsFieldAndOnlyADayThatTheCoreTakes() async throws {
  let app = try AppFixture(vaporJSON: #"{"language": "en", "trash": {"retentionDays": 30}}"#)

  app.viewModel.setTrashEnabled(false)
  app.viewModel.setUsesSystemTrash(true)
  #expect(try group("trash", in: app)?["retentionDays"] as? Int == 30)
  #expect(try group("trash", in: app)?["enabled"] as? Bool == false)
  #expect(try group("trash", in: app)?["useSystem"] as? Bool == true)

  app.viewModel.setRetentionDays(0)
  #expect(try group("trash", in: app)?["retentionDays"] as? Int == 1)
  #expect(app.viewModel.trashSettings.retentionDays == 1)
  // Over the range the core would drop the group, and the trash that
  // the user turned off would be on again.
  app.viewModel.setRetentionDays(5_000_000_000)
  #expect(try group("trash", in: app)?["retentionDays"] as? Int == Int(UInt32.max))
  #expect(try group("trash", in: app)?["enabled"] as? Bool == false)
  #expect(try app.writtenKeys() == ["language", "trash"])
}

@MainActor
@Test
func aLimitStaysInTheRangeThatTheDaemonTakes() async throws {
  let app = try AppFixture(
    vaporJSON: #"{"resourceLimits": {"bandwidthPercent": 40}, "idleBoost": {"cpuPercent": 70}}"#)

  app.viewModel.setLimit(VaporConstants.ResourceLimits.cpuPercent, percent: 500)
  app.viewModel.setLimit(VaporConstants.ResourceLimits.memoryPercent, percent: 0)
  app.viewModel.setConcurrentTransfers(4)
  app.viewModel.setUsesIdleBoost(false)
  var limits = try group("resourceLimits", in: app)
  #expect(limits?["cpuPercent"] as? Int == 100)
  #expect(limits?["memoryPercent"] as? Int == 1)
  #expect(limits?["bandwidthPercent"] as? Int == 40)
  #expect(limits?["concurrentTransfers"] as? Int == 4)
  #expect(try group("idleBoost", in: app)?["cpuPercent"] as? Int == 70)
  #expect(try group("idleBoost", in: app)?["enabled"] as? Bool == false)

  // Automatic is no value.
  app.viewModel.setConcurrentTransfers(nil)
  limits = try group("resourceLimits", in: app)
  #expect(limits?["concurrentTransfers"] == nil)
  #expect(app.viewModel.limitSettings.concurrentTransfers == nil)
}

@MainActor
@Test
func theAwakeSwitchWritesItsKeyAndNoOther() async throws {
  let app = try AppFixture(vaporJSON: #"{"language": "en", "resourceLimits": {"cpuPercent": 20}}"#)
  #expect(app.viewModel.limitSettings.keepsAwake)

  app.viewModel.setKeepsAwake(true)
  #expect(try app.writtenKeys() == ["language", "resourceLimits"], "nothing changed")
  app.viewModel.setKeepsAwake(false)
  #expect(!app.viewModel.limitSettings.keepsAwake)
  #expect(app.viewModel.limitSettings.cpuPercent == 20)
  #expect(try app.writtenKeys() == ["keepAwake", "language", "resourceLimits"])
}

@MainActor
@Test
func theWindowShowsWhatACommandWroteWhileTheAppRan() async throws {
  let app = try AppFixture()
  try app.writeConfiguration(#"{"trash": {"retentionDays": 14}}"#)
  #expect(app.viewModel.trashSettings.retentionDays == 7)

  app.viewModel.settingsAppeared()

  #expect(app.viewModel.trashSettings.retentionDays == 14)
}

/// The page slides away for a moment, and a person can click the arrow again.
@MainActor
@Test
func aSecondClickOnTheWayBackDoesNothing() throws {
  let app = try AppFixture()
  app.viewModel.settingsPath = [.help]
  app.viewModel.leaveSettingsPage()
  app.viewModel.leaveSettingsPage()
  #expect(app.viewModel.settingsPath.isEmpty)
}
