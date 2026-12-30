import Foundation
import Synchronization
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// "Uninstall Vapor…" in Settings. The command decides what goes; the app
// asks, runs it, and either ends or goes on as it was.

@MainActor
@Test
func theQuestionShowsWhatTheDryRunReportsAndARefusalSaysWhy() async throws {
  let app = try AppFixture()
  defer { StructuredLogger.speak(in: app.rootURL) }
  app.controller.removalPlan = plan
  app.viewModel.prepareUninstall()
  await app.settle()
  #expect(app.viewModel.uninstallFlow == .asking(plan))
  app.viewModel.dismissUninstall()
  #expect(app.viewModel.uninstallFlow == .idle)

  app.controller.removalPlan = UninstallReport(
    uninstalled: false, directory: "/v", code: "look-failed", message: "the keychain is locked")
  app.viewModel.prepareUninstall()
  await app.settle()
  #expect(app.viewModel.uninstallFlow == .refused("the keychain is locked"))

  app.controller.failures["removal-plan"] = RecordingServiceController.Failure()
  app.viewModel.prepareUninstall()
  await app.settle()
  guard case .refused(let reason) = app.viewModel.uninstallFlow else {
    Issue.record("\(app.viewModel.uninstallFlow)")
    return
  }
  #expect(!reason.isEmpty)
  // Only the dry run ran: nothing was removed.
  #expect(app.controller.operations == ["removal-plan", "removal-plan", "removal-plan"])
  #expect(app.loginItem.operations.isEmpty)
}

@MainActor
@Test
func aRemovalThatChangedNothingGivesTheAppBackItsLogItsReadsAndItsLoginItem() async throws {
  for (code, flow) in [
    (VaporConstants.Uninstall.administratorCancelled, UninstallFlow.idle),
    ("look-failed", .refused("why")),
  ] {
    let app = try AppFixture()
    defer { StructuredLogger.speak(in: app.rootURL) }
    let runtime = RecordingRuntime()
    app.viewModel.configureAppRuntimeControllerIfNeeded(runtime)
    let during = Seen()
    app.controller.onOperation = { [loginItem = app.loginItem, root = app.rootURL] operation in
      if operation.hasPrefix("removal(") || operation == "removal" {
        during.record(
          silenced: StructuredLogger.isSilenced(in: root), loginItem: loginItem.isRegistered)
      }
    }
    try await app.ask()

    app.controller.removal = UninstallReport(
      uninstalled: false, directory: "/v", code: code, message: "why")
    app.viewModel.uninstall(emptyTrash: true)
    await app.settle()
    await app.settle()

    #expect(app.viewModel.uninstallFlow == flow, "\(code)")
    // While the command ran, the app wrote no line and had no login item.
    #expect(during.values == [Seen.Values(silenced: true, loginItem: false)], "\(code)")
    #expect(!StructuredLogger.isSilenced(in: app.rootURL), "\(code)")
    #expect(app.loginItem.operations == ["unregister", "register"], "\(code)")
    #expect(app.loginItem.isRegistered, "\(code)")
    let operations = app.controller.operations
    let removal = try #require(operations.firstIndex(of: "removal(empty-trash)"), "\(code)")
    #expect(operations[(removal + 1)...].contains("service-status"), "the reads go on: \(code)")
    #expect(runtime.operations.isEmpty, "\(code)")
  }
}

@MainActor
@Test
func aLoginItemThatTheAppDidNotHaveDoesNotComeBack() async throws {
  let app = try AppFixture()
  defer { StructuredLogger.speak(in: app.rootURL) }
  app.loginItem.isRegistered = false
  try await app.ask()
  app.controller.removal = UninstallReport(
    uninstalled: false, directory: "/v", code: VaporConstants.Uninstall.administratorCancelled)

  app.viewModel.uninstall(emptyTrash: false)
  await app.settle()
  await app.settle()

  #expect(app.controller.operations.contains("removal"))
  #expect(app.loginItem.operations == ["unregister"])
  #expect(!app.loginItem.isRegistered)
  #expect(!StructuredLogger.isSilenced(in: app.rootURL))
}

