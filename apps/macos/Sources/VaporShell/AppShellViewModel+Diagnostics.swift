import Foundation
import VaporCore

/// One answer of the CLI that a pane holds: the last one that came, of
/// which profile, and why the read after it did not work.
struct PaneAnswer<Value: Equatable>: Equatable {
  var value: Value?
  /// The profile that the answer is of, for a read of one profile.
  var profileId: String?
  var failure: String?
  var isReading = false
}

/// What waits for ignore rules that Vapor cannot read. The app walks the
/// local folder again when it changes.
struct RuleWaits: Equatable {
  /// How many folders wait, as the status counted them last.
  var folders: UInt64 = 0
  /// The reason of each item that waits: one file can be repaired while
  /// another one breaks.
  var reasons: Set<String> = []
}

/// What the pages Help and Ignored hold. It lives as long as the app, so a
/// pane that comes back shows what it had, and nothing writes it
/// anywhere.
struct DiagnosticsPane: Equatable {
  var isOnScreen = false
  /// The page that shows, `nil` for one that reads everything.
  var page: SettingsPage?
  /// The last answer of the daemon, which the app reads anyway.
  var status: DaemonStatusSnapshot?
  var work = PaneAnswer<WorkList>()
  var cannotSync = PaneAnswer<CannotSyncList>()
  var ignored = PaneAnswer<IgnoredList>()
  /// The count of the status when the list of ignored paths was read.
  var ignoredCountAtRead: UInt64?
  /// What the daemon said then about ignore rules that it cannot read.
  var ruleWaitsAtRead = RuleWaits()
  /// The user opened the pane, and its ignored paths are not walked
  /// since.
  var ignoredWalkIsDue = false
}

/// The pages Help and Ignored: the pace and the limits, the files that cannot
/// sync, the work that waits, and what does not sync, of the selected
/// profile.
///
/// A read is one `vapor` process, and none runs while the pane is not on
/// the screen. The work and the files that cannot sync are read when the
/// pane comes on the screen and with each read of the daemon. The ignored
/// paths are a walk of the whole local folder, so they are read again
/// only when the user opens the pane, for another profile, a new count
/// of the daemon, a wait for ignore rules that begins or ends, or
/// Refresh, and one walk at a time. A window that was covered and shows
/// again starts no walk.
extension AppShellViewModel {
  /// One stage group of the work list.
  public enum WorkFilter: String, CaseIterable, Sendable {
    case all
    case moving
    case waiting
    case retrying

    func takes(_ stage: String) -> Bool {
      switch (self, VaporConstants.Work.Stage(rawValue: stage)) {
      case (.all, _):
        true
      case (.moving, .planning), (.moving, .hashing), (.moving, .uploading),
        (.moving, .downloading):
        true
      case (.waiting, .queued), (.waiting, .waitingToHash), (.waiting, .waitingToUpload),
        (.waiting, .waitingToDownload):
        true
      case (.retrying, .retrying):
        true
      default:
        false
      }
    }
  }

  /// The pace of the selected profile, and the limits of every profile.
  public struct PaceContent: Equatable {
    /// `nil` for a profile that does not run.
    public var throttle: Throttle?
    /// `nil` until the daemon has measured once.
    public var resources: ResourceUse?
    public var queued: UInt64
    public var failed: UInt64
    public var openQuestions: UInt64
    public var filesStillWritten: UInt64
  }

  public enum CannotSyncContent: Equatable {
    case reading
    case unreadable(reason: String)
    /// No single file is held back.
    case none
    /// What waits until Vapor can read its ignore rules, then the files
    /// that Vapor tries again, then the ones that it stopped trying. The
    /// count is of all of them, `nil` when it is not known.
    case files(
      held: [CannotSyncFile], waiting: [CannotSyncFile], stopped: [CannotSyncFile],
      count: UInt64?, isCut: Bool, unread: [String])
  }

  /// Why it is not true of the whole selected profile that it syncs.
  public enum ProfileHold: Equatable {
    /// Nobody knows: the daemon does not answer, it did not read the
    /// ignore files yet, or it is of an older build.
    case unknown
    /// The daemon names a problem. A part of the sync can go on, as with a
    /// full disk.
    case problem(reason: String)
    /// The cloud gives no answer for now. What it still takes goes on.
    case cloudIsAway(reason: String)
    /// Nothing moves now: a pause, a start, a device under pressure, or a
    /// profile that is switched off.
    case doesNotSync(reason: String?)
  }

