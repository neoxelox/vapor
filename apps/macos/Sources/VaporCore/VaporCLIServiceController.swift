import Foundation

/// Captured result of one `vapor` CLI invocation.
public struct VaporCLIResult: Equatable, Sendable {
  public var exitCode: Int32
  public var standardOutput: String
  public var standardError: String

  public init(exitCode: Int32, standardOutput: String, standardError: String) {
    self.exitCode = exitCode
    self.standardOutput = standardOutput
    self.standardError = standardError
  }
}

/// Seam for spawning the bundled `vapor` CLI. Tests substitute a fake
/// that returns canned JSON; production uses `ProcessVaporCLIRunner`.
public protocol VaporCLIRunning {
  /// Blocks its thread until the command ends, so a caller runs it on a
  /// dispatch queue and never in a task of Swift concurrency.
  func run(arguments: [String]) throws -> VaporCLIResult
  /// The same, with `input` on the standard input of the command, for a
  /// command that reads its request there (`--stdin`), and with a bound
  /// of its own: a change of the trash or an answer can copy a large
  /// file, and the browser sign-in waits on a person who can end it.
  func run(
    arguments: [String], input: Data?, timeoutSeconds: Int, cancellation: VaporCLICancellation
  ) throws -> VaporCLIResult
}

public enum VaporCLIServiceError: Error, Equatable {
  case cliExecutableMissing(path: String)
  case commandFailed(arguments: [String], exitCode: Int32, standardError: String)
  case malformedResponse(arguments: [String], detail: String)
  /// The command ran and said no, with its reason. `code` is the code
  /// of a refusal of the CLI; an answer of the daemon and a file that
  /// cannot be read have none.
  case refused(arguments: [String], code: String?, reason: String)
  case timedOut(arguments: [String], seconds: Int)
}

/// Spawns the bundled `vapor` binary as a subprocess. The app's
/// environment (including any `VAPOR_DIR` / `VAPOR_ENV` overrides) is
/// inherited, so the CLI resolves the same runtime directory the app
/// uses.
public struct ProcessVaporCLIRunner: VaporCLIRunning {
  private let cliExecutableURL: URL
  private let fileManager: FileManager

  public init(cliExecutableURL: URL, fileManager: FileManager = .default) {
    self.cliExecutableURL = cliExecutableURL
    self.fileManager = fileManager
  }

  /// Upper bound on a single CLI invocation. Lifecycle commands round-trip
  /// through `launchctl` and can take a second or two; this only fires when
  /// the child is genuinely wedged (a stalled launchctl, lock contention),
  /// so it must never permanently freeze the lifecycle queue.
  static let timeoutSeconds = 30

  public func run(arguments: [String]) throws -> VaporCLIResult {
    try run(
      arguments: arguments, input: nil, timeoutSeconds: Self.timeoutSeconds,
      cancellation: VaporCLICancellation())
  }

  public func run(
    arguments: [String], input: Data?, timeoutSeconds: Int, cancellation: VaporCLICancellation
  ) throws -> VaporCLIResult {
    guard fileManager.isExecutableFile(atPath: cliExecutableURL.path) else {
      throw VaporCLIServiceError.cliExecutableMissing(path: cliExecutableURL.path)
    }

    let process = Process()
    process.executableURL = cliExecutableURL
    process.arguments = arguments

    let outputPipe = Pipe()
    let errorPipe = Pipe()
    process.standardOutput = outputPipe
    process.standardError = errorPipe
    let inputPipe = input.map { _ in Pipe() }
    if let inputPipe {
      process.standardInput = inputPipe
    }

    // Drain both pipes concurrently, BEFORE waiting: a child that writes
    // more than the ~64KB pipe buffer (a Rust panic backtrace, verbose
    // stderr) would otherwise block in write() while we block in
    // waitUntilExit(): a permanent deadlock that freezes every serialized
    // lifecycle operation.
    let outputBox = DataBox()
    let errorBox = DataBox()
    let drains = DispatchGroup()
    // A serial queue for each stream: it gets a thread of its own also
    // while every thread of the Swift pool is blocked. A concurrent queue
    // gets none then, and commands that run on that pool would wait
    // for each other without end.
    func onItsOwnThread(_ stream: String, _ work: @escaping @Sendable () -> Void) {
      DispatchQueue(label: "sh.arn.vapor.cli-\(stream)").async(group: drains, execute: work)
    }
    let outputHandle = outputPipe.fileHandleForReading
    let errorHandle = errorPipe.fileHandleForReading
    onItsOwnThread("output") { outputBox.data = outputHandle.readDataToEndOfFile() }
    onItsOwnThread("error") { errorBox.data = errorHandle.readDataToEndOfFile() }

    let exited = DispatchSemaphore(value: 0)
    process.terminationHandler = { _ in exited.signal() }
    do {
      try process.run()
    } catch {
      // The child never started, so nothing will close the write ends;
      // close them here so the drains finish now rather than whenever
      // the pipes happen to deinit.
      try? outputPipe.fileHandleForWriting.close()
      try? errorPipe.fileHandleForWriting.close()
      drains.wait()
      throw error
    }
    if let input, let inputPipe {
      // Written on a worker, as the outputs are read: a child that
      // reads its input slowly, or not at all, cannot block this thread
      // past the bound. A child that ends before it reads all of it
      // closes the pipe, and the write then fails instead of raising
      // SIGPIPE in the app; the exit code of the child says what
      // happened.
      let inputHandle = inputPipe.fileHandleForWriting
      _ = fcntl(inputHandle.fileDescriptor, F_SETNOSIGPIPE, 1)
      onItsOwnThread("input") {
        try? inputHandle.write(contentsOf: input)
        try? inputHandle.close()
      }
    }
    cancellation.onCancel { process.terminate() }

    // Bounded wait; kill a wedged CLI so a hung invocation cannot hang the
    // lifecycle queue (and, transitively, Quit Vapor) forever.
    let timedOut = exited.wait(timeout: .now() + .seconds(timeoutSeconds)) == .timedOut
    if timedOut {
      process.terminate()
      exited.wait()
    }
    // The drains complete once the child exits (or is terminated) and its
    // pipe write ends close; the write of the input ends with the read
    // end of the child.
    drains.wait()

    if timedOut {
      throw VaporCLIServiceError.timedOut(arguments: arguments, seconds: timeoutSeconds)
    }
    // A command that did its work before the cancellation reached it
    // keeps its result.
    if cancellation.isCancelled, process.terminationStatus != 0 {
      throw CancellationError()
    }

    return VaporCLIResult(
      exitCode: process.terminationStatus,
      standardOutput: String(data: outputBox.data, encoding: .utf8) ?? "",
      standardError: String(data: errorBox.data, encoding: .utf8) ?? ""
    )
  }
}

