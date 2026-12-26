import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// The pages Help and Ignored: what they read and when, which rows they show for
// the selected profile, and the texts that it makes of the answers.

private let homeRoot = "/Users/test/Sync"

private func status(
  homeBlocked: UInt64 = 0, homeFailed: UInt64 = 0, ignoredPaths: UInt64? = 3,
  homeState: String = VaporConstants.RunState.running, homeReason: String? = nil,
  unreadRules: UInt64? = 0
) -> DaemonStatusSnapshot {
  var home = ProfileStatusSnapshot.sample(
    id: "home", runState: homeState, runReason: homeReason, queued: 2, failed: homeFailed,
    blocked: homeBlocked, unreadRules: unreadRules)
  home.throttle = Throttle(state: VaporConstants.ThrottleState.light, reason: "on battery")
  home.ignoredPaths = ignoredPaths
  var snapshot = DaemonStatusSnapshot.sample(profiles: [home, .sample(id: "work")])
  snapshot.resources = ResourceUse(cpuUsedPercent: 2, cpuLimitPercent: 15)
  return snapshot
}

private func work(_ id: Int64, of profile: String = "home", stage: String = "queued")
  -> WorkItem
{
  WorkItem(
    id: id, profileId: profile, path: "\(homeRoot)/\(id).txt", action: "upload", stage: stage)
}

private func cannotSync(_ id: Int64, failed: Bool = false) -> CannotSyncFile {
  CannotSyncFile(
    id: id, profileId: "home", hasFailed: failed, path: "\(homeRoot)/\(id).txt",
    action: "upload", reason: "permission denied",
    nextAttemptMs: failed ? nil : 1_700_000_000_000)
}

/// The folder `private`, whose ignore file cannot be read, as `vapor
/// blocked` and `vapor ignored` give it.
private let heldFolder = CannotSyncFile(
  id: 7, profileId: "home", hasFailed: false, path: "\(homeRoot)/private", action: "reconcile",
  reason: "cannot read the ignore file \(homeRoot)/private/.vaporignore: permission denied")
private let unreadFile = UnreadRules(
  path: "\(homeRoot)/private/.vaporignore", isFolder: false, error: "permission denied")

/// An app with the profiles `home` and `work`, `home` selected.
@MainActor
private struct DiagnosticsApp {
  let fixture: AppFixture
  var viewModel: AppShellViewModel { fixture.viewModel }
  var controller: RecordingServiceController { fixture.controller }

  init(_ snapshot: DaemonStatusSnapshot = status(), onScreen: Bool = true) async throws {
    fixture = try AppFixture()
    fixture.controller.profileList = [
      SyncProfile(id: "home", name: "Home", providerKind: "filesystem", localRoot: homeRoot),
      SyncProfile(
        id: "work", name: "Work", providerKind: "filesystem", localRoot: "/Users/test/Work"),
    ]
    fixture.controller.statuses = [snapshot]
    fixture.viewModel.healthMonitor.readNow()
    await fixture.settle()
    fixture.controller.operations = []
    if onScreen {
      show()
      await settle()
    }
  }

  /// The pane on the screen, as a window that was covered shows again.
  func show() {
    viewModel.setDiagnosticsOnScreen(true)
  }

  /// The user opens the pane, from the sidebar or with a window.
  func open() {
    viewModel.setDiagnosticsOnScreen(true)
    viewModel.diagnosticsOpened()
  }

  /// A read of the daemon, as the app makes one.
  func readDaemon(_ snapshot: DaemonStatusSnapshot? = nil) async {
    if let snapshot {
      controller.statuses = [snapshot]
    }
    viewModel.healthMonitor.readNow()
    await settle()
  }

  /// Returns when the reads that were started have ended, with their
  /// answers on the screen.
  func settle() async {
    await fixture.settle()
    for queue in [
      AppShellViewModel.diagnosticsQueue, AppShellViewModel.ignoredQueue,
      // A read for a profile that is no longer selected starts another.
      AppShellViewModel.diagnosticsQueue,
    ] {
      await withCheckedContinuation { continuation in
        queue.async { DispatchQueue.main.async { continuation.resume() } }
      }
    }
  }

  /// The processes of the pane, with no read of the daemon. The walks
  /// run on a queue of their own, so the order is not the order of the
  /// starts.
  var reads: [String] {
    controller.operations.filter {
      $0 == "diagnostics" || $0.hasPrefix("blocked(") || $0.hasPrefix("ignored(")
    }.sorted()
  }

  /// What the ignored paths name as rules that cannot be read; `nil`
  /// while they show no list.
  var unreadPaths: [String]? {
    if case .paths(_, let unread, _, _, _) = viewModel.ignoredContent {
      unread.map(\.path)
    } else {
      nil
    }
  }