  public enum WorkContent: Equatable {
    /// The work is a question to the daemon, and the daemon does not
    /// answer.
    case noAnswer
    case reading
    case unreadable(reason: String)
    case items([WorkItem], isCut: Bool, droppedEvents: UInt64, suppressedEchoes: UInt64)
  }

  /// A path that does not sync, under the local folder of the profile.
  public struct IgnoredRow: Equatable, Identifiable {
    public var id: String { path }
    public var path: String
    /// The path under the local folder.
    public var shownPath: String
    public var isFolder: Bool
    /// `nil` for a folder on another disk.
    public var rule: String?
  }

  /// A folder whose ignore rules Vapor cannot read, so nothing in it
  /// syncs.
  public struct UnreadRulesRow: Equatable, Identifiable {
    public var id: String { path }
    /// The ignore file, or the folder when it could not be listed.
    public var path: String
    public var isUnlisted: Bool
    /// The two paths under the local folder. The local folder itself is
    /// a whole path.
    public var shownPath: String
    public var shownFolder: String
    /// What stopped the read.
    public var error: String
  }

  public enum IgnoredContent: Equatable {
    case reading
    case unreadable(reason: String)
    case paths(
      [IgnoredRow], unread: [UnreadRulesRow], isCut: Bool, daemonAnswered: Bool,
      notListed: UInt64)
  }

  nonisolated static let diagnosticsQueue = DispatchQueue(
    label: "sh.arn.vapor.diagnostics", qos: .userInitiated)
  /// The walks of the ignored paths, one at a time and apart from the
  /// reads above, because a walk can take long.
  nonisolated static let ignoredQueue = DispatchQueue(
    label: "sh.arn.vapor.ignored", qos: .userInitiated)

  // MARK: - What the pane shows

  var selectedStatusRow: ProfileStatusSnapshot? {
    selectedProfile.flatMap { profile in
      diagnostics.status?.profiles.first { $0.id == profile.id }
    }
  }

  /// `nil` when the daemon does not answer.
  public var paceContent: PaceContent? {
    guard let status = diagnostics.status else {
      return nil
    }
    let row = selectedStatusRow
    return PaceContent(
      throttle: row?.throttle, resources: status.resources, queued: row?.queued ?? 0,
      failed: row?.failed ?? 0, openQuestions: row?.decisions ?? 0,
      filesStillWritten: row?.filesStillWritten ?? 0)
  }

  public var cannotSyncContent: CannotSyncContent {
    let answer = diagnostics.cannotSync
    guard answer.profileId == selectedProfile?.id else {
      return .reading
    }
    // A read that failed wins over the list of an older one.
    if let failure = answer.failure {
      return .unreadable(reason: failure)
    }
    guard let list = answer.value else {
      return .reading
    }
    if list.files.isEmpty, list.unread.isEmpty, list.blocked + list.failed == 0 {
      return .none
    }
    let held = list.files.filter(\.waitsForItsRules)
    // A list that is cut can leave out the folder that waits.
    let isCounted = held.isEmpty && !hasUnreadRules
    return .files(
      held: held, waiting: list.files.filter { !$0.hasFailed && !$0.waitsForItsRules },
      stopped: list.files.filter(\.hasFailed),
      count: isCounted ? list.blocked + list.failed : nil, isCut: list.isTruncated,
      unread: list.unread)
  }

  /// What holds the whole selected profile, next to the files that cannot
  /// sync. `nil` for a profile that syncs.
  public var profileHold: ProfileHold? {
    guard let status = diagnostics.status else {
      return .unknown
    }
    guard let row = selectedStatusRow else {
      // The status says why a profile that is on does not run, unless what
      // it says is of another profile.
      let isOfAnother = status.profiles.contains { $0.runState == status.runState }
      return .doesNotSync(
        reason: selectedProfile?.isEnabled == true && !isOfAnother ? status.runReason : nil)
    }
    switch row.runState {
    case VaporConstants.RunState.error:
      return .problem(
        reason: row.runReason ?? localized(SyncSurfaceState.error.detailLocalizationKey))
    case VaporConstants.RunState.running where row.cloudIsUnreachable == true:
      return .cloudIsAway(reason: row.runReason ?? "")
    case VaporConstants.RunState.running
    where row.throttle?.state == VaporConstants.ThrottleState.suspended:
      return .doesNotSync(reason: row.throttle?.reason)
    case VaporConstants.RunState.running:
      return row.cloudIsUnreachable == nil || row.unreadRules == nil ? .unknown : nil
    default:
      return .doesNotSync(reason: row.runReason)
    }
  }

