import CoreGraphics
import SwiftUI

/// Rasters at the size at which they show. The graphics card looks at four
/// points of a picture for one pixel of the screen, so a picture that is much
/// larger than its place gets edges like stairs. Here a pixel is the mean of
/// all that it covers. Each picture is made one time for a width.
@MainActor
enum SizedPictures {
  private struct Key: Hashable {
    let name: String
    let columns: Int
  }

  private static var made: [Key: CGImage] = [:]

  static func picture(_ name: String, columns: Int, make: () -> CGImage?) -> CGImage? {
    let key = Key(name: name, columns: columns)
    if let picture = made[key] {
      return picture
    }
    let picture = make()
    made[key] = picture
    return picture
  }

  /// `image` with `columns` pixels in a row and the proportions that it has.
  /// A part of the last row that it does not fill stays clear.
  nonisolated static func shrunk(_ image: CGImage, columns: Int) -> CGImage? {
    guard columns > 0 else {
      return nil
    }
    let height = Double(columns) * Double(image.height) / Double(image.width)
    let rows = Int(height.rounded(.up))
    // The first step makes it less than two times smaller, and each one after
    // it exactly two times.
    var times = 1
    while columns * times * 2 <= image.width {
      times *= 2
    }
    var step = image
    var place = CGRect(
      x: 0, y: (Double(rows) - height) * Double(times),
      width: Double(columns * times), height: height * Double(times))
    while true {
      guard
        let context = CGContext(
          data: nil, width: columns * times, height: rows * times, bitsPerComponent: 8,
          bytesPerRow: columns * times * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
          bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
      else {
        return nil
      }
      context.interpolationQuality = .high
      context.draw(step, in: place)
      guard let smaller = context.makeImage() else {
        return nil
      }
      guard times > 1 else {
        return smaller
      }
      step = smaller
      times /= 2
      place = CGRect(x: 0, y: 0, width: columns * times, height: rows * times)
    }
  }
}

/// A raster with one pixel of its own for each pixel of the screen.
struct SizedPicture: View {
  let width: CGFloat
  /// The picture with a number of pixels in a row.
  let picture: @MainActor (Int) -> CGImage?
  @Environment(\.displayScale) private var scale

  var body: some View {
    if let picture = picture(Int((width * scale).rounded())) {
      // At rest the picture has its own size. While the place gets another
      // size, it goes along.
      Image(decorative: picture, scale: scale)
        .resizable()
        .frame(width: CGFloat(picture.width) / scale, height: CGFloat(picture.height) / scale)
    }
  }
}
