/// What a state comes from, as far as a code of the daemon or of the CLI
/// says it. The app has a short sentence of its own for each. The words of
/// the daemon stay next to it, for who looks for them.
public enum StateCause: Equatable, Codable, Sendable {
  /// Uploads wait until the user makes room in the cloud, or downloads until
  /// they make some on this Mac. The other direction goes on.
  case noRoom(inCloud: Bool)
  /// A question waits: its kind (`VaporConstants.Decision`), the path that
  /// it is about, and how many of them the profile has.
  case question(kind: String, path: String?, count: Int)
  case signIn
  /// The system does not let Vapor read the folder at `path`: macOS, by a rule
  /// that a person changes in System Settings, or else the permissions of the
  /// folder.
  case cannotRead(path: String, byMacOS: Bool)
  /// The pause after repeated crashes.
  case crashLoop
  /// Vapor starts the background service by itself after this time.
  case startsAgain(seconds: Int64)
  case startAtLoginIsOff
  /// Changes that Vapor stopped trying.
  case failed(count: UInt64)
  /// Files and folders that wait or move.
  case work(count: UInt64)
  /// Vapor looks through the folders for changes.
  case scan
  case cloudIsAway
}
