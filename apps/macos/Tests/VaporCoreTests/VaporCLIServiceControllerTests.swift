import Foundation
import Testing

@testable import VaporCore

// Contract tests for the `vapor service … --json` subprocess bridge.
// The JSON fixtures mirror the Rust renderer in
// `core/cli/src/commands/service.rs`
// (`json_contract_*` tests lock the same shapes on that side).

@Test
func bootstrapRunsServiceBootstrapWithJSONFlagAndDecodesStarted() throws {
  let runner = ScriptedCLIRunner(standardOutput: #"{"result":"started"}"#)
  let controller = VaporCLIServiceController(runner: runner)

  let result = try controller.bootstrap()

  #expect(result == .started)
  #expect(runner.invocations == [["service", "bootstrap", "--json"]])
}

@Test
func installAndRestartAndStopComposeExpectedArguments() throws {
  let runner = ScriptedCLIRunner(standardOutput: #"{"result":"started"}"#)
  let controller = VaporCLIServiceController(runner: runner)

  _ = try controller.installAndEnable()
  _ = try controller.restartDaemon()
  runner.standardOutput = #"{"result":"stopped"}"#
  try controller.stopDaemon()

  #expect(
    runner.invocations == [
      ["service", "install", "--json"],
      ["service", "restart", "--json"],
      ["service", "stop", "--json"],
    ]
  )
}

@Test
func turningTheSettingOffRemovesTheServiceAndStopsTheDaemon() throws {
  let runner = ScriptedCLIRunner(standardOutput: #"{"result":"stopped"}"#)
  let controller = VaporCLIServiceController(runner: runner)

  let result = try controller.disableAndUninstall()

  #expect(result == .stopped)
  #expect(runner.invocations == [["service", "uninstall", "--json"]])
}

@Test
func deferredStartDecodesRemainingSeconds() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: #"{"result":"relaunch-deferred","remainingSeconds":1.5}"#
  )
  let controller = VaporCLIServiceController(runner: runner)

  let result = try controller.bootstrap()

  #expect(result == .relaunchDeferred(1.5))
}

@Test
func crashLoopPausedActionDecodesToInfiniteDeferral() throws {
  let runner = ScriptedCLIRunner(standardOutput: #"{"result":"crash-loop-paused"}"#)
  let controller = VaporCLIServiceController(runner: runner)

  let result = try controller.bootstrap()

  #expect(result == .relaunchDeferred(.infinity))
}

@Test
func statusDecodesTheHealthAndTheStartAtLoginSetting() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "status": "crash-loop-paused",
        "label": "sh.arn.vapor.daemon",
        "health": "crash-loop-paused",
        "autoLaunch": true,
        "autoLaunchAgrees": true,
        "crashLoop": {
          "paused": true,
          "consecutiveCrashes": 5,
          "lastCrashAtMs": 1750000000000,
          "awaitingRestart": true
        },
        "messages": {"state": "a.state", "progress": "a.progress"}
      }
      """
  )
  let controller = VaporCLIServiceController(runner: runner)

  #expect(
    try controller.status()
      == ServiceStatusSnapshot(
        health: .crashLoopPaused, autoLaunchEnabled: true,
        messages: MessageNames(state: "a.state", progress: "a.progress")))

  func health(_ health: String, paused: Bool = false) throws -> ServiceHealthOutcome {
    runner.standardOutput = """
      {"health":"\(health)","remainingSeconds":2.0,"autoLaunch":false,"autoLaunchAgrees":true,
       "crashLoop":{"paused":\(paused)}}
      """
    return try controller.status().health
  }
  #expect(try health("running") == .running)
  #expect(try health("not-installed") == .notInstalled)
  // A service manager out of reach has no job of this install.
  #expect(try health("not-reached") == .notInstalled)
  #expect(try health("stopped-expected") == .stoppedExpected)
  #expect(try health("restart-deferred") == .restartDeferred(2.0))
  #expect(try controller.status().autoLaunchEnabled == false)

  // The CLI could not read the key, and says what it assumes.
  runner.standardOutput = """
    {"health":"running","autoLaunch":true,"autoLaunchAgrees":null,
     "note":"vapor.json cannot be read","crashLoop":{"paused":false}}
    """
  #expect(
    try controller.status() == ServiceStatusSnapshot(health: .running, autoLaunchEnabled: nil))

  // Quit Vapor stops the daemon on purpose, and the pause outlives it.
  // A daemon that login started next to a pause runs all the same.
  #expect(try health("stopped-expected", paused: true) == .crashLoopPaused)
  #expect(try health("running", paused: true) == .running)

  // `check` restarts a daemon, and the supervisor job is its one
  // caller. The app only reads.
  #expect(runner.invocations.allSatisfy { $0 == ["service", "status", "--json"] })

  // A value the read cannot give is refused, not guessed.
  #expect(throws: VaporCLIServiceError.self) {
    try health("restarted-after-crash")
  }
}

@Test
func profilesDecodeInTheirOrderWithTheOnesThatDoNotRun() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "profiles": [
          {"id": "work", "name": "Work", "provider": "gdrive", "localRoot": "/Users/alice/Work",
           "cloudRoot": "Work", "syncMode": "two-way", "enabled": true},
          {"id": "photos", "name": "Photos", "provider": "filesystem", "syncMode": "pull-only",
           "enabled": false, "problem": "its local folder is not set"}
        ],
        "problems": ["two profiles have the id `work`; the second one is skipped"],
        "removals": []
      }
      """
  )
  let controller = VaporCLIServiceController(runner: runner)

  #expect(
    try controller.profiles() == [
      SyncProfile(
        id: "work", name: "Work", providerKind: "gdrive", localRoot: "/Users/alice/Work",
        cloudRoot: "Work"),
      SyncProfile(
        id: "photos", name: "Photos", providerKind: "filesystem", syncMode: "pull-only",
        isEnabled: false),
    ])
  #expect(runner.invocations == [["profiles", "list", "--json"]])

  runner.standardOutput = #"{"profiles":[],"problems":[],"removals":[]}"#
  #expect(try controller.profiles().isEmpty)

  // A file that cannot be read names no profile, and the install can
  // have some all the same.
  runner.standardOutput =
    #"{"profiles":[],"problems":["vapor.json cannot be read"],"removals":[]}"#
  #expect(
    throws: VaporCLIServiceError.refused(
      arguments: ["profiles", "list", "--json"], code: nil, reason: "vapor.json cannot be read")
  ) {
    try controller.profiles()
  }
}

@Test
func acknowledgeValidatesTheAcknowledgedResult() throws {
  let runner = ScriptedCLIRunner(standardOutput: #"{"result":"acknowledged"}"#)
  let controller = VaporCLIServiceController(runner: runner)

  try controller.acknowledgeCrashLoopPause()

  #expect(runner.invocations == [["service", "acknowledge", "--json"]])
}

@Test
func nonZeroExitCodeSurfacesAsCommandFailed() {
  let runner = ScriptedCLIRunner(
    standardOutput: "",
    standardError: "vapor: lifecycle error: boom",
    exitCode: 1
  )
  let controller = VaporCLIServiceController(runner: runner)

  #expect(throws: VaporCLIServiceError.self) {
    try controller.bootstrap()
  }
}

@Test
func malformedJSONSurfacesAsMalformedResponse() {
  let runner = ScriptedCLIRunner(standardOutput: "not json at all")
  let controller = VaporCLIServiceController(runner: runner)

  #expect(throws: VaporCLIServiceError.self) {
    try controller.bootstrap()
  }
}

@Test
func unknownResultValueSurfacesAsMalformedResponse() {
  let runner = ScriptedCLIRunner(standardOutput: #"{"result":"quantum_flux"}"#)
  let controller = VaporCLIServiceController(runner: runner)

  #expect(throws: VaporCLIServiceError.self) {
    try controller.bootstrap()
  }
}

