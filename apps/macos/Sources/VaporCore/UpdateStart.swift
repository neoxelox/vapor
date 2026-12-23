import Foundation

/// A start of the app that the build before it asked for: an install
/// replaced that build while it ran.
public struct UpdateStart: Equatable, Sendable {
  /// The process of the build before.
  public let oldApp: pid_t

  /// `nil` for every other start.
  public init?(arguments: [String]) {
    guard let flag = arguments.firstIndex(of: VaporConstants.Update.startedAfterUpdateFlag),
      let oldApp = arguments.dropFirst(flag + 1).first.flatMap(pid_t.init), oldApp > 0
    else {
      return nil
    }
    self.oldApp = oldApp
  }

  /// What starts the installed build after the app `oldApp`.
  public static func arguments(oldApp: pid_t) -> [String] {
    [VaporConstants.Update.startedAfterUpdateFlag, String(oldApp)]
  }

  /// Returns when the old app ended, so that the menu bar never has two
  /// items of Vapor and one process writes the files of the app. An old
  /// app that does not end does not keep the new one away: the answer is
  /// then `false`, after `limit`.
  public func waitForTheEndOfTheOldApp(
    limit: TimeInterval = VaporConstants.Update.oldAppEndSeconds
  ) -> Bool {
    let ended = DispatchSemaphore(value: 0)
    let source = DispatchSource.makeProcessSource(
      identifier: oldApp, eventMask: .exit, queue: .global(qos: .userInitiated))
    source.setEventHandler { ended.signal() }
    source.resume()
    defer { source.cancel() }
    // One that ended before the source looked gives no event.
    if kill(oldApp, 0) != 0 {
      return true
    }
    return ended.wait(timeout: .now() + limit) == .success
  }
}
