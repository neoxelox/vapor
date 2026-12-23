import Foundation

/// Minimal JSON tree used to round-trip `vapor.json` keys the app does
/// not model first-class (profiles, resource budgets, provider config
/// owned by the Rust runtime). Mirrors AGENTS.md §8.6: the Rust side is
/// the source of truth; the app must never destroy keys it does not
/// understand.
public enum JSONValue: Codable, Equatable, Sendable {
  case null
  case bool(Bool)
  /// A number that is written whole. The core takes no other one for a
  /// setting that counts: `1000.0` and `1e3` are of the wrong type there.
  case integer(Int)
  /// A whole number above the largest `Int`, so that a save keeps it.
  case large(UInt64)
  case number(Double)
  case string(String)
  case array([JSONValue])
  case object([String: JSONValue])

  public init(from decoder: any Decoder) throws {
    let container = try decoder.singleValueContainer()
    if container.decodeNil() {
      self = .null
    } else if let value = try? container.decode(Bool.self) {
      self = .bool(value)
    } else if let value = try? container.decode(Int.self) {
      self = .integer(value)
    } else if let value = try? container.decode(UInt64.self) {
      self = .large(value)
    } else if let value = try? container.decode(Double.self) {
      self = .number(value)
    } else if let value = try? container.decode(String.self) {
      self = .string(value)
    } else if let value = try? container.decode([JSONValue].self) {
      self = .array(value)
    } else if let value = try? container.decode([String: JSONValue].self) {
      self = .object(value)
    } else {
      throw DecodingError.dataCorruptedError(
        in: container,
        debugDescription: "Unsupported JSON value"
      )
    }
  }

  public func encode(to encoder: any Encoder) throws {
    var container = encoder.singleValueContainer()
    switch self {
    case .null: try container.encodeNil()
    case .bool(let value): try container.encode(value)
    case .integer(let value): try container.encode(value)
    case .large(let value): try container.encode(value)
    case .number(let value): try container.encode(value)
    case .string(let value): try container.encode(value)
    case .array(let value): try container.encode(value)
    case .object(let value): try container.encode(value)
    }
  }

  fileprivate var bool: Bool? {
    if case .bool(let value) = self { value } else { nil }
  }

  fileprivate var integer: Int? {
    if case .integer(let value) = self { value } else { nil }
  }

  fileprivate var string: String? {
    if case .string(let value) = self { value } else { nil }
  }

  fileprivate var strings: [String]? {
    guard case .array(let values) = self else {
      return nil
    }
    let strings = values.compactMap(\.string)
    return strings.count == values.count ? strings : nil
  }
}

public struct VaporConfiguration: Codable, Equatable, Sendable {
  public var autoLaunch: Bool
  public var useGitignore: Bool
  public var useVaporignore: Bool
  /// The two roots of the profile the top-level keys describe, or
  /// `nil` while the user has not set them. Neither has a default: a
  /// profile exists only when the user chose both, so the app never
  /// writes a root it did not read.
  public var localRoot: String?
  public var cloudRoot: String?
  /// Ignore rules in `.gitignore` syntax, one rule per entry.
  public var preIgnoreRules: [String]
  public var postIgnoreRules: [String]
  public var language: String
  public var timelineLimit: Int
  /// Stable per-device identifier. Generated and persisted by
  /// the daemon; the app only preserves and displays it, so `nil`
  /// simply means the daemon has not run yet.
  public var deviceId: String?
  /// Top-level `vapor.json` keys the app does not model (for example
  /// `provider`, `syncMode`, `profiles`, `resourceLimits`,
  /// `idleBoost`). Preserved verbatim across load/save so an app-side
  /// settings write can never destroy runtime configuration.
  public var additionalKeys: [String: JSONValue]
  /// Modelled keys whose value had the wrong type and fell back to the
  /// default, the way the daemon reads the file: one bad value never
  /// costs the rest of the configuration. Not written back.
  public var invalidKeys: [String] = []

