import Foundation
import Testing

@testable import VaporCore

private final class MemoryFixture {
  let directoryURL = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-app-memory-\(UUID().uuidString)", isDirectory: true)
  var store: AppMemoryStore { AppMemoryStore(vaporDirectoryURL: directoryURL) }
  var fileURL: URL { VaporPaths.appMemoryFileURL(vaporDirectoryURL: directoryURL) }
  var stateURL: URL { VaporPaths.stateDirectoryURL(vaporDirectoryURL: directoryURL) }

  init(withStateDirectory: Bool = true) throws {
    if withStateDirectory {
      try FileManager.default.createDirectory(at: stateURL, withIntermediateDirectories: true)
    }
  }

  deinit {
    try? FileManager.default.removeItem(at: directoryURL)
  }
}

@Test
func theSelectedProfileOutlivesTheAppInAFileForTheUserAlone() throws {
  let fixture = try MemoryFixture()
  #expect(fixture.store.load() == AppMemory(), "an app that starts for the first time")

  fixture.store.save(AppMemory(selectedProfile: "home"))
  fixture.store.save(AppMemory(selectedProfile: "work"))

  #expect(fixture.store.load() == AppMemory(selectedProfile: "work"))
  let attributes = try FileManager.default.attributesOfItem(atPath: fixture.fileURL.path)
  #expect(attributes[.posixPermissions] as? Int == 0o600)
  #expect(
    try FileManager.default.contentsOfDirectory(atPath: fixture.stateURL.path) == ["app.json"],
    "a write leaves no other file")
}

@Test
func aDamagedFileIsAnAppThatRemembersNothing() throws {
  let fixture = try MemoryFixture()
  for damaged in ["", "{", "[]", #"{"selectedProfile":7}"#] {
    try Data(damaged.utf8).write(to: fixture.fileURL)
    #expect(fixture.store.load() == AppMemory(), "\(damaged)")
  }

  fixture.store.save(AppMemory(selectedProfile: "work"))
  #expect(fixture.store.load() == AppMemory(selectedProfile: "work"))
}

@Test
func theAppMakesItsStateDirectoryButNoRuntimeDirectory() throws {
  let fixture = try MemoryFixture(withStateDirectory: false)

  fixture.store.save(AppMemory(selectedProfile: "work"))
  #expect(!FileManager.default.fileExists(atPath: fixture.directoryURL.path))
  #expect(fixture.store.load() == AppMemory())

  // The first start: the log of the app made the runtime directory,
  // and nothing else did.
  try FileManager.default.createDirectory(
    at: fixture.directoryURL, withIntermediateDirectories: false)
  fixture.store.save(AppMemory(setupOffered: true))
  #expect(fixture.store.load() == AppMemory(setupOffered: true))
  let attributes = try FileManager.default.attributesOfItem(atPath: fixture.stateURL.path)
  #expect(attributes[.posixPermissions] as? Int == 0o700)
}

@Test
func whatWasNotifiedOutlivesTheAppAndAnOlderFileKeepsItsProfile() throws {
  let fixture = try MemoryFixture()
  try Data(#"{"selectedProfile":"work"}"#.utf8).write(to: fixture.fileURL)
  #expect(
    fixture.store.load() == AppMemory(selectedProfile: "work"), "a file with no notifications")

  var memory = AppMemory(selectedProfile: "work")
  memory.orbs = ["work": "violet"]
  memory.appearance = "dark"
  memory.notifications.questions = ["work": ["3/1700000000000"]]
  memory.notifications.signIns = ["home"]
  memory.notifications.blockedFiles = ["home": 2]
  memory.notifications.uncountedFiles = ["home"]
  memory.notifications.banners = ["question/work": Date(timeIntervalSince1970: 1_800_000_000)]
  fixture.store.save(memory)

  #expect(fixture.store.load() == memory)

  // A file of a build that did not know that a count can be missing.
  memory.notifications.uncountedFiles = nil
  fixture.store.save(memory)
  let text = try String(contentsOf: fixture.fileURL, encoding: .utf8)
  #expect(!text.contains("uncountedFiles"))
  #expect(fixture.store.load() == memory)
}

/// What each published version wrote is what this build remembers after an
/// update, and a write of this build keeps each of its keys.
@Test
func theMemoryOfEachPublishedVersionStays() throws {
  let published = URL(fileURLWithPath: #filePath)
    .appendingPathComponent("../../../../../core/daemon/tests/published").standardized
  let files = try FileManager.default
    .contentsOfDirectory(at: published, includingPropertiesForKeys: nil)
    .map { $0.appendingPathComponent("vapor-dir/state/app.json") }
    .filter { FileManager.default.fileExists(atPath: $0.path) }
  #expect(!files.isEmpty)
  for file in files {
    let fixture = try MemoryFixture()
    let written = try Data(contentsOf: file)
    try written.write(to: fixture.fileURL)
    let memory = fixture.store.load()
    #expect(memory != AppMemory(), "\(file.path)")
    fixture.store.save(memory)
    let before = try #require(
      try JSONSerialization.jsonObject(with: written) as? [String: NSObject])
    let after = try #require(
      try JSONSerialization.jsonObject(with: Data(contentsOf: fixture.fileURL))
        as? [String: NSObject])
    for (key, value) in before {
      #expect(after[key] == value, "\(file.path): \(key)")
    }
  }
}
