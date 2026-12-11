/// How far a sign-in is that the user started from the app.
public enum SignInProgress: Equatable, Codable, Sendable {
  /// The browser has the page of the provider.
  case waitsForBrowser
  /// The CLI stored the sign-in, and the daemon has not read it yet.
  case stored
  /// It ended with no sign-in, and why.
  case failed(ActionFailure)
}
