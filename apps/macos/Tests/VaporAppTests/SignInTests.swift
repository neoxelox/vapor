import Combine
import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// The browser sign-in that the user starts from a notice: each profile
// has its own, and a press always starts one.

private let home = SignInRequest(
  providerKind: "gdrive", profileId: "home", profileName: "Home")
private let work = SignInRequest(
  providerKind: "gdrive", profileId: "work", profileName: "Work")

private func denied(_ reason: String) -> VaporCLIServiceError {
  .commandFailed(arguments: [], exitCode: 1, standardError: "vapor: \(reason)\n")
}

private func failed(_ reason: String) -> SignInProgress {
  .failed(ActionFailure(action: .signIn, reason: reason))
}

/// An app whose daemon asks for the sign-ins of `requests`. The app reads the
/// list of the profiles at its start, and again only with other settings.
@MainActor
private func appThatAsks(
  for requests: [SignInRequest], profiles: [SyncProfile] = []
) async throws -> AppFixture {
  let app = try AppFixture()
  app.controller.profileList = profiles
  app.controller.statuses = [.sample(runState: "error", signInRequired: requests)]
  app.controller.signInsWait = true
  app.viewModel.bootstrapDaemonLifecycleIfNeeded()
  await app.settle()
  app.controller.operations = []
  return app
}

@MainActor
@Test
func aSecondPressEndsTheSignInThatWaitsAndStartsAnother() async throws {
  let app = try await appThatAsks(for: [home])
  var seen: [SignInProgress?] = []
  let watch = app.viewModel.$state.map { $0.signIns["home"] }.removeDuplicates()
    .sink { seen.append($0) }
  defer { watch.cancel() }

  app.viewModel.signIn(profile: "home")
  app.controller.waitForSignIn()
  app.viewModel.signIn(profile: "home")
  app.controller.waitForSignIn()
  app.controller.failures["sign-in(home)"] = denied("access_denied")
  app.controller.finishSignIn(of: "home")
  await app.settle()

  #expect(app.controller.operations.filter { $0 == "sign-in(home)" }.count == 2)
  #expect(app.controller.operations.filter { $0 == "sign-in-ended(home)" }.count == 1)
  #expect(
    seen == [nil, .waitsForBrowser, failed("access_denied")],
    "the end of the first one is no news for the user")
}

@MainActor
@Test
func theMenuStartsTheSignInAndSaysHowFarItIs() async throws {
  let app = try await appThatAsks(for: [home])
  var windowsShown = 0
  app.viewModel.presentMainWindow = { windowsShown += 1 }
  func says() -> [String?] {
    let items = app.viewModel.menuContent.items
    return [items[.status]?.detail, items[.stateAction]?.title, items[.stateAction]?.detail]
  }
  #expect(app.viewModel.menuContent.signInKind == home.providerKind)
  #expect(says() == ["Your changes are safe until then", "Continue with Google", nil])

  app.viewModel.choose(.stateAction)
  app.controller.waitForSignIn()
  #expect(says() == ["Go on in your browser", "Continue with Google", nil])
  app.controller.failures["sign-in(home)"] = denied("a reason")
  app.controller.finishSignIn(of: "home")
  await app.settle()
  #expect(
    says() == [
      "Your changes are safe until then", "Continue with Google",
      "The sign-in didn’t work: a reason",
    ])
  #expect(windowsShown == 0, "the menu says it all")

  // The daemon has not read a stored one yet, and nothing is left to do.
  app.viewModel.state.signIns = ["home": .stored]
  #expect(says() == ["Signed in, sync goes on in a moment", nil, nil])
}

@MainActor
@Test
func theMenuSignsInTheProfileThatItShows() async throws {
  let profiles = [home, work].map {
    SyncProfile(id: $0.profileId, name: $0.profileId, providerKind: $0.providerKind)
  }
  let app = try await appThatAsks(for: [home, work], profiles: profiles)
  defer { app.viewModel.endSignIns() }
  try #require(app.viewModel.menuProfiles.count == 2)
  for request in [work, home] {
    app.viewModel.showInMenu(request.profileId)
    app.controller.operations = []
    app.viewModel.choose(.stateAction)
    app.controller.waitForSignIn()
    try #require(app.controller.operations.contains("sign-in(\(request.profileId))"))
    app.controller.failures["sign-in(\(request.profileId))"] = denied(request.profileId)
    app.controller.finishSignIn(of: request.profileId)
    await app.settle()
    #expect(
      app.viewModel.menuContent.items[.stateAction]?.detail
        == "The sign-in didn’t work: \(request.profileId)")
  }
}

@MainActor
@Test
func theSignInsOfTwoProfilesDoNotWaitForEachOther() async throws {
  let app = try await appThatAsks(for: [home, work])

  app.viewModel.signIn(profile: "home")
  app.viewModel.signIn(profile: "work")
  // Both browsers are open at one time.
  app.controller.waitForSignIn()
  app.controller.waitForSignIn()

  // A press for one leaves the other alone.
  app.viewModel.signIn(profile: "work")
  app.controller.waitForSignIn()
  #expect(app.viewModel.state.signIns == ["home": .waitsForBrowser, "work": .waitsForBrowser])

  app.controller.failures["sign-in(home)"] = denied("access_denied")
  app.controller.failures["sign-in(work)"] = denied("timed out")
  app.controller.finishSignIn(of: "home")
  app.controller.finishSignIn(of: "work")
  await app.settle()

  #expect(!app.controller.operations.contains("sign-in-ended(home)"))
  #expect(
    app.viewModel.state.signIns == ["home": failed("access_denied"), "work": failed("timed out")],
    "each profile has its own reason")

  // A sign-in from a terminal ends the reason of its profile only.
  app.viewModel.apply(reading(asking: [work]))
  #expect(app.viewModel.state.signIns == ["work": failed("timed out")])
}