@MainActor
@Test
func aRemovalThatWorkedEndsTheAppWithNoLineAfterIt() async throws {
  let app = try AppFixture()
  defer { StructuredLogger.speak(in: app.rootURL) }
  let runtime = RecordingRuntime()
  app.viewModel.configureAppRuntimeControllerIfNeeded(runtime)
  try await app.ask()
  // A read that comes while the command runs waits.
  app.controller.onOperation = { [monitor = app.viewModel.healthMonitor] operation in
    if operation == "removal" {
      monitor.readNow()
    }
  }

  app.viewModel.uninstall(emptyTrash: false)
  await app.settle()
  await app.settle()

  #expect(runtime.operations == ["end-after-uninstall"])
  #expect(StructuredLogger.isSilenced(in: app.rootURL))
  #expect(app.loginItem.operations == ["unregister"])
  #expect(!app.controller.operations.contains("service-status"))
}

@MainActor
@Test
func whileTheCommandRunsTheAppRunsNoCLIAndWritesNoFile() async throws {
  let app = try AppFixture()
  defer { StructuredLogger.speak(in: app.rootURL) }
  app.controller.profileList = [
    SyncProfile(id: "default", name: "Home", providerKind: "filesystem")
  ]
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample()))
  #expect(app.viewModel.menuContent.items[.pause]?.isEnabled == true)
  #expect(app.viewModel.selectedProfile?.isEnabled == true)
  try await app.ask()

  app.viewModel.uninstall(emptyTrash: false)
  let on = app.viewModel.menuContent.items.filter(\.value.isEnabled).map(\.key)
  #expect(Set(on) == [.status, .openVapor])
  app.viewModel.choose(.pause)
  app.viewModel.setUseGitignore(!app.viewModel.configuration.useGitignore)
  // A pane that comes on the screen reads nothing.
  app.viewModel.setActivityOnScreen(true)
  app.viewModel.setTrashOnScreen(true)
  app.viewModel.setDecisionsOnScreen(true)
  await app.settle()
  await app.settle()

  let ran = app.controller.operations
  for read in ["reconcile", "timeline", "trash", "questions"] {
    #expect(!ran.contains(read), "\(read)")
  }
  #expect(!FileManager.default.fileExists(atPath: app.configurationURL.path))
}

@MainActor
@Test
func whileTheCommandRunsSettingsReadsNothingAndChangesNothing() async throws {
  let app = try AppFixture()
  defer { StructuredLogger.speak(in: app.rootURL) }
  let home = SyncProfile(id: "default", name: "Home", providerKind: "gdrive")
  app.controller.profileList = [home]
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  try await app.ask()

  app.viewModel.uninstall(emptyTrash: false)
  // Settings comes on the screen, a read of the daemon finds a
  // removal that is not over, a sign-out ends, and two fields lose their
  // focus.
  app.viewModel.settingsAppeared()
  app.viewModel.profilesPane.removals = [
    OpenRemoval(
      id: "work", name: "Work",
      waitsFor: RemovalWait(code: VaporConstants.Profile.removalWaitsForState, message: "busy"))
  ]
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample()))
  app.viewModel.accountChanged(of: home.id)
  app.viewModel.rename(home, to: "Work")
  app.viewModel.setRetentionDays(app.viewModel.trashSettings.retentionDays + 1)
  let cpu = app.viewModel.limitSettings.cpuPercent
  app.viewModel.setLimit(VaporConstants.ResourceLimits.cpuPercent, percent: cpu == 10 ? 20 : 10)
  // The window keeps the groups that it shows. With no `vapor.json`, a
  // read would give the defaults.
  var shown = app.viewModel.trashSettings
  shown.retentionDays += 23
  app.viewModel.trashSettings = shown
  app.viewModel.settingsAppeared()
  #expect(app.viewModel.trashSettings == shown)
  await app.settle()
  await app.settle()

  let ran = app.controller.operations
  for command in ["removals", "providers", "account(default)", "rename(default Work)"] {
    #expect(!ran.contains(command), "\(command)")
  }
  #expect(!FileManager.default.fileExists(atPath: app.configurationURL.path))
}

