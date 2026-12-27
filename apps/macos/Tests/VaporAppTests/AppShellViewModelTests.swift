import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

@MainActor
@Test
func rapidDoubleToggleAutoLaunchRevertsInsteadOfDuplicating() {
  let viewModel = AppShellViewModel(
    daemonLifecycleManager: .placeholder(),
    configuration: VaporConfiguration()
  )
  let start = viewModel.state.autoLaunchEnabled

  // Two quick clicks (each computes its target from the published value).
  // Before the optimistic flip, both read the pre-op value and the second
  // click duplicated the first instead of reverting it.
  viewModel.toggleAutoLaunch()
  #expect(viewModel.state.autoLaunchEnabled == !start)
  viewModel.toggleAutoLaunch()
  #expect(viewModel.state.autoLaunchEnabled == start)
}

@MainActor
@Test
func theProviderLabelNamesTheProviderOfAProfileThatMovedIntoTheList() {
  var configuration = VaporConfiguration()
  configuration.additionalKeys[VaporConstants.ConfigKeys.profiles] = .array([
    .object([
      "id": .string("default"), "provider": .string("gdrive"), "localRoot": .string("~/Vapor"),
      "cloudRoot": .string("/Vapor"), "syncMode": .string("two-way"),
    ])
  ])
  let viewModel = AppShellViewModel(
    daemonLifecycleManager: .placeholder(),
    configuration: configuration
  )
  #expect(viewModel.state.providerName == "Google Drive")
}

@MainActor
@Test
func ignoreRuleDraftsStartFromConfigurationAndTrackPendingChanges() throws {
  let fileManager = FileManager.default
  let rootURL = makeTemporaryRoot(fileManager: fileManager)
  defer { try? fileManager.removeItem(at: rootURL) }

  let configurationStore = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )
  let configuration = VaporConfiguration(
    preIgnoreRules: ["node_modules/"],
    postIgnoreRules: ["!node_modules/keep.txt"]
  )

  let viewModel = AppShellViewModel(
    daemonLifecycleManager: .placeholder(),
    configurationStore: configurationStore,
    configuration: configuration
  )

  #expect(viewModel.state.preIgnoreRules == "node_modules/")
  #expect(viewModel.state.postIgnoreRules == "!node_modules/keep.txt")
  #expect(!viewModel.hasPendingIgnoreRuleChanges)

  viewModel.updatePreIgnoreRulesDraft("tmp/\n")

  #expect(viewModel.state.preIgnoreRules == "tmp/\n")
  #expect(viewModel.hasPendingIgnoreRuleChanges)
}

@MainActor
@Test
func startupPreservesUserSelectedLanguageCodeEvenWhenCatalogFallsBackToEnglish() throws {
  let fileManager = FileManager.default
  let rootURL = makeTemporaryRoot(fileManager: fileManager)
  defer { try? fileManager.removeItem(at: rootURL) }

  let configurationStore = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )
  let configuration = VaporConfiguration(language: "zz-unavailable-locale")
  try configurationStore.save(configuration, keys: [VaporConstants.ConfigKeys.language])

  let viewModel = AppShellViewModel(
    daemonLifecycleManager: .placeholder(),
    configurationStore: configurationStore,
    configuration: configuration
  )

  #expect(viewModel.state.language == "zz-unavailable-locale")
  #expect(viewModel.state.effectiveLanguageCode == "en")

  let persisted = configurationStore.load()
  #expect(persisted.language == "zz-unavailable-locale")
}

@MainActor
@Test
func saveIgnoreRuleSettingsPersistsConfiguration() throws {
  let fileManager = FileManager.default
  let rootURL = makeTemporaryRoot(fileManager: fileManager)
  defer { try? fileManager.removeItem(at: rootURL) }

  let configurationStore = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )
  let configuration = VaporConfiguration(
    preIgnoreRules: ["node_modules/"],
    postIgnoreRules: []
  )

  let viewModel = AppShellViewModel(
    daemonLifecycleManager: .placeholder(),
    configurationStore: configurationStore,
    configuration: configuration
  )

  viewModel.updatePreIgnoreRulesDraft("tmp/\r\n!.keep\r\n")
  viewModel.updatePostIgnoreRulesDraft("build/\r\n")

  viewModel.saveIgnoreRuleSettings()

  let persisted = configurationStore.load()
  #expect(persisted.preIgnoreRules == ["tmp/", "!.keep"])
  #expect(persisted.postIgnoreRules == ["build/"])
  #expect(viewModel.state.preIgnoreRules == "tmp/\n!.keep")
  #expect(viewModel.state.postIgnoreRules == "build/")
  #expect(!viewModel.hasPendingIgnoreRuleChanges)
}

