import AppKit
import Testing
import VaporCore

@testable import Vapor

// The files of the icons, the logos, and the sculpture. A missing one shows
// as an empty place, which no other test sees.

@Test @MainActor
func eachPictogramHasItsFile() throws {
  for icon in Pictogram.allCases {
    let image = try #require(icon.image(size: 18), "\(icon)")
    #expect(image.isTemplate, "\(icon)")
    #expect(image.size == NSSize(width: 18, height: 18), "\(icon)")
  }
}

@Test @MainActor
func aProviderHasItsOwnArt() {
  let drive = ProviderArt.of(VaporConstants.Provider.gdrive)
  guard case .logo = drive.icon else {
    Issue.record("Google Drive has no logo")
    return
  }
  #expect(drive.signInButton != nil)
  // A folder on a disk is no product of somebody, and has no sign-in.
  guard case .pictogram(.disk) = ProviderArt.of(VaporConstants.Provider.filesystem).icon else {
    Issue.record("A folder on a disk has another icon")
    return
  }
  #expect(ProviderArt.of(VaporConstants.Provider.filesystem).signInButton == nil)
}

@Test @MainActor
func theSculptureLoads() {
  #expect(MarkImage.load() != nil)
}
