import AppKit
import SwiftUI
import Testing
import VaporTestSupport

@testable import Vapor
@testable import VaporCore
@testable import VaporShell

// How high the windows get that take their height from what they show: never
// higher than a small screen has room for, and with their buttons in it.

/// The visible part of a screen of 1280 by 800 points, without the menu bar
/// and a Dock of the usual size.
private let smallScreen = CGRect(x: 0, y: 80, width: 1280, height: 690)

@MainActor
private func height(of view: some View) -> CGFloat {
  let host = NSHostingView(rootView: view)
  host.layoutSubtreeIfNeeded()
  return host.fittingSize.height
}

private let filesystem = ProviderChoice(
  id: "filesystem", name: "Filesystem", suggestedCloudFolder: "/Users/mary/cloud/Vapor",
  cloudOnDevice: true)
private let drive = ProviderChoice(
  id: "gdrive", name: "Google Drive", needsSignIn: true, suggestedCloudFolder: "/Vapor")

/// The first setup of an install that is signed in to Google Drive already, at
/// the page of the folder on this Mac.
@MainActor
private func setup() async throws -> (AppFixture, SetupModel) {
  let app = try AppFixture(firstStart: true)
  app.controller.providerChoices = [filesystem, drive]
  app.controller.pendingSignInList = [
    PendingSignIn(profileId: VaporConstants.Defaults.profileId, provider: drive.id)
  ]
  app.controller.bootstrapResult = .notSetUp
  app.controller.healths = [.notInstalled]
  app.controller.statuses = [nil]
  app.controller.checkAnswer = {
    ProfileCheck(
      local: $0.local.map { CheckedFolder(path: $0, state: .new) },
      cloud: $0.cloud.map { CheckedFolder(path: $0, state: .new) })
  }
  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()
  let setup = try #require(app.viewModel.setup)
  await settle(app, setup)
  return (app, setup)
}

@MainActor
private func settle(_ app: AppFixture, _ setup: SetupModel) async {
  for queue in [setup.reads, setup.signIns, setup.writes] {
    await app.settle(queue)
  }
}

private func folders(_ count: Int) -> @Sendable (String?) -> CloudFolderListing {
  { path in
    CloudFolderListing(
      path: path ?? "/", parent: nil,
      folders: (0..<count).map { .init(name: "Folder \($0)", path: "/Folder \($0)") })
  }
}

@MainActor
@Test
func thePageOfTheCloudFolderHasOneHeightHoweverManyFoldersThereAre() async throws {
  let (app, setup) = try await setup()
  setup.goOn()
  await settle(app, setup)
  try #require(setup.flow.screen == .cloudFolder)
  let browser = try #require(setup.cloudBrowser)

  var heights: [String: CGFloat] = [:]
  for count in [0, 1, 40] {
    app.controller.listingAnswer = folders(count)
    browser.open(nil)
    heights["\(count) folders, reading"] = height(
      of: SetupView(viewModel: app.viewModel, setup: setup))
    await app.settle(browser.queue)
    heights["\(count) folders"] = height(of: SetupView(viewModel: app.viewModel, setup: setup))
  }
  #expect(Set(heights.values).count == 1, "\(heights)")
  #expect(heights.values.allSatisfy { $0 < smallScreen.height - 60 }, "\(heights)")
}

@MainActor
@Test
func everyPageOfTheSetupFitsOnASmallScreen() async throws {
  let (app, setup) = try await setup()
  var heights: [String: CGFloat] = [:]
  var seen: Set<String> = []
  while seen.insert("\(setup.flow.screen)").inserted {
    heights["\(setup.flow.screen)"] = height(
      of: SetupView(viewModel: app.viewModel, setup: setup))
    if setup.flow.screen == .start {
      break
    }
    setup.goOn()
    await settle(app, setup)
  }
  while setup.flow.canGoBack, setup.flow.screens.first != setup.flow.screen {
    setup.goBack()
    heights["\(setup.flow.screen)"] = height(
      of: SetupView(viewModel: app.viewModel, setup: setup))
  }
  #expect(heights.count >= 3, "\(heights)")
  #expect(heights.values.allSatisfy { $0 < smallScreen.height - 60 }, "\(heights)")
}

@MainActor
@Test
func aPageThatIsHigherThanItsRoomScrolls() {
  func page(_ content: CGFloat, most: CGFloat) -> CGFloat {
    height(
      of: UpTo(most: most) { ScrollView { Color.clear.frame(width: 100, height: content) } }
        .fixedSize(horizontal: false, vertical: true))
  }
  #expect(page(200, most: 500) == 200)
  #expect(page(2000, most: 500) == 500)
  // A list in a window takes what the window has left for it.
  let list = VStack(spacing: 0) {
    UpTo { ScrollView { Color.clear.frame(width: 100, height: 2000) } }
    Color.clear.frame(height: 40)
  }
  #expect(height(of: list.frame(height: 300)) == 300)
}

@MainActor
@Test
func aWindowThatGrowsKeepsItsLowerEdgeOnTheScreen() {
  let whole = CGRect(x: 100, y: 200, width: 620, height: 500)
  #expect(ScreenRoom.inSight(whole, of: smallScreen) == whole)
  let low = CGRect(x: 100, y: 20, width: 620, height: 500)
  #expect(ScreenRoom.inSight(low, of: smallScreen).minY == smallScreen.minY + ScreenRoom.margin)
  let high = CGRect(x: 100, y: -200, width: 620, height: 690)
  #expect(ScreenRoom.inSight(high, of: smallScreen).maxY == smallScreen.maxY)
}

@MainActor
@Test
func theWindowOfTheMenuBarFitsOnASmallScreenWithManyProfilesAndLongNames() async throws {
  let app = try AppFixture()
  let long = String(repeating: "a very long name ", count: 14)
  app.controller.profileList = (0..<30).map {
    SyncProfile(id: "p\($0)", name: "\(long)\($0)", providerKind: "filesystem")
  }
  app.controller.timelineAnswer = TimelineEventList(
    oldestFirst: (0..<9).map {
      TimelineEvent(
        sequence: UInt64($0), profileId: "p0", kind: "file", message: "synced \(long)",
        timestampMs: 1_798_761_600_000 + UInt64($0),
        file: FileChange(path: "\(long)\($0).txt", direction: .up, action: .added))
    })
  app.viewModel.menuOpened()
  app.viewModel.healthMonitor.readNow()
  await app.settle()
  await app.settle(AppShellViewModel.activityQueue)

  var needs: [MenuPanelView.Part: CGFloat] = [:]
  let host = NSHostingView(
    rootView: MenuPanelView(
      viewModel: app.viewModel, isOpen: true, choose: { _ in }, needs: { needs[$0] = $1 }))
  host.frame = CGRect(x: 0, y: 0, width: MenuPanelView.width, height: 300)
  host.layoutSubtreeIfNeeded()
  let whole = try #require(needs[.cards]) + (try #require(needs[.buttons]))
  #expect(whole > 300 && whole < smallScreen.height, "\(needs)")
}

/// A bar that comes and goes with a motion is worse than none, so only a
/// content that is really higher than its room scrolls.
@MainActor
@Test
func onlyAContentThatIsHigherThanItsRoomScrolls() {
  func overflows(_ content: CGFloat, _ room: CGFloat) -> Bool {
    FittingScroll<EmptyView>.overflows(content, in: room)
  }

  #expect(!overflows(400, 400))
  #expect(!overflows(400.5, 400), "rounding")
  #expect(overflows(420, 400))
  #expect(!overflows(400, 0), "nothing is measured yet")
}