  var workIds: [Int64]? {
    if case .items(let items, _, _, _) = viewModel.workContent { items.map(\.id) } else { nil }
  }
}

@MainActor
@Test
func thePaneStartsNoProcessWhileItIsNotOnTheScreen() async throws {
  let app = try await DiagnosticsApp(onScreen: false)
  await app.readDaemon()
  #expect(app.reads.isEmpty)

  app.show()
  await app.settle()
  // No file of `home` cannot sync, so that list needs no process.
  #expect(app.reads == ["diagnostics", "ignored(home)"])
  #expect(app.viewModel.cannotSyncContent == .none)

  app.viewModel.setDiagnosticsOnScreen(false)
  app.controller.operations = []
  await app.readDaemon()
  #expect(app.reads.isEmpty)
}

@MainActor
@Test
func aFileThatCannotSyncIsInItsOwnListAndNotInTheWork() async throws {
  let app = try await DiagnosticsApp(status(homeBlocked: 1, homeFailed: 1), onScreen: false)
  app.controller.cannotSync["home"] = CannotSyncList(
    files: [cannotSync(4), cannotSync(2, failed: true)], blocked: 1, failed: 1)
  app.controller.workListAnswer = WorkList(
    items: [work(4, stage: "retrying"), work(5), work(6, of: "work")])
  app.show()
  await app.settle()

  #expect(app.reads == ["blocked(home)", "diagnostics", "ignored(home)"])
  #expect(
    app.viewModel.cannotSyncContent
      == .files(
        held: [], waiting: [cannotSync(4)], stopped: [cannotSync(2, failed: true)], count: 2,
        isCut: false, unread: []))
  #expect(app.workIds == [5])

  // Another profile, which does not run: its row counts no file
  // whatever its state database holds, so the database is read.
  let stopped = CannotSyncFile(
    id: 9, profileId: "work", hasFailed: true, path: "/Users/test/Work/9.txt",
    action: "upload", reason: "permission denied")
  app.controller.cannotSync["work"] = CannotSyncList(files: [stopped], blocked: 0, failed: 1)
  app.viewModel.selectProfile("work")
  app.controller.operations = []
  app.viewModel.readDiagnostics()
  await app.settle()
  #expect(app.reads == ["blocked(work)", "diagnostics", "ignored(work)"])
  #expect(
    app.viewModel.cannotSyncContent
      == .files(
        held: [], waiting: [], stopped: [stopped], count: 1, isCut: false, unread: []))
  #expect(app.workIds == [6])
}

@MainActor
@Test
func theWorkIsReadAgainWithEachReadOfTheDaemon() async throws {
  let app = try await DiagnosticsApp()
  app.controller.operations = []
  app.controller.workListAnswer = WorkList(items: [work(5)])
  await app.readDaemon()
  #expect(app.reads == ["diagnostics"])
  #expect(app.workIds == [5])
}

@MainActor
@Test
func withNoAnswerOfTheDaemonThePaneAsksItNothingAndLogsNoFault() async throws {
  let app = try await DiagnosticsApp()
  app.controller.operations = []
  // A stopped daemon, which is asked nothing, then one that runs again.
  app.controller.healths = [.stoppedExpected, .running]
  await app.readDaemon()

  // The files that cannot sync are in the state database. A daemon that
  // gives no count of ignored paths gives no new one, so no walk starts.
  #expect(app.reads == ["blocked(home)"])
  #expect(app.viewModel.workContent == .noAnswer)
  // A read that the daemon left during its run says so at INFO.
  #expect(
    AppShellViewModel.logLevel(
      ofFailedWorkRead: "daemon not running", before: nil, daemonAnswers: false) == .info)

  app.controller.operations = []
  await app.readDaemon()
  #expect(app.reads == ["diagnostics"])
  #expect(app.workIds == [])
}

@MainActor
@Test
func aWorkReadThatFailsWhileTheDaemonAnswersShowsInThePaneAndTheLog() async throws {
  let app = try await DiagnosticsApp(onScreen: false)
  let reason = "the answer of the daemon could not be read"
  app.controller.failures["diagnostics"] = VaporCLIServiceError.commandFailed(
    arguments: [], exitCode: 1, standardError: "vapor: \(reason)\n")
  app.show()
  await app.settle()

  #expect(app.viewModel.workContent == .unreadable(reason: reason))
  // One WARNING for each cause, not one for each read.
  #expect(
    AppShellViewModel.logLevel(ofFailedWorkRead: reason, before: nil, daemonAnswers: true)
      == .warning)
  #expect(
    AppShellViewModel.logLevel(ofFailedWorkRead: reason, before: reason, daemonAnswers: true)
      == nil)
}