@Test
func theRemovalReadsItsPlanAndRunsWithTheDialogOfMacOS() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "uninstalled": false,
        "scope": "install",
        "directory": "/Users/ana/.vapor",
        "code": null,
        "message": null,
        "steps": [
          { "step": "service", "state": "not-run", "detail": null },
          { "step": "login-item", "state": "not-run", "detail": null },
          { "step": "trash", "state": "kept", "detail": null }
        ],
        "kept": [
          {
            "kind": "local-folder", "profileId": "default", "path": "/Users/ana/Sync",
            "items": null, "sizeBytes": null, "reason": null
          },
          {
            "kind": "trash", "profileId": null, "path": "/Users/ana/.vapor/trash",
            "items": 3, "sizeBytes": 12, "reason": null
          }
        ]
      }
      """)
  let controller = VaporCLIServiceController(runner: runner)

  let plan = try controller.uninstallPlan()
  _ = try controller.uninstall(emptyTrash: false)
  _ = try controller.uninstall(emptyTrash: true)

  #expect(plan.code == nil)
  #expect(plan.trash == UninstallReport.Trash(items: 3, sizeBytes: 12))
  #expect(plan.kept.first?.profileId == "default")
  #expect(
    runner.invocations == [
      ["uninstall", "--dry-run", "--json"],
      ["uninstall", "--dialog", "--yes", "--json"],
      ["uninstall", "--dialog", "--yes", "--json", "--empty-trash"],
    ])
  // A person types the password while the command runs.
  #expect(runner.timeouts == [nil, 600, 600])
}

@Test
func aRemovalThatStoppedStillReportsAndACrashIsAFailure() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {"uninstalled": false, "scope": "install", "directory": "/v", "code": "step-failed",
       "message": "the package record stayed", "steps": [], "kept": []}
      """,
    exitCode: 1)
  let controller = VaporCLIServiceController(runner: runner)

  let report = try controller.uninstall(emptyTrash: false)
  #expect(report.code == VaporConstants.Uninstall.stepFailed)
  #expect(report.message == "the package record stayed")

  runner.exitCode = 101
  #expect(throws: VaporCLIServiceError.self) {
    try controller.uninstall(emptyTrash: false)
  }
}

// MARK: - Fakes

private final class ScriptedCLIRunner: VaporCLIRunning {
  var invocations: [[String]] = []
  /// The bound each invocation asked for; `nil` for the default one.
  var timeouts: [Int?] = []
  /// What each invocation got on its standard input.
  var inputs: [Data?] = []
  var standardOutput: String
  var standardError: String
  var exitCode: Int32
  /// Runs when a command ended well, before its answer is back.
  var onEnd: () -> Void = {}

  init(standardOutput: String, standardError: String = "", exitCode: Int32 = 0) {
    self.standardOutput = standardOutput
    self.standardError = standardError
    self.exitCode = exitCode
  }

  func run(arguments: [String]) throws -> VaporCLIResult {
    invocations.append(arguments)
    timeouts.append(nil)
    inputs.append(nil)
    return VaporCLIResult(
      exitCode: exitCode,
      standardOutput: standardOutput,
      standardError: standardError
    )
  }

  func run(
    arguments: [String], input: Data?, timeoutSeconds: Int, cancellation: VaporCLICancellation
  ) throws -> VaporCLIResult {
    let result = try run(arguments: arguments)
    if cancellation.isCancelled {
      throw CancellationError()
    }
    timeouts[timeouts.count - 1] = timeoutSeconds
    inputs[inputs.count - 1] = input
    onEnd()
    return result
  }

  /// The JSON object that the last invocation got on its standard input.
  var lastInput: [String: String]? {
    inputs.last.flatMap { $0 }.flatMap {
      try? JSONDecoder().decode([String: String].self, from: $0)
    }
  }
}

@Test
func daemonStatusDecodesTheCountsTheAppRenders() throws {
  // Mirrors the `status_json_shape_is_stable` lock in
  // core/cli/src/commands/ipc.rs; unknown fields are ignored.
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "schemaVersion": 4,
        "daemon": "vapord/0.0.0-test",
        "provider": "filesystem",
        "run": {"state": "running", "reason": "watching ~/Vapor"},
        "throttle": {"state": "idle", "reason": "idle, plugged in, and cool"},
        "reconcile": {"state": "idle", "detail": ""},
        "queued": 3,
        "failed": 1,
        "decisions": 2,
        "mirror": {"reverts": 0, "deletes": 0},
        "restartRequired": "syncMode changed; restart the daemon to apply (vapor service restart)",
        "resources": null,
        "profiles": []
      }
      """)
  let controller = VaporCLIServiceController(runner: runner)

  let snapshot = try controller.daemonStatus()

  #expect(runner.invocations == [["status", "--json"]])
  #expect(snapshot.runState == "running")
  #expect(snapshot.runReason == "watching ~/Vapor")
  #expect(snapshot.throttleState == "idle")
  #expect(snapshot.throttleReason == "idle, plugged in, and cool")
  #expect(snapshot.queued == 3)
  #expect(snapshot.failed == 1)
  #expect(snapshot.restartRequired?.hasPrefix("syncMode changed") == true)
  #expect(snapshot.decisions == 2)
}

@Test
func daemonStatusDecodesEachProfileWithItsFirstBlockedFile() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "provider": "filesystem",
        "run": {"state": "error", "reason": "local root /v is missing"},
        "throttle": {"state": "idle"},
        "blockedFiles": [
          {"profileId": "work", "path": "/w/a.md", "reason": "permission denied", "attempts": 4,
           "nextAttemptMs": 1700000060000},
          {"profileId": "work", "path": "/w/b.md", "reason": "the file is too large",
           "attempts": 1, "nextAttemptMs": 1700000060000},
          {"profileId": "held", "path": "/h/a.md", "reason": "permission denied", "attempts": 4,
           "nextAttemptMs": 1700000060000},
          {"profileId": "held", "path": "/h/private", "action": "reconcile", "attempts": 0,
           "reason": "cannot read the ignore file /h/private/.gitignore: permission denied"}
        ],
        "profiles": [
          {"id": "home", "name": "Home", "provider": "filesystem", "syncMode": "two-way",
           "run": {"state": "error", "reason": "local root /v is missing"},
           "reconcile": {"state": "waiting", "detail": "waiting: a burst settles"},
           "queued": 3, "failed": 1, "blocked": 0, "decisions": 2,
           "decisionsRevision": 1795364849500, "suspended": false},
          {"id": "work", "name": "Work", "provider": "gdrive",
           "run": {"state": "running", "reason": ""}, "blocked": 2, "signInRequired": true,
           "round": {"first": true, "files": 31310, "done": 1204, "counting": false,
                     "bytesLeft": 9126805504, "secondsLeft": 5400,
                     "stillSinceMs": 1795364849500, "stillReason": "the cloud is away"}},
          {"id": "held", "name": "Held", "provider": "gdrive",
           "run": {"state": "running", "reason": ""}, "blocked": 2, "unreadRules": 1,
           "cloudUnreachable": true}
        ]
      }
      """)

  let snapshot = try VaporCLIServiceController(runner: runner).daemonStatus()

  #expect(
    snapshot.profiles == [
      ProfileStatusSnapshot(
        id: "home", name: "Home", provider: "filesystem", runState: "error",
        runReason: "local root /v is missing", reconcileState: "waiting",
        reconcileDetail: "waiting: a burst settles", queued: 3, failed: 1, decisions: 2,
        decisionsRevision: 1_795_364_849_500),
      ProfileStatusSnapshot(
        id: "work", name: "Work", provider: "gdrive", runState: "running", blocked: 2,
        firstBlockedFile: BlockedFile(path: "/w/a.md", reason: "permission denied"),
        signInRequired: true,
        round: SyncRound(
          files: 31_310, done: 1_204, bytesLeft: 9_126_805_504, secondsLeft: 5_400,
          stillSince: Date(timeIntervalSince1970: 1_795_364_849.5),
          stillReason: "the cloud is away")),
      ProfileStatusSnapshot(
        id: "held", name: "Held", provider: "gdrive", runState: "running", blocked: 2,
        unreadRules: 1, cloudIsUnreachable: true,
        firstBlockedFile: BlockedFile(path: "/h/a.md", reason: "permission denied")),
    ])
}

