import Foundation
import Testing

@testable import VaporCore

@Test
func resolveUsesEnglishCatalogByDefault() throws {
  try withTemporaryLocalizationStore(
    body: { store in
      let catalog = store.resolve(languageCode: "en")

      #expect(catalog.effectiveLanguageCode == "en")
      #expect(catalog.availableLanguageCodes.contains("en"))
      #expect(catalog.text("app_title") == "Vapor")
    }
  )
}

@Test
func resolveFallsBackToEnglishWhenOverrideLanguageMissing() throws {
  try withTemporaryLocalizationStore(
    body: { store in
      let catalog = store.resolve(languageCode: "es")

      #expect(catalog.effectiveLanguageCode == "en")
      #expect(catalog.text("settings_language") == "Language")
    }
  )
}

@Test
func missingTranslationKeyFallsBackToKeyName() throws {
  try withTemporaryLocalizationStore(
    body: { store in
      let catalog = store.resolve(languageCode: "en")

      #expect(catalog.text("unknown_key") == "unknown_key")
    }
  )
}

@Test
func discoverResourceBundleFindsSwiftPackageBundleByExactName() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory.appendingPathComponent(
    UUID().uuidString, isDirectory: true)
  defer {
    try? fileManager.removeItem(at: rootURL)
  }

  let bundleURL = rootURL.appendingPathComponent("Vapor_VaporCore.bundle", isDirectory: true)
  try fileManager.createDirectory(at: bundleURL, withIntermediateDirectories: true)
  try Data("{\"app_title\":\"Temp Vapor\"}".utf8).write(
    to: bundleURL.appendingPathComponent("en.json"))

  let bundle = VaporResourceBundle.discover(
    searchRoots: [rootURL],
    containing: VaporLocalizationStore.hasDefaultCatalog(in:),
    fileManager: fileManager
  )

  #expect(bundle?.bundleURL == bundleURL)
}

@Test
func discoverResourceBundleFindsLocalizedCatalogsInAlternateVaporCoreBundle() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory.appendingPathComponent(
    UUID().uuidString, isDirectory: true)
  defer {
    try? fileManager.removeItem(at: rootURL)
  }

  let bundleURL = rootURL.appendingPathComponent("CustomVaporCoreAssets.bundle", isDirectory: true)
  let localesURL = bundleURL.appendingPathComponent(
    VaporConstants.Localization.localesSubdirectory,
    isDirectory: true
  )
  try fileManager.createDirectory(at: localesURL, withIntermediateDirectories: true)
  try Data("{\"app_title\":\"Temp Vapor\"}".utf8).write(
    to: localesURL.appendingPathComponent("en.json"))

  let bundle = try #require(
    VaporResourceBundle.discover(
      searchRoots: [rootURL],
      containing: VaporLocalizationStore.hasDefaultCatalog(in:),
      fileManager: fileManager
    )
  )
  let store = VaporLocalizationStore(bundle: bundle)

  let catalog = store.resolve(languageCode: "en")

  #expect(catalog.text("app_title") == "Temp Vapor")
}

private func withTemporaryLocalizationStore(
  catalogEntries: [String: String] = [
    "app_title": "Vapor",
    "settings_language": "Language",
  ],
  body: (VaporLocalizationStore) throws -> Void
) throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory.appendingPathComponent(
    UUID().uuidString, isDirectory: true)
  defer {
    try? fileManager.removeItem(at: rootURL)
  }

  let bundleURL = rootURL.appendingPathComponent("Vapor_VaporCore.bundle", isDirectory: true)
  try fileManager.createDirectory(at: bundleURL, withIntermediateDirectories: true)
  let catalogData = try JSONEncoder().encode(catalogEntries)
  try catalogData.write(to: bundleURL.appendingPathComponent("en.json"))

  let bundle = try #require(Bundle(url: bundleURL))
  try body(VaporLocalizationStore(bundle: bundle))
}

/// A folder on a disk is in no cloud, so no text says "cloud" by itself. It
/// has a token, and `CloudPlace` puts the words in. The keys here may keep
/// the word: they are those words, and what Vapor says of itself.
@Test
func noTextCallsTheOtherPlaceACloudByItself() throws {
  let mayKeepIt: Set<String> = [
    "cloud_name", "cloud_name_title", "cloud_in", "cloud_in_title", "headline_welcome_detail",
    "setup_welcome_message", "setup_provider_message",
  ]
  let file = URL(fileURLWithPath: #filePath)
    .appendingPathComponent("../../../Sources/VaporCore/Resources/locales/en.json").standardized
  let texts = try JSONDecoder().decode([String: String].self, from: Data(contentsOf: file))
  let named = texts.filter { _, text in
    text.replacingOccurrences(of: #"\{[^}]*\}"#, with: "", options: .regularExpression)
      .localizedCaseInsensitiveContains("cloud")
  }
  #expect(Set(named.keys) == mayKeepIt)

  // A token with a typing error would stay in the text.
  let catalog = VaporLocalizationStore().resolve(languageCode: "en")
  for place in [CloudPlace.disk, .service("Google Drive"), .unknown] {
    for key in texts.keys {
      #expect(!catalog.text(key, about: place).contains("{"), "\(key)")
    }
  }
}

@Test
func theCloudHasTheWordsOfItsProvider() {
  let catalog = VaporLocalizationStore().resolve(languageCode: "en")
  func texts(_ key: String) -> [String] {
    ["filesystem", "gdrive", nil].map {
      catalog.text(key, about: CloudPlace(providerKind: $0))
    }
  }

  #expect(
    texts("file_added_cloud") == [
      "Added to the disk", "Added to Google Drive", "Added to the cloud",
    ])
  #expect(
    texts("file_removed_cloud")
      == ["Deleted on the disk", "Deleted in Google Drive", "Deleted in the cloud"])
  // At the start of a sentence, and in a title.
  #expect(texts("stats_verdict_cloud_refuses").first == "The disk is busy")
  #expect(texts("origin_cloud") == ["On the Disk", "In Google Drive", "In the Cloud"])
}
