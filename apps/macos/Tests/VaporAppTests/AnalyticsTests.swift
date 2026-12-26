import Foundation
import Testing
import VaporTestSupport

@testable import Vapor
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
  #expect(app.viewModel.headline(of: refused).title == "The cloud is busy")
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

private func summary(
  _ range: StatsRange = .today, state: String = "healthy"
) throws -> StatsSummary {
  let verdict = #"{"state": "\#(state)", "code": "all-well", "text": "Fine."}"#
  return try JSONDecoder().decode(
    StatsSummary.self,
    from: Data(
      #"{"range": "\#(range.rawValue)", "verdict": \#(verdict), "answers": []}"#.utf8))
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

@MainActor
private func show(_ provider: String, in app: AppFixture, also others: [String] = []) {
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample(profiles: (["home"] + others).map { .sample(id: $0) }),
      profiles: (["home"] + others).map {
        SyncProfile(id: $0, name: $0, providerKind: provider)
      }, questions: nil))
}

/// "From 12 PM to 12 PM" would be a week. Only the hours of today say when
/// it was.
@MainActor
@Test
func aBusyCloudNamesTheHoursOfTodayOnly() throws {
  let app = try AppFixture()
  show("gdrive", in: app)
  let hour: Int64 = 3_600_000
  let noon =
    Int64(Calendar.current.startOfDay(for: Date()).timeIntervalSince1970 * 1000) + 12 * hour
  func detail(from since: Int64, to until: Int64) throws -> String? {
    app.viewModel.headline(
      of: try verdict("cloud-refuses", values: #"{"since": \#(since), "until": \#(until)}"#)
    ).detail
  }

  app.viewModel.statsRange = .today
  let today = try #require(try detail(from: noon, to: noon + 2 * hour))
  #expect(today.hasPrefix("Google Drive slowed Vapor down from "))
  #expect(try detail(from: noon, to: noon) == "Google Drive slowed Vapor down for a while.")
  app.viewModel.statsRange = .week
  #expect(
    try detail(from: noon - 96 * hour, to: noon) == "Google Drive slowed Vapor down for a while.")
}

/// Every way to another profile reads its numbers at once, and so does a
/// look at the daemon that failed.
@MainActor
@Test
func theStatisticsFollowTheProfileAndAFailedLook() async throws {
  let app = try AppFixture()
  app.controller.statsAnswer = try summary()
  show("gdrive", in: app, also: ["work"])
  await readStats(app)
  func reads(after change: () -> Void) async -> [String] {
    app.controller.operations = []
    change()
    await app.settle(AppShellViewModel.statsQueue)
    return app.controller.operations.filter { $0.hasPrefix("stats(") }
  }

  #expect(await reads { app.viewModel.openMainWindow(onProfile: "work") } == ["stats(week work)"])
  #expect(await reads { app.viewModel.selectProfile("home") } == ["stats(week home)"])
  #expect(
    await reads {
      app.viewModel.applyFailedReading(VaporCLIServiceError.timedOut(arguments: [], seconds: 1))
    }
      == ["stats(week home)"])
}

/// The choice of the time is the way back, so it stays while a time is read
/// and when it could not be read.
@MainActor
@Test
func theTimesStayWhileOneIsReadAndWhenItFails() async throws {
  let app = try AppFixture()
  #expect(!app.viewModel.offersStatsRanges, "there is no profile yet")
  show("gdrive", in: app)
  #expect(app.viewModel.offersStatsRanges)
  app.controller.statsAnswer = nil
  await readStats(app)
  #expect(app.viewModel.offersStatsRanges)
  app.controller.statsAnswer = try summary()
  await readStats(app)
  #expect(app.viewModel.offersStatsRanges)
}

