import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore

// `DaemonLifecycleManager` is a thin facade: lifecycle
// *policy* (autolaunch persistence, crash-loop backoff/pause,
// supervision) lives in the Rust `core/lifecycle` crate behind the
// `vapor` CLI and is tested there. These tests cover what Swift still
// owns: delegation order, outcome mapping, and login-item coupling.

@Test
func bootstrapDelegatesAndRegistersLoginItemWhenDaemonStarts() throws {
  let controller = RecordingServiceController()
  let loginItem = RecordingLoginItemController()
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: loginItem
  )

  let result = try manager.bootstrapIfNeeded()

  #expect(result == .started)
  #expect(controller.operations == ["bootstrap"])
  #expect(loginItem.operations == ["register"])
}

@Test
func bootstrapWithAutoLaunchOffRemovesTheLoginItem() throws {
  // `vapor config set autoLaunch false` from a terminal removes the
  // jobs, and leaves the login item of the app to the app.
  let controller = RecordingServiceController()
  controller.bootstrapResult = .unchanged
  let loginItem = RecordingLoginItemController()
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: loginItem
  )

  let result = try manager.bootstrapIfNeeded()

  #expect(result == .unchanged)
  #expect(loginItem.operations == ["unregister"])
  #expect(!manager.loginItemIsBlocked())
}

@Test
func aBootstrapWithNoProfileTouchesNoLoginItem() throws {
  // The setup's Start registers the jobs and the login item; a removal
  // here would undo nothing, and a registration would start the app at
  // login with nothing to sync.
  let controller = RecordingServiceController()
  controller.bootstrapResult = .notSetUp
  let loginItem = RecordingLoginItemController()
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: loginItem
  )

  #expect(try manager.bootstrapIfNeeded() == .notSetUp)
  #expect(loginItem.operations.isEmpty)
}

@Test
func startRegistersTheLoginItemOnlyWithTheJobs() throws {
  let profile = NewProfile(provider: "filesystem", local: "/a", cloud: "/b", mode: "two-way")
  for (service, registers) in [("done", true), ("off", false), ("failed", false)] {
    let controller = RecordingServiceController()
    controller.initReport = InitReport(
      initialized: service != "failed",
      steps: [
        .init(name: "profile", state: "done"), .init(name: "service", state: service),
      ])
    let loginItem = RecordingLoginItemController()
    let manager = DaemonLifecycleManager(
      launchAgentController: controller, loginItemController: loginItem)

    _ = try manager.initialize(profile, startAtLogin: service != "off")

    #expect(loginItem.operations == (registers ? ["register"] : []), "\(service)")
    #expect(controller.operations == ["init(\(service == "off" ? "off" : "on"))"])
  }
}

@Test
func bootstrapRegistersLoginItemEvenWhenStartIsDeferredByCrashLoopPolicy() throws {
  // A deferred start still means autolaunch is enabled and the service
  // definition was installed: the login item must be registered.
  let controller = RecordingServiceController()
  controller.bootstrapResult = .relaunchDeferred(2)
  let loginItem = RecordingLoginItemController()
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: loginItem
  )

  let result = try manager.bootstrapIfNeeded()

  #expect(result == .relaunchDeferred(2))
  #expect(loginItem.operations == ["register"])
}

@Test
func enablingAutoLaunchDelegatesInstallAndRegistersLoginItem() throws {
  let controller = RecordingServiceController()
  let loginItem = RecordingLoginItemController()
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: loginItem
  )

  let result = try manager.setAutoLaunchEnabled(true)

  #expect(result == .started)
  #expect(controller.operations == ["install"])
  #expect(loginItem.operations == ["register"])
}

@Test
func disablingAutoLaunchDelegatesUninstallAndRemovesTheLoginItem() throws {
  let controller = RecordingServiceController()
  let loginItem = RecordingLoginItemController()
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: loginItem
  )

  let result = try manager.setAutoLaunchEnabled(false)

  #expect(result == .stopped)
  #expect(controller.operations == ["uninstall"])
  #expect(loginItem.operations == ["unregister"])
}

@Test
func loginItemRegistrationFailureDoesNotBlockDaemonLifecycle() throws {
  let controller = RecordingServiceController()
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: ThrowingLoginItemController()
  )

  let result = try manager.bootstrapIfNeeded()

  #expect(result == .started)
  #expect(controller.operations == ["bootstrap"])
}

@Test
func theLoginItemIsBlockedUntilTheUserApprovesIt() throws {
  let controller = RecordingServiceController()
  let loginItem = RecordingLoginItemController()
  loginItem.registrationOutcome = .requiresApproval
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: loginItem
  )

  try manager.setAutoLaunchEnabled(true)

  #expect(manager.loginItemIsBlocked())

  // The user changes it in System Settings while the app runs.
  loginItem.registrationOutcome = .registered
  #expect(!manager.loginItemIsBlocked())
  loginItem.registrationOutcome = .requiresApproval
  #expect(manager.loginItemIsBlocked())
}

@Test
func throwingLoginItemRegistrationSurfacesFailureInsteadOfSilentSuccess() throws {
  let controller = RecordingServiceController()
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: ThrowingLoginItemController()
  )

  try manager.setAutoLaunchEnabled(true)

  #expect(manager.loginItemIsBlocked(), "macOS has no item to look at, and the setting is on")
}

@Test
func aLoginItemIsNotBlockedWithTheSettingOff() throws {
  let controller = RecordingServiceController()
  let loginItem = RecordingLoginItemController()
  loginItem.registrationOutcome = .requiresApproval
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: loginItem
  )

  try manager.setAutoLaunchEnabled(true)
  try manager.setAutoLaunchEnabled(false)

  #expect(!manager.loginItemIsBlocked())
}

@Test
func aRefusedChangeLeavesTheLoginItemAlone() {
  let controller = RecordingServiceController()
  controller.failure = RecordingServiceController.Failure()
  let loginItem = RecordingLoginItemController()
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: loginItem
  )

  #expect(throws: RecordingServiceController.Failure.self) {
    try manager.setAutoLaunchEnabled(true)
  }
  #expect(throws: RecordingServiceController.Failure.self) {
    try manager.setAutoLaunchEnabled(false)
  }

  // The app starts at login exactly when the daemon does.
  #expect(loginItem.operations.isEmpty)
}

// MARK: - Fakes

private final class ThrowingLoginItemController: LoginItemControlling {
  struct LoginItemError: Error {}

  @discardableResult
  func register() throws -> LoginItemRegistrationOutcome {
    throw LoginItemError()
  }

  func currentOutcome() -> LoginItemRegistrationOutcome? { nil }

  func unregister() throws {
    throw LoginItemError()
  }

  func openLoginItemSettings() {}
}
