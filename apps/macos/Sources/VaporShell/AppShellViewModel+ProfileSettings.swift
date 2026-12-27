import Foundation
import VaporCore

/// The profiles in Settings: the name, the switch, the account, the
/// folders, the mode, and the removal of each one.
///
/// The providers are read once while Settings is on the screen, and the
/// account of a profile once, when its page shows first and again after a
/// sign-in, a sign-out, or a change of its provider. The removals that
/// are not over are read when Settings comes on the screen and with each
/// look at the daemon while one is open, because the end of a removal does
/// not change `vapor.json`.
///
/// A read, the end of one, a read of the daemon, and a field that loses
/// its focus start the CLI from here. None does while an uninstall runs
/// (`mayUseTheRuntimeDirectory`).
extension AppShellViewModel {
  /// The changes of the profiles, one after the other.
  static let profilesQueue = DispatchQueue(label: "sh.arn.vapor.profiles", qos: .userInitiated)
  /// A look into a cloud can take a minute, so the accounts of two
  /// profiles are read side by side.
  static let accountsQueue = DispatchQueue(
    label: "sh.arn.vapor.accounts", qos: .userInitiated, attributes: .concurrent)

  /// The profiles that Settings lists, in their order in `vapor.json`.
  public var settingsProfiles: [SyncProfile] {
    profileSelection.profiles ?? []
  }

  /// The profile whose page is open or was open last, or the first one.
  /// `nil` while Settings shows the last removal.
  public var settingsProfile: SyncProfile? {
    let profiles = settingsProfiles
    if let selected = profiles.first(where: { $0.id == profilesPane.selectedID }) {
      return selected
    }
    return profilesPane.removed == nil ? profiles.first : nil
  }

  /// Settings shows the file as it is now, and not as the last read of
  /// the daemon found it. While an uninstall runs, it shows what the app
  /// read last.
  public func settingsAppeared() {
    settingsListAppeared()
    profilesPane.isOnScreen = true
    readRemovals()
    readProviders()
  }

  /// The list of the profiles is on the screen. It comes with a read of the
  /// daemon, so a file that changed since the last one starts another: a
  /// profile that a terminal added shows at once.
  public func settingsListAppeared() {
    guard mayUseTheRuntimeDirectory, configurationStore.hasChangedSinceTheLastRead else {
      return
    }
    // The end of an issue starts a read of its own.
    if !readChangedConfiguration() {
      refresh()
    }
  }

  /// The way back from a page of Settings. A second click can come while the
  /// page slides away, and it finds nothing to leave.
  public func leaveSettingsPage() {
    _ = settingsPath.popLast()
  }

  /// Settings is gone from the screen: what it read is old the next time.
  /// The confirmations and the mirror counts come from the daemon, and
  /// stay.
  public func settingsDisappeared() {
    var pane = ProfilesPane()
    pane.confirmations = profilesPane.confirmations
    pane.returnedConfirmations = profilesPane.returnedConfirmations
    pane.mirrors = profilesPane.mirrors
    profilesPane = pane
    clearProfileFailure()
  }

  public func selectSettingsProfile(_ id: SyncProfile.ID?) {
    profilesPane.selectedID = id
    profilesPane.removed = nil
    clearProfileFailure()
    readAccountOfSettingsProfile()
  }

  // MARK: The account

  /// What Settings says about the account of `profile`.
  public func account(of profile: SyncProfile) -> ProfilesPane.Account {
    guard let providers = profilesPane.providers else {
      return profilesPane.providersFailure.map { .failed(reason: $0) } ?? .reading
    }
    if providers.first(where: { $0.id == profile.providerKind })?.cloudOnDevice == true {
      return .none
    }
    return profilesPane.accounts[profile.id] ?? .reading
  }

  private func readProviders() {
    guard mayUseTheRuntimeDirectory else {
      return
    }
    guard profilesPane.providers == nil else {
      readAccountOfSettingsProfile()
      return
    }
    let manager = daemonLifecycleManager
    Self.accountsQueue.async { [weak self] in
      let result = Result { try manager.providers() }
      DispatchQueue.main.async {
        guard let self, self.profilesPane.isOnScreen else {
          return
        }
        switch result {
        case .success(let providers):
          self.profilesPane.providers = providers
          self.profilesPane.providersFailure = nil
          self.readAccountOfSettingsProfile()
        case .failure(let error):
          self.log("The providers could not be read", error)
          self.profilesPane.providersFailure = self.localization.reason(for: error)
        }
      }
    }
  }

