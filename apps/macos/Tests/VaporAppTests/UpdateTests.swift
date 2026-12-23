import Foundation
import Synchronization
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// The start of the app again after an install replaced its bundle: when
// it comes, what holds it back, and that the daemon hears nothing of it.

@MainActor
@Test
func anInstallOfAnotherBuildStartsTheInstalledAppAndLeavesTheDaemonAlone() async throws {
  let app = try UpdateFixture()

  app.viewModel.lookForUpdate()
  await app.settle()
  #expect(app.steps.isEmpty, "the bundle holds the build that runs")

  app.isReplaced = true
  // macOS can report one install more than once.
  app.viewModel.lookForUpdate()
  app.viewModel.lookForUpdate()
  await app.settle()

  // The new app comes before the end of this one. Quit Vapor would stop
  // the daemon first.
  #expect(app.steps == ["start-installed-app", "terminate"])
  #expect(app.controller.operations.isEmpty)
  #expect(app.loginItem.operations.isEmpty)
}

@MainActor
@Test
func anActionThatWasClickedEndsBeforeTheAppDoes() async throws {
  let app = try UpdateFixture()
  app.isReplaced = true

  app.viewModel.syncNow()
  app.viewModel.lookForUpdate()
  await app.settle()

  #expect(app.controller.operations.first == "reconcile")
  #expect(app.operationsAtTheStart?.contains("reconcile") == true)
}

/// What holds an update back, and how it ends.
private struct Hold: CustomTestStringConvertible {
  let testDescription: String
  let begin: @MainActor (UpdateFixture) async -> Void
  let end: @MainActor (UpdateFixture) async -> Void

  static let all = [
    Hold(
      testDescription: "a window or the menu is open",
      begin: { $0.isInUse = true },
      end: {
        $0.isInUse = false
        $0.viewModel.goOnWithUpdate()
      }),
    Hold(
      testDescription: "a sign-in waits for the browser",
      begin: { app in
        app.controller.signInsWait = true
        app.viewModel.signIn(profile: "home")
        await app.untilASignInWaits()
      },
      end: { app in
        app.controller.failures["sign-in(home)"] = RecordingServiceController.Failure()
        app.controller.finishSignIn(of: "home")
      }),
    // A window counts from the request: `isInUse` stays false here, as it
    // does until SwiftUI puts the window on the screen.
    Hold(
      testDescription: "the main window is on its way",
      begin: { $0.viewModel.openMainWindow() },
      end: { $0.viewModel.handleMainWindowClosed() }),
    Hold(
      testDescription: "Settings is open",
      begin: { $0.viewModel.settingsWindowOpened() },
      end: { $0.viewModel.settingsWindowClosed() }),
    Hold(
      testDescription: "Settings is on its way",
      begin: { $0.viewModel.openSettings() },
      end: { $0.viewModel.handleWindowClosed() }),
    Hold(
      testDescription: "the setup is on its way",
      begin: { app in
        app.viewModel.healthMonitor.readNow()
        await app.settle()
        app.viewModel.openSetup()
      },
      end: { $0.viewModel.setup?.cancel() }),
    Hold(
      testDescription: "a sign-in ended well and opens the main window",
      begin: { app in
        app.viewModel.signIn(profile: "home")
        await app.settle()
      },
      end: { $0.viewModel.handleMainWindowClosed() }),
    Hold(
      testDescription: "the question of an uninstall is open",
      begin: { app in
        app.viewModel.prepareUninstall()
        await app.settle()
      },
      end: { $0.viewModel.dismissUninstall() }),
    Hold(
      testDescription: "the start of the daemon waits for the repair of vapor.json",
      begin: { await $0.startWithABrokenFile() },
      end: { $0.repairTheFile() }),
  ]
}

@MainActor
@Test(arguments: Hold.all)
private func anUpdateWaitsForTheUserAndGoesOnAfter(hold: Hold) async throws {
  let app = try UpdateFixture()
  await hold.begin(app)
  app.isReplaced = true
  app.viewModel.lookForUpdate()
  await app.untilTheLookEnds()
  #expect(app.steps.isEmpty)

  await hold.end(app)
  await app.settle()
  await app.settle()

  #expect(app.steps == ["start-installed-app", "terminate"])
  #expect(!app.controller.operations.contains("stop"))
}

