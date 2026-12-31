import AppKit
import SwiftUI

/// What shows through the clear parts of the picture of an account: the ground
/// of the theme. A sign that is about as dark or as light as that ground would
/// be lost on it, so it gets a grey on which both can be seen.
enum PictureGround {
  static func color(under picture: CGImage, isDark: Bool) -> CGColor {
    let ground = resolved(.vaporPictureGround, isDark: isDark)
    guard let sign = lightness(of: picture) else {
      return ground
    }
    let grey = resolved(.vaporPictureGrey, isDark: isDark)
    let onGround = contrast(sign, lightness(of: ground))
    return onGround >= least || onGround >= contrast(sign, lightness(of: grey)) ? ground : grey
  }

  /// A sign with less contrast than this is hard to see.
  private static let least = 2.0

  private static func resolved(_ color: Color, isDark: Bool) -> CGColor {
    var resolved = NSColor(color).cgColor
    NSAppearance(named: isDark ? .darkAqua : .aqua)?.performAsCurrentDrawingAppearance {
      resolved = NSColor(color).cgColor
    }
    return resolved
  }

  /// The mean of all that is not clear, `nil` with nothing to see.
  private static func lightness(of picture: CGImage) -> Double? {
    guard let small = SizedPictures.shrunk(picture, columns: 16),
      let space = CGColorSpace(name: CGColorSpace.sRGB)
    else {
      return nil
    }
    var points = [SIMD4<UInt8>](repeating: .zero, count: small.width * small.height)
    let isDrawn = points.withUnsafeMutableBytes { bytes in
      let context = CGContext(
        data: bytes.baseAddress, width: small.width, height: small.height, bitsPerComponent: 8,
        bytesPerRow: small.width * 4, space: space,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
      context?.draw(small, in: CGRect(x: 0, y: 0, width: small.width, height: small.height))
      return context != nil
    }
    // The colours are multiplied by how solid each point is.
    let sum = points.reduce(SIMD4<Double>.zero) { $0 + SIMD4<Double>($1) }
    guard isDrawn, sum.w > 0 else {
      return nil
    }
    return lightness(sum.x / sum.w, sum.y / sum.w, sum.z / sum.w)
  }

  private static func lightness(of color: CGColor) -> Double {
    let parts = (color.components ?? []).map(Double.init)
    return parts.count == 4 ? lightness(parts[0], parts[1], parts[2]) : 0
  }

  /// The relative luminance, from 0 to 1.
  private static func lightness(_ red: Double, _ green: Double, _ blue: Double) -> Double {
    0.2126 * pow(red, 2.2) + 0.7152 * pow(green, 2.2) + 0.0722 * pow(blue, 2.2)
  }

  private static func contrast(_ one: Double, _ other: Double) -> Double {
    (max(one, other) + 0.05) / (min(one, other) + 0.05)
  }
}
