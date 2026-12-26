import AppKit
import SwiftUI
import VaporCore

/// The orb that stands for a profile: a ball of the material of the mark,
/// in the colours of the profile.
struct Orb: View {
  let colors: OrbColors
  var size: CGFloat = 24
  /// Something in this profile needs the user.
  var needsUser = false

  var body: some View {
    Group {
      if let image = Self.image(of: colors, size: size) {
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

  private struct Key: Hashable {
    let colors: OrbColors
    let size: CGFloat
  }

  @MainActor private static var images: [Key: NSImage] = [:]

  /// The picture for a Retina screen. It is made one time for each size.
  @MainActor
  private static func image(of colors: OrbColors, size: CGFloat) -> NSImage? {
    let key = Key(colors: colors, size: size)
    if let image = images[key] {
      return image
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