@MainActor
// One after the other: each case holds a queue that the others wait for.
@Test(.serialized, arguments: ["restore(", "answer(", "remove("])
func anActionThatOutlivesItsWindowEndsBeforeTheAppDoes(action: String) async throws {
  let app = try UpdateFixture()
  app.isReplaced = true
  // The command runs until the test lets it end.
  let goesOn = DispatchSemaphore(value: 0)
  app.controller.onOperation = {
    if $0.hasPrefix(action) {
      goesOn.wait()
    }
  }
  let held: DispatchQueue
  switch action {
  case "restore(":
    held = AppShellViewModel.trashQueue
    app.viewModel.restore(
      TrashItem(
        id: TrashItem.ID(profileId: "home", location: .device, entry: "1"),
        originalPath: "/home/1.txt", restoresTo: "/home/1.txt"))
  case "answer(":
    held = AppShellViewModel.answerQueue
    app.answerAQuestion()
  default:
    held = AppShellViewModel.profilesQueue
    app.viewModel.retryRemoval(
      OpenRemoval(
        id: "home",
        name: "Home",
        waitsFor: RemovalWait(code: VaporConstants.Profile.removalWaitsForState, message: "busy")))
  }

  app.viewModel.lookForUpdate()
  // Every queue but the one that the command holds, twice: a look that
  // did not wait for the command has come through then.
  let free = app.viewModel.actionQueues.filter { $0 !== held }
  for queue in free + free {
    await app.settle(queue)
  }
  #expect(app.steps.isEmpty)

  goesOn.signal()
  await app.settle()
  #expect(app.steps == ["start-installed-app", "terminate"])
  #expect(app.operationsAtTheStart?.contains { $0.hasPrefix(action) } == true)
}

@MainActor
@Test
func anUpdateThatIsTakenBackWhileItWaitsStartsNothing() async throws {
  let app = try UpdateFixture()
  app.isInUse = true
  app.isReplaced = true
  app.viewModel.lookForUpdate()
  await app.settle()

  // The same build came back, or the app was removed.
  app.isReplaced = false
  app.isInUse = false
  app.viewModel.goOnWithUpdate()
  await app.settle()

  #expect(app.steps.isEmpty)
}

@MainActor
@Test
func whileVaporIsRemovedTheAppStartsNothing() async throws {
  let app = try UpdateFixture()
  app.viewModel.uninstallFlow = .removing
  app.isReplaced = true
  app.viewModel.lookForUpdate()
  await app.settle()

  #expect(app.steps.isEmpty)
}

@MainActor
@Test
func anInstalledAppThatDoesNotStartLeavesThisOneAndTheNextChangeTriesAgain() async throws {
  let app = try UpdateFixture()
  app.isReplaced = true
  app.startFailure = RecordingServiceController.Failure()
  app.viewModel.lookForUpdate()
  await app.settle()
  #expect(app.steps == ["start-installed-app"])

  app.startFailure = nil
  app.viewModel.lookForUpdate()
  await app.settle()
  #expect(app.steps == ["start-installed-app", "start-installed-app", "terminate"])
}

@MainActor
@Test
func quitVaporEndsVaporAlsoWhenAnUpdateWaits() async throws {
  let app = try UpdateFixture()
  app.isInUse = true
  app.isReplaced = true
  app.viewModel.lookForUpdate()
  await app.settle()

  // The menu closes, and then its item Quit Vapor acts.
  app.isInUse = false
  app.viewModel.goOnWithUpdate()
  app.viewModel.choose(.quit)
  // From the click on, and not from the first step of the quit.
  #expect(app.viewModel.isQuitting)
  await app.untilTheAppEnds()
  await app.settle()

  #expect(app.steps == ["terminate"])
  #expect(app.controller.operations == ["stop"])
}

@MainActor
@Test
func aQuitWhileTheInstalledAppStartsDoesNotStopTheDaemonOfThatApp() async throws {
  let app = try UpdateFixture()
  app.isReplaced = true
  app.startWaits = true
  app.viewModel.lookForUpdate()
  await app.settle()
  #expect(app.steps == ["start-installed-app"])

  app.viewModel.choose(.quit)
  await app.settle()
  app.endStart()
  await app.settle()

  #expect(app.steps == ["start-installed-app", "terminate"])
  #expect(app.controller.operations.isEmpty)
}

@MainActor
@Test
func theAppThatStartsAfterAnUpdateReadsTheDaemonAndChangesNothing() async throws {
  let app = try AppFixture()
  app.controller.healths = [.stoppedExpected]
  app.loginItem.registrationOutcome = .requiresApproval

  app.viewModel.followDaemonAfterUpdate()
  await app.settle()

  // A bootstrap starts a daemon that the user stopped.
  #expect(app.controller.operations == ["service-status"])
  #expect(app.viewModel.state.serviceIsStopped)
  // The item of the start before is still the one of this app.
  #expect(app.loginItem.operations.isEmpty)
  #expect(app.viewModel.state.loginItemRequiresApproval)
}