/// Mutable box so the concurrent pipe-drain closures can hand their result
/// back. Each box is written by exactly one closure and read only after
/// `DispatchGroup.wait()`, so no additional synchronization is needed.
private final class DataBox: @unchecked Sendable {
  var data = Data()
}

/// Default `LaunchAgentControlling` implementation: every
/// operation shells out to `vapor service … --json` and decodes the
/// stable JSON contract rendered by `core/cli/src/commands/service.rs`.
/// The Rust lifecycle core owns the LaunchAgent plist, launchctl
/// interaction, autolaunch persistence, and crash-loop policy; this
/// class only translates outcomes into Swift values.
public final class VaporCLIServiceController: LaunchAgentControlling {
  let runner: any VaporCLIRunning
  let logger: StructuredLogger

  public init(
    runner: any VaporCLIRunning,
    logger: StructuredLogger = StructuredLogger(component: "vapor-cli-service")
  ) {
    self.runner = runner
    self.logger = logger
  }

  public convenience init(
    cliExecutableURL: URL,
    logger: StructuredLogger = StructuredLogger(component: "vapor-cli-service")
  ) {
    self.init(runner: ProcessVaporCLIRunner(cliExecutableURL: cliExecutableURL), logger: logger)
  }

  public func bootstrap() throws -> DaemonLifecycleActionResult {
    try actionCommand("bootstrap")
  }

  public func installAndEnable() throws -> DaemonLifecycleActionResult {
    try actionCommand("install")
  }

  public func disableAndUninstall() throws -> DaemonLifecycleActionResult {
    try actionCommand("uninstall")
  }

  public func stopDaemon() throws {
    _ = try actionCommand("stop")
  }

  public func status() throws -> ServiceStatusSnapshot {
    // `status` reads; `check` restarts, and that is the supervisor
    // job's to run. Two callers of `check` could count one exit twice.
    let arguments = ["service", "status", "--json"]
    let data = try runExpectingSuccess(arguments: arguments)
    let response: StatusResponse = try decode(data: data, arguments: arguments)
    return ServiceStatusSnapshot(
      health: try health(of: response, arguments: arguments),
      // With no word on whether the jobs agree, `autoLaunch` can be what
      // the CLI assumes for a key that it cannot read.
      autoLaunchEnabled: response.autoLaunchAgrees == nil ? nil : response.autoLaunch,
      messages: response.messages.map { MessageNames(state: $0.state, progress: $0.progress) }
    )
  }

  private func health(
    of response: StatusResponse, arguments: [String]
  ) throws -> ServiceHealthOutcome {
    switch response.health {
    case VaporConstants.ServiceHealth.running:
      return .running
    // A service manager that the CLI does not reach holds no job of
    // this install.
    case VaporConstants.ServiceHealth.notInstalled, VaporConstants.ServiceHealth.notReached:
      return .notInstalled
    // Quit stops the daemon on purpose, in a pause too. The pause is
    // what keeps the next start from working, so it comes first.
    case VaporConstants.ServiceHealth.stoppedExpected:
      return response.crashLoop.paused ? .crashLoopPaused : .stoppedExpected
    case VaporConstants.ServiceHealth.restartDeferred:
      return .restartDeferred(response.remainingSeconds ?? 0)
    case VaporConstants.ServiceHealth.crashLoopPaused:
      return .crashLoopPaused
    default:
      throw VaporCLIServiceError.malformedResponse(
        arguments: arguments,
        detail: "unknown health value \"\(response.health)\""
      )
    }
  }

  public func restartDaemon() throws -> DaemonLifecycleActionResult {
    try actionCommand("restart")
  }

  public func daemonStatus() throws -> DaemonStatusSnapshot {
    let arguments = ["status", "--json"]
    let data = try runExpectingSuccess(arguments: arguments)
    let response: DaemonStatusResponse = try decode(data: data, arguments: arguments)
    let runReason = response.run.reason ?? ""
    return DaemonStatusSnapshot(
      runState: response.run.state,
      throttleState: response.throttle.state,
      throttleReason: response.throttle.reason ?? "",
      provider: response.provider,
      queued: response.queued ?? 0,
      failed: response.failed ?? 0,
      restartRequired: response.restartRequired,
      decisions: response.decisions ?? 0,
      runReason: runReason.isEmpty ? nil : runReason,
      reconcileState: response.reconcile?.state ?? "",
      reconcileDetail: response.reconcile?.detail ?? "",
      signInRequired: response.signInRequired,
      profiles: response.profileSnapshots,
      otherVolumeFolders: response.otherVolumeFolders,
      filesStillWritten: (response.waitingForWriter?.local ?? 0)
        + (response.waitingForWriter?.cloud ?? 0),
      resources: response.resources?.use
    )
  }

  public func profiles() throws -> [SyncProfile] {
    let arguments = ["profiles", "list", "--json"]
    let data = try runExpectingSuccess(arguments: arguments)
    let response: ProfilesListResponse = try decode(data: data, arguments: arguments)
    // No profile and a reason for it is a file that names none because
    // it cannot be read, which is not an install with no profile.
    guard !response.profiles.isEmpty || response.problems.isEmpty else {
      throw VaporCLIServiceError.refused(
        arguments: arguments, code: nil, reason: response.problems.joined(separator: "; "))
    }
    return response.profiles.map(\.syncProfile)
  }

