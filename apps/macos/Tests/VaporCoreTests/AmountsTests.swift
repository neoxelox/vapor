import Testing

@testable import VaporCore

private let catalog = VaporLocalizationStore().resolve(languageCode: "en")

/// The same table as the one of `duration_text` in `core/shared`: the app and
/// a terminal word a time the same way.
@Test
func aTimeHasItsTwoLargestUnitsAndNoZero() {
  let minute = 60.0
  let hour = 60 * minute
  let day = 24 * hour
  for (seconds, words) in [
    (0, "0 s"), (45, "45 s"), (60, "1 min"), (125, "2 min 5 s"), (59 * minute + 59, "59 min 59 s"),
    (2 * hour, "2 h"), (2 * hour + 5 * minute + 59, "2 h 5 min"), (day, "1 d"),
    (3 * day + 4 * hour, "3 d 4 h"), (3 * day + 59 * minute, "3 d"), (40 * day, "1 mo 10 d"),
    (800 * day, "2 yr 2 mo"),
  ] {
    #expect(catalog.duration(seconds) == words)
  }
  #expect(catalog.duration(125, units: 1) == "2 min", "how long ago something was")
}

/// The same table as the one of `count_text` in `core/shared`.
@Test
func aLongCountIsShortAndKeepsItsWholeNumberForTheTooltip() {
  for (count, words, exact) in [
    (0, "0", nil), (31_310, "31,310", nil), (99_999, "99,999", nil), (100_000, "100k", "100,000"),
    (121_599, "122k", "121,599"), (999_499, "999k", "999,499"), (999_700, "1M", "999,700"),
    (1_234_567, "1.2M", "1,234,567"), (9_960_000, "10M", "9,960,000"),
    (12_345_678, "12M", "12,345,678"), (2_500_000_000, "2.5B", "2,500,000,000"),
  ] as [(Int64, String, String?)] {
    #expect(catalog.count(count) == words)
    #expect(catalog.exact(count) == exact)
  }
}

@Test
func everyCountOfASentenceTakesTheseWords() {
  #expect(catalog.formatted("files_format", Int64(121_599)) == "122k files")
  #expect(catalog.formatted("files_format", Int64(1_204)) == "1,204 files")
  // A percent sign after a number stays one.
  #expect(catalog.formatted("diagnostics_percent_of_format", Int64(3), Int64(15)) == "3% of 15%")
}
