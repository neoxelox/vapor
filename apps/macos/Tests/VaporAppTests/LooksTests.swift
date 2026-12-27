import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// The orbs of the profiles and the theme: what the user sets, and what the
// app keeps of it. How both look is for the pictures.

private let home = SyncProfile(id: "home", name: "Home", providerKind: "filesystem")
private let work = SyncProfile(id: "work", name: "Work", providerKind: "gdrive")
private let photos = SyncProfile(id: "photos", name: "Photos", providerKind: "filesystem")

@MainActor
private func app(_ profiles: [SyncProfile]) async throws -> AppFixture {
  let fixture = try AppFixture()
  fixture.controller.profileList = profiles
  await fixture.read()
  return fixture
}

extension AppFixture {
  fileprivate func read() async {
    viewModel.healthMonitor.readNow()
    await settle()
  }
}

@MainActor
private func kept(by fixture: AppFixture) -> AppMemory {
  AppMemoryStore(vaporDirectoryURL: fixture.rootURL).load()
}

private func orb(_ name: String) throws -> OrbColors.Choice {
  try #require(OrbColors.choices.first { $0.id == name })
}

@MainActor
@Test
func everyOrbHasANameOfItsOwn() throws {
  let viewModel = try AppFixture().viewModel
  let names = OrbColors.choices.map { viewModel.name(of: $0.colors) }

  #expect(names.count == 12)
  #expect(Set(names).count == names.count)
  #expect(OrbColors.choices.allSatisfy { viewModel.has("orb_\($0.id)") })
}

@MainActor
@Test
func theOrbThatTheUserChoosesOutlivesTheApp() async throws {
  let fixture = try await app([home, work])
  let viewModel = fixture.viewModel
  let before = viewModel.orb(of: "work")
  let rose = try orb("rose")

  viewModel.chooseOrb(rose, of: "home")

  #expect(viewModel.orb(of: "home") == rose.colors)
  #expect(viewModel.orb(of: "work") == before)
  let next = AppShellViewModel(
    daemonLifecycleManager: DaemonLifecycleManager(launchAgentController: fixture.controller),
    configurationStore: fixture.store)
  #expect(next.orb(of: "home") == rose.colors)
}

@MainActor
@Test
func theOrbOfAnotherProfileChangesNoOrb() async throws {
  let fixture = try await app([home, work, photos])
  let viewModel = fixture.viewModel
  let shown = [home, work, photos].map { viewModel.orb(of: $0.id) }
  let ofHome = try #require(OrbColors.choices.first { $0.colors == shown[0] })

  // The user may give two profiles one orb.
  viewModel.chooseOrb(ofHome, of: "photos")

  #expect(viewModel.orb(of: "home") == shown[0])
  #expect(viewModel.orb(of: "work") == shown[1])
  #expect(viewModel.orb(of: "photos") == shown[0])
  let new = viewModel.orb(of: "a-new-one")
  #expect(!shown.prefix(2).contains(new), "a new profile takes an orb that no other one has")
}

@MainActor
@Test
func aProfileThatIsGoneTakesItsOrbAlong() async throws {
  let fixture = try await app([home, work])
  fixture.viewModel.chooseOrb(try orb("rose"), of: "work")
  #expect(kept(by: fixture).orbs["work"] == "rose")

  fixture.viewModel.applyProfiles(
    of: DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true), status: nil))
  #expect(kept(by: fixture).orbs["work"] == "rose", "a read with no list says nothing")

  // The app asks for the list again when `vapor.json` changed.
  fixture.controller.profileList = [home]
  try fixture.writeConfiguration("{}")
  await fixture.read()
  #expect(kept(by: fixture).orbs.keys.sorted() == ["home"])
}

@MainActor
@Test
func theThemeIsKeptAndFollowsMacOSUntilTheUserSetsOne() throws {
  let fixture = try AppFixture()
  let viewModel = fixture.viewModel
  var shown: [AppAppearance] = []
  let changes = viewModel.appearances.sink { shown.append($0) }
  defer { changes.cancel() }

  viewModel.setAppearance(.dark)
  viewModel.setAppearance(.dark)
  #expect(kept(by: fixture).appearance == "dark")
  let next = AppShellViewModel(
    daemonLifecycleManager: DaemonLifecycleManager(launchAgentController: fixture.controller),
    configurationStore: fixture.store)
  #expect(next.appearance == .dark)

  viewModel.setAppearance(.auto)
  #expect(shown == [.auto, .dark, .auto])
}

@MainActor
@Test
func aThemeOfAnotherBuildCountsAsAuto() throws {
  let fixture = try AppFixture()
  AppMemoryStore(vaporDirectoryURL: fixture.rootURL).save(AppMemory(appearance: "sepia"))
  let next = AppShellViewModel(
    daemonLifecycleManager: DaemonLifecycleManager(launchAgentController: fixture.controller),
    configurationStore: fixture.store)
  #expect(next.appearance == .auto)
}
