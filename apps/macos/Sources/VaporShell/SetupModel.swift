import Foundation
import VaporCore

/// How a setup ended.
public enum SetupEnd: Equatable, Sendable {
  case cancelled
  /// Start wrote the profile. `profileId` is `nil` when the report of
  /// `vapor init` did not name it.
  case started(profileId: String?)
  /// The profile has another provider now.
  case changedProvider(ProfileChange)
}

/// The setup window: the flow on the screen, and the commands of its
/// screens. Each command runs off the main thread, and its answer goes
/// to the flow, which drops one that a later choice made old.
@MainActor
public final class SetupModel: ObservableObject {
  @Published public private(set) var flow: SetupFlow
  /// The folders of the cloud, for a provider with an account.
  @Published public private(set) var cloudBrowser: CloudBrowserModel?
  let manager: DaemonLifecycleManager
  let localization: VaporLocalizedCatalog
  let logger = StructuredLogger(component: "setup")
  /// Checks and folder lists, side by side: one that waits for the cloud
  /// holds no other one up.
  let reads = DispatchQueue(
    label: "sh.arn.vapor.setup.reads", qos: .userInitiated, attributes: .concurrent)
  /// Start, the answers after it, and the removal of a sign-in, one
  /// after the other.
  let writes = DispatchQueue(label: "sh.arn.vapor.setup.writes", qos: .userInitiated)
  /// The browser sign-in waits for the user for minutes.
  let signIns = DispatchQueue(
    label: "sh.arn.vapor.setup.sign-in", qos: .userInitiated, attributes: .concurrent)
  private var signInCancellation: VaporCLICancellation?
  /// The sign-ins that this setup stored. One that waited before the
  /// setup opened is none of them.
  private var storedSignIns: Set<PendingSignIn> = []
  /// The check of each folder that waits for its pause.
  private var pendingChecks: [SetupFolder: DispatchWorkItem] = [:]
  private let onEnd: (SetupEnd) -> Void
  /// Brings the window back in front of the browser.
  private let comeBack: () -> Void
  /// Whether a command may run now: not while Vapor is removed. A read
  /// that a pause or the end of a sign-in starts asks it; the controls
  /// are off then.
  private let mayRun: () -> Bool
  private var hasEnded = false
  /// After the end, the sign-in that a profile takes. Any other one that
  /// ends later goes, but in a first run.
  private var kept: PendingSignIn?
  /// How long a check that the removal of Vapor holds back waits before
  /// it asks again.
  private static let removalPause: TimeInterval = 1

  init(
    purpose: SetupFlow.Purpose, suggestedName: String = "", manager: DaemonLifecycleManager,
    localization: VaporLocalizedCatalog, comeBack: @escaping () -> Void = {},
    mayRun: @escaping () -> Bool = { true }, onEnd: @escaping (SetupEnd) -> Void
  ) {
    var flow = SetupFlow(
      purpose: purpose,
      suggestedLocalFolder: (VaporConstants.Defaults.localRoot as NSString).expandingTildeInPath)
    flow.name = suggestedName
    self.flow = flow
    self.manager = manager
    self.localization = localization
    self.comeBack = comeBack
    self.mayRun = mayRun
    self.onEnd = onEnd
  }

  public var purpose: SetupFlow.Purpose { flow.purpose }

  /// The id that the commands use: the one of an added profile or of the
  /// profile that changes, or none for the first one.
  private var profileId: String? { flow.profileId }

  /// The sign-in of the choices on the screen, `nil` in a first run.
  private var chosenSignIn: PendingSignIn? {
    guard let profileId, let provider = flow.providerId else {
      return nil
    }
    return PendingSignIn(profileId: profileId, provider: provider)
  }

  // MARK: - The window

  /// Reads what the first screens need: the providers, and a sign-in
  /// that waits for this profile.
  func load() {
    let manager = self.manager
    reads.async { [weak self] in
      let result = Result { (try manager.providers(), try manager.pendingSignIns()) }
      DispatchQueue.main.async { self?.loaded(result) }
    }
  }

  private func loaded(_ result: Result<([ProviderChoice], [PendingSignIn]), any Error>) {
    switch result {
    case .success(let (providers, pending)):
      let screen = flow.screen
      flow.take(providers: providers, pending: pending)
      if flow.screen != screen {
        goOnWithStoredSignIn()
      }
    case .failure(let error):
      logger.error(
        "The providers could not be read", metadata: ["error": String(describing: error)])
      flow.fail(localization.reason(for: error))
    }
  }