  /// The configured provider kind. The app does not model `provider`
  /// as a first-class field (it lives in `additionalKeys` so app-side
  /// saves preserve it verbatim); this read-only view feeds the UI.
  /// The command that moves the first profile into the `profiles` list
  /// takes the top-level `provider` out of the file, so with none the
  /// first enabled entry of the list names it.
  public var providerKind: String {
    if let value = Self.nonBlankString(additionalKeys[VaporConstants.ConfigKeys.provider]) {
      return value
    }
    if case .array(let entries) = additionalKeys[VaporConstants.ConfigKeys.profiles],
      let first = entries.first(where: Self.isEnabledEntry),
      case .object(let entry) = first,
      let value = Self.nonBlankString(entry[VaporConstants.ProfileKeys.provider])
    {
      return value
    }
    return VaporConstants.Provider.defaultKind
  }

  private static func nonBlankString(_ value: JSONValue?) -> String? {
    guard case .string(let text) = value,
      !text.trimmingCharacters(in: .whitespaces).isEmpty
    else { return nil }
    return text
  }

  /// An entry of `profiles` runs unless it says `"enabled": false`.
  private static func isEnabledEntry(_ entry: JSONValue) -> Bool {
    guard case .object(let fields) = entry else { return false }
    return fields[VaporConstants.ProfileKeys.enabled] != .bool(false)
  }

  public static let defaultPreIgnoreRules = VaporConstants.Defaults.preIgnoreRules
  public static let defaultPostIgnoreRules = VaporConstants.Defaults.postIgnoreRules
  public static let defaultLanguage = VaporConstants.Defaults.language

  /// The settings editor shows one rule per line.
  public static func editorText(for rules: [String]) -> String {
    rules.joined(separator: "\n")
  }

  /// The rules an editor text holds: one per line, trimmed, blank
  /// lines dropped.
  public static func rules(fromEditorText text: String) -> [String] {
    trimmed(text.split(whereSeparator: \.isNewline).map(String.init))
  }

  /// The rules of a list as the daemon reads them: trimmed, and none
  /// that is blank. Two lists that give the same here are the same rules.
  public static func trimmed(_ rules: [String]) -> [String] {
    rules
      .map { $0.trimmingCharacters(in: .whitespaces) }
      .filter { !$0.isEmpty }
  }

  public init(
    autoLaunch: Bool = VaporConstants.Defaults.autoLaunch,
    useGitignore: Bool = VaporConstants.Defaults.useGitignore,
    useVaporignore: Bool = VaporConstants.Defaults.useVaporignore,
    localRoot: String? = nil,
    cloudRoot: String? = nil,
    preIgnoreRules: [String] = defaultPreIgnoreRules,
    postIgnoreRules: [String] = defaultPostIgnoreRules,
    language: String = defaultLanguage,
    timelineLimit: Int = VaporConstants.Defaults.timelineLimit,
    deviceId: String? = nil,
    additionalKeys: [String: JSONValue] = [:]
  ) {
    self.autoLaunch = autoLaunch
    self.useGitignore = useGitignore
    self.useVaporignore = useVaporignore
    self.localRoot = localRoot
    self.cloudRoot = cloudRoot
    self.preIgnoreRules = preIgnoreRules
    self.postIgnoreRules = postIgnoreRules
    self.language = Self.normalizedLanguage(language)
    self.timelineLimit = timelineLimit
    self.deviceId = deviceId
    self.additionalKeys = additionalKeys
  }

  enum CodingKeys: String, CodingKey, CaseIterable {
    case autoLaunch
    case useGitignore
    case useVaporignore
    case localRoot
    case cloudRoot
    case preIgnoreRules
    case postIgnoreRules
    case language
    case timelineLimit
    case deviceId
  }

  /// Free-form key for the unknown-key passthrough containers.
  private struct DynamicCodingKey: CodingKey {
    let stringValue: String
    var intValue: Int? { nil }
    init(stringValue: String) { self.stringValue = stringValue }
    init?(intValue: Int) { nil }
  }

  public init(from decoder: any Decoder) throws {
    self.init(document: try [String: JSONValue](from: decoder))
  }

