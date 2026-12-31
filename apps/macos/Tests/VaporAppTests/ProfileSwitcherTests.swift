import AppKit
import SwiftUI
import Testing
import VaporTestSupport

@testable import Vapor
@testable import VaporCore
@testable import VaporShell

/// How wide the profile at the bottom of the sidebar has to be to show both
/// folders whole.
@MainActor
private func width(of folder: String) async throws -> CGFloat {
  let app = try AppFixture()
  app.controller.profileList = [
    SyncProfile(
      id: "main", name: "Personal", providerKind: VaporConstants.Provider.gdrive,
      localRoot: "/Users/mary/\(folder)", cloudRoot: "/\(folder)")
  ]
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  try #require(app.viewModel.selectedProfile != nil)
  let host = NSHostingView(
    rootView: ProfileSwitcher(viewModel: app.viewModel, isOpen: .constant(false)).fixedSize())
  host.layoutSubtreeIfNeeded()
  return host.fittingSize.width
}

/// The folder on the Mac and the one in the cloud often have one name.
/// "Desktop" is as wide as the widest names of six letters.
@MainActor
@Test
func theSidebarHasRoomForTwoFoldersOfSixLetters() async throws {
  let margins = Design.Size.sidebarMargins
  let room = Design.Size.sidebar - margins.leading - margins.trailing
  for folder in ["Synced", "Summer", "Desktop"] {
    let needed = try await width(of: folder)
    #expect(needed <= room, "\(folder) needs \(needed) of \(room) points")
  }
  #expect(try await width(of: "Downloads") > room, "the measure sees the names")
}
