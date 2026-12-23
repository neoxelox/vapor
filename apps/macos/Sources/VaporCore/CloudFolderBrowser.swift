import Foundation

/// The folders of a cloud, one level at a time, as a list that the user
/// opens folder by folder. The setup and the settings of a profile
/// show it for a provider with an account.
public struct CloudFolderBrowser: Equatable, Sendable {
  public enum Level: Equatable, Sendable {
    case reading(path: String?)
    case shown(CloudFolderListing)
    /// The cloud gave no answer now. A path that the user types stays
    /// usable.
    case noRoute(String)
    /// The cloud does not take the sign-in.
    case signInNeeded
    /// A message of the CLI, such as a folder that is gone.
    case failed(String)
  }

  public private(set) var level: Level?
  /// The level that the last read was for, `nil` for the top.
  public private(set) var requested: String?

  public init() {}

  /// The level that the list shows, or the one that it tried to read.
  public var path: String? {
    if case .shown(let listing) = level {
      return listing.path
    }
    return requested
  }

  /// The level that was asked for did not come.
  public var gotNoAnswer: Bool {
    switch level {
    case .noRoute, .failed:
      return true
    case .reading, .shown, .signInNeeded, nil:
      return false
    }
  }

  /// Up opens the level that holds this one. A level that could not be
  /// read has one too, unless it is the top.
  public var canGoUp: Bool {
    switch level {
    case .shown(let listing):
      return listing.parent != nil
    case .noRoute, .failed:
      return requested != nil
    case .reading, .signInNeeded, nil:
      return false
    }
  }

  /// The level that Up opens, `nil` for the top.
  public var upPath: String? {
    if case .shown(let listing) = level {
      return listing.parent
    }
    return requested.flatMap(Self.parent)
  }

  public mutating func reads(_ path: String?) {
    level = .reading(path: path)
    requested = path
  }

  /// The answer for the level at `path`. One for a level that the user
  /// left since is old.
  public mutating func take(_ level: Level, of path: String?) {
    guard self.level == .reading(path: path) else {
      return
    }
    self.level = level
  }

  /// The level to show first for a folder of the cloud: the one that
  /// holds it, `nil` for the top.
  public static func parent(of path: String) -> String? {
    let parent = (path as NSString).deletingLastPathComponent
    return parent.isEmpty || parent == "/" ? nil : parent
  }
}
