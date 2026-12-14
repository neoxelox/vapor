import Foundation
import Testing

@testable import VaporCore

private let utc: Calendar = {
  var calendar = Calendar(identifier: .gregorian)
  calendar.timeZone = TimeZone(identifier: "UTC")!
  return calendar
}()

/// The first moment of 2027-01-01 in UTC.
private let newYearMs: UInt64 = 1_798_761_600_000
private let minuteMs: UInt64 = 60_000

private func event(
  _ message: String, at timestampMs: UInt64 = newYearMs, profile: String = "home",
  kind: String = "reconcile"
) -> TimelineEvent {
  TimelineEvent(
    sequence: 0, profileId: profile, kind: kind, message: message, timestampMs: timestampMs)
}

private func file(
  _ path: String, at timestampMs: UInt64 = newYearMs, action: FileChange.Action = .added,
  direction: FileChange.Direction = .up, oldPath: String? = nil, isFolder: Bool = false
) -> TimelineEvent {
  TimelineEvent(
    sequence: 0, profileId: "home", kind: "file", message: "synced \(path)",
    timestampMs: timestampMs,
    file: FileChange(
      path: path, oldPath: oldPath, direction: direction, action: action, isFolder: isFolder))
}

/// The events in the order of the daemon, each with the next sequence.
private func answer(
  _ events: [TimelineEvent], olderFiles: [String: UInt64] = [:]
) -> TimelineEventList {
  TimelineEventList(
    oldestFirst: events.enumerated().map { index, event in
      var event = event
      event.sequence = UInt64(index + 1)
      return event
    }, olderFiles: olderFiles)
}

/// The rows of `home`, the newest first: a message, or the messages of
/// a run.
private func rows(_ list: TimelineEventList) -> [[String]] {
  list.days(of: "home", in: utc).flatMap(\.items).map { item in
    switch item {
    case .event(let event): [event.message]
    case .files(let run): run.events.map(\.message)
    }
  }
}

private func runs(_ list: TimelineEventList) -> [FileRun] {
  list.days(of: "home", in: utc).flatMap(\.items).compactMap { item in
    if case .files(let run) = item { run } else { nil }
  }
}

@Test
func eventsKeepTheOrderOfTheDaemonWithTheNewestFirst() {
  // The clock of the device went back between the second and the third.
  let list = answer([
    event("first", at: newYearMs + 1_000), event("second", at: newYearMs + 2_000),
    event("third", at: newYearMs),
  ])

  #expect(list.events.map(\.message) == ["third", "second", "first"])
  #expect(
    list.days(of: "home", in: utc).flatMap(\.events).map(\.message) == [
      "third", "second", "first",
    ])
}

@Test
func aDayKeepsItsIdentityWhileItGetsEvents() {
  let morning = event("morning", at: newYearMs)
  let before = answer([morning])
  let after = answer([morning, event("noon", at: newYearMs + 43_200_000)])
  #expect(before.days(of: "home", in: utc).map(\.id) == after.days(of: "home", in: utc).map(\.id))

  // The clock of the device went back by a day and then on again.
  let twice = answer([
    morning, event("the day before", at: newYearMs - 1), event("again", at: newYearMs),
  ])
  let ids = twice.days(of: "home", in: utc).map(\.id)
  #expect(Set(ids).count == 3)
  #expect(ids.last == before.days(of: "home", in: utc).first?.id)
}

@Test
func aProfileShowsItsOwnEventsAndThoseOfTheWholeDaemonByDay() {
  let list = answer([
    event("last year", at: newYearMs - 1),
    event("midnight", at: newYearMs),
    event("other profile", at: newYearMs + 1, profile: "work"),
    event("settings", at: newYearMs + 2, profile: "daemon"),
    event("no profile named", at: newYearMs + 3, profile: ""),
  ])

  let days = list.days(of: "home", in: utc)

  #expect(days.map { $0.events.map(\.message) } == [["settings", "midnight"], ["last year"]])
  #expect(
    days.map(\.start) == [
      Date(timeIntervalSince1970: 1_798_761_600), Date(timeIntervalSince1970: 1_798_675_200),
    ])
  #expect(days[0].events.map(\.isOfTheWholeDaemon) == [true, false])
  #expect(list.days(of: "docs", in: utc).flatMap(\.events).map(\.message) == ["settings"])
}

@Test
func filesThatFollowEachOtherWithinTenMinutesAreOneRun() {
  let gap = FileRun.maxGapMilliseconds
  // A time with a part of a second, which a gap in seconds can round.
  let start = newYearMs + 999
  let list = answer([
    file("a.txt", at: start), file("b.txt", at: start + gap), file("c.txt", at: start + 2 * gap),
    file("alone.txt", at: start + 3 * gap + 1),
  ])

  #expect(
    rows(list) == [["synced alone.txt"], ["synced c.txt", "synced b.txt", "synced a.txt"]])
  #expect(runs(list).first?.fileSequences == [1, 2, 3])
}