@MainActor
@Test
func aReadThatFailsAfterAGoodOneShowsItsReasonInPlaceOfTheList() async throws {
  let app = try await DiagnosticsApp(status(homeFailed: 1), onScreen: false)
  let failed = cannotSync(2, failed: true)
  let ignored = IgnoredPath(path: "\(homeRoot)/a.log", isFolder: false, rule: "*.log")
  app.controller.workListAnswer = WorkList(items: [work(5)])
  app.controller.cannotSync["home"] = CannotSyncList(files: [failed], blocked: 0, failed: 1)
  app.controller.ignored["home"] = IgnoredList(paths: [ignored])
  app.show()
  await app.settle()
  #expect(app.workIds == [5])
  #expect(
    app.viewModel.cannotSyncContent
      == .files(
        held: [], waiting: [], stopped: [failed], count: 1, isCut: false, unread: []))
  guard case .paths(let rows, _, _, _, _) = app.viewModel.ignoredContent, rows.count == 1 else {
    Issue.record("the pane shows \(app.viewModel.ignoredContent)")
    return
  }

  let reason = "the state database is locked"
  let failure = VaporCLIServiceError.commandFailed(
    arguments: [], exitCode: 1, standardError: "vapor: \(reason)\n")
  app.controller.failures = [
    "diagnostics": failure, "blocked(home)": failure, "ignored(home)": failure,
  ]
  await app.readDaemon()
  app.viewModel.readIgnoredAgain()
  await app.settle()
  #expect(app.viewModel.workContent == .unreadable(reason: reason))
  #expect(app.viewModel.cannotSyncContent == .unreadable(reason: reason))
  #expect(app.viewModel.ignoredContent == .unreadable(reason: reason))

  // The next good read shows the list again.
  app.controller.failures = [:]
  await app.readDaemon()
  app.viewModel.readIgnoredAgain()
  await app.settle()
  #expect(app.workIds == [5])
  #expect(
    app.viewModel.cannotSyncContent
      == .files(
        held: [], waiting: [], stopped: [failed], count: 1, isCut: false, unread: []))
  guard case .paths = app.viewModel.ignoredContent else {
    Issue.record("the pane shows \(app.viewModel.ignoredContent)")
    return
  }
}

@MainActor
@Test
func aReadOfTheDaemonThatFailedAsksItForNoWork() async throws {
  let app = try await DiagnosticsApp()
  #expect(app.workIds == [])
  app.controller.operations = []
  app.viewModel.applyFailedReading(
    VaporCLIServiceError.commandFailed(
      arguments: [], exitCode: 1, standardError: "vapor: the service could not be read\n"))
  await app.settle()
  // The state database needs no daemon, and the count of the ignored
  // paths is not a new one.
  #expect(app.reads == ["blocked(home)"])
  #expect(app.viewModel.workContent == .noAnswer)
}

@MainActor
@Test
func theIgnoredPathsAreWalkedAtAnOpenANewProfileOrCountOrRefreshOnly() async throws {
  let app = try await DiagnosticsApp()
  #expect(app.reads.filter { $0.hasPrefix("ignored") } == ["ignored(home)"])

  // The same count, and a window that was covered shows again: the list
  // that the pane holds stays.
  app.controller.operations = []
  await app.readDaemon()
  app.viewModel.setDiagnosticsOnScreen(false)
  app.show()
  await app.settle()
  #expect(!app.reads.contains("ignored(home)"))

  // The user opens the pane again, for example after Edit Rules.
  app.viewModel.setDiagnosticsOnScreen(false)
  app.open()
  await app.settle()
  #expect(app.reads.filter { $0.hasPrefix("ignored") } == ["ignored(home)"])

  // The same, with the open before the pane is on the screen.
  app.controller.operations = []
  app.viewModel.setDiagnosticsOnScreen(false)
  app.viewModel.diagnosticsOpened()
  app.show()
  await app.settle()
  #expect(app.reads.filter { $0.hasPrefix("ignored") } == ["ignored(home)"])

  // A full scan that counted another number.
  app.controller.operations = []
  await app.readDaemon(status(ignoredPaths: 4))
  #expect(app.reads.filter { $0.hasPrefix("ignored") } == ["ignored(home)"])

  app.controller.operations = []
  app.viewModel.readIgnoredAgain()
  await app.settle()
  #expect(app.reads == ["ignored(home)"])
}

