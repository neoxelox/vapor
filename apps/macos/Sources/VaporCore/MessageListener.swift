import Foundation
import notify

/// The messages of this install, by the names that `vapor service status`
/// gives. A message has no content: it says that the app has to read again.
public struct MessageNames: Equatable, Sendable {
  /// What the app shows also with no window open.
  public var state: String
  /// What only a person who looks sees: files that synced, and the numbers
  /// of a sync that runs.
  public var progress: String

  public init(state: String, progress: String) {
    self.state = state
    self.progress = progress
  }
}

/// Hears the messages that the daemon sends under one name (`man 3 notify`),
/// until it goes away.
final class MessageListener: Sendable {
  private static let queue = DispatchQueue(label: "sh.arn.vapor.messages", qos: .utility)
  private let token: Int32

  /// `nil` when macOS takes no more listeners. The timer of the app then
  /// finds every change.
  init?(name: String, heard: @escaping @Sendable () -> Void) {
    var token: Int32 = NOTIFY_TOKEN_INVALID
    let status = notify_register_dispatch(name, &token, Self.queue) { _ in heard() }
    guard status == NOTIFY_STATUS_OK else {
      return nil
    }
    self.token = token
  }

  deinit {
    notify_cancel(token)
  }
}
