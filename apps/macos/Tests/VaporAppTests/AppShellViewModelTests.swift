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
}

@MainActor
@Test
func saveIgnoreRuleSettingsPersistsConfigurationAndRefreshesLifecycleFactory() throws {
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

  var refreshedConfigurations: [VaporConfiguration] = []
  let viewModel = AppShellViewModel(
    daemonLifecycleManager: .placeholder(),
    configurationStore: configurationStore,
    configuration: configuration,
    lifecycleManagerFactory: { configuration in
      refreshedConfigurations.append(configuration)
      return .placeholder()
    }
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
  #expect(refreshedConfigurations.count == 1)
  #expect(refreshedConfigurations[0].preIgnoreRules == ["tmp/", "!.keep"])
  #expect(refreshedConfigurations[0].postIgnoreRules == ["build/"])
}

@MainActor
@Test
func useGitignoreTogglePersistsConfigurationAndRefreshesLifecycleFactory() throws {
  let fileManager = FileManager.default
  let rootURL = makeTemporaryRoot(fileManager: fileManager)
  defer { try? fileManager.removeItem(at: rootURL) }

  let configurationStore = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )
  var refreshedConfigurations: [VaporConfiguration] = []
  let viewModel = AppShellViewModel(
    daemonLifecycleManager: .placeholder(),
    configurationStore: configurationStore,
    configuration: VaporConfiguration(useGitignore: true),
    lifecycleManagerFactory: { configuration in
      refreshedConfigurations.append(configuration)
      return .placeholder()
    }
  )

  viewModel.setUseGitignore(false)

  let persisted = configurationStore.load()
  #expect(persisted.useGitignore == false)
  #expect(viewModel.state.useGitignore == false)
  #expect(refreshedConfigurations.count == 1)
  #expect(refreshedConfigurations[0].useGitignore == false)
}

@MainActor
@Test
func useVaporignoreTogglePersistsConfigurationAndRefreshesLifecycleFactory() throws {
  let fileManager = FileManager.default
  let rootURL = makeTemporaryRoot(fileManager: fileManager)
  defer { try? fileManager.removeItem(at: rootURL) }

  let configurationStore = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )
  var refreshedConfigurations: [VaporConfiguration] = []
  let viewModel = AppShellViewModel(
    daemonLifecycleManager: .placeholder(),
    configurationStore: configurationStore,
    configuration: VaporConfiguration(useVaporignore: true),
    lifecycleManagerFactory: { configuration in
      refreshedConfigurations.append(configuration)
      return .placeholder()
    }
  )

  viewModel.setUseVaporignore(false)

  let persisted = configurationStore.load()
  #expect(persisted.useVaporignore == false)
  #expect(viewModel.state.useVaporignore == false)
  #expect(refreshedConfigurations.count == 1)
  #expect(refreshedConfigurations[0].useVaporignore == false)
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

private func makeTemporaryRoot(fileManager: FileManager) -> URL {
  fileManager.temporaryDirectory
    .appendingPathComponent("vapor-app-shell-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
}
