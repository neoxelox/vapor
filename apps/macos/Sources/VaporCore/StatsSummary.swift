import Foundation

/// The time that the statistics are about, as `vapor stats --range` takes
/// it.
public enum StatsRange: String, CaseIterable, Identifiable, Sendable {
  case today
  case week
  case month

  public var id: String { rawValue }
}

/// How Vapor does, as `vapor stats --json` gives it. The core computes each
/// number, each state, and each cause. The app words them by their codes
/// and draws them.
public struct StatsSummary: Decodable, Equatable, Sendable {
  /// `value` is `nil` for a time in which Vapor did not run or had nothing
  /// to measure: a gap, and no zero.
  public struct Point: Decodable, Equatable, Sendable {
    /// Milliseconds since the Unix epoch, the start of the step.
    public var at: Int64
    public var value: Double?

    public init(at: Int64, value: Double?) {
      self.at = at
      self.value = value
    }
  }

  /// Whether a time, or an answer, was as it should be.
  public enum Health: String, Decodable, Sendable {
    case good
    /// Something for a person to look at.
    case look
    case none

    /// A state that this build does not know asks for no look.
    public init(from decoder: any Decoder) throws {
      self = Health(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .good
    }
  }

  public struct Step: Decodable, Equatable, Sendable {
    public var at: Int64
    public var state: Health

    public init(at: Int64, state: Health) {
      self.at = at
      self.state = state
    }
  }

  public struct Verdict: Decodable, Equatable, Sendable {
    public struct Action: Decodable, Equatable, Sendable {
      public var code: String
      public var text: String
    }

    /// `healthy`, `look`, `learning`, or `none` when there is nothing to
    /// judge.
    public var state: String
    public var code: String
    public var values: [String: JSONValue]?
    /// In the words of the core (English), for a code that this build does
    /// not know.
    public var text: String
    public var action: Action?
    /// How each hour or each day was.
    public var series: [Step]?

    public var isHealthy: Bool { state == "healthy" }
    public var needsALook: Bool { state == "look" }
    public var isLearning: Bool { state == "learning" }

    public func number(_ key: String) -> Double? {
      switch values?[key] {
      case .integer(let value): Double(value)
      case .large(let value): Double(value)
      case .number(let value): value
      default: nil
      }
    }

    /// What it was because of, when the core knows it.
    public var cause: String? {
      guard case .string(let cause)? = values?["cause"] else {
        return nil
      }
      return cause
    }

    /// Vapor held back for the person at this Mac or for the Mac itself, and
    /// not because of the connection, the cloud, or a full disk.
    public var isForThisMac: Bool {
      ["in-use", "battery", "low-power", "heat", "busy-device", "own-limit"].contains(cause)
    }
  }

  public struct Part: Decodable, Equatable, Sendable {
    public var id: String
    public var value: Double

    public init(id: String, value: Double) {
      self.id = id
      self.value = value
    }
  }

  public struct Second: Decodable, Equatable, Sendable {
    public var id: String
    public var value: Double?
    public var series: [Point]?
  }

  public struct Answer: Decodable, Equatable, Identifiable, Sendable {
    public var id: String
    public var state: Health
    public var value: Double?
    /// What the setting of the user allows.
    public var limit: Double?
    public var series: [Point]
    public var parts: [Part]?
    public var second: Second?

    /// What a chart of the answer draws. With no first value the answer is
    /// the second one, and so is its chart.
    public var shownSeries: [Point] {
      value == nil ? (second?.series ?? series) : series
    }
  }

  public struct Files: Decodable, Equatable, Sendable {
    public var value: Double
    public var added: Double?
    public var changed: Double?
    public var removed: Double?
    public var series: [Point]

    public init(
      value: Double, added: Double? = nil, changed: Double? = nil, removed: Double? = nil,
      series: [Point]
    ) {
      self.value = value
      self.added = added
      self.changed = changed
      self.removed = removed
      self.series = series
    }
  }

  public var range: String
  /// Whether Vapor runs now. The numbers are old when it does not.
  public var running: Bool?
  public var verdict: Verdict
  public var answers: [Answer]
  public var files: Files?

  /// The answers that the app shows. The others are in the export.
  public enum Question: String, CaseIterable, Identifiable, Sendable {
    /// From a save to the cloud, in seconds.
    case speed
    /// What Vapor takes of the processor, in percent.
    case impact
    /// How long work waited because Vapor held back, in seconds.
    case slowed
    /// What was sent and received, in bytes.
    case data

    public var id: String { rawValue }
  }

  /// `nil` when nothing was measured. A profile that only takes files has no
  /// save, so its answer about the speed has the second value alone.
  public func answer(to question: Question) -> Answer? {
    answers.first {
      $0.id == question.rawValue
        && ($0.value != nil || question == .speed && $0.second?.value != nil)
    }
  }

  /// The start of the last step in which Vapor ran. What it takes of the
  /// processor has a value for each such step and none for the others. A count,
  /// as of the files or the bytes, is a zero for a time without Vapor too.
  public var lastCountedAt: Int64? {
    answers.first { $0.id == Question.impact.rawValue }?
      .series.last { $0.value != nil }?.at
  }
}