  public func setName(_ name: String) {
    flow.name = name
  }

  public func setStartAtLogin(_ isOn: Bool) {
    flow.startAtLogin = isOn
  }

  public func setHasFastFirstSync(_ isOn: Bool) {
    flow.hasFastFirstSync = isOn
  }

  public func choose(provider id: String) {
    flow.choose(provider: id)
    logger.info("Chose a provider", metadata: ["provider": id])
  }

  /// Continue, or Start on the last screen.
  public func goOn() {
    guard flow.canContinue else {
      return
    }
    switch flow.screen {
    case .name:
      checkName()
    case .start:
      start()
    case .provider, .signIn, .localFolder, .cloudFolder:
      flow.goOn()
      enterScreen()
    }
  }

  public func goBack() {
    flow.goBack()
  }

  /// Cancel, and the close button of the window. Each sign-in that this
  /// "Add Profile", or this change of a provider, stored goes: no
  /// profile comes for it. One of a first run stays, and the next setup
  /// goes on at the folders with it, as does one that waited before the
  /// setup opened.
  public func cancel() {
    guard !hasEnded else {
      return
    }
    // Start wrote the profile already: it waits for its question.
    if flow.oneWay != nil {
      finishWithQuestion()
      return
    }
    for check in pendingChecks.values {
      check.cancel()
    }
    logger.info("The user cancelled the setup", metadata: ["screen": "\(flow.screen)"])
    if flow.screen == .start && flow.isBusy {
      // The profile that Start writes takes its sign-in.
      kept = chosenSignIn
    } else if flow.purpose != .firstRun {
      signOut(storedSignIns)
    }
    end(.cancelled)
  }

  /// Removes those of `signIns` that no profile uses, and no other one of
  /// their profiles. A terminal can have given a profile the provider of
  /// one since, and a command that the app stopped waiting for can have
  /// done its work: the CLI says which ones still wait. Not while Vapor is
  /// removed: a removal that worked removes them itself, and after one
  /// that changed nothing the next setup for such a sign-in goes on at the
  /// folders with it.
  private func signOut(_ signIns: Set<PendingSignIn>) {
    guard !signIns.isEmpty, mayRun() else {
      return
    }
    let manager = self.manager
    let logger = self.logger
    writes.async {
      let waiting: Set<PendingSignIn>
      do {
        waiting = Set(try manager.pendingSignIns())
      } catch {
        logger.error(
          "The sign-ins that no profile uses could not be read; they stay",
          metadata: ["error": String(describing: error)])
        return
      }
      for signIn in signIns.intersection(waiting).sorted(by: {
        ($0.profileId, $0.provider) < ($1.profileId, $1.provider)
      }) {
        do {
          try manager.signOut(profile: signIn.profileId, provider: signIn.provider)
        } catch {
          logger.error(
            "A sign-in that no profile uses was not removed",
            metadata: ["profile": signIn.profileId, "error": String(describing: error)])
        }
      }
    }
  }

  /// The commands that a screen runs when it comes.
  private func enterScreen() {
    switch flow.screen {
    case .localFolder:
      checkLocalAgain()
    case .cloudFolder:
      checkCloudAgain()
      showCloudFolders()
    case .name, .provider, .signIn, .start:
      break
    }
  }

  // MARK: - Name

  /// The CLI gives the id of the new profile from its name, as the
  /// terminal does.
  private func checkName() {
    guard mayRun() else {
      return
    }
    flow.begin()
    let request = ProfileCheckRequest(name: flow.name)
    let manager = self.manager
    reads.async { [weak self] in
      let result = Result { try manager.check(request) }
      DispatchQueue.main.async { self?.nameChecked(result) }
    }
  }

  private func nameChecked(_ result: Result<ProfileCheck, any Error>) {
    switch result {
    case .success(let check) where check.id != nil:
      flow.take(profileId: check.id!)
      logger.info("Named the new profile", metadata: ["profile": check.id!])
      // From the name the provider is next, unless a sign-in waits.
      if flow.screen == .localFolder {
        goOnWithStoredSignIn()
      } else {
        enterScreen()
      }
    case .success:
      logger.error("The check of a name gave no id")
      flow.fail(localization.text("failure_reason_unreadable"))
    case .failure(let error):
      logger.error("The name was not checked", metadata: ["error": String(describing: error)])
      flow.fail(localization.reason(for: error))
    }
  }