@MainActor
@Test
func aWalkThatFailedWaitsForRefreshAndIsNotRepeatedAtEachRead() async throws {
  let app = try await DiagnosticsApp(onScreen: false)
  app.controller.failures["ignored(home)"] = VaporCLIServiceError.commandFailed(
    arguments: [], exitCode: 1, standardError: "vapor: the local folder is gone\n")
  app.show()
  await app.settle()
  guard case .unreadable = app.viewModel.ignoredContent else {
    Issue.record("the pane shows \(app.viewModel.ignoredContent)")
    return
  }

  app.controller.operations = []
  await app.readDaemon()
  #expect(!app.reads.contains("ignored(home)"))

  app.controller.failures = [:]
  app.viewModel.readIgnoredAgain()
  await app.settle()
  #expect(
    app.viewModel.ignoredContent
      == .paths([], unread: [], isCut: false, daemonAnswered: true, notListed: 0))
}

/// Blocks until `semaphore` is signalled. A test that is async calls it,
/// because it cannot wait on a semaphore itself.
private func waitFor(_ semaphore: DispatchSemaphore) {
  semaphore.wait()
}

@MainActor
@Test
func oneWalkRunsAtATimeAndAHiddenPaneEndsIt() async throws {
  let app = try await DiagnosticsApp(onScreen: false)
  app.controller.walksWait = true
  let started = DispatchSemaphore(value: 0)
  app.controller.onOperation = {
    if $0 == "ignored(home)" {
      started.signal()
    }
  }
  app.show()
  waitFor(started)

  // An open of the pane while the walk runs starts no second one.
  app.viewModel.diagnosticsOpened()
  #expect(app.viewModel.diagnostics.ignored.isReading)

  // Refresh ends the first walk, and the second one starts.
  app.viewModel.readIgnoredAgain()
  waitFor(started)
  #expect(app.viewModel.diagnostics.ignored.isReading)

  // A hidden pane ends the second one, and neither says anything.
  app.viewModel.setDiagnosticsOnScreen(false)
  #expect(!app.viewModel.diagnostics.ignored.isReading)
  await app.settle()
  #expect(app.viewModel.diagnostics.ignored.value == nil)
  #expect(app.viewModel.diagnostics.ignored.failure == nil)
  #expect(app.reads.filter { $0.hasPrefix("ignored") }.count == 2)

  // The pane that comes back walks again, as no walk ended.
  app.controller.walksWait = false
  app.controller.ignored["home"] = IgnoredList(
    paths: [IgnoredPath(path: "\(homeRoot)/a.log", isFolder: false, rule: "*.log")])
  app.show()
  await app.settle()
  #expect(app.reads.filter { $0.hasPrefix("ignored") }.count == 3)
  #expect(
    app.viewModel.ignoredContent
      == .paths(
        [
          .init(
            path: "\(homeRoot)/a.log", shownPath: "a.log", isFolder: false, rule: "*.log")
        ], unread: [], isCut: false, daemonAnswered: true, notListed: 0))
}

/// One folder waits until Vapor can read its ignore file, and nothing
/// else is wrong or ignored.
@MainActor
@Test
func aFolderWithUnreadRulesIsNamedAndNoTextSaysThatAllIsWell() async throws {
  let app = try await DiagnosticsApp(
    status(homeBlocked: 1, ignoredPaths: 0, unreadRules: 1), onScreen: false)
  app.controller.cannotSync["home"] = CannotSyncList(files: [heldFolder], blocked: 1)
  app.controller.ignored["home"] = IgnoredList(unreadRules: [unreadFile])
  app.show()
  await app.settle()

  let row = AppShellViewModel.UnreadRulesRow(
    path: "\(homeRoot)/private/.vaporignore", isUnlisted: false,
    shownPath: "private/.vaporignore", shownFolder: "private", error: "permission denied")
  #expect(
    app.viewModel.ignoredContent
      == .paths([], unread: [row], isCut: false, daemonAnswered: true, notListed: 0))
  #expect(
    app.viewModel.unreadRulesText(row).hasPrefix(
      "Vapor can’t read the ignore file of this folder, so nothing in it syncs."))
  #expect(app.viewModel.ignoredCountText == "Vapor doesn’t know every rule.")

  // Nobody knows how many files the folder holds, and no try is due.
  #expect(
    app.viewModel.cannotSyncContent
      == .files(
        held: [heldFolder], waiting: [], stopped: [], count: nil, isCut: false, unread: []))
  #expect(app.viewModel.cannotSyncCountText(nil) == "Some files can’t sync.")
  #expect(app.viewModel.triesText(of: heldFolder) == "Vapor looks again each minute.")
  #expect(app.viewModel.profileHold == nil, "the other files sync")
  #expect(app.workIds == [])
  #expect(app.viewModel.noWorkText == "Nothing else waits.")

  // The list is in the state database, and with no daemon nobody looks
  // at the rules again.
  app.controller.healths = [.stoppedExpected]
  await app.readDaemon()
  #expect(app.viewModel.triesText(of: heldFolder) == nil)
  #expect(app.viewModel.profileHold == .unknown)
}

