import AppKit
import ImageIO
import VaporCore

/// The sculpture of the app icon, with no tile behind it. It is the layer
/// of the icon document under `assets/macos/Vapor.icon`, which
/// `scripts/swift/resources.sh` mirrors into the resource bundle.
@MainActor
enum MarkImage {
  nonisolated static let resourceName = "VaporSculpture"
  /// The sculpture on its canvas of 1024 points, without the empty margin.
  private static let bounds = CGRect(x: 72, y: 243, width: 876, height: 520)
  static let aspectRatio = bounds.width / bounds.height

  /// `nil` in a checkout where the resource sync has not run.
  static let shared = load()

  static func load() -> NSImage? {
    let bundle = VaporResourceBundle.resolve(containing: { url(in: $0) != nil })
    guard let url = url(in: bundle),
      let source = CGImageSourceCreateWithURL(url as CFURL, nil),
      let image = CGImageSourceCreateImageAtIndex(source, 0, nil),
      let sculpture = image.cropping(to: bounds)
    else {
      return nil
    }
    return NSImage(cgImage: sculpture, size: bounds.size)
  }

  private nonisolated static func url(in bundle: Bundle) -> URL? {
    bundle.url(forResource: resourceName, withExtension: "png")
  }
}
