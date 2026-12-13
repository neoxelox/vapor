import Foundation
import VaporCore

/// The `LoginItemControlling` fake of both test targets. It records each
/// operation, and macOS has the item from a registration to a removal.
public final class RecordingLoginItemController: LoginItemControlling, @unchecked Sendable {
  private let lock = NSLock()
  private var recorded: [String] = []
  private var outcome: LoginItemRegistrationOutcome = .registered
  private var there = true

  public init() {}

  public var operations: [String] {
    lock.withLock { recorded }
  }

  /// What a registration gives, and what macOS says of the item.
  public var registrationOutcome: LoginItemRegistrationOutcome {
    get { lock.withLock { outcome } }
    set { lock.withLock { outcome = newValue } }
  }

  /// Whether macOS has the item.
  public var isRegistered: Bool {
    get { lock.withLock { there } }
    set { lock.withLock { there = newValue } }
  }

  @discardableResult
  public func register() -> LoginItemRegistrationOutcome {
    lock.withLock {
      recorded.append("register")
      there = true
      return outcome
    }
  }

  public func currentOutcome() -> LoginItemRegistrationOutcome? {
    lock.withLock { there ? outcome : nil }
  }

  public func unregister() {
    lock.withLock {
      recorded.append("unregister")
      there = false
    }
  }

  public func openLoginItemSettings() {
    lock.withLock { recorded.append("openSettings") }
  }
}
