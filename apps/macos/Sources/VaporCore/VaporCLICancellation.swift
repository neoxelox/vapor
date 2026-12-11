import Foundation

/// Ends a `vapor` command from another thread than the one that waits
/// for it. The command then throws `CancellationError`.
public final class VaporCLICancellation: @unchecked Sendable {
  private let lock = NSLock()
  private var cancelled = false
  private var end: (@Sendable () -> Void)?

  public init() {}

  public var isCancelled: Bool {
    lock.withLock { cancelled }
  }

  /// Ends the command. One that has not started yet ends at its start.
  public func cancel() {
    let end = lock.withLock {
      cancelled = true
      return self.end
    }
    end?()
  }

  /// `end` is what ends the command, which runs from now on.
  public func onCancel(_ end: @escaping @Sendable () -> Void) {
    let cancelled = lock.withLock {
      self.end = end
      return self.cancelled
    }
    if cancelled {
      end()
    }
  }
}
