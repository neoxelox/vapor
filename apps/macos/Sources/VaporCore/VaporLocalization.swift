import Foundation

public struct VaporLocalizedCatalog: Equatable, Sendable {
  public let effectiveLanguageCode: String
  public let availableLanguageCodes: [String]

  private let values: [String: String]
  private let fallbackValues: [String: String]
  /// `nil` is this Mac, as its settings are at the moment.
  private let device: Locale?

  init(
    effectiveLanguageCode: String,
    availableLanguageCodes: [String],
    values: [String: String],
    fallbackValues: [String: String],
    device: Locale? = nil
  ) {
    self.effectiveLanguageCode = effectiveLanguageCode
    self.availableLanguageCodes = availableLanguageCodes
    self.values = values
    self.fallbackValues = fallbackValues
    self.device = device
  }

  /// For each number, size, time, and date of the app, so that two of them
  /// next to each other never have another comma.
  public var locale: Locale {
    .display(language: effectiveLanguageCode, device: device ?? .current)
  }

  /// A text that names the cloud needs the profile that it is about: see
  /// `text(_:about:)`.
  public func text(_ key: String) -> String {
    let text = raw(key)
    assert(!Self.namesTheCloud(text), "the text of \(key) needs the place that it is about")
    return fill(text, about: .unknown)
  }

  public func text(_ key: String, about place: CloudPlace) -> String {
    fill(raw(key), about: place)
  }

  func raw(_ key: String) -> String {
    values[key] ?? fallbackValues[key] ?? key
  }

  /// For a code of the core that a newer one can add to.
  public func has(_ key: String) -> Bool {
    values[key] != nil || fallbackValues[key] != nil
  }

  public func formatted(_ key: String, _ arguments: CVarArg...) -> String {
    formatted(key, arguments)
  }

  public func formatted(_ key: String, _ arguments: [CVarArg]) -> String {
    formatted(text(key), with: arguments)
  }

  public func formatted(
    _ key: String, about place: CloudPlace, _ arguments: [CVarArg]
  ) -> String {
    formatted(text(key, about: place), with: arguments)
  }

  /// The place of a count takes the words of `count`.
  private func formatted(_ format: String, with arguments: [CVarArg]) -> String {
    String(
      format: format.replacing(/(%(?:\d+\$)?)lld/) { "\($0.output.1)@" }, locale: locale,
      arguments: arguments.map { argument in (argument as? Int64).map(count) ?? argument })
  }
}

public final class VaporLocalizationStore {
  private let bundle: Bundle
  private let fileManager: FileManager
  private let device: Locale?

  /// A test gives a `device`, so that its texts do not depend on the region
  /// of the Mac that runs it.
  public init(
    bundle: Bundle? = nil,
    fileManager: FileManager = .default,
    device: Locale? = nil
  ) {
    self.device = device
    self.bundle =
      bundle
      ?? VaporResourceBundle.resolve(
        containing: Self.hasDefaultCatalog(in:),
        fileManager: fileManager
      )
    self.fileManager = fileManager
  }

  /// The English catalog is the one file every resource bundle must carry,
  /// so its presence identifies the bundle the locale mirror landed in.
  static func hasDefaultCatalog(in bundle: Bundle) -> Bool {
    let scopedURL = bundle.url(
      forResource: VaporConstants.Localization.defaultLanguageCode,
      withExtension: "json",
      subdirectory: VaporConstants.Localization.localesSubdirectory
    )
    let rootURL = bundle.url(
      forResource: VaporConstants.Localization.defaultLanguageCode,
      withExtension: "json"
    )

    return scopedURL != nil || rootURL != nil
  }

  public func resolve(languageCode: String) -> VaporLocalizedCatalog {
    let availableLanguageCodes = discoverAvailableLanguageCodes()
    let selectedLanguageCode = resolveLanguageCode(
      requestedLanguageCode: languageCode,
      availableLanguageCodes: availableLanguageCodes
    )

    let selectedValues = loadCatalog(languageCode: selectedLanguageCode)
    let fallbackLanguageCode = VaporConstants.Localization.defaultLanguageCode
    let fallbackValues: [String: String]
    if selectedLanguageCode == fallbackLanguageCode {
      fallbackValues = selectedValues
    } else {
      fallbackValues = loadCatalog(languageCode: fallbackLanguageCode)
    }

    return VaporLocalizedCatalog(
      effectiveLanguageCode: selectedLanguageCode,
      availableLanguageCodes: availableLanguageCodes,
      values: selectedValues,
      fallbackValues: fallbackValues,
      device: device
    )
  }

  private func discoverAvailableLanguageCodes() -> [String] {
    guard let localesURL = catalogDirectoryURL(for: bundle) else {
      return [VaporConstants.Localization.defaultLanguageCode]
    }

    guard
      let files = try? fileManager.contentsOfDirectory(
        at: localesURL, includingPropertiesForKeys: nil)
    else {
      return [VaporConstants.Localization.defaultLanguageCode]
    }

    let languageCodes =
      files
      .filter { $0.pathExtension.lowercased() == "json" }
      .map { $0.deletingPathExtension().lastPathComponent.lowercased() }
      .sorted()

    if languageCodes.isEmpty {
      return [VaporConstants.Localization.defaultLanguageCode]
    }

    return languageCodes
  }

  private func resolveLanguageCode(
    requestedLanguageCode: String,
    availableLanguageCodes: [String]
  ) -> String {
    var candidates: [String] = []
    candidates.append(contentsOf: languageCandidates(requestedLanguageCode))
    candidates.append(VaporConstants.Localization.defaultLanguageCode)

    for candidate in candidates {
      if availableLanguageCodes.contains(candidate) {
        return candidate
      }
    }

    return availableLanguageCodes.first ?? VaporConstants.Localization.defaultLanguageCode
  }

  private func languageCandidates(_ rawLanguageCode: String) -> [String] {
    let normalized =
      rawLanguageCode
      .trimmingCharacters(in: .whitespacesAndNewlines)
      .lowercased()
    guard !normalized.isEmpty else {
      return []
    }

    let base = normalized.split(separator: "-").first.map(String.init)
    if let base, base != normalized {
      return [normalized, base]
    }
    return [normalized]
  }

  private func loadCatalog(languageCode: String) -> [String: String] {
    let scopedURL = bundle.url(
      forResource: languageCode,
      withExtension: "json",
      subdirectory: VaporConstants.Localization.localesSubdirectory
    )
    let rootURL = bundle.url(forResource: languageCode, withExtension: "json")

    guard
      let url = scopedURL ?? rootURL,
      let data = try? Data(contentsOf: url),
      let catalog = try? JSONDecoder().decode([String: String].self, from: data)
    else {
      return [:]
    }

    return catalog
  }

  private func catalogDirectoryURL(for bundle: Bundle) -> URL? {
    guard let resourceURL = bundle.resourceURL else {
      return nil
    }

    let scopedURL = resourceURL.appendingPathComponent(
      VaporConstants.Localization.localesSubdirectory)
    var isDirectory = ObjCBool(false)
    if fileManager.fileExists(atPath: scopedURL.path, isDirectory: &isDirectory),
      isDirectory.boolValue
    {
      return scopedURL
    }

    return resourceURL
  }
}
