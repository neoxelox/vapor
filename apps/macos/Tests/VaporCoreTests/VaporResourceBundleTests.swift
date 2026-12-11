import Foundation
import Testing

@testable import VaporCore

@Test
func discoverSkipsBundlesWithoutTheMarker() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory.appendingPathComponent(
    UUID().uuidString, isDirectory: true)
  defer {
    try? fileManager.removeItem(at: rootURL)
  }

  let localesOnlyURL = rootURL.appendingPathComponent("Vapor_VaporCore.bundle", isDirectory: true)
  try fileManager.createDirectory(at: localesOnlyURL, withIntermediateDirectories: true)
  try Data("{}".utf8).write(to: localesOnlyURL.appendingPathComponent("en.json"))

  let withImageURL = rootURL.appendingPathComponent("OtherVaporCore.bundle", isDirectory: true)
  try fileManager.createDirectory(at: withImageURL, withIntermediateDirectories: true)
  try Data().write(to: withImageURL.appendingPathComponent("VaporTestMarker.png"))

  let hasMenuBarImage: (Bundle) -> Bool = { bundle in
    bundle.url(forResource: "VaporTestMarker", withExtension: "png") != nil
  }

  let bundle = VaporResourceBundle.discover(
    searchRoots: [rootURL],
    containing: hasMenuBarImage,
    fileManager: fileManager
  )

  #expect(bundle?.bundleURL == withImageURL)
}

@Test
func discoverReturnsNilWhenNoBundleCarriesTheMarker() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory.appendingPathComponent(
    UUID().uuidString, isDirectory: true)
  defer {
    try? fileManager.removeItem(at: rootURL)
  }

  let bundleURL = rootURL.appendingPathComponent("Vapor_VaporCore.bundle", isDirectory: true)
  try fileManager.createDirectory(at: bundleURL, withIntermediateDirectories: true)
  try Data("{}".utf8).write(to: bundleURL.appendingPathComponent("en.json"))

  let bundle = VaporResourceBundle.discover(
    searchRoots: [rootURL],
    containing: { _ in false },
    fileManager: fileManager
  )

  #expect(bundle == nil)
}

@Test
func resolveFallsBackToMainBundleWhenNothingMatches() {
  let bundle = VaporResourceBundle.resolve(containing: { _ in false })

  #expect(bundle == Bundle.main)
}

@Test
func resolveIgnoresABundleThatOtherCodeOfTheProcessOpened() throws {
  let fileManager = FileManager.default
  let rootURL = fileManager.temporaryDirectory.appendingPathComponent(
    UUID().uuidString, isDirectory: true)
  defer {
    try? fileManager.removeItem(at: rootURL)
  }
  let bundleURL = rootURL.appendingPathComponent("Vapor_VaporCore.bundle", isDirectory: true)
  try fileManager.createDirectory(at: bundleURL, withIntermediateDirectories: true)
  try Data("{}".utf8).write(to: bundleURL.appendingPathComponent("en.json"))
  let opened = try #require(Bundle(url: bundleURL))
  #expect(Bundle.allBundles.contains(opened), "Foundation keeps every bundle of the process")

  // An empty catalog shows each text as its key.
  let catalog = VaporLocalizationStore().resolve(languageCode: "en")

  #expect(catalog.text("app_title") == "Vapor")
}
