import AppKit
import ImageIO
import SwiftUI
import VaporCore

/// The orb that stands for a profile: a ball of the material of the mark,
/// in the colours of the profile, or with the picture of its account on it.
struct Orb: View {
  let colors: OrbColors
  /// A picture that cannot be read shows as the orb.
  var picture: String?
  var size: CGFloat = 24
  /// Something in this profile needs the user.
  var needsUser = false
  @Environment(\.colorScheme) private var colorScheme

  var body: some View {
    let isDark = colorScheme == .dark
    Group {
      if let image = picture.flatMap({ Self.image(at: $0, size: size, isDark: isDark) })
        ?? Self.image(of: colors, size: size)
      {
        Image(nsImage: image)
          .interpolation(.high)
      } else {
        Circle().fill(Color.vaporChartQuiet)
      }
    }
    .frame(width: size, height: size)
    .shadow(color: .black.opacity(0.14), radius: size / 24, y: size / 24)
    .overlay(alignment: .topTrailing) {
      if needsUser {
        Circle()
          .fill(Color.vaporAccent)
          .frame(width: 9, height: 9)
          .padding(2)
          .background(Color.vaporPanel, in: Circle())
          .offset(x: 4, y: -4)
      }
    }
    .accessibilityHidden(true)
  }

  private enum Key: Hashable {
    case colors(OrbColors, CGFloat)
    case picture(String, CGFloat, isDark: Bool)
  }

  /// `nil` for a picture that cannot be read, so nobody reads it again.
  @MainActor private static var images: [Key: NSImage?] = [:]

  /// The picture of an account, round, with the light of the orbs on it: soft
  /// from the upper left, a little shade at the lower right, and a fine edge.
  @MainActor
  static func image(at path: String, size: CGFloat, isDark: Bool) -> NSImage? {
    let key = Key.picture(path, size, isDark: isDark)
    if let known = images[key] {
      return known
    }
    let image = rounded(path, size: size, isDark: isDark)
    // One that is not there can come under the same name again.
    if image != nil || FileManager.default.fileExists(atPath: path) {
      images[key] = .some(image)
    }
    return image
  }

  /// The picture of a file. One with many more points than an account has is
  /// none: a small file can hold a very large picture.
  private static func load(_ path: String) -> CGImage? {
    let largest = 2_048
    let file = URL(filePath: path) as CFURL
    guard let source = CGImageSourceCreateWithURL(file, nil),
      let facts = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
      let width = facts[kCGImagePropertyPixelWidth] as? Int,
      let height = facts[kCGImagePropertyPixelHeight] as? Int,
      1...largest ~= width, 1...largest ~= height
    else {
      return nil
    }
    return CGImageSourceCreateImageAtIndex(source, 0, nil)
  }

  private static func rounded(_ path: String, size: CGFloat, isDark: Bool) -> NSImage? {
    let pixels = Int(size * 2)
    guard
      let picture = load(path),
      let space = CGColorSpace(name: CGColorSpace.sRGB),
      let context = CGContext(
        data: nil, width: pixels, height: pixels, bitsPerComponent: 8, bytesPerRow: 0,
        space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
    else {
      return nil
    }
    let side = CGFloat(pixels)
    let bounds = CGRect(x: 0, y: 0, width: side, height: side)
    context.interpolationQuality = .high
    context.addEllipse(in: bounds)
    context.clip()
    context.setFillColor(PictureGround.color(under: picture, isDark: isDark))
    context.fill(bounds)
    let scale = side / CGFloat(min(picture.width, picture.height))
    let drawn = CGSize(
      width: CGFloat(picture.width) * scale, height: CGFloat(picture.height) * scale)
    context.draw(
      picture,
      in: CGRect(
        x: (side - drawn.width) / 2, y: (side - drawn.height) / 2, width: drawn.width,
        height: drawn.height))
    func light(_ gray: CGFloat, _ stops: [(CGFloat, CGFloat)], at x: CGFloat, _ y: CGFloat) {
      let colors = stops.map { CGColor(gray: gray, alpha: $0.1) } as CFArray
      guard
        let gradient = CGGradient(
          colorsSpace: nil, colors: colors, locations: stops.map(\.0))
      else {
        return
      }
      let center = CGPoint(x: x * side, y: y * side)
      context.drawRadialGradient(
        gradient, startCenter: center, startRadius: 0, endCenter: center, endRadius: side,
        options: [])
    }
    // The origin is at the lower left.
    light(1, [(0, 0.36), (0.45, 0)], at: 0.3, 0.8)
    light(0, [(0, 0), (0.62, 0), (1, 0.3)], at: 0.34, 0.72)
    light(1, [(0, 0), (0.45, 0), (0.5, 0.4)], at: 0.5, 0.5)
    guard let made = context.makeImage() else {
      return nil
    }
    return NSImage(cgImage: made, size: NSSize(width: size, height: size))
  }

  /// The picture for a Retina screen. It is made one time for each size.
  @MainActor
  private static func image(of colors: OrbColors, size: CGFloat) -> NSImage? {
    let key = Key.colors(colors, size)
    if let known = images[key] {
      return known
    }
    let pixels = Int(size * 2)
    guard
      let provider = CGDataProvider(data: Data(colors.pixels(size: pixels)) as CFData),
      let space = CGColorSpace(name: CGColorSpace.sRGB),
      let picture = CGImage(
        width: pixels, height: pixels, bitsPerComponent: 8, bitsPerPixel: 32,
        bytesPerRow: pixels * 4, space: space,
        bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
        provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
    else {
      return nil
    }
    let image = NSImage(cgImage: picture, size: NSSize(width: size, height: size))
    images[key] = image
    return image
  }
}

#Preview("Orbs") {
  let ids = [
    "main", "work", "family", "photos", "studio", "music", "school", "travel", "archive", "design",
    "recipes", "garden",
  ]
  let colors = OrbColors.all(for: ids)
  VStack(spacing: 24) {
    ForEach([64.0, 28, 20], id: \.self) { size in
      HStack(spacing: 24) {
        ForEach(ids, id: \.self) { id in
          colors[id].map { Orb(colors: $0, size: size) }
        }
      }
    }
  }
  .padding(40)
}
