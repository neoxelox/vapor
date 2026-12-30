import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// Trash: which items it shows, when it starts a process, and
// what a restore and an empty do before and after the CLI answers.

private func item(
  _ entry: String, of profile: String = "home", in location: TrashLocation = .device,
  path: String? = nil, isFolder: Bool = false
) -> TrashItem {
  TrashItem(
    id: TrashItem.ID(profileId: profile, location: location, entry: entry),
    originalPath: path ?? "/\(profile)/\(entry).txt",
    restoresTo: path ?? "/\(profile)/\(entry).txt",
    isFolder: isFolder, storedAt: "/trash/\(entry)", canOpen: !isFolder)
}

private func refusal(_ reason: String) -> VaporCLIServiceError {
  .commandFailed(arguments: [], exitCode: 1, standardError: "vapor: \(reason)\n")
}

/// An app whose window shows Trash of the profile `home`.
@MainActor
private struct TrashApp {
  let fixture: AppFixture
  var viewModel: AppShellViewModel { fixture.viewModel }
  var controller: RecordingServiceController { fixture.controller }

  init(_ items: [TrashItem], onScreen: Bool = true) async throws {
    fixture = try AppFixture()
    fixture.controller.profileList = [
      SyncProfile(id: "home", name: "Home", providerKind: "filesystem"),
      SyncProfile(id: "work", name: "Work", providerKind: "filesystem"),
    ]
    fixture.controller.trash = items
    fixture.viewModel.healthMonitor.readNow()
    await fixture.settle()
    fixture.controller.operations = []
    if onScreen {
      fixture.viewModel.setTrashOnScreen(true)
      await settle()
      fixture.controller.operations = []
    }
  }

  /// Returns when the action that was started has ended, with the reads
  /// after it on the screen.
  func settle() async {
    await drain(AppShellViewModel.trashQueue)
    await fixture.settle()
    // A read that came while another one ran starts a second one.
    await drain(AppShellViewModel.trashReadQueue)
    await drain(AppShellViewModel.trashReadQueue)
  }

  /// Starts the restore and returns when it runs, so the ones before it
  /// have ended. What this returns lets it go on.
  func restoreThatWaits(_ item: TrashItem) -> () -> Void {
    let started = DispatchSemaphore(value: 0)
    let goOn = DispatchSemaphore(value: 0)
    controller.onOperation = {
      if $0 == "restore(\(item.id.profileId) \(item.id.location.rawValue) \(item.id.entry))" {
        started.signal()
        goOn.wait()
      }
    }
    viewModel.restore(item)
    started.wait()
    return { goOn.signal() }
  }

  /// Returns when each copy that was started has ended.
  func settleCopies() async {
    await withCheckedContinuation { continuation in
      AppShellViewModel.copyQueue.async(flags: .barrier) {
        DispatchQueue.main.async { continuation.resume() }
      }
    }
    await settle()
  }

  private func drain(_ queue: DispatchQueue) async {
    await withCheckedContinuation { continuation in
      queue.async { DispatchQueue.main.async { continuation.resume() } }
    }
  }

  /// The operations on the trash, with no read of the daemon.
  var trashOperations: [String] {
    controller.operations.filter { $0.contains("trash") || $0.contains("restore") }
  }

  var shown: [String]? {
    if case .items(let items, _, _) = viewModel.trashContent { items.map(\.id.entry) } else { nil }
  }

  /// The places of the selected profile that the pane says it misses.
  var missing: [TrashLocation]? {
    if case .items(_, let unread, _) = viewModel.trashContent {
      unread.map(\.place.location)
    } else {
      nil
    }
  }

  /// The items whose restore did not work, with the reason that the pane
  /// has for each.
  var refused: [String: String] {
    Dictionary(
      uniqueKeysWithValues: viewModel.trash.refused.map { ($0.item.id.entry, $0.reason) })
  }

  /// The place and the count of the question that is on the screen.
  var question: String? {
    viewModel.trash.question.map { "\($0.place.location.rawValue) \($0.items.count)" }
  }
}