  public func profileRemovals() throws -> [OpenRemoval] {
    let arguments = ["profiles", "list", "--json"]
    let data = try runExpectingSuccess(arguments: arguments)
    let response: ProfilesListResponse = try decode(data: data, arguments: arguments)
    let listed = Set(response.profiles.map(\.id))
    return response.removals.map {
      OpenRemoval(
        id: $0.id, name: $0.name,
        waitsFor: RemovalWait(code: $0.waitsFor.code, message: $0.waitsFor.message),
        isIDTaken: listed.contains($0.id))
    }
  }

  public func webPage(ofProfile profile: String) throws -> URL {
    let arguments = ["profiles", "link", profile, "--json"]
    let data = try runExpectingSuccess(arguments: arguments)
    let response: LinkResponse = try decode(data: data, arguments: arguments)
    guard let page = URL(string: response.link), page.scheme == "https" else {
      throw VaporCLIServiceError.malformedResponse(
        arguments: arguments, detail: "the link is no web page")
    }
    return page
  }

  public func rename(profile: String, to name: String) throws -> ProfileChange {
    try changeProfile(["rename", profile, "--stdin"], input: ["name": name])
  }

  public func setEnabled(_ enabled: Bool, profile: String) throws -> ProfileChange {
    try changeProfile([enabled ? "enable" : "disable", profile], input: nil)
  }

  public func setMode(_ mode: String, profile: String) throws -> ProfileChange {
    try changeProfile(["set", profile, "--stdin"], input: ["mode": mode])
  }

  public func setFolder(_ folder: SetupFolder, to path: String, profile: String) throws
    -> ProfileChange
  {
    try changeProfile(["set", profile, "--stdin"], input: [folder.rawValue: path])
  }

  public func setProvider(_ provider: String, cloud: String, profile: String) throws
    -> ProfileChange
  {
    try changeProfile(
      ["set", profile, "--stdin"], input: ["provider": provider, "cloud": cloud])
  }

  /// Runs `vapor profiles <command> --json`, with `input` as the JSON
  /// object on its standard input: each text that the user typed or
  /// chose goes there, so it reaches `vapor.json` with its own letters.
  private func changeProfile(
    _ command: [String], input: [String: String]?
  ) throws -> ProfileChange {
    let arguments = ["profiles"] + command + ["--json"]
    logRun(arguments)
    let result = try runner.run(
      arguments: arguments, input: try input.map { try JSONEncoder().encode($0) },
      timeoutSeconds: ProcessVaporCLIRunner.timeoutSeconds, cancellation: VaporCLICancellation())
    let response: ProfileChangeResponse = try decode(
      data: output(of: result, arguments: arguments), arguments: arguments)
    return ProfileChange(
      profile: response.profile.syncProfile, changed: response.changed,
      question: response.question?.openQuestion)
  }

  public func signOut(profile: String, provider: String?) throws -> Bool {
    let arguments =
      ["auth", "logout", "--profile", profile] + Self.providerOption(provider) + ["--json"]
    let data = try runExpectingSuccess(arguments: arguments)
    let response: SignedOutResponse = try decode(data: data, arguments: arguments)
    return response.removed
  }

  public func removeProfile(_ profile: String) throws -> RemovedProfile {
    let arguments = ["profiles", "remove", profile, "--yes", "--json"]
    let data = try runExpectingSuccess(arguments: arguments)
    let response: RemoveResponse = try decode(data: data, arguments: arguments)
    return RemovedProfile(
      id: response.removed, name: response.name, localRoot: response.localRoot,
      cloudRoot: response.cloudRoot,
      waitsFor: response.waitsFor.map { RemovalWait(code: $0.code, message: $0.message) },
      trash: response.trash.map { RemovedTrashFolder(location: $0.location, path: $0.path) },
      unreadTrash: response.unreadTrash.map {
        UnreadTrash(
          place: TrashPlace(profileId: $0.profileId, location: $0.location), path: $0.path,
          reason: $0.reason)
      })
  }

  /// How much longer than the CLI waits for the consent the app waits
  /// for the CLI. A consent of the last second still has its code
  /// exchanged with the provider and its sign-in stored, so only a
  /// command that hangs meets this bound.
  static let signInMarginSeconds = 180

  /// Runs the browser sign-in until the CLI ends it or `cancellation`
  /// does.
  public func signIn(profile: String, cancellation: VaporCLICancellation) throws {
    let arguments = ["auth", "login", "--profile", profile, "--browser"]
    logRun(arguments)
    _ = try output(
      of: runner.run(
        arguments: arguments, input: nil,
        timeoutSeconds: VaporConstants.Provider.browserSignInTimeoutSeconds
          + Self.signInMarginSeconds,
        cancellation: cancellation
      ),
      arguments: arguments
    )
  }

  public func openQuestions() throws -> OpenQuestionList {
    let arguments = ["decisions", "list", "--json"]
    let data = try runExpectingSuccess(arguments: arguments)
    let response: DecisionsResponse = try decode(data: data, arguments: arguments)
    return OpenQuestionList(
      questions: response.decisions.map(\.openQuestion), skippedProfiles: response.skippedProfiles)
  }

  public func timeline(after cursor: String?) throws -> TimelineEventList {
    let arguments = ["timeline", "--json"] + (cursor.map { ["--after", $0] } ?? [])
    let data = try runExpectingSuccess(arguments: arguments)
    let response: TimelineResponse = try decode(data: data, arguments: arguments)
    let events = (response.entries ?? []).map { entry in
      TimelineEvent(
        sequence: entry.sequence, profileId: entry.profileId ?? "", kind: entry.kind,
        message: entry.message, timestampMs: entry.timestampMs, file: entry.file)
    }
    return TimelineEventList(
      oldestFirst: events, olderEvents: response.olderEvents ?? [:],
      olderFiles: response.olderFiles ?? [:],
      cursor: response.cursor.flatMap { $0.isEmpty ? nil : $0 },
      continues: response.continues ?? false)
  }