@Test
func openQuestionsDecodesTheListOfTheCLI() throws {
  // Mirrors the `DecisionListReport` lock in
  // core/cli/src/commands/decisions.rs.
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "decisions": [
          {"profileId": "default", "id": 7, "kind": "root-missing", "scope": "profile",
           "path": null, "question": "The local folder is gone. Create it again?",
           "options": [{"key": "recreate", "label": "Create it again"}],
           "evidence": {"side": "local"}, "mark": "9f2c41d07ab35e18", "createdAtMs": 1700000000000,
           "resolvedAtMs": null, "choice": null, "appliedAtMs": null},
          {"profileId": "work", "id": 7, "kind": "conflict", "scope": "path",
           "path": "/w/a.md", "question": "Which one stays?", "options": [],
           "evidence": null, "mark": "03b7e5c2946d1fa8", "createdAtMs": 1700000000001,
           "resolvedAtMs": null, "choice": null, "appliedAtMs": null}
        ],
        "skippedProfiles": ["docs"]
      }
      """)

  let list = try VaporCLIServiceController(runner: runner).openQuestions()
  let questions = list.questions

  #expect(runner.invocations == [["decisions", "list", "--json"]])
  #expect(
    questions == [
      OpenQuestion(
        profileId: "default", number: 7, kind: "root-missing", scope: "profile",
        text: "The local folder is gone. Create it again?",
        options: [OpenQuestion.Option(key: "recreate", label: "Create it again")],
        evidence: .object(["side": .string("local")]), mark: "9f2c41d07ab35e18",
        createdAtMs: 1_700_000_000_000),
      OpenQuestion(
        profileId: "work", number: 7, kind: "conflict", scope: "path", path: "/w/a.md",
        text: "Which one stays?", mark: "03b7e5c2946d1fa8", createdAtMs: 1_700_000_000_001),
    ])
  #expect(list.questions(of: "work") == [questions[1]])
  #expect(list.questions(of: "home") == [])
  #expect(list.questions(of: "docs") == nil, "unread is not the same as none")
  #expect(Set(questions.map(\.id)).count == 2, "each profile counts its questions from 1")
  #expect(questions.map(\.holdsTheProfile) == [true, false])
  #expect(questions.map(\.isAboutASyncFolder) == [true, false])
}

@Test
func timelineDecodesTheAnswerOfTheCLIAndWhatItLeavesOut() throws {
  // Mirrors the `timeline_json_shape_is_stable` lock in
  // core/cli/src/commands/ipc.rs.
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "schemaVersion": 6,
        "entries": [
          {"sequence": 41, "timestampMs": 1700000000000, "kind": "throttle",
           "message": "idle: idle, plugged in, and cool", "profileId": "default"},
          {"sequence": 42, "timestampMs": 1700000000250, "kind": "file",
           "message": "uploaded docs/report.pdf", "profileId": "default",
           "path": "docs/report.pdf", "direction": "up", "action": "changed", "size": 48213},
          {"sequence": 43, "timestampMs": 1700000000500, "kind": "file",
           "message": "renamed photos to pictures on this device", "profileId": "default",
           "path": "pictures", "oldPath": "photos", "direction": "down", "action": "moved",
           "folder": true},
          {"sequence": 44, "timestampMs": 1700000000750, "kind": "file",
           "message": "copied a.md", "profileId": "default", "path": "a.md",
           "direction": "sideways", "action": "copied"},
          {"sequence": 45, "timestampMs": 1700000001000, "kind": "file",
           "message": "moved another a.md to the trash of the cloud", "profileId": "default",
           "path": "a.md", "direction": "up", "action": "removed", "twin": "equal"},
          {"sequence": 46, "timestampMs": 1700000001250, "kind": "file",
           "message": "a.md for a new reason", "profileId": "default",
           "path": "a.md", "direction": "up", "action": "removed", "twin": "newer"}
        ],
        "truncated": false,
        "olderEvents": {"daemon": 2},
        "olderFiles": {"default": 4},
        "cursor": "1700000000000-44",
        "continues": true
      }
      """)
  let controller = VaporCLIServiceController(runner: runner)

  let list = try controller.timeline(after: "1700000000000-40")

  #expect(runner.invocations == [["timeline", "--json", "--after", "1700000000000-40"]])
  #expect(list.cursor == "1700000000000-44")
  #expect(list.continues)
  #expect(
    list.events == [
      TimelineEvent(
        sequence: 46, profileId: "default", kind: "file", message: "a.md for a new reason",
        timestampMs: 1_700_000_001_250),
      TimelineEvent(
        sequence: 45, profileId: "default", kind: "file",
        message: "moved another a.md to the trash of the cloud", timestampMs: 1_700_000_001_000,
        file: FileChange(path: "a.md", direction: .up, action: .removed, twin: .equal)),
      TimelineEvent(
        sequence: 44, profileId: "default", kind: "file", message: "copied a.md",
        timestampMs: 1_700_000_000_750),
      TimelineEvent(
        sequence: 43, profileId: "default", kind: "file",
        message: "renamed photos to pictures on this device", timestampMs: 1_700_000_000_500,
        file: FileChange(
          path: "pictures", oldPath: "photos", direction: .down, action: .moved, isFolder: true)),
      TimelineEvent(
        sequence: 42, profileId: "default", kind: "file", message: "uploaded docs/report.pdf",
        timestampMs: 1_700_000_000_250,
        file: FileChange(
          path: "docs/report.pdf", direction: .up, action: .changed, size: 48_213)),
      TimelineEvent(
        sequence: 41, profileId: "default", kind: "throttle",
        message: "idle: idle, plugged in, and cool", timestampMs: 1_700_000_000_000),
    ])
  #expect(list.leftOut(of: "default") == .init(events: 2, files: 4))

  // A daemon of an earlier build knows no cursor and gives everything.
  runner.standardOutput = #"{"schemaVersion": 6}"#
  #expect(try controller.timeline(after: nil) == TimelineEventList())
  #expect(runner.invocations.last == ["timeline", "--json"])
}