@MainActor
@Test
func afterAnUpdateTheFirstProfileFromATerminalStillStartsTheDaemon() async throws {
  let app = try AppFixture()
  app.controller.healths = [.notInstalled]
  app.controller.statuses = [nil]
  app.viewModel.followDaemonAfterUpdate()
  await app.settle()
  #expect(!app.controller.operations.contains("bootstrap"))

  // `vapor init` in a terminal writes the profile.
  app.controller.profileList = [
    SyncProfile(id: "home", name: "Home", providerKind: "filesystem")
  ]
  try app.writeConfiguration("{}")
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  await app.settle()

  #expect(app.controller.operations.filter { $0 == "bootstrap" }.count == 1)
}

/// An app that follows its bundle, with what macOS does for it.
@MainActor
private final class UpdateFixture {
  private let app: AppFixture
  private let replaced = Replaced()
  private let macOS: FakeMacOS

  var viewModel: AppShellViewModel { app.viewModel }
  var controller: RecordingServiceController { app.controller }
  var loginItem: RecordingLoginItemController { app.loginItem }

  init() throws {
    app = try AppFixture()
    macOS = FakeMacOS(controller: app.controller)
    app.viewModel.configureAppRuntimeControllerIfNeeded(macOS)
    app.viewModel.followUpdates(with: macOS) { [replaced] in replaced.value }
  }

  /// Whether the bundle holds another build, whole.
  var isReplaced: Bool {
    get { replaced.value }
    set { replaced.value = newValue }
  }

  var isInUse: Bool {
    get { macOS.isInUse }
    set { macOS.isInUse = newValue }
  }

  var startFailure: (any Error)? {
    get { macOS.startFailure }
    set { macOS.startFailure = newValue }
  }

  /// Whether macOS takes its time to report the start.
  var startWaits: Bool {
    get { macOS.startWaits }
    set { macOS.startWaits = newValue }
  }

  func endStart() {
    macOS.endStart()
  }

  /// The starts and the ends of the app, in their order.
  var steps: [String] { macOS.steps }

  /// What the daemon was asked before the installed app started.
  var operationsAtTheStart: [String]? { macOS.operationsAtTheStart }

  func settle() async {
    await app.settle()
    await untilTheLookEnds()
  }

  func settle(_ queue: DispatchQueue) async {
    await app.settle(queue)
  }

  /// `settle` also waits for the end of each sign-in.
  func untilTheLookEnds() async {
    for queue in viewModel.actionQueues {
      await app.settle(queue)
    }
  }

  /// The CLI refuses the start that opening the app asks for.
  func startWithABrokenFile() async {
    controller.failures["bootstrap"] = RecordingServiceController.Failure()
    controller.healths = [.stoppedExpected]
    controller.statuses = [nil]
    try? app.writeConfiguration("{")
    viewModel.bootstrapDaemonLifecycleIfNeeded()
    await app.settle()
    await app.settle()
  }

  func repairTheFile() {
    controller.failures = [:]
    try? app.writeConfiguration("{}")
    viewModel.healthMonitor.readNow()
  }

  /// Answers the one question of the daemon.
  func answerAQuestion() {
    let option = OpenQuestion.Option(key: "keep-local", label: "Keep this one", loss: .nothing)
    let question = OpenQuestion(
      profileId: "home", number: 1, kind: "type-mismatch", scope: "path", path: "/home/1",
      text: "Which one stays?", options: [option])
    controller.questions = [question]
    viewModel.answer(question, with: option)
  }

  /// Waits on a thread of its own, so that no thread of a test is held.
  func untilASignInWaits() async {
    let controller = controller
    await withCheckedContinuation { continuation in
      DispatchQueue.global().async {
        controller.waitForSignIn()
        continuation.resume()
      }
    }
  }

  func untilTheAppEnds() async {
    await withCheckedContinuation { continuation in
      macOS.onTerminate = { [macOS] in
        // An app that wrongly ends two times fails its assertion.
        macOS.onTerminate = {}
        continuation.resume()
      }
    }
  }
}

private final class Replaced: Sendable {
  private let state = Mutex(false)

  var value: Bool {
    get { state.withLock { $0 } }
    set { state.withLock { $0 = newValue } }
  }
}

@MainActor
private final class FakeMacOS: InstalledAppStarting, AppRuntimeControlling {
  private let controller: RecordingServiceController
  var isInUse = false
  var startFailure: (any Error)?
  var startWaits = false
  private(set) var endStart: () -> Void = {}
  var steps: [String] = []
  var operationsAtTheStart: [String]?
  var onTerminate: () -> Void = {}

  init(controller: RecordingServiceController) {
    self.controller = controller
  }

  func startInstalledApp(_ done: @escaping @MainActor ((any Error)?) -> Void) {
    steps.append("start-installed-app")
    operationsAtTheStart = controller.operations
    endStart = { [startFailure] in done(startFailure) }
    if !startWaits {
      endStart()
    }
  }

  func terminateApplication() {
    steps.append("terminate")
    onTerminate()
  }

  let isInFront = true
  func setDockVisible(_: Bool) {}
  func askForFront() {}
  func endAfterUninstall() {}
}