  /// The work of the selected profile. A file that cannot sync is in its
  /// own list, so it is not here.
  public var workContent: WorkContent {
    guard diagnostics.status != nil else {
      return .noAnswer
    }
    let answer = diagnostics.work
    if let failure = answer.failure {
      return .unreadable(reason: failure)
    }
    guard let list = answer.value, let profile = selectedProfile else {
      return .reading
    }
    let cannotSync = Set(
      diagnostics.cannotSync.profileId == profile.id
        ? (diagnostics.cannotSync.value?.files ?? []).map(\.id) : [])
    return .items(
      list.items.filter { $0.profileId == profile.id && !cannotSync.contains($0.id) },
      isCut: list.isTruncated, droppedEvents: list.droppedEvents,
      suppressedEchoes: list.suppressedEchoes)
  }

  /// The items of a stage group whose path holds `search`.
  public static func work(
    _ items: [WorkItem], in filter: WorkFilter, matching search: String
  ) -> [WorkItem] {
    let search = search.trimmingCharacters(in: .whitespaces)
    return items.filter {
      filter.takes($0.stage) && (search.isEmpty || $0.path.localizedCaseInsensitiveContains(search))
    }
  }

  /// How many entries the last whole-scope scan left out; `nil` before
  /// the first scan.
  public var ignoredCount: UInt64? {
    selectedStatusRow?.ignoredPaths
  }

  /// Whether Vapor cannot read some ignore rules of the selected profile:
  /// the daemon knows it, and when it does not say it, the last walk does.
  var hasUnreadRules: Bool {
    if let folders = selectedStatusRow?.unreadRules {
      return folders > 0
    }
    return diagnostics.ignored.profileId == selectedProfile?.id
      && diagnostics.ignored.value?.unreadRules.isEmpty == false
  }

  public var ignoredContent: IgnoredContent {
    let answer = diagnostics.ignored
    guard answer.profileId == selectedProfile?.id else {
      return .reading
    }
    if let failure = answer.failure {
      return .unreadable(reason: failure)
    }
    guard let list = answer.value else {
      return .reading
    }
    let root = selectedProfile?.localRoot
    return .paths(
      list.paths.map {
        IgnoredRow(
          path: $0.path, shownPath: Self.shown($0.path, under: root), isFolder: $0.isFolder,
          rule: $0.rule)
      },
      unread: list.unreadRules.map {
        let folder = $0.isFolder ? $0.path : ($0.path as NSString).deletingLastPathComponent
        return UnreadRulesRow(
          path: $0.path, isUnlisted: $0.isFolder, shownPath: Self.shown($0.path, under: root),
          shownFolder: Self.shown(folder, under: root), error: $0.error)
      },
      isCut: list.isTruncated, daemonAnswered: list.daemonAnswered,
      notListed: list.otherVolumeFoldersNotListed)
  }

  /// A path under the local folder without the folder, and any other
  /// path whole.
  public nonisolated static func shown(_ path: String, under root: String?) -> String {
    guard let root, !root.isEmpty else {
      return path
    }
    let folder = root.hasSuffix("/") ? root : root + "/"
    return path.hasPrefix(folder) ? String(path.dropFirst(folder.count)) : path
  }

  /// A path of this device, which the Finder can show.
  public func isOnThisDevice(_ path: String) -> Bool {
    guard let root = selectedProfile?.localRoot, !root.isEmpty else {
      return false
    }
    return path.hasPrefix(root.hasSuffix("/") ? root : root + "/")
  }

  // MARK: - Reads

  /// A pane whose window is covered or minimized, or that is closed, is
  /// not on the screen: it keeps its answers, and the walk that runs for
  /// it ends.
  ///
  /// `page` is the one that shows: Help lists the work, and Ignored walks
  /// the folder.
  public func setDiagnosticsOnScreen(_ isOnScreen: Bool, page: SettingsPage? = nil) {
    let isAnotherPage = page != diagnostics.page
    // The page that goes can say so after the next one came.
    guard isOnScreen ? !diagnostics.isOnScreen || isAnotherPage : !isAnotherPage,
      isOnScreen || diagnostics.isOnScreen
    else {
      return
    }
    diagnostics.page = page
    diagnostics.isOnScreen = isOnScreen
    if isOnScreen {
      readDiagnostics()
    } else {
      // The list that the pane holds can be older than what the walk was
      // for, so the pane that comes back starts it again.
      if diagnostics.ignored.isReading {
        diagnostics.ignoredWalkIsDue = true
      }
      endIgnoredWalk()
    }
  }

  /// The user opened the pane, from the sidebar or with a window that
  /// opens on it: the ignored paths are walked again, so that a change
  /// of the rules shows with no Refresh.
  public func diagnosticsOpened() {
    diagnostics.ignoredWalkIsDue = true
    readIgnored(again: false)
  }