@Test
func anOptionThatDoesNotSayWhatItLosesLosesItForGood() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "decisions": [
          {"profileId": "default", "id": 1, "kind": "conflict", "scope": "path",
           "path": "/w/a.md", "question": "Which one stays?",
           "options": [
             {"key": "a", "label": "A", "loss": "none"},
             {"key": "b", "label": "B", "loss": "trash"},
             {"key": "c", "label": "C", "loss": "permanent"},
             {"key": "d", "label": "D", "loss": "something-later"},
             {"key": "e", "label": "E", "loss": null},
             {"key": "f", "label": "F"}
           ],
           "evidence": null, "mark": "03b7e5c2946d1fa8", "createdAtMs": 1700000000001,
           "resolvedAtMs": null, "choice": null, "appliedAtMs": null}
        ],
        "skippedProfiles": []
      }
      """)

  let options = try VaporCLIServiceController(runner: runner).openQuestions().questions[0].options

  #expect(
    options.map(\.loss) == [.nothing, .trash, .permanent, .permanent, .permanent, .permanent])
}

@Test
func anAnswerNamesItsQuestionItsProfileTheOptionAndWhatTheUserRead() throws {
  let runner = ScriptedCLIRunner(standardOutput: "{}")
  let controller = VaporCLIServiceController(runner: runner)
  let question = OpenQuestion(
    profileId: "work", number: 7, kind: "conflict", scope: "path", text: "Which?",
    mark: "03b7e5c2946d1fa8")

  // The option of a conflict is the name of a file, whatever it starts
  // with.
  try controller.answer(question, with: "-draft (from studio).md")
  #expect(
    runner.invocations == [
      [
        "decisions", "resolve", "7", "--choose=-draft (from studio).md", "--mark=03b7e5c2946d1fa8",
        "--profile", "work", "--json",
      ]
    ])
  #expect(runner.timeouts == [VaporConstants.Decision.answerTimeoutSeconds])

  runner.exitCode = 1
  runner.standardOutput = #"{"code": "versions-changed", "message": "the versions changed"}"#
  #expect(
    throws: AnswerRefused(
      code: VaporConstants.Decision.refusalVersionsChanged, message: "the versions changed")
  ) {
    try controller.answer(question, with: "keep-all")
  }

  // A command that ends before it knows the question says why on its
  // standard error.
  runner.standardOutput = ""
  runner.standardError = "vapor: no home folder\n"
  #expect(
    throws: VaporCLIServiceError.commandFailed(
      arguments: runner.invocations[0].map { $0.hasPrefix("--choose") ? "--choose=keep-all" : $0 },
      exitCode: 1, standardError: "vapor: no home folder\n")
  ) {
    try controller.answer(question, with: "keep-all")
  }
}

@Test
func aReadThatIsRefusedSaysWhyAndIsNeverEmpty() throws {
  let reason = "vapor.json cannot be read: it is cut off"
  let runner = ScriptedCLIRunner(
    standardOutput: #"{"code": "configuration-unreadable", "message": "\#(reason)"}"#)
  runner.exitCode = 1

  let controller = VaporCLIServiceController(runner: runner)
  #expect(
    throws: VaporCLIServiceError.refused(
      arguments: ["decisions", "list", "--json"], code: "configuration-unreadable", reason: reason)
  ) {
    try controller.openQuestions()
  }
  #expect(
    throws: VaporCLIServiceError.refused(
      arguments: ["profiles", "list", "--json"], code: "configuration-unreadable", reason: reason)
  ) {
    try controller.profiles()
  }
}

@Test
func trashListingDecodesTheListOfTheCLI() throws {
  // Mirrors the `TrashListReport` lock in
  // core/cli/src/commands/trash.rs.
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "entries": [
          {"profileId": "default", "location": "device", "id": "1700000000000-0001",
           "originalPath": "/r/Photos 2025", "kind": "directory", "reason": "cloud-delete",
           "discardedAtMs": 1700000000000, "sizeBytes": 12,
           "restoresTo": "/r/Photos 2025", "refusal": null,
           "storedAt": "/t/1700000000000-0001/Photos 2025", "canOpen": false},
          {"profileId": "work", "location": "cloud", "id": "2023-11-14/docs/a.txt",
           "originalPath": "/c/docs/a.txt", "kind": "file", "reason": "",
           "discardedAtMs": 1699920000000, "sizeBytes": 5,
           "restoresTo": null, "refusal": "trash-pull-only",
           "storedAt": "/c/.vapor/cloud-trash/2023-11-14/docs/a.txt", "canOpen": true}
        ],
        "places": [
          {"profileId": "default", "location": "device", "count": 1, "sizeBytes": 12,
           "mark": "9f2c", "refusal": null},
          {"profileId": "work", "location": "cloud", "count": 1, "sizeBytes": 5,
           "mark": "41ab", "refusal": "trash-pull-only"}
        ],
        "unread": [
          {"profileId": "work", "location": "device", "path": "/w/.vapor-trash",
           "code": "unreadable", "reason": "Permission denied (os error 13)"}
        ],
        "problems": ["vapor.json cannot be read: it is cut off"]
      }
      """)

  let listing = try VaporCLIServiceController(runner: runner).trashListing()

  #expect(runner.invocations == [["trash", "list", "--json"]])
  #expect(
    listing.marks == [
      TrashPlace(profileId: "default", location: .device): "9f2c",
      TrashPlace(profileId: "work", location: .cloud): "41ab",
    ])
  #expect(listing.keptPlaces == [TrashPlace(profileId: "work", location: .cloud)])
  #expect(
    listing.unread == [
      UnreadTrash(
        place: TrashPlace(profileId: "work", location: .device), path: "/w/.vapor-trash",
        reason: "Permission denied (os error 13)")
    ])
  #expect(listing.problems == ["vapor.json cannot be read: it is cut off"])
  #expect(
    listing.items == [
      TrashItem(
        id: TrashItem.ID(
          profileId: "default", location: .device, entry: "1700000000000-0001"),
        originalPath: "/r/Photos 2025", restoresTo: "/r/Photos 2025", isFolder: true,
        reason: "cloud-delete",
        removedAtMs: 1_700_000_000_000, sizeBytes: 12,
        storedAt: "/t/1700000000000-0001/Photos 2025"),
      TrashItem(
        id: TrashItem.ID(profileId: "work", location: .cloud, entry: "2023-11-14/docs/a.txt"),
        originalPath: "/c/docs/a.txt", restoresTo: nil, refusal: "trash-pull-only",
        removedAtMs: 1_699_920_000_000, sizeBytes: 5,
        storedAt: "/c/.vapor/cloud-trash/2023-11-14/docs/a.txt", canOpen: true),
    ])
  #expect(listing.items.map(\.name) == ["Photos 2025", "a.txt"])
}

@Test
func aTrashListOfAnotherShapeIsNoEmptyTrash() {
  let runner = ScriptedCLIRunner(standardOutput: #"{"entries":[]}"#)
  #expect(throws: VaporCLIServiceError.self) {
    try VaporCLIServiceController(runner: runner).trashListing()
  }
}

/// A command that was ended leaves a part of the copy, so another one
/// removes it.
@Test
func aCopyThatIsCancelledIsRemoved() throws {
  let runner = ScriptedCLIRunner(
    standardOutput:
      #"{"profileId":"work","location":"device","id":"1-0000","path":"/v/trash-copies/9f2c-1/a.txt"}"#
  )
  let controller = VaporCLIServiceController(runner: runner)
  let item = TrashItem.ID(profileId: "work", location: .device, entry: "1-0000")
  #expect(
    try controller.copyToOpen(item, cancellation: VaporCLICancellation())
      == "/v/trash-copies/9f2c-1/a.txt")

  let cancellation = VaporCLICancellation()
  cancellation.cancel()
  #expect(throws: CancellationError.self) {
    try controller.copyToOpen(item, cancellation: cancellation)
  }
  let copy = [
    "trash", "copy", "1-0000", "--profile", "work", "--location", "device", "--json",
  ]
  #expect(runner.invocations == [copy, copy, copy + ["--clear"]])
}

/// The command can end well at the moment of the click on Cancel.
@Test
func aCancelAtTheLastMomentOpensNothingAndRemovesTheCopy() throws {
  let runner = ScriptedCLIRunner(
    standardOutput:
      #"{"profileId":"work","location":"device","id":"1-0000","path":"/v/trash-copies/9f2c-1/a.txt"}"#
  )
  let cancellation = VaporCLICancellation()
  runner.onEnd = { cancellation.cancel() }
  let item = TrashItem.ID(profileId: "work", location: .device, entry: "1-0000")
  #expect(throws: CancellationError.self) {
    try VaporCLIServiceController(runner: runner).copyToOpen(item, cancellation: cancellation)
  }
  #expect(runner.invocations.last?.last == "--clear")
}

