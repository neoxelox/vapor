import Foundation

/// What the daemon uses of its limits, from `vapor status --json`. The
/// limits are one budget for every profile.
public struct ResourceUse: Equatable, Sendable {
  public var cpuUsedPercent: UInt8
  public var cpuLimitPercent: UInt8
  public var memoryUsedPercent: UInt8
  public var memoryLimitPercent: UInt8
  /// A share of the link, in each direction.
  public var bandwidthLimitPercent: UInt8
  /// What Vapor moved over the last seconds, both directions together.
  public var usedKbps: UInt64
  /// What the daemon measured of the link. `nil` before the first
  /// measure.
  public var uploadCapacityKbps: UInt64?
  public var downloadCapacityKbps: UInt64?
  public var idleBoostState: String
  public var idleBoostReason: String

  public init(
    cpuUsedPercent: UInt8 = 0,
    cpuLimitPercent: UInt8 = 0,
    memoryUsedPercent: UInt8 = 0,
    memoryLimitPercent: UInt8 = 0,
    bandwidthLimitPercent: UInt8 = 0,
    usedKbps: UInt64 = 0,
    uploadCapacityKbps: UInt64? = nil,
    downloadCapacityKbps: UInt64? = nil,
    idleBoostState: String = VaporConstants.IdleBoostState.off,
    idleBoostReason: String = ""
  ) {
    self.cpuUsedPercent = cpuUsedPercent
    self.cpuLimitPercent = cpuLimitPercent
    self.memoryUsedPercent = memoryUsedPercent
    self.memoryLimitPercent = memoryLimitPercent
    self.bandwidthLimitPercent = bandwidthLimitPercent
    self.usedKbps = usedKbps
    self.uploadCapacityKbps = uploadCapacityKbps
    self.downloadCapacityKbps = downloadCapacityKbps
    self.idleBoostState = idleBoostState
    self.idleBoostReason = idleBoostReason
  }
}

/// One item of work that waits or moves, from `vapor diagnostics
/// --json`, with why it does not move.
public struct WorkItem: Equatable, Identifiable, Sendable {
  public var id: Int64
  public var profileId: String
  public var path: String
  /// One of `VaporConstants.Work.Action`.
  public var action: String
  /// One of `VaporConstants.Work.Stage`.
  public var stage: String
  /// How long it is in its stage.
  public var elapsedMs: UInt64
  public var attempts: UInt32
  /// The last error, empty when there was none.
  public var error: String
  /// Why it does not move, as the daemon says it.
  public var reason: String

  public init(
    id: Int64, profileId: String, path: String, action: String, stage: String,
    elapsedMs: UInt64 = 0, attempts: UInt32 = 0, error: String = "", reason: String = ""
  ) {
    self.id = id
    self.profileId = profileId
    self.path = path
    self.action = action
    self.stage = stage
    self.elapsedMs = elapsedMs
    self.attempts = attempts
    self.error = error
    self.reason = reason
  }
}

/// The answer of `vapor diagnostics --json`, for every profile.
public struct WorkList: Equatable, Sendable {
  public var items: [WorkItem]
  /// The daemon left items out of its answer.
  public var isTruncated: Bool
  /// Events of this device that the daemon dropped since its start, of
  /// every profile.
  public var droppedEvents: UInt64
  /// The daemon's own changes that it saw again and skipped, of every
  /// profile.
  public var suppressedEchoes: UInt64

  public init(
    items: [WorkItem] = [], isTruncated: Bool = false, droppedEvents: UInt64 = 0,
    suppressedEchoes: UInt64 = 0
  ) {
    self.items = items
    self.isTruncated = isTruncated
    self.droppedEvents = droppedEvents
    self.suppressedEchoes = suppressedEchoes
  }
}

/// A file that cannot sync, from `vapor blocked --json`.
public struct CannotSyncFile: Equatable, Identifiable, Sendable {
  public var id: Int64
  public var profileId: String
  /// Vapor stopped trying; else it tries the file again later.
  public var hasFailed: Bool
  public var path: String
  /// One of `VaporConstants.Work.Action`.
  public var action: String
  /// Why the last try failed.
  public var reason: String
  public var attempts: UInt32
  /// When the next try is due, of a file that Vapor tries again. `nil`
  /// also for one that waits until Vapor can read the ignore rules of
  /// its folder.
  public var nextAttemptMs: UInt64?
  /// When the file failed, of one that Vapor stopped trying.
  public var failedAtMs: UInt64?