@MainActor
@Test
func thePaneListsBothPlacesOfTheSelectedProfileInTheOrderOfTheCLI() async throws {
  let app = try await TrashApp([
    item("3"), item("2026-12-06/b", in: .cloud), item("2", of: "work"), item("1"),
  ])
  #expect(app.shown == ["3", "2026-12-06/b", "1"])

  app.viewModel.selectProfile("work")
  #expect(app.shown == ["2"])
}

@MainActor
@Test
func theTrashIsReadOnlyWhileThePaneIsOnTheScreen() async throws {
  let app = try await TrashApp([item("1")], onScreen: false)
  app.viewModel.healthMonitor.readNow()
  app.viewModel.readTrash()
  await app.settle()
  #expect(app.trashOperations.isEmpty)

  app.viewModel.setTrashOnScreen(true)
  app.viewModel.setTrashOnScreen(true)
  #expect(app.viewModel.trashContent == .reading)
  await app.settle()
  #expect(app.trashOperations == ["trash"], "the pane can say two times that it is there")

  // One for the tick of the app.
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  #expect(app.trashOperations == ["trash", "trash"])

  app.viewModel.setTrashOnScreen(false)
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  #expect(app.trashOperations.count == 2)
  #expect(app.viewModel.trashContent == .reading, "the next look starts with no old item")
}

@MainActor
@Test
func withNoProfileThePaneSaysSoAndStartsNoProcess() async throws {
  let app = try await TrashApp([item("1")], onScreen: false)
  app.controller.profileList = []
  try app.fixture.writeConfiguration("{}")
  app.viewModel.setTrashOnScreen(true)
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  app.controller.operations = []

  app.viewModel.healthMonitor.readNow()
  app.viewModel.askToEmptyTrash()
  await app.settle()

  #expect(app.viewModel.trashContent == .noProfile)
  #expect(app.trashOperations.isEmpty)
  #expect(app.question == nil)
}

@MainActor
@Test
func aReadThatFailsShowsItsReasonAndNoOldItem() async throws {
  let app = try await TrashApp([item("1")])
  app.controller.failures["trash"] = refusal("the runtime directory cannot be read")
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  #expect(
    app.viewModel.trashContent == .unreadable(reason: "the runtime directory cannot be read"))

  app.controller.failures = [:]
  app.viewModel.readTrash()
  await app.settle()
  #expect(app.shown == ["1"])
}

@MainActor
@Test
func aListOfProfilesThatFailsIsSaidAndCanBeTriedAgain() async throws {
  let fixture = try AppFixture()
  let viewModel = fixture.viewModel
  fixture.controller.failures["profiles"] = refusal("vapor.json is not valid")
  viewModel.setTrashOnScreen(true)
  #expect(viewModel.trashContent == .reading, "nobody asked the daemon yet")
  viewModel.healthMonitor.readNow()
  await fixture.settle()
  #expect(
    viewModel.trashContent
      == .unreadable(reason: viewModel.localized("trash_profiles_unreadable_detail")))
  viewModel.state.syncState = .error
  viewModel.state.syncDetail = "line 3 of vapor.json is not valid"
  #expect(viewModel.trashContent == .unreadable(reason: "line 3 of vapor.json is not valid"))

  fixture.controller.failures = [:]
  fixture.controller.profileList = [
    SyncProfile(id: "home", name: "Home", providerKind: "filesystem")
  ]
  viewModel.readTrashAgain()
  await fixture.settle()
  await fixture.settle(AppShellViewModel.trashReadQueue)
  #expect(viewModel.trashContent.isEmptyTrash)
}