@Test
func aRestoreAndAnEmptyNameTheirProfileAndTheirPlace() throws {
  let runner = ScriptedCLIRunner(
    standardOutput:
      #"{"profileId":"work","location":"cloud","id":"2026-12-06/a.txt","restoresTo":"/l/a.txt","restoredTo":"/l/a~restored-2026-12-06.txt"}"#
  )
  let controller = VaporCLIServiceController(runner: runner)

  let item = TrashItem.ID(profileId: "work", location: .cloud, entry: "2026-12-06/a.txt")
  #expect(
    try controller.restore(item)
      == RestoredItem(aimedAt: "/l/a.txt", path: "/l/a~restored-2026-12-06.txt"))
  runner.standardOutput = #"{"removed":3,"device":3,"cloud":0}"#
  let device = TrashPlace(profileId: "work", location: .device)
  #expect(try controller.emptyTrash(in: device, mark: "9f2c") == 3)

  #expect(
    runner.invocations == [
      [
        "trash", "restore", "2026-12-06/a.txt", "--profile", "work", "--location", "cloud",
        "--json",
      ],
      [
        "trash", "empty", "--yes", "--profile", "work", "--location", "device",
        "--mark", "9f2c", "--json",
      ],
    ])
  // A restore that copies a large item takes longer than a command that
  // only asks something.
  for bound in runner.timeouts {
    #expect(try #require(bound) > ProcessVaporCLIRunner.timeoutSeconds)
  }
}

/// A command that reads its request on its standard input gets all of
/// it, also a request larger than the buffer of a pipe.
@Test
func aCommandGetsAllOfItsInput() async throws {
  let cli = try scriptedCLI("#!/bin/sh\nexec cat\n")
  defer { try? FileManager.default.removeItem(at: cli.deletingLastPathComponent()) }
  let input = Data((0..<300_000).map { UInt8(ascii: "a") + UInt8($0 % 26) })

  let result = try await onAThreadOfItsOwn {
    try ProcessVaporCLIRunner(cliExecutableURL: cli)
      .run(arguments: [], input: input, timeoutSeconds: 30, cancellation: VaporCLICancellation())
  }

  #expect(result.exitCode == 0)
  #expect(Data(result.standardOutput.utf8) == input)
}

/// A command that ends before it reads its input gives its exit code,
/// and the write of the rest raises no SIGPIPE, which would end the app.
@Test
func aCommandThatEndsBeforeItReadsItsInputGivesItsExitCode() async throws {
  let cli = try scriptedCLI("#!/bin/sh\nexit 3\n")
  defer { try? FileManager.default.removeItem(at: cli.deletingLastPathComponent()) }

  let result = try await onAThreadOfItsOwn {
    try ProcessVaporCLIRunner(cliExecutableURL: cli).run(
      arguments: [], input: Data(count: 1_000_000), timeoutSeconds: 30,
      cancellation: VaporCLICancellation())
  }

  #expect(result.exitCode == 3)
}

/// Runs `work`, which blocks its thread, on a thread of its own. A test
/// runs in the thread pool of Swift concurrency, which has one thread
/// for each core: as many blocked tests as cores stop every other test,
/// and one that waits for a second thread of the pool can wait without
/// end.
private func onAThreadOfItsOwn<Value: Sendable>(
  _ work: @escaping @Sendable () throws -> Value
) async throws -> Value {
  try await withCheckedThrowingContinuation { continuation in
    Thread.detachNewThread { continuation.resume(with: Result(catching: work)) }
  }
}

/// A `vapor` stand-in in a folder of its own, which runs `script`.
private func scriptedCLI(_ script: String) throws -> URL {
  let folder = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-cli-tests-\(UUID().uuidString)", isDirectory: true)
  try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
  let cli = folder.appendingPathComponent("vapor")
  try Data(script.utf8).write(to: cli)
  try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: cli.path)
  return cli
}

/// macOS gives a command each argument with its accents decomposed. The
/// id of an item of a cloud folder has the names of the disk in it, in
/// either form, so the command cannot compare it with them byte by byte.
@Test
func theIdOfAnItemReachesTheCommandWithItsAccentsDecomposed() async throws {
  let folder = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-cli-tests-\(UUID().uuidString)", isDirectory: true)
  try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
  defer { try? FileManager.default.removeItem(at: folder) }
  // Answers with the bytes of the id that it got.
  let cli = folder.appendingPathComponent("vapor")
  try Data(
    #"""
    #!/bin/sh
    printf '{"restoresTo":"","restoredTo":"%s"}' "$(printf %s "$3" | od -An -v -tx1 | tr -d ' \n')"
    """#.utf8
  ).write(to: cli)
  try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: cli.path)

  for name in ["caf\u{E9}", "cafe\u{301}"] {
    let item = TrashItem.ID(profileId: "work", location: .cloud, entry: name)
    let restored = try await onAThreadOfItsOwn {
      try VaporCLIServiceController(runner: ProcessVaporCLIRunner(cliExecutableURL: cli))
        .restore(item)
    }
    #expect(restored.path == "63616665cc81")
  }
}

@Test
func aRefusedTrashCommandSaysWhyOnEitherOutput() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: #"{"code":"trash-changed","message":"the trash changed"}"#, exitCode: 1)
  let controller = VaporCLIServiceController(runner: runner)
  let place = TrashPlace(profileId: "work", location: .device)
  let item = TrashItem.ID(profileId: "work", location: .device, entry: "1")

  #expect(throws: TrashChanged.self) { try controller.emptyTrash(in: place, mark: "9f2c") }

  for (code, refusal) in [
    ("trash-in-use", RestoreRefusal.inUse), ("trash-gone", .gone), ("trash-blocked", .blocked),
    ("trash-pull-only", .pullOnly),
  ] {
    runner.standardOutput = #"{"code":"\#(code)","message":"Not a directory (os error 20)"}"#
    #expect(throws: refusal) { try controller.restore(item) }
  }

  runner.standardOutput = #"{"code":"trash-restore-failed","message":"the old path is taken"}"#
  let refused = #expect(throws: VaporCLIServiceError.self) { try controller.restore(item) }
  guard case .refused(_, code: "trash-restore-failed", reason: "the old path is taken") = refused
  else {
    Issue.record("\(String(describing: refused))")
    return
  }

  runner.standardOutput = ""
  runner.standardError = "vapor: trash entry 1 is in use\n"
  let failed = #expect(throws: VaporCLIServiceError.self) { try controller.restore(item) }
  guard case .commandFailed(_, 1, "vapor: trash entry 1 is in use\n") = failed else {
    Issue.record("\(String(describing: failed))")
    return
  }
}

@Test
func pauseAndResumeNameAProfileOrNone() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: #"{"schemaVersion":4,"accepted":true,"note":"pause requested"}"#)
  let controller = VaporCLIServiceController(runner: runner)

  try controller.pause(profile: nil)
  try controller.resume(profile: nil)
  try controller.pause(profile: "work")
  try controller.resume(profile: "work")
  #expect(
    runner.invocations == [
      ["pause", "--json"], ["resume", "--json"],
      ["pause", "--profile", "work", "--json"], ["resume", "--profile", "work", "--json"],
    ])

  // A refusal exits non-zero, and the note of the daemon is the reason.
  runner.exitCode = 1
  runner.standardOutput = #"{"schemaVersion":4,"accepted":false,"note":"no profile 'wrok'"}"#
  #expect(
    throws: VaporCLIServiceError.refused(
      arguments: ["pause", "--profile", "wrok", "--json"], code: nil, reason: "no profile 'wrok'")
  ) {
    try controller.pause(profile: "wrok")
  }
}

@Test
func daemonStatusTreatsMissingCountsAsZero() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {"provider":"filesystem","run":{"state":"running"},"throttle":{"state":"light"}}
      """)
  let controller = VaporCLIServiceController(runner: runner)

  let snapshot = try controller.daemonStatus()

  #expect(snapshot.decisions == 0)
  #expect(snapshot.queued == 0)
  #expect(snapshot.runReason == nil)
}

