import Foundation
import Testing

@testable import VaporCore

/// A `vapor.json` of its own and a list that counts its calls.
private final class ReaderFixture {
  struct NoAnswer: Error {}

  let directoryURL = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-profile-reader-\(UUID().uuidString)", isDirectory: true)
  var answer: Result<[SyncProfile], any Error> = .success([])
  var lists = 0
  private(set) lazy var reader = SyncProfileReader(configurationURL: configurationURL) {
    [unowned self] in
    lists += 1
    return try answer.get()
  }

  init() throws {
    try FileManager.default.createDirectory(at: directoryURL, withIntermediateDirectories: true)
  }

  deinit {
    try? FileManager.default.removeItem(at: directoryURL)
  }

  var configurationURL: URL {
    VaporPaths.configurationFileURL(vaporDirectoryURL: directoryURL)
  }

  /// A write of the CLI: another file takes the place of the old one.
  func writeConfiguration() throws {
    try Data("{}".utf8).write(to: configurationURL, options: .atomic)
  }
}

private let work = SyncProfile(id: "work", name: "Work", providerKind: "filesystem")
private let home = SyncProfile(id: "home", name: "Home", providerKind: "gdrive")

@Test
func theProfilesAreListedAgainOnlyAfterAChangeOfTheFile() throws {
  let fixture = try ReaderFixture()

  // An install with no file yet has an answer too, and only one.
  #expect(fixture.reader.read() == [])
  #expect(fixture.reader.read() == [])
  #expect(fixture.lists == 1)

  fixture.answer = .success([work])
  try fixture.writeConfiguration()
  #expect(fixture.reader.read() == [work])
  #expect(fixture.reader.read() == [work])
  #expect(fixture.lists == 2)

  fixture.answer = .success([work, home])
  try fixture.writeConfiguration()
  #expect(fixture.reader.read() == [work, home])
  #expect(fixture.lists == 3)
}

@Test
func aListThatFailsKeepsTheLastOneAndIsTriedAgain() throws {
  let fixture = try ReaderFixture()
  fixture.answer = .failure(ReaderFixture.NoAnswer())
  #expect(fixture.reader.read() == nil, "nothing is known, which is not an empty list")

  fixture.answer = .success([work])
  #expect(fixture.reader.read() == [work])

  try fixture.writeConfiguration()
  fixture.answer = .failure(ReaderFixture.NoAnswer())
  #expect(fixture.reader.read() == [work])

  fixture.answer = .success([home])
  #expect(fixture.reader.read() == [home], "the same file is read again after a failure")
  #expect(fixture.lists == 4)
}

@Test
func aFileThatTheCLIRefusesIsListedAgainOnlyAfterAChangeOfIt() throws {
  let fixture = try ReaderFixture()
  let refusal = VaporCLIServiceError.refused(
    arguments: [], code: nil, reason: "vapor.json cannot be read")
  try fixture.writeConfiguration()
  fixture.answer = .failure(refusal)
  #expect(fixture.reader.read() == nil)
  #expect(fixture.reader.read() == nil)
  #expect(fixture.lists == 1, "the same file has the same answer")

  // The file can be read again, with the same bytes in it.
  fixture.answer = .success([work])
  try FileManager.default.setAttributes(
    [.posixPermissions: 0o640], ofItemAtPath: fixture.configurationURL.path)
  #expect(fixture.reader.read() == [work])

  try fixture.writeConfiguration()
  fixture.answer = .failure(refusal)
  #expect(fixture.reader.read() == [work])
  #expect(fixture.reader.read() == [work])
  #expect(fixture.lists == 3)
}

@Test
func aChangeOfTheFileBehindALinkIsSeen() throws {
  let fixture = try ReaderFixture()
  let targetURL = fixture.directoryURL.appendingPathComponent("dotfiles.json")
  try Data("{}".utf8).write(to: targetURL)
  try FileManager.default.createSymbolicLink(
    at: fixture.configurationURL, withDestinationURL: targetURL)
  #expect(fixture.reader.read() == [])

  fixture.answer = .success([work])
  try Data("{ }".utf8).write(to: targetURL)
  #expect(fixture.reader.read() == [work])
}