  public func workList() throws -> WorkList {
    let arguments = ["diagnostics", "--json"]
    let data = try runExpectingSuccess(arguments: arguments)
    let response: DiagnosticsResponse = try decode(data: data, arguments: arguments)
    return WorkList(
      items: (response.items ?? []).map {
        WorkItem(
          id: $0.id, profileId: $0.profileId ?? "", path: $0.path, action: $0.action ?? "",
          stage: $0.stage ?? "", elapsedMs: $0.elapsedMs ?? 0, attempts: $0.attempts ?? 0,
          error: $0.error ?? "", reason: $0.reason ?? "")
      },
      isTruncated: response.truncated ?? false,
      droppedEvents: response.droppedEvents ?? 0,
      suppressedEchoes: response.suppressedEchoes ?? 0)
  }

  public func filesThatCannotSync(profile: String) throws -> CannotSyncList {
    let arguments = ["blocked", "--profile", profile, "--json"]
    let data = try runExpectingSuccess(arguments: arguments)
    let response: BlockedResponse = try decode(data: data, arguments: arguments)
    return CannotSyncList(
      files: response.entries.map {
        CannotSyncFile(
          id: $0.id, profileId: $0.profileId,
          hasFailed: $0.kind == VaporConstants.NotSyncing.failed, path: $0.path,
          action: $0.action, reason: $0.reason, attempts: $0.attempts,
          nextAttemptMs: $0.nextAttemptMs, failedAtMs: $0.failedAtMs)
      },
      blocked: response.blocked, failed: response.failed, isTruncated: response.truncated,
      unread: (response.unread ?? []).map(\.reason))
  }

  public func ignoredPaths(
    profile: String, cancellation: VaporCLICancellation
  ) throws -> IgnoredList {
    let arguments = ["ignored", "--profile", profile, "--json"]
    logRun(arguments)
    let result = try runner.run(
      arguments: arguments, input: nil,
      timeoutSeconds: VaporConstants.NotSyncing.ignoredTimeoutSeconds,
      cancellation: cancellation)
    let data = try output(of: result, arguments: arguments)
    let response: IgnoredResponse = try decode(data: data, arguments: arguments)
    return IgnoredList(
      paths: response.entries.map {
        IgnoredPath(
          path: $0.path, isFolder: $0.kind == VaporConstants.NotSyncing.folderKind,
          rule: $0.cause == VaporConstants.NotSyncing.causeRule ? $0.rule : nil)
      },
      unreadRules: (response.unreadRules ?? []).map {
        UnreadRules(
          path: $0.path, isFolder: $0.kind == VaporConstants.NotSyncing.folderKind,
          error: $0.error)
      },
      isTruncated: response.truncated, daemonAnswered: response.daemonAnswered,
      otherVolumeFoldersNotListed: (response.otherVolumeNotListed ?? []).reduce(0) {
        $0 + ($1.counted > $1.listed ? $1.counted - $1.listed : 0)
      })
  }

  public func answer(_ question: OpenQuestion, with option: String) throws {
    // One argument for the option: the one of a conflict is a file name,
    // which can start with a hyphen.
    let arguments = [
      "decisions", "resolve", String(question.number), "--choose=\(option)",
      "--mark=\(question.mark)", "--profile", question.profileId, "--json",
    ]
    let result = try runner.run(
      arguments: arguments, input: nil,
      timeoutSeconds: VaporConstants.Decision.answerTimeoutSeconds,
      cancellation: VaporCLICancellation())
    if let refusal = refusal(in: result) {
      throw AnswerRefused(code: refusal.code, message: refusal.message)
    }
    _ = try output(of: result, arguments: arguments)
  }

  public func stats(_ range: StatsRange, profile: String?) throws -> StatsSummary {
    let arguments =
      ["stats", "--json", "--range", range.rawValue] + (profile.map { ["--profile", $0] } ?? [])
    return try decode(data: runExpectingSuccess(arguments: arguments), arguments: arguments)
  }

  public func statsText(_ range: StatsRange, profile: String?) throws -> String {
    let data = try runExpectingSuccess(
      arguments: ["stats", "--text", "--range", range.rawValue]
        + (profile.map { ["--profile", $0] } ?? []))
    return String(decoding: data, as: UTF8.self)
  }

  /// The CLI writes a file of its own name in a temporary folder, and the
  /// app moves it: a name that the user typed never goes as an argument.
  public func exportStats(to file: URL) throws {
    let folder = try FileManager.default.url(
      for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: file, create: true)
    defer { try? FileManager.default.removeItem(at: folder) }
    let export = folder.appendingPathComponent("vapor-stats.json")
    _ = try runExpectingSuccess(arguments: ["stats", "--export", export.path])
    // The save panel asked before it gave the name of a file that exists.
    _ = try FileManager.default.replaceItemAt(file, withItemAt: export)
  }

  public func trashListing() throws -> TrashListing {
    let arguments = ["trash", "list", "--json"]
    let data = try runExpectingSuccess(arguments: arguments)
    let response: TrashResponse = try decode(data: data, arguments: arguments)
    let items = response.entries.map {
      TrashItem(
        id: TrashItem.ID(profileId: $0.profileId, location: $0.location, entry: $0.id),
        originalPath: $0.originalPath,
        restoresTo: $0.restoresTo,
        refusal: $0.refusal,
        isFolder: $0.kind == VaporConstants.Trash.folderKind,
        reason: $0.reason,
        removedAtMs: $0.discardedAtMs,
        sizeBytes: $0.sizeBytes,
        storedAt: $0.storedAt,
        canOpen: $0.canOpen)
    }
    let marks = response.places.map {
      (TrashPlace(profileId: $0.profileId, location: $0.location), $0.mark)
    }
    let kept = response.places.filter { $0.refusal != nil }.map {
      TrashPlace(profileId: $0.profileId, location: $0.location)
    }
    let unread = response.unread.map {
      UnreadTrash(
        place: TrashPlace(profileId: $0.profileId, location: $0.location),
        path: $0.path, reason: $0.reason)
    }
    return TrashListing(
      items: items, marks: Dictionary(marks) { first, _ in first }, keptPlaces: Set(kept),
      unread: unread, problems: response.problems)
  }

