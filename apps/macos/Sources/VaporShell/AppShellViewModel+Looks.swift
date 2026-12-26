import Combine
import VaporCore

/// How the app looks: the orbs of the profiles and the theme. Both are of
/// this app alone, so its own memory keeps them and not `vapor.json`.
extension AppShellViewModel {
  // MARK: The orbs

  /// The orb of a profile, or of one that the setup makes now.
  public func orb(of id: SyncProfile.ID) -> OrbColors {
    let ids = (profileSelection.profiles ?? []).map(\.id)
    return OrbColors.all(for: ids + [id], chosen: memory.orbs)[id] ?? OrbColors(id: id)
  }

  /// The name of an orb. One that is no choice has none.
  public func name(of orb: OrbColors) -> String {
    OrbColors.choices.first { $0.colors == orb }.map { localized("orb_\($0.id)") } ?? ""
  }

  /// The user chooses the orb of a profile. Every other profile keeps the one
  /// that it shows now, also when the two are the same one then.
  public func chooseOrb(_ choice: OrbColors.Choice, of id: SyncProfile.ID) {
    guard choice.colors != orb(of: id) else {
      return
    }
    var orbs = memory.orbs
    for profile in profileSelection.profiles ?? [] {
      let shown = orb(of: profile.id)
      orbs[profile.id] = OrbColors.choices.first { $0.colors == shown }?.id
    }
    orbs[id] = choice.id
    memory.orbs = orbs
    saveMemory()
  }

  /// A profile that is gone takes its orb along.
  func forgetOrbs(except profiles: [SyncProfile]) {
    let kept = memory.orbs.filter { id, _ in profiles.contains { $0.id == id } }
    if kept != memory.orbs {
      memory.orbs = kept
      saveMemory()
    }
  }

  // MARK: The theme

  public var appearance: AppAppearance { Self.appearance(in: memory) }

  /// The theme now, and each other one that the user sets.
  public var appearances: AnyPublisher<AppAppearance, Never> {
    $memory.map(Self.appearance(in:)).removeDuplicates().eraseToAnyPublisher()
  }

  public func setAppearance(_ appearance: AppAppearance) {
    guard appearance != self.appearance else {
      return
    }
    memory.appearance = appearance.rawValue
    saveMemory()
  }

  /// A value of another build is no choice.
  private static func appearance(in memory: AppMemory) -> AppAppearance {
    memory.appearance.flatMap(AppAppearance.init) ?? .auto
  }
}