@MainActor
@Test
func aRestoredItemLeavesTheListAndOnlyATakenPathIsTold() async throws {
  let app = try await TrashApp([
    item("2", path: "/home/plan.txt"), item("2026-12-06/b", in: .cloud), item("1"),
  ])
  let beside = RestoredItem(aimedAt: "/home/plan.txt", path: "/home/plan~restored-2.txt")
  let taken = item("2", path: "/home/plan.txt")
  app.controller.restored = [taken.id: beside]

  app.viewModel.restore(taken)
  app.viewModel.restore(taken)
  #expect(app.viewModel.trash.restoring == [taken.id])
  await app.settle()

  #expect(app.trashOperations == ["restore(home device 2)", "trash"], "one click, one restore")
  #expect(app.shown == ["2026-12-06/b", "1"])
  #expect(app.viewModel.trash.restoring.isEmpty)
  #expect(
    app.viewModel.trash.restoredElsewhere
      == [TrashPane.RestoredElsewhere(item: taken, restored: beside)])
  #expect(app.viewModel.trash.restoredElsewhere.allSatisfy { $0.isBeside })

  app.viewModel.restore(item("2026-12-06/b", in: .cloud))
  await app.settle()
  #expect(app.controller.operations.contains("restore(home cloud 2026-12-06/b)"))
  #expect(app.shown == ["1"])
  #expect(app.viewModel.trash.restoredElsewhere.isEmpty, "it is back at its old path")
}

@MainActor
@Test
func anItemOfTheCloudFolderThatComesBackToTheLocalFolderIsTold() async throws {
  var mirrored = item("2026-12-06/b", in: .cloud, path: "/cloud/b.txt")
  mirrored.restoresTo = "/home/b.txt"
  let app = try await TrashApp([mirrored])

  app.viewModel.restore(mirrored)
  await app.settle()

  let told = try #require(app.viewModel.trash.restoredElsewhere.first)
  #expect(told.path == "/home/b.txt")
  #expect(!told.isBeside, "nothing was in its way")
}

@MainActor
@Test
func aRestoreTellsWhereItAimedAlsoWhenTheModeChangedSinceTheList() async throws {
  // Listed in two-way; the profile was push-only when the restore ran.
  let listed = item("2026-12-06/b", in: .cloud, path: "/cloud/b.txt")
  let app = try await TrashApp([listed])
  app.controller.restored = [
    listed.id: RestoredItem(aimedAt: "/home/b.txt", path: "/home/b.txt")
  ]

  app.viewModel.restore(listed)
  await app.settle()

  let told = try #require(app.viewModel.trash.restoredElsewhere.first)
  #expect(told.path == "/home/b.txt")
  #expect(!told.isBeside, "no item was at the path that the restore aimed at")
}

@MainActor
@Test
func aPullOnlyProfileRestoresNothingAndEmptiesTheTrashOfThisDeviceOnly() async throws {
  var onDevice = item("1")
  var inCloud = item("2026-12-06/b", in: .cloud)
  onDevice.restoresTo = nil
  inCloud.restoresTo = nil
  onDevice.refusal = VaporConstants.Trash.refusedPullOnly
  inCloud.refusal = VaporConstants.Trash.refusedPullOnly
  let app = try await TrashApp([onDevice, inCloud], onScreen: false)
  app.controller.keptPlaces = [inCloud.id.place]
  app.viewModel.setTrashOnScreen(true)
  await app.settle()
  app.controller.operations = []

  app.viewModel.restore(onDevice)
  app.viewModel.restore(inCloud)
  #expect(app.viewModel.trash.restoring.isEmpty)
  #expect(app.viewModel.trash.canDelete(anyOf: [inCloud, onDevice]))

  app.viewModel.askToEmptyTrash()
  #expect(app.question == "device 1")
  app.viewModel.emptyTrash()
  await app.settle()
  #expect(app.trashOperations == ["empty-trash(home device)", "trash"])
  #expect(app.question == nil, "no question about the cloud folder")
  #expect(app.shown == ["2026-12-06/b"])
  #expect(!app.viewModel.trash.canDelete(anyOf: [inCloud]), "nothing is left to delete")
}

@MainActor
@Test
func aRefusedRestoreKeepsTheItemAndShowsTheReasonThere() async throws {
  let app = try await TrashApp([item("2"), item("1")])
  let reason = "cannot restore trash entry 1: trash entry 1 is in use; try again in a moment"
  app.controller.failures["restore(home device 1)"] = refusal(reason)

  app.viewModel.restore(item("1"))
  await app.settle()

  #expect(app.shown == ["2", "1"])
  #expect(app.viewModel.trash.refusal(of: item("1").id)?.reason == reason)
  #expect(app.viewModel.trash.refusal(of: item("2").id) == nil)

  // The reason goes with the next restore, and with the pane.
  app.viewModel.restore(item("2"))
  #expect(app.refused.isEmpty)
  await app.settle()
  app.viewModel.restore(item("1"))
  await app.settle()
  #expect(app.refused == ["1": reason])
  app.viewModel.leaveTrash()
  #expect(app.refused.isEmpty)
  #expect(app.viewModel.state.actionFailure == nil)
}