  public func restore(_ item: TrashItem.ID) throws -> RestoredItem {
    let arguments = [
      "trash", "restore", item.entry, "--profile", item.profileId,
      "--location", item.location.rawValue, "--json",
    ]
    let response: RestoreResponse = try changeTrash(arguments)
    return RestoredItem(aimedAt: response.restoresTo, path: response.restoredTo)
  }

  public func copyToOpen(
    _ item: TrashItem.ID, cancellation: VaporCLICancellation
  ) throws -> String {
    let arguments = [
      "trash", "copy", item.entry, "--profile", item.profileId,
      "--location", item.location.rawValue, "--json",
    ]
    do {
      let response: CopyResponse = try changeTrash(arguments, cancellation: cancellation)
      // The person changed their mind while the command ended.
      guard !cancellation.isCancelled else {
        throw CancellationError()
      }
      return response.path
    } catch {
      let isStopped =
        if case .timedOut? = error as? VaporCLIServiceError { true } else {
          error is CancellationError
        }
      if isStopped {
        // The command had no time to remove what it copied.
        _ = try? runExpectingSuccess(arguments: arguments + ["--clear"])
      }
      throw error
    }
  }

  public func emptyTrash(in place: TrashPlace, mark: String) throws -> Int {
    let arguments = [
      "trash", "empty", "--yes", "--profile", place.profileId,
      "--location", place.location.rawValue, "--mark", mark, "--json",
    ]
    let response: EmptyTrashResponse = try changeTrash(arguments)
    return response.removed
  }

  public func uninstallPlan() throws -> UninstallReport {
    let arguments = ["uninstall", "--dry-run", "--json"]
    logRun(arguments)
    return try uninstallReport(of: runner.run(arguments: arguments), arguments: arguments)
  }

  /// Not logged: the command removes the runtime directory, and a line
  /// would make it again.
  public func uninstall(emptyTrash: Bool) throws -> UninstallReport {
    var arguments = ["uninstall", "--dialog", "--yes", "--json"]
    if emptyTrash {
      arguments.append("--empty-trash")
    }
    let result = try runner.run(
      arguments: arguments, input: nil,
      timeoutSeconds: VaporConstants.Uninstall.commandTimeoutSeconds,
      cancellation: VaporCLICancellation())
    return try uninstallReport(of: result, arguments: arguments)
  }

  /// The command prints its report also when it refuses or a step fails,
  /// with the exit code 1.
  private func uninstallReport(of result: VaporCLIResult, arguments: [String]) throws
    -> UninstallReport
  {
    guard result.exitCode == 0 || result.exitCode == 1 else {
      throw VaporCLIServiceError.commandFailed(
        arguments: arguments, exitCode: result.exitCode, standardError: result.standardError)
    }
    return try decode(data: Data(result.standardOutput.utf8), arguments: arguments)
  }

  /// The pane has words of its own for some refusals, and
  /// `output(of:arguments:)` throws each other one.
  private func changeTrash<Response: Decodable>(
    _ arguments: [String], cancellation: VaporCLICancellation = VaporCLICancellation()
  ) throws -> Response {
    logRun(arguments)
    let result = try runner.run(
      arguments: arguments, input: nil, timeoutSeconds: VaporConstants.Trash.commandTimeoutSeconds,
      cancellation: cancellation)
    if let refusal = refusal(in: result) {
      if refusal.code == VaporConstants.Trash.refusedChanged {
        throw TrashChanged()
      }
      if let cause = RestoreRefusal(code: refusal.code) {
        throw cause
      }
    }
    return try decode(data: output(of: result, arguments: arguments), arguments: arguments)
  }

  public func reconcile(profile: String?) throws {
    try control("reconcile", profile: profile)
  }

  public func pause(profile: String?) throws {
    try control("pause", profile: profile)
  }

  public func resume(profile: String?) throws {
    try control("resume", profile: profile)
  }

  /// Asks the running daemon for something, of one profile or of all of
  /// them, and throws its answer when it refuses.
  private func control(_ command: String, profile: String? = nil) throws {
    let arguments = [command] + (profile.map { ["--profile", $0] } ?? []) + ["--json"]
    // A refusal exits non-zero with the daemon's note on stdout; read it
    // so the error says why instead of quoting an exit code.
    let result = try runner.run(arguments: arguments)
    let data = Data(result.standardOutput.utf8)
    guard result.exitCode == 0 || (try? JSONDecoder().decode(AckResponse.self, from: data)) != nil
    else {
      throw VaporCLIServiceError.commandFailed(
        arguments: arguments,
        exitCode: result.exitCode,
        standardError: result.standardError
      )
    }
    let response: AckResponse = try decode(data: data, arguments: arguments)
    guard response.accepted else {
      throw VaporCLIServiceError.refused(
        arguments: arguments, code: nil, reason: response.note ?? "")
    }
  }

  public func acknowledgeCrashLoopPause() throws {
    let arguments = ["service", "acknowledge", "--json"]
    let data = try runExpectingSuccess(arguments: arguments)
    let response: ActionResponse = try decode(data: data, arguments: arguments)
    guard response.result == VaporConstants.ServiceResult.acknowledged else {
      throw VaporCLIServiceError.malformedResponse(
        arguments: arguments,
        detail: "unexpected acknowledge result \"\(response.result)\""
      )
    }
  }

