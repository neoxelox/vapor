import Foundation
import Testing

@testable import VaporCore

/// The user repairs the file by this text.
@Test
func theReasonOfAFileThatDoesNotParseSaysWhereInWords() throws {
  let rootURL = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  try FileManager.default.createDirectory(at: rootURL, withIntermediateDirectories: true)
  defer { try? FileManager.default.removeItem(at: rootURL) }
  let store = VaporConfigurationStore(environment: ["VAPOR_DIR": rootURL.path])
  let configurationURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)

  for text in ["{\n  \"useGitignore\": tru", "{\n  \"language\": \"en\",,\n}", "[]"] {
    try Data(text.utf8).write(to: configurationURL)
    let issue = try #require(store.loadResult().issue)
    let reason = issue.reason
    #expect(
      !["DecodingError", "NSCocoaErrorDomain", "Dictionary<"].contains(where: reason.contains))
    #expect((issue.sentence?.key == "config_issue_not_an_object") == (text == "[]"))
    if text.contains(",,") {
      #expect(reason.contains("line 2, column 20"))
    }
  }
}

/// The app asks with each read of the daemon, and reads the file only
/// after a yes.
@Test
func aFileHasChangedOnlyAfterSomebodyWroteItSinceTheLastRead() throws {
  let rootURL = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  try FileManager.default.createDirectory(at: rootURL, withIntermediateDirectories: true)
  defer { try? FileManager.default.removeItem(at: rootURL) }
  let store = VaporConfigurationStore(environment: ["VAPOR_DIR": rootURL.path])
  let configurationURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  #expect(!store.hasChangedSinceTheLastRead, "nothing was read yet")

  _ = store.loadResult()
  #expect(!store.hasChangedSinceTheLastRead, "there is still no file")
  // A new file, a write in place, one that takes the place of the file,
  // and the end of the file.
  try Data("{}".utf8).write(to: configurationURL)
  #expect(store.hasChangedSinceTheLastRead)
  _ = store.loadResult()
  #expect(!store.hasChangedSinceTheLastRead)
  func fileNumber() throws -> Int? {
    try FileManager.default.attributesOfItem(atPath: configurationURL.path)[.systemFileNumber]
      as? Int
  }
  let number = try #require(try fileNumber())
  try Data("[]".utf8).write(to: configurationURL)
  #expect(try fileNumber() == number, "the same file, and of the same size")
  #expect(store.hasChangedSinceTheLastRead)
  _ = store.loadResult()
  try Data(#"{"language": "en"}"#.utf8).write(to: configurationURL, options: .atomic)
  #expect(store.hasChangedSinceTheLastRead)
  _ = store.loadResult()
  try FileManager.default.removeItem(at: configurationURL)
  #expect(store.hasChangedSinceTheLastRead)
}

private let tooDeep =
  #"{"x": "# + String(repeating: "[", count: 127) + String(repeating: "]", count: 127) + "}"

/// Files that the core refuses, as `vapor service status` said of each,
/// with the line and the column that the app gives.
private let refusedFiles: [(text: String, line: Int, column: Int)] = [
  // The reader of macOS takes the first five.
  (#"{"useGitignore": false,}"#, 1, 24),
  (#"{"preIgnoreRules": ["a/",]}"#, 1, 26),
  ("{\n  \"useGitignore\": false,\n}", 3, 1),
  (tooDeep, 1, 133),
  ("{\u{0}\"\u{0}x\u{0}\"\u{0}:\u{0}1\u{0}}\u{0}", 1, 2),
  // It finds a bad number or text in a key of another type late.
  (#"{"useGitignore": 01}"#, 1, 19),
  (#"{"useGitignore": "\q"}"#, 1, 20),
  (#"{"x": 1,, "y": 2}"#, 1, 9),
  (#"{,"x": 1}"#, 1, 2),
  (#"{"x": [,]}"#, 1, 8),
  (#"{"x" 1}"#, 1, 6),
  (#"{"x": 1 "y": 2}"#, 1, 9),
  (#"{"x": 1"#, 1, 8),
  (#"{"x": 1} {}"#, 1, 10),
  (#"{x: 1}"#, 1, 2),
  ("{'x': 1}", 1, 2),
  (#"{"x": 1 /* c */}"#, 1, 9),
  (#"{"x": 1.}"#, 1, 9),
  (#"{"x": .5}"#, 1, 7),
  (#"{"x": +1}"#, 1, 7),
  (#"{"x": 1e}"#, 1, 9),
  (#"{"x": 1e999}"#, 1, 7),
  (#"{"x": NaN}"#, 1, 7),
  (#"{"x": True}"#, 1, 7),
  ("{\"x\": \"a\nb\"}", 1, 9),
  ("{\"x\": \"\u{1F}\"}", 1, 8),
  (#"{"x": "\ud800"}"#, 1, 14),
  (#"{"x": "\ud800\ud800"}"#, 1, 9),
  (#"{"x": "\ud800\u0041"}"#, 1, 9),
  (#"{"x": "\udc00"}"#, 1, 9),
  // An editor counts the picture as one.
  ("{\"x\": \"😀\",}", 1, 11),
  ("\u{FEFF}\u{FEFF}{}", 1, 1),
]

/// The app calls a file broken exactly when the core does.
@Test(arguments: refusedFiles)
func aFileThatTheCoreRefusesIsBrokenForTheAppToo(text: String, line: Int, column: Int) throws {
  let (store, configurationURL, root) = try storeWith(Data(text.utf8))
  defer { try? FileManager.default.removeItem(at: root) }

  let result = store.loadResult()
  #expect(result.isUnreadable)
  #expect(
    result.issue?.sentence
      == CatalogSentence("config_issue_not_json_format", String(line), String(column)))
  #expect(!store.hasChangedSinceTheLastRead, "the same file is not read again")
  #expect(throws: VaporConfigurationStoreError.self) {
    try store.save(VaporConfiguration(), keys: ["language"])
  }
  #expect(throws: VaporConfigurationStoreError.self) {
    try store.saveField("cpuPercent", of: "resourceLimits", as: .integer(20))
  }
  #expect(try Data(contentsOf: configurationURL) == Data(text.utf8))
}

@Test
func aFileThatIsNoTextIsBroken() throws {
  for data in [
    Data([0xFF, 0xFE]) + Data("{}".utf8), Data(#"{"x": ""#.utf8) + Data([0xFF]) + Data(#""}"#.utf8),
  ] {
    let (store, _, root) = try storeWith(data)
    defer { try? FileManager.default.removeItem(at: root) }
    #expect(store.loadResult().issue?.sentence == CatalogSentence("config_issue_not_utf8"))
  }
}

/// A save keeps the value that the daemon uses, and the one of macOS would
/// be the other one.
@Test
func theLastOfTwoEqualKeysCounts() throws {
  let text = #"{"useGitignore": true, "trash": {"a": 1}, "useGitignore": false, "trash": {"b": 2}}"#
  let (store, configurationURL, root) = try storeWith(Data(text.utf8))
  defer { try? FileManager.default.removeItem(at: root) }

  let loaded = store.load()
  #expect(!loaded.useGitignore)
  #expect(loaded.additionalKeys["trash"] == .object(["b": .integer(2)]))
  try store.save(loaded, keys: ["language"])
  let written = try #require(
    JSONSerialization.jsonObject(with: Data(contentsOf: configurationURL)) as? [String: Any])
  #expect(written["useGitignore"] as? Bool == false)
  #expect(written["trash"] as? [String: Int] == ["b": 2])
}

/// The core takes 127 levels, of both kinds together.
@Test
func aFileAtTheLimitOfTheCoreIsRead() throws {
  let levels = String(repeating: #"[{"a":"#, count: 63)
  let text = #"{"x": "# + levels + "1" + String(repeating: "}]", count: 63) + "}"
  let (store, _, root) = try storeWith(Data(text.utf8))
  defer { try? FileManager.default.removeItem(at: root) }
  #expect(store.loadResult().issue == nil)
}

/// Nothing but a byte order mark or white space is an empty file.
@Test(arguments: ["", "\u{FEFF}", "\u{FEFF} \r\n\t"])
func aFileWithNoTextHoldsTheDefaults(text: String) throws {
  let (store, _, root) = try storeWith(Data(text.utf8))
  defer { try? FileManager.default.removeItem(at: root) }
  #expect(store.loadResult().issue == nil)
  try store.save(VaporConfiguration(language: "de"), keys: ["language"])
  #expect(store.load().language == "de")
}

@Test
func eachValueOfAGoodFileIsRead() throws {
  let text =
    "\u{FEFF}{ \"language\": \"\\u00e9\\ud83d\\ude00\\n\\/é\",\r\n\t\"x\": [null, true, -1.5E+2, 0, \"\u{7F}\", {}] }\n"
  let (store, _, root) = try storeWith(Data(text.utf8))
  defer { try? FileManager.default.removeItem(at: root) }

  let result = store.loadResult()
  #expect(result.issue == nil)
  #expect(result.configuration.language == "é😀\n/é")
  #expect(
    result.configuration.additionalKeys["x"]
      == .array([.null, .bool(true), .number(-150), .integer(0), .string("\u{7F}"), .object([:])]))
}

/// The daemon ignores a number with a point or an exponent for a setting
/// that counts, and the app must not show it as the one in use.
@Test
func aWholeNumberIsOneThatIsWrittenWhole() throws {
  let largest = String(UInt64.max)
  for (written, limit) in [
    ("250", 250), ("-7", -7), (String(Int.max), Int.max), ("1e3", nil), ("1000.0", nil),
    ("-0", nil),
    ("9223372036854775808", nil),
  ] as [(String, Int?)] {
    let text = #"{"timelineLimit": "# + written + #", "x": "# + largest + "}"
    let (store, configurationURL, root) = try storeWith(Data(text.utf8))
    defer { try? FileManager.default.removeItem(at: root) }

    let loaded = store.load()
    #expect(loaded.timelineLimit == limit ?? VaporConstants.Defaults.timelineLimit, "\(written)")
    #expect(loaded.invalidKeys == (limit == nil ? ["timelineLimit"] : []), "\(written)")
    try store.save(loaded, keys: ["language"])
    let saved = try String(contentsOf: configurationURL, encoding: .utf8)
    #expect(saved.contains(#""x" : "# + largest), "a save keeps each digit")
  }
}

/// A store over a runtime directory of its own, with `data` as its file.
private func storeWith(_ data: Data) throws -> (VaporConfigurationStore, URL, URL) {
  let rootURL = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  try FileManager.default.createDirectory(at: rootURL, withIntermediateDirectories: true)
  let configurationURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  try data.write(to: configurationURL)
  return (
    VaporConfigurationStore(environment: ["VAPOR_DIR": rootURL.path]), configurationURL, rootURL
  )
}

/// The file is there and does not open, which can end with no change of
/// the file.
@Test
func aReadThatCouldNotOpenTheFileIsTriedAgain() throws {
  let rootURL = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  // A folder in the place of the file has a version and does not open.
  let configurationURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  try FileManager.default.createDirectory(at: configurationURL, withIntermediateDirectories: true)
  defer { try? FileManager.default.removeItem(at: rootURL) }
  let store = VaporConfigurationStore(environment: ["VAPOR_DIR": rootURL.path])

  let result = store.loadResult()
  #expect(result.isUnreadable)
  #expect(store.hasChangedSinceTheLastRead)
}

@Test
func aLoadWithNoFileGivesTheDefaultsAndWritesNothing() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  defer { try? fileManager.removeItem(at: rootURL) }
  let store = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )

  let result = store.loadResult()

  #expect(result.configuration == VaporConfiguration())
  #expect(result.configuration.localRoot == nil, "a root exists only when the user set it")
  #expect(result.issue == nil)
  #expect(!fileManager.fileExists(atPath: rootURL.path))
}

@Test
func aSaveIntoNoFileWritesTheChangedKeyAlone() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  defer { try? fileManager.removeItem(at: rootURL) }
  let store = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )
  var configuration = store.load()

  configuration.useGitignore = false
  try store.save(configuration, keys: [VaporConstants.ConfigKeys.useGitignore])

  let written =
    try JSONSerialization.jsonObject(
      with: Data(
        contentsOf: VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL))
    ) as! [String: Any]
  #expect(written.keys.sorted() == ["useGitignore"])
  #expect(written["useGitignore"] as? Bool == false)
  // Every other setting keeps its default, which a later build can
  // change.
  #expect(store.load().preIgnoreRules == VaporConfiguration.defaultPreIgnoreRules)
}

// The `autoLaunch` key in `vapor.json` is owned by the Rust lifecycle
// core (`JsonFileAutoLaunchSettingStore`, covered in
// core/lifecycle); Swift only reads it as part of the configuration.

@Test
func loadDefaultsMissingKeysWithoutDroppingOtherSavedValues() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  let store = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )

  try fileManager.createDirectory(at: rootURL, withIntermediateDirectories: true)
  let configurationURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  let partialConfiguration = try JSONSerialization.data(
    withJSONObject: [
      "useGitignore": false,
      "localRoot": "~/Projects/Vapor",
      "postIgnoreRules": ["*.bak"],
      "timelineLimit": 42,
    ],
    options: [.sortedKeys]
  )
  try partialConfiguration.write(to: configurationURL, options: .atomic)

  let configuration = store.load()

  #expect(configuration.autoLaunch == true)
  #expect(configuration.useGitignore == false)
  #expect(configuration.localRoot == "~/Projects/Vapor")
  #expect(configuration.postIgnoreRules == ["*.bak"])
  #expect(configuration.language == "en")
  #expect(configuration.timelineLimit == 42)

  try fileManager.removeItem(at: rootURL)
}

@Test
func loadResultPreservesMalformedConfigurationFileAndReportsIssue() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  let store = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )

  try fileManager.createDirectory(at: rootURL, withIntermediateDirectories: true)
  let configurationURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  let malformedContents = "{\n  \"autoLaunch\": true,\n  \"useGitignore\":\n".data(using: .utf8)!
  try malformedContents.write(to: configurationURL, options: .atomic)

  let result = store.loadResult()

  #expect(result.configuration == VaporConfiguration())
  #expect(result.issue?.configPath == configurationURL.path)
  #expect(result.issue?.reason.isEmpty == false)
  #expect((try Data(contentsOf: configurationURL)) == malformedContents)

  try fileManager.removeItem(at: rootURL)
}

@Test
func oneInvalidValueFallsBackAloneAndASaveTouchesOnlyItsKey() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  try fileManager.createDirectory(at: rootURL, withIntermediateDirectories: true)
  defer { try? fileManager.removeItem(at: rootURL) }
  let configurationURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  // Ignore rules in the older one-string shape, next to keys the app
  // does not model.
  let written = """
    {
      "localRoot": "~/Work",
      "preIgnoreRules": "node_modules/\\nbuild/",
      "provider": "gdrive",
      "deviceId": "mac-studio"
    }
    """
  try written.data(using: .utf8)!.write(to: configurationURL)
  let store = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )

  let result = store.loadResult()
  #expect(result.configuration.localRoot == "~/Work")
  #expect(result.configuration.preIgnoreRules == VaporConfiguration.defaultPreIgnoreRules)
  #expect(result.issue?.reason.contains("preIgnoreRules") == true)

  var configuration = result.configuration
  configuration.useGitignore = false
  try store.save(configuration, keys: [VaporConstants.ConfigKeys.useGitignore])
  let saved = store.loadResult()
  // The save touched one key: the invalid value is still the user's to
  // fix, and the banner still names it.
  #expect(saved.issue?.reason.contains("preIgnoreRules") == true)
  #expect(saved.configuration.useGitignore == false)
  #expect(saved.configuration.localRoot == "~/Work")
  #expect(saved.configuration.deviceId == "mac-studio")
  #expect(
    saved.configuration.additionalKeys[VaporConstants.ConfigKeys.provider] == .string("gdrive"))
}

@Test
func aSaveNeverOverwritesAFileThatDoesNotParse() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  try fileManager.createDirectory(at: rootURL, withIntermediateDirectories: true)
  defer { try? fileManager.removeItem(at: rootURL) }
  let configurationURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  let broken = "{ \"provider\": \"gdrive\",".data(using: .utf8)!
  try broken.write(to: configurationURL)
  let store = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )

  #expect(throws: VaporConfigurationStoreError.self) {
    try store.save(VaporConfiguration(), keys: [VaporConstants.ConfigKeys.useGitignore])
  }
  #expect((try Data(contentsOf: configurationURL)) == broken)
}

@Test
func loadSaveRoundTripPreservesRuntimeOwnedKeysAndDeviceId() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  try fileManager.createDirectory(at: rootURL, withIntermediateDirectories: true)
  let configurationURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)

  // A vapor.json shaped by the Rust runtime: runtime keys the app does
  // not model first-class must survive an app-side save untouched.
  let daemonWritten = """
    {
      "language": "en",
      "deviceId": "mac-studio-01",
      "provider": "gdrive",
      "syncMode": "pull-only",
      "profiles": [{"id": "work", "localRoot": "~/Work"}],
      "resourceLimits": {"cpuPercent": 20},
      "idleBoost": {"enabled": false}
    }
    """
  try daemonWritten.data(using: .utf8)!.write(to: configurationURL)

  let store = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )
  var configuration = store.load()
  #expect(configuration.deviceId == "mac-studio-01")
  #expect(
    configuration.additionalKeys[VaporConstants.ConfigKeys.provider] == .string("gdrive"))
  #expect(configuration.additionalKeys[VaporConstants.ConfigKeys.syncMode] == .string("pull-only"))

  // The app edits one of its own settings and saves.
  configuration.autoLaunch = false
  try store.save(configuration, keys: [VaporConstants.ConfigKeys.autoLaunch])

  let reloaded =
    try JSONSerialization.jsonObject(
      with: Data(contentsOf: configurationURL)
    ) as! [String: Any]
  #expect(reloaded["autoLaunch"] as? Bool == false)
  #expect(reloaded["deviceId"] as? String == "mac-studio-01")
  #expect(reloaded["provider"] as? String == "gdrive")
  #expect(reloaded["syncMode"] as? String == "pull-only")
  #expect((reloaded["profiles"] as? [[String: Any]])?.first?["id"] as? String == "work")
  #expect((reloaded["resourceLimits"] as? [String: Any])?["cpuPercent"] as? Double == 20)
  #expect((reloaded["idleBoost"] as? [String: Any])?["enabled"] as? Bool == false)

  try fileManager.removeItem(at: rootURL)
}

@Test
func saveMergesOntoDiskAndPreservesDaemonOwnedKeys() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory
    .appendingPathComponent("vapor-config-merge-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  try fileManager.createDirectory(at: rootURL, withIntermediateDirectories: true)
  defer { try? fileManager.removeItem(at: rootURL) }

  let store = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )
  // App loads its snapshot at launch.
  var appConfig = store.load()

  // Meanwhile the daemon/CLI writes daemon-owned keys straight to disk.
  let configURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  let daemonWritten = """
    {
      "autoLaunch": true,
      "deviceId": "device-xyz",
      "syncMode": "pull-only",
      "provider": "gdrive"
    }
    """
  try Data(daemonWritten.utf8).write(to: configURL)

  // The app saves its (stale) snapshot after a settings toggle.
  appConfig.useGitignore = false
  try store.save(appConfig, keys: [VaporConstants.ConfigKeys.useGitignore])

  let reloaded = store.load()
  // The app-modeled change applied...
  #expect(reloaded.useGitignore == false)
  // ...and the daemon-owned keys survived (not clobbered by the stale
  // snapshot).
  #expect(reloaded.deviceId == "device-xyz")
  #expect(reloaded.additionalKeys["syncMode"] == .string("pull-only"))
  #expect(reloaded.additionalKeys["provider"] == .string("gdrive"))
}

@Test
func aSettingChangedWithTheCLIAfterLaunchSurvivesAnAppSave() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  try fileManager.createDirectory(at: rootURL, withIntermediateDirectories: true)
  defer { try? fileManager.removeItem(at: rootURL) }
  let store = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )
  var appConfig = store.load()

  // After launch: `vapor service uninstall` and `vapor config set`.
  let configURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  let changed = """
    {"autoLaunch": false, "postIgnoreRules": ["private/"], "cloudRoot": "/Work"}
    """
  try Data(changed.utf8).write(to: configURL)

  appConfig.language = "es"
  try store.save(appConfig, keys: [VaporConstants.ConfigKeys.language])

  let reloaded = store.load()
  #expect(reloaded.language == "es")
  #expect(reloaded.autoLaunch == false)
  #expect(reloaded.postIgnoreRules == ["private/"])
  #expect(reloaded.cloudRoot == "/Work")
}

@Test
func anEmptyFileIsTheDefaultsAndCanBeSavedOver() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  try fileManager.createDirectory(at: rootURL, withIntermediateDirectories: true)
  defer { try? fileManager.removeItem(at: rootURL) }
  let configURL = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  try Data("  \n".utf8).write(to: configURL)
  let store = VaporConfigurationStore(
    fileManager: fileManager,
    environment: ["VAPOR_DIR": rootURL.path]
  )

  let result = store.loadResult()
  #expect(result.issue == nil)
  #expect(result.configuration == VaporConfiguration())
  var configuration = result.configuration
  configuration.useVaporignore = false
  try store.save(configuration, keys: [VaporConstants.ConfigKeys.useVaporignore])
  #expect(store.load().useVaporignore == false)
}
