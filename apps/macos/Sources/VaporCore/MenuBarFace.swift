/// What the menu bar item shows of the state: the Vapor mark, alone or
/// with a sign. Every state has exactly one face.
public enum MenuBarFace: CaseIterable, Sendable {
  /// The mark alone.
  case inSync
  case syncing
  case notRunning
  /// Nothing reaches the cloud, and nobody has to do something.
  case cloudAway
  case needsYou
  case error

  /// The face of a state while nothing else waits for the user.
  public init(_ syncState: SyncSurfaceState) {
    switch syncState {
    case .error, .folderNotFound:
      self = .error
    case .needsYou, .notSetUp:
      self = .needsYou
    case .paused, .suspended, .turnedOff, .stopped:
      self = .notRunning
    // Checking ends by itself in a short time, and the daemon scans its
    // folders in that time when both start at login.
    case .checking, .throttled, .syncing:
      self = .syncing
    // A file that cannot sync can stay for days, and the others sync.
    // The menu says it, and the mark stays calm.
    case .filesCannotSync, .idle:
      self = .inSync
    }
  }
}

extension AppShellState {
  /// An error comes first, then what waits for the user in a state that does
  /// not say so, then a cloud that is out of reach.
  public var menuBarFace: MenuBarFace {
    let face = MenuBarFace(syncState)
    if face == .error {
      return face
    }
    if needsUserAction {
      return .needsYou
    }
    return cause == .cloudIsAway ? .cloudAway : face
  }
}
