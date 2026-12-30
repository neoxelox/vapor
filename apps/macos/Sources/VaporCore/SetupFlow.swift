import Foundation

/// The setup of a profile, screen by screen: the first run of the app,
/// "Add Profile", and the change of the provider of a profile. It has
/// the steps of `vapor init` in the same order, and it writes nothing
/// before Start. This type holds what the user chose and what the CLI
/// answered; the shell runs the commands.
public struct SetupFlow: Equatable, Sendable {
  public enum Purpose: Equatable, Sendable {
    /// No profile exists: Start is `vapor init`, which also registers
    /// the jobs.
    case firstRun
    /// Start is `vapor profiles add`, and the running daemon takes the
    /// profile.
    case addProfile
    /// Start is `vapor profiles set`: the profile gets another provider
    /// and a cloud folder there, and keeps its folder on this device and
    /// its mode.
    case changeProvider(ProfileBeforeChange)

    /// The purpose in the log, without the folders of the profile.
    public var name: String {
      switch self {
      case .firstRun: "firstRun"
      case .addProfile: "addProfile"
      case .changeProvider: "changeProvider"
      }
    }
  }

  /// The screens, each with one decision.
  public enum Screen: Equatable, Sendable {
    /// The name of an added profile, which gives its id.
    case name
    case provider
    /// Only for a provider with an account.
    case signIn
    case localFolder
    case cloudFolder
    case start
  }

  public enum SignIn: Equatable, Sendable {
    case notYet
    case waitsForBrowser
    /// `account` is the address that the cloud gives, `nil` while it is
    /// not known.
    case signedIn(account: String?)
    /// The user did not allow access.
    case refused
    /// The browser gave no answer in time.
    case timedOut
    /// The cloud no longer takes the stored sign-in.
    case needed
    case failed(String)
  }

  /// What the app knows about the folder of one step.
  public enum FolderCheck: Equatable, Sendable {
    case notChecked
    case checking
    /// `problems` are those of this step.
    case checked(CheckedFolder, problems: [FolderProblem])
    case failed(String)
  }

  /// A one-way mode waits for its confirmation after Start.
  public struct OneWay: Equatable, Sendable {
    public var profileId: String
    public var question: OpenQuestion
    /// The user closed the sheet with Cancel: the screen says that the
    /// profile syncs nothing.
    public var declined: Bool

    public init(profileId: String, question: OpenQuestion, declined: Bool = false) {
      self.profileId = profileId
      self.question = question
      self.declined = declined
    }
  }

  public let purpose: Purpose
  public private(set) var screen: Screen
  /// The name of an added profile, as the user types it.
  public var name: String
  /// The id of an added profile, from the check of its name, or of the
  /// profile that changes. `nil` in a first run: the CLI gives the first
  /// profile its id.
  public private(set) var profileId: String?
  /// `nil` until `vapor providers` answers.
  public private(set) var providers: [ProviderChoice]?
  public private(set) var providerId: String?
  public private(set) var signIn: SignIn = .notYet
  public private(set) var localPath: String
  public private(set) var local: FolderCheck = .notChecked
  public private(set) var cloudPath: String = ""
  public private(set) var cloud: FolderCheck = .notChecked
  public private(set) var mode: String = VaporConstants.Defaults.syncMode
  /// Start registers the jobs and the login item with this. A first run
  /// only: an added profile keeps the setting of the install.
  public var startAtLogin = true
  /// The first sync of the new profile runs at full speed.
  public var hasFastFirstSync = true
  /// A command of this screen runs: Continue and Start wait for it.
  public private(set) var isBusy = false
  /// Why the last command of this screen did not work.
  public private(set) var failure: String?
  public private(set) var oneWay: OneWay?
  /// The sign-ins that no profile uses yet.
  private var pending: [PendingSignIn] = []
  /// Goes up with each provider and each sign-in. The cloud answers for
  /// the account that it was asked with, so an answer from another round
  /// is old.
  public private(set) var round = 0

