import AppKit
import Foundation
import Testing

@testable import Vapor

/// A square with a bar of one colour in its middle. The rest is clear, or has
/// the colour `ground`.
private func picture(bar: CGColor, on ground: CGColor? = nil) throws -> URL {
  let side = 96
  let context = try #require(
    CGContext(
      data: nil, width: side, height: side, bitsPerComponent: 8, bytesPerRow: 0,
      space: CGColorSpace(name: CGColorSpace.sRGB)!,
      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
  if let ground {
    context.setFillColor(ground)
    context.fill(CGRect(x: 0, y: 0, width: side, height: side))
  }
  context.setFillColor(bar)
  context.fill(CGRect(x: 40, y: 20, width: 16, height: 56))
  let file = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-account-picture-\(UUID().uuidString).png")
  let image = NSBitmapImageRep(cgImage: try #require(context.makeImage()))
  try #require(image.representation(using: .png, properties: [:])).write(to: file)
  return file
}

/// How light the round picture is on its bar and next to it, from 0 to 1.
@MainActor
private func looks(_ bar: CGColor, on ground: CGColor? = nil, isDark: Bool) throws -> (
  bar: CGFloat, ground: CGFloat
) {
  let file = try picture(bar: bar, on: ground)
  defer { try? FileManager.default.removeItem(at: file) }
  let image = try #require(Orb.image(at: file.path, size: 24, isDark: isDark))
  let pixels = NSBitmapImageRep(
    cgImage: try #require(image.cgImage(forProposedRect: nil, context: nil, hints: nil)))
  func light(_ x: Int, _ y: Int) throws -> CGFloat {
    try #require(pixels.colorAt(x: x, y: y)?.usingColorSpace(.sRGB)).brightnessComponent
  }
  return (try light(24, 24), try light(33, 24))
}

@MainActor private let blue = CGColor(srgbRed: 0.4, green: 0.65, blue: 0.95, alpha: 1)
@MainActor private let black = CGColor(srgbRed: 0, green: 0, blue: 0, alpha: 1)
@MainActor private let white = CGColor(srgbRed: 1, green: 1, blue: 1, alpha: 1)

@MainActor
@Test
func aPictureWithClearPartsHasTheGroundOfTheTheme() throws {
  let light = try looks(blue, isDark: false)
  let dark = try looks(blue, isDark: true)
  #expect(light.ground > 0.8 && dark.ground < 0.4, "\(light), \(dark)")

  // One with no clear part is the same in both themes.
  let whole = try looks(black, on: blue, isDark: false)
  #expect(try looks(black, on: blue, isDark: true) == whole)
}

@MainActor
@Test
func aBlackSignAndAWhiteOneCanBeSeenInBothThemes() throws {
  for sign in [black, white] {
    for isDark in [false, true] {
      let seen = try looks(sign, isDark: isDark)
      #expect(abs(seen.bar - seen.ground) > 0.3, "\(seen), dark: \(isDark)")
    }
  }
}