  init(document: [String: JSONValue]) {
    // Everything the struct does not model is captured verbatim so a
    // later save cannot destroy runtime-owned configuration.
    let knownKeys = Set(CodingKeys.allCases.map(\.stringValue))
    var invalidKeys: [String] = []
    func value<T>(_ key: CodingKeys, _ type: (JSONValue) -> T?) -> T? {
      guard let written = document[key.stringValue], written != .null else {
        return nil
      }
      let value = type(written)
      if value == nil {
        invalidKeys.append(key.stringValue)
      }
      return value
    }
    self.init(
      autoLaunch: value(.autoLaunch, \.bool) ?? VaporConstants.Defaults.autoLaunch,
      useGitignore: value(.useGitignore, \.bool) ?? VaporConstants.Defaults.useGitignore,
      useVaporignore: value(.useVaporignore, \.bool) ?? VaporConstants.Defaults.useVaporignore,
      localRoot: value(.localRoot, \.string),
      cloudRoot: value(.cloudRoot, \.string),
      preIgnoreRules: value(.preIgnoreRules, \.strings) ?? Self.defaultPreIgnoreRules,
      postIgnoreRules: value(.postIgnoreRules, \.strings) ?? Self.defaultPostIgnoreRules,
      language: value(.language, \.string) ?? Self.defaultLanguage,
      timelineLimit: value(.timelineLimit, \.integer) ?? VaporConstants.Defaults.timelineLimit,
      deviceId: value(.deviceId, \.string),
      additionalKeys: document.filter { !knownKeys.contains($0.key) }
    )
    self.invalidKeys = invalidKeys
  }

  public func encode(to encoder: any Encoder) throws {
    var container = encoder.container(keyedBy: CodingKeys.self)
    try container.encode(autoLaunch, forKey: .autoLaunch)
    try container.encode(useGitignore, forKey: .useGitignore)
    try container.encode(useVaporignore, forKey: .useVaporignore)
    try container.encodeIfPresent(localRoot, forKey: .localRoot)
    try container.encodeIfPresent(cloudRoot, forKey: .cloudRoot)
    try container.encode(preIgnoreRules, forKey: .preIgnoreRules)
    try container.encode(postIgnoreRules, forKey: .postIgnoreRules)
    try container.encode(language, forKey: .language)
    try container.encode(timelineLimit, forKey: .timelineLimit)
    // The daemon owns device-id generation; the app writes the key only
    // when one already exists.
    try container.encodeIfPresent(deviceId, forKey: .deviceId)
    var dynamic = encoder.container(keyedBy: DynamicCodingKey.self)
    for (key, value) in additionalKeys {
      try dynamic.encode(value, forKey: DynamicCodingKey(stringValue: key))
    }
  }

  private static func normalizedLanguage(_ language: String) -> String {
    let normalized = language.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    return normalized.isEmpty ? defaultLanguage : normalized
  }
}

public enum VaporConfigurationStoreError: Error, CustomStringConvertible {
  /// `vapor.json` exists but is not a JSON object the app can read.
  case unreadableFile(String)
  /// A group of `vapor.json` is not an object: the path, then the key.
  case notAGroup(String, String)

  public var description: String {
    switch self {
    case .unreadableFile(let path):
      return "\(path) cannot be read; fix or remove it before changing settings"
    case .notAGroup(let path, let group):
      return "`\(group)` in \(path) is not an object; fix or remove it before changing settings"
    }
  }
}

public struct VaporConfigurationLoadIssue: Equatable, Sendable {
  public let configPath: String
  /// For the log, in English.
  public let reason: String
  /// The same for the user. `nil` when the words are those of macOS.
  public var sentence: CatalogSentence?
}

public struct VaporConfigurationLoadResult: Equatable, Sendable {
  public let configuration: VaporConfiguration
  public let issue: VaporConfigurationLoadIssue?

  /// No part of the file could be used, so `configuration` holds the
  /// defaults and nothing of the user.
  public var isUnreadable: Bool {
    issue != nil && configuration.invalidKeys.isEmpty
  }
}

public final class VaporConfigurationStore {
  private let fileManager: FileManager
  private let environment: [String: String]
  private let logger: StructuredLogger
  private let encoder = JSONEncoder()
  private let decoder = JSONDecoder()
  private enum LastRead: Equatable {
    case never
    case of(FileVersion)
    /// The file did not open, which can end with no change of the file.
    case failed(reason: String)
  }
  private var lastRead = LastRead.never

  public init(
    fileManager: FileManager = .default,
    environment: [String: String] = ProcessInfo.processInfo.environment,
    logger: StructuredLogger = StructuredLogger(component: "config")
  ) {
    self.fileManager = fileManager
    self.environment = environment
    self.logger = logger

    encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
  }

  public func load() -> VaporConfiguration {
    loadResult().configuration
  }

