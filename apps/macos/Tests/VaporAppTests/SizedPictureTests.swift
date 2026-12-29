import CoreGraphics
import Testing

@testable import Vapor

/// Black and white by turns: the finest pattern that a picture can have.
private func pattern(_ width: Int, _ height: Int) throws -> CGImage {
  let context = try #require(
    CGContext(
      data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
      space: CGColorSpace(name: CGColorSpace.sRGB)!,
      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
  for row in 0..<height {
    for column in 0..<width {
      let light: CGFloat = (row + column).isMultiple(of: 2) ? 1 : 0
      context.setFillColor(CGColor(srgbRed: light, green: light, blue: light, alpha: 1))
      context.fill(CGRect(x: column, y: row, width: 1, height: 1))
    }
  }
  return try #require(context.makeImage())
}

private func points(_ image: CGImage) throws -> [SIMD4<UInt8>] {
  var points = [SIMD4<UInt8>](repeating: .zero, count: image.width * image.height)
  try points.withUnsafeMutableBytes { bytes in
    let context = try #require(
      CGContext(
        data: bytes.baseAddress, width: image.width, height: image.height, bitsPerComponent: 8,
        bytesPerRow: image.width * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
    context.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
  }
  return points
}

/// A look at a few points for each pixel gives black, white, or stripes.
@Test
func aPixelOfAShrunkPictureIsTheMeanOfAllThatItCovers() throws {
  let small = try #require(SizedPictures.shrunk(try pattern(876, 520), columns: 62))
  #expect(small.width == 62)
  #expect(small.height == 37)
  // The last row is only in part covered.
  for point in try points(small).prefix(62 * 36) {
    #expect((118...138).contains(point.x) && point.w > 250, "\(point)")
  }
}

@Test @MainActor
func theMarkIsMadeOnceForASizeAndHasSoftEdges() throws {
  for isRed in [false, true] {
    let mark = try #require(MarkImage.picture(columns: 124, isRed: isRed))
    #expect(MarkImage.picture(columns: 124, isRed: isRed) === mark)
    let solid = try points(mark).map(\.w)
    // Each row with a part of the mark begins and ends at a point that is
    // covered in part.
    #expect(solid.count { $0 > 20 && $0 < 235 } > 300)
    #expect(solid.count { $0 == 255 } > 2_000)
  }
}
