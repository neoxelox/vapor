import Foundation
import Testing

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

  // The picker shows the language in use, which is one of its items, and
  // a choice of it is what writes the file.
  #expect(viewModel.availableLanguageCodes.contains(viewModel.state.effectiveLanguageCode))
  viewModel.setLanguage(viewModel.state.effectiveLanguageCode)
  #expect(configurationStore.load().language == "en")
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

  app.viewModel.saveIgnoreRuleSettings()
  #expect(app.store.load().preIgnoreRules == ["theirs/"])
  #expect(app.store.load().postIgnoreRules == ["mine/"])
}

/// The CLI refuses a file that does not parse, so the reads of the daemon
/// fail from the moment that it breaks until its repair.
@MainActor
@Test
func aFileThatBreaksWhileTheAppRunsShowsAsAnErrorAndNoProfileKeepsItsState() async throws {
  let app = try AppFixture(vaporJSON: "{}")
  app.controller.profileList = [
    SyncProfile(id: "home", name: "Home", providerKind: "filesystem", isEnabled: true)
  ]
  app.controller.statuses = [.sample(profiles: [.sample(id: "home")])]
  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()
  #expect(app.viewModel.state.syncState == .idle)
  #expect(app.viewModel.state.profiles.map(\.syncState) == [.idle])

  let refused = VaporCLIServiceError.commandFailed(
    arguments: ["service", "status"], exitCode: 1, standardError: "parse error")
  try app.writeConfiguration("{ \"useGitignore\": tru")
  // Not while an uninstall removes the file.
  app.viewModel.uninstallFlow = .removing
  app.viewModel.applyFailedReading(refused)
  #expect(!app.viewModel.state.hasConfigurationIssue)
  app.viewModel.uninstallFlow = .idle

  app.viewModel.applyFailedReading(refused)
  let state = app.viewModel.state
  #expect(state.configurationIssuePath == app.configurationURL.path)
  #expect(state.syncState == .error)
  #expect(state.syncDetail == state.configurationIssueReason)
  #expect(state.profiles.map(\.syncState) == [.checking])
  #expect(!state.daemonIsReachable, "a control has nobody to ask")

  // The same file again, and then its repair.
  app.viewModel.applyFailedReading(refused)
  #expect(app.viewModel.state.syncState == .error)
  try app.writeConfiguration("{}")
  app.viewModel.applyFailedReading(refused)
  #expect(!app.viewModel.state.hasConfigurationIssue)
  #expect(app.viewModel.state.syncState == .checking, "the read that follows says the state")
  await app.settle()
  #expect(app.viewModel.state.profiles.map(\.syncState) == [.idle])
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

private func makeTemporaryRoot(fileManager: FileManager) -> URL {
  fileManager.temporaryDirectory
    .appendingPathComponent("vapor-app-shell-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
}