/// The folder that waits is one of the last things in the list. With no
/// such folder the number is right, also for a list that is cut.
@MainActor
@Test
func aListThatIsCutBeforeTheFolderThatWaitsGivesNoCount() async throws {
  let cases: [(unreadRules: UInt64, count: UInt64?)] = [(1, nil), (0, 1_001)]
  for (unreadRules, count) in cases {
    let app = try await DiagnosticsApp(
      status(homeBlocked: 1_001, unreadRules: unreadRules), onScreen: false)
    app.controller.cannotSync["home"] = CannotSyncList(
      files: [cannotSync(4)], blocked: 1_001, isTruncated: true)
    app.show()
    await app.settle()
    #expect(
      app.viewModel.cannotSyncContent
        == .files(
          held: [], waiting: [cannotSync(4)], stopped: [], count: count, isCut: true, unread: []))
  }
}

@MainActor
@Test
func aFolderThatCannotBeListedAndTheTopFolderAreNamedByTheirOwnPaths() async throws {
  let app = try await DiagnosticsApp(onScreen: false)
  app.controller.ignored["home"] = IgnoredList(unreadRules: [
    UnreadRules(path: "\(homeRoot)/closed", isFolder: true, error: "permission denied"),
    UnreadRules(path: "\(homeRoot)/.gitignore", isFolder: false, error: "permission denied"),
  ])
  app.show()
  await app.settle()
  guard case .paths(_, let unread, _, _, _) = app.viewModel.ignoredContent else {
    Issue.record("the pane shows \(app.viewModel.ignoredContent)")
    return
  }
  #expect(unread.map(\.shownFolder) == ["closed", homeRoot])
  #expect(unread.map(\.shownPath) == ["closed", ".gitignore"])
  #expect(
    app.viewModel.unreadRulesText(unread[0]).hasPrefix("Vapor can’t look into this folder"))
}

@MainActor
@Test
func theIgnoredPathsAreWalkedAgainWhenAWaitForRulesBeginsAndEnds() async throws {
  let app = try await DiagnosticsApp()
  let walks = { app.reads.filter { $0.hasPrefix("ignored") } }

  // The wait of a folder, with the same count of ignored paths.
  app.controller.operations = []
  app.controller.cannotSync["home"] = CannotSyncList(files: [heldFolder], blocked: 1)
  app.controller.ignored["home"] = IgnoredList(unreadRules: [unreadFile])
  await app.readDaemon(status(homeBlocked: 1, unreadRules: 1))
  #expect(walks() == ["ignored(home)"], "one change starts one walk")
  #expect(app.unreadPaths == [unreadFile.path])

  // The wait goes on, and a file that Vapor tries again is no such wait.
  app.controller.operations = []
  app.controller.cannotSync["home"] = CannotSyncList(
    files: [heldFolder, cannotSync(4)], blocked: 2)
  await app.readDaemon(status(homeBlocked: 2, unreadRules: 1))
  #expect(walks() == [])

  // The user repaired the file, and the daemon found it.
  app.controller.cannotSync["home"] = CannotSyncList()
  app.controller.ignored["home"] = IgnoredList()
  await app.readDaemon(status())
  #expect(walks() == ["ignored(home)"])
  #expect(app.unreadPaths == [])
  #expect(app.viewModel.noFileText == "Every file can sync.")

  // The rules of the top folder hold the whole profile, with no file
  // that waits. A daemon that stops then says nothing new, and neither
  // does one that comes back with the same wait.
  app.controller.operations = []
  let top = status(
    homeState: VaporConstants.RunState.error, homeReason: "cannot read the ignore file",
    unreadRules: 1)
  await app.readDaemon(top)
  #expect(walks() == ["ignored(home)"])
  app.controller.healths = [.stoppedExpected, .running]
  await app.readDaemon()
  // Its first answers come before it read the ignore files.
  await app.readDaemon(status(unreadRules: nil))
  #expect(app.viewModel.profileHold == .unknown)
  await app.readDaemon(top)
  #expect(walks() == ["ignored(home)"])

  // Nor does a profile that is switched off and on.
  var off = top
  off.profiles.removeFirst()
  await app.readDaemon(off)
  await app.readDaemon(top)
  #expect(walks() == ["ignored(home)"])
}

/// A walk is long. The reason of a full disk has other numbers at each
/// read, and it says nothing about the rules.
@MainActor
@Test
func aProblemThatChangesItsWordsStartsNoWalk() async throws {
  let app = try await DiagnosticsApp()
  app.controller.operations = []
  for free in ["3.1 GB", "2.4 GB"] {
    await app.readDaemon(
      status(homeState: VaporConstants.RunState.error, homeReason: "downloads wait: \(free) free"))
  }
  #expect(!app.reads.contains("ignored(home)"))
}

