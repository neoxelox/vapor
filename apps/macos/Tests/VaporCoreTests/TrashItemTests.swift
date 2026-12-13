import Foundation
import Testing

@testable import VaporCore

@Test
func aDayOfTheCloudTrashIsTheSameDayInEveryTimeZone() throws {
  // The start of 6 December 2026 in UTC. In New York that is the
  // evening of the fifth.
  let day: UInt64 = 1_796_515_200_000
  let newYork = try #require(TimeZone(identifier: "America/New_York"))
  let locale = Locale(identifier: "en_US")
  func time(_ location: TrashLocation) -> String {
    TrashItem(
      id: TrashItem.ID(profileId: "work", location: location, entry: "1"),
      originalPath: "/w/a.txt", restoresTo: "/w/a.txt", removedAtMs: day
    )
    .removalTime(in: locale, timeZone: newYork)
    .replacingOccurrences(of: "\u{202F}", with: " ")
  }

  #expect(time(.cloud) == "Dec 6, 2026", "the trash keeps no time, so none is shown")
  #expect(time(.device) == "Dec 5, 2026 at 7:00 PM")
}
