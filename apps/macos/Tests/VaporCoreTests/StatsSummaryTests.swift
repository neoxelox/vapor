import Foundation
import Testing

@testable import VaporCore

private func summary(_ json: String) throws -> StatsSummary {
  try JSONDecoder().decode(StatsSummary.self, from: Data(json.utf8))
}

@Test
func statsKeepAGapApartFromAZero() throws {
  let stats = try summary(
    """
    {"range": "today", "verdict": {"state": "healthy", "code": "all-well", "values": {}, "text": "Fine."},
     "answers": [{"id": "speed", "state": "good", "value": 3.2, "unit": "seconds",
       "series": [{"at": 1, "value": null}, {"at": 2, "value": 0}, {"at": 3, "value": 3.2}],
       "parts": [{"id": "quiet", "value": 1.2}], "second": {"id": "cloud-to-device", "value": null}}]}
    """)

  let speed = try #require(stats.answer(to: .speed))
  #expect(speed.series.map(\.value) == [nil, 0, 3.2])
  #expect(speed.second?.value == nil)
  #expect(stats.files == nil)
  #expect(!stats.verdict.isLearning)
}

/// An answer with no value has nothing to show, as the requests of a cloud
/// folder on a disk.
@Test
func anAnswerWithNoValueIsNone() throws {
  let stats = try summary(
    """
    {"range": "week", "verdict": {"state": "learning", "code": "too-little",
       "values": {"files": 3, "filesNeeded": 20}, "text": "Just started."},
     "answers": [{"id": "speed", "state": "none", "value": null, "series": []}]}
    """)

  #expect(stats.answer(to: .speed) == nil)
  #expect(stats.answer(to: .data) == nil)
  #expect(stats.verdict.isLearning)
  #expect(stats.verdict.number("filesNeeded") == 20)
  #expect(stats.verdict.number("missing") == nil)
}

/// A newer core can add a state and an answer.
@Test
func anUnknownStateAndAnUnknownAnswerChangeNothing() throws {
  let stats = try summary(
    """
    {"range": "month", "verdict": {"state": "look", "code": "new-code", "values": {}, "text": "Something new.",
       "action": {"code": "wait", "text": "Wait."}, "series": [{"at": 1, "state": "purple"}]},
     "answers": [{"id": "new", "state": "purple", "value": 1, "series": []}]}
    """)

  #expect(stats.verdict.needsALook)
  #expect(stats.verdict.series?.first?.state == .good)
  #expect(stats.answers.first?.state == .good)
}

/// Nothing to judge is neither a warning nor a praise.
@Test
func aTimeWithNothingToJudgeIsNoVerdict() throws {
  let stats = try summary(
    """
    {"range": "week", "running": false, "verdict": {"state": "none", "code": "ran-little",
       "values": {"seconds": 600}, "text": "Vapor ran for 10 min."}, "answers": []}
    """)

  #expect(!stats.verdict.isHealthy && !stats.verdict.needsALook && !stats.verdict.isLearning)
  #expect(stats.running == false)
}
