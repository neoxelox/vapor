import Foundation
import Testing

@testable import VaporCore

// Which build is at the path of the app while an install, a rollback, or
// a removal changes the files there. The bundles are small ones that
// `codesign` seals, as `package.sh` seals an unsigned build.

@Test
func onlyAnotherBuildThatIsWholeCountsAsAnInstall() async throws {
  let place = try TemporaryPlace()
  let old = try await place.bundle("old")
  let new = try await place.bundle("new")
  let app = place.url.appendingPathComponent("Vapor.app")
  try FileManager.default.copyItem(at: old, to: app)
  let running = try #require(InstalledBuild(runningAt: app))
  #expect(!running.isReplaced())

  // An installer that replaces one file after the other, in any order.
  let files = try FileManager.default.subpathsOfDirectory(atPath: new.path)
    .filter { path in
      var isDirectory: ObjCBool = false
      let url = new.appendingPathComponent(path)
      return FileManager.default.fileExists(atPath: url.path, isDirectory: &isDirectory)
        && !isDirectory.boolValue
        && !FileManager.default.contentsEqual(
          atPath: url.path, andPath: app.appendingPathComponent(path).path)
    }
  // The two programs, the property list, the seal, and the resource.
  #expect(files.count == 5, "\(files)")
  for last in files {
    try FileManager.default.removeItem(at: app)
    try FileManager.default.copyItem(at: old, to: app)
    for file in files.filter({ $0 != last }) + [last] {
      #expect(!running.isReplaced(), "\(last) is still the one of the build before")
      try FileManager.default.removeItem(at: app.appendingPathComponent(file))
      try FileManager.default.copyItem(
        at: new.appendingPathComponent(file), to: app.appendingPathComponent(file))
    }
    #expect(running.isReplaced(), "\(last) came last")
  }

  // The rollback to the build that runs, as one move.
  try FileManager.default.removeItem(at: app)
  #expect(!running.isReplaced(), "the app was removed or moved away")
  try FileManager.default.copyItem(at: old, to: app)
  #expect(!running.isReplaced(), "an install of the same build")

  try FileManager.default.removeItem(at: app)
  try FileManager.default.copyItem(at: new, to: app)
  #expect(running.isReplaced())
  // A part of the CLI that did not reach the disk.
  let cli = app.appendingPathComponent(VaporBundleLayout.cliExecutableRelativePath)
  let whole = try Data(contentsOf: cli)
  try damaged(whole).write(to: cli)
  #expect(!running.isReplaced(), "the CLI is damaged")
  try whole.write(to: cli)
  #expect(running.isReplaced())
  try FileManager.default.removeItem(at: app.appendingPathComponent("Contents/Resources"))
  #expect(!running.isReplaced(), "a removal that goes on")
}

@Test
func anotherAppAtThePathIsNoBuildOfVapor() async throws {
  let place = try TemporaryPlace()
  let app = place.url.appendingPathComponent("Vapor.app")
  try FileManager.default.copyItem(at: try await place.bundle("old"), to: app)
  let running = try #require(InstalledBuild(runningAt: app))

  try FileManager.default.removeItem(at: app)
  try FileManager.default.copyItem(
    at: try await place.bundle("other", identifier: "sh.arn.other"), to: app)

  #expect(!running.isReplaced())
}

@Test
func aProgramWithNoSignatureHasNoBuildToFollow() throws {
  let place = try TemporaryPlace()
  let app = place.url.appendingPathComponent("Vapor.app")
  try FileManager.default.createDirectory(at: app, withIntermediateDirectories: true)

  #expect(InstalledBuild(runningAt: app) == nil)
}

@Test
func theStartAfterAnUpdateNamesTheOldAppAndNoOtherStartDoes() {
  let start = UpdateStart(arguments: ["/v/Vapor"] + UpdateStart.arguments(oldApp: 4711))
  #expect(start?.oldApp == 4711)

  for arguments in [
    [], ["/v/Vapor"], ["/v/Vapor", "-AppleLocale", "en_US"], ["/v/Vapor", "--after-update"],
    ["/v/Vapor", "--after-update", "soon"], ["/v/Vapor", "--after-update", "0"],
    ["/v/Vapor", "--after-update", "-1"],
  ] {
    #expect(UpdateStart(arguments: arguments) == nil, "\(arguments)")
  }
}

