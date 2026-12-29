import CoreGraphics
import Foundation
import ImageIO
import VaporCore
import simd

/// The sculpture of the app icon, with no tile behind it. It is the layer
/// of the icon document under `assets/macos/Vapor.icon`, which
/// `scripts/swift/resources.sh` mirrors into the resource bundle.
@MainActor
enum MarkImage {
  nonisolated static let resourceName = "VaporSculpture"
  /// The sculpture on its canvas of 1024 points, without the empty margin.
  static let canvas = CGRect(x: 72, y: 243, width: 876, height: 520)
  static let aspectRatio = canvas.width / canvas.height
  /// How far the sculpture lies under the middle of its frame, toward its
  /// shadow, at each width.
  static let drop: CGFloat = 2
  /// What stands at the middle of the words next to the mark, as a part of the
  /// height of the sculpture. The tails are thin and go up to the top, so the
  /// weight of the form lies under the middle of its outline (at 54 % of the
  /// height, measured over all points). The eye takes a place between the two,
  /// nearer to the weight. Letters lie half a point under the middle of their
  /// own frame, which is in this number too.
  static let middle: CGFloat = 0.513

  /// The sculpture with `columns` pixels in a row, from the upper edge of its
  /// frame. The file is much larger than each place in the app, and it does not
  /// stay in memory. `nil` in a checkout where the resource sync has not run.
  static func picture(columns: Int, isRed: Bool = false) -> CGImage? {
    SizedPictures.picture(isRed ? "mark-red" : "mark", columns: columns) {
      isRed
        ? picture(columns: columns).flatMap { inRed($0) }
        : load().flatMap { SizedPictures.shrunk($0, columns: columns) }
    }
  }

  /// The sculpture in the red of an error. The lightness of a point gives
  /// its red, so the light and the depth of the sculpture stay.
  private static func inRed(_ source: CGImage) -> CGImage? {
    guard
      let context = CGContext(
        data: nil, width: source.width, height: source.height, bitsPerComponent: 8,
        bytesPerRow: source.width * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
    else {
      return nil
    }
    context.draw(source, in: CGRect(x: 0, y: 0, width: source.width, height: source.height))
    guard let data = context.data else {
      return nil
    }
    let points = data.bindMemory(to: UInt8.self, capacity: source.width * source.height * 4)
    // The colour of each lightness, so that a point needs no arithmetic.
    let ramp = (0...255).map { red(ofLightness: Double($0) / 255) }
    for point in stride(from: 0, to: source.width * source.height * 4, by: 4) {
      let alpha = Double(points[point + 3])
      guard alpha > 0 else {
        continue
      }
      let light =
        Double(points[point]) * 0.2126 + Double(points[point + 1]) * 0.7152
        + Double(points[point + 2]) * 0.0722
      let color = ramp[min(Int(light / alpha * 255), 255)]
      points[point] = UInt8(color.x * alpha)
      points[point + 1] = UInt8(color.y * alpha)
      points[point + 2] = UInt8(color.z * alpha)
    }
    return context.makeImage()
  }

  /// From the depth of the sculpture to its brightest light.
  private static let reds: [(lightness: Double, color: SIMD3<Double>)] = [
    (0.22, .init(150, 8, 26)), (0.33, .init(196, 18, 34)), (0.48, .init(230, 48, 52)),
    (0.66, .init(249, 112, 106)), (0.90, .init(255, 212, 204)),
  ]

  private static func red(ofLightness lightness: Double) -> SIMD3<Double> {
    guard let above = reds.firstIndex(where: { $0.lightness > lightness }) else {
      return reds[reds.count - 1].color / 255
    }
    guard above > 0 else {
      return reds[0].color / 255
    }
    let (low, high) = (reds[above - 1], reds[above])
    let way = (lightness - low.lightness) / (high.lightness - low.lightness)
    return (low.color + (high.color - low.color) * way) / 255
  }

  static func load() -> CGImage? {
    let bundle = VaporResourceBundle.resolve(containing: { url(in: $0) != nil })
    guard let url = url(in: bundle),
      let source = CGImageSourceCreateWithURL(url as CFURL, nil),
      let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
    else {
      return nil
    }
    return image.cropping(to: canvas)
  }

  private nonisolated static func url(in bundle: Bundle) -> URL? {
    bundle.url(forResource: resourceName, withExtension: "png")
  }
}