@Test
func anEventThatIsNotAChangeOfPaceOrStateEndsARun() {
  let list = answer([
    file("a.txt"), file("b.txt"),
    event("kept both versions of b.txt", kind: "conflict"),
    file("c.txt"), file("d.txt"),
    event("applied live settings", profile: "daemon", kind: "throttle"),
    file("e.txt"),
  ])

  #expect(
    rows(list) == [
      ["synced e.txt"], ["applied live settings"], ["synced d.txt", "synced c.txt"],
      ["kept both versions of b.txt"], ["synced b.txt", "synced a.txt"],
    ])
}

@Test
func aChangeOfPaceOrStateBetweenTwoFilesStaysInTheRunInItsPlace() {
  let list = answer([
    event("first scan"),
    event("throttled: busy", kind: "throttle"),
    file("a.txt"),
    event("light: busy", kind: "throttle"),
    event("paused: user pause", kind: "run-state"),
    event("running", kind: "run-state"),
    file("b.txt"),
    event("idle", kind: "throttle"),
    event("a scan of another profile", profile: "work"),
  ])

  #expect(
    rows(list) == [
      ["idle"],
      ["synced b.txt", "running", "paused: user pause", "light: busy", "synced a.txt"],
      ["throttled: busy"], ["first scan"],
    ])
}

@Test
func aRunDoesNotGoOverMidnight() {
  let list = answer([file("late.txt", at: newYearMs - minuteMs), file("early.txt")])

  #expect(rows(list) == [["synced early.txt"], ["synced late.txt"]])
}

@Test
func aRunCountsItsFilesAndFoldersAndNotItsRows() throws {
  let list = answer([
    file("a.txt"), file("a.txt", action: .changed),
    file("b.txt", action: .moved, oldPath: "a.txt"), file("b.txt", action: .changed),
    file("c.txt", direction: .down), file("c.txt", action: .removed, direction: .down),
    file("photos", action: .moved, direction: .down, oldPath: "pictures", isFolder: true),
  ])

  let run = try #require(runs(list).first)
  #expect(run.count == (files: 2, folders: 1))
  #expect(run.directions == [.up, .down])
  #expect(
    FileChange.Action.allCases.map(run.rows(that:)) == [2, 2, 2, 1],
    "added, changed, moved, removed")
}

@Test
func whatAFolderHoldsMovesWithItAndCountsOnce() throws {
  let moved = file("papers", action: .moved, oldPath: "docs", isFolder: true)
  let count = { (events: [TimelineEvent]) in try #require(runs(answer(events)).first).count }

  #expect(
    try count([file("docs/a.txt"), moved, file("papers/a.txt", action: .changed)])
      == (files: 1, folders: 1))
  #expect(
    try count([file("docs/a.txt"), moved, file("papers/a.txt", action: .removed)])
      == (files: 1, folders: 1))
  #expect(
    try count([moved, file("papers/a.txt", action: .removed)]) == (files: 1, folders: 1))
  #expect(
    try count([
      file("docs/a.txt"), file("docs/b.txt"), moved,
      file("notes", action: .moved, oldPath: "papers", isFolder: true),
      file("notes/a.txt", action: .changed), file("notes/b.txt", action: .changed),
    ]) == (files: 2, folders: 1))
}

@Test
func aFileAndAFolderAtTheSamePathAreTwo() throws {
  let list = answer([file("drafts", action: .removed), file("drafts", isFolder: true)])

  #expect(try #require(runs(list).first).count == (files: 1, folders: 1))
}

@Test
func anEntryThatBothAnswersListWithAnotherTimeShowsAnotherDaemon() {
  func list(_ times: [(sequence: UInt64, ms: UInt64)]) -> TimelineEventList {
    TimelineEventList(
      oldestFirst: times.map {
        var event = file("\($0.sequence).txt", at: $0.ms)
        event.sequence = $0.sequence
        return event
      })
  }
  let before = list([(5, newYearMs), (6, newYearMs + 1), (7, newYearMs + 2)])

  #expect(!list([(6, newYearMs + 1), (8, newYearMs + 3)]).isOfAnotherDaemon(than: before))
  // The new daemon no longer lists its own entry 7, and its entry 6 is
  // another one.
  #expect(
    list([(6, newYearMs + minuteMs), (8, newYearMs + minuteMs + 1)])
      .isOfAnotherDaemon(than: before))
  #expect(list([(1, newYearMs + minuteMs)]).isOfAnotherDaemon(than: before))
}

@Test
func onlyTheRunWithTheOldestFileThatIsListedMayHaveHadMore() {
  let events = [
    file("a.txt"), file("b.txt"), event("kept both versions", kind: "conflict"),
    file("c.txt"), file("d.txt"),
  ]

  #expect(runs(answer(events)).map(\.mayHaveOlderFiles) == [false, false])
  #expect(
    runs(answer(events, olderFiles: ["home": 3])).map(\.mayHaveOlderFiles) == [false, true])
  #expect(
    runs(answer(events, olderFiles: ["work": 3])).map(\.mayHaveOlderFiles) == [false, false])
}

@Test
func aProfileCountsWhatTheDaemonNoLongerListsOfItAndOfTheWholeDaemon() {
  let list = TimelineEventList(
    olderEvents: ["home": 2, "daemon": 5, "work": 7], olderFiles: ["home": 3, "work": 9])

  #expect(list.leftOut(of: "home") == .init(events: 7, files: 3))
  #expect(list.leftOut(of: "docs") == .init(events: 5, files: 0))
}