  /// Reads the account of the profile whose page is open, when nothing
  /// read it yet. Each look at the daemon asks, because the list of the
  /// profiles can come after the providers.
  private func readAccountOfSettingsProfile() {
    guard mayUseTheRuntimeDirectory, profilesPane.isOnScreen, let profile = settingsProfile,
      profile.id == profilesPane.selectedID, profilesPane.providers != nil,
      account(of: profile) == .reading,
      profilesPane.accounts[profile.id] == nil
    else {
      return
    }
    let id = profile.id
    let read = UUID()
    profilesPane.accounts[id] = .reading
    profilesPane.accountProviders[id] = profile.providerKind
    profilesPane.accountReads[id] = read
    let manager = daemonLifecycleManager
    Self.accountsQueue.async { [weak self] in
      let result = Result { try manager.account(profile: id) }
      DispatchQueue.main.async { self?.show(result, asAccountOf: id, read: read) }
    }
  }

  private func show(
    _ result: Result<String?, any Error>, asAccountOf profile: String, read: UUID
  ) {
    // The window closed, or a sign-in or a sign-out made the read old.
    guard profilesPane.accountReads[profile] == read else {
      return
    }
    profilesPane.accountReads[profile] = nil
    switch result {
    case .success(let email):
      profilesPane.accounts[profile] = .signedIn(email: email)
    case .failure(VaporCLIServiceError.refused(_, VaporConstants.Profile.accountSignInRequired?, _)):
      profilesPane.accounts[profile] = .signedOut
    case .failure(let error):
      log("The account of a profile could not be read", error, metadata: ["profile": profile])
      let reason = localization.reason(for: error)
      profilesPane.accounts[profile] =
        Self.isAboutTheCloud(error) ? .unreached(reason: reason) : .failed(reason: reason)
    }
  }

  /// The CLI asks the cloud with the sign-in that it read, so with these
  /// codes there is one, and a sign-out needs no cloud.
  private static func isAboutTheCloud(_ error: any Error) -> Bool {
    switch error {
    case VaporCLIServiceError.refused(_, VaporConstants.Profile.accountUnreachable?, _),
      VaporCLIServiceError.refused(_, VaporConstants.Profile.accountRateLimited?, _),
      VaporCLIServiceError.refused(_, VaporConstants.Profile.accountNoAnswer?, _):
      return true
    default:
      return false
    }
  }

  /// A sign-in or a sign-out changed the account: the page reads it again
  /// when it shows the profile.
  func accountChanged(of profile: String) {
    profilesPane.forgetAccount(of: profile)
    readAccountOfSettingsProfile()
  }

  public func askSignOut(of profile: SyncProfile) {
    switch account(of: profile) {
    case .signedIn(let email):
      profilesPane.question = .signOut(profile, email: email)
    case .unreached:
      profilesPane.question = .signOut(profile, email: nil)
    case .reading, .none, .signedOut, .failed:
      break
    }
  }

  /// The name of a mode as a label, a choice, or a value. A sentence of the
  /// daemon names the mode as `vapor.json` does.
  public func modeName(_ mode: String) -> String {
    text(
      of: mode, "profiles_settings_mode_two_way", "profiles_settings_mode_pull_only",
      "profiles_settings_mode_push_only") ?? mode
  }

  /// The name of a one-way mode in the title of a button.
  public func modeTitle(_ mode: String) -> String {
    text(of: mode, nil, "mode_title_pull_only", "mode_title_push_only") ?? modeName(mode)
  }

  /// One sentence about a mode.
  public func modeDetail(_ mode: String, providerKind: String?) -> String {
    text(
      of: mode, "setup_mode_two_way_detail", "setup_mode_pull_only_detail",
      "setup_mode_push_only_detail", forKind: providerKind) ?? ""
  }

  /// The name and the sentence in one, on the last page of the setup.
  public func modeSummary(_ mode: String, providerKind: String?) -> String {
    text(
      of: mode, "setup_start_two_way", "setup_start_pull_only", "setup_start_push_only",
      forKind: providerKind) ?? ""
  }

  /// What a new profile does with its two folders from now on.
  public func modePromise(_ mode: String, providerKind: String?) -> String {
    text(
      of: mode, "setup_add_two_way_message", "setup_add_pull_only_message",
      "setup_add_push_only_message", forKind: providerKind) ?? ""
  }