  /// A sign-in that waits for this profile: the setup goes on at the
  /// folders, and the summary names its account as after a sign-in.
  private func goOnWithStoredSignIn() {
    logger.info(
      "A stored sign-in waits for this profile; the setup goes on at the folders",
      metadata: ["provider": flow.providerId ?? ""])
    readAccount()
    enterScreen()
  }

  // MARK: - Sign-in

  /// Ends the sign-in that waits for the browser, through the process
  /// that it runs: the app goes away.
  func endSignIn() {
    signInCancellation?.cancel()
  }

  /// Opens the consent page in the browser. A second press ends the
  /// first one, as "Open the Browser Again".
  public func signIn() {
    guard let provider = flow.providerId, mayRun() else {
      return
    }
    signInCancellation?.cancel()
    let cancellation = VaporCLICancellation()
    signInCancellation = cancellation
    flow.signInStarts()
    let profile = profileId
    let manager = self.manager
    signIns.async { [weak self] in
      let result = Result {
        try manager.signIn(provider: provider, profile: profile, cancellation: cancellation)
      }
      DispatchQueue.main.async { self?.signInEnded(result, cancellation, profile, provider) }
    }
  }

  private func signInEnded(
    _ result: Result<Void, any Error>, _ cancellation: VaporCLICancellation, _ profile: String?,
    _ provider: String
  ) {
    if case .success = result, let profile {
      // Stored, whatever came since: the end of the setup removes it
      // when no profile takes it.
      let stored = PendingSignIn(profileId: profile, provider: provider)
      storedSignIns.insert(stored)
      if hasEnded, flow.purpose != .firstRun, kept != stored {
        signOut([stored])
      }
    }
    // The end of one that a later press took the place of is no news,
    // and neither is the end of one for a name or a cloud that the
    // user left.
    guard signInCancellation === cancellation, !hasEnded, profile == profileId,
      provider == flow.providerId
    else {
      return
    }
    signInCancellation = nil
    switch result {
    case .success:
      // The folders of the account before are not those of this one.
      cloudBrowser = nil
      flow.signInEnded(.signedIn(account: nil))
      // The user is in the browser, and the next step is here.
      comeBack()
      readAccount()
    case .failure(let error):
      let code = refusalCode(of: error)
      switch code {
      case VaporConstants.SignInRefusal.denied:
        logger.info("The user did not allow access")
        flow.signInEnded(.refused)
      case VaporConstants.SignInRefusal.timedOut:
        logger.warning("The browser gave no answer to the sign-in")
        flow.signInEnded(.timedOut)
      default:
        // Not the whole error: it holds the address of the consent page.
        let reason = localization.reason(for: error)
        logger.error("A sign-in did not finish", metadata: ["code": code ?? "", "reason": reason])
        flow.signInEnded(.failed(reason))
      }
    }
  }

  /// The address of the account, for "Signed in as". With no answer the
  /// screen names the provider.
  private func readAccount() {
    guard mayRun() else {
      return
    }
    let profile = profileId
    let provider = flow.providerId
    let round = flow.round
    let manager = self.manager
    let logger = self.logger
    reads.async { [weak self] in
      let account: String?
      do {
        account = try manager.account(profile: profile, provider: provider).email
      } catch {
        logger.info(
          "The account of the sign-in was not read", metadata: ["error": String(describing: error)])
        account = nil
      }
      DispatchQueue.main.async { self?.flow.take(account: account, round: round) }
    }
  }

  // MARK: - Folders

  /// A local folder, typed or chosen. A typed one is checked after a
  /// pause, `delay`, so that each key does not run a command. A field that
  /// goes writes its text one more time, and that asks for nothing.
  public func setLocal(_ path: String, after delay: TimeInterval = 0) {
    guard delay == 0 || path != flow.localPath, flow.setLocal(path) else {
      return
    }
    later(.local, delay) { $0.checkLocal(path) }
  }

  /// Checks the local folder of the screen, unless it has its answer.
  public func checkLocalAgain() {
    if flow.localNeedsCheck {
      setLocal(flow.localPath)
    }
  }

  /// The same for the cloud folder.
  public func checkCloudAgain() {
    if flow.cloud.needsCheck {
      setCloud(flow.cloudPath)
    }
  }

  /// "Try Again" of the cloud screen: the folder and the list, each when
  /// the cloud gave no answer about it.
  public func askCloudAgain() {
    checkCloudAgain()
    if let cloudBrowser, cloudBrowser.browser.gotNoAnswer {
      cloudBrowser.tryAgain()
    }
  }

