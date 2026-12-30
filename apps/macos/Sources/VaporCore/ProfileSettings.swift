import Foundation

/// What a change of one profile gave (`vapor profiles enable|disable|
/// rename|set --json`).
public struct ProfileChange: Equatable, Sendable {
  public var profile: SyncProfile
  /// `false` when the profile already was as asked.
  public var changed: Bool
  /// The confirmation of a one-way mode that the profile waits for now:
  /// the profile syncs nothing until the user answers it.
  public var question: OpenQuestion?

  public init(profile: SyncProfile, changed: Bool, question: OpenQuestion? = nil) {
    self.profile = profile
    self.changed = changed
    self.question = question
  }
}

/// What the removal of a profile waits for, as the CLI names it.
public struct RemovalWait: Equatable, Sendable {
  /// `VaporConstants.Profile.removalWaitsFor*`.
  public var code: String
  public var message: String

  public init(code: String, message: String) {
    self.code = code
    self.message = message
  }
}

/// A profile that was removed, and of which something is still here
/// (`removals` of `vapor profiles list --json`). Its id is free again
/// only when the removal is over.
public struct OpenRemoval: Equatable, Identifiable, Sendable {
  public var id: String
  /// The name that the profile had, for the words of the page.
  public var name: String
  public var waitsFor: RemovalWait
  /// Whether `vapor.json` names another profile with this id, as after an
  /// edit by hand. The command that tries the removal again would remove
  /// that profile, and it asks nothing.
  public var isIDTaken: Bool

  public init(id: String, name: String, waitsFor: RemovalWait, isIDTaken: Bool = false) {
    self.id = id
    self.name = name
    self.waitsFor = waitsFor
    self.isIDTaken = isIDTaken
  }
}

/// A trash folder that still holds files that Vapor removed for a
/// profile that is gone.
public struct RemovedTrashFolder: Equatable, Sendable {
  public var location: TrashLocation
  public var path: String

  public init(location: TrashLocation, path: String) {
    self.location = location
    self.path = path
  }

  /// The daemon empties this folder at the end of the retention time:
  /// it is the trash of the runtime directory. It keeps another one
  /// until the user deletes it, unless another profile uses that disk.
  public func isEmptiedByVapor(vaporDirectoryPath: String) -> Bool {
    let trash = URL(fileURLWithPath: vaporDirectoryPath)
      .appendingPathComponent(VaporConstants.Runtime.trashDirectoryName)
      .resolvingSymlinksInPath().standardizedFileURL.pathComponents
    let folder = URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL
      .pathComponents
    return location == .device && folder.starts(with: trash)
  }
}

/// What `vapor profiles remove --json` did. The profile is out of
/// `vapor.json` for good, whether or not the removal is over.
public struct RemovedProfile: Equatable, Sendable {
  public var id: String
  /// The name that the profile had, for the words of the page.
  public var name: String
  /// `nil` for a folder that nobody knows any more.
  public var localRoot: String?
  public var cloudRoot: String?
  /// What the end of the removal waits for, `nil` when it is over.
  public var waitsFor: RemovalWait?
  public var trash: [RemovedTrashFolder]
  public var unreadTrash: [UnreadTrash]

  public init(
    id: String, name: String, localRoot: String? = nil, cloudRoot: String? = nil,
    waitsFor: RemovalWait? = nil, trash: [RemovedTrashFolder] = [],
    unreadTrash: [UnreadTrash] = []
  ) {
    self.id = id
    self.name = name
    self.localRoot = localRoot
    self.cloudRoot = cloudRoot
    self.waitsFor = waitsFor
    self.trash = trash
    self.unreadTrash = unreadTrash
  }
}

/// What a one-way mirror changed to match its source since the daemon
/// last started its profile (`profiles[].mirror` of `vapor status`).
public struct MirrorCounts: Equatable, Sendable {
  /// Files whose content went back to that of the source.
  public var reverts: UInt64
  /// Files removed because the source does not have them.
  public var deletes: UInt64

  public init(reverts: UInt64, deletes: UInt64) {
    self.reverts = reverts
    self.deletes = deletes
  }

  public static let none = MirrorCounts(reverts: 0, deletes: 0)
}

/// The profiles in Settings.
public struct ProfilesPane: Equatable, Sendable {
  /// What the page says about the account of a profile.
  public enum Account: Equatable, Sendable {
    case reading
    /// The cloud folder is a folder on a disk of this device.
    case none
    /// `email` is `nil` when the provider does not say whose account
    /// it is.
    case signedIn(email: String?)
    case signedOut
    /// Somebody is signed in, and the cloud did not say who: there is no
    /// route to it, or it does not answer now.
    case unreached(reason: String)
    case failed(reason: String)
  }

  /// What the page asks the user now.
  public enum Question: Equatable, Identifiable, Sendable {
    /// The daemon's confirmation of a one-way mode.
    case mode(OpenQuestion, mode: String)
    case signOut(SyncProfile, email: String?)
    case remove(SyncProfile)
    /// What another folder does, before the profile gets it.
    case folder(FolderChange, profile: SyncProfile)
    /// The check of the new folder found a problem (`looked`), or nobody
    /// could look at it: the folder stays as it is.
    case folderStopped(path: String, reason: String, looked: Bool)

    public var id: String {
      switch self {
      case .mode(let asked, let mode): "mode \(asked.profileId) \(mode)"
      case .signOut(let profile, _): "sign-out \(profile.id)"
      case .remove(let profile): "remove \(profile.id)"
      case .folder(let change, let profile): "folder \(profile.id) \(change.path)"
      case .folderStopped(let path, _, _): "stopped \(path)"
      }
    }
  }

