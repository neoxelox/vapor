import Foundation
import VaporCore

/// How a setup ended.
public enum SetupEnd: Equatable, Sendable {
  case cancelled
  /// Start wrote the profile. `profileId` is `nil` when the report of
  /// `vapor init` did not name it.
  case started(profileId: String?)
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
  private var pendingLocalCheck: DispatchWorkItem?
  private var pendingCloudCheck: DispatchWorkItem?
  private let onEnd: (SetupEnd) -> Void
  /// Brings the window back in front of the browser.
  private let comeBack: () -> Void
  /// Whether a command may run now: not while Vapor is removed. A read
  /// that a pause or the end of a sign-in starts asks it; the controls
  /// are off then.
  private let mayRun: () -> Bool
  private var hasEnded = false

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

  /// The id that the commands of a new profile use: the one of an added
  /// profile, or none for the first one.
  private var profileId: String? { flow.profileId }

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

  /// Cancel, and the close button of the window. A sign-in that this
  /// "Add profile" stored goes: no profile comes for it. One of a first
  /// run stays, and the next setup goes on at the folders with it.
  public func cancel() {
    guard !hasEnded else {
      return
    }
    // Start wrote the profile already: it waits for its question.
    if flow.oneWay != nil {
      finishWithQuestion()
      return
    }
    signInCancellation?.cancel()
    pendingLocalCheck?.cancel()
    pendingCloudCheck?.cancel()
    logger.info("The user cancelled the setup", metadata: ["screen": "\(flow.screen)"])
    let starts = flow.screen == .start && flow.isBusy
    // Not while Vapor is removed: a removal that worked removes the
    // sign-in itself, and after one that changed nothing the next "Add
    // profile" with that id goes on at the folders with it.
    if flow.purpose == .addProfile, !starts, case .signedIn = flow.signIn, let profileId,
      mayRun()
    {
      let manager = self.manager
      let logger = self.logger
      writes.async {
        do {
          try manager.signOut(profile: profileId)
        } catch {
          logger.error(
            "The sign-in of a cancelled profile was not removed",
            metadata: ["profile": profileId, "error": String(describing: error)])
        }
      }
    }
    end(.cancelled)
  }

  /// The commands that a screen runs when it comes.
  private func enterScreen() {
    switch flow.screen {
    case .localFolder where flow.local == .notChecked:
      setLocal(flow.localPath)
    case .cloudFolder:
      if flow.cloud == .notChecked {
        setCloud(flow.cloudPath)
      }
      showCloudFolders()
    case .name, .provider, .signIn, .localFolder, .start:
      break
    }
  }

  // MARK: - Name