@Test
func restartDecodesNotInstalledWithoutTreatingItAsAFailure() throws {
  let runner = ScriptedCLIRunner(standardOutput: #"{"result":"not-installed"}"#)
  let controller = VaporCLIServiceController(runner: runner)

  let result = try controller.restartDaemon()

  #expect(result == .notInstalled)
  #expect(runner.invocations == [["service", "restart", "--json"]])
}

@Test
func daemonStatusDecodesTheScanStateAndReconcileDrivesTheCLI() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "provider": "filesystem",
        "run": {"state": "running"},
        "throttle": {"state": "throttled", "reason": "user activity is active"},
        "queued": 1,
        "failed": 0,
        "reconcile": {"state": "waiting", "detail": "waiting: thermal pressure is critical"}
      }
      """)
  let controller = VaporCLIServiceController(runner: runner)

  let snapshot = try controller.daemonStatus()
  #expect(snapshot.scanIsWaiting)
  #expect(!snapshot.scanIsRunning)
  #expect(snapshot.reconcileDetail == "waiting: thermal pressure is critical")

  runner.standardOutput = #"{"schemaVersion":4,"accepted":true,"note":"reconcile requested"}"#
  try controller.reconcile(profile: nil)
  #expect(runner.invocations.last == ["reconcile", "--json"])
  try controller.reconcile(profile: "home")
  #expect(runner.invocations.last == ["reconcile", "--profile", "home", "--json"])

  runner.standardOutput = #"{"schemaVersion":4,"accepted":false,"note":"unsupported"}"#
  #expect(throws: (any Error).self) {
    try controller.reconcile(profile: nil)
  }

  // A refusal exits non-zero; the daemon's note still reaches the error.
  runner.exitCode = 1
  runner.standardOutput = #"{"schemaVersion":4,"accepted":false,"note":"profile is paused"}"#
  #expect(
    throws: VaporCLIServiceError.refused(
      arguments: ["reconcile", "--json"], code: nil, reason: "profile is paused")
  ) {
    try controller.reconcile(profile: nil)
  }
}

@Test
func daemonStatusListsTheProfilesWaitingOnASignIn() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "provider": "gdrive",
        "run": {"state": "error", "reason": "Vapor needs to sign in to Google Drive again"},
        "throttle": {"state": "light"},
        "queued": 2,
        "failed": 0,
        "profiles": [
          {"id": "docs", "provider": "filesystem", "run": {"state": "running"}},
          {"id": "home", "name": "Photos", "provider": "gdrive", "run": {"state": "error"}, "signInRequired": true},
          {"id": "work", "name": "", "provider": "gdrive", "run": {"state": "error"}, "signInRequired": true}
        ]
      }
      """)
  let controller = VaporCLIServiceController(runner: runner)

  #expect(
    try controller.daemonStatus().signInRequired == [
      SignInRequest(providerKind: "gdrive", profileId: "home", profileName: "Photos"),
      SignInRequest(providerKind: "gdrive", profileId: "work", profileName: "work"),
    ])

  // The only profile needs no name: there is nothing to tell apart.
  runner.standardOutput = """
    {
      "provider": "gdrive",
      "run": {"state": "error"},
      "throttle": {"state": "light"},
      "profiles": [
        {"id": "default", "name": "Photos", "provider": "gdrive", "signInRequired": true}
      ]
    }
    """
  #expect(
    try controller.daemonStatus().signInRequired == [
      SignInRequest(providerKind: "gdrive", profileId: "default")
    ])
}

@Test
func daemonStatusDecodesWhatDoesNotSyncAndWhy() throws {
  // Mirrors `the_json_shape_of_what_a_profile_does_not_sync_is_stable`
  // in core/cli/src/commands/ipc.rs.
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "provider": "filesystem",
        "run": {"state": "running"},
        "throttle": {"state": "idle"},
        "waitingForWriter": {"local": 1, "cloud": 2},
        "profiles": [
          {"id": "default", "otherVolumeFolderCount": 12, "otherVolumeFolders": ["/Users/sam/Vapor/Backup"],
           "waitingForWriter": {"local": 1, "cloud": 2}},
          {"id": "work", "otherVolumeFolderCount": 1, "otherVolumeFolders": ["/Users/sam/Work/Disk"]},
          {"id": "same-folder", "otherVolumeFolderCount": 1, "otherVolumeFolders": ["/Users/sam/Work/Disk"]},
          {"id": "new"}
        ]
      }
      """)
  let controller = VaporCLIServiceController(runner: runner)

  let snapshot = try controller.daemonStatus()

  #expect(snapshot.filesStillWritten == 3)
  #expect(
    snapshot.otherVolumeFolders
      == OtherVolumeFolders(
        count: 13, named: ["/Users/sam/Vapor/Backup", "/Users/sam/Work/Disk"]))

  // A daemon before its first scan says nothing about either.
  runner.standardOutput =
    #"{"provider":"filesystem","run":{"state":"running"},"throttle":{"state":"idle"}}"#
  let before = try controller.daemonStatus()
  #expect(before.filesStillWritten == 0)
  #expect(before.otherVolumeFolders == .none)
}

@Test
func signInLeavesTheEndOfTheWaitToTheCLI() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: "Signed profile work in to Google Drive.")
  let controller = VaporCLIServiceController(runner: runner)

  try controller.signIn(profile: "work", cancellation: VaporCLICancellation())

  #expect(runner.invocations == [["auth", "login", "--profile", "work", "--browser"]])
  let bound = try #require(runner.timeouts.first ?? nil)
  #expect(bound > VaporConstants.Provider.browserSignInTimeoutSeconds)

  runner.exitCode = 1
  runner.standardError = "vapor: authorization was denied by the user: access_denied"
  #expect(throws: VaporCLIServiceError.self) {
    try controller.signIn(profile: "work", cancellation: VaporCLICancellation())
  }
}

@Test
func aCancelledCommandEndsAndLeavesNoProcess() async throws {
  let folder = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-cli-tests-\(UUID().uuidString)", isDirectory: true)
  try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
  defer { try? FileManager.default.removeItem(at: folder) }
  // Says its process id on the FIFO that the test reads, then waits
  // without end, as a sign-in does for its browser.
  let fifo = folder.appendingPathComponent("pid")
  #expect(mkfifo(fifo.path, 0o600) == 0)
  let cli = folder.appendingPathComponent("vapor")
  try Data("#!/bin/sh\necho $$ > \"$1\"\nexec sleep 600\n".utf8).write(to: cli)
  try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: cli.path)
  let cancellation = VaporCLICancellation()

  let run = Task {
    try await onAThreadOfItsOwn {
      try ProcessVaporCLIRunner(cliExecutableURL: cli)
        .run(arguments: [fifo.path], input: nil, timeoutSeconds: 600, cancellation: cancellation)
    }
  }
  let said = try await onAThreadOfItsOwn { try FileHandle(forReadingFrom: fifo).readToEnd() }
  let pid = try #require(
    pid_t(String(decoding: said ?? Data(), as: UTF8.self).trimmingCharacters(in: .newlines)))
  #expect(kill(pid, 0) == 0)

  cancellation.cancel()
  await #expect(throws: CancellationError.self) { try await run.value }
  #expect(kill(pid, 0) == -1)
  #expect(errno == ESRCH)

  // One that was cancelled before it started does not wait either.
  await #expect(throws: CancellationError.self) {
    try await onAThreadOfItsOwn {
      try ProcessVaporCLIRunner(cliExecutableURL: URL(fileURLWithPath: "/bin/sleep"))
        .run(arguments: ["600"], input: nil, timeoutSeconds: 600, cancellation: cancellation)
    }
  }
}

@Test
func daemonStatusDecodesThePaceOfEachProfileAndTheLimitsOfAll() throws {
  // Mirrors `the_json_shape_of_the_throttle_of_a_profile_is_stable` and
  // the status lock in core/cli/src/commands/ipc.rs.
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "provider": "filesystem",
        "run": {"state": "running"},
        "throttle": {"state": "light", "reason": "1 of 2 profiles active; on battery"},
        "resources": {
          "cpu": {"limitPercent": 15, "usedPercent": 2},
          "memory": {"limitPercent": 10, "usedPercent": 1},
          "bandwidth": {"limitPercent": 25, "usedKbps": 640, "uploadCapacityKbps": 20000},
          "idleBoost": {"state": "active", "reason": "the user is away"}
        },
        "profiles": [
          {"id": "home", "provider": "filesystem", "run": {"state": "running"},
           "throttle": {"state": "light", "reason": "on battery"}, "ignoredPaths": 214,
           "waitingForWriter": {"local": 2, "cloud": 1}},
          {"id": "work", "provider": "filesystem", "run": {"state": "error"}}
        ]
      }
      """)

  let snapshot = try VaporCLIServiceController(runner: runner).daemonStatus()

  let home = try #require(snapshot.profiles.first { $0.id == "home" })
  #expect(home.throttle == Throttle(state: "light", reason: "on battery"))
  #expect(home.ignoredPaths == 214)
  #expect(home.filesStillWritten == 3)
  let work = try #require(snapshot.profiles.first { $0.id == "work" })
  #expect(work.throttle == nil)
  #expect(work.ignoredPaths == nil)
  #expect(
    snapshot.resources
      == ResourceUse(
        cpuUsedPercent: 2, cpuLimitPercent: 15, memoryUsedPercent: 1, memoryLimitPercent: 10,
        bandwidthLimitPercent: 25, usedKbps: 640, uploadCapacityKbps: 20000,
        downloadCapacityKbps: nil, idleBoostState: VaporConstants.IdleBoostState.active,
        idleBoostReason: "the user is away"))
}