  /// The folder alone. A problem that the mode makes is one of the pair,
  /// which the cloud step shows next to the mode.
  private func checkLocal(_ path: String) {
    let request = ProfileCheckRequest(id: profileId, provider: flow.providerId, local: path)
    let manager = self.manager
    reads.async { [weak self] in
      let result = Result { try manager.check(request) }
      DispatchQueue.main.async { self?.localChecked(result, path) }
    }
  }

  private func localChecked(_ result: Result<ProfileCheck, any Error>, _ path: String) {
    flow.take(checkResult(result, of: .local), ofLocal: path)
  }

  public func setCloud(_ path: String, after delay: TimeInterval = 0) {
    guard delay == 0 || path != flow.cloudPath, flow.setCloud(path) else {
      return
    }
    later(.cloud, delay) { $0.checkPair() }
  }

  /// Runs `check` after `delay`, in place of the one that still waits.
  /// While Vapor is removed it runs no check, and asks again after a
  /// pause: a removal that changed nothing leaves no step on
  /// "Checking…", and one that worked ends the app first.
  private func later(
    _ folder: SetupFolder, _ delay: TimeInterval, _ check: @escaping (SetupModel) -> Void
  ) {
    pendingChecks[folder]?.cancel()
    pendingChecks[folder] = nil
    if delay <= 0, mayRun() {
      check(self)
      return
    }
    let item = DispatchWorkItem { [weak self] in
      MainActor.assumeIsolated {
        guard let self, !self.hasEnded else {
          return
        }
        if self.mayRun() {
          check(self)
        } else {
          self.later(folder, Self.removalPause, check)
        }
      }
    }
    pendingChecks[folder] = item
    DispatchQueue.main.asyncAfter(
      deadline: .now() + (delay > 0 ? delay : Self.removalPause), execute: item)
  }

  public func setMode(_ mode: String) {
    flow.setMode(mode)
    logger.info("Chose a sync mode", metadata: ["mode": mode])
    later(.cloud, 0) { $0.checkPair() }
  }

  /// The cloud folder is checked with the local folder and the mode: a
  /// pair can have a problem that neither folder has alone.
  private func checkPair() {
    guard flow.cloud == .checking, let local = flow.local.checkedPath else {
      return
    }
    let cloud = flow.cloudPath
    let mode = flow.mode
    let round = flow.round
    let request = ProfileCheckRequest(
      id: profileId, provider: flow.providerId, local: local, cloud: cloud, mode: mode)
    let manager = self.manager
    reads.async { [weak self] in
      let result = Result { try manager.check(request) }
      DispatchQueue.main.async { self?.pairChecked(result, cloud, local, mode, round) }
    }
  }

  private func pairChecked(
    _ result: Result<ProfileCheck, any Error>, _ cloud: String, _ local: String, _ mode: String,
    _ round: Int
  ) {
    flow.take(
      checkResult(result, of: .cloud), ofCloud: cloud, local: local, mode: mode, round: round)
  }

  /// The answer of a check, with a line in the log for what the screen
  /// shows.
  private func checkResult(
    _ result: Result<ProfileCheck, any Error>, of folder: SetupFolder
  ) -> Result<ProfileCheck, CheckFailure> {
    switch result {
    case .success(let check):
      let checked = folder == .local ? check.local : check.cloud
      logger.info(
        "Checked a folder of the setup",
        metadata: [
          "folder": folder.rawValue, "state": checked?.state.rawValue ?? "",
          "unchecked": checked?.uncheckedBecause?.code ?? "",
          "problems": check.problems.map(\.code).joined(separator: " "),
        ])
      return .success(check)
    case .failure(let error):
      logger.error(
        "A folder was not checked",
        metadata: ["folder": folder.rawValue, "error": String(describing: error)])
      return .failure(CheckFailure(reason: localization.reason(for: error)))
    }
  }

  /// The list of the folders of the cloud, at the level of the chosen
  /// folder. A sign-in or a provider that changed makes another list.
  private func showCloudFolders() {
    guard let provider = flow.provider, !provider.cloudOnDevice else {
      cloudBrowser = nil
      return
    }
    guard mayRun() else {
      return
    }
    if let cloudBrowser, cloudBrowser.provider == provider.id,
      cloudBrowser.profileId == profileId, cloudBrowser.browser.level != .signInNeeded
    {
      return
    }
    let browser = CloudBrowserModel(
      provider: provider.id, profileId: profileId, manager: manager, localization: localization)
    cloudBrowser = browser
    browser.open(CloudFolderBrowser.parent(of: flow.cloudPath))
  }

