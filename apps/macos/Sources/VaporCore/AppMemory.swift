import Foundation

/// What the app remembers between two starts and the user never edits:
/// `state/app.json` in the runtime directory. The settings of the user
/// are in `vapor.json`.
public struct AppMemory: Equatable, Codable, Sendable {
  /// The profile that the user selected last in the window.
  public var selectedProfile: String?

  public init(selectedProfile: String? = nil) {
    self.selectedProfile = selectedProfile
  }
}

/// Reads and writes that file. Nothing depends on it: an app that cannot
/// read it remembers nothing, and one that cannot write it remembers
/// until its end.
public struct AppMemoryStore {
  private let fileURL: URL
  private let fileManager: FileManager
  private let logger: StructuredLogger

  public init(
    vaporDirectoryURL: URL,
    fileManager: FileManager = .default,
    logger: StructuredLogger = StructuredLogger(component: "app-memory")
  ) {
    self.fileURL = VaporPaths.appMemoryFileURL(vaporDirectoryURL: vaporDirectoryURL)
    self.fileManager = fileManager
    self.logger = logger
  }

  public func load() -> AppMemory {
    do {
      return try JSONDecoder().decode(AppMemory.self, from: Data(contentsOf: fileURL))
    } catch {
      logger.info(
        "The app remembers nothing of an earlier start",
        metadata: ["path": fileURL.path, "reason": error.localizedDescription])
      return AppMemory()
    }
  }

  /// Writes the file whole or not at all, for the user alone. The
  /// directory is not the app's to make: the daemon and the CLI do.
  public func save(_ memory: AppMemory) {
    let temporaryURL = fileURL.deletingLastPathComponent()
      .appendingPathComponent(".\(fileURL.lastPathComponent).\(UUID().uuidString)")
    do {
      guard
        fileManager.createFile(
          atPath: temporaryURL.path,
          contents: try JSONEncoder().encode(memory),
          attributes: [.posixPermissions: VaporPaths.privateFilePermissions]),
        rename(temporaryURL.path, fileURL.path) == 0
      else {
        throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
      }
    } catch {
      try? fileManager.removeItem(at: temporaryURL)
      logger.info(
        "The app could not write what it remembers",
        metadata: ["path": fileURL.path, "reason": error.localizedDescription])
    }
  }
}