/// The walk of a Refresh ends with the pane. Nothing in the status says
/// that the list of the pane is older.
@MainActor
@Test
func aRefreshThatAHiddenPaneEndedStartsAgainAlsoWithNoCount() async throws {
  let app = try await DiagnosticsApp(status(ignoredPaths: nil))
  app.controller.walksWait = true
  let started = DispatchSemaphore(value: 0)
  app.controller.onOperation = {
    if $0 == "ignored(home)" {
      started.signal()
    }
  }
  app.viewModel.readIgnoredAgain()
  waitFor(started)
  app.viewModel.setDiagnosticsOnScreen(false)
  app.controller.walksWait = false
  app.controller.operations = []
  app.show()
  await app.settle()
  #expect(app.reads.contains("ignored(home)"))
}

/// The walk for a change of the waits ends with the pane, and the pane
/// that comes back does not show the list from before.
@MainActor
@Test
func theListFromBeforeAChangeOfTheWaitsDoesNotComeBack() async throws {
  let app = try await DiagnosticsApp(status(ignoredPaths: nil))
  app.controller.walksWait = true
  let started = DispatchSemaphore(value: 0)
  app.controller.onOperation = {
    if $0 == "ignored(home)" {
      started.signal()
    }
  }
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: status(
        ignoredPaths: nil, homeState: VaporConstants.RunState.error, homeReason: "no rules",
        unreadRules: 1)))
  waitFor(started)
  #expect(app.viewModel.ignoredContent == .reading, "the list from before is not true any more")

  app.viewModel.setDiagnosticsOnScreen(false)
  app.controller.walksWait = false
  app.controller.ignored["home"] = IgnoredList(unreadRules: [unreadFile])
  app.show()
  await app.settle()
  #expect(app.unreadPaths == [unreadFile.path])
}

@MainActor
@Test
func onlyAProfileThatSyncsHasFilesThatCanAllSync() async throws {
  let app = try await DiagnosticsApp()
  #expect(app.viewModel.profileHold == nil)
  #expect(app.viewModel.noFileText == "Every file can sync.")

  let reason = "cannot read the ignore file \(homeRoot)/.vaporignore: permission denied"
  let watches = "watching \(homeRoot); the cloud cannot be reached now (no route)"
  var away = status(homeReason: watches)
  away.profiles[0].cloudIsUnreachable = true
  var hot = status()
  hot.profiles[0].throttle = Throttle(
    state: VaporConstants.ThrottleState.suspended, reason: "critical heat")
  let holds: [(DaemonStatusSnapshot, AppShellViewModel.ProfileHold, String)] = [
    (
      status(homeState: VaporConstants.RunState.error, homeReason: reason),
      .problem(reason: reason), "This profile has a problem: \(reason)"
    ),
    (
      status(homeState: VaporConstants.RunState.paused, homeReason: "user paused"),
      .doesNotSync(reason: "user paused"), "This profile doesn’t sync now: user paused"
    ),
    (
      status(homeState: VaporConstants.RunState.starting), .doesNotSync(reason: nil),
      "This profile doesn’t sync now."
    ),
    (
      away, .cloudIsAway(reason: watches),
      "Can’t reach the cloud: \(watches)"
    ),
    (
      hot, .doesNotSync(reason: "critical heat"),
      "This profile doesn’t sync now: critical heat"
    ),
  ]
  for (snapshot, hold, text) in holds {
    await app.readDaemon(snapshot)
    #expect(app.viewModel.profileHold == hold)
    #expect(app.viewModel.holdText(hold) == text)
    #expect(app.viewModel.noFileText == "No single file is held back.")
  }

  // A daemon of an older build, in the minute after an update, does not
  // say whether it reaches the cloud, or whether a folder waits.
  var older = status(homeBlocked: 2)
  older.profiles[0].cloudIsUnreachable = nil
  older.profiles[0].unreadRules = nil
  await app.readDaemon(older)
  #expect(app.viewModel.profileHold == .unknown)
  #expect(older.profiles[0].blockedFileCount == nil)

  // A profile that is switched off has no row, and with no answer of the
  // daemon nobody knows.
  var off = status()
  off.profiles.removeFirst()
  await app.readDaemon(off)
  #expect(app.viewModel.profileHold == .doesNotSync(reason: nil))
  // One that is on and has no row: the status says why, at the top.
  off.runState = VaporConstants.RunState.error
  off.runReason = "its removal is not over yet"
  await app.readDaemon(off)
  #expect(app.viewModel.profileHold == .doesNotSync(reason: "its removal is not over yet"))
  off.profiles[0].runState = VaporConstants.RunState.error
  await app.readDaemon(off)
  #expect(
    app.viewModel.profileHold == .doesNotSync(reason: nil), "the reason is of the other profile")
  app.controller.healths = [.stoppedExpected]
  await app.readDaemon()
  #expect(app.viewModel.profileHold == .unknown)
  #expect(app.viewModel.noFileText == "No single file is held back.")
}