  /// The sign-in screen again, when the cloud does not take the sign-in
  /// that it has.
  public func signInAgain() {
    flow.signInEnded(.needed)
    flow.show(.signIn)
  }

  // MARK: - Start

  private func start() {
    guard let profile = flow.newProfile, mayRun() else {
      return
    }
    flow.begin()
    let manager = self.manager
    switch flow.purpose {
    case .changeProvider(let before):
      logger.info(
        "Changing the provider of a profile",
        metadata: ["profile": before.id, "from": before.provider, "to": profile.provider])
      // The model stays until the answer, also when the window closes
      // before it: a refusal leaves a sign-in to remove.
      writes.async {
        let result = Result {
          try manager.setProvider(profile.provider, cloud: profile.cloud, profile: before.id)
        }
        DispatchQueue.main.async { self.providerChanged(result) }
      }
    case .firstRun:
      let startAtLogin = flow.startAtLogin
      logger.info(
        "Starting the first profile",
        metadata: [
          "provider": profile.provider, "mode": profile.mode,
          "startAtLogin": String(startAtLogin),
          "hasFastFirstSync": String(profile.hasFastFirstSync),
        ])
      writes.async { [weak self] in
        let result = Result { try manager.initialize(profile, startAtLogin: startAtLogin) }
        DispatchQueue.main.async { self?.initialized(result) }
      }
    case .addProfile:
      logger.info(
        "Adding a profile",
        metadata: [
          "profile": profile.id ?? "", "provider": profile.provider, "mode": profile.mode,
          "hasFastFirstSync": String(profile.hasFastFirstSync),
        ])
      // As above.
      writes.async {
        let result = Result { try manager.add(profile) }
        DispatchQueue.main.async { self.added(result) }
      }
    }
  }

  private func initialized(_ result: Result<InitReport, any Error>) {
    let report: InitReport
    switch result {
    case .success(let answer):
      report = answer
    case .failure(let error):
      logger.error(
        "Start did not write the profile", metadata: ["error": String(describing: error)])
      flow.fail(localization.reason(for: error))
      return
    }
    let profile = report.step(VaporConstants.Init.stepProfile)
    let signIn = report.step(VaporConstants.Init.stepSignIn)
    let service = report.step(VaporConstants.Init.stepService)
    if report.initialized {
      end(.started(profileId: report.profileId))
      return
    }
    // The sign-in step fails when this Mac keeps no sign-in. `init`
    // stops before the profile, and another sign-in would fail the
    // same way.
    if signIn?.state == VaporConstants.Init.stateFailed {
      logger.error(
        "Start found no place to keep the sign-in", metadata: ["detail": signIn?.detail ?? ""])
      flow.fail(signIn?.detail ?? localization.text("failure_reason_unreadable"))
      return
    }
    if profile?.state == VaporConstants.Init.stateWaits, let question = report.question,
      let profileId = report.profileId
    {
      logger.info("The one-way mode of the new profile waits for its confirmation")
      flow.asks(SetupFlow.OneWay(profileId: profileId, question: question))
      return
    }
    if profile == nil || profile?.state == VaporConstants.Init.stateFailed
      || profile?.state == VaporConstants.Init.stateWaits
    {
      logger.error(
        "Start did not write the profile", metadata: ["detail": profile?.detail ?? ""])
      flow.fail(profile?.detail ?? localization.text("failure_reason_unreadable"))
      return
    }
    // The profile is written. The main window says what the service
    // step and the sign-in left.
    if service?.state == VaporConstants.Init.stateFailed {
      logger.error(
        "Start wrote the profile, and the service did not start",
        metadata: ["detail": service?.detail ?? ""])
    }
    if signIn?.state == VaporConstants.Init.stateWaits {
      logger.warning("Start wrote the profile, and the cloud does not take its sign-in")
    }
    end(.started(profileId: report.profileId))
  }

  private func added(_ result: Result<AddedProfile, any Error>) {
    switch result {
    case .success(let added):
      // The sign-ins of the ids that the user left on the way.
      signOut(storedSignIns.filter { $0.profileId != added.id })
      if let question = added.question {
        flow.asks(SetupFlow.OneWay(profileId: added.id, question: question))
      } else {
        end(.started(profileId: added.id))
      }
    case .failure(let error):
      logger.error("The profile was not added", metadata: ["error": String(describing: error)])
      if hasEnded {
        signOut(storedSignIns)
      } else {
        flow.fail(localization.reason(for: error))
      }
    }
  }

