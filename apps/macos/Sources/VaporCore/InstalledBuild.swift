import CoreServices
import Foundation
import Security

/// The build that this process runs, and the bundle that it came from.
/// An install puts another build at the same path while the app runs.
public struct InstalledBuild: Sendable {
  private let bundleURL: URL
  private let identifier: String
  /// The code hash of the build that runs. It covers every file of the
  /// bundle, because the seal of the bundle is a part of it.
  private let runningHash: Data

  /// Read this first in the process: from then on the hash says what
  /// runs, whatever an install does. `nil` for a program with no
  /// signature, such as one that `swift run` starts.
  ///
  /// The hash comes from the file and not from the process: macOS
  /// follows a bundle that was moved away, so a process whose bundle was
  /// replaced as a whole still counts as valid.
  public init?(
    runningAt bundleURL: URL, identifier: String = VaporConstants.Runtime.bundleIdentifier
  ) {
    guard let hash = Self.code(at: bundleURL).flatMap(Self.hash) else {
      return nil
    }
    self.bundleURL = bundleURL
    self.identifier = identifier
    runningHash = hash
  }

  /// Whether the bundle holds another build of Vapor, whole. The seal
  /// names every file, so a bundle that an install still writes, or that
  /// a removal takes apart, does not pass. This says that the bundle is
  /// complete, not who made it.
  public func isReplaced() -> Bool {
    guard let code = Self.code(at: bundleURL), let hash = Self.hash(of: code),
      hash != runningHash
    else {
      return false
    }
    var requirement: SecRequirement?
    guard
      SecRequirementCreateWithString("identifier \"\(identifier)\"" as CFString, [], &requirement)
        == errSecSuccess
    else {
      return false
    }
    let flags = SecCSFlags(rawValue: kSecCSCheckNestedCode | kSecCSStrictValidate)
    return SecStaticCodeCheckValidity(code, flags, requirement) == errSecSuccess
  }

  private static func code(at url: URL) -> SecStaticCode? {
    var code: SecStaticCode?
    guard SecStaticCodeCreateWithPath(url as CFURL, [], &code) == errSecSuccess else {
      return nil
    }
    return code
  }

  private static func hash(of code: SecStaticCode) -> Data? {
    var information: CFDictionary?
    guard SecCodeCopySigningInformation(code, [], &information) == errSecSuccess else {
      return nil
    }
    return (information as? [CFString: Any])?[kSecCodeInfoUnique] as? Data
  }
}

/// Hears from macOS when something in a bundle changes. It costs nothing
/// while nothing does: there is no timer.
public final class BundleWatcher {
  private final class Listener: Sendable {
    let onChange: @Sendable () -> Void

    init(_ onChange: @escaping @Sendable () -> Void) {
      self.onChange = onChange
    }
  }

  private let stream: FSEventStreamRef

  /// The watch is on the path, so it goes on after the bundle at that
  /// path was replaced as a whole. `onChange` runs on `queue`, once for
  /// all changes of `bundleChangeLatencySeconds`. `nil` when macOS gives
  /// no stream.
  public init?(
    bundleURL: URL, queue: DispatchQueue, onChange: @escaping @Sendable () -> Void
  ) {
    // The stream takes its own reference when it is made, and gives it
    // back at its release.
    let listener = Listener(onChange)
    defer { withExtendedLifetime(listener) {} }
    var context = FSEventStreamContext(
      version: 0,
      info: Unmanaged.passUnretained(listener).toOpaque(),
      retain: { info in
        guard let info else {
          return nil
        }
        return UnsafeRawPointer(Unmanaged<Listener>.fromOpaque(info).retain().toOpaque())
      },
      release: { info in
        guard let info else {
          return
        }
        Unmanaged<Listener>.fromOpaque(info).release()
      },
      copyDescription: nil)
    guard
      let stream = FSEventStreamCreate(
        nil,
        { _, info, _, _, _, _ in
          guard let info else {
            return
          }
          Unmanaged<Listener>.fromOpaque(info).takeUnretainedValue().onChange()
        },
        &context, [bundleURL.path] as CFArray,
        FSEventStreamEventId(kFSEventStreamEventIdSinceNow),
        VaporConstants.Update.bundleChangeLatencySeconds,
        FSEventStreamCreateFlags(kFSEventStreamCreateFlagWatchRoot))
    else {
      return nil
    }
    FSEventStreamSetDispatchQueue(stream, queue)
    guard FSEventStreamStart(stream) else {
      FSEventStreamInvalidate(stream)
      FSEventStreamRelease(stream)
      return nil
    }
    // Last: with the property set, a failure would also run `deinit`.
    self.stream = stream
  }

  deinit {
    FSEventStreamStop(stream)
    FSEventStreamInvalidate(stream)
    FSEventStreamRelease(stream)
  }
}