  // MARK: - JSON contract (mirrors core/cli/src/commands/service.rs and
  // core/ipc/src/protocol.rs; keys are camelCase, so the property names
  // are the keys)

  private struct ActionResponse: Decodable {
    let result: String
    let remainingSeconds: Double?
  }

  /// Mirrors `core/ipc/src/protocol.rs::AckResponse`.
  private struct AckResponse: Decodable {
    let accepted: Bool
    let note: String?
  }

  /// Mirrors `core/cli/src/commands/refusal.rs::Refusal`.
  struct RefusalResponse: Decodable {
    let code: String
    let message: String
  }

  /// Mirrors `core/cli/src/commands/decisions.rs::DecisionListReport`.
  struct DecisionsResponse: Decodable {
    struct Option: Decodable {
      let key: String
      let label: String
      let loss: String?
    }

    struct Decision: Decodable {
      let profileId: String
      let id: Int64
      let kind: String
      let scope: String
      let path: String?
      let question: String
      let options: [Option]
      let evidence: JSONValue
      let mark: String
      let createdAtMs: UInt64

      var openQuestion: OpenQuestion {
        OpenQuestion(
          profileId: profileId, number: id, kind: kind, scope: scope, path: path, text: question,
          options: options.map {
            OpenQuestion.Option(
              key: $0.key, label: $0.label,
              loss: $0.loss.flatMap(AnswerLoss.init(rawValue:)) ?? .permanent)
          },
          evidence: evidence, mark: mark, createdAtMs: createdAtMs)
      }
    }

    let decisions: [Decision]
    let skippedProfiles: [String]
  }

  /// Mirrors `core/ipc/src/protocol.rs::TimelineResponse`.
  private struct TimelineResponse: Decodable {
    struct Entry: Decodable {
      let sequence: UInt64
      let timestampMs: UInt64
      let kind: String
      let message: String
      let profileId: String?
      let path: String?
      let oldPath: String?
      let direction: String?
      let action: String?
      let size: UInt64?
      let folder: Bool?
      let twin: String?

      /// `nil` for another kind, or for a value that this build does not
      /// know: the row then shows the words of the daemon alone.
      var file: FileChange? {
        guard kind == VaporConstants.TimelineKind.file.rawValue, let path,
          let direction = direction.flatMap(FileChange.Direction.init(rawValue:)),
          let action = action.flatMap(FileChange.Action.init(rawValue:))
        else {
          return nil
        }
        let knownTwin = twin.flatMap(FileChange.Twin.init(rawValue:))
        guard twin == nil || knownTwin != nil else {
          return nil
        }
        return FileChange(
          path: path, oldPath: oldPath, direction: direction, action: action, size: size,
          isFolder: folder ?? false, twin: knownTwin)
      }
    }

    let entries: [Entry]?
    let olderEvents: [String: UInt64]?
    let olderFiles: [String: UInt64]?
    let cursor: String?
    let continues: Bool?
  }

  /// Mirrors `core/ipc/src/protocol.rs::DiagnosticsResponse`.
  private struct DiagnosticsResponse: Decodable {
    struct Item: Decodable {
      let id: Int64
      let profileId: String?
      let path: String
      let action: String?
      let stage: String?
      let elapsedMs: UInt64?
      let attempts: UInt32?
      let error: String?
      let reason: String?
    }

    let items: [Item]?
    let truncated: Bool?
    let droppedEvents: UInt64?
    let suppressedEchoes: UInt64?
  }

  /// Mirrors `core/cli/src/commands/blocked.rs::BlockedReport`.
  private struct BlockedResponse: Decodable {
    struct Entry: Decodable {
      let id: Int64
      let profileId: String
      let kind: String
      let path: String
      let action: String
      let reason: String
      let attempts: UInt32
      let nextAttemptMs: UInt64?
      let failedAtMs: UInt64?
    }

    struct Unread: Decodable {
      let profileId: String
      let reason: String
    }

    let entries: [Entry]
    let blocked: UInt64
    let failed: UInt64
    let truncated: Bool
    let unread: [Unread]?
  }

  /// Mirrors `core/cli/src/commands/ignored.rs::IgnoredReport`.
  private struct IgnoredResponse: Decodable {
    struct Entry: Decodable {
      let path: String
      let kind: String
      let cause: String
      let rule: String?
    }

    struct NotListed: Decodable {
      let counted: UInt64
      let listed: UInt64
    }

    struct Unread: Decodable {
      let path: String
      let kind: String
      let error: String
    }

    let entries: [Entry]
    let truncated: Bool
    let daemonAnswered: Bool
    let otherVolumeNotListed: [NotListed]?
    let unreadRules: [Unread]?
  }

  /// Mirrors `core/cli/src/commands/trash.rs::TrashListReport`.
  private struct TrashResponse: Decodable {
    struct Entry: Decodable {
      let profileId: String
      let location: TrashLocation
      let id: String
      let originalPath: String
      let kind: String
      let reason: String
      let discardedAtMs: UInt64
      let sizeBytes: UInt64
      let restoresTo: String?
      let refusal: String?
      let storedAt: String?
      let canOpen: Bool
    }

    struct Place: Decodable {
      let profileId: String
      let location: TrashLocation
      let mark: String
      let refusal: String?
    }

    struct Unread: Decodable {
      let profileId: String
      let location: TrashLocation
      let path: String
      let reason: String
    }

    let entries: [Entry]
    let places: [Place]
    let unread: [Unread]
    let problems: [String]
  }

  /// Mirrors `core/cli/src/commands/trash.rs::RestoreReport`.
  private struct RestoreResponse: Decodable {
    let restoresTo: String
    let restoredTo: String
  }

  /// Mirrors `core/cli/src/commands/trash.rs::CopyReport`.
  private struct CopyResponse: Decodable {
    let path: String
  }

  /// Mirrors `core/cli/src/commands/trash.rs::EmptyReport`.
  private struct EmptyTrashResponse: Decodable {
    let removed: Int
  }