  private func text(
    of mode: String, _ twoWay: String?, _ pullOnly: String, _ pushOnly: String,
    forKind kind: String? = nil
  ) -> String? {
    let key: String? =
      switch mode {
      case VaporConstants.SyncModes.twoWay: twoWay
      case VaporConstants.SyncModes.pullOnly: pullOnly
      case VaporConstants.SyncModes.pushOnly: pushOnly
      default: nil
      }
    return key.map { localized($0, forKind: kind) }
  }

  // MARK: The changes

  /// The name goes as the user typed it. An empty one, or the name the
  /// profile has, sends nothing.
  public func rename(_ profile: SyncProfile, to name: String) {
    guard !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, name != profile.name
    else {
      return
    }
    change(profile, .renameProfile) { try $0.rename(profile: profile.id, to: name) }
  }

  public func setEnabled(_ enabled: Bool, of profile: SyncProfile) {
    guard profile.isEnabled != enabled else {
      return
    }
    change(profile, .switchProfile) { try $0.setEnabled(enabled, profile: profile.id) }
  }

  /// To a one-way mode the profile waits for a confirmation, which the
  /// tab asks at once. To `two-way` nothing is asked: it loses nothing.
  public func setMode(_ mode: String, of profile: SyncProfile) {
    guard profile.syncMode != mode else {
      return
    }
    change(profile, .changeMode) { try $0.setMode(mode, profile: profile.id) }
  }

  /// The confirmation that the user cancelled, asked again.
  public func askModeConfirmation(of profile: SyncProfile) {
    if let question = profilesPane.confirmations[profile.id] {
      profilesPane.question = .mode(question, mode: profile.syncMode)
    }
  }

  /// `asksAtOnce`: a one-way confirmation that the change opens is asked
  /// in a sheet at once. After another folder, the question about the
  /// folder in Decisions comes first, and its answer ends a confirmation
  /// given before it.
  private func change(
    _ profile: SyncProfile, _ action: ShellAction, asksAtOnce: Bool = true,
    _ operation: @escaping @Sendable (DaemonLifecycleManager) throws -> ProfileChange
  ) {
    guard mayUseTheRuntimeDirectory else {
      return
    }
    let id = profile.id
    profilesPane.begin(id)
    perform(
      action, profile: id, on: Self.profilesQueue,
      settledAfter: { change in
        Self.shows(change)
      },
      operation,
      completion: { [weak self] result in
        guard let self else {
          return
        }
        self.profilesPane.end(id)
        guard case .success(let change) = result else {
          return
        }
        self.takeConfirmation(of: change)
        if asksAtOnce, let question = change.question {
          self.profilesPane.question = .mode(question, mode: change.profile.syncMode)
        }
      }
    )
  }

  /// The confirmation that a change returned waits in the page until the
  /// daemon lists it. A profile that is in `two-way` waits for none.
  func takeConfirmation(of change: ProfileChange) {
    let id = change.profile.id
    if let question = change.question {
      profilesPane.confirmations[id] = question
      profilesPane.returnedConfirmations[id] = question
    } else if !VaporConstants.SyncModes.isOneWay(change.profile.syncMode) {
      profilesPane.confirmations[id] = nil
      profilesPane.returnedConfirmations[id] = nil
    }
  }

  /// The daemon shows `change`, with the confirmation that it opened.
  nonisolated static func shows(_ change: ProfileChange) -> DaemonHealthMonitor.Settled {
    guard change.question != nil else {
      return { reading, _ in reading.isSettled }
    }
    return listsConfirmation(of: change.profile.id)
  }

  /// The daemon lists the confirmation of `profile`, or the profile has
  /// left the one-way modes. The reads until then are those of any
  /// change that the daemon does not show yet, with their bound.
  nonisolated private static func listsConfirmation(
    of profile: String
  ) -> DaemonHealthMonitor.Settled {
    { reading, _ in
      let listed =
        reading.questions?.questions.contains {
          $0.profileId == profile && $0.kind == VaporConstants.Decision.oneWayMode
        } == true
      let leftOneWay =
        reading.profiles?.first { $0.id == profile }
        .map { !VaporConstants.SyncModes.isOneWay($0.syncMode) } == true
      return reading.isSettled && reading.status != nil && (listed || leftOneWay)
    }
  }

  // MARK: The folders