@MainActor
@Test
func restoresThatRunSideBySideHaveAResultEach() async throws {
  let app = try await TrashApp([item("4"), item("3"), item("2"), item("1")])
  app.controller.failures["restore(home device 1)"] = refusal("the disk is full")
  app.controller.failures["restore(home device 2)"] = RestoreRefusal.blocked
  app.controller.restored = [
    item("3").id: RestoredItem(aimedAt: "/home/3.txt", path: "/home/3~restored.txt")
  ]

  // The last two clicks come when the first restore has failed and the
  // second one runs.
  app.viewModel.restore(item("1"))
  let goOn = app.restoreThatWaits(item("2"))
  await app.fixture.settle(AppShellViewModel.trashReadQueue)
  #expect(app.refused == ["1": "the disk is full"])
  app.viewModel.restore(item("3"))
  app.viewModel.restore(item("4"))
  goOn()
  await app.settle()

  #expect(app.shown == ["2", "1"])
  #expect(
    app.refused == [
      "1": "the disk is full", "2": app.viewModel.localized("failure_reason_trash_blocked"),
    ])
  #expect(app.viewModel.trash.restoredElsewhere.map(\.path) == ["/home/3~restored.txt"])
}

@MainActor
@Test
func aRestoreOfAnItemThatIsGoneReadsTheListAndSaysSo() async throws {
  let app = try await TrashApp([item("2"), item("1")])
  app.controller.trash.removeLast()
  app.controller.failures["restore(home device 1)"] = RestoreRefusal.gone

  app.viewModel.restore(item("1"))
  await app.settle()

  #expect(app.shown == ["2"])
  #expect(app.refused == ["1": app.viewModel.localized("failure_reason_trash_gone")])
}

@MainActor
@Test
func emptyWaitsForTheListAfterAChangeAlsoWhileTheDaemonStarts() async throws {
  let app = try await TrashApp([item("2"), item("1")])
  let followUps = app.fixture.holdFollowUps()
  app.controller.statuses = [.sample(runState: "starting")]

  // The restore ended, and no list came after it yet.
  let answer = app.fixture.readThatWaits()
  app.viewModel.restore(item("1"))
  await app.fixture.settle(AppShellViewModel.trashQueue)
  #expect(app.shown == ["2"])
  #expect(!app.viewModel.trash.canBeEmptied)
  app.viewModel.askToEmptyTrash()
  #expect(app.question == nil, "the mark of the old list names two items")

  answer()
  await app.settle()
  #expect(followUps.count > 0, "the daemon still starts")
  #expect(app.viewModel.trash.canBeEmptied)
  app.viewModel.askToEmptyTrash()
  #expect(app.question == "device 1")
  app.controller.itemsInUse = [item("2").id]
  let answerAgain = app.fixture.readThatWaits()
  app.viewModel.emptyTrash()
  await app.fixture.settle(AppShellViewModel.trashQueue)
  #expect(!app.viewModel.trash.canBeEmptied, "an Empty that failed can have deleted some items")
  answerAgain()
  await app.settle()
  #expect(app.viewModel.trash.canBeEmptied)
  #expect(app.viewModel.state.actionFailure?.action == .emptyTrash)
}