  private struct StatusResponse: Decodable {
    struct Messages: Decodable {
      let state: String
      let progress: String
    }

    struct CrashLoop: Decodable {
      let paused: Bool
    }

    let health: String
    let remainingSeconds: Double?
    let autoLaunch: Bool
    let autoLaunchAgrees: Bool?
    let crashLoop: CrashLoop
    let messages: Messages?
  }

  /// Mirrors `core/ipc/src/protocol.rs::StatusResponse` (the fields the
  /// app renders; unknown fields are ignored).
  private struct DaemonStatusResponse: Decodable {
    struct StateReason: Decodable {
      let state: String
      let reason: String?
    }

    struct Reconcile: Decodable {
      let state: String?
      let detail: String?
    }

    struct ProfileResponse: Decodable {
      let id: String?
      let name: String?
      let provider: String?
      let run: StateReason?
      let reconcile: Reconcile?
      let queued: UInt64?
      let failed: UInt64?
      let blocked: UInt64?
      let unreadRules: UInt64?
      let cloudUnreachable: Bool?
      let decisions: UInt64?
      let decisionsRevision: UInt64?
      let signInRequired: Bool?
      let otherVolumeFolderCount: UInt64?
      let otherVolumeFolders: [String]?
      let throttle: StateReason?
      let ignoredPaths: UInt64?
      let waitingForWriter: WriterWait?
      let mirror: Mirror?
      let round: Round?
    }

    struct Round: Decodable {
      let files: UInt64?
      let done: UInt64?
      let counting: Bool?
      let bytesLeft: UInt64?
      let secondsLeft: UInt64?
      let stillSinceMs: Double?
      let stillReason: String?

      var numbers: SyncRound {
        SyncRound(
          files: files ?? 0, done: done ?? 0, isCounting: counting ?? false,
          bytesLeft: bytesLeft ?? 0, secondsLeft: secondsLeft,
          stillSince: stillSinceMs.map { Date(timeIntervalSince1970: $0 / 1_000) },
          stillReason: stillReason)
      }
    }

    struct Mirror: Decodable {
      let reverts: UInt64?
      let deletes: UInt64?
    }

    struct Ceiling: Decodable {
      let limitPercent: UInt8?
      let usedPercent: UInt8?
    }

    struct BandwidthCeiling: Decodable {
      let limitPercent: UInt8?
      let usedKbps: UInt64?
      let uploadCapacityKbps: UInt64?
      let downloadCapacityKbps: UInt64?
    }

    struct Resources: Decodable {
      let cpu: Ceiling?
      let memory: Ceiling?
      let bandwidth: BandwidthCeiling?
      let idleBoost: StateReason?

      var use: ResourceUse {
        ResourceUse(
          cpuUsedPercent: cpu?.usedPercent ?? 0, cpuLimitPercent: cpu?.limitPercent ?? 0,
          memoryUsedPercent: memory?.usedPercent ?? 0,
          memoryLimitPercent: memory?.limitPercent ?? 0,
          bandwidthLimitPercent: bandwidth?.limitPercent ?? 0,
          usedKbps: bandwidth?.usedKbps ?? 0,
          uploadCapacityKbps: bandwidth?.uploadCapacityKbps,
          downloadCapacityKbps: bandwidth?.downloadCapacityKbps,
          idleBoostState: idleBoost?.state ?? VaporConstants.IdleBoostState.off,
          idleBoostReason: idleBoost?.reason ?? "")
      }
    }

    struct BlockedFileResponse: Decodable {
      let profileId: String?
      let path: String
      let reason: String?
    }

    struct WriterWait: Decodable {
      let local: UInt64?
      let cloud: UInt64?
    }

    let run: StateReason
    let throttle: StateReason
    let provider: String
    let queued: UInt64?
    let failed: UInt64?
    let decisions: UInt64?
    let restartRequired: String?
    let reconcile: Reconcile?
    let waitingForWriter: WriterWait?
    let profiles: [ProfileResponse]?
    let blockedFiles: [BlockedFileResponse]?
    let resources: Resources?

    var profileSnapshots: [ProfileStatusSnapshot] {
      (profiles ?? []).compactMap { profile in
        guard let id = profile.id, let run = profile.run else {
          return nil
        }
        let blocked = blockedFiles?.first { $0.profileId == id }
        return ProfileStatusSnapshot(
          id: id,
          name: profile.name ?? "",
          provider: profile.provider ?? "",
          runState: run.state,
          runReason: run.reason.flatMap { $0.isEmpty ? nil : $0 },
          reconcileState: profile.reconcile?.state ?? "",
          reconcileDetail: profile.reconcile?.detail ?? "",
          queued: profile.queued ?? 0,
          failed: profile.failed ?? 0,
          blocked: profile.blocked ?? 0,
          unreadRules: profile.unreadRules,
          cloudIsUnreachable: profile.cloudUnreachable,
          firstBlockedFile: blocked.map { BlockedFile(path: $0.path, reason: $0.reason ?? "") },
          decisions: profile.decisions ?? 0,
          decisionsRevision: profile.decisionsRevision ?? 0,
          signInRequired: profile.signInRequired ?? false,
          throttle: profile.throttle.map { Throttle(state: $0.state, reason: $0.reason ?? "") },
          ignoredPaths: profile.ignoredPaths,
          filesStillWritten: (profile.waitingForWriter?.local ?? 0)
            + (profile.waitingForWriter?.cloud ?? 0),
          mirror: MirrorCounts(
            reverts: profile.mirror?.reverts ?? 0, deletes: profile.mirror?.deletes ?? 0),
          round: profile.round?.numbers
        )
      }
    }

