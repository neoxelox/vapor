import Foundation
import Testing

@testable import VaporCore

/// Five past seven in the evening of the first day of 2026, in UTC.
private let evening = Date(timeIntervalSince1970: 1_767_294_300)

@Test(arguments: [
  // The region of the device decides the clock and the order of a date.
  (device: "en_US", time: "7:05 PM", day: "January 1, 2026"),
  (device: "es_ES", time: "19:05", day: "1 January 2026"),
  // The user chose the other clock in the settings of the device.
  (device: "en_US@hours=h23", time: "19:05", day: "January 1, 2026"),
  (device: "es_ES@hours=h12", time: "7:05 PM", day: "1 January 2026"),
])
func aTimeHasTheLanguageOfTheAppAndTheClockOfTheDevice(device: String, time: String, day: String)
  throws
{
  let utc = try #require(TimeZone(identifier: "UTC"))
  let locale = Locale.display(language: "en", device: Locale(identifier: device))
  let style = Date.FormatStyle(locale: locale, timeZone: utc)

  // The space before AM and PM is one that no line breaks at.
  let shownTime = evening.formatted(style.hour().minute())
    .replacingOccurrences(of: "\u{202F}", with: " ")
  #expect(shownTime == time)
  #expect(evening.formatted(style.day().month(.wide).year()) == day)

  let formatter = DateFormatter()
  formatter.locale = locale
  formatter.timeZone = utc
  formatter.dateStyle = .none
  formatter.timeStyle = .short
  // For this region, macOS 26 writes the part of the day in words.
  let inWords = time.replacingOccurrences(of: " PM", with: " in the evening")
  let formattedTime = formatter.string(from: evening)
    .replacingOccurrences(of: "\u{202F}", with: " ")
  #expect([time, inWords].contains(formattedTime))
}
