import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// The notifications of macOS from the view model: when the app asks for
// the permission, what it posts, and where a click opens the window.

private let home = SyncProfile(id: "home", name: "Home", providerKind: "filesystem")
private let work = SyncProfile(id: "work", name: "Work", providerKind: "gdrive")

private func question(of profile: String) -> OpenQuestion {
  OpenQuestion(
    profileId: profile, number: 1, kind: VaporConstants.Decision.conflict, scope: "path",
    path: "/Users/someone/Sync/report.pdf", text: "Which version stays?", createdAtMs: 1)
}

/// Notification Center, as the view model sees it. The tests of the
/// setup use it too.
@MainActor
final class FakeNotifier: UserNotifying {
  var permission: NotificationPermission
  /// What the user answers to the question of macOS.
  var allows = true
  /// macOS answers a read of the permission only at `answer(_:)`.
  var holdsAnswers = false
  private var heldAnswers: [@MainActor (NotificationPermission) -> Void] = []
  private(set) var asks = 0
  private(set) var posts: [UserNotice] = []
  private(set) var removals: [String] = []

  init(_ permission: NotificationPermission) {
    self.permission = permission
  }

  func readPermission(_ done: @escaping @MainActor (NotificationPermission) -> Void) {
    if holdsAnswers {
      heldAnswers.append(done)
    } else {
      done(permission)
    }
  }

  /// Gives the oldest held read of the permission this answer.
  func answer(_ permission: NotificationPermission) {
    heldAnswers.removeFirst()(permission)
  }

  func askPermission(_ done: @escaping @MainActor (Bool) -> Void) {
    asks += 1
    permission = allows ? .allowed : .refused
    done(allows)
  }

  func post(_ notice: UserNotice) {
    posts.append(notice)
  }

  func remove(_ identifiers: [String]) {
    removals += identifiers
  }
}

@MainActor
extension AppFixture {
  /// An app whose daemon has these profiles and these questions.
  fileprivate static func asking(
    _ questions: [OpenQuestion], profiles: [SyncProfile] = [home, work],
    notifier: FakeNotifier
  ) throws -> AppFixture {
    let app = try AppFixture()
    app.controller.profileList = profiles
    app.controller.questions = questions
    app.controller.statuses = [
      .sample(
        profiles: profiles.map { profile in
          .sample(
            id: profile.id, name: profile.name,
            decisions: UInt64(questions.count { $0.profileId == profile.id }))
        })
    ]
    app.viewModel.notifier = notifier
    // The memory of the app goes where the daemon made its directory.
    try FileManager.default.createDirectory(
      at: VaporPaths.stateDirectoryURL(vaporDirectoryURL: app.rootURL),
      withIntermediateDirectories: true)
    return app
  }

  fileprivate func read() async {
    viewModel.healthMonitor.readNow()
    await settle()
  }
}

@MainActor
@Test
func aQuestionIsNotifiedOnceAlsoAfterANewStartOfTheApp() async throws {
  let notifier = FakeNotifier(.allowed)
  let app = try AppFixture.asking([question(of: "home")], notifier: notifier)

  await app.read()
  await app.read()
  #expect(notifier.posts.map(\.identifier) == ["question/home"])
  #expect(notifier.asks == 0)

  // A new start reads what the app remembers.
  let restarted = AppShellViewModel(
    daemonLifecycleManager: DaemonLifecycleManager(launchAgentController: app.controller),
    configurationStore: app.store)
  let again = FakeNotifier(.allowed)
  restarted.notifier = again
  restarted.healthMonitor.readNow()
  await app.settle(restarted.healthMonitor.queue)
  #expect(again.posts.isEmpty)

  app.controller.questions = []
  app.controller.statuses = [.sample(profiles: [.sample(id: "home"), .sample(id: "work")])]
  restarted.healthMonitor.readNow()
  await app.settle(restarted.healthMonitor.queue)
  #expect(again.removals.contains("question/home"), "the answered question leaves the list")
}