  /// A refusal leaves the profile with the provider that it had, and the
  /// reason on the last screen.
  private func providerChanged(_ result: Result<ProfileChange, any Error>) {
    switch result {
    case .success(let change):
      end(.changedProvider(change))
    case .failure(let error):
      logger.error(
        "The provider of the profile was not changed",
        metadata: ["error": String(describing: error)])
      if hasEnded {
        signOut(storedSignIns)
      } else if refusalCode(of: error) == VaporConstants.CloudLook.signInRequired {
        // Something took the sign-in away since: another one comes first.
        flow.end()
        signInAgain()
      } else {
        flow.fail(localization.reason(for: error))
      }
    }
  }

  // MARK: - One-way mode

  /// The user closed the sheet of the one-way mode with Cancel. The
  /// profile stays, and it syncs nothing.
  public func declineOneWay() {
    flow.declineOneWay()
    logger.info("The user did not enable the one-way mode")
  }

  /// "Enable …" after a Cancel shows the warning again: it is the one
  /// safeguard of a mirror.
  public func askOneWayAgain() {
    flow.askOneWayAgain()
    logger.info("The user asks for the warning of the one-way mode again")
  }

  public func enableOneWay() {
    guard let oneWay = flow.oneWay, mayAnswer() else {
      return
    }
    flow.begin()
    logger.info("The user enables the one-way mode", metadata: ["profile": oneWay.profileId])
    let manager = self.manager
    writes.async { [weak self] in
      let result = Result {
        try manager.answer(oneWay.question, with: VaporConstants.Decision.enable)
      }
      // The daemon looked into the folder while the user read, and asks
      // something else now, mostly under another number. An answer to the
      // old words never counts.
      var now: OpenQuestion?
      if case .failure(let error as AnswerRefused) = result,
        [
          VaporConstants.Decision.refusalVersionsChanged,
          VaporConstants.Decision.refusalQuestionClosed,
        ].contains(error.code)
      {
        now = try? manager.openQuestions().questions.first {
          $0.profileId == oneWay.profileId && $0.kind == VaporConstants.Decision.oneWayMode
        }
      }
      DispatchQueue.main.async { [now] in
        if let now {
          self?.flow.asks(SetupFlow.OneWay(profileId: oneWay.profileId, question: now))
        } else {
          self?.oneWayEnded(result, oneWay)
        }
      }
    }
  }

  /// Gives the profile the two-way mode, which needs no confirmation.
  public func useTwoWay() {
    guard let oneWay = flow.oneWay, mayAnswer() else {
      return
    }
    flow.begin()
    logger.info("The user chose two-way", metadata: ["profile": oneWay.profileId])
    let manager = self.manager
    writes.async { [weak self] in
      let result = Result {
        _ = try manager.setMode(VaporConstants.SyncModes.twoWay, profile: oneWay.profileId)
      }
      DispatchQueue.main.async { self?.oneWayEnded(result, oneWay) }
    }
  }

  /// No answer while Vapor is removed: the sheet closes as after a
  /// Cancel, and "Enable …" asks again.
  private func mayAnswer() -> Bool {
    guard mayRun() else {
      flow.declineOneWay()
      return false
    }
    return true
  }

  /// Done: the profile waits for its question in the main window.
  public func finishWithQuestion() {
    guard let oneWay = flow.oneWay else {
      return
    }
    end(.started(profileId: oneWay.profileId))
  }

  private func oneWayEnded(_ result: Result<Void, any Error>, _ oneWay: SetupFlow.OneWay) {
    switch result {
    case .success:
      end(.started(profileId: oneWay.profileId))
    case .failure(let error):
      logger.error(
        "The answer about the one-way mode was not taken",
        metadata: ["error": String(describing: error)])
      flow.declineOneWay()
      flow.fail(localization.reason(for: error))
    }
  }

  // MARK: -

  private func end(_ end: SetupEnd) {
    guard !hasEnded else {
      return
    }
    hasEnded = true
    // No sign-in waits past the end of the setup.
    signInCancellation?.cancel()
    switch end {
    case .cancelled:
      break
    case .started(let profileId):
      kept = chosenSignIn
      logger.info("The setup ended with a new profile", metadata: ["profile": profileId ?? ""])
    case .changedProvider:
      kept = chosenSignIn
    }
    onEnd(end)
  }

  private func refusalCode(of error: any Error) -> String? {
    guard case .refused(_, let code, _) = error as? VaporCLIServiceError else {
      return nil
    }
    return code
  }
}