  /// Whether the file changed since this store read it: a user or a
  /// command wrote it, or the store itself did. A read that could not
  /// open the file counts as none. It costs one look at the file and
  /// reads nothing.
  public var hasChangedSinceTheLastRead: Bool {
    switch lastRead {
    case .never:
      return false
    case .of(let version):
      return version != FileVersion(of: configurationURL)
    case .failed:
      return true
    }
  }

  private var configurationURL: URL {
    VaporPaths.configurationFileURL(vaporDirectoryURL: resolveVaporDirectoryURL())
  }

  public func loadResult() -> VaporConfigurationLoadResult {
    let configurationURL = configurationURL
    let readBefore = lastRead
    // Before the read: a change that comes while it runs shows as another
    // version later.
    lastRead = .of(FileVersion(of: configurationURL))

    // A read writes nothing. A value in the file wins over a default,
    // so a default that is written down would hide the better one of a
    // later build.
    guard fileManager.fileExists(atPath: configurationURL.path) else {
      return VaporConfigurationLoadResult(configuration: VaporConfiguration(), issue: nil)
    }

    do {
      let text = try CoreJSON.text(of: Data(contentsOf: configurationURL))
      // An empty file is the defaults, as the daemon and the CLI read it.
      if Self.isBlank(text) {
        return VaporConfigurationLoadResult(configuration: VaporConfiguration(), issue: nil)
      }
      let configuration = VaporConfiguration(document: try Self.document(of: text))
      guard configuration.invalidKeys.isEmpty else {
        let keys = configuration.invalidKeys.map { "`\($0)`" }.joined(separator: ", ")
        logger.error(
          "Ignoring invalid vapor configuration values; using their defaults",
          metadata: ["config_path": configurationURL.path, "keys": keys]
        )
        return VaporConfigurationLoadResult(
          configuration: configuration,
          issue: VaporConfigurationLoadIssue(
            configPath: configurationURL.path,
            reason: "ignoring invalid \(keys); using the default",
            sentence: CatalogSentence("config_issue_invalid_keys_format", keys)
          )
        )
      }
      return VaporConfigurationLoadResult(configuration: configuration, issue: nil)
    } catch {
      let reason = Self.reason(for: error)
      let sentence = Self.sentence(for: error)
      if sentence == nil {
        lastRead = .failed(reason: reason)
      }
      // A file that does not open is read again and again.
      if lastRead != readBefore {
        logger.error(
          "Failed to load vapor configuration; preserving the file and using none of it",
          metadata: ["config_path": configurationURL.path, "error": reason]
        )
      }
      let issue = VaporConfigurationLoadIssue(
        configPath: configurationURL.path, reason: reason, sentence: sentence)
      return VaporConfigurationLoadResult(configuration: VaporConfiguration(), issue: issue)
    }
  }

  /// What is wrong with the file, for the log.
  private static func reason(for error: any Error) -> String {
    switch error {
    case let place as CoreJSON.Failure:
      return "the file is not valid JSON at line \(place.line), column \(place.column)"
    case is CoreJSON.NotUTF8:
      return "the file is not UTF-8"
    case is NotAnObject:
      return "the file is not a JSON object"
    default:
      return error.localizedDescription
    }
  }

  /// The same for the user who repairs the file. `nil` for a file that did
  /// not open, where macOS has the words. A value of the wrong type is no
  /// error of the file, except for the whole of it.
  private static func sentence(for error: any Error) -> CatalogSentence? {
    switch error {
    case let place as CoreJSON.Failure:
      return CatalogSentence(
        "config_issue_not_json_format", String(place.line), String(place.column))
    case is CoreJSON.NotUTF8:
      return CatalogSentence("config_issue_not_utf8")
    case is NotAnObject:
      return CatalogSentence("config_issue_not_an_object")
    default:
      return nil
    }
  }