  public init(purpose: Purpose, suggestedLocalFolder: String) {
    self.purpose = purpose
    self.screen = purpose == .addProfile ? .name : .provider
    self.name = ""
    self.localPath = suggestedLocalFolder
    if case .changeProvider(let profile) = purpose {
      self.name = profile.name
      self.profileId = profile.id
      self.mode = profile.mode
      self.localPath = profile.local
      // The folder that the profile syncs already: no screen asks for
      // it, and the check of the pair names it.
      self.local = .checked(CheckedFolder(path: profile.local, state: .exists), problems: [])
    }
  }

  /// The profile whose provider changes. `nil` in any other setup.
  public var before: ProfileBeforeChange? {
    if case .changeProvider(let profile) = purpose {
      return profile
    }
    return nil
  }

  /// The id that the core will most likely give a profile of this name,
  /// for the orb while the user types. The check of the name gives the real
  /// one.
  public var likelyID: String {
    name.lowercased().split { !$0.isLetter && !$0.isNumber }.joined(separator: "-")
  }

  public var provider: ProviderChoice? {
    providers?.first { $0.id == providerId }
  }

  /// The screens of this setup, in order. The sign-in comes only for a
  /// provider with an account.
  public var screens: [Screen] {
    var screens: [Screen] = purpose == .addProfile ? [.name, .provider] : [.provider]
    if provider?.needsSignIn == true {
      screens.append(.signIn)
    }
    return screens + (before == nil ? [.localFolder] : []) + [.cloudFolder, .start]
  }

  public var canGoBack: Bool {
    screens.first != screen && !isBusy && oneWay == nil
  }

  public var canContinue: Bool {
    guard !isBusy, oneWay == nil else {
      return false
    }
    switch screen {
    case .name:
      return !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    case .provider:
      return provider?.isAvailable == true
    case .signIn:
      if case .signedIn = signIn {
        return true
      }
      return false
    case .localFolder:
      return local.isUsable
    case .cloudFolder:
      return local.isUsable && chosenCloud != nil
    case .start:
      return chosenLocal != nil && chosenCloud != nil
    }
  }

  /// The local folder that Start writes: the path as the check gave it.
  public var chosenLocal: String? {
    local.usablePath
  }

  /// The same for the cloud folder, with the letters that the cloud
  /// stores. A profile that exists changes only to a folder that somebody
  /// looked at: the last screen says what happens to it.
  public var chosenCloud: String? {
    if before != nil, case .checked(let folder, _) = cloud, folder.state == .unchecked {
      return nil
    }
    return cloud.usablePath
  }

  /// What the change of the provider does with the cloud folder, in the
  /// order that it happens. Nothing in any other setup, and while no folder
  /// is chosen. `oldFolder` is the cloud folder of the profile in the words
  /// of the screen.
  public func effect(from oldFolder: String) -> [CatalogSentence] {
    guard let before, chosenCloud != nil, case .checked(let folder, _) = cloud,
      let change = FolderChange(.cloud, to: folder, mode: before.mode, oldPath: oldFolder)
    else {
      return []
    }
    let first =
      switch change.found {
      case .keptOut: CatalogSentence("setup_folder_refused")
      case .folder:
        CatalogSentence("profiles_settings_change_asks_format", before.name, change.path)
      case .nothing: CatalogSentence("profiles_settings_change_makes_format", change.path)
      }
    let second =
      change.isOneWay
      ? "profiles_settings_change_mirror_waits"
      : change.found == .folder
        ? "profiles_settings_change_keeps_both" : "profiles_settings_change_deletes_nothing"
    return [
      first, CatalogSentence(second),
      CatalogSentence("profiles_settings_change_old_stays_format", oldFolder),
    ]
  }

  /// What Start writes. `nil` while a folder is not usable.
  public var newProfile: NewProfile? {
    guard let providerId, let chosenLocal, let chosenCloud else {
      return nil
    }
    let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
    return NewProfile(
      id: profileId, name: purpose == .addProfile && !name.isEmpty ? name : nil,
      provider: providerId, local: chosenLocal, cloud: chosenCloud, mode: mode,
      hasFastFirstSync: hasFastFirstSync)
  }

