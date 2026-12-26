import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// The words of the page Analytics for the codes of the core.

private func verdict(
  _ code: String, state: String = "look", values: String = "{}"
) throws -> StatsSummary.Verdict {
  try JSONDecoder().decode(
    StatsSummary.Verdict.self,
    from: Data(
      #"{"state": "\#(state)", "code": "\#(code)", "values": \#(values), "text": "From the core."}"#
        .utf8))
}

@MainActor
@Test
func eachVerdictHasShortWordsOfItsOwn() throws {
  let app = try AppFixture()
  let known: [(code: String, values: String)] = [
    ("all-well", "{}"), ("held-back", #"{"cause": "in-use", "seconds": 90}"#),
    ("did-not-run", "{}"), ("paused", "{}"), ("ran-little", #"{"seconds": 600}"#),
    ("needs-you", #"{"profiles": 1}"#), ("stopped-by-itself", #"{"times": 3}"#),
    ("files-stuck", #"{"files": 2}"#), ("slower-than-needed", #"{"seconds": 6}"#),
    ("cloud-refuses", #"{"refusedPercent": 4.5}"#), ("bad-connection", #"{"failedPercent": 7}"#),
    ("too-much-processor", #"{"idlePercent": 1.3, "idleLimit": 0.5}"#),
    ("too-much-processor", #"{"timeOverPercent": 12, "limit": 15}"#),
    ("too-much-memory", #"{"bytes": 900000000, "limitBytes": 400000000}"#),
    ("slow-bytes", #"{"percent": 40}"#), ("many-retries", #"{"failedTries": 40}"#),
    ("many-retries", #"{"failedTries": 40, "cause": "cloud-limit"}"#),
    ("many-retries", #"{"failedTries": 40, "cause": "connection"}"#),
  ]
  for (code, values) in known {
    let words = app.viewModel.headline(of: try verdict(code, values: values))
    #expect(!words.title.contains("stats_"), "\(code)")
    #expect(words.detail?.contains("stats_") == false, "\(code)")
    #expect(words.detail != "From the core.", "\(code)")
  }

  let forTheMac = try verdict("held-back", values: #"{"cause": "battery", "seconds": 90}"#)
  #expect(
    app.viewModel.headline(of: forTheMac).detail?.hasSuffix("to go easy on this Mac.") == true)
  let refused = try verdict(
    "many-retries", values: #"{"failedTries": 40, "cause": "cloud-limit"}"#)
  #expect(app.viewModel.headline(of: refused).title == "A busy cloud")
  let noRoom = try verdict("held-back", values: #"{"cause": "no-room", "seconds": 90}"#)
  #expect(app.viewModel.headline(of: noRoom).detail == "Some files took a little longer.")

  let idle = try verdict("too-much-processor", values: #"{"idlePercent": 1.3, "idleLimit": 0.5}"#)
  // The region of the Mac decides on the decimal mark.
  #expect(
    app.viewModel.headline(of: idle).detail?.replacingOccurrences(of: ",", with: ".")
      == "Vapor used 1.3% of the processor with nothing to do.")
  let over = try verdict("too-much-processor", values: #"{"timeOverPercent": 12, "limit": 15}"#)
  #expect(
    app.viewModel.headline(of: over).detail
      == "Vapor was over your limit of 15% for 12% of the time.")
}

/// A code of a newer core shows in the words of the core, and its state
/// says whether there is something to look at.
@MainActor
@Test
func anUnknownVerdictSaysOnlyWhatItsStateSays() throws {
  let app = try AppFixture()
  func title(_ state: String) throws -> String {
    let words = app.viewModel.headline(of: try verdict("new-code", state: state))
    #expect(words.detail == "From the core.")
    return words.title
  }

  #expect(try title("look") == "Take a look")
  #expect(try title("healthy") == "All good")
  #expect(try title("none") == "Nothing to say yet")
}

/// A part that the app has no word for stands with all others.
@MainActor
@Test
func aPartHasAWordOrIsOther() throws {
  let app = try AppFixture()

  #expect(app.viewModel.name(ofPart: "retrying", of: .speed) == "Trying again")
  #expect(app.viewModel.name(ofPart: "no-room", of: .slowed) == "No room")
  #expect(app.viewModel.name(ofPart: "new-part", of: .slowed) == "Other")
}

/// The kinds on Home add up to the number over them.
@MainActor
@Test
func theFilesOfTodayAreNamedByWhatHappenedToThem() throws {
  let app = try AppFixture()
  func words(added: Double, changed: Double, removed: Double) -> String? {
    app.viewModel.whatHappened(
      to: .init(
        value: added + changed + removed, added: added, changed: changed, removed: removed,
        series: []))
  }

  #expect(words(added: 12, changed: 5, removed: 2) == "12 new, 5 changed, 2 deleted")
  #expect(words(added: 0, changed: 0, removed: 1) == "1 deleted")
}

@MainActor
private func readStats(_ app: AppFixture) async {
  app.viewModel.setStatsOnScreen(false, for: .analytics)
  app.viewModel.setStatsOnScreen(true, for: .analytics)
  await app.settle(AppShellViewModel.statsQueue)
}

private func summary() throws -> StatsSummary {
  try JSONDecoder().decode(
    StatsSummary.self,
    from: Data(
      #"{"range": "today", "verdict": {"state": "healthy", "code": "all-well", "text": "Fine."}, "answers": []}"#
        .utf8))
}

/// Numbers that could not be read again are old, and the page says so in
/// their place. A page that goes reads nothing.
@MainActor
@Test
func theStatisticsAreNeverOldOnes() async throws {
  let app = try AppFixture()
  #expect(app.viewModel.analyticsContent == .reading, "nothing is known yet")
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample(profiles: [.sample(id: "home")]),
      profiles: [SyncProfile(id: "home", name: "Home", providerKind: "gdrive")], questions: nil))

  app.controller.statsAnswer = try summary()
  await readStats(app)
  guard case .summary = app.viewModel.analyticsContent else {
    Issue.record("\(app.viewModel.analyticsContent)")
    return
  }

  app.controller.statsAnswer = nil
  await readStats(app)
  guard case .unreadable = app.viewModel.analyticsContent else {
    Issue.record("\(app.viewModel.analyticsContent)")
    return
  }

  app.controller.operations = []
  app.viewModel.setStatsOnScreen(false, for: .analytics)
  await app.settle(AppShellViewModel.statsQueue)
  #expect(app.controller.operations.isEmpty)
}

@MainActor
@Test
func aVerdictThatNeedsALookNeverSaysThatAllIsWell() throws {
  let app = try AppFixture()
  func title(_ state: String) throws -> String {
    app.viewModel.headline(
      of: try verdict("held-back", state: state, values: #"{"cause": "in-use", "seconds": 90}"#)
    ).title
  }
  #expect(try title("look") == "Take a look")
  #expect(try title("healthy") == app.viewModel.localized("stats_verdict_all_well"))

  let refused = try verdict("cloud-refuses", values: #"{"refusedPercent": 4.5}"#)
  #expect(app.viewModel.headline(of: refused).detail?.contains("The cloud") == true)
  #expect(app.viewModel.title(ofSecond: "a-later-one") == nil)
  #expect(app.viewModel.title(ofSecond: "memory") != nil)
}