  /// The check of the CLI looks at the new path first, so that the question
  /// says what the daemon does with it. The check gets the pair that the
  /// profile would have, because `profiles set` refuses a pair with a
  /// problem. A cloud that is not on this device is asked only for its
  /// own new folder: no rule compares the folders of two such clouds.
  /// The path that the folder has already sends nothing.
  public func askFolderChange(_ folder: SetupFolder, of profile: SyncProfile, to path: String) {
    let current = folder == .local ? profile.localRoot : profile.cloudRoot
    guard mayUseTheRuntimeDirectory, path != current else {
      return
    }
    let cloudOnDevice = profilesPane.provider(profile.providerKind)?.cloudOnDevice ?? false
    let request = ProfileCheckRequest(
      id: profile.id, provider: profile.providerKind,
      local: folder == .local ? path : profile.localRoot,
      cloud: folder == .cloud ? path : cloudOnDevice ? profile.cloudRoot : nil,
      mode: profile.syncMode)
    let id = profile.id
    profilesPane.begin(id)
    state.actionFailure = nil
    let manager = daemonLifecycleManager
    Self.accountsQueue.async { [weak self] in
      let result = Result { try manager.check(request) }
      DispatchQueue.main.async {
        self?.folderChecked(result, folder, of: profile, from: current, to: path)
      }
    }
  }

  private func folderChecked(
    _ result: Result<ProfileCheck, any Error>, _ folder: SetupFolder, of profile: SyncProfile,
    from oldPath: String?, to path: String
  ) {
    profilesPane.end(profile.id)
    // An answer that comes after the user went on would take the place
    // of another question, or open on a page that the user left.
    guard profilesPane.isOnScreen, profilesPane.question == nil else {
      logger.info(
        "A check of another folder ended after the tab went on",
        metadata: ["profile": profile.id, "folder": folder.rawValue])
      return
    }
    let check: ProfileCheck
    switch result {
    case .success(let answer):
      check = answer
    case .failure(let error):
      report(error, of: .changeFolder, profile: profile.id)
      return
    }
    let checked = folder == .local ? check.local : check.cloud
    logger.info(
      "Checked another folder for a profile",
      metadata: [
        "profile": profile.id, "folder": folder.rawValue,
        "state": checked?.state.rawValue ?? "",
        "unchecked": checked?.uncheckedBecause?.code ?? "",
        "problems": check.problems.map(\.code).joined(separator: " "),
      ])
    if let problem = check.problems.first {
      profilesPane.question = .folderStopped(
        path: checked?.path ?? path, reason: reason(of: problem, for: check), looked: true)
    } else if let checked,
      let change = FolderChange(
        folder, to: checked, mode: profile.syncMode,
        oldPath: oldPath ?? localized("profiles_settings_folder_not_set"))
    {
      profilesPane.question = .folder(change, profile: profile)
    } else {
      let reason = checked?.uncheckedBecause?.message ?? checked?.path ?? ""
      profilesPane.question = .folderStopped(
        path: checked?.path ?? path, reason: reason, looked: false)
    }
  }

  private func setFolder(_ folder: FolderChange, of profile: SyncProfile) {
    change(profile, .changeFolder, asksAtOnce: false) {
      try $0.setFolder(folder.folder, to: folder.path, profile: profile.id)
    }
  }

  // MARK: The questions of the page

  /// The user chose the destructive answer of what the page asked.
  public func confirmProfileQuestion() {
    guard let question = profilesPane.question else {
      return
    }
    profilesPane.question = nil
    switch question {
    case .mode(let confirmation, _):
      confirm(confirmation)
    case .signOut(let profile, _):
      signOut(profile.id)
    case .remove(let profile):
      remove(profile.id)
    case .folder(let folder, let profile):
      setFolder(folder, of: profile)
    case .folderStopped:
      break
    }
  }

  /// Cancel leaves the profile as it is. One that waits for its
  /// confirmation keeps waiting, and the page offers both ways out.
  public func cancelProfileQuestion() {
    profilesPane.question = nil
  }

  private func confirm(_ question: OpenQuestion) {
    guard mayUseTheRuntimeDirectory else {
      return
    }
    let id = question.profileId
    profilesPane.begin(id)
    perform(.changeMode, profile: id, on: Self.answerQueue) {
      try $0.answer(question, with: VaporConstants.Decision.enable)
    } completion: { [weak self] result in
      self?.profilesPane.end(id)
      if case .success = result {
        self?.profilesPane.confirmations[id] = nil
        self?.profilesPane.returnedConfirmations[id] = nil
      }
    }
  }

  private func signOut(_ profile: String) {
    guard mayUseTheRuntimeDirectory else {
      return
    }
    profilesPane.begin(profile)
    perform(.signOut, profile: profile, on: Self.profilesQueue) {
      try $0.signOut(profile: profile)
    } completion: { [weak self] _ in
      self?.profilesPane.end(profile)
      self?.accountChanged(of: profile)
    }
  }

