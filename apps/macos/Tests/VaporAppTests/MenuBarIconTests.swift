import AppKit
import Testing
import VaporCore

@testable import Vapor

// The image files of the menu bar mark as the app loads them. How a face
// looks is for the pictures of a Tier VM run.

@Test
func eachFaceLoadsAsATemplateImageAtMenuBarPointSize() throws {
  for face in MenuBarFace.allCases {
    let image = try #require(MenuBarIcon.load(face), "\(face)")

    #expect(image.isTemplate, "\(face)")
    #expect(image.size == NSSize(width: 22, height: 18), "\(face)")

    let pixelSizes = Set(image.representations.map { "\($0.pixelsWide)x\($0.pixelsHigh)" })
    #expect(pixelSizes == ["22x18", "44x36"], "\(face)")
  }
}

@Test
func eachFaceHasAnImageOfItsOwn() throws {
  let pixels = try MenuBarFace.allCases.map { face in
    try #require(MenuBarIcon.load(face)?.tiffRepresentation, "\(face)")
  }
  #expect(Set(pixels).count == MenuBarFace.allCases.count)
}

/// The face of a sync in two parts, for the ring that turns: the mark at the
/// size of the face, and the ring on a square with whole points.
@Test
func theRingOfASyncIsAPartOfItsOwn() throws {
  let icons = try #require(MenuBarIcon.loadSet())

  #expect(icons.syncingMark.isTemplate && icons.ring.isTemplate)
  #expect(icons.syncingMark.size == NSSize(width: 22, height: 18))
  #expect(icons.ring.size == NSSize(width: 9, height: 9))
  let whole = try #require(icons.image(of: .syncing)?.tiffRepresentation)
  #expect(icons.syncingMark.tiffRepresentation != whole, "the mark has no ring")
}

@Test
func onlyTheFaceThatNeedsTheUserHasAColour() throws {
  let icons = try #require(MenuBarIcon.loadSet())
  for face in MenuBarFace.allCases {
    let image = try #require(icons.image(of: face), "\(face)")
    #expect(image.isTemplate == (face != .needsYou), "\(face)")
    #expect(image.size == NSSize(width: 22, height: 18), "\(face)")
  }
}

@Test
func attentionIconKeepsTheShapeInTheBrandColourAndIsNotATemplate() throws {
  let template = try #require(MenuBarIcon.load(.needsYou))

  let attention = MenuBarIcon.attention(from: template)

  #expect(!attention.isTemplate)
  #expect(attention.size == template.size)
  let pixelSizes = Set(attention.representations.map { "\($0.pixelsWide)x\($0.pixelsHigh)" })
  #expect(pixelSizes == ["22x18", "44x36"])

  for representation in attention.representations {
    let bitmap = try #require(representation as? NSBitmapImageRep)
    let templateBitmap = try #require(
      template.representations.first {
        $0.pixelsWide == bitmap.pixelsWide && $0.pixelsHigh == bitmap.pixelsHigh
      } as? NSBitmapImageRep)
    var opaquePixels = 0
    for y in 0..<bitmap.pixelsHigh {
      for x in 0..<bitmap.pixelsWide {
        let pixel = try #require(bitmap.colorAt(x: x, y: y)).usingColorSpace(.sRGB)!
        let source = try #require(templateBitmap.colorAt(x: x, y: y))
        // The shape is the template's alpha; the colour is the brand's.
        #expect(abs(pixel.alphaComponent - source.alphaComponent) < 0.02)
        if pixel.alphaComponent > 0.9 {
          opaquePixels += 1
          #expect(pixel.redComponent > 0.95)
          #expect(abs(pixel.greenComponent - VaporConstants.Brand.primaryColorGreen) < 0.05)
          #expect(pixel.blueComponent < 0.05)
        }
      }
    }
    #expect(opaquePixels > 0, "the face must have fully covered pixels to tint")
  }
}