@MainActor
@Test
func emptyAsksOneTimeForEachPlaceAndDeletesOnlyWhatTheUserConfirmed() async throws {
  let items = [
    item("3"), item("2026-12-06/b", in: .cloud), item("2", of: "work"), item("1"),
  ]
  let app = try await TrashApp(items)

  app.viewModel.askToEmptyTrash()
  #expect(app.question == "device 2")
  await app.settle()
  #expect(app.trashOperations.isEmpty, "a question deletes nothing")

  app.viewModel.emptyTrash()
  #expect(app.question == nil)
  #expect(app.viewModel.trash.isEmptying)
  await app.settle()
  #expect(app.trashOperations == ["empty-trash(home device)", "trash"])
  #expect(app.question == "cloud 1")
  #expect(app.shown == ["2026-12-06/b"])

  app.viewModel.keepTrash()
  await app.settle()
  #expect(app.question == nil)
  #expect(app.controller.trash == [items[1], items[2]])
  #expect(!app.viewModel.trash.isEmptying)
}

@MainActor
@Test
func aNoForOnePlaceStillAsksAboutTheNext() async throws {
  let app = try await TrashApp([item("1"), item("2026-12-06/b", in: .cloud)])

  app.viewModel.askToEmptyTrash()
  app.viewModel.keepTrash()
  #expect(app.question == nil, "the window closes the first question before the next one")
  await app.settle()
  #expect(app.question == "cloud 1")
  app.viewModel.emptyTrash()
  await app.settle()

  #expect(app.controller.trash == [item("1")])
  #expect(!app.controller.operations.contains("empty-trash(home device)"))
  #expect(app.question == nil)
}

@MainActor
@Test
func anEmptyBehindAnotherWindowStillAsksAboutTheNextPlace() async throws {
  let app = try await TrashApp([item("1"), item("2026-12-06/b", in: .cloud)])

  app.viewModel.askToEmptyTrash()
  app.viewModel.emptyTrash()
  app.viewModel.setTrashOnScreen(false)
  await app.settle()

  #expect(app.question == "cloud 1")
}

@MainActor
@Test
func emptyAsksNothingWithoutAnItemAndDeletesNothingWithoutAQuestion() async throws {
  let app = try await TrashApp([item("1", of: "work")])

  app.viewModel.askToEmptyTrash()
  #expect(app.question == nil)
  app.viewModel.emptyTrash()
  await app.settle()
  #expect(app.trashOperations.isEmpty)

  // A question that the pane took away with it is no yes either.
  app.viewModel.selectProfile("work")
  app.viewModel.askToEmptyTrash()
  #expect(app.question == "device 1")
  app.viewModel.leaveTrash()
  app.viewModel.emptyTrash()
  await app.settle()
  #expect(app.trashOperations.isEmpty)
}

@MainActor
@Test
func anItemThatCameAfterTheQuestionIsNotDeletedWithTheOthers() async throws {
  let app = try await TrashApp([item("1")])
  app.viewModel.askToEmptyTrash()
  app.controller.trash.insert(item("2"), at: 0)

  app.viewModel.emptyTrash()
  await app.settle()

  #expect(app.controller.trash.count == 2)
  #expect(app.shown == ["2", "1"])
  #expect(app.question == "device 2")
  #expect(app.viewModel.trash.question?.isAskedAgain == true)

  // The same count is not the same items.
  app.controller.trash[1] = item("0")
  app.viewModel.emptyTrash()
  await app.settle()
  #expect(app.controller.trash.count == 2)
  #expect(app.question == "device 2")

  app.viewModel.emptyTrash()
  await app.settle()
  #expect(app.controller.trash.isEmpty)
  #expect(app.question == nil)
}

@MainActor
@Test
func aChangedTrashAsksAgainBehindAnotherWindowAndNotAfterThePaneWent() async throws {
  let app = try await TrashApp([item("1")])
  app.viewModel.askToEmptyTrash()
  app.controller.trash.insert(item("2"), at: 0)
  app.viewModel.emptyTrash()
  app.viewModel.setTrashOnScreen(false)
  await app.settle()
  #expect(app.question == "device 2")
  #expect(app.viewModel.trash.question?.isAskedAgain == true)
  #expect(app.viewModel.trashContent == .reading, "the next look starts with no old item")

  app.viewModel.setTrashOnScreen(true)
  app.controller.trash.insert(item("3"), at: 0)
  app.viewModel.emptyTrash()
  app.viewModel.leaveTrash()
  await app.settle()
  #expect(app.question == nil)
  #expect(app.controller.trash.count == 3)
}