  // MARK: - Moves

  /// The next screen. The shell calls it when the command of the screen,
  /// if it has one, answered.
  public mutating func goOn() {
    guard let index = screens.firstIndex(of: screen), index + 1 < screens.count else {
      return
    }
    screen = screens[index + 1]
    failure = nil
  }

  /// The screen before, with every choice kept.
  public mutating func goBack() {
    guard canGoBack, let index = screens.firstIndex(of: screen), index > 0 else {
      return
    }
    screen = screens[index - 1]
    failure = nil
  }

  /// A screen that a later answer sends the user back to, such as the
  /// sign-in when the cloud does not take it.
  public mutating func show(_ screen: Screen) {
    guard screens.contains(screen) else {
      return
    }
    self.screen = screen
  }

  public mutating func begin() {
    isBusy = true
    failure = nil
  }

  public mutating func fail(_ reason: String) {
    isBusy = false
    failure = reason
  }

  public mutating func end() {
    isBusy = false
  }

  // MARK: - Answers

  /// The check of the name gave the id of the new profile: the provider
  /// is next.
  public mutating func take(profileId: String) {
    if self.profileId != profileId {
      // A sign-in and a folder list are for one id.
      providerId = nil
      signIn = .notYet
    }
    self.profileId = profileId
    isBusy = false
    goOn()
    resumeSignIn()
  }

  /// The providers, and the sign-ins that wait for their profile.
  public mutating func take(providers: [ProviderChoice], pending: [PendingSignIn]) {
    self.providers = providers
    self.pending = pending
    resumeSignIn()
  }

  /// A sign-in that waits for the profile of this setup goes on at the
  /// folders: a setup that ended after the sign-in did not lose it.
  private mutating func resumeSignIn() {
    guard screen == .provider, providerId == nil,
      let id = profileId ?? (purpose == .firstRun ? VaporConstants.Defaults.profileId : nil),
      let waiting = pending.first(where: { $0.profileId == id }),
      let provider = providers?.first(where: { $0.id == waiting.provider && $0.isAvailable })
    else {
      return
    }
    choose(provider: provider.id)
    signIn = .signedIn(account: nil)
    screen = before == nil ? .localFolder : .cloudFolder
  }

  /// The provider that a profile has already is no choice for its change.
  public mutating func choose(provider id: String) {
    guard id != providerId, id != before?.provider,
      let choice = providers?.first(where: { $0.id == id })
    else {
      return
    }
    providerId = id
    round += 1
    signIn = .notYet
    cloudPath = choice.suggestedCloudFolder
    cloud = .notChecked
  }

  public mutating func signInStarts() {
    signIn = .waitsForBrowser
    failure = nil
  }

  public mutating func signInEnded(_ outcome: SignIn) {
    signIn = outcome
    round += 1
    cloud = .notChecked
  }

  /// The account of the sign-in that ended well in `round`.
  public mutating func take(account: String?, round: Int) {
    if case .signedIn = signIn, round == self.round {
      signIn = .signedIn(account: account)
    }
  }

  /// A new local folder: the pair is checked again, with the cloud
  /// folder.
  /// Returns whether the folder needs a check: it is another one, or
  /// it has no answer yet.
  @discardableResult
  public mutating func setLocal(_ path: String) -> Bool {
    guard path != localPath || localNeedsCheck || !local.hasAnswer else {
      return false
    }
    localPath = path
    local = .checking
    cloud = .notChecked
    return true
  }

  @discardableResult
  public mutating func setCloud(_ path: String) -> Bool {
    guard path != cloudPath || !cloud.hasAnswer else {
      return false
    }
    cloudPath = path
    cloud = .checking
    return true
  }

  /// The local step looks at its folder without the mode, so a source
  /// that is missing has no problem there. The user is told to make it,
  /// so the step looks again.
  public var localNeedsCheck: Bool {
    if case .checked(let folder, _) = local, folder.state == .new,
      SetupFolder.local.isSource(of: mode)
    {
      return true
    }
    return local.needsCheck
  }

