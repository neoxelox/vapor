import Foundation
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

/// An app shell over the recording fake, with a runtime directory of its
/// own.
@MainActor
final class AppFixture {
  let controller = RecordingServiceController()
  let loginItem = RecordingLoginItemController()
  let rootURL = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-app-shell-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  let store: VaporConfigurationStore
  let viewModel: AppShellViewModel

  /// `vaporJSON` is the configuration file the app finds at its start.
  /// An app that is not at its `firstStart` opened its setup once
  /// already, so it does not open it by itself.
  init(vaporJSON: String? = nil, firstStart: Bool = false) throws {
    store = VaporConfigurationStore(environment: ["VAPOR_DIR": rootURL.path])
    try FileManager.default.createDirectory(at: rootURL, withIntermediateDirectories: true)
    if !firstStart {
      AppMemoryStore(vaporDirectoryURL: rootURL).save(AppMemory(setupOffered: true))
    }
    if let vaporJSON {
      try Data(vaporJSON.utf8).write(
        to: VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL))
    }
    viewModel = AppShellViewModel(
      daemonLifecycleManager: DaemonLifecycleManager(
        launchAgentController: controller, loginItemController: loginItem),
      configurationStore: store,
      // The texts are the same on each Mac that runs the tests.
      localizationStore: VaporLocalizationStore(device: Locale(identifier: "en_US"))
    )
  }

  deinit {
    try? FileManager.default.removeItem(at: rootURL)
  }

  var configurationURL: URL {
    VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  }

  /// What another program, such as the CLI, writes to `vapor.json`.
  func writeConfiguration(_ text: String) throws {
    try Data(text.utf8).write(to: configurationURL, options: .atomic)
  }

  /// The keys that `vapor.json` holds.
  func writtenKeys() throws -> [String] {
    let written = try JSONSerialization.jsonObject(with: Data(contentsOf: configurationURL))
    return ((written as? [String: Any]) ?? [:]).keys.sorted()
  }

  /// Returns when the actions that were started have ended, with the
  /// first read after them on the screen. Each queue hands its results
  /// to the main queue before it answers here, over the same way.
  func settle() async {
    for queue in [viewModel.signInQueue, viewModel.lifecycleQueue, viewModel.healthMonitor.queue] {
      await settle(queue)
    }
  }

  /// The same for the work of one queue.
  func settle(_ queue: DispatchQueue) async {
    await withCheckedContinuation { continuation in
      // The sign-ins run side by side, and the barrier waits for all.
      queue.async(flags: .barrier) { DispatchQueue.main.async { continuation.resume() } }
    }
  }

  /// From now on, a read that follows another one waits for the test and
  /// not for its time.
  /// `heard` gets each name that the app starts to listen to.
  func holdFollowUps(
    listensTo heard: @escaping @Sendable (String) -> Void = { _ in }
  ) -> FollowUps {
    let followUps = FollowUps()
    let viewModel = viewModel
    let controller = controller
    viewModel.healthMonitor = DaemonHealthMonitor(
      manager: viewModel.daemonLifecycleManager,
      queue: followUps.queue,
      clock: { 0 },
      schedule: { _, read in followUps.hold(read) },
      listen: { name, _ in
        heard(name)
        return nil
      },
      readProfiles: { try? controller.profiles() },
      onReading: { [weak viewModel] reading, request in
        DispatchQueue.main.async { viewModel?.take(reading, request: request) }
      },
      onFailure: { [weak viewModel] error, isFollowedUp in
        DispatchQueue.main.async {
          viewModel?.applyFailedReading(error, isFollowedUp: isFollowedUp)
        }
      }
    )
    return followUps
  }

  /// Starts a read and returns when it waits for the daemon's answer,
  /// with the start-at-login setting already read. What this returns
  /// lets the read go on.
  func readThatWaits() -> () -> Void {
    let asked = DispatchSemaphore(value: 0)
    let answered = DispatchSemaphore(value: 0)
    controller.onOperation = {
      guard $0 == "status" else {
        return
      }
      asked.signal()
      answered.wait()
      // Every read after this one gets its answer at once.
      answered.signal()
    }
    viewModel.healthMonitor.readNow()
    asked.wait()
    return { answered.signal() }
  }
}

/// The reads that a test holds back. The queue of the monitor guards
/// them.
final class FollowUps: @unchecked Sendable {
  let queue = DispatchQueue(label: "test.daemon-health.held")
  private var reads: [@Sendable () -> Void] = []

  var count: Int {
    queue.sync { reads.count }
  }

  /// On `queue`, as every work of the monitor.
  func hold(_ read: @escaping @Sendable () -> Void) {
    reads.append(read)
  }

  func runNext() {
    queue.sync { reads.removeFirst()() }
  }
}