  /// Writes `keys` from `configuration` onto `vapor.json` as it is now,
  /// under the lock every writer of the file takes. Every other key
  /// keeps the value on disk: settings changed with `vapor config set`
  /// or `vapor service` since the app read the file, keys the app does
  /// not model, and values it could not read. The daemon owns
  /// `deviceId`, so it is never written here. A file that does not parse
  /// is the user's to fix and is never overwritten.
  public func save(_ configuration: VaporConfiguration, keys: Set<String>) throws {
    let vaporDirectoryURL = resolveVaporDirectoryURL()
    try VaporPaths.prepareRuntimeDirectories(
      vaporDirectoryURL: vaporDirectoryURL,
      fileManager: fileManager
    )
    let configurationURL = VaporPaths.configurationFileURL(vaporDirectoryURL: vaporDirectoryURL)
    try withConfigurationLock(configurationURL) {
      var document = try readDocument(at: configurationURL)
      let encoded = try decoder.decode(
        [String: JSONValue].self, from: try encoder.encode(configuration))
      for key in keys where key != VaporConstants.ConfigKeys.deviceId {
        document[key] = encoded[key]
      }
      var data = try encoder.encode(document)
      data.append(contentsOf: Array("\n".utf8))
      try data.write(to: configurationURL, options: .atomic)
      try VaporPaths.ensurePrivateFile(at: configurationURL, fileManager: fileManager)
    }
    logger.info(
      "Persisted vapor configuration",
      metadata: [
        "config_path": configurationURL.path,
        "keys": keys.sorted().joined(separator: ","),
      ]
    )
  }

  /// Writes one field of a group of `vapor.json`, such as
  /// `trash.retentionDays`, under the same lock, and returns the group as
  /// written. The other fields of the group and every other key keep the
  /// value on disk. `nil` removes the field, which then takes its
  /// default. A group that is not an object is the user's to fix and is
  /// never overwritten.
  @discardableResult
  public func saveField(_ field: String, of group: String, as value: JSONValue?) throws
    -> JSONValue
  {
    let vaporDirectoryURL = resolveVaporDirectoryURL()
    try VaporPaths.prepareRuntimeDirectories(
      vaporDirectoryURL: vaporDirectoryURL,
      fileManager: fileManager
    )
    let configurationURL = VaporPaths.configurationFileURL(vaporDirectoryURL: vaporDirectoryURL)
    var written = JSONValue.null
    try withConfigurationLock(configurationURL) {
      var document = try readDocument(at: configurationURL)
      var fields: [String: JSONValue]
      switch document[group] {
      case nil:
        fields = [:]
      case .object(let existing):
        fields = existing
      default:
        throw VaporConfigurationStoreError.notAGroup(configurationURL.path, group)
      }
      fields[field] = value
      written = .object(fields)
      document[group] = written
      var data = try encoder.encode(document)
      data.append(contentsOf: Array("\n".utf8))
      try data.write(to: configurationURL, options: .atomic)
      try VaporPaths.ensurePrivateFile(at: configurationURL, fileManager: fileManager)
    }
    logger.info(
      "Persisted vapor configuration",
      metadata: ["config_path": configurationURL.path, "keys": "\(group).\(field)"]
    )
    return written
  }

  /// The file as a JSON object: empty when it is missing or blank.
  private func readDocument(at configurationURL: URL) throws -> [String: JSONValue] {
    guard fileManager.fileExists(atPath: configurationURL.path) else {
      return [:]
    }
    let data = try Data(contentsOf: configurationURL)
    guard let text = try? CoreJSON.text(of: data) else {
      throw VaporConfigurationStoreError.unreadableFile(configurationURL.path)
    }
    if Self.isBlank(text) {
      return [:]
    }
    guard let document = try? Self.document(of: text) else {
      throw VaporConfigurationStoreError.unreadableFile(configurationURL.path)
    }
    return document
  }

  /// Runs `body` holding the advisory lock on `vapor.json.lock`, the
  /// same lock the CLI, the daemon, and `vapor service` take (`flock`).
  private func withConfigurationLock(_ configurationURL: URL, _ body: () throws -> Void) throws {
    let lockPath = configurationURL.path + ".lock"
    let descriptor = open(lockPath, O_CREAT | O_WRONLY, 0o600)
    guard descriptor >= 0 else {
      throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
    }
    defer { close(descriptor) }
    guard flock(descriptor, LOCK_EX) == 0 else {
      throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
    }
    defer { flock(descriptor, LOCK_UN) }
    try body()
  }

  private struct NotAnObject: Error {}

  private static func document(of text: String) throws -> [String: JSONValue] {
    guard case .object(let document) = try CoreJSON.value(of: text) else {
      throw NotAnObject()
    }
    return document
  }

  private static func isBlank(_ text: String) -> Bool {
    text.unicodeScalars.allSatisfy(\.properties.isWhitespace)
  }

  public func resolveVaporDirectoryURL() -> URL {
    return VaporPaths.resolveVaporDirectoryURL(
      environment: environment,
      fileManager: fileManager
    )
  }
}