  public init(
    id: Int64, profileId: String, hasFailed: Bool, path: String, action: String,
    reason: String, attempts: UInt32 = 0, nextAttemptMs: UInt64? = nil, failedAtMs: UInt64? = nil
  ) {
    self.id = id
    self.profileId = profileId
    self.hasFailed = hasFailed
    self.path = path
    self.action = action
    self.reason = reason
    self.attempts = attempts
    self.nextAttemptMs = nextAttemptMs
    self.failedAtMs = failedAtMs
  }

  /// A scan is of a folder. Every other action is of a file.
  public var isFolder: Bool { action == VaporConstants.Work.Action.reconcile.rawValue }

  /// A folder, or a file with work in it, that waits until Vapor can
  /// read the ignore rules of the folder. No later try ends that.
  public var waitsForItsRules: Bool { !hasFailed && nextAttemptMs == nil }
}

/// The answer of `vapor blocked --json`.
public struct CannotSyncList: Equatable, Sendable {
  public var files: [CannotSyncFile]
  /// How many files Vapor tries again, listed or not.
  public var blocked: UInt64
  /// How many files Vapor stopped trying, listed or not.
  public var failed: UInt64
  /// The list stopped at its limit.
  public var isTruncated: Bool
  /// Why the state of a profile could not be read.
  public var unread: [String]

  public init(
    files: [CannotSyncFile] = [], blocked: UInt64 = 0, failed: UInt64 = 0,
    isTruncated: Bool = false, unread: [String] = []
  ) {
    self.files = files
    self.blocked = blocked
    self.failed = failed
    self.isTruncated = isTruncated
    self.unread = unread
  }
}

/// A path that does not sync, from `vapor ignored --json`.
public struct IgnoredPath: Equatable, Identifiable, Sendable {
  public var id: String { path }
  public var path: String
  public var isFolder: Bool
  /// The ignore rule as it is written; `nil` for a folder on another
  /// disk.
  public var rule: String?

  public init(path: String, isFolder: Bool, rule: String?) {
    self.path = path
    self.isFolder = isFolder
    self.rule = rule
  }
}

/// Ignore rules that Vapor could not read, from `vapor ignored --json`.
/// Nothing in their folder syncs until it can.
public struct UnreadRules: Equatable, Sendable {
  /// The ignore file, or the folder that could not be listed for one.
  public var path: String
  public var isFolder: Bool
  /// What stopped the read, as the CLI says it.
  public var error: String

  public init(path: String, isFolder: Bool, error: String) {
    self.path = path
    self.isFolder = isFolder
    self.error = error
  }
}

/// The answer of `vapor ignored --profile <id> --json`.
public struct IgnoredList: Equatable, Sendable {
  public var paths: [IgnoredPath]
  /// What the list leaves out, because Vapor does not know the rules.
  public var unreadRules: [UnreadRules]
  /// The list stopped at its limit.
  public var isTruncated: Bool
  /// With no daemon, the folders on another disk inside a cloud folder
  /// are not in the list.
  public var daemonAnswered: Bool
  /// Folders on another disk that the daemon counts and does not name.
  public var otherVolumeFoldersNotListed: UInt64

  public init(
    paths: [IgnoredPath] = [], unreadRules: [UnreadRules] = [], isTruncated: Bool = false,
    daemonAnswered: Bool = true, otherVolumeFoldersNotListed: UInt64 = 0
  ) {
    self.paths = paths
    self.unreadRules = unreadRules
    self.isTruncated = isTruncated
    self.daemonAnswered = daemonAnswered
    self.otherVolumeFoldersNotListed = otherVolumeFoldersNotListed
  }
}

/// A throttle state of the daemon and its reason.
public struct Throttle: Equatable, Sendable {
  /// One of `VaporConstants.ThrottleState`.
  public var state: String
  public var reason: String

  public init(state: String, reason: String) {
    self.state = state
    self.reason = reason
  }
}
