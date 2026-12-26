import AppKit
import VaporCore

/// The status item images: the monochrome Vapor mark, and the mark with a
/// round sign for each state that has one, from `assets/macos/menubar`.
/// `scripts/swift/resources.sh` mirrors them into the resource bundle. A
/// file name ends in `Template`, so AppKit pairs the 1x and 2x files into
/// one image, marks it as a template, and tints it for the current menu
/// bar appearance.
///
/// The face for the moments Vapor is waiting on the user
/// (`AppShellState.menuBarFace`) is its shape filled with the brand
/// colour. That one is deliberately not a template, so AppKit leaves the
/// colour alone whatever the menu bar appearance.
enum MenuBarIcon {
  /// The two parts of the face of a sync, whose ring turns.
  static let syncingMark = "VaporMenuBarSyncingMarkTemplate"
  static let ring = "VaporMenuBarRingTemplate"

  static func resourceName(of face: MenuBarFace) -> String {
    switch face {
    case .inSync:
      return "VaporMenuBarTemplate"
    case .syncing:
      return "VaporMenuBarSyncingTemplate"
    case .notRunning:
      return "VaporMenuBarNotRunningTemplate"
    case .needsYou:
      return "VaporMenuBarNeedsYouTemplate"
    }
  }

  /// The template image of a face. `nil` when the resource is missing or
  /// holds no pixels (a truncated file), so the caller shows the name of
  /// the app instead of an empty status item.
  static func load(_ face: MenuBarFace) -> NSImage? {
    load(resourceName(of: face))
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
  static func loadSet() -> MenuBarIconSet? {
    var images: [MenuBarFace: NSImage] = [:]
    for face in MenuBarFace.allCases {
      guard let template = load(face) else {
        return nil
      }
      images[face] = face == .needsYou ? attention(from: template) : template
    }
    guard let syncingMark = load(Self.syncingMark), let ring = load(Self.ring) else {
      return nil
    }
    return MenuBarIconSet(images: images, syncingMark: syncingMark, ring: ring)
  }

  /// The shape of a template filled with `fill`, rasterised once per
  /// scale the template carries so the status item gets crisp 1x and 2x
  /// pixels.
  static func attention(from template: NSImage, fill: NSColor = .vaporPrimary) -> NSImage {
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
    bundle.url(forResource: resourceName(of: .inSync), withExtension: "png") != nil
  }
}

/// The image of each face. `MenuBarIcon.loadSet` makes one only when it
/// has them all.
struct MenuBarIconSet {
  fileprivate let images: [MenuBarFace: NSImage]
  /// The mark behind the ring, and the ring that turns.
  let syncingMark: NSImage
  let ring: NSImage

  func image(of face: MenuBarFace) -> NSImage? {
    images[face]
  }
}