@Test
func workListDecodesTheWorkOfEveryProfile() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "schemaVersion": 5,
        "items": [
          {"id": 7, "profileId": "home", "path": "/Users/test/Sync/a.txt", "action": "upload",
           "stage": "waiting-to-upload", "elapsedMs": 4000, "attempts": 1,
           "error": "timed out", "reason": "waiting for the network ceiling"},
          {"id": 9, "profileId": "work", "path": "/Users/test/Work/b.txt", "action": "download",
           "stage": "queued"}
        ],
        "truncated": true,
        "droppedEvents": 3,
        "suppressedEchoes": 12
      }
      """)

  let list = try VaporCLIServiceController(runner: runner).workList()

  #expect(runner.invocations == [["diagnostics", "--json"]])
  #expect(
    list
      == WorkList(
        items: [
          WorkItem(
            id: 7, profileId: "home", path: "/Users/test/Sync/a.txt", action: "upload",
            stage: "waiting-to-upload", elapsedMs: 4000, attempts: 1, error: "timed out",
            reason: "waiting for the network ceiling"),
          WorkItem(
            id: 9, profileId: "work", path: "/Users/test/Work/b.txt", action: "download",
            stage: "queued"),
        ],
        isTruncated: true, droppedEvents: 3, suppressedEchoes: 12))
}

@Test
func filesThatCannotSyncDecodeTheBlockedAndTheFailedRows() throws {
  // Mirrors `the_json_shape_is_stable` in core/cli/src/commands/blocked.rs.
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "entries": [
          {"id": 4, "profileId": "home", "kind": "blocked", "path": "/Users/test/Sync/a.txt",
           "action": "upload", "reason": "permission denied", "attempts": 6,
           "nextAttemptMs": 1700000060000},
          {"id": 2, "profileId": "home", "kind": "failed", "path": "/Users/test/Sync/b.txt",
           "action": "upload", "reason": "file name too long", "attempts": 5,
           "failedAtMs": 1700000000000}
        ],
        "blocked": 1,
        "failed": 3,
        "truncated": true,
        "unread": [{"profileId": "home", "reason": "database is locked"}]
      }
      """)

  let list = try VaporCLIServiceController(runner: runner).filesThatCannotSync(profile: "home")

  #expect(runner.invocations == [["blocked", "--profile", "home", "--json"]])
  #expect(
    list
      == CannotSyncList(
        files: [
          CannotSyncFile(
            id: 4, profileId: "home", hasFailed: false, path: "/Users/test/Sync/a.txt",
            action: "upload", reason: "permission denied", attempts: 6,
            nextAttemptMs: 1_700_000_060_000),
          CannotSyncFile(
            id: 2, profileId: "home", hasFailed: true, path: "/Users/test/Sync/b.txt",
            action: "upload", reason: "file name too long", attempts: 5,
            failedAtMs: 1_700_000_000_000),
        ],
        blocked: 1, failed: 3, isTruncated: true, unread: ["database is locked"]))
}

