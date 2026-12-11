/// One sync profile of the install, as `vapor profiles list` gives it.
/// What the profile does now is in the status of the daemon.
public struct SyncProfile: Equatable, Identifiable, Sendable {
  public var id: String
  public var name: String
  public var providerKind: String
  /// `nil` while the user has not set the folder.
  public var localRoot: String?
  public var cloudRoot: String?
  /// A disabled profile stays in the list, and the daemon does not run
  /// it.
  public var isEnabled: Bool

  public init(
    id: String,
    name: String,
    providerKind: String,
    localRoot: String? = nil,
    cloudRoot: String? = nil,
    isEnabled: Bool = true
  ) {
    self.id = id
    self.name = name
    self.providerKind = providerKind
    self.localRoot = localRoot
    self.cloudRoot = cloudRoot
    self.isEnabled = isEnabled
  }
}
