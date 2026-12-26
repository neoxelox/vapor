import VaporCore

/// A page of Settings, one step behind the first one.
public enum SettingsPage: Hashable, Sendable {
  case profile(SyncProfile.ID)
  case performance
  case ignored
  case trash
  /// The files that cannot sync, what sync does now, and the restart.
  case help
}