@MainActor
@Test
func useGitignoreTogglePersistsConfiguration() throws {
  let fileManager = FileManager.default
  let rootURL = makeTemporaryRoot(fileManager: fileManager)
  defer { try? fileManager.removeItem(at: rootURL) }

  let configurationStore = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )
  let viewModel = AppShellViewModel(
    daemonLifecycleManager: .placeholder(),
    configurationStore: configurationStore,
    configuration: VaporConfiguration(useGitignore: true)
  )

  viewModel.setUseGitignore(false)

  let persisted = configurationStore.load()
  #expect(persisted.useGitignore == false)
  #expect(viewModel.state.useGitignore == false)
}

@MainActor
@Test
func useVaporignoreTogglePersistsConfiguration() throws {
  let fileManager = FileManager.default
  let rootURL = makeTemporaryRoot(fileManager: fileManager)
  defer { try? fileManager.removeItem(at: rootURL) }

  let configurationStore = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )
  let viewModel = AppShellViewModel(
    daemonLifecycleManager: .placeholder(),
    configurationStore: configurationStore,
    configuration: VaporConfiguration(useVaporignore: true)
  )

  viewModel.setUseVaporignore(false)

  let persisted = configurationStore.load()
  #expect(persisted.useVaporignore == false)
  #expect(viewModel.state.useVaporignore == false)
}

@MainActor
@Test
func startupPreservesMalformedConfigurationAndSurfacesDiagnosticState() throws {
  let fileManager = FileManager.default
  let rootURL = makeTemporaryRoot(fileManager: fileManager)
  defer { try? fileManager.removeItem(at: rootURL) }

  try fileManager.createDirectory(at: rootURL, withIntermediateDirectories: true)
  let configurationURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  let malformedContents = "{\n  \"autoLaunch\": true,\n  \"useGitignore\":\n".data(using: .utf8)!
  try malformedContents.write(to: configurationURL, options: .atomic)

  let configurationStore = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )

  let viewModel = AppShellViewModel(
    daemonLifecycleManager: .placeholder(),
    configurationStore: configurationStore
  )

  #expect(viewModel.state.syncState == .error)
  #expect(viewModel.state.configurationIssuePath == configurationURL.path)
  #expect(viewModel.state.configurationIssueReason?.isEmpty == false)
  #expect((try Data(contentsOf: configurationURL)) == malformedContents)
}

@MainActor
@Test
func aChangeOfOneSettingWritesThatSettingAlone() throws {
  let app = try AppFixture()

  // The button saves both lists, and the user changed one.
  app.viewModel.updatePostIgnoreRulesDraft("build/")
  app.viewModel.saveIgnoreRuleSettings()
  #expect(try app.writtenKeys() == ["postIgnoreRules"])

  app.viewModel.setUseVaporignore(false)
  #expect(try app.writtenKeys() == ["postIgnoreRules", "useVaporignore"])

  // A save with nothing to change is none.
  let before = try Data(contentsOf: app.configurationURL)
  app.viewModel.saveIgnoreRuleSettings()
  #expect(try Data(contentsOf: app.configurationURL) == before)
}

@MainActor
@Test
func aSettingThatCannotBeWrittenStaysAndSaysWhy() throws {
  let app = try AppFixture()
  // Someone breaks the file while the app runs.
  let broken = Data("{ \"provider\": ".utf8)
  try broken.write(to: app.configurationURL)

  app.viewModel.setUseGitignore(false)

  #expect(app.viewModel.state.useGitignore)
  #expect(app.viewModel.state.actionFailure?.action == .ignoreFiles)
  #expect(
    app.viewModel.state.actionFailure?.reason.contains(app.configurationURL.path) == true)
  #expect(try Data(contentsOf: app.configurationURL) == broken)

  // The same click works once the file is whole again.
  try Data("{}".utf8).write(to: app.configurationURL)
  app.viewModel.setUseGitignore(false)
  #expect(!app.viewModel.state.useGitignore)
  #expect(app.viewModel.state.actionFailure == nil)
}