  /// The page is on the screen, so the removals are read with each look
  /// at the daemon.
  public var isOnScreen = false
  /// The profile that the page shows. `nil` shows the first one.
  public var selectedID: String?
  /// Read once for each profile while the window is open, and again
  /// after a sign-in, a sign-out, or a change of the provider.
  public var accounts: [String: Account] = [:]
  /// The provider that each account was read for.
  public var accountProviders: [String: String] = [:]
  /// The read of each account that the page waits for. The answer of
  /// another read is old: a sign-in or a sign-out came after it.
  public var accountReads: [String: UUID] = [:]
  /// `nil` until read, once while the window is open.
  public var providers: [ProviderChoice]?
  /// Why the providers could not be read. The next time that the page
  /// comes on the screen, it reads them again.
  public var providersFailure: String?
  public var removals: [OpenRemoval] = []
  /// The last removal, which the page shows until the user selects a
  /// profile.
  public var removed: RemovedProfile?
  /// How many commands run for each profile now.
  public private(set) var busy: [String: Int] = [:]
  /// The confirmations of a one-way mode that wait, by profile, as the
  /// last look at the daemon found them.
  public var confirmations: [String: OpenQuestion] = [:]
  /// The confirmations that a change returned and that the daemon does
  /// not list yet: it counts its decisions at its next tick.
  public var returnedConfirmations: [String: OpenQuestion] = [:]
  /// What a one-way mirror changed, by profile.
  public var mirrors: [String: MirrorCounts] = [:]
  public var question: Question?

  public init() {}

  /// The provider of `kind`, `nil` until the providers are read.
  public func provider(_ kind: String) -> ProviderChoice? {
    providers?.first { $0.id == kind }
  }

  /// The account of `profile` is another one now. The answer of a read
  /// that still runs is old.
  public mutating func forgetAccount(of profile: String) {
    accounts[profile] = nil
    accountProviders[profile] = nil
    accountReads[profile] = nil
  }

  public func isBusy(_ profile: String) -> Bool {
    busy[profile] != nil
  }

  /// A command starts for `profile`.
  public mutating func begin(_ profile: String) {
    busy[profile, default: 0] += 1
  }

  /// A command for `profile` ended. The profile is free when the last
  /// one ended.
  public mutating func end(_ profile: String) {
    guard let count = busy[profile] else {
      return
    }
    busy[profile] = count > 1 ? count - 1 : nil
  }
}

/// The `trash` group of `vapor.json`, as the file holds it.
public struct TrashSettings: Equatable, Sendable {
  public var isEnabled: Bool
  /// As the file holds it. The app writes no value under 1, and shows
  /// one that it finds.
  public var retentionDays: Int
  public var usesSystemTrash: Bool

  public init(group: JSONValue?) {
    let keys = VaporConstants.TrashSettings.self
    isEnabled = group.bool(keys.enabled) ?? keys.defaultEnabled
    retentionDays = group.integer(keys.retentionDays) ?? keys.defaultRetentionDays
    usesSystemTrash = group.bool(keys.useSystem) ?? keys.defaultUseSystem
  }
}

/// What `vapor.json` says about the use of this Mac: the group
/// `resourceLimits`, the switch of the group `idleBoost`, and `keepAwake`.
public struct LimitSettings: Equatable, Sendable {
  public var cpuPercent: Int
  public var memoryPercent: Int
  public var bandwidthPercent: Int
  /// `nil` is automatic: the throttle sets the number.
  public var concurrentTransfers: Int?
  public var usesIdleBoost: Bool
  /// The share of the processor while nobody uses this Mac.
  public var awayCpuPercent: Int
  public var keepsAwake: Bool

  /// `file` holds the top-level keys.
  public init(file: [String: JSONValue]) {
    let limits = file[VaporConstants.ConfigKeys.resourceLimits]
    let idleBoost = file[VaporConstants.ConfigKeys.idleBoost]
    let keys = VaporConstants.ResourceLimits.self
    cpuPercent = limits.integer(keys.cpuPercent) ?? keys.defaultCpuPercent
    memoryPercent = limits.integer(keys.memoryPercent) ?? keys.defaultMemoryPercent
    bandwidthPercent = limits.integer(keys.bandwidthPercent) ?? keys.defaultBandwidthPercent
    concurrentTransfers = limits.integer(keys.concurrentTransfers)
    usesIdleBoost =
      idleBoost.bool(VaporConstants.IdleBoost.enabled) ?? VaporConstants.IdleBoost.defaultEnabled
    awayCpuPercent =
      idleBoost.integer(VaporConstants.IdleBoost.cpuPercent)
      ?? VaporConstants.IdleBoost.defaultCpuPercent
    if case .bool(let isOn) = file[VaporConstants.ConfigKeys.keepAwake] {
      keepsAwake = isOn
    } else {
      keepsAwake = VaporConstants.Defaults.keepAwake
    }
  }
}

extension Optional where Wrapped == JSONValue {
  /// A field of a group, when the group is an object and the field has
  /// that type.
  fileprivate func bool(_ field: String) -> Bool? {
    guard case .object(let fields) = self, case .bool(let value) = fields[field] else {
      return nil
    }
    return value
  }

  fileprivate func integer(_ field: String) -> Int? {
    guard case .object(let fields) = self, case .integer(let value) = fields[field] else {
      return nil
    }
    return value
  }
}