@MainActor
@Test
func anEmptyThatLeavesItemsSaysSoAndAsksNoMore() async throws {
  let app = try await TrashApp([item("2"), item("1"), item("2026-12-06/b", in: .cloud)])
  app.controller.itemsInUse = [item("1").id]

  app.viewModel.askToEmptyTrash()
  app.viewModel.emptyTrash()
  await app.settle()

  #expect(
    app.viewModel.state.actionFailure
      == ActionFailure(
        action: .emptyTrash, profileId: "home",
        reason: app.viewModel.localized("failure_reason_trash_item_left")))
  #expect(app.shown == ["1", "2026-12-06/b"])
  #expect(app.question == nil)

  app.controller.failures["empty-trash(home device)"] = refusal("the disk is read-only")
  app.viewModel.askToEmptyTrash()
  app.viewModel.emptyTrash()
  await app.settle()
  #expect(app.viewModel.state.actionFailure?.reason == "the disk is read-only")
  #expect(app.shown == ["1", "2026-12-06/b"])
}

@MainActor
@Test
func aPlaceThatCannotBeReadIsNamedWithItsProfileOnly() async throws {
  func away(_ profile: String, _ location: TrashLocation) -> UnreadTrash {
    UnreadTrash(
      place: TrashPlace(profileId: profile, location: location), path: "/\(profile)/trash",
      reason: "no such folder")
  }
  let app = try await TrashApp([item("1"), item("2026-12-06/b", in: .cloud)])
  #expect(app.missing == [])
  app.viewModel.askToEmptyTrash()
  app.viewModel.keepTrash()
  await app.settle()
  #expect(app.question == "cloud 1")

  // The disk of the cloud folder goes while the question is there.
  app.controller.trash.removeLast()
  app.controller.unreadTrash = [away("home", .cloud), away("work", .device)]
  app.viewModel.emptyTrash()
  await app.settle()

  #expect(app.question == nil, "there is nothing left to ask about")
  #expect(app.viewModel.state.actionFailure == nil)
  #expect(app.shown == ["1"])
  #expect(app.missing == [.cloud])
}

@MainActor
@Test
func aListWithAProblemIsNoEmptyTrash() async throws {
  let app = try await TrashApp([])
  #expect(app.viewModel.trashContent.isEmptyTrash)

  // The list of the profiles is from before, and the file is cut off now.
  let problem = "vapor.json cannot be read: it is cut off"
  app.controller.trashProblems = [problem]
  app.viewModel.readTrashAgain()
  await app.settle()

  #expect(app.viewModel.trashContent == .items([], unread: [], problems: [problem]))
  #expect(!app.viewModel.trashContent.isEmptyTrash)
}

@MainActor
@Test
func anEmptyThatLeavesWhatNoListCanShowDidNotFail() async throws {
  let app = try await TrashApp([item("1")])
  app.controller.unreadTrash = [
    UnreadTrash(
      place: TrashPlace(profileId: "home", location: .device), path: "/home/trash",
      reason: "a name is not valid text")
  ]

  app.viewModel.askToEmptyTrash()
  app.viewModel.emptyTrash()
  await app.settle()

  #expect(app.shown == [])
  #expect(app.missing == [.device])
  #expect(app.viewModel.state.actionFailure == nil)
  #expect(app.question == nil)
}

@MainActor
@Test
func aFileOpensAsACopyAndItsPreviewIsTheFileItself() async throws {
  let folder = item("2", isFolder: true)
  let app = try await TrashApp([folder, item("1")])
  var opened: [String] = []
  var shown: [String] = []

  app.viewModel.look(at: item("1")) { shown.append($0.path()) }
  #expect(app.viewModel.trash.preview?.storedAt == "/trash/1")
  let open: @MainActor (URL) -> Bool = {
    opened.append($0.path())
    return true
  }
  app.viewModel.openCopy(of: item("1"), open)
  // A second click on the way of the first one opens nothing more.
  app.viewModel.openCopy(of: item("1"), open)
  await app.settleCopies()
  #expect(opened == ["/copies/1.txt"])
  #expect(app.controller.operations.filter { $0.hasPrefix("copy") } == ["copy(home device 1)"])

  // A folder has nothing to preview, and no copy.
  app.viewModel.endLook()
  app.viewModel.look(at: folder) { shown.append($0.path()) }
  app.viewModel.openCopy(of: folder, open)
  await app.settleCopies()
  #expect(shown == ["/trash/2"])
  #expect(app.viewModel.trash.preview == nil)
  #expect(opened == ["/copies/1.txt"])
}