@MainActor
@Test
func aListOfFilesDoesNotHideThatTheWholeProfileIsHeld() async throws {
  let app = try await DiagnosticsApp(
    status(
      homeFailed: 1, homeState: VaporConstants.RunState.error, homeReason: "a folder is missing"),
    onScreen: false)
  app.controller.cannotSync["home"] = CannotSyncList(
    files: [cannotSync(2, failed: true)], blocked: 0, failed: 1)
  app.show()
  await app.settle()
  guard case .files(_, _, let stopped, _, _, _) = app.viewModel.cannotSyncContent else {
    Issue.record("the pane shows \(app.viewModel.cannotSyncContent)")
    return
  }
  #expect(stopped.map(\.id) == [2])
  #expect(app.viewModel.profileHold == .problem(reason: "a folder is missing"))
}

/// The user goes to a profile with a wait while the files of the one
/// before are read.
@MainActor
@Test
func anotherProfileWithAWaitGetsItsOwnWalk() async throws {
  var both = status(homeBlocked: 1, unreadRules: 1)
  both.profiles[1].unreadRules = 1
  both.profiles[1].blocked = 1
  var held = heldFolder
  held.profileId = "work"
  held.path = "/Users/test/Work/private"
  let app = try await DiagnosticsApp(both, onScreen: false)
  app.controller.cannotSync["work"] = CannotSyncList(files: [held], blocked: 1)
  app.controller.ignored["work"] = IgnoredList(unreadRules: [
    UnreadRules(path: "/Users/test/Work/.gitignore", isFolder: false, error: "permission denied")
  ])
  app.show()
  app.viewModel.selectProfile("work")
  await app.settle()
  await app.settle()
  #expect(app.unreadPaths == ["/Users/test/Work/.gitignore"])
  #expect(app.reads.filter { $0 == "ignored(work)" }.count == 1)
}

@MainActor
@Test
func tryAgainNowAsksTheDaemonForTheSelectedProfileOnly() async throws {
  let app = try await DiagnosticsApp()
  app.controller.operations = []
  app.viewModel.tryAgainNow()
  await app.settle()
  #expect(app.controller.operations.contains("reconcile(home)"))
  #expect(!app.controller.operations.contains("reconcile"))
}

/// A process would make the runtime directory that the removal takes
/// away.
@MainActor
@Test
func whileVaporIsRemovedThePaneStartsNoProcess() async throws {
  let app = try await DiagnosticsApp(status(homeBlocked: 1), onScreen: false)
  defer { StructuredLogger.speak(in: app.fixture.rootURL) }
  app.viewModel.prepareUninstall()
  await app.settle()
  app.viewModel.uninstall(emptyTrash: false)
  await app.settle()
  try #require(app.viewModel.uninstallFlow == .removing)
  app.controller.operations = []

  app.open()
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: status(homeBlocked: 2, ignoredPaths: 4)))
  app.viewModel.readIgnoredAgain()
  app.viewModel.tryAgainNow()
  await app.settle()

  #expect(app.reads.isEmpty)
  #expect(!app.controller.operations.contains("reconcile(home)"))
}

@MainActor
@Test
func thePaceIsOfTheSelectedProfileAndTheLimitsOfAll() async throws {
  let app = try await DiagnosticsApp()
  let pace = try #require(app.viewModel.paceContent)
  #expect(pace.throttle == Throttle(state: "light", reason: "on battery"))
  #expect(pace.resources?.cpuLimitPercent == 15)
  #expect(pace.queued == 2)

  app.viewModel.selectProfile("work")
  #expect(app.viewModel.paceContent?.throttle == nil)
  #expect(app.viewModel.paceContent?.resources?.cpuLimitPercent == 15)
  #expect(app.viewModel.ignoredCountText == "The count shows after the first full check.")
}