@MainActor
@Test
func aSignInThatIsStoredBringsTheAppBackAndReadsTheDaemon() async throws {
  let app = try await appThatAsks(for: [home])
  var windowsShown = 0
  app.viewModel.presentMainWindow = { windowsShown += 1 }
  app.viewModel.panes = [AccessibilityID.Sidebar.overview, AccessibilityID.Sidebar.activity]
  app.viewModel.selectedPane = AccessibilityID.Sidebar.activity
  app.viewModel.signIn(profile: "home")
  app.controller.waitForSignIn()
  #expect(windowsShown == 0)
  app.controller.statuses = [.sample()]

  app.controller.finishSignIn(of: "home")
  await app.settle()

  #expect(windowsShown == 1)
  #expect(!app.viewModel.userOpensMainWindow, "the sign-in opened it")
  #expect(
    app.viewModel.selectedPane == AccessibilityID.Sidebar.overview,
    "the window says there that the sign-in is stored")
  #expect(app.controller.operations == ["sign-in(home)", "service-status", "status"])
  #expect(app.viewModel.state.signInRequired.isEmpty)
  #expect(app.viewModel.state.signIns.isEmpty)
  #expect(app.viewModel.state.syncState == .idle)
}

@MainActor
@Test
func aStoredSignInLivesThroughAReadThatBeganBeforeIt() async throws {
  let app = try await appThatAsks(for: [home])
  var seen: [SignInProgress?] = []
  let watch = app.viewModel.$state.map { $0.signIns["home"] }.removeDuplicates()
    .sink { seen.append($0) }
  defer { watch.cancel() }

  app.viewModel.signIn(profile: "home")
  app.controller.waitForSignIn()
  let answer = app.readThatWaits()
  app.controller.finishSignIn(of: "home")
  await app.settle(app.viewModel.signInQueue)
  answer()
  await app.settle()

  #expect(seen == [nil, .waitsForBrowser, .stored], "the window does not ask again")
}

@MainActor
@Test
func aStoredSignInWaitsForTheDaemonAndAsksAgainWhenTheCloudRefusesIt() async throws {
  let app = try await appThatAsks(for: [home])
  app.controller.signInsWait = false
  app.viewModel.signIn(profile: "home")
  await app.settle()
  #expect(app.viewModel.state.signIns == ["home": .stored], "the daemon did not look yet")

  // An action of the user in between starts reads of its own.
  app.controller.failures["sign-in(work)"] = denied("access_denied")
  app.viewModel.signIn(profile: "work")
  await app.settle()
  app.viewModel.syncNow()
  await app.settle()
  #expect(app.viewModel.state.signIns["home"] == .stored, "the reads of an action wait too")

  app.viewModel.apply(reading(asking: [home]))
  #expect(app.viewModel.state.signIns.isEmpty, "the notice offers Sign In again")
  #expect(app.viewModel.state.signInRequired == [home])
}

@MainActor
@Test
func aStoredSignInSaysNothingMoreWhenNoDaemonRuns() async throws {
  let app = try await appThatAsks(for: [home, work])
  app.viewModel.signIn(profile: "home")
  app.controller.waitForSignIn()

  // The user turned off the start at login while the browser was open.
  app.controller.healths = [.notInstalled]
  app.controller.finishSignIn(of: "home")
  await app.settle()

  #expect(app.viewModel.state.signIns.isEmpty, "nothing starts sync again in a few seconds")
  #expect(app.viewModel.state.signInRequired == [work], "and the other profile still asks")

  // A daemon that is on its way takes the sign-in when it is there.
  app.viewModel.state.signInRequired = [home]
  app.viewModel.state.signIns = ["home": .stored]
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true), status: nil,
      isFollowedUp: true))
  #expect(app.viewModel.state.signIns == ["home": .stored])
  #expect(app.viewModel.state.signInRequired == [home])
}

@MainActor
@Test
func anActionAfterAStoredSignInAddsNoReadsForIt() async throws {
  let app = try await appThatAsks(for: [home])
  let followUps = app.holdFollowUps()
  app.controller.signInsWait = false

  // The daemon answers, so a restart has nothing more to wait for.
  app.viewModel.restartDaemon()
  await app.settle()
  #expect(followUps.count == 0)

  app.viewModel.signIn(profile: "home")
  await app.settle()
  #expect(followUps.count == 1)
  app.viewModel.restartDaemon()
  await app.settle()
  #expect(followUps.count == 1, "the sign-in has its own reads")
  #expect(app.viewModel.state.signIns == ["home": .stored])

  app.controller.statuses = [.sample()]
  followUps.runNext()
  await app.settle()
  #expect(followUps.count == 0)
  #expect(app.viewModel.state.signIns.isEmpty)
}

@MainActor
@Test
func theEndOfTheAppEndsEverySignInThatWaits() async throws {
  let app = try await appThatAsks(for: [home, work])
  app.viewModel.signIn(profile: "home")
  app.viewModel.signIn(profile: "work")
  app.controller.waitForSignIn()
  app.controller.waitForSignIn()

  app.viewModel.endSignIns()
  await app.settle()

  #expect(
    Set(app.controller.operations.filter { $0.hasPrefix("sign-in-ended") })
      == ["sign-in-ended(home)", "sign-in-ended(work)"])
}

private func reading(asking requests: [SignInRequest]) -> DaemonReading {
  DaemonReading(
    service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
    status: .sample(runState: "error", signInRequired: requests))
}