@MainActor
@Test
func aLongCopySaysThatItRunsAndCancelEndsItWithNoFailure() async throws {
  let app = try await TrashApp([item("1")])
  app.controller.copiesWait = true
  var opened = 0

  app.viewModel.openCopy(of: item("1"), saysItRunsAfter: 0) { _ in
    opened += 1
    return true
  }
  await app.fixture.settle()
  #expect(app.viewModel.trash.opening == [item("1").id])
  app.viewModel.cancelOpen(item("1").id)
  await app.settleCopies()

  #expect(app.viewModel.trash.opening.isEmpty)
  #expect(app.refused.isEmpty)
  #expect(opened == 0)
}

/// The copy can be there at the moment of the click on Cancel.
@MainActor
@Test
func aCancelNextToTheEndOfACopyOpensNothing() async throws {
  let app = try await TrashApp([item("1")])
  // The click comes while the copy ends, so it is on this actor before the
  // answer of the copy is.
  app.controller.onOperation = { [viewModel = app.viewModel] operation in
    guard operation.hasPrefix("copy") else {
      return
    }
    DispatchQueue.main.async { viewModel.cancelOpen(item("1").id) }
  }
  app.viewModel.openCopy(of: item("1")) { _ in
    Issue.record("nothing opens")
    return true
  }
  await app.settleCopies()
  #expect(app.controller.operations.filter { $0.hasPrefix("copy") } == ["copy(home device 1)"])
  #expect(app.refused.isEmpty)
}

@MainActor
@Test
func aCopyThatDoesNotWorkSaysWhyAtItsRow() async throws {
  let app = try await TrashApp([item("1")])
  app.controller.failures["copy(home device 1)"] = refusal("a copy needs 3.2 GB more room")

  app.viewModel.openCopy(of: item("1")) { _ in
    Issue.record("nothing opens")
    return true
  }
  await app.settleCopies()

  let refused = try #require(app.viewModel.trash.refusal(of: item("1").id))
  #expect(refused.action == .openItem)
  #expect(refused.reason == "a copy needs 3.2 GB more room")
}

@MainActor
@Test
func aFileThatNoProgramTakesSaysSo() async throws {
  let app = try await TrashApp([item("1")])
  app.viewModel.openCopy(of: item("1")) { _ in false }
  await app.settleCopies()
  let refused = try #require(app.viewModel.trash.refusal(of: item("1").id))
  #expect(refused.reason == "no app on this Mac opens files of this kind")
}

/// The preview of a link shows a file that is not in the trash.
@MainActor
@Test
func aLinkShowsInTheFinderAndHasNoPreview() async throws {
  let folder = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
  try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
  defer { try? FileManager.default.removeItem(at: folder) }
  let link = folder.appending(path: "link")
  try FileManager.default.createSymbolicLink(at: link, withDestinationURL: folder)
  var linked = item("1")
  linked.storedAt = link.path(percentEncoded: false)
  let app = try await TrashApp([linked])
  var shown: [URL] = []
  app.viewModel.look(at: linked) { shown.append($0) }
  #expect(shown.count == 1)
  #expect(app.viewModel.trash.preview == nil)
}

/// Another device restored it, or its time in the trash is over.
@MainActor
@Test
func thePreviewEndsWhenItsFileLeavesTheTrash() async throws {
  let app = try await TrashApp([item("2"), item("1")])
  app.viewModel.look(at: item("1")) { _ in }
  app.viewModel.readTrash()
  await app.settle()
  #expect(app.viewModel.trash.preview?.id == item("1").id)

  app.controller.trash.removeLast()
  app.viewModel.readTrash()
  await app.settle()
  #expect(app.viewModel.trash.preview == nil)
}
