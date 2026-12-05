import Foundation
import Testing

@testable import VaporCore

@Test
func resolvesVaporDirectoryFromEnvironmentOverride() {
  let resolved = VaporPaths.resolveVaporDirectoryURL(
    environment: ["VAPOR_DIR": "/tmp/custom-vapor"],
    fileManager: .default
  )

  #expect(resolved.path == "/tmp/custom-vapor")
}

@Test
func resolvesVaporDirectoryToCurrentDirectoryForDevEnvironment() {
  let expected = URL(fileURLWithPath: FileManager.default.currentDirectoryPath, isDirectory: true)
    .appendingPathComponent(".vapor", isDirectory: true)

  let resolved = VaporPaths.resolveVaporDirectoryURL(
    environment: ["VAPOR_ENV": "dev"],
    fileManager: .default
  )

  #expect(resolved.path == expected.path)
}

@Test
func onlyVaporEnvDevPicksTheRepoLocalDirectory() {
  let devDir = URL(fileURLWithPath: FileManager.default.currentDirectoryPath, isDirectory: true)
    .appendingPathComponent(".vapor", isDirectory: true)
  let unset = VaporPaths.resolveVaporDirectoryURL(environment: [:]).path

  #expect(
    VaporPaths.resolveVaporDirectoryURL(environment: ["VAPOR_ENV": "dev"]).path == devDir.path)
  // A CI runner gets no special treatment: only VAPOR_ENV or VAPOR_DIR
  // move the directory.
  #expect(VaporPaths.resolveVaporDirectoryURL(environment: ["CI": "true"]).path == unset)
  #expect(VaporPaths.resolveVaporDirectoryURL(environment: ["VAPOR_ENV": "prod"]).path == unset)
}

#if DEBUG
  /// A file manager whose home is a folder that the test gives.
  private final class FileManagerWithHome: FileManager, @unchecked Sendable {
    let home: URL

    init(home: URL) {
      self.home = home
      super.init()
    }

    override var homeDirectoryForCurrentUser: URL { home }
  }

  /// A test or a debug app with no runtime directory never writes under
  /// the home folder: it uses the `.vapor` of the checkout that built it.
  @Test
  func aDebugBuildWithNoRuntimeDirectoryUsesTheCheckoutAndNotTheHome() {
    let home = FileManager.default.temporaryDirectory
      .appendingPathComponent("vapor-paths-home-\(UUID().uuidString)", isDirectory: true)
    let resolved = VaporPaths.resolveVaporDirectoryURL(
      environment: [:],
      fileManager: FileManagerWithHome(home: home)
    )

    #expect(!resolved.path.hasPrefix(home.path))
    // This file is apps/macos/Tests/VaporCoreTests/VaporPathsTests.swift.
    var checkout = URL(fileURLWithPath: #filePath)
    for _ in 0..<5 {
      checkout.deleteLastPathComponent()
    }
    #expect(resolved.path == checkout.appendingPathComponent(".vapor", isDirectory: true).path)
  }
#endif

@Test
func normalizesRelativeDirectoryPathsAgainstCurrentDirectory() {
  let expected = URL(fileURLWithPath: FileManager.default.currentDirectoryPath, isDirectory: true)
    .appendingPathComponent("nested/.vapor", isDirectory: true)
    .standardizedFileURL

  let normalized = VaporPaths.normalizedDirectoryURL(pathString: "nested/.vapor")

  #expect(normalized?.path == expected.path)
}

@Test
func prepareRuntimeDirectoriesAppliesRestrictivePermissions() throws {
  let fileManager = FileManager.default
  let tempRoot = fileManager.temporaryDirectory
    .appendingPathComponent("vapor-paths-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  defer { try? fileManager.removeItem(at: tempRoot) }

  try VaporPaths.prepareRuntimeDirectories(vaporDirectoryURL: tempRoot, fileManager: fileManager)
  try VaporPaths.ensurePrivateFile(
    at: VaporPaths.configurationFileURL(vaporDirectoryURL: tempRoot),
    fileManager: fileManager
  )

  #expect(posixPermissions(for: tempRoot, fileManager: fileManager) == 0o700)
  #expect(
    posixPermissions(
      for: VaporPaths.logsDirectoryURL(vaporDirectoryURL: tempRoot), fileManager: fileManager)
      == 0o700)
  #expect(
    posixPermissions(
      for: VaporPaths.stateDirectoryURL(vaporDirectoryURL: tempRoot), fileManager: fileManager)
      == 0o700)
  #expect(
    posixPermissions(
      for: VaporPaths.configurationFileURL(vaporDirectoryURL: tempRoot),
      fileManager: fileManager
    ) == 0o600)
}

private func posixPermissions(for url: URL, fileManager: FileManager) -> NSNumber? {
  (try? fileManager.attributesOfItem(atPath: url.path)[.posixPermissions]) as? NSNumber
}
