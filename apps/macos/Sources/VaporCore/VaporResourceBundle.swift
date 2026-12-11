import Foundation

/// Locates the SwiftPM resource bundle that carries the files mirrored from
/// `assets/` by `scripts/swift/resources.sh` (locale catalogs, the menu bar
/// image).
///
/// SwiftPM's generated `Bundle.module` traps when the bundle is not at the
/// path it expects, and the packaged `Vapor.app`, `swift run`, and
/// `swift test` each place it somewhere else. The bundle is found instead by
/// searching the directories around the code of the app for a marker file
/// the caller names.
public enum VaporResourceBundle {
  static let swiftPackageBundleName = "Vapor_VaporCore.bundle"

  /// Anchors the search on the bundle that holds this code (the app, a test
  /// bundle, or a bare executable), the same anchor SwiftPM's generated
  /// accessor uses. `Bundle.allBundles` is no source of the search: it
  /// holds every bundle that any code of the process ever opened, so what
  /// it answers depends on what else runs.
  private final class BundleFinder {}

  /// Returns the first bundle `marker` accepts, or the main bundle when none
  /// does, so a missing resource degrades to a lookup miss instead of a crash.
  public static func resolve(
    containing marker: (Bundle) -> Bool,
    fileManager: FileManager = .default
  ) -> Bundle {
    let anchors = [Bundle.main, Bundle(for: BundleFinder.self)]
    return anchors.first(where: marker)
      ?? discover(
        searchRoots: anchors.flatMap(searchRoots(around:)),
        containing: marker,
        fileManager: fileManager
      )
      ?? Bundle.main
  }

  static func discover(
    searchRoots: [URL],
    containing marker: (Bundle) -> Bool,
    fileManager: FileManager
  ) -> Bundle? {
    for root in uniqueSearchRoots(searchRoots) {
      let directCandidate = root.appendingPathComponent(
        swiftPackageBundleName,
        isDirectory: true
      )
      if let bundle = Bundle(url: directCandidate), marker(bundle) {
        return bundle
      }

      guard
        let candidates = try? fileManager.contentsOfDirectory(
          at: root,
          includingPropertiesForKeys: nil,
          options: [.skipsHiddenFiles]
        )
      else {
        continue
      }

      for candidate in candidates where candidate.pathExtension == "bundle" {
        guard candidate.lastPathComponent.lowercased().contains("vaporcore") else {
          continue
        }
        if let bundle = Bundle(url: candidate), marker(bundle) {
          return bundle
        }
      }
    }

    return nil
  }

  private static func uniqueSearchRoots(_ searchRoots: [URL]) -> [URL] {
    var seenPaths = Set<String>()
    return searchRoots.filter { root in
      seenPaths.insert(root.standardizedFileURL.path).inserted
    }
  }

  private static func searchRoots(around bundle: Bundle) -> [URL] {
    [bundle.bundleURL, bundle.resourceURL, bundle.executableURL?.deletingLastPathComponent()]
      .compactMap { $0 }
      .flatMap(searchRoots(around:))
  }

  private static func searchRoots(around url: URL) -> [URL] {
    var roots: [URL] = []
    var current = url.standardizedFileURL

    roots.append(current)
    for _ in 0..<3 {
      let parent = current.deletingLastPathComponent()
      guard parent.path != current.path else {
        break
      }

      roots.append(parent)
      current = parent
    }

    return roots
  }
}
