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

private func event(
  _ message: String, at timestampMs: UInt64 = newYearMs, profile: String = "home"
) -> TimelineEvent {
  TimelineEvent(
    profileId: profile, kind: "reconcile", message: message, timestampMs: timestampMs)
}

@Test
func eventsKeepTheOrderOfTheDaemonWithTheNewestFirst() {
  // The clock of the device went back between the second and the third.
  let list = TimelineEventList(oldestFirst: [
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
func anEventKeepsItsIdentityWhileNewerOnesCome() {
  let first = TimelineEventList(oldestFirst: [
    event("a", at: 1), event("b", at: 5), event("c", at: 5),
  ])
  let next = TimelineEventList(oldestFirst: [
    event("b", at: 5), event("c", at: 5), event("d", at: 9),
  ])

  #expect(Set(first.events.map(\.id)).count == 3, "two events of one moment are two rows")
  #expect(Array(next.events.dropFirst()) == Array(first.events.dropLast()))
}

@Test
func aDayKeepsItsIdentityWhileItGetsEvents() {
  let morning = event("morning", at: newYearMs)
  let before = TimelineEventList(oldestFirst: [morning])
  let after = TimelineEventList(oldestFirst: [morning, event("noon", at: newYearMs + 43_200_000)])
  #expect(before.days(of: "home", in: utc).map(\.id) == after.days(of: "home", in: utc).map(\.id))

  // The clock of the device went back by a day and then on again.
  let twice = TimelineEventList(oldestFirst: [
    morning, event("the day before", at: newYearMs - 1), event("again", at: newYearMs),
  ])
  let ids = twice.days(of: "home", in: utc).map(\.id)
  #expect(Set(ids).count == 3)
  #expect(ids.last == before.days(of: "home", in: utc).first?.id)
}

@Test
func aProfileShowsItsOwnEventsAndThoseOfTheWholeDaemonByDay() {
  let list = TimelineEventList(oldestFirst: [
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