@MainActor
@Test
func aRemovalThatStoppedHalfwaySaysWhyAndEndsTheAppOnceRead() async throws {
  for failure in [nil, RecordingServiceController.Failure()] {
    let app = try AppFixture()
    defer { StructuredLogger.speak(in: app.rootURL) }
    let runtime = RecordingRuntime()
    app.viewModel.configureAppRuntimeControllerIfNeeded(runtime)
    try await app.ask()
    app.controller.removal = UninstallReport(
      uninstalled: false, directory: "/v", code: VaporConstants.Uninstall.stepFailed,
      message: "the package record stayed")
    app.controller.failures["removal"] = failure

    app.viewModel.uninstall(emptyTrash: false)
    await app.settle()
    await app.settle()

    guard case .partly(let reason) = app.viewModel.uninstallFlow else {
      Issue.record("\(app.viewModel.uninstallFlow)")
      continue
    }
    if failure == nil {
      #expect(reason == "the package record stayed")
    }
    // A part of Vapor can be gone: nothing comes back, and the app ends.
    #expect(runtime.operations.isEmpty)
    #expect(app.loginItem.operations == ["unregister"])
    #expect(StructuredLogger.isSilenced(in: app.rootURL))
    app.viewModel.endAfterPartialUninstall()
    #expect(runtime.operations == ["end-after-uninstall"])
  }
}

/// The person can have closed the window, or gone to another app.
@MainActor
@Test
func theQuestionBringsTheWindowToTheFrontAndNamesOnlyWhatIsUnusual() async throws {
  let app = try AppFixture()
  defer { StructuredLogger.speak(in: app.rootURL) }
  #expect(!app.viewModel.isMainWindowOpen)
  try await app.ask()
  #expect(app.viewModel.isMainWindowOpen)
  #expect(app.viewModel.whatStays(of: plan).isEmpty)
  #expect(app.viewModel.facts(of: try #require(plan.trash)) == "2 files, 10 bytes")

  var unusual = plan
  unusual.kept += [
    .init(kind: "local-folder", path: "/Users/ana/Work", profileId: "work"),
    .init(kind: VaporConstants.Uninstall.keptTrash, path: "/Volumes/Disk/t", reason: "no access"),
    .init(kind: VaporConstants.Uninstall.keptCopies, path: "/Users/ana/.vapor/trash-copies"),
    .init(
      kind: VaporConstants.Uninstall.keptCopies, path: "/Users/ana/.vapor/trash-copies",
      reason: "permission denied"),
    .init(kind: VaporConstants.Uninstall.keptOther, path: "/Users/ana/.vapor/mine.txt"),
  ]
  #expect(
    app.viewModel.whatStays(of: unusual) == [
      "The deleted files in /Volumes/Disk/t stay, because Vapor can’t read them",
      "/Users/ana/.vapor/trash-copies stays, because you saved something in it",
      "The copies of deleted files in /Users/ana/.vapor/trash-copies stay, because Vapor can’t remove them",
      "/Users/ana/.vapor/mine.txt stays, because it is not a part of Vapor",
    ])
}

private let plan = UninstallReport(
  uninstalled: false, directory: "/Users/ana/.vapor",
  kept: [
    .init(
      kind: VaporConstants.Uninstall.keptTrash, path: "/Users/ana/.vapor/trash", items: 2,
      sizeBytes: 10)
  ])

extension AppFixture {
  /// Brings the question on, with `plan`.
  fileprivate func ask() async throws {
    controller.removalPlan = plan
    viewModel.prepareUninstall()
    await settle()
    try #require(viewModel.uninstallFlow == .asking(plan))
  }
}

/// What the app was like while the command ran, which is on the queue
/// of the lifecycle.
private final class Seen: Sendable {
  struct Values: Equatable {
    var silenced: Bool
    var loginItem: Bool
  }

  private let seen = Mutex<[Values]>([])

  var values: [Values] {
    seen.withLock { $0 }
  }

  func record(silenced: Bool, loginItem: Bool) {
    seen.withLock { $0.append(Values(silenced: silenced, loginItem: loginItem)) }
  }
}

@MainActor
private final class RecordingRuntime: AppRuntimeControlling {
  var operations: [String] = []

  func setDockVisible(_: Bool) {}

  let isInFront = true

  func askForFront() {}

  func terminateApplication() {
    operations.append("terminate")
  }

  func endAfterUninstall() {
    operations.append("end-after-uninstall")
  }
}