@MainActor
@Test
func theTextsOfThePaceAndTheLimitsAreThoseOfTheCatalog() async throws {
  let viewModel = try await DiagnosticsApp(onScreen: false).viewModel
  #expect(viewModel.paceLabel(nil) == "Off")
  #expect(viewModel.paceLabel(Throttle(state: "throttled", reason: "")) == "Gentle")
  // A state that this build does not know shows as the daemon says it.
  #expect(viewModel.paceLabel(Throttle(state: "resting", reason: "")) == "resting")
  #expect(viewModel.percentText(used: 2, limit: 15) == "2% of 15%")
  #expect(viewModel.speedText(kbps: nil) == "Not measured yet")
  #expect(viewModel.speedText(kbps: 640) == "640 kbit/s")
  #expect(viewModel.speedText(kbps: 20_000) == "20 Mbit/s")
  #expect(
    viewModel.networkText(ResourceUse(bandwidthLimitPercent: 25, usedKbps: 640))
      == "640 kbit/s, limit 25%")
  #expect(viewModel.idleBoostLabel(VaporConstants.IdleBoostState.active) == "On")
  #expect(viewModel.idleBoostDetail(VaporConstants.IdleBoostState.active) == nil)
  #expect(
    viewModel.idleBoostDetail(VaporConstants.IdleBoostState.off) == "Starts when you’re away.")
  #expect(viewModel.paceDetail(Throttle(state: "idle", reason: "")) == nil)
  #expect(
    viewModel.paceDetail(Throttle(state: "light", reason: "")) == "Vapor goes easy on this Mac.")
  #expect(viewModel.itemsText(1) == "1 item")
  #expect(viewModel.itemsText(3) == "3 items")
  #expect(viewModel.stageLabel("waiting-to-upload") == "Waiting to upload")
  #expect(viewModel.actionLabel("local-delete") == "Delete on this Mac")
  #expect(viewModel.actionLabel("compare") == "Compare")
}

@MainActor
@Test
func eachFileSaysWhatWasTriedAndWhatComesNext() async throws {
  let viewModel = try await DiagnosticsApp(onScreen: false).viewModel
  let now = Date(timeIntervalSince1970: 1_700_000_000)
  var file = cannotSync(4)
  file.attempts = 7
  file.nextAttemptMs = 1_700_000_240_000
  #expect(
    viewModel.triesText(of: file, now: now) == "Upload. Tried 7 times. Next try in 4 minutes.")

  file.attempts = 1
  file.nextAttemptMs = 1_699_999_000_000
  #expect(viewModel.triesText(of: file, now: now) == "Upload. Tried once. Next try soon.")

  var stopped = cannotSync(2, failed: true)
  stopped.action = "download"
  stopped.attempts = 5
  stopped.failedAtMs = 1_699_990_000_000
  let text = try #require(viewModel.triesText(of: stopped, now: now))
  #expect(text.hasPrefix("Download. Tried 5 times. Failed on "))
  #expect(!text.contains("Next try"))
}

@MainActor
@Test
func theWorkFilterKeepsAStageGroupAndTheSearchKeepsAPath() {
  let items = [
    work(1, stage: "uploading"), work(2, stage: "queued"), work(3, stage: "waiting-to-hash"),
    work(4, stage: "retrying"),
  ]
  let ids = { (filter: AppShellViewModel.WorkFilter, search: String) in
    AppShellViewModel.work(items, in: filter, matching: search).map(\.id)
  }
  #expect(ids(.all, "") == [1, 2, 3, 4])
  #expect(ids(.moving, "") == [1])
  #expect(ids(.waiting, "") == [2, 3])
  #expect(ids(.retrying, "") == [4])
  #expect(ids(.all, " SYNC/3.TXT ") == [3])
  #expect(ids(.moving, "3.txt").isEmpty)
}

@MainActor
@Test
func aPathShowsUnderItsLocalFolder() {
  #expect(AppShellViewModel.shown("\(homeRoot)/a/b.txt", under: homeRoot) == "a/b.txt")
  #expect(AppShellViewModel.shown("\(homeRoot)/a/b.txt", under: homeRoot + "/") == "a/b.txt")
  #expect(AppShellViewModel.shown("\(homeRoot)er/b.txt", under: homeRoot) == "\(homeRoot)er/b.txt")
  #expect(AppShellViewModel.shown("/elsewhere/b.txt", under: nil) == "/elsewhere/b.txt")
}

/// Help shows the work and walks no folder, and Ignored walks the folder
/// and asks for no work.
@MainActor
@Test
func eachPageReadsOnlyWhatItShows() async throws {
  let app = try await DiagnosticsApp(status(homeBlocked: 1), onScreen: false)
  let viewModel = app.viewModel
  viewModel.setDiagnosticsOnScreen(true, page: .help)
  await app.settle()
  #expect(app.reads == ["blocked(home)", "diagnostics"])

  // The next page comes before the one that goes says so.
  app.controller.operations = []
  viewModel.setDiagnosticsOnScreen(true, page: .ignored)
  viewModel.setDiagnosticsOnScreen(false, page: .help)
  await app.settle()
  #expect(app.reads == ["blocked(home)", "ignored(home)"])
  #expect(viewModel.diagnostics.isOnScreen)

  viewModel.setDiagnosticsOnScreen(false, page: .ignored)
  app.controller.operations = []
  await app.readDaemon()
  #expect(app.reads.isEmpty)
}