/// The first look at another time takes nothing off the page: the numbers
/// from before stay, under their own name, until the new ones are there.
@MainActor
@Test
func theNumbersStayUntilThoseOfAnotherTimeAreThere() async throws {
  let app = try AppFixture()
  show("gdrive", in: app, also: ["work"])
  let slowed = try JSONDecoder().decode(
    StatsSummary.Answer.self,
    from: Data(#"{"id": "slowed", "state": "healthy", "value": 90, "series": []}"#.utf8))
  func words(in summary: StatsSummary) -> String? {
    app.viewModel.words(for: slowed, to: .slowed, in: summary).detail
  }
  let week = try summary(.week)
  app.controller.statsAnswer = week
  await readStats(app)

  let month = try summary(.month)
  app.controller.statsAnswer = month
  app.viewModel.showStats(of: .month)
  #expect(app.viewModel.analyticsContent == .summary(week))
  #expect(words(in: week) == app.viewModel.localized("stats_in_week"))
  app.viewModel.showStats(of: .today)
  #expect(app.viewModel.analyticsContent == .summary(week), "nothing newer is there yet")
  app.viewModel.showStats(of: .month)
  await app.settle(AppShellViewModel.statsQueue)
  #expect(app.viewModel.analyticsContent == .summary(month))
  #expect(words(in: month) == app.viewModel.localized("stats_in_month"))

  app.viewModel.selectProfile("work")
  #expect(app.viewModel.analyticsContent == .reading, "they are of another profile")
  #expect(app.viewModel.offersStatsRanges && app.viewModel.offersStatsExport)
  await app.settle(AppShellViewModel.statsQueue)
}

/// Two times are read one after the other. What came of one says nothing
/// about the other.
@MainActor
@Test
func aTimeThatCouldNotBeReadSaysSoAlsoWhenAnotherOneCould() async throws {
  let app = try AppFixture()
  show("gdrive", in: app)
  app.controller.statsAnswer = try summary(.week)
  await readStats(app)

  app.controller.statsAnswer = nil
  app.viewModel.showStats(of: .today)
  await app.settle(AppShellViewModel.statsQueue)
  app.controller.statsAnswer = try summary(.month)
  app.viewModel.showStats(of: .month)
  await app.settle(AppShellViewModel.statsQueue)
  app.viewModel.statsRange = .today
  guard case .unreadable = app.viewModel.analyticsContent else {
    Issue.record("\(app.viewModel.analyticsContent)")
    return
  }
}

/// A young day says nothing yet, and the week before it does.
@MainActor
@Test
func aYoungDayLeadsBackToTheWeek() async throws {
  let app = try AppFixture()
  show("gdrive", in: app)
  app.controller.statsAnswer = try summary(.week)
  await readStats(app)
  app.controller.statsAnswer = try summary(.today, state: "learning")
  app.viewModel.showStats(of: .today)
  await app.settle(AppShellViewModel.statsQueue)

  #expect(app.viewModel.analyticsContent == .learning)
  #expect(app.viewModel.offersStatsRanges)
  #expect(!app.viewModel.offersStatsExport)
}

@MainActor
@Test
func theLimitNamesTheHigherOneForAMacThatNobodyUses() throws {
  let app = try AppFixture(vaporJSON: #"{"idleBoost": {"cpuPercent": 60}}"#)
  #expect(app.viewModel.limitText(15) == "Up to 15%, 60% when you’re away")
  #expect(app.viewModel.limitText(80) == "Up to 80%", "the other one is lower")
  let off = try AppFixture(vaporJSON: #"{"idleBoost": {"enabled": false}}"#)
  #expect(off.viewModel.limitText(15) == "Up to 15%")
}

/// A profile that only takes files has no save, so its speed is the one from
/// the cloud, and no tile is without a number for ever.
@MainActor
@Test
func theSpeedOfAProfileThatOnlyTakesFilesIsTheWayBack() throws {
  let app = try AppFixture()
  show("gdrive", in: app)
  func stats(_ second: String) throws -> StatsSummary {
    try JSONDecoder().decode(
      StatsSummary.self,
      from: Data(
        #"""
        {"range": "week", "running": false,
         "verdict": {"state": "healthy", "code": "all-well", "text": "Fine."},
         "answers": [{"id": "speed", "state": "good", "value": null,
           "series": [{"at": 3600000, "value": null}, {"at": 7200000, "value": null}],
           "second": {"id": "cloud-to-device", "value": \#(second),
             "series": [{"at": 3600000, "value": \#(second)}, {"at": 7200000, "value": null}]}},
          {"id": "impact", "state": "good", "value": 2,
           "series": [{"at": 3600000, "value": 2}, {"at": 7200000, "value": null}]},
          {"id": "data", "state": "good", "value": 0,
           "series": [{"at": 3600000, "value": 0}, {"at": 7200000, "value": 0}]}],
         "files": {"value": 0,
           "series": [{"at": 3600000, "value": 0}, {"at": 7200000, "value": 0}]}}
        """#.utf8))
  }

  let pulls = try stats("13")
  let answer = try #require(pulls.answer(to: .speed))
  let words = app.viewModel.words(for: answer, to: .speed, in: pulls)
  #expect(words.title == "13 seconds")
  #expect(words.detail == "from Google Drive to this Mac")
  #expect(try stats("null").answer(to: .speed) == nil)
  #expect(answer.shownSeries.first?.value == 13, "its chart is not empty")

  // Numbers of a Vapor that is off are old, and the page says from when: the
  // last time that it ran, and not the last one with a zero.
  #expect(pulls.lastCountedAt == 3_600_000)
  #expect(app.viewModel.notRunningText(pulls).hasPrefix("Vapor is off. The last numbers are from "))
  #expect(app.viewModel.notRunningText(try summary()) == "Vapor is off.")
}

/// Four steps of one day are told apart, and a step of a whole day has no
/// hour.
@MainActor
@Test
func aStepOfAPartOfADayHasItsHour() throws {
  let app = try AppFixture()
  var week = try summary()
  week.range = StatsRange.week.rawValue
  let noon =
    Int64(Calendar.current.startOfDay(for: Date()).timeIntervalSince1970 * 1000) + 43_200_000
  let day = app.viewModel.time(of: noon, in: week, step: 86_400_000)
  let part = app.viewModel.time(of: noon, in: week, step: 21_600_000)
  #expect(part != day && part.hasPrefix(day.prefix(3)))
}

@MainActor
@Test
func theCopyIsOfTheProfileAndTheTimeOnThePage() async throws {
  let app = try AppFixture()
  show("gdrive", in: app, also: ["work"])
  app.viewModel.selectProfile("work")
  app.controller.operations = []
  app.viewModel.copyStats { _ in }
  await app.settle(AppShellViewModel.statsQueue)
  #expect(app.controller.operations.contains("statsText(week work)"))
}

/// The first bars of a day stand at the right, and no time names the empty
/// room at their left.
@Test
func aYoungDayHasEmptyRoomAtTheStartOfItsBars() {
  #expect(Bars.hasEmptyStart(9, isDense: true))
  #expect(!Bars.hasEmptyStart(20, isDense: true))
  #expect(!Bars.hasEmptyStart(7, isDense: false), "a week fills the width")
}