@MainActor
@Test
func theAppAsksOnceAndPostsAfterTheWaitThatFollowsTheGrant() async throws {
  let notifier = FakeNotifier(.notAsked)
  let app = try AppFixture.asking([question(of: "work")], notifier: notifier)
  var waits: [TimeInterval] = []
  var afterTheWait: (@MainActor () -> Void)?
  app.viewModel.notificationDelay = { seconds, action in
    waits.append(seconds)
    afterTheWait = action
  }

  await app.read()
  #expect(notifier.asks == 1)
  #expect(waits == [VaporConstants.Notification.firstPostDelaySeconds])
  #expect(notifier.posts.isEmpty, "macOS shows no banner at the moment of the grant")

  await app.read()
  #expect(notifier.posts.isEmpty, "a read inside the wait posts nothing")
  #expect(notifier.asks == 1)

  let endTheWait = try #require(afterTheWait)
  endTheWait()
  await app.settle()
  #expect(notifier.posts.map(\.identifier) == ["question/work"])
  #expect(notifier.posts.first?.showsBanner == true)
}

@MainActor
@Test
func anAppWithNoProfileAsksNothingAndARefusalPostsNothing() async throws {
  let notifier = FakeNotifier(.notAsked)
  let app = try AppFixture.asking([], profiles: [], notifier: notifier)
  await app.read()
  #expect(notifier.asks == 0, "the onboarding asks when it ends")

  notifier.permission = .refused
  app.controller.profileList = [home]
  app.controller.questions = [question(of: "home")]
  app.controller.statuses = [.sample(profiles: [.sample(id: "home", decisions: 1)])]
  await app.read()
  #expect(notifier.posts.isEmpty)
  #expect(notifier.asks == 0)
  #expect(
    app.viewModel.memory.notifications == NotificationMemory(),
    "allowed later, the app tells what waits")
}

@MainActor
@Test
func aClickOpensTheWindowWhereTheThingWaits() async throws {
  let app = try AppFixture.asking([question(of: "work")], notifier: FakeNotifier(.allowed))
  await app.read()
  var opened = 0
  app.viewModel.presentMainWindow = { opened += 1 }
  app.viewModel.panes = [
    AccessibilityID.Sidebar.overview, AccessibilityID.Sidebar.decisions,
  ]

  app.viewModel.openFromNotification(kind: .question, profile: "work")
  #expect(opened == 1)
  #expect(app.viewModel.selectedProfile == work)
  #expect(app.viewModel.selectedPane == AccessibilityID.Sidebar.decisions)

  app.viewModel.openFromNotification(kind: .signIn, profile: "home")
  #expect(app.viewModel.selectedProfile == home)
  #expect(app.viewModel.selectedPane == AccessibilityID.Sidebar.overview)

  // Several things open their one profile, and else the one that waits.
  app.viewModel.openFromNotification(kind: .several, profile: nil)
  #expect(app.viewModel.selectedProfile == work)
  app.viewModel.openFromNotification(kind: .several, profile: "home")
  #expect(app.viewModel.selectedProfile == home)
  #expect(app.viewModel.selectedPane == AccessibilityID.Sidebar.overview)
}

@MainActor
@Test
func whileAnUninstallRemovesVaporTheAppAsksPostsAndWritesNothing() async throws {
  let notifier = FakeNotifier(.allowed)
  notifier.holdsAnswers = true
  let app = try AppFixture.asking([question(of: "home")], notifier: notifier)
  let memoryURL = VaporPaths.appMemoryFileURL(vaporDirectoryURL: app.rootURL)

  // What the app remembers is what the fixture wrote before its start.
  let remembered = try Data(contentsOf: memoryURL)

  // Two reads came before the removal, and macOS answers after it began.
  await app.read()
  await app.read()
  #expect(try Data(contentsOf: memoryURL) == remembered)
  app.viewModel.uninstallFlow = .removing
  notifier.answer(.allowed)
  notifier.answer(.notAsked)
  #expect(notifier.asks == 0)
  #expect(notifier.posts.isEmpty)

  // A click on a notification of an earlier read opens nothing.
  var opened = 0
  app.viewModel.presentMainWindow = { opened += 1 }
  app.viewModel.openFromNotification(kind: .question, profile: "work")
  #expect(opened == 0)
  #expect(try Data(contentsOf: memoryURL) == remembered)
}