  /// A read of the daemon that failed has no answer of it, so the pane
  /// asks it for no work until a read answers.
  func readDiagnosticsAfterFailedReading() {
    diagnostics.status = nil
    readDiagnostics()
  }

  /// With each read of the daemon, and with the last one of several.
  func readDiagnostics(after reading: DaemonReading) {
    diagnostics.status = reading.status
    if !reading.isFollowedUp {
      readDiagnostics()
    }
  }

  /// Reads what the selected profile needs: at once for the work and
  /// the files that cannot sync, and for the ignored paths only when the
  /// answer that the pane holds is not of this profile or of this count.
  public func readDiagnostics() {
    guard diagnostics.isOnScreen, selectedProfile != nil else {
      return
    }
    if diagnostics.page != .ignored {
      readWork()
    }
    readCannotSync()
    readIgnored(again: false)
  }

  /// A walk over the ignored paths runs.
  public var readsIgnored: Bool { diagnostics.ignored.isReading }

  /// The Refresh of the ignored paths.
  public func readIgnoredAgain() {
    readIgnored(again: true)
  }

  /// Try Again Now: each file of the profile that waits for its next try
  /// is tried at once, and its folders are scanned.
  public func tryAgainNow() {
    guard let profile = selectedProfile, mayUseTheRuntimeDirectory else {
      return
    }
    syncNow(profile: profile.id)
  }

  private func readWork() {
    // With no answer of the daemon the read would fail; the next read of
    // the daemon that answers starts it.
    guard diagnostics.status != nil, !diagnostics.work.isReading, mayUseTheRuntimeDirectory
    else {
      return
    }
    diagnostics.work.isReading = true
    let manager = daemonLifecycleManager
    Self.diagnosticsQueue.async { [weak self] in
      let result = Result { try manager.workList() }
      DispatchQueue.main.async { self?.showWork(result) }
    }
  }

  private func showWork(_ result: Result<WorkList, any Error>) {
    diagnostics.work.isReading = false
    guard diagnostics.isOnScreen else {
      return
    }
    switch result {
    case .success(let list):
      diagnostics.work.value = list
      diagnostics.work.failure = nil
    case .failure(let error):
      let reason = localization.reason(for: error)
      let metadata = ["error": String(describing: error)]
      switch Self.logLevel(
        ofFailedWorkRead: reason, before: diagnostics.work.failure,
        daemonAnswers: diagnostics.status != nil)
      {
      case .info:
        logger.info("The work list was not read: the daemon does not answer", metadata: metadata)
      case .warning:
        logger.warning("The work list could not be read", metadata: metadata)
      default:
        break
      }
      diagnostics.work.failure = reason
    }
  }

  /// The level of the log line for a read of the work that failed, `nil`
  /// for none. A daemon that went away during the read is in the state
  /// of sync, and the user has nothing to do here. A read that fails
  /// while the daemon answers is a fault, logged once for each cause.
  nonisolated static func logLevel(
    ofFailedWorkRead reason: String, before: String?, daemonAnswers: Bool
  ) -> VaporLogLevel? {
    guard daemonAnswers else {
      return .info
    }
    return reason == before ? nil : .warning
  }

  private func readCannotSync() {
    guard let profile = selectedProfile?.id, !diagnostics.cannotSync.isReading,
      mayUseTheRuntimeDirectory
    else {
      return
    }
    // The status counts the files of a profile that runs, so a count of
    // none needs no process. A profile that does not run, which has no
    // pace of its own, counts none whatever its database holds.
    if let row = selectedStatusRow, row.throttle != nil, row.blocked + row.failed == 0 {
      diagnostics.cannotSync = PaneAnswer(value: CannotSyncList(), profileId: profile)
      return
    }
    diagnostics.cannotSync.isReading = true
    let manager = daemonLifecycleManager
    Self.diagnosticsQueue.async { [weak self] in
      let result = Result { try manager.filesThatCannotSync(profile: profile) }
      DispatchQueue.main.async { self?.showCannotSync(result, of: profile) }
    }
  }

