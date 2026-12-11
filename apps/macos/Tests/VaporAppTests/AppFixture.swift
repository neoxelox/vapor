import Foundation
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

/// An app shell over the recording fake, with a runtime directory of its
/// own.
@MainActor
final class AppFixture {
  let controller = RecordingServiceController()
  let rootURL = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-app-shell-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  let store: VaporConfigurationStore
  let viewModel: AppShellViewModel

  /// `vaporJSON` is the configuration file the app finds at its start.
  init(vaporJSON: String? = nil) throws {
    store = VaporConfigurationStore(environment: ["VAPOR_DIR": rootURL.path])
    try FileManager.default.createDirectory(at: rootURL, withIntermediateDirectories: true)
    if let vaporJSON {
      try Data(vaporJSON.utf8).write(
        to: VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL))
    }
    viewModel = AppShellViewModel(
      daemonLifecycleManager: DaemonLifecycleManager(launchAgentController: controller),
      configurationStore: store
    )
  }

  deinit {
    try? FileManager.default.removeItem(at: rootURL)
  }

  var configurationURL: URL {
    VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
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
      await withCheckedContinuation { continuation in
        // The sign-ins run side by side, and the barrier waits for all.
        queue.async(flags: .barrier) { DispatchQueue.main.async { continuation.resume() } }
      }
    }
  }
}