  /// The CLI gives the id of the new profile from its name, as the
  /// terminal does.
  private func checkName() {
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

  /// Opens the consent page in the browser. A second press ends the
  /// first one, as "Open the browser again".
  public func signIn() {
    guard let provider = flow.providerId else {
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
      DispatchQueue.main.async { self?.signInEnded(result, cancellation) }
    }
  }

  private func signInEnded(_ result: Result<Void, any Error>, _ cancellation: VaporCLICancellation)
  {
    // The end of one that a later press took the place of is no news.
    guard signInCancellation === cancellation, !hasEnded else {
      return
    }
    signInCancellation = nil
    switch result {
    case .success:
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
    let manager = self.manager
    let logger = self.logger
    reads.async { [weak self] in
      let account: String?
      do {
        account = try manager.account(profile: profile)
      } catch {
        logger.warning(
          "The account of the sign-in was not read", metadata: ["error": String(describing: error)])
        account = nil
      }
      DispatchQueue.main.async { self?.flow.take(account: account) }
    }
  }

  // MARK: - Folders

  /// A local folder, typed or chosen. A typed one is checked after a
  /// pause, `delay`, so that each key does not run a command.
  public func setLocal(_ path: String, after delay: TimeInterval = 0) {
    guard flow.setLocal(path) else {
      return
    }
    later(&pendingLocalCheck, delay) { $0.checkLocal(path) }
  }

  private func checkLocal(_ path: String) {
    let request = ProfileCheckRequest(
      id: profileId, provider: flow.providerId, local: path, mode: flow.mode)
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
    guard flow.setCloud(path) else {
      return
    }
    later(&pendingCloudCheck, delay) { $0.checkPair() }
  }

  /// Runs `check` after `delay`, in place of the one that still waits.
  private func later(
    _ pending: inout DispatchWorkItem?, _ delay: TimeInterval,
    _ check: @escaping (SetupModel) -> Void
  ) {
    pending?.cancel()
    pending = nil
    guard delay > 0 else {
      check(self)
      return
    }
    let item = DispatchWorkItem { [weak self] in
      MainActor.assumeIsolated {
        if let self, self.mayRun() {
          check(self)
        }
      }
    }
    pending = item
    DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: item)
  }

  public func setMode(_ mode: String) {
    flow.setMode(mode)
    logger.info("Chose a sync mode", metadata: ["mode": mode])
    checkPair()
  }

  /// The cloud folder is checked with the local folder and the mode: a
  /// pair can have a problem that neither folder has alone.
  private func checkPair() {
    guard flow.cloud == .checking, let local = flow.local.checkedPath else {
      return
    }
    let cloud = flow.cloudPath
    let mode = flow.mode
    let request = ProfileCheckRequest(
      id: profileId, provider: flow.providerId, local: local, cloud: cloud, mode: mode)
    let manager = self.manager
    reads.async { [weak self] in
      let result = Result { try manager.check(request) }
      DispatchQueue.main.async { self?.pairChecked(result, cloud, local, mode) }
    }
  }

  private func pairChecked(
    _ result: Result<ProfileCheck, any Error>, _ cloud: String, _ local: String, _ mode: String
  ) {
    flow.take(checkResult(result, of: .cloud), ofCloud: cloud, local: local, mode: mode)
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
        "Checked a folder of the new profile",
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
    guard let profile = flow.newProfile else {
      return
    }
    flow.begin()
    let manager = self.manager
    switch flow.purpose {
    case .firstRun:
      let startAtLogin = flow.startAtLogin
      logger.info(
        "Starting the first profile",
        metadata: [
          "provider": profile.provider, "mode": profile.mode,
          "startAtLogin": String(startAtLogin),
        ])
      writes.async { [weak self] in
        let result = Result { try manager.initialize(profile, startAtLogin: startAtLogin) }
        DispatchQueue.main.async { self?.initialized(result) }
      }
    case .addProfile:
      logger.info(
        "Adding a profile",
        metadata: ["profile": profile.id ?? "", "provider": profile.provider, "mode": profile.mode])
      writes.async { [weak self] in
        let result = Result { () -> (AddedProfile, OpenQuestion?) in
          let added = try manager.add(profile)
          guard added.oneWayAsks else {
            return (added, nil)
          }
          let question = try? manager.openQuestions().questions.first {
            $0.profileId == added.id && $0.kind == VaporConstants.Decision.oneWayMode
          }
          return (added, question)
        }
        DispatchQueue.main.async { self?.added(result) }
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
    if let signIn,
      [VaporConstants.Init.stateFailed, VaporConstants.Init.stateWaits]
        .contains(signIn.state)
    {
      logger.info(
        "The cloud does not take the stored sign-in; the setup asks for another",
        metadata: ["state": signIn.state])
      flow.end()
      signInAgain()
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
    // step left.
    if service?.state == VaporConstants.Init.stateFailed {
      logger.error(
        "Start wrote the profile, and the service did not start",
        metadata: ["detail": service?.detail ?? ""])
    }
    end(.started(profileId: report.profileId))
  }

  private func added(_ result: Result<(AddedProfile, OpenQuestion?), any Error>) {
    switch result {
    case .success(let (added, question)):
      if let question {
        flow.asks(SetupFlow.OneWay(profileId: added.id, question: question))
      } else {
        end(.started(profileId: added.id))
      }
    case .failure(let error):
      logger.error("The profile was not added", metadata: ["error": String(describing: error)])
      flow.fail(localization.reason(for: error))
    }
  }

  // MARK: - One-way mode

  /// The user closed the alert of the one-way mode with Cancel. The
  /// profile stays, and it syncs nothing.
  public func declineOneWay() {
    flow.declineOneWay()
    logger.info("The user did not enable the one-way mode")
  }

  public func enableOneWay() {
    guard let oneWay = flow.oneWay else {
      return
    }
    flow.begin()
    logger.info("The user enables the one-way mode", metadata: ["profile": oneWay.profileId])
    let manager = self.manager
    writes.async { [weak self] in
      let result = Result {
        try manager.answer(oneWay.question, with: VaporConstants.Decision.enable)
      }
      DispatchQueue.main.async { self?.oneWayEnded(result, oneWay) }
    }
  }

  /// Gives the profile the two-way mode, which needs no confirmation.
  public func useTwoWay() {
    guard let oneWay = flow.oneWay else {
      return
    }
    flow.begin()
    logger.info("The user chose two-way", metadata: ["profile": oneWay.profileId])
    let manager = self.manager
    writes.async { [weak self] in
      let result = Result {
        try manager.setMode(profile: oneWay.profileId, mode: VaporConstants.SyncModes.twoWay)
      }
      DispatchQueue.main.async { self?.oneWayEnded(result, oneWay) }
    }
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
    if case .started(let profileId) = end {
      logger.info("The setup ended with a new profile", metadata: ["profile": profileId ?? ""])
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