@Test
func theNewAppWaitsForTheEndOfTheOldOneAndNotForEver() async throws {
  // Runs until its input closes.
  let oldApp = Process()
  oldApp.executableURL = URL(fileURLWithPath: "/bin/cat")
  let input = Pipe()
  oldApp.standardInput = input
  oldApp.standardOutput = FileHandle.nullDevice
  try oldApp.run()
  let start = try #require(
    UpdateStart(arguments: UpdateStart.arguments(oldApp: oldApp.processIdentifier)))

  #expect(await onAThread { !start.waitForTheEndOfTheOldApp(limit: 0) })

  try input.fileHandleForWriting.close()
  #expect(await onAThread { start.waitForTheEndOfTheOldApp(limit: 60) })
  // It is gone now, so there is no event to wait for.
  #expect(await onAThread { start.waitForTheEndOfTheOldApp(limit: 60) })
}

/// Runs what blocks on a thread that no test waits for.
private func onAThread<Value: Sendable>(_ work: @escaping @Sendable () -> Value) async -> Value {
  await withCheckedContinuation { continuation in
    DispatchQueue.global().async { continuation.resume(returning: work()) }
  }
}

/// A program with one other byte in the code of each architecture, and
/// with its signature as it was.
private func damaged(_ program: Data) -> Data {
  func number(_ at: Int) -> Int {
    program[at..<(at + 4)].reduce(0) { $0 << 8 | Int($1) }
  }
  // A file for several architectures starts with a table: a mark, their
  // count, and five numbers for each, of which the third is its place.
  let isTable = number(0) == 0xCAFE_BABE
  let places = isTable ? (0..<number(4)).map { number(8 + $0 * 20 + 8) } : [0]
  var damaged = program
  for place in places {
    damaged[place + 8192] ^= 0xFF
  }
  return damaged
}

private func makeExecutable(_ url: URL) throws {
  try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
}

private struct SigningFailed: Error {
  let bundle: String
  let code: Int32
}

/// A directory for the bundles of one test.
private final class TemporaryPlace: Sendable {
  let url = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-installed-build-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)

  init() throws {
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
  }

  deinit {
    try? FileManager.default.removeItem(at: url)
  }

  /// A sealed bundle with the shape of the app: its program, the CLI in
  /// it, and a resource. `build` makes each of them another file.
  func bundle(
    _ build: String, identifier: String = VaporConstants.Runtime.bundleIdentifier
  ) async throws -> URL {
    let bundle = url.appendingPathComponent("\(build).app")
    let program = bundle.appendingPathComponent(VaporBundleLayout.appExecutableRelativePath)
    let cli = bundle.appendingPathComponent(VaporBundleLayout.cliExecutableRelativePath)
    let resource = bundle.appendingPathComponent("Contents/Resources/build.txt")
    for file in [program, cli, resource] {
      try FileManager.default.createDirectory(
        at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
    }
    let anyProgram = try Data(contentsOf: URL(fileURLWithPath: "/usr/bin/true"))
    for file in [program, cli] {
      try anyProgram.write(to: file)
      try makeExecutable(file)
    }
    try Data(build.utf8).write(to: resource)
    let information = [
      "CFBundleIdentifier": identifier, "CFBundlePackageType": "APPL",
      "CFBundleExecutable": VaporBundleLayout.appExecutableName, "VaporVersion": build,
    ]
    try PropertyListSerialization.data(fromPropertyList: information, format: .xml, options: 0)
      .write(to: bundle.appendingPathComponent("Contents/Info.plist"))
    // The inside first. Its own identifier makes the CLI of each build
    // another file.
    try await sign(cli, "--identifier", "\(identifier).cli.\(build)")
    try await sign(bundle)
    return bundle
  }

  private func sign(_ code: URL, _ options: String...) async throws {
    let codesign = Process()
    codesign.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
    codesign.arguments = ["--force", "--sign", "-"] + options + [code.path]
    codesign.standardError = FileHandle.nullDevice
    // No thread waits for the program.
    let status: Int32 = try await withCheckedThrowingContinuation { continuation in
      codesign.terminationHandler = { continuation.resume(returning: $0.terminationStatus) }
      do {
        try codesign.run()
      } catch {
        codesign.terminationHandler = nil
        continuation.resume(throwing: error)
      }
    }
    guard status == 0 else {
      throw SigningFailed(bundle: code.lastPathComponent, code: status)
    }
  }
}