    /// The folders on another disk across the profiles, in the order
    /// of the profiles. Two profiles with one local folder name its
    /// disks in each, and a name that repeats counts once: the count
    /// is exact while the names cover every folder.
    var otherVolumeFolders: OtherVolumeFolders {
      let profiles = profiles ?? []
      let named = profiles.flatMap { $0.otherVolumeFolders ?? [] }
      var seen = Set<String>()
      let once = named.filter { seen.insert($0).inserted }
      let count = profiles.reduce(UInt64(0)) { $0 + ($1.otherVolumeFolderCount ?? 0) }
      let repeated = UInt64(named.count - once.count)
      return OtherVolumeFolders(
        count: count > repeated ? count - repeated : 0,
        named: once
      )
    }

    /// The profiles whose provider refused the sign-in.
    var signInRequired: [SignInRequest] {
      let profiles = profiles ?? []
      return profiles.compactMap { profile in
        guard profile.signInRequired == true, let id = profile.id,
          let provider = profile.provider
        else {
          return nil
        }
        let name = profile.name.flatMap { $0.isEmpty ? nil : $0 } ?? id
        return SignInRequest(
          providerKind: provider, profileId: id, profileName: profiles.count > 1 ? name : nil)
      }
    }
  }

  /// Mirrors `core/cli/src/commands/profiles.rs::ProfileRow`.
  private struct ProfileResponse: Decodable {
    let id: String
    let name: String
    let provider: String
    let localRoot: String?
    let cloudRoot: String?
    let syncMode: String
    let enabled: Bool

    var syncProfile: SyncProfile {
      SyncProfile(
        id: id, name: name, providerKind: provider, localRoot: localRoot, cloudRoot: cloudRoot,
        syncMode: syncMode, isEnabled: enabled)
    }
  }

  /// Mirrors `core/daemon/src/profile_removal.rs::WaitsFor`.
  private struct WaitsForResponse: Decodable {
    let code: String
    let message: String
  }

  /// Mirrors `core/cli/src/commands/profiles.rs::ProfilesListReport`.
  private struct ProfilesListResponse: Decodable {
    struct Removal: Decodable {
      let id: String
      let name: String
      let waitsFor: WaitsForResponse
    }

    let profiles: [ProfileResponse]
    let problems: [String]
    let removals: [Removal]
  }

  /// Mirrors `core/cli/src/commands/profiles.rs::ChangeOutcome`.
  private struct ProfileChangeResponse: Decodable {
    let profile: ProfileResponse
    let changed: Bool
    let question: DecisionsResponse.Decision?
  }

  /// Mirrors `core/cli/src/commands/link.rs::ProfileLink`.
  private struct LinkResponse: Decodable {
    let link: String
  }

  /// Mirrors `core/cli/src/commands/profiles.rs::RemoveOutcome`.
  private struct RemoveResponse: Decodable {
    struct Folder: Decodable {
      let location: TrashLocation
      let path: String
    }

    let removed: String
    let name: String
    let localRoot: String?
    let cloudRoot: String?
    let waitsFor: WaitsForResponse?
    let trash: [Folder]
    let unreadTrash: [TrashResponse.Unread]
  }

  /// Mirrors `core/cli/src/commands/auth.rs::SignedOut`.
  private struct SignedOutResponse: Decodable {
    let removed: Bool
  }

  private func actionCommand(_ action: String) throws -> DaemonLifecycleActionResult {
    let arguments = ["service", action, "--json"]
    return try decodeAction(data: runExpectingSuccess(arguments: arguments), arguments: arguments)
  }

  private func decodeAction(data: Data, arguments: [String]) throws -> DaemonLifecycleActionResult {
    let response: ActionResponse = try decode(data: data, arguments: arguments)
    switch response.result {
    case VaporConstants.ServiceResult.unchanged:
      return .unchanged
    case VaporConstants.ServiceResult.started:
      return .started
    case VaporConstants.ServiceResult.stopped:
      return .stopped
    case VaporConstants.ServiceResult.relaunchDeferred:
      return .relaunchDeferred(response.remainingSeconds ?? 0)
    case VaporConstants.ServiceResult.crashLoopPaused:
      return .relaunchDeferred(.infinity)
    case VaporConstants.ServiceResult.notInstalled:
      return .notInstalled
    case VaporConstants.ServiceResult.notSetUp:
      return .notSetUp
    default:
      throw VaporCLIServiceError.malformedResponse(
        arguments: arguments,
        detail: "unknown result value \"\(response.result)\""
      )
    }
  }

  func decode<Response: Decodable>(data: Data, arguments: [String]) throws -> Response {
    do {
      return try JSONDecoder().decode(Response.self, from: data)
    } catch {
      throw VaporCLIServiceError.malformedResponse(
        arguments: arguments,
        detail: String(describing: error)
      )
    }
  }

  func runExpectingSuccess(arguments: [String]) throws -> Data {
    logRun(arguments)
    return try output(of: runner.run(arguments: arguments), arguments: arguments)
  }

  func logRun(_ arguments: [String]) {
    logger.debug(
      "Running vapor CLI command",
      metadata: ["arguments": arguments.joined(separator: " ")]
    )
  }

  /// What a command that ended well wrote to its standard output.
  func output(of result: VaporCLIResult, arguments: [String]) throws -> Data {
    // Not logged here: the error holds all of it, and each caller logs
    // it with what it means there.
    guard result.exitCode == 0 else {
      if let refusal = refusal(in: result) {
        throw VaporCLIServiceError.refused(
          arguments: arguments, code: refusal.code, reason: refusal.message)
      }
      throw VaporCLIServiceError.commandFailed(
        arguments: arguments,
        exitCode: result.exitCode,
        standardError: result.standardError
      )
    }
    return Data(result.standardOutput.utf8)
  }

  /// What a command says when it refuses. With `--json` that is an answer
  /// on its standard output, and its standard error is empty.
  func refusal(in result: VaporCLIResult) -> RefusalResponse? {
    guard result.exitCode != 0 else {
      return nil
    }
    return try? JSONDecoder().decode(
      RefusalResponse.self, from: Data(result.standardOutput.utf8))
  }
}
