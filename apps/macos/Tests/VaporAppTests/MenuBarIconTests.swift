import AppKit
import Testing
import VaporCore

@testable import Vapor

// The image files of the menu bar mark as the app loads them. How a face
// looks is for the pictures of a Tier VM run.

private let bars = [true, false]

@Test
func eachFaceLoadsAsATemplateImageAtMenuBarPointSize() throws {
  for face in MenuBarFace.allCases {
    for isDark in bars {
      let image = try #require(MenuBarIcon.load(face, isDark: isDark), "\(face)")

      #expect(image.isTemplate, "\(face)")
      #expect(image.size == NSSize(width: 22, height: 18), "\(face)")

      let pixelSizes = Set(image.representations.map { "\($0.pixelsWide)x\($0.pixelsHigh)" })
      #expect(pixelSizes == ["22x18", "44x36"], "\(face)")
    }
  }
}

/// An error and a cloud out of reach have one shape in two colours. The
/// others differ in shape, and a face with a sign has another width of the
/// clear band in a light menu bar.
@Test
func eachFaceHasAShapeOfItsOwn() throws {
  var pictures: Set<Data> = []
  let faces = MenuBarFace.allCases.filter { $0 != .error }
  for face in faces {
    for isDark in bars {
      pictures.insert(
        try #require(MenuBarIcon.load(face, isDark: isDark)?.tiffRepresentation, "\(face)"))
    }
  }
  #expect(pictures.count == faces.count * 2 - 1, "the mark alone has no band")
}

@MainActor
@Test
func onlyWhatAPersonHasToLookAtHasAColour() throws {
  let icons = try #require(MenuBarIcon.loadSet())
  for face in MenuBarFace.allCases {
    for isDark in bars {
      let image = try #require(icons.image(of: face, isDark: isDark), "\(face)")
      #expect(image.isTemplate == (face != .needsYou && face != .error), "\(face)")
      #expect(image.size == NSSize(width: 22, height: 18), "\(face)")
    }
  }
}

@Test
func aFilledFaceKeepsTheShapeAndIsNotATemplate() throws {
  let template = try #require(MenuBarIcon.load(.needsYou))

  let attention = MenuBarIcon.filled(template, with: .vaporPrimary)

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
