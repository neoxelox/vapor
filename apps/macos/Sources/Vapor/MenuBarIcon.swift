import AppKit
import VaporCore

/// The status item images: the monochrome Vapor mark, and the mark with a
/// round sign for each state that has one, from `assets/macos/menubar`.
/// `scripts/swift/resources.sh` mirrors them into the resource bundle. A
/// file name ends in `Template`, so AppKit pairs the 1x and 2x files into
/// one image, marks it as a template, and tints it for the current menu
/// bar appearance.
///
/// The faces that need the user and that say an error are the same shapes
/// filled with a colour. They are deliberately no templates, so AppKit leaves
/// the colour alone.
enum MenuBarIcon {
  /// A light line between two dark shapes looks wider than a dark one of the
  /// same width, so a face with a sign has a picture for each of the two.
  static func resourceName(of face: MenuBarFace, isDark: Bool) -> String {
    let sign: String? =
      switch face {
      case .inSync: nil
      case .syncing: "Syncing"
      case .notRunning: "NotRunning"
      case .cloudAway, .error: "Blocked"
      case .needsYou: "NeedsYou"
      }
    return sign.map { "VaporMenuBar\($0)\(isDark ? "Dark" : "Light")Template" }
      ?? "VaporMenuBarTemplate"
  }

  /// The colour of a face, `nil` for the one of the menu bar.
  @MainActor
  private static func fill(of face: MenuBarFace, isDark: Bool) -> NSColor? {
    switch face {
    case .needsYou: .vaporPrimary
    case .error: NSColor(isDark ? .vaporErrorOnDark : .vaporErrorOnLight)
    case .inSync, .syncing, .notRunning, .cloudAway: nil
    }
  }

  /// The template image of a face. `nil` when the resource is missing or
  /// holds no pixels (a truncated file), so the caller shows the name of
  /// the app instead of an empty status item.
  static func load(_ face: MenuBarFace, isDark: Bool = true) -> NSImage? {
    load(resourceName(of: face, isDark: isDark))
  }

  static func load(_ name: String) -> NSImage? {
    let bundle = VaporResourceBundle.resolve(containing: contains(_:))
    guard let image = bundle.image(forResource: name),
      !image.representations.isEmpty
    else {
      return nil
    }
    return image
  }

  /// Every face as the status item shows it, or `nil` when a file is
  /// missing.
  @MainActor
  static func loadSet() -> MenuBarIconSet? {
    var images: [MenuBarIconSet.Key: NSImage] = [:]
    for face in MenuBarFace.allCases {
      for isDark in [true, false] {
        guard let template = load(face, isDark: isDark) else {
          return nil
        }
        images[.init(face: face, isDark: isDark)] =
          fill(of: face, isDark: isDark).map { filled(template, with: $0) } ?? template
      }
    }
    return MenuBarIconSet(images: images)
  }

  /// The shape of a template filled with `fill`, rasterised once per
  /// scale the template carries so the status item gets crisp 1x and 2x
  /// pixels.
  static func filled(_ template: NSImage, with fill: NSColor) -> NSImage {
    let image = NSImage(size: template.size)
    image.isTemplate = false
    for representation in template.representations {
      guard
        let bitmap = NSBitmapImageRep(
          bitmapDataPlanes: nil,
          pixelsWide: representation.pixelsWide,
          pixelsHigh: representation.pixelsHigh,
          bitsPerSample: 8,
          samplesPerPixel: 4,
          hasAlpha: true,
          isPlanar: false,
          colorSpaceName: .deviceRGB,
          bytesPerRow: 0,
          bitsPerPixel: 0
        ),
        let context = NSGraphicsContext(bitmapImageRep: bitmap)
      else {
        continue
      }
      let pixelBounds = NSRect(
        x: 0, y: 0, width: representation.pixelsWide, height: representation.pixelsHigh)
      NSGraphicsContext.saveGraphicsState()
      NSGraphicsContext.current = context
      representation.draw(in: pixelBounds)
      fill.set()
      pixelBounds.fill(using: .sourceAtop)
      NSGraphicsContext.restoreGraphicsState()
      // The point size is what pairs a 44 × 36 bitmap with the 22 × 18
      // image as its 2x scale.
      bitmap.size = template.size
      image.addRepresentation(bitmap)
    }
    return image
  }

  private static func contains(_ bundle: Bundle) -> Bool {
    bundle.url(forResource: resourceName(of: .inSync, isDark: true), withExtension: "png") != nil
  }
}

/// The images of each face. `MenuBarIcon.loadSet` makes one only when it
/// has them all.
struct MenuBarIconSet {
  struct Key: Hashable {
    let face: MenuBarFace
    let isDark: Bool
  }

  fileprivate let images: [Key: NSImage]

  func image(of face: MenuBarFace, isDark: Bool) -> NSImage? {
    images[Key(face: face, isDark: isDark)]
  }
}
