import Foundation

/// How far a sync is, as the daemon counts it. Mirrors
/// `core/ipc/src/protocol.rs::SyncRoundStatus`.
public struct SyncRound: Equatable, Codable, Sendable {
  public var files: UInt64
  public var done: UInt64
  /// A scan still finds files, so `files` is not all of them.
  public var isCounting: Bool
  public var bytesLeft: UInt64
  /// `nil` in the first minute, while `isCounting`, and while nothing moves.
  public var secondsLeft: UInt64?
  /// Since when nothing moves. It takes some minutes to say so.
  public var stillSince: Date?
  /// Why, in the words of the daemon.
  public var stillReason: String?
  /// The first sync runs at full speed now.
  public var isAtFullSpeed: Bool

  public init(
    files: UInt64, done: UInt64 = 0, isCounting: Bool = false, bytesLeft: UInt64 = 0,
    secondsLeft: UInt64? = nil, stillSince: Date? = nil, stillReason: String? = nil,
    isAtFullSpeed: Bool = false
  ) {
    self.files = files
    self.done = done
    self.isCounting = isCounting
    self.bytesLeft = bytesLeft
    self.secondsLeft = secondsLeft
    self.stillSince = stillSince
    self.stillReason = stillReason
    self.isAtFullSpeed = isAtFullSpeed
  }

  /// A person waits for so many files, and a few are there in a moment.
  static let manyFiles: UInt64 = 50

  /// The sync lasts, so its numbers say more than its state. A few large
  /// files have a time that is left after the first minute.
  public var isLong: Bool { files >= Self.manyFiles || secondsLeft != nil || stillSince != nil }

  /// Nothing of it is left, and the daemon keeps its numbers for some seconds
  /// more. In a first sync a file that is done can be on its way again.
  public var isOver: Bool {
    !isCounting && done >= files && bytesLeft == 0 && (secondsLeft ?? 0) == 0
      && stillSince == nil
  }

  /// How much of it is done, from 0 to 1. `nil` while nobody knows how much
  /// there is, and for one file, which has nothing between none and all.
  public var share: Double? {
    isCounting || files < 2 ? nil : min(Double(done) / Double(files), 1)
  }

  /// A scan that found no file yet. The daemon gives it no numbers.
  static let scan = SyncRound(files: 0, isCounting: true)
}
