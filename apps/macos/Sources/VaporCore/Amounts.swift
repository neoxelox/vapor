import Foundation

/// How a person reads a time and a count. Each one of the app comes from
/// here, and `duration_text` and `count_text` of `core/shared` word the text
/// of the CLI by the same rules.
extension VaporLocalizedCatalog {
  private static let timeUnits: [(seconds: Int, key: String)] = [
    (31_536_000, "unit_year_format"), (2_592_000, "unit_month_format"), (86_400, "unit_day_format"),
    (3_600, "unit_hour_format"), (60, "unit_minute_format"), (1, "unit_second_format"),
  ]
  /// A longer count is hard to read, and nobody needs its last digits.
  private static let longestCount: Int64 = 99_999

  /// The two largest units of a time, without a zero: "45 s", "12 min 5 s",
  /// "2 h". `units` is 1 for how long ago something was.
  public func duration(_ seconds: Double, units: Int = 2) -> String {
    var rest = Int(max(seconds, 0).rounded())
    var words: [String] = []
    let largest = Self.timeUnits.firstIndex { rest >= $0.seconds } ?? Self.timeUnits.count - 1
    for unit in Self.timeUnits[largest...].prefix(units) {
      let amount = rest / unit.seconds
      rest %= unit.seconds
      if amount > 0 || words.isEmpty {
        words.append(formatted(unit.key, Int64(amount)))
      }
    }
    return words.joined(separator: " ")
  }

  /// "31,310", and from 100 000 on "122k" or "1.2M".
  public func count(_ count: Int64) -> String {
    let style = IntegerFormatStyle<Int64>.number.locale(locale)
    guard count.magnitude > Self.longestCount else {
      return count.formatted(style)
    }
    var amount = Double(count) / 1_000
    var key = "count_thousands_format"
    // 999 700 is a million, and not a thousand thousands.
    for next in ["count_millions_format", "count_billions_format"]
    where amount.magnitude.rounded() >= 1_000 {
      amount /= 1_000
      key = next
    }
    // Two digits say enough: "1.2M", and "12M". The rounding is the one of
    // `count_text`, and not the one of the format, where a tie can go down.
    let digits = amount.magnitude < 9.95 ? 1 : 0
    let scale = digits == 1 ? 10.0 : 1
    amount = (amount * scale).rounded() / scale
    let shown = amount.formatted(
      .number.precision(.fractionLength(0...digits)).locale(locale))
    return formatted(key, shown)
  }

  /// Every digit, for a number that a person typed or watches.
  public func whole(_ count: UInt64) -> String { count.formatted(.number.locale(locale)) }

  /// The whole number, for the tooltip of a count that is short.
  public func exact(_ count: Int64) -> String? {
    count.magnitude > Self.longestCount ? count.formatted(.number.locale(locale)) : nil
  }
}
