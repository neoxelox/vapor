/// The profiles of the install, and the one that the window shows.
///
/// The window shows one profile at a time, and every pane reads the same
/// one. It opens on a profile that needs the user, or else on the one
/// that the user selected last.
public struct ProfileSelection: Equatable, Sendable {
  /// In the order of `vapor.json`. `nil` until the first list came.
  public private(set) var profiles: [SyncProfile]?
  /// The profile that the window shows. Always one of `profiles`, and
  /// `nil` only while there is none.
  public private(set) var selectedID: SyncProfile.ID?
  /// The last one that the user selected, which the app keeps between
  /// two starts. It stays when its profile goes: one that comes back is
  /// selected again.
  public private(set) var lastChosenID: SyncProfile.ID?
  /// The profile that the window was asked for before the list had it:
  /// before the first list, or right after the setup wrote it.
  private var awaitedID: SyncProfile.ID?
  /// The window opened by the rule, and the daemon has not said yet
  /// which profiles need the user.
  private var isOpening = false

  public init(lastChosenID: SyncProfile.ID? = nil) {
    self.lastChosenID = lastChosenID
  }

  public var selected: SyncProfile? {
    profiles?.first { $0.id == selectedID }
  }

  /// The user selects a profile. One that does not exist changes
  /// nothing.
  public mutating func choose(_ id: SyncProfile.ID) {
    guard has(id) else {
      return
    }
    selectedID = id
    lastChosenID = id
    isOpening = false
  }

  /// The window opens: on `id` when something names the profile to look
  /// at, or else by the rule. `states` are those that the app shows.
  public mutating func open(on id: SyncProfile.ID? = nil, states: [ProfileState]) {
    awaitedID = id.flatMap { has($0) ? nil : $0 }
    if let id, has(id) {
      selectedID = id
      isOpening = false
    } else {
      selectedID = profileToOpenOn(states: states)?.id
      isOpening = true
    }
  }

  /// What a read of the install found. `isFinal` is false while the
  /// daemon is between two states: it can still come to a profile that
  /// needs the user. After that the window stays on its profile while
  /// that profile exists, also when another one starts to need the user:
  /// the switcher marks that one.
  public mutating func update(profiles: [SyncProfile], states: [ProfileState], isFinal: Bool) {
    self.profiles = profiles
    if selected == nil || isOpening {
      open(on: awaitedID, states: states)
    }
    if isFinal {
      isOpening = false
    }
  }

  /// Among the profiles in the worst state that needs the user, or among
  /// all of them when none does: the last one that the user selected, or
  /// else the first one. A disabled profile comes first only when there
  /// is no other.
  private func profileToOpenOn(states: [ProfileState]) -> SyncProfile? {
    let all = profiles ?? []
    let needingUser = states.filter { $0.needsUser && has($0.id) }
    let worst = ProfileState.worst(of: needingUser)?.syncState
    let inWorst = Set(needingUser.filter { $0.syncState == worst }.map(\.id))
    let candidates = inWorst.isEmpty ? all : all.filter { inWorst.contains($0.id) }
    return candidates.first { $0.id == lastChosenID }
      ?? candidates.first(where: \.isEnabled)
      ?? candidates.first
  }

  private func has(_ id: SyncProfile.ID) -> Bool {
    profiles?.contains { $0.id == id } ?? false
  }
}
