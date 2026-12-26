/// The two folders of a profile, by the names that a person calls them.
public struct ProfilePlaces: Equatable, Sendable {
  public let local: String
  public let cloud: String
  /// Both in one sentence, with the way that the changes go.
  public let spoken: String
}
