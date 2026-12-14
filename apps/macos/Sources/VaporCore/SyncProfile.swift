import Foundation

/// One sync profile of the install, as `vapor profiles list` gives it.
/// What the profile does now is in the status of the daemon.
public struct SyncProfile: Equatable, Identifiable, Sendable {
  public var id: String
  public var name: String
  public var providerKind: String
  /// `nil` while the user has not set the folder.
  public var localRoot: String?
  public var cloudRoot: String?
  /// `VaporConstants.SyncModes`.
  public var syncMode: String
  /// A disabled profile stays in the list, and the daemon does not run
  /// it.
  public var isEnabled: Bool

  public init(
    id: String,
    name: String,
    providerKind: String,
    localRoot: String? = nil,
    cloudRoot: String? = nil,
    syncMode: String = VaporConstants.SyncModes.twoWay,
    isEnabled: Bool = true
  ) {
    self.id = id
    self.name = name
    self.providerKind = providerKind
    self.localRoot = localRoot
    self.cloudRoot = cloudRoot
    self.syncMode = syncMode
    self.isEnabled = isEnabled
  }
}

/// Reads the profiles of the install only when `vapor.json` changed.
///
/// The list is one `vapor` process on top of those of a read of the
/// daemon, and it depends on that file alone. So a read at rest costs
/// one look at the file and starts nothing. Used on one queue.
final class SyncProfileReader {
  /// What tells one version of the file from the next. A file that takes
  /// the place of the old one has another number. A write in place and a
  /// new mode change the time alone.
  private struct FileVersion: Equatable {
    let number: ino_t
    let changedSeconds: Int
    let changedNanoseconds: Int
  }

  private let configurationURL: URL
  private let list: () throws -> [SyncProfile]
  private let logger: StructuredLogger
  private var known: (version: FileVersion, profiles: [SyncProfile]?)?
  /// The version whose list failed last, so that one file gives one line
  /// in the log.
  private var failedVersion: FileVersion?

  init(
    configurationURL: URL,
    logger: StructuredLogger = StructuredLogger(component: "sync-profiles"),
    list: @escaping () throws -> [SyncProfile]
  ) {
    self.configurationURL = configurationURL
    self.logger = logger
    self.list = list
  }

  /// The profiles in their order in the file, or `nil` while no list
  /// could be read. A list that fails keeps the last one. The next read
  /// tries again, unless the file itself is the reason.
  func read() -> [SyncProfile]? {
    // Before the list: a change that comes while it runs shows as
    // another version at the next read.
    let version = fileVersion()
    if let known, known.version == version {
      return known.profiles
    }
    do {
      known = (version, try list())
      failedVersion = nil
    } catch {
      if failedVersion != version {
        failedVersion = version
        logger.error(
          "The profiles could not be read", metadata: ["error": String(describing: error)])
      }
      if case VaporCLIServiceError.refused = error {
        known = (version, known?.profiles)
      }
    }
    return known?.profiles
  }

  private func fileVersion() -> FileVersion {
    var info = stat()
    // Of the file behind a link, which is the one that the CLI reads.
    // With no file the zeros stay, which no file has.
    _ = stat(configurationURL.path, &info)
    return FileVersion(
      number: info.st_ino,
      changedSeconds: info.st_ctimespec.tv_sec,
      changedNanoseconds: info.st_ctimespec.tv_nsec
    )
  }
}
