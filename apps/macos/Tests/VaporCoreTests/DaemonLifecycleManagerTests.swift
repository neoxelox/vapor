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
  #expect(manager.lastLoginItemRegistrationOutcome() == .unavailable)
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
func disablingAutoLaunchWithoutStopRequestsKeepRunningUninstall() throws {
  let controller = RecordingServiceController()
  let loginItem = RecordingLoginItemController()
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: loginItem
  )

  let result = try manager.setAutoLaunchEnabled(false, stopDaemonNow: false)

  #expect(result == .unchanged)
  #expect(controller.operations == ["uninstall(keep-running)"])
  #expect(loginItem.operations == ["unregister"])
}

@Test
func disablingAutoLaunchWithStopRequestsStoppingUninstall() throws {
  let controller = RecordingServiceController()
  controller.uninstallResult = .stopped
  let manager = DaemonLifecycleManager(launchAgentController: controller)

  let result = try manager.setAutoLaunchEnabled(false, stopDaemonNow: true)

  #expect(result == .stopped)
  #expect(controller.operations == ["uninstall(stop-now)"])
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
func blockedLoginItemRegistrationSurfacesRequiresApproval() throws {
  let controller = RecordingServiceController()
  let loginItem = RecordingLoginItemController()
  loginItem.registrationOutcome = .requiresApproval
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: loginItem
  )

  try manager.setAutoLaunchEnabled(true)

  #expect(manager.lastLoginItemRegistrationOutcome() == .requiresApproval)
}

@Test
func throwingLoginItemRegistrationSurfacesFailureInsteadOfSilentSuccess() throws {
  let controller = RecordingServiceController()
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: ThrowingLoginItemController()
  )

  try manager.setAutoLaunchEnabled(true)

  guard case .failed = manager.lastLoginItemRegistrationOutcome() else {
    Issue.record("a throwing registration must surface as .failed")
    return
  }
}

@Test
func disablingAutoLaunchClearsTheLoginItemOutcome() throws {
  let controller = RecordingServiceController()
  let loginItem = RecordingLoginItemController()
  loginItem.registrationOutcome = .requiresApproval
  let manager = DaemonLifecycleManager(
    launchAgentController: controller,
    loginItemController: loginItem
  )

  try manager.setAutoLaunchEnabled(true)
  try manager.setAutoLaunchEnabled(false)

  #expect(manager.lastLoginItemRegistrationOutcome() == .unavailable)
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

private final class RecordingLoginItemController: LoginItemControlling {
  var operations: [String] = []
  var registrationOutcome: LoginItemRegistrationOutcome = .registered

  @discardableResult
  func register() -> LoginItemRegistrationOutcome {
    operations.append("register")
    return registrationOutcome
  }

  func unregister() {
    operations.append("unregister")
  }

  func openLoginItemSettings() {
    operations.append("openSettings")
  }
}

private final class ThrowingLoginItemController: LoginItemControlling {
  struct LoginItemError: Error {}

  @discardableResult
  func register() throws -> LoginItemRegistrationOutcome {
    throw LoginItemError()
  }

  func unregister() throws {
    throw LoginItemError()
  }

  func openLoginItemSettings() {}
}
