/// What the menu bar item shows of the state: the Vapor mark, alone or
/// with one of three signs. Every state has exactly one face.
public enum MenuBarFace: CaseIterable, Sendable {
  /// The mark alone.
  case inSync
  case syncing
  case notRunning
  case needsYou

  /// The face of a state while nothing else waits for the user.
  public init(_ syncState: SyncSurfaceState) {
    switch syncState {
    case .error, .folderNotFound, .needsYou, .notSetUp:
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
  /// A state that does not say that Vapor waits for the user still
  /// shows it on the mark.
  public var menuBarFace: MenuBarFace {
    needsUserAction ? .needsYou : MenuBarFace(syncState)
  }
}