  /// Another mode makes another pair: the cloud step checks it again.
  public mutating func setMode(_ mode: String) {
    guard mode != self.mode else {
      return
    }
    self.mode = mode
    if cloud != .notChecked {
      cloud = .checking
    }
  }

  /// The answer of a check of the local folder of `path`. One for a
  /// path that the user changed since is old.
  public mutating func take(_ check: Result<ProfileCheck, CheckFailure>, ofLocal path: String) {
    guard path == localPath else {
      return
    }
    local = Self.folderCheck(check, of: .local)
  }

  /// The answer of a check of the pair, with the cloud folder of `path`,
  /// asked in `round`.
  public mutating func take(
    _ check: Result<ProfileCheck, CheckFailure>, ofCloud path: String, local localPath: String,
    mode: String, round: Int
  ) {
    guard path == cloudPath, localPath == local.checkedPath, mode == self.mode,
      round == self.round
    else {
      return
    }
    cloud = Self.folderCheck(check, of: .cloud)
    // A problem of the pair, such as two folders inside each other or a
    // local folder that a one-way mode cannot share, shows on this
    // step, where the cloud folder and the mode change. The local step
    // keeps the answer of its own check, so the way back stays open.
    if case .success(let answer) = check, case .checked(let folder, let problems) = cloud {
      cloud = .checked(folder, problems: problems + answer.problems(of: .local))
    }
  }

  /// Start wrote a profile that waits for its one-way confirmation.
  public mutating func asks(_ oneWay: OneWay) {
    self.oneWay = oneWay
    isBusy = false
  }

  /// The user closed the sheet of the one-way mode with Cancel.
  public mutating func declineOneWay() {
    oneWay?.declined = true
  }

  /// "Enable …" after a Cancel: the warning comes again.
  public mutating func askOneWayAgain() {
    oneWay?.declined = false
  }

  private static func folderCheck(
    _ check: Result<ProfileCheck, CheckFailure>, of folder: SetupFolder
  ) -> FolderCheck {
    switch check {
    case .failure(let failure):
      return .failed(failure.reason)
    case .success(let answer):
      let checked = folder == .local ? answer.local : answer.cloud
      guard let checked else {
        return .failed("")
      }
      return .checked(checked, problems: answer.problems(of: folder))
    }
  }
}

/// Why a command of the setup did not work, in words for the screen.
public struct CheckFailure: Error, Equatable, Sendable {
  public var reason: String

  public init(reason: String) {
    self.reason = reason
  }
}

extension SetupFlow.FolderCheck {
  /// Start can use the folder: the check found no problem. A folder that
  /// macOS has not let the CLI into, or that the cloud gave no answer
  /// about, stays usable: the daemon looks again at the start of sync.
  var isUsable: Bool {
    usablePath != nil
  }

  var usablePath: String? {
    guard case .checked(let folder, let problems) = self, problems.isEmpty,
      folder.state != .notAFolder
    else {
      return nil
    }
    return folder.path
  }

  /// Somebody looked at the folder, or a problem says that the user must
  /// choose another one. A check that failed, and one that nobody could
  /// make, such as with no route to the cloud, are no answer: the same
  /// path is checked again. So is the missing source of a mirror, which
  /// the user can make.
  var hasAnswer: Bool {
    guard case .checked(let folder, let problems) = self else {
      return false
    }
    if problems.contains(where: { $0.code == VaporConstants.FolderProblems.missing }) {
      return false
    }
    return folder.state != .unchecked || !problems.isEmpty
  }

  /// The screen of the folder checks it when it comes, and "Try Again"
  /// does.
  public var needsCheck: Bool {
    !hasAnswer && self != .checking
  }

  /// The path that the last check looked at, also with problems: the
  /// check of the pair sends it.
  public var checkedPath: String? {
    guard case .checked(let folder, _) = self else {
      return nil
    }
    return folder.path
  }
}
