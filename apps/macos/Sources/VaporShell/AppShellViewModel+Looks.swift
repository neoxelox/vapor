import Combine
import Foundation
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

  // MARK: The pictures of the accounts

  /// The picture that stands for a profile in place of its orb.
  public func picture(of id: SyncProfile.ID) -> String? {
    if let asked = accountPictures[id] {
      return asked
    }
    return profileSelection.profiles?.first { $0.id == id }?.picture
  }

  /// Asks one time for the picture of each account that has none on this Mac.
  /// Without a connection the profile keeps its orb until the next start.
  func readMissingPictures() {
    for profile in profileSelection.profiles ?? []
    where profile.picture == nil && accountPictures[profile.id] == nil
      && profile.providerKind != VaporConstants.Provider.filesystem
      && !asksForSignIn.contains(profile.id)
    {
      readPicture(of: profile.id)
    }
  }

  /// A new sign-in can be for another account, and a sign-out leaves none. So
  /// the picture of before goes at once.
  func readPicture(of id: SyncProfile.ID) {
    accountPictures[id] = .some(nil)
    guard mayUseTheRuntimeDirectory else {
      return
    }
    let read = UUID()
    pictureReads[id] = read
    let manager = daemonLifecycleManager
    Self.accountsQueue.async { [weak self] in
      // With no sign-in and with no answer there is no picture.
      let picture = try? manager.picture(profile: id)
      DispatchQueue.main.async {
        guard let self, self.pictureReads[id] == read else {
          return
        }
        self.take(picture: picture, of: id)
      }
    }
  }

  /// What the cloud said last about the account of a profile.
  func take(picture: String?, of id: SyncProfile.ID) {
    pictureReads[id] = nil
    if accountPictures[id] != .some(picture) {
      accountPictures[id] = .some(picture)
    }
  }

  /// The picture goes with its profile and with its provider. A terminal can
  /// sign a profile out and in, too: the daemon then asks for a sign-in, and
  /// stops asking.
  func followTheAccounts(from before: [SyncProfile], in reading: DaemonReading) {
    let profiles = profileSelection.profiles ?? []
    for id in accountPictures.keys where !profiles.contains(where: { $0.id == id }) {
      accountPictures[id] = nil
      pictureReads[id] = nil
    }
    for old in before
    where profiles.contains(where: { $0.id == old.id && $0.providerKind != old.providerKind }) {
      readPicture(of: old.id)
    }
    guard let status = reading.status else {
      return
    }
    let asking = Set(status.signInRequired.map(\.profileId))
    let isGone = { (id: SyncProfile.ID) in
      self.picture(of: id).map { !FileManager.default.fileExists(atPath: $0) } ?? true
    }
    // A sign-in that only ended keeps its picture, and a sign-out took it.
    for id in asking where picture(of: id) != nil && isGone(id) {
      take(picture: nil, of: id)
    }
    let signedIn = asksForSignIn.subtracting(asking)
    asksForSignIn = asking
    for id in signedIn where profiles.contains(where: { $0.id == id }) && isGone(id) {
      readPicture(of: id)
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
