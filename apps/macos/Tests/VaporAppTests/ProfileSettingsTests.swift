import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// The Settings window: the Profiles tab, and the trash and the limits
// that the app writes into `vapor.json` field by field.

private let home = SyncProfile(
  id: "home", name: "Home", providerKind: "filesystem", localRoot: "/Users/alice/Home",
  cloudRoot: "/Volumes/Disk/Home")
private let work = SyncProfile(
  id: "work", name: "Work", providerKind: "gdrive", localRoot: "/Users/alice/Work",
  cloudRoot: "/Work")

/// An app whose Settings window shows the Profiles tab.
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
    // The CLI writes `vapor.json` with a change of a mode or a folder,
    // and the app lists the profiles again when the file changed.
    let file = fixture.configurationURL
    fixture.controller.onOperation = { operation in
      guard operation.hasPrefix("mode(") || operation.hasPrefix("folder(") else {
        return
      }
      let text = (try? Data(contentsOf: file)) ?? Data("{}".utf8)
      try? text.write(to: file, options: .atomic)
    }
    fixture.viewModel.healthMonitor.readNow()
    await fixture.settle()
    fixture.viewModel.profilesTabAppeared()
    await settle()
  }

  /// Returns when the commands and the reads of the tab have ended,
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

  private func drain(_ queue: DispatchQueue) async {
    await withCheckedContinuation { continuation in
      queue.async(flags: .barrier) { DispatchQueue.main.async { continuation.resume() } }
    }
  }

  /// What the tab ran, with no read of the daemon.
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
  app.viewModel.settingsWindowClosed()
  app.viewModel.profilesTabAppeared()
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
func aModeInATitleHasTheCapitalsOfATitle() throws {
  let app = try AppFixture()
  let titles = VaporConstants.SyncModes.all.map { app.viewModel.modeTitle($0) }
  #expect(titles == ["Two-Way", "Pull-Only", "Push-Only"])
}

@MainActor
@Test
func theSwitchOfAProfileRunsEnableOrDisable() async throws {
  let app = try await ProfilesApp()

  app.viewModel.setEnabled(true, of: home)
  app.viewModel.setEnabled(false, of: home)
  await app.settle()

  #expect(app.commands.filter { $0.contains("able(") } == ["disable(home)"])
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
  #expect(stay == "The files stay in /Users/alice/Work and in /Work.")

  // Only the folder that is known, and never a word for the other one.
  var known = removed
  known.localRoot = nil
  #expect(app.viewModel.whereFilesStay(after: known) == "The files stay in /Work.")
  known.cloudRoot = nil
  #expect(app.viewModel.whereFilesStay(after: known) == "The files on both sides stay.")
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
      mode: VaporConstants.SyncModes.twoWay, profileName: "Work", oldPath: "/Work"))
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
        .local, reason: "/Users/alice/Home/Inside is inside the folder of profile home",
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
      == .folderStopped(.cloud, reason: "Google Drive cannot be reached", looked: false))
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
  #expect(change.sentences.first == CatalogSentence("setup_folder_refused"))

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
/// place of no other alert, and opens on no tab that the user left.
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
  app.viewModel.profilesTabDisappeared()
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

  app.controller.profileList = [work]
  app.viewModel.healthMonitor.readNow()
  await app.settle()

  #expect(app.viewModel.settingsProfile == work)
  #expect(app.viewModel.account(of: work) == .signedOut)
}

/// The providers that could not be read say so where the account is,
/// and the tab reads them again when it comes back.
@MainActor
@Test
func providersThatCouldNotBeReadSaySoAndAreReadAgain() async throws {
  let app = try await ProfilesApp()
  app.viewModel.settingsWindowClosed()
  app.controller.failures["providers"] = VaporCLIServiceError.refused(
    arguments: [], code: VaporConstants.Profile.refusedUnreadable, reason: "vapor.json is broken")
  app.viewModel.profilesTabAppeared()
  app.viewModel.selectSettingsProfile("work")
  await app.settle()
  #expect(app.viewModel.account(of: work) == .failed(reason: "vapor.json is broken"))

  app.controller.failures["providers"] = nil
  app.viewModel.profilesTabDisappeared()
  app.viewModel.profilesTabAppeared()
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
func theWindowShowsWhatACommandWroteWhileTheAppRan() async throws {
  let app = try AppFixture()
  try app.writeConfiguration(#"{"trash": {"retentionDays": 14}}"#)
  #expect(app.viewModel.trashSettings.retentionDays == 7)

  app.viewModel.readSettingGroups()

  #expect(app.viewModel.trashSettings.retentionDays == 14)
}