  // MARK: The removal

  public func askRemoval(of profile: SyncProfile) {
    profilesPane.question = .remove(profile)
  }

  /// A removal that is not over is tried again with the same command.
  public func retryRemoval(_ removal: OpenRemoval) {
    guard !removal.isIDTaken else {
      return
    }
    remove(removal.id)
  }

  private func remove(_ profile: String) {
    guard mayUseTheRuntimeDirectory else {
      return
    }
    profilesPane.begin(profile)
    perform(.removeProfile, profile: profile, on: Self.profilesQueue) {
      try $0.removeProfile(profile)
    } completion: { [weak self] result in
      guard let self else {
        return
      }
      self.profilesPane.end(profile)
      switch result {
      case .success(let removed):
        self.profilesPane.removed = removed
        self.profilesPane.selectedID = nil
      case .failure(VaporCLIServiceError.refused(_, VaporConstants.Profile.refusedUnknown?, _)):
        // It is gone already: the list says so after the next read.
        self.clearFailure(of: .removeProfile)
      case .failure:
        break
      }
      self.readRemovals()
    }
  }

  /// Where the files of a removed profile stay. A folder that nobody
  /// knows any more is left out.
  public func whereFilesStay(after removed: RemovedProfile) -> String {
    switch (removed.localRoot.map(Self.name(of:)), removed.cloudRoot.map(Self.name(of:))) {
    case (let local?, let cloud?):
      localized("profiles_settings_removed_files_format", local, cloud)
    case (let folder?, nil), (nil, let folder?):
      localized("profiles_settings_removed_files_one_format", folder)
    case (nil, nil):
      localized("profiles_settings_removed_files_unknown")
    }
  }

  func readRemovals() {
    guard profilesPane.isOnScreen, mayUseTheRuntimeDirectory else {
      return
    }
    let manager = daemonLifecycleManager
    Self.profilesQueue.async { [weak self] in
      let result = Result { try manager.profileRemovals() }
      DispatchQueue.main.async {
        guard let self, self.profilesPane.isOnScreen else {
          return
        }
        switch result {
        case .success(let removals):
          self.profilesPane.removals = removals
        case .failure(let error):
          self.log("The removals of profiles could not be read", error)
        }
      }
    }
  }

  // MARK: What a look at the daemon says

  func applyProfileSettings(of reading: DaemonReading) {
    if let status = reading.status {
      profilesPane.mirrors = Dictionary(
        status.profiles.map { ($0.id, $0.mirror) }, uniquingKeysWith: { first, _ in first })
    }
    // With no answer of the daemon, its questions are not known: the
    // confirmations stay as they are.
    if reading.status != nil, let questions = reading.questions {
      // A confirmation is for the mode that the profile has. The daemon
      // withdraws the question of a mode that the profile left a moment
      // after `vapor.json` changed, and a read in between still lists it.
      let oneWay = Set(
        settingsProfiles.filter { VaporConstants.SyncModes.isOneWay($0.syncMode) }.map(\.id))
      let listed = questions.questions.filter {
        $0.kind == VaporConstants.Decision.oneWayMode && oneWay.contains($0.profileId)
      }
      var confirmations = Dictionary(
        listed.map { ($0.profileId, $0) }, uniquingKeysWith: { first, _ in first })
      // The confirmation that a change returned stays until the daemon
      // lists it, the profile leaves the one-way modes, or the reads
      // after the change end.
      for (id, question) in profilesPane.returnedConfirmations {
        if confirmations[id] == nil, oneWay.contains(id), reading.isFollowedUp {
          confirmations[id] = question
        } else {
          profilesPane.returnedConfirmations[id] = nil
        }
      }
      profilesPane.confirmations = confirmations
    }
    if !profilesPane.removals.isEmpty, !reading.isFollowedUp {
      readRemovals()
    }
    // A command changed the provider: its account is another one, also
    // when the profile gets the provider before back later.
    for profile in settingsProfiles
    where profilesPane.accountProviders[profile.id].map({ $0 != profile.providerKind }) == true {
      profilesPane.forgetAccount(of: profile.id)
    }
    readAccountOfSettingsProfile()
  }

  private func clearProfileFailure() {
    for action in [
      ShellAction.renameProfile, .switchProfile, .changeMode, .changeFolder, .signOut,
      .removeProfile,
    ] {
      clearFailure(of: action)
    }
  }
}
