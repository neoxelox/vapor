import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore

@MainActor
@Test
func closingTheLastWindowKeepsDaemonRunning() {
  let launchAgent = RecordingServiceController()
  let runtime = RecordingAppRuntimeController()
  let manager = DaemonLifecycleManager(launchAgentController: launchAgent)
  let coordinator = AppLifecycleCoordinator(
    daemonLifecycleManager: manager,
    runtimeController: runtime
  )

  coordinator.handleLastWindowClosed()

  #expect(launchAgent.operations.isEmpty)
  #expect(runtime.operations == ["dock:false"])
}

@MainActor
@Test
func openFromMenubarRestoresDockPresence() {
  let launchAgent = RecordingServiceController()
  let runtime = RecordingAppRuntimeController()
  let manager = DaemonLifecycleManager(launchAgentController: launchAgent)
  let coordinator = AppLifecycleCoordinator(
    daemonLifecycleManager: manager,
    runtimeController: runtime
  )

  coordinator.handleOpenFromMenuBar()

  #expect(launchAgent.operations.isEmpty)
  #expect(runtime.operations == ["dock:true"])
}

@MainActor
@Test(arguments: [false, true])
func aWindowThatShowsBehindAnotherAppAsksForTheFront(isInFront: Bool) {
  let runtime = RecordingAppRuntimeController()
  runtime.isInFront = isInFront
  let coordinator = AppLifecycleCoordinator(
    daemonLifecycleManager: DaemonLifecycleManager(
      launchAgentController: RecordingServiceController()),
    runtimeController: runtime
  )

  coordinator.handleMainWindowShown(asksForFront: true)

  #expect(runtime.operations == (isInFront ? [] : ["front"]))
}

@MainActor
@Test
func quittingFromMenubarStopsDaemonBeforeAppTermination() async {
  let events = EventRecorder()
  let launchAgent = RecordingServiceController()
  launchAgent.onOperation = { events.append("daemon.\($0)") }
  let runtime = RecordingAppRuntimeController(eventRecorder: events)
  let manager = DaemonLifecycleManager(launchAgentController: launchAgent)
  let coordinator = AppLifecycleCoordinator(
    daemonLifecycleManager: manager,
    runtimeController: runtime
  )

  await coordinator.handleQuitFromMenuBar(
    serializingOn: DispatchQueue(label: "test.lifecycle")
  )

  #expect(events.events == ["daemon.stop", "app.terminate"])
}

@MainActor
@Test
func cleanShutdownFromMenubarLeavesLaunchAgentPassive() async {
  let launchAgent = RecordingServiceController()
  let runtime = RecordingAppRuntimeController()
  let manager = DaemonLifecycleManager(launchAgentController: launchAgent)
  let coordinator = AppLifecycleCoordinator(
    daemonLifecycleManager: manager,
    runtimeController: runtime
  )

  await coordinator.handleQuitFromMenuBar(
    serializingOn: DispatchQueue(label: "test.lifecycle")
  )

  // Menubar quit must only stop the daemon and terminate the app process.
  // It must not bootstrap, install, disable, or start the service:
  // those actions would either tear down the LaunchAgent (losing
  // autolaunch on next login) or coax launchd into a restart cycle.
  // Combined with KeepAlive=false (locked by the plist-policy tests in
  // core/platform/src/service/macos.rs), launchd stays passive after a
  // clean shutdown until the next user-driven trigger.
  #expect(launchAgent.operations == ["stop"])
  #expect(runtime.operations == ["terminate"])
}

private final class EventRecorder {
  var events: [String] = []

  func append(_ event: String) {
    events.append(event)
  }
}

@MainActor
private final class RecordingAppRuntimeController: AppRuntimeControlling {
  var operations: [String] = []
  var isInFront = true
  private let eventRecorder: EventRecorder?

  init(eventRecorder: EventRecorder? = nil) {
    self.eventRecorder = eventRecorder
  }

  func setDockVisible(_ isVisible: Bool) {
    operations.append("dock:\(isVisible)")
  }

  func askForFront() {
    operations.append("front")
  }

  func terminateApplication() {
    operations.append("terminate")
    eventRecorder?.append("app.terminate")
  }

  func endAfterUninstall() {}
}