  private func showCannotSync(_ result: Result<CannotSyncList, any Error>, of profile: String) {
    diagnostics.cannotSync.isReading = false
    guard diagnostics.isOnScreen else {
      return
    }
    switch result {
    case .success(let list):
      diagnostics.cannotSync = PaneAnswer(value: list, profileId: profile)
    case .failure(let error):
      let reason = localization.reason(for: error)
      let held = diagnostics.cannotSync
      if held.profileId != profile || held.failure != reason {
        logger.warning(
          "The files that cannot sync could not be read",
          metadata: ["profile_id": profile, "error": String(describing: error)])
      }
      diagnostics.cannotSync = PaneAnswer(
        value: held.profileId == profile ? held.value : nil, profileId: profile,
        failure: reason)
    }
    // The profile changed while the read ran.
    if selectedProfile?.id != profile {
      readCannotSync()
    }
    // A wait for ignore rules that began or ended is in this answer.
    readIgnored(again: false)
  }

  /// What waits now for ignore rules of the selected profile. The top of
  /// the local folder is in the number of the status only: the whole
  /// profile waits for it, and no item does. While the daemon does not
  /// give the number, the last one stays.
  private var ruleWaits: RuleWaits {
    let profile = selectedProfile?.id
    let answer = diagnostics.cannotSync
    let files = answer.profileId == profile ? answer.value?.files ?? [] : []
    let last =
      diagnostics.ignored.profileId == profile ? diagnostics.ruleWaitsAtRead.folders : 0
    return RuleWaits(
      folders: selectedStatusRow?.unreadRules ?? last,
      reasons: Set(files.filter(\.waitsForItsRules).map(\.reason)))
  }

  private func readIgnored(again: Bool) {
    guard diagnostics.isOnScreen, diagnostics.page != .help, let profile = selectedProfile?.id,
      mayUseTheRuntimeDirectory
    else {
      return
    }
    // The files that cannot sync say what waits for its rules. Their
    // answer calls this again, so one change starts one walk.
    guard again || !diagnostics.cannotSync.isReading else {
      return
    }
    let count = ignoredCount
    let held = diagnostics.ignored
    let waits = ruleWaits
    // A walk that failed is not tried again at each read of the daemon:
    // the next one waits for Refresh, another profile, a new count, or
    // a wait for ignore rules that begins or ends. A daemon that does
    // not answer gives neither, which is nothing new.
    let isCurrent =
      held.profileId == profile && (count == nil || diagnostics.ignoredCountAtRead == count)
      && diagnostics.ruleWaitsAtRead == waits
      && (held.value != nil || held.isReading || held.failure != nil)
    // An open of the pane while a walk of this profile runs starts no
    // second one.
    let isOpened =
      diagnostics.ignoredWalkIsDue && !(held.profileId == profile && held.isReading)
    diagnostics.ignoredWalkIsDue = false
    guard again || isOpened || !isCurrent else {
      return
    }
    // One walk at a time: a new read ends the one before it.
    endIgnoredWalk()
    let walk = VaporCLICancellation()
    ignoredWalk = walk
    diagnostics.ignored.isReading = true
    diagnostics.ignored.failure = nil
    // A list from before a change of the waits says what is false now.
    if held.profileId != profile || diagnostics.ruleWaitsAtRead != waits {
      diagnostics.ignored.value = nil
    }
    diagnostics.ignored.profileId = profile
    diagnostics.ignoredCountAtRead = count
    diagnostics.ruleWaitsAtRead = waits
    let manager = daemonLifecycleManager
    Self.ignoredQueue.async { [weak self] in
      guard !walk.isCancelled else {
        return
      }
      let result = Result { try manager.ignoredPaths(profile: profile, cancellation: walk) }
      DispatchQueue.main.async { self?.showIgnored(result, of: walk) }
    }
  }

  private func showIgnored(_ result: Result<IgnoredList, any Error>, of walk: VaporCLICancellation)
  {
    // A walk that a later one ended says nothing.
    guard ignoredWalk === walk, !walk.isCancelled else {
      return
    }
    ignoredWalk = nil
    diagnostics.ignored.isReading = false
    switch result {
    case .success(let list):
      diagnostics.ignored.value = list
      diagnostics.ignored.failure = nil
    case .failure(let error):
      let reason = localization.reason(for: error)
      logger.warning(
        "The ignored paths could not be read",
        metadata: [
          "profile_id": diagnostics.ignored.profileId ?? "", "error": String(describing: error),
        ])
      diagnostics.ignored.failure = reason
    }
  }

  /// Ends the walk that runs. The pane keeps the list that it had, and
  /// the next read starts another walk.
  private func endIgnoredWalk() {
    guard let walk = ignoredWalk else {
      return
    }
    ignoredWalk = nil
    walk.cancel()
    diagnostics.ignored.isReading = false
    // A walk that ended has no count of its own.
    if diagnostics.ignored.value == nil {
      diagnostics.ignored.profileId = nil
    }
    diagnostics.ignoredCountAtRead = nil
  }
}