@MainActor
@Test
func aConfigurationThatIsWholeAgainShowsWhatTheDaemonDoes() async throws {
  let app = try AppFixture(vaporJSON: #"{"useGitignore": "yes"}"#)
  #expect(app.viewModel.state.syncState == .error)
  #expect(app.viewModel.state.hasConfigurationIssue)
  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()
  #expect(app.viewModel.state.syncState == .error, "the issue stays in front of the daemon")

  app.viewModel.setUseGitignore(false)
  #expect(!app.viewModel.state.hasConfigurationIssue)
  #expect(app.viewModel.state.syncState == .checking)
  await app.settle()
  #expect(app.viewModel.state.syncState == .idle)
}

/// The user repairs the file in an editor while the app runs, which has
/// the defaults on the screen and in its next save.
@MainActor
@Test
func aFileThatTheUserRepairsIsTakenAsANewStartTakesIt() async throws {
  let app = try AppFixture(vaporJSON: #"{"preIgnoreRules": ["theirs/"], "#)
  app.viewModel.updatePostIgnoreRulesDraft("mine/")
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  #expect(app.viewModel.state.hasConfigurationIssue)
  #expect(app.viewModel.state.syncState == .error)

  // One value is still of the wrong type: the rest counts.
  let repaired =
    #"{"preIgnoreRules": ["theirs/"], "postIgnoreRules": ["old/"], "trash": {"retentionDays": 7}, "#
  try app.writeConfiguration(repaired + #""useGitignore": "no"}"#)
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  #expect(app.viewModel.state.configurationIssueReason?.contains("`useGitignore`") == true)
  #expect(app.viewModel.state.syncState == .error)
  #expect(app.viewModel.state.preIgnoreRules == "theirs/")

  try app.writeConfiguration(repaired + #""useGitignore": false}"#)
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  // The end of the issue asks for one more read.
  await app.settle()
  #expect(!app.viewModel.state.hasConfigurationIssue)
  #expect(app.viewModel.state.syncState == .idle)
  #expect(!app.viewModel.state.useGitignore)
  #expect(app.viewModel.trashSettings.retentionDays == 7)
  #expect(app.viewModel.state.postIgnoreRules == "mine/", "an edit that is not saved stays")

  // The edit began from the defaults, and the file has rules there.
  app.viewModel.saveIgnoreRuleSettings()
  #expect(app.store.load().postIgnoreRules == ["old/"])
  app.viewModel.saveIgnoreRuleSettings()
  #expect(app.store.load().preIgnoreRules == ["theirs/"])
  #expect(app.store.load().postIgnoreRules == ["mine/"])
}

/// The daemon goes on with what it applied when the file breaks, and
/// `vapor service status` still answers.
@MainActor
@Test
func aFileThatBreaksWhileTheAppRunsShowsAsAnErrorAndTheAppFollowsTheDaemon() async throws {
  let whole = #"{"autoLaunch": false}"#
  let app = try AppFixture(vaporJSON: whole)
  app.controller.autoLaunchEnabled = false
  app.controller.profileList = [
    SyncProfile(id: "home", name: "Home", providerKind: "filesystem", isEnabled: true)
  ]
  app.controller.statuses = [.sample(profiles: [.sample(id: "home")])]
  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()
  #expect(app.viewModel.state.syncState == .idle)
  #expect(app.viewModel.state.profiles.map(\.syncState) == [.idle])

  try app.writeConfiguration("{ \"useGitignore\": tru")
  // Not while an uninstall removes the file.
  app.viewModel.uninstallFlow = .removing
  app.viewModel.settingsAppeared()
  #expect(!app.viewModel.state.hasConfigurationIssue)
  app.viewModel.uninstallFlow = .idle

  // The user pauses sync in a terminal.
  app.controller.autoLaunchEnabled = nil
  app.controller.statuses = [
    .sample(runState: "paused", profiles: [.sample(id: "home", runState: "paused")])
  ]
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  let state = app.viewModel.state
  #expect(state.configurationIssuePath == app.configurationURL.path)
  #expect(state.syncState == .error)
  #expect(state.syncDetail == state.configurationIssueReason)
  #expect(state.profiles.map(\.syncState) == [.paused])
  #expect(state.canSync, "the daemon still does what the user asks")
  #expect(!state.autoLaunchEnabled, "the app keeps what it read last")

  app.controller.autoLaunchEnabled = false
  try app.writeConfiguration(whole)
  app.viewModel.settingsAppeared()
  #expect(!app.viewModel.state.hasConfigurationIssue)
  #expect(app.viewModel.state.syncState == .checking, "the read that follows says the state")
  #expect(app.viewModel.state.syncDetail == nil, "the reason was the one of the issue")
  await app.settle()
  #expect(app.viewModel.state.syncState == .paused)
}

/// The list of the profiles comes with a read of the daemon, and a terminal
/// can add one between two of them.
@MainActor
@Test
func aProfileOfATerminalIsInTheListWhenSettingsShowsIt() async throws {
  let app = try AppFixture(vaporJSON: #"{"useGitignore": true}"#)
  func profile(_ id: String) -> SyncProfile {
    SyncProfile(id: id, name: id, providerKind: "filesystem", isEnabled: true)
  }
  app.controller.profileList = [profile("home")]
  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()
  #expect(app.viewModel.settingsProfiles.map(\.id) == ["home"])

  app.controller.profileList = [profile("home"), profile("work")]
  app.viewModel.settingsListAppeared()
  await app.settle()
  #expect(app.viewModel.settingsProfiles.map(\.id) == ["home"], "the file is the same")

  try app.writeConfiguration(#"{"useGitignore": false}"#)
  app.viewModel.settingsListAppeared()
  await app.settle()
  #expect(app.viewModel.settingsProfiles.map(\.id) == ["home", "work"])
}

/// A key of the wrong type is no new value of it, for the daemon either.
@MainActor
@Test
func aStartAtLoginOfTheWrongTypeLeavesTheSwitchAsItWas() throws {
  let app = try AppFixture(vaporJSON: #"{"autoLaunch": false}"#)
  try app.writeConfiguration(#"{"autoLaunch": "no"}"#)
  app.viewModel.settingsAppeared()
  #expect(app.viewModel.state.configurationIssueReason?.contains("`autoLaunch`") == true)
  #expect(!app.viewModel.state.autoLaunchEnabled)
}

@MainActor
@Test
func twoRefusedTogglesLeaveTheSwitchAtTheSetting() async throws {
  let app = try AppFixture()
  for operation in ["install", "uninstall"] {
    app.controller.failures[operation] = RecordingServiceController.Failure()
  }
  app.controller.autoLaunchEnabled = nil
  app.viewModel.toggleAutoLaunch()
  app.viewModel.toggleAutoLaunch()
  await app.settle()
  #expect(app.controller.operations.prefix(2) == ["uninstall", "install"])
  #expect(app.viewModel.state.autoLaunchEnabled)
}

/// The CLI refuses the list of the questions while the file is broken, and
/// a list that failed is not tried again at each read.
@MainActor
@Test
func theRepairAsksForTheQuestionsAgain() async throws {
  let app = try AppFixture(vaporJSON: "{")
  app.controller.statuses = [.sample(profiles: [.sample(decisions: 1)])]
  app.controller.failures["questions"] = RecordingServiceController.Failure()
  app.viewModel.refresh()
  await app.settle()
  #expect(app.controller.operations.contains("questions"))

  app.controller.failures = [:]
  app.controller.operations = []
  try app.writeConfiguration("{}")
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  await app.settle()
  #expect(app.controller.operations.contains("questions"))
}

/// The user edits the ignore rules in an editor while the app runs, and
/// later adds a rule to the same list in Settings. An app that still shows
/// the old list would write it back with the new rule.
@MainActor
@Test
func aHandEditOfAGoodFileIsNotLostToALaterSave() async throws {
  let app = try AppFixture(
    vaporJSON: #"{"preIgnoreRules": ["old/"], "postIgnoreRules": ["last/"]}"#)
  app.viewModel.updatePostIgnoreRulesDraft("last/\nmine/")

  try app.writeConfiguration(
    #"{"preIgnoreRules": ["theirs/"], "postIgnoreRules": ["last/"], "useGitignore": false}"#)
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  #expect(!app.viewModel.state.hasConfigurationIssue)
  #expect(app.viewModel.state.syncState == .idle)
  #expect(app.viewModel.state.preIgnoreRules == "theirs/")
  #expect(!app.viewModel.state.useGitignore)
  #expect(app.viewModel.state.postIgnoreRules == "last/\nmine/", "an edit that is not saved stays")

  app.viewModel.updatePreIgnoreRulesDraft(app.viewModel.state.preIgnoreRules + "\nadded/")
  app.viewModel.saveIgnoreRuleSettings()
  #expect(app.store.load().preIgnoreRules == ["theirs/", "added/"])
  #expect(app.store.load().postIgnoreRules == ["last/", "mine/"])
}

/// A list with a blank line, as a user groups rules by hand, is no edit
/// in Settings.
@MainActor
@Test
func aBlankOrPaddedRuleOfTheFileIsNoEditOfTheUser() async throws {
  let app = try AppFixture(
    vaporJSON: #"{"preIgnoreRules": ["build/ ", "", "*.log"], "postIgnoreRules": ["a/"]}"#)
  #expect(!app.viewModel.hasPendingIgnoreRuleChanges)

  try app.writeConfiguration(
    #"{"preIgnoreRules": ["theirs/", ""], "postIgnoreRules": ["a/"]}"#)
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  #expect(app.viewModel.state.preIgnoreRules == "theirs/\n")

  app.viewModel.updatePostIgnoreRulesDraft("a/\nb/")
  app.viewModel.saveIgnoreRuleSettings()
  let written = app.store.load()
  #expect(written.preIgnoreRules == ["theirs/", ""], "a save of one list leaves the other")
  #expect(written.postIgnoreRules == ["a/", "b/"])
}

/// Ignore rules that go away with no word make sync send what the user
/// wanted to keep out.
@MainActor
@Test
func aSaveAsksOnceBeforeItReplacesRulesThatChangedInTheFile() async throws {
  let app = try AppFixture(vaporJSON: #"{"preIgnoreRules": ["old/"], "postIgnoreRules": ["p/"]}"#)
  let changed = app.viewModel.localized("failure_reason_ignore_rules_changed")
  func file() -> [String] { app.store.load().preIgnoreRules }
  app.viewModel.updatePreIgnoreRulesDraft("old/\nadded/")

  // No read of the daemon comes between the two edits.
  try app.writeConfiguration(#"{"preIgnoreRules": ["old/", "theirs/"], "postIgnoreRules": ["p/"]}"#)
  app.viewModel.saveIgnoreRuleSettings()
  #expect(app.viewModel.state.actionFailure == ActionFailure(action: .ignoreRules, reason: changed))
  #expect(file() == ["old/", "theirs/"])
  #expect(app.viewModel.state.preIgnoreRules == "old/\nadded/", "the edit stays")

  // Another edit of the file between the two saves asks again.
  try app.writeConfiguration(#"{"preIgnoreRules": ["third/"], "postIgnoreRules": ["p/"]}"#)
  app.viewModel.saveIgnoreRuleSettings()
  #expect(app.viewModel.state.actionFailure?.reason == changed)
  #expect(file() == ["third/"])

  app.viewModel.saveIgnoreRuleSettings()
  #expect(app.viewModel.state.actionFailure == nil)
  #expect(file() == ["old/", "added/"])
  #expect(!app.viewModel.hasPendingIgnoreRuleChanges)

  // The file came to the same rules by itself, and a change of the other
  // list is no change of this one.
  app.viewModel.updatePreIgnoreRulesDraft("same/")
  try app.writeConfiguration(#"{"preIgnoreRules": ["same/"], "postIgnoreRules": ["other/"]}"#)
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  app.viewModel.updatePreIgnoreRulesDraft("same/\nmore/")
  app.viewModel.saveIgnoreRuleSettings()
  #expect(app.viewModel.state.actionFailure == nil)
  #expect(file() == ["same/", "more/"])
  #expect(app.store.load().postIgnoreRules == ["other/"])
}

/// The broken file is an edit of the user that is not finished.
@MainActor
@Test
func whileTheFileIsBrokenTheAppKeepsWhatItReadAndWritesNothing() async throws {
  let app = try AppFixture(
    vaporJSON:
      #"{"provider": "gdrive", "postIgnoreRules": ["last/"], "trash": {"retentionDays": 7}}"#
  )
  #expect(app.viewModel.state.providerName == "Google Drive")
  // An edit to the value that the defaults have too.
  app.viewModel.updatePostIgnoreRulesDraft("")
  let broken = #"{"postIgnoreRules": ["last/", "#
  try app.writeConfiguration(broken)
  app.viewModel.settingsAppeared()
  #expect(app.viewModel.state.hasConfigurationIssue)
  #expect(app.viewModel.state.providerName == "Google Drive")
  #expect(app.viewModel.trashSettings.retentionDays == 7)

  app.viewModel.updatePreIgnoreRulesDraft("mine/")
  app.viewModel.saveIgnoreRuleSettings()
  app.viewModel.setUseGitignore(false)
  app.viewModel.setRetentionDays(9)
  app.viewModel.setLanguage("de")
  #expect(try String(contentsOf: app.configurationURL, encoding: .utf8) == broken)
  #expect(app.viewModel.state.useGitignore)

  try app.writeConfiguration(#"{"postIgnoreRules": ["last/", "new/"]}"#)
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  #expect(app.viewModel.state.preIgnoreRules == "mine/")
  #expect(app.viewModel.state.postIgnoreRules == "", "the empty text is an edit too")
}

/// Opening the app asks for sync. A broken file keeps the CLI from the
/// start, so the repair does it.
@MainActor
@Test
func theRepairDoesTheStartThatTheBrokenFileRefused() async throws {
  let refused = VaporCLIServiceError.commandFailed(
    arguments: ["service", "bootstrap"], exitCode: 1, standardError: "vapor: parse error")

  // With no daemon at the start of the app.
  let app = try AppFixture(vaporJSON: "{")
  #expect(app.viewModel.state.syncDetail == app.viewModel.state.configurationIssueReason)
  app.controller.failures = ["bootstrap": refused]
  app.controller.statuses = [nil]
  app.controller.healths = [.stoppedExpected]
  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()
  await app.settle()
  #expect(app.viewModel.state.actionFailure?.action == .bootstrap)
  #expect(app.viewModel.startWaitsForTheRepair)
  app.controller.failures = [:]
  try app.writeConfiguration("{}")
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  await app.settle()
  #expect(app.controller.operations.filter { $0 == "bootstrap" }.count == 2)
  #expect(app.viewModel.state.actionFailure == nil)
  #expect(!app.viewModel.startWaitsForTheRepair)

  // A daemon ran at the start of the app. It has stopped since then, and
  // only the user stops one.
  let other = try AppFixture(vaporJSON: "{")
  // With no answer of the CLI either, no read tells that one runs.
  other.controller.failures = ["bootstrap": refused, "service-status": refused]
  other.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await other.settle()
  await other.settle()
  other.controller.failures = [:]
  other.controller.statuses = [nil]
  other.controller.healths = [.stoppedExpected]
  try other.writeConfiguration("{}")
  other.viewModel.healthMonitor.readNow()
  await other.settle()
  await other.settle()
  #expect(!other.viewModel.state.hasConfigurationIssue)
  #expect(other.controller.operations.filter { $0 == "bootstrap" }.count == 1)
  #expect(other.viewModel.state.syncState != .error)
}

/// The user saves the repair at a moment when the app does not know yet
/// that its start has to wait for one.
@MainActor
@Test
func aRepairThatComesBeforeTheAppWaitsForItDoesTheStartToo() async throws {
  let refused = VaporCLIServiceError.commandFailed(
    arguments: ["service", "bootstrap"], exitCode: 1, standardError: "vapor: parse error")

  // While the CLI refuses the start.
  let early = try AppFixture(vaporJSON: "{")
  early.controller.failures = ["bootstrap": refused]
  early.controller.statuses = [nil]
  early.controller.healths = [.stoppedExpected]
  early.controller.onOperation = {
    [unowned controller = early.controller, url = early.configurationURL] operation in
    if operation == "bootstrap", !controller.failures.isEmpty {
      controller.failures = [:]
      try? Data("{}".utf8).write(to: url, options: .atomic)
    }
  }
  early.viewModel.bootstrapDaemonLifecycleIfNeeded()
  for _ in 1...3 {
    await early.settle()
  }
  #expect(early.controller.operations.filter { $0 == "bootstrap" }.count == 2)
  #expect(!early.viewModel.startWaitsForTheRepair)
  #expect(early.viewModel.state.actionFailure == nil)

  // While the app asks whether a daemon runs. The one `status` is that
  // question, because no read finds a service that runs.
  let late = try AppFixture(vaporJSON: "{")
  late.controller.failures = ["bootstrap": refused]
  late.controller.statuses = [nil]
  late.controller.healths = [.stoppedExpected]
  let answer = DispatchSemaphore(value: 0)
  late.controller.onOperation = { operation in
    if operation == "status" {
      answer.wait()
    }
  }
  late.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await late.settle(late.viewModel.lifecycleQueue)
  #expect(late.viewModel.state.hasConfigurationIssue)
  late.controller.failures = [:]
  try late.writeConfiguration("{}")
  late.viewModel.settingsAppeared()
  #expect(!late.viewModel.state.hasConfigurationIssue)
  #expect(late.controller.operations.filter { $0 == "bootstrap" }.count == 1)
  answer.signal()
  for _ in 1...2 {
    await late.settle()
  }
  #expect(late.controller.operations.filter { $0 == "bootstrap" }.count == 2)
  #expect(!late.viewModel.startWaitsForTheRepair)

  // The user stops the daemon. A later repair starts none.
  try late.writeConfiguration("{")
  late.viewModel.settingsAppeared()
  try late.writeConfiguration("{}")
  late.viewModel.settingsAppeared()
  await late.settle()
  #expect(late.controller.operations.filter { $0 == "bootstrap" }.count == 2)
}

/// A read fails when the CLI gives no answer at all. Others follow it for
/// some 20 seconds, and the user learns of the file at the first one.
@MainActor
@Test
func theFirstFailedReadShowsTheBrokenFileAndStartsNoOtherCommand() async throws {
  let app = try AppFixture(vaporJSON: "{}")
  app.controller.profileList = [
    SyncProfile(id: "home", name: "Home", providerKind: "filesystem", isEnabled: true)
  ]
  app.controller.statuses = [.sample(profiles: [.sample(id: "home")])]
  let followUps = app.holdFollowUps()
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  app.viewModel.setActivityOnScreen(true)
  await app.settle(AppShellViewModel.activityQueue)
  #expect(app.viewModel.state.syncState == .idle)
  #expect(app.controller.operations.contains("timeline"), "the pane reads")

  let refused = VaporCLIServiceError.commandFailed(
    arguments: ["service", "status"], exitCode: 1, standardError: "no answer")
  app.controller.failures["service-status"] = refused
  app.controller.operations = []
  try app.writeConfiguration("{")
  app.viewModel.refresh()
  await app.settle()
  await app.settle(AppShellViewModel.activityQueue)
  #expect(app.viewModel.state.configurationIssuePath == app.configurationURL.path)
  #expect(app.viewModel.state.syncState == .error)
  #expect(app.viewModel.state.profiles.map(\.syncState) == [.idle], "as after each such read")
  #expect(followUps.count == 1, "another read follows")
  #expect(app.controller.operations == ["service-status"])
}

/// The read that finds the repair began while the file was broken, or a
/// moment after.
@MainActor
@Test
func theReadThatFindsTheRepairLeavesTheStateToTheNextOne() throws {
  let app = try AppFixture(vaporJSON: "{")
  try app.writeConfiguration("{}")
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .stoppedExpected, autoLaunchEnabled: true),
      status: nil))
  #expect(!app.viewModel.state.hasConfigurationIssue)
  #expect(app.viewModel.state.syncState == .checking)
}

/// A field of a group is written by itself, so its save looks at the rest
/// of the file as each other save does.
@MainActor
@Test
func aSaveOfOneFieldFindsTheRepairToo() throws {
  let app = try AppFixture(vaporJSON: #"{"useGitignore": "no"}"#)
  #expect(app.viewModel.state.hasConfigurationIssue)
  try app.writeConfiguration(#"{"useGitignore": false}"#)
  app.viewModel.setRetentionDays(9)
  #expect(!app.viewModel.state.hasConfigurationIssue)
  #expect(!app.viewModel.state.useGitignore)
  #expect(app.viewModel.trashSettings.retentionDays == 9)
}

private func makeTemporaryRoot(fileManager: FileManager) -> URL {
  fileManager.temporaryDirectory
    .appendingPathComponent("vapor-app-shell-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
}