@Test
func ignoredPathsDecodeTheRuleTheFoldersOnAnotherDiskAndTheUnreadRules() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {
        "entries": [
          {"profileId": "home", "path": "/Users/test/Sync/node_modules", "kind": "folder",
           "cause": "rule", "rule": "node_modules/"},
          {"profileId": "home", "path": "/Users/test/Sync/a.log", "kind": "file",
           "cause": "rule", "rule": "*.log"},
          {"profileId": "home", "path": "/Users/test/Sync/Disk", "kind": "folder",
           "cause": "other-volume"}
        ],
        "truncated": false,
        "daemonAnswered": false,
        "otherVolumeNotListed": [{"profileId": "home", "counted": 5, "listed": 2}],
        "unreadRules": [
          {"profileId": "home", "path": "/Users/test/Sync/private/.gitignore", "kind": "file",
           "error": "permission denied", "reason": "cannot read the ignore file"},
          {"profileId": "home", "path": "/Users/test/Sync/closed", "kind": "folder",
           "error": "permission denied", "reason": "cannot list the folder"}
        ]
      }
      """)

  let list = try VaporCLIServiceController(runner: runner)
    .ignoredPaths(profile: "home", cancellation: VaporCLICancellation())

  #expect(runner.invocations == [["ignored", "--profile", "home", "--json"]])
  // A walk of the whole folder gets the long bound.
  #expect(runner.timeouts == [VaporConstants.NotSyncing.ignoredTimeoutSeconds])
  #expect(
    list
      == IgnoredList(
        paths: [
          IgnoredPath(path: "/Users/test/Sync/node_modules", isFolder: true, rule: "node_modules/"),
          IgnoredPath(path: "/Users/test/Sync/a.log", isFolder: false, rule: "*.log"),
          IgnoredPath(path: "/Users/test/Sync/Disk", isFolder: true, rule: nil),
        ],
        unreadRules: [
          UnreadRules(
            path: "/Users/test/Sync/private/.gitignore", isFolder: false,
            error: "permission denied"),
          UnreadRules(path: "/Users/test/Sync/closed", isFolder: true, error: "permission denied"),
        ],
        isTruncated: false, daemonAnswered: false, otherVolumeFoldersNotListed: 3))
}

// MARK: - The profiles of Settings
// The JSON fixtures mirror the shapes that core/cli/tests/binary.rs
// locks for `vapor profiles`, `vapor auth`, and `vapor providers`.

private let changedRow = """
  {"id": "default", "name": "Café", "provider": "filesystem", "localRoot": "/Users/alice/Vapor",
   "cloudRoot": "/Volumes/Disk/Vapor", "syncMode": "pull-only", "enabled": true}
  """

@Test
func theLinkOfAProfileIsAWebPageAndNothingElse() throws {
  let page = "https://drive.google.com/drive/folders/1AbC"
  let runner = ScriptedCLIRunner(standardOutput: #"{"id": "work", "link": "\#(page)"}"#)
  let controller = VaporCLIServiceController(runner: runner)

  #expect(try controller.webPage(ofProfile: "work").absoluteString == page)
  #expect(runner.invocations == [["profiles", "link", "work", "--json"]])

  // `open` starts the app of any other kind of address.
  runner.standardOutput = #"{"id": "work", "link": "file:///Applications"}"#
  #expect(throws: VaporCLIServiceError.self) { try controller.webPage(ofProfile: "work") }
}

@Test
func aChangeOfAProfileSendsWhatTheUserTypedOnItsInput() throws {
  let runner = ScriptedCLIRunner(standardOutput: #"{"profile": \#(changedRow), "changed": true}"#)
  let controller = VaporCLIServiceController(runner: runner)

  let renamed = try controller.rename(profile: "default", to: "Caf\u{E9}")
  #expect(runner.invocations.last == ["profiles", "rename", "default", "--stdin", "--json"])
  #expect(runner.lastInput == ["name": "Caf\u{E9}"])
  #expect(renamed.changed)
  #expect(renamed.profile.name == "Café")
  #expect(renamed.question == nil)

  _ = try controller.setEnabled(false, profile: "default")
  #expect(runner.invocations.last == ["profiles", "disable", "default", "--json"])
  #expect(runner.inputs.last == .some(nil))
  _ = try controller.setEnabled(true, profile: "default")
  #expect(runner.invocations.last == ["profiles", "enable", "default", "--json"])

  // To a one-way mode the answer has the question that the profile
  // waits for.
  runner.standardOutput = """
    {"profile": \(changedRow), "changed": true,
     "question": {"profileId": "default", "id": 4, "mark": "m-4", "kind": "one-way-mode",
       "scope": "profile", "path": null, "question": "pull-only replaces what differs.",
       "options": [{"key": "enable", "label": "Enable pull-only", "loss": "permanent"}],
       "evidence": {}, "createdAtMs": 1700000000000, "resolvedAtMs": null, "choice": null,
       "appliedAtMs": null}}
    """
  let set = try controller.setMode("pull-only", profile: "default")
  #expect(runner.invocations.last == ["profiles", "set", "default", "--stdin", "--json"])
  #expect(runner.lastInput == ["mode": "pull-only"])
  #expect(set.profile.syncMode == "pull-only")
  #expect(set.question?.kind == VaporConstants.Decision.oneWayMode)
  #expect(set.question?.number == 4)
  #expect(set.question?.mark == "m-4")
  #expect(set.question?.options.map(\.key) == [VaporConstants.Decision.enable])

  // The provider and its cloud folder change in one command, and the
  // path goes with its own letters.
  _ = try controller.setProvider("gdrive", cloud: "/Caf\u{e9}", profile: "default")
  #expect(runner.invocations.last == ["profiles", "set", "default", "--stdin", "--json"])
  #expect(runner.lastInput == ["provider": "gdrive", "cloud": "/Caf\u{e9}"])
}

@Test
func aRefusedChangeOfAProfileKeepsItsCode() {
  let runner = ScriptedCLIRunner(
    standardOutput: #"{"code": "folder-shared", "message": "profile other has this folder"}"#,
    exitCode: 1)
  let controller = VaporCLIServiceController(runner: runner)

  #expect(
    throws: VaporCLIServiceError.refused(
      arguments: ["profiles", "set", "default", "--stdin", "--json"], code: "folder-shared",
      reason: "profile other has this folder")
  ) {
    try controller.setMode("two-way", profile: "default")
  }
}

@Test
func aSignOutSaysWhetherThereWasASignIn() throws {
  let runner = ScriptedCLIRunner(standardOutput: #"{"profileId": "work", "removed": true}"#)
  let controller = VaporCLIServiceController(runner: runner)

  #expect(try controller.signOut(profile: "work", provider: nil))
  #expect(runner.invocations.last == ["auth", "logout", "--profile", "work", "--json"])
  runner.standardOutput = #"{"profileId": "work", "removed": false}"#
  #expect(try !controller.signOut(profile: "work", provider: nil))
}

@Test
func aRemovalNamesWhatStaysAndWhatItWaitsFor() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {"removed": "work", "name": "Work", "localRoot": "/Users/alice/Work", "cloudRoot": "Work", "ending": true,
       "waitsFor": {"code": "state", "message": "a file of its sync state cannot be deleted"},
       "trash": [{"location": "device", "path": "/Users/alice/.vapor/trash/work"}],
       "unreadTrash": [{"profileId": "work", "location": "cloud", "path": "/Volumes/Disk/Work",
         "code": "unreadable", "reason": "Permission denied (os error 13)"}]}
      """)
  let controller = VaporCLIServiceController(runner: runner)

  let removed = try controller.removeProfile("work")

  #expect(runner.invocations == [["profiles", "remove", "work", "--yes", "--json"]])
  #expect(
    removed
      == RemovedProfile(
        id: "work", name: "Work", localRoot: "/Users/alice/Work", cloudRoot: "Work",
        waitsFor: RemovalWait(
          code: VaporConstants.Profile.removalWaitsForState,
          message: "a file of its sync state cannot be deleted"),
        trash: [RemovedTrashFolder(location: .device, path: "/Users/alice/.vapor/trash/work")],
        unreadTrash: [
          UnreadTrash(
            place: TrashPlace(profileId: "work", location: .cloud), path: "/Volumes/Disk/Work",
            reason: "Permission denied (os error 13)")
        ]))
}

@Test
func theRemovalsThatAreNotOverComeWithTheListOfProfiles() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {"profiles": [], "problems": [],
       "removals": [{"id": "work", "name": "Work",
         "waitsFor": {"code": "work", "message": "its last upload"}}]}
      """)
  let controller = VaporCLIServiceController(runner: runner)

  #expect(
    try controller.profileRemovals() == [
      OpenRemoval(
        id: "work", name: "Work",
        waitsFor: RemovalWait(
          code: VaporConstants.Profile.removalWaitsForWork, message: "its last upload"))
    ])
  #expect(runner.invocations == [["profiles", "list", "--json"]])

  // An edit of `vapor.json` by hand gave the id to another profile.
  runner.standardOutput = """
    {"profiles": [{"id": "work", "name": "Another", "provider": "filesystem",
       "localRoot": "/Users/alice/Another", "cloudRoot": "/Volumes/Disk/Another",
       "syncMode": "two-way", "enabled": true}],
     "problems": [],
     "removals": [
       {"id": "work", "name": "Work", "waitsFor": {"code": "state", "message": "busy"}},
       {"id": "photos", "name": "Photos", "waitsFor": {"code": "state", "message": "busy"}}]}
    """
  #expect(try controller.profileRemovals().map(\.isIDTaken) == [true, false])
}

/// macOS gives a command each argument with its accents decomposed, so a
/// name goes on the standard input, where it keeps the letters that the
/// user typed.
@Test
func aNameReachesTheCommandWithTheLettersThatTheUserTyped() async throws {
  // Answers with the bytes of its input as the name.
  let cli = try scriptedCLI(
    #"""
    #!/bin/sh
    printf '{"profile":{"id":"default","name":"%s","provider":"filesystem","syncMode":"two-way","enabled":true},"changed":true}' "$(od -An -v -tx1 | tr -d ' \n')"
    """#)
  defer { try? FileManager.default.removeItem(at: cli.deletingLastPathComponent()) }

  let hex = { (text: String) in text.utf8.map { String(format: "%02x", $0) }.joined() }
  for name in ["caf\u{E9}", "cafe\u{301}"] {
    let given = try await onAThreadOfItsOwn {
      try VaporCLIServiceController(runner: ProcessVaporCLIRunner(cliExecutableURL: cli))
        .rename(profile: "default", to: name).profile.name
    }
    #expect(given == hex(#"{"name":"\#(name)"}"#))
  }
}

@Test
func theStatusSaysWhatAMirrorChanged() throws {
  let runner = ScriptedCLIRunner(
    standardOutput: """
      {"run": {"state": "running"}, "throttle": {"state": "idle"}, "provider": "filesystem",
       "profiles": [
         {"id": "photos", "provider": "filesystem", "run": {"state": "running"},
          "mirror": {"reverts": 3, "deletes": 2}},
         {"id": "work", "provider": "gdrive", "run": {"state": "running"}}]}
      """)
  let controller = VaporCLIServiceController(runner: runner)

  let profiles = try controller.daemonStatus().profiles

  #expect(profiles.map(\.mirror) == [MirrorCounts(reverts: 3, deletes: 2), .none])
}
